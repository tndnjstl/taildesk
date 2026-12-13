//! TailDesk 서버 상시 연결 (에이전트 쪽). `docs/PROTOCOL.md` 6장.
//!
//! - `ws://<서버>:47900/agent` 에 붙어 `register`(HostInfo·포트) → 서버가 `welcome`(id·TURN 자격).
//! - HostInfo 가 바뀌면(1초마다 확인) + 30초마다 `host` (하트비트). 세션 시작/끝은 코어가 세션 목록을 알릴 때마다
//!   ([`Shared::sessions_changed`]) `sessionStart`/`sessionEnd` 로 보고한다 (접속 기록, 아주 짧은 세션도 빠짐없이).
//!   연결이 끊긴 동안 생긴 기록은 모아 뒀다가(최대 500개) 다시 붙으면 보낸다.
//! - 서버가 `open` 을 보내면 서버 경유 세션을 연다: 시그널은 `sig` 로 오가고, 세션 코드는 직접 접속과 같다
//!   ([`crate::signaling::run_relayed`]). 접속자 신원은 서버가 tailscale whois 로 확인해 준 값을 믿는다.
//! - 끊기면 지수 백오프(1초 → 최대 60초, 10초 넘게 잘 붙어 있었으면 1초부터)로 다시 붙는다. 서버가 없거나 죽어도 에이전트의 직접 접속은 그대로 동작한다.
//! - TURN 자격([`Shared::ice_servers`])은 서버에 붙어 있을 때만 쓴다 (서버가 죽었는데 TURN 을 기다리지 않게).

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::ws::Message as AxMessage;
use bytes::Bytes;
use futures::{SinkExt, StreamExt};
use taildesk_proto::server::{AgentToServer, IceConfig, ServerToAgent, SERVER_PORT};
use taildesk_proto::{now_ms, HostInfo, SessionInfo, PROTOCOL_VERSION};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, Notify};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::WebSocketStream;
use webrtc::ice_transport::ice_server::RTCIceServer;

use crate::core::Core;
use crate::signaling::{run_relayed, SigSink, SigStream};
use crate::tailscale::Whois;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
const POLL_EVERY: Duration = Duration::from_secs(1);
const HEARTBEAT: Duration = Duration::from_secs(30);
const PING_EVERY: Duration = Duration::from_secs(15);
const RX_TIMEOUT: Duration = Duration::from_secs(45);
const BACKOFF_MAX: Duration = Duration::from_secs(60);
/// 연결이 끊긴 동안 모아 둘 접속 기록 상한
const OUTBOX_MAX: usize = 500;
/// 동시에 열 수 있는 서버 경유 세션 상한 (코어의 시청자 상한과 별개로 링크 보호용)
const MAX_RELAYED: usize = 64;
/// 중계 세션 하나의 받는 쪽 대기열
const RELAY_QUEUE: usize = 64;
/// TURN 자격이 이만큼 안 남았으면 쓰지 않는다
const ICE_MARGIN_MS: u64 = 60_000;

/// 서버 연결 상태 (코어가 들고 있고 세션이 TURN 자격을 꺼내 쓴다).
#[derive(Default)]
pub struct Shared {
    st: Mutex<LinkState>,
    /// 보낼 접속 기록이 생김
    changed: Notify,
}

#[derive(Default)]
struct LinkState {
    connected: bool,
    /// 서버가 준 이 에이전트의 id
    id: String,
    ice: Option<IceConfig>,
    /// 서버 연결을 쓰는 중 (아니면 접속 기록을 모으지 않음)
    tracking: bool,
    watcher: Watcher,
    /// 서버로 보낼 접속 기록 (끊긴 동안에도 모음)
    outbox: VecDeque<AgentToServer>,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, LinkState> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 새 PeerConnection 에 넣을 ICE 서버 (서버에 연결돼 있고 자격이 유효할 때만, UDP TURN 만).
    pub fn ice_servers(&self) -> Vec<RTCIceServer> {
        let st = self.lock();
        match &st.ice {
            Some(ice) if st.connected && ice.expires > now_ms() + ICE_MARGIN_MS => ice_for_agent(ice),
            _ => vec![],
        }
    }

