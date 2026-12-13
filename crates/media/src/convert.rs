//! 픽셀 변환. 입력 BGRA 는 `stride`(한 줄 바이트 수, ≥ width*4)를 가질 수 있다.

use crate::MediaError;

/// 짝수로 내림 (H.264 4:2:0 은 짝수 크기 필요), 최소 2.
pub fn even(v: usize) -> usize {
    (v & !1).max(2)
}

/// 배율 적용 후 짝수 크기. scale 은 0.05~1.0 으로 자른다.
pub fn scaled_dims(width: usize, height: usize, scale: f64) -> (usize, usize) {
    let s = if scale.is_finite() { scale.clamp(0.05, 1.0) } else { 1.0 };
    let w = ((width as f64) * s).round() as usize;
    let h = ((height as f64) * s).round() as usize;
    (even(w.min(width)), even(h.min(height)))
}

fn check(src: &[u8], width: usize, height: usize, stride: usize) -> Result<(), MediaError> {
    if width == 0 || height == 0 || stride < width * 4 || src.len() < stride * (height - 1) + width * 4 {
        return Err(MediaError::BadSize(format!("{width}x{height} stride {stride} len {}", src.len())));
    }
    Ok(())
}

/// BGRA 를 `dw`x`dh` 로 축소(영역 평균)해서 촘촘한 BGRA(stride = dw*4)로 돌려준다.
/// 같은 크기면 stride 만 정리해서 복사.
pub fn scale_bgra(src: &[u8], width: usize, height: usize, stride: usize, dw: usize, dh: usize) -> Result<Vec<u8>, MediaError> {
    check(src, width, height, stride)?;
    if dw == 0 || dh == 0 || dw > width || dh > height {
        return Err(MediaError::BadSize(format!("{width}x{height} → {dw}x{dh}")));
    }
    let mut out = vec![0u8; dw * dh * 4];
    if dw == width && dh == height {
        for y in 0..dh {
            out[y * dw * 4..(y + 1) * dw * 4].copy_from_slice(&src[y * stride..y * stride + dw * 4]);
        }
        return Ok(out);
    }
    // 정확히 절반: 2x2 평균 빠른 경로
    if dw * 2 == width && dh * 2 == height {
        for y in 0..dh {
            let l0 = &src[(2 * y) * stride..(2 * y) * stride + width * 4];
            let l1 = &src[(2 * y + 1) * stride..(2 * y + 1) * stride + width * 4];
            let row = &mut out[y * dw * 4..(y + 1) * dw * 4];
            for (x, o) in row.chunks_exact_mut(4).enumerate() {
                let i = x * 8;
                for c in 0..4 {
                    let s = l0[i + c] as u32 + l0[i + 4 + c] as u32 + l1[i + c] as u32 + l1[i + 4 + c] as u32;
                    o[c] = ((s + 2) >> 2) as u8;
                }
            }
        }
        return Ok(out);
    }
    // 각 출력 열/행이 덮는 원본 범위 [a, b)
    let xr: Vec<(usize, usize)> = (0..dw)
        .map(|x| {
            let a = x * width / dw;
            let b = (((x + 1) * width) / dw).max(a + 1).min(width);
            (a, b)
        })
        .collect();
    for y in 0..dh {
        let y0 = y * height / dh;
        let y1 = (((y + 1) * height) / dh).max(y0 + 1).min(height);
        let row = &mut out[y * dw * 4..(y + 1) * dw * 4];
        for (x, &(x0, x1)) in xr.iter().enumerate() {
            let (mut b, mut g, mut r, mut a) = (0u32, 0u32, 0u32, 0u32);
            for sy in y0..y1 {
                let line = &src[sy * stride..];
                for sx in x0..x1 {
                    let p = &line[sx * 4..sx * 4 + 4];
                    b += p[0] as u32;
                    g += p[1] as u32;
                    r += p[2] as u32;
                    a += p[3] as u32;
                }
            }
            let n = ((y1 - y0) * (x1 - x0)) as u32;
            let o = &mut row[x * 4..x * 4 + 4];
            o[0] = ((b + n / 2) / n) as u8;
            o[1] = ((g + n / 2) / n) as u8;
            o[2] = ((r + n / 2) / n) as u8;
            o[3] = ((a + n / 2) / n) as u8;
        }
    }
    Ok(out)
}

