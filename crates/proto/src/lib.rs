//! TailDesk 공용 규약.
//!
//! - [`signal`]  : WebSocket 시그널링 (`ws://<호스트>:47800/ws`)
//! - [`input`]   : `input` 데이터채널 (마우스·키보드)
//! - [`control`] : `control` 데이터채널 (화면 목록, 커서, 클립보드, 세션, 품질 …)
//! - [`file`]    : `file` 데이터채널 (파일 올리기)
//! - [`fs`]      : `fs` 데이터채널 (원격 파일 관리자·내려받기·클립보드 이미지)
//! - [`api`]     : HTTP API (`/api/*`) 요청·응답 타입 — AI·CLI·대시보드용
//! - [`desktop`] : 에이전트 코어 ↔ 플랫폼(윈도우/맥) 사이의 명령·이벤트
//! - [`ipc`]     : 윈도우 서비스 ↔ 세션 헬퍼 사이 파이프 프레이밍(MessagePack)
//! - [`keys`]    : 사람이 쓰는 키 이름("ctrl+c") → W3C `KeyboardEvent.code`
//! - [`net`]     : 테일넷 주소 판별
//! - [`server`]  : TailDesk 서버(랑데부·릴레이) — 에이전트 상시 연결, 기기 목록, 접속 기록, TURN
//!
//! JSON 은 모두 camelCase, 메시지 종류는 `"t"` 필드로 구분한다.
//! 자세한 설명은 `docs/PROTOCOL.md`.

pub mod api;
pub mod control;
pub mod desktop;
pub mod file;
pub mod fs;
pub mod input;
pub mod ipc;
pub mod keys;
pub mod net;
pub mod server;
pub mod signal;

pub use api::*;
pub use control::*;
pub use desktop::*;
pub use file::*;
pub use fs::*;
pub use input::*;
pub use signal::*;

/// 에이전트 기본 포트 (HTTP + WebSocket, TCP).
pub const DEFAULT_PORT: u16 = 47800;
/// 규약 버전. 호환이 깨지는 변경 때만 올린다.
pub const PROTOCOL_VERSION: u32 = 1;
/// 데이터채널 이름.
pub const DC_INPUT: &str = "input";
pub const DC_CONTROL: &str = "control";
pub const DC_FILE: &str = "file";

/// 현재 시각(유닉스 밀리초).
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
