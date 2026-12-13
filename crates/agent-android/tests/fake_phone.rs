//! 맥 호스트 종단 시험: JNI 와 같은 `Agent` API 를 '가짜 폰'(Kotlin 역할 스레드)이 쓰고,
//! agent-core 의 시험 클라이언트(webrtc-rs)가 실제로 접속해 영상·입력·제어를 확인한다.
//!
//! 가짜 폰은 MediaCodec 처럼 SPS/PPS 를 설정 버퍼(FLAG_CONFIG)로 따로, IDR 은 SPS 없이 내보낸다
//! → 에이전트가 붙여 주지 않으면 시험 클라이언트가 해상도를 읽지 못한다.
//! 포트 47861~47869 (작업 지시).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use taildesk_agent::agent::Agent;
use taildesk_agent::frames::{FLAG_CONFIG, FLAG_KEY};
use taildesk_agent::ops::Polled;
use taildesk_agent::StartConfig;
use taildesk_agent_core::h264::{nal_type, split_annexb};
use taildesk_agent_core::testclient::{self, Options};
use taildesk_media::{encode_image, EncoderSettings, H264Encoder, ImageKind};

const W: usize = 360;
const H: usize = 800;
/// 폰 화면 (세로) — 스트림은 그 절반 배율
const SCREEN: (u32, u32) = (720, 1600);

#[derive(Default)]
struct Seen {
    ops: Vec<serde_json::Value>,
    stream_on: u32,
    stream_off: u32,
    keyframe_requests: u32,
    sessions_updates: u32,
    last_sessions: usize,
    clip_set: Option<String>,
}

