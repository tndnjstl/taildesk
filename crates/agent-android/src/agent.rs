//! 에이전트 실행 관리: tokio 런타임 스레드에서 agent-core 를 돌리고(오류 시 점점 늦게 다시 시작),
//! 코어 명령을 Kotlin 할 일([`Op`])로, Kotlin 이 보낸 것(프레임·이벤트)을 코어 이벤트로 바꾼다.
//!
//! JNI([`crate::jni_glue`])는 전역 하나를 쓰고, 맥 호스트 시험은 [`Agent::new`] 로 따로 만든다.

use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use taildesk_agent_core::{AgentConfig, DesktopLink};
use taildesk_proto::{DesktopCommand, DesktopEvent, DesktopState, DisplayInfo, ImageFormat, RemoteAction, Screenshot, SessionInfo, UserDirs};
use tokio::sync::{mpsc, watch};

use crate::events::KotlinEvent;
use crate::frames::FrameAssembler;
use crate::input::InputMapper;
use crate::ops::{GlobalAction, Op, OpQueue, Polled};

/// 코어가 오류로 끝났을 때 다시 시작하기까지 (처음 → 최대)
const BACKOFF_FIRST: Duration = Duration::from_secs(3);
const BACKOFF_MAX: Duration = Duration::from_secs(120);

/// 시작 설정 (Kotlin 이 넘김)
#[derive(Debug, Clone)]
pub struct StartConfig {
    pub port: u16,
    /// 표시 이름 (예: tailscale 기기 이름 "tndnjstl-s21-ultra"). None 이면 코어가 호스트 이름을 쓴다.
    pub name: Option<String>,
    /// 예: "Android 15 (SDK 35) · SM-G998N"
    pub os_version: String,
    /// 받은 파일 저장 폴더 (예: /storage/emulated/0/Download/TailDesk)
    pub download_dir: Option<String>,
    /// 개발용: 테일넷이 아닌 주소도 허용
    pub allow_any_ip: bool,
    /// TailDesk 서버 (None = 서버 없이 직접 접속만). 앱(JNI)은 `settings::server()` = 기본 서버를 넘긴다.
    /// 기본값은 None — 시험이 실제 서버에 가짜 폰을 등록하지 않게.
    pub server: Option<String>,
}

impl Default for StartConfig {
    fn default() -> Self {
        Self { port: taildesk_proto::DEFAULT_PORT, name: None, os_version: String::new(), download_dir: None, allow_any_ip: false, server: None }
    }
}

/// 앱 화면에 보여 줄 상태 (`nativeStatus()` JSON)
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    /// 에이전트(스레드)가 켜져 있음
    pub enabled: bool,
    /// 코어가 돌고 있음
    pub running: bool,
    /// 포트를 열어 접속을 받는 중 (127.0.0.1 로 확인)
    pub listening: bool,
    pub port: u16,
    /// 마지막 오류 (포트 사용 중 등)
    pub error: Option<String>,
    pub restarts: u32,
    /// 지금 접속한 세션들 (배너 목록)
    pub sessions: Vec<SessionInfo>,
    /// 송출 중 (시청자 1명 이상)
    pub streaming: bool,
    pub frames: u64,
    pub keyframes: u64,
    pub bytes: u64,
    pub version: &'static str,
    /// 붙는 TailDesk 서버 (None = 서버 없이 직접 접속만)
    pub server: Option<String>,
}

/// 코어가 다시 시작해도 다시 알려 줄 마지막 값
#[derive(Default)]
struct Cache {
    displays: Option<(Vec<DisplayInfo>, u32)>,
    state: Option<DesktopState>,
}

struct Shared {
    queue: OpQueue,
    status: Mutex<Status>,
    cache: Mutex<Cache>,
    frames: Mutex<FrameAssembler>,
    streaming: AtomicBool,
    download_dir: Mutex<Option<String>>,
}

impl Shared {
    fn status(&self) -> std::sync::MutexGuard<'_, Status> {
        self.status.lock().unwrap_or_else(|e| e.into_inner())
    }
}

struct Running {
    shutdown: watch::Sender<bool>,
    /// 플랫폼 → (지금 코어) 중계 입구. 코어가 다시 시작해도 그대로.
    events: mpsc::UnboundedSender<DesktopEvent>,
    done: std::sync::mpsc::Receiver<()>,
    thread: Option<std::thread::JoinHandle<()>>,
}

