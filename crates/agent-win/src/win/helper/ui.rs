//! UI 스레드: '원격 연결 중' 배너 + 채팅 창 + 클립보드 감시/쓰기.
//!
//! - 배너: 항상 위·활성화 안 됨·작업 표시줄에 안 보임, 화면 위 가운데, 맑은 고딕, [채팅] 버튼과 세션마다 [끊기] 버튼.
//!   `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)` 로 원격 화면엔 안 찍힌다. 세션 0개면 숨김.
//! - 채팅 창: [`super::chat`] (새 메시지는 표시만, 포커스를 가져가지 않음).
//! - 클립보드: 메시지 전용 창 + `AddClipboardFormatListener`. CF_UNICODETEXT 가 바뀌면 `Clipboard` 이벤트
//!   (우리가 넣은 값은 되돌려 보내지 않음). 텍스트 없이 이미지만 있으면(시청자가 있을 때만) PNG 로 바꿔
//!   `ClipboardImage` 이벤트 ([`super::clipimg`]).
//! - 이 스레드는 winsta0\default 에 남는다 (창이 있는 스레드는 데스크톱을 옮길 수 없음).

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use taildesk_proto::{ChatMessage, DesktopEvent, SessionInfo, SessionKind};
use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen, CreateSolidBrush, DeleteDC, DeleteObject,
    DrawTextW, EndPaint, FillRect, GetDC, GetMonitorInfoW, GetTextExtentPoint32W, InvalidateRect, MonitorFromPoint, ReleaseDC,
    RoundRect, SelectObject, SetBkMode, SetTextColor, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DT_CENTER,
    DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, FF_DONTCARE, FW_NORMAL, FW_SEMIBOLD, HDC, HFONT, HGDIOBJ, MONITORINFO,
    MONITOR_DEFAULTTOPRIMARY, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, SRCCOPY, TRANSPARENT,
};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber, OpenClipboard,
    RemoveClipboardFormatListener, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, GetWindowDisplayAffinity, KillTimer, LoadCursorW, PostMessageW,
    PostQuitMessage, RegisterClassExW, SetCursor, SetTimer, SetWindowDisplayAffinity, SetWindowPos, ShowWindow, TranslateMessage,
    HWND_MESSAGE, HWND_TOPMOST, IDC_ARROW, IDC_HAND, MA_NOACTIVATE, MSG, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW,
    SW_HIDE, WDA_EXCLUDEFROMCAPTURE, WDA_MONITOR, WINDOW_DISPLAY_AFFINITY, WINDOW_EX_STYLE, WM_APP, WM_CLIPBOARDUPDATE, WM_DESTROY, WM_DISPLAYCHANGE,
    WM_DPICHANGED, WM_ERASEBKGND, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_NCHITTEST,
    WM_PAINT, WM_SETCURSOR, WM_TIMER, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, HTCLIENT,
};

use super::EventTx;
use crate::win::util::wide;

pub enum UiCmd {
    Banner(Vec<SessionInfo>),
    Chat(ChatMessage),
    SetClipboardImage(Vec<u8>),
    SetClipboard(String),
    GetClipboard(u64),
    Quit,
}

const WM_UICMD: u32 = WM_APP + 1;
const WM_MOUSELEAVE: u32 = 0x02A3;
const TIMER_TOPMOST: usize = 1;
const CLIP_MAX: usize = 4 * 1024 * 1024;
/// 배너의 [채팅] 버튼 id
const CHAT_BUTTON: &str = "__chat";

/// UI 스레드로 명령 보내기
#[derive(Clone)]
pub struct UiHandle {
    queue: Arc<Mutex<VecDeque<UiCmd>>>,
    hwnd: Arc<Mutex<isize>>,
}

impl UiHandle {
    pub fn send(&self, cmd: UiCmd) {
        if let Ok(mut q) = self.queue.lock() {
            q.push_back(cmd);
        }
        let h = self.hwnd.lock().map(|g| *g).unwrap_or(0);
        if h != 0 {
            unsafe {
                let _ = PostMessageW(Some(HWND(h as *mut _)), WM_UICMD, WPARAM(0), LPARAM(0));
            }
        }
    }
}

struct Button {
    id: String,
    rect: RECT,
}

