//! 기기 레지스트리: tailscale 기기 목록 + 등록된(또는 예전에 본) 에이전트 + 등록 안 한 에이전트 직접 확인 결과.
//!
//! - 에이전트 기록(이름·IP·포트·OS·버전·마지막 접속)은 `<데이터>/devices.json` 에 남겨, 서버를 다시 켜도
//!   오프라인 에이전트의 '마지막 접속' 이 보인다. 오래 안 보인 기록은 지운다 (기본 포트 30일, 다른 포트 1시간).
//! - 서버에 연결하지 않는 (예전 버전) 에이전트도 보이게, 온라인 테일넷 기기의 `:47800/api/info` 를 30초마다 확인한다.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use taildesk_proto::server::DeviceInfo;
use taildesk_proto::{now_ms, HostInfo, DEFAULT_PORT};

use crate::tailscale::{Node, Status};

/// 기본 포트 에이전트 기록 보관 기간
const KEEP_DEFAULT: u64 = 30 * 24 * 3600 * 1000;
/// 다른 포트(시험용 등) 에이전트 기록 보관 기간
const KEEP_OTHER: u64 = 3600 * 1000;
/// 직접 확인 결과 유효 시간
const PROBE_TTL: u64 = 90_000;
const PROBE_TIMEOUT: Duration = Duration::from_millis(1200);

/// 저장되는 에이전트 기록
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentRecord {
    /// "IP:포트"
    pub key: String,
    pub ip: String,
    pub port: u16,
    pub host: HostInfo,
    pub last_seen: u64,
}

/// 에이전트 키 ("IP:포트", IPv6 는 대괄호)
pub fn agent_key(ip: IpAddr, port: u16) -> String {
    match ip {
        IpAddr::V4(v) => format!("{v}:{port}"),
        IpAddr::V6(v) => format!("[{v}]:{port}"),
    }
}

/// 기기 id: 기본 포트면 IP, 아니면 "IP:포트" (클라이언트 호스트 키와 같은 모양)
pub fn device_id(ip: &str, port: u16) -> String {
    let ip = if ip.contains(':') && !ip.starts_with('[') { format!("[{ip}]") } else { ip.to_string() };
    if port == DEFAULT_PORT || port == 0 {
        ip
    } else {
        format!("{ip}:{port}")
    }
}

pub struct Registry {
    path: PathBuf,
    st: Mutex<State>,
}

#[derive(Default)]
struct State {
    status: Option<Status>,
    agents: BTreeMap<String, AgentRecord>,
    /// IP → (확인 시각, 결과)
    probes: HashMap<String, (u64, Option<HostInfo>)>,
    dirty: bool,
}

