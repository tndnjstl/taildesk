//! 로그: 크기 제한 회전 파일(5MB × 보관 3개) + 헬퍼 로그를 서비스로 보내는 tracing 레이어.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use taildesk_proto::DesktopEvent;
use tokio::sync::mpsc::UnboundedSender;
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer};

const MAX_BYTES: u64 = 5 * 1024 * 1024;
/// agent.log 외에 보관하는 이전 파일 수 (agent.log.1 … .2)
const KEEP: u32 = 2;

/// 기본 필터: webrtc 계열은 시끄러우니 warn 부터.
const DEFAULT_FILTER: &str = "info,webrtc=warn,webrtc_ice=warn,webrtc_dtls=warn,webrtc_sctp=warn,webrtc_srtp=warn,webrtc_mdns=warn,webrtc_data=warn,interceptor=warn,turn=warn,stun=warn,rtp=warn,rtcp=warn,sdp=warn";

struct Rotating {
    path: PathBuf,
    file: Option<File>,
    size: u64,
}

impl Rotating {
    fn open(path: PathBuf) -> Self {
        let mut r = Rotating { path, file: None, size: 0 };
        r.reopen();
        r
    }
    fn reopen(&mut self) {
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        self.file = OpenOptions::new().create(true).append(true).open(&self.path).ok();
        self.size = self.file.as_ref().and_then(|f| f.metadata().ok()).map(|m| m.len()).unwrap_or(0);
    }
    fn rotate(&mut self) {
        self.file = None;
        let name = |i: u32| {
            let mut p = self.path.clone().into_os_string();
            p.push(format!(".{i}"));
            PathBuf::from(p)
        };
        let _ = std::fs::remove_file(name(KEEP));
        for i in (1..KEEP).rev() {
            let _ = std::fs::rename(name(i), name(i + 1));
        }
        let _ = std::fs::rename(&self.path, name(1));
        self.reopen();
    }
    fn write(&mut self, buf: &[u8]) {
        if self.size + buf.len() as u64 > MAX_BYTES {
            self.rotate();
        }
        if self.file.is_none() {
            self.reopen();
        }
        if let Some(f) = self.file.as_mut() {
            if f.write_all(buf).is_ok() {
                self.size += buf.len() as u64;
            } else {
                self.file = None;
            }
        }
    }
}

#[derive(Clone)]
pub struct FileWriter(Arc<Mutex<Rotating>>);

pub struct FileWriterGuard<'a>(&'a FileWriter);

impl Write for FileWriterGuard<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if let Ok(mut r) = self.0 .0.lock() {
            r.write(buf);
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for FileWriter {
    type Writer = FileWriterGuard<'a>;
    fn make_writer(&'a self) -> Self::Writer {
        FileWriterGuard(self)
    }
}

fn filter() -> EnvFilter {
    EnvFilter::try_from_env("TAILDESK_LOG").unwrap_or_else(|_| EnvFilter::new(DEFAULT_FILTER))
}

/// 서비스: `C:\ProgramData\TailDesk\logs\agent.log`
pub fn init_file(name: &str) {
    let w = FileWriter(Arc::new(Mutex::new(Rotating::open(super::util::log_dir().join(name)))));
    let _ = tracing_subscriber::registry()
        .with(filter())
        .with(tracing_subscriber::fmt::layer().with_ansi(false).with_writer(w))
        .try_init();
    install_panic_hook();
}

/// 헬퍼: 자기 파일(helper.log) + info 이상은 파이프로 서비스에 전달
pub fn init_helper(name: &str) {
    let w = FileWriter(Arc::new(Mutex::new(Rotating::open(super::util::log_dir().join(name)))));
    let _ = tracing_subscriber::registry()
        .with(filter())
        .with(tracing_subscriber::fmt::layer().with_ansi(false).with_writer(w))
        .with(ForwardLayer)
        .try_init();
    // 헬퍼는 어느 스레드든 패닉하면 끝낸다 → 서비스가 백오프로 새로 띄움 (반쯤 죽은 상태로 남지 않게)
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        tracing::error!("헬퍼 패닉 → 종료: {info}");
        prev(info);
        std::process::exit(3);
    }));
}

/// 콘솔(run): stderr
#[cfg_attr(not(feature = "core"), allow(dead_code))]
pub fn init_console() {
    let _ = tracing_subscriber::registry()
        .with(EnvFilter::try_from_env("TAILDESK_LOG").unwrap_or_else(|_| EnvFilter::new(DEFAULT_FILTER)))
        .with(tracing_subscriber::fmt::layer().with_writer(std::io::stderr))
        .try_init();
}

/// (media) `run --log 파일`: 콘솔(stderr)과 파일 양쪽 — console-run 으로 띄우면 stderr 가 안 보여서
#[cfg_attr(not(feature = "core"), allow(dead_code))]
pub fn init_console_file(path: &std::path::Path) {
    let w = FileWriter(Arc::new(Mutex::new(Rotating::open(path.to_path_buf()))));
    let _ = tracing_subscriber::registry()
        .with(filter())
        .with(tracing_subscriber::fmt::layer().with_writer(std::io::stderr))
        .with(tracing_subscriber::fmt::layer().with_ansi(false).with_writer(w))
        .try_init();
}

fn install_panic_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        tracing::error!("패닉: {info}");
        prev(info);
    }));
}

// ---------- 헬퍼 → 서비스 로그 전달 ----------

static FORWARD: OnceLock<Mutex<Option<UnboundedSender<DesktopEvent>>>> = OnceLock::new();

pub fn set_forward(tx: Option<UnboundedSender<DesktopEvent>>) {
    let m = FORWARD.get_or_init(|| Mutex::new(None));
    if let Ok(mut g) = m.lock() {
        *g = tx;
    }
}

struct ForwardLayer;

struct MsgVisitor(String);

impl Visit for MsgVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            if !self.0.is_empty() {
                self.0.insert_str(0, " ");
            }
            self.0.insert_str(0, &format!("{value:?}"));
        } else {
            self.0.push_str(&format!(" {}={:?}", field.name(), value));
        }
    }
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            if !self.0.is_empty() {
                self.0.insert_str(0, " ");
            }
            self.0.insert_str(0, value);
        } else {
            self.0.push_str(&format!(" {}={}", field.name(), value));
        }
    }
}

impl<S: Subscriber> Layer<S> for ForwardLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let lvl = *event.metadata().level();
        if lvl > Level::INFO {
            return;
        }
        let Some(m) = FORWARD.get() else { return };
        let Ok(g) = m.lock() else { return };
        let Some(tx) = g.as_ref() else { return };
        let mut v = MsgVisitor(String::new());
        event.record(&mut v);
        let level = match lvl {
            Level::ERROR => "error",
            Level::WARN => "warn",
            _ => "info",
        };
        let _ = tx.send(DesktopEvent::Log { level: level.into(), msg: v.0 });
    }
}