    fn set_connected(&self, id: String, ice: Option<IceConfig>) {
        let mut st = self.lock();
        st.connected = true;
        st.id = id;
        if ice.is_some() {
            st.ice = ice;
        }
    }

    fn set_ice(&self, ice: IceConfig) {
        self.lock().ice = Some(ice);
    }

    fn set_disconnected(&self) {
        let mut st = self.lock();
        st.connected = false;
        st.ice = None;
    }

    /// 코어의 세션 목록이 바뀜 → 시작·끝을 접속 기록 대기열에.
    pub(crate) fn sessions_changed(&self, sessions: Vec<SessionInfo>) {
        {
            let mut st = self.lock();
            if !st.tracking {
                return;
            }
            let LinkState { watcher, outbox, .. } = &mut *st;
            watcher.poll(sessions, outbox);
        }
        self.changed.notify_one();
    }

    fn start_tracking(&self, sessions: Vec<SessionInfo>) {
        self.lock().tracking = true;
        self.sessions_changed(sessions);
    }

    fn front_event(&self) -> Option<AgentToServer> {
        self.lock().outbox.front().cloned()
    }

    fn pop_event(&self) {
        self.lock().outbox.pop_front();
    }
}

/// webrtc-rs 의 ICE 에이전트는 UDP TURN 만 쓸 수 있다 (`?transport=tcp`·turns 는 경고만 찍고 버림) → 미리 거른다.
fn ice_for_agent(ice: &IceConfig) -> Vec<RTCIceServer> {
    ice.ice_servers
        .iter()
        .filter_map(|s| {
            let urls: Vec<String> = s
                .urls
                .iter()
                .filter(|u| {
                    let u = u.to_ascii_lowercase();
                    u.starts_with("turn:") && (!u.contains("transport=") || u.contains("transport=udp"))
                })
                .cloned()
                .collect();
            (!urls.is_empty()).then(|| RTCIceServer { urls, username: s.username.clone(), credential: s.credential.clone() })
        })
        .collect()
}

/// 서버 주소 → (호스트, 포트). "han-ubuntu", "100.115.34.104:47900", "http://han-ubuntu:47900/", "[fd7a::1]:47900" …
/// 호스트가 IPv6 면 대괄호를 붙인 채로 돌려준다.
pub fn parse_server(s: &str) -> Option<(String, u16)> {
    let mut h = s.trim();
    for p in ["http://", "https://", "ws://", "wss://"] {
        if let Some(rest) = h.strip_prefix(p) {
            h = rest;
        }
    }
    let h = h.split(['/', '?', '#']).next().unwrap_or("").trim();
    if h.is_empty() {
        return None;
    }
    if let Some(rest) = h.strip_prefix('[') {
        let (ip, after) = rest.split_once(']')?;
        let port = match after.strip_prefix(':') {
            Some(p) => p.parse().ok()?,
            None if after.is_empty() => SERVER_PORT,
            None => return None,
        };
        return Some((format!("[{ip}]"), port));
    }
    match h.matches(':').count() {
        0 => Some((h.to_string(), SERVER_PORT)),
        1 => {
            let (name, p) = h.split_once(':')?;
            if name.is_empty() {
                return None;
            }
            Some((name.to_string(), p.parse().ok()?))
        }
        _ => Some((format!("[{h}]"), SERVER_PORT)),
    }
}

type Ws = WebSocketStream<TcpStream>;

/// 테일넷(또는 루프백) 주소로만 붙는다 (allow_any_ip 이면 아무 데나).
async fn connect(core: &Core, host: &str, port: u16) -> anyhow::Result<Ws> {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    let addrs: Vec<SocketAddr> = tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::lookup_host((bare, port)))
        .await
        .map_err(|_| anyhow::anyhow!("이름 찾기 시간 초과"))??
        .collect();
    let allowed: Vec<SocketAddr> = addrs.iter().copied().filter(|a| core.cfg.allow_any_ip || taildesk_proto::net::is_allowed(a.ip())).collect();
    if allowed.is_empty() {
        anyhow::bail!("{host} 의 주소({addrs:?})가 테일넷·루프백 주소가 아닙니다");
    }
    let mut last = None;
    for a in allowed {
        match tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(a)).await {
            Ok(Ok(s)) => {
                let _ = s.set_nodelay(true);
                let url = format!("ws://{host}:{port}/agent");
                let (ws, _) = tokio::time::timeout(CONNECT_TIMEOUT, tokio_tungstenite::client_async(url, s))
                    .await
                    .map_err(|_| anyhow::anyhow!("WebSocket 연결 시간 초과"))??;
                return Ok(ws);
            }
            Ok(Err(e)) => last = Some(anyhow::anyhow!("{a}: {e}")),
            Err(_) => last = Some(anyhow::anyhow!("{a}: 연결 시간 초과")),
        }
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("연결할 주소 없음")))
}