struct UiState {
    events: EventTx,
    queue: Arc<Mutex<VecDeque<UiCmd>>>,
    msg_hwnd: HWND,
    banner: HWND,
    /// 배너에 걸어 둔 표시 속성 (WDA_EXCLUDEFROMCAPTURE, 안 되면 WDA_MONITOR)
    affinity: WINDOW_DISPLAY_AFFINITY,
    sessions: Vec<SessionInfo>,
    buttons: Vec<Button>,
    hover: Option<usize>,
    pressed: Option<usize>,
    tracking: bool,
    dpi: u32,
    size: (i32, i32),
    font: HFONT,
    font_bold: HFONT,
    font_dpi: u32,
    /// 우리가 넣은 클립보드 텍스트와 그때의 시퀀스 번호 (되돌려 보내지 않기)
    our_clip: Option<(String, u32)>,
    last_clip_sent: Option<String>,
    /// 마지막으로 보낸 클립보드 이미지의 시퀀스 번호
    last_image_seq: Option<u32>,
}

thread_local! {
    static STATE: RefCell<Option<UiState>> = const { RefCell::new(None) };
}

fn with_state<R>(f: impl FnOnce(&mut UiState) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

pub fn spawn(events: EventTx) -> UiHandle {
    let handle = UiHandle { queue: Arc::new(Mutex::new(VecDeque::new())), hwnd: Arc::new(Mutex::new(0)) };
    let h2 = handle.clone();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<()>();
    std::thread::Builder::new()
        .name("ui".into())
        .spawn(move || {
            if let Err(e) = ui_thread(events, h2, ready_tx) {
                tracing::error!("UI 스레드 실패: {e}");
            }
        })
        .expect("ui thread");
    let _ = ready_rx.recv_timeout(std::time::Duration::from_secs(5));
    handle
}

fn ui_thread(events: EventTx, handle: UiHandle, ready: std::sync::mpsc::Sender<()>) -> anyhow::Result<()> {
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        let cls_msg = w!("TailDeskHelperMsg");
        let cls_banner = w!("TailDeskBanner");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(msg_proc),
            hInstance: hinst.into(),
            lpszClassName: cls_msg,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let wc2 = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(banner_proc),
            hInstance: hinst.into(),
            lpszClassName: cls_banner,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassExW(&wc2);
        let msg_hwnd = CreateWindowExW(WINDOW_EX_STYLE(0), cls_msg, w!("TailDesk"), Default::default(), 0, 0, 0, 0, Some(HWND_MESSAGE), None, Some(hinst.into()), None)?;
        let banner = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            cls_banner,
            w!("TailDesk 원격 연결 중"),
            WS_POPUP,
            0,
            0,
            10,
            10,
            None,
            None,
            Some(hinst.into()),
            None,
        )?;
        let affinity = if SetWindowDisplayAffinity(banner, WDA_EXCLUDEFROMCAPTURE).is_ok() {
            WDA_EXCLUDEFROMCAPTURE
        } else {
            tracing::warn!("WDA_EXCLUDEFROMCAPTURE 실패 → WDA_MONITOR");
            let _ = SetWindowDisplayAffinity(banner, WDA_MONITOR);
            WDA_MONITOR
        };
        if let Err(e) = super::chat::create(hinst.into(), events.clone()) {
            tracing::warn!("채팅 창 만들기 실패: {e}");
        }
        let pref = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(banner, DWMWA_WINDOW_CORNER_PREFERENCE, (&pref as *const windows::Win32::Graphics::Dwm::DWM_WINDOW_CORNER_PREFERENCE).cast(), std::mem::size_of_val(&pref) as u32);
        if let Err(e) = AddClipboardFormatListener(msg_hwnd) {
            tracing::warn!("클립보드 감시 등록 실패: {e}");
        }
        STATE.with(|s| {
            *s.borrow_mut() = Some(UiState {
                events,
                queue: handle.queue.clone(),
                msg_hwnd,
                banner,
                affinity,
                sessions: Vec::new(),
                buttons: Vec::new(),
                hover: None,
                pressed: None,
                tracking: false,
                dpi: 96,
                size: (0, 0),
                font: HFONT::default(),
                font_bold: HFONT::default(),
                font_dpi: 0,
                our_clip: None,
                last_clip_sent: None,
                last_image_seq: None,
            })
        });
        if let Ok(mut g) = handle.hwnd.lock() {
            *g = msg_hwnd.0 as isize;
        }
        let _ = ready.send(());
        // 핸들이 정해지기 전에 쌓인 명령 처리
        drain_queue();
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if super::chat::filter(&msg) {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = RemoveClipboardFormatListener(msg_hwnd);
        super::chat::destroy();
        with_state(|s| {
            let _ = DestroyWindow(s.banner);
            free_fonts(s);
        });
        let _ = DestroyWindow(msg_hwnd);
        STATE.with(|s| *s.borrow_mut() = None);
    }
    Ok(())
}

