//! TailDesk 맥 에이전트.
//!
//! 메인 스레드 = AppKit(NSApplication, 배너·입력 소스), 별도 스레드 = tokio(agent-core 서버) + 플랫폼 스레드들
//! (캡처·인코딩, 입력, 커서, 클립보드, 감시).
//!
//! ```text
//! taildesk-agent [run] [--port N] [--name 이름] [--allow-any-ip] [--no-prompt]
//! taildesk-agent perms [--request]       권한 상태 (화면 기록·손쉬운 사용)
//! taildesk-agent displays                화면 목록
//! taildesk-agent shot [-o a.png] [--display N] [--scale S] [--jpeg]
//! taildesk-agent stream-test [--seconds N] [--fps F] [--scale S] [--bitrate B] [--audio]
//! taildesk-agent enc-bench [--width W] [--height H] [--fps F] [--seconds N] [--encoder hw|sw|both]
//! taildesk-agent banner-test [--seconds N] [--chat]
//! taildesk-agent cursor-test [-o c.png]
//! taildesk-agent clip-test
//! taildesk-agent input-test [--text S] [--key Code] [--toggle-lang] [--move X Y] [--click] [--scroll DY]
//! taildesk-agent version
//! ```

// 코어 없이(--no-default-features) 시험 명령만 빌드할 땐 에이전트 경로가 안 쓰인다
#![cfg_attr(not(feature = "core"), allow(dead_code))]

#[cfg(target_os = "macos")]
mod banner;
#[cfg(target_os = "macos")]
mod capture;
#[cfg(target_os = "macos")]
mod clipboard;
#[cfg(target_os = "macos")]
mod cursor;
#[cfg(target_os = "macos")]
mod displays;
#[cfg(target_os = "macos")]
mod features;
#[cfg(target_os = "macos")]
mod input;
#[cfg(target_os = "macos")]
mod inputsource;
#[cfg(target_os = "macos")]
mod inputtest;
mod keymap;
#[cfg(target_os = "macos")]
mod perms;
#[cfg(target_os = "macos")]
mod platform;
#[cfg(target_os = "macos")]
mod power;
#[cfg(target_os = "macos")]
mod selftest;
#[cfg(target_os = "macos")]
mod sckaudio;
#[cfg(target_os = "macos")]
mod shared;
#[cfg(target_os = "macos")]
mod vtenc;

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("taildesk-agent(맥용)은 macOS 에서만 동작합니다");
    std::process::exit(1);
}

#[cfg(target_os = "macos")]
fn main() {
    mac::main()
}

#[cfg(target_os = "macos")]
mod mac {
    #[cfg(feature = "core")]
    use std::sync::{Arc, Mutex};
    #[cfg(feature = "core")]
    use std::time::Duration;

    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
    #[cfg(feature = "core")]
    use taildesk_agent_core::{AgentConfig, DesktopLink};
    #[cfg(feature = "core")]
    use taildesk_proto::{DesktopCommand, DesktopEvent};
    #[cfg(feature = "core")]
    use tokio::sync::mpsc;

    #[cfg(feature = "core")]
    use crate::platform::Platform;

    pub const VERSION: &str = env!("CARGO_PKG_VERSION");

    /// 간단한 인자 읽기
    pub struct Args(pub Vec<String>);

    impl Args {
        pub fn flag(&self, name: &str) -> bool {
            self.0.iter().any(|a| a == name)
        }
        pub fn value(&self, names: &[&str]) -> Option<String> {
            self.0.iter().position(|a| names.contains(&a.as_str())).and_then(|i| self.0.get(i + 1).cloned())
        }
        pub fn values(&self, name: &str, n: usize) -> Option<Vec<String>> {
            let i = self.0.iter().position(|a| a == name)?;
            let v: Vec<String> = self.0.iter().skip(i + 1).take(n).cloned().collect();
            (v.len() == n).then_some(v)
        }
        pub fn num<T: std::str::FromStr>(&self, names: &[&str]) -> Option<T> {
            self.value(names).and_then(|v| v.parse().ok())
        }
    }

