//! OS 별 부분: 데이터 폴더, Edge 찾기·실행, 기본 브라우저 열기, 오류 대화상자.

use std::path::PathBuf;
use std::process::{Child, Command};

#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 앱 데이터 폴더 (윈도우: %LOCALAPPDATA%\TailDesk, 맥: ~/Library/Application Support/TailDesk 아래 client-win,
/// 그 외: ~/.local/share/taildesk-client).
pub fn data_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(d) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(d).join("TailDesk");
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(h) = std::env::var_os("HOME") {
            return PathBuf::from(h).join("Library/Application Support/TailDesk/client-win");
        }
    }
    if let Some(h) = std::env::var_os("HOME") {
        return PathBuf::from(h).join(".local/share/taildesk-client");
    }
    std::env::temp_dir().join("taildesk-client")
}

/// Edge 실행 파일 찾기: Program Files (x86) → Program Files → LOCALAPPDATA → 레지스트리 App Paths.
#[cfg(windows)]
pub fn find_edge() -> Option<PathBuf> {
    let mut cands = Vec::new();
    for var in ["ProgramFiles(x86)", "ProgramFiles", "ProgramW6432", "LOCALAPPDATA"] {
        if let Some(base) = std::env::var_os(var) {
            cands.push(PathBuf::from(base).join(r"Microsoft\Edge\Application\msedge.exe"));
        }
    }
    if let Some(p) = cands.into_iter().find(|p| p.is_file()) {
        return Some(p);
    }
    for root in ["HKLM", "HKCU"] {
        let key = format!(r"{root}\SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\msedge.exe");
        if let Some(p) = reg_default_value(&key) {
            let p = PathBuf::from(p.trim_matches('"'));
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// `reg query <key> /ve` 의 기본값 (REG_SZ).
#[cfg(windows)]
fn reg_default_value(key: &str) -> Option<String> {
    use std::os::windows::process::CommandExt;
    let out = Command::new("reg")
        .args(["query", key, "/ve"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        if let Some(pos) = line.find("REG_SZ") {
            let v = line[pos + "REG_SZ".len()..].trim();
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

/// 클라이언트 창 열기. 윈도우: Edge 앱 창(전용 프로필), 그 외: 기본 브라우저.
/// 돌려주는 Child 는 참고용 — Edge 가 이미 그 프로필로 떠 있으면 새 프로세스는 창만 넘기고 바로 끝난다.
pub fn open_window(url: &str) -> std::io::Result<Option<Child>> {
    #[cfg(windows)]
    {
        if let Some(edge) = find_edge() {
            let profile = data_dir().join("edge-profile");
            let _ = std::fs::create_dir_all(&profile);
            let child = Command::new(edge)
                .arg(format!("--app={url}"))
                .arg(format!("--user-data-dir={}", profile.display()))
                .arg("--no-first-run")
                // 최소화·가려진 창이어도 타이머·렌더러를 늦추지 않음 → 다른 앱으로 전환해도 원격 연결 유지
                .arg("--disable-background-timer-throttling")
                .arg("--disable-renderer-backgrounding")
                .arg("--disable-backgrounding-occluded-windows")
                .arg("--no-default-browser-check")
                .arg("--autoplay-policy=no-user-gesture-required")
                .arg("--disable-features=Translate,msEdgeSidebarV2,msHubApps")
                .spawn()?;
            return Ok(Some(child));
        }
        // Edge 가 없으면 기본 브라우저
        use std::os::windows::process::CommandExt;
        Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", url])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?;
        Ok(None)
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open").arg(url).spawn()?;
        Ok(None)
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        Command::new("xdg-open").arg(url).spawn()?;
        Ok(None)
    }
}

/// 사용자에게 오류 알리기 (윈도우: 메시지 상자, 그 외: stderr).
pub fn show_error(msg: &str) {
    crate::log(&format!("오류: {msg}"));
    #[cfg(windows)]
    {
        #[link(name = "user32")]
        extern "system" {
            fn MessageBoxW(hwnd: *mut core::ffi::c_void, text: *const u16, caption: *const u16, kind: u32) -> i32;
        }
        let text: Vec<u16> = msg.encode_utf16().chain(Some(0)).collect();
        let caption: Vec<u16> = "TailDesk".encode_utf16().chain(Some(0)).collect();
        // MB_OK | MB_ICONERROR
        unsafe {
            MessageBoxW(std::ptr::null_mut(), text.as_ptr(), caption.as_ptr(), 0x10);
        }
    }
}

/// `--serve-only` 를 콘솔에서 실행했을 때 그 콘솔에 출력이 보이게 (GUI 서브시스템 exe).
pub fn attach_parent_console() {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn AttachConsole(pid: u32) -> i32;
        }
        unsafe {
            AttachConsole(u32::MAX); // ATTACH_PARENT_PROCESS
        }
    }
}

// ── 클립보드 (웹 클라이언트 다리용: Edge 의 클립보드 권한 요청 없이) ──

/// 로컬 클립보드 텍스트 읽기.
pub fn clipboard_read() -> anyhow::Result<String> {
    #[cfg(windows)]
    {
        win_clip::read()
    }
    #[cfg(target_os = "macos")]
    {
        let out = Command::new("pbpaste").output()?;
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        anyhow::bail!("이 OS 에서는 지원하지 않습니다")
    }
}

/// 로컬 클립보드에 텍스트 쓰기.
pub fn clipboard_write(text: &str) -> anyhow::Result<()> {
    #[cfg(windows)]
    {
        win_clip::write(text)
    }
    #[cfg(target_os = "macos")]
    {
        use std::io::Write as _;
        let mut child = Command::new("pbcopy").stdin(std::process::Stdio::piped()).spawn()?;
        child.stdin.take().unwrap().write_all(text.as_bytes())?;
        child.wait()?;
        Ok(())
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = text;
        anyhow::bail!("이 OS 에서는 지원하지 않습니다")
    }
}

#[cfg(windows)]
mod win_clip {
    use anyhow::{anyhow, Result};
    use core::ffi::c_void;

    const CF_UNICODETEXT: u32 = 13;
    const GMEM_MOVEABLE: u32 = 0x0002;

    #[link(name = "user32")]
    extern "system" {
        fn OpenClipboard(hwnd: *mut c_void) -> i32;
        fn CloseClipboard() -> i32;
        fn EmptyClipboard() -> i32;
        fn GetClipboardData(format: u32) -> *mut c_void;
        fn SetClipboardData(format: u32, mem: *mut c_void) -> *mut c_void;
        fn IsClipboardFormatAvailable(format: u32) -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalAlloc(flags: u32, bytes: usize) -> *mut c_void;
        fn GlobalLock(mem: *mut c_void) -> *mut c_void;
        fn GlobalUnlock(mem: *mut c_void) -> i32;
        fn GlobalFree(mem: *mut c_void) -> *mut c_void;
        fn GlobalSize(mem: *mut c_void) -> usize;
    }

    /// 다른 프로그램이 잠깐 잡고 있을 수 있어 몇 번 다시 시도한다
    struct Opened;
    impl Opened {
        fn open() -> Result<Opened> {
            for _ in 0..20 {
                if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
                    return Ok(Opened);
                }
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            Err(anyhow!("클립보드를 열 수 없습니다"))
        }
    }
    impl Drop for Opened {
        fn drop(&mut self) {
            unsafe {
                CloseClipboard();
            }
        }
    }

    pub fn read() -> Result<String> {
        let _c = Opened::open()?;
        unsafe {
            if IsClipboardFormatAvailable(CF_UNICODETEXT) == 0 {
                return Ok(String::new());
            }
            let h = GetClipboardData(CF_UNICODETEXT);
            if h.is_null() {
                return Ok(String::new());
            }
            let p = GlobalLock(h) as *const u16;
            if p.is_null() {
                return Ok(String::new());
            }
            let max = GlobalSize(h) / 2;
            let mut len = 0;
            while len < max && *p.add(len) != 0 {
                len += 1;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, len));
            GlobalUnlock(h);
            Ok(s)
        }
    }

    pub fn write(text: &str) -> Result<()> {
        let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
        let _c = Opened::open()?;
        unsafe {
            EmptyClipboard();
            let h = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2);
            if h.is_null() {
                return Err(anyhow!("메모리 할당 실패"));
            }
            let p = GlobalLock(h) as *mut u16;
            if p.is_null() {
                GlobalFree(h);
                return Err(anyhow!("메모리 잠금 실패"));
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), p, wide.len());
            GlobalUnlock(h);
            if SetClipboardData(CF_UNICODETEXT, h).is_null() {
                GlobalFree(h);
                return Err(anyhow!("클립보드에 쓸 수 없습니다"));
            }
        }
        Ok(())
    }
}
