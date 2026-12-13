//! 입력 주입 (CGEvent). 손쉬운 사용 권한이 있어야 실제로 전달된다.
//!
//! - 마우스: 정규화 좌표 → 해당 화면 전역 포인트, 버튼 누른 채 이동은 *Dragged, 더블클릭 clickState
//! - 휠: 픽셀 단위 스크롤 이벤트 (dy 양수 = 아래로 → 맥 wheel1 음수)
//! - 키: W3C code → kVK, 수정키 플래그 유지, 미디어 키, 한/영(입력 소스 전환), 한자(Option+Return)
//! - 텍스트: CGEventKeyboardSetUnicodeString (한국어 입력기가 켜져 있으면 잠깐 ABC 로 바꿔 입력)

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use objc2::rc::autoreleasepool;
use objc2_core_foundation::{CFRetained, CGPoint};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventTapLocation, CGEventType, CGMouseButton,
    CGScrollEventUnit,
};
use taildesk_proto::{InputEvent, BTN_BACK, BTN_FORWARD, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, WHEEL_NOTCH};

use crate::keymap::{self, KeyAction, Modifier};
use crate::shared::Shared;

/// 휠 120(한 칸) → 픽셀. 클라가 픽셀 휠을 px*1.2 로 보내므로 되돌리면 /1.2.
const PX_PER_UNIT: f64 = 1.0 / 1.2;
/// 더블클릭으로 볼 최대 거리(포인트)
const DOUBLE_CLICK_DIST: f64 = 6.0;
/// 한 이벤트에 넣는 UTF-16 길이 (CGEventKeyboardSetUnicodeString 은 20 정도까지 안전)
const TEXT_CHUNK: usize = 16;

pub struct Injector {
    shared: Arc<Shared>,
    src: Option<CFRetained<CGEventSource>>,
    /// 눌린 일반 키 (kVK)
    keys: BTreeSet<u16>,
    /// 눌린 수정키
    mods: Vec<(Modifier, u16)>,
    caps: bool,
    /// 눌린 버튼 (CGMouseButton 번호 0~4)
    buttons: BTreeSet<u32>,
    /// 마지막으로 보낸 위치 (전역 포인트)
    pos: Option<(f64, f64)>,
    click: ClickTracker,
    scroll_acc: (f64, f64),
    double_click: Duration,
    perm_checked: Option<(Instant, bool)>,
    perm_warned: Option<Instant>,
    /// 시험용: 실제로 보내지 않고 기록만
    pub dry_run: Option<Vec<PostedEvent>>,
}

/// 시험에서 확인하는 보낸 이벤트 요약
#[derive(Debug, Clone, PartialEq)]
pub struct PostedEvent {
    pub ty: u32,
    pub keycode: i64,
    pub flags: u64,
    pub click_state: i64,
    pub button: i64,
    pub x: f64,
    pub y: f64,
    pub scroll: (i64, i64),
    pub text: String,
}

#[derive(Default)]
struct ClickTracker {
    last: Option<(Instant, u32, (f64, f64))>,
    count: i64,
}

impl ClickTracker {
    fn on_down(&mut self, btn: u32, at: (f64, f64), interval: Duration) -> i64 {
        let now = Instant::now();
        self.count = match self.last {
            Some((t, b, p)) if b == btn && now.duration_since(t) <= interval && (p.0 - at.0).hypot(p.1 - at.1) <= DOUBLE_CLICK_DIST => {
                (self.count + 1).min(3)
            }
            _ => 1,
        };
        self.last = Some((now, btn, at));
        self.count
    }
}

/// W3C 버튼 → CGMouseButton 번호
pub fn cg_button(b: u8) -> Option<u32> {
    match b {
        BTN_LEFT => Some(0),
        BTN_RIGHT => Some(1),
        BTN_MIDDLE => Some(2),
        BTN_BACK => Some(3),
        BTN_FORWARD => Some(4),
        _ => None,
    }
}

impl Injector {
    pub fn new(shared: Arc<Shared>) -> Self {
        let dc = objc2_app_kit::NSEvent::doubleClickInterval();
        Self {
            shared,
            src: CGEventSource::new(CGEventSourceStateID::HIDSystemState),
            keys: BTreeSet::new(),
            mods: Vec::new(),
            caps: false,
            buttons: BTreeSet::new(),
            pos: None,
            click: ClickTracker::default(),
            scroll_acc: (0.0, 0.0),
            double_click: Duration::from_secs_f64(if dc > 0.05 && dc < 5.0 { dc } else { 0.5 }),
            perm_checked: None,
            perm_warned: None,
            dry_run: None,
        }
    }

