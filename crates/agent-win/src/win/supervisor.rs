//! 서비스 쪽: 콘솔 세션 감시 + 헬퍼 기동·재기동(백오프) + 코어 ⇄ 헬퍼 파이프 중계.
//!
//! - 1초마다(그리고 SERVICE_CONTROL_SESSIONCHANGE 때) `WTSGetActiveConsoleSessionId` 를 보고,
//!   세션이 바뀌었거나 헬퍼가 죽었으면 새 헬퍼를 띄운다 (1s → 2s → … 30s 백오프, 60초 넘게 살았으면 초기화).
//! - 파이프: `\\.\pipe\taildesk-<무작위>`, DACL = SYSTEM 만, 첫 인스턴스·원격 거부, 붙은 프로세스 pid 확인.
//! - 헬퍼가 `HelperHello` 를 보내면 코어에 `DesktopEvent::Ready`.
//! - 헬퍼가 없을 때 온 Screenshot/GetClipboard 는 즉시 오류/None. SAS·다운로드 폴더는 서비스가 직접.
//! - 사용자 폴더·휴지통·화면 잠그기·재시작도 서비스가 직접 (휴지통·잠그기는 콘솔 사용자로 창 없이 실행, [`super::user_ops`]).
//!   입력 차단은 SendInput 과 같은 스레드여야 하므로 헬퍼로.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail};
use taildesk_proto::ipc::{self, HelperHello};
use taildesk_proto::{DesktopCommand, DesktopEvent, DesktopState, InputEvent, RemoteAction, UserDirs};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::windows::named_pipe::{NamedPipeServer, PipeMode, ServerOptions};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio::sync::watch;
use windows::core::w;
use windows::Win32::Foundation::{HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::System::Pipes::GetNamedPipeClientProcessId;

use super::session::{console_download_dir, console_session, send_sas, spawn_in_session, Child};

/// SCM 에서 오는 알림
#[derive(Debug)]
#[allow(dead_code)]
pub enum Ctl {
    SessionChange { event: u32, session: u32 },
}

enum HelperMsg {
    Event(DesktopEvent),
    Closed(String),
}

enum Pending {
    Screenshot,
    Clipboard,
    Action,
}

struct Running {
    gen: u64,
    session: u32,
    child: Arc<Child>,
    tx: UnboundedSender<DesktopCommand>,
    started: Instant,
    pending: HashMap<u64, Pending>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

struct Started {
    child: Child,
    pipe: NamedPipeServer,
    hello: HelperHello,
}

const BACKOFF_MIN: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(30);
const HEALTHY_AFTER: Duration = Duration::from_secs(60);

struct Sup {
    events: UnboundedSender<DesktopEvent>,
    exe: PathBuf,
    gen: u64,
    running: Option<Running>,
    starting: Option<(u64, u32)>,
    next_try: Instant,
    backoff: Duration,
    hmsg_tx: UnboundedSender<(u64, HelperMsg)>,
    start_tx: UnboundedSender<(u64, u32, anyhow::Result<Started>)>,
    last_state: Option<DesktopState>,
    stopping: bool,
    last_no_console_log: Option<Instant>,
}

pub async fn supervise(
    mut cmds: UnboundedReceiver<DesktopCommand>,
    events: UnboundedSender<DesktopEvent>,
    mut ctl: UnboundedReceiver<Ctl>,
    mut stop: watch::Receiver<bool>,
) {
    let (hmsg_tx, mut hmsg_rx) = unbounded_channel();
    let (start_tx, mut start_rx) = unbounded_channel();
    let mut sup = Sup {
        events,
        exe: super::util::current_exe(),
        gen: 0,
        running: None,
        starting: None,
        next_try: Instant::now(),
        backoff: BACKOFF_MIN,
        hmsg_tx,
        start_tx,
        last_state: None,
        stopping: false,
        last_no_console_log: None,
    };
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            c = cmds.recv() => match c {
                Some(c) => sup.on_command(c),
                None => break,
            },
            Some((gen, m)) = hmsg_rx.recv() => sup.on_helper(gen, m),
            Some((gen, session, r)) = start_rx.recv() => sup.on_started(gen, session, r),
            Some(c) = ctl.recv() => {
                tracing::info!("세션 알림: {c:?}");
                sup.check_session();
            }
            _ = tick.tick() => sup.check_session(),
            r = stop.changed() => {
                if r.is_err() || *stop.borrow() {
                    break;
                }
            }
        }
    }
    sup.shutdown().await;
}

