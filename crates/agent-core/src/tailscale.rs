//! tailscale CLI 연동: `whois`(접속자 기기·사용자), `status`(내 정보·피어 목록).
//!
//! tailscale 이 없거나 실패해도 에이전트는 동작해야 한다 → 모든 함수는 실패 시 None/기본값.

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::Value;

/// whois 결과.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Whois {
    pub device: String,
    pub user: String,
}

/// status 의 기기 하나.
#[derive(Debug, Clone, Default)]
pub struct Node {
    /// OS 호스트 이름 (tailscale HostName)
    pub host_name: String,
    /// MagicDNS 이름 (끝의 점 제외)
    pub dns_name: String,
    pub os: String,
    pub ips: Vec<String>,
    pub online: bool,
}

impl Node {
    /// tailscale 기기 이름 (MagicDNS 첫 부분, 없으면 HostName).
    pub fn short_name(&self) -> String {
        let first = self.dns_name.split('.').next().unwrap_or("");
        if !first.is_empty() {
            first.to_string()
        } else {
            self.host_name.clone()
        }
    }

    pub fn ipv4(&self) -> Option<String> {
        self.ips.iter().find(|ip| ip.parse::<std::net::Ipv4Addr>().is_ok()).cloned()
    }
}

#[derive(Debug, Clone, Default)]
pub struct Status {
    pub me: Node,
    pub peers: Vec<Node>,
}

const WHOIS_TTL: Duration = Duration::from_secs(5 * 60);
const WHOIS_FAIL_TTL: Duration = Duration::from_secs(30);
/// 캐시 상한 (몇 주 무중단 실행에서도 무한히 커지지 않게)
const WHOIS_MAX: usize = 256;
const EXEC_TIMEOUT: Duration = Duration::from_secs(4);

pub struct Tailscale {
    bin: Option<PathBuf>,
    /// ip → (만료 시각, 결과)
    cache: Mutex<HashMap<IpAddr, (Instant, Whois)>>,
}

impl Tailscale {
    pub fn new(explicit: Option<PathBuf>) -> Self {
        let bin = match explicit {
            Some(p) => Some(p),
            None => find_bin(),
        };
        match &bin {
            Some(p) => tracing::info!("tailscale CLI: {}", p.display()),
            None => tracing::warn!("tailscale CLI 를 찾지 못했습니다 — 접속자 이름은 주소로, 피어 목록은 자신만 표시합니다"),
        }
        Self { bin, cache: Mutex::new(HashMap::new()) }
    }

    async fn exec(&self, args: &[&str]) -> Option<Vec<u8>> {
        let bin = self.bin.as_ref()?;
        let mut cmd = tokio::process::Command::new(bin);
        cmd.args(args).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null()).kill_on_drop(true);
        #[cfg(windows)]
        {
            // CREATE_NO_WINDOW: 서비스/백그라운드에서 콘솔 창이 번쩍이지 않게
            cmd.creation_flags(0x0800_0000);
        }
        let out = match tokio::time::timeout(EXEC_TIMEOUT, cmd.output()).await {
            Ok(Ok(o)) => o,
            Ok(Err(e)) => {
                tracing::debug!("tailscale {:?} 실행 실패: {e}", args);
                return None;
            }
            Err(_) => {
                tracing::debug!("tailscale {:?} 시간 초과", args);
                return None;
            }
        };
        if !out.status.success() {
            tracing::debug!("tailscale {:?} 종료 코드 {:?}", args, out.status.code());
            return None;
        }
        Some(out.stdout)
    }

    /// 접속자 확인. 루프백은 "이 PC"/"local". 주소별 5분 캐시(실패는 30초).
    pub async fn whois(&self, ip: IpAddr) -> Whois {
        let ip = taildesk_proto::net::canonical(ip);
        if taildesk_proto::net::is_loopback(ip) {
            return Whois { device: "이 PC".into(), user: "local".into() };
        }
        let now = Instant::now();
        if let Some((exp, w)) = self.cache.lock().unwrap().get(&ip) {
            if *exp > now {
                return w.clone();
            }
        }
        let ip_s = ip.to_string();
        let (w, ttl) = match self.exec(&["whois", "--json", &ip_s]).await.and_then(|b| parse_whois(&b)) {
            Some(w) => (w, WHOIS_TTL),
            None => (Whois { device: ip_s.clone(), user: String::new() }, WHOIS_FAIL_TTL),
        };
        let mut c = self.cache.lock().unwrap();
        if c.len() >= WHOIS_MAX {
            let now = Instant::now();
            c.retain(|_, (exp, _)| *exp > now);
            if c.len() >= WHOIS_MAX {
                c.clear();
            }
        }
        c.insert(ip, (Instant::now() + ttl, w.clone()));
        w
    }

    /// 만료된 캐시 정리 (주기적으로 호출).
    pub fn purge(&self) {
        let now = Instant::now();
        self.cache.lock().unwrap().retain(|_, (exp, _)| *exp > now);
    }

    #[cfg(test)]
    fn cache_len(&self) -> usize {
        self.cache.lock().unwrap().len()
    }

    /// `tailscale status --json`.
    pub async fn status(&self) -> Option<Status> {
        let b = self.exec(&["status", "--json"]).await?;
        parse_status(&b)
    }
}

fn str_of(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_string()
}