pub struct Agent {
    shared: Arc<Shared>,
    run: Mutex<Option<Running>>,
}

impl Default for Agent {
    fn default() -> Self {
        Self::new()
    }
}

impl Agent {
    pub fn new() -> Self {
        let queue = OpQueue::new();
        queue.close(); // 시작 전엔 닫혀 있음 (poll → Closed)
        Self {
            shared: Arc::new(Shared {
                queue,
                status: Mutex::new(Status { version: crate::VERSION, ..Default::default() }),
                cache: Mutex::new(Cache::default()),
                frames: Mutex::new(FrameAssembler::new()),
                streaming: AtomicBool::new(false),
                download_dir: Mutex::new(None),
            }),
            run: Mutex::new(None),
        }
    }

    fn running(&self) -> std::sync::MutexGuard<'_, Option<Running>> {
        self.run.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 에이전트 켜기. 이미 켜져 있으면 Err. 포트 오류 등은 [`Agent::status`] 의 `error` 로 나온다.
    pub fn start(&self, cfg: StartConfig) -> Result<(), String> {
        let mut run = self.running();
        if let Some(r) = run.as_ref() {
            if r.thread.as_ref().is_some_and(|t| !t.is_finished()) {
                return Err("에이전트가 이미 실행 중입니다".into());
            }
        }
        if let Some(mut old) = run.take() {
            if let Some(t) = old.thread.take() {
                let _ = t.join();
            }
        }
        let sh = self.shared.clone();
        sh.queue.reopen();
        *sh.download_dir.lock().unwrap_or_else(|e| e.into_inner()) = cfg.download_dir.clone();
        {
            let mut st = sh.status();
            *st = Status { enabled: true, port: cfg.port, version: crate::VERSION, ..Default::default() };
        }
        sh.streaming.store(false, Ordering::SeqCst);
        let (sd_tx, sd_rx) = watch::channel(false);
        let (ev_tx, ev_rx) = mpsc::unbounded_channel::<DesktopEvent>();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let sh2 = sh.clone();
        let thread = std::thread::Builder::new()
            .name("td-agent".into())
            .spawn(move || {
                match tokio::runtime::Builder::new_multi_thread().worker_threads(3).enable_all().thread_name("td-tokio").build() {
                    Ok(rt) => rt.block_on(run_loop(cfg, sh2.clone(), ev_rx, sd_rx)),
                    Err(e) => sh2.status().error = Some(format!("tokio 런타임을 만들 수 없습니다: {e}")),
                }
                {
                    let mut st = sh2.status();
                    st.enabled = false;
                    st.running = false;
                    st.listening = false;
                    st.streaming = false;
                    st.sessions.clear();
                }
                sh2.streaming.store(false, Ordering::SeqCst);
                sh2.queue.close();
                let _ = done_tx.send(());
            })
            .map_err(|e| format!("에이전트 스레드를 만들 수 없습니다: {e}"))?;
        *run = Some(Running { shutdown: sd_tx, events: ev_tx, done: done_rx, thread: Some(thread) });
        Ok(())
    }

    /// 에이전트 끄기: 세션에 kicked 를 보내고 정리될 때까지 (최대 `wait`) 기다린다.
    pub fn stop(&self, wait: Duration) -> bool {
        let Some(mut r) = self.running().take() else { return true };
        let _ = r.shutdown.send(true);
        let ok = r.done.recv_timeout(wait).is_ok();
        if ok {
            if let Some(t) = r.thread.take() {
                let _ = t.join();
            }
        } else {
            tracing::warn!("에이전트가 {}초 안에 멈추지 않음", wait.as_secs());
        }
        ok
    }

    pub fn is_enabled(&self) -> bool {
        self.running().as_ref().and_then(|r| r.thread.as_ref()).is_some_and(|t| !t.is_finished())
    }

    /// Kotlin 할 일 하나 꺼내기
    pub fn poll(&self, timeout: Duration) -> Polled {
        self.shared.queue.poll(timeout)
    }

    pub fn status(&self) -> Status {
        let mut s = self.shared.status().clone();
        let f = self.shared.frames.lock().unwrap_or_else(|e| e.into_inner());
        s.frames = f.frames;
        s.keyframes = f.keyframes;
        s.bytes = f.bytes;
        s
    }

