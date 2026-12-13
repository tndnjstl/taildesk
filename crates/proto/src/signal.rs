//! WebSocket 시그널링. 텍스트 프레임 하나 = JSON 메시지 하나.
//!
//! 흐름: 클라 `hello` → 에이전트 `welcome` → 에이전트 `offer` → 클라 `answer`
//! → 양쪽 `ice` 교환 … → 연결 후에도 WebSocket 은 유지(끊기면 세션 종료).
//! 에이전트가 세션을 끊으면 `kicked` 를 보내고 닫는다.

use serde::{Deserialize, Serialize};

use crate::{HostInfo, SessionInfo};

/// 접속하는 쪽 정보 (사람이 보는 이름은 tailscale whois 결과가 우선).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientInfo {
    /// 클라가 스스로 붙인 이름 (예: "맥북 앱"). 비어도 됨.
    #[serde(default)]
    pub name: String,
    /// "macos" | "windows" | "android" | "ios" | "linux" | "web" | "cli"
    #[serde(default)]
    pub platform: String,
    /// "web" | "mac-app" | "win-app" | "android-app" | "cli"
    #[serde(default)]
    pub app: String,
}

/// 브라우저 `RTCIceCandidate.toJSON()` 과 같은 모양.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IceCandidate {
    pub candidate: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sdp_mid: Option<String>,
    #[serde(default, rename = "sdpMLineIndex", skip_serializing_if = "Option::is_none")]
    pub sdp_mline_index: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username_fragment: Option<String>,
}

/// 클라 → 에이전트.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum ClientSignal {
    Hello {
        #[serde(default)]
        client: ClientInfo,
        /// 보기 전용으로 접속 (입력·클립보드·파일 무시)
        #[serde(default)]
        view_only: bool,
        #[serde(default)]
        version: u32,
    },
    Answer { sdp: String },
    Ice { candidate: IceCandidate },
    Bye,
}

/// 에이전트 → 클라.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum AgentSignal {
    Welcome {
        session_id: String,
        host: HostInfo,
        /// 에이전트가 본 '나' (whois 결과 포함)
        you: SessionInfo,
    },
    Offer { sdp: String },
    Ice { candidate: IceCandidate },
    /// 세션이 끊김 (다른 사용자가 끊기, 배너의 끊기 버튼, 에이전트 종료 …)
    Kicked { reason: String },
    Error { message: String },
}
