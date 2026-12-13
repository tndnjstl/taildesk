//! 내장 TURN 서버 (hbbr 역할) — webrtc-rs 의 `turn` crate (webrtc 0.12 와 같은 0.9).
//!
//! - UDP 와 TCP(RFC 8656 의 TCP 위 TURN: 제어는 TCP, 릴레이는 UDP) 둘 다 `3478` 에서 받는다.
//! - 자격 = TURN REST 방식: 사용자명 = 만료 유닉스 초, 비밀번호 = base64(HMAC-SHA1(비밀키, 사용자명)).
//!   비밀키는 서버 데이터 폴더의 `turn-secret` (처음 실행할 때 만든다, 저장소에 넣지 않음).
//! - 테일넷·루프백 주소만: 요청 주소([`TailnetAuth`]), 릴레이 상대(peer)·릴레이 소켓 모두 [`FilteredConn`] 으로 거른다
//!   → 랜이나 인터넷으로 새는 열린 릴레이가 되지 않는다.
//! - 릴레이 포트: 설정한 범위(기본 49160-49200)에서 고른다.

use std::any::Any;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use taildesk_proto::server::{IceConfig, IceServer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::{Mutex, Notify};
use turn::auth::{generate_long_term_credentials, AuthHandler, LongTermAuthHandler};
use turn::relay::RelayAddressGenerator;
use turn::server::config::{ConnConfig, ServerConfig};
use turn::server::Server;
use webrtc_util::Conn;

/// TURN realm
pub const REALM: &str = "taildesk";
/// 자격 유효 시간 (클라·에이전트 공통). 세션이 이보다 길면 TURN 할당 갱신이 실패해 클라가 다시 연결한다.
pub const CRED_TTL: Duration = Duration::from_secs(3 * 24 * 3600);
/// 동시 TCP TURN 연결 상한
const MAX_TCP: usize = 128;
/// TCP TURN 연결에서 이 시간 동안 아무것도 안 오면 닫는다 (할당 갱신은 몇 분마다 옴)
const TCP_IDLE: Duration = Duration::from_secs(15 * 60);
/// TURN 메시지 하나 상한 (STUN 헤더 20 + 길이 16비트)
const MAX_FRAME: usize = 20 + 65535 + 4;

pub struct TurnConfig {
    /// TURN 을 받을 IPv4 주소들 (테일넷 주소 + 루프백)
    pub listen: Vec<IpAddr>,
    pub port: u16,
    /// 클라·에이전트에 알려 주고 릴레이 소켓을 묶을 주소 (서버의 테일넷 IPv4)
    pub relay_ip: IpAddr,
    /// 릴레이 UDP 포트 범위 (None = 아무 빈 포트)
    pub relay_ports: Option<(u16, u16)>,
    pub secret: String,
    pub allow_any_ip: bool,
}

pub struct Turn {
    pub secret: String,
    /// 알려 줄 URL (`turn:IP:3478?transport=udp`, `…tcp`)
    pub urls: Vec<String>,
    _udp: Vec<Server>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Turn {
    /// 새 ICE 설정 (시간 제한 자격)
    pub fn ice_config(&self) -> IceConfig {
        let (username, credential) = generate_long_term_credentials(&self.secret, CRED_TTL).unwrap_or_default();
        let expires = username.parse::<u64>().unwrap_or(0) * 1000;
        IceConfig { ice_servers: vec![IceServer { urls: self.urls.clone(), username, credential }], ttl: CRED_TTL.as_secs(), expires }
    }

    pub fn stop(&self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

/// 비밀키 읽기 (없으면 만들어 0600 으로 저장)
pub fn load_secret(path: &Path) -> anyhow::Result<String> {
    if let Ok(s) = std::fs::read_to_string(path) {
        let s = s.trim().to_string();
        if s.len() >= 32 {
            return Ok(s);
        }
    }
    let s = format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
    std::fs::write(path, &s).map_err(|e| anyhow::anyhow!("TURN 비밀키를 저장할 수 없습니다 ({}): {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    tracing::info!("TURN 비밀키를 새로 만들었습니다: {}", path.display());
    Ok(s)
}

fn allowed(allow_any: bool, ip: IpAddr) -> bool {
    allow_any || taildesk_proto::net::is_allowed(ip)
}

/// 테일넷·루프백에서 온 요청만, 자격은 TURN REST (만료 시각 확인 + HMAC).
pub struct TailnetAuth {
    inner: LongTermAuthHandler,
    allow_any: bool,
}

impl AuthHandler for TailnetAuth {
    fn auth_handle(&self, username: &str, realm: &str, src_addr: SocketAddr) -> Result<Vec<u8>, turn::Error> {
        if !allowed(self.allow_any, src_addr.ip()) {
            return Err(turn::Error::Other(format!("테일넷 주소가 아님: {src_addr}")));
        }
        self.inner.auth_handle(username, realm, src_addr)
    }
}

/// 테일넷·루프백이 아닌 상대와는 주고받지 않는 UDP 소켓 (TURN 수신 소켓·릴레이 소켓 공통).
pub struct FilteredConn {
    sock: UdpSocket,
    allow_any: bool,
}

#[async_trait]
impl Conn for FilteredConn {
    async fn connect(&self, addr: SocketAddr) -> webrtc_util::Result<()> {
        Ok(self.sock.connect(addr).await?)
    }
    async fn recv(&self, buf: &mut [u8]) -> webrtc_util::Result<usize> {
        Ok(self.sock.recv(buf).await?)
    }
    async fn recv_from(&self, buf: &mut [u8]) -> webrtc_util::Result<(usize, SocketAddr)> {
        loop {
            match self.sock.recv_from(buf).await {
                Ok((n, a)) if allowed(self.allow_any, a.ip()) => return Ok((n, a)),
                Ok(_) => continue,
                // ICMP 로 생긴 일시 오류 (상대 포트 닫힘 등) 로 수신 루프가 죽지 않게
                Err(e) if matches!(e.kind(), std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionRefused) => continue,
                Err(e) => return Err(e.into()),
            }
        }
    }
    async fn send(&self, buf: &[u8]) -> webrtc_util::Result<usize> {
        Ok(self.sock.send(buf).await?)
    }
    async fn send_to(&self, buf: &[u8], target: SocketAddr) -> webrtc_util::Result<usize> {
        if !allowed(self.allow_any, target.ip()) {
            tracing::debug!("TURN: 테일넷 밖 주소 {target} 로 보내기 거절");
            return Ok(buf.len());
        }
        Ok(self.sock.send_to(buf, target).await?)
    }
    fn local_addr(&self) -> webrtc_util::Result<SocketAddr> {
        Ok(self.sock.local_addr()?)
    }
    fn remote_addr(&self) -> Option<SocketAddr> {
        None
    }
    async fn close(&self) -> webrtc_util::Result<()> {
        Ok(())
    }
    fn as_any(&self) -> &(dyn Any + Send + Sync) {
        self
    }
}

/// 릴레이 소켓 만들기: 서버의 테일넷 주소, 정해진 포트 범위.
#[derive(Clone)]
pub struct RelayGen {
    relay_ip: IpAddr,
    ports: Option<(u16, u16)>,
    allow_any: bool,
}

#[async_trait]
impl RelayAddressGenerator for RelayGen {
    fn validate(&self) -> Result<(), turn::Error> {
        Ok(())
    }

    async fn allocate_conn(&self, use_ipv4: bool, requested_port: u16) -> Result<(Arc<dyn Conn + Send + Sync>, SocketAddr), turn::Error> {
        if use_ipv4 != self.relay_ip.is_ipv4() {
            return Err(turn::Error::Other("이 TURN 서버는 IPv4 릴레이만 합니다".into()));
        }
        let bind = |port: u16| UdpSocket::bind(SocketAddr::new(self.relay_ip, port));
        let sock = if requested_port != 0 {
            bind(requested_port).await?
        } else if let Some((lo, hi)) = self.ports {
            let n = (hi - lo) as u32 + 1;
            let start = (uuid::Uuid::new_v4().as_u128() % n as u128) as u32;
            let mut found = None;
            for i in 0..n {
                let port = lo + ((start + i) % n) as u16;
                if let Ok(s) = bind(port).await {
                    found = Some(s);
                    break;
                }
            }
            found.ok_or_else(|| turn::Error::Other(format!("릴레이 포트({lo}-{hi})가 모두 쓰이고 있습니다")))?
        } else {
            bind(0).await?
        };
        let local = sock.local_addr()?;
        tracing::debug!("TURN 릴레이 할당: {local}");
        Ok((Arc::new(FilteredConn { sock, allow_any: self.allow_any }), SocketAddr::new(self.relay_ip, local.port())))
    }
}

/// TCP 위의 TURN: STUN 메시지·ChannelData 를 스트림에서 잘라 [`Conn`] 처럼 보이게 한다 (연결 하나 = Conn 하나).
pub struct TcpTurnConn {
    rd: Mutex<(OwnedReadHalf, Vec<u8>)>,
    wr: Mutex<OwnedWriteHalf>,
    local: SocketAddr,
    peer: SocketAddr,
    closed: Notify,
}

/// 버퍼 맨 앞 메시지의 (전체 길이, 패딩 뺀 길이). 아직 모르면 Ok(None), 형식이 틀리면 Err.
fn frame_len(b: &[u8]) -> Result<Option<(usize, usize)>, ()> {
    if b.len() < 4 {
        return Ok(None);
    }
    let len = u16::from_be_bytes([b[2], b[3]]) as usize;
    match b[0] {
        // STUN (앞 두 비트 00): 헤더 20 + 길이 (길이는 이미 4의 배수)
        0x00..=0x3F => Ok(Some((20 + len, 20 + len))),
        // ChannelData (0x40~0x7F): 헤더 4 + 길이, TCP 에서는 4바이트 배수로 패딩
        0x40..=0x7F => Ok(Some((4 + len.div_ceil(4) * 4, 4 + len))),
        _ => Err(()),
    }
}

impl TcpTurnConn {
    fn new(stream: TcpStream) -> std::io::Result<TcpTurnConn> {
        let local = stream.local_addr()?;
        let peer = stream.peer_addr()?;
        let _ = stream.set_nodelay(true);
        let (r, w) = stream.into_split();
        Ok(TcpTurnConn { rd: Mutex::new((r, Vec::with_capacity(4096))), wr: Mutex::new(w), local, peer, closed: Notify::new() })
    }
}

fn io_err(kind: std::io::ErrorKind, msg: &str) -> webrtc_util::Error {
    std::io::Error::new(kind, msg.to_string()).into()
}

#[async_trait]
impl Conn for TcpTurnConn {
    async fn connect(&self, _addr: SocketAddr) -> webrtc_util::Result<()> {
        Ok(())
    }
    async fn recv(&self, buf: &mut [u8]) -> webrtc_util::Result<usize> {
        Ok(self.recv_from(buf).await?.0)
    }
    async fn recv_from(&self, buf: &mut [u8]) -> webrtc_util::Result<(usize, SocketAddr)> {
        let mut g = self.rd.lock().await;
        let (rd, pending) = &mut *g;
        loop {
            match frame_len(pending) {
                Err(()) => return Err(io_err(std::io::ErrorKind::InvalidData, "TURN TCP: 알 수 없는 메시지")),
                Ok(Some((total, used))) if pending.len() >= total => {
                    let frame: Vec<u8> = pending.drain(..total).take(used).collect();
                    if frame.len() > buf.len() {
                        continue; // 너무 큰 메시지는 버림
                    }
                    buf[..frame.len()].copy_from_slice(&frame);
                    return Ok((frame.len(), self.peer));
                }
                Ok(Some((total, _))) if total > MAX_FRAME => return Err(io_err(std::io::ErrorKind::InvalidData, "TURN TCP: 메시지가 너무 큼")),
                _ => {}
            }
            let mut tmp = [0u8; 4096];
            let n = match tokio::time::timeout(TCP_IDLE, rd.read(&mut tmp)).await {
                Ok(Ok(0)) => return Err(io_err(std::io::ErrorKind::UnexpectedEof, "TURN TCP: 연결 닫힘")),
                Ok(Ok(n)) => n,
                Ok(Err(e)) => return Err(e.into()),
                Err(_) => return Err(io_err(std::io::ErrorKind::TimedOut, "TURN TCP: 오래 쉼")),
            };
            pending.extend_from_slice(&tmp[..n]);
        }
    }
    async fn send(&self, buf: &[u8]) -> webrtc_util::Result<usize> {
        self.send_to(buf, self.peer).await
    }
    async fn send_to(&self, buf: &[u8], _target: SocketAddr) -> webrtc_util::Result<usize> {
        let mut w = self.wr.lock().await;
        match tokio::time::timeout(Duration::from_secs(10), w.write_all(buf)).await {
            Ok(Ok(())) => Ok(buf.len()),
            Ok(Err(e)) => Err(e.into()),
            Err(_) => Err(io_err(std::io::ErrorKind::TimedOut, "TURN TCP: 쓰기 시간 초과")),
        }
    }
    fn local_addr(&self) -> webrtc_util::Result<SocketAddr> {
        Ok(self.local)
    }
    fn remote_addr(&self) -> Option<SocketAddr> {
        Some(self.peer)
    }
    async fn close(&self) -> webrtc_util::Result<()> {
        self.closed.notify_one();
        let _ = self.wr.lock().await.shutdown().await;
        Ok(())
    }
    fn as_any(&self) -> &(dyn Any + Send + Sync) {
        self
    }
}

fn server_config(conn: Arc<dyn Conn + Send + Sync>, relay: &RelayGen, auth: &Arc<TailnetAuth>) -> ServerConfig {
    ServerConfig {
        conn_configs: vec![ConnConfig { conn, relay_addr_generator: Box::new(relay.clone()) }],
        realm: REALM.to_string(),
        auth_handler: auth.clone(),
        channel_bind_timeout: Duration::from_secs(0),
        alloc_close_notify: None,
    }
}

/// TURN 시작 (UDP + TCP). 주소 하나라도 못 열면 그 주소만 건너뛴다(경고).
pub async fn start(cfg: TurnConfig) -> anyhow::Result<Turn> {
    let auth = Arc::new(TailnetAuth { inner: LongTermAuthHandler::new(cfg.secret.clone()), allow_any: cfg.allow_any_ip });
    let relay = RelayGen { relay_ip: cfg.relay_ip, ports: cfg.relay_ports, allow_any: cfg.allow_any_ip };
    let mut udp_servers = Vec::new();
    let mut tasks = Vec::new();
    let mut opened = Vec::new();
    for ip in cfg.listen.iter().copied().filter(IpAddr::is_ipv4) {
        let addr = SocketAddr::new(ip, cfg.port);
        // UDP
        match crate::net::udp_socket(addr) {
            Ok(sock) => {
                let conn: Arc<dyn Conn + Send + Sync> = Arc::new(FilteredConn { sock, allow_any: cfg.allow_any_ip });
                udp_servers.push(Server::new(server_config(conn, &relay, &auth)).await?);
                opened.push(format!("{addr}/udp"));
            }
            Err(e) => tracing::warn!("TURN UDP {addr} 을(를) 열 수 없습니다: {e}"),
        }
        // TCP
        match crate::net::tcp_listener(addr) {
            Ok(l) => {
                opened.push(format!("{addr}/tcp"));
                let relay = relay.clone();
                let auth = auth.clone();
                let allow_any = cfg.allow_any_ip;
                tasks.push(tokio::spawn(async move {
                    let active = Arc::new(AtomicUsize::new(0));
                    loop {
                        let (stream, peer) = match l.accept().await {
                            Ok(x) => x,
                            Err(e) => {
                                tracing::debug!("TURN TCP accept 오류: {e}");
                                tokio::time::sleep(Duration::from_millis(200)).await;
                                continue;
                            }
                        };
                        if !allowed(allow_any, peer.ip()) || active.load(Ordering::Relaxed) >= MAX_TCP {
                            continue; // 그냥 닫는다
                        }
                        let Ok(conn) = TcpTurnConn::new(stream) else { continue };
                        let conn = Arc::new(conn);
                        let dynconn: Arc<dyn Conn + Send + Sync> = conn.clone();
                        let cfg = server_config(dynconn, &relay, &auth);
                        let active = active.clone();
                        active.fetch_add(1, Ordering::Relaxed);
                        tokio::spawn(async move {
                            match Server::new(cfg).await {
                                Ok(server) => {
                                    conn.closed.notified().await;
                                    let _ = tokio::time::timeout(Duration::from_secs(3), server.close()).await;
                                }
                                Err(e) => tracing::warn!("TURN TCP 서버 만들기 실패: {e}"),
                            }
                            active.fetch_sub(1, Ordering::Relaxed);
                        });
                    }
                }));
            }
            Err(e) => tracing::warn!("TURN TCP {addr} 을(를) 열 수 없습니다: {e}"),
        }
    }
    if opened.is_empty() {
        anyhow::bail!("TURN 을 열 수 있는 주소가 없습니다 (포트 {})", cfg.port);
    }
    let ip = cfg.relay_ip;
    let urls = vec![format!("turn:{ip}:{}?transport=udp", cfg.port), format!("turn:{ip}:{}?transport=tcp", cfg.port)];
    let range = cfg.relay_ports.map(|(a, b)| format!("{a}-{b}")).unwrap_or_else(|| "임의".into());
    tracing::info!("TURN: {} — 릴레이 {ip} 포트 {range}", opened.join(", "));
    Ok(Turn { secret: cfg.secret, urls, _udp: udp_servers, tasks })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames() {
        assert_eq!(frame_len(&[0, 1]), Ok(None));
        // STUN Binding (길이 8)
        assert_eq!(frame_len(&[0x00, 0x01, 0x00, 0x08]), Ok(Some((28, 28))));
        // ChannelData 길이 5 → 8 바이트로 패딩
        assert_eq!(frame_len(&[0x40, 0x00, 0x00, 0x05]), Ok(Some((12, 9))));
        assert_eq!(frame_len(&[0x40, 0x00, 0x00, 0x08]), Ok(Some((12, 12))));
        assert_eq!(frame_len(&[0x80, 0, 0, 0]), Err(()));
    }

    #[test]
    fn auth_rejects_outside_tailnet() {
        let a = TailnetAuth { inner: LongTermAuthHandler::new("s".repeat(40)), allow_any: false };
        let (u, p) = generate_long_term_credentials(&"s".repeat(40), Duration::from_secs(60)).unwrap();
        let key = a.auth_handle(&u, REALM, "100.64.0.5:5000".parse().unwrap()).unwrap();
        assert_eq!(key, turn::auth::generate_auth_key(&u, REALM, &p));
        assert!(a.auth_handle(&u, REALM, "192.168.0.5:5000".parse().unwrap()).is_err());
        let (old, _) = generate_long_term_credentials(&"s".repeat(40), Duration::ZERO).unwrap();
        std::thread::sleep(Duration::from_millis(1100));
        assert!(a.auth_handle(&old, REALM, "127.0.0.1:5000".parse().unwrap()).is_err(), "만료된 자격");
    }
}
