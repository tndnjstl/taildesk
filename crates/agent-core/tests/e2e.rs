//! testagent ↔ testclient 종단 시험 (같은 프로세스).
//!
//! 영상 프레임·키프레임·해상도, control 메시지, 다중 접속(2개 동시), 입력 전달, kick(control/API),
//! AI 세션 표시·차단, 스크린샷·입력·클립보드 API, 종료 처리를 차례로 확인한다.

mod common;

use std::time::Duration;

use common::{header, wait_until, Agent};
use taildesk_agent_core::proto::InputEvent;
use taildesk_agent_core::testclient::{self, Options};

fn opts(url: &str, name: &str, seconds: f64) -> Options {
    Options { url: url.into(), name: name.into(), seconds, ..Default::default() }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn end_to_end() {
    common::init_log();
    let agent = Agent::start(false).await;
    let url = agent.ws();

    // ── 1. 시청자 2명 동시 접속 + 입력 ──
    let a = tokio::spawn(testclient::run(Options { input_test: true, ..opts(&url, "A", 6.0) }));
    tokio::time::sleep(Duration::from_millis(500)).await;
    let b = tokio::spawn(testclient::run(opts(&url, "B", 4.0)));
    let ra = a.await.unwrap().unwrap();
    let rb = b.await.unwrap().unwrap();
    for (n, r) in [("A", &ra), ("B", &rb)] {
        println!(
            "[{n}] 프레임 {} 키프레임 {} 깨짐 {} 해상도 {:?} 연결 {:?}ms 첫프레임 {:?}ms 손실 {} control {:?}",
            r.frames, r.keyframes, r.broken_frames, r.resolution, r.connect_ms, r.first_frame_ms, r.lost_packets, r.control_counts
        );
        assert!(r.ok(), "{n}: {:?}", r.errors);
        assert!(r.frames >= 3, "{n}: 프레임 {}", r.frames);
        assert!(r.keyframes >= 1, "{n}: 키프레임 없음");
        assert_eq!(r.resolution, Some((1280, 720)), "{n}");
        for k in ["displays", "sessions", "state", "quality", "viewOnly", "cursor", "cpos"] {
            assert!(r.has_control(k), "{n}: control {k} 없음 ({:?})", r.control_counts);
        }
        assert_eq!(r.you.as_ref().unwrap().device, "이 PC");
        assert!(r.kicked.is_none());
    }
    assert!(ra.has_control("pong"), "ping → pong");
    assert!(ra.max_viewers_seen >= 2 || rb.max_viewers_seen >= 2, "두 시청자가 동시에 보여야 함");
    assert!(ra.inputs_sent >= 20);

    let st = agent.probe.stats();
    let has = |f: &dyn Fn(&InputEvent) -> bool| st.inputs.iter().any(|(_, e)| f(e));
    assert!(has(&|e| matches!(e, InputEvent::KeyDown { c } if c == "KeyA")), "kd 전달");
    assert!(has(&|e| matches!(e, InputEvent::KeyUp { c } if c == "KeyA")), "ku 전달");
    assert!(has(&|e| matches!(e, InputEvent::Text { s } if s == "안녕 TailDesk")), "txt 전달");
    assert!(has(&|e| matches!(e, InputEvent::MouseDown { b: 0 })), "md 전달");
    assert!(has(&|e| matches!(e, InputEvent::Wheel { .. })), "wh 전달");
    assert!(has(&|e| matches!(e, InputEvent::ReleaseAll)), "세션 종료 시 rel");
    assert_eq!(st.start_stream, 1, "시청자 2명이어도 StartStream 은 한 번");
    println!("[testdesk] 보낸 프레임 {} (키프레임 {}), 키프레임 요청 {}", st.frames_sent, st.keyframes_sent, st.keyframe_requests);

    // 마지막 시청자가 나가면 StopStream, 세션 0, 배너 비움
    assert!(wait_until(5.0, || { let s = agent.probe.stats(); !s.streaming && s.stop_stream >= 1 && s.banner.is_empty() }).await, "StopStream·배너 정리");
    assert_eq!(agent.json("/api/sessions").await.as_array().unwrap().len(), 0);
    let frames_idle = agent.probe.stats().frames_sent;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(agent.probe.stats().frames_sent, frames_idle, "시청자 0명이면 인코딩 멈춤");

    // ── 2. 스크린샷·AI 세션·입력·클립보드 API ──
    let (code, h, png) = agent.get("/api/screenshot?scale=0.5").await;
    assert_eq!(code, 200);
    assert_eq!(&png[1..4], b"PNG");
    assert_eq!(header(&h, "content-type"), Some("image/png"));
    assert_eq!(header(&h, "x-taildesk-width"), Some("1280"));
    assert_eq!(header(&h, "x-taildesk-height"), Some("720"));
    assert_eq!(header(&h, "x-taildesk-image-width"), Some("640"));
    assert_eq!(header(&h, "x-taildesk-image-height"), Some("360"));
    assert_eq!(header(&h, "x-taildesk-scale"), Some("0.5"));
    assert_eq!(header(&h, "access-control-allow-origin"), Some("*"));
    let (code, h, jpg) = agent.get("/api/screenshot?display=1&format=jpeg&quality=60").await;
    assert_eq!(code, 200);
    assert_eq!(&jpg[..2], &[0xFF, 0xD8]);
    assert_eq!(header(&h, "x-taildesk-width"), Some("1024"));
    assert_eq!(header(&h, "x-taildesk-display"), Some("1"));
    let (code, _, body) = agent.get("/api/screenshot?display=9").await;
    assert_eq!(code, 400, "{}", String::from_utf8_lossy(&body));

    let sessions = agent.json("/api/sessions").await;
    let ai = sessions.as_array().unwrap().iter().find(|s| s["kind"] == "ai").expect("AI 세션 표시");
    assert_eq!(ai["id"], "ai-127-0-0-1");
    assert!(wait_until(2.0, || agent.probe.stats().banner.iter().any(|s| s.id == "ai-127-0-0-1")).await, "배너에 AI 세션");

    let before = agent.probe.stats().inputs.len();
    let (code, _, body) = agent
        .post("/api/input", r#"{"scale":0.5,"actions":[{"type":"click","x":320,"y":180},{"type":"key","combo":"ctrl+c"},{"type":"type","text":"hi"}]}"#)
        .await;
    assert_eq!(code, 200, "{}", String::from_utf8_lossy(&body));
    // API 는 명령을 데스크톱 채널에 넣고 바로 답한다 → 가짜 데스크톱이 8개를 다 받을 때까지 기다림 (부하가 크면 늦게 닿는다)
    wait_until(3.0, || agent.probe.stats().inputs.len() >= before + 8).await;
    let st = agent.probe.stats();
    let new: Vec<&InputEvent> = st.inputs[before..].iter().map(|(_, e)| e).collect();
    assert_eq!(
        new,
        vec![
            &InputEvent::MouseMove { x: 0.5, y: 0.5 },
            &InputEvent::MouseDown { b: 0 },
            &InputEvent::MouseUp { b: 0 },
            &InputEvent::KeyDown { c: "ControlLeft".into() },
            &InputEvent::KeyDown { c: "KeyC".into() },
            &InputEvent::KeyUp { c: "KeyC".into() },
            &InputEvent::KeyUp { c: "ControlLeft".into() },
            &InputEvent::Text { s: "hi".into() },
        ]
    );
    let (code, _, body) = agent.post("/api/input", r#"{"actions":[{"type":"key","combo":"ctrl+없는키"}]}"#).await;
    assert_eq!(code, 400);
    assert!(String::from_utf8_lossy(&body).contains("알 수 없는 키"));

    let (code, _, _) = agent.post("/api/clipboard", r#"{"text":"클립 시험 ✓"}"#).await;
    assert_eq!(code, 200);
    assert_eq!(agent.json("/api/clipboard").await["text"], "클립 시험 ✓");

    // ── 3. kick: control 로 (B 가 A 를 끊음), API 로 (DELETE) ──
    let victim = tokio::spawn(testclient::run(opts(&url, "victim", 10.0)));
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let kicker = testclient::run(Options { kick_others: true, ..opts(&url, "kicker", 3.0) }).await.unwrap();
    let rv = victim.await.unwrap().unwrap();
    println!("[kick] victim 프레임 {} kicked={:?} 경과 {}ms", rv.frames, rv.kicked, rv.elapsed_ms);
    assert!(kicker.ok(), "{:?}", kicker.errors);
    let reason = rv.kicked.expect("victim 이 끊겨야 함");
    assert!(reason.contains("님이 연결을 끊었습니다"), "{reason}");
    assert!(rv.elapsed_ms < 9000);

    let c = tokio::spawn(testclient::run(opts(&url, "C", 10.0)));
    let mut cid = String::new();
    for _ in 0..100 {
        let s = agent.json("/api/sessions").await;
        if let Some(v) = s.as_array().unwrap().iter().find(|s| s["kind"] == "viewer") {
            cid = v["id"].as_str().unwrap().to_string();
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!cid.is_empty());
    tokio::time::sleep(Duration::from_millis(800)).await;
    let (code, _, _) = agent.delete(&format!("/api/sessions/{cid}")).await;
    assert_eq!(code, 200);
    let rc = c.await.unwrap().unwrap();
    assert!(rc.kicked.as_deref().unwrap_or("").contains("님이 연결을 끊었습니다"), "{:?}", rc.kicked);
    let (code, _, _) = agent.delete("/api/sessions/s-없는세션").await;
    assert_eq!(code, 404);

    // ── 4. AI 세션 끊기 → 그 주소 10분 차단 ──
    let (code, _, _) = agent.delete("/api/sessions/ai-127-0-0-1").await;
    assert_eq!(code, 200);
    let (code, _, body) = agent.get("/api/screenshot").await;
    assert_eq!(code, 403);
    assert!(String::from_utf8_lossy(&body).contains("차단"), "{}", String::from_utf8_lossy(&body));
    assert!(agent.json("/api/sessions").await.as_array().unwrap().iter().all(|s| s["kind"] != "ai"));

    // ── 5. 종료 ──
    assert!(wait_until(5.0, || !agent.probe.stats().streaming).await);
    let probe = agent.probe.clone();
    agent.stop().await.expect("run 정상 종료");
    assert!(wait_until(2.0, || probe.stats().shutdown).await, "플랫폼에 Shutdown 전달");
}

/// 종료 신호가 오면 연결된 시청자에게 kicked 를 보내고 돌아온다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_kicks_viewers() {
    common::init_log();
    let agent = Agent::start(false).await;
    let c = tokio::spawn(testclient::run(Options { stop_after_frames: None, ..opts(&agent.ws(), "D", 20.0) }));
    let probe = agent.probe.clone();
    assert!(wait_until(10.0, || probe.stats().streaming).await, "송출 시작");
    agent.stop().await.unwrap();
    let r = c.await.unwrap().unwrap();
    assert_eq!(r.kicked.as_deref(), Some("에이전트가 종료되었습니다"));
    assert!(wait_until(2.0, || probe.stats().shutdown).await, "플랫폼에 Shutdown 전달");
}

/// 접속 직후 클립보드 전달 + 정확히 64KiB(65536) 메시지로 파일 보내기.
/// (webrtc-rs 기본 수신 버퍼 65535 바이트였다면 채널이 닫혀 fileStatus 가 오지 않는다)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn clipboard_on_connect_and_64k_file_chunks() {
    common::init_log();
    let agent = Agent::start(false).await;
    let (code, _, _) = agent.post("/api/clipboard", r#"{"text":"접속 전 클립보드"}"#).await;
    assert_eq!(code, 200);

    let name = format!("e2e-64k-{}.bin", std::process::id());
    let data: Vec<u8> = (0..300_000u32).map(|i| (i * 7 + i / 251) as u8).collect();
    let send = testclient::SendFile { name: name.clone(), data: data.clone(), chunk: 65536, dir: None };
    let r = testclient::run(Options { send_file: Some(send), input_test: true, ..opts(&agent.ws(), "F", 5.0) }).await.unwrap();
    println!("[F] 프레임 {} 깨짐 {} control {:?}", r.frames, r.broken_frames, r.control_counts);
    assert!(r.ok(), "{:?}", r.errors);

    // 클립보드: control 의 clip 으로 한 번
    let clip = r.control.iter().find_map(|c| match c {
        taildesk_agent_core::proto::AgentControl::Clip { text } => Some(text.clone()),
        _ => None,
    });
    assert_eq!(clip.as_deref(), Some("접속 전 클립보드"));

    // 파일: fileStatus ok + 내용 일치, 그 뒤에도 control 이 살아 있음(pong)
    let status = r.control.iter().find_map(|c| match c {
        taildesk_agent_core::proto::AgentControl::FileStatus { ok, path, error, received, .. } => Some((*ok, path.clone(), error.clone(), *received)),
        _ => None,
    });
    let (ok, path, error, received) = status.expect("fileStatus 없음");
    assert!(ok, "파일 실패: {error:?}");
    assert_eq!(received, data.len() as u64);
    let path = path.expect("저장 경로");
    let saved = std::fs::read(&path).unwrap();
    let _ = std::fs::remove_file(&path);
    assert_eq!(saved, data, "저장된 내용이 다름");
    assert!(r.has_control("pong"), "control 채널이 살아 있어야 함 ({:?})", r.control_counts);
    // DesktopState.problems 가 그대로 전달됨 (testdesk 는 빈 목록)
    assert_eq!(agent.json("/api/info").await["state"]["problems"], serde_json::json!([]));
    agent.stop().await.unwrap();
}
