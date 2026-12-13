//! 채팅 창: 시청자 메시지를 원격 PC 앞 사람에게 보여 주고 답장을 받는다. ui 스레드에서만 쓴다.
//!
//! 포커스 원칙 (원격 PC 사용자가 타자 중일 수 있다):
//! - 창은 `WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TOOLWINDOW` 로 만들고, 새 메시지가 와도 `SWP_NOACTIVATE` 로
//!   **표시만** 한다. 활성화·포커스·SetForegroundWindow 는 절대 하지 않는다.
//! - 사용자가 답장 입력칸을 **직접 클릭**했을 때만(`WM_MOUSEACTIVATE` 에서 커서가 입력칸 위) NOACTIVATE 를 떼고
//!   `MA_ACTIVATE` 를 돌려준다. 창이 비활성화되면(`WM_ACTIVATE` WA_INACTIVE) 곧바로 NOACTIVATE 를 다시 붙인다.
//! - 원격 화면엔 안 찍히게 `WDA_EXCLUDEFROMCAPTURE` (시청자는 자기 채팅 패널로 본다).

use std::cell::RefCell;
use std::collections::VecDeque;

use taildesk_proto::{ChatMessage, DesktopEvent};
use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen, CreateSolidBrush, DeleteDC, DeleteObject,
    DrawTextW, EndPaint, FillRect, InvalidateRect, RoundRect, SelectObject, SetBkColor, SetBkMode, SetTextColor, CLEARTYPE_QUALITY,
    CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DRAW_TEXT_FORMAT, DT_CALCRECT, DT_CENTER, DT_EDITCONTROL, DT_END_ELLIPSIS, DT_LEFT,
    DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, FF_DONTCARE, FW_NORMAL, FW_SEMIBOLD, HBRUSH, HDC, HFONT, HGDIOBJ,
    OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, SRCCOPY, TRANSPARENT,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, GetWindowLongPtrW, GetWindowTextLengthW, GetWindowTextW, LoadCursorW,
    RegisterClassExW, SendMessageW, SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow,
    WindowFromPoint, ES_AUTOHSCROLL, GWL_EXSTYLE, HTCLIENT, HWND_TOPMOST, IDC_ARROW, MA_ACTIVATE, MA_NOACTIVATE, MSG,
    SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, WA_INACTIVE, WDA_EXCLUDEFROMCAPTURE, WDA_MONITOR, WINDOW_EX_STYLE, WM_ACTIVATE,
    WM_CTLCOLOREDIT, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_NCHITTEST, WM_PAINT, WM_SETFONT, WNDCLASSEXW,
    WS_CHILD, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};

use super::EventTx;

/// 창에 남길 메시지 수
const KEEP: usize = 30;
const MAX_INPUT: usize = 2000;
/// EM_LIMITTEXT (Win32_UI_Controls 기능 없이)
const EM_LIMITTEXT: u32 = 0x00C5;

const BG: (u8, u8, u8) = (32, 33, 36);
const FG: (u8, u8, u8) = (241, 243, 244);
const SUB: (u8, u8, u8) = (154, 160, 166);
const ME: (u8, u8, u8) = (138, 180, 248);
const EDIT_BG: (u8, u8, u8) = (53, 54, 58);
const BTN: (u8, u8, u8) = (26, 115, 232);

fn rgb(c: (u8, u8, u8)) -> COLORREF {
    COLORREF(c.0 as u32 | (c.1 as u32) << 8 | (c.2 as u32) << 16)
}

struct Line {
    from: String,
    text: String,
    mine: bool,
}

struct ChatState {
    events: EventTx,
    hwnd: HWND,
    edit: HWND,
    lines: VecDeque<Line>,
    visible: bool,
    dpi: u32,
    font: HFONT,
    font_bold: HFONT,
    edit_brush: HBRUSH,
    size: (i32, i32),
    send_rc: RECT,
    close_rc: RECT,
}

thread_local! {
    static STATE: RefCell<Option<ChatState>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut ChatState) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

fn k(dpi: u32, v: i32) -> i32 {
    v * dpi as i32 / 96
}

