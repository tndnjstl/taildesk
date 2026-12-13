//! 에이전트 상시 연결(`/agent`)과 서버 경유 클라 연결(`/ws/{기기}`) 잇기.
//!
//! - 에이전트 하나 = [`Link`] 하나 (키 "IP:포트"). 같은 키로 다시 붙으면 예전 연결을 버린다.
//! - 클라 연결 하나 = 중계 세션 `sid` 하나. 클라가 보낸 텍스트는 그대로 `sig` 로 에이전트에, 에이전트가 보낸 `sig` 는
//!   그대로 클라에 (메시지 모양은 직접 접속 `/ws` 와 같다). 에이전트의 `welcome` 을 보고 세션 id 를 알아 둔다(접속 기록의 '서버 경유').
//! - 끊김 정리: 클라 WebSocket 은 15초마다 ping, 45초 동안 아무것도 못 받으면 닫는다. 에이전트 연결이 끊기면
//!   그 에이전트의 중계 세션을 모두 닫는다 (클라는 `error` 를 받고 다시 연결한다).

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, Path, State};
use axum::response::Response;
use bytes::Bytes;
use futures::{SinkExt, StreamExt};
use taildesk_proto::server::{AgentToServer, ServerToAgent};
use taildesk_proto::{now_ms, AgentSignal, HostInfo};
use tokio::sync::{mpsc, oneshot};

use crate::history::Target;
use crate::registry::{agent_key, device_id};
use crate::App;

const REGISTER_TIMEOUT: Duration = Duration::from_secs(10);
const PING_EVERY: Duration = Duration::from_secs(15);
const RX_TIMEOUT: Duration = Duration::from_secs(45);
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
const CHECK_EVERY: Duration = Duration::from_secs(1);
/// 에이전트에 TURN 자격을 다시 보내는 간격
const ICE_REFRESH: Duration = Duration::from_secs(6 * 3600);
/// 에이전트 연결 하나의 보내기 대기열
const LINK_QUEUE: usize = 1024;
/// 클라 연결 하나의 보내기 대기열
const CLIENT_QUEUE: usize = 256;
/// 시그널 메시지 하나 상한 (SDP 포함)
const MAX_SIG: usize = 256 * 1024;
/// 에이전트 하나의 동시 중계 세션 상한
const MAX_CLIENTS_PER_AGENT: usize = 64;
/// 기억해 두는 '서버 경유' 세션 id 수 (에이전트당)
const MAX_RELAYED_IDS: usize = 1024;
const KICK_TIMEOUT: Duration = Duration::from_secs(5);

/// 에이전트 쪽으로 보낼 것
enum LinkOut {
    Text(String),
    Ping,
    Close,
}

/// 클라 쪽으로 보낼 것
enum ClientOut {
    Text(String),
    /// 사유를 `error` 로 보내고 닫기 (빈 문자열이면 그냥 닫기)
    Close(String),
}

struct ClientRelay {
    tx: mpsc::Sender<ClientOut>,
}

struct Link {
    conn: u64,
    tx: mpsc::Sender<LinkOut>,
    id: String,
    host: HostInfo,
    clients: HashMap<String, ClientRelay>,
    kicks: HashMap<u64, oneshot::Sender<Result<(), String>>>,
    relayed: HashSet<String>,
}

#[derive(Default)]
pub struct Hub {
    links: Mutex<HashMap<String, Link>>,
    next: AtomicU64,
}

fn enc(m: &ServerToAgent) -> String {
    serde_json::to_string(m).unwrap_or_default()
}

