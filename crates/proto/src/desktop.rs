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
    /// (media 추가) 원격 소리 캡처·인코딩 켜기/끄기. 소리를 켠 시청자가 한 명이라도 있으면 on.
    /// on 인 동안 플랫폼은 [`DesktopEvent::Audio`] 를 20ms 마다 보낸다 (무음이면 무음 패킷).
    SetAudio { on: bool },
    // ── 아래는 features 담당 추가 (모르는 명령은 플랫폼이 무시 → 코어는 시간 초과로 처리) ──
    /// 콘솔 사용자의 홈·바탕 화면·문서·다운로드 폴더 (파일 관리자 시작 위치). 응답 = [`DesktopEvent::UserDirs`]
    GetUserDirs { req: u64 },
    /// 콘솔 사용자의 휴지통으로 옮기기. 응답 = [`DesktopEvent::TrashDone`]
    Trash { req: u64, paths: Vec<String> },
    /// 시청자가 보낸 채팅 → 원격 PC 화면(배너)에 표시
    Chat { msg: ChatMessage },
    /// 원격 동작 (화면 잠그기·입력 차단·에이전트 재시작). 응답 = [`DesktopEvent::ActionResult`]
    Action { req: u64, action: RemoteAction },
    /// 원격 클립보드에 이미지(PNG) 넣기
    SetClipboardImage {
        #[serde(with = "serde_bytes")]
        png: Vec<u8>,
    },
}

/// 콘솔 사용자 폴더들 (모르는 값은 빈 문자열).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserDirs {
    pub user: String,
    pub home: String,
    pub desktop: String,
    pub documents: String,
    pub downloads: String,
}

/// 채팅 메시지 하나.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    /// 코어가 붙이는 일련번호 (중복 표시 방지)
    pub id: u64,
    /// 보낸 사람 표시 이름 ("macbook-pro(tndnjstl)", 원격 PC 쪽이면 콘솔 사용자 이름)
    pub from: String,
    /// 보낸 세션 id. 원격 PC 앞의 사람이면 "local"
    pub from_id: String,
    pub text: String,
    /// 유닉스 ms
    pub ts: u64,
}

/// 원격 동작.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RemoteAction {
    /// 화면 잠그기 (윈도우 LockWorkStation, 맥 잠금 화면)
    LockScreen,
    /// 원격 PC 의 물리 키보드·마우스 막기/풀기 (원격 입력은 계속 됨)
    BlockInput { on: bool },
    /// 에이전트 프로세스 다시 시작 (서비스/LaunchAgent 가 다시 띄움)
    RestartAgent,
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
    // ── 아래는 features 담당 추가 ──
    UserDirs { req: u64, dirs: Option<UserDirs> },
    /// 휴지통 결과. error = None 이면 모두 옮김
    TrashDone { req: u64, error: Option<String> },
    /// 원격 PC 앞의 사람이 배너에서 보낸 채팅 답장
    ChatReply { text: String },
    /// 원격 동작 결과: Ok(알림 문구) / Err(오류 문구)
    ActionResult { req: u64, result: Result<String, String> },
    /// 입력 차단 상태가 저절로 바뀜 (예: 원격 PC 에서 Ctrl+Alt+Del 로 풀림)
    InputBlocked { on: bool, reason: String },
    /// 원격 PC 클립보드가 이미지로 바뀜 (PNG)
    ClipboardImage {
        #[serde(with = "serde_bytes")]
        png: Vec<u8>,
        width: u32,
        height: u32,
    },
    /// (media 추가) Opus 패킷 하나 (48kHz 스테레오, 보통 20ms = 960 샘플). `SetAudio{on:true}` 동안만.
    Audio {
        #[serde(with = "serde_bytes")]
        data: Vec<u8>,
        /// 캡처 시각 (단조 증가 마이크로초)
        ts_us: u64,
        /// 이 패킷의 샘플 수 (채널당, 48kHz 기준)
        samples: u32,
    },
    /// (media 추가) 지금 쓰는 인코더·소리 장치 정보. 바뀔 때마다(인코더 생성·대체 등) 보낸다.
    MediaInfo(MediaInfo),
}

/// 플랫폼이 알려 주는 미디어(인코더·소리) 정보. `/api/info` 의 `media` 에도 실린다.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaInfo {
    /// 영상 인코더 이름 ("openh264", "VideoToolbox", "NVIDIA H.264 Encoder MFT" …). 아직 모르면 빈 문자열
    #[serde(default)]
    pub video_encoder: String,
    /// 하드웨어 인코더인가
    #[serde(default)]
    pub hardware: bool,
    /// 이 플랫폼이 원격 소리를 보낼 수 있는가
    #[serde(default)]
    pub audio: bool,
    /// 소리 캡처 방식·상태 ("WASAPI 루프백 (스피커 …)", "ScreenCaptureKit", 오류 문구 …)
    #[serde(default)]
    pub audio_source: String,
}
