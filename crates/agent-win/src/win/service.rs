//! 윈도우 서비스 (`taildesk-agent service`, LocalSystem, 세션 0).
//!
//! SCM 디스패처 → ServiceMain → tokio 런타임에서 `agent_core::run` + 헬퍼 감독.
//! STOP/SHUTDOWN → 코어 shutdown → 헬퍼 정리 → STOPPED.
//! 코어가 오류로 끝나면 0 이 아닌 종료 코드로 STOPPED → SCM 실패 동작(재시작)이 걸린다.
//! 응답이 1분 넘게 멈추면 자기 감시(`agent_core::watchdog`)가 프로세스를 끝내 역시 SCM 이 다시 띄운다.
//! 서비스가 어떤 이유로든 멈춰 있으면 예약 작업 `TailDesk Watchdog`(`ensure`)이 2분 안에 다시 시작한다.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use anyhow::{anyhow, Context};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::watch;
use windows::core::{w, PWSTR};
use windows::Win32::Foundation::{ERROR_CALL_NOT_IMPLEMENTED, ERROR_SERVICE_SPECIFIC_ERROR, NO_ERROR};
use windows::Win32::System::RemoteDesktop::WTSSESSION_NOTIFICATION;
use windows::Win32::System::Services::{
    RegisterServiceCtrlHandlerExW, SetServiceStatus, StartServiceCtrlDispatcherW, SERVICE_ACCEPT_SESSIONCHANGE,
    SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP, SERVICE_CONTROL_INTERROGATE, SERVICE_CONTROL_SESSIONCHANGE,
    SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP, SERVICE_RUNNING, SERVICE_START_PENDING, SERVICE_STATUS,
    SERVICE_STATUS_CURRENT_STATE, SERVICE_STATUS_HANDLE, SERVICE_STOPPED, SERVICE_STOP_PENDING, SERVICE_TABLE_ENTRYW,
    SERVICE_WIN32_OWN_PROCESS,
};

use super::supervisor::{self, Ctl};
use super::util::wide;

pub const SERVICE_NAME: &str = "TailDesk";

static STATUS: AtomicUsize = AtomicUsize::new(0);
static CHECKPOINT: AtomicU32 = AtomicU32::new(0);
static STOP: OnceLock<watch::Sender<bool>> = OnceLock::new();
static CTL: OnceLock<Mutex<Option<UnboundedSender<Ctl>>>> = OnceLock::new();
static RESTART: AtomicBool = AtomicBool::new(false);

/// 서비스로 실행 중이라 [`request_restart`] 가 가능한지
pub fn can_restart() -> bool {
    STOP.get().is_some() && STATUS.load(Ordering::SeqCst) != 0
}

/// 원격 동작 '에이전트 재시작': 정상 종료 절차를 밟되 오류 코드로 끝내 SCM 실패 동작(재시작)이 걸리게 한다.
/// 서비스로 실행 중이 아니면 false.
pub fn request_restart() -> bool {
    let Some(s) = STOP.get() else { return false };
    if !can_restart() {
        return false;
    }
    tracing::info!("원격 동작으로 에이전트 재시작");
    RESTART.store(true, Ordering::SeqCst);
    let _ = s.send(true);
    true
}

pub fn run() -> anyhow::Result<()> {
    super::logging::init_file("agent.log");
    let mut name = wide(SERVICE_NAME);
    let table = [
        SERVICE_TABLE_ENTRYW { lpServiceName: PWSTR(name.as_mut_ptr()), lpServiceProc: Some(service_main) },
        SERVICE_TABLE_ENTRYW::default(),
    ];
    unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) }.context("StartServiceCtrlDispatcherW — SCM 이 실행할 때만 동작")?;
    Ok(())
}

fn set_status(state: SERVICE_STATUS_CURRENT_STATE, code: u32, wait_hint: u32) {
    let h = STATUS.load(Ordering::SeqCst);
    if h == 0 {
        return;
    }
    let accepted = if state == SERVICE_RUNNING { SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN | SERVICE_ACCEPT_SESSIONCHANGE } else { 0 };
    let pending = state == SERVICE_START_PENDING || state == SERVICE_STOP_PENDING;
    let st = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: accepted,
        dwWin32ExitCode: if code != 0 { ERROR_SERVICE_SPECIFIC_ERROR.0 } else { NO_ERROR.0 },
        dwServiceSpecificExitCode: code,
        dwCheckPoint: if pending { CHECKPOINT.fetch_add(1, Ordering::SeqCst) + 1 } else { 0 },
        dwWaitHint: wait_hint,
    };
    unsafe {
        let _ = SetServiceStatus(SERVICE_STATUS_HANDLE(h as *mut _), &st);
    }
}