struct FakePhone {
    seen: Arc<Mutex<Seen>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl FakePhone {
    fn start(agent: Arc<Agent>) -> Self {
        let seen = Arc::new(Mutex::new(Seen::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let (s2, st2) = (seen.clone(), stop.clone());
        let thread = std::thread::spawn(move || phone_loop(agent, s2, st2));
        Self { seen, stop, thread: Some(thread) }
    }
    fn seen(&self) -> std::sync::MutexGuard<'_, Seen> {
        self.seen.lock().unwrap()
    }
}

impl Drop for FakePhone {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn bgra(t: u64) -> Vec<u8> {
    let mut img = vec![0u8; W * H * 4];
    let bar = (t as usize * 7) % W;
    for y in 0..H {
        for x in 0..W {
            let p = (y * W + x) * 4;
            let on = x.abs_diff(bar) < 12;
            img[p] = if on { 250 } else { (x * 255 / W) as u8 };
            img[p + 1] = (y * 255 / H) as u8;
            img[p + 2] = if on { 40 } else { 120 };
            img[p + 3] = 255;
        }
    }
    img
}

/// MediaCodec 처럼 나눠서 넣기: 키프레임이면 설정 버퍼 → (SPS 없는) IDR
fn push_like_mediacodec(agent: &Agent, au: &[u8], key: bool, pts: i64) {
    if !key {
        agent.push_frame(au, 0, pts, W as u32, H as u32);
        return;
    }
    let (mut cfg, mut rest) = (Vec::new(), Vec::new());
    for n in split_annexb(au) {
        let dst = if matches!(nal_type(n), 7 | 8) { &mut cfg } else { &mut rest };
        dst.extend_from_slice(&[0, 0, 0, 1]);
        dst.extend_from_slice(n);
    }
    agent.push_frame(&cfg, FLAG_CONFIG, 0, W as u32, H as u32);
    agent.push_frame(&rest, FLAG_KEY, pts, W as u32, H as u32);
}

fn phone_loop(agent: Arc<Agent>, seen: Arc<Mutex<Seen>>, stop: Arc<AtomicBool>) {
    // 시작 전에 화면·상태 알림 (에이전트가 기억했다가 코어에 넘김)
    agent
        .push_event_json(&format!(
            r#"{{"ev":"displays","list":[{{"id":0,"name":"가짜 폰","x":0,"y":0,"width":{},"height":{},"scale":2.0,"primary":true}}],"current":0}}"#,
            SCREEN.0, SCREEN.1
        ))
        .unwrap();
    agent
        .push_event_json(r#"{"ev":"state","state":{"desktop":"default","sessionId":0,"user":"가짜 폰","locked":false,"capturing":true,"problems":[]}}"#)
        .unwrap();
    let mut enc = H264Encoder::new(EncoderSettings { bitrate: 1_000_000, fps: 30 });
    let mut streaming = false;
    let mut next = Instant::now();
    let started = Instant::now();
    let mut t = 0u64;
    while !stop.load(Ordering::SeqCst) {
        match agent.poll(Duration::from_millis(5)) {
            Polled::Op(op) => {
                let v: serde_json::Value = serde_json::from_str(&op.to_json()).unwrap();
                let mut s = seen.lock().unwrap();
                match v["op"].as_str().unwrap() {
                    "stream" => {
                        streaming = v["on"].as_bool().unwrap();
                        if streaming {
                            s.stream_on += 1;
                            enc.request_keyframe();
                        } else {
                            s.stream_off += 1;
                        }
                    }
                    "keyFrame" => {
                        s.keyframe_requests += 1;
                        enc.request_keyframe();
                    }
                    "sessions" => {
                        s.sessions_updates += 1;
                        s.last_sessions = v["list"].as_array().unwrap().len();
                    }
                    "screenshot" => {
                        let req = v["req"].as_u64().unwrap();
                        let scale = v["scale"].as_f64().unwrap();
                        let jpeg = v["format"] == "jpeg";
                        let (ow, oh) = ((SCREEN.0 as f64 * scale) as usize, (SCREEN.1 as f64 * scale) as usize);
                        let kind = if jpeg { ImageKind::Jpeg(80) } else { ImageKind::Png };
                        let (data, iw, ih) = encode_image(&bgra(t), W, H, W * 4, ow, oh, kind).unwrap();
                        agent.reply_screenshot(req, Some(data), jpeg, iw, ih, SCREEN.0, SCREEN.1, None);
                    }
                    "getClip" => {
                        let req = v["req"].as_u64().unwrap();
                        let text = s.clip_set.clone().unwrap_or_else(|| "폰 클립보드".into());
                        agent.push_event_json(&serde_json::json!({"ev":"clipboardReply","req":req,"text":text}).to_string()).unwrap();
                    }
                    "setClip" => s.clip_set = Some(v["text"].as_str().unwrap().to_string()),
                    _ => {}
                }
                s.ops.push(v);
            }
            Polled::Timeout => {}
            Polled::Closed => {
                // JNI 는 이것을 {"op":"closed"} 로 넘긴다 (Kotlin 명령 스레드 끝)
                let mut s = seen.lock().unwrap();
                if s.ops.last().is_some_and(|v| v["op"] != "closed") {
                    s.ops.push(serde_json::json!({"op":"closed"}));
                }
                drop(s);
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        if streaming && Instant::now() >= next {
            next += Duration::from_millis(33);
            t += 1;
            if let Some(f) = enc.encode_bgra(&bgra(t), W, H, W * 4, 1.0).unwrap() {
                push_like_mediacodec(&agent, &f.data, f.keyframe, started.elapsed().as_micros() as i64);
            }
        }
    }
}

fn http(method: &str, url: &str, body: Option<&str>) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let a = ureq::AgentBuilder::new().timeout(Duration::from_secs(15)).build();
    let req = a.request(method, url);
    let res = match body {
        Some(b) => req.set("content-type", "application/json").send_string(b),
        None => req.call(),
    };
    let r = match res {
        Ok(r) => r,
        Err(ureq::Error::Status(_, r)) => r,
        Err(e) => return (0, vec![], e.to_string().into_bytes()),
    };
    let code = r.status();
    let headers = r.headers_names().into_iter().map(|n| (n.clone(), r.header(&n).unwrap_or("").to_string())).collect();
    let mut buf = Vec::new();
    let _ = std::io::Read::read_to_end(&mut r.into_reader(), &mut buf);
    (code, headers, buf)
}

async fn http_async(method: &'static str, url: String, body: Option<String>) -> (u16, Vec<(String, String)>, Vec<u8>) {
    tokio::task::spawn_blocking(move || http(method, &url, body.as_deref())).await.unwrap()
}

fn header<'a>(h: &'a [(String, String)], name: &str) -> Option<&'a str> {
    h.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

async fn wait_until(secs: f64, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs_f64(secs);
    while Instant::now() < end {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    f()
}

fn start_agent(port: u16) -> Arc<Agent> {
    let agent = Arc::new(Agent::new());
    agent
        .start(StartConfig {
            port,
            name: Some("fake-phone".into()),
            os_version: "Android 15 (시험)".into(),
            download_dir: Some(std::env::temp_dir().join("taildesk-android-test").to_string_lossy().into_owned()),
            allow_any_ip: false,
            server: None, // 실제 TailDesk 서버에 등록하지 않음
        })
        .unwrap();
    assert!(agent.start(StartConfig { port, ..Default::default() }).is_err(), "두 번 켜기는 거절");
    agent
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn video_input_api_end_to_end() {
    let port = 47861;
    let agent = start_agent(port);
    let phone = FakePhone::start(agent.clone());
    assert!(wait_until(10.0, || agent.status().listening).await, "포트가 열리지 않음: {:?}", agent.status());

    // ── HTTP: 호스트 정보 (os=android, 화면 목록은 가짜 폰이 보낸 것)
    let (code, _, body) = http_async("GET", format!("http://127.0.0.1:{port}/api/info"), None).await;
    assert_eq!(code, 200);
    let info: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(info["os"], "android");
    assert_eq!(info["name"], "fake-phone");
    assert_eq!(info["osVersion"], "Android 15 (시험)");
    assert_eq!(info["displays"][0]["width"], SCREEN.0);
    assert_eq!(info["state"]["user"], "가짜 폰");

    // ── WebRTC: 영상 + 입력 시험
    let rep = testclient::run(Options {
        url: format!("ws://127.0.0.1:{port}/ws"),
        seconds: 3.0,
        input_test: true,
        name: "android-e2e".into(),
        ..Default::default()
    })
    .await
    .unwrap();
    assert!(rep.ok(), "{rep:#?}");
    assert!(rep.connected);
    assert!(rep.frames >= 20, "프레임 {}", rep.frames);
    assert!(rep.keyframes >= 1);
    assert_eq!(rep.broken_frames, 0);
    assert_eq!(rep.resolution, Some((W as u32, H as u32)), "키프레임에 SPS 가 붙어야 해상도를 읽는다");
    for k in ["displays", "sessions", "state", "quality"] {
        assert!(rep.has_control(k), "control {k} 없음: {:?}", rep.control_counts);
    }

    // 송출 시작/중지, 키프레임 요청, 세션(배너) 갱신
    assert!(wait_until(5.0, || phone.seen().stream_off >= 1).await, "시청자가 떠나면 송출 중지");
    {
        let s = phone.seen();
        assert!(s.stream_on >= 1);
        assert!(s.keyframe_requests >= 1, "kf 요청 → keyFrame");
        assert!(s.sessions_updates >= 2, "접속·종료 때 세션 목록");
        assert_eq!(s.last_sessions, 0);
        // 입력 시험: (1.0, 0.5) 에서 탭, 휠 한 칸, 'a' + 한글
        let touches: Vec<(String, f64, f64)> = s
            .ops
            .iter()
            .filter(|v| v["op"] == "touch")
            .map(|v| (v["a"].as_str().unwrap().to_string(), v["x"].as_f64().unwrap(), v["y"].as_f64().unwrap()))
            .collect();
        assert_eq!(touches[0], ("down".to_string(), 1.0, 0.5), "{touches:?}");
        assert_eq!(touches[1], ("up".to_string(), 1.0, 0.5));
        assert!(s.ops.iter().any(|v| v["op"] == "scroll" && v["dy"] == 1.0), "휠");
        let typed: String = s.ops.iter().filter(|v| v["op"] == "text").map(|v| v["s"].as_str().unwrap()).collect();
        assert_eq!(typed, "a안녕 TailDesk");
    }
    let st = agent.status();
    assert!(st.frames > 0 && st.keyframes > 0 && st.bytes > 0, "{st:?}");
    assert!(!st.streaming);

    // ── AI API: 스크린샷 (가짜 폰이 PNG/JPEG 로 답함)
    let (code, h, png) = http_async("GET", format!("http://127.0.0.1:{port}/api/screenshot?scale=0.5"), None).await;
    assert_eq!(code, 200, "{}", String::from_utf8_lossy(&png));
    assert!(png.starts_with(b"\x89PNG"));
    assert_eq!(header(&h, "x-taildesk-width"), Some("720"));
    assert_eq!(header(&h, "x-taildesk-image-width"), Some("360"));
    let (code, _, jpg) = http_async("GET", format!("http://127.0.0.1:{port}/api/screenshot?scale=0.25&format=jpeg"), None).await;
    assert_eq!(code, 200);
    assert!(jpg.starts_with(&[0xff, 0xd8]));

    // 클립보드 쓰기 → 읽기
    let (code, _, _) = http_async("POST", format!("http://127.0.0.1:{port}/api/clipboard"), Some(r#"{"text":"맥에서 보냄"}"#.into())).await;
    assert_eq!(code, 200);
    assert!(wait_until(3.0, || phone.seen().clip_set.as_deref() == Some("맥에서 보냄")).await);
    let (code, _, b) = http_async("GET", format!("http://127.0.0.1:{port}/api/clipboard"), None).await;
    assert_eq!(code, 200);
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&b).unwrap()["text"], "맥에서 보냄");

    // 입력 API: 원본 화면 픽셀 (360, 800) 클릭 = 가운데 탭, 'type' = 글자
    let n_before = phone.seen().ops.len();
    let (code, _, b) = http_async(
        "POST",
        format!("http://127.0.0.1:{port}/api/input"),
        Some(r#"{"actions":[{"type":"click","x":360,"y":800},{"type":"type","text":"hi"},{"type":"key","combo":"escape"}]}"#.into()),
    )
    .await;
    assert_eq!(code, 200, "{}", String::from_utf8_lossy(&b));
    assert!(wait_until(3.0, || phone.seen().ops[n_before..].iter().any(|v| v["op"] == "global")).await);
    {
        let s = phone.seen();
        let new: Vec<&serde_json::Value> = s.ops[n_before..].iter().filter(|v| v["op"] != "sessions").collect();
        let down = new.iter().find(|v| v["op"] == "touch" && v["a"] == "down").expect("탭");
        assert!((down["x"].as_f64().unwrap() - 0.5).abs() < 0.01 && (down["y"].as_f64().unwrap() - 0.5).abs() < 0.01, "{down}");
        assert!(new.iter().any(|v| v["op"] == "touch" && v["a"] == "up"));
        let typed: String = new.iter().filter(|v| v["op"] == "text").map(|v| v["s"].as_str().unwrap()).collect();
        assert_eq!(typed, "hi");
        assert!(new.iter().any(|v| v["op"] == "global" && v["a"] == "back"), "Escape → 뒤로");
    }

    // ── 끄기: Kotlin 쪽 명령 스레드는 closed 를 받는다
    let a2 = agent.clone();
    assert!(tokio::task::spawn_blocking(move || a2.stop(Duration::from_secs(10))).await.unwrap());
    assert!(!agent.is_enabled());
    assert!(wait_until(3.0, || phone.seen().ops.iter().any(|v| v["op"] == "closed")).await);
    assert!(!agent.status().enabled);
    drop(phone);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kick_from_notification_and_restart() {
    let port = 47862;
    let agent = start_agent(port);
    let phone = FakePhone::start(agent.clone());
    assert!(wait_until(10.0, || agent.status().listening).await);

    // 시청자 하나가 붙어 있는 동안 알림의 [모두 끊기]
    let url = format!("ws://127.0.0.1:{port}/ws");
    let viewer = tokio::spawn(testclient::run(Options { url: url.clone(), seconds: 8.0, name: "kick-me".into(), ..Default::default() }));
    assert!(wait_until(8.0, || agent.status().sessions.len() == 1).await, "세션이 보이지 않음");
    assert_eq!(agent.status().sessions[0].client.name, "kick-me");
    agent.push_event_json(r#"{"ev":"kick","id":"*"}"#).unwrap();
    let rep = viewer.await.unwrap().unwrap();
    assert!(rep.kicked.is_some(), "끊기지 않음: {rep:#?}");
    assert!(wait_until(3.0, || agent.status().sessions.is_empty()).await);

    // 끄고 다시 켜도 같은 포트로 동작 (Kotlin 서비스 재시작)
    let a2 = agent.clone();
    assert!(tokio::task::spawn_blocking(move || a2.stop(Duration::from_secs(10))).await.unwrap());
    agent.start(StartConfig { port, name: Some("fake-phone".into()), ..Default::default() }).unwrap();
    assert!(wait_until(10.0, || agent.status().listening).await, "다시 켠 뒤 포트: {:?}", agent.status());
    let rep = testclient::run(Options { url, seconds: 1.5, ..Default::default() }).await.unwrap();
    assert!(rep.ok(), "{rep:#?}");
    let a2 = agent.clone();
    assert!(tokio::task::spawn_blocking(move || a2.stop(Duration::from_secs(10))).await.unwrap());
    drop(phone);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn port_in_use_is_reported() {
    let port = 47863;
    let _hold = std::net::TcpListener::bind(("0.0.0.0", port)).unwrap();
    let agent = Arc::new(Agent::new());
    agent.start(StartConfig { port, ..Default::default() }).unwrap();
    assert!(wait_until(5.0, || agent.status().error.is_some()).await);
    let st = agent.status();
    assert!(st.error.as_deref().unwrap().contains("47863"), "{st:?}");
    assert!(!st.listening);
    assert!(st.enabled, "오류여도 다시 시도하며 켜져 있음");
    let a2 = agent.clone();
    assert!(tokio::task::spawn_blocking(move || a2.stop(Duration::from_secs(5))).await.unwrap());
}
