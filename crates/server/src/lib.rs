//! TailDesk 서버 (`taildesk-server`) — RustDesk 의 hbbs(랑데부) + hbbr(릴레이) 역할을 내 테일넷 안에서.
//!
//! - **랑데부**: 에이전트가 `/agent` 로 상시 연결해 HostInfo·세션 시작/끝을 보고 → 기기 레지스트리(+ tailscale 기기 목록)와
//!   접속 기록을 유지. 클라는 `/ws/{기기}` 로 붙어 서버가 시그널링을 중계 (직접 접속이 안 될 때).
//! - **릴레이**: 내장 TURN(UDP+TCP 3478, 릴레이 49160-49200). 자격은 `/api/ice` (TURN REST 방식, 시간 제한).
//! - 웹 대시보드(`client/dist` 내장)와 설치 파일 받기(`/download/`).
//! - 테일넷 주소·루프백에만 바인드하고, 연결마다 원격 주소를 다시 확인한다 (`proto::net::is_allowed`).
//!
//! 규약은 `taildesk_proto::server`, 설명은 `docs/PROTOCOL.md` 6장·`docs/DESIGN.md`.

use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use taildesk_proto::server::{IceConfig, ServerInfo, SERVER_KIND, SERVER_PORT, TURN_PORT};
use taildesk_proto::{now_ms, PROTOCOL_VERSION};
use tokio::sync::watch;

pub mod download;
pub mod history;
pub mod http;
pub mod hub;
pub mod net;
pub mod registry;
pub mod tailscale;
pub mod turn;
pub mod web;

/// 권장 로그 필터 (turn crate 의 잡음은 warn 이상만)
pub const LOG_FILTER: &str = "info,turn=warn,webrtc_util=warn,stun=warn";

/// 서버 설정.
#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// HTTP·WebSocket 포트 (기본 47900)
    pub port: u16,
    /// 받을 주소. 비어 있으면 자동 (tailscale 의 내 테일넷 주소 + 127.0.0.1 + ::1)
    pub bind: Vec<IpAddr>,
    /// 데이터 폴더 (TURN 비밀키, 접속 기록, 기기 기록, download/)
    pub data_dir: PathBuf,
    /// tailscale CLI 경로 (None = 기본 위치·PATH)
    pub tailscale_bin: Option<PathBuf>,
    /// TURN 포트 (UDP+TCP). 0 = TURN 끔
    pub turn_port: u16,
    /// TURN 으로 알려 줄·릴레이를 묶을 주소. None = 받는 주소 중 첫 테일넷 IPv4 (없으면 첫 IPv4)
    pub turn_host: Option<IpAddr>,
    /// 릴레이 UDP 포트 범위 (None = 아무 빈 포트)
    pub relay_ports: Option<(u16, u16)>,
    /// 표시 이름 (None = tailscale 기기 이름)
    pub name: Option<String>,
    /// 개발용: 테일넷이 아닌 주소도 허용
    pub allow_any_ip: bool,
    /// 서버에 연결 안 한 (예전) 에이전트를 `:47800/api/info` 로 확인
    pub probe_agents: bool,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            port: SERVER_PORT,
            bind: vec![],
            data_dir: PathBuf::from("data"),
            tailscale_bin: None,
            turn_port: TURN_PORT,
            turn_host: None,
            relay_ports: Some((49160, 49200)),
            name: None,
            allow_any_ip: false,
            probe_agents: true,
        }
    }
}

#[derive(Default, Clone)]
struct Me {
    name: String,
    dns_name: String,
    ips: Vec<String>,
}

/// 서버 공유 상태
pub struct App {
    pub cfg: ServerConfig,
    pub started: u64,
    pub ts: tailscale::Tailscale,
    pub registry: registry::Registry,
    pub history: history::History,
    pub hub: hub::Hub,
    pub turn: Option<turn::Turn>,
    me: Mutex<Me>,
}

impl App {
    pub fn name(&self) -> String {
        self.me.lock().unwrap_or_else(|e| e.into_inner()).name.clone()
    }

