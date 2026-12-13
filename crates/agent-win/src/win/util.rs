//! 공용 도우미: 넓은 문자열, 핸들 소유, 레지스트리, 경로, OS 버전, 세션 정보.

use std::path::PathBuf;

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, ERROR_SUCCESS};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegGetValueW, RegOpenKeyExW, RegSetValueExW, HKEY, KEY_READ, KEY_WRITE,
    REG_DWORD, REG_EXPAND_SZ, REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE, RRF_NOEXPAND, RRF_RT_REG_DWORD,
    RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ,
};
use windows::Win32::System::RemoteDesktop::{
    ProcessIdToSessionId, WTSFreeMemory, WTSQuerySessionInformationW, WTSUserName, WTS_CURRENT_SERVER_HANDLE,
};

/// NUL 로 끝나는 UTF-16.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// NUL 까지의 UTF-16 → String.
pub fn from_wide(p: &[u16]) -> String {
    let n = p.iter().position(|&c| c == 0).unwrap_or(p.len());
    String::from_utf16_lossy(&p[..n])
}

/// NUL 로 끝나는 PWSTR → String.
pub unsafe fn pwstr_to_string(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    unsafe { p.to_string().unwrap_or_default() }
}

/// Drop 때 CloseHandle. 스레드 사이로 옮길 수 있게 Send/Sync.
pub struct OwnedHandle(pub HANDLE);
unsafe impl Send for OwnedHandle {}
unsafe impl Sync for OwnedHandle {}
impl OwnedHandle {
    pub fn raw(&self) -> HANDLE {
        self.0
    }
}
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0 .0.is_null() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// `C:\ProgramData\TailDesk`
pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("ProgramData").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    base.join("TailDesk")
}

pub fn log_dir() -> PathBuf {
    data_dir().join("logs")
}

/// `C:\Program Files\TailDesk`
pub fn install_dir() -> PathBuf {
    let base = std::env::var_os("ProgramW6432")
        .or_else(|| std::env::var_os("ProgramFiles"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));
    base.join("TailDesk")
}

pub fn current_exe() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("taildesk-agent.exe"))
}

// ---------- 레지스트리 ----------

