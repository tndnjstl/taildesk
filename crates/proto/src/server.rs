//! TailDesk 서버(`taildesk-server`, 랑데부·릴레이) 규약. RustDesk 의 hbbs/hbbr 역할.
//!
//! - 에이전트는 서버에 **상시 WebSocket** `ws://<서버>:47900/agent` 를 열고 [`AgentToServer`] 를 보낸다.
//!   서버는 [`ServerToAgent`] 로 답한다 (텍스트 프레임 하나 = JSON 하나, 종류는 `"t"`).
//! - 클라이언트는 `ws://<서버>:47900/ws/{기기}` 로 붙으면 서버가 그 에이전트의 상시 연결로 시그널링을 중계한다
//!   (메시지 모양은 직접 접속 `/ws` 와 똑같은 [`crate::ClientSignal`] / [`crate::AgentSignal`]).
//! - HTTP API: `/api/info`([`ServerInfo`]), `/api/devices`([`DevicesResponse`]), `/api/history`([`HistoryResponse`]),
//!   `/api/ice`([`IceConfig`]), `DELETE /api/devices/{기기}/sessions/{세션}`.
//!
//! 자세한 설명은 `docs/PROTOCOL.md` 6장.

use serde::{Deserialize, Serialize};

use crate::{ClientInfo, HostInfo, SessionInfo, SessionKind};

/// 서버 기본 포트 (HTTP + WebSocket, TCP).
pub const SERVER_PORT: u16 = 47900;
/// TURN 기본 포트 (UDP + TCP).
pub const TURN_PORT: u16 = 3478;
/// 에이전트·CLI 가 기본으로 쓰는 서버 주소 (han-ubuntu).
pub const DEFAULT_SERVER: &str = "http://100.115.34.104:47900";
/// [`ServerInfo::kind`] 값 — 에이전트의 HostInfo 와 구분한다.
pub const SERVER_KIND: &str = "taildesk-server";

/// `GET /api/info` (서버).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerInfo {
    /// 항상 "taildesk-server"
    pub kind: String,
    /// 서버 기기 이름 (tailscale 기기 이름, 예 "han-ubuntu")
    pub name: String,
    pub version: String,
    pub protocol: u32,
    pub tailscale_ips: Vec<String>,
    pub dns_name: String,
    /// 서버 시작 시각 (유닉스 ms)
    pub started: u64,
    /// 지금 서버에 연결된 에이전트 수
    pub agents: u32,
    /// TURN 릴레이를 제공하는지
    pub turn: bool,
}

/// WebRTC `RTCIceServer` 와 같은 모양.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IceServer {
    pub urls: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub username: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub credential: String,
}

/// `GET /api/ice`, 그리고 에이전트 연결의 `welcome`/`ice`.
/// TURN 자격은 TURN REST 방식(사용자명 = 만료 유닉스 초, 비밀번호 = base64(HMAC-SHA1(서버 비밀키, 사용자명))).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IceConfig {
    pub ice_servers: Vec<IceServer>,
    /// 자격 유효 시간 (초)
    pub ttl: u64,
    /// 자격 만료 시각 (유닉스 ms)
    pub expires: u64,
}

/// `GET /api/devices` 의 기기 하나 (tailscale 기기 + TailDesk 에이전트).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceInfo {
    /// 서버 중계 접속에 쓰는 id (`ws://서버/ws/{id}`). 테일넷 IP, 기본 포트가 아니면 "IP:포트".
    pub id: String,
    /// 기기 이름 (에이전트 표시 이름, 없으면 tailscale 기기 이름)
    pub name: String,
    pub dns_name: String,
    /// 첫 번째 테일넷 IPv4
    pub ip: String,
    /// "windows" | "macOS" | "linux" | "android" … (tailscale 또는 에이전트가 알려 준 값)
    pub os: String,
    /// 테일넷 온라인 (또는 에이전트가 서버에 연결됨)
    pub online: bool,
    /// 이 서버가 돌고 있는 기기
    pub is_server: bool,
    /// 이 목록을 요청한 기기
    pub is_you: bool,
    /// 에이전트 직접 접속 포트 (에이전트가 없으면 0)
    pub port: u16,
    /// 에이전트가 서버에 상시 연결 중 (= 서버 중계 접속 가능)
    pub registered: bool,
    /// TailDesk 에이전트 정보 (서버 연결 또는 직접 확인). 없으면 생략.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taildesk: Option<HostInfo>,
    /// 에이전트를 마지막으로 본 시각 (유닉스 ms, 0 = 모름)
    pub last_seen: u64,
    /// 사용자에게 보여 줄 문제 (한국어). 없으면 빈 목록.
    #[serde(default)]
    pub problems: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DevicesResponse {
    pub server: ServerInfo,
    pub devices: Vec<DeviceInfo>,
}