    pub fn server_info(&self) -> ServerInfo {
        let me = self.me.lock().unwrap_or_else(|e| e.into_inner()).clone();
        ServerInfo {
            kind: SERVER_KIND.into(),
            name: me.name,
            version: env!("CARGO_PKG_VERSION").into(),
            protocol: PROTOCOL_VERSION,
            tailscale_ips: me.ips,
            dns_name: me.dns_name,
            started: self.started,
            agents: self.hub.count() as u32,
            turn: self.turn.is_some(),
        }
    }

    /// 새 TURN 자격 (TURN 을 끄면 None)
    pub fn ice(&self) -> Option<IceConfig> {
        self.turn.as_ref().map(|t| t.ice_config())
    }

    fn apply_status(&self, s: &tailscale::Status) {
        let mut me = self.me.lock().unwrap_or_else(|e| e.into_inner());
        if self.cfg.name.is_none() {
            let n = s.me.short_name();
            if !n.is_empty() {
                me.name = n;
            }
        }
        me.dns_name = s.me.dns_name.clone();
        me.ips = s.me.ips.clone();
    }
}

fn hostname() -> String {
    std::process::Command::new("hostname")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "taildesk-server".into())
}

/// 받을 주소 정하기 (자동이면 tailscale 의 내 주소 + 루프백)
async fn bind_addrs(cfg: &ServerConfig, status: Option<&tailscale::Status>) -> Vec<IpAddr> {
    if !cfg.bind.is_empty() {
        return cfg.bind.clone();
    }
    let mut v: Vec<IpAddr> = status.map(|s| s.me.ips.iter().filter_map(|x| x.parse().ok()).collect()).unwrap_or_default();
    if v.is_empty() {
        tracing::warn!("테일넷 주소를 모릅니다 (tailscale 없음/꺼짐) — 루프백에서만 받습니다. TAILDESK_BIND 로 직접 지정할 수 있습니다");
    }
    v.push(IpAddr::V4(Ipv4Addr::LOCALHOST));
    v.push(IpAddr::V6(Ipv6Addr::LOCALHOST));
    v
}