fn drain_queue() {
    loop {
        let cmd = with_state(|s| s.queue.lock().ok().and_then(|mut q| q.pop_front())).flatten();
        let Some(cmd) = cmd else { break };
        match cmd {
            UiCmd::Banner(list) => {
                if list.is_empty() {
                    super::chat::reset();
                }
                set_banner(list);
            }
            UiCmd::Chat(m) => super::chat::on_message(m),
            UiCmd::SetClipboardImage(png) => {
                let hwnd = with_state(|s| s.msg_hwnd);
                if let Some(h) = hwnd {
                    match super::clipimg::write_png(h, &png) {
                        Ok(()) => {
                            let seq = unsafe { GetClipboardSequenceNumber() };
                            with_state(|s| s.our_clip = Some((String::new(), seq)));
                            tracing::info!("클립보드 ← 이미지 ({} 바이트)", png.len());
                        }
                        Err(e) => tracing::warn!("클립보드 이미지 쓰기 실패: {e}"),
                    }
                }
            }
            UiCmd::SetClipboard(text) => {
                let hwnd = with_state(|s| s.msg_hwnd);
                if let Some(h) = hwnd {
                    match write_clipboard(h, &text) {
                        Ok(()) => {
                            let seq = unsafe { GetClipboardSequenceNumber() };
                            with_state(|s| {
                                s.our_clip = Some((text.clone(), seq));
                                s.last_clip_sent = Some(text);
                            });
                        }
                        Err(e) => tracing::warn!("클립보드 쓰기 실패: {e}"),
                    }
                }
            }
            UiCmd::GetClipboard(req) => {
                let hwnd = with_state(|s| s.msg_hwnd);
                let text = hwnd.and_then(read_clipboard);
                with_state(|s| {
                    let _ = s.events.send(DesktopEvent::ClipboardReply { req, text });
                });
            }
            UiCmd::Quit => unsafe { PostQuitMessage(0) },
        }
    }
}

// ---------------- 클립보드 ----------------

pub(super) fn open_clip(hwnd: HWND) -> bool {
    for _ in 0..10 {
        if unsafe { OpenClipboard(Some(hwnd)) }.is_ok() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    false
}

fn read_clipboard(hwnd: HWND) -> Option<String> {
    if !open_clip(hwnd) {
        return None;
    }
    let out = unsafe {
        (|| {
            let h = GetClipboardData(CF_UNICODETEXT.0 as u32).ok()?;
            let g = HGLOBAL(h.0);
            let p = GlobalLock(g) as *const u16;
            if p.is_null() {
                return None;
            }
            let max = GlobalSize(g) / 2;
            let mut n = 0;
            while n < max && *p.add(n) != 0 {
                n += 1;
            }
            let s = if n * 2 <= CLIP_MAX * 2 { Some(String::from_utf16_lossy(std::slice::from_raw_parts(p, n))) } else { None };
            let _ = GlobalUnlock(g);
            s
        })()
    };
    unsafe {
        let _ = CloseClipboard();
    }
    out
}

fn write_clipboard(hwnd: HWND, text: &str) -> anyhow::Result<()> {
    let w = wide(text);
    if !open_clip(hwnd) {
        anyhow::bail!("OpenClipboard 실패");
    }
    let r = unsafe {
        (|| -> anyhow::Result<()> {
            EmptyClipboard()?;
            let g = GlobalAlloc(GMEM_MOVEABLE, w.len() * 2)?;
            let p = GlobalLock(g) as *mut u16;
            if p.is_null() {
                let _ = windows::Win32::Foundation::GlobalFree(Some(g));
                anyhow::bail!("GlobalLock 실패");
            }
            std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
            let _ = GlobalUnlock(g);
            // 성공하면 메모리 소유권은 시스템으로, 실패하면 직접 해제
            if let Err(e) = SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(g.0))) {
                let _ = windows::Win32::Foundation::GlobalFree(Some(g));
                return Err(e.into());
            }
            Ok(())
        })()
    };
    unsafe {
        let _ = CloseClipboard();
    }
    r
}

