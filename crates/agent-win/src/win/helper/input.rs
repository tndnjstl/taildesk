//! 입력 주입 스레드 (`SendInput`). 입력 데스크톱을 따라가며 마우스·키보드·텍스트를 넣는다.
//!
//! - 마우스: 현재 화면 0~1 → 가상 데스크톱 픽셀 → `MOUSEEVENTF_ABSOLUTE|VIRTUALDESK` (0~65535)
//! - 키: W3C code → 스캔코드(+확장 플래그, `KEYEVENTF_SCANCODE`) — 자판 배열과 무관.
//!   한/영(Lang1)·한자(Lang2)·미디어·F13~F24·Pause·NumLock·PrintScreen 은 VK 로.
//! - 텍스트: `KEYEVENTF_UNICODE` (UTF-16 단위, 서로게이트 쌍 그대로). 줄바꿈·탭은 Enter/Tab 키로.
//! - `rel`: 눌려 있는 키·버튼을 모두 뗀다.
//! - 원격 입력 차단(`BlockInput`): 같은 스레드의 SendInput 은 통과하므로 이 스레드에서 건다. 원격 PC 에서
//!   Ctrl+Alt+Del 을 누르면 윈도우가 풀어 주는데 알림이 없으므로, 차단 중엔 0.5초마다 입력 데스크톱을 보고
//!   Default 가 아니면(보안 화면·잠금·UAC) 풀린 것으로 보고 `InputBlocked{on:false}` 를 보낸다.
//!   스레드가 끝날 때(헬퍼 종료)도 푼다.

use std::collections::BTreeSet;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::Duration;

use taildesk_proto::{DesktopEvent, DisplayInfo, InputEvent};
use windows::Win32::Foundation::{GetLastError, ERROR_ACCESS_DENIED};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL,
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE,
    MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP,
    MOUSEINPUT, MOUSE_EVENT_FLAGS, VIRTUAL_KEY,
};

use super::desk::DeskTracker;
use super::{displays, EventTx, Shared};

pub enum InputCmd {
    Event { display: u32, event: InputEvent },
    /// 원격 PC 의 키보드·마우스 막기/풀기 (결과는 ActionResult{req})
    Block { req: u64, on: bool },
    Quit,
}

/// BlockInput 상태
struct Blocker {
    events: EventTx,
    on: bool,
}

impl Blocker {
    fn set(&mut self, desk: &mut DeskTracker, req: u64, on: bool) {
        desk.check();
        let r = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::BlockInput(on) };
        let result = match r {
            Ok(()) => {
                self.on = on;
                tracing::info!("입력 차단 {}", if on { "켬" } else { "끔" });
                Ok(if on {
                    "원격 PC 의 키보드·마우스를 막았습니다 (원격 PC 에서 Ctrl+Alt+Del 을 누르면 풀립니다)".to_string()
                } else {
                    "원격 PC 의 입력 차단을 풀었습니다".to_string()
                })
            }
            Err(e) => Err(format!("입력 차단을 {} 못했습니다: {e}", if on { "걸지" } else { "풀지" })),
        };
        let _ = self.events.send(DesktopEvent::ActionResult { req, result });
    }

    /// 차단 중 입력 데스크톱이 바뀌었으면(Ctrl+Alt+Del 등) 풀린 것으로 처리
    fn check(&mut self) {
        if !self.on {
            return;
        }
        let name = super::desk::input_desktop_name().unwrap_or_default();
        if name.eq_ignore_ascii_case("default") {
            return;
        }
        unsafe {
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::BlockInput(false);
        }
        self.on = false;
        tracing::info!("입력 데스크톱이 {name} 로 바뀌어 입력 차단 해제");
        let _ = self.events.send(DesktopEvent::InputBlocked { on: false, reason: "원격 PC 에서 Ctrl+Alt+Del(또는 보안 화면)".into() });
    }

    fn release(&mut self) {
        if self.on {
            unsafe {
                let _ = windows::Win32::UI::Input::KeyboardAndMouse::BlockInput(false);
            }
            self.on = false;
        }
    }
}

