//! 권한(TCC) 확인·요청: 화면 기록, 손쉬운 사용(입력 주입).

use std::ffi::c_void;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_core_graphics::{CGPreflightScreenCaptureAccess, CGRequestScreenCaptureAccess};
use objc2_foundation::{NSDictionary, NSNumber, NSString};

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> u8;
    fn AXIsProcessTrustedWithOptions(options: *const c_void) -> u8;
    static kAXTrustedCheckOptionPrompt: *const c_void;
}

/// 화면 기록 권한 안내 문구.
pub const SCREEN_HINT: &str = "시스템 설정 > 개인정보 보호 및 보안 > 화면 및 시스템 오디오 기록 에서 'TailDesk Agent' 를 켜세요";
/// 손쉬운 사용 권한 안내 문구.
pub const AX_HINT: &str = "시스템 설정 > 개인정보 보호 및 보안 > 손쉬운 사용 에서 'TailDesk Agent' 를 켜세요";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Status {
    pub screen: bool,
    pub accessibility: bool,
}

/// 화면 기록 권한 (프로세스 시작 이후 허용된 경우엔 재시작 전까지 false 일 수 있음).
pub fn screen_capture() -> bool {
    CGPreflightScreenCaptureAccess()
}

/// 손쉬운 사용(입력 주입) 권한. 허용하면 재시작 없이 바로 true 가 된다.
pub fn accessibility() -> bool {
    unsafe { AXIsProcessTrusted() != 0 }
}

pub fn status() -> Status {
    Status { screen: screen_capture(), accessibility: accessibility() }
}

/// 권한이 없으면 시스템 권한 요청 창을 띄운다 (이미 거절했으면 시스템이 다시 띄우지 않을 수 있음).
pub fn request_missing() -> Status {
    let mut st = status();
    if !st.screen {
        st.screen = CGRequestScreenCaptureAccess();
    }
    if !st.accessibility {
        st.accessibility = request_accessibility_prompt();
    }
    st
}

fn request_accessibility_prompt() -> bool {
    unsafe {
        let key: &NSString = &*(kAXTrustedCheckOptionPrompt as *const NSString);
        let val = NSNumber::new_bool(true);
        let dict: Retained<NSDictionary<NSString, AnyObject>> =
            NSDictionary::from_slices(&[key], &[val.as_ref() as &AnyObject]);
        AXIsProcessTrustedWithOptions(Retained::as_ptr(&dict) as *const c_void) != 0
    }
}
