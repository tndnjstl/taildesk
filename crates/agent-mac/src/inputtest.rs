//! 입력 주입 끝-끝 시험 (`taildesk-agent input-selftest`).
//!
//! 우리 프로세스의 시험 창(이벤트 기록 뷰 + 입력칸)에만 실제 CGEvent 를 보내고,
//! 창이 받은 이벤트·글자를 확인한다. 끝나면 커서 위치·입력 소스·앞 앱을 되돌리고 창을 닫는다.

use std::cell::RefCell;
use std::sync::Arc;
use std::time::Duration;

use objc2::rc::Retained;
use objc2::{define_class, msg_send, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationOptions, NSBackingStoreType, NSEvent, NSFont, NSResponder, NSTextField, NSView, NSWindow,
    NSWindowStyleMask, NSWorkspace,
};
use objc2_core_foundation::CGPoint;
use objc2_core_graphics::{CGDisplayBounds, CGMainDisplayID, CGWarpMouseCursorPosition};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
use taildesk_proto::InputEvent;

use crate::input::Injector;
use crate::shared::Shared;

pub struct RecIvars {
    log: RefCell<Vec<String>>,
}

define_class!(
    // SAFETY: NSView 하위 클래스, Drop 없음.
    #[unsafe(super(NSView, NSResponder, objc2_foundation::NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "TDInputRecorder"]
    #[ivars = RecIvars]
    pub struct Recorder;

    impl Recorder {
        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _e: Option<&NSEvent>) -> bool {
            true
        }
        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, e: &NSEvent) {
            self.rec("down", e);
        }
        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, e: &NSEvent) {
            self.rec("up", e);
        }
        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, e: &NSEvent) {
            self.rec("drag", e);
        }
        #[unsafe(method(rightMouseDown:))]
        fn right_down(&self, e: &NSEvent) {
            self.rec("rdown", e);
        }
        #[unsafe(method(rightMouseUp:))]
        fn right_up(&self, e: &NSEvent) {
            self.rec("rup", e);
        }
        #[unsafe(method(otherMouseDown:))]
        fn other_down(&self, e: &NSEvent) {
            self.rec("odown", e);
        }
        #[unsafe(method(otherMouseUp:))]
        fn other_up(&self, e: &NSEvent) {
            self.rec("oup", e);
        }
        #[unsafe(method(otherMouseDragged:))]
        fn other_dragged(&self, e: &NSEvent) {
            self.rec("odrag", e);
        }
        #[unsafe(method(scrollWheel:))]
        fn scroll(&self, e: &NSEvent) {
            self.ivars().log.borrow_mut().push(format!("scroll dy={:.0} dx={:.0} precise={}", e.scrollingDeltaY(), e.scrollingDeltaX(), e.hasPreciseScrollingDeltas()));
        }
    }
);

impl Recorder {
    fn rec(&self, what: &str, e: &NSEvent) {
        let s = match what {
            "drag" | "odrag" => format!("{what} b{}", e.buttonNumber()),
            _ => format!("{what} b{} c{}", e.buttonNumber(), e.clickCount()),
        };
        let mut log = self.ivars().log.borrow_mut();
        // 끌기는 여러 번 올 수 있으니 한 번만 남김
        if log.last().map(|l| l == &s && what.contains("drag")).unwrap_or(false) {
            return;
        }
        log.push(s);
    }
}

struct Ui {
    win: Retained<NSWindow>,
    rec: Retained<Recorder>,
    field: Retained<NSTextField>,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

fn main_sync<R: Send + 'static>(f: impl FnOnce(MainThreadMarker) -> R + Send + 'static) -> R {
    crate::inputsource::on_main(move || f(MainThreadMarker::new().unwrap()))
}

/// 시험 창의 기록 영역·입력칸 위치 (CG 전역 포인트 좌표)
struct Layout {
    rec_center: (f64, f64),
    field_center: (f64, f64),
}