pub fn parse_whois(b: &[u8]) -> Option<Whois> {
    let v: Value = serde_json::from_slice(b).ok()?;
    let node = v.get("Node")?;
    let mut device = str_of(node, "ComputedName");
    if device.is_empty() {
        device = node.get("Hostinfo").map(|h| str_of(h, "Hostname")).unwrap_or_default();
    }
    if device.is_empty() {
        device = str_of(node, "Name").split('.').next().unwrap_or("").to_string();
    }
    let user = v.get("UserProfile").map(|u| str_of(u, "LoginName")).unwrap_or_default();
    Some(Whois { device, user })
}

fn parse_node(v: &Value) -> Node {
    Node {
        host_name: str_of(v, "HostName"),
        dns_name: str_of(v, "DNSName").trim_end_matches('.').to_string(),
        os: str_of(v, "OS"),
        ips: v
            .get("TailscaleIPs")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
            .unwrap_or_default(),
        online: v.get("Online").and_then(Value::as_bool).unwrap_or(false),
    }
}

pub fn parse_status(b: &[u8]) -> Option<Status> {
    let v: Value = serde_json::from_slice(b).ok()?;
    let mut me = parse_node(v.get("Self")?);
    me.online = true;
    let mut peers: Vec<Node> = v
        .get("Peer")
        .and_then(Value::as_object)
        .map(|m| m.values().map(parse_node).collect())
        .unwrap_or_default();
    peers.sort_by(|a, b| a.short_name().cmp(&b.short_name()));
    Some(Status { me, peers })
}

/// OS 별 기본 위치 → PATH 순서로 tailscale CLI 를 찾는다.
fn find_bin() -> Option<PathBuf> {
    let mut cands: Vec<PathBuf> = Vec::new();
    if cfg!(windows) {
        for var in ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)"] {
            if let Ok(pf) = std::env::var(var) {
                cands.push(Path::new(&pf).join("Tailscale").join("tailscale.exe"));
            }
        }
        cands.push(PathBuf::from(r"C:\Program Files\Tailscale\tailscale.exe"));
    } else if cfg!(target_os = "macos") {
        cands.push(PathBuf::from("/usr/local/bin/tailscale"));
        cands.push(PathBuf::from("/opt/homebrew/bin/tailscale"));
        cands.push(PathBuf::from("/Applications/Tailscale.app/Contents/MacOS/Tailscale"));
    } else {
        cands.push(PathBuf::from("/usr/bin/tailscale"));
        cands.push(PathBuf::from("/usr/local/bin/tailscale"));
    }
    if let Some(p) = cands.into_iter().find(|p| p.is_file()) {
        return Some(p);
    }
    let exe = if cfg!(windows) { "tailscale.exe" } else { "tailscale" };
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(exe)).find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_whois_json() {
        let j = br#"{"Node":{"Name":"macbook-pro.tail1.ts.net.","ComputedName":"macbook-pro","Hostinfo":{"Hostname":"MacBook Pro"}},"UserProfile":{"LoginName":"me@github"}}"#;
        assert_eq!(parse_whois(j).unwrap(), Whois { device: "macbook-pro".into(), user: "me@github".into() });
        let j = br#"{"Node":{"Hostinfo":{"Hostname":"HP"}},"UserProfile":{}}"#;
        assert_eq!(parse_whois(j).unwrap(), Whois { device: "HP".into(), user: "".into() });
        assert!(parse_whois(b"nope").is_none());
    }

    #[test]
    fn parse_status_json() {
        let j = br#"{"Self":{"HostName":"MacBook Pro","DNSName":"macbook-pro.tail1.ts.net.","OS":"macOS","TailscaleIPs":["100.127.226.94","fd7a::1"],"Online":true},
                     "Peer":{"k1":{"HostName":"DESKTOP-1","DNSName":"hp-windows.tail1.ts.net.","OS":"windows","TailscaleIPs":["fd7a::2","100.126.63.121"],"Online":true},
                             "k2":{"HostName":"phone","DNSName":"","OS":"android","TailscaleIPs":["100.84.0.1"],"Online":false}}}"#;
        let s = parse_status(j).unwrap();
        assert_eq!(s.me.short_name(), "macbook-pro");
        assert_eq!(s.me.dns_name, "macbook-pro.tail1.ts.net");
        assert_eq!(s.peers.len(), 2);
        assert_eq!(s.peers[0].short_name(), "hp-windows");
        assert_eq!(s.peers[0].ipv4().as_deref(), Some("100.126.63.121"));
        assert_eq!(s.peers[1].short_name(), "phone");
        assert!(!s.peers[1].online);
    }

    #[tokio::test]
    async fn whois_loopback_and_cache_bound() {
        let ts = Tailscale { bin: None, cache: Mutex::new(HashMap::new()) };
        let w = ts.whois("127.0.0.1".parse().unwrap()).await;
        assert_eq!(w, Whois { device: "이 PC".into(), user: "local".into() });
        // CLI 가 없으면 주소를 이름으로 쓰고, 캐시는 상한을 넘지 않는다
        for i in 0..(WHOIS_MAX as u32 + 50) {
            let ip = std::net::Ipv4Addr::from(0x6440_0000u32 + i);
            let w = ts.whois(IpAddr::V4(ip)).await;
            assert_eq!(w.device, ip.to_string());
        }
        assert!(ts.cache_len() <= WHOIS_MAX);
    }
}