fn on_clipboard_update() {
    let Some(hwnd) = with_state(|s| s.msg_hwnd) else { return };
    let seq = unsafe { GetClipboardSequenceNumber() };
    let ours = with_state(|s| s.our_clip.as_ref().is_some_and(|(_, sq)| *sq == seq)).unwrap_or(false);
    if ours {
        return;
    }
    if super::clipimg::image_only_available() {
        on_clipboard_image(hwnd, seq);
        return;
    }
    let Some(text) = read_clipboard(hwnd) else { return };
    if text.len() > CLIP_MAX {
        return;
    }
    with_state(|s| {
        if s.our_clip.as_ref().is_some_and(|(t, _)| *t == text) || s.last_clip_sent.as_ref() == Some(&text) {
            return;
        }
        s.our_clip = None;
        s.last_clip_sent = Some(text.clone());
        let _ = s.events.send(DesktopEvent::Clipboard { text });
    });
}

/// 텍스트 없이 이미지만 복사됨: 시청자가 있으면 PNG 로 바꿔 보냄 (변환은 다른 스레드)
fn on_clipboard_image(hwnd: HWND, seq: u32) {
    let send = with_state(|s| !s.sessions.is_empty() && s.last_image_seq != Some(seq)).unwrap_or(false);
    if !send {
        return;
    }
    with_state(|s| s.last_image_seq = Some(seq));
    let Some(raw) = super::clipimg::read_raw(hwnd) else { return };
    let Some(events) = with_state(|s| s.events.clone()) else { return };
    let _ = std::thread::Builder::new().name("clipimg".into()).spawn(move || match super::clipimg::raw_to_png(raw) {
        Some((png, width, height)) => {
            tracing::info!("클립보드 → 이미지 {width}x{height} ({} 바이트)", png.len());
            let _ = events.send(DesktopEvent::ClipboardImage { png, width, height });
        }
        None => tracing::info!("클립보드 이미지를 읽지 못함(형식·크기)"),
    });
}

unsafe extern "system" fn msg_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_UICMD => {
            drain_queue();
            LRESULT(0)
        }
        WM_CLIPBOARDUPDATE => {
            on_clipboard_update();
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

// ---------------- 배너 ----------------

fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}

const BG: (u8, u8, u8) = (32, 33, 36);
const FG: (u8, u8, u8) = (241, 243, 244);
const SUB: (u8, u8, u8) = (189, 193, 198);
const DOT: (u8, u8, u8) = (234, 67, 53);
const BTN: (u8, u8, u8) = (197, 57, 41);
const BTN_HOVER: (u8, u8, u8) = (217, 48, 37);
const BTN_PRESS: (u8, u8, u8) = (165, 39, 20);
const CHAT_BTN: (u8, u8, u8) = (60, 64, 67);
const CHAT_HOVER: (u8, u8, u8) = (78, 82, 86);
const CHAT_PRESS: (u8, u8, u8) = (48, 50, 53);

fn free_fonts(s: &mut UiState) {
    unsafe {
        if !s.font.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(s.font.0));
        }
        if !s.font_bold.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(s.font_bold.0));
        }
    }
    s.font = HFONT::default();
    s.font_bold = HFONT::default();
    s.font_dpi = 0;
}

fn ensure_fonts(s: &mut UiState) {
    if s.font_dpi == s.dpi && !s.font.is_invalid() {
        return;
    }
    free_fonts(s);
    let px = -(14 * s.dpi as i32 / 96);
    unsafe {
        let mk = |weight: i32| {
            CreateFontW(
                px,
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                FF_DONTCARE.0 as u32,
                w!("맑은 고딕"),
            )
        };
        s.font = mk(FW_NORMAL.0 as i32);
        s.font_bold = mk(FW_SEMIBOLD.0 as i32);
    }
    s.font_dpi = s.dpi;
}