impl Hub {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Link>> {
        self.links.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn next_id(&self) -> u64 {
        self.next.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// 지금 붙어 있는 에이전트: 키 → 최신 HostInfo
    pub fn connected(&self) -> HashMap<String, HostInfo> {
        self.lock().iter().map(|(k, l)| (k.clone(), l.host.clone())).collect()
    }

    pub fn count(&self) -> usize {
        self.lock().len()
    }

    /// 세션이 지금도 그 에이전트에 붙어 있나 (접속 기록의 active)
    pub fn session_live(&self, device_id: &str, session_id: &str) -> bool {
        self.lock().values().any(|l| l.id == device_id && l.host.sessions.iter().any(|s| s.id == session_id))
    }

    /// 기기 id → 에이전트 키 (연결된 것 중)
    pub fn key_of_device(&self, id: &str) -> Option<String> {
        self.lock().iter().find(|(_, l)| l.id == id).map(|(k, _)| k.clone())
    }

    /// 에이전트 연결 등록. 같은 키의 예전 연결은 닫는다.
    fn attach(&self, key: &str, link: Link) {
        let old = self.lock().insert(key.to_string(), link);
        if let Some(old) = old {
            tracing::info!("에이전트 {key}: 새 연결로 바꿈 (예전 연결 닫음)");
            close_link(old, "에이전트가 서버에 다시 연결했습니다");
        }
    }

    /// 에이전트 연결 해제 (그 연결이 아직 현재 연결일 때만)
    fn detach(&self, key: &str, conn: u64) -> bool {
        let mut links = self.lock();
        if links.get(key).is_some_and(|l| l.conn == conn) {
            if let Some(l) = links.remove(key) {
                drop(links);
                close_link(l, "원격 PC 의 에이전트와 서버 연결이 끊겼습니다");
                return true;
            }
        }
        false
    }

    fn update_host(&self, key: &str, conn: u64, host: HostInfo) {
        if let Some(l) = self.lock().get_mut(key).filter(|l| l.conn == conn) {
            l.host = host;
        }
    }

    /// 에이전트 → 클라 시그널. 돌려주는 값: welcome 에서 알게 된 에이전트 세션 id (처음 알았을 때)
    fn to_client(&self, key: &str, conn: u64, sid: &str, data: String) -> Option<String> {
        let mut links = self.lock();
        let l = links.get_mut(key).filter(|l| l.conn == conn)?;
        let mut learned = None;
        if data.starts_with("{\"t\":\"welcome\"") {
            if let Ok(AgentSignal::Welcome { session_id, .. }) = serde_json::from_str::<AgentSignal>(&data) {
                if l.relayed.len() >= MAX_RELAYED_IDS {
                    l.relayed.clear();
                }
                if l.relayed.insert(session_id.clone()) {
                    learned = Some(session_id);
                }
            }
        }
        if let Some(c) = l.clients.get(sid) {
            if c.tx.try_send(ClientOut::Text(data)).is_err() {
                // 클라가 못 따라옴 → 닫기
                let _ = c.tx.try_send(ClientOut::Close("서버 중계가 밀려 연결을 정리합니다".into()));
            }
        }
        learned
    }

    fn is_relayed(&self, key: &str, session_id: &str) -> bool {
        self.lock().get(key).is_some_and(|l| l.relayed.contains(session_id))
    }

    fn client_alive(&self, key: &str, conn: u64, sid: &str) -> bool {
        self.lock().get(key).is_some_and(|l| l.conn == conn && l.clients.contains_key(sid))
    }

    /// 에이전트가 중계 세션을 닫음
    fn agent_closed_client(&self, key: &str, conn: u64, sid: &str) {
        let c = self.lock().get_mut(key).filter(|l| l.conn == conn).and_then(|l| l.clients.remove(sid));
        if let Some(c) = c {
            let _ = c.tx.try_send(ClientOut::Close(String::new()));
        }
    }

    fn kick_result(&self, key: &str, conn: u64, req: u64, r: Result<(), String>) {
        let tx = self.lock().get_mut(key).filter(|l| l.conn == conn).and_then(|l| l.kicks.remove(&req));
        if let Some(tx) = tx {
            let _ = tx.send(r);
        }
    }

    /// 클라 중계 세션 붙이기 → (에이전트 연결 번호, 에이전트로 보내는 쪽)
    fn attach_client(&self, key: &str, sid: &str, tx: mpsc::Sender<ClientOut>) -> Result<(u64, mpsc::Sender<LinkOut>), String> {
        let mut links = self.lock();
        let l = links.get_mut(key).ok_or_else(|| "에이전트가 방금 서버에서 끊겼습니다".to_string())?;
        if l.clients.len() >= MAX_CLIENTS_PER_AGENT {
            return Err(format!("이 기기의 서버 경유 연결이 너무 많습니다 (최대 {MAX_CLIENTS_PER_AGENT})"));
        }
        l.clients.insert(sid.to_string(), ClientRelay { tx });
        Ok((l.conn, l.tx.clone()))
    }

    /// 클라 중계 세션 떼기. 그 세션이 아직 있었으면 true (→ 에이전트에 close 를 보내야 함)
    fn detach_client(&self, key: &str, conn: u64, sid: &str) -> bool {
        self.lock().get_mut(key).filter(|l| l.conn == conn).and_then(|l| l.clients.remove(sid)).is_some()
    }

    /// 서버에서 세션 끊기 (에이전트에 kick 을 보내고 결과를 기다림)
    pub async fn kick(&self, key: &str, session: &str, by: &str) -> Result<(), String> {
        let (req, rx) = {
            let mut links = self.lock();
            let l = links.get_mut(key).ok_or_else(|| "에이전트가 서버에 연결되어 있지 않습니다".to_string())?;
            let req = self.next_id();
            let (tx, rx) = oneshot::channel();
            l.kicks.insert(req, tx);
            let m = enc(&ServerToAgent::Kick { req, id: session.to_string(), by: by.to_string() });
            if l.tx.try_send(LinkOut::Text(m)).is_err() {
                l.kicks.remove(&req);
                return Err("에이전트 연결이 밀려 있습니다".into());
            }
            (req, rx)
        };
        match tokio::time::timeout(KICK_TIMEOUT, rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => Err("에이전트 연결이 끊겼습니다".into()),
            Err(_) => {
                if let Some(l) = self.lock().get_mut(key) {
                    l.kicks.remove(&req);
                }
                Err("에이전트가 응답하지 않습니다".into())
            }
        }
    }

    /// 모든 에이전트 연결 닫기 (서버 종료)
    pub fn close_all(&self) {
        let all: Vec<Link> = self.lock().drain().map(|(_, l)| l).collect();
        for l in all {
            close_link(l, "TailDesk 서버가 종료되었습니다");
        }
    }
}

fn close_link(l: Link, reason: &str) {
    for (_, c) in l.clients {
        let _ = c.tx.try_send(ClientOut::Close(reason.to_string()));
    }
    for (_, k) in l.kicks {
        let _ = k.send(Err("에이전트 연결이 끊겼습니다".into()));
    }
    let _ = l.tx.try_send(LinkOut::Close);
}

// ───────────── 에이전트 연결 /agent ─────────────

pub async fn agent_ws(State(app): State<Arc<App>>, ConnectInfo(addr): ConnectInfo<SocketAddr>, ws: WebSocketUpgrade) -> Response {
    ws.max_message_size(4 << 20).on_upgrade(move |socket| agent_session(app, socket, addr))
}

async fn read_register(rx: &mut futures::stream::SplitStream<WebSocket>) -> Option<(HostInfo, u16)> {
    while let Some(Ok(m)) = rx.next().await {
        match m {
            Message::Text(t) => match serde_json::from_str::<AgentToServer>(t.as_str()) {
                Ok(AgentToServer::Register { host, port, .. }) => return Some((host, port)),
                _ => continue,
            },
            Message::Close(_) => return None,
            _ => continue,
        }
    }
    None
}

/// 에이전트를 부를 주소: 테일넷 주소로 붙었으면 그 주소, 아니면(루프백 등) 에이전트가 알려 준 테일넷 IPv4
fn agent_ip(conn_ip: IpAddr, host: &HostInfo) -> IpAddr {
    if taildesk_proto::net::is_tailnet(conn_ip) {
        return conn_ip;
    }
    host.tailscale_ips
        .iter()
        .filter_map(|s| s.parse::<IpAddr>().ok())
        .find(|ip| ip.is_ipv4() && taildesk_proto::net::is_tailnet(*ip))
        .unwrap_or(conn_ip)
}

async fn agent_session(app: Arc<App>, socket: WebSocket, addr: SocketAddr) {
    let conn_ip = taildesk_proto::net::canonical(addr.ip());
    let (mut wtx, mut wrx) = socket.split();
    let Ok(Some((host, port))) = tokio::time::timeout(REGISTER_TIMEOUT, read_register(&mut wrx)).await else {
        tracing::debug!("에이전트 {conn_ip}: register 없이 끊김");
        return;
    };
    let port = if port == 0 { taildesk_proto::DEFAULT_PORT } else { port };
    let ip = agent_ip(conn_ip, &host);
    let key = agent_key(ip, port);
    let ip_s = ip.to_string();
    let id = device_id(&ip_s, port);
    let conn = app.hub.next_id();
    let (tx, mut rx) = mpsc::channel::<LinkOut>(LINK_QUEUE);
    tracing::info!("에이전트 등록: {} ({key}, {} {}, 버전 {})", host.name, host.os, host.os_version, host.version);
    let live: Vec<String> = host.sessions.iter().map(|s| s.id.clone()).collect();
    app.registry.agent_seen(&key, &ip_s, port, &host);
    app.history.reconcile(&id, &live, now_ms());
    app.hub.attach(
        &key,
        Link { conn, tx: tx.clone(), id: id.clone(), host: host.clone(), clients: HashMap::new(), kicks: HashMap::new(), relayed: HashSet::new() },
    );
    let mut name = host.name.clone();
    let welcome = enc(&ServerToAgent::Welcome { server: app.server_info(), id: id.clone(), ice: app.ice() });
    let _ = tx.try_send(LinkOut::Text(welcome));

    // 쓰기 태스크
    let writer = tokio::spawn(async move {
        while let Some(m) = rx.recv().await {
            let msg = match m {
                LinkOut::Text(t) => Message::Text(t.into()),
                LinkOut::Ping => Message::Ping(Bytes::new()),
                LinkOut::Close => {
                    let _ = tokio::time::timeout(Duration::from_secs(2), wtx.send(Message::Close(None))).await;
                    break;
                }
            };
            if !matches!(tokio::time::timeout(SEND_TIMEOUT, wtx.send(msg)).await, Ok(Ok(()))) {
                break;
            }
        }
        let _ = wtx.close().await;
    });

    let mut last_rx = Instant::now();
    let mut last_ping = Instant::now();
    let mut last_ice = Instant::now();
    let mut check = tokio::time::interval(CHECK_EVERY);
    check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let why: String = loop {
        tokio::select! {
            m = wrx.next() => {
                let m = match m {
                    Some(Ok(m)) => m,
                    Some(Err(e)) => break format!("읽기 오류: {e}"),
                    None => break "연결 닫힘".into(),
                };
                last_rx = Instant::now();
                let Message::Text(t) = m else {
                    if matches!(m, Message::Close(_)) {
                        break "에이전트가 연결을 닫음".into();
                    }
                    continue;
                };
                let msg = match serde_json::from_str::<AgentToServer>(t.as_str()) {
                    Ok(m) => m,
                    Err(e) => {
                        tracing::debug!("에이전트 {key}: 알 수 없는 메시지 ({e})");
                        continue;
                    }
                };
                match msg {
                    AgentToServer::Register { host, .. } | AgentToServer::Host { host } => {
                        name = host.name.clone();
                        app.registry.agent_seen(&key, &ip_s, port, &host);
                        app.hub.update_host(&key, conn, host);
                    }
                    AgentToServer::SessionStart { session } => {
                        let relayed = app.hub.is_relayed(&key, &session.id);
                        tracing::info!("세션 시작 기록: {} ← {}({}) {}", name, session.device, session.user, if relayed { "[서버 경유]" } else { "" });
                        app.history.start(&Target { id: &id, name: &name }, &session, relayed);
                    }
                    AgentToServer::SessionEnd { session, at } => {
                        let relayed = app.hub.is_relayed(&key, &session.id);
                        app.history.end(&Target { id: &id, name: &name }, &session, at, relayed);
                    }
                    AgentToServer::Sig { sid, data } => {
                        if let Some(sess) = app.hub.to_client(&key, conn, &sid, data) {
                            app.history.mark_relayed(&id, &sess);
                        }
                    }
                    AgentToServer::Ping { sid } => {
                        if app.hub.client_alive(&key, conn, &sid) {
                            let _ = tx.try_send(LinkOut::Text(enc(&ServerToAgent::Pong { sid })));
                        }
                    }
                    AgentToServer::Close { sid } => app.hub.agent_closed_client(&key, conn, &sid),
                    AgentToServer::KickResult { req, ok, error } => app.hub.kick_result(&key, conn, req, if ok { Ok(()) } else { Err(error) }),
                }
            }
            _ = check.tick() => {
                if tx.is_closed() {
                    break "쓰기 실패".into();
                }
                if last_rx.elapsed() > RX_TIMEOUT {
                    break format!("{}초 동안 응답 없음", RX_TIMEOUT.as_secs());
                }
                if last_ping.elapsed() >= PING_EVERY {
                    last_ping = Instant::now();
                    let _ = tx.try_send(LinkOut::Ping);
                }
                if last_ice.elapsed() >= ICE_REFRESH {
                    last_ice = Instant::now();
                    if let Some(ice) = app.ice() {
                        let _ = tx.try_send(LinkOut::Text(enc(&ServerToAgent::Ice { ice })));
                    }
                }
                // 다른 연결로 바뀌었으면 끝
                if !app.hub.client_alive_link(&key, conn) {
                    break "새 연결로 바뀜".into();
                }
            }
        }
    };
    if app.hub.detach(&key, conn) {
        app.registry.agent_gone(&key);
        tracing::info!("에이전트 연결 끊김: {name} ({key}) — {why}");
    }
    let _ = tx.try_send(LinkOut::Close);
    drop(tx);
    let _ = tokio::time::timeout(Duration::from_secs(3), writer).await;
}

impl Hub {
    fn client_alive_link(&self, key: &str, conn: u64) -> bool {
        self.lock().get(key).is_some_and(|l| l.conn == conn)
    }
}

// ───────────── 서버 경유 클라 연결 /ws/{기기} ─────────────

pub async fn client_ws(State(app): State<Arc<App>>, ConnectInfo(addr): ConnectInfo<SocketAddr>, Path(id): Path<String>, ws: WebSocketUpgrade) -> Response {
    ws.max_message_size(1 << 20).on_upgrade(move |socket| client_session(app, socket, addr, id))
}

async fn send_error(wtx: &mut futures::stream::SplitSink<WebSocket, Message>, message: String) {
    if let Ok(t) = serde_json::to_string(&AgentSignal::Error { message }) {
        let _ = tokio::time::timeout(SEND_TIMEOUT, wtx.send(Message::Text(t.into()))).await;
    }
    let _ = tokio::time::timeout(Duration::from_secs(2), wtx.send(Message::Close(None))).await;
}

async fn client_session(app: Arc<App>, socket: WebSocket, addr: SocketAddr, id: String) {
    let ip = taildesk_proto::net::canonical(addr.ip());
    let (mut wtx, mut wrx) = socket.split();
    let connected = app.hub.connected();
    let Some(key) = app.registry.resolve(&id, &connected).or_else(|| app.hub.key_of_device(&id)) else {
        tracing::info!("서버 경유 접속 거절: {ip} → '{id}' (서버에 연결된 에이전트 없음)");
        send_error(&mut wtx, format!("'{id}' 의 TailDesk 에이전트가 서버에 연결되어 있지 않습니다 (에이전트가 꺼져 있거나 서버를 지원하지 않는 예전 버전)")).await;
        return;
    };
    let whois = app.ts.whois(ip, &app.name()).await;
    let sid = format!("r-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
    let (ctx, mut crx) = mpsc::channel::<ClientOut>(CLIENT_QUEUE);
    let (conn, agent_tx) = match app.hub.attach_client(&key, &sid, ctx) {
        Ok(x) => x,
        Err(e) => {
            send_error(&mut wtx, e).await;
            return;
        }
    };
    tracing::info!("서버 경유 세션 {sid}: {}({}) {ip} → {key}", whois.device, whois.user);
    let open = enc(&ServerToAgent::Open { sid: sid.clone(), addr: ip.to_string(), device: whois.device, user: whois.user });
    let _ = agent_tx.try_send(LinkOut::Text(open));

    let mut last_rx = Instant::now();
    let mut last_ping = Instant::now();
    let mut check = tokio::time::interval(CHECK_EVERY);
    check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut close_reason = String::new();
    loop {
        tokio::select! {
            m = wrx.next() => {
                let Some(Ok(m)) = m else { break };
                last_rx = Instant::now();
                match m {
                    Message::Text(t) => {
                        if t.len() > MAX_SIG {
                            continue;
                        }
                        let m = enc(&ServerToAgent::Sig { sid: sid.clone(), data: t.as_str().to_owned() });
                        if agent_tx.try_send(LinkOut::Text(m)).is_err() {
                            close_reason = "에이전트 연결이 밀려 있습니다".into();
                            break;
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
            c = crx.recv() => {
                match c {
                    Some(ClientOut::Text(t)) => {
                        if !matches!(tokio::time::timeout(SEND_TIMEOUT, wtx.send(Message::Text(t.into()))).await, Ok(Ok(()))) {
                            break;
                        }
                    }
                    Some(ClientOut::Close(reason)) => {
                        close_reason = reason;
                        break;
                    }
                    None => break,
                }
            }
            _ = check.tick() => {
                if last_rx.elapsed() > RX_TIMEOUT {
                    break;
                }
                if last_ping.elapsed() >= PING_EVERY {
                    last_ping = Instant::now();
                    if !matches!(tokio::time::timeout(SEND_TIMEOUT, wtx.send(Message::Ping(Bytes::new()))).await, Ok(Ok(()))) {
                        break;
                    }
                }
            }
        }
    }
    if app.hub.detach_client(&key, conn, &sid) {
        let _ = agent_tx.try_send(LinkOut::Text(enc(&ServerToAgent::Close { sid: sid.clone(), reason: String::new() })));
    }
    if close_reason.is_empty() {
        let _ = tokio::time::timeout(Duration::from_secs(2), wtx.send(Message::Close(None))).await;
    } else {
        send_error(&mut wtx, close_reason).await;
    }
    tracing::debug!("서버 경유 세션 {sid} 끝");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_ip_choice() {
        let h = HostInfo { tailscale_ips: vec!["fd7a::1".into(), "100.64.0.7".into()], ..Default::default() };
        assert_eq!(agent_ip("100.64.0.9".parse().unwrap(), &h).to_string(), "100.64.0.9");
        assert_eq!(agent_ip("127.0.0.1".parse().unwrap(), &h).to_string(), "100.64.0.7");
        assert_eq!(agent_ip("127.0.0.1".parse().unwrap(), &HostInfo::default()).to_string(), "127.0.0.1");
    }
}
