//! 윈도우 전용 구현.

mod helper;
mod install;
mod logging;
mod selftest;
mod service;
mod session;
mod supervisor;
mod user_ops;
mod util;

const USAGE: &str = "\
taildesk-agent — TailDesk 윈도우 에이전트

사용법:
  taildesk-agent install [--no-start]   설치/업그레이드 (관리자)
  taildesk-agent uninstall              제거 (관리자)
  taildesk-agent run [--port N] [--allow-any-ip] [--log 파일]
                                        디버그: 현재 세션에서 코어 + 캡처 (TAILDESK_ENCODER=software 면 openh264)
  taildesk-agent selftest [--out 파일] [--png 파일] [--bench N]
                                        헬퍼 기능 점검
  taildesk-agent console-run [--wait 초] -- <명령…>
                                        개발용(SYSTEM 전용): 콘솔 세션에 이 exe 를 SYSTEM 으로 실행
  taildesk-agent pipe-test [--out 파일] [--png 파일] [--stream 초] [--banner 초]
                                        개발용(SYSTEM 전용): 서비스 감독 + 헬퍼 경로 시험 (코어 없이)
  taildesk-agent version
  (service, helper --pipe <이름>, ensure(감시 예약 작업), user-trash, user-lock 은 내부용)";

pub fn main(args: Vec<String>) -> i32 {
    let cmd = args.first().map(String::as_str).unwrap_or("");
    let rest = if args.is_empty() { &[][..] } else { &args[1..] };
    // 서비스가 콘솔 사용자로 창 없이 띄우는 내부 명령 (종료 코드가 결과)
    match cmd {
        "user-trash" => return user_ops::user_trash_main(rest),
        "user-lock" => return user_ops::user_lock_main(),
        _ => {}
    }
    let r = match cmd {
        "service" => service::run(),
        "helper" => {
            logging::init_helper("helper.log");
            match arg_value(rest, "--pipe") {
                Some(p) => helper::helper_main(&p),
                None => Err(anyhow::anyhow!("--pipe 필요")),
            }
        }
        "ensure" => {
            logging::init_file("watchdog.log");
            install::ensure(rest)
        }
        "install" => install::install(rest),
        "uninstall" => install::uninstall(rest),
        #[cfg(feature = "core")]
        "run" => run_console(rest),
        #[cfg(not(feature = "core"))]
        "run" => Err(anyhow::anyhow!("코어 없이 빌드됨 (--features core)")),
        "pipe-test" => selftest::pipe_test(rest),
        "selftest" => selftest::selftest(rest),
        "console-run" => selftest::console_run(rest),
        "user-run" => selftest::user_run(rest),
        "version" | "--version" | "-V" => {
            println!("taildesk-agent {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        "" | "help" | "--help" | "-h" => {
            println!("{USAGE}");
            Ok(())
        }
        other => {
            eprintln!("알 수 없는 명령: {other}\n\n{USAGE}");
            return 2;
        }
    };
    match r {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("오류: {e:#}");
            tracing::error!("{cmd} 실패: {e:#}");
            1
        }
    }
}

pub fn arg_value(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

#[cfg(feature = "core")]
/// `run`: 디버그용 — 현재 세션에서 코어 + 캡처 백엔드를 한 프로세스로.
fn run_console(args: &[String]) -> anyhow::Result<()> {
    use taildesk_agent_core::{AgentConfig, DesktopLink};
    use taildesk_proto::{DesktopCommand, DesktopEvent};

    match arg_value(args, "--log") {
        Some(f) => logging::init_console_file(std::path::Path::new(&f)),
        None => logging::init_console(),
    }
    helper::set_dpi_awareness();
    let mut cfg = AgentConfig { os: "windows".into(), os_version: util::os_version(), server: taildesk_agent_core::settings::server(), ..Default::default() };
    if let Some(p) = arg_value(args, "--port") {
        cfg.port = p.parse()?;
    }
    cfg.allow_any_ip = args.iter().any(|a| a == "--allow-any-ip");
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    rt.block_on(async move {
        let (link, mut cmd_rx, ev_tx) = DesktopLink::pair();
        let backend = helper::Backend::start(ev_tx.clone(), true);
        let _ = ev_tx.send(DesktopEvent::Ready);
        let fwd = tokio::spawn(async move {
            while let Some(c) = cmd_rx.recv().await {
                if matches!(c, DesktopCommand::Shutdown) {
                    break;
                }
                backend.handle(c);
            }
            tokio::task::spawn_blocking(move || backend.stop()).await.ok();
        });
        tracing::info!("run: 포트 {} (Ctrl+C 로 끝)", cfg.port);
        let r = taildesk_agent_core::run(cfg, link, async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await;
        let _ = tokio::time::timeout(std::time::Duration::from_secs(3), fwd).await;
        r
    })
}
