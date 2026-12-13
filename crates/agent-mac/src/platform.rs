//! 맥 데스크톱 플랫폼: DesktopCommand 를 받아 캡처·입력·클립보드·배너로 나눠 보내고,
//! 화면 구성·잠금 상태·권한을 감시해서 DesktopEvent 로 알린다.

use std::sync::atomic::Ordering;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use objc2::rc::autoreleasepool;
use objc2::runtime::AnyObject;
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::CGSessionCopyCurrentDictionary;
use objc2_foundation::{NSDictionary, NSNumber, NSString};
use taildesk_proto::{DesktopCommand, DesktopEvent, InputEvent, RemoteAction};

use crate::capture::{self, CapMsg, SharedStats};
use crate::clipboard::{self, ClipMsg};
use crate::sckaudio::{self, AudMsg};
use crate::shared::Shared;

pub struct Platform {
    pub shared: Arc<Shared>,
    cap: Sender<CapMsg>,
    input: Sender<(u32, InputEvent)>,
    clip: Sender<ClipMsg>,
    /// (media) 시스템 소리
    audio: Sender<AudMsg>,
}

impl Platform {
    /// 스레드들을 띄운다. 이벤트는 `evt` 로 나간다.
    pub fn start(evt: tokio::sync::mpsc::UnboundedSender<DesktopEvent>) -> Arc<Self> {
        let shared = Arc::new(Shared::new(evt));
        shared.locked.store(screen_locked(), Ordering::Relaxed);
        let stats: SharedStats = Arc::new(Mutex::new(Default::default()));
        let cap = capture::spawn(shared.clone(), stats.clone());
        let input = spawn_input(shared.clone());
        let clip = clipboard::spawn(shared.clone());
        crate::cursor::spawn(shared.clone());
        spawn_monitor(shared.clone(), cap.clone());
        init_media(&shared);
        let audio = sckaudio::spawn(shared.clone());
        Arc::new(Self { shared, cap, input, clip, audio })
    }

    /// 코어가 (새로) 붙었을 때: Ready + 화면 목록 + 상태
    pub fn announce(&self) {
        self.shared.send(DesktopEvent::Ready);
        self.shared.send_displays();
        self.shared.publish_state(true);
        self.shared.send_media();
    }

    /// 송출·배너·눌린 입력을 모두 정리 (코어 재시작·종료 때)
    pub fn reset(&self) {
        let _ = self.cap.send(CapMsg::Stop);
        let _ = self.audio.send(AudMsg::Set(false));
        let _ = self.input.send((0, InputEvent::ReleaseAll));
        crate::banner::update(Vec::new(), self.shared.evt.clone(), || {});
    }

    pub fn handle(&self, cmd: DesktopCommand) {
        match cmd {
            DesktopCommand::StartStream => {
                let _ = self.cap.send(CapMsg::Start);
            }
            DesktopCommand::StopStream => {
                let _ = self.cap.send(CapMsg::Stop);
            }
            DesktopCommand::KeyFrame => {
                let _ = self.cap.send(CapMsg::KeyFrame);
            }
            DesktopCommand::SetDisplay { id } => {
                let _ = self.cap.send(CapMsg::SetDisplay(id));
            }
            DesktopCommand::SetEncoding(p) => {
                let _ = self.cap.send(CapMsg::SetEncoding(p));
            }
            DesktopCommand::Input { display, event } => {
                let _ = self.input.send((display, event));
            }
            DesktopCommand::Screenshot { req, display, scale, format, quality } => {
                capture::screenshot_async(self.shared.clone(), req, display, scale, format, quality);
            }
            DesktopCommand::SetClipboard { text } => {
                let _ = self.clip.send(ClipMsg::Set(text));
            }
            DesktopCommand::GetClipboard { req } => {
                let _ = self.clip.send(ClipMsg::Get(req));
            }
            DesktopCommand::Banner { sessions } => {
                let cap = self.cap.clone();
                crate::banner::update(sessions, self.shared.evt.clone(), move || {
                    // 배너 창이 새로 생겼으니 캡처 필터(우리 앱 제외)를 다시 적용
                    let _ = cap.send(CapMsg::RefreshFilter);
                });
            }
            DesktopCommand::GetDownloadDir { req } => {
                self.shared.send(DesktopEvent::DownloadDir { req, path: download_dir() });
            }
            DesktopCommand::Shutdown => {
                self.reset();
            }
            DesktopCommand::SetAudio { on } => {
                let _ = self.audio.send(AudMsg::Set(on));
            }
            DesktopCommand::GetUserDirs { req } => {
                self.shared.send(DesktopEvent::UserDirs { req, dirs: Some(crate::features::user_dirs()) });
            }
            DesktopCommand::Trash { req, paths } => {
                // 많으면 오래 걸릴 수 있어 따로
                let shared = self.shared.clone();
                std::thread::spawn(move || {
                    let error = autoreleasepool(|_| crate::features::trash(&paths));
                    shared.send(DesktopEvent::TrashDone { req, error });
                });
            }
            DesktopCommand::Chat { msg } => {
                tracing::info!("채팅 [{}] {} 글자 → 배너", msg.from, msg.text.chars().count());
                crate::banner::chat(msg);
            }
            DesktopCommand::Action { req, action } => {
                tracing::info!("원격 동작: {action:?}");
                let result = match action {
                    RemoteAction::LockScreen => crate::features::lock_screen(),
                    RemoteAction::BlockInput { on } => crate::features::block_input(on),
                    RemoteAction::RestartAgent => crate::features::restart_agent(),
                };
                self.shared.send(DesktopEvent::ActionResult { req, result });
            }
            DesktopCommand::SetClipboardImage { png } => {
                let _ = self.clip.send(ClipMsg::SetImage(png));
            }
            #[allow(unreachable_patterns)]
            other => tracing::debug!("처리하지 않는 명령: {other:?}"),
        }
    }
}

