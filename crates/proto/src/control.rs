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
    // ── 아래는 features 담당 추가 (모르는 메시지는 클라가 무시) ──
    /// 이 에이전트가 지원하는 추가 기능 (control 이 열린 직후 한 번). 예 ["fs","chat","actions","clipImage"]
    Features { list: Vec<String> },
    /// 채팅 메시지 (시청자끼리 + 원격 PC 앞의 사람). fromId = 보낸 세션 id, 원격 PC 쪽이면 "local".
    /// 접속 직후 최근 기록도 이 메시지들로 온다 (id 로 중복 거르기)
    Chat { id: u64, from: String, from_id: String, text: String, ts: u64 },
    /// 원격 클립보드가 이미지로 바뀜 → 필요하면 fs 채널 `clipImage{seq}` 로 가져온다
    ClipImage { seq: u64, size: u64, width: u32, height: u32 },
    /// 원격 PC 의 물리 입력 차단 상태 (by = 켠 사람)
    InputBlocked {
        on: bool,
        #[serde(default)]
        by: String,
    },
}

/// 원격 동작 종류 (control `action`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ActionKind {
    LockScreen,
    BlockInput,
    UnblockInput,
    RestartAgent,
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
    // ── 아래는 features 담당 추가 ──
    /// 채팅 보내기 (모든 시청자 + 원격 PC 배너)
    Chat { text: String },
    /// 원격 동작 (보기 전용 세션은 거절). 결과는 notice (+ 입력 차단이면 inputBlocked)
    Action { action: ActionKind },
}
