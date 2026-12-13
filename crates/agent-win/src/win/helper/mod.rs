//! 데스크톱 백엔드 (헬퍼 프로세스, 또는 `run` 모드에선 같은 프로세스).
//!
//! 스레드:
//! - capture : 입력 데스크톱 추적, DXGI/GDI 캡처, 커서, 상태·화면 목록 (+ encoder 스레드)
//! - input   : SendInput (입력 데스크톱 추적)
//! - ui      : 배너·채팅 창 + 클립보드(텍스트·이미지) (winsta0\default)
//! - audio   : (media) 소리를 켠 시청자가 있을 때 WASAPI 루프백 → Opus
//!
//! (media) 인코더는 하드웨어(Media Foundation MFT) 우선, 안 되면 openh264. 실제 쓰는 인코더·소리 장치는
//! [`MediaState`] 가 `DesktopEvent::MediaInfo` 로 알린다.
//!
//! 명령은 [`Backend::handle`] 로 들어오고, 이벤트는 [`EventTx`] 로 나간다.

pub mod audio;
pub mod capture;
pub mod chat;
pub mod clipimg;
pub mod cursor;
pub mod desk;
pub mod displays;
pub mod gpu;
pub mod input;
pub mod mf;
pub mod ui;

use std::sync::atomic::AtomicU32;
use std::sync::mpsc;
use std::sync::{Arc, Mutex, RwLock};

use taildesk_proto::{DesktopCommand, DesktopEvent, DisplayInfo, InputEvent, MediaInfo, RemoteAction};
use tokio::sync::mpsc::UnboundedSender;

pub type EventTx = UnboundedSender<DesktopEvent>;

/// 스레드 사이 공유 상태
#[derive(Default)]
pub struct Shared {
    pub displays: RwLock<Vec<DisplayInfo>>,
    pub current: AtomicU32,
}

/// (media) 지금 쓰는 인코더·소리 장치. 바뀔 때마다 MediaInfo 를 통째로 보낸다 (코어는 통째로 바꿔 끼움).
#[derive(Clone)]
pub struct MediaState {
    info: Arc<Mutex<MediaInfo>>,
    events: EventTx,
}

impl MediaState {
    pub fn new(events: EventTx) -> MediaState {
        let info = MediaInfo { video_encoder: String::new(), hardware: false, audio: true, audio_source: "WASAPI 루프백".into() };
        MediaState { info: Arc::new(Mutex::new(info)), events }
    }

    /// 고치고, 바뀌었으면 보낸다
    pub fn update(&self, f: impl FnOnce(&mut MediaInfo)) {
        let Ok(mut g) = self.info.lock() else { return };
        let old = g.clone();
        f(&mut g);
        if *g != old {
            let _ = self.events.send(DesktopEvent::MediaInfo(g.clone()));
        }
    }

    /// 로그용: 인코더 이름 (하드웨어면 표시)
    pub fn video_name(&self) -> String {
        self.info.lock().map(|m| if m.hardware { format!("{} (하드웨어)", m.video_encoder) } else { m.video_encoder.clone() }).unwrap_or_default()
    }

    pub fn set_video(&self, name: &str, hardware: bool) {
        self.update(|m| {
            m.video_encoder = name.to_string();
            m.hardware = hardware;
        });
    }
}

pub struct Backend {
    events: EventTx,
    cap: mpsc::Sender<capture::CapCmd>,
    input: mpsc::Sender<input::InputCmd>,
    audio: mpsc::Sender<audio::AudioCmd>,
    ui: ui::UiHandle,
    threads: Vec<std::thread::JoinHandle<()>>,
    /// run 모드: SAS·다운로드 폴더도 여기서 처리
    in_process: bool,
}