/// 서버 실행. `shutdown` 이 끝나면 정리하고 돌아온다. 포트를 하나도 열 수 없으면 오류.
pub async fn run(cfg: ServerConfig, shutdown: impl Future<Output = ()> + Send + 'static) -> anyhow::Result<()> {
    std::fs::create_dir_all(cfg.data_dir.join("download")).map_err(|e| anyhow::anyhow!("데이터 폴더 {} 을(를) 만들 수 없습니다: {e}", cfg.data_dir.display()))?;
    let ts = tailscale::Tailscale::new(cfg.tailscale_bin.clone());
    // 부팅 직후 tailscaled 가 늦게 뜨는 경우를 위해 자동 바인드면 잠깐 기다려 본다
    let mut status = ts.status().await;
    if status.is_none() && cfg.bind.is_empty() && ts_exists(&cfg) {
        for _ in 0..10 {
            tokio::time::sleep(Duration::from_secs(2)).await;
            status = ts.status().await;
            if status.is_some() {
                break;
            }
        }
    }
    let addrs = bind_addrs(&cfg, status.as_ref()).await;

    let turn = if cfg.turn_port == 0 {
        None
    } else {
        let v4: Vec<IpAddr> = addrs.iter().copied().filter(IpAddr::is_ipv4).collect();
        let relay_ip = cfg
            .turn_host
            .or_else(|| v4.iter().copied().find(|ip| taildesk_proto::net::is_tailnet(*ip)))
            .or_else(|| v4.first().copied())
            .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
        let secret = turn::load_secret(&cfg.data_dir.join("turn-secret"))?;
        match turn::start(turn::TurnConfig { listen: v4, port: cfg.turn_port, relay_ip, relay_ports: cfg.relay_ports, secret, allow_any_ip: cfg.allow_any_ip }).await {
            Ok(t) => Some(t),
            Err(e) => {
                tracing::error!("TURN 을 시작하지 못했습니다 (TURN 없이 계속): {e:#}");
                None
            }
        }
    };

    let app = Arc::new(App {
        started: now_ms(),
        ts,
        registry: registry::Registry::open(cfg.data_dir.join("devices.json")),
        history: history::History::open(cfg.data_dir.join("history.jsonl")),
        hub: hub::Hub::default(),
        turn,
        me: Mutex::new(Me { name: cfg.name.clone().unwrap_or_else(hostname), ..Default::default() }),
        cfg,
    });
    if let Some(s) = &status {
        app.apply_status(s);
        app.registry.set_status(Some(s.clone()));
    }

    // HTTP
    let port = app.cfg.port;
    let mut listeners = Vec::new();
    for ip in &addrs {
        let a = SocketAddr::new(*ip, port);
        match net::tcp_listener(a) {
            Ok(l) => listeners.push((a, l)),
            Err(e) => tracing::warn!("{a} 을(를) 열 수 없습니다 (건너뜀): {e}"),
        }
    }
    if listeners.is_empty() {
        anyhow::bail!("포트 {port} 을(를) 어느 주소에서도 열 수 없습니다");
    }
    tracing::info!(
        "TailDesk 서버 v{} ({}) — {} (테일넷{}만 허용, 웹 클라이언트 {}, 데이터 {})",
        env!("CARGO_PKG_VERSION"),
        app.name(),
        listeners.iter().map(|(a, _)| format!("http://{a}")).collect::<Vec<_>>().join(", "),
        if app.cfg.allow_any_ip { " 제한 없음 — 개발용 any-ip" } else { "·루프백" },
        if web::available() { "있음" } else { "없음" },
        app.cfg.data_dir.display()
    );

    let (stop_tx, stop_rx) = watch::channel(false);
    let router = http::router(app.clone()).into_make_service_with_connect_info::<SocketAddr>();
    let mut servers = Vec::new();
    for (_, l) in listeners {
        let mut rx = stop_rx.clone();
        let router = router.clone();
        servers.push(tokio::spawn(async move {
            let stop = async move {
                let _ = rx.wait_for(|v| *v).await;
            };
            if let Err(e) = axum::serve(l, router).with_graceful_shutdown(stop).await {
                tracing::error!("HTTP 서버 오류: {e}");
            }
        }));
    }

    let bg = tokio::spawn(background(app.clone()));
    shutdown.await;
    tracing::info!("종료 중");
    bg.abort();
    app.hub.close_all();
    let _ = stop_tx.send(true);
    for s in servers {
        let abort = s.abort_handle();
        if tokio::time::timeout(Duration::from_secs(3), s).await.is_err() {
            abort.abort();
        }
    }
    if let Some(t) = &app.turn {
        t.stop();
    }
    app.registry.save_if_dirty();
    Ok(())
}

fn ts_exists(cfg: &ServerConfig) -> bool {
    match &cfg.tailscale_bin {
        Some(p) => p.is_file(),
        None => true,
    }
}

/// 주기 작업: tailscale 상태(15초), 예전 에이전트 확인(30초), 기기 기록 저장(10초)
async fn background(app: Arc<App>) {
    let mut tick = tokio::time::interval(Duration::from_secs(5));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut n: u64 = 0;
    loop {
        tick.tick().await;
        if n % 3 == 0 {
            if let Some(s) = app.ts.status().await {
                app.apply_status(&s);
                app.registry.set_status(Some(s));
            }
        }
        if app.cfg.probe_agents && n % 6 == 0 {
            let connected = app.hub.connected().into_keys().collect();
            let targets = app.registry.probe_targets(&connected);
            let jobs: Vec<_> = targets.into_iter().map(|ip| tokio::task::spawn_blocking(move || (ip.clone(), registry::probe(&ip)))).collect();
            for j in jobs {
                if let Ok(Ok((ip, info))) = tokio::time::timeout(Duration::from_secs(3), j).await {
                    app.registry.set_probe(&ip, info);
                }
            }
        }
        if n % 2 == 0 {
            app.registry.save_if_dirty();
        }
        n += 1;
    }
}
