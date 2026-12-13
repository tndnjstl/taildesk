//! 개발·시험용 가짜 데스크톱.
//!
//! - 화면 2개: 0번 1280x720(주 화면), 1번 1024x768 — 그라데이션·격자 배경 위에 움직이는 막대,
//!   UTC 시계, 프레임 번호, 마지막 입력, 마우스 위치 표시
//! - `taildesk-media::H264Encoder` 로 인코딩 (송출 중일 때만 → 시청자 0명이면 CPU 거의 0)
//! - 커서 모양 2개(화살표·십자)를 3초마다 바꾸고, 위치는 입력을 따라가거나 원을 그린다
//! - 입력은 tracing 로그 + 그림에 반영, 클립보드는 메모리, 스크린샷 PNG/JPEG,
//!   배너는 로그, 다운로드 폴더는 `임시폴더/taildesk-test-downloads`
//! - (media) 소리: `SetAudio{on:true}` 동안 440Hz 사인파(-10 dBFS)를 Opus 로 20ms 마다 보낸다
//! - 파일 관리자용 '콘솔 사용자 홈' = `임시폴더/taildesk-testdesk-home` (바탕 화면·문서·다운로드 + 예제 파일,
//!   `TAILDESK_TESTDESK_HOME` 으로 바꿀 수 있음), 휴지통 = 그 안의 `.Trash`
//! - 채팅은 기록만 (글이 "echo " 로 시작하면 "에코: …" 로 답장), 원격 동작은 흉내만, 클립보드 이미지는 메모리
//!
//! 시험 코드는 [`spawn_with_probe`] 의 [`Probe`] 로 받은 입력·명령을 확인할 수 있다.

mod canvas;

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use taildesk_media::audio::{sine, AudioPacer, DEFAULT_BITRATE, FRAME, FRAME_SAMPLES};
use taildesk_media::{cursor_png, encode_image, EncoderSettings, H264Encoder, ImageKind};
use taildesk_proto::{
    ChatMessage, CursorShape, DesktopCommand, DesktopEvent, DesktopState, DisplayInfo, EncodingParams, ImageFormat, InputEvent, MediaInfo, RemoteAction,
    Screenshot, SessionInfo, UserDirs,
};
use tokio::sync::mpsc;

use self::canvas::{arrow_cursor, background, cross_cursor, Canvas};
use super::DesktopLink;

/// 시험에서 볼 수 있는 가짜 데스크톱 기록
#[derive(Debug, Clone, Default)]
pub struct Stats {
    /// 받은 입력 (화면 번호, 이벤트) — 최근 2000개
    pub inputs: Vec<(u32, InputEvent)>,
    pub input_count: u64,
    pub start_stream: u64,
    pub stop_stream: u64,
    pub keyframe_requests: u64,
    pub frames_sent: u64,
    pub keyframes_sent: u64,
    pub streaming: bool,
    pub display: u32,
    pub encoding: Option<EncodingParams>,
    pub banner: Vec<SessionInfo>,
    pub banner_updates: u64,
    pub clipboard: String,
    pub screenshots: u64,
    pub shutdown: bool,
    /// (media) 소리 송출 중
    pub audio_on: bool,
    pub audio_packets: u64,
    /// (media) 받은 SetEncoding 횟수 (자동 화질 확인용)
    pub encoding_updates: u64,
    /// 받은 채팅 (원격 PC 배너에 보일 것)
    pub chats: Vec<ChatMessage>,
    /// 받은 원격 동작
    pub actions: Vec<RemoteAction>,
    pub input_blocked: bool,
    /// 원격 클립보드 이미지 (PNG)
    pub clip_image: Vec<u8>,
    /// 휴지통으로 옮긴 경로
    pub trashed: Vec<String>,
}

