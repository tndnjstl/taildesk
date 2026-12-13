//! '원격 연결 중' 배너 — NSPanel (항상 위, 모든 Spaces, 앱을 활성화하지 않음, 화면 위 가운데).
//! sharingType = none + 캡처 필터에서 우리 앱 제외 → 원격 화면엔 안 찍힌다.
//! 세션마다 [끊기] 버튼 → DesktopEvent::KickRequest. 모든 AppKit 작업은 메인 스레드에서.

use std::cell::RefCell;

use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSBackingStoreType, NSBox, NSBoxType, NSButton, NSColor, NSControlSize, NSFont, NSLayoutAttribute, NSLineBreakMode, NSPanel,
    NSScreen, NSStackView, NSStackViewGravity, NSStatusWindowLevel, NSTextField, NSTitlePosition, NSUserInterfaceLayoutOrientation, NSView,
    NSWindowCollectionBehavior, NSWindowSharingType, NSWindowStyleMask,
};
use objc2_foundation::{NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString};
use taildesk_proto::{DesktopEvent, SessionInfo, SessionKind};
use tokio::sync::mpsc::UnboundedSender;

pub struct TargetIvars {
    ids: RefCell<Vec<String>>,
    evt: UnboundedSender<DesktopEvent>,
}

define_class!(
    // SAFETY: NSObject 하위 클래스 제약 없음, Drop 없음.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "TDBannerTarget"]
    #[ivars = TargetIvars]
    pub struct BannerTarget;

    unsafe impl NSObjectProtocol for BannerTarget {}

    impl BannerTarget {
        #[unsafe(method(kick:))]
        fn kick(&self, sender: &NSButton) {
            let i = sender.tag();
            let id = self.ivars().ids.borrow().get(i as usize).cloned();
            if let Some(id) = id {
                tracing::info!("배너에서 세션 끊기: {id}");
                let _ = self.ivars().evt.send(DesktopEvent::KickRequest { id });
            }
        }
    }
);

impl BannerTarget {
    fn new(mtm: MainThreadMarker, evt: UnboundedSender<DesktopEvent>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(TargetIvars { ids: RefCell::new(Vec::new()), evt });
        unsafe { msg_send![super(this), init] }
    }
}

struct Banner {
    panel: Retained<NSPanel>,
    target: Retained<BannerTarget>,
    visible: bool,
}

thread_local! {
    static BANNER: RefCell<Option<Banner>> = const { RefCell::new(None) };
}

/// 배너 갱신 (아무 스레드에서나). 빈 목록이면 숨김. 돌려주는 값 없음 — 새로 보이게 되면 `on_shown` 호출.
pub fn update(sessions: Vec<SessionInfo>, evt: UnboundedSender<DesktopEvent>, on_shown: impl FnOnce() + Send + 'static) {
    DispatchQueue::main().exec_async(move || {
        let mtm = MainThreadMarker::new().expect("메인 스레드");
        let shown = update_main(mtm, &sessions, evt);
        if shown {
            on_shown();
        }
    });
}

/// 한 줄 설명: "macbook-pro(tndnjstl@) · 웹" / "AI · hp-windows(…)"
pub fn describe(s: &SessionInfo) -> String {
    let who = if s.user.is_empty() { s.device.clone() } else { format!("{}({})", s.device, s.user) };
    let who = if who.is_empty() { s.addr.clone() } else { who };
    let app = match s.kind {
        SessionKind::Ai => "AI".to_string(),
        _ => match s.client.app.as_str() {
            "" => String::new(),
            "web" => "웹".into(),
            "mac-app" => "맥 앱".into(),
            "win-app" => "윈도우 앱".into(),
            "android-app" => "안드로이드 앱".into(),
            "cli" => "CLI".into(),
            other => other.into(),
        },
    };
    let mut out = who;
    if !app.is_empty() {
        out.push_str(" · ");
        out.push_str(&app);
    }
    if s.view_only {
        out.push_str(" · 보기 전용");
    }
    out
}

fn label(mtm: MainThreadMarker, text: &str, bold: bool) -> Retained<NSTextField> {
    let l = NSTextField::labelWithString(&NSString::from_str(text), mtm);
    l.setTextColor(Some(&NSColor::whiteColor()));
    let font = if bold { NSFont::boldSystemFontOfSize(13.0) } else { NSFont::systemFontOfSize(12.5) };
    l.setFont(Some(&font));
    l.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    l
}