fn open_window() -> Layout {
    main_sync(|mtm| {
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(640.0, 360.0));
        let win = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(NSWindow::alloc(mtm), frame, NSWindowStyleMask::Titled, NSBackingStoreType::Buffered, false)
        };
        unsafe { win.setReleasedWhenClosed(false) };
        win.setTitle(&NSString::from_str("TailDesk 입력 시험 (자동으로 닫힘)"));
        win.setLevel(objc2_app_kit::NSFloatingWindowLevel);
        let content = NSView::new(mtm);
        let rec = Recorder::alloc(mtm).set_ivars(RecIvars { log: RefCell::new(Vec::new()) });
        let rec: Retained<Recorder> = unsafe { msg_send![super(rec), initWithFrame: NSRect::new(NSPoint::new(0.0, 120.0), NSSize::new(640.0, 240.0))] };
        let field = NSTextField::new(mtm);
        field.setFrame(NSRect::new(NSPoint::new(20.0, 40.0), NSSize::new(600.0, 32.0)));
        field.setFont(Some(&NSFont::systemFontOfSize(16.0)));
        content.addSubview(&rec);
        content.addSubview(&field);
        win.setContentView(Some(&content));
        win.center();
        win.orderFrontRegardless();
        let wf = win.frame();
        let content_h = win.contentRectForFrameRect(wf).size.height;
        let top_h = wf.size.height - content_h; // 제목 막대
        let _ = top_h;
        // Cocoa(왼쪽 아래 원점) → CG(왼쪽 위 원점)
        let main_h = CGDisplayBounds(CGMainDisplayID()).size.height;
        let cr = win.contentRectForFrameRect(wf);
        let to_cg = |x: f64, y: f64| (cr.origin.x + x, main_h - (cr.origin.y + y));
        let layout = Layout { rec_center: to_cg(320.0, 240.0), field_center: to_cg(320.0, 56.0) };
        UI.with(|u| *u.borrow_mut() = Some(Ui { win, rec, field }));
        layout
    })
}

fn take_log() -> Vec<String> {
    main_sync(|_| UI.with(|u| u.borrow().as_ref().map(|ui| std::mem::take(&mut *ui.rec.ivars().log.borrow_mut())).unwrap_or_default()))
}

fn field_text() -> String {
    main_sync(|_| {
        UI.with(|u| {
            let u = u.borrow();
            let Some(ui) = u.as_ref() else { return String::new() };
            match ui.field.currentEditor() {
                Some(ed) => ed.string().to_string(),
                None => ui.field.stringValue().to_string(),
            }
        })
    })
}

/// 키 입력이 우리 시험 창 입력칸으로만 가는지 (앱 활성 + 창 key + 입력칸 편집 중)
fn field_focused() -> bool {
    main_sync(|mtm| {
        let active = NSApplication::sharedApplication(mtm).isActive();
        UI.with(|u| u.borrow().as_ref().map(|ui| active && ui.win.isKeyWindow() && ui.field.currentEditor().is_some()).unwrap_or(false))
    })
}

fn close_window() {
    main_sync(|_| {
        UI.with(|u| {
            if let Some(ui) = u.borrow_mut().take() {
                ui.win.close();
            }
        })
    })
}

