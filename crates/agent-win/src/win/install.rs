//! `install` / `uninstall` (관리자 권한).
//!
//! install: `C:\Program Files\TailDesk\` 에 taildesk-agent.exe·taildesk.exe 복사 (그 폴더의 다른 파일은 건드리지 않음),
//! 서비스 `TailDesk`(자동 시작, LocalSystem, 실패 시 재시작), 방화벽 인바운드(테일넷 대역만), 시스템 PATH,
//! `SoftwareSASGeneration=1`, 예약 작업 `TailDesk Watchdog`(SYSTEM, 2분마다 [`ensure`]), 시작.
//! 이미 설치돼 있으면 정지 → 교체 → 시작(업그레이드). 설치·제거 중에는 `ensure` 가 서비스를 건드리지 않는다.
//! uninstall: 위를 모두 되돌림.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context};
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_DISABLED, ERROR_SERVICE_DOES_NOT_EXIST, ERROR_SERVICE_EXISTS, ERROR_SERVICE_NOT_ACTIVE, LPARAM, WPARAM,
};
use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;
use windows::Win32::System::Services::{
    ChangeServiceConfig2W, ChangeServiceConfigW, CloseServiceHandle, ControlService, CreateServiceW, DeleteService, OpenSCManagerW,
    OpenServiceW, QueryServiceStatusEx, StartServiceW, SC_ACTION, SC_ACTION_RESTART, SC_HANDLE, SC_MANAGER_ALL_ACCESS,
    SC_STATUS_PROCESS_INFO, SERVICE_ALL_ACCESS, SERVICE_AUTO_START, SERVICE_CONFIG_DESCRIPTION, SERVICE_CONFIG_FAILURE_ACTIONS,
    SERVICE_CONFIG_FAILURE_ACTIONS_FLAG, SERVICE_CONTROL_STOP, SERVICE_DESCRIPTIONW, SERVICE_ERROR_NORMAL,
    SERVICE_FAILURE_ACTIONSW, SERVICE_FAILURE_ACTIONS_FLAG, SERVICE_RUNNING, SERVICE_STATUS, SERVICE_STATUS_PROCESS,
    SERVICE_STOPPED, SERVICE_WIN32_OWN_PROCESS,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, PROCESS_SYNCHRONIZE,
};
use windows::Win32::UI::WindowsAndMessaging::{SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE};

use super::service::SERVICE_NAME;
use super::util::{from_wide, install_dir, reg_create, reg_get_dword, reg_get_string, reg_open, reg_set_dword, reg_set_string, wide, OwnedHandle};

const DISPLAY_NAME: &str = "TailDesk 원격 데스크톱 에이전트";
const DESCRIPTION: &str = "Tailscale 테일넷 안에서만 쓰는 원격 데스크톱 에이전트 (포트 47800, 테일넷 주소만 허용).";
const AGENT_EXE: &str = "taildesk-agent.exe";
const CLI_EXE: &str = "taildesk.exe";
const FW_TCP: &str = "TailDesk-Agent-TCP";
const FW_UDP: &str = "TailDesk-Agent-UDP";
const TAILNET_RANGES: &str = "100.64.0.0/10,fd7a:115c:a1e0::/48";
const POLICY_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System";
const OUR_KEY: &str = r"SOFTWARE\TailDesk";
const ENV_KEY: &str = r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment";
/// shells 담당의 윈도우 클라이언트 (install 은 절대 건드리지 않고, uninstall 때만 지운다)
const CLIENT_DIR: &str = "Client";
const CLIENT_LNK: &str = r"Microsoft\Windows\Start Menu\Programs\TailDesk.lnk";
/// 감시 예약 작업 (작업 스케줄러 루트, 폴더 없이 — 제거 때 흔적이 안 남게)
const TASK_NAME: &str = "TailDesk Watchdog";
const ENSURE_EVERY_MIN: u32 = 2;
/// `ensure` 가 연속 이만큼 응답 없음을 보면 서비스 프로세스를 끝낸다 (2분 간격 → 약 6분)
const HANG_CHECKS: u32 = 3;
/// HKLM\SOFTWARE\TailDesk 값: 설치·제거가 끝나는 시각(유닉스 초). 그 전까지 `ensure` 는 쉰다.
const MAINT_VALUE: &str = "MaintenanceUntil";
/// HKLM\SOFTWARE\TailDesk 값: `ensure` 가 본 연속 응답 없음 횟수
const HANG_VALUE: &str = "WatchdogHangCount";

