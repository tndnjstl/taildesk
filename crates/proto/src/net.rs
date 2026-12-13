//! 테일넷 주소 판별. 에이전트는 테일넷(100.64.0.0/10, fd7a:115c:a1e0::/48)과 루프백만 받는다.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

pub fn is_tailnet_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 100 && (o[1] & 0xC0) == 64
}

pub fn is_tailnet_v6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    s[0] == 0xfd7a && s[1] == 0x115c && s[2] == 0xa1e0
}

/// IPv4-mapped IPv6(::ffff:100.x.y.z)도 처리.
pub fn is_tailnet(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_tailnet_v4(v4),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => is_tailnet_v4(v4),
            None => is_tailnet_v6(v6),
        },
    }
}

pub fn is_loopback(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback()),
    }
}

/// 에이전트가 받아도 되는 주소인가.
pub fn is_allowed(ip: IpAddr) -> bool {
    is_tailnet(ip) || is_loopback(ip)
}

/// 표시용으로 IPv4-mapped 를 풀어준다.
pub fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        _ => ip,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ranges() {
        assert!(is_allowed("100.126.63.121".parse().unwrap()));
        assert!(is_allowed("100.64.0.1".parse().unwrap()));
        assert!(is_allowed("100.127.255.255".parse().unwrap()));
        assert!(!is_allowed("100.128.0.1".parse().unwrap()));
        assert!(!is_allowed("100.63.0.1".parse().unwrap()));
        assert!(!is_allowed("192.168.0.10".parse().unwrap()));
        assert!(is_allowed("127.0.0.1".parse().unwrap()));
        assert!(is_allowed("::1".parse().unwrap()));
        assert!(is_allowed("::ffff:100.65.72.73".parse().unwrap()));
        assert!(!is_allowed("::ffff:10.0.0.1".parse().unwrap()));
        assert!(is_allowed("fd7a:115c:a1e0::1234".parse().unwrap()));
        assert!(!is_allowed("fd7a:115c:a1e1::1".parse().unwrap()));
    }
}
