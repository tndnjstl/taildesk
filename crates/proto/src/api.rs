//! HTTP API (`http://<호스트>:47800/api/...`). 테일넷 주소·루프백에서만 받는다.
//! 모든 응답은 `Access-Control-Allow-Origin: *`.
//!
//! | 메서드 | 경로 | 설명 |
//! |---|---|---|
//! | GET | /api/info | [`HostInfo`] |
//! | GET | /api/sessions | `Vec<SessionInfo>` |
//! | DELETE | /api/sessions/{id} | 세션 끊기 (AI 세션이면 그 주소를 10분 차단) |
//! | GET | /api/peers | [`PeersResponse`] (tailscale status + 각 기기 /api/info) |
//! | GET | /api/screenshot | PNG/JPEG. 쿼리 [`ScreenshotQuery`], 헤더 `X-TailDesk-*` |
//! | POST | /api/input | [`InputRequest`] → [`OkResponse`] |
//! | GET | /api/clipboard | [`ClipboardBody`] |
//! | POST | /api/clipboard | [`ClipboardBody`] → [`OkResponse`] |
//! | GET | /ws | WebSocket 시그널링 |
//! | GET | / | 내장 웹 클라이언트 |

use serde::{Deserialize, Serialize};

use crate::{DesktopState, DisplayInfo, SessionInfo};

/// /api/info, 그리고 시그널링 welcome 의 host.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostInfo {
    /// 표시 이름 (기본: tailscale 기기 이름, 예 "hp-windows")
    pub name: String,
    /// OS 호스트 이름
    pub hostname: String,
    /// "windows" | "macos"
    pub os: String,
    pub os_version: String,
    /// TailDesk 버전
    pub version: String,
    pub protocol: u32,
    /// 이 기기의 테일넷 주소들
    pub tailscale_ips: Vec<String>,
    /// MagicDNS 이름 (끝의 점 제외). 모르면 빈 문자열.
    pub dns_name: String,
    pub displays: Vec<DisplayInfo>,
    pub current_display: u32,
    pub state: DesktopState,
    pub sessions: Vec<SessionInfo>,
    /// (media 추가) 인코더·소리·자동 화질 상태. 구버전 에이전트는 없음
    #[serde(default)]
    pub media: MediaStatus,
}

