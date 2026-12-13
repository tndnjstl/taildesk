//! 입력 데스크톱 따라가기 (Default / Winlogon / Screen-saver).
//!
//! 캡처·입력 스레드는 각자 [`DeskTracker`] 를 갖고, 주기적으로 `OpenInputDesktop` 이름을 보고
//! 바뀌었으면 `SetThreadDesktop` 으로 옮겨 탄다. (창·훅이 있는 스레드는 옮길 수 없으므로
//! 배너·클립보드 창은 별도 UI 스레드가 맡는다.)

use std::time::{Duration, Instant};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, GetThreadDesktop, GetUserObjectInformationW, OpenInputDesktop, SetThreadDesktop, DESKTOP_ACCESS_FLAGS,
    DESKTOP_CONTROL_FLAGS, HDESK, UOI_NAME,
};
use windows::Win32::System::Threading::GetCurrentThreadId;

use crate::win::util::from_wide;

const GENERIC_ALL: u32 = 0x1000_0000;
const MAXIMUM_ALLOWED: u32 = 0x0200_0000;

pub fn desktop_name(h: HDESK) -> String {
    let mut buf = [0u16; 128];
    let mut need = 0u32;
    unsafe {
        if GetUserObjectInformationW(HANDLE(h.0), UOI_NAME, Some(buf.as_mut_ptr().cast()), (buf.len() * 2) as u32, Some(&mut need)).is_err() {
            return String::new();
        }
    }
    from_wide(&buf)
}

/// 지금 입력을 받는 데스크톱 이름 (열 수 없으면 None — 보통 전환 중)
pub fn input_desktop_name() -> Option<String> {
    let h = open_input()?;
    let n = desktop_name(h);
    unsafe {
        let _ = CloseDesktop(h);
    }
    Some(n)
}

fn open_input() -> Option<HDESK> {
    unsafe {
        OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_ACCESS_FLAGS(GENERIC_ALL))
            .or_else(|_| OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_ACCESS_FLAGS(MAXIMUM_ALLOWED)))
            .ok()
    }
}

/// 프로토콜용 이름: "default" | "winlogon" | "screensaver" | 그 외 소문자
pub fn proto_name(name: &str) -> String {
    match name.to_ascii_lowercase().as_str() {
        "screen-saver" => "screensaver".into(),
        "" => "unknown".into(),
        n => n.into(),
    }
}

pub struct DeskTracker {
    current: Option<HDESK>,
    name: String,
    last_check: Option<Instant>,
}

// HDESK 는 이 스레드에서만 쓴다
unsafe impl Send for DeskTracker {}

impl DeskTracker {
    pub fn new() -> Self {
        let name = unsafe { GetThreadDesktop(GetCurrentThreadId()).map(desktop_name).unwrap_or_default() };
        DeskTracker { current: None, name, last_check: None }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// `every` 가 지났을 때만 확인. 바뀌어서 옮겨 탔으면 true.
    pub fn check_every(&mut self, every: Duration) -> bool {
        self.check_every_with(every, || {})
    }

    /// `before` 는 실제로 옮기기 직전에 불린다 (DXGI 등 데스크톱에 묶인 자원을 먼저 내려놓기).
    pub fn check_every_with(&mut self, every: Duration, before: impl FnOnce()) -> bool {
        if self.last_check.is_some_and(|t| t.elapsed() < every) {
            return false;
        }
        self.check_with(before)
    }

    /// 입력 데스크톱을 확인하고 다르면 이 스레드를 옮긴다. 옮겼으면 true.
    pub fn check(&mut self) -> bool {
        self.check_with(|| {})
    }

    pub fn check_with(&mut self, before: impl FnOnce()) -> bool {
        self.last_check = Some(Instant::now());
        let Some(h) = open_input() else { return false };
        let name = desktop_name(h);
        if self.current.is_some() && name == self.name {
            unsafe {
                let _ = CloseDesktop(h);
            }
            return false;
        }
        before();
        unsafe {
            if let Err(e) = SetThreadDesktop(h) {
                tracing::warn!("SetThreadDesktop({name}) 실패: {e}");
                let _ = CloseDesktop(h);
                return false;
            }
            if let Some(old) = self.current.replace(h) {
                let _ = CloseDesktop(old);
            }
        }
        let changed = name != self.name;
        if changed {
            tracing::info!("입력 데스크톱 전환: {} → {}", self.name, name);
        }
        self.name = name;
        // 처음 붙을 때(이름이 같아도) 호출자가 자원을 다시 만들 수 있게 true
        true
    }
}

impl Drop for DeskTracker {
    fn drop(&mut self) {
        // 스레드가 끝날 때만 Drop 되므로 지금 데스크톱 핸들은 그냥 둔다(스레드 종료 시 해제)
        self.current = None;
    }
}