/// 프로세스를 Per-Monitor-V2 DPI 인식으로 (물리 픽셀 좌표). 창을 만들기 전에 불러야 한다.
pub fn set_dpi_awareness() {
    use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

impl Backend {
    pub fn start(events: EventTx, in_process: bool) -> Backend {
        let shared = Arc::new(Shared::default());
        let (ctx, crx) = mpsc::channel();
        let (itx, irx) = mpsc::channel();
        let ui = ui::spawn(events.clone());
        let media = MediaState::new(events.clone());
        let t1 = capture::spawn(events.clone(), shared.clone(), crx, media.clone());
        let t2 = input::spawn(shared, irx, events.clone());
        let (atx, arx) = audio::channel();
        let t3 = audio::spawn(events.clone(), media, arx);
        Backend { events, cap: ctx, input: itx, audio: atx, ui, threads: vec![t1, t2, t3], in_process }
    }

    pub fn handle(&self, cmd: DesktopCommand) {
        use capture::CapCmd;
        #[allow(unreachable_patterns)]
        match cmd {
            DesktopCommand::StartStream => self.cap(CapCmd::StartStream),
            DesktopCommand::StopStream => self.cap(CapCmd::StopStream),
            DesktopCommand::KeyFrame => self.cap(CapCmd::KeyFrame),
            DesktopCommand::SetDisplay { id } => self.cap(CapCmd::SetDisplay(id)),
            DesktopCommand::SetEncoding(p) => self.cap(CapCmd::SetEncoding(p)),
            DesktopCommand::Screenshot { req, display, scale, format, quality } => {
                self.cap(CapCmd::Screenshot { req, display, scale, format, quality })
            }
            DesktopCommand::Input { display, event } => {
                if matches!(event, InputEvent::Sas) && !self.in_process {
                    tracing::debug!("SAS 는 서비스가 처리");
                    return;
                }
                let _ = self.input.send(input::InputCmd::Event { display, event });
            }
            DesktopCommand::SetClipboard { text } => self.ui.send(ui::UiCmd::SetClipboard(text)),
            DesktopCommand::GetClipboard { req } => self.ui.send(ui::UiCmd::GetClipboard(req)),
            DesktopCommand::Banner { sessions } => self.ui.send(ui::UiCmd::Banner(sessions)),
            DesktopCommand::GetDownloadDir { req } => {
                let path = if self.in_process {
                    crate::win::session::known_downloads(None)
                } else {
                    Some(crate::win::session::console_download_dir())
                };
                let _ = self.events.send(DesktopEvent::DownloadDir { req, path });
            }
            DesktopCommand::Chat { msg } => self.ui.send(ui::UiCmd::Chat(msg)),
            DesktopCommand::SetClipboardImage { png } => self.ui.send(ui::UiCmd::SetClipboardImage(png)),
            DesktopCommand::Action { req, action: RemoteAction::BlockInput { on } } => {
                let _ = self.input.send(input::InputCmd::Block { req, on });
            }
            // 아래는 서비스가 처리한다. run 모드(현재 사용자 한 프로세스)에서만 여기서.
            DesktopCommand::GetUserDirs { req } => {
                let dirs = if self.in_process {
                    crate::win::session::user_dirs_for(None, std::env::var("USERNAME").unwrap_or_default())
                } else {
                    crate::win::session::console_user_dirs()
                };
                let _ = self.events.send(DesktopEvent::UserDirs { req, dirs });
            }
            DesktopCommand::Trash { req, paths } => {
                let ev = self.events.clone();
                let in_process = self.in_process;
                std::thread::spawn(move || {
                    let error = if in_process {
                        crate::win::user_ops::trash_paths(&paths).err().map(|e| e.message().to_string())
                    } else {
                        Some("휴지통은 서비스가 처리합니다".to_string())
                    };
                    let _ = ev.send(DesktopEvent::TrashDone { req, error });
                });
            }
            DesktopCommand::Action { req, action } => {
                let result = match action {
                    RemoteAction::LockScreen if self.in_process => crate::win::user_ops::lock_workstation().map(|()| "화면을 잠갔습니다".to_string()),
                    RemoteAction::RestartAgent if self.in_process => Err("디버그 run 모드에서는 다시 시작할 수 없습니다".into()),
                    _ => Err("이 동작은 서비스가 처리합니다".into()),
                };
                let _ = self.events.send(DesktopEvent::ActionResult { req, result });
            }
            DesktopCommand::SetAudio { on } => {
                let _ = self.audio.send(audio::AudioCmd::On(on));
            }
            DesktopCommand::Shutdown => {}
            _ => tracing::debug!("모르는 명령 무시"),
        }
    }

    fn cap(&self, c: capture::CapCmd) {
        let _ = self.cap.send(c);
    }

    /// 배너 숨기고 모든 스레드 정리 (눌린 키 떼기 포함)
    pub fn stop(mut self) {
        self.ui.send(ui::UiCmd::Banner(Vec::new()));
        let _ = self.input.send(input::InputCmd::Quit);
        let _ = self.cap.send(capture::CapCmd::Quit);
        let _ = self.audio.send(audio::AudioCmd::Quit);
        self.ui.send(ui::UiCmd::Quit);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

// ---------------- 헬퍼 프로세스 (파이프) ----------------

/// `taildesk-agent helper --pipe <이름>`: 서비스 파이프에 붙어 명령을 받고 이벤트를 보낸다.
/// 파이프가 끊기면 정리하고 끝난다.
pub fn helper_main(pipe: &str) -> anyhow::Result<()> {
    use taildesk_proto::ipc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::windows::named_pipe::ClientOptions;

    set_dpi_awareness();
    // 비정상 종료 때 사용자 화면에 오류 대화상자를 띄우지 않음
    unsafe {
        use windows::Win32::System::Diagnostics::Debug::{SetErrorMode, SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SEM_NOOPENFILEERRORBOX};
        SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX);
    }
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let session = crate::win::util::current_session_id();
    tracing::info!("헬퍼 시작: pid {} 세션 {} 파이프 {pipe}", std::process::id(), session);
    let res: anyhow::Result<()> = rt.block_on(async {
        let path = format!(r"\\.\pipe\{pipe}");
        let started = std::time::Instant::now();
        let client = loop {
            match ClientOptions::new().open(&path) {
                Ok(c) => break c,
                Err(e) if e.raw_os_error() == Some(231) && started.elapsed().as_secs() < 10 => {
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
                Err(e) => anyhow::bail!("파이프 연결 실패: {e}"),
            }
        };
        let (mut rd, mut wr) = tokio::io::split(client);
        let hello = ipc::HelperHello { session_id: session, pid: std::process::id(), version: env!("CARGO_PKG_VERSION").into() };
        wr.write_all(&ipc::encode(&hello)?).await?;
        wr.flush().await?;

        let (ev_tx, mut ev_rx) = tokio::sync::mpsc::unbounded_channel::<DesktopEvent>();
        crate::win::logging::set_forward(Some(ev_tx.clone()));
        let writer = tokio::spawn(async move {
            while let Some(ev) = ev_rx.recv().await {
                let buf = match ipc::encode(&ev) {
                    Ok(b) => b,
                    Err(e) => {
                        eprintln!("encode: {e}");
                        continue;
                    }
                };
                if wr.write_all(&buf).await.is_err() {
                    break;
                }
            }
        });
        let backend = Backend::start(ev_tx.clone(), false);
        let reason = loop {
            let mut p = [0u8; 4];
            if let Err(e) = rd.read_exact(&mut p).await {
                break format!("파이프 끊김: {e}");
            }
            let n = match ipc::frame_len(p) {
                Ok(n) => n,
                Err(e) => break format!("잘못된 프레임: {e}"),
            };
            let mut body = vec![0u8; n];
            if let Err(e) = rd.read_exact(&mut body).await {
                break format!("파이프 끊김: {e}");
            }
            match ipc::decode::<taildesk_proto::DesktopCommand>(&body) {
                Ok(taildesk_proto::DesktopCommand::Shutdown) => break "서비스가 종료 요청".into(),
                Ok(cmd) => backend.handle(cmd),
                Err(e) => tracing::warn!("명령 해석 실패(무시): {e}"),
            }
        };
        tracing::info!("헬퍼 종료: {reason}");
        crate::win::logging::set_forward(None);
        backend.stop();
        drop(ev_tx);
        writer.abort();
        Ok(())
    });
    if let Err(e) = &res {
        tracing::error!("헬퍼 오류: {e}");
    }
    res
}