    pub fn status_json(&self) -> String {
        serde_json::to_string(&self.status()).unwrap_or_else(|_| "{}".into())
    }

    fn send(&self, ev: DesktopEvent) {
        if let Some(r) = self.running().as_ref() {
            let _ = r.events.send(ev);
        }
    }

    /// MediaCodec 출력 버퍼 하나 (`flags` = MediaCodec BUFFER_FLAG_*). 송출 중이 아니면 버린다.
    pub fn push_frame(&self, data: &[u8], flags: i32, pts_us: i64, width: u32, height: u32) {
        let ev = {
            let mut f = self.shared.frames.lock().unwrap_or_else(|e| e.into_inner());
            if flags & crate::frames::FLAG_CONFIG != 0 {
                // 설정은 송출 여부와 상관없이 기억
                f.push(data, flags, pts_us, width, height)
            } else if !self.shared.streaming.load(Ordering::SeqCst) {
                None
            } else {
                f.push(data, flags, pts_us, width, height)
            }
        };
        if let Some(ev) = ev {
            self.send(ev);
        }
    }

    /// 새 인코더를 만들었음 (해상도·fps 변경): 이전 SPS/PPS 를 잊고 키프레임부터
    pub fn encoder_reset(&self) {
        self.shared.frames.lock().unwrap_or_else(|e| e.into_inner()).reset_config();
    }

    /// Kotlin 이벤트(JSON)
    pub fn push_event_json(&self, json: &str) -> Result<(), String> {
        let ev = KotlinEvent::parse(json)?;
        self.push_event(ev);
        Ok(())
    }

    pub fn push_event(&self, ev: KotlinEvent) {
        match &ev {
            KotlinEvent::Displays { list, current } => {
                self.shared.cache.lock().unwrap_or_else(|e| e.into_inner()).displays = Some((list.clone(), *current));
            }
            KotlinEvent::State { state } => {
                self.shared.cache.lock().unwrap_or_else(|e| e.into_inner()).state = Some(state.clone());
            }
            KotlinEvent::Kick { id } if id == "*" => {
                // 알림의 [모두 끊기]
                let ids: Vec<String> = self.shared.status().sessions.iter().map(|s| s.id.clone()).collect();
                for id in ids {
                    self.send(DesktopEvent::KickRequest { id });
                }
                return;
            }
            _ => {}
        }
        self.send(ev.into_desktop());
    }

    /// 스크린샷 응답 (`data` = PNG/JPEG, None 이면 `error`)
    #[allow(clippy::too_many_arguments)]
    pub fn reply_screenshot(&self, req: u64, data: Option<Vec<u8>>, jpeg: bool, w: u32, h: u32, nw: u32, nh: u32, error: Option<String>) {
        let result = match data {
            Some(data) if !data.is_empty() => Ok(Screenshot {
                data,
                format: if jpeg { ImageFormat::Jpeg } else { ImageFormat::Png },
                display: 0,
                width: w,
                height: h,
                native_width: nw,
                native_height: nh,
            }),
            _ => Err(error.unwrap_or_else(|| "스크린샷을 만들 수 없습니다".into())),
        };
        self.send(DesktopEvent::Screenshot { req, result });
    }
}

