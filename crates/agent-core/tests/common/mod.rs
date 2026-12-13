//! 종단 시험 공용: testdesk 에이전트 띄우기, HTTP 도우미.
#![allow(dead_code)]

use std::time::Duration;

use taildesk_agent_core::{run, testdesk, AgentConfig};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

pub struct Agent {
    pub port: u16,
    pub probe: testdesk::Probe,
    stop: Option<oneshot::Sender<()>>,
    pub task: Option<JoinHandle<anyhow::Result<()>>>,
}

pub fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

pub fn init_log() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new(std::env::var("RUST_LOG").unwrap_or_else(|_| "warn,webrtc=off,webrtc_ice=off,webrtc_sctp=off,webrtc_dtls=off,webrtc_srtp=off,webrtc_data=off".into())))
        .with_test_writer()
        .try_init();
}

impl Agent {
    pub async fn start(allow_any_ip: bool) -> Agent {
        let port = free_port();
        let (link, probe) = testdesk::spawn_with_probe();
        let (tx, rx) = oneshot::channel::<()>();
        let cfg = AgentConfig { port, allow_any_ip, os_version: "test".into(), ..Default::default() };
        let task = tokio::spawn(run(cfg, link, async move {
            let _ = rx.await;
        }));
        let a = Agent { port, probe, stop: Some(tx), task: Some(task) };
        for _ in 0..200 {
            if a.get("/api/info").await.0 == 200 {
                // 화면 정보가 들어올 때까지
                let (_, _, b) = a.get("/api/info").await;
                let v: serde_json::Value = serde_json::from_slice(&b).unwrap();
                if v["displays"].as_array().map(|d| !d.is_empty()).unwrap_or(false) {
                    return a;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("에이전트가 뜨지 않음");
    }

    pub fn ws(&self) -> String {
        format!("ws://127.0.0.1:{}/ws", self.port)
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{}", self.port, path)
    }

    pub async fn get(&self, path: &str) -> (u16, Vec<(String, String)>, Vec<u8>) {
        http("GET", self.url(path), None).await
    }

    pub async fn post(&self, path: &str, body: &str) -> (u16, Vec<(String, String)>, Vec<u8>) {
        http("POST", self.url(path), Some(body.to_string())).await
    }

    pub async fn delete(&self, path: &str) -> (u16, Vec<(String, String)>, Vec<u8>) {
        http("DELETE", self.url(path), None).await
    }

    pub async fn json(&self, path: &str) -> serde_json::Value {
        let (code, _, b) = self.get(path).await;
        assert_eq!(code, 200, "{path}: {}", String::from_utf8_lossy(&b));
        serde_json::from_slice(&b).unwrap()
    }

    /// 종료 신호 → run 이 돌아올 때까지
    pub async fn stop(mut self) -> anyhow::Result<()> {
        let _ = self.stop.take().unwrap().send(());
        tokio::time::timeout(Duration::from_secs(15), self.task.take().unwrap()).await.expect("종료 시간 초과").expect("join")
    }
}

/// (상태 코드, 헤더, 본문)
pub async fn http(method: &str, url: String, body: Option<String>) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let method = method.to_string();
    tokio::task::spawn_blocking(move || {
        let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(20)).build();
        let req = agent.request(&method, &url);
        let res = match body {
            Some(b) => req.set("content-type", "application/json").send_string(&b),
            None => req.call(),
        };
        let resp = match res {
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

pub fn header<'a>(h: &'a [(String, String)], name: &str) -> Option<&'a str> {
    h.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

/// 조건이 참이 될 때까지 (최대 `secs` 초)
pub async fn wait_until(secs: f64, mut f: impl FnMut() -> bool) -> bool {
    let end = std::time::Instant::now() + Duration::from_secs_f64(secs);
    while std::time::Instant::now() < end {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    f()
}
