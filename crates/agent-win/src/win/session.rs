//! 세션 관련: 콘솔 세션에 SYSTEM 프로세스 띄우기, Ctrl+Alt+Del(SendSAS), 콘솔 사용자 폴더(다운로드·홈 등),
//! 콘솔 사용자 권한으로 창 없이 실행.

use std::path::Path;

use anyhow::{bail, Context};
use windows::core::{s, w, GUID, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::Security::{
    DuplicateTokenEx, SecurityIdentification, SetTokenInformation, TokenPrimary, TokenSessionId, TOKEN_ADJUST_DEFAULT,
    TOKEN_ADJUST_SESSIONID, TOKEN_ALL_ACCESS, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_QUERY,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::RemoteDesktop::{WTSGetActiveConsoleSessionId, WTSQueryUserToken};
use windows::Win32::System::Threading::{
    CreateProcessAsUserW, GetCurrentProcess, GetExitCodeProcess, OpenProcessToken, ResumeThread, TerminateProcess,
    WaitForSingleObject, CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION, STARTUPINFOW,
};
use windows::Win32::UI::Shell::{FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Profile, SHGetKnownFolderPath, KF_FLAG_DEFAULT};

use super::util::{wide, OwnedHandle};

/// 콘솔(물리 화면) 세션 번호. 전환 중이면 None.
pub fn console_session() -> Option<u32> {
    let s = unsafe { WTSGetActiveConsoleSessionId() };
    (s != 0xFFFF_FFFF).then_some(s)
}

/// 띄운 프로세스. Drop 하면 핸들만 닫힌다(프로세스는 job 이 정리).
pub struct Child {
    pub pid: u32,
    pub process: OwnedHandle,
    /// KILL_ON_JOB_CLOSE job (이 핸들이 닫히면 = 서비스가 죽으면 헬퍼도 죽음)
    _job: Option<OwnedHandle>,
}

impl Child {
    pub fn is_running(&self) -> bool {
        unsafe { WaitForSingleObject(self.process.raw(), 0) != WAIT_OBJECT_0 }
    }
    pub fn exit_code(&self) -> Option<u32> {
        let mut c = 0u32;
        unsafe { GetExitCodeProcess(self.process.raw(), &mut c).ok().map(|_| c) }
    }
    pub fn kill(&self) {
        unsafe {
            let _ = TerminateProcess(self.process.raw(), 1);
            let _ = WaitForSingleObject(self.process.raw(), 2000);
        }
    }
    /// 종료를 ms 만큼 기다림. 끝났으면 true.
    pub fn wait(&self, ms: u32) -> bool {
        unsafe { WaitForSingleObject(self.process.raw(), ms) == WAIT_OBJECT_0 }
    }
}

fn kill_on_close_job() -> Option<OwnedHandle> {
    unsafe {
        let job = CreateJobObjectW(None, PCWSTR::null()).ok()?;
        let job = OwnedHandle(job);
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            job.raw(),
            JobObjectExtendedLimitInformation,
            (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
        .ok()?;
        Some(job)
    }
}

/// 자기(SYSTEM) 토큰을 복제해 세션 번호만 바꿔서 `exe args` 를 그 세션의 winsta0\default 에 띄운다.
/// 호출자는 LocalSystem 이어야 한다 (SE_TCB_NAME).
pub fn spawn_in_session(session: u32, exe: &Path, args: &str) -> anyhow::Result<Child> {
    unsafe {
        let mut tok = HANDLE::default();
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_DEFAULT | TOKEN_ADJUST_SESSIONID,
            &mut tok,
        )
        .context("OpenProcessToken")?;
        let tok = OwnedHandle(tok);
        let mut dup = HANDLE::default();
        DuplicateTokenEx(tok.raw(), TOKEN_ALL_ACCESS, None, SecurityIdentification, TokenPrimary, &mut dup)
            .context("DuplicateTokenEx")?;
        let dup = OwnedHandle(dup);
        let sid = session;
        SetTokenInformation(dup.raw(), TokenSessionId, (&sid as *const u32).cast(), 4)
            .context("SetTokenInformation(TokenSessionId) — SYSTEM 권한 필요")?;

        let mut desktop = wide(r"winsta0\default");
        let si = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            lpDesktop: PWSTR(desktop.as_mut_ptr()),
            ..Default::default()
        };
        let mut pi = PROCESS_INFORMATION::default();
        let exe_s = exe.to_string_lossy().to_string();
        let mut cmd = wide(&format!("\"{exe_s}\" {args}"));
        let app = wide(&exe_s);
        let cwd = exe.parent().map(|p| wide(&p.to_string_lossy())).unwrap_or_else(|| wide(r"C:\"));
        CreateProcessAsUserW(
            Some(dup.raw()),
            PCWSTR(app.as_ptr()),
            Some(PWSTR(cmd.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_NO_WINDOW | CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT,
            None,
            PCWSTR(cwd.as_ptr()),
            &si,
            &mut pi,
        )
        .context("CreateProcessAsUserW")?;
        let process = OwnedHandle(pi.hProcess);
        let thread = OwnedHandle(pi.hThread);
        let job = kill_on_close_job();
        let job = match job {
            Some(j) => match AssignProcessToJobObject(j.raw(), process.raw()) {
                Ok(()) => Some(j),
                Err(e) => {
                    tracing::warn!("헬퍼를 job 에 넣지 못함(무시): {e}");
                    None
                }
            },
            None => None,
        };
        ResumeThread(thread.raw());
        Ok(Child { pid: pi.dwProcessId, process, _job: job })
    }
}

/// 콘솔 세션 사용자 권한으로 프로그램 실행 (개발 시험용: 메모장 등). 돌려주는 값: pid.
/// 호출자는 LocalSystem 이어야 한다. job 에 넣지 않는다(호출자가 직접 정리).
pub fn spawn_as_console_user(cmdline: &str) -> anyhow::Result<u32> {
    use windows::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
    let session = console_session().context("콘솔 세션 없음")?;
    unsafe {
        let mut tok = HANDLE::default();
        WTSQueryUserToken(session, &mut tok).context("WTSQueryUserToken — 로그인한 사용자 없음?")?;
        let tok = OwnedHandle(tok);
        let mut env: *mut core::ffi::c_void = std::ptr::null_mut();
        let _ = CreateEnvironmentBlock(&mut env, Some(tok.raw()), false);
        let mut desktop = wide(r"winsta0\default");
        let si = STARTUPINFOW { cb: std::mem::size_of::<STARTUPINFOW>() as u32, lpDesktop: PWSTR(desktop.as_mut_ptr()), ..Default::default() };
        let mut pi = PROCESS_INFORMATION::default();
        let mut cmd = wide(cmdline);
        let r = CreateProcessAsUserW(
            Some(tok.raw()),
            PCWSTR::null(),
            Some(PWSTR(cmd.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_UNICODE_ENVIRONMENT,
            if env.is_null() { None } else { Some(env as *const _) },
            PCWSTR::null(),
            &si,
            &mut pi,
        );
        if !env.is_null() {
            let _ = DestroyEnvironmentBlock(env);
        }
        r.context("CreateProcessAsUserW(사용자)")?;
        let _p = OwnedHandle(pi.hProcess);
        let _t = OwnedHandle(pi.hThread);
        Ok(pi.dwProcessId)
    }
}

/// Ctrl+Alt+Del. 서비스(LocalSystem)에서 불러야 하고 SoftwareSASGeneration 정책(1 또는 3)이 필요.
pub fn send_sas() -> anyhow::Result<()> {
    unsafe {
        let lib = LoadLibraryW(w!("sas.dll")).context("sas.dll 로드")?;
        let Some(f) = GetProcAddress(lib, s!("SendSAS")) else {
            bail!("SendSAS 없음");
        };
        let f: extern "system" fn(i32) = std::mem::transmute(f);
        f(0); // AsUser = FALSE
    }
    Ok(())
}

const PUBLIC_DOWNLOADS: &str = r"C:\Users\Public\Downloads";

/// 콘솔 세션 사용자의 다운로드 폴더. 로그인한 사용자가 없으면 공용 다운로드.
pub fn console_download_dir() -> String {
    let Some(session) = console_session() else { return PUBLIC_DOWNLOADS.into() };
    unsafe {
        let mut tok = HANDLE::default();
        if WTSQueryUserToken(session, &mut tok).is_err() {
            return PUBLIC_DOWNLOADS.into();
        }
        let tok = OwnedHandle(tok);
        known_downloads(Some(tok.raw())).unwrap_or_else(|| PUBLIC_DOWNLOADS.into())
    }
}

/// 현재 사용자(토큰 None) 또는 주어진 토큰 사용자의 다운로드 폴더
pub fn known_downloads(token: Option<HANDLE>) -> Option<String> {
    known_folder(&FOLDERID_Downloads, token)
}

fn known_folder(id: &GUID, token: Option<HANDLE>) -> Option<String> {
    unsafe {
        let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, token).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.filter(|s| !s.is_empty())
    }
}

/// 현재 사용자(토큰 None) 또는 주어진 토큰 사용자의 홈·바탕 화면·문서·다운로드
pub fn user_dirs_for(token: Option<HANDLE>, user: String) -> Option<taildesk_proto::UserDirs> {
    let home = known_folder(&FOLDERID_Profile, token)?;
    let get = |id: &GUID| known_folder(id, token).unwrap_or_default();
    Some(taildesk_proto::UserDirs { user, home, desktop: get(&FOLDERID_Desktop), documents: get(&FOLDERID_Documents), downloads: get(&FOLDERID_Downloads) })
}

/// 세션에 로그인한 사용자 이름
fn session_user(session: u32) -> String {
    use windows::Win32::System::RemoteDesktop::{WTSFreeMemory, WTSQuerySessionInformationW, WTSUserName, WTS_CURRENT_SERVER_HANDLE};
    unsafe {
        let mut buf = PWSTR::null();
        let mut n = 0u32;
        if WTSQuerySessionInformationW(Some(WTS_CURRENT_SERVER_HANDLE), session, WTSUserName, &mut buf, &mut n).is_err() || buf.is_null() {
            return String::new();
        }
        let s = buf.to_string().unwrap_or_default();
        WTSFreeMemory(buf.0 as *mut _);
        s
    }
}

/// 콘솔 사용자의 폴더들. 로그인한 사용자가 없으면 None.
pub fn console_user_dirs() -> Option<taildesk_proto::UserDirs> {
    let session = console_session()?;
    unsafe {
        let mut tok = HANDLE::default();
        WTSQueryUserToken(session, &mut tok).ok()?;
        let tok = OwnedHandle(tok);
        user_dirs_for(Some(tok.raw()), session_user(session))
    }
}

/// 콘솔 사용자 토큰으로 이 exe 를 **창 없이** 실행 (휴지통·화면 잠그기용). job 에 넣어 서비스와 함께 정리된다.
/// 호출자는 LocalSystem 이어야 한다.
pub fn spawn_console_user_hidden(exe: &Path, args: &str) -> anyhow::Result<Child> {
    use windows::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
    let session = console_session().context("콘솔 세션 없음")?;
    unsafe {
        let mut tok = HANDLE::default();
        WTSQueryUserToken(session, &mut tok).context("WTSQueryUserToken — 로그인한 사용자 없음")?;
        let tok = OwnedHandle(tok);
        let mut env: *mut core::ffi::c_void = std::ptr::null_mut();
        let _ = CreateEnvironmentBlock(&mut env, Some(tok.raw()), false);
        let mut desktop = wide(r"winsta0\default");
        let si = STARTUPINFOW { cb: std::mem::size_of::<STARTUPINFOW>() as u32, lpDesktop: PWSTR(desktop.as_mut_ptr()), ..Default::default() };
        let mut pi = PROCESS_INFORMATION::default();
        let exe_s = exe.to_string_lossy().to_string();
        let mut cmd = wide(&format!("\"{exe_s}\" {args}"));
        let app = wide(&exe_s);
        let cwd = exe.parent().map(|p| wide(&p.to_string_lossy())).unwrap_or_else(|| wide(r"C:\"));
        let r = CreateProcessAsUserW(
            Some(tok.raw()),
            PCWSTR(app.as_ptr()),
            Some(PWSTR(cmd.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_NO_WINDOW | CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT,
            if env.is_null() { None } else { Some(env as *const _) },
            PCWSTR(cwd.as_ptr()),
            &si,
            &mut pi,
        );
        if !env.is_null() {
            let _ = DestroyEnvironmentBlock(env);
        }
        r.context("CreateProcessAsUserW(사용자, 창 없음)")?;
        let process = OwnedHandle(pi.hProcess);
        let thread = OwnedHandle(pi.hThread);
        let job = kill_on_close_job().filter(|j| AssignProcessToJobObject(j.raw(), process.raw()).is_ok());
        ResumeThread(thread.raw());
        Ok(Child { pid: pi.dwProcessId, process, _job: job })
    }
}