fn short_user(u: &str) -> &str {
    u.split('@').next().unwrap_or(u)
}

fn session_label(si: &SessionInfo) -> String {
    let dev = if si.device.is_empty() { si.addr.as_str() } else { si.device.as_str() };
    let user = short_user(&si.user);
    let mut s = if user.is_empty() { dev.to_string() } else { format!("{dev}({user})") };
    if si.kind == SessionKind::Ai {
        s = format!("AI · {s}");
    }
    if si.view_only {
        s.push_str(" · 보기");
    }
    s
}

fn text_size(dc: HDC, font: HFONT, text: &str) -> (i32, i32) {
    let w: Vec<u16> = text.encode_utf16().collect();
    let mut sz = SIZE::default();
    unsafe {
        let old = SelectObject(dc, HGDIOBJ(font.0));
        let _ = GetTextExtentPoint32W(dc, &w, &mut sz);
        SelectObject(dc, old);
    }
    (sz.cx, sz.cy)
}

const TITLE: &str = "TailDesk 원격 연결 중";

/// 배너 배치 계산: (전체 크기, 버튼 위치들)
fn layout(s: &mut UiState) -> ((i32, i32), Vec<Button>) {
    ensure_fonts(s);
    let k = |v: i32| v * s.dpi as i32 / 96;
    let dc = unsafe { GetDC(None) };
    let pad = k(14);
    let h = k(38);
    let btn_w = k(48);
    let btn_h = k(24);
    let gap = k(10);
    let mut x = pad + k(10) + k(8); // 점 + 간격
    x += text_size(dc, s.font_bold, TITLE).0;
    let mut buttons = Vec::new();
    let top = (h - btn_h) / 2;
    x += gap;
    buttons.push(Button { id: CHAT_BUTTON.into(), rect: RECT { left: x, top, right: x + btn_w, bottom: top + btn_h } });
    x += btn_w;
    for si in &s.sessions {
        x += gap;
        x += text_size(dc, s.font, "·").0 + gap;
        x += text_size(dc, s.font, &session_label(si)).0 + k(8);
        let top = (h - btn_h) / 2;
        buttons.push(Button { id: si.id.clone(), rect: RECT { left: x, top, right: x + btn_w, bottom: top + btn_h } });
        x += btn_w;
    }
    x += pad;
    unsafe {
        ReleaseDC(None, dc);
    }
    ((x, h), buttons)
}

pub(super) fn primary_work_area() -> (RECT, u32) {
    unsafe {
        let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let (mut dx, mut dy) = (96u32, 96u32);
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        (mi.rcWork, dx.max(96))
    }
}

fn set_banner(list: Vec<SessionInfo>) {
    with_state(|s| {
        let was = !s.sessions.is_empty();
        s.sessions = list;
        if !was && !s.sessions.is_empty() {
            tracing::info!("배너 표시 ({}개 세션)", s.sessions.len());
        } else if was && s.sessions.is_empty() {
            tracing::info!("배너 숨김");
        }
    });
    relayout();
}

/// 배너 캡처 제외 속성이 풀려 있으면 다시 건다 (창 표시·숨김, 모니터 꺼짐/켜짐 뒤 0 으로 돌아간 것이 관찰됨).
/// 풀린 채로 보이면 시청자 화면에 배너가 찍히므로 보이기 직전과 보이는 동안 3초마다 확인한다.
fn ensure_affinity(s: &UiState, when: &str) {
    unsafe {
        let mut cur = 0u32;
        if GetWindowDisplayAffinity(s.banner, &mut cur).is_ok() && cur == s.affinity.0 {
            return;
        }
        tracing::warn!("배너 표시 속성이 {cur:#x} 로 풀려 있음({when}) → {:#x} 다시 설정", s.affinity.0);
        if let Err(e) = SetWindowDisplayAffinity(s.banner, s.affinity) {
            tracing::warn!("배너 표시 속성 다시 설정 실패: {e}");
        }
    }
}