/// (media 추가) 인코딩·소리 상태: `/api/info` 의 `media`, control 의 `{"t":"media",…}`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaStatus {
    /// 영상 인코더 ("openh264" / "VideoToolbox" / Media Foundation MFT 이름). 모르면 빈 문자열
    #[serde(default)]
    pub video_encoder: String,
    /// 하드웨어 인코더인가
    #[serde(default)]
    pub hardware: bool,
    /// 지금 목표 비트레이트 (bps) — 자동 화질이면 네트워크에 맞춰 바뀐다
    #[serde(default)]
    pub target_bitrate: u32,
    /// 지금 목표 fps
    #[serde(default)]
    pub target_fps: u32,
    /// 자동 화질 켜짐
    #[serde(default)]
    pub auto: bool,
    /// 가장 나쁜 시청자의 최근 손실률 (0~1, RTCP 수신 보고)
    #[serde(default)]
    pub loss: f64,
    /// 가장 나쁜 시청자의 RTT (ms, RTCP). 모르면 0
    #[serde(default)]
    pub rtt_ms: u32,
    /// 원격 소리를 보낼 수 있음
    #[serde(default)]
    pub audio: bool,
    /// 지금 소리를 캡처·송출 중 (소리를 켠 시청자 있음)
    #[serde(default)]
    pub audio_on: bool,
    /// 소리 캡처 방식·상태
    #[serde(default)]
    pub audio_source: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerInfo {
    /// tailscale 기기 이름 (HostName)
    pub name: String,
    pub dns_name: String,
    /// 첫 번째 테일넷 IPv4
    pub ip: String,
    /// tailscale 이 알려준 OS ("windows", "macOS", "android" …)
    pub os: String,
    pub online: bool,
    /// 응답한 에이전트 자신
    pub is_self: bool,
    /// TailDesk 에이전트가 돌고 있으면 그 정보
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taildesk: Option<HostInfo>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeersResponse {
    pub peers: Vec<PeerInfo>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageFormat {
    #[default]
    Png,
    Jpeg,
}

/// GET /api/screenshot 쿼리.
/// 응답 헤더: `X-TailDesk-Width`/`-Height` (원본 화면 픽셀), `X-TailDesk-Display`,
/// `X-TailDesk-Scale` (실제 적용 배율), `X-TailDesk-Image-Width`/`-Height`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenshotQuery {
    #[serde(default)]
    pub display: Option<u32>,
    /// 0.05~1.0, 기본 1.0
    #[serde(default)]
    pub scale: Option<f64>,
    #[serde(default)]
    pub format: Option<ImageFormat>,
    /// JPEG 품질 1~100, 기본 80
    #[serde(default)]
    pub quality: Option<u8>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MouseButton {
    #[default]
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

impl MouseButton {
    /// W3C 버튼 번호 (input 채널의 `b`).
    pub fn code(self) -> u8 {
        match self {
            MouseButton::Left => crate::input::BTN_LEFT,
            MouseButton::Middle => crate::input::BTN_MIDDLE,
            MouseButton::Right => crate::input::BTN_RIGHT,
            MouseButton::Back => crate::input::BTN_BACK,
            MouseButton::Forward => crate::input::BTN_FORWARD,
        }
    }
}

fn one() -> u32 {
    1
}

/// POST /api/input 의 동작 하나. 좌표는 **화면 원본 픽셀** (screenshot 헤더의 Width/Height 기준).
/// `InputRequest.scale` 을 주면 좌표를 그 배율의 스크린샷 기준으로 해석한다.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Action {
    Move { x: f64, y: f64 },
    /// x,y 를 생략하면 현재 위치에서 클릭. count=2 더블클릭.
    Click {
        #[serde(default)]
        x: Option<f64>,
        #[serde(default)]
        y: Option<f64>,
        #[serde(default)]
        button: MouseButton,
        #[serde(default = "one")]
        count: u32,
    },
    Down {
        #[serde(default)]
        x: Option<f64>,
        #[serde(default)]
        y: Option<f64>,
        #[serde(default)]
        button: MouseButton,
    },
    Up {
        #[serde(default)]
        x: Option<f64>,
        #[serde(default)]
        y: Option<f64>,
        #[serde(default)]
        button: MouseButton,
    },
    /// 스크롤. dy 양수 = 아래로, 단위 = 칸(notch).
    Scroll {
        #[serde(default)]
        x: Option<f64>,
        #[serde(default)]
        y: Option<f64>,
        #[serde(default)]
        dx: f64,
        #[serde(default)]
        dy: f64,
    },
    Drag {
        from_x: f64,
        from_y: f64,
        to_x: f64,
        to_y: f64,
        #[serde(default)]
        button: MouseButton,
    },
    /// 유니코드 텍스트 입력
    Type { text: String },
    /// 조합키. 예 "ctrl+c", "enter", "win+r", "ctrl+alt+del", "alt+f4", "hangul"
    Key { combo: String },
    KeyDown { key: String },
    KeyUp { key: String },
    /// 동작 사이 대기 (최대 10000ms)
    Wait { ms: u64 },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InputRequest {
    #[serde(default)]
    pub display: Option<u32>,
    /// 좌표 배율 (스크린샷을 scale 로 찍었으면 같은 값). 기본 1.0
    #[serde(default)]
    pub scale: Option<f64>,
    pub actions: Vec<Action>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipboardBody {
    pub text: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OkResponse {
    pub ok: bool,
}

/// 오류 응답 본문 (HTTP 4xx/5xx).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiError {
    pub error: String,
}