pub fn run() -> Result<(), String> {
    if !crate::perms::accessibility() {
        return Err(format!("손쉬운 사용 권한이 없어 입력 시험을 할 수 없습니다 — {}", crate::perms::AX_HINT));
    }
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let shared = Arc::new(Shared::new(tx));
    let d = shared.display(0).ok_or("화면 없음")?;
    let saved_cursor = crate::cursor::cursor_location();
    let saved_source = crate::inputsource::current_id();
    let saved_front: Option<i32> = main_sync(|_| NSWorkspace::sharedWorkspace().frontmostApplication().map(|a| a.processIdentifier()));
    let lay = open_window();
    std::thread::sleep(Duration::from_millis(800));

    let mut inj = Injector::new(shared.clone());
    let norm = |p: (f64, f64)| {
        let (x, y, w, h) = d.bounds;
        ((p.0 - x) / w, (p.1 - y) / h)
    };
    let pause = |ms: u64| std::thread::sleep(Duration::from_millis(ms));
    let mut send = |e: InputEvent| inj.handle(0, e);
    let mut results: Vec<(String, bool, String)> = Vec::new();

    // 1) 기록 영역 클릭 → 우리 앱 활성화 + clickCount 1
    let (rx, ry) = norm(lay.rec_center);
    send(InputEvent::MouseMove { x: rx, y: ry });
    pause(80);
    send(InputEvent::MouseDown { b: 0 });
    send(InputEvent::MouseUp { b: 0 });
    pause(600); // 더블클릭 간격 지나게
    let first = take_log();
    tracing::info!("활성화 클릭: {first:?}");
    // 2) 더블클릭
    for _ in 0..2 {
        send(InputEvent::MouseDown { b: 0 });
        send(InputEvent::MouseUp { b: 0 });
        pause(30);
    }
    pause(150);
    let log = take_log();
    results.push(("더블클릭 clickCount 1→2".into(), log == ["down b0 c1", "up b0 c1", "down b0 c2", "up b0 c2"], log.join(", ")));
    pause(600);
    // 3) 왼쪽 끌기
    send(InputEvent::MouseDown { b: 0 });
    for i in 1..=5 {
        send(InputEvent::MouseMove { x: rx + 0.01 * i as f64, y: ry + 0.005 * i as f64 });
        pause(15);
    }
    send(InputEvent::MouseUp { b: 0 });
    pause(150);
    let log = take_log();
    results.push(("왼쪽 끌기 (LeftMouseDragged)".into(), log.first().map(|s| s.starts_with("down b0")).unwrap_or(false) && log.contains(&"drag b0".to_string()) && log.last().map(|s| s.starts_with("up b0")).unwrap_or(false), log.join(", ")));
    send(InputEvent::MouseMove { x: rx, y: ry });
    pause(600);
    // 4) 오른쪽·가운데·뒤로 버튼
    send(InputEvent::MouseDown { b: 2 });
    send(InputEvent::MouseUp { b: 2 });
    pause(100);
    send(InputEvent::MouseDown { b: 1 });
    send(InputEvent::MouseMove { x: rx + 0.02, y: ry });
    send(InputEvent::MouseUp { b: 1 });
    pause(100);
    send(InputEvent::MouseDown { b: 3 });
    send(InputEvent::MouseUp { b: 3 });
    pause(150);
    let log = take_log();
    let want = ["rdown b1 c1", "rup b1 c1", "odown b2 c1", "odrag b2", "oup b2 c1", "odown b3 c1", "oup b3 c1"];
    results.push(("오른쪽(b1)·가운데(b2, 끌기)·뒤로(b3)".into(), log == want, log.join(", ")));
    // 5) 휠: dy=+120(아래로) → 맥 scrollingDeltaY 음수
    send(InputEvent::Wheel { dx: 0.0, dy: 120.0 });
    pause(150); // 바로 이어 보내면 맥이 스크롤 이벤트를 합친다
    send(InputEvent::Wheel { dx: 60.0, dy: -60.0 });
    pause(150);
    let log = take_log();
    results.push(("휠 방향·크기 (아래로 한 칸 = -100px)".into(), log.first().map(|s| s.starts_with("scroll dy=-100 dx=0")).unwrap_or(false) && log.get(1).map(|s| s.starts_with("scroll dy=50 dx=-50")).unwrap_or(false), log.join(", ")));

    // 6) 입력칸 클릭 → 키 입력
    let (fx, fy) = norm(lay.field_center);
    send(InputEvent::MouseMove { x: fx, y: fy });
    pause(50);
    send(InputEvent::MouseDown { b: 0 });
    send(InputEvent::MouseUp { b: 0 });
    pause(300);
    if !field_focused() {
        // 다른 앱으로 키가 가면 안 되므로 여기서 멈춘다
        close_window();
        let _ = CGWarpMouseCursorPosition(CGPoint::new(saved_cursor.0, saved_cursor.1));
        for (name, pass, detail) in &results {
            println!("[{}] {name} — {detail}", if *pass { "통과" } else { "실패" });
        }
        return Err("시험 창 입력칸에 포커스가 없어 키 입력 시험을 건너뜀 (다른 앱으로 키가 가는 것 방지)".into());
    }
    let has_abc = crate::inputsource::select_id("com.apple.keylayout.ABC") || crate::inputsource::select_id("com.apple.keylayout.US");
    pause(150);
    let key = |send: &mut dyn FnMut(InputEvent), c: &str| {
        send(InputEvent::KeyDown { c: c.into() });
        send(InputEvent::KeyUp { c: c.into() });
    };
    send(InputEvent::KeyDown { c: "ShiftLeft".into() });
    key(&mut send, "KeyH");
    send(InputEvent::KeyUp { c: "ShiftLeft".into() });
    key(&mut send, "KeyI");
    key(&mut send, "Space");
    pause(100);
    send(InputEvent::Text { s: "안녕 TailDesk😀 ".into() });
    pause(200);
    let t1 = field_text();
    results.push(("키 코드(Shift+H, I, Space) + 텍스트(ABC 상태)".into(), has_abc && t1 == "Hi 안녕 TailDesk😀 ", format!("{t1:?}")));
    // 7) 한국어 입력기에서 키 코드 → 한글 조합, 텍스트 → 입력기 우회
    let has_ko = crate::inputsource::select_id("com.apple.inputmethod.Korean.2SetKorean");
    pause(200);
    if has_ko {
        for c in ["KeyG", "KeyK", "KeyS", "Space"] {
            key(&mut send, c);
            pause(20);
        }
        pause(150);
        send(InputEvent::Text { s: "끝!".into() });
        pause(300);
        let t2 = field_text();
        results.push(("한국어 입력기: 키 G,K,S → '한', 텍스트 '끝!' 그대로".into(), t2 == "Hi 안녕 TailDesk😀 한 끝!", format!("{t2:?}")));
        results.push(("텍스트 입력 후 입력 소스 복원(한국어)".into(), crate::inputsource::is_korean_active(), crate::inputsource::current_id()));
        // 8) 한/영(Lang1) 전환
        let before = crate::inputsource::current_id();
        key(&mut send, "Lang1");
        pause(150);
        let mid = crate::inputsource::current_id();
        key(&mut send, "Lang1");
        pause(150);
        let after = crate::inputsource::current_id();
        results.push(("한/영(Lang1) 두 번: 한국어→ABC→한국어".into(), before != mid && after == before && !mid.contains("Korean"), format!("{before} → {mid} → {after}")));
    } else {
        results.push(("한국어 입력기 시험".into(), true, "한국어 입력기가 없어 건너뜀".into()));
    }
    // 9) Cmd+Backspace(줄 처음까지 지우기) → 비우기 (수정키 플래그; 메뉴 없는 시험 앱이라 Cmd+A 대신)
    if !field_focused() {
        close_window();
        let _ = crate::inputsource::select_id(&saved_source);
        let _ = CGWarpMouseCursorPosition(CGPoint::new(saved_cursor.0, saved_cursor.1));
        return Err("시험 도중 포커스를 잃어 중단".into());
    }
    send(InputEvent::KeyDown { c: "MetaLeft".into() });
    key(&mut send, "Backspace");
    send(InputEvent::KeyUp { c: "MetaLeft".into() });
    pause(200);
    let t3 = field_text();
    results.push(("Cmd+Backspace → 빈 칸".into(), t3.is_empty(), format!("{t3:?}")));
    // 10) rel: 수정키 누른 채 끝나도 모두 뗌
    send(InputEvent::KeyDown { c: "ShiftLeft".into() });
    send(InputEvent::MouseDown { b: 0 });
    send(InputEvent::ReleaseAll);
    pause(100);
    let flags = objc2_core_graphics::CGEventSource::flags_state(objc2_core_graphics::CGEventSourceStateID::HIDSystemState).0;
    results.push(("rel 후 Shift 플래그 없음".into(), flags & crate::keymap::FLAG_SHIFT == 0, format!("flags={flags:#x}")));

    // 정리: 입력 소스·창·커서·앞 앱 복원
    if !crate::inputsource::select_id(&saved_source) {
        tracing::warn!("입력 소스 복원 실패: {saved_source}");
    }
    close_window();
    let _ = CGWarpMouseCursorPosition(CGPoint::new(saved_cursor.0, saved_cursor.1));
    if let Some(pid) = saved_front {
        main_sync(move |_| {
            if let Some(app) = objc2_app_kit::NSRunningApplication::runningApplicationWithProcessIdentifier(pid) {
                #[allow(deprecated)]
                app.activateWithOptions(NSApplicationActivationOptions::ActivateIgnoringOtherApps);
            }
            let _ = NSApplication::sharedApplication(MainThreadMarker::new().unwrap());
        });
    }
    pause(200);
    let now_cursor = crate::cursor::cursor_location();
    let mut ok = true;
    for (name, pass, detail) in &results {
        println!("[{}] {name} — {detail}", if *pass { "통과" } else { "실패" });
        ok &= pass;
    }
    println!(
        "정리: 입력 소스 {} (원래 {}), 커서 ({:.0},{:.0}) (원래 ({:.0},{:.0}))",
        crate::inputsource::current_id(),
        saved_source,
        now_cursor.0,
        now_cursor.1,
        saved_cursor.0,
        saved_cursor.1
    );
    if ok {
        Ok(())
    } else {
        Err("입력 시험 일부 실패".into())
    }
}