/// 가짜 데스크톱의 '콘솔 사용자 홈' (처음 한 번 예제 파일과 함께 만든다. 지운 예제는 되살리지 않음)
pub fn test_home() -> std::path::PathBuf {
    let home = std::env::var_os("TAILDESK_TESTDESK_HOME").map(std::path::PathBuf::from).unwrap_or_else(|| std::env::temp_dir().join("taildesk-testdesk-home"));
    if home.join("Documents").is_dir() {
        return home;
    }
    for d in ["Desktop", "Documents", "Downloads", "Documents/사진", "Documents/빈 폴더"] {
        let _ = std::fs::create_dir_all(home.join(d));
    }
    let samples: [(&str, &[u8]); 4] = [
        ("Desktop/안녕하세요.txt", "TailDesk 가짜 데스크톱의 예제 파일입니다.\n".as_bytes()),
        ("Documents/메모.md", b"# memo\n\n- one\n- two\n"),
        ("Documents/data.bin", &[7u8; 300_000]),
        ("Documents/\u{c0ac}\u{c9c4}/README.txt", b"photos go here\n"),
    ];
    for (n, b) in samples {
        let p = home.join(n);
        if !p.exists() {
            let _ = std::fs::write(p, b);
        }
    }
    home
}

/// PNG 머리(IHDR)에서 크기
fn png_size(png: &[u8]) -> (u32, u32) {
    if png.len() >= 24 && png.starts_with(b"\x89PNG") {
        (u32::from_be_bytes([png[16], png[17], png[18], png[19]]), u32::from_be_bytes([png[20], png[21], png[22], png[23]]))
    } else {
        (0, 0)
    }
}

/// 가짜 데스크톱 상태 엿보기
#[derive(Clone, Default)]
pub struct Probe(Arc<Mutex<Stats>>);