/// 키 하나를 어떻게 넣을지
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyDef {
    /// 스캔코드 (확장 여부)
    Scan(u16, bool),
    /// 가상 키 (확장 여부)
    Vk(u16, bool),
}

/// W3C `KeyboardEvent.code` → 넣는 방법. `proto::keys::SUPPORTED_CODES` 전부를 덮는다.
pub fn key_def(code: &str) -> Option<KeyDef> {
    use KeyDef::*;
    let k = match code {
        "Escape" => Scan(0x01, false),
        "Digit1" => Scan(0x02, false),
        "Digit2" => Scan(0x03, false),
        "Digit3" => Scan(0x04, false),
        "Digit4" => Scan(0x05, false),
        "Digit5" => Scan(0x06, false),
        "Digit6" => Scan(0x07, false),
        "Digit7" => Scan(0x08, false),
        "Digit8" => Scan(0x09, false),
        "Digit9" => Scan(0x0A, false),
        "Digit0" => Scan(0x0B, false),
        "Minus" => Scan(0x0C, false),
        "Equal" => Scan(0x0D, false),
        "Backspace" => Scan(0x0E, false),
        "Tab" => Scan(0x0F, false),
        "KeyQ" => Scan(0x10, false),
        "KeyW" => Scan(0x11, false),
        "KeyE" => Scan(0x12, false),
        "KeyR" => Scan(0x13, false),
        "KeyT" => Scan(0x14, false),
        "KeyY" => Scan(0x15, false),
        "KeyU" => Scan(0x16, false),
        "KeyI" => Scan(0x17, false),
        "KeyO" => Scan(0x18, false),
        "KeyP" => Scan(0x19, false),
        "BracketLeft" => Scan(0x1A, false),
        "BracketRight" => Scan(0x1B, false),
        "Enter" => Scan(0x1C, false),
        "ControlLeft" => Scan(0x1D, false),
        "KeyA" => Scan(0x1E, false),
        "KeyS" => Scan(0x1F, false),
        "KeyD" => Scan(0x20, false),
        "KeyF" => Scan(0x21, false),
        "KeyG" => Scan(0x22, false),
        "KeyH" => Scan(0x23, false),
        "KeyJ" => Scan(0x24, false),
        "KeyK" => Scan(0x25, false),
        "KeyL" => Scan(0x26, false),
        "Semicolon" => Scan(0x27, false),
        "Quote" => Scan(0x28, false),
        "Backquote" => Scan(0x29, false),
        "ShiftLeft" => Scan(0x2A, false),
        "Backslash" => Scan(0x2B, false),
        "KeyZ" => Scan(0x2C, false),
        "KeyX" => Scan(0x2D, false),
        "KeyC" => Scan(0x2E, false),
        "KeyV" => Scan(0x2F, false),
        "KeyB" => Scan(0x30, false),
        "KeyN" => Scan(0x31, false),
        "KeyM" => Scan(0x32, false),
        "Comma" => Scan(0x33, false),
        "Period" => Scan(0x34, false),
        "Slash" => Scan(0x35, false),
        "ShiftRight" => Scan(0x36, false),
        "NumpadMultiply" => Scan(0x37, false),
        "AltLeft" => Scan(0x38, false),
        "Space" => Scan(0x39, false),
        "CapsLock" => Scan(0x3A, false),
        "F1" => Scan(0x3B, false),
        "F2" => Scan(0x3C, false),
        "F3" => Scan(0x3D, false),
        "F4" => Scan(0x3E, false),
        "F5" => Scan(0x3F, false),
        "F6" => Scan(0x40, false),
        "F7" => Scan(0x41, false),
        "F8" => Scan(0x42, false),
        "F9" => Scan(0x43, false),
        "F10" => Scan(0x44, false),
        "NumLock" => Vk(0x90, true),
        "ScrollLock" => Scan(0x46, false),
        "Numpad7" => Scan(0x47, false),
        "Numpad8" => Scan(0x48, false),
        "Numpad9" => Scan(0x49, false),
        "NumpadSubtract" => Scan(0x4A, false),
        "Numpad4" => Scan(0x4B, false),
        "Numpad5" => Scan(0x4C, false),
        "Numpad6" => Scan(0x4D, false),
        "NumpadAdd" => Scan(0x4E, false),
        "Numpad1" => Scan(0x4F, false),
        "Numpad2" => Scan(0x50, false),
        "Numpad3" => Scan(0x51, false),
        "Numpad0" => Scan(0x52, false),
        "NumpadDecimal" => Scan(0x53, false),
        "IntlBackslash" => Scan(0x56, false),
        "F11" => Scan(0x57, false),
        "F12" => Scan(0x58, false),
        "NumpadEqual" => Scan(0x59, false),
        "IntlRo" => Scan(0x73, false),
        "IntlYen" => Scan(0x7D, false),
        "NumpadComma" => Scan(0x7E, false),
        // 확장(E0) 스캔코드
        "NumpadEnter" => Scan(0x1C, true),
        "ControlRight" => Scan(0x1D, true),
        "NumpadDivide" => Scan(0x35, true),
        "AltRight" => Scan(0x38, true),
        "Home" => Scan(0x47, true),
        "ArrowUp" => Scan(0x48, true),
        "PageUp" => Scan(0x49, true),
        "ArrowLeft" => Scan(0x4B, true),
        "ArrowRight" => Scan(0x4D, true),
        "End" => Scan(0x4F, true),
        "ArrowDown" => Scan(0x50, true),
        "PageDown" => Scan(0x51, true),
        "Insert" => Scan(0x52, true),
        "Delete" => Scan(0x53, true),
        "MetaLeft" => Scan(0x5B, true),
        "MetaRight" => Scan(0x5C, true),
        "ContextMenu" => Scan(0x5D, true),
        // 스캔코드로 넣기 까다로운 키는 VK
        "PrintScreen" => Vk(0x2C, true),
        "Pause" => Vk(0x13, false),
        "Lang1" => Vk(0x15, false), // VK_HANGUL
        "Lang2" => Vk(0x19, false), // VK_HANJA
        "AudioVolumeMute" => Vk(0xAD, true),
        "AudioVolumeDown" => Vk(0xAE, true),
        "AudioVolumeUp" => Vk(0xAF, true),
        "MediaTrackNext" => Vk(0xB0, true),
        "MediaTrackPrevious" => Vk(0xB1, true),
        "MediaStop" => Vk(0xB2, true),
        "MediaPlayPause" => Vk(0xB3, true),
        _ => {
            // F13~F24 → VK_F13(0x7C)~VK_F24(0x87)
            if let Some(n) = code.strip_prefix('F').and_then(|n| n.parse::<u16>().ok()) {
                if (13..=24).contains(&n) {
                    return Some(Vk(0x7C + (n - 13), false));
                }
            }
            return None;
        }
    };
    Some(k)
}