impl Registry {
    pub fn open(path: PathBuf) -> Registry {
        let mut agents = BTreeMap::new();
        if let Ok(text) = std::fs::read_to_string(&path) {
            match serde_json::from_str::<Vec<AgentRecord>>(&text) {
                Ok(list) => {
                    for a in list {
                        agents.insert(a.key.clone(), a);
                    }
                    tracing::info!("알던 에이전트 {}개 읽음 ({})", agents.len(), path.display());
                }
                Err(e) => tracing::warn!("기기 기록 {} 을(를) 해석할 수 없습니다 (새로 시작): {e}", path.display()),
            }
        }
        Registry { path, st: Mutex::new(State { agents, ..Default::default() }) }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn set_status(&self, s: Option<Status>) {
        if s.is_some() {
            self.lock().status = s;
        }
    }

    pub fn status(&self) -> Option<Status> {
        self.lock().status.clone()
    }

    /// 에이전트가 등록함 / HostInfo 가 바뀜
    pub fn agent_seen(&self, key: &str, ip: &str, port: u16, host: &HostInfo) {
        let mut st = self.lock();
        let mut host = host.clone();
        host.sessions.clear(); // 저장본에는 세션을 넣지 않는다 (금방 낡음)
        let rec = AgentRecord { key: key.to_string(), ip: ip.to_string(), port, host, last_seen: now_ms() };
        let changed = st.agents.get(key).map(|a| a.host != rec.host || a.ip != rec.ip).unwrap_or(true);
        st.agents.insert(key.to_string(), rec);
        st.dirty |= changed;
    }

    /// 에이전트 연결이 끊김 (마지막 접속 시각 기록)
    pub fn agent_gone(&self, key: &str) {
        let mut st = self.lock();
        if let Some(a) = st.agents.get_mut(key) {
            a.last_seen = now_ms();
            st.dirty = true;
        }
    }

    /// 바뀐 게 있으면 저장 (주기적으로·종료할 때)
    pub fn save_if_dirty(&self) {
        let list: Vec<AgentRecord> = {
            let mut st = self.lock();
            if !st.dirty {
                return;
            }
            st.dirty = false;
            let now = now_ms();
            st.agents.retain(|_, a| now.saturating_sub(a.last_seen) < if a.port == DEFAULT_PORT { KEEP_DEFAULT } else { KEEP_OTHER });
            st.agents.values().cloned().collect()
        };
        let tmp = self.path.with_extension("json.tmp");
        let r = serde_json::to_vec_pretty(&list).map_err(std::io::Error::other).and_then(|b| std::fs::write(&tmp, b)).and_then(|_| std::fs::rename(&tmp, &self.path));
        if let Err(e) = r {
            tracing::warn!("기기 기록을 저장할 수 없습니다 ({}): {e}", self.path.display());
        }
    }

    /// 직접 확인할 IP 들: 온라인 테일넷 기기 중 서버에 연결 안 한 기본 포트 에이전트 후보
    pub fn probe_targets(&self, connected: &HashSet<String>) -> Vec<String> {
        let st = self.lock();
        let Some(s) = &st.status else { return vec![] };
        s.peers
            .iter()
            .filter(|n| n.online)
            .filter_map(Node::ipv4)
            .filter(|ip| !connected.contains(&format!("{ip}:{DEFAULT_PORT}")))
            .collect()
    }

    pub fn set_probe(&self, ip: &str, info: Option<HostInfo>) {
        let mut st = self.lock();
        st.probes.insert(ip.to_string(), (now_ms(), info));
        if st.probes.len() > 512 {
            let now = now_ms();
            st.probes.retain(|_, (t, _)| now.saturating_sub(*t) < PROBE_TTL);
        }
    }

    /// 접속할 기기 id/이름 → 연결된 에이전트 키. "hp-windows", "100.126.63.121", "100.127.226.94:47831", MagicDNS 이름 …
    pub fn resolve(&self, id: &str, connected: &HashMap<String, HostInfo>) -> Option<String> {
        let id = id.trim().trim_end_matches('.').to_ascii_lowercase();
        if id.is_empty() {
            return None;
        }
        if connected.contains_key(&id) {
            return Some(id);
        }
        // "호스트[:포트]" 로 나누기
        let (host, port) = split_host_port(&id)?;
        let st = self.lock();
        let node_names = |ip: &str| -> Vec<String> {
            st.status
                .iter()
                .flat_map(|s| std::iter::once(&s.me).chain(s.peers.iter()))
                .filter(|n| n.ips.iter().any(|x| x == ip))
                .flat_map(|n| [n.short_name().to_ascii_lowercase(), n.dns_name.to_ascii_lowercase(), n.host_name.to_ascii_lowercase()])
                .collect()
        };
        let mut found: Vec<&String> = connected
            .iter()
            .filter(|(key, h)| {
                let Some(rec) = st.agents.get(*key) else { return false };
                if rec.port != port {
                    return false;
                }
                let mut names = vec![rec.ip.to_ascii_lowercase(), h.name.to_ascii_lowercase(), h.hostname.to_ascii_lowercase(), h.dns_name.to_ascii_lowercase()];
                names.extend(h.dns_name.split('.').next().map(str::to_ascii_lowercase));
                names.extend(h.tailscale_ips.iter().map(|s| s.to_ascii_lowercase()));
                names.extend(node_names(&rec.ip));
                names.iter().any(|n| !n.is_empty() && *n == host)
            })
            .map(|(k, _)| k)
            .collect();
        found.sort();
        found.first().map(|k| k.to_string())
    }

    /// `/api/devices` 목록. `connected` = 지금 서버에 붙어 있는 에이전트 (키 → 최신 HostInfo).
    pub fn devices(&self, connected: &HashMap<String, HostInfo>, requester: Option<IpAddr>, server_name: &str) -> Vec<DeviceInfo> {
        let st = self.lock();
        let now = now_ms();
        let req_ip = requester.map(|ip| taildesk_proto::net::canonical(ip).to_string());
        let mut used: HashSet<String> = HashSet::new();
        let mut out: Vec<DeviceInfo> = Vec::new();

        if let Some(s) = &st.status {
            for (is_me, n) in std::iter::once((true, &s.me)).chain(s.peers.iter().map(|p| (false, p))) {
                let ip = n.ipv4().unwrap_or_default();
                let mut d = DeviceInfo {
                    id: if ip.is_empty() { n.short_name() } else { device_id(&ip, DEFAULT_PORT) },
                    name: n.short_name(),
                    dns_name: n.dns_name.clone(),
                    ip: ip.clone(),
                    os: n.os.clone(),
                    online: n.online,
                    is_server: is_me,
                    is_you: req_ip.as_ref().is_some_and(|r| n.ips.iter().any(|x| x == r)),
                    ..Default::default()
                };
                let key = format!("{ip}:{DEFAULT_PORT}");
                if !ip.is_empty() {
                    if let Some(h) = connected.get(&key) {
                        used.insert(key.clone());
                        fill_agent(&mut d, h, true, now);
                    } else if let Some(rec) = st.agents.get(&key) {
                        used.insert(key.clone());
                        d.port = rec.port;
                        d.last_seen = rec.last_seen;
                        if let Some((t, Some(h))) = st.probes.get(&ip) {
                            if now.saturating_sub(*t) < PROBE_TTL {
                                fill_agent(&mut d, h, false, rec.last_seen);
                                d.problems.push("에이전트가 서버에 연결되어 있지 않습니다 — 서버 경유 접속 불가".into());
                            }
                        }
                    } else if let Some((t, Some(h))) = st.probes.get(&ip) {
                        if now.saturating_sub(*t) < PROBE_TTL {
                            fill_agent(&mut d, h, false, 0);
                            d.problems.push("예전 버전 에이전트(서버 미지원) — 직접 접속만 됩니다".into());
                        }
                    }
                }
                out.push(d);
            }
        } else {
            // tailscale 정보가 없으면 서버 자신만
            out.push(DeviceInfo { id: "127.0.0.1".into(), name: server_name.to_string(), ip: "127.0.0.1".into(), os: std::env::consts::OS.into(), online: true, is_server: true, ..Default::default() });
        }

        // tailscale 목록에 붙이지 못한 에이전트 (다른 포트, tailscale 정보 없음 …)
        for (key, rec) in &st.agents {
            if used.contains(key) {
                continue;
            }
            let live = connected.get(key);
            let keep = if rec.port == DEFAULT_PORT { KEEP_DEFAULT } else { KEEP_OTHER };
            if live.is_none() && now.saturating_sub(rec.last_seen) >= keep {
                continue;
            }
            let h = live.unwrap_or(&rec.host);
            let mut d = DeviceInfo {
                id: device_id(&rec.ip, rec.port),
                name: if h.name.is_empty() { rec.ip.clone() } else { h.name.clone() },
                dns_name: h.dns_name.clone(),
                ip: rec.ip.clone(),
                os: h.os.clone(),
                is_you: req_ip.as_deref() == Some(rec.ip.as_str()),
                port: rec.port,
                last_seen: rec.last_seen,
                ..Default::default()
            };
            match live {
                Some(h) => fill_agent(&mut d, h, true, now),
                None => d.problems.push("에이전트가 서버에 연결되어 있지 않습니다".into()),
            }
            out.push(d);
        }

        out.sort_by(|a, b| {
            let rank = |d: &DeviceInfo| if d.taildesk.is_some() { 0 } else if d.online { 1 } else { 2 };
            rank(a).cmp(&rank(b)).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())).then(a.port.cmp(&b.port))
        });
        out
    }
}