impl Sup {
    fn on_command(&mut self, c: DesktopCommand) {
        #[allow(unreachable_patterns)]
        match c {
            DesktopCommand::Input { event: InputEvent::Sas, .. } => {
                tracing::info!("Ctrl+Alt+Del (SendSAS)");
                tokio::task::spawn_blocking(|| {
                    if let Err(e) = send_sas() {
                        tracing::warn!("SendSAS 실패: {e}");
                    }
                });
            }
            DesktopCommand::GetDownloadDir { req } => {
                let ev = self.events.clone();
                tokio::task::spawn_blocking(move || {
                    let path = console_download_dir();
                    let _ = ev.send(DesktopEvent::DownloadDir { req, path: Some(path) });
                });
            }
            DesktopCommand::GetUserDirs { req } => {
                let ev = self.events.clone();
                tokio::task::spawn_blocking(move || {
                    // 로그인한 사용자가 없으면 사용자 폴더 목록
                    let dirs = super::session::console_user_dirs().unwrap_or_else(|| UserDirs { home: r"C:\Users".into(), ..Default::default() });
                    let _ = ev.send(DesktopEvent::UserDirs { req, dirs: Some(dirs) });
                });
            }
            DesktopCommand::Trash { req, paths } => {
                let ev = self.events.clone();
                tokio::task::spawn_blocking(move || {
                    let r = super::user_ops::trash_as_console_user(paths);
                    if let Err(e) = &r {
                        tracing::warn!("휴지통 실패: {e}");
                    }
                    let _ = ev.send(DesktopEvent::TrashDone { req, error: r.err() });
                });
            }
            DesktopCommand::Action { req, action: RemoteAction::LockScreen } => {
                let ev = self.events.clone();
                tokio::task::spawn_blocking(move || {
                    let result = super::user_ops::lock_as_console_user();
                    tracing::info!("화면 잠그기: {result:?}");
                    let _ = ev.send(DesktopEvent::ActionResult { req, result });
                });
            }
            DesktopCommand::Action { req, action: RemoteAction::RestartAgent } => {
                if !super::service::can_restart() {
                    let _ = self.events.send(DesktopEvent::ActionResult { req, result: Err("서비스로 실행 중이 아니라 다시 시작할 수 없습니다".into()) });
                    return;
                }
                let _ = self.events.send(DesktopEvent::ActionResult { req, result: Ok("에이전트를 다시 시작합니다".into()) });
                // 시청자에게 알림이 전해질 시간
                tokio::spawn(async {
                    tokio::time::sleep(Duration::from_millis(800)).await;
                    super::service::request_restart();
                });
            }
            DesktopCommand::Action { req, .. } => {
                if let Some(r) = self.running.as_mut() {
                    r.pending.insert(req, Pending::Action);
                    self.forward(c);
                } else {
                    let _ = self.events.send(DesktopEvent::ActionResult { req, result: Err("화면 헬퍼가 준비되지 않았습니다".into()) });
                }
            }
            DesktopCommand::Screenshot { req, .. } => {
                if let Some(r) = self.running.as_mut() {
                    r.pending.insert(req, Pending::Screenshot);
                    self.forward(c);
                } else {
                    let _ = self.events.send(DesktopEvent::Screenshot { req, result: Err("화면 헬퍼가 준비되지 않았습니다".into()) });
                }
            }
            DesktopCommand::GetClipboard { req } => {
                if let Some(r) = self.running.as_mut() {
                    r.pending.insert(req, Pending::Clipboard);
                    self.forward(c);
                } else {
                    let _ = self.events.send(DesktopEvent::ClipboardReply { req, text: None });
                }
            }
            DesktopCommand::Shutdown => {
                self.stopping = true;
                self.forward(c);
            }
            other => self.forward(other),
        }
    }

    fn forward(&mut self, c: DesktopCommand) {
        if let Some(r) = self.running.as_ref() {
            if r.tx.send(c).is_err() {
                let gen = r.gen;
                self.on_helper(gen, HelperMsg::Closed("쓰기 채널 닫힘".into()));
            }
        }
    }

