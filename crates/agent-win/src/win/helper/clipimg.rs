//! 클립보드 이미지: 윈도우 CF_DIB / 등록 형식 "PNG" ⇄ PNG 바이트.
//!
//! - 읽기: "PNG" 형식(브라우저·오피스가 넣음, 투명도 보존)이 있으면 그대로, 없으면 CF_DIB(시스템이 CF_BITMAP·
//!   CF_DIBV5 에서도 합성) → RGBA → PNG.
//! - 쓰기: CF_DIB(32비트 BI_RGB, 아래→위) + "PNG" 를 함께 넣는다.

use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ExtendedColorType, ImageEncoder};

/// 다루는 최대 픽셀 수 (메모리 보호)
pub const MAX_PIXELS: u64 = 8192 * 8192;
/// 다루는 최대 PNG 크기
pub const MAX_PNG: usize = 20 * 1024 * 1024;

fn u16le(b: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?))
}
fn u32le(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
}

/// 마스크 → (자리 이동, 비트 수)
fn mask_shift(m: u32) -> (u32, u32) {
    if m == 0 {
        return (0, 0);
    }
    (m.trailing_zeros(), (m >> m.trailing_zeros()).trailing_ones())
}

fn take(px: u32, m: u32) -> u8 {
    let (sh, bits) = mask_shift(m);
    if bits == 0 {
        return 0;
    }
    let v = (px & m) >> sh;
    if bits >= 8 {
        (v >> (bits - 8)) as u8
    } else {
        ((v * 255) / ((1 << bits) - 1)) as u8
    }
}

/// CF_DIB 메모리(BITMAPINFOHEADER/V4/V5 + 픽셀) → (너비, 높이, RGBA). 24·32비트(BI_RGB·BI_BITFIELDS)만.
pub fn dib_to_rgba(dib: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let hsize = u32le(dib, 0)? as usize;
    if hsize < 40 {
        return None;
    }
    let w = i32::from_le_bytes(dib.get(4..8)?.try_into().ok()?);
    let h = i32::from_le_bytes(dib.get(8..12)?.try_into().ok()?);
    let bpp = u16le(dib, 14)?;
    let comp = u32le(dib, 16)?;
    let clr_used = u32le(dib, 32)? as usize;
    if w <= 0 || h == 0 || !(bpp == 24 || bpp == 32) || !(comp == 0 || comp == 3) {
        return None;
    }
    let (w, top_down, h) = (w as u32, h < 0, h.unsigned_abs());
    if w as u64 * h as u64 > MAX_PIXELS {
        return None;
    }
    // 마스크: V4/V5 는 머리 안(40..56), BITMAPINFOHEADER+BI_BITFIELDS 는 머리 뒤 12바이트
    let (mut masks, mut extra) = ([0x00FF_0000u32, 0x0000_FF00, 0x0000_00FF, 0], 0usize);
    if comp == 3 {
        if hsize >= 56 {
            masks = [u32le(dib, 40)?, u32le(dib, 44)?, u32le(dib, 48)?, u32le(dib, 52)?];
        } else {
            masks = [u32le(dib, 40)?, u32le(dib, 44)?, u32le(dib, 48)?, 0];
            extra = 12;
        }
    } else if bpp == 32 {
        masks[3] = 0xFF00_0000;
    }
    let off = hsize + extra + clr_used * 4;
    let stride = ((w as usize * bpp as usize).div_ceil(32)) * 4;
    let need = off + stride * h as usize;
    if dib.len() < need {
        return None;
    }
    let mut out = vec![0u8; w as usize * h as usize * 4];
    let mut any_alpha = false;
    for y in 0..h as usize {
        let src_row = if top_down { y } else { h as usize - 1 - y };
        let row = &dib[off + src_row * stride..off + (src_row + 1) * stride];
        let dst = &mut out[y * w as usize * 4..(y + 1) * w as usize * 4];
        for x in 0..w as usize {
            let (r, g, b, a) = if bpp == 24 {
                (row[x * 3 + 2], row[x * 3 + 1], row[x * 3], 255)
            } else {
                let px = u32::from_le_bytes(row[x * 4..x * 4 + 4].try_into().unwrap());
                (take(px, masks[0]), take(px, masks[1]), take(px, masks[2]), if masks[3] == 0 { 255 } else { take(px, masks[3]) })
            };
            any_alpha |= a != 0;
            dst[x * 4..x * 4 + 4].copy_from_slice(&[r, g, b, a]);
        }
    }
    // 32비트 BI_RGB 의 알파는 흔히 '정의 안 됨'(전부 0) → 불투명으로
    if !any_alpha {
        for p in out.chunks_exact_mut(4) {
            p[3] = 255;
        }
    }
    Some((w, h, out))
}