/// 세션 목록 변화 → 접속 기록 (서버에 못 붙어 있어도 계속 모은다)
#[derive(Default)]
struct Watcher {
    prev: HashMap<String, SessionInfo>,
}

impl Watcher {
    fn poll(&mut self, sessions: Vec<SessionInfo>, outbox: &mut VecDeque<AgentToServer>) {
        let cur: HashMap<String, SessionInfo> = sessions.into_iter().map(|s| (s.id.clone(), s)).collect();
        let mut started: Vec<&SessionInfo> = cur.values().filter(|s| !self.prev.contains_key(&s.id)).collect();
        started.sort_by_key(|s| s.since);
        for s in started {
            push(outbox, AgentToServer::SessionStart { session: s.clone() });
        }
        let at = now_ms();
        for (id, s) in self.prev.drain() {
            if !cur.contains_key(&id) {
                push(outbox, AgentToServer::SessionEnd { session: s, at });
            }
        }
        self.prev = cur;
    }
}

fn push(outbox: &mut VecDeque<AgentToServer>, m: AgentToServer) {
    if outbox.len() >= OUTBOX_MAX {
        outbox.pop_front();
    }
    outbox.push_back(m);
}

/// 하트비트 비교용: 1초마다 바뀌는 lastActive 는 뺀다
fn comparable(mut h: HostInfo) -> HostInfo {
    for s in &mut h.sessions {
        s.last_active = 0;
    }
    h
}

/// 서버 연결 유지 (코어가 끝날 때까지). `server` = 설정값 (예 "http://100.115.34.104:47900").
pub async fn run(core: Arc<Core>, server: String) {
    let Some((host, port)) = parse_server(&server) else {
        tracing::warn!("TailDesk 서버 주소를 해석할 수 없습니다 (서버 없이 동작): {server:?}");
        return;
    };
    tracing::info!("TailDesk 서버: {host}:{port} (안 되면 직접 접속만)");
    core.link.start_tracking(core.sessions());
    let mut backoff = Duration::from_secs(1);
    let mut failures = 0u32;
    loop {
        if core.is_closing() {
            return;
        }
        match connect(&core, &host, port).await {
            Ok(ws) => {
                if failures > 0 {
                    tracing::info!("TailDesk 서버 {host}:{port} 에 다시 연결됨");
                }
                failures = 0;
                let started = Instant::now();
                let why = session(&core, ws).await;
                core.link.set_disconnected();
                tracing::info!("TailDesk 서버 연결 끊김: {why}");
                // 한동안 잘 붙어 있었으면(서버 재시작 등) 곧바로 다시 시도
                if started.elapsed() > Duration::from_secs(10) {
                    backoff = Duration::from_secs(1);
                }
            }
            Err(e) => {
                failures += 1;
                if failures == 1 {
                    tracing::info!("TailDesk 서버 {host}:{port} 에 연결할 수 없습니다 — 직접 접속은 그대로 되고 계속 다시 시도합니다 ({e:#})");
                } else {
                    tracing::debug!("TailDesk 서버 연결 실패 {failures}회: {e:#}");
                }
            }
        }
        // 기다리는 동안에도 접속 기록은 코어가 알려 줄 때 모인다
        let until = Instant::now() + backoff;
        while Instant::now() < until {
            if core.is_closing() {
                return;
            }
            tokio::time::sleep(POLL_EVERY.min(until.saturating_duration_since(Instant::now()))).await;
        }
        backoff = (backoff * 2).min(BACKOFF_MAX);
    }
}

