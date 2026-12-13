//! 진짜 크롬(headless) ↔ TailDesk 서버 경유 ↔ 에이전트. 크롬이 있어야 해서 기본은 건너뛴다.
//!
//! ```text
//! cargo test -p taildesk-server --test chrome_relay -- --ignored --nocapture
//! TAILDESK_CHROME=/path/to/chrome …                  크롬 위치 직접 지정
//! TAILDESK_TEST_SERVER=http://100.115.34.104:47900 …  같은 프로세스 서버 대신 실제 서버(han-ubuntu)로
//! TAILDESK_TEST_AGENT_PORT=47833 …                    실제 서버 모드에서 시험 에이전트 포트 (기본 47833)
//! ```
//!
//! 시그널링은 서버 경유(`/ws/{기기}`), ICE 는 서버의 `/api/ice` 로 두 번 붙는다:
//! 기본(all) 한 번, `iceTransportPolicy=relay`(TURN 릴레이만) 한 번. 영상 프레임이 디코드되는지,
//! relay 모드에서 고른 후보가 정말 relay 인지 확인한다.

use std::io::{BufRead, BufReader};
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use taildesk_agent_core::{testdesk, AgentConfig};
use taildesk_server::ServerConfig;
use tokio::sync::oneshot;

fn find_chrome() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("TAILDESK_CHROME") {
        return Some(PathBuf::from(p));
    }
    let cands: &[&str] = if cfg!(target_os = "macos") {
        &["/Applications/Google Chrome.app/Contents/MacOS/Google Chrome", "/Applications/Chromium.app/Contents/MacOS/Chromium"]
    } else if cfg!(windows) {
        &[r"C:\Program Files\Google\Chrome\Application\chrome.exe", r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe"]
    } else {
        &["/usr/bin/google-chrome", "/usr/bin/chromium", "/usr/bin/chromium-browser"]
    };
    cands.iter().map(PathBuf::from).find(|p| p.exists())
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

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

fn enc(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// 크롬으로 시험 페이지를 열고 `TAILDESK_RESULT {json}` 한 줄을 받아 온다.
fn run_chrome(chrome: &PathBuf, ws: &str, ice: &str, policy: &str) -> serde_json::Value {
    let page = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/chrome/relay.html");
    let url = format!("file://{}?ws={}&ice={}&policy={policy}", page.display(), enc(ws), enc(ice));
    let profile = std::env::temp_dir().join(format!("taildesk-chrome-relay-{}-{policy}", std::process::id()));
    let mut child = Command::new(chrome)
        .args([
            "--headless=new",
            "--disable-gpu",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-extensions",
            "--autoplay-policy=no-user-gesture-required",
            "--enable-logging=stderr",
            "--v=0",
        ])
        .arg(format!("--user-data-dir={}", profile.display()))
        .arg(&url)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("크롬 실행");
    let stderr = child.stderr.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if let Some(i) = line.find("TAILDESK_RESULT ") {
                let rest = &line[i + "TAILDESK_RESULT ".len()..];
                let json = rest.rsplit_once("\", source:").map(|(a, _)| a).unwrap_or(rest).trim_end_matches('"');
                let _ = tx.send(json.replace("\\\"", "\""));
            }
        }
    });
    let got = rx.recv_timeout(Duration::from_secs(45));
    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&profile);
    let json = got.expect("크롬에서 결과가 오지 않음 (45초)");
    serde_json::from_str(&json).unwrap_or_else(|e| panic!("결과 해석 실패: {e}: {json}"))
}

fn get_json(url: &str) -> Option<serde_json::Value> {
    ureq::get(url).timeout(Duration::from_secs(5)).call().ok()?.into_json().ok()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "크롬 필요: cargo test -p taildesk-server --test chrome_relay -- --ignored"]