/// 코어 실행 반복 (오류면 점점 늦게 다시)
async fn run_loop(cfg: StartConfig, sh: Arc<Shared>, mut ev_rx: mpsc::UnboundedReceiver<DesktopEvent>, sd_rx: watch::Receiver<bool>) {
    let core_cfg = AgentConfig {
        port: cfg.port,
        name: cfg.name.clone().filter(|n| !n.trim().is_empty()),
        allow_any_ip: cfg.allow_any_ip,
        os: "android".into(),
        os_version: cfg.os_version.clone(),
        // TailDesk 서버에 등록 → 폰이 LTE 에 있어도 서버 기기 목록에 보이고 서버 경유(TURN)로 접속된다.
        server: cfg.server.clone(),
        ..Default::default()
    };
    sh.status().server = core_cfg.server.clone();
    tracing::info!("TailDesk 서버: {}", core_cfg.server.as_deref().unwrap_or("(쓰지 않음)"));
    // 플랫폼 → 지금 코어 중계
    let current: Arc<Mutex<Option<mpsc::UnboundedSender<DesktopEvent>>>> = Arc::new(Mutex::new(None));
    let relay = {
        let current = current.clone();
        tokio::spawn(async move {
            while let Some(e) = ev_rx.recv().await {
                let tx = current.lock().unwrap_or_else(|e| e.into_inner()).clone();
                if let Some(tx) = tx {
                    let _ = tx.send(e);
                }
            }
        })
    };

    let mut backoff = BACKOFF_FIRST;
    loop {
        let (link, mut cmd_rx, evt_tx) = DesktopLink::pair();
        *current.lock().unwrap_or_else(|e| e.into_inner()) = Some(evt_tx.clone());
        // 코어에 알리기: Ready → 화면 목록 → 상태
        let _ = evt_tx.send(DesktopEvent::Ready);
        {
            let c = sh.cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((list, current)) = &c.displays {
                let _ = evt_tx.send(DesktopEvent::Displays { list: list.clone(), current: *current });
            }
            if let Some(s) = &c.state {
                let _ = evt_tx.send(DesktopEvent::State(s.clone()));
            }
        }
        let fwd = {
            let sh = sh.clone();
            let evt_tx = evt_tx.clone();
            tokio::spawn(async move {
                let mut mapper = InputMapper::new();
                while let Some(c) = cmd_rx.recv().await {
                    handle_command(&sh, &mut mapper, &evt_tx, c);
                }
            })
        };
        let probe = tokio::spawn(probe_listening(sh.clone(), cfg.port));
        {
            let mut st = sh.status();
            st.running = true;
        }
        let mut sd = sd_rx.clone();
        let shutdown = async move {
            let _ = sd.wait_for(|v| *v).await;
        };
        let started = Instant::now();
        tracing::info!("코어 시작 (포트 {})", cfg.port);
        let res = tokio::spawn(taildesk_agent_core::run(core_cfg.clone(), link, shutdown)).await;
        probe.abort();
        // 코어가 끝나며 보낸 마지막 명령(Banner[] → StopStream → Shutdown)까지 Kotlin 에 넘긴다
        let _ = tokio::time::timeout(Duration::from_millis(500), fwd).await;
        *current.lock().unwrap_or_else(|e| e.into_inner()) = None;
        sh.streaming.store(false, Ordering::SeqCst);
        {
            let mut st = sh.status();
            st.running = false;
            st.listening = false;
            st.streaming = false;
            st.sessions.clear();
        }
        let stopping = *sd_rx.borrow();
        let err = match res {
            Ok(Ok(())) => None,
            Ok(Err(e)) => Some(format!("{e:#}")),
            Err(e) if e.is_panic() => Some(format!("코어 패닉: {e}")),
            Err(e) => Some(format!("코어 작업 실패: {e}")),
        };
        if let Some(e) = &err {
            tracing::error!("코어 오류: {e}");
            sh.status().error = Some(e.clone());
        }
        if stopping {
            break;
        }
        if started.elapsed() > Duration::from_secs(600) {
            backoff = BACKOFF_FIRST;
        }
        sh.status().restarts += 1;
        tracing::warn!("{}초 뒤 코어 다시 시작", backoff.as_secs());
        let mut sd = sd_rx.clone();
        tokio::select! {
            _ = tokio::time::sleep(backoff) => {}
            _ = sd.wait_for(|v| *v) => break,
        }
        backoff = (backoff * 2).min(BACKOFF_MAX);
    }
    relay.abort();
    tracing::info!("에이전트 멈춤");
}