impl Probe {
    pub fn stats(&self) -> Stats {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    fn with(&self, f: impl FnOnce(&mut Stats)) {
        f(&mut self.0.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

/// 가짜 데스크톱을 띄우고 코어에 줄 링크를 돌려준다.
pub fn spawn() -> DesktopLink {
    spawn_with_probe().0
}

/// [`spawn`] + 시험용 [`Probe`].
pub fn spawn_with_probe() -> (DesktopLink, Probe) {
    let (link, cmd_rx, ev_tx) = DesktopLink::pair();
    let probe = Probe::default();
    let p2 = probe.clone();
    std::thread::Builder::new()
        .name("testdesk".into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread().enable_time().build() {
                Ok(r) => r,
                Err(e) => {
                    tracing::error!("testdesk 런타임 실패: {e}");
                    return;
                }
            };
            rt.block_on(TestDesk::new(cmd_rx, ev_tx, p2).run());
        })
        .expect("testdesk 스레드");
    (link, probe)
}

struct Screen {
    info: DisplayInfo,
    bg: Vec<u8>,
}

struct TestDesk {
    rx: mpsc::UnboundedReceiver<DesktopCommand>,
    tx: mpsc::UnboundedSender<DesktopEvent>,
    probe: Probe,
    screens: Vec<Screen>,
    current: usize,
    enc: H264Encoder,
    params: EncodingParams,
    streaming: bool,
    started: Instant,
    frame_no: u64,
    clipboard: String,
    last_input: String,
    typed: String,
    /// 마지막 마우스 위치 (가상 데스크톱 픽셀 좌표 — 화면을 바꿔도 같은 점을 가리킨다)
    mouse: Option<(f64, f64, Instant)>,
    buttons: BTreeSet<u8>,
    keys: BTreeSet<String>,
    banner: String,
    cursors: Vec<CursorShape>,
    cursor_idx: usize,
    cursor_switched: Instant,
    /// (media) 소리
    audio: Option<AudioPacer>,
    audio_on: bool,
    audio_phase: u64,
}

fn shape(c: (Vec<u8>, usize, usize, u32, u32)) -> CursorShape {
    let (px, w, h, hx, hy) = c;
    let (png, id) = cursor_png(&px, w, h, w * 4, hx, hy).expect("cursor png");
    CursorShape { id, png, hx, hy, w: w as u32, h: h as u32 }
}

fn describe(ev: &InputEvent) -> String {
    match ev {
        InputEvent::MouseMove { x, y } => format!("MM {x:.3} {y:.3}"),
        InputEvent::MouseDown { b } => format!("MD {b}"),
        InputEvent::MouseUp { b } => format!("MU {b}"),
        InputEvent::Wheel { dx, dy } => format!("WH {dx} {dy}"),
        InputEvent::KeyDown { c } => format!("KD {c}"),
        InputEvent::KeyUp { c } => format!("KU {c}"),
        InputEvent::Text { s } => format!("TXT {s}"),
        InputEvent::Sas => "SAS (CTRL+ALT+DEL)".into(),
        InputEvent::ReleaseAll => "REL".into(),
    }
}

/// 비ASCII 는 ? 로 (그림 글꼴이 영문뿐)
fn ascii(s: &str, max: usize) -> String {
    let v: String = s.chars().map(|c| if c.is_ascii() && !c.is_ascii_control() { c } else { '?' }).collect();
    let n = v.chars().count();
    if n > max {
        v.chars().skip(n - max).collect()
    } else {
        v
    }
}

fn utc_clock() -> String {
    let ms = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let s = ms / 1000;
    format!("UTC {:02}:{:02}:{:02}.{:03}", (s / 3600) % 24, (s / 60) % 60, s % 60, ms % 1000)
}

impl TestDesk {
    fn new(rx: mpsc::UnboundedReceiver<DesktopCommand>, tx: mpsc::UnboundedSender<DesktopEvent>, probe: Probe) -> Self {
        let mk = |id: u32, name: &str, x: i32, w: u32, h: u32, primary: bool, hue: u8| Screen {
            info: DisplayInfo { id, name: name.into(), x, y: 0, width: w, height: h, scale: 1.0, primary },
            bg: background(w as usize, h as usize, hue),
        };
        let screens = vec![mk(0, "TEST-1", 0, 1280, 720, true, 70), mk(1, "TEST-2", 1280, 1024, 768, false, 170)];
        let params = EncodingParams::default();
        Self {
            rx,
            tx,
            probe,
            screens,
            current: 0,
            enc: H264Encoder::new(EncoderSettings { bitrate: params.bitrate, fps: params.fps }),
            params,
            streaming: false,
            started: Instant::now(),
            frame_no: 0,
            clipboard: String::new(),
            last_input: "-".into(),
            typed: String::new(),
            mouse: None,
            buttons: BTreeSet::new(),
            keys: BTreeSet::new(),
            banner: String::new(),
            cursors: vec![shape(arrow_cursor()), shape(cross_cursor())],
            cursor_idx: 0,
            cursor_switched: Instant::now(),
            audio: None,
            audio_on: false,
            audio_phase: 0,
        }
    }

    /// 코어로 이벤트 보내기. 코어가 이미 끝났어도 명령(특히 Shutdown)은 계속 처리하므로 실패는 무시.
    fn emit(&self, ev: DesktopEvent) -> bool {
        let _ = self.tx.send(ev);
        true
    }

    fn displays_event(&self) -> DesktopEvent {
        DesktopEvent::Displays { list: self.screens.iter().map(|s| s.info.clone()).collect(), current: self.screens[self.current].info.id }
    }

    fn state_event(&self) -> DesktopEvent {
        DesktopEvent::State(DesktopState { desktop: "default".into(), session_id: 0, user: "testdesk".into(), locked: false, capturing: self.streaming, problems: Vec::new() })
    }

    async fn run(mut self) {
        tracing::info!(target: "testdesk", "가짜 데스크톱 시작 (화면 2개, H.264)");
        self.emit(DesktopEvent::Ready);
        self.emit(self.displays_event());
        self.emit(self.state_event());
        self.emit(DesktopEvent::Cursor(self.cursors[0].clone()));
        self.emit(DesktopEvent::MediaInfo(MediaInfo { video_encoder: "openh264".into(), hardware: false, audio: true, audio_source: "testdesk 사인파 440Hz".into() }));
        let mut next_frame = Instant::now();
        let mut next_cursor = Instant::now();
        let mut next_audio = Instant::now();
        loop {
            // 송출 중이 아니면 명령이 올 때까지 잠만 잔다 (유휴 CPU ≈ 0)
            let mut wake = if self.streaming { next_frame.min(next_cursor) } else { Instant::now() + Duration::from_secs(3600) };
            if self.audio_on {
                wake = wake.min(next_audio);
            }
            tokio::select! {
                c = self.rx.recv() => {
                    let Some(c) = c else { break };
                    let was = self.streaming;
                    if !self.handle(c) {
                        break;
                    }
                    if self.streaming && !was {
                        next_frame = Instant::now();
                        next_cursor = Instant::now();
                    }
                    next_audio = next_audio.max(Instant::now() - FRAME);
                }
                _ = tokio::time::sleep_until(wake.into()) => {
                    let now = Instant::now();
                    if self.audio_on && now >= next_audio {
                        // 루프가 늦어도(디버그 빌드의 느린 인코딩 등) 진짜 장치처럼 밀린 분량을 한꺼번에 낸다 (최대 1초)
                        let mut frames = 0;
                        while next_audio <= now && frames < 50 {
                            frames += 1;
                            next_audio += FRAME;
                        }
                        self.audio_tick(now, frames);
                        if next_audio < now {
                            next_audio = now + FRAME;
                        }
                    }
                    if now >= next_cursor {
                        if !self.cursor_tick() {
                            break;
                        }
                        next_cursor = now + Duration::from_millis(33);
                    }
                    if now >= next_frame {
                        if !self.frame_tick() {
                            break;
                        }
                        let interval = Duration::from_secs_f64(1.0 / self.params.fps.clamp(1, 120) as f64);
                        next_frame += interval;
                        if next_frame < Instant::now() {
                            next_frame = Instant::now() + interval / 2;
                        }
                    }
                }
            }
        }
        tracing::info!(target: "testdesk", "가짜 데스크톱 종료");
    }

    /// false = 종료
    fn handle(&mut self, c: DesktopCommand) -> bool {
        match c {
            DesktopCommand::StartStream => {
                tracing::info!(target: "testdesk", "송출 시작");
                self.streaming = true;
                self.enc.request_keyframe();
                self.probe.with(|s| {
                    s.start_stream += 1;
                    s.streaming = true;
                });
                return self.emit(self.state_event());
            }
            DesktopCommand::StopStream => {
                tracing::info!(target: "testdesk", "송출 중지");
                self.streaming = false;
                self.probe.with(|s| {
                    s.stop_stream += 1;
                    s.streaming = false;
                });
                return self.emit(self.state_event());
            }
            DesktopCommand::KeyFrame => {
                self.enc.request_keyframe();
                self.probe.with(|s| s.keyframe_requests += 1);
            }
            DesktopCommand::SetDisplay { id } => {
                if let Some(i) = self.screens.iter().position(|s| s.info.id == id) {
                    if i != self.current {
                        tracing::info!(target: "testdesk", "화면 {id} 선택");
                    }
                    self.current = i;
                    self.enc.request_keyframe();
                    self.probe.with(|s| s.display = id);
                    // 화면이 바뀌면 커서 위치도 새 화면 기준으로 바로 알린다
                    return self.emit(self.displays_event()) && self.emit(self.cursor_pos_event());
                }
            }
            DesktopCommand::SetEncoding(p) => {
                tracing::info!(target: "testdesk", "인코딩 {} bps, {} fps, 배율 {}", p.bitrate, p.fps, p.scale);
                self.params = p;
                self.enc.set_settings(EncoderSettings { bitrate: p.bitrate, fps: p.fps });
                self.probe.with(|s| {
                    s.encoding = Some(p);
                    s.encoding_updates += 1;
                });
            }
            DesktopCommand::Input { display, event } => self.input(display, event),
            DesktopCommand::Screenshot { req, display, scale, format, quality } => {
                let r = self.screenshot(display, scale, format, quality);
                self.probe.with(|s| s.screenshots += 1);
                return self.emit(DesktopEvent::Screenshot { req, result: r });
            }
            DesktopCommand::SetClipboard { text } => {
                tracing::info!(target: "testdesk", "클립보드 ← {:?}", ascii(&text, 60));
                self.clipboard = text.clone();
                self.probe.with(|s| s.clipboard = text.clone());
                // 실제 플랫폼처럼 클립보드 변화 이벤트도 낸다
                return self.emit(DesktopEvent::Clipboard { text });
            }
            DesktopCommand::GetClipboard { req } => return self.emit(DesktopEvent::ClipboardReply { req, text: Some(self.clipboard.clone()) }),
            DesktopCommand::Banner { sessions } => {
                let names: Vec<String> = sessions.iter().map(|s| format!("{}({})", s.device, s.user)).collect();
                tracing::info!(target: "testdesk", "배너: 세션 {}개 {:?}", sessions.len(), names);
                self.banner = format!("{}: {}", sessions.len(), names.join(" "));
                self.probe.with(|s| {
                    s.banner = sessions;
                    s.banner_updates += 1;
                });
            }
            DesktopCommand::GetDownloadDir { req } => {
                let dir = std::env::temp_dir().join("taildesk-test-downloads");
                let path = std::fs::create_dir_all(&dir).ok().map(|_| dir.display().to_string());
                return self.emit(DesktopEvent::DownloadDir { req, path });
            }
            DesktopCommand::Shutdown => {
                self.probe.with(|s| s.shutdown = true);
                return false;
            }
            DesktopCommand::SetAudio { on } => {
                tracing::info!(target: "testdesk", "소리 {}", if on { "켬" } else { "끔" });
                self.audio_on = on;
                if on {
                    if self.audio.is_none() {
                        self.audio = AudioPacer::new(DEFAULT_BITRATE).map_err(|e| tracing::warn!(target: "testdesk", "Opus 인코더 실패: {e}")).ok();
                    }
                    if let Some(p) = self.audio.as_mut() {
                        p.reset();
                    }
                } else {
                    self.audio = None;
                }
                self.probe.with(|s| s.audio_on = on);
            }
            DesktopCommand::GetUserDirs { req } => {
                let home = test_home();
                let sub = |n: &str| home.join(n).display().to_string();
                let dirs = UserDirs { user: "testdesk".into(), home: home.display().to_string(), desktop: sub("Desktop"), documents: sub("Documents"), downloads: sub("Downloads") };
                return self.emit(DesktopEvent::UserDirs { req, dirs: Some(dirs) });
            }
            DesktopCommand::Trash { req, paths } => {
                tracing::info!(target: "testdesk", "휴지통으로: {paths:?}");
                let r = crate::fsmgr::move_to_dir(&paths, &test_home().join(".Trash"));
                if r.is_ok() {
                    self.probe.with(|s| s.trashed.extend(paths.iter().cloned()));
                }
                return self.emit(DesktopEvent::TrashDone { req, error: r.err() });
            }
            DesktopCommand::Chat { msg } => {
                tracing::info!(target: "testdesk", "채팅 [{}] {:?}", msg.from, ascii(&msg.text, 60));
                let echo = msg.text.strip_prefix("echo ").map(|t| format!("에코: {t}"));
                self.banner = format!("CHAT {}", ascii(&msg.text, 40));
                self.probe.with(|s| s.chats.push(msg));
                if let Some(text) = echo {
                    return self.emit(DesktopEvent::ChatReply { text });
                }
            }
            DesktopCommand::Action { req, action } => {
                tracing::info!(target: "testdesk", "원격 동작: {action:?}");
                let msg = match action {
                    RemoteAction::LockScreen => "가짜 데스크톱: 화면을 잠갔습니다 (흉내)".to_string(),
                    RemoteAction::BlockInput { on } => {
                        self.probe.with(|s| s.input_blocked = on);
                        if on { "가짜 데스크톱: 원격 PC 입력을 막았습니다 (흉내)" } else { "가짜 데스크톱: 입력 차단을 풀었습니다 (흉내)" }.to_string()
                    }
                    RemoteAction::RestartAgent => "가짜 데스크톱: 재시작은 흉내만 냅니다".to_string(),
                };
                self.probe.with(|s| s.actions.push(action));
                return self.emit(DesktopEvent::ActionResult { req, result: Ok(msg) });
            }
            DesktopCommand::SetClipboardImage { png } => {
                let (width, height) = png_size(&png);
                tracing::info!(target: "testdesk", "클립보드 ← 이미지 {width}x{height} ({} 바이트)", png.len());
                self.clipboard = format!("[IMAGE {width}x{height}]");
                self.probe.with(|s| s.clip_image = png.clone());
                // 실제 플랫폼에서 다른 앱이 이미지를 복사한 것처럼 알린다
                return self.emit(DesktopEvent::ClipboardImage { png, width, height });
            }
        }
        true
    }

    /// (media) 20ms × `frames` 분량 사인파 → Opus
    fn audio_tick(&mut self, now: Instant, frames: usize) {
        let Some(p) = self.audio.as_mut() else { return };
        let pcm = sine(440.0, 0.316, FRAME_SAMPLES * frames, &mut self.audio_phase);
        p.push_interleaved(&pcm, 2, now);
        match p.drain(now) {
            Ok(pkts) => {
                let n = pkts.len() as u64;
                for k in pkts {
                    let _ = self.tx.send(DesktopEvent::Audio { data: k.data, ts_us: self.started.elapsed().as_micros() as u64, samples: k.samples });
                }
                self.probe.with(|s| s.audio_packets += n);
            }
            Err(e) => tracing::warn!(target: "testdesk", "Opus 인코딩 실패: {e}"),
        }
    }

    fn input(&mut self, display: u32, ev: InputEvent) {
        let d = describe(&ev);
        let disp = display;
        if matches!(ev, InputEvent::MouseMove { .. }) {
            tracing::debug!(target: "testdesk", "입력 [화면 {disp}] {d}");
        } else {
            tracing::info!(target: "testdesk", "입력 [화면 {disp}] {d}");
        }
        match &ev {
            InputEvent::MouseMove { x, y } => {
                // 좌표는 입력에 붙은 화면 기준 (0~1) → 가상 데스크톱 픽셀로 저장
                if let Some(s) = self.screens.iter().find(|s| s.info.id == display) {
                    let i = &s.info;
                    let vx = i.x as f64 + x.clamp(0.0, 1.0) * i.width as f64;
                    let vy = i.y as f64 + y.clamp(0.0, 1.0) * i.height as f64;
                    self.mouse = Some((vx, vy, Instant::now()));
                }
            }
            InputEvent::MouseDown { b } => {
                self.buttons.insert(*b);
            }
            InputEvent::MouseUp { b } => {
                self.buttons.remove(b);
            }
            InputEvent::KeyDown { c } => {
                if self.keys.len() < 32 {
                    self.keys.insert(c.clone());
                }
            }
            InputEvent::KeyUp { c } => {
                self.keys.remove(c);
            }
            InputEvent::Text { s } => {
                self.typed.push_str(s);
                let n = self.typed.chars().count();
                if n > 64 {
                    self.typed = self.typed.chars().skip(n - 64).collect();
                }
            }
            InputEvent::ReleaseAll => {
                self.buttons.clear();
                self.keys.clear();
            }
            _ => {}
        }
        self.last_input = d;
        self.probe.with(|s| {
            s.input_count += 1;
            if s.inputs.len() >= 2000 {
                s.inputs.drain(..1000);
            }
            s.inputs.push((display, ev));
        });
    }

    /// 가상 데스크톱 픽셀 → 화면 idx 기준 0~1
    fn to_local(&self, idx: usize, vx: f64, vy: f64) -> (f64, f64) {
        let i = &self.screens[idx].info;
        ((vx - i.x as f64) / i.width.max(1) as f64, (vy - i.y as f64) / i.height.max(1) as f64)
    }

    /// 현재 화면 기준 커서 위치. 최근 3초 안에 마우스 입력이 있으면 그 위치
    /// (다른 화면에 있으면 vis=false), 없으면 원을 그리며 움직인다.
    fn cursor_pos(&self) -> (f64, f64, bool) {
        if let Some((vx, vy, t)) = self.mouse {
            if t.elapsed() < Duration::from_secs(3) {
                let (x, y) = self.to_local(self.current, vx, vy);
                let inside = (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y);
                return (x.clamp(0.0, 1.0), y.clamp(0.0, 1.0), inside);
            }
        }
        let t = self.started.elapsed().as_secs_f64();
        (0.5 + 0.3 * (t * 0.8).cos(), 0.5 + 0.3 * (t * 0.8).sin(), true)
    }

    fn cursor_pos_event(&self) -> DesktopEvent {
        let (x, y, visible) = self.cursor_pos();
        DesktopEvent::CursorPos { x, y, visible }
    }

    fn cursor_tick(&mut self) -> bool {
        if self.cursor_switched.elapsed() >= Duration::from_secs(3) {
            self.cursor_switched = Instant::now();
            self.cursor_idx = (self.cursor_idx + 1) % self.cursors.len();
            if !self.emit(DesktopEvent::Cursor(self.cursors[self.cursor_idx].clone())) {
                return false;
            }
        }
        self.emit(self.cursor_pos_event())
    }

    fn render(&self, idx: usize) -> Canvas {
        let s = &self.screens[idx];
        let (w, h) = (s.info.width as usize, s.info.height as usize);
        let mut c = Canvas { w, h, px: s.bg.clone() };
        let (wi, hi) = (w as i64, h as i64);
        let f = self.frame_no as i64;
        // 움직이는 막대와 튀는 상자
        c.fill_rect((f * 8) % wi, 0, 24, hi, [40, 220, 250, 255]);
        let bx = (f * 5) % (2 * (wi - 80)).max(1);
        let bx = if bx > wi - 80 { 2 * (wi - 80) - bx } else { bx };
        let by = (f * 3) % (2 * (hi - 80)).max(1);
        let by = if by > hi - 80 { 2 * (hi - 80) - by } else { by };
        c.fill_rect(bx, by, 80, 80, [250, 120, 40, 255]);
        let white = [255, 255, 255, 255];
        let yellow = [80, 240, 255, 255];
        let lines = [
            format!("TAILDESK TESTDESK  DISPLAY {} ({}X{})", s.info.id, w, h),
            utc_clock(),
            format!("FRAME {:06}  FPS {}  SCALE {:.2}", self.frame_no, self.params.fps, self.params.scale),
            format!("INPUT: {}", ascii(&self.last_input, 40)),
            format!(
                "BUTTONS [{}]  KEYS [{}]",
                self.buttons.iter().map(|b| b.to_string()).collect::<Vec<_>>().join(","),
                ascii(&self.keys.iter().cloned().collect::<Vec<_>>().join(","), 40)
            ),
            format!("TEXT: {}", ascii(&self.typed, 40)),
            format!("CLIP: {}", ascii(&self.clipboard, 40)),
            format!("SESSIONS {}", ascii(&self.banner, 48)),
        ];
        for (i, l) in lines.iter().enumerate() {
            let scale = if i < 3 { 4 } else { 3 };
            let y = 60 + (i as i64) * 44;
            c.label(60, y, l, scale, if i == 1 { yellow } else { white });
        }
        // 마지막 마우스 입력 위치 표시 (좌표 변환 확인용)
        if let Some((vx, vy, _)) = self.mouse {
            let (x, y) = self.to_local(idx, vx, vy);
            if (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y) {
                let (px, py) = ((x * wi as f64) as i64, (y * hi as f64) as i64);
                let red = [40, 40, 255, 255];
                c.fill_rect(px - 15, py - 1, 31, 3, red);
                c.fill_rect(px - 1, py - 15, 3, 31, red);
            }
        }
        c
    }

    fn frame_tick(&mut self) -> bool {
        self.frame_no += 1;
        let c = self.render(self.current);
        match self.enc.encode_bgra(&c.px, c.w, c.h, c.w * 4, self.params.scale) {
            Ok(Some(f)) => {
                let ts_us = self.started.elapsed().as_micros() as u64;
                let kf = f.keyframe;
                self.probe.with(|s| {
                    s.frames_sent += 1;
                    if kf {
                        s.keyframes_sent += 1;
                    }
                });
                self.emit(DesktopEvent::Frame { data: f.data, keyframe: f.keyframe, ts_us, width: f.width, height: f.height })
            }
            Ok(None) => true,
            Err(e) => {
                tracing::warn!(target: "testdesk", "인코딩 실패: {e}");
                true
            }
        }
    }

    fn screenshot(&self, display: Option<u32>, scale: f64, format: ImageFormat, quality: u8) -> Result<Screenshot, String> {
        let idx = match display {
            Some(d) => self.screens.iter().position(|s| s.info.id == d).ok_or_else(|| format!("화면 {d} 없음"))?,
            None => self.current,
        };
        let c = self.render(idx);
        let s = if scale.is_finite() { scale.clamp(0.05, 1.0) } else { 1.0 };
        let ow = ((c.w as f64) * s).round().max(1.0) as usize;
        let oh = ((c.h as f64) * s).round().max(1.0) as usize;
        let kind = match format {
            ImageFormat::Png => ImageKind::Png,
            ImageFormat::Jpeg => ImageKind::Jpeg(quality),
        };
        let (data, iw, ih) = encode_image(&c.px, c.w, c.h, c.w * 4, ow, oh, kind).map_err(|e| e.to_string())?;
        Ok(Screenshot { data, format, display: self.screens[idx].info.id, width: iw, height: ih, native_width: c.w as u32, native_height: c.h as u32 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn next_cpos_after_switch(link: &mut DesktopLink, to: u32) -> (f64, f64, bool) {
        link.commands.send(DesktopCommand::SetDisplay { id: to }).unwrap();
        let mut switched = false;
        loop {
            let ev = tokio::time::timeout(Duration::from_secs(5), link.events.recv()).await.expect("이벤트 없음").expect("채널 닫힘");
            match ev {
                DesktopEvent::Displays { current, .. } if current == to => switched = true,
                DesktopEvent::CursorPos { x, y, visible } if switched => return (x, y, visible),
                _ => {}
            }
        }
    }

    /// 화면을 바꾼 직후의 커서 위치가 새 화면 기준인지
    #[tokio::test]
    async fn cpos_follows_display_switch() {
        let mut link = spawn();
        let mm = |display, x, y| DesktopCommand::Input { display, event: InputEvent::MouseMove { x, y } };
        // 화면 0 (1280x720, x=0) 가운데 → 가상 (640,360)
        link.commands.send(mm(0, 0.5, 0.5)).unwrap();
        let (x, y, vis) = next_cpos_after_switch(&mut link, 1).await;
        assert!(!vis, "화면 1 에서는 안 보여야 함 ({x},{y})");
        // 화면 1 (1024x768, x=1280) 의 (0.25,0.5) → 가상 (1536,384)
        link.commands.send(mm(1, 0.25, 0.5)).unwrap();
        let (x, y, vis) = next_cpos_after_switch(&mut link, 1).await;
        assert!(vis && (x - 0.25).abs() < 1e-6 && (y - 0.5).abs() < 1e-6, "({x},{y},{vis})");
        let (_, _, vis) = next_cpos_after_switch(&mut link, 0).await;
        assert!(!vis, "화면 0 에서는 안 보여야 함");
        // 다시 화면 0 안으로
        link.commands.send(mm(0, 0.1, 0.9)).unwrap();
        let (x, y, vis) = next_cpos_after_switch(&mut link, 0).await;
        assert!(vis && (x - 0.1).abs() < 1e-6 && (y - 0.9).abs() < 1e-6, "({x},{y},{vis})");
        let _ = link.commands.send(DesktopCommand::Shutdown);
    }
}