    fn on_helper(&mut self, gen: u64, m: HelperMsg) {
        let Some(r) = self.running.as_mut() else { return };
        if r.gen != gen {
            return;
        }
        match m {
            HelperMsg::Event(ev) => {
                #[allow(unreachable_patterns)]
                match &ev {
                    DesktopEvent::Screenshot { req, .. } | DesktopEvent::ClipboardReply { req, .. } | DesktopEvent::ActionResult { req, .. } => {
                        r.pending.remove(req);
                    }
                    DesktopEvent::Log { level, msg } => {
                        match level.as_str() {
                            "error" => tracing::error!(target: "helper", "{msg}"),
                            "warn" => tracing::warn!(target: "helper", "{msg}"),
                            _ => tracing::info!(target: "helper", "{msg}"),
                        }
                        return;
                    }
                    DesktopEvent::State(st) => self.last_state = Some(st.clone()),
                    _ => {}
                }
                let _ = self.events.send(ev);
            }
            HelperMsg::Closed(why) => {
                let r = self.running.take().unwrap();
                let ran = r.started.elapsed();
                let child = r.child.clone();
                let code = if child.wait(1000) { child.exit_code() } else { None };
                if child.is_running() {
                    child.kill();
                }
                tracing::warn!("헬퍼 끊김 (pid {}, 세션 {}, {:.0}s 동작, 종료코드 {:?}): {why}", child.pid, r.session, ran.as_secs_f64(), code);
                self.drop_running(r);
                if ran >= HEALTHY_AFTER {
                    self.backoff = BACKOFF_MIN;
                } else {
                    self.backoff = (self.backoff * 2).min(BACKOFF_MAX);
                }
                self.next_try = Instant::now() + self.backoff;
            }
        }
    }

    /// 헬퍼 정리: 대기 중인 요청에 실패 응답, 상태 갱신
    fn drop_running(&mut self, mut r: Running) {
        for (req, p) in r.pending.drain() {
            match p {
                Pending::Screenshot => {
                    let _ = self.events.send(DesktopEvent::Screenshot { req, result: Err("화면 헬퍼가 끊겼습니다".into()) });
                }
                Pending::Clipboard => {
                    let _ = self.events.send(DesktopEvent::ClipboardReply { req, text: None });
                }
                Pending::Action => {
                    let _ = self.events.send(DesktopEvent::ActionResult { req, result: Err("화면 헬퍼가 끊겼습니다".into()) });
                }
            }
        }
        for t in r.tasks.drain(..) {
            t.abort();
        }
        if let Some(mut st) = self.last_state.clone() {
            // 헬퍼가 다시 뜨면 새 상태(문제 없음)를 보낸다
            const P: &str = "화면 헬퍼 재시작 중";
            if st.capturing || !st.problems.iter().any(|p| p == P) {
                st.capturing = false;
                st.problems.push(P.to_string());
                self.last_state = Some(st.clone());
                let _ = self.events.send(DesktopEvent::State(st));
            }
        }
    }

    fn on_started(&mut self, gen: u64, session: u32, r: anyhow::Result<Started>) {
        if self.starting.map(|s| s.0) != Some(gen) {
            if let Ok(st) = r {
                st.child.kill();
            }
            return;
        }
        self.starting = None;
        let st = match r {
            Ok(st) => st,
            Err(e) => {
                tracing::warn!("헬퍼 기동 실패 (세션 {session}): {e:#}");
                self.backoff = (self.backoff * 2).min(BACKOFF_MAX);
                self.next_try = Instant::now() + self.backoff;
                return;
            }
        };
        if self.stopping || console_session() != Some(session) {
            st.child.kill();
            self.next_try = Instant::now();
            return;
        }
        tracing::info!("헬퍼 연결됨: pid {} 세션 {} v{}", st.hello.pid, st.hello.session_id, st.hello.version);
        let (rd, mut wr) = tokio::io::split(st.pipe);
        let (tx, mut rx) = unbounded_channel::<DesktopCommand>();
        let hm = self.hmsg_tx.clone();
        let writer = tokio::spawn(async move {
            while let Some(c) = rx.recv().await {
                let buf = match ipc::encode(&c) {
                    Ok(b) => b,
                    Err(e) => {
                        tracing::warn!("명령 인코딩 실패: {e}");
                        continue;
                    }
                };
                if let Err(e) = wr.write_all(&buf).await {
                    let _ = hm.send((gen, HelperMsg::Closed(format!("쓰기 실패: {e}"))));
                    break;
                }
            }
        });
        let hm = self.hmsg_tx.clone();
        let reader = tokio::spawn(async move {
            let mut rd = rd;
            let why = loop {
                match read_frame::<_, DesktopEvent>(&mut rd).await {
                    Ok(ev) => {
                        if hm.send((gen, HelperMsg::Event(ev))).is_err() {
                            return;
                        }
                    }
                    Err(e) => break e.to_string(),
                }
            };
            let _ = hm.send((gen, HelperMsg::Closed(why)));
        });
        self.running = Some(Running {
            gen,
            session,
            child: Arc::new(st.child),
            tx,
            started: Instant::now(),
            pending: HashMap::new(),
            tasks: vec![writer, reader],
        });
        let _ = self.events.send(DesktopEvent::Ready);
    }

