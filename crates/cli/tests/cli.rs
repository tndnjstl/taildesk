//! taildesk 바이너리 ↔ testdesk 에이전트 종단 시험.

use std::process::{Command, Output};
use std::time::Duration;

use base64::Engine;
use taildesk_agent_core::proto::InputEvent;
use taildesk_agent_core::{run, testdesk, AgentConfig};

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

struct Cli {
    port: u16,
}

impl Cli {
    async fn run(&self, args: &[&str]) -> (i32, String, String) {
        let port = self.port.to_string();
        let mut full = vec!["--host", "127.0.0.1", "--port", &port];
        full.extend_from_slice(args);
        let full: Vec<String> = full.iter().map(|s| s.to_string()).collect();
        let out: Output = tokio::task::spawn_blocking(move || Command::new(env!("CARGO_BIN_EXE_taildesk")).args(&full).env_remove("TAILDESK_HOST").output().unwrap()).await.unwrap();
        let (o, e) = (String::from_utf8_lossy(&out.stdout).to_string(), String::from_utf8_lossy(&out.stderr).to_string());
        println!("$ taildesk {}\n{o}{e}", args.join(" "));
        (out.status.code().unwrap_or(-1), o, e)
    }

    async fn ok(&self, args: &[&str]) -> String {
        let (code, o, e) = self.run(args).await;
        assert_eq!(code, 0, "taildesk {args:?} 실패: {e}");
        o
    }

    async fn fail(&self, args: &[&str]) -> String {
        let (code, _, e) = self.run(args).await;
        assert_eq!(code, 1, "taildesk {args:?} 는 실패해야 함");
        assert!(e.starts_with("오류: "), "{e}");
        e
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cli_end_to_end() {
    let port = free_port();
    let (link, probe) = testdesk::spawn_with_probe();
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let cfg = AgentConfig { port, os_version: "test".into(), ..Default::default() };
    let agent = tokio::spawn(run(cfg, link, async move {
        let _ = stop_rx.await;
    }));
    let cli = Cli { port };
    // 화면 정보가 들어올 때까지
    for _ in 0..100 {
        let (code, o, _) = cli.run(&["--json", "info"]).await;
        if code == 0 && o.contains("TEST-1") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // info
    let o = cli.ok(&["info"]).await;
    assert!(o.contains("TEST-1") && o.contains("1280x720") && o.contains("TEST-2"), "{o}");
    let v: serde_json::Value = serde_json::from_str(&cli.ok(&["info", "--json"]).await).unwrap();
    assert_eq!(v["displays"].as_array().unwrap().len(), 2);

    // shot
    let dir = std::env::temp_dir().join(format!("taildesk-cli-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let png = dir.join("s.png");
    let o = cli.ok(&["shot", "-o", png.to_str().unwrap()]).await;
    assert!(o.contains("1280x720"), "{o}");
    assert_eq!(&std::fs::read(&png).unwrap()[..4], b"\x89PNG");
    let jpg = dir.join("s.jpg");
    let v: serde_json::Value = serde_json::from_str(&cli.ok(&["shot", "--jpeg", "--quality", "60", "--scale", "0.5", "--display", "1", "-o", jpg.to_str().unwrap(), "--json"]).await).unwrap();
    assert_eq!((v["imageWidth"].as_f64(), v["width"].as_f64(), v["display"].as_u64()), (Some(512.0), Some(1024.0), Some(1)), "{v}");
    assert_eq!(&std::fs::read(&jpg).unwrap()[..2], b"\xff\xd8");
    let b = cli.ok(&["shot", "--base64", "--scale", "0.25"]).await;
    let bytes = base64::engine::general_purpose::STANDARD.decode(b.trim()).unwrap();
    assert_eq!(&bytes[..4], b"\x89PNG");
    let _ = std::fs::remove_dir_all(&dir);

    // 조작
    let before = probe.stats().input_count;
    let o = cli.ok(&["click", "640", "360"]).await;
    assert!(o.contains("클릭 (640, 360)"), "{o}");
    let o = cli.ok(&["scroll", "-2"]).await;
    assert!(o.contains("위로 2칸"), "{o}");
    cli.ok(&["key", "ctrl+c", "enter"]).await;
    cli.ok(&["type", "안녕", "CLI"]).await;
    cli.ok(&["input", "--json", r#"[{"type":"move","x":10,"y":20}]"#]).await;
    let s = probe.stats();
    let evs: Vec<&InputEvent> = s.inputs.iter().map(|(_, e)| e).collect();
    assert!(s.input_count > before);
    assert!(evs.iter().any(|e| matches!(e, InputEvent::MouseMove { x, y } if (*x - 0.5).abs() < 1e-3 && (*y - 0.5).abs() < 1e-3)), "{evs:?}");
    assert!(evs.iter().any(|e| matches!(e, InputEvent::Wheel { dy, .. } if *dy < 0.0)), "{evs:?}");
    assert!(evs.iter().any(|e| matches!(e, InputEvent::KeyDown { c } if c == "ControlLeft")), "{evs:?}");
    assert!(evs.iter().any(|e| matches!(e, InputEvent::Text { s } if s == "안녕 CLI")), "{evs:?}");

    // 클립보드
    cli.ok(&["clip", "set", "클립", "보드"]).await;
    assert_eq!(cli.ok(&["clip", "get"]).await, "클립 보드");

    // 세션 (CLI 호출 = AI 세션)
    let o = cli.ok(&["sessions"]).await;
    assert!(o.contains("ai-127-0-0-1") && o.contains("taildesk CLI") && o.contains("AI"), "{o}");
    cli.ok(&["hosts"]).await;

    // 오류는 한국어 + 종료 코드 1
    assert!(cli.fail(&["key", "nope+x"]).await.contains("알 수 없는 키"));
    assert!(cli.fail(&["--display", "9", "click", "1", "1"]).await.contains("화면 9"));
    assert!(cli.fail(&["kick", "s-없음"]).await.contains("HTTP 404"));
    assert!(cli.fail(&["input", "{"]).await.contains("JSON"));
    assert!(cli.fail(&["--port", "1", "info"]).await.contains("연결할 수 없습니다"));

    // AI 세션 끊기 → 10분 차단
    let o = cli.ok(&["kick", "ai-127-0-0-1"]).await;
    assert!(o.contains("10분"), "{o}");
    assert!(cli.fail(&["shot", "--base64"]).await.contains("차단"));

    let _ = stop_tx.send(());
    tokio::time::timeout(Duration::from_secs(15), agent).await.unwrap().unwrap().unwrap();
}
