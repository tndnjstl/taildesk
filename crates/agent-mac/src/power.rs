//! 화면 깨우기·화면 절전 막기 (IOKit 전원 관리).
//!
//! 모니터가 절전이면 `CGGetActiveDisplayList` 가 그 화면을 빼고 ScreenCaptureKit 도 찍지 못한다.
//! (2026-12-14 맥미니: 화면 절전 중에 에이전트가 다시 뜨자 화면 0개로 잡혀 "화면이 없음"만 되풀이)
//! → 시청자가 붙거나 스크린샷을 찍을 때 화면을 깨우고, 송출하는 동안은 화면 절전을 막는다
//!   (macOS 화면 공유·크롬 원격 데스크톱과 같은 동작). 잠금은 풀지 않는다 — 잠금 화면이 보일 뿐.

use std::ffi::c_void;
use std::sync::atomic::Ordering;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2_core_graphics::{CGDirectDisplayID, CGDisplayIsAsleep, CGGetOnlineDisplayList};
use objc2_foundation::NSString;

use crate::displays::Display;
use crate::shared::Shared;

type CFStringRef = *const c_void;
type IOPMAssertionID = u32;

/// kIOPMUserActiveLocal — 사용자가 이 기기 앞에 있음 (화면을 켠다)
const USER_ACTIVE_LOCAL: u32 = 0;
/// kIOPMAssertionLevelOn
const ASSERTION_LEVEL_ON: u32 = 255;
/// kIOPMAssertionTypePreventUserIdleDisplaySleep
const PREVENT_DISPLAY_SLEEP: &str = "PreventUserIdleDisplaySleep";
/// 깨운 뒤 화면이 다 밝아질 때까지
const WAKE_SETTLE: Duration = Duration::from_millis(700);

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOPMAssertionCreateWithName(ty: CFStringRef, level: u32, name: CFStringRef, id: *mut IOPMAssertionID) -> i32;
    fn IOPMAssertionRelease(id: IOPMAssertionID) -> i32;
    fn IOPMAssertionDeclareUserActivity(name: CFStringRef, user_type: u32, id: *mut IOPMAssertionID) -> i32;
}

fn cf(s: &Retained<NSString>) -> CFStringRef {
    // NSString 과 CFString 은 같은 객체 (toll-free bridged)
    Retained::as_ptr(s) as CFStringRef
}

/// 연결된(절전 포함) 화면 중 절전인 것이 있거나, 활성 화면이 하나도 없음
pub fn display_asleep() -> bool {
    let mut ids = [0 as CGDirectDisplayID; 16];
    let mut n: u32 = 0;
    let err = unsafe { CGGetOnlineDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut n) };
    if err.0 != 0 || n == 0 {
        // 모니터가 아예 없음 (헤드리스) — 깨워도 소용없지만 시도는 해 본다
        return true;
    }
    ids[..n as usize].iter().any(|&d| CGDisplayIsAsleep(d))
}

/// "사용자 활동"을 알려 화면을 켠다 (절전·화면 보호기 해제, 화면 절전 타이머 처음부터).
/// 같은 id 를 다시 넘겨 이어서 알린다 — 이 활동 표시는 화면 절전 시간이 지나면 시스템이 알아서 거둔다.
pub fn wake(reason: &str) {
    static ACTIVITY: Mutex<IOPMAssertionID> = Mutex::new(0);
    let was_asleep = display_asleep();
    let name = NSString::from_str(&format!("TailDesk: {reason}"));
    let mut id = ACTIVITY.lock().unwrap();
    let r = unsafe { IOPMAssertionDeclareUserActivity(cf(&name), USER_ACTIVE_LOCAL, &mut *id) };
    if r != 0 {
        tracing::warn!("화면 깨우기 실패 (IOKit {r:#x})");
    } else if was_asleep {
        tracing::info!("화면 절전 → 깨움 ({reason})");
    }
}

/// 송출할 화면이 깨어 있으면 그대로 돌려준다. 절전이거나 화면 목록이 비었으면 깨우고 `timeout` 까지 기다린다
/// (활성 화면 목록엔 깨어 있는 화면만 들어온다). 목록이 바뀌었으면 공유 상태를 고치고 코어에 알린다.
pub fn ensure_awake(shared: &Shared, reason: &str, timeout: Duration) -> Option<Display> {
    if let Some(d) = shared.current_display() {
        if !CGDisplayIsAsleep(d.cg) {
            return Some(d);
        }
    }
    wake(reason);
    let start = Instant::now();
    loop {
        let list = crate::displays::enumerate();
        if !list.is_empty() {
            if *shared.displays.read().unwrap() != list {
                tracing::info!("화면 깨어남: {}개 ({} ms)", list.len(), start.elapsed().as_millis());
                let n = list.len() as u32;
                *shared.displays.write().unwrap() = list;
                if shared.current.load(Ordering::Relaxed) >= n {
                    shared.current.store(0, Ordering::Relaxed);
                }
                shared.send_displays();
            }
            if shared.current_display().is_some_and(|d| !CGDisplayIsAsleep(d.cg)) {
                // 깨어난 직후엔 화면이 서서히 밝아진다 → 어두운 첫 장을 피하려고 잠깐 기다린다
                std::thread::sleep(WAKE_SETTLE);
                return shared.current_display();
            }
        }
        if start.elapsed() >= timeout {
            // 깨우지 못함 — 예전 목록이라도 있으면 그걸로 시도
            return shared.current_display();
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

/// 송출하는 동안 화면 절전을 막는 표시. `hold(false)` 나 drop 때 푼다.
#[derive(Default)]
pub struct KeepDisplayOn {
    id: Option<IOPMAssertionID>,
}

impl KeepDisplayOn {
    pub fn hold(&mut self, on: bool) {
        match (on, self.id) {
            (true, None) => {
                let ty = NSString::from_str(PREVENT_DISPLAY_SLEEP);
                let name = NSString::from_str("TailDesk: 원격 시청 중");
                let mut id: IOPMAssertionID = 0;
                let r = unsafe { IOPMAssertionCreateWithName(cf(&ty), ASSERTION_LEVEL_ON, cf(&name), &mut id) };
                if r == 0 {
                    tracing::debug!("화면 절전 막음 (assertion {id})");
                    self.id = Some(id);
                } else {
                    tracing::warn!("화면 절전 막기 실패 (IOKit {r:#x})");
                }
            }
            (false, Some(id)) => {
                unsafe { IOPMAssertionRelease(id) };
                tracing::debug!("화면 절전 막기 풂 (assertion {id})");
                self.id = None;
            }
            _ => {}
        }
    }
}

impl Drop for KeepDisplayOn {
    fn drop(&mut self) {
        self.hold(false);
    }
}