/// BGRA → I420 (Y 평면, U 평면, V 평면 순서; BT.601 제한범위 — WebRTC/브라우저 기본 해석).
/// width·height 는 짝수여야 한다. `out` 길이 = width*height*3/2.
pub fn bgra_to_i420(src: &[u8], width: usize, height: usize, stride: usize, out: &mut [u8]) -> Result<(), MediaError> {
    check(src, width, height, stride)?;
    if width % 2 != 0 || height % 2 != 0 || out.len() != width * height * 3 / 2 {
        return Err(MediaError::BadSize(format!("i420 {width}x{height} out {}", out.len())));
    }
    let (yp, uv) = out.split_at_mut(width * height);
    let (up, vp) = uv.split_at_mut(width * height / 4);
    let cw = width / 2;
    for y in (0..height).step_by(2) {
        let l0 = &src[y * stride..y * stride + width * 4];
        let l1 = &src[(y + 1) * stride..(y + 1) * stride + width * 4];
        let (y0row, rest) = yp[y * width..].split_at_mut(width);
        let y1row = &mut rest[..width];
        for cx in 0..cw {
            let mut rs = 0i32;
            let mut gs = 0i32;
            let mut bs = 0i32;
            for (line, yrow) in [(l0, &mut *y0row), (l1, &mut *y1row)] {
                for k in 0..2 {
                    let x = cx * 2 + k;
                    let p = &line[x * 4..x * 4 + 4];
                    let (b, g, r) = (p[0] as i32, p[1] as i32, p[2] as i32);
                    yrow[x] = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16) as u8;
                    rs += r;
                    gs += g;
                    bs += b;
                }
            }
            let (r, g, b) = ((rs + 2) >> 2, (gs + 2) >> 2, (bs + 2) >> 2);
            let ci = (y / 2) * cw + cx;
            up[ci] = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
            vp[ci] = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
        }
    }
    Ok(())
}

