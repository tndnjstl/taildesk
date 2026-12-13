//! 1080p 인코딩 속도 측정: cargo run --release -p taildesk-media --example bench
use taildesk_media::{EncoderSettings, H264Encoder};
fn main() {
    let (w, h) = (1920usize, 1080usize);
    let mut base = vec![0u8; w * h * 4];
    for (i, p) in base.chunks_exact_mut(4).enumerate() {
        let (x, y) = (i % w, i / w);
        p.copy_from_slice(&[(x % 251) as u8, (y % 241) as u8, ((x ^ y) % 256) as u8, 255]);
    }
    let mut e = H264Encoder::new(EncoderSettings { bitrate: 8_000_000, fps: 30 });
    let n = 90;
    let t0 = std::time::Instant::now();
    let mut bytes = 0;
    for t in 0..n {
        let mut f = base.clone();
        let ox = (t * 17) % (w - 300);
        for y in 200..500 {
            for x in ox..ox + 300 {
                f[(y * w + x) * 4..(y * w + x) * 4 + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
        if let Some(o) = e.encode_bgra(&f, w, h, w * 4, 1.0).unwrap() {
            bytes += o.data.len();
        }
    }
    let dt = t0.elapsed();
    println!("{n} frames 1080p: {:.1} ms/frame, avg {} KB/frame", dt.as_secs_f64() * 1000.0 / n as f64, bytes / n / 1024);
}
