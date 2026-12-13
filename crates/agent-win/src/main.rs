//! TailDesk 윈도우 에이전트 (`taildesk-agent.exe`).
//!
//! 하위 명령:
//! - `install` / `uninstall` : `C:\Program Files\TailDesk\` 설치·제거 (서비스·방화벽·PATH·SAS 정책)
//! - `service`               : SCM 이 실행 (LocalSystem, 세션 0) — 코어 + 헬퍼 감독
//! - `helper --pipe <이름>`  : 서비스가 콘솔 세션에 띄우는 헬퍼 (캡처·입력·클립보드·배너)
//! - `run`                   : 디버그용. 현재 세션에서 코어 + 캡처를 한 프로세스로
//! - `selftest`              : 헬퍼 기능 점검 (캡처 1장 PNG, 화면 목록, 유휴 시간, 입력 데스크톱)
//! - `console-run <명령…>`   : 개발용(SYSTEM 전용). 이 exe 를 콘솔 세션에 SYSTEM 으로 띄움
//! - `version`

#[cfg(windows)]
mod win;

fn main() {
    #[cfg(windows)]
    {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let code = win::main(args);
        std::process::exit(code);
    }
    #[cfg(not(windows))]
    {
        eprintln!("taildesk-agent(윈도우용)은 윈도우에서만 동작합니다");
        std::process::exit(1);
    }
}