/// 창 만들기 (숨긴 채로). ui 스레드에서 한 번.
pub fn create(hinst: HINSTANCE, events: EventTx) -> anyhow::Result<()> {
    unsafe {
        let cls = w!("TailDeskChat");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(chat_proc),
            hInstance: hinst,
            lpszClassName: cls,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            cls,
            w!("TailDesk 채팅"),
            WS_POPUP,
            0,
            0,
            10,
            10,
            None,
            None,
            Some(hinst),
            None,
        )?;
        if SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE).is_err() {
            let _ = SetWindowDisplayAffinity(hwnd, WDA_MONITOR);
        }
        let edit = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("EDIT"),
            None,
            WS_CHILD | WS_VISIBLE | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            0,
            0,
            10,
            10,
            Some(hwnd),
            None,
            Some(hinst),
            None,
        )?;
        SendMessageW(edit, EM_LIMITTEXT, Some(WPARAM(MAX_INPUT)), None);
        let pref = windows::Win32::Graphics::Dwm::DWMWCP_ROUND;
        let _ = windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(
            hwnd,
            windows::Win32::Graphics::Dwm::DWMWA_WINDOW_CORNER_PREFERENCE,
            (&pref as *const windows::Win32::Graphics::Dwm::DWM_WINDOW_CORNER_PREFERENCE).cast(),
            std::mem::size_of_val(&pref) as u32,
        );
        STATE.with(|s| {
            *s.borrow_mut() = Some(ChatState {
                events,
                hwnd,
                edit,
                lines: VecDeque::new(),
                visible: false,
                dpi: 0,
                font: HFONT::default(),
                font_bold: HFONT::default(),
                edit_brush: CreateSolidBrush(rgb(EDIT_BG)),
                size: (0, 0),
                send_rc: RECT::default(),
                close_rc: RECT::default(),
            })
        });
    }
    Ok(())
}

pub fn destroy() {
    let st = STATE.with(|s| s.borrow_mut().take());
    if let Some(s) = st {
        unsafe {
            let _ = DestroyWindow(s.hwnd);
            for h in [s.font.0, s.font_bold.0, s.edit_brush.0] {
                if !h.is_null() {
                    let _ = DeleteObject(HGDIOBJ(h));
                }
            }
        }
    }
}

