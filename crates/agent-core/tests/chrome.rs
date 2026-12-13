//! 진짜 크롬(headless) ↔ 에이전트 종단 시험. 크롬이 있어야 해서 기본은 건너뛴다.
//!
//! ```text
//! cargo test -p taildesk-agent-core --test chrome -- --ignored --nocapture
//! TAILDESK_CHROME=/path/to/chrome cargo test … (크롬 위치 직접 지정)
//! ```
//!
//! 크롬 158+ 는 DTLS ClientHello 의 supported_groups 맨 앞에 X25519MLKEM768(0x11ec)을 넣는다.
//! webrtc-dtls 0.11 원본은 그 값을 그대로 골라 "invalid named curve" 로 실패했다
//! (→ third_party/webrtc-dtls 패치). 브라우저 기본값 그대로(answer 의 a=setup:active = 크롬이 DTLS 클라이언트)
//! 붙어서 영상 프레임이 디코드되는지 확인한다.
//! (media) 소리도 켜서 Opus 트랙의 패킷·에너지가 들어오는지 본다 (`--mute-audio` 라 스피커로는 나오지 않음).

mod common;

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use common::{wait_until, Agent};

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

/// 크롬을 띄워 시험 페이지를 열고 `TAILDESK_RESULT {json}` 한 줄을 받아 온다.
fn run_chrome(chrome: &PathBuf, ws: &str, setup: &str) -> serde_json::Value {
    let page = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/chrome/viewer.html");
    let url = format!("file://{}?ws={ws}&setup={setup}", page.display());
    let profile = std::env::temp_dir().join(format!("taildesk-chrome-e2e-{}-{setup}", std::process::id()));
    let mut child = Command::new(chrome)
        .args([
            "--headless=new",
            "--disable-gpu",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-extensions",
            "--autoplay-policy=no-user-gesture-required",
            "--mute-audio",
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
                // 콘솔 로그 형식: … "TAILDESK_RESULT {...}", source: file://… (N)
                let json = rest.rsplit_once("\", source:").map(|(a, _)| a).unwrap_or(rest).trim_end_matches('"');
                let _ = tx.send(json.replace("\\\"", "\""));
            }
        }
    });
    let got = rx.recv_timeout(Duration::from_secs(40));
    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&profile);
    let json = got.expect("크롬에서 결과가 오지 않음 (40초)");
    serde_json::from_str(&json).unwrap_or_else(|e| panic!("결과 해석 실패: {e}: {json}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "크롬 필요: cargo test --test chrome -- --ignored"]
async fn chrome_default_setup_active() {
    common::init_log();
    let Some(chrome) = find_chrome() else {
        println!("크롬을 찾지 못해 건너뜀 (TAILDESK_CHROME 으로 지정 가능)");
        return;
    };
    let agent = Agent::start(false).await;
    for setup in ["active", "passive"] {
        let ws = agent.ws();
        let c = chrome.clone();
        let r = tokio::task::spawn_blocking(move || run_chrome(&c, &ws, setup)).await.unwrap();
        println!("[chrome {setup}] {r}");
        assert!(r["errors"].as_array().map(|e| e.is_empty()).unwrap_or(false), "{setup}: {r}");
        assert_eq!(r["setup"], setup, "answer 의 a=setup");
        assert_eq!(r["dtlsState"], "connected", "{setup}: {r}");
        if setup == "active" {
            // 크롬이 DTLS 클라이언트 = 에이전트가 서버로 ClientHello 를 받아야 함 (패치한 경로)
            assert_ne!(r["dtlsRole"], "server", "{r}");
        }
        assert!(r["framesDecoded"].as_u64().unwrap_or(0) >= 10, "{setup}: 디코드된 프레임 부족 {r}");
        assert_eq!((r["width"].as_u64(), r["height"].as_u64()), (Some(1280), Some(720)), "{r}");
        assert!(r["control"].as_u64().unwrap_or(0) > 0, "{setup}: control 메시지 없음 {r}");
        // (media) 소리: Opus 48k 스테레오 트랙, 패킷 수신, 사인파 에너지
        assert_eq!(r["audioTrack"], true, "{setup}: 소리 트랙 없음 {r}");
        assert_eq!(r["audioOn"], true, "{setup}: audio on 응답 {r}");
        assert_eq!(r["audioCodec"].as_str().map(|s| s.to_ascii_lowercase()).as_deref(), Some("audio/opus/48000/2"), "{r}");
        assert!(r["audioPackets"].as_u64().unwrap_or(0) >= 100, "{setup}: 소리 패킷 부족 {r}");
        assert!(r["audioEnergy"].as_f64().unwrap_or(0.0) > 0.0, "{setup}: 소리 에너지 0 {r}");
        assert_eq!(r["media"]["videoEncoder"], "openh264", "{r}");
        // 크롬이 bye 를 보내고 죽으면 세션이 정리된다
        assert!(
            wait_until(15.0, || !agent.probe.stats().streaming).await,
            "{setup}: 크롬 종료 뒤 송출이 멈추지 않음"
        );
    }
    agent.stop().await.unwrap();
}