/// (media) 처음 알릴 인코더·소리 정보. 하드웨어 인코더는 작은 세션을 만들어 보고 정한다
/// (실제 송출 때 다시 확인해 바뀌면 다시 알림).
fn init_media(shared: &Shared) {
    let (name, hw) = if capture::software_forced() {
        ("openh264".to_string(), false)
    } else {
        match crate::vtenc::probe() {
            Ok(n) => (n, true),
            Err(e) => {
                tracing::info!("하드웨어 H.264 를 쓸 수 없음 → openh264: {e}");
                ("openh264".to_string(), false)
            }
        }
    };
    tracing::info!("인코더: {name}{}", if hw { " (하드웨어)" } else { "" });
    shared.set_media(|m| {
        m.video_encoder = name;
        m.hardware = hw;
        m.audio = true;
        m.audio_source = sckaudio::SOURCE.into();
    });
}

/// ~/Downloads (없으면 만든다)
pub fn download_dir() -> Option<String> {
    let home = std::env::var("HOME").ok().filter(|h| !h.is_empty()).unwrap_or_else(|| objc2_foundation::NSHomeDirectory().to_string());
    let p = std::path::Path::new(&home).join("Downloads");
    if !p.exists() {
        std::fs::create_dir_all(&p).ok()?;
    }
    Some(p.to_string_lossy().into_owned())
}

fn spawn_input(shared: Arc<Shared>) -> Sender<(u32, InputEvent)> {
    let (tx, rx) = std::sync::mpsc::channel::<(u32, InputEvent)>();
    std::thread::Builder::new()
        .name("td-input".into())
        .spawn(move || {
            crate::shared::set_thread_qos(true);
            let mut inj = crate::input::Injector::new(shared);
            while let Ok((d, e)) = rx.recv() {
                inj.handle(d, e);
            }
            inj.release_all();
        })
        .expect("입력 스레드");
    tx
}

/// 화면 잠김(또는 사용자 전환으로 콘솔에 없음) 여부
pub fn screen_locked() -> bool {
    autoreleasepool(|_| {
        let Some(d) = CGSessionCopyCurrentDictionary() else { return false };
        let d: &NSDictionary<NSString, AnyObject> = unsafe { &*(CFRetained::as_ptr(&d).as_ptr() as *const NSDictionary<NSString, AnyObject>) };
        let get = |k: &str| d.objectForKey(&NSString::from_str(k)).and_then(|v| v.downcast_ref::<NSNumber>().map(|n| n.boolValue()));
        get("CGSSessionScreenIsLocked").unwrap_or(false) || get("kCGSSessionOnConsoleKey") == Some(false)
    })
}

/// 화면 구성(2초), 잠금(1초), 권한(10초) 감시
fn spawn_monitor(shared: Arc<Shared>, cap: Sender<CapMsg>) {
    std::thread::Builder::new()
        .name("td-monitor".into())
        .spawn(move || {
            let mut perms = crate::perms::status();
            shared.perm_screen.store(perms.screen, Ordering::Relaxed);
            shared.perm_ax.store(perms.accessibility, Ordering::Relaxed);
            let mut last_perm_check = Instant::now();
            let mut tick: u64 = 0;
            loop {
                std::thread::sleep(Duration::from_secs(1));
                tick += 1;
                autoreleasepool(|_| {
                    let locked = screen_locked();
                    if shared.locked.swap(locked, Ordering::Relaxed) != locked {
                        tracing::info!("화면 {}", if locked { "잠김" } else { "잠금 해제" });
                        shared.publish_state(false);
                    }
                    if tick % 2 == 0 {
                        let list = crate::displays::enumerate();
                        if !list.is_empty() && *shared.displays.read().unwrap() != list {
                            tracing::info!("화면 구성 바뀜: {}개", list.len());
                            *shared.displays.write().unwrap() = list;
                            let _ = cap.send(CapMsg::DisplaysChanged);
                            shared.send_displays();
                        }
                    }
                    if last_perm_check.elapsed() >= Duration::from_secs(10) {
                        last_perm_check = Instant::now();
                        let now = crate::perms::status();
                        if now != perms {
                            shared.log("info", format!("권한 바뀜: 화면 기록 {} / 손쉬운 사용 {}", now.screen, now.accessibility));
                            // 화면 기록은 허용 후 프로세스를 다시 띄워야 확실히 적용된다 → LaunchAgent(KeepAlive)로 실행 중이면 한 번 재시작
                            if !perms.screen && now.screen && std::env::var_os("XPC_SERVICE_NAME").is_some_and(|v| v.to_string_lossy().contains("taildesk")) {
                                tracing::warn!("화면 기록 권한이 새로 허용됨 → 적용을 위해 에이전트를 다시 시작합니다");
                                std::thread::sleep(Duration::from_millis(500));
                                std::process::exit(0);
                            }
                            perms = now;
                            shared.perm_screen.store(now.screen, Ordering::Relaxed);
                            shared.perm_ax.store(now.accessibility, Ordering::Relaxed);
                            shared.publish_state(false);
                        }
                    }
                });
            }
        })
        .expect("감시 스레드");
}
