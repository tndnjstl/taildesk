//! 커서: `GetCursorInfo` 로 위치·핸들을 보고, 모양이 바뀌면 BGRA → PNG 로 만들어 보낸다 (핸들별 캐시).

use std::collections::HashMap;
use std::time::{Duration, Instant};

use taildesk_proto::{CursorShape, DesktopEvent, DisplayInfo};
use windows::Win32::Graphics::Gdi::{
    DeleteObject, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP,
    HGDIOBJ,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CopyIcon, DestroyIcon, GetCursorInfo, GetIconInfo, CURSORINFO, CURSOR_SHOWING, HCURSOR, HICON, ICONINFO,
};

use super::EventTx;

pub struct CursorTracker {
    cache: HashMap<isize, CursorShape>,
    last_handle: isize,
    last_pos: Option<(f64, f64, bool)>,
    last_sent: Instant,
}

const MIN_INTERVAL: Duration = Duration::from_millis(16);
const CACHE_MAX: usize = 64;

impl CursorTracker {
    pub fn new() -> Self {
        CursorTracker { cache: HashMap::new(), last_handle: 0, last_pos: None, last_sent: Instant::now() - MIN_INTERVAL }
    }

    /// 다음 poll 에서 모양·위치를 무조건 다시 보내게
    pub fn reset(&mut self) {
        self.last_handle = 0;
        self.last_pos = None;
    }

    /// 최대 60Hz. `display` 기준 0~1 위치.
    pub fn poll(&mut self, display: &DisplayInfo, events: &EventTx) {
        if self.last_sent.elapsed() < MIN_INTERVAL {
            return;
        }
        let mut ci = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
        if unsafe { GetCursorInfo(&mut ci) }.is_err() {
            return;
        }
        let showing = ci.flags.0 & CURSOR_SHOWING.0 != 0 && !ci.hCursor.0.is_null();
        let h = ci.hCursor.0 as isize;
        if showing && h != self.last_handle {
            if let Some(shape) = self.shape(ci.hCursor) {
                let _ = events.send(DesktopEvent::Cursor(shape));
            }
            self.last_handle = h;
        }
        let (px, py) = (ci.ptScreenPos.x, ci.ptScreenPos.y);
        let inside = px >= display.x
            && py >= display.y
            && px < display.x + display.width as i32
            && py < display.y + display.height as i32;
        let x = ((px - display.x) as f64 / display.width.max(1) as f64).clamp(0.0, 1.0);
        let y = ((py - display.y) as f64 / display.height.max(1) as f64).clamp(0.0, 1.0);
        let vis = showing && inside;
        let pos = (x, y, vis);
        if self.last_pos != Some(pos) {
            self.last_pos = Some(pos);
            self.last_sent = Instant::now();
            let _ = events.send(DesktopEvent::CursorPos { x, y, visible: vis });
        }
    }

    fn shape(&mut self, h: HCURSOR) -> Option<CursorShape> {
        let key = h.0 as isize;
        if let Some(s) = self.cache.get(&key) {
            return Some(s.clone());
        }
        let (bgra, w, hh, hx, hy) = cursor_bgra(h)?;
        let (png, id) = taildesk_media::cursor_png(&bgra, w, hh, w * 4, hx, hy).ok()?;
        let s = CursorShape { id, png, hx, hy, w: w as u32, h: hh as u32 };
        if self.cache.len() >= CACHE_MAX {
            self.cache.clear();
        }
        self.cache.insert(key, s.clone());
        Some(s)
    }
}

fn dib32(hbm: HBITMAP, w: usize, h: usize) -> Option<Vec<u8>> {
    let mut bmi = BITMAPINFO::default();
    bmi.bmiHeader = BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w as i32,
        biHeight: -(h as i32),
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        ..Default::default()
    };
    let mut buf = vec![0u8; w * h * 4];
    unsafe {
        let dc = GetDC(None);
        let n = GetDIBits(dc, hbm, 0, h as u32, Some(buf.as_mut_ptr().cast()), &mut bmi, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        (n == h as i32).then_some(buf)
    }
}

