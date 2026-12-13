//! TailDesk 에이전트 공통부 (윈도우·맥 에이전트가 같이 씀).
//!
//! 플랫폼 crate 는 [`DesktopLink`] (명령 보내는 쪽 + 이벤트 받는 쪽 채널)를 만들어 [`run`] 에 넘긴다.
//! 코어가 하는 일:
//! - `0.0.0.0:47800` (+ `[::]:47800`) HTTP/WebSocket 서버. 테일넷·루프백 주소만 허용
//! - `tailscale whois` 로 접속자 기기·사용자 확인, `tailscale status` 로 피어 목록
//! - WebSocket 시그널링 → WebRTC(H.264 sendonly + input/control/file 데이터채널)
//! - 인코딩된 프레임 하나를 모든 시청자에게 팬아웃, 새 시청자/PLI 때 키프레임 요청
//! - 세션 목록·끊기·보기전용, 원격 PC 배너 갱신
//! - (media) 원격 소리: 세션별 Opus 트랙(소리를 켠 세션에만), 소리를 켠 시청자가 있을 때만 `SetAudio{on:true}`
//! - (media) 자동 화질: 시청자 RTCP 수신 보고(손실·지터·RTT) → 가장 나쁜 시청자 기준으로 공통 비트레이트·fps 조절 ([`abr`])
//! - AI/CLI 용 HTTP API (screenshot/input/clipboard)
//! - 내장 웹 클라이언트(`client/dist`) 제공
//! - (설정 시) TailDesk 서버에 상시 연결: 기기 등록·접속 기록 보고·서버 경유 시그널링·TURN 자격 ([`AgentConfig::server`])
//! - 자기 감시 [`watchdog`]: 맥·윈도우 에이전트가 켠다. 응답이 1분 넘게 없으면 프로세스를 끝내 launchd·SCM 이 다시 띄우게
//!
//! 규약은 `taildesk-proto`, 설명은 `docs/PROTOCOL.md`·`docs/DESIGN.md`.
//!
//! ## 플랫폼이 지켜야 할 것 (요약)
//! - 시작하면 [`DesktopEvent::Ready`] → `Displays` → `State` 를 보낸다. (코어는 Ready 를 받으면
//!   SetEncoding → SetDisplay → Banner → (송출 중이면) StartStream + KeyFrame 을 다시 보낸다)
//! - `StartStream` ~ `StopStream` 사이에만 `Frame` 을 보낸다 (시청자 0명이면 캡처·인코딩을 멈춰 유휴 CPU ≈ 0).
//! - 요청형 명령(Screenshot/GetClipboard/GetDownloadDir)은 같은 `req` 로 답한다.
//! - 코어가 끝날 때 `Banner{[]}` → `StopStream` → `Shutdown` 을 보낸다.

use std::future::Future;
use std::path::PathBuf;

pub use taildesk_proto as proto;

/// 권장 로그 필터 (`RUST_LOG` 가 없을 때). webrtc-rs 하위 crate 들은 연결을 닫을 때마다
/// "Failed to close candidate … the agent is closed" 같은 무해한 WARN 을 많이 찍으므로 error 만 남긴다.
/// 예: `EnvFilter::new(std::env::var("RUST_LOG").unwrap_or_else(|_| taildesk_agent_core::LOG_FILTER.into()))`
pub const LOG_FILTER: &str = "info,webrtc=error,webrtc_ice=error,webrtc_sctp=error,webrtc_dtls=error,webrtc_srtp=error,webrtc_data=error,webrtc_mdns=error,interceptor=error";
use taildesk_proto::{DesktopCommand, DesktopEvent};
use tokio::sync::mpsc;

pub mod abr;
mod actions;
mod api;
mod core;
mod features;
mod files;
mod fsmgr;
pub mod h264;
mod link;
mod rtc;
mod server;
pub mod settings;
mod signaling;
mod sysinfo;
mod tailscale;
pub mod testclient;
pub mod testdesk;
pub mod watchdog;
mod web;
mod zipw;

/// 에이전트 설정.
#[derive(Debug, Clone)]
pub struct AgentConfig {
    /// 기본 47800
    pub port: u16,
    /// tailscale CLI 경로. None 이면 OS 별 기본 위치·PATH 에서 찾는다.
    pub tailscale_bin: Option<PathBuf>,
    /// 표시 이름. None 이면 tailscale 기기 이름.
    pub name: Option<String>,
    /// 개발용: 테일넷이 아닌 주소도 허용 (기본 false)
    pub allow_any_ip: bool,
    /// "windows" | "macos"
    pub os: String,
    pub os_version: String,
    /// TailDesk 서버 주소 (예 "http://100.115.34.104:47900", "han-ubuntu"). None 이면 서버 없이 직접 접속만.
    /// 서버가 없거나 죽어 있어도 에이전트는 직접 접속으로 그대로 동작한다.
    /// 실제 에이전트는 [`settings::server`] 로 정한다 (기본값·환경 변수·설정 파일).
    pub server: Option<String>,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            port: taildesk_proto::DEFAULT_PORT,
            tailscale_bin: None,
            name: None,
            allow_any_ip: false,
            os: std::env::consts::OS.to_string(),
            os_version: String::new(),
            server: None,
        }
    }
}

/// 플랫폼(데스크톱)과 코어를 잇는 채널.
pub struct DesktopLink {
    /// 코어 → 플랫폼
    pub commands: mpsc::UnboundedSender<DesktopCommand>,
    /// 플랫폼 → 코어
    pub events: mpsc::UnboundedReceiver<DesktopEvent>,
}

impl DesktopLink {
    /// 양쪽 끝을 만든다. 돌려주는 값: (코어에 줄 링크, 플랫폼이 쓸 (명령 수신, 이벤트 송신))
    pub fn pair() -> (DesktopLink, mpsc::UnboundedReceiver<DesktopCommand>, mpsc::UnboundedSender<DesktopEvent>) {
        let (ctx, crx) = mpsc::unbounded_channel();
        let (etx, erx) = mpsc::unbounded_channel();
        (DesktopLink { commands: ctx, events: erx }, crx, etx)
    }
}

/// 에이전트 실행. `shutdown` 이 끝나면 모든 세션에 kicked 를 보내고 정리한 뒤 돌아온다.
///
/// 플랫폼 쪽 이벤트 채널이 닫혀도(플랫폼이 죽음) 세션을 정리하고 오류로 돌아온다.
/// 포트를 열 수 없으면 바로 오류.
pub async fn run(config: AgentConfig, desktop: DesktopLink, shutdown: impl Future<Output = ()> + Send + 'static) -> anyhow::Result<()> {
    server::run(config, desktop, shutdown).await
}
