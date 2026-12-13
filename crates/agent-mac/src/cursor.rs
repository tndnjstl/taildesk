//! 커서 모양(NSCursor.currentSystemCursor)과 위치(CGEvent) 감시 → Cursor / CursorPos.
//!
//! 송출 중일 때만 돈다. 위치는 최대 60Hz, 모양은 10Hz 로 확인.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use objc2::rc::autoreleasepool;
use objc2_app_kit::NSCursor;
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    kCGColorSpaceSRGB, CGBitmapContextCreateWithData, CGBitmapContextGetData, CGColorSpace, CGImageByteOrderInfo, CGContext, CGEvent,
    CGImageAlphaInfo,
};
use objc2_foundation::NSRect;
use taildesk_proto::{CursorShape, DesktopEvent};

use crate::shared::Shared;

/// 커서 이미지 → (BGRA 비곱셈 알파, w, h, hx, hy). 배율(scale)만큼 키운 물리 픽셀 크기.
pub fn current_cursor_bgra(scale: f64) -> Option<(Vec<u8>, usize, usize, u32, u32)> {
    autoreleasepool(|_| {
        // 다른 앱의 커서까지 알려주는 유일한 공개 API (SCK 로 커서를 합성하라고 권장되지만 모양·위치를 따로 보내야 함)
        #[allow(deprecated)]
        let cur = NSCursor::currentSystemCursor()?;
        let img = cur.image();
        let hot = cur.hotSpot();
        let size = img.size();
        if size.width < 1.0 || size.height < 1.0 {
            return None;
        }
        let scale = scale.clamp(1.0, 4.0);
        let (w, h) = ((size.width * scale).round() as usize, (size.height * scale).round() as usize);
        if w == 0 || h == 0 || w > 512 || h > 512 {
            return None;
        }
        let mut rect = NSRect::new(objc2_foundation::NSPoint::new(0.0, 0.0), objc2_foundation::NSSize::new(w as f64, h as f64));
        let cg = unsafe { img.CGImageForProposedRect_context_hints(&mut rect, None, None) }?;
        let space = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }))?;
        let mut buf = vec![0u8; w * h * 4];
        let info = CGImageAlphaInfo::PremultipliedFirst.0 | CGImageByteOrderInfo::Order32Little.0;
        let ctx = unsafe {
            CGBitmapContextCreateWithData(buf.as_mut_ptr().cast(), w, h, 8, w * 4, Some(&space), info, None, std::ptr::null_mut())
        }?;
        CGContext::draw_image(Some(&ctx), CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(w as f64, h as f64)), Some(&cg));
        debug_assert_eq!(CGBitmapContextGetData(Some(&ctx)) as *const u8, buf.as_ptr());
        drop(ctx);
        // 곱셈 알파 → 일반 알파
        for p in buf.chunks_exact_mut(4) {
            let a = p[3] as u32;
            if a != 0 && a != 255 {
                for c in &mut p[..3] {
                    *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
                }
            }
        }
        let hx = ((hot.x * scale).round().max(0.0) as u32).min(w as u32 - 1);
        let hy = ((hot.y * scale).round().max(0.0) as u32).min(h as u32 - 1);
        Some((buf, w, h, hx, hy))
    })
}

/// 지금 커서 위치 (전역 포인트)
pub fn cursor_location() -> (f64, f64) {
    let e = CGEvent::new(None);
    let p = CGEvent::location(e.as_deref());
    (p.x, p.y)
}

/// 커서 감시 스레드
pub fn spawn(shared: Arc<Shared>) {
    std::thread::Builder::new()
        .name("td-cursor".into())
        .spawn(move || run(shared))
        .expect("커서 스레드");
}

fn run(shared: Arc<Shared>) {
    crate::shared::set_thread_qos(false);
    let tick = Duration::from_micros(16_667);
    let mut last_pos: Option<(f64, f64, bool)> = None;
    let mut last_raw_hash: u64 = 0;
    let mut last_shape: Option<CursorShape> = None;
    let mut last_shape_check = Instant::now() - Duration::from_secs(1);
    loop {
        if !shared.streaming.load(Ordering::Relaxed) {
            last_pos = None;
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }
        let t0 = Instant::now();
        let Some(d) = shared.current_display() else {
            std::thread::sleep(Duration::from_millis(200));
            continue;
        };
        // 위치
        let (gx, gy) = cursor_location();
        let (nx, ny, vis) = d.to_normalized(gx, gy);
        let changed = match last_pos {
            Some((x, y, v)) => (x - nx).abs() > 1e-5 || (y - ny).abs() > 1e-5 || v != vis,
            None => true,
        };
        if changed {
            last_pos = Some((nx, ny, vis));
            shared.send(DesktopEvent::CursorPos { x: nx, y: ny, visible: vis });
        }
        // 모양 (100ms 마다)
        let resend = shared.cursor_resend.swap(false, Ordering::Relaxed);
        if resend || t0.duration_since(last_shape_check) >= Duration::from_millis(100) {
            last_shape_check = t0;
            if let Some((bgra, w, h, hx, hy)) = current_cursor_bgra(d.scale()) {
                let mut key = taildesk_media::fnv1a64(&bgra);
                key ^= ((w as u64) << 48) ^ ((h as u64) << 32) ^ ((hx as u64) << 16) ^ hy as u64;
                if key != last_raw_hash {
                    last_raw_hash = key;
                    match taildesk_media::cursor_png(&bgra, w, h, w * 4, hx, hy) {
                        Ok((png, id)) => {
                            let shape = CursorShape { id, png, hx, hy, w: w as u32, h: h as u32 };
                            shared.send(DesktopEvent::Cursor(shape.clone()));
                            last_shape = Some(shape);
                        }
                        Err(e) => tracing::debug!("커서 PNG 실패: {e}"),
                    }
                } else if resend {
                    if let Some(s) = &last_shape {
                        shared.send(DesktopEvent::Cursor(s.clone()));
                    }
                }
            }
            if resend {
                if let Some((x, y, v)) = last_pos {
                    shared.send(DesktopEvent::CursorPos { x, y, visible: v });
                }
            }
        }
        let dt = t0.elapsed();
        if dt < tick {
            std::thread::sleep(tick - dt);
        }
    }
}