    fn mod_flags(&self) -> u64 {
        let mut f = 0;
        for (m, _) in &self.mods {
            f |= m.flags();
        }
        if self.caps {
            f |= keymap::FLAG_ALPHA_SHIFT;
        }
        f
    }

    fn check_permission(&mut self) {
        let now = Instant::now();
        let ok = match self.perm_checked {
            Some((t, ok)) if now.duration_since(t) < Duration::from_secs(2) => ok,
            _ => {
                let ok = crate::perms::accessibility();
                self.perm_checked = Some((now, ok));
                ok
            }
        };
        if !ok && self.dry_run.is_none() && self.perm_warned.is_none_or(|t| now.duration_since(t) > Duration::from_secs(30)) {
            self.perm_warned = Some(now);
            self.shared.log("warn", format!("손쉬운 사용 권한이 없어 입력이 전달되지 않습니다 — {}", crate::perms::AX_HINT));
        }
    }

    fn post(&mut self, ev: &CGEvent) {
        if let Some(rec) = self.dry_run.as_mut() {
            let loc = CGEvent::location(Some(ev));
            let mut text = String::new();
            let mut buf = [0u16; 64];
            let mut len: std::ffi::c_ulong = 0;
            unsafe { CGEvent::keyboard_get_unicode_string(Some(ev), buf.len() as _, &mut len, buf.as_mut_ptr()) };
            if len > 0 {
                text = String::from_utf16_lossy(&buf[..len as usize]);
            }
            rec.push(PostedEvent {
                ty: CGEvent::r#type(Some(ev)).0,
                keycode: CGEvent::integer_value_field(Some(ev), CGEventField::KeyboardEventKeycode),
                flags: CGEvent::flags(Some(ev)).0,
                click_state: CGEvent::integer_value_field(Some(ev), CGEventField::MouseEventClickState),
                button: CGEvent::integer_value_field(Some(ev), CGEventField::MouseEventButtonNumber),
                x: loc.x,
                y: loc.y,
                scroll: (
                    CGEvent::integer_value_field(Some(ev), CGEventField::ScrollWheelEventPointDeltaAxis1),
                    CGEvent::integer_value_field(Some(ev), CGEventField::ScrollWheelEventPointDeltaAxis2),
                ),
                text,
            });
            return;
        }
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(ev));
    }

    /// 지금 커서 위치 (전역 포인트)
    fn cursor_now(&self) -> (f64, f64) {
        if self.dry_run.is_some() {
            if let Some(p) = self.pos {
                return p;
            }
        }
        let e = CGEvent::new(None);
        let p = CGEvent::location(e.as_deref());
        (p.x, p.y)
    }

    pub fn handle(&mut self, display: u32, ev: InputEvent) {
        // ReleaseAll 은 연결 정리·시작 때 내부에서도 보내므로 권한 경고 대상에서 뺀다
        if !matches!(ev, InputEvent::ReleaseAll) {
            self.check_permission();
        }
        autoreleasepool(|_| match ev {
            InputEvent::MouseMove { x, y } => {
                let Some(d) = self.shared.display(display).or_else(|| self.shared.current_display()) else { return };
                let p = d.to_global(x, y);
                self.mouse_move(p);
            }
            InputEvent::MouseDown { b } => {
                if let Some(btn) = cg_button(b) {
                    self.mouse_button(btn, true);
                }
            }
            InputEvent::MouseUp { b } => {
                if let Some(btn) = cg_button(b) {
                    self.mouse_button(btn, false);
                }
            }
            InputEvent::Wheel { dx, dy } => self.wheel(dx, dy),
            InputEvent::KeyDown { c } => self.key(&c, true),
            InputEvent::KeyUp { c } => self.key(&c, false),
            InputEvent::Text { s } => self.text(&s),
            InputEvent::Sas => self.sas(),
            InputEvent::ReleaseAll => self.release_all(),
            #[allow(unreachable_patterns)]
            _ => tracing::debug!("모르는 입력 이벤트 무시"),
        })
    }

    fn mouse_move(&mut self, p: (f64, f64)) {
        let prev = self.pos.unwrap_or_else(|| self.cursor_now());
        let (ty, btn) = if self.buttons.contains(&0) {
            (CGEventType::LeftMouseDragged, 0)
        } else if self.buttons.contains(&1) {
            (CGEventType::RightMouseDragged, 1)
        } else if let Some(&b) = self.buttons.iter().next() {
            (CGEventType::OtherMouseDragged, b)
        } else {
            (CGEventType::MouseMoved, 0)
        };
        let Some(ev) = CGEvent::new_mouse_event(self.src.as_deref(), ty, CGPoint { x: p.0, y: p.1 }, CGMouseButton(btn)) else { return };
        CGEvent::set_integer_value_field(Some(&ev), CGEventField::MouseEventDeltaX, (p.0 - prev.0).round() as i64);
        CGEvent::set_integer_value_field(Some(&ev), CGEventField::MouseEventDeltaY, (p.1 - prev.1).round() as i64);
        if ty == CGEventType::OtherMouseDragged {
            CGEvent::set_integer_value_field(Some(&ev), CGEventField::MouseEventButtonNumber, btn as i64);
        }
        CGEvent::set_flags(Some(&ev), CGEventFlags(self.mod_flags()));
        self.post(&ev);
        self.pos = Some(p);
    }

    fn mouse_button(&mut self, btn: u32, down: bool) {
        // 사용자가 직접 마우스를 움직였을 수 있으므로 실제 커서 위치에서 누른다
        let at = self.cursor_now();
        let ty = match (btn, down) {
            (0, true) => CGEventType::LeftMouseDown,
            (0, false) => CGEventType::LeftMouseUp,
            (1, true) => CGEventType::RightMouseDown,
            (1, false) => CGEventType::RightMouseUp,
            (_, true) => CGEventType::OtherMouseDown,
            (_, false) => CGEventType::OtherMouseUp,
        };
        let clicks = if down { self.click.on_down(btn, at, self.double_click) } else { self.click.count.max(1) };
        let Some(ev) = CGEvent::new_mouse_event(self.src.as_deref(), ty, CGPoint { x: at.0, y: at.1 }, CGMouseButton(btn)) else { return };
        CGEvent::set_integer_value_field(Some(&ev), CGEventField::MouseEventClickState, clicks);
        CGEvent::set_integer_value_field(Some(&ev), CGEventField::MouseEventButtonNumber, btn as i64);
        CGEvent::set_flags(Some(&ev), CGEventFlags(self.mod_flags()));
        self.post(&ev);
        if down {
            self.buttons.insert(btn);
        } else {
            self.buttons.remove(&btn);
        }
        self.pos = Some(at);
    }

    fn wheel(&mut self, dx: f64, dy: f64) {
        let (dx, dy) = (if dx.is_finite() { dx } else { 0.0 }, if dy.is_finite() { dy } else { 0.0 });
        // 브라우저 방향(dy 양수 = 아래로) → 맥(wheel1 양수 = 위로)
        self.scroll_acc.0 += -dy * PX_PER_UNIT;
        self.scroll_acc.1 += -dx * PX_PER_UNIT;
        let v = self.scroll_acc.0.trunc();
        let h = self.scroll_acc.1.trunc();
        if v == 0.0 && h == 0.0 {
            return;
        }
        self.scroll_acc.0 -= v;
        self.scroll_acc.1 -= h;
        let clamp = |f: f64| f.clamp(-10_000.0, 10_000.0) as i32;
        let Some(ev) = CGEvent::new_scroll_wheel_event2(self.src.as_deref(), CGScrollEventUnit::Pixel, 2, clamp(v), clamp(h), 0) else { return };
        CGEvent::set_flags(Some(&ev), CGEventFlags(self.mod_flags()));
        self.post(&ev);
        let _ = WHEEL_NOTCH;
    }

    fn post_key(&mut self, vk: u16, down: bool, flags: u64) {
        let Some(ev) = CGEvent::new_keyboard_event(self.src.as_deref(), vk, down) else { return };
        CGEvent::set_flags(Some(&ev), CGEventFlags(flags));
        self.post(&ev);
    }

    fn key(&mut self, code: &str, down: bool) {
        let Some(action) = keymap::action_for(code) else {
            tracing::debug!("모르는 키 code 무시: {code}");
            return;
        };
        match action {
            KeyAction::Vk(vk) => {
                if down {
                    self.keys.insert(vk);
                } else {
                    self.keys.remove(&vk);
                }
                let flags = self.mod_flags() | keymap::extra_flags(vk);
                self.post_key(vk, down, flags);
            }
            KeyAction::Modifier(vk, m) => {
                if m == Modifier::CapsLock {
                    if down {
                        self.caps = !self.caps;
                    }
                } else if down {
                    if !self.mods.iter().any(|(x, _)| *x == m) {
                        self.mods.push((m, vk));
                    }
                } else {
                    self.mods.retain(|(x, _)| *x != m);
                }
                // 수정키 이벤트는 바뀐 뒤의 플래그를 싣는다 (FlagsChanged)
                let flags = self.mod_flags();
                self.post_key(vk, down, flags);
            }
            KeyAction::Media(k) => self.media_key(k, down),
            KeyAction::ToggleInputSource => {
                if down {
                    match crate::inputsource::toggle_korean() {
                        Some(id) => tracing::info!("한/영 전환 → {id}"),
                        None => tracing::warn!("한/영 전환 실패 (한국어 또는 ABC 입력 소스가 없음)"),
                    }
                }
            }
            KeyAction::Hanja => {
                if down {
                    // 한국어 입력기의 한자 변환 = Option+Return
                    let base = self.mod_flags();
                    let opt = Modifier::OptionL.flags();
                    self.post_key(keymap::VK_OPTION, true, base | opt);
                    self.post_key(keymap::VK_RETURN, true, base | opt);
                    self.post_key(keymap::VK_RETURN, false, base | opt);
                    self.post_key(keymap::VK_OPTION, false, base);
                }
            }
            KeyAction::Unsupported(why) => tracing::debug!("{code}: {why}"),
        }
    }

    /// 미디어 키: NSSystemDefined(subtype 8) 이벤트
    fn media_key(&mut self, key: i32, down: bool) {
        use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType};
        use objc2_foundation::NSPoint;
        let state: isize = if down { 0xA } else { 0xB };
        let data1 = ((key as isize) << 16) | (state << 8);
        let ev = NSEvent::otherEventWithType_location_modifierFlags_timestamp_windowNumber_context_subtype_data1_data2(
            NSEventType::SystemDefined,
            NSPoint::new(0.0, 0.0),
            NSEventModifierFlags(if down { 0xA00 } else { 0xB00 }),
            0.0,
            0,
            None,
            8,
            data1,
            -1,
        );
        if let Some(cg) = ev.and_then(|e| e.CGEvent()) {
            self.post(&cg);
        }
    }

    fn text(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        // 한국어 입력기가 켜져 있으면 입력기가 키코드를 자모로 바꿔버리므로 잠깐 ABC 로
        let restore = if self.dry_run.is_none() && crate::inputsource::is_korean_active() {
            let prev = crate::inputsource::current_id();
            crate::inputsource::toggle_korean().map(|_| prev)
        } else {
            None
        };
        let mut chunk: Vec<u16> = Vec::new();
        let flush = |this: &mut Self, chunk: &mut Vec<u16>| {
            if chunk.is_empty() {
                return;
            }
            for down in [true, false] {
                if let Some(ev) = CGEvent::new_keyboard_event(this.src.as_deref(), keymap::VK_ANSI_A, down) {
                    CGEvent::set_flags(Some(&ev), CGEventFlags(0));
                    unsafe { CGEvent::keyboard_set_unicode_string(Some(&ev), chunk.len() as _, chunk.as_ptr()) };
                    this.post(&ev);
                }
            }
            chunk.clear();
            if this.dry_run.is_none() {
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        for ch in s.chars() {
            match ch {
                '\n' | '\r' | '\t' => {
                    flush(self, &mut chunk);
                    let vk = if ch == '\t' { 0x30 } else { keymap::VK_RETURN };
                    self.post_key(vk, true, 0);
                    self.post_key(vk, false, 0);
                }
                _ => {
                    let mut b = [0u16; 2];
                    let u = ch.encode_utf16(&mut b);
                    if chunk.len() + u.len() > TEXT_CHUNK {
                        flush(self, &mut chunk);
                    }
                    chunk.extend_from_slice(u);
                }
            }
        }
        flush(self, &mut chunk);
        if let Some(prev) = restore {
            // 입력 이벤트가 처리된 뒤 되돌린다
            std::thread::sleep(Duration::from_millis(30));
            if !crate::inputsource::select_id(&prev) {
                crate::inputsource::toggle_korean();
            }
        }
    }

    /// Ctrl+Alt+Del 대응: 맥의 '응용 프로그램 강제 종료' 창(Cmd+Option+Esc)
    fn sas(&mut self) {
        let base = self.mod_flags();
        let cmd = Modifier::CommandL.flags();
        let opt = Modifier::OptionL.flags();
        self.post_key(0x37, true, base | cmd);
        self.post_key(keymap::VK_OPTION, true, base | cmd | opt);
        self.post_key(0x35, true, base | cmd | opt);
        self.post_key(0x35, false, base | cmd | opt);
        self.post_key(keymap::VK_OPTION, false, base | cmd);
        self.post_key(0x37, false, base);
    }

    pub fn release_all(&mut self) {
        let keys: Vec<u16> = self.keys.iter().copied().collect();
        for vk in keys {
            let f = self.mod_flags();
            self.post_key(vk, false, f);
        }
        self.keys.clear();
        while let Some((m, vk)) = self.mods.pop() {
            let f = self.mod_flags();
            let _ = m;
            self.post_key(vk, false, f);
        }
        let btns: Vec<u32> = self.buttons.iter().copied().collect();
        for b in btns {
            self.mouse_button(b, false);
        }
        self.scroll_acc = (0.0, 0.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use taildesk_proto::DesktopEvent;

    fn injector() -> Injector {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel::<DesktopEvent>();
        let shared = Arc::new(Shared::new(tx));
        let mut inj = Injector::new(shared);
        inj.dry_run = Some(Vec::new());
        inj
    }

    fn take(inj: &mut Injector) -> Vec<PostedEvent> {
        std::mem::take(inj.dry_run.as_mut().unwrap())
    }

    #[test]
    fn mouse_click_drag_double() {
        let mut inj = injector();
        let Some(d) = inj.shared.display(0) else { return }; // 화면 없는 환경이면 건너뜀
        inj.handle(0, InputEvent::MouseMove { x: 0.5, y: 0.5 });
        let ev = take(&mut inj);
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].ty, CGEventType::MouseMoved.0);
        let (cx, cy) = d.to_global(0.5, 0.5);
        assert!((ev[0].x - cx).abs() < 1.0 && (ev[0].y - cy).abs() < 1.0);

        // 왼쪽 누르고 끌기 → LeftMouseDragged
        inj.handle(0, InputEvent::MouseDown { b: 0 });
        inj.handle(0, InputEvent::MouseMove { x: 0.6, y: 0.6 });
        inj.handle(0, InputEvent::MouseUp { b: 0 });
        let ev = take(&mut inj);
        let tys: Vec<u32> = ev.iter().map(|e| e.ty).collect();
        assert_eq!(tys, vec![CGEventType::LeftMouseDown.0, CGEventType::LeftMouseDragged.0, CGEventType::LeftMouseUp.0]);

        // 같은 자리 빠른 두 번 클릭 → clickState 1, 2
        inj.handle(0, InputEvent::MouseDown { b: 0 });
        inj.handle(0, InputEvent::MouseUp { b: 0 });
        std::thread::sleep(Duration::from_millis(5));
        inj.handle(0, InputEvent::MouseDown { b: 0 });
        inj.handle(0, InputEvent::MouseUp { b: 0 });
        let ev = take(&mut inj);
        let cs: Vec<i64> = ev.iter().map(|e| e.click_state).collect();
        assert_eq!(cs, vec![1, 1, 2, 2]);

        // 오른쪽(W3C 2) → RightMouseDown, 가운데(W3C 1) → OtherMouseDown 버튼 2
        inj.handle(0, InputEvent::MouseDown { b: 2 });
        inj.handle(0, InputEvent::MouseUp { b: 2 });
        inj.handle(0, InputEvent::MouseDown { b: 1 });
        let ev = take(&mut inj);
        assert_eq!(ev[0].ty, CGEventType::RightMouseDown.0);
        assert_eq!(ev[1].ty, CGEventType::RightMouseUp.0);
        assert_eq!(ev[2].ty, CGEventType::OtherMouseDown.0);
        assert_eq!(ev[2].button, 2);
        // 가운데 누른 채 이동 → OtherMouseDragged, rel → 버튼 뗌
        inj.handle(0, InputEvent::MouseMove { x: 0.4, y: 0.4 });
        inj.handle(0, InputEvent::ReleaseAll);
        let ev = take(&mut inj);
        assert_eq!(ev[0].ty, CGEventType::OtherMouseDragged.0);
        assert_eq!(ev[1].ty, CGEventType::OtherMouseUp.0);
    }

    #[test]
    fn keys_and_modifiers() {
        let mut inj = injector();
        inj.handle(0, InputEvent::KeyDown { c: "MetaLeft".into() });
        inj.handle(0, InputEvent::KeyDown { c: "KeyC".into() });
        inj.handle(0, InputEvent::KeyUp { c: "KeyC".into() });
        inj.handle(0, InputEvent::KeyUp { c: "MetaLeft".into() });
        let ev = take(&mut inj);
        assert_eq!(ev.len(), 4);
        // 수정키는 FlagsChanged 로 만들어진다
        assert_eq!(ev[0].ty, CGEventType::FlagsChanged.0);
        assert_eq!(ev[0].keycode, 0x37);
        assert!(ev[0].flags & keymap::FLAG_COMMAND != 0);
        assert_eq!(ev[1].ty, CGEventType::KeyDown.0);
        assert_eq!(ev[1].keycode, 0x08);
        assert!(ev[1].flags & keymap::FLAG_COMMAND != 0, "Cmd+C 의 C 에 Command 플래그");
        assert_eq!(ev[2].ty, CGEventType::KeyUp.0);
        assert_eq!(ev[3].ty, CGEventType::FlagsChanged.0);
        assert_eq!(ev[3].flags & keymap::FLAG_COMMAND, 0, "Cmd 뗀 뒤 플래그 없음");

        // 화살표는 NumericPad|Fn 플래그
        inj.handle(0, InputEvent::KeyDown { c: "ArrowLeft".into() });
        let ev = take(&mut inj);
        assert_eq!(ev[0].keycode, 0x7B);
        assert!(ev[0].flags & keymap::FLAG_SECONDARY_FN != 0);

        // rel → 눌린 키·수정키 모두 뗌
        inj.handle(0, InputEvent::KeyDown { c: "ShiftLeft".into() });
        inj.handle(0, InputEvent::ReleaseAll);
        let ev = take(&mut inj);
        let ups: Vec<i64> = ev[1..].iter().map(|e| e.keycode).collect();
        assert!(ups.contains(&0x7B) && ups.contains(&0x38), "{ups:?}");
        assert_eq!(ev.last().unwrap().flags & keymap::FLAG_SHIFT, 0);
    }

    #[test]
    fn every_supported_code_posts_or_is_handled() {
        let mut inj = injector();
        for c in taildesk_proto::keys::SUPPORTED_CODES {
            if matches!(keymap::action_for(c), Some(KeyAction::ToggleInputSource)) {
                continue; // 실제 입력 소스를 바꾸므로 단위 시험에선 뺀다
            }
            inj.handle(0, InputEvent::KeyDown { c: c.to_string() });
            inj.handle(0, InputEvent::KeyUp { c: c.to_string() });
        }
        let ev = take(&mut inj);
        assert!(ev.len() > 200, "{}", ev.len());
    }

    #[test]
    fn wheel_direction_and_units() {
        let mut inj = injector();
        // 아래로 한 칸 → 맥 세로 축 음수 (내용이 위로)
        inj.handle(0, InputEvent::Wheel { dx: 0.0, dy: 120.0 });
        let ev = take(&mut inj);
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].ty, CGEventType::ScrollWheel.0);
        assert_eq!(ev[0].scroll.0, -100);
        // 작은 값은 누적
        inj.handle(0, InputEvent::Wheel { dx: 0.0, dy: -0.6 });
        assert!(take(&mut inj).is_empty());
        inj.handle(0, InputEvent::Wheel { dx: 6.0, dy: -0.6 });
        let ev = take(&mut inj);
        assert_eq!(ev[0].scroll, (1, -5));
    }

    #[test]
    fn text_chunks() {
        let mut inj = injector();
        let s = "안녕하세요 TailDesk! 이모지😀와 긴 문장을 나눠서 보냅니다.\n다음 줄";
        inj.handle(0, InputEvent::Text { s: s.into() });
        let ev = take(&mut inj);
        let mut typed = String::new();
        for e in ev.iter().filter(|e| e.ty == CGEventType::KeyDown.0) {
            if e.keycode == keymap::VK_RETURN as i64 && e.text.is_empty() {
                typed.push('\n');
            } else {
                assert_eq!(e.flags, 0, "텍스트엔 수정키 플래그 없음");
                typed.push_str(&e.text);
            }
        }
        // Return 키 이벤트는 키보드 배치가 만든 "\r" 이 붙어 있을 수 있음
        let typed = typed.replace('\r', "\n").replace("\n\n", "\n");
        assert_eq!(typed, s);
    }
}