async fn chrome_via_server_and_turn() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new(std::env::var("RUST_LOG").unwrap_or_else(|_| "warn,webrtc=off,webrtc_ice=off,webrtc_dtls=off,turn=off".into())))
        .with_test_writer()
        .try_init();
    let Some(chrome) = find_chrome() else {
        println!("크롬을 찾지 못해 건너뜀 (TAILDESK_CHROME 으로 지정 가능)");
        return;
    };

    // 서버: 실제 서버 또는 같은 프로세스(루프백)
    let remote = std::env::var("TAILDESK_TEST_SERVER").ok().filter(|s| !s.trim().is_empty());
    let mut local_server = None;
    let server = match &remote {
        Some(s) => s.trim_end_matches('/').to_string(),
        None => {
            let (port, turn_port) = (free_port(), free_turn_port());
            let data = std::env::temp_dir().join(format!("taildesk-chrome-relay-data-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&data);
            let cfg = ServerConfig {
                port,
                bind: vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
                data_dir: data.clone(),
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
            local_server = Some((tx, task, data));
            format!("http://127.0.0.1:{port}")
        }
    };

    // 에이전트 (서버에 등록)
    let port = match &remote {
        Some(_) => std::env::var("TAILDESK_TEST_AGENT_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(47833),
        None => free_port(),
    };
    let (link, _probe) = testdesk::spawn_with_probe();
    let (atx, arx) = oneshot::channel::<()>();
    let cfg = AgentConfig {
        port,
        name: Some("크롬 시험 PC".into()),
        tailscale_bin: if remote.is_some() { None } else { Some(PathBuf::from("/nonexistent/tailscale")) },
        os_version: "test".into(),
        server: Some(server.clone()),
        ..Default::default()
    };
    let agent = tokio::spawn(taildesk_agent_core::run(cfg, link, async move {
        let _ = arx.await;
    }));

    // 서버 목록에 이 에이전트가 붙을 때까지 → 기기 id
    let mut id = None;
    for _ in 0..100 {
        let s = server.clone();
        let list = tokio::task::spawn_blocking(move || get_json(&format!("{s}/api/devices"))).await.unwrap();
        id = list.and_then(|v| {
            v["devices"].as_array()?.iter().find(|d| d["port"].as_u64() == Some(port as u64) && d["registered"].as_bool() == Some(true)).and_then(|d| d["id"].as_str().map(String::from))
        });
        if id.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let id = id.expect("에이전트가 서버에 등록되지 않음");
    let ws = format!("{}/ws/{}", server.replacen("http", "ws", 1), enc(&id));
    println!("[서버 {server}] 기기 {id} → {ws}");

    for policy in ["all", "relay"] {
        let (c, w, s) = (chrome.clone(), ws.clone(), server.clone());
        let r = tokio::task::spawn_blocking(move || run_chrome(&c, &w, &s, policy)).await.unwrap();
        println!("[chrome {policy}] {r}");
        assert!(r["errors"].as_array().map(|e| e.is_empty()).unwrap_or(false), "{policy}: {r}");
        assert_eq!(r["welcome"], true, "{policy}: 서버 경유 welcome");
        assert!(r["iceServers"].as_u64().unwrap_or(0) >= 1, "{policy}: /api/ice");
        assert_eq!(r["dtlsState"], "connected", "{policy}: {r}");
        assert!(r["framesDecoded"].as_u64().unwrap_or(0) >= 10, "{policy}: 디코드된 프레임 부족 {r}");
        assert!(r["control"].as_u64().unwrap_or(0) > 0, "{policy}: control 없음 {r}");
        if policy == "relay" {
            assert_eq!(r["localType"], "relay", "TURN 릴레이로 붙어야 함: {r}");
        }
    }

    let _ = atx.send(());
    let _ = tokio::time::timeout(Duration::from_secs(15), agent).await;
    if let Some((tx, task, data)) = local_server {
        let _ = tx.send(());
        let _ = tokio::time::timeout(Duration::from_secs(15), task).await;
        let _ = std::fs::remove_dir_all(&data);
    }
}