unsafe extern "system" fn handler(control: u32, event_type: u32, event_data: *mut core::ffi::c_void, _ctx: *mut core::ffi::c_void) -> u32 {
    match control {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            tracing::info!("SCM 정지 요청 ({control})");
            set_status(SERVICE_STOP_PENDING, 0, 15000);
            if let Some(s) = STOP.get() {
                let _ = s.send(true);
            }
            NO_ERROR.0
        }
        SERVICE_CONTROL_SESSIONCHANGE => {
            let session = if event_data.is_null() { 0 } else { unsafe { (*(event_data as *const WTSSESSION_NOTIFICATION)).dwSessionId } };
            if let Some(m) = CTL.get() {
                if let Ok(g) = m.lock() {
                    if let Some(tx) = g.as_ref() {
                        let _ = tx.send(Ctl::SessionChange { event: event_type, session });
                    }
                }
            }
            NO_ERROR.0
        }
        SERVICE_CONTROL_INTERROGATE => NO_ERROR.0,
        _ => ERROR_CALL_NOT_IMPLEMENTED.0,
    }
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut PWSTR) {
    let h = match unsafe { RegisterServiceCtrlHandlerExW(w!("TailDesk"), Some(handler), None) } {
        Ok(h) => h,
        Err(e) => {
            tracing::error!("RegisterServiceCtrlHandlerExW: {e}");
            return;
        }
    };
    STATUS.store(h.0 as usize, Ordering::SeqCst);
    set_status(SERVICE_START_PENDING, 0, 10000);
    let code = match std::panic::catch_unwind(service_body) {
        Ok(Ok(())) => 0,
        Ok(Err(e)) => {
            tracing::error!("서비스 오류로 종료: {e:#}");
            1
        }
        Err(_) => {
            tracing::error!("서비스 패닉");
            2
        }
    };
    tracing::info!("서비스 종료 (코드 {code})");
    set_status(SERVICE_STOPPED, code, 0);
}

fn service_body() -> anyhow::Result<()> {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().thread_name("svc").build()?;
    let res = rt.block_on(async {
        let (stop_tx, stop_rx) = watch::channel(false);
        let _ = STOP.set(stop_tx);
        let (ctl_tx, ctl_rx) = tokio::sync::mpsc::unbounded_channel();
        let _ = CTL.set(Mutex::new(Some(ctl_tx)));
        let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let (ev_tx, ev_rx) = tokio::sync::mpsc::unbounded_channel();
        let sup = tokio::spawn(supervisor::supervise(cmd_rx, ev_tx, ctl_rx, stop_rx.clone()));
        set_status(SERVICE_RUNNING, 0, 0);
        let os_version = super::util::os_version();
        tracing::info!("서비스 시작: TailDesk {} / {os_version} / pid {}", env!("CARGO_PKG_VERSION"), std::process::id());
        let mut stop2 = stop_rx.clone();
        let shutdown = async move {
            let _ = stop2.wait_for(|v| *v).await;
        };
        #[cfg(feature = "core")]
        let (core, watchdog) = {
            let cfg = taildesk_agent_core::AgentConfig { os: "windows".into(), os_version, server: taildesk_agent_core::settings::server(), ..Default::default() };
            let link = taildesk_agent_core::DesktopLink { commands: cmd_tx, events: ev_rx };
            // 프로세스는 살아 있는데 응답이 멈추면 끝낸다 → SCM 실패 동작(재시작)이 다시 띄움
            let watchdog = taildesk_agent_core::watchdog::start(cfg.port);
            (tokio::spawn(taildesk_agent_core::run(cfg, link, shutdown)), watchdog)
        };
        #[cfg(not(feature = "core"))]
        let core = {
            // 코어 없는 시험 빌드: 헬퍼 감독만 (이벤트는 버림)
            let _ = os_version;
            let mut ev_rx = ev_rx;
            tokio::spawn(async move {
                let _keep = cmd_tx;
                tokio::select! {
                    _ = shutdown => {}
                    _ = async { while ev_rx.recv().await.is_some() {} } => {}
                }
                anyhow::Ok(())
            })
        };
        let res = core.await;
        #[cfg(feature = "core")]
        drop(watchdog);
        if let Some(s) = STOP.get() {
            let _ = s.send(true);
        }
        let _ = tokio::time::timeout(Duration::from_secs(8), sup).await;
        match res {
            Ok(Ok(())) if RESTART.load(Ordering::SeqCst) => Err(anyhow!("원격 동작으로 재시작 (SCM 이 다시 띄움)")),
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err(e),
            Err(j) => Err(anyhow!("코어 중단: {j}")),
        }
    });
    rt.shutdown_timeout(Duration::from_secs(3));
    res
}
