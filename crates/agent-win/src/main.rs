//! TailDesk 윈도우 에이전트 (windows 담당이 구현).
fn main() {
    #[cfg(not(windows))]
    eprintln!("taildesk-agent(윈도우용)은 윈도우에서만 동작합니다");
}
