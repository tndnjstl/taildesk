//! `taildesk-server` — TailDesk 랑데부·릴레이 서버 (han-ubuntu 에서 docker 로 실행, `deploy/server/`).
//!
//! ```text
//! taildesk-server [--port 47900] [--bind auto|IP,IP…] [--data DIR] [--turn-port 3478|0] [--turn-host IP]
//!                 [--relay-ports 49160-49200|auto] [--tailscale PATH] [--name 이름] [--no-probe] [--allow-any-ip]
//! ```
//! 모든 옵션은 환경 변수로도 줄 수 있다 (TAILDESK_PORT, TAILDESK_BIND, TAILDESK_DATA, TAILDESK_TURN_PORT,
//! TAILDESK_TURN_HOST, TAILDESK_RELAY_PORTS, TAILDESK_TAILSCALE, TAILDESK_NAME). 로그는 RUST_LOG.

use std::net::IpAddr;
use std::path::PathBuf;

use clap::Parser;
use taildesk_server::{run, ServerConfig, LOG_FILTER};

#[derive(Parser)]
#[command(name = "taildesk-server", version, about = "TailDesk 서버 — 에이전트 등록·기기 목록·접속 기록·시그널링 중계·TURN 릴레이·웹 대시보드")]
struct Args {
    /// HTTP·WebSocket 포트
    #[arg(long, env = "TAILDESK_PORT", default_value_t = taildesk_proto::server::SERVER_PORT)]
    port: u16,
    /// 받을 주소 (쉼표로 구분). auto = tailscale 의 내 테일넷 주소 + 127.0.0.1 + ::1
    #[arg(long, env = "TAILDESK_BIND", default_value = "auto")]
    bind: String,
    /// 데이터 폴더 (TURN 비밀키·접속 기록·기기 기록·download/)
    #[arg(long, env = "TAILDESK_DATA", default_value = "data")]
    data: PathBuf,
    /// TURN 포트 (UDP+TCP). 0 = TURN 끔
    #[arg(long, env = "TAILDESK_TURN_PORT", default_value_t = taildesk_proto::server::TURN_PORT)]
    turn_port: u16,
    /// TURN 으로 알려 줄 주소 (기본: 받는 주소 중 첫 테일넷 IPv4)
    #[arg(long, env = "TAILDESK_TURN_HOST")]
    turn_host: Option<IpAddr>,
    /// 릴레이 UDP 포트 범위 ("49160-49200", auto = 아무 빈 포트)
    #[arg(long, env = "TAILDESK_RELAY_PORTS", default_value = "49160-49200")]
    relay_ports: String,
    /// tailscale CLI 경로
    #[arg(long, env = "TAILDESK_TAILSCALE")]
    tailscale: Option<PathBuf>,
    /// 표시 이름 (기본: tailscale 기기 이름)
    #[arg(long, env = "TAILDESK_NAME")]
    name: Option<String>,
    /// 서버에 연결 안 한 (예전) 에이전트를 :47800/api/info 로 확인하지 않기
    #[arg(long)]
    no_probe: bool,
    /// 개발용: 테일넷이 아닌 주소도 허용
    #[arg(long)]
    allow_any_ip: bool,
}

fn parse_bind(s: &str) -> Result<Vec<IpAddr>, String> {
    if s.trim().is_empty() || s.trim().eq_ignore_ascii_case("auto") {
        return Ok(vec![]);
    }
    s.split(',').map(str::trim).filter(|x| !x.is_empty()).map(|x| x.trim_matches(|c| c == '[' || c == ']').parse::<IpAddr>().map_err(|_| format!("잘못된 주소: {x}"))).collect()
}

fn parse_range(s: &str) -> Result<Option<(u16, u16)>, String> {
    if s.trim().is_empty() || s.trim().eq_ignore_ascii_case("auto") {
        return Ok(None);
    }
    let (a, b) = s.split_once('-').ok_or_else(|| format!("포트 범위 형식은 '49160-49200' 입니다: {s}"))?;
    let (a, b): (u16, u16) = (a.trim().parse().map_err(|_| format!("잘못된 포트: {a}"))?, b.trim().parse().map_err(|_| format!("잘못된 포트: {b}"))?);
    if a == 0 || b < a {
        return Err(format!("잘못된 포트 범위: {s}"));
    }
    Ok(Some((a, b)))
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = signal(SignalKind::terminate()).expect("SIGTERM");
        tokio::select! {
            _ = term.recv() => tracing::info!("SIGTERM 받음"),
            _ = tokio::signal::ctrl_c() => tracing::info!("Ctrl+C 받음"),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[tokio::main]
async fn main() {
    let filter = std::env::var("RUST_LOG").unwrap_or_else(|_| LOG_FILTER.into());
    let ansi = std::io::IsTerminal::is_terminal(&std::io::stderr());
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::new(filter)).with_writer(std::io::stderr).with_ansi(ansi).with_target(false).init();
    let a = Args::parse();
    let cfg = match (parse_bind(&a.bind), parse_range(&a.relay_ports)) {
        (Ok(bind), Ok(relay_ports)) => ServerConfig {
            port: a.port,
            bind,
            data_dir: a.data,
            tailscale_bin: a.tailscale,
            turn_port: a.turn_port,
            turn_host: a.turn_host,
            relay_ports,
            name: a.name.filter(|n| !n.trim().is_empty()),
            allow_any_ip: a.allow_any_ip,
            probe_agents: !a.no_probe,
        },
        (Err(e), _) | (_, Err(e)) => {
            eprintln!("오류: {e}");
            std::process::exit(2);
        }
    };
    if let Err(e) = run(cfg, shutdown_signal()).await {
        tracing::error!("서버를 시작할 수 없습니다: {e:#}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args() {
        assert!(parse_bind("auto").unwrap().is_empty());
        assert_eq!(parse_bind("100.115.34.104, [::1],127.0.0.1").unwrap().len(), 3);
        assert!(parse_bind("x").is_err());
        assert_eq!(parse_range("49160-49200").unwrap(), Some((49160, 49200)));
        assert_eq!(parse_range("auto").unwrap(), None);
        assert!(parse_range("5-1").is_err());
    }
}