/// 접속 기록 하나 (세션 하나).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryEntry {
    /// 에이전트의 세션 id
    pub session_id: String,
    /// 접속 대상 기기 id ([`DeviceInfo::id`])
    pub device_id: String,
    /// 접속 대상 기기 이름
    pub device: String,
    pub kind: SessionKind,
    /// 접속한 기기 (tailscale 기기 이름)
    pub from_device: String,
    /// 접속한 사용자 (tailscale 로그인 이름)
    pub from_user: String,
    /// 접속한 주소
    pub addr: String,
    pub client: ClientInfo,
    pub view_only: bool,
    /// 서버를 거쳐 시그널링했는지
    pub relayed: bool,
    /// 시작 (유닉스 ms)
    pub start: u64,
    /// 끝 (유닉스 ms). 진행 중이거나 모르면 없음.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<u64>,
    /// 지금도 붙어 있는지 (응답할 때 계산)
    #[serde(default)]
    pub active: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryResponse {
    /// 최근 것부터
    pub entries: Vec<HistoryEntry>,
    /// 서버가 가진 전체 기록 수
    pub total: usize,
}

/// 에이전트 → 서버 (`/agent`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum AgentToServer {
    /// 연결 직후 첫 메시지. port = 에이전트 직접 접속 포트.
    Register { host: HostInfo, port: u16, version: String, protocol: u32 },
    /// HostInfo 가 바뀌었을 때 + 30초마다 (하트비트)
    Host { host: HostInfo },
    /// 세션 시작 (접속 기록용)
    SessionStart { session: SessionInfo },
    /// 세션 끝 (at = 끝난 시각, 유닉스 ms)
    SessionEnd { session: SessionInfo, at: u64 },
    /// 중계 세션 `sid` 로 보낼 시그널 (data = [`crate::AgentSignal`] JSON 텍스트)
    Sig { sid: String, data: String },
    /// 중계 세션 생존 확인 (서버가 클라 연결이 살아 있으면 `pong`)
    Ping { sid: String },
    /// 에이전트가 중계 세션을 닫음
    Close { sid: String },
    /// 서버가 요청한 `kick` 결과
    KickResult {
        req: u64,
        ok: bool,
        #[serde(default)]
        error: String,
    },
}

/// 서버 → 에이전트 (`/agent`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum ServerToAgent {
    /// 등록 완료. id = 이 에이전트의 [`DeviceInfo::id`]
    Welcome {
        server: ServerInfo,
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ice: Option<IceConfig>,
    },
    /// 새 ICE(TURN) 자격 (주기적으로)
    Ice { ice: IceConfig },
    /// 새 중계 세션. addr·device·user = 서버가 확인한 접속자 (tailscale whois)
    Open { sid: String, addr: String, device: String, user: String },
    /// 중계 세션 `sid` 에서 온 시그널 (data = [`crate::ClientSignal`] JSON 텍스트)
    Sig { sid: String, data: String },
    Pong { sid: String },
    /// 클라 쪽 연결이 끊김
    Close {
        sid: String,
        #[serde(default)]
        reason: String,
    },
    /// 세션 끊기 요청 (`DELETE /api/devices/{기기}/sessions/{id}`). by = 요청한 사람 표기
    Kick { req: u64, id: String, by: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_json_shapes() {
        let m = AgentToServer::Sig { sid: "r-1".into(), data: "{\"t\":\"bye\"}".into() };
        assert_eq!(serde_json::to_string(&m).unwrap(), r#"{"t":"sig","sid":"r-1","data":"{\"t\":\"bye\"}"}"#);
        let m = AgentToServer::KickResult { req: 3, ok: true, error: String::new() };
        assert_eq!(serde_json::to_string(&m).unwrap(), r#"{"t":"kickResult","req":3,"ok":true,"error":""}"#);
        let m: ServerToAgent = serde_json::from_str(r#"{"t":"open","sid":"r-2","addr":"100.64.0.1","device":"mac","user":"me@"}"#).unwrap();
        assert_eq!(m, ServerToAgent::Open { sid: "r-2".into(), addr: "100.64.0.1".into(), device: "mac".into(), user: "me@".into() });
        let m: ServerToAgent = serde_json::from_str(r#"{"t":"close","sid":"r-2"}"#).unwrap();
        assert_eq!(m, ServerToAgent::Close { sid: "r-2".into(), reason: String::new() });
        let ice = IceConfig { ice_servers: vec![IceServer { urls: vec!["turn:100.64.0.1:3478?transport=udp".into()], username: "1".into(), credential: "x".into() }], ttl: 60, expires: 5 };
        let j = serde_json::to_string(&ice).unwrap();
        assert!(j.contains(r#""iceServers":[{"urls":["turn:"#), "{j}");
        let e = HistoryEntry { session_id: "s-1".into(), ..Default::default() };
        let j = serde_json::to_string(&e).unwrap();
        assert!(j.contains(r#""sessionId":"s-1""#) && !j.contains("\"end\""), "{j}");
    }
}