/// RGBA → CF_DIB (BITMAPINFOHEADER, 32비트 BI_RGB, 아래→위, BGRA)
pub fn rgba_to_dib(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(40 + rgba.len());
    v.extend_from_slice(&40u32.to_le_bytes());
    v.extend_from_slice(&(w as i32).to_le_bytes());
    v.extend_from_slice(&(h as i32).to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&32u16.to_le_bytes());
    v.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    v.extend_from_slice(&((w * h * 4) as u32).to_le_bytes());
    v.extend_from_slice(&[0u8; 16]); // 해상도·색상 수
    for y in (0..h as usize).rev() {
        for p in rgba[y * w as usize * 4..(y + 1) * w as usize * 4].chunks_exact(4) {
            v.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
        }
    }
    v
}

pub fn encode_png(w: u32, h: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    PngEncoder::new_with_quality(&mut out, CompressionType::Fast, FilterType::Adaptive).write_image(rgba, w, h, ExtendedColorType::Rgba8).ok()?;
    Some(out)
}

/// PNG → (너비, 높이, RGBA)
pub fn decode_png(png: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let (w, h) = png_size(png)?;
    if w as u64 * h as u64 > MAX_PIXELS {
        return None;
    }
    let img = image::load_from_memory_with_format(png, image::ImageFormat::Png).ok()?.to_rgba8();
    Some((img.width(), img.height(), img.into_raw()))
}

/// PNG 머리(IHDR)의 크기
pub fn png_size(png: &[u8]) -> Option<(u32, u32)> {
    if png.len() < 24 || !png.starts_with(b"\x89PNG\r\n\x1a\n") || &png[12..16] != b"IHDR" {
        return None;
    }
    Some((u32::from_be_bytes(png[16..20].try_into().ok()?), u32::from_be_bytes(png[20..24].try_into().ok()?)))
}

// ---------------- 클립보드 ----------------

use windows::core::w;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, RegisterClipboardFormatW, SetClipboardData};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::{CF_DIB, CF_UNICODETEXT};

/// 등록 형식 "PNG" 의 번호
pub fn png_format() -> u32 {
    unsafe { RegisterClipboardFormatW(w!("PNG")) }
}

/// 이미지가 있고 텍스트는 없음 (텍스트가 있으면 텍스트 동기화가 우선)
pub fn image_only_available() -> bool {
    unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_err() && (IsClipboardFormatAvailable(png_format()).is_ok() || IsClipboardFormatAvailable(CF_DIB.0 as u32).is_ok()) }
}

/// 열린 클립보드에서 형식 하나의 바이트 복사
unsafe fn read_format(fmt: u32, max: usize) -> Option<Vec<u8>> {
    unsafe {
        let h = GetClipboardData(fmt).ok()?;
        let g = HGLOBAL(h.0);
        let n = GlobalSize(g);
        if n == 0 || n > max {
            return None;
        }
        let p = GlobalLock(g) as *const u8;
        if p.is_null() {
            return None;
        }
        let v = std::slice::from_raw_parts(p, n).to_vec();
        let _ = GlobalUnlock(g);
        Some(v)
    }
}

/// 원본 그대로 읽기 (변환은 호출자가 다른 스레드에서): PNG 면 Ok(png), DIB 면 Err(dib)
pub enum Raw {
    Png(Vec<u8>),
    Dib(Vec<u8>),
}

pub fn read_raw(hwnd: HWND) -> Option<Raw> {
    if !super::ui::open_clip(hwnd) {
        return None;
    }
    let r = unsafe {
        let pf = png_format();
        if let Some(p) = read_format(pf, MAX_PNG).filter(|p| png_size(p).is_some()) {
            Some(Raw::Png(p))
        } else {
            read_format(CF_DIB.0 as u32, (MAX_PIXELS * 4 + 4096) as usize).map(Raw::Dib)
        }
    };
    unsafe {
        let _ = CloseClipboard();
    }
    r
}

