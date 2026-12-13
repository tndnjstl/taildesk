//! '원격 연결 중' 배너 — NSPanel (항상 위, 모든 Spaces, 앱을 활성화하지 않음, 화면 위 가운데).
//! sharingType = none + 캡처 필터에서 우리 앱 제외 → 원격 화면엔 안 찍힌다.
//! 세션마다 [끊기] 버튼 → DesktopEvent::KickRequest. 모든 AppKit 작업은 메인 스레드에서.
//!
//! 채팅: 시청자 메시지가 오면 배너 아래에 대화(최근 몇 줄)와 답장 칸을 펼쳐 **표시만** 한다.
//! 패널은 nonactivatingPanel + becomesKeyOnlyIfNeeded 라서 앱을 활성화하지 않고, 사용자가 답장 칸을
//! 직접 클릭했을 때만 key 가 된다 (코드에서 makeKey·activate·앞으로 가져오기를 하지 않음).
//! Enter/[보내기] → DesktopEvent::ChatReply. 시청자가 모두 나가 배너가 숨으면 대화도 지운다.

use std::cell::RefCell;
use std::collections::VecDeque;

use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAutoresizingMaskOptions, NSBackingStoreType, NSBox, NSBoxType, NSButton, NSColor, NSControlSize, NSFont, NSLayoutAttribute,
    NSLineBreakMode, NSPanel, NSResponder, NSScreen, NSStackView, NSStackViewGravity, NSStatusWindowLevel, NSTextField, NSTitlePosition,
    NSUserInterfaceLayoutOrientation, NSView, NSWindow, NSWindowCollectionBehavior, NSWindowSharingType, NSWindowStyleMask,
};
use objc2_foundation::{NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString};
use taildesk_proto::{ChatMessage, DesktopEvent, SessionInfo, SessionKind};
use tokio::sync::mpsc::UnboundedSender;

/// 배너에 보이는 대화 줄 수
const CHAT_LINES: usize = 6;
/// 한 메시지를 배너에 보이는 최대 글자 수
const CHAT_LINE_CHARS: usize = 300;
/// 대화 영역 폭(pt)
const CHAT_WIDTH: f64 = 360.0;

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

        /// 답장 칸 Enter 또는 [보내기]
        #[unsafe(method(send:))]
        fn send(&self, _sender: Option<&AnyObject>) {
            // 배너 상태를 빌린 채로 불릴 수 있으니 다음 차례에 처리
            DispatchQueue::main().exec_async(send_main);
        }

        /// [채팅] 펼치기/접기
        #[unsafe(method(toggleChat:))]
        fn toggle_chat(&self, _sender: Option<&AnyObject>) {
            DispatchQueue::main().exec_async(toggle_main);
        }
    }
);

impl BannerTarget {
    fn new(mtm: MainThreadMarker, evt: UnboundedSender<DesktopEvent>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(TargetIvars { ids: RefCell::new(Vec::new()), evt });
        unsafe { msg_send![super(this), init] }
    }
}

define_class!(
    // SAFETY: NSPanel 하위 클래스, 재정의는 BOOL 을 돌려주는 조회 메서드뿐, Drop 없음.
    #[unsafe(super(NSPanel, NSWindow, NSResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "TDBannerPanel"]
    pub struct BannerPanel;

    unsafe impl NSObjectProtocol for BannerPanel {}

    impl BannerPanel {
        /// 경계 없는 패널은 기본적으로 key 가 못 된다. becomesKeyOnlyIfNeeded 와 함께 써서
        /// 답장 칸(needsPanelToBecomeKey)을 직접 클릭했을 때만 key 가 되게 한다. 버튼 클릭은 key 를 가져가지 않음.
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool {
            true
        }

        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main(&self) -> bool {
            false
        }
    }
);