struct Sc(SC_HANDLE);
impl Drop for Sc {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseServiceHandle(self.0);
        }
    }
}

fn scm() -> anyhow::Result<Sc> {
    unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_ALL_ACCESS).map(Sc).context("OpenSCManagerW — 관리자 권한 필요") }
}

fn open_service(scm: &Sc) -> anyhow::Result<Option<Sc>> {
    let name = wide(SERVICE_NAME);
    match unsafe { OpenServiceW(scm.0, PCWSTR(name.as_ptr()), SERVICE_ALL_ACCESS) } {
        Ok(h) => Ok(Some(Sc(h))),
        Err(e) if e.code() == ERROR_SERVICE_DOES_NOT_EXIST.to_hresult() => Ok(None),
        Err(e) => Err(e).context("OpenServiceW"),
    }
}

fn query(svc: &Sc) -> Option<SERVICE_STATUS_PROCESS> {
    let mut buf = vec![0u8; std::mem::size_of::<SERVICE_STATUS_PROCESS>()];
    let mut need = 0u32;
    unsafe {
        QueryServiceStatusEx(svc.0, SC_STATUS_PROCESS_INFO, Some(&mut buf), &mut need).ok()?;
        Some(std::ptr::read_unaligned(buf.as_ptr() as *const SERVICE_STATUS_PROCESS))
    }
}

fn stop_service(svc: &Sc) -> anyhow::Result<()> {
    let Some(st) = query(svc) else { return Ok(()) };
    if st.dwCurrentState == SERVICE_STOPPED {
        return Ok(());
    }
    println!("· 서비스 정지 중…");
    let mut ss = SERVICE_STATUS::default();
    if let Err(e) = unsafe { ControlService(svc.0, SERVICE_CONTROL_STOP, &mut ss) } {
        if e.code() != ERROR_SERVICE_NOT_ACTIVE.to_hresult() {
            println!("  (정지 요청 실패: {e})");
        }
    }
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(20) {
        if query(svc).is_none_or(|s| s.dwCurrentState == SERVICE_STOPPED) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    // 그래도 안 멈추면 (우리) 서비스 프로세스 종료
    if let Some(s) = query(svc) {
        if s.dwProcessId != 0 {
            println!("  정지가 늦어 서비스 프로세스(pid {})를 종료합니다", s.dwProcessId);
            kill_pid(s.dwProcessId);
        }
    }
    Ok(())
}

fn kill_pid(pid: u32) {
    unsafe {
        if let Ok(h) = OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, false, pid) {
            let h = OwnedHandle(h);
            let _ = TerminateProcess(h.raw(), 1);
            let _ = WaitForSingleObject(h.raw(), 5000);
        }
    }
}

fn process_path(pid: u32) -> Option<PathBuf> {
    unsafe {
        let h = OwnedHandle(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?);
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        QueryFullProcessImageNameW(h.raw(), PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).ok()?;
        Some(PathBuf::from(from_wide(&buf[..len as usize])))
    }
}

/// 설치 폴더의 taildesk-agent.exe 로 도는 프로세스(남은 헬퍼 등)를 종료. 자기 자신은 제외.
fn kill_installed_agents(dir: &Path) -> usize {
    let target = dir.join(AGENT_EXE).to_string_lossy().to_lowercase();
    kill_matching(|name, path| name == AGENT_EXE && path == target)
}

/// `dir` 아래의 exe 로 도는 프로세스 종료 (shells 담당의 Client 앱 등). 자기 자신은 제외.
fn kill_under(dir: &Path) -> usize {
    let mut prefix = dir.to_string_lossy().to_lowercase();
    if !prefix.ends_with('\\') {
        prefix.push('\\');
    }
    kill_matching(|_, path| path.starts_with(&prefix))
}

