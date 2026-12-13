//! TailDesk 윈도우 클라이언트.
//!
//! 내장한 웹 클라이언트(`client/dist`)를 `http://127.0.0.1:<포트>/` 에서 서빙하고 Edge 앱 창(`--app=`)으로 연다.
//! - 같은 출처 `GET /api/peers` = 로컬 `tailscale status --json` + 온라인 기기마다 `/api/info` (800ms)
//! - 127.0.0.1 은 보안 컨텍스트라 웹 클라이언트가 navigator.clipboard 를 쓸 수 있다
//! - 창마다 `/__taildesk/alive` SSE 연결을 유지 → 모든 창이 닫히면 프로세스도 끝난다
//! - 이미 떠 있으면 그 서버로 새 창만 연다
//! - 포트는 기본 47880 고정(웹 저장소 출처 유지), 쓰는 중이면 47881~47889, 그래도 안 되면 빈 포트
//!
//! 맥/리눅스에서도 `--serve-only [--port N]` 로 서버만 띄워 시험할 수 있다 (창 모드는 기본 브라우저로 연다).

#![cfg_attr(windows, windows_subsystem = "windows")]

mod peers;
mod platform;
mod server;

use std::io::Write;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use clap::Parser;

/// 기본 포트 (웹 저장소(localStorage)는 출처=포트별이라 되도록 같은 포트를 쓴다)
const DEFAULT_PORT: u16 = 47880;
/// 마지막 창이 닫힌 뒤 이 시간 동안 새 창이 없으면 종료 (새로 고침 여유)
const CLOSE_GRACE: Duration = Duration::from_secs(8);
/// 창이 한 번도 연결되지 않으면 이 시간 뒤 종료
const OPEN_TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Parser, Debug)]
#[command(name = "TailDesk", version, about = "TailDesk 원격 데스크톱 클라이언트")]
struct Args {
    /// 창을 열지 않고 서버만 띄운다 (시험용, Ctrl+C 로 종료)
    #[arg(long)]
    serve_only: bool,
    /// 포트 (기본: 47880, 쓰는 중이면 다른 빈 포트)
    #[arg(long)]
    port: Option<u16>,
    /// 창을 열지 않음 (시험용: 창 수명 감시·단일 실행은 그대로)
    #[arg(long, hide = true)]
    no_open: bool,
}

static LOG: OnceLock<Mutex<Option<std::fs::File>>> = OnceLock::new();

/// 로그: stderr + 데이터 폴더의 client.log
pub fn log(msg: &str) {
    eprintln!("{msg}");
    if let Some(m) = LOG.get() {
        if let Some(f) = m.lock().unwrap().as_mut() {
            let _ = writeln!(f, "{msg}");
        }
    }
}

fn port_file() -> PathBuf {
    platform::data_dir().join("client.port")
}

/// 이미 떠 있는 TailDesk 클라이언트 서버의 포트.
fn running_instance() -> Option<u16> {
    let port: u16 = std::fs::read_to_string(port_file()).ok()?.trim().parse().ok()?;
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_millis(400))
        .timeout(Duration::from_millis(800))
        .build();
    let body = agent
        .get(&format!("http://127.0.0.1:{port}/__taildesk/ping"))
        .call()
        .ok()?
        .into_string()
        .ok()?;
    (body.trim() == server::PING_BODY).then_some(port)
}

fn bind(port: Option<u16>) -> std::io::Result<std::net::TcpListener> {
    let try_bind = |p: u16| std::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, p)));
    if let Some(p) = port {
        return try_bind(p);
    }
    for p in DEFAULT_PORT..DEFAULT_PORT + 10 {
        if let Ok(l) = try_bind(p) {
            return Ok(l);
        }
    }
    try_bind(0)
}

fn main() {
    let args = match Args::try_parse() {
        Ok(a) => a,
        Err(e) => {
            platform::attach_parent_console();
            if matches!(e.kind(), clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion) {
                print!("{e}");
                std::process::exit(0);
            }
            platform::show_error(&e.to_string());
            std::process::exit(2);
        }
    };
    if args.serve_only {
        platform::attach_parent_console();
    }

    let dir = platform::data_dir();
    let _ = std::fs::create_dir_all(&dir);
    let log_name = if args.serve_only { "client-serve.log" } else { "client.log" };
    let log_file = std::fs::File::create(dir.join(log_name)).ok().map(|mut f| {
        let _ = f.write_all(b"\xEF\xBB\xBF"); // 윈도우 메모장·PowerShell 이 UTF-8 로 읽게
        f
    });
    let _ = LOG.set(Mutex::new(log_file));
    log(&format!("TailDesk 클라이언트 {} 시작", env!("CARGO_PKG_VERSION")));

    // 이미 떠 있으면 새 창만
    if !args.serve_only && args.port.is_none() {
        if let Some(port) = running_instance() {
            let url = format!("http://127.0.0.1:{port}/");
            log(&format!("이미 실행 중 ({url}) → 새 창만 엽니다"));
            if args.no_open {
                return;
            }
            if let Err(e) = platform::open_window(&url) {
                platform::show_error(&format!("창을 열지 못했습니다: {e}"));
                std::process::exit(1);
            }
            return;
        }
    }

    let listener = match bind(args.port) {
        Ok(l) => l,
        Err(e) => {
            platform::show_error(&format!("포트를 열지 못했습니다: {e}"));
            std::process::exit(1);
        }
    };
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
    let url = format!("http://127.0.0.1:{port}/");
    log(&format!("서버: {url}"));

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio 런타임");
    rt.block_on(async move {
        let alive = Arc::new(server::Alive::new());
        listener.set_nonblocking(true).expect("nonblocking");
        let listener = tokio::net::TcpListener::from_std(listener).expect("listener");
        let app = server::router(alive.clone(), port);
        let srv = tokio::spawn(async move {
            if let Err(e) = axum::serve(listener, app).await {
                log(&format!("서버 오류: {e}"));
            }
        });

        if args.serve_only {
            println!("TailDesk 클라이언트 서버: {url}  (Ctrl+C 로 종료)");
            let _ = std::io::stdout().flush();
            tokio::select! {
                _ = srv => {}
                _ = tokio::signal::ctrl_c() => {}
            }
            return;
        }

        let _ = std::fs::write(port_file(), port.to_string());
        match if args.no_open { Ok(None) } else { platform::open_window(&url) } {
            Ok(_child) => {}
            Err(e) => {
                platform::show_error(&format!("Edge 창을 열지 못했습니다: {e}"));
                cleanup(port);
                std::process::exit(1);
            }
        }

        // 창 생존 감시: 모든 창이 닫히면 종료
        loop {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let done = if alive.ever_connected() {
                alive.count() == 0 && alive.since_change() > CLOSE_GRACE
            } else {
                alive.since_start() > OPEN_TIMEOUT
            };
            if done {
                log("열린 창이 없어 종료합니다");
                break;
            }
        }
        cleanup(port);
    });
}

fn cleanup(port: u16) {
    let pf = port_file();
    if std::fs::read_to_string(&pf).ok().and_then(|s| s.trim().parse::<u16>().ok()) == Some(port) {
        let _ = std::fs::remove_file(pf);
    }
}