fn key_input(def: KeyDef, up: bool) -> INPUT {
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    let (vk, scan) = match def {
        KeyDef::Scan(sc, ext) => {
            flags |= KEYEVENTF_SCANCODE;
            if ext {
                flags |= KEYEVENTF_EXTENDEDKEY;
            }
            (0u16, sc)
        }
        KeyDef::Vk(vk, ext) => {
            if ext {
                flags |= KEYEVENTF_EXTENDEDKEY;
            }
            let sc = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16;
            (vk, sc)
        }
    };
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

fn unicode_input(unit: u16, up: bool) -> INPUT {
    let mut flags = KEYEVENTF_UNICODE;
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(0), wScan: unit, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

fn mouse_input(dx: i32, dy: i32, data: i32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

/// 화면 0~1 → 절대 좌표(0~65535, 가상 데스크톱 기준)
pub fn abs_coords(d: &DisplayInfo, x: f64, y: f64) -> (i32, i32) {
    let (vx, vy, vw, vh) = displays::virtual_screen();
    let px = d.x as f64 + (x.clamp(0.0, 1.0) * d.width as f64).min(d.width.saturating_sub(1) as f64);
    let py = d.y as f64 + (y.clamp(0.0, 1.0) * d.height as f64).min(d.height.saturating_sub(1) as f64);
    let nx = ((px - vx as f64) * 65535.0 / (vw - 1).max(1) as f64).round() as i32;
    let ny = ((py - vy as f64) * 65535.0 / (vh - 1).max(1) as f64).round() as i32;
    (nx.clamp(0, 65535), ny.clamp(0, 65535))
}

/// 텍스트 → 입력 목록. \r\n·\n → Enter, \t → Tab, 나머지는 UTF-16 단위로 KEYEVENTF_UNICODE.
pub fn text_inputs(s: &str) -> Vec<INPUT> {
    let mut v = Vec::new();
    let mut prev_cr = false;
    for ch in s.chars() {
        match ch {
            '\r' => {
                v.push(key_input(KeyDef::Scan(0x1C, false), false));
                v.push(key_input(KeyDef::Scan(0x1C, false), true));
                prev_cr = true;
                continue;
            }
            '\n' => {
                if !prev_cr {
                    v.push(key_input(KeyDef::Scan(0x1C, false), false));
                    v.push(key_input(KeyDef::Scan(0x1C, false), true));
                }
            }
            '\t' => {
                v.push(key_input(KeyDef::Scan(0x0F, false), false));
                v.push(key_input(KeyDef::Scan(0x0F, false), true));
            }
            c => {
                let mut buf = [0u16; 2];
                for &u in c.encode_utf16(&mut buf).iter() {
                    v.push(unicode_input(u, false));
                    v.push(unicode_input(u, true));
                }
            }
        }
        prev_cr = false;
    }
    v
}

struct Injector {
    shared: Arc<Shared>,
    desk: DeskTracker,
    keys: BTreeSet<String>,
    buttons: [bool; 5],
}

impl Injector {
    fn send(&mut self, inputs: &[INPUT]) {
        if inputs.is_empty() {
            return;
        }
        for chunk in inputs.chunks(256) {
            let n = unsafe { SendInput(chunk, std::mem::size_of::<INPUT>() as i32) };
            if n as usize != chunk.len() {
                let err = unsafe { GetLastError() };
                // 입력 데스크톱이 바뀌었을 수 있음 → 옮겨 타고 한 번 더
                self.desk.check();
                let n2 = unsafe { SendInput(&chunk[n as usize..], std::mem::size_of::<INPUT>() as i32) };
                if n2 as usize != chunk.len() - n as usize {
                    let e2 = unsafe { GetLastError() };
                    if err == ERROR_ACCESS_DENIED || e2 == ERROR_ACCESS_DENIED {
                        tracing::warn!("SendInput 거부됨 (UIPI/데스크톱 {})", self.desk.name());
                    } else {
                        tracing::warn!("SendInput 실패: {:?}", e2);
                    }
                }
            }
        }
    }

    fn display(&self, id: u32) -> Option<DisplayInfo> {
        let g = self.shared.displays.read().ok()?;
        g.get(id as usize).or_else(|| g.first()).cloned()
    }

    fn button_flags(b: u8, up: bool) -> Option<(MOUSE_EVENT_FLAGS, i32)> {
        Some(match (b, up) {
            (0, false) => (MOUSEEVENTF_LEFTDOWN, 0),
            (0, true) => (MOUSEEVENTF_LEFTUP, 0),
            (1, false) => (MOUSEEVENTF_MIDDLEDOWN, 0),
            (1, true) => (MOUSEEVENTF_MIDDLEUP, 0),
            (2, false) => (MOUSEEVENTF_RIGHTDOWN, 0),
            (2, true) => (MOUSEEVENTF_RIGHTUP, 0),
            (3, false) => (MOUSEEVENTF_XDOWN, 1), // XBUTTON1 = 뒤로
            (3, true) => (MOUSEEVENTF_XUP, 1),
            (4, false) => (MOUSEEVENTF_XDOWN, 2), // XBUTTON2 = 앞으로
            (4, true) => (MOUSEEVENTF_XUP, 2),
            _ => return None,
        })
    }

    fn handle(&mut self, display: u32, ev: InputEvent) {
        self.desk.check_every(Duration::from_millis(250));
        match ev {
            InputEvent::MouseMove { x, y } => {
                let Some(d) = self.display(display) else { return };
                let (nx, ny) = abs_coords(&d, x, y);
                self.send(&[mouse_input(nx, ny, 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK)]);
            }
            InputEvent::MouseDown { b } | InputEvent::MouseUp { b } => {
                let up = matches!(ev, InputEvent::MouseUp { .. });
                let Some((f, data)) = Self::button_flags(b, up) else { return };
                if let Some(s) = self.buttons.get_mut(b as usize) {
                    *s = !up;
                }
                self.send(&[mouse_input(0, 0, data, f)]);
            }
            InputEvent::Wheel { dx, dy } => {
                let mut v = Vec::new();
                let wy = (-dy).round() as i32;
                let wx = dx.round() as i32;
                if wy != 0 {
                    v.push(mouse_input(0, 0, wy, MOUSEEVENTF_WHEEL));
                }
                if wx != 0 {
                    v.push(mouse_input(0, 0, wx, MOUSEEVENTF_HWHEEL));
                }
                self.send(&v);
            }
            InputEvent::KeyDown { c } => {
                let Some(def) = key_def(&c) else {
                    tracing::debug!("모르는 키: {c}");
                    return;
                };
                self.keys.insert(c);
                self.send(&[key_input(def, false)]);
            }
            InputEvent::KeyUp { c } => {
                let Some(def) = key_def(&c) else { return };
                self.keys.remove(&c);
                self.send(&[key_input(def, true)]);
            }
            InputEvent::Text { s } => {
                let v = text_inputs(&s);
                self.send(&v);
            }
            InputEvent::Sas => {
                // 헬퍼 모드에선 서비스가 처리. run 모드에서만 여기로 온다.
                if let Err(e) = crate::win::session::send_sas() {
                    tracing::warn!("SendSAS: {e}");
                }
            }
            InputEvent::ReleaseAll => self.release_all(),
            #[allow(unreachable_patterns)]
            _ => {}
        }
    }

    fn release_all(&mut self) {
        let mut v = Vec::new();
        for c in std::mem::take(&mut self.keys) {
            if let Some(def) = key_def(&c) {
                v.push(key_input(def, true));
            }
        }
        for b in 0..5u8 {
            if self.buttons[b as usize] {
                if let Some((f, data)) = Self::button_flags(b, true) {
                    v.push(mouse_input(0, 0, data, f));
                }
                self.buttons[b as usize] = false;
            }
        }
        self.send(&v);
    }
}

pub fn spawn(shared: Arc<Shared>, rx: Receiver<InputCmd>, events: EventTx) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("input".into())
        .spawn(move || {
            let mut inj = Injector { shared, desk: DeskTracker::new(), keys: BTreeSet::new(), buttons: [false; 5] };
            let mut block = Blocker { events, on: false };
            inj.desk.check();
            loop {
                let cmd = if block.on {
                    match rx.recv_timeout(Duration::from_millis(500)) {
                        Ok(c) => Some(c),
                        Err(RecvTimeoutError::Timeout) => None,
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                } else {
                    match rx.recv() {
                        Ok(c) => Some(c),
                        Err(_) => break,
                    }
                };
                block.check();
                match cmd {
                    Some(InputCmd::Event { display, event }) => inj.handle(display, event),
                    Some(InputCmd::Block { req, on }) => block.set(&mut inj.desk, req, on),
                    Some(InputCmd::Quit) => break,
                    None => {}
                }
            }
            block.release();
            inj.release_all();
        })
        .expect("input thread")
}

#[cfg(test)]
mod tests {
    #[test]
    fn all_codes_mapped() {
        for c in taildesk_proto::keys::SUPPORTED_CODES {
            assert!(super::key_def(c).is_some(), "{c}");
        }
    }
}
