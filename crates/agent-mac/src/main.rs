//! TailDesk 맥 에이전트 (mac 담당이 구현).
fn main() {
    #[cfg(not(target_os = "macos"))]
    eprintln!("taildesk-agent(맥용)은 macOS 에서만 동작합니다");
}