fn bitmap_size(hbm: HBITMAP) -> Option<(usize, usize)> {
    let mut bm = BITMAP::default();
    let n = unsafe { GetObjectW(HGDIOBJ(hbm.0), std::mem::size_of::<BITMAP>() as i32, Some((&mut bm as *mut BITMAP).cast())) };
    (n > 0 && bm.bmWidth > 0 && bm.bmHeight > 0).then_some((bm.bmWidth as usize, bm.bmHeight as usize))
}

/// 커서 → (BGRA 비프리멀티, w, h, 핫스팟 x, y). 단색 커서의 '반전' 픽셀은 검정 + 흰 테두리로 그린다.
pub fn cursor_bgra(h: HCURSOR) -> Option<(Vec<u8>, usize, usize, u32, u32)> {
    unsafe {
        let icon = CopyIcon(HICON(h.0)).ok()?;
        let mut ii = ICONINFO::default();
        let ok = GetIconInfo(icon, &mut ii).is_ok();
        let _ = DestroyIcon(icon);
        if !ok {
            return None;
        }
        let res = (|| {
            if !ii.hbmColor.is_invalid() && !ii.hbmColor.0.is_null() {
                let (w, hh) = bitmap_size(ii.hbmColor)?;
                let mut color = dib32(ii.hbmColor, w, hh)?;
                let has_alpha = color.chunks_exact(4).any(|p| p[3] != 0);
                if !has_alpha {
                    let mask = bitmap_size(ii.hbmMask).and_then(|(mw, mh)| if mw == w && mh >= hh { dib32(ii.hbmMask, mw, mh) } else { None });
                    let mut invert = vec![false; w * hh];
                    for i in 0..w * hh {
                        let m = mask.as_ref().map(|m| m[i * 4] != 0).unwrap_or(false);
                        let p = &mut color[i * 4..i * 4 + 4];
                        let nonzero = p[0] | p[1] | p[2] != 0;
                        if !m {
                            p[3] = 255;
                        } else if nonzero {
                            invert[i] = true;
                        } else {
                            p[3] = 0;
                        }
                    }
                    apply_invert(&mut color, &invert, w, hh);
                }
                Some((color, w, hh, ii.xHotspot, ii.yHotspot))
            } else {
                let (w, h2) = bitmap_size(ii.hbmMask)?;
                let hh = h2 / 2;
                if hh == 0 {
                    return None;
                }
                let m = dib32(ii.hbmMask, w, h2)?;
                let mut out = vec![0u8; w * hh * 4];
                let mut invert = vec![false; w * hh];
                for y in 0..hh {
                    for x in 0..w {
                        let i = y * w + x;
                        let and = m[i * 4] != 0;
                        let xor = m[((y + hh) * w + x) * 4] != 0;
                        let p = &mut out[i * 4..i * 4 + 4];
                        match (and, xor) {
                            (false, false) => p.copy_from_slice(&[0, 0, 0, 255]),
                            (false, true) => p.copy_from_slice(&[255, 255, 255, 255]),
                            (true, false) => p.copy_from_slice(&[0, 0, 0, 0]),
                            (true, true) => invert[i] = true,
                        }
                    }
                }
                apply_invert(&mut out, &invert, w, hh);
                Some((out, w, hh, ii.xHotspot, ii.yHotspot))
            }
        })();
        if !ii.hbmColor.0.is_null() {
            let _ = DeleteObject(HGDIOBJ(ii.hbmColor.0));
        }
        if !ii.hbmMask.0.is_null() {
            let _ = DeleteObject(HGDIOBJ(ii.hbmMask.0));
        }
        res
    }
}

/// 반전 픽셀 → 검정, 그 둘레의 투명 픽셀 → 흰색 (어느 배경에서도 보이게)
fn apply_invert(px: &mut [u8], invert: &[bool], w: usize, h: usize) {
    if !invert.iter().any(|&v| v) {
        return;
    }
    for i in 0..w * h {
        if invert[i] {
            px[i * 4..i * 4 + 4].copy_from_slice(&[0, 0, 0, 255]);
        }
    }
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            if invert[i] || px[i * 4 + 3] != 0 {
                continue;
            }
            let near = (y.saturating_sub(1)..(y + 2).min(h)).any(|yy| (x.saturating_sub(1)..(x + 2).min(w)).any(|xx| invert[yy * w + xx]));
            if near {
                px[i * 4..i * 4 + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
    }
}