/// 포트가 열렸는지 127.0.0.1 로 확인 → status.listening
async fn probe_listening(sh: Arc<Shared>, port: u16) {
    for _ in 0..100 {
        if tokio::time::timeout(Duration::from_millis(300), tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port))).await.is_ok_and(|r| r.is_ok()) {
            let mut st = sh.status();
            st.listening = true;
            st.error = None;
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn handle_command(sh: &Shared, mapper: &mut InputMapper, evt_tx: &mpsc::UnboundedSender<DesktopEvent>, c: DesktopCommand) {
    let q = &sh.queue;
    match c {
        DesktopCommand::StartStream => {
            sh.frames.lock().unwrap_or_else(|e| e.into_inner()).restart();
            sh.streaming.store(true, Ordering::SeqCst);
            sh.status().streaming = true;
            q.push(Op::Stream { on: true });
        }
        DesktopCommand::StopStream => {
            sh.streaming.store(false, Ordering::SeqCst);
            sh.status().streaming = false;
            q.push(Op::Stream { on: false });
        }
        DesktopCommand::KeyFrame => q.push(Op::KeyFrame),
        DesktopCommand::SetDisplay { id } => q.push(Op::Display { id }),
        DesktopCommand::SetEncoding(p) => q.push(Op::Encoding { bitrate: p.bitrate, fps: p.fps, scale: p.scale }),
        DesktopCommand::Input { display: _, event } => {
            for op in mapper.map(event) {
                q.push(op);
            }
        }
        DesktopCommand::Screenshot { req, display: _, scale, format, quality } => {
            let format = match format {
                ImageFormat::Png => "png",
                ImageFormat::Jpeg => "jpeg",
            };
            q.push(Op::Screenshot { req, scale: if scale.is_finite() { scale.clamp(0.05, 1.0) } else { 1.0 }, format, quality: quality.clamp(1, 100) });
        }
        DesktopCommand::SetClipboard { text } => q.push(Op::SetClip { text }),
        DesktopCommand::GetClipboard { req } => q.push(Op::GetClip { req }),
        DesktopCommand::Banner { sessions } => {
            sh.status().sessions = sessions.clone();
            q.push(Op::Sessions { list: sessions });
        }
        DesktopCommand::GetDownloadDir { req } => {
            let path = sh.download_dir.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let _ = evt_tx.send(DesktopEvent::DownloadDir { req, path });
        }
        DesktopCommand::Shutdown => tracing::debug!("코어 종료 명령"),
        // ── 파일 관리자·원격 동작 (features): 기다리게 하지 말고 바로 답한다 ──
        DesktopCommand::GetUserDirs { req } => {
            let _ = evt_tx.send(DesktopEvent::UserDirs { req, dirs: Some(user_dirs(sh)) });
        }
        DesktopCommand::Trash { req, .. } => {
            let _ = evt_tx.send(DesktopEvent::TrashDone { req, error: Some("안드로이드 폰에는 휴지통이 없습니다 — 지우려면 삭제를 쓰세요".into()) });
        }
        DesktopCommand::Chat { msg } => q.push(Op::Chat { from: msg.from, text: msg.text }),
        DesktopCommand::Action { req, action } => {
            let result = action_result(q, action);
            let _ = evt_tx.send(DesktopEvent::ActionResult { req, result });
        }
        #[allow(unreachable_patterns)]
        other => tracing::debug!("처리하지 않는 명령: {other:?}"),
    }
}

/// 원격 동작: 화면 잠그기는 접근성 전역 동작으로, 나머지는 폰에서 할 수 없다고 바로 답한다.
fn action_result(q: &OpQueue, action: RemoteAction) -> Result<String, String> {
    #[allow(unreachable_patterns)]
    match action {
        RemoteAction::LockScreen => {
            q.push(Op::Global { a: GlobalAction::LockScreen });
            Ok("폰 화면을 잠갔습니다 (접근성 서비스 'TailDesk 원격 조작'이 켜져 있어야 합니다)".into())
        }
        RemoteAction::BlockInput { .. } => Err("안드로이드 폰에서는 입력 차단을 지원하지 않습니다".into()),
        RemoteAction::RestartAgent => Err("폰 에이전트는 원격으로 다시 시작할 수 없습니다 — 폰의 TailDesk 앱에서 '원격 허용'을 껐다 켜세요".into()),
        _ => Err("안드로이드 폰에서는 지원하지 않는 동작입니다".into()),
    }
}

/// 파일 관리자 시작 위치: 공용 저장소(/storage/emulated/0) 와 그 아래 다운로드·문서.
/// 받은 파일 폴더(Download/TailDesk)는 앱이 만든 것이라 항상 읽고 쓸 수 있다.
fn user_dirs(sh: &Shared) -> UserDirs {
    use std::path::Path;
    let dl = sh.download_dir.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default();
    let storage = "/storage/emulated/0";
    let home = if Path::new(storage).is_dir() {
        storage.to_string()
    } else {
        Path::new(&dl).parent().and_then(|p| p.parent()).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|| dl.clone())
    };
    let sub = |n: &str| {
        let p = Path::new(&home).join(n);
        if p.is_dir() {
            p.to_string_lossy().into_owned()
        } else {
            String::new()
        }
    };
    let downloads = if !dl.is_empty() && Path::new(&dl).is_dir() { dl.clone() } else { sub("Download") };
    let documents = sub("Documents");
    let user = sh.cache.lock().unwrap_or_else(|e| e.into_inner()).state.as_ref().map(|s| s.user.clone()).unwrap_or_default();
    UserDirs { user, home, desktop: String::new(), documents, downloads }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feature_commands_answer_right_away() {
        let a = Agent::new();
        a.shared.queue.reopen();
        *a.shared.download_dir.lock().unwrap() = Some("/nonexistent/Download/TailDesk".into());
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut m = InputMapper::default();
        handle_command(&a.shared, &mut m, &tx, DesktopCommand::GetUserDirs { req: 1 });
        handle_command(&a.shared, &mut m, &tx, DesktopCommand::Trash { req: 2, paths: vec!["/x".into()] });
        handle_command(&a.shared, &mut m, &tx, DesktopCommand::Action { req: 3, action: RemoteAction::LockScreen });
        handle_command(&a.shared, &mut m, &tx, DesktopCommand::Action { req: 4, action: RemoteAction::BlockInput { on: true } });
        match rx.try_recv().unwrap() {
            DesktopEvent::UserDirs { req: 1, dirs: Some(d) } => assert!(!d.home.is_empty(), "{d:?}"),
            e => panic!("{e:?}"),
        }
        assert!(matches!(rx.try_recv().unwrap(), DesktopEvent::TrashDone { req: 2, error: Some(_) }));
        assert!(matches!(rx.try_recv().unwrap(), DesktopEvent::ActionResult { req: 3, result: Ok(_) }));
        assert!(matches!(rx.try_recv().unwrap(), DesktopEvent::ActionResult { req: 4, result: Err(_) }));
        // 화면 잠그기는 접근성 전역 동작으로 Kotlin 에 간다
        assert_eq!(a.poll(Duration::from_millis(10)), Polled::Op(Op::Global { a: GlobalAction::LockScreen }));
        // 채팅은 폰 알림으로
        let msg = taildesk_proto::ChatMessage { id: 1, from: "macbook-pro(me)".into(), from_id: "s-1".into(), text: "안녕".into(), ts: 0 };
        handle_command(&a.shared, &mut m, &tx, DesktopCommand::Chat { msg });
        let op = a.poll(Duration::from_millis(10));
        assert_eq!(op, Polled::Op(Op::Chat { from: "macbook-pro(me)".into(), text: "안녕".into() }));
        if let Polled::Op(op) = op {
            assert_eq!(op.to_json(), r#"{"op":"chat","from":"macbook-pro(me)","text":"안녕"}"#);
        }
        assert_eq!(KotlinEvent::parse(r#"{"ev":"chatReply","text":"네"}"#).unwrap().into_desktop(), DesktopEvent::ChatReply { text: "네".into() });
    }

    #[test]
    fn stopped_agent_is_inert() {
        let a = Agent::new();
        assert_eq!(a.poll(Duration::from_millis(10)), Polled::Closed);
        assert!(!a.is_enabled());
        assert!(a.stop(Duration::from_millis(10)));
        // 꺼져 있을 때 받은 화면·상태는 기억했다가 시작할 때 알린다
        a.push_event_json(r#"{"ev":"state","state":{"desktop":"default","sessionId":0,"user":"","locked":false,"capturing":false}}"#).unwrap();
        assert!(a.shared.cache.lock().unwrap().state.is_some());
        a.push_frame(&[0, 0, 0, 1, 0x65, 1], 1, 0, 2, 2); // 송출 중 아님 → 버림
        assert_eq!(a.status().frames, 0);
        assert!(a.push_event_json("{}").is_err());
        let s: serde_json::Value = serde_json::from_str(&a.status_json()).unwrap();
        assert_eq!(s["enabled"], false);
        assert_eq!(s["version"], crate::VERSION);
    }
}