/// (소문자 exe 이름, 소문자 전체 경로) 조건에 맞는 프로세스 종료
fn kill_matching(want: impl Fn(&str, &str) -> bool) -> usize {
    let me = std::process::id();
    let mut n = 0;
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return 0 };
        let snap = OwnedHandle(snap);
        let mut pe = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap.raw(), &mut pe).is_ok();
        while ok {
            let name = from_wide(&pe.szExeFile).to_lowercase();
            if pe.th32ProcessID != me && name.ends_with(".exe") {
                if let Some(p) = process_path(pe.th32ProcessID) {
                    if want(&name, &p.to_string_lossy().to_lowercase()) {
                        kill_pid(pe.th32ProcessID);
                        n += 1;
                    }
                }
            }
            ok = Process32NextW(snap.raw(), &mut pe).is_ok();
        }
    }
    n
}

/// 실행 중인 exe 도 이름은 바꿀 수 있다 → 막히면 옆으로 치우고 복사
fn replace_file(src: &Path, dst: &Path) -> anyhow::Result<()> {
    if same_file(src, dst) {
        return Ok(());
    }
    match std::fs::copy(src, dst) {
        Ok(_) => Ok(()),
        Err(e) => {
            let old = dst.with_extension(format!("exe.old-{}", std::process::id()));
            std::fs::rename(dst, &old).with_context(|| format!("{} 교체 실패 ({e})", dst.display()))?;
            std::fs::copy(src, dst).with_context(|| format!("{} 복사", dst.display()))?;
            Ok(())
        }
    }
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

fn cleanup_old(dir: &Path) {
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_lowercase();
            if (n.starts_with("taildesk-agent.exe.old-") || n.starts_with("taildesk.exe.old-")) && std::fs::remove_file(e.path()).is_ok() {
                println!("  이전 파일 정리: {n}");
            }
        }
    }
}

fn netsh(args: &str) -> bool {
    Command::new("netsh").raw_arg(args).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().map(|s| s.success()).unwrap_or(false)
}

fn firewall_remove() {
    for n in [FW_TCP, FW_UDP] {
        netsh(&format!("advfirewall firewall delete rule name=\"{n}\""));
    }
}

fn firewall_add(exe: &Path) -> anyhow::Result<()> {
    firewall_remove();
    let p = exe.display();
    let tcp = format!(
        "advfirewall firewall add rule name=\"{FW_TCP}\" dir=in action=allow program=\"{p}\" protocol=TCP localport={} remoteip={TAILNET_RANGES} profile=any enable=yes description=\"TailDesk (tailnet only)\"",
        taildesk_proto::DEFAULT_PORT
    );
    let udp = format!(
        "advfirewall firewall add rule name=\"{FW_UDP}\" dir=in action=allow program=\"{p}\" protocol=UDP remoteip={TAILNET_RANGES} profile=any enable=yes description=\"TailDesk WebRTC (tailnet only)\""
    );
    if !netsh(&tcp) || !netsh(&udp) {
        bail!("방화벽 규칙 추가 실패 (netsh)");
    }
    Ok(())
}

fn broadcast_env() {
    unsafe {
        let s = wide("Environment");
        let _ = SendMessageTimeoutW(HWND_BROADCAST, WM_SETTINGCHANGE, WPARAM(0), LPARAM(s.as_ptr() as isize), SMTO_ABORTIFHUNG, 3000, None);
    }
}

fn path_entries(v: &str) -> Vec<String> {
    v.split(';').filter(|s| !s.trim().is_empty()).map(|s| s.to_string()).collect()
}

fn norm(p: &str) -> String {
    p.trim().trim_end_matches('\\').to_lowercase()
}