fn relayout() {
    with_state(|s| unsafe {
        if s.sessions.is_empty() {
            let _ = ShowWindow(s.banner, SW_HIDE);
            let _ = KillTimer(Some(s.banner), TIMER_TOPMOST);
            s.buttons.clear();
            s.hover = None;
            s.pressed = None;
            return;
        }
        let (work, dpi) = primary_work_area();
        s.dpi = dpi;
        let ((w, h), buttons) = layout(s);
        s.buttons = buttons;
        s.size = (w, h);
        let x = work.left + ((work.right - work.left) - w) / 2;
        let y = work.top + 6 * dpi as i32 / 96;
        ensure_affinity(s, "표시 전");
        let _ = SetWindowPos(s.banner, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        let _ = InvalidateRect(Some(s.banner), None, false);
        SetTimer(Some(s.banner), TIMER_TOPMOST, 3000, None);
    });
}

fn paint(hwnd: HWND) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        with_state(|s| {
            ensure_fonts(s);
            let (w, h) = s.size;
            if w <= 0 || h <= 0 {
                return;
            }
            let k = |v: i32| v * s.dpi as i32 / 96;
            let mem = CreateCompatibleDC(Some(hdc));
            let bmp = CreateCompatibleBitmap(hdc, w, h);
            let old_bmp = SelectObject(mem, HGDIOBJ(bmp.0));
            let bg = CreateSolidBrush(rgb(BG.0, BG.1, BG.2));
            FillRect(mem, &RECT { left: 0, top: 0, right: w, bottom: h }, bg);
            let _ = DeleteObject(HGDIOBJ(bg.0));
            SetBkMode(mem, TRANSPARENT);
            // 빨간 점
            let pad = k(14);
            let dot = k(10);
            let dot_brush = CreateSolidBrush(rgb(DOT.0, DOT.1, DOT.2));
            let dot_pen = CreatePen(PS_SOLID, 1, rgb(DOT.0, DOT.1, DOT.2));
            let ob = SelectObject(mem, HGDIOBJ(dot_brush.0));
            let op = SelectObject(mem, HGDIOBJ(dot_pen.0));
            let _ = RoundRect(mem, pad, (h - dot) / 2, pad + dot, (h + dot) / 2, dot, dot);
            SelectObject(mem, ob);
            SelectObject(mem, op);
            let _ = DeleteObject(HGDIOBJ(dot_brush.0));
            let _ = DeleteObject(HGDIOBJ(dot_pen.0));
            // 제목
            let mut x = pad + dot + k(8);
            let draw = |dc: HDC, font: HFONT, color: (u8, u8, u8), text: &str, rc: &mut RECT, center: bool| {
                let of = SelectObject(dc, HGDIOBJ(font.0));
                SetTextColor(dc, rgb(color.0, color.1, color.2));
                let mut t: Vec<u16> = text.encode_utf16().collect();
                let fmt = DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | if center { DT_CENTER } else { DT_LEFT };
                DrawTextW(dc, &mut t, rc, fmt);
                SelectObject(dc, of);
            };
            let tw = text_size(mem, s.font_bold, TITLE).0;
            draw(mem, s.font_bold, FG, TITLE, &mut RECT { left: x, top: 0, right: x + tw + 2, bottom: h }, false);
            x += tw;
            let gap = k(10);
            if let Some(b) = s.buttons.first() {
                let c = if s.pressed == Some(0) {
                    CHAT_PRESS
                } else if s.hover == Some(0) {
                    CHAT_HOVER
                } else {
                    CHAT_BTN
                };
                let br = CreateSolidBrush(rgb(c.0, c.1, c.2));
                let pen = CreatePen(PS_SOLID, 1, rgb(c.0, c.1, c.2));
                let ob = SelectObject(mem, HGDIOBJ(br.0));
                let op = SelectObject(mem, HGDIOBJ(pen.0));
                let r = b.rect;
                let _ = RoundRect(mem, r.left, r.top, r.right, r.bottom, k(10), k(10));
                SelectObject(mem, ob);
                SelectObject(mem, op);
                let _ = DeleteObject(HGDIOBJ(br.0));
                let _ = DeleteObject(HGDIOBJ(pen.0));
                let mut rr = r;
                draw(mem, s.font, (255, 255, 255), "채팅", &mut rr, true);
                x = r.right;
            }
            for (i, si) in s.sessions.iter().enumerate() {
                x += gap;
                let dw = text_size(mem, s.font, "·").0;
                draw(mem, s.font, SUB, "·", &mut RECT { left: x, top: 0, right: x + dw + 2, bottom: h }, false);
                x += dw + gap;
                let label = session_label(si);
                let lw = text_size(mem, s.font, &label).0;
                draw(mem, s.font, FG, &label, &mut RECT { left: x, top: 0, right: x + lw + 2, bottom: h }, false);
                x += lw + k(8);
                if let Some(b) = s.buttons.get(i + 1) {
                    let c = if s.pressed == Some(i + 1) {
                        BTN_PRESS
                    } else if s.hover == Some(i + 1) {
                        BTN_HOVER
                    } else {
                        BTN
                    };
                    let br = CreateSolidBrush(rgb(c.0, c.1, c.2));
                    let pen = CreatePen(PS_SOLID, 1, rgb(c.0, c.1, c.2));
                    let ob = SelectObject(mem, HGDIOBJ(br.0));
                    let op = SelectObject(mem, HGDIOBJ(pen.0));
                    let r = b.rect;
                    let _ = RoundRect(mem, r.left, r.top, r.right, r.bottom, k(10), k(10));
                    SelectObject(mem, ob);
                    SelectObject(mem, op);
                    let _ = DeleteObject(HGDIOBJ(br.0));
                    let _ = DeleteObject(HGDIOBJ(pen.0));
                    let mut rr = r;
                    draw(mem, s.font, (255, 255, 255), "끊기", &mut rr, true);
                    x = r.right;
                }
            }
            let _ = BitBlt(hdc, 0, 0, w, h, Some(mem), 0, 0, SRCCOPY);
            SelectObject(mem, old_bmp);
            let _ = DeleteObject(HGDIOBJ(bmp.0));
            let _ = DeleteDC(mem);
        });
        let _ = EndPaint(hwnd, &ps);
    }
}

