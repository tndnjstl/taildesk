//! `control` 데이터채널 (ordered, reliable). 메시지 하나 = JSON 하나.

use serde::{Deserialize, Serialize};

use crate::{DesktopState, DisplayInfo, SessionInfo};

/// 에이전트 → 클라.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum AgentControl {
    /// 화면 목록과 지금 송출 중인 화면
    Displays { list: Vec<DisplayInfo>, current: u32 },
    /// 새 커서 모양 (처음 보는 id 일 때만). png = base64.
    Cursor { id: String, png: String, hx: u32, hy: u32, w: u32, h: u32 },
    /// 이미 보낸 커서 모양으로 바뀜
    CursorId { id: String },
    /// 커서 위치 (0~1, 현재 화면 기준). vis=false 면 숨김.
    Cpos { x: f64, y: f64, vis: bool },
    /// 원격 PC 클립보드가 바뀜 (텍스트)
    Clip { text: String },
    /// 이 PC 에 붙어 있는 모든 세션. selfId = 받는 쪽 세션 id
    Sessions { list: Vec<SessionInfo>, self_id: String },
    /// 원격 데스크톱 상태 (로그인 화면, 잠금, 사용자 전환 …)
    State { state: DesktopState },
    /// 지금 적용된 인코딩 값 (사용자가 고른 상한). auto = 자동 화질(네트워크에 맞춰 비트레이트·fps 조절) 켜짐
    Quality {
        max_bitrate: u32,
        max_fps: u32,
        scale: f64,
        #[serde(default)]
        auto: bool,
    },
    /// 내 세션의 보기 전용 여부가 바뀜
    ViewOnly { on: bool },
    /// 사용자에게 보여줄 알림. level = "info" | "warn" | "error"
    Notice { level: String, text: String },
    /// 파일 올리기 결과
    FileStatus {
        id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        received: u64,
    },
    Pong { ts: f64 },
    /// (media 추가) 내 세션의 소리 상태. available = 원격 PC 가 소리를 보낼 수 있음
    Audio { on: bool, available: bool },
    /// (media 추가) 지금 인코딩 목표·인코더 (자동 화질이 바꿀 때마다, 최대 초당 1번)
    Media(crate::MediaStatus),
}

/// 클라 → 에이전트.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum ClientControl {
    /// 송출 화면 바꾸기 (모든 시청자에게 공통)
    Display { id: u32 },
    /// 원격 클립보드에 텍스트 넣기
    Clip { text: String },
    /// 키프레임 요청
    Kf,
    /// 품질 (모든 시청자 공통, 마지막 요청이 적용)
    Quality {
        #[serde(default)]
        max_bitrate: Option<u32>,
        #[serde(default)]
        max_fps: Option<u32>,
        #[serde(default)]
        scale: Option<f64>,
        /// (media 추가) 자동 화질 켜기/끄기. 없으면(null) 그대로
        #[serde(default, skip_serializing_if = "Option::is_none")]
        auto: Option<bool>,
    },
    /// 다른(또는 자기) 세션 끊기
    Kick { id: String },
    /// 내 세션 보기 전용 켜기/끄기
    ViewOnly { on: bool },
    Ping { ts: f64 },
    /// (media 추가) 내 세션 소리 받기 켜기/끄기 (기본 꺼짐 — 클라가 켠다)
    Audio { on: bool },
}
