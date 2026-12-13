//! 스크린샷(PNG/JPEG)과 커서 PNG.

use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ExtendedColorType, ImageEncoder};

use crate::convert::{bgra_to_rgb, scale_bgra};
use crate::MediaError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageKind {
    Png,
    /// 품질 1~100
    Jpeg(u8),
}

/// BGRA(stride) → PNG/JPEG. `out_w`x`out_h` 가 원본보다 작으면 영역 평균으로 축소.
/// 돌려주는 값: (이미지 바이트, 실제 너비, 실제 높이)
pub fn encode_image(bgra: &[u8], width: usize, height: usize, stride: usize, out_w: usize, out_h: usize, kind: ImageKind) -> Result<(Vec<u8>, u32, u32), MediaError> {
    let (ow, oh) = (out_w.clamp(1, width), out_h.clamp(1, height));
    let (buf, st) = if (ow, oh) != (width, height) {
        (scale_bgra(bgra, width, height, stride, ow, oh)?, ow * 4)
    } else {
        (Vec::new(), stride)
    };
    let src: &[u8] = if buf.is_empty() { bgra } else { &buf };
    let mut out = Vec::new();
    match kind {
        ImageKind::Png => {
            let rgb = bgra_to_rgb(src, ow, oh, st, false)?;
            PngEncoder::new_with_quality(&mut out, CompressionType::Fast, FilterType::Adaptive)
                .write_image(&rgb, ow as u32, oh as u32, ExtendedColorType::Rgb8)
                .map_err(|e| MediaError::Image(e.to_string()))?;
        }
        ImageKind::Jpeg(q) => {
            let rgb = bgra_to_rgb(src, ow, oh, st, false)?;
            JpegEncoder::new_with_quality(&mut out, q.clamp(1, 100))
                .write_image(&rgb, ow as u32, oh as u32, ExtendedColorType::Rgb8)
                .map_err(|e| MediaError::Image(e.to_string()))?;
        }
    }
    Ok((out, ow as u32, oh as u32))
}

/// FNV-1a 64비트 해시 (커서 모양 id 등).
pub fn fnv1a64(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in data {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// 커서 이미지(BGRA, **premultiplied 아님**) → (PNG, id).
/// id = 픽셀·크기·핫스팟 해시 16진수. 같은 모양이면 같은 id.
pub fn cursor_png(bgra: &[u8], width: usize, height: usize, stride: usize, hx: u32, hy: u32) -> Result<(Vec<u8>, String), MediaError> {
    let rgba = bgra_to_rgb(bgra, width, height, stride, true)?;
    let mut key = rgba.clone();
    key.extend_from_slice(&(width as u32).to_le_bytes());
    key.extend_from_slice(&(height as u32).to_le_bytes());
    key.extend_from_slice(&hx.to_le_bytes());
    key.extend_from_slice(&hy.to_le_bytes());
    let id = format!("{:016x}", fnv1a64(&key));
    let mut out = Vec::new();
    PngEncoder::new(&mut out)
        .write_image(&rgba, width as u32, height as u32, ExtendedColorType::Rgba8)
        .map_err(|e| MediaError::Image(e.to_string()))?;
    Ok((out, id))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn png_and_jpeg() {
        let (w, h) = (64, 32);
        let src = vec![128u8; w * h * 4];
        let (png, iw, ih) = encode_image(&src, w, h, w * 4, w, h, ImageKind::Png).unwrap();
        assert_eq!(&png[1..4], b"PNG");
        assert_eq!((iw, ih), (64, 32));
        let (jpg, iw, ih) = encode_image(&src, w, h, w * 4, 32, 16, ImageKind::Jpeg(70)).unwrap();
        assert_eq!(&jpg[..2], &[0xFF, 0xD8]);
        assert_eq!((iw, ih), (32, 16));
        let (c, id) = cursor_png(&src[..16 * 16 * 4], 16, 16, 64, 1, 1).unwrap();
        assert_eq!(&c[1..4], b"PNG");
        assert_eq!(id.len(), 16);
    }
}