fn hit(s: &UiState, lp: LPARAM) -> Option<usize> {
    let x = (lp.0 & 0xFFFF) as i16 as i32;
    let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
    s.buttons.iter().position(|b| x >= b.rect.left && x < b.rect.right && y >= b.rect.top && y < b.rect.bottom)
}

unsafe extern "system" fn banner_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            paint(hwnd);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_NCHITTEST => LRESULT(HTCLIENT as isize),
        WM_SETCURSOR => {
            let over = with_state(|s| s.hover.is_some()).unwrap_or(false);
            unsafe {
                let c = LoadCursorW(None, if over { IDC_HAND } else { IDC_ARROW }).unwrap_or_default();
                SetCursor(Some(c));
            }
            LRESULT(1)
        }
        WM_MOUSEMOVE => {
            let changed = with_state(|s| {
                if !s.tracking {
                    let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                    unsafe {
                        let _ = TrackMouseEvent(&mut tme);
                    }
                    s.tracking = true;
                }
                let h = hit(s, lp);
                let c = h != s.hover;
                s.hover = h;
                c
            })
            .unwrap_or(false);
            if changed {
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            with_state(|s| {
                s.tracking = false;
                s.hover = None;
            });
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            with_state(|s| s.pressed = hit(s, lp));
            unsafe {
                SetCapture(hwnd);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            unsafe {
                let _ = ReleaseCapture();
            }
            let clicked = with_state(|s| {
                let h = hit(s, lp);
                let id = match (s.pressed, h) {
                    (Some(p), Some(h)) if p == h => s.buttons.get(h).map(|b| b.id.clone()),
                    _ => None,
                };
                s.pressed = None;
                id
            })
            .flatten();
            match clicked.as_deref() {
                Some(CHAT_BUTTON) => super::chat::toggle(),
                Some(id) => {
                    tracing::info!("배너에서 끊기: {id}");
                    with_state(|s| {
                        let _ = s.events.send(DesktopEvent::KickRequest { id: id.to_string() });
                    });
                }
                None => {}
            }
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_TOPMOST => {
            with_state(|s| ensure_affinity(s, "표시 중"));
            unsafe {
                let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
            LRESULT(0)
        }
        WM_DPICHANGED | WM_DISPLAYCHANGE => {
            relayout();
            LRESULT(0)
        }
        WM_DESTROY => LRESULT(0),
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}