fn path_add(dir: &Path) -> anyhow::Result<bool> {
    let k = reg_open(HKEY_LOCAL_MACHINE, ENV_KEY, true).context("시스템 환경 변수 키")?;
    let (cur, ty) = reg_get_string(&k, "Path").unwrap_or_default();
    let d = dir.to_string_lossy().to_string();
    if path_entries(&cur).iter().any(|e| norm(e) == norm(&d)) {
        return Ok(false);
    }
    let mut v = cur.trim_end_matches(';').to_string();
    if !v.is_empty() {
        v.push(';');
    }
    v.push_str(&d);
    let expand = ty != windows::Win32::System::Registry::REG_SZ;
    reg_set_string(&k, "Path", &v, expand)?;
    broadcast_env();
    Ok(true)
}

fn path_remove(dir: &Path) -> anyhow::Result<bool> {
    let Some(k) = reg_open(HKEY_LOCAL_MACHINE, ENV_KEY, true) else { return Ok(false) };
    let Some((cur, ty)) = reg_get_string(&k, "Path") else { return Ok(false) };
    let d = norm(&dir.to_string_lossy());
    let entries = path_entries(&cur);
    let kept: Vec<String> = entries.iter().filter(|e| norm(e) != d).cloned().collect();
    if kept.len() == entries.len() {
        return Ok(false);
    }
    let expand = ty != windows::Win32::System::Registry::REG_SZ;
    reg_set_string(&k, "Path", &kept.join(";"), expand)?;
    broadcast_env();
    Ok(true)
}

/// SoftwareSASGeneration: 1(서비스) 또는 3(서비스+접근성 앱)이면 그대로, 아니면 1. 원래 값은 기억해 둔다.
fn sas_policy_set() -> anyhow::Result<()> {
    let ours = reg_create(HKEY_LOCAL_MACHINE, OUR_KEY)?;
    let pol = reg_create(HKEY_LOCAL_MACHINE, POLICY_KEY)?;
    let cur = reg_get_dword(&pol, "SoftwareSASGeneration");
    if reg_get_dword(&ours, "PrevSoftwareSASGeneration").is_none() {
        reg_set_dword(&ours, "PrevSoftwareSASGeneration", cur.unwrap_or(u32::MAX))?;
    }
    if !matches!(cur, Some(1) | Some(3)) {
        reg_set_dword(&pol, "SoftwareSASGeneration", 1)?;
    }
    Ok(())
}

fn sas_policy_restore() {
    let Some(ours) = reg_open(HKEY_LOCAL_MACHINE, OUR_KEY, true) else { return };
    let Some(prev) = reg_get_dword(&ours, "PrevSoftwareSASGeneration") else { return };
    if let Some(pol) = reg_open(HKEY_LOCAL_MACHINE, POLICY_KEY, true) {
        if prev == u32::MAX {
            super::util::reg_delete_value(&pol, "SoftwareSASGeneration");
        } else {
            let _ = reg_set_dword(&pol, "SoftwareSASGeneration", prev);
        }
    }
}

fn delete_our_key() {
    unsafe {
        let _ = windows::Win32::System::Registry::RegDeleteTreeW(HKEY_LOCAL_MACHINE, w!("SOFTWARE\\TailDesk"));
    }
}

fn configure_service(svc: &Sc) -> anyhow::Result<()> {
    unsafe {
        let mut desc = wide(DESCRIPTION);
        let d = SERVICE_DESCRIPTIONW { lpDescription: PWSTR(desc.as_mut_ptr()) };
        ChangeServiceConfig2W(svc.0, SERVICE_CONFIG_DESCRIPTION, Some((&d as *const SERVICE_DESCRIPTIONW).cast()))?;
        let mut actions = [
            SC_ACTION { Type: SC_ACTION_RESTART, Delay: 2000 },
            SC_ACTION { Type: SC_ACTION_RESTART, Delay: 5000 },
            SC_ACTION { Type: SC_ACTION_RESTART, Delay: 15000 },
        ];
        let fa = SERVICE_FAILURE_ACTIONSW {
            dwResetPeriod: 86400,
            lpRebootMsg: PWSTR::null(),
            lpCommand: PWSTR::null(),
            cActions: actions.len() as u32,
            lpsaActions: actions.as_mut_ptr(),
        };
        ChangeServiceConfig2W(svc.0, SERVICE_CONFIG_FAILURE_ACTIONS, Some((&fa as *const SERVICE_FAILURE_ACTIONSW).cast()))?;
        let flag = SERVICE_FAILURE_ACTIONS_FLAG { fFailureActionsOnNonCrashFailures: true.into() };
        ChangeServiceConfig2W(svc.0, SERVICE_CONFIG_FAILURE_ACTIONS_FLAG, Some((&flag as *const SERVICE_FAILURE_ACTIONS_FLAG).cast()))?;
    }
    Ok(())
}