impl BannerPanel {
    fn new(mtm: MainThreadMarker, rect: NSRect, style: NSWindowStyleMask) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(());
        unsafe { msg_send![super(this), initWithContentRect: rect, styleMask: style, backing: NSBackingStoreType::Buffered, defer: false] }
    }
}

struct Banner {
    panel: Retained<BannerPanel>,
    target: Retained<BannerTarget>,
    visible: bool,
    /// 세로: 제목 줄·세션 줄(`rows`, 갱신마다 새로) + 대화(`chat`, 계속 유지 — 입력 중인 글자와 포커스를 잃지 않게)
    root: Retained<NSStackView>,
    rows: Vec<Retained<NSStackView>>,
    chat: Retained<NSStackView>,
    log_label: Retained<NSTextField>,
    input: Retained<NSTextField>,
    log: VecDeque<String>,
    chat_open: bool,
    sessions: Vec<SessionInfo>,
}

thread_local! {
    static BANNER: RefCell<Option<Banner>> = const { RefCell::new(None) };
}

/// 배너 갱신 (아무 스레드에서나). 빈 목록이면 숨김. 돌려주는 값 없음 — 새로 보이게 되면 `on_shown` 호출.
pub fn update(sessions: Vec<SessionInfo>, evt: UnboundedSender<DesktopEvent>, on_shown: impl FnOnce() + Send + 'static) {
    DispatchQueue::main().exec_async(move || {
        let mtm = MainThreadMarker::new().expect("메인 스레드");
        let shown = update_main(mtm, sessions, evt);
        if shown {
            on_shown();
        }
    });
}

/// 시청자가 보낸 채팅 (아무 스레드에서나). 배너가 보일 때만 대화 영역을 펼쳐 표시한다 — 포커스·활성화는 건드리지 않음.
pub fn chat(msg: ChatMessage) {
    DispatchQueue::main().exec_async(move || {
        let mtm = MainThreadMarker::new().expect("메인 스레드");
        chat_main(mtm, &msg);
    });
}