/// BGRA(stride) → 촘촘한 RGB 또는 RGBA.
pub fn bgra_to_rgb(src: &[u8], width: usize, height: usize, stride: usize, alpha: bool) -> Result<Vec<u8>, MediaError> {
    check(src, width, height, stride)?;
    let ch = if alpha { 4 } else { 3 };
    let mut out = Vec::with_capacity(width * height * ch);
    for y in 0..height {
        let line = &src[y * stride..y * stride + width * 4];
        for p in line.chunks_exact(4) {
            out.push(p[2]);
            out.push(p[1]);
            out.push(p[0]);
            if alpha {
                out.push(p[3]);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn white_black_i420() {
        let (w, h) = (4, 2);
        let mut src = vec![0u8; w * h * 4];
        for p in src.chunks_exact_mut(4).take(4) {
            p.copy_from_slice(&[255, 255, 255, 255]);
        }
        // 2번째 줄은 검정 (stride 여유 없음)
        let mut out = vec![0u8; w * h * 3 / 2];
        bgra_to_i420(&src, w, h, w * 4, &mut out).unwrap();
        assert_eq!(out[0], 235); // 흰색 Y
        assert_eq!(out[4], 16); // 검정 Y
        assert_eq!(out[8], 128); // 무채색 U
        assert_eq!(out[10], 128); // 무채색 V
    }

    #[test]
    fn scale_half() {
        let (w, h, stride) = (4, 4, 20);
        let mut src = vec![0u8; stride * h];
        for y in 0..h {
            for x in 0..w {
                let v = if (x + y) % 2 == 0 { 200 } else { 0 };
                src[y * stride + x * 4..y * stride + x * 4 + 4].copy_from_slice(&[v, v, v, 255]);
            }
        }
        let out = scale_bgra(&src, w, h, stride, 2, 2).unwrap();
        assert_eq!(out.len(), 16);
        assert!(out.chunks_exact(4).all(|p| p[0] == 100 && p[3] == 255));
        assert_eq!(scaled_dims(1919, 1079, 1.0), (1918, 1078));
        assert_eq!(scaled_dims(1920, 1080, 0.5), (960, 540));
    }
}

/// (media 추가) NV12(Y 평면 + CbCr 교차 평면, 행 간격 지원) → 촘촘한 I420. w,h 짝수.
pub fn nv12_to_i420(y: &[u8], y_stride: usize, uv: &[u8], uv_stride: usize, w: usize, h: usize, out: &mut Vec<u8>) -> Result<(), MediaError> {
    if w % 2 != 0 || h % 2 != 0 || w == 0 || h == 0 || y_stride < w || uv_stride < w || y.len() < y_stride * (h - 1) + w || uv.len() < uv_stride * (h / 2 - 1) + w {
        return Err(MediaError::BadSize(format!("nv12 {w}x{h} stride {y_stride}/{uv_stride} len {}/{}", y.len(), uv.len())));
    }
    out.resize(w * h * 3 / 2, 0);
    let (yo, rest) = out.split_at_mut(w * h);
    let (uo, vo) = rest.split_at_mut(w * h / 4);
    for r in 0..h {
        yo[r * w..(r + 1) * w].copy_from_slice(&y[r * y_stride..r * y_stride + w]);
    }
    let cw = w / 2;
    for r in 0..h / 2 {
        let line = &uv[r * uv_stride..r * uv_stride + cw * 2];
        let (ur, vr) = (&mut uo[r * cw..(r + 1) * cw], &mut vo[r * cw..(r + 1) * cw]);
        for (c, pair) in line.chunks_exact(2).enumerate() {
            ur[c] = pair[0];
            vr[c] = pair[1];
        }
    }
    Ok(())
}

/// (media 추가) 촘촘한 I420 → 촘촘한 NV12 (하드웨어 인코더 입력용). w,h 짝수.
pub fn i420_to_nv12(i420: &[u8], w: usize, h: usize, out: &mut Vec<u8>) -> Result<(), MediaError> {
    if w % 2 != 0 || h % 2 != 0 || i420.len() != w * h * 3 / 2 {
        return Err(MediaError::BadSize(format!("i420 {w}x{h} len {}", i420.len())));
    }
    out.resize(w * h * 3 / 2, 0);
    out[..w * h].copy_from_slice(&i420[..w * h]);
    let (u, v) = i420[w * h..].split_at(w * h / 4);
    for (i, pair) in out[w * h..].chunks_exact_mut(2).enumerate() {
        pair[0] = u[i];
        pair[1] = v[i];
    }
    Ok(())
}

#[cfg(test)]
mod nv12_tests {
    use super::*;

    #[test]
    fn nv12_i420_roundtrip() {
        let (w, h) = (4, 2);
        let ys = 6;
        let mut y = vec![0u8; ys * h];
        for r in 0..h {
            for c in 0..w {
                y[r * ys + c] = (r * 10 + c) as u8;
            }
        }
        let uv = vec![100, 200, 101, 201, 9, 9];
        let mut i420 = Vec::new();
        nv12_to_i420(&y, ys, &uv, 6, w, h, &mut i420).unwrap();
        assert_eq!(i420, vec![0, 1, 2, 3, 10, 11, 12, 13, 100, 101, 200, 201]);
        let mut nv = Vec::new();
        i420_to_nv12(&i420, w, h, &mut nv).unwrap();
        assert_eq!(nv, vec![0, 1, 2, 3, 10, 11, 12, 13, 100, 200, 101, 201]);
        assert!(nv12_to_i420(&y, 2, &uv, 6, w, h, &mut i420).is_err());
    }
}
