//! 에이전트 코어 ↔ 플랫폼(데스크톱) 사이의 명령·이벤트.
//!
//! - 맥: 같은 프로세스 안에서 tokio 채널로 주고받는다.
//! - 윈도우: 서비스(코어) ↔ 콘솔 세션의 헬퍼가 이름있는 파이프로 [`crate::ipc`] 프레이밍해서 주고받는다.
//!
//! 화면 인코딩(H.264)은 플랫폼 쪽에서 한다 → 파이프엔 압축된 프레임만 지나간다.

use serde::{Deserialize, Serialize};

use crate::{ImageFormat, InputEvent};

/// 화면(모니터) 하나. 좌표·크기는 가상 데스크톱 기준 **물리 픽셀**.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayInfo {
    pub id: u32,
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    /// 배율 (윈도우 DPI/96, 맥 backingScaleFactor)
    pub scale: f64,
    pub primary: bool,
}

/// 원격 데스크톱 상태.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopState {
    /// "default" | "winlogon" | "screensaver" | "login" | "unknown"
    pub desktop: String,
    /// 윈도우 콘솔 세션 번호 (맥은 0)
    pub session_id: u32,
    /// 콘솔에 로그인한 사용자 (없으면 빈 문자열)
    pub user: String,
    /// 잠금/로그인 화면 여부
    pub locked: bool,
    /// 지금 화면을 캡처·송출 중인지
    pub capturing: bool,
    /// 사용자에게 보여 줄 문제 (한국어 문구, 예 "화면 기록 권한 없음"). 없으면 빈 목록.
    #[serde(default)]
    pub problems: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionKind {
    #[default]
    Viewer,
    Ai,
}

/// 원격 PC 에 붙어 있는 연결 하나.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionInfo {
    pub id: String,
    pub kind: SessionKind,
    /// tailscale 기기 이름 (whois). 루프백이면 "이 PC".
    pub device: String,
    /// tailscale 로그인 이름 (whois)
    pub user: String,
    /// 원격 주소
    pub addr: String,
    pub client: crate::ClientInfo,
    pub view_only: bool,
    /// 시작 시각 (유닉스 ms)
    pub since: u64,
    /// 마지막 활동 (유닉스 ms)
    pub last_active: u64,
}

/// 인코딩 설정.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EncodingParams {
    /// bps
    pub bitrate: u32,
    pub fps: u32,
    /// 0.25~1.0 (해상도 배율)
    pub scale: f64,
}

impl Default for EncodingParams {
    fn default() -> Self {
        Self { bitrate: 8_000_000, fps: 30, scale: 1.0 }
    }
}

/// 코어 → 플랫폼.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum DesktopCommand {
    /// 송출 시작 (첫 시청자). 시작 직후 키프레임 필수.
    StartStream,
    /// 송출 중지 (시청자 0명)
    StopStream,
    /// 다음 프레임을 IDR 로 (화면 변화가 없어도 마지막 화면을 다시 인코딩해서 보낼 것)
    KeyFrame,
    SetDisplay { id: u32 },
    SetEncoding(EncodingParams),
    /// 입력 주입. 마우스 좌표는 `display` 기준 0~1.
    Input { display: u32, event: InputEvent },
    /// 스크린샷 (송출 여부와 무관). 응답 = [`DesktopEvent::Screenshot`]
    Screenshot { req: u64, display: Option<u32>, scale: f64, format: ImageFormat, quality: u8 },
    SetClipboard { text: String },
    /// 응답 = [`DesktopEvent::ClipboardReply`]
    GetClipboard { req: u64 },
    /// 원격 PC 화면에 '원격 연결 중' 배너 표시. 빈 목록이면 숨김.
    Banner { sessions: Vec<SessionInfo> },
    /// 받은 파일을 콘솔 사용자 다운로드 폴더에 저장할 경로 요청. 응답 = [`DesktopEvent::DownloadDir`]
    GetDownloadDir { req: u64 },
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CursorShape {
    /// 모양 식별자 (같은 모양이면 같은 값; 예: 픽셀 해시 16진수)
    pub id: String,
    #[serde(with = "serde_bytes")]
    pub png: Vec<u8>,
    pub hx: u32,
    pub hy: u32,
    pub w: u32,
    pub h: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Screenshot {
    #[serde(with = "serde_bytes")]
    pub data: Vec<u8>,
    pub format: ImageFormat,
    pub display: u32,
    /// 이미지 크기
    pub width: u32,
    pub height: u32,
    /// 원본 화면 크기
    pub native_width: u32,
    pub native_height: u32,
}

/// 플랫폼 → 코어.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum DesktopEvent {
    /// (새) 데스크톱 백엔드가 준비됨. 코어는 현재 상태를 다시 보낸다:
    /// SetEncoding → SetDisplay → Banner → (송출 중이면) StartStream + KeyFrame.
    /// 윈도우에서 사용자 전환으로 헬퍼가 새로 붙을 때마다 보낸다.
    Ready,
    /// H.264 Annex-B 액세스 유닛 하나 (SPS/PPS 는 키프레임 앞에 포함)
    Frame {
        #[serde(with = "serde_bytes")]
        data: Vec<u8>,
        keyframe: bool,
        /// 캡처 시각 (단조 증가 마이크로초)
        ts_us: u64,
        width: u32,
        height: u32,
    },
    Cursor(CursorShape),
    /// 0~1, 현재 송출 화면 기준
    CursorPos { x: f64, y: f64, visible: bool },
    Displays { list: Vec<crate::DisplayInfo>, current: u32 },
    State(DesktopState),
    /// 원격 PC 클립보드 텍스트가 바뀜
    Clipboard { text: String },
    ClipboardReply { req: u64, text: Option<String> },
    Screenshot { req: u64, result: Result<Screenshot, String> },
    DownloadDir { req: u64, path: Option<String> },
    /// 원격 PC 배너의 '끊기' 버튼
    KickRequest { id: String },
    /// 플랫폼 쪽 로그 (윈도우 헬퍼 로그를 서비스 로그로 모으기 위함)
    Log { level: String, msg: String },
}
