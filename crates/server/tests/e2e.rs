//! 서버 종단 시험 (같은 프로세스, 루프백): taildesk-server + testdesk 에이전트(서버 연결) + 시험 클라이언트(webrtc-rs).
//!
//! 등록·기기 목록, 서버 경유 시그널링으로 영상 받기, TURN 강제(relay 후보만)로 영상 받기, 접속 기록(경유 표시·끝 시각),
//! 서버에서 세션 끊기, 서버 재시작(기록 유지·에이전트 재연결), 서버가 없어도 직접 접속, `/download/` 를 확인한다.

use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::time::Duration;

use taildesk_agent_core::proto::server::{DevicesResponse, HistoryResponse, IceConfig, ServerInfo};
use taildesk_agent_core::testclient::{self, Options};
use taildesk_agent_core::{testdesk, AgentConfig};
use taildesk_server::ServerConfig;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

fn init_log() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new(
            std::env::var("RUST_LOG").unwrap_or_else(|_| "warn,webrtc=off,webrtc_ice=off,webrtc_sctp=off,webrtc_dtls=off,webrtc_srtp=off,webrtc_data=off,turn=off".into()),
        ))
        .with_test_writer()
        .try_init();
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// TCP·UDP 둘 다 비어 있는 포트 (TURN)
fn free_turn_port() -> u16 {
    for _ in 0..50 {
        let t = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let p = t.local_addr().unwrap().port();
        if std::net::UdpSocket::bind(("127.0.0.1", p)).is_ok() {
            return p;
        }
    }
    panic!("빈 포트 없음");
}