fn fill_agent(d: &mut DeviceInfo, h: &HostInfo, registered: bool, last_seen: u64) {
    if !h.name.is_empty() {
        d.name = h.name.clone();
    }
    if d.dns_name.is_empty() {
        d.dns_name = h.dns_name.clone();
    }
    if d.os.is_empty() {
        d.os = h.os.clone();
    }
    d.port = if d.port == 0 { DEFAULT_PORT } else { d.port };
    d.online = true;
    d.registered = registered;
    d.last_seen = last_seen;
    d.problems.extend(h.state.problems.iter().cloned());
    d.taildesk = Some(h.clone());
}

/// "호스트[:포트]" → (호스트, 포트). 대괄호 IPv6·대괄호 없는 IPv6 도.
pub fn split_host_port(s: &str) -> Option<(String, u16)> {
    if let Some(rest) = s.strip_prefix('[') {
        let (ip, after) = rest.split_once(']')?;
        let port = match after.strip_prefix(':') {
            Some(p) => p.parse().ok()?,
            None if after.is_empty() => DEFAULT_PORT,
            None => return None,
        };
        return Some((ip.to_string(), port));
    }
    match s.matches(':').count() {
        0 => Some((s.to_string(), DEFAULT_PORT)),
        1 => {
            let (h, p) = s.split_once(':')?;
            Some((h.to_string(), p.parse().ok()?))
        }
        _ => Some((s.to_string(), DEFAULT_PORT)),
    }
}