fn ensure_fonts(s: &mut ChatState, dpi: u32) {
    if s.dpi == dpi && !s.font.is_invalid() {
        return;
    }
    unsafe {
        for h in [s.font.0, s.font_bold.0] {
            if !h.is_null() {
                let _ = DeleteObject(HGDIOBJ(h));
            }
        }
        let mk = |weight: i32| {
            CreateFontW(
                -k(dpi, 14),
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
        SendMessageW(s.edit, WM_SETFONT, Some(WPARAM(s.font.0 as usize)), Some(LPARAM(1)));
    }
    s.dpi = dpi;
}

/// 배치하고 (보이게 할 때만) 표시. 절대 활성화하지 않는다.
fn place(s: &mut ChatState, show: bool) {
    let (work, dpi) = super::ui::primary_work_area();
    ensure_fonts(s, dpi);
    let (w, h) = (k(dpi, 400), k(dpi, 280));
    s.size = (w, h);
    let x = work.left + ((work.right - work.left) - w) / 2;
    let y = work.top + k(dpi, 6 + 38 + 8);
    let pad = k(dpi, 12);
    let row = k(dpi, 30);
    let bw = k(dpi, 64);
    s.send_rc = RECT { left: w - pad - bw, top: h - pad - row, right: w - pad, bottom: h - pad };
    let cb = k(dpi, 26);
    s.close_rc = RECT { left: w - k(dpi, 8) - cb, top: k(dpi, 6), right: w - k(dpi, 8), bottom: k(dpi, 6) + cb };
    unsafe {
        let ih = k(dpi, 20);
        let _ = SetWindowPos(s.edit, None, pad + k(dpi, 8), h - pad - row + (row - ih) / 2, w - 2 * pad - bw - k(dpi, 8) - k(dpi, 16), ih, SWP_NOACTIVATE);
        if show {
            let _ = SetWindowDisplayAffinity(s.hwnd, WDA_EXCLUDEFROMCAPTURE);
            let _ = SetWindowPos(s.hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        } else {
            let _ = SetWindowPos(s.hwnd, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE);
        }
        let _ = InvalidateRect(Some(s.hwnd), None, false);
    }
    if show {
        s.visible = true;
    }
}

/// 시청자 메시지 도착: 기록에 넣고 표시만 (포커스 그대로)
pub fn on_message(m: ChatMessage) {
    with(|s| {
        s.lines.push_back(Line { from: m.from, text: m.text, mine: false });
        while s.lines.len() > KEEP {
            s.lines.pop_front();
        }
        place(s, true);
    });
}

/// 배너의 [채팅] 버튼: 보이기/숨기기 (보일 때도 활성화하지 않음)
pub fn toggle() {
    with(|s| {
        if s.visible {
            hide_inner(s);
        } else {
            place(s, true);
        }
    });
}

fn hide_inner(s: &mut ChatState) {
    unsafe {
        let _ = ShowWindow(s.hwnd, SW_HIDE);
    }
    s.visible = false;
}

/// 시청자가 모두 나감: 숨기고 기록 비우기
pub fn reset() {
    with(|s| {
        hide_inner(s);
        s.lines.clear();
        unsafe {
            let _ = SetWindowTextW(s.edit, w!(""));
        }
    });
}

fn send_reply() {
    with(|s| unsafe {
        let n = GetWindowTextLengthW(s.edit).max(0) as usize;
        let mut buf = vec![0u16; n + 1];
        let got = GetWindowTextW(s.edit, &mut buf).max(0) as usize;
        let text = String::from_utf16_lossy(&buf[..got.min(n)]).trim().to_string();
        if text.is_empty() {
            return;
        }
        let _ = s.events.send(DesktopEvent::ChatReply { text: text.clone() });
        s.lines.push_back(Line { from: "나".into(), text, mine: true });
        while s.lines.len() > KEEP {
            s.lines.pop_front();
        }
        let _ = SetWindowTextW(s.edit, w!(""));
        let _ = InvalidateRect(Some(s.hwnd), None, false);
    });
}

/// 메시지 루프에서 먼저 보는 키: 입력칸의 Enter = 보내기, Esc = 창 숨기기. 처리했으면 true.
pub fn filter(msg: &MSG) -> bool {
    if msg.message != WM_KEYDOWN {
        return false;
    }
    let Some(edit) = with(|s| s.edit) else { return false };
    if msg.hwnd != edit {
        return false;
    }
    if msg.wParam.0 == VK_RETURN.0 as usize {
        send_reply();
        return true;
    }
    if msg.wParam.0 == VK_ESCAPE.0 as usize {
        with(hide_inner);
        return true;
    }
    false
}

fn set_noactivate(hwnd: HWND, on: bool) {
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let n = if on { ex | WS_EX_NOACTIVATE.0 as isize } else { ex & !(WS_EX_NOACTIVATE.0 as isize) };
        if n != ex {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, n);
        }
    }
}

fn draw_text(dc: HDC, font: HFONT, color: (u8, u8, u8), text: &str, rc: &mut RECT, fmt: DRAW_TEXT_FORMAT) -> i32 {
    unsafe {
        let of = SelectObject(dc, HGDIOBJ(font.0));
        SetTextColor(dc, rgb(color));
        let mut t: Vec<u16> = text.encode_utf16().collect();
        let h = DrawTextW(dc, &mut t, rc, fmt | DT_NOPREFIX);
        SelectObject(dc, of);
        h
    }
}

fn round_rect(dc: HDC, r: RECT, c: (u8, u8, u8), radius: i32) {
    unsafe {
        let br = CreateSolidBrush(rgb(c));
        let pen = CreatePen(PS_SOLID, 1, rgb(c));
        let ob = SelectObject(dc, HGDIOBJ(br.0));
        let op = SelectObject(dc, HGDIOBJ(pen.0));
        let _ = RoundRect(dc, r.left, r.top, r.right, r.bottom, radius, radius);
        SelectObject(dc, ob);
        SelectObject(dc, op);
        let _ = DeleteObject(HGDIOBJ(br.0));
        let _ = DeleteObject(HGDIOBJ(pen.0));
    }
}

fn paint(hwnd: HWND) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        with(|s| {
            let (w, h) = s.size;
            if w <= 0 || h <= 0 {
                return;
            }
            let dpi = s.dpi;
            let mem = CreateCompatibleDC(Some(hdc));
            let bmp = CreateCompatibleBitmap(hdc, w, h);
            let old = SelectObject(mem, HGDIOBJ(bmp.0));
            let bg = CreateSolidBrush(rgb(BG));
            FillRect(mem, &RECT { left: 0, top: 0, right: w, bottom: h }, bg);
            let _ = DeleteObject(HGDIOBJ(bg.0));
            SetBkMode(mem, TRANSPARENT);
            let pad = k(dpi, 12);
            // 제목 + 닫기
            let title_h = k(dpi, 38);
            draw_text(mem, s.font_bold, FG, "TailDesk 채팅 — 원격 연결한 사람과 대화", &mut RECT { left: pad, top: 0, right: s.close_rc.left - 4, bottom: title_h }, DT_SINGLELINE | DT_VCENTER | DT_LEFT | DT_END_ELLIPSIS);
            draw_text(mem, s.font_bold, SUB, "×", &mut s.close_rc.clone(), DT_SINGLELINE | DT_VCENTER | DT_CENTER);
            // 메시지 (아래에서 위로)
            let top = title_h;
            let mut y = s.send_rc.top - k(dpi, 10);
            let tw = w - 2 * pad;
            for l in s.lines.iter().rev() {
                let mut rc = RECT { left: 0, top: 0, right: tw, bottom: 0 };
                let fmt = DT_WORDBREAK | DT_EDITCONTROL | DT_LEFT;
                draw_text(mem, s.font, FG, &l.text, &mut rc, fmt | DT_CALCRECT);
                let th = rc.bottom - rc.top;
                let nh = k(dpi, 18);
                let block = nh + th + k(dpi, 8);
                if y - block < top {
                    break;
                }
                y -= block;
                draw_text(mem, s.font, if l.mine { ME } else { SUB }, &l.from, &mut RECT { left: pad, top: y, right: pad + tw, bottom: y + nh }, DT_SINGLELINE | DT_LEFT | DT_END_ELLIPSIS);
                draw_text(mem, s.font, FG, &l.text, &mut RECT { left: pad, top: y + nh, right: pad + tw, bottom: y + nh + th }, fmt);
            }
            if s.lines.is_empty() {
                draw_text(mem, s.font, SUB, "아직 메시지가 없습니다", &mut RECT { left: pad, top, right: w - pad, bottom: s.send_rc.top }, DT_SINGLELINE | DT_VCENTER | DT_CENTER);
            }
            // 입력칸 테두리 + 보내기
            round_rect(mem, RECT { left: pad, top: s.send_rc.top, right: s.send_rc.left - k(dpi, 8), bottom: s.send_rc.bottom }, EDIT_BG, k(dpi, 8));
            round_rect(mem, s.send_rc, BTN, k(dpi, 8));
            draw_text(mem, s.font_bold, (255, 255, 255), "보내기", &mut s.send_rc.clone(), DT_SINGLELINE | DT_VCENTER | DT_CENTER);
            let _ = BitBlt(hdc, 0, 0, w, h, Some(mem), 0, 0, SRCCOPY);
            SelectObject(mem, old);
            let _ = DeleteObject(HGDIOBJ(bmp.0));
            let _ = DeleteDC(mem);
        });
        let _ = EndPaint(hwnd, &ps);
    }
}

