//! 서버 기기의 tailscale CLI: `status --json`(테일넷 기기 목록·내 주소), `whois --json`(접속자 확인).
//!
//! docker 안에서는 호스트의 `/usr/bin/tailscale` 과 `/var/run/tailscale/tailscaled.sock` 을 마운트해 쓴다
//! (`deploy/server/compose.yaml`). CLI 가 없거나 실패해도 서버는 동작한다 (기기 목록은 등록된 에이전트만).

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::Value;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Whois {
    pub device: String,
    pub user: String,
}

/// status 의 기기 하나.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Node {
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
        if first.is_empty() {
            self.host_name.clone()
        } else {
            first.to_string()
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
const WHOIS_MAX: usize = 512;
const EXEC_TIMEOUT: Duration = Duration::from_secs(4);

pub struct Tailscale {
    bin: Option<PathBuf>,
    cache: Mutex<HashMap<IpAddr, (Instant, Whois)>>,
}

impl Tailscale {
    pub fn new(explicit: Option<PathBuf>) -> Self {
        let bin = explicit.or_else(find_bin);
        match &bin {
            Some(p) => tracing::info!("tailscale CLI: {}", p.display()),
            None => tracing::warn!("tailscale CLI 를 찾지 못했습니다 — 기기 목록은 등록된 에이전트만, 접속자 이름은 주소로 표시합니다"),
        }
        Self { bin, cache: Mutex::new(HashMap::new()) }
    }

    async fn exec(&self, args: &[&str]) -> Option<Vec<u8>> {
        let bin = self.bin.as_ref()?;
        let mut cmd = tokio::process::Command::new(bin);
        cmd.args(args).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null()).kill_on_drop(true);
        let out = match tokio::time::timeout(EXEC_TIMEOUT, cmd.output()).await {
            Ok(Ok(o)) => o,
            Ok(Err(e)) => {
                tracing::debug!("tailscale {args:?} 실행 실패: {e}");
                return None;
            }
            Err(_) => {
                tracing::debug!("tailscale {args:?} 시간 초과");
                return None;
            }
        };
        if !out.status.success() {
            tracing::debug!("tailscale {args:?} 종료 코드 {:?}", out.status.code());
            return None;
        }
        Some(out.stdout)
    }

    /// 접속자 확인 (주소별 5분 캐시, 실패는 30초). 루프백 = 서버 자신.
    pub async fn whois(&self, ip: IpAddr, server_name: &str) -> Whois {
        let ip = taildesk_proto::net::canonical(ip);
        if taildesk_proto::net::is_loopback(ip) {
            let name = if server_name.is_empty() { "서버".to_string() } else { format!("{server_name}(서버)") };
            return Whois { device: name, user: "local".into() };
        }
        if let Some((exp, w)) = self.lock().get(&ip) {
            if *exp > Instant::now() {
                return w.clone();
            }
        }
        let ip_s = ip.to_string();
        let (w, ttl) = match self.exec(&["whois", "--json", &ip_s]).await.and_then(|b| parse_whois(&b)) {
            Some(w) => (w, WHOIS_TTL),
            None => (Whois { device: ip_s, user: String::new() }, WHOIS_FAIL_TTL),
        };
        let mut c = self.lock();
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

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<IpAddr, (Instant, Whois)>> {
        self.cache.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `tailscale status --json`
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
        device = str_of(node, "Name").split('.').next().unwrap_or("").to_string();
    }
    if device.is_empty() {
        device = node.get("Hostinfo").map(|h| str_of(h, "Hostname")).unwrap_or_default();
    }
    let user = v.get("UserProfile").map(|u| str_of(u, "LoginName")).unwrap_or_default();
    Some(Whois { device, user })
}

fn parse_node(v: &Value) -> Node {
    Node {
        host_name: str_of(v, "HostName"),
        dns_name: str_of(v, "DNSName").trim_end_matches('.').to_string(),
        os: str_of(v, "OS"),
        ips: v.get("TailscaleIPs").and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default(),
        online: v.get("Online").and_then(Value::as_bool).unwrap_or(false),
    }
}

pub fn parse_status(b: &[u8]) -> Option<Status> {
    let v: Value = serde_json::from_slice(b).ok()?;
    let mut me = parse_node(v.get("Self")?);
    me.online = true;
    let mut peers: Vec<Node> = v.get("Peer").and_then(Value::as_object).map(|m| m.values().map(parse_node).collect()).unwrap_or_default();
    peers.sort_by(|a, b| a.short_name().cmp(&b.short_name()));
    Some(Status { me, peers })
}

fn find_bin() -> Option<PathBuf> {
    let mut cands: Vec<PathBuf> = vec![PathBuf::from("/usr/bin/tailscale"), PathBuf::from("/usr/local/bin/tailscale")];
    if cfg!(target_os = "macos") {
        cands.push(PathBuf::from("/opt/homebrew/bin/tailscale"));
        cands.push(PathBuf::from("/Applications/Tailscale.app/Contents/MacOS/Tailscale"));
    }
    if let Some(p) = cands.into_iter().find(|p| p.is_file()) {
        return Some(p);
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d: PathBuf| d.join("tailscale")).find(|p: &PathBuf| Path::new(p).is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse() {
        let j = br#"{"Node":{"Name":"macbook-pro.tail1.ts.net.","ComputedName":"macbook-pro"},"UserProfile":{"LoginName":"me@github"}}"#;
        assert_eq!(parse_whois(j).unwrap(), Whois { device: "macbook-pro".into(), user: "me@github".into() });
        let j = br#"{"Self":{"HostName":"han-ubuntu","DNSName":"han-ubuntu.t.ts.net.","OS":"linux","TailscaleIPs":["100.115.34.104","fd7a::1"]},
                     "Peer":{"a":{"HostName":"DESKTOP","DNSName":"hp-windows.t.ts.net.","OS":"windows","TailscaleIPs":["100.126.63.121"],"Online":true}}}"#;
        let s = parse_status(j).unwrap();
        assert_eq!(s.me.short_name(), "han-ubuntu");
        assert_eq!(s.me.ipv4().as_deref(), Some("100.115.34.104"));
        assert_eq!(s.peers[0].short_name(), "hp-windows");
        assert!(s.peers[0].online);
    }

    #[tokio::test]
    async fn loopback_whois() {
        let ts = Tailscale { bin: None, cache: Mutex::new(HashMap::new()) };
        assert_eq!(ts.whois("127.0.0.1".parse().unwrap(), "han-ubuntu").await.device, "han-ubuntu(서버)");
        assert_eq!(ts.whois("100.64.0.9".parse().unwrap(), "x").await.device, "100.64.0.9");
    }
}
