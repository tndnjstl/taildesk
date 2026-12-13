//! TailDesk 안드로이드 에이전트 (JNI 공유 라이브러리 `libtaildesk_agent.so`).
//!
//! 안드로이드 폰 자체를 원격으로 보고 조작하게 한다 (RustDesk 의 안드로이드 호스트와 같은 역할).
//!
//! ```text
//!  [Kotlin: apps/client-android, 패키지 com.tndnjstl.taildesk.agent]        [Rust: 이 crate]
//!  AgentService (포그라운드 서비스)
//!   ├ 명령 스레드: NativeAgent.nativePoll() ◀──────── OpQueue ◀── 명령 중계 ◀── agent-core (DesktopCommand)
//!   │    → 화면(ScreenCapture) / 입력(InputService) / 클립보드 / 알림
//!   ├ ScreenCapture: MediaProjection → VirtualDisplay → MediaCodec(H.264, Surface 입력)
//!   │    → NativeAgent.nativePushFrame() ─────────────▶ FrameAssembler(SPS/PPS 붙이기) ─▶ DesktopEvent::Frame
//!   └ 상태·화면 목록·클립보드·끊기 → NativeAgent.nativeEvent(JSON) ─▶ DesktopEvent
//!  InputService (접근성 서비스): dispatchGesture·전역 동작·글자 입력
//! ```
//!
//! - Rust 는 JVM 을 부르지 않는다. Kotlin 이 전용 스레드에서 [`agent::Agent::poll`] 로 할 일([`ops::Op`], JSON)을 꺼내 간다.
//!   → JNI 쪽은 '호출받기'만 있어서 스레드 붙이기·전역 참조가 필요 없다.
//! - 마우스·키보드 이벤트(`InputEvent`)를 폰 동작(터치·뒤로·홈·글자)으로 바꾸는 규칙은 [`input`] 에 있고,
//!   맥 호스트에서 `cargo test` 로 시험한다. Kotlin 은 받은 동작을 그대로 실행만 한다.
//! - 포트 47800, 테일넷·루프백 주소만 허용(agent-core). 폰엔 tailscale CLI 가 없어 접속자는 IP 로 표시된다.

pub mod agent;
pub mod events;
pub mod frames;
pub mod input;
pub mod jni_glue;
pub mod logging;
pub mod ops;

pub use agent::{Agent, StartConfig};

/// 이 라이브러리 버전 (앱 화면·로그 표시용)
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