pub struct RegKey(pub HKEY);
impl Drop for RegKey {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

pub fn reg_open(root: HKEY, sub: &str, write: bool) -> Option<RegKey> {
    let mut h = HKEY::default();
    let w = wide(sub);
    let sam = if write { KEY_READ | KEY_WRITE } else { KEY_READ };
    let r = unsafe { RegOpenKeyExW(root, PCWSTR(w.as_ptr()), None, sam, &mut h) };
    (r == ERROR_SUCCESS).then_some(RegKey(h))
}

pub fn reg_create(root: HKEY, sub: &str) -> anyhow::Result<RegKey> {
    let mut h = HKEY::default();
    let w = wide(sub);
    let r = unsafe {
        RegCreateKeyExW(root, PCWSTR(w.as_ptr()), None, PCWSTR::null(), REG_OPTION_NON_VOLATILE, KEY_READ | KEY_WRITE, None, &mut h, None)
    };
    if r != ERROR_SUCCESS {
        anyhow::bail!("RegCreateKeyExW({sub}) 실패: {}", r.0);
    }
    Ok(RegKey(h))
}

/// 문자열 값 (REG_SZ / REG_EXPAND_SZ, 확장하지 않음). 돌려주는 값: (문자열, 종류)
pub fn reg_get_string(key: &RegKey, name: &str) -> Option<(String, REG_VALUE_TYPE)> {
    let n = wide(name);
    let mut ty = REG_VALUE_TYPE::default();
    let mut len = 0u32;
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;
    let r = unsafe { RegGetValueW(key.0, PCWSTR::null(), PCWSTR(n.as_ptr()), flags, Some(&mut ty), None, Some(&mut len)) };
    if r != ERROR_SUCCESS {
        return None;
    }
    let mut buf = vec![0u16; (len as usize).div_ceil(2) + 1];
    let mut len2 = (buf.len() * 2) as u32;
    let r = unsafe {
        RegGetValueW(key.0, PCWSTR::null(), PCWSTR(n.as_ptr()), flags, Some(&mut ty), Some(buf.as_mut_ptr().cast()), Some(&mut len2))
    };
    (r == ERROR_SUCCESS).then(|| (from_wide(&buf), ty))
}

pub fn reg_get_dword(key: &RegKey, name: &str) -> Option<u32> {
    let n = wide(name);
    let mut v = 0u32;
    let mut len = 4u32;
    let r = unsafe {
        RegGetValueW(key.0, PCWSTR::null(), PCWSTR(n.as_ptr()), RRF_RT_REG_DWORD, None, Some((&mut v as *mut u32).cast()), Some(&mut len))
    };
    (r == ERROR_SUCCESS).then_some(v)
}

pub fn reg_set_string(key: &RegKey, name: &str, value: &str, expand: bool) -> anyhow::Result<()> {
    let n = wide(name);
    let v = wide(value);
    let bytes = unsafe { std::slice::from_raw_parts(v.as_ptr().cast::<u8>(), v.len() * 2) };
    let r = unsafe { RegSetValueExW(key.0, PCWSTR(n.as_ptr()), None, if expand { REG_EXPAND_SZ } else { REG_SZ }, Some(bytes)) };
    if r != ERROR_SUCCESS {
        anyhow::bail!("RegSetValueExW({name}) 실패: {}", r.0);
    }
    Ok(())
}

pub fn reg_set_dword(key: &RegKey, name: &str, value: u32) -> anyhow::Result<()> {
    let n = wide(name);
    let r = unsafe { RegSetValueExW(key.0, PCWSTR(n.as_ptr()), None, REG_DWORD, Some(&value.to_le_bytes())) };
    if r != ERROR_SUCCESS {
        anyhow::bail!("RegSetValueExW({name}) 실패: {}", r.0);
    }
    Ok(())
}

pub fn reg_delete_value(key: &RegKey, name: &str) {
    let n = wide(name);
    unsafe {
        let _ = RegDeleteValueW(key.0, PCWSTR(n.as_ptr()));
    }
}

// ---------- OS / 세션 ----------

/// 예: "Windows 11 Pro 26H2 (26300.1234)"
pub fn os_version() -> String {
    use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;
    let Some(k) = reg_open(HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows NT\CurrentVersion", false) else {
        return "Windows".into();
    };
    let mut product = reg_get_string(&k, "ProductName").map(|v| v.0).unwrap_or_else(|| "Windows".into());
    let display = reg_get_string(&k, "DisplayVersion").map(|v| v.0).unwrap_or_default();
    let build = reg_get_string(&k, "CurrentBuildNumber").map(|v| v.0).unwrap_or_default();
    let ubr = reg_get_dword(&k, "UBR");
    // 윈도우 11 도 ProductName 은 "Windows 10 …" 으로 남아 있다
    if build.parse::<u32>().unwrap_or(0) >= 22000 && product.starts_with("Windows 10") {
        product = product.replacen("Windows 10", "Windows 11", 1);
    }
    let mut s = product;
    if !display.is_empty() {
        s.push(' ');
        s.push_str(&display);
    }
    if !build.is_empty() {
        match ubr {
            Some(u) => s.push_str(&format!(" ({build}.{u})")),
            None => s.push_str(&format!(" ({build})")),
        }
    }
    s
}

pub fn current_session_id() -> u32 {
    let mut s = 0u32;
    unsafe {
        let _ = ProcessIdToSessionId(std::process::id(), &mut s);
    }
    s
}

/// 그 세션에 로그인한 사용자 이름 (없으면 빈 문자열)
pub fn session_user(session: u32) -> String {
    let mut buf = PWSTR::null();
    let mut len = 0u32;
    unsafe {
        if WTSQuerySessionInformationW(Some(WTS_CURRENT_SERVER_HANDLE), session, WTSUserName, &mut buf, &mut len).is_err() {
            return String::new();
        }
        let s = pwstr_to_string(buf);
        WTSFreeMemory(buf.0.cast());
        s
    }
}

/// 단조 증가 마이크로초 (프로세스 시작 기준)
pub fn mono_us() -> u64 {
    use std::sync::OnceLock;
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_micros() as u64
}