fn tmp_dir(tag: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("taildesk-server-e2e-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

struct Server {
    port: u16,
    stop: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<anyhow::Result<()>>>,
}

impl Server {
    async fn start(port: u16, turn_port: u16, data: PathBuf) -> Server {
        let cfg = ServerConfig {
            port,
            bind: vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
            data_dir: data,
            tailscale_bin: Some(PathBuf::from("/nonexistent/tailscale")),
            turn_port,
            turn_host: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
            relay_ports: None,
            name: Some("시험서버".into()),
            allow_any_ip: false,
            probe_agents: false,
        };
        let (tx, rx) = oneshot::channel::<()>();
        let task = tokio::spawn(taildesk_server::run(cfg, async move {
            let _ = rx.await;
        }));
        let s = Server { port, stop: Some(tx), task: Some(task) };
        for _ in 0..200 {
            if s.get("/api/info").await.0 == 200 {
                return s;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("서버가 뜨지 않음");
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{}", self.port, path)
    }

    fn base(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn relay_ws(&self, device: &str) -> String {
        format!("ws://127.0.0.1:{}/ws/{}", self.port, device.replace(':', "%3A"))
    }

    async fn get(&self, path: &str) -> (u16, Vec<(String, String)>, Vec<u8>) {
        http("GET", self.url(path)).await
    }

    async fn json<T: serde::de::DeserializeOwned>(&self, path: &str) -> T {
        let (code, _, b) = self.get(path).await;
        assert_eq!(code, 200, "{path}: {}", String::from_utf8_lossy(&b));
        serde_json::from_slice(&b).unwrap_or_else(|e| panic!("{path}: {e}: {}", String::from_utf8_lossy(&b)))
    }

    async fn stop(mut self) {
        let _ = self.stop.take().unwrap().send(());
        tokio::time::timeout(Duration::from_secs(15), self.task.take().unwrap()).await.expect("서버 종료 시간 초과").unwrap().unwrap();
    }
}

struct Agent {
    port: u16,
    stop: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<anyhow::Result<()>>>,
}

impl Agent {
    async fn start(server: Option<String>) -> Agent {
        let port = free_port();
        let (link, _probe) = testdesk::spawn_with_probe();
        let (tx, rx) = oneshot::channel::<()>();
        let cfg = AgentConfig {
            port,
            name: Some("시험PC".into()),
            tailscale_bin: Some(PathBuf::from("/nonexistent/tailscale")),
            os_version: "test".into(),
            server,
            ..Default::default()
        };
        let task = tokio::spawn(taildesk_agent_core::run(cfg, link, async move {
            let _ = rx.await;
        }));
        let a = Agent { port, stop: Some(tx), task: Some(task) };
        for _ in 0..200 {
            let (code, _, b) = http("GET", format!("http://127.0.0.1:{port}/api/info")).await;
            if code == 200 {
                let v: serde_json::Value = serde_json::from_slice(&b).unwrap();
                if v["displays"].as_array().map(|d| !d.is_empty()).unwrap_or(false) {
                    return a;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("에이전트가 뜨지 않음");
    }

    fn id(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }

    fn ws(&self) -> String {
        format!("ws://127.0.0.1:{}/ws", self.port)
    }

    async fn sessions(&self) -> Vec<serde_json::Value> {
        let (_, _, b) = http("GET", format!("http://127.0.0.1:{}/api/sessions", self.port)).await;
        serde_json::from_slice::<Vec<serde_json::Value>>(&b).unwrap_or_default()
    }

    async fn stop(mut self) {
        let _ = self.stop.take().unwrap().send(());
        tokio::time::timeout(Duration::from_secs(15), self.task.take().unwrap()).await.expect("에이전트 종료 시간 초과").unwrap().unwrap();
    }
}

/// (상태 코드, 헤더, 본문)
async fn http(method: &str, url: String) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let method = method.to_string();
    tokio::task::spawn_blocking(move || {
        let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(20)).build();
        let resp = match agent.request(&method, &url).call() {
            Ok(r) => r,
            Err(ureq::Error::Status(_, r)) => r,
            Err(e) => return (0, vec![], e.to_string().into_bytes()),
        };
        let code = resp.status();
        let headers = resp.headers_names().into_iter().map(|n| (n.clone(), resp.header(&n).unwrap_or("").to_string())).collect();
        let mut buf = Vec::new();
        let _ = std::io::Read::read_to_end(&mut resp.into_reader(), &mut buf);
        (code, headers, buf)
    })
    .await
    .unwrap()
}

fn header<'a>(h: &'a [(String, String)], name: &str) -> Option<&'a str> {
    h.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

fn opts(url: &str, name: &str, seconds: f64) -> Options {
    Options { url: url.into(), name: name.into(), seconds, ..Default::default() }
}

/// 조건이 참이 될 때까지 (최대 `secs` 초)
macro_rules! wait_for {
    ($secs:expr, $cond:expr) => {{
        let end = std::time::Instant::now() + Duration::from_secs_f64($secs);
        loop {
            if $cond {
                break true;
            }
            if std::time::Instant::now() > end {
                break false;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }};
}

async fn device(s: &Server, id: &str) -> Option<taildesk_agent_core::proto::server::DeviceInfo> {
    s.json::<DevicesResponse>("/api/devices").await.devices.into_iter().find(|d| d.id == id)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn server_end_to_end() {
    init_log();
    let data = tmp_dir("main");
    let (sport, tport) = (free_port(), free_turn_port());
    let server = Server::start(sport, tport, data.clone()).await;

    // ── 0. 서버 정보·TURN 자격 ──
    let info: ServerInfo = server.json("/api/info").await;
    assert_eq!(info.kind, "taildesk-server");
    assert_eq!(info.name, "시험서버");
    assert!(info.turn);
    let ice: IceConfig = server.json("/api/ice").await;
    assert_eq!(ice.ice_servers.len(), 1);
    let urls = &ice.ice_servers[0].urls;
    assert!(urls.contains(&format!("turn:127.0.0.1:{tport}?transport=udp")), "{urls:?}");
    assert!(urls.contains(&format!("turn:127.0.0.1:{tport}?transport=tcp")), "{urls:?}");
    assert!(ice.expires > taildesk_agent_core::proto::now_ms() + 3600_000);
    assert!(data.join("turn-secret").is_file(), "TURN 비밀키는 데이터 폴더에");
    assert_eq!(server.get("/api/nothing").await.0, 404);

    // ── 1. 에이전트 등록 → 기기 목록 ──
    let agent = Agent::start(Some(server.base())).await;
    let id = agent.id();
    assert!(wait_for!(10.0, device(&server, &id).await.map(|d| d.online && d.registered).unwrap_or(false)), "에이전트가 서버에 등록되어야 함");
    let d = device(&server, &id).await.unwrap();
    assert_eq!(d.name, "시험PC");
    assert_eq!(d.port, agent.port);
    assert_eq!(d.taildesk.as_ref().unwrap().name, "시험PC");
    assert_eq!(server.json::<ServerInfo>("/api/info").await.agents, 1);

    // ── 2. 서버 경유 시그널링으로 영상 ──
    let r = testclient::run(opts(&server.relay_ws(&id), "경유", 3.0)).await.unwrap();
    println!("[경유] 프레임 {} 키프레임 {} 연결 {:?}ms 후보 {:?}", r.frames, r.keyframes, r.connect_ms, r.local_candidates);
    assert!(r.ok(), "{:?}", r.errors);
    assert!(r.frames >= 3 && r.keyframes >= 1, "프레임 {}", r.frames);
    assert_eq!(r.you.as_ref().unwrap().device, "시험서버(서버)", "서버가 확인한 접속자 이름이 에이전트로 전달");
    // 이름(+포트)으로도
    let r = testclient::run(Options { stop_after_frames: Some(2), ..opts(&server.relay_ws(&format!("시험PC:{}", agent.port)).replace("시험PC", "%EC%8B%9C%ED%97%98PC"), "이름", 3.0) }).await.unwrap();
    assert!(r.ok() && r.frames >= 2, "이름으로 찾기: {:?}", r.errors);
    // 없는 기기
    let r = testclient::run(opts(&server.relay_ws("없는기기"), "없음", 1.0)).await;
    assert!(r.map(|r| !r.connected).unwrap_or(true), "없는 기기는 연결되면 안 됨");

    // ── 3. TURN 강제 (relay 후보만) — 서버 경유·직접 시그널링 둘 다 ──
    for (tag, url) in [("TURN+경유", server.relay_ws(&id)), ("TURN+직접", agent.ws())] {
        let r = testclient::run(Options { ice_servers: ice.ice_servers.clone(), relay_only: true, ..opts(&url, tag, 3.0) }).await.unwrap();
        println!("[{tag}] 프레임 {} 키프레임 {} 연결 {:?}ms 후보 {:?}", r.frames, r.keyframes, r.connect_ms, r.local_candidates);
        assert!(r.ok(), "{tag}: {:?}", r.errors);
        assert!(r.frames >= 3, "{tag}: 프레임 {}", r.frames);
        assert!(!r.local_candidates.is_empty() && r.local_candidates.iter().all(|c| c == "relay"), "{tag}: {:?}", r.local_candidates);
    }

    // ── 4. 접속 기록 ──
    assert!(
        wait_for!(5.0, {
            let h: HistoryResponse = server.json("/api/history").await;
            h.entries.iter().filter(|e| e.device_id == id).count() >= 4 && h.entries.iter().all(|e| e.end.is_some() && !e.active)
        }),
        "세션 끝이 기록되어야 함: {:?}",
        server.json::<HistoryResponse>("/api/history").await.entries
    );
    let h: HistoryResponse = server.json(&format!("/api/history?device={}", id.replace(':', "%3A"))).await;
    assert!(h.entries.iter().all(|e| e.device_id == id && e.device == "시험PC"));
    assert!(h.entries.iter().any(|e| e.relayed), "경유 세션 표시");
    assert!(h.entries.iter().any(|e| !e.relayed), "직접 세션 표시");
    assert!(h.entries.windows(2).all(|w| w[0].start >= w[1].start), "최근 것부터");
    assert_eq!(server.json::<HistoryResponse>("/api/history?limit=1").await.entries.len(), 1);
    let before = h.total;

    // ── 5. 서버에서 세션 끊기 ──
    let c = tokio::spawn(testclient::run(opts(&server.relay_ws(&id), "끊길 시청자", 10.0)));
    assert!(wait_for!(8.0, !agent.sessions().await.is_empty()), "세션이 생겨야 함");
    let sid = agent.sessions().await[0]["id"].as_str().unwrap().to_string();
    assert!(wait_for!(3.0, server.json::<HistoryResponse>("/api/history").await.entries.iter().any(|e| e.session_id == sid && e.active)), "진행 중 표시");
    let (code, _, b) = http("DELETE", server.url(&format!("/api/devices/{}/sessions/{sid}", id.replace(':', "%3A")))).await;
    assert_eq!(code, 200, "{}", String::from_utf8_lossy(&b));
    let r = c.await.unwrap().unwrap();
    let reason = r.kicked.clone().unwrap_or_default();
    assert!(reason.contains("서버 경유"), "끊긴 이유: {reason:?}");
    let (code, _, _) = http("DELETE", server.url(&format!("/api/devices/{}/sessions/nope", id.replace(':', "%3A")))).await;
    assert_eq!(code, 404, "없는 세션");

    // ── 6. 서버 재시작: 기록 유지, 그동안 직접 접속, 에이전트 재연결 ──
    server.stop().await;
    let r = testclient::run(Options { stop_after_frames: Some(3), ..opts(&agent.ws(), "서버 없음", 3.0) }).await.unwrap();
    assert!(r.ok() && r.frames >= 3, "서버가 없어도 직접 접속: {:?}", r.errors);
    let server = Server::start(sport, tport, data.clone()).await;
    let d = device(&server, &id).await.expect("기기 기록 유지");
    assert_eq!(d.name, "시험PC");
    assert!(server.json::<HistoryResponse>("/api/history").await.total > before, "접속 기록 유지");
    assert!(wait_for!(20.0, device(&server, &id).await.map(|d| d.online && d.registered).unwrap_or(false)), "에이전트가 다시 붙어야 함");
    let ice2: IceConfig = server.json("/api/ice").await;
    assert_eq!(ice2.ice_servers[0].urls, ice.ice_servers[0].urls);
    let r = testclient::run(Options { ice_servers: ice2.ice_servers.clone(), relay_only: true, stop_after_frames: Some(3), ..opts(&server.relay_ws(&id), "재시작 후", 4.0) }).await.unwrap();
    assert!(r.ok() && r.frames >= 3, "재시작 후 TURN·경유: {:?}", r.errors);
    // 직접 세션도 서버 기록에 (에이전트가 보고)
    assert!(wait_for!(5.0, server.json::<HistoryResponse>("/api/history").await.entries.iter().any(|e| e.from_device == "이 PC" && !e.relayed)), "직접 세션 보고");

    // ── 7. 에이전트 종료 → 오프라인 ──
    agent.stop().await;
    assert!(wait_for!(5.0, device(&server, &id).await.map(|d| !d.online).unwrap_or(true)), "에이전트가 내려가면 오프라인");
    assert!(server.json::<HistoryResponse>("/api/history").await.entries.iter().all(|e| !e.active), "진행 중 세션 없음");

    // ── 8. 설치 파일 ──
    std::fs::write(data.join("download/TailDesk.apk"), vec![7u8; 100_000]).unwrap();
    std::fs::write(data.join("download/.secret"), b"x").unwrap();
    let (code, h, b) = server.get("/download/").await;
    assert_eq!(code, 200);
    assert!(header(&h, "content-type").unwrap().starts_with("text/html"));
    let page = String::from_utf8_lossy(&b);
    assert!(page.contains("TailDesk.apk") && !page.contains(".secret"), "{page}");
    let (code, h, b) = server.get("/download/TailDesk.apk").await;
    assert_eq!(code, 200);
    assert_eq!(header(&h, "content-type"), Some("application/vnd.android.package-archive"));
    assert_eq!(b.len(), 100_000);
    for bad in ["/download/.secret", "/download/..%2Fturn-secret", "/download/%2E%2E%2Fdevices.json"] {
        let code = server.get(bad).await.0;
        assert!(matches!(code, 400 | 404), "{bad}: {code}");
    }
    assert_eq!(server.get("/download/nope.exe").await.0, 404);

    server.stop().await;
    let _ = std::fs::remove_dir_all(&data);
}