fn start_and_wait(svc: &Sc) -> anyhow::Result<()> {
    unsafe { StartServiceW(svc.0, None) }.context("StartServiceW")?;
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(20) {
        if let Some(s) = query(svc) {
            if s.dwCurrentState == SERVICE_RUNNING {
                println!("· 서비스 실행 중 (pid {})", s.dwProcessId);
                return Ok(());
            }
            if s.dwCurrentState == SERVICE_STOPPED && t.elapsed() > Duration::from_secs(1) {
                bail!("서비스가 바로 멈춤 (종료 코드 {}/{}) — {} 확인", s.dwWin32ExitCode, s.dwServiceSpecificExitCode, super::util::log_dir().join("agent.log").display());
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    bail!("서비스 시작 대기 시간 초과")
}

pub fn install(args: &[String]) -> anyhow::Result<()> {
    let no_start = args.iter().any(|a| a == "--no-start");
    let src_dir = super::util::current_exe().parent().map(Path::to_path_buf).unwrap_or_default();
    let dir = install_dir();
    let agent = dir.join(AGENT_EXE);
    println!("TailDesk 설치 → {}", dir.display());
    std::fs::create_dir_all(&dir).with_context(|| format!("{} 만들기 — 관리자 권한 필요", dir.display()))?;
    let _maint = Maintenance::begin();

    let scm = scm()?;
    let existing = open_service(&scm)?;
    if let Some(svc) = existing.as_ref() {
        stop_service(svc)?;
    }
    let killed = kill_installed_agents(&dir);
    if killed > 0 {
        println!("· 남은 에이전트/헬퍼 프로세스 {killed}개 종료");
    }
    cleanup_old(&dir);

    // 파일 복사
    replace_file(&super::util::current_exe(), &agent)?;
    println!("· {AGENT_EXE} 복사");
    let cli_src = src_dir.join(CLI_EXE);
    if cli_src.exists() {
        replace_file(&cli_src, &dir.join(CLI_EXE))?;
        println!("· {CLI_EXE} 복사");
    } else if !dir.join(CLI_EXE).exists() {
        println!("  ({CLI_EXE} 가 {} 에 없어 건너뜀)", src_dir.display());
    }

    // 서비스
    let bin = format!("\"{}\" service", agent.display());
    let binw = wide(&bin);
    let namew = wide(SERVICE_NAME);
    let dispw = wide(DISPLAY_NAME);
    let svc = match existing {
        Some(svc) => {
            unsafe {
                ChangeServiceConfigW(
                    svc.0,
                    SERVICE_WIN32_OWN_PROCESS,
                    SERVICE_AUTO_START,
                    SERVICE_ERROR_NORMAL,
                    PCWSTR(binw.as_ptr()),
                    PCWSTR::null(),
                    None,
                    PCWSTR::null(),
                    w!("LocalSystem"),
                    PCWSTR::null(),
                    PCWSTR(dispw.as_ptr()),
                )
                .context("ChangeServiceConfigW")?;
            }
            println!("· 서비스 설정 갱신");
            svc
        }
        None => {
            let h = unsafe {
                CreateServiceW(
                    scm.0,
                    PCWSTR(namew.as_ptr()),
                    PCWSTR(dispw.as_ptr()),
                    SERVICE_ALL_ACCESS,
                    SERVICE_WIN32_OWN_PROCESS,
                    SERVICE_AUTO_START,
                    SERVICE_ERROR_NORMAL,
                    PCWSTR(binw.as_ptr()),
                    PCWSTR::null(),
                    None,
                    PCWSTR::null(),
                    PCWSTR::null(),
                    PCWSTR::null(),
                )
            };
            let h = match h {
                Ok(h) => h,
                Err(e) if e.code() == ERROR_SERVICE_EXISTS.to_hresult() => bail!("서비스가 이미 있음(삭제 대기 중일 수 있음) — 잠시 뒤 다시"),
                Err(e) => return Err(e).context("CreateServiceW"),
            };
            println!("· 서비스 생성: {SERVICE_NAME} ({DISPLAY_NAME})");
            Sc(h)
        }
    };
    configure_service(&svc)?;
    println!("· 실패 시 재시작 설정 (2s/5s/15s)");

    firewall_add(&agent)?;
    println!("· 방화벽 인바운드 규칙 ({FW_TCP} {}, {FW_UDP}) — 원격 {TAILNET_RANGES}", taildesk_proto::DEFAULT_PORT);
    if path_add(&dir)? {
        println!("· 시스템 PATH 에 추가");
    }
    sas_policy_set()?;
    println!("· SoftwareSASGeneration 정책 (Ctrl+Alt+Del)");
    std::fs::create_dir_all(super::util::log_dir()).ok();
    // --no-start 면 감시 작업도 꺼 둔다 (안 그러면 2분 안에 감시가 서비스를 시작함)
    match task_install(&agent, !no_start) {
        Ok(()) if no_start => println!("· 감시 작업 '{TASK_NAME}' 등록 (꺼 둠: --no-start)"),
        Ok(()) => println!("· 감시 작업 '{TASK_NAME}' ({ENSURE_EVERY_MIN}분마다: 멈춰 있으면 시작, 응답이 없으면 재시작)"),
        Err(e) => println!("  감시 작업 등록 실패 (서비스 자체 재시작은 그대로 동작): {e:#}"),
    }

    if no_start {
        println!("완료 (--no-start: 시작 안 함)");
        return Ok(());
    }
    start_and_wait(&svc)?;
    println!("완료. 로그: {}", super::util::log_dir().join("agent.log").display());
    Ok(())
}

pub fn uninstall(_args: &[String]) -> anyhow::Result<()> {
    let dir = install_dir();
    println!("TailDesk 제거");
    let _maint = Maintenance::begin();
    if task_remove() {
        println!("· 감시 작업 '{TASK_NAME}' 삭제");
    }
    let scm = scm()?;
    if let Some(svc) = open_service(&scm)? {
        stop_service(&svc)?;
        unsafe { DeleteService(svc.0) }.context("DeleteService")?;
        println!("· 서비스 삭제");
    }
    let killed = kill_installed_agents(&dir);
    if killed > 0 {
        println!("· 남은 프로세스 {killed}개 종료");
    }
    firewall_remove();
    println!("· 방화벽 규칙 삭제");
    if path_remove(&dir)? {
        println!("· 시스템 PATH 에서 제거");
    }
    sas_policy_restore();
    delete_our_key();
    println!("· SoftwareSASGeneration 원래 값으로");

    // 설치 폴더 바로 아래 파일: 우리 것(에이전트·CLI)만 지운다. 모르는 파일은 그대로 둔다.
    let me = super::util::current_exe();
    let mut self_delete = false;
    for n in [AGENT_EXE, CLI_EXE] {
        let p = dir.join(n);
        if !p.exists() {
            continue;
        }
        if same_file(&p, &me) {
            self_delete = true;
            continue;
        }
        match std::fs::remove_file(&p) {
            Ok(()) => println!("· {n} 삭제"),
            Err(e) => println!("  {n} 삭제 실패: {e}"),
        }
    }
    cleanup_old(&dir);
    // 윈도우 클라이언트 (Client\ 하위 폴더 + 시작 메뉴 바로가기). 실행 중이면 먼저 종료.
    let client = dir.join(CLIENT_DIR);
    if client.exists() {
        let n = kill_under(&client);
        if n > 0 {
            println!("· 실행 중인 클라이언트 {n}개 종료");
        }
        let mut ok = false;
        for _ in 0..10 {
            if std::fs::remove_dir_all(&client).is_ok() {
                ok = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(300));
        }
        if ok {
            println!("· {} 삭제", client.display());
        } else {
            println!("  {} 삭제 실패 (사용 중?)", client.display());
        }
    }
    let programdata = std::env::var_os("ProgramData").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    let lnk = programdata.join(CLIENT_LNK);
    if lnk.exists() {
        match std::fs::remove_file(&lnk) {
            Ok(()) => println!("· 시작 메뉴 바로가기 삭제"),
            Err(e) => println!("  바로가기 삭제 실패: {e}"),
        }
    }
    let _ = std::fs::remove_dir_all(super::util::data_dir());
    if self_delete {
        // 실행 중인 자신은 끝난 뒤 지운다 (폴더는 비었을 때만 삭제)
        let cmd = format!(
            "/c ping -n 3 127.0.0.1 >nul & del /f /q \"{}\" & rmdir \"{}\"",
            dir.join(AGENT_EXE).display(),
            dir.display()
        );
        let _ = Command::new("cmd.exe").raw_arg(cmd).creation_flags(0x0800_0000 | 0x0000_0008).spawn();
        println!("· {AGENT_EXE} 는 종료 후 삭제");
    } else if std::fs::remove_dir(&dir).is_ok() {
        println!("· {} 삭제", dir.display());
    }
    println!("완료");
    Ok(())
}


// ───────────── 감시 (예약 작업 + ensure) ─────────────

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// 설치·제거 중 표시 (최대 10분). 살아 있는 동안 [`ensure`] 가 서비스를 건드리지 않는다.
struct Maintenance;

impl Maintenance {
    fn begin() -> Self {
        if let Ok(k) = reg_create(HKEY_LOCAL_MACHINE, OUR_KEY) {
            let _ = reg_set_dword(&k, MAINT_VALUE, (unix_now() + 600) as u32);
        }
        Maintenance
    }
}

impl Drop for Maintenance {
    fn drop(&mut self) {
        if let Some(k) = reg_open(HKEY_LOCAL_MACHINE, OUR_KEY, true) {
            super::util::reg_delete_value(&k, MAINT_VALUE);
        }
    }
}

fn maintenance_active() -> bool {
    reg_open(HKEY_LOCAL_MACHINE, OUR_KEY, false)
        .and_then(|k| reg_get_dword(&k, MAINT_VALUE))
        .is_some_and(|until| u64::from(until) > unix_now())
}

fn hang_count() -> u32 {
    reg_open(HKEY_LOCAL_MACHINE, OUR_KEY, false).and_then(|k| reg_get_dword(&k, HANG_VALUE)).unwrap_or(0)
}

fn set_hang_count(n: u32) {
    if let Ok(k) = reg_create(HKEY_LOCAL_MACHINE, OUR_KEY) {
        let _ = reg_set_dword(&k, HANG_VALUE, n);
    }
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// 작업 스케줄러 XML: SYSTEM, 2분마다 `ensure`, 배터리·유휴 조건 없음, 1분 제한, 겹치면 건너뜀.
fn task_xml(agent: &Path, enabled: bool) -> String {
    let cmd = xml_escape(&agent.display().to_string());
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Author>TailDesk</Author>
    <Description>TailDesk 에이전트 서비스가 멈춰 있으면 시작하고, 응답이 없으면 다시 시작합니다 ({ENSURE_EVERY_MIN}분마다).</Description>
  </RegistrationInfo>
  <Triggers>
    <TimeTrigger>
      <Repetition>
        <Interval>PT{ENSURE_EVERY_MIN}M</Interval>
        <StopAtDurationEnd>false</StopAtDurationEnd>
      </Repetition>
      <StartBoundary>2020-01-01T00:00:00</StartBoundary>
      <Enabled>true</Enabled>
    </TimeTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>S-1-5-18</UserId>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
      <RestartOnIdle>false</RestartOnIdle>
    </IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>{enabled}</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT1M</ExecutionTimeLimit>
    <Priority>7</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>"{cmd}"</Command>
      <Arguments>ensure</Arguments>
    </Exec>
  </Actions>
</Task>
"#
    )
}

/// 감시 예약 작업 등록(있으면 덮어씀). schtasks 는 UTF-16 XML 을 받는다.
fn task_install(agent: &Path, enabled: bool) -> anyhow::Result<()> {
    let path = std::env::temp_dir().join(format!("taildesk-watchdog-{}.xml", std::process::id()));
    let mut bytes = vec![0xFF, 0xFE];
    for u in task_xml(agent, enabled).encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    std::fs::write(&path, bytes).with_context(|| format!("{} 쓰기", path.display()))?;
    let out = Command::new("schtasks.exe").args(["/Create", "/TN", TASK_NAME, "/XML"]).arg(&path).arg("/F").output();
    let _ = std::fs::remove_file(&path);
    let out = out.context("schtasks 실행")?;
    if !out.status.success() {
        bail!("schtasks /Create 실패 (코드 {:?})", out.status.code());
    }
    Ok(())
}

/// 감시 예약 작업 삭제. 지웠으면 true.
fn task_remove() -> bool {
    Command::new("schtasks.exe")
        .args(["/Delete", "/TN", TASK_NAME, "/F"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// 서비스 코어가 루프백 HTTP 에 답하는지 (코어 없는 시험 빌드는 늘 true)
fn agent_alive() -> bool {
    #[cfg(feature = "core")]
    {
        taildesk_agent_core::watchdog::alive(taildesk_proto::DEFAULT_PORT, Duration::from_secs(10))
    }
    #[cfg(not(feature = "core"))]
    {
        true
    }
}

/// `ensure` — 예약 작업 `TailDesk Watchdog` 이 SYSTEM 으로 2분마다 실행 (창 없음, 세션 0).
/// - 서비스가 멈춰 있으면 시작한다 ('사용 안 함'으로 바꿔 둔 경우는 그대로 둔다).
/// - 돌고 있는데 `/api/info` 가 [`HANG_CHECKS`] 번 연속(약 6분) 응답이 없으면 서비스 프로세스를 끝낸다
///   → SCM 실패 동작이 다시 띄운다. (프로세스 안 자기 감시까지 통째로 멈춘 경우 대비)
/// - 설치·제거 중이거나 서비스가 없으면 아무것도 안 한다. 평소에는 로그도 남기지 않는다.
pub fn ensure(_args: &[String]) -> anyhow::Result<()> {
    if maintenance_active() {
        return Ok(());
    }
    let scm = scm()?;
    let Some(svc) = open_service(&scm)? else { return Ok(()) };
    let Some(st) = query(&svc) else { return Ok(()) };
    if st.dwCurrentState == SERVICE_STOPPED {
        set_hang_count(0);
        return match unsafe { StartServiceW(svc.0, None) } {
            Ok(()) => {
                tracing::warn!("감시: 서비스가 멈춰 있어 다시 시작 (마지막 종료 코드 {}/{})", st.dwWin32ExitCode, st.dwServiceSpecificExitCode);
                Ok(())
            }
            Err(e) if e.code() == ERROR_SERVICE_DISABLED.to_hresult() || e.code() == ERROR_SERVICE_ALREADY_RUNNING.to_hresult() => Ok(()),
            Err(e) => Err(e).context("StartServiceW"),
        };
    }
    if st.dwCurrentState != SERVICE_RUNNING {
        return Ok(()); // 시작·정지 진행 중
    }
    if agent_alive() {
        if hang_count() != 0 {
            tracing::info!("감시: 서비스 응답 회복");
            set_hang_count(0);
        }
        return Ok(());
    }
    let n = hang_count() + 1;
    if n < HANG_CHECKS {
        tracing::warn!("감시: 서비스 응답 없음 ({n}/{HANG_CHECKS})");
        set_hang_count(n);
        return Ok(());
    }
    set_hang_count(0);
    tracing::error!(
        "감시: 서비스가 약 {}분 응답이 없어 프로세스(pid {})를 끝냄 → SCM 이 다시 시작",
        ENSURE_EVERY_MIN * HANG_CHECKS,
        st.dwProcessId
    );
    if st.dwProcessId != 0 {
        kill_pid(st.dwProcessId);
    }
    Ok(())
}