async fn send(tx: &mut futures::stream::SplitSink<Ws, WsMessage>, m: &AgentToServer) -> bool {
    let Ok(t) = serde_json::to_string(m) else { return true };
    matches!(tokio::time::timeout(SEND_TIMEOUT, tx.send(WsMessage::Text(t.into()))).await, Ok(Ok(())))
}

/// 연결 하나. 끝난 까닭을 돌려준다.
async fn session(core: &Arc<Core>, ws: Ws) -> String {
    let (mut tx, mut rx) = ws.split();
    let host = core.host_info();
    let reg = AgentToServer::Register { host: host.clone(), port: core.cfg.port, version: env!("CARGO_PKG_VERSION").into(), protocol: PROTOCOL_VERSION };
    if !send(&mut tx, &reg).await {
        return "등록 메시지를 보내지 못함".into();
    }
    let mut last_host = comparable(host);
    let mut last_host_sent = Instant::now();
    let (out_tx, mut out_rx) = mpsc::channel::<AgentToServer>(1024);
    let mut relays: HashMap<String, futures::channel::mpsc::Sender<Result<AxMessage, axum::Error>>> = HashMap::new();
    let mut registered = false;
    let mut last_rx = Instant::now();
    let mut last_ping = Instant::now();
    let mut tick = tokio::time::interval(POLL_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            m = rx.next() => {
                let m = match m {
                    Some(Ok(m)) => m,
                    Some(Err(e)) => return format!("읽기 오류: {e}"),
                    None => return "서버가 연결을 닫음".into(),
                };
                last_rx = Instant::now();
                match m {
                    WsMessage::Text(t) => {
                        let msg = match serde_json::from_str::<ServerToAgent>(t.as_str()) {
                            Ok(m) => m,
                            Err(e) => {
                                tracing::debug!("서버 메시지 해석 실패 (무시): {e}");
                                continue;
                            }
                        };
                        match msg {
                            ServerToAgent::Welcome { server, id, ice } => {
                                if !registered {
                                    tracing::info!("TailDesk 서버 {}(v{}) 에 등록됨 — id {id}, TURN {}", server.name, server.version, if ice.is_some() { "있음" } else { "없음" });
                                }
                                registered = true;
                                core.link.set_connected(id, ice);
                            }
                            ServerToAgent::Ice { ice } => core.link.set_ice(ice),
                            ServerToAgent::Open { sid, addr, device, user } => {
                                if let Err(why) = open_relay(core, &sid, &addr, device, user, &mut relays, &out_tx) {
                                    tracing::info!("서버 경유 세션 {sid} 거절: {why}");
                                    if !send(&mut tx, &AgentToServer::Close { sid }).await {
                                        return "쓰기 실패".into();
                                    }
                                }
                            }
                            ServerToAgent::Sig { sid, data } => {
                                let ok = relays.get_mut(&sid).is_some_and(|r| r.try_send(Ok(AxMessage::Text(data.into()))).is_ok());
                                if !ok && relays.remove(&sid).is_some() {
                                    tracing::debug!("서버 경유 세션 {sid}: 받는 대기열이 막힘 → 닫음");
                                    if !send(&mut tx, &AgentToServer::Close { sid }).await {
                                        return "쓰기 실패".into();
                                    }
                                }
                            }
                            ServerToAgent::Pong { sid } => {
                                if let Some(r) = relays.get_mut(&sid) {
                                    let _ = r.try_send(Ok(AxMessage::Pong(Bytes::new())));
                                }
                            }
                            ServerToAgent::Close { sid, .. } => {
                                // 보내는 쪽을 버리면 세션의 받기 스트림이 끝나 세션이 정리된다
                                relays.remove(&sid);
                            }
                            ServerToAgent::Kick { req, id, by } => {
                                let by = if by.trim().is_empty() { "서버".to_string() } else { by };
                                let ok = core.kick(&id, &format!("{by} 님이 연결을 끊었습니다 (서버 경유)"));
                                let res = AgentToServer::KickResult { req, ok, error: if ok { String::new() } else { format!("세션을 찾을 수 없습니다: {id}") } };
                                if !send(&mut tx, &res).await {
                                    return "쓰기 실패".into();
                                }
                            }
                        }
                    }
                    WsMessage::Ping(p) => {
                        if tokio::time::timeout(SEND_TIMEOUT, tx.send(WsMessage::Pong(p))).await.map(|r| r.is_err()).unwrap_or(true) {
                            return "쓰기 실패".into();
                        }
                    }
                    WsMessage::Close(_) => return "서버가 연결을 닫음".into(),
                    _ => {}
                }
            }
            _ = core.link.changed.notified(), if registered => {
                while let Some(m) = core.link.front_event() {
                    if !send(&mut tx, &m).await {
                        return "쓰기 실패".into();
                    }
                    core.link.pop_event();
                }
            }
            m = out_rx.recv() => {
                let Some(m) = m else { continue };
                if let AgentToServer::Close { sid } = &m {
                    relays.remove(sid);
                }
                if !send(&mut tx, &m).await {
                    return "쓰기 실패".into();
                }
            }
            _ = tick.tick() => {
                // 종료 중: 서버 경유 세션들이 kicked 를 다 보낸 뒤에 닫는다 (코어가 마지막에 이 태스크를 abort 함)
                if core.is_closing() && relays.is_empty() {
                    let _ = tokio::time::timeout(Duration::from_secs(1), tx.send(WsMessage::Close(None))).await;
                    return "에이전트 종료".into();
                }
                let host = core.host_info();
                if registered {
                    while let Some(m) = core.link.front_event() {
                        if !send(&mut tx, &m).await {
                            return "쓰기 실패".into();
                        }
                        core.link.pop_event();
                    }
                }
                let cmp = comparable(host.clone());
                if cmp != last_host || last_host_sent.elapsed() >= HEARTBEAT {
                    if !send(&mut tx, &AgentToServer::Host { host }).await {
                        return "쓰기 실패".into();
                    }
                    last_host = cmp;
                    last_host_sent = Instant::now();
                }
                if last_rx.elapsed() > RX_TIMEOUT {
                    return format!("{}초 동안 응답 없음", RX_TIMEOUT.as_secs());
                }
                if last_ping.elapsed() >= PING_EVERY {
                    last_ping = Instant::now();
                    if tokio::time::timeout(SEND_TIMEOUT, tx.send(WsMessage::Ping(Bytes::new()))).await.map(|r| r.is_err()).unwrap_or(true) {
                        return "쓰기 실패".into();
                    }
                }
            }
        }
    }
}