/// 시험용: 메인 스레드에서 배너 상태 (보임, key 인가, 대화 펼침, 대화 줄 수)
pub fn probe(f: impl FnOnce(bool, bool, bool, usize) + Send + 'static) {
    DispatchQueue::main().exec_async(move || {
        BANNER.with(|cell| match cell.borrow().as_ref() {
            Some(b) => f(b.visible, b.panel.isKeyWindow(), b.chat_open, b.log.len()),
            None => f(false, false, false, 0),
        })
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

/// 대화 한 줄: "보낸 사람: 내용" (줄바꿈은 공백으로, 너무 길면 자름)
pub fn chat_line(from: &str, text: &str) -> String {
    let one: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut cut: String = one.chars().take(CHAT_LINE_CHARS).collect();
    if one.chars().count() > CHAT_LINE_CHARS {
        cut.push('…');
    }
    format!("{from}: {cut}")
}

fn label(mtm: MainThreadMarker, text: &str, bold: bool) -> Retained<NSTextField> {
    let l = NSTextField::labelWithString(&NSString::from_str(text), mtm);
    l.setTextColor(Some(&NSColor::whiteColor()));
    let font = if bold { NSFont::boldSystemFontOfSize(13.0) } else { NSFont::systemFontOfSize(12.5) };
    l.setFont(Some(&font));
    l.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    l
}

fn small_button(mtm: MainThreadMarker, title: &str, target: &BannerTarget, action: objc2::runtime::Sel) -> Retained<NSButton> {
    let btn = unsafe { NSButton::buttonWithTitle_target_action(&NSString::from_str(title), Some(target as &AnyObject), Some(action), mtm) };
    btn.setControlSize(NSControlSize::Small);
    btn.setFont(Some(&NSFont::systemFontOfSize(11.0)));
    btn
}

fn update_main(mtm: MainThreadMarker, sessions: Vec<SessionInfo>, evt: UnboundedSender<DesktopEvent>) -> bool {
    BANNER.with(|cell| {
        let mut slot = cell.borrow_mut();
        if sessions.is_empty() {
            if let Some(b) = slot.as_mut() {
                b.panel.orderOut(None);
                b.visible = false;
                b.sessions.clear();
                // 대화는 이번 연결 동안만 — 다음 연결에 남기지 않음
                b.log.clear();
                b.chat_open = false;
                b.chat.setHidden(true);
                b.input.setStringValue(&NSString::from_str(""));
                refresh_log(b);
            }
            return false;
        }
        if slot.is_none() {
            *slot = Some(create(mtm, evt));
        }
        let b = slot.as_mut().unwrap();
        *b.target.ivars().ids.borrow_mut() = sessions.iter().map(|s| s.id.clone()).collect();
        b.sessions = sessions;
        rebuild_top(mtm, b);
        relayout(mtm, b);
        b.panel.orderFrontRegardless();
        let newly = !b.visible;
        b.visible = true;
        newly
    })
}

/// 제목 줄([채팅] 버튼) + 세션 줄(설명 + [끊기])을 새로 만들어 대화 영역 위에 넣는다
fn rebuild_top(mtm: MainThreadMarker, b: &mut Banner) {
    for r in b.rows.drain(..) {
        b.root.removeArrangedSubview(&r);
        r.removeFromSuperview();
    }
    let mut rows = Vec::new();
    let n = b.sessions.len();
    let title = if n == 1 { "TailDesk 원격 연결 중".to_string() } else { format!("TailDesk 원격 연결 중 ({n}명)") };
    let title_row = NSStackView::new(mtm);
    title_row.setOrientation(NSUserInterfaceLayoutOrientation::Horizontal);
    title_row.setSpacing(10.0);
    title_row.addView_inGravity(&label(mtm, &title, true), NSStackViewGravity::Leading);
    let chat_btn = small_button(mtm, if b.chat_open { "채팅 접기" } else { "채팅" }, &b.target, sel!(toggleChat:));
    title_row.addView_inGravity(&chat_btn, NSStackViewGravity::Trailing);
    rows.push(title_row);
    for (i, s) in b.sessions.iter().enumerate() {
        let row = NSStackView::new(mtm);
        row.setOrientation(NSUserInterfaceLayoutOrientation::Horizontal);
        row.setSpacing(10.0);
        row.addView_inGravity(&label(mtm, &describe(s), false), NSStackViewGravity::Leading);
        let btn = small_button(mtm, "끊기", &b.target, sel!(kick:));
        btn.setTag(i as isize);
        row.addView_inGravity(&btn, NSStackViewGravity::Trailing);
        rows.push(row);
    }
    // 줄들이 가장 넓은 줄 폭에 맞춰 늘어나 [끊기] 버튼이 오른쪽에 나란히 선다
    for (i, r) in rows.iter().enumerate() {
        b.root.insertArrangedSubview_atIndex(r, i as isize);
        pin_width(&b.root, r);
    }
    // 대화 영역은 세션 줄과 조금 띄움
    if let Some(last) = rows.last() {
        b.root.setCustomSpacing_afterView(10.0, last);
    }
    b.rows = rows;
}

/// 줄을 root 의 양쪽 끝에 붙임 (가장 넓은 줄에 맞춰 모두 늘어남)
fn pin_width(root: &NSStackView, v: &NSView) {
    v.leadingAnchor().constraintEqualToAnchor(&root.leadingAnchor()).setActive(true);
    v.trailingAnchor().constraintEqualToAnchor(&root.trailingAnchor()).setActive(true);
}

fn refresh_log(b: &Banner) {
    let (text, color) = if b.log.is_empty() {
        ("아직 대화가 없습니다. 아래 칸을 눌러 시청자에게 보낼 말을 입력하세요.".to_string(), NSColor::colorWithWhite_alpha(0.75, 1.0))
    } else {
        (b.log.iter().cloned().collect::<Vec<_>>().join("\n"), NSColor::whiteColor())
    };
    b.log_label.setStringValue(&NSString::from_str(&text));
    b.log_label.setTextColor(Some(&color));
}

/// 내용에 맞춰 크기 조정. 처음 보일 땐 주 화면 위 가운데, 이미 보이면 (사용자가 옮겼을 수 있으니) 윗변·가운데 유지.
/// 창을 앞으로 가져오거나 key 로 만들지 않는다.
fn relayout(mtm: MainThreadMarker, b: &Banner) {
    let fit = b.root.fittingSize();
    let (w, h) = ((fit.width + 28.0).clamp(220.0, 900.0).round(), (fit.height + 16.0).round());
    let (x, y) = if b.visible {
        let f = b.panel.frame();
        (f.origin.x + (f.size.width - w) / 2.0, f.origin.y + f.size.height - h)
    } else {
        // 주 화면(메뉴 막대 있는 화면) 위 가운데
        let screens = NSScreen::screens(mtm);
        let screen = screens.firstObject().or_else(|| NSScreen::mainScreen(mtm));
        let vf = screen.map(|s| s.visibleFrame()).unwrap_or(NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1440.0, 900.0)));
        (vf.origin.x + (vf.size.width - w) / 2.0, vf.origin.y + vf.size.height - h - 6.0)
    };
    b.panel.setFrame_display(NSRect::new(NSPoint::new(x.round(), y.round()), NSSize::new(w, h)), true);
}

fn chat_main(mtm: MainThreadMarker, msg: &ChatMessage) {
    BANNER.with(|cell| {
        let mut slot = cell.borrow_mut();
        let Some(b) = slot.as_mut().filter(|b| b.visible) else {
            tracing::info!("배너가 없어 채팅을 표시하지 않음");
            return;
        };
        b.log.push_back(chat_line(&msg.from, &msg.text));
        while b.log.len() > CHAT_LINES {
            b.log.pop_front();
        }
        refresh_log(b);
        if !b.chat_open {
            b.chat_open = true;
            b.chat.setHidden(false);
            rebuild_top(mtm, b);
        }
        relayout(mtm, b);
    });
}

fn send_main() {
    let Some(mtm) = MainThreadMarker::new() else { return };
    BANNER.with(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else { return };
        let Some(b) = slot.as_mut().filter(|b| b.visible) else { return };
        let text = b.input.stringValue().to_string();
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        tracing::info!("배너에서 채팅 답장 ({} 글자)", text.chars().count());
        let _ = b.target.ivars().evt.send(DesktopEvent::ChatReply { text: text.to_string() });
        b.log.push_back(chat_line("나", text));
        while b.log.len() > CHAT_LINES {
            b.log.pop_front();
        }
        b.input.setStringValue(&NSString::from_str(""));
        refresh_log(b);
        relayout(mtm, b);
    });
}

