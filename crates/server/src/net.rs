//! 소켓 바인드 도우미. 리눅스는 IP_FREEBIND 를 켜서 테일넷 주소가 아직 안 올라왔어도(부팅 직후 tailscaled 보다
//! 서버가 먼저 뜬 경우) 바인드되고, 주소가 생기면 그때부터 받는다.

use std::net::SocketAddr;

use socket2::{Domain, Protocol, Socket, Type};

fn prepare(s: &Socket, addr: SocketAddr) -> std::io::Result<()> {
    if addr.is_ipv6() {
        s.set_only_v6(true)?;
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        if addr.is_ipv6() {
            let _ = s.set_freebind_v6(true);
        } else {
            let _ = s.set_freebind_v4(true);
        }
    }
    s.set_nonblocking(true)?;
    Ok(())
}

pub fn tcp_listener(addr: SocketAddr) -> std::io::Result<tokio::net::TcpListener> {
    let s = Socket::new(Domain::for_address(addr), Type::STREAM, Some(Protocol::TCP))?;
    prepare(&s, addr)?;
    #[cfg(not(windows))]
    s.set_reuse_address(true)?;
    s.bind(&addr.into())?;
    s.listen(1024)?;
    tokio::net::TcpListener::from_std(s.into())
}

pub fn udp_socket(addr: SocketAddr) -> std::io::Result<tokio::net::UdpSocket> {
    let s = Socket::new(Domain::for_address(addr), Type::DGRAM, Some(Protocol::UDP))?;
    prepare(&s, addr)?;
    s.bind(&addr.into())?;
    tokio::net::UdpSocket::from_std(s.into())
}
