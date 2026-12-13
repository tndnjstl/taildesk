//! 테일넷 주소로 접속 (allow_any_ip 끔). 이 PC 가 테일넷에 없으면 건너뛴다.
//!
//! - 테일넷 IP(100.x)로 WebSocket+WebRTC → 프레임 수신, 세션의 기기 이름은 whois 결과("이 PC" 아님)
//! - LAN IP(예: 172.30.x)로 HTTP → 403

mod common;

use std::net::{IpAddr, UdpSocket};

use common::{http, Agent};
use taildesk_agent_core::proto::net::is_tailnet;
use taildesk_agent_core::testclient::{self, Options};

/// 이 목적지로 나갈 때 쓰는 내 주소 (패킷은 보내지 않음)
fn local_ip_towards(dst: &str) -> Option<IpAddr> {
    let s = UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect(dst).ok()?;
    Some(s.local_addr().ok()?.ip())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tailnet_ip_allowed_lan_ip_rejected() {
    common::init_log();
    let Some(ts_ip) = local_ip_towards("100.100.100.100:53").filter(|ip| is_tailnet(*ip)) else {
        println!("테일넷 주소가 없어 건너뜀");
        return;
    };
    let agent = Agent::start(false).await;

    let url = format!("ws://{ts_ip}:{}/ws", agent.port);
    let r = testclient::run(Options { url: url.clone(), name: "tailnet".into(), seconds: 3.0, ..Default::default() }).await.unwrap();
    let you = r.you.clone().expect("welcome.you");
    println!("[테일넷 {ts_ip}] 프레임 {} 키프레임 {} 기기 {} ({}) 주소 {}", r.frames, r.keyframes, you.device, you.user, you.addr);
    assert!(r.ok(), "{:?}", r.errors);
    assert_eq!(you.addr, ts_ip.to_string());
    assert_ne!(you.device, "이 PC", "테일넷 주소는 whois 로 기기 이름을 찾아야 함");

    let (code, _, _) = http("GET", format!("http://{ts_ip}:{}/api/info", agent.port), None).await;
    assert_eq!(code, 200);

    match local_ip_towards("8.8.8.8:53").filter(|ip| !is_tailnet(*ip) && !ip.is_loopback()) {
        Some(lan) => {
            let (code, _, body) = http("GET", format!("http://{lan}:{}/api/info", agent.port), None).await;
            println!("[LAN {lan}] HTTP {code} {}", String::from_utf8_lossy(&body));
            assert_eq!(code, 403, "LAN 주소는 거부해야 함");
        }
        None => println!("LAN 주소가 없어 403 확인은 건너뜀"),
    }
    agent.stop().await.unwrap();
}