fn toggle_main() {
    let Some(mtm) = MainThreadMarker::new() else { return };
    BANNER.with(|cell| {
        let Ok(mut slot) = cell.try_borrow_mut() else { return };
        let Some(b) = slot.as_mut().filter(|b| b.visible) else { return };
        b.chat_open = !b.chat_open;
        if !b.chat_open {
            // 접을 때 답장 칸에 있던 포커스를 내려놓음 (패널은 key 를 잃을 뿐, 다른 창을 활성화하지는 않음)
            b.panel.makeFirstResponder(None);
        }
        b.chat.setHidden(!b.chat_open);
        rebuild_top(mtm, b);
        relayout(mtm, b);
    });
}

fn create(mtm: MainThreadMarker, evt: UnboundedSender<DesktopEvent>) -> Banner {
    let style = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
    let panel = BannerPanel::new(mtm, NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(300.0, 40.0)), style);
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
    // 답장 칸처럼 key 가 필요한 곳을 직접 클릭했을 때만 key (버튼 클릭은 해당 없음)
    panel.setBecomesKeyOnlyIfNeeded(true);
    panel.setHidesOnDeactivate(false);
    panel.setWorksWhenModal(true);
    panel.setOpaque(false);
    panel.setBackgroundColor(Some(&NSColor::clearColor()));
    panel.setHasShadow(true);
    panel.setMovableByWindowBackground(true);
    unsafe { panel.setReleasedWhenClosed(false) };
    let target = BannerTarget::new(mtm, evt);

    // 대화 영역: 최근 대화 + [답장 칸][보내기]
    let log_label = NSTextField::wrappingLabelWithString(&NSString::from_str(""), mtm);
    log_label.setFont(Some(&NSFont::systemFontOfSize(12.5)));
    log_label.setPreferredMaxLayoutWidth(CHAT_WIDTH);
    log_label.setSelectable(false);
    let input = NSTextField::textFieldWithString(&NSString::from_str(""), mtm);
    input.setPlaceholderString(Some(&NSString::from_str("시청자에게 답장 (Enter 로 보내기)")));
    input.setFont(Some(&NSFont::systemFontOfSize(12.5)));
    input.setUsesSingleLineMode(true);
    if let Some(c) = input.cell() {
        // 다른 곳을 눌러 편집이 끝났다고 보내지 않게 (Enter 일 때만)
        c.setSendsActionOnEndEditing(false);
    }
    unsafe {
        input.setTarget(Some(&*target as &AnyObject));
        input.setAction(Some(sel!(send:)));
    }
    input.widthAnchor().constraintEqualToConstant(CHAT_WIDTH - 70.0).setActive(true);
    let send_btn = small_button(mtm, "보내기", &target, sel!(send:));
    let reply = NSStackView::new(mtm);
    reply.setOrientation(NSUserInterfaceLayoutOrientation::Horizontal);
    reply.setSpacing(6.0);
    reply.addView_inGravity(&input, NSStackViewGravity::Leading);
    reply.addView_inGravity(&send_btn, NSStackViewGravity::Trailing);
    let chat = NSStackView::new(mtm);
    chat.setOrientation(NSUserInterfaceLayoutOrientation::Vertical);
    chat.setAlignment(NSLayoutAttribute::Leading);
    chat.setSpacing(6.0);
    chat.addArrangedSubview(&log_label);
    chat.addArrangedSubview(&reply);
    chat.setHidden(true);

    let root = NSStackView::new(mtm);
    root.setOrientation(NSUserInterfaceLayoutOrientation::Vertical);
    root.setAlignment(NSLayoutAttribute::Leading);
    root.setSpacing(4.0);
    root.addArrangedSubview(&chat);
    pin_width(&root, &chat);
    root.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable);

    let boxv = NSBox::new(mtm);
    boxv.setBoxType(NSBoxType::Custom);
    boxv.setTitlePosition(NSTitlePosition::NoTitle);
    boxv.setBorderWidth(0.0);
    boxv.setCornerRadius(10.0);
    boxv.setFillColor(&NSColor::colorWithWhite_alpha(0.08, 0.88));
    boxv.setContentViewMargins(NSSize::new(14.0, 8.0));
    boxv.setContentView(Some(&root as &NSView));
    panel.setContentView(Some(&boxv as &NSView));
    let b = Banner { panel, target, visible: false, root, rows: Vec::new(), chat, log_label, input, log: VecDeque::new(), chat_open: false, sessions: Vec::new() };
    refresh_log(&b);
    b
}

#[cfg(test)]
mod tests {
    use super::chat_line;

    #[test]
    fn chat_lines() {
        assert_eq!(chat_line("민수", "안녕\n하세요  "), "민수: 안녕 하세요");
        let long = "가".repeat(400);
        let l = chat_line("a", &long);
        assert_eq!(l.chars().count(), 3 + 300 + 1);
        assert!(l.ends_with('…'));
    }
}
