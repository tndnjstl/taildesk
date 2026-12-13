//! 무중단 운영 대비 시험: 접속·끊기 수백 회 반복 후 세션 0, StopStream, 태스크·메모리 증가 없음.
//!
//! - 시그널링만 하고 끊기 360회 (bye / 갑자기 끊기 / hello 없이 끊기 / 잘못된 answer) — 10개씩 동시
//! - WebRTC 끝까지 연결 후 끊기 40회 — 4개씩 동시
//! - hello 후 answer 를 안 보내는 클라 → 30초 연결 제한으로 정리되는지
//! - (유닉스) testclient 프로세스를 SIGSTOP 으로 얼려서(폰 잠자기 흉내) 정리되는지.
//!   얼린 동안 세션 목록 갱신이 쏟아지면 control 채널 보내기가 막힌다 → 세션 루프는 막히지 않고
//!   control 막힘(10초)·ICE 끊김(5+10초)·WebSocket 무응답(45초) 중 먼저 오는 것으로 정리되어야 한다.

mod common;

use std::time::{Duration, Instant};

use common::{wait_until, Agent};
use futures::{SinkExt, StreamExt};
use taildesk_agent_core::testclient::{self, Options};
use tokio_tungstenite::tungstenite::Message;

fn rss_kb() -> Option<u64> {
    let out = std::process::Command::new("ps").args(["-o", "rss=", "-p", &std::process::id().to_string()]).output().ok()?;
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

async fn next_text(ws: &mut (impl StreamExt<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin)) -> Option<serde_json::Value> {
    loop {
        match tokio::time::timeout(Duration::from_secs(10), ws.next()).await.ok()?? {
            Ok(Message::Text(t)) => return serde_json::from_str(t.as_str()).ok(),
            Ok(Message::Close(_)) | Err(_) => return None,
            _ => continue,
        }
    }
}

/// 시그널링만 하고 끊기. mode: 0 bye, 1 갑자기 끊기, 2 hello 없이 끊기, 3 잘못된 answer
async fn ws_cycle(url: String, mode: u32) {
    let (ws, _) = tokio_tungstenite::connect_async(url.as_str()).await.expect("ws 접속");
    let (mut tx, mut rx) = ws.split();
    if mode == 2 {
        return; // 소켓을 그냥 버림
    }
    tx.send(Message::Text(r#"{"t":"hello","client":{"name":"stress","platform":"cli","app":"stress"},"version":1}"#.into())).await.unwrap();
    let welcome = next_text(&mut rx).await.expect("welcome");
    assert_eq!(welcome["t"], "welcome");
    let offer = next_text(&mut rx).await.expect("offer");
    assert_eq!(offer["t"], "offer");
    match mode {
        0 => {
            let _ = tx.send(Message::Text(r#"{"t":"bye"}"#.into())).await;
            let _ = tx.close().await;
        }
        1 => {} // 버림 (close 프레임 없이)
        _ => {
            let _ = tx.send(Message::Text(r#"{"t":"answer","sdp":"이건 SDP 가 아님"}"#.into())).await;
            loop {
                match next_text(&mut rx).await {
                    Some(v) if v["t"] == "error" => break,
                    Some(_) => continue,
                    None => panic!("잘못된 answer 에 error 를 받지 못함"),
                }
            }
        }
    }
}

/// hello 만 보내고 answer 를 안 보냄 → 서버가 정리하기까지 걸린 시간
async fn silent_client(url: String) -> (Duration, Option<String>) {
    let (ws, _) = tokio_tungstenite::connect_async(url.as_str()).await.unwrap();
    let (mut tx, mut rx) = ws.split();
    tx.send(Message::Text(r#"{"t":"hello","client":{"name":"silent"},"version":1}"#.into())).await.unwrap();
    let t0 = Instant::now();
    let mut err = None;
    while let Ok(Some(m)) = tokio::time::timeout(Duration::from_secs(60), rx.next()).await {
        match m {
            Ok(Message::Text(t)) => {
                let v: serde_json::Value = serde_json::from_str(t.as_str()).unwrap();
                if v["t"] == "error" {
                    err = v["message"].as_str().map(str::to_string);
                }
            }
            Ok(Message::Close(_)) | Err(_) => break,
            _ => {}
        }
    }
    (t0.elapsed(), err)
}

async fn settle(agent: &Agent) {
    let probe = agent.probe.clone();
    for _ in 0..200 {
        let n = agent.json("/api/sessions").await.as_array().unwrap().len();
        let st = probe.stats();
        if n == 0 && !st.streaming && st.banner.is_empty() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("세션이 정리되지 않음: {}", agent.json("/api/sessions").await);
}

#[cfg(unix)]
fn testclient_exe() -> Option<std::path::PathBuf> {
    if let Some(p) = std::env::var_os("TAILDESK_TESTCLIENT_EXE") {
        return Some(p.into());
    }
    // 시험 바이너리 위치에서 위로 올라가며 examples/testclient 찾기 (cargo 빌드 폴더 구조가 바뀌어도 되게)
    let exe = std::env::current_exe().ok()?;
    exe.ancestors().map(|a| a.join("examples").join("testclient")).find(|p| p.is_file())
}

/// 이 프로세스가 연 UDP 소켓 수 (lsof 없으면 None)
fn udp_sockets() -> Option<usize> {
    let out = std::process::Command::new("lsof").args(["-n", "-P", "-a", "-p", &std::process::id().to_string(), "-i", "UDP"]).output().ok()?;
    if !out.status.success() && out.stdout.is_empty() {
        return Some(0);
    }
    Some(String::from_utf8_lossy(&out.stdout).lines().count().saturating_sub(1))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn connect_disconnect_hundreds() {
    common::init_log();
    let agent = Agent::start(false).await;
    let url = agent.ws();
    let metrics = tokio::runtime::Handle::current().metrics();

    // 준비 운동 (지연 초기화되는 것들)
    let r = testclient::run(Options { url: url.clone(), seconds: 10.0, stop_after_frames: Some(2), ..Default::default() }).await.unwrap();
    assert!(r.ok(), "{:?}", r.errors);
    for m in 0..4 {
        ws_cycle(url.clone(), m).await;
    }
    settle(&agent).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let base_tasks = metrics.num_alive_tasks();
    let base_rss = rss_kb();
    let base_udp = udp_sockets();
    println!("[기준] 살아 있는 태스크 {base_tasks}, UDP 소켓 {base_udp:?}, RSS {:?} KB", base_rss);

    let silent = tokio::spawn(silent_client(url.clone()));

    // (유닉스) 얼어붙은 클라이언트: 연결된 뒤 SIGSTOP
    #[cfg(unix)]
    let frozen = match testclient_exe() {
        Some(exe) => {
            let child = std::process::Command::new(exe)
                .args(["--url", &url, "--seconds", "120", "--name", "frozen"])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let pid = child.id();
            let probe = agent.probe.clone();
            assert!(wait_until(15.0, || probe.stats().streaming).await, "frozen 클라 연결");
            tokio::time::sleep(Duration::from_millis(500)).await;
            let _ = std::process::Command::new("kill").args(["-STOP", &pid.to_string()]).status();
            println!("[frozen] pid {pid} SIGSTOP");
            Some((child, Instant::now()))
        }
        None => {
            println!("[frozen] testclient 예제 바이너리가 없어 건너뜀");
            None
        }
    };

    // 시그널링만: 360회
    let t0 = Instant::now();
    let mut n = 0u32;
    for batch in 0..36u32 {
        let jobs: Vec<_> = (0..10u32).map(|i| tokio::spawn(ws_cycle(url.clone(), (batch + i) % 4))).collect();
        for j in jobs {
            j.await.unwrap();
            n += 1;
        }
    }
    println!("[시그널링] {n}회 {:.1}초", t0.elapsed().as_secs_f64());

    // WebRTC 끝까지: 40회
    let t0 = Instant::now();
    let mut frames = 0;
    let mut ok = 0;
    for _ in 0..10 {
        let jobs: Vec<_> = (0..4)
            .map(|i| tokio::spawn(testclient::run(Options { url: url.clone(), name: format!("cycle{i}"), seconds: 15.0, stop_after_frames: Some(1), ..Default::default() })))
            .collect();
        for j in jobs {
            let r = j.await.unwrap().unwrap();
            assert!(r.ok(), "{:?}", r.errors);
            frames += r.frames;
            ok += 1;
        }
    }
    println!("[WebRTC] {ok}회 성공 (프레임 합 {frames}) {:.1}초", t0.elapsed().as_secs_f64());

    // 얼어붙은 클라: ICE 끊김(5초) → disconnected 10초 또는 failed(15초) 로 정리
    #[cfg(unix)]
    if let Some((mut child, stopped_at)) = frozen {
        let ok = {
            let mut done = false;
            for _ in 0..400 {
                let s = agent.json("/api/sessions").await;
                if !s.as_array().unwrap().iter().any(|x| x["client"]["name"] == "frozen") {
                    done = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            done
        };
        println!("[frozen] 정리까지 {:.1}초", stopped_at.elapsed().as_secs_f64());
        let _ = child.kill();
        let _ = child.wait();
        assert!(ok, "얼어붙은 클라이언트 세션이 정리되지 않음");
        assert!(stopped_at.elapsed() < Duration::from_secs(40));
    }

    let (took, err) = silent.await.unwrap();
    println!("[silent] {:.1}초 뒤 정리: {:?}", took.as_secs_f64(), err);
    assert!(took >= Duration::from_secs(25) && took < Duration::from_secs(40), "연결 제한 시간 {took:?}");
    assert!(err.unwrap_or_default().contains("맺지 못했습니다"));

    // 결과: 세션 0, 송출 중지, 배너 비움
    settle(&agent).await;
    let st = agent.probe.stats();
    assert!(!st.streaming);
    assert_eq!(st.start_stream, st.stop_stream, "StartStream/StopStream 짝");
    println!("[testdesk] StartStream {} / StopStream {}, 배너 갱신 {}회", st.start_stream, st.stop_stream, st.banner_updates);
    let idle = st.frames_sent;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(agent.probe.stats().frames_sent, idle, "시청자 0명이면 인코딩 없음");

    // 태스크 수가 기준으로 돌아오는지 (webrtc 내부 타이머가 끝날 시간을 줌)
    let mut tasks = metrics.num_alive_tasks();
    for _ in 0..60 {
        if tasks <= base_tasks + 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        tasks = metrics.num_alive_tasks();
    }
    let rss = rss_kb();
    let udp = udp_sockets();
    println!("[결과] 살아 있는 태스크 {base_tasks} → {tasks}, UDP 소켓 {base_udp:?} → {udp:?}, RSS {:?} → {:?} KB", base_rss, rss);
    assert!(tasks <= base_tasks + 2, "태스크가 샘: {base_tasks} → {tasks}");
    if let (Some(a), Some(b)) = (base_udp, udp) {
        assert!(b <= a + 2, "UDP 소켓이 샘: {a} → {b}");
    }
    if let (Some(a), Some(b)) = (base_rss, rss) {
        // 디버그 빌드·할당기 캐시를 감안해 넉넉히. 400회 × 세션당 누수가 있으면 훨씬 커진다.
        assert!(b < a + 80 * 1024, "메모리 증가 과다: {a} → {b} KB");
    }
    agent.stop().await.unwrap();
}