fn update_main(mtm: MainThreadMarker, sessions: &[SessionInfo], evt: UnboundedSender<DesktopEvent>) -> bool {
    BANNER.with(|cell| {
        let mut slot = cell.borrow_mut();
        if sessions.is_empty() {
            if let Some(b) = slot.as_mut() {
                b.panel.orderOut(None);
                b.visible = false;
            }
            return false;
        }
        if slot.is_none() {
            *slot = Some(create(mtm, evt));
        }
        let b = slot.as_mut().unwrap();
        *b.target.ivars().ids.borrow_mut() = sessions.iter().map(|s| s.id.clone()).collect();

        // 내용: 제목 + 세션 줄(설명 + [끊기])
        let stack = NSStackView::new(mtm);
        stack.setOrientation(NSUserInterfaceLayoutOrientation::Vertical);
        // 줄들이 가장 넓은 줄 폭에 맞춰 늘어나 [끊기] 버튼이 오른쪽에 나란히 선다
        stack.setAlignment(NSLayoutAttribute::Width);
        stack.setSpacing(4.0);
        let title = if sessions.len() == 1 { "TailDesk 원격 연결 중".to_string() } else { format!("TailDesk 원격 연결 중 ({}명)", sessions.len()) };
        let title_row = NSStackView::new(mtm);
        title_row.setOrientation(NSUserInterfaceLayoutOrientation::Horizontal);
        title_row.addView_inGravity(&label(mtm, &title, true), NSStackViewGravity::Leading);
        stack.addArrangedSubview(&title_row);
        for (i, s) in sessions.iter().enumerate() {
            let row = NSStackView::new(mtm);
            row.setOrientation(NSUserInterfaceLayoutOrientation::Horizontal);
            row.setSpacing(10.0);
            row.addView_inGravity(&label(mtm, &describe(s), false), NSStackViewGravity::Leading);
            let btn = unsafe {
                NSButton::buttonWithTitle_target_action(&NSString::from_str("끊기"), Some(&*b.target as &AnyObject), Some(sel!(kick:)), mtm)
            };
            btn.setTag(i as isize);
            btn.setControlSize(NSControlSize::Small);
            btn.setFont(Some(&NSFont::systemFontOfSize(11.0)));
            row.addView_inGravity(&btn, NSStackViewGravity::Trailing);
            stack.addArrangedSubview(&row);
        }
        let boxv = NSBox::new(mtm);
        boxv.setBoxType(NSBoxType::Custom);
        boxv.setTitlePosition(NSTitlePosition::NoTitle);
        boxv.setBorderWidth(0.0);
        boxv.setCornerRadius(10.0);
        boxv.setFillColor(&NSColor::colorWithWhite_alpha(0.08, 0.88));
        boxv.setContentViewMargins(NSSize::new(14.0, 8.0));
        boxv.setContentView(Some(&stack));
        let fit = stack.fittingSize();
        let (w, h) = ((fit.width + 28.0).clamp(220.0, 900.0), fit.height + 16.0);

        // 위치: 주 화면(메뉴 막대 있는 화면) 위 가운데
        let screens = NSScreen::screens(mtm);
        let screen = screens.firstObject().or_else(|| NSScreen::mainScreen(mtm));
        let vf = screen.map(|s| s.visibleFrame()).unwrap_or(NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1440.0, 900.0)));
        let x = vf.origin.x + (vf.size.width - w) / 2.0;
        let y = vf.origin.y + vf.size.height - h - 6.0;
        b.panel.setContentView(Some(&boxv as &NSView));
        b.panel.setFrame_display(NSRect::new(NSPoint::new(x.round(), y.round()), NSSize::new(w.round(), h.round())), true);
        b.panel.orderFrontRegardless();
        let newly = !b.visible;
        b.visible = true;
        newly
    })
}

fn create(mtm: MainThreadMarker, evt: UnboundedSender<DesktopEvent>) -> Banner {
    let style = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
    let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
        NSPanel::alloc(mtm),
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(300.0, 40.0)),
        style,
        NSBackingStoreType::Buffered,
        false,
    );
    panel.setLevel(NSStatusWindowLevel);
    panel.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::Stationary
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::IgnoresCycle,
    );
    // 화면 공유·캡처에서 제외 (TAILDESK_DEBUG_SHOW_BANNER=1 이면 모양 확인용으로 찍히게)
    if !crate::shared::debug_show_banner() {
        panel.setSharingType(NSWindowSharingType::None);
    }
    panel.setFloatingPanel(true);
    panel.setBecomesKeyOnlyIfNeeded(true);
    panel.setHidesOnDeactivate(false);
    panel.setWorksWhenModal(true);
    panel.setOpaque(false);
    panel.setBackgroundColor(Some(&NSColor::clearColor()));
    panel.setHasShadow(true);
    panel.setMovableByWindowBackground(true);
    unsafe { panel.setReleasedWhenClosed(false) };
    Banner { panel, target: BannerTarget::new(mtm, evt), visible: false }
}
