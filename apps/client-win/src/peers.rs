//! 같은 출처 `GET /api/peers` — 로컬 `tailscale status --json` + 온라인 기기마다 `/api/info`.
//! 응답 모양은 `taildesk_proto::PeersResponse` 와 같다 (taildesk 는 에이전트가 준 HostInfo 를 그대로 전달).

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use serde::Serialize;
use serde_json::Value;

/// `/api/info` 조회 타임아웃
const INFO_TIMEOUT: Duration = Duration::from_millis(800);
/// `tailscale status` 타임아웃
const STATUS_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Peer {
    pub name: String,
    pub dns_name: String,
    pub ip: String,
    pub os: String,
    pub online: bool,
    pub is_self: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub taildesk: Option<Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PeersResponse {
    pub peers: Vec<Peer>,
}

/// tailscale CLI 위치 (OS 별 기본 위치 → PATH).
pub fn tailscale_bin() -> Option<PathBuf> {
    let mut cands: Vec<PathBuf> = Vec::new();
    if cfg!(windows) {
        for var in ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)"] {
            if let Some(pf) = std::env::var_os(var) {
                cands.push(PathBuf::from(pf).join("Tailscale").join("tailscale.exe"));
            }
        }
        cands.push(PathBuf::from(r"C:\Program Files\Tailscale\tailscale.exe"));
    } else if cfg!(target_os = "macos") {
        cands.push("/usr/local/bin/tailscale".into());
        cands.push("/opt/homebrew/bin/tailscale".into());
        cands.push("/Applications/Tailscale.app/Contents/MacOS/Tailscale".into());
    } else {
        cands.push("/usr/bin/tailscale".into());
        cands.push("/usr/local/bin/tailscale".into());
    }
    if let Some(found) = cands.into_iter().find(|p| p.is_file()) {
        return Some(found);
    }
    let exe = if cfg!(windows) { "tailscale.exe" } else { "tailscale" };
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths).map(|d| d.join(exe)).find(|p| p.is_file())
    })
}

/// `tailscale status --json` 실행.
pub async fn status_json() -> Result<Value> {
    let bin = tailscale_bin().ok_or_else(|| anyhow!("tailscale CLI 를 찾지 못했습니다"))?;
    let mut cmd = tokio::process::Command::new(&bin);
    cmd.arg("status").arg("--json").kill_on_drop(true);
    cmd.stdin(std::process::Stdio::null());
    #[cfg(windows)]
    {
        // 콘솔 창이 번쩍이지 않게
        cmd.creation_flags(crate::platform::CREATE_NO_WINDOW);
    }
    let out = tokio::time::timeout(STATUS_TIMEOUT, cmd.output())
        .await
        .map_err(|_| anyhow!("tailscale status 시간 초과"))?
        .with_context(|| format!("{} 실행 실패", bin.display()))?;
    if !out.status.success() && out.stdout.is_empty() {
        return Err(anyhow!(
            "tailscale status 실패: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    serde_json::from_slice(&out.stdout).context("tailscale status JSON 해석 실패")
}

fn peer_from(node: &Value, is_self: bool) -> Option<Peer> {
    let dns_name = node["DNSName"].as_str().unwrap_or("").trim_end_matches('.').to_string();
    let host = node["HostName"].as_str().unwrap_or("").to_string();
    let name = if host.is_empty() {
        dns_name.split('.').next().unwrap_or("").to_string()
    } else {
        host
    };
    let ip = node["TailscaleIPs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str())
        .find(|s| s.parse::<std::net::Ipv4Addr>().is_ok())
        .unwrap_or("")
        .to_string();
    if name.is_empty() && ip.is_empty() {
        return None;
    }
    Some(Peer {
        name,
        dns_name,
        ip,
        os: node["OS"].as_str().unwrap_or("").to_string(),
        online: is_self || node["Online"].as_bool().unwrap_or(false),
        is_self,
        taildesk: None,
    })
}

/// status JSON → 기기 목록 (자기 자신 먼저, 나머지는 이름순).
pub fn peers_from_status(status: &Value) -> Vec<Peer> {
    let mut out = Vec::new();
    if let Some(me) = status.get("Self").and_then(|s| peer_from(s, true)) {
        out.push(me);
    }
    let mut others: Vec<Peer> = status
        .get("Peer")
        .and_then(|p| p.as_object())
        .map(|m| m.values().filter_map(|n| peer_from(n, false)).collect())
        .unwrap_or_default();
    others.sort_by_key(|p| p.name.to_lowercase());
    out.extend(others);
    out
}

fn fetch_info(ip: &str) -> Option<Value> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(INFO_TIMEOUT)
        .timeout(INFO_TIMEOUT)
        .build();
    let url = format!("http://{ip}:{}/api/info", taildesk_proto::DEFAULT_PORT);
    let v: Value = agent.get(&url).call().ok()?.into_json().ok()?;
    // HostInfo 처럼 보이는 것만
    (v.is_object() && v.get("protocol").is_some()).then_some(v)
}

/// 전체 흐름: tailscale status → 온라인 기기마다 /api/info 동시 조회.
pub async fn collect() -> Result<PeersResponse> {
    let status = status_json().await?;
    let mut peers = peers_from_status(&status);
    let mut jobs = Vec::new();
    for (i, p) in peers.iter().enumerate() {
        if p.online && !p.ip.is_empty() {
            let ip = p.ip.clone();
            jobs.push(async move { (i, tokio::task::spawn_blocking(move || fetch_info(&ip)).await.ok().flatten()) });
        }
    }
    let results = tokio::time::timeout(INFO_TIMEOUT + Duration::from_millis(400), futures::future::join_all(jobs))
        .await
        .unwrap_or_default();
    for (i, info) in results {
        peers[i].taildesk = info;
    }
    Ok(PeersResponse { peers })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_status() {
        let status = serde_json::json!({
            "Self": {"HostName": "MacBook Pro", "DNSName": "macbook-pro.tail28e173.ts.net.", "OS": "macOS",
                     "TailscaleIPs": ["100.127.226.94", "fd7a:115c:a1e0::302f:e25f"], "Online": true},
            "Peer": {
                "k1": {"HostName": "macmini", "DNSName": "macmini.tail28e173.ts.net.", "OS": "macOS",
                       "TailscaleIPs": ["fd7a:115c:a1e0::e52f:484a", "100.65.72.73"], "Online": false},
                "k2": {"HostName": "hp-windows", "DNSName": "hp-windows.tail28e173.ts.net.", "OS": "windows",
                       "TailscaleIPs": ["100.126.63.121"], "Online": true}
            }
        });
        let peers = peers_from_status(&status);
        assert_eq!(peers.len(), 3);
        assert!(peers[0].is_self && peers[0].online);
        assert_eq!(peers[0].dns_name, "macbook-pro.tail28e173.ts.net");
        assert_eq!(peers[1].name, "hp-windows");
        assert_eq!(peers[2].ip, "100.65.72.73");
        assert!(!peers[2].online);

        // proto 의 PeersResponse 로 그대로 읽혀야 한다
        let json = serde_json::to_string(&PeersResponse { peers }).unwrap();
        let back: taildesk_proto::PeersResponse = serde_json::from_str(&json).unwrap();
        assert_eq!(back.peers[1].ip, "100.126.63.121");
        assert!(back.peers[1].taildesk.is_none());
    }
}
