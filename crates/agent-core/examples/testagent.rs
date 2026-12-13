//! 가짜 데스크톱(testdesk)으로 에이전트 실행 — 웹 클라이언트·CLI·시험 클라이언트 개발용.
//!
//! ```text
//! cargo run -p taildesk-agent-core --example testagent                 # 포트 47810, 테일넷·루프백만
//! cargo run -p taildesk-agent-core --example testagent -- --any-ip     # 모든 주소 허용 (LAN 개발)
//! cargo run -p taildesk-agent-core --example testagent -- --port 47811 --name 테스트PC
//! ```
//! 기본 포트가 47810 인 까닭: 맥의 진짜 에이전트(47800)와 겹치지 않게.
//! 로그 수준은 `RUST_LOG` (기본 [`taildesk_agent_core::LOG_FILTER`]: info, webrtc 내부는 error).

use clap::Parser;
use taildesk_agent_core::{run, testdesk, AgentConfig};

#[derive(Parser)]
#[command(name = "testagent", about = "가짜 데스크톱으로 TailDesk 에이전트 실행 (개발·시험용)")]
struct Args {
    /// 포트 (HTTP + WebSocket)
    #[arg(long, default_value_t = 47810)]
    port: u16,
    /// 테일넷이 아닌 주소도 허용 (개발용)
    #[arg(long)]
    any_ip: bool,
    /// 표시 이름 (기본: tailscale 기기 이름)
    #[arg(long)]
    name: Option<String>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let filter = std::env::var("RUST_LOG").unwrap_or_else(|_| taildesk_agent_core::LOG_FILTER.into());
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::new(filter)).init();
    let args = Args::parse();
    let config = AgentConfig {
        port: args.port,
        allow_any_ip: args.any_ip,
        name: args.name,
        os_version: "testdesk".into(),
        ..Default::default()
    };
    println!("testagent: http://127.0.0.1:{}/  (Ctrl+C 로 종료)", args.port);
    run(config, testdesk::spawn(), async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await
}
