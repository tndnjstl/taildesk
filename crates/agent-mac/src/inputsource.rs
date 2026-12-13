//! 입력 소스(한/영) 전환 — Text Input Sources(TIS, Carbon HIToolbox).
//!
//! TIS 함수는 메인 스레드에서만 안전하므로 [`on_main`] 으로 메인 큐에서 실행한다.

use std::ffi::c_void;

use dispatch2::DispatchQueue;
use objc2::rc::autoreleasepool;
use objc2::MainThreadMarker;
use objc2_foundation::{NSArray, NSNumber, NSString};

type TISInputSourceRef = *const c_void;
type CFStringRef = *const c_void;
type CFArrayRef = *const c_void;

#[link(name = "Carbon", kind = "framework")]
extern "C" {
    fn TISCopyCurrentKeyboardInputSource() -> TISInputSourceRef;
    fn TISCreateInputSourceList(properties: *const c_void, include_all_installed: u8) -> CFArrayRef;
    fn TISGetInputSourceProperty(source: TISInputSourceRef, key: CFStringRef) -> *const c_void;
    fn TISSelectInputSource(source: TISInputSourceRef) -> i32;
    static kTISPropertyInputSourceID: CFStringRef;
    static kTISPropertyInputSourceCategory: CFStringRef;
    static kTISCategoryKeyboardInputSource: CFStringRef;
    static kTISPropertyInputSourceIsSelectCapable: CFStringRef;
    static kTISPropertyInputSourceIsASCIICapable: CFStringRef;
    static kTISPropertyInputSourceLanguages: CFStringRef;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(cf: *const c_void);
}

/// 메인 스레드에서 실행하고 결과를 돌려준다 (이미 메인이면 바로 실행).
pub fn on_main<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> R {
    if MainThreadMarker::new().is_some() {
        return f();
    }
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    DispatchQueue::main().exec_sync(move || {
        let _ = tx.send(f());
    });
    rx.recv().expect("메인 큐 실행 결과")
}

#[derive(Debug, Clone)]
struct Source {
    ptr: TISInputSourceRef,
    id: String,
    select_capable: bool,
    ascii: bool,
    keyboard: bool,
    korean: bool,
}

unsafe fn prop_str(src: TISInputSourceRef, key: CFStringRef) -> Option<String> {
    let p = TISGetInputSourceProperty(src, key);
    if p.is_null() {
        return None;
    }
    Some((*(p as *const NSString)).to_string())
}

unsafe fn prop_bool(src: TISInputSourceRef, key: CFStringRef) -> bool {
    let p = TISGetInputSourceProperty(src, key);
    !p.is_null() && (*(p as *const NSNumber)).boolValue()
}

unsafe fn describe(src: TISInputSourceRef) -> Source {
    let id = prop_str(src, kTISPropertyInputSourceID).unwrap_or_default();
    let cat = prop_str(src, kTISPropertyInputSourceCategory).unwrap_or_default();
    let kb_cat = (*(kTISCategoryKeyboardInputSource as *const NSString)).to_string();
    let langs = TISGetInputSourceProperty(src, kTISPropertyInputSourceLanguages);
    let first_lang = if langs.is_null() {
        String::new()
    } else {
        let arr = &*(langs as *const NSArray<NSString>);
        arr.firstObject().map(|s| s.to_string()).unwrap_or_default()
    };
    Source {
        ptr: src,
        korean: id.contains("Korean") || first_lang == "ko",
        id,
        select_capable: prop_bool(src, kTISPropertyInputSourceIsSelectCapable),
        ascii: prop_bool(src, kTISPropertyInputSourceIsASCIICapable),
        keyboard: cat == kb_cat,
    }
}

/// 현재 입력 소스 id (예: "com.apple.keylayout.ABC", "com.apple.inputmethod.Korean.2SetKorean").
pub fn current_id() -> String {
    on_main(|| unsafe {
        autoreleasepool(|_| {
            let cur = TISCopyCurrentKeyboardInputSource();
            if cur.is_null() {
                return String::new();
            }
            let id = prop_str(cur, kTISPropertyInputSourceID).unwrap_or_default();
            CFRelease(cur);
            id
        })
    })
}

/// 지정 id 의 입력 소스 선택. 성공하면 true.
pub fn select_id(id: &str) -> bool {
    let id = id.to_string();
    on_main(move || unsafe { autoreleasepool(|_| with_sources(|list| list.iter().find(|s| s.id == id).map(|s| TISSelectInputSource(s.ptr) == 0).unwrap_or(false))) })
}

unsafe fn with_sources<R>(f: impl FnOnce(&[Source]) -> R) -> R {
    let list = TISCreateInputSourceList(std::ptr::null(), 0);
    if list.is_null() {
        return f(&[]);
    }
    let arr = &*(list as *const NSArray);
    let mut out = Vec::new();
    for i in 0..arr.count() {
        let obj = arr.objectAtIndex(i);
        let s = describe(objc2::rc::Retained::as_ptr(&obj) as TISInputSourceRef);
        if s.keyboard && s.select_capable {
            out.push(s);
        }
    }
    let r = f(&out);
    CFRelease(list);
    r
}

/// 한/영 전환: 지금이 한국어면 ASCII 자판(ABC 우선)으로, 아니면 한국어 입력기로.
/// 돌려주는 값: 바꾼 입력 소스 id (못 바꾸면 None).
pub fn toggle_korean() -> Option<String> {
    on_main(|| unsafe {
        autoreleasepool(|_| {
            let cur = TISCopyCurrentKeyboardInputSource();
            let cur_korean = if cur.is_null() {
                false
            } else {
                let k = describe(cur).korean;
                CFRelease(cur);
                k
            };
            with_sources(|list| {
                let target = if cur_korean {
                    list.iter()
                        .find(|s| s.id == "com.apple.keylayout.ABC")
                        .or_else(|| list.iter().find(|s| s.id == "com.apple.keylayout.US"))
                        .or_else(|| list.iter().find(|s| s.ascii && !s.korean))
                } else {
                    list.iter()
                        .find(|s| s.id == "com.apple.inputmethod.Korean.2SetKorean")
                        .or_else(|| list.iter().find(|s| s.korean))
                };
                let t = target?;
                (TISSelectInputSource(t.ptr) == 0).then(|| t.id.clone())
            })
        })
    })
}

/// 지금 입력 소스가 한국어 입력기인가.
pub fn is_korean_active() -> bool {
    on_main(|| unsafe {
        autoreleasepool(|_| {
            let cur = TISCopyCurrentKeyboardInputSource();
            if cur.is_null() {
                return false;
            }
            let k = describe(cur).korean;
            CFRelease(cur);
            k
        })
    })
}