/// 직접 확인: `http://IP:47800/api/info` (짧은 제한 시간). 테일넷 주소만.
pub fn probe(ip: &str) -> Option<HostInfo> {
    let addr: IpAddr = ip.parse().ok()?;
    if !taildesk_proto::net::is_tailnet(addr) {
        return None;
    }
    let agent = ureq::AgentBuilder::new().timeout(PROBE_TIMEOUT).build();
    agent.get(&format!("http://{ip}:{DEFAULT_PORT}/api/info")).set("User-Agent", "taildesk-server").call().ok()?.into_json::<HostInfo>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host(name: &str, ips: &[&str]) -> HostInfo {
        HostInfo { name: name.into(), hostname: name.to_uppercase(), os: "windows".into(), tailscale_ips: ips.iter().map(|s| s.to_string()).collect(), ..Default::default() }
    }

    fn reg() -> Registry {
        Registry { path: std::env::temp_dir().join("unused-devices.json"), st: Mutex::new(State::default()) }
    }

    #[test]
    fn ids_and_split() {
        assert_eq!(device_id("100.1.2.3", 47800), "100.1.2.3");
        assert_eq!(device_id("100.1.2.3", 47831), "100.1.2.3:47831");
        assert_eq!(device_id("fd7a::1", 47801), "[fd7a::1]:47801");
        assert_eq!(split_host_port("hp-windows"), Some(("hp-windows".into(), 47800)));
        assert_eq!(split_host_port("100.1.2.3:47831"), Some(("100.1.2.3".into(), 47831)));
        assert_eq!(split_host_port("[fd7a::1]:5"), Some(("fd7a::1".into(), 5)));
        assert_eq!(split_host_port("a:b"), None);
        assert_eq!(agent_key("100.1.2.3".parse().unwrap(), 47800), "100.1.2.3:47800");
    }

    #[test]
    fn devices_merge_and_resolve() {
        let r = reg();
        r.set_status(Some(Status {
            me: Node { host_name: "han-ubuntu".into(), dns_name: "han-ubuntu.t.ts.net".into(), os: "linux".into(), ips: vec!["100.115.34.104".into()], online: true },
            peers: vec![
                Node { host_name: "DESKTOP".into(), dns_name: "hp-windows.t.ts.net".into(), os: "windows".into(), ips: vec!["100.126.63.121".into()], online: true },
                Node { host_name: "MacBook Pro".into(), dns_name: "macbook-pro.t.ts.net".into(), os: "macOS".into(), ips: vec!["100.127.226.94".into()], online: true },
                Node { host_name: "phone".into(), dns_name: "s21.t.ts.net".into(), os: "android".into(), ips: vec!["100.84.211.112".into()], online: false },
            ],
        }));
        let hp = host("hp-windows", &["100.126.63.121"]);
        r.agent_seen("100.126.63.121:47800", "100.126.63.121", 47800, &hp);
        let test = host("테스트", &["100.127.226.94"]);
        r.agent_seen("100.127.226.94:47831", "100.127.226.94", 47831, &test);
        r.set_probe("100.127.226.94", Some(host("macbook-pro", &["100.127.226.94"])));
        let connected: HashMap<String, HostInfo> = [("100.126.63.121:47800".to_string(), hp.clone()), ("100.127.226.94:47831".to_string(), test.clone())].into();
        let list = r.devices(&connected, Some("100.84.211.112".parse().unwrap()), "han-ubuntu");
        let by = |id: &str| list.iter().find(|d| d.id == id).unwrap_or_else(|| panic!("{id} 없음: {list:#?}"));
        assert!(by("100.126.63.121").registered && by("100.126.63.121").taildesk.is_some());
        let mac = by("100.127.226.94");
        assert!(!mac.registered && mac.taildesk.is_some() && !mac.problems.is_empty(), "예전 버전 에이전트(직접 확인)");
        let t = by("100.127.226.94:47831");
        assert!(t.registered && t.port == 47831 && t.name == "테스트");
        assert!(by("100.115.34.104").is_server);
        assert!(by("100.84.211.112").is_you && !by("100.84.211.112").online);
        assert!(list[0].taildesk.is_some(), "에이전트 있는 기기가 앞");
        // 이름·IP·MagicDNS·포트로 찾기
        assert_eq!(r.resolve("hp-windows", &connected).as_deref(), Some("100.126.63.121:47800"));
        assert_eq!(r.resolve("HP-Windows.t.ts.net", &connected).as_deref(), Some("100.126.63.121:47800"));
        assert_eq!(r.resolve("100.126.63.121", &connected).as_deref(), Some("100.126.63.121:47800"));
        assert_eq!(r.resolve("desktop", &connected).as_deref(), Some("100.126.63.121:47800"));
        assert_eq!(r.resolve("100.127.226.94:47831", &connected).as_deref(), Some("100.127.226.94:47831"));
        assert_eq!(r.resolve("macbook-pro:47831", &connected).as_deref(), Some("100.127.226.94:47831"));
        assert_eq!(r.resolve("macbook-pro", &connected), None, "기본 포트 에이전트는 서버에 연결 안 됨");
        assert_eq!(r.resolve("nope", &connected), None);
    }

    #[test]
    fn persist_and_forget() {
        let p = std::env::temp_dir().join(format!("taildesk-devices-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&p);
        let r = Registry::open(p.clone());
        r.agent_seen("100.1.2.3:47800", "100.1.2.3", 47800, &host("a", &[]));
        r.agent_seen("100.1.2.3:47831", "100.1.2.3", 47831, &host("t", &[]));
        r.lock().agents.get_mut("100.1.2.3:47831").unwrap().last_seen = 1; // 오래전
        r.save_if_dirty();
        let r2 = Registry::open(p.clone());
        assert_eq!(r2.lock().agents.len(), 1, "다른 포트의 오래된 기록은 지움");
        let list = r2.devices(&HashMap::new(), None, "srv");
        let a = list.iter().find(|d| d.id == "100.1.2.3").unwrap();
        assert!(!a.registered && a.taildesk.is_none() && a.last_seen > 0);
        let _ = std::fs::remove_file(&p);
    }
}