fn inside(r: &RECT, lp: LPARAM) -> bool {
    let x = (lp.0 & 0xFFFF) as i16 as i32;
    let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

unsafe extern "system" fn chat_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            paint(hwnd);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_NCHITTEST => LRESULT(HTCLIENT as isize),
        WM_MOUSEACTIVATE => {
            // 입력칸을 직접 클릭했을 때만 활성화 (그 밖의 클릭·새 메시지로는 절대 포커스를 가져가지 않음)
            let edit = with(|s| s.edit);
            let mut pt = POINT::default();
            let over_edit = unsafe { GetCursorPos(&mut pt).is_ok() && Some(WindowFromPoint(pt)) == edit };
            if over_edit {
                set_noactivate(hwnd, false);
                LRESULT(MA_ACTIVATE as isize)
            } else {
                LRESULT(MA_NOACTIVATE as isize)
            }
        }
        WM_ACTIVATE => {
            if (wp.0 & 0xFFFF) as u32 == WA_INACTIVE {
                set_noactivate(hwnd, true);
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        WM_LBUTTONUP => {
            let (send, close) = with(|s| (inside(&s.send_rc, lp), inside(&s.close_rc, lp))).unwrap_or((false, false));
            if send {
                send_reply();
            } else if close {
                with(hide_inner);
            }
            LRESULT(0)
        }
        WM_CTLCOLOREDIT => {
            let dc = HDC(wp.0 as *mut _);
            let brush = with(|s| s.edit_brush).unwrap_or_default();
            unsafe {
                SetTextColor(dc, rgb(FG));
                SetBkColor(dc, rgb(EDIT_BG));
            }
            LRESULT(brush.0 as isize)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}