    fn check_session(&mut self) {
        if self.stopping {
            return;
        }
        let Some(console) = console_session() else {
            if self.last_no_console_log.is_none_or(|t| t.elapsed() > Duration::from_secs(60)) {
                tracing::info!("콘솔 세션 없음(전환 중)");
                self.last_no_console_log = Some(Instant::now());
            }
            return;
        };
        if let Some(r) = self.running.as_ref() {
            if r.session != console {
                tracing::info!("콘솔 세션 바뀜 {} → {console}: 헬퍼 교체", r.session);
                let r = self.running.take().unwrap();
                r.child.kill();
                self.drop_running(r);
                self.backoff = BACKOFF_MIN;
                self.next_try = Instant::now();
            } else {
                return;
            }
        }
        if self.starting.is_some() || Instant::now() < self.next_try {
            return;
        }
        self.gen += 1;
        let gen = self.gen;
        self.starting = Some((gen, console));
        let exe = self.exe.clone();
        let tx = self.start_tx.clone();
        tokio::spawn(async move {
            let r = start_helper(exe, console).await;
            let _ = tx.send((gen, console, r));
        });
    }

    async fn shutdown(&mut self) {
        self.stopping = true;
        if let Some(r) = self.running.take() {
            let _ = r.tx.send(DesktopCommand::Shutdown);
            let child = r.child.clone();
            let exited = tokio::task::spawn_blocking(move || child.wait(3000)).await.unwrap_or(false);
            if !exited {
                r.child.kill();
            }
            tracing::info!("헬퍼 정리 (pid {}, 스스로 종료 {exited})", r.child.pid);
            self.drop_running(r);
        }
    }
}

async fn read_frame<R: tokio::io::AsyncRead + Unpin, T: serde::de::DeserializeOwned>(r: &mut R) -> anyhow::Result<T> {
    let mut p = [0u8; 4];
    r.read_exact(&mut p).await?;
    let n = ipc::frame_len(p)?;
    let mut body = vec![0u8; n];
    r.read_exact(&mut body).await?;
    Ok(ipc::decode(&body)?)
}

/// SYSTEM 만 접근하는 파이프 서버 (첫 인스턴스, 원격 거부)
fn create_pipe(path: &str) -> anyhow::Result<NamedPipeServer> {
    unsafe {
        let mut sd = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(w!("D:P(A;;GA;;;SY)"), SDDL_REVISION_1, &mut sd, None)?;
        let mut sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            bInheritHandle: false.into(),
        };
        let r = ServerOptions::new()
            .first_pipe_instance(true)
            .max_instances(1)
            .reject_remote_clients(true)
            .pipe_mode(PipeMode::Byte)
            .in_buffer_size(1 << 20)
            .out_buffer_size(1 << 20)
            .create_with_security_attributes_raw(path, (&mut sa as *mut SECURITY_ATTRIBUTES).cast());
        let _ = LocalFree(Some(HLOCAL(sd.0)));
        Ok(r?)
    }
}

async fn start_helper(exe: PathBuf, session: u32) -> anyhow::Result<Started> {
    let name = format!("taildesk-{}", uuid::Uuid::new_v4().simple());
    let path = format!(r"\\.\pipe\{name}");
    let mut pipe = create_pipe(&path)?;
    let args = format!("helper --pipe {name}");
    let child = tokio::task::spawn_blocking(move || spawn_in_session(session, &exe, &args)).await??;
    tracing::info!("헬퍼 띄움: pid {} 세션 {session}", child.pid);
    let r: anyhow::Result<HelperHello> = async {
        match tokio::time::timeout(Duration::from_secs(15), pipe.connect()).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => bail!("파이프 연결 대기 실패: {e}"),
            Err(_) => bail!("헬퍼가 15초 안에 파이프에 붙지 않음"),
        }
        let mut cpid = 0u32;
        {
            use std::os::windows::io::AsRawHandle;
            unsafe { GetNamedPipeClientProcessId(HANDLE(pipe.as_raw_handle()), &mut cpid)? };
        }
        if cpid != child.pid {
            bail!("다른 프로세스(pid {cpid})가 파이프에 붙음");
        }
        let hello: HelperHello = tokio::time::timeout(Duration::from_secs(10), read_frame(&mut pipe))
            .await
            .map_err(|_| anyhow!("HelperHello 시간 초과"))??;
        if hello.pid != child.pid {
            bail!("HelperHello pid 불일치");
        }
        Ok(hello)
    }
    .await;
    match r {
        Ok(hello) => Ok(Started { child, pipe, hello }),
        Err(e) => {
            child.kill();
            Err(e)
        }
    }
}