    fn init_logging() {
        let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
            tracing_subscriber::EnvFilter::new(
                "info,webrtc=warn,webrtc_ice=warn,webrtc_sctp=warn,webrtc_dtls=warn,webrtc_srtp=warn,webrtc_mdns=warn,hyper=warn",
            )
        });
        let ansi = std::io::IsTerminal::is_terminal(&std::io::stderr());
        tracing_subscriber::fmt().with_env_filter(filter).with_writer(std::io::stderr).with_ansi(ansi).with_target(false).init();
    }

    /// LaunchAgent 로그(stderr 가 파일)가 너무 커지면 비운다
    fn trim_log_file() {
        use std::os::fd::FromRawFd;
        let f = std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(2) });
        if let Ok(m) = f.metadata() {
            if m.is_file() && m.len() > 20 * 1024 * 1024 {
                let _ = f.set_len(0);
            }
        }
    }

    pub fn os_version() -> String {
        let get = |arg: &str| {
            std::process::Command::new("/usr/bin/sw_vers")
                .arg(arg)
                .output()
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .unwrap_or_default()
        };
        let (v, b) = (get("-productVersion"), get("-buildVersion"));
        match (v.is_empty(), b.is_empty()) {
            (true, _) => "macOS".into(),
            (false, true) => format!("macOS {v}"),
            (false, false) => format!("macOS {v} ({b})"),
        }
    }

    pub fn main() {
        let argv: Vec<String> = std::env::args().skip(1).collect();
        let cmd = argv.first().filter(|a| !a.starts_with('-')).cloned().unwrap_or_else(|| "run".into());
        let args = Args(argv);
        if cmd == "version" || args.flag("--version") {
            println!("taildesk-agent {VERSION} (macOS)");
            return;
        }
        if cmd == "help" || args.flag("--help") || args.flag("-h") {
            println!("{}", include_str!("usage.txt"));
            return;
        }
        trim_log_file();
        init_logging();

        let mtm = MainThreadMarker::new().expect("메인 스레드에서 시작해야 함");
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);

        match cmd.as_str() {
            "run" => {
                std::thread::Builder::new().name("td-main".into()).spawn(move || run_agent(args)).expect("에이전트 스레드");
            }
            other => {
                let other = other.to_string();
                std::thread::Builder::new()
                    .name("td-selftest".into())
                    .spawn(move || {
                        let code = crate::selftest::run(&other, &args);
                        std::process::exit(code);
                    })
                    .expect("시험 스레드");
            }
        }
        app.run();
    }

    #[cfg(not(feature = "core"))]
    fn run_agent(_args: Args) {
        tracing::error!("이 빌드는 코어(agent-core) 없이 만들어져 에이전트를 실행할 수 없습니다 (시험 명령만 가능)");
        std::process::exit(2);
    }

    /// 에이전트 본체 (tokio 런타임). 코어가 오류로 끝나면 같은 프로세스 안에서 점점 늦게 다시 시도한다
    /// (launchd KeepAlive 로 인한 빠른 재시작 반복을 피함). 다만 1분 넘게 응답이 없으면 자기 감시가
    /// 프로세스를 끝내 launchd 가 새로 띄운다 ([`taildesk_agent_core::watchdog`]).
    #[cfg(feature = "core")]
    fn run_agent(args: Args) {
        let st = crate::perms::status();
        tracing::info!(
            "TailDesk 맥 에이전트 {VERSION} 시작 — {} / 사용자 {} / 화면 기록 {} / 손쉬운 사용 {}",
            os_version(),
            crate::shared::current_user(),
            if st.screen { "허용" } else { "없음" },
            if st.accessibility { "허용" } else { "없음" }
        );
        if !args.flag("--no-prompt") && (!st.screen || !st.accessibility) {
            let after = crate::perms::request_missing();
            if !after.screen {
                tracing::warn!("화면 기록 권한 없음 — {}", crate::perms::SCREEN_HINT);
            }
            if !after.accessibility {
                tracing::warn!("손쉬운 사용 권한 없음 — {}", crate::perms::AX_HINT);
            }
        }

        let mut cfg = AgentConfig { os: "macos".into(), os_version: os_version(), server: taildesk_agent_core::settings::server(), ..Default::default() };
        if let Some(p) = args.num::<u16>(&["--port"]).or_else(|| std::env::var("TAILDESK_PORT").ok().and_then(|v| v.parse().ok())) {
            cfg.port = p;
        }
        if let Some(n) = args.value(&["--name"]).or_else(|| std::env::var("TAILDESK_NAME").ok().filter(|s| !s.is_empty())) {
            cfg.name = Some(n);
        }
        if args.flag("--allow-any-ip") {
            cfg.allow_any_ip = true;
        }
        if let Some(t) = std::env::var_os("TAILDESK_TAILSCALE") {
            cfg.tailscale_bin = Some(t.into());
        }

        // 프로세스는 살아 있는데 응답이 멈추면 끝낸다 → launchd KeepAlive 가 다시 띄움
        let watchdog = taildesk_agent_core::watchdog::start(cfg.port);
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().thread_name("td-tokio").build().expect("tokio 런타임");
        rt.block_on(async move {
            // 플랫폼 ↔ (코어 실행마다 바뀌는) 링크 사이 중계
            let (pevt_tx, mut pevt_rx) = mpsc::unbounded_channel::<DesktopEvent>();
            let platform = Platform::start(pevt_tx);
            let (pcmd_tx, pcmd_rx) = std::sync::mpsc::channel::<DesktopCommand>();
            {
                let platform = platform.clone();
                std::thread::Builder::new()
                    .name("td-router".into())
                    .spawn(move || {
                        while let Ok(c) = pcmd_rx.recv() {
                            platform.handle(c);
                        }
                    })
                    .expect("명령 스레드");
            }
            let current: Arc<Mutex<Option<mpsc::UnboundedSender<DesktopEvent>>>> = Arc::new(Mutex::new(None));
            {
                let current = current.clone();
                tokio::spawn(async move {
                    while let Some(e) = pevt_rx.recv().await {
                        let tx = current.lock().unwrap().clone();
                        if let Some(tx) = tx {
                            let _ = tx.send(e);
                        }
                    }
                });
            }

            // 종료 신호 (launchd 는 SIGTERM)
            let (sd_tx, sd_rx) = tokio::sync::watch::channel(false);
            tokio::spawn(async move {
                use tokio::signal::unix::{signal, SignalKind};
                let mut term = signal(SignalKind::terminate()).expect("SIGTERM");
                let mut int = signal(SignalKind::interrupt()).expect("SIGINT");
                tokio::select! {
                    _ = term.recv() => tracing::info!("SIGTERM 받음 — 종료"),
                    _ = int.recv() => tracing::info!("SIGINT 받음 — 종료"),
                }
                let _ = sd_tx.send(true);
            });

            let mut backoff = Duration::from_secs(5);
            loop {
                let (link, mut cmd_rx, evt_tx) = DesktopLink::pair();
                *current.lock().unwrap() = Some(evt_tx);
                platform.reset();
                platform.announce();
                let pcmd = pcmd_tx.clone();
                let fwd = tokio::spawn(async move {
                    while let Some(c) = cmd_rx.recv().await {
                        if pcmd.send(c).is_err() {
                            break;
                        }
                    }
                });
                let mut sd = sd_rx.clone();
                let shutdown = async move {
                    let _ = sd.wait_for(|v| *v).await;
                };
                let started = std::time::Instant::now();
                let res = tokio::spawn(taildesk_agent_core::run(cfg.clone(), link, shutdown)).await;
                fwd.abort();
                *current.lock().unwrap() = None;
                let stopping = *sd_rx.borrow();
                match res {
                    Ok(Ok(())) => {
                        tracing::info!("코어 종료");
                        if stopping {
                            break;
                        }
                    }
                    Ok(Err(e)) => tracing::error!("코어 오류: {e:#}"),
                    Err(e) if e.is_panic() => tracing::error!("코어 패닉: {e}"),
                    Err(e) => tracing::error!("코어 작업 실패: {e}"),
                }
                if stopping {
                    break;
                }
                if started.elapsed() > Duration::from_secs(600) {
                    backoff = Duration::from_secs(5);
                }
                tracing::warn!("{}초 뒤 코어 다시 시작", backoff.as_secs());
                let mut sd = sd_rx.clone();
                tokio::select! {
                    _ = tokio::time::sleep(backoff) => {}
                    _ = sd.wait_for(|v| *v) => break,
                }
                backoff = (backoff * 2).min(Duration::from_secs(300));
            }
            platform.reset();
            tokio::time::sleep(Duration::from_millis(300)).await;
        });
        drop(watchdog);
        tracing::info!("에이전트 종료");
        std::process::exit(0);
    }
}

#[cfg(target_os = "macos")]
pub use mac::{os_version, Args};