/// 원본 → (PNG, 너비, 높이)
pub fn raw_to_png(raw: Raw) -> Option<(Vec<u8>, u32, u32)> {
    match raw {
        Raw::Png(p) => {
            let (w, h) = png_size(&p)?;
            Some((p, w, h))
        }
        Raw::Dib(d) => {
            let (w, h, rgba) = dib_to_rgba(&d)?;
            let png = encode_png(w, h, &rgba)?;
            (png.len() <= MAX_PNG).then_some((png, w, h))
        }
    }
}

unsafe fn put(fmt: u32, data: &[u8]) -> anyhow::Result<()> {
    unsafe {
        let g = GlobalAlloc(GMEM_MOVEABLE, data.len())?;
        let p = GlobalLock(g) as *mut u8;
        if p.is_null() {
            let _ = GlobalFree(Some(g));
            anyhow::bail!("GlobalLock 실패");
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
        let _ = GlobalUnlock(g);
        if let Err(e) = SetClipboardData(fmt, Some(HANDLE(g.0))) {
            let _ = GlobalFree(Some(g));
            return Err(e.into());
        }
        Ok(())
    }
}

/// PNG 를 클립보드에 (CF_DIB + "PNG")
pub fn write_png(hwnd: HWND, png: &[u8]) -> anyhow::Result<()> {
    let (w, h, rgba) = decode_png(png).ok_or_else(|| anyhow::anyhow!("PNG 를 읽을 수 없음"))?;
    let dib = rgba_to_dib(w, h, &rgba);
    if !super::ui::open_clip(hwnd) {
        anyhow::bail!("OpenClipboard 실패");
    }
    let r = unsafe {
        (|| -> anyhow::Result<()> {
            EmptyClipboard()?;
            put(CF_DIB.0 as u32, &dib)?;
            put(png_format(), png)?;
            Ok(())
        })()
    };
    unsafe {
        let _ = CloseClipboard();
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dib_roundtrip() {
        let (w, h) = (3u32, 2u32);
        let rgba: Vec<u8> = (0..w * h * 4).map(|i| (i * 13 % 251) as u8).collect();
        let dib = rgba_to_dib(w, h, &rgba);
        let (w2, h2, back) = dib_to_rgba(&dib).unwrap();
        assert_eq!((w2, h2), (w, h));
        assert_eq!(back, rgba);
    }

    #[test]
    fn dib_24bit_top_down_and_zero_alpha() {
        // 2x2, 24비트, 위→아래(높이 음수), 행 길이 6 → 8 로 채움
        let mut d = vec![0u8; 40];
        d[0..4].copy_from_slice(&40u32.to_le_bytes());
        d[4..8].copy_from_slice(&2i32.to_le_bytes());
        d[8..12].copy_from_slice(&(-2i32).to_le_bytes());
        d[12..14].copy_from_slice(&1u16.to_le_bytes());
        d[14..16].copy_from_slice(&24u16.to_le_bytes());
        d.extend_from_slice(&[1, 2, 3, 4, 5, 6, 0, 0, 7, 8, 9, 10, 11, 12, 0, 0]);
        let (_, _, px) = dib_to_rgba(&d).unwrap();
        assert_eq!(px, vec![3, 2, 1, 255, 6, 5, 4, 255, 9, 8, 7, 255, 12, 11, 10, 255]);
        // 32비트 BI_RGB 알파 전부 0 → 불투명
        let dib = rgba_to_dib(1, 1, &[10, 20, 30, 0]);
        assert_eq!(dib_to_rgba(&dib).unwrap().2, vec![10, 20, 30, 255]);
    }

    #[test]
    fn png_roundtrip() {
        let rgba: Vec<u8> = (0..4 * 3 * 4).map(|i| i as u8).collect();
        let png = encode_png(4, 3, &rgba).unwrap();
        assert_eq!(png_size(&png), Some((4, 3)));
        assert_eq!(decode_png(&png).unwrap(), (4, 3, rgba));
        assert!(dib_to_rgba(&[0u8; 10]).is_none());
    }
}