/// 서버 경유 세션 하나 열기: 채널 두 개로 시그널링 세션을 돌린다.
fn open_relay(
    core: &Arc<Core>,
    sid: &str,
    addr: &str,
    device: String,
    user: String,
    relays: &mut HashMap<String, futures::channel::mpsc::Sender<Result<AxMessage, axum::Error>>>,
    out_tx: &mpsc::Sender<AgentToServer>,
) -> Result<(), String> {
    let ip: IpAddr = addr.trim_matches(|c| c == '[' || c == ']').parse().map_err(|_| format!("잘못된 주소 {addr:?}"))?;
    if !core.cfg.allow_any_ip && !taildesk_proto::net::is_allowed(ip) {
        return Err(format!("테일넷 주소가 아닙니다: {ip}"));
    }
    if relays.len() >= MAX_RELAYED {
        return Err(format!("서버 경유 세션이 너무 많습니다 (최대 {MAX_RELAYED})"));
    }
    if relays.contains_key(sid) {
        return Err("이미 있는 세션 id".into());
    }
    let (in_tx, in_rx) = futures::channel::mpsc::channel::<Result<AxMessage, axum::Error>>(RELAY_QUEUE);
    let (sig_tx, mut sig_rx) = futures::channel::mpsc::channel::<AxMessage>(RELAY_QUEUE);
    relays.insert(sid.to_string(), in_tx);
    // 세션 → 서버
    let out = out_tx.clone();
    let sid2 = sid.to_string();
    tokio::spawn(async move {
        while let Some(m) = sig_rx.next().await {
            let msg = match m {
                AxMessage::Text(t) => AgentToServer::Sig { sid: sid2.clone(), data: t.as_str().to_owned() },
                AxMessage::Ping(_) => AgentToServer::Ping { sid: sid2.clone() },
                AxMessage::Close(_) => break,
                _ => continue,
            };
            if out.send(msg).await.is_err() {
                return;
            }
        }
        let _ = out.send(AgentToServer::Close { sid: sid2 }).await;
    });
    let sink: SigSink = Box::pin(sig_tx.sink_map_err(axum::Error::new));
    let stream: SigStream = Box::pin(in_rx);
    tracing::info!("서버 경유 세션 {sid}: {ip} {}", crate::sysinfo::who(&device, &user));
    tokio::spawn(run_relayed(core.clone(), sink, stream, ip, Whois { device, user }));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use taildesk_proto::server::IceServer;

    #[test]
    fn server_address() {
        assert_eq!(parse_server("han-ubuntu"), Some(("han-ubuntu".into(), 47900)));
        assert_eq!(parse_server("http://100.115.34.104:47900/"), Some(("100.115.34.104".into(), 47900)));
        assert_eq!(parse_server(" 127.0.0.1:5 "), Some(("127.0.0.1".into(), 5)));
        assert_eq!(parse_server("[fd7a::1]:47901"), Some(("[fd7a::1]".into(), 47901)));
        assert_eq!(parse_server("fd7a::1"), Some(("[fd7a::1]".into(), 47900)));
        assert_eq!(parse_server(""), None);
        assert_eq!(parse_server("host:abc"), None);
    }

    #[test]
    fn agent_ice_udp_only_and_only_when_connected() {
        let ice = IceConfig {
            ice_servers: vec![
                IceServer { urls: vec!["turn:100.115.34.104:3478?transport=udp".into(), "turn:100.115.34.104:3478?transport=tcp".into()], username: "u".into(), credential: "p".into() },
                IceServer { urls: vec!["turns:x:5349".into()], ..Default::default() },
            ],
            ttl: 3600,
            expires: now_ms() + 3_600_000,
        };
        let s = Shared::default();
        assert!(s.ice_servers().is_empty(), "연결 전엔 없음");
        s.set_connected("id".into(), Some(ice.clone()));
        let v = s.ice_servers();
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].urls, vec!["turn:100.115.34.104:3478?transport=udp".to_string()]);
        assert_eq!((v[0].username.as_str(), v[0].credential.as_str()), ("u", "p"));
        s.set_ice(IceConfig { expires: now_ms() + 1000, ..ice });
        assert!(s.ice_servers().is_empty(), "곧 만료될 자격은 안 씀");
        s.set_disconnected();
        assert!(s.ice_servers().is_empty());
    }

    #[test]
    fn watcher_reports_start_and_end() {
        let mut w = Watcher::default();
        let mut out = VecDeque::new();
        let a = SessionInfo { id: "s-a".into(), since: 1, ..Default::default() };
        let b = SessionInfo { id: "s-b".into(), since: 2, ..Default::default() };
        w.poll(vec![a.clone(), b.clone()], &mut out);
        assert_eq!(out.len(), 2);
        assert!(matches!(&out[0], AgentToServer::SessionStart { session } if session.id == "s-a"));
        w.poll(vec![b.clone()], &mut out);
        assert!(matches!(&out[2], AgentToServer::SessionEnd { session, .. } if session.id == "s-a"));
        w.poll(vec![b], &mut out);
        assert_eq!(out.len(), 3, "변화 없으면 그대로");
        for i in 0..(OUTBOX_MAX + 10) {
            push(&mut out, AgentToServer::Ping { sid: i.to_string() });
        }
        assert_eq!(out.len(), OUTBOX_MAX);
    }

    #[test]
    fn short_sessions_are_recorded_only_when_tracking() {
        let sh = Shared::default();
        let a = SessionInfo { id: "s-a".into(), ..Default::default() };
        sh.sessions_changed(vec![a.clone()]);
        sh.sessions_changed(vec![]);
        assert!(sh.front_event().is_none(), "서버를 안 쓰면 모으지 않음");
        sh.start_tracking(vec![]);
        // 폴링 사이에 시작하고 끝난 세션도 빠지지 않음
        sh.sessions_changed(vec![a.clone()]);
        sh.sessions_changed(vec![]);
        assert!(matches!(sh.front_event(), Some(AgentToServer::SessionStart { session }) if session.id == "s-a"));
        sh.pop_event();
        assert!(matches!(sh.front_event(), Some(AgentToServer::SessionEnd { session, .. }) if session.id == "s-a"));
        sh.pop_event();
        assert!(sh.front_event().is_none());
    }
}
