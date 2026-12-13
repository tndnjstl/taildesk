//! 코어 없이 플랫폼 부분만 시험하는 하위 명령들 (`taildesk-agent shot` 등).

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use taildesk_proto::{ClientInfo, DesktopEvent, EncodingParams, InputEvent, SessionInfo, SessionKind};
use tokio::sync::mpsc;

use crate::capture::{self, CapMsg, SharedStats};
use crate::shared::Shared;
use crate::Args;

/// 돌려주는 값 = 종료 코드
pub fn run(cmd: &str, args: &Args) -> i32 {
    let r = match cmd {
        "perms" => perms(args),
        "displays" => displays(),
        "shot" => shot(args),
        "stream-test" => stream_test(args),
        "enc-bench" => enc_bench(args),
        "banner-test" => banner_test(args),
        "cursor-test" => cursor_test(args),
        "clip-test" => clip_test(),
        "input-test" => input_test(args),
        "input-selftest" => crate::inputtest::run(),
        other => Err(format!("모르는 명령: {other} (taildesk-agent help)")),
    };
    match r {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("실패: {e}");
            1
        }
    }
}

fn shared() -> (Arc<Shared>, mpsc::UnboundedReceiver<DesktopEvent>) {
    let (tx, rx) = mpsc::unbounded_channel();
    (Arc::new(Shared::new(tx)), rx)
}

/// 프로세스 CPU 시간(사용자+시스템, 초)
fn cpu_seconds() -> f64 {
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) };
    let tv = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
    tv(ru.ru_utime) + tv(ru.ru_stime)
}

fn perms(args: &Args) -> Result<(), String> {
    let st = if args.flag("--request") { crate::perms::request_missing() } else { crate::perms::status() };
    println!("화면 기록: {}", if st.screen { "허용" } else { "없음" });
    println!("손쉬운 사용: {}", if st.accessibility { "허용" } else { "없음" });
    println!("입력 소스: {}", crate::inputsource::current_id());
    println!("화면 잠김: {}", crate::platform::screen_locked());
    Ok(())
}

fn displays() -> Result<(), String> {
    for d in crate::displays::enumerate() {
        let (w, h) = capture::stream_dims(&d, 1.0);
        println!(
            "#{} {} cg={} 픽셀 {}x{} 배율 {} 포인트 {:?} 주화면 {} → 송출 {}x{}",
            d.info.id, d.info.name, d.cg, d.info.width, d.info.height, d.info.scale, d.bounds, d.info.primary, w, h
        );
    }
    Ok(())
}

fn shot(args: &Args) -> Result<(), String> {
    let (sh, _rx) = shared();
    let scale = args.num::<f64>(&["--scale"]).unwrap_or(1.0);
    let display = args.num::<u32>(&["--display"]);
    let jpeg = args.flag("--jpeg");
    let out = args.value(&["-o", "--out"]).unwrap_or_else(|| if jpeg { "/tmp/taildesk-shot.jpg".into() } else { "/tmp/taildesk-shot.png".into() });
    let t0 = Instant::now();
    let (bgra, w, h, stride, d) = capture::capture_bgra(&sh, display, scale)?;
    let t1 = t0.elapsed();
    let kind = if jpeg { taildesk_media::ImageKind::Jpeg(80) } else { taildesk_media::ImageKind::Png };
    let (img, iw, ih) = taildesk_media::encode_image(&bgra, w, h, stride, w, h, kind).map_err(|e| e.to_string())?;
    std::fs::write(&out, &img).map_err(|e| e.to_string())?;
    println!(
        "{out}: {iw}x{ih} (화면 #{} 원본 {}x{}), 캡처 {:.0}ms + 인코딩 {:.0}ms, {} KB",
        d.info.id,
        d.px.0,
        d.px.1,
        t1.as_secs_f64() * 1000.0,
        (t0.elapsed() - t1).as_secs_f64() * 1000.0,
        img.len() / 1024
    );
    Ok(())
}

fn stream_test(args: &Args) -> Result<(), String> {
    let (sh, mut rx) = shared();
    let secs = args.num::<f64>(&["--seconds"]).unwrap_or(5.0);
    let p = EncodingParams {
        bitrate: args.num(&["--bitrate"]).unwrap_or(8_000_000),
        fps: args.num(&["--fps"]).unwrap_or(30),
        scale: args.num(&["--scale"]).unwrap_or(1.0),
    };
    let stats: SharedStats = Arc::new(Mutex::new(Default::default()));
    let anim = args.flag("--animate").then(|| AnimWindow::open(secs + 1.0));
    if anim.is_some() {
        std::thread::sleep(Duration::from_millis(500));
    }
    let cap = capture::spawn(sh.clone(), stats.clone());
    let _ = cap.send(CapMsg::SetEncoding(p));
    // (media) --audio: 시스템 소리도 같이 (패킷 수·레벨만 잰다, 저장 안 함)
    let tone = args.flag("--tone");
    if tone {
        // 이 프로세스가 낼 시험음도 잡도록
        crate::sckaudio::INCLUDE_SELF.store(true, Ordering::Relaxed);
    }
    let audio = (args.flag("--audio") || tone).then(|| {
        let a = crate::sckaudio::spawn(sh.clone());
        let _ = a.send(crate::sckaudio::AudMsg::Set(true));
        a
    });
    let mut opus = audio.as_ref().and_then(|_| taildesk_media::audio::OpusDecoder::new().ok());
    let (mut apkts, mut abytes, mut apeak, mut arms_sum, mut aloud) = (0u64, 0u64, 0f32, 0f64, 0u64);
    // --tone: 들리지 않을 만큼 작게(-76 dBFS) 440Hz 를 이 프로세스에서 재생 → 캡처 레벨로 확인 (파일 없음)
    let tone_player = tone.then(|| TonePlayer::start(secs));
    let cpu0 = cpu_seconds();
    let t0 = Instant::now();
    let _ = cap.send(CapMsg::Start);
    let (mut frames, mut keys, mut bytes) = (0u64, 0u64, 0u64);
    let mut first: Option<Duration> = None;
    let mut dims = (0, 0);
    let mut kf_sent = false;
    let mut kf_seen_after = false;
    let mut state_capturing = false;
    let dump = args.value(&["--dump"]);
    let mut stream_bytes: Vec<u8> = Vec::new();
    let mut errors = Vec::new();
    while t0.elapsed().as_secs_f64() < secs {
        // 중간에 키프레임 요청 → 변화가 없어도 IDR 이 나와야 함
        if !kf_sent && t0.elapsed().as_secs_f64() > secs / 2.0 {
            kf_sent = true;
            let _ = cap.send(CapMsg::KeyFrame);
        }
        match rx.try_recv() {
            Ok(DesktopEvent::Frame { data, keyframe, width, height, .. }) => {
                if dump.is_some() {
                    if keyframe {
                        stream_bytes.clear();
                    }
                    stream_bytes.extend_from_slice(&data);
                }
                frames += 1;
                bytes += data.len() as u64;
                if keyframe {
                    keys += 1;
                    if kf_sent {
                        kf_seen_after = true;
                    }
                }
                first.get_or_insert(t0.elapsed());
                dims = (width, height);
            }
            Ok(DesktopEvent::State(s)) => state_capturing = s.capturing,
            Ok(DesktopEvent::Audio { data, .. }) => {
                apkts += 1;
                abytes += data.len() as u64;
                if let Some(Ok(pcm)) = opus.as_mut().map(|d| d.decode(&data)) {
                    let (pk, rms) = taildesk_media::audio::level(pcm);
                    apeak = apeak.max(pk);
                    arms_sum += rms as f64;
                    aloud += (rms > 0.001) as u64;
                }
            }
            Ok(DesktopEvent::Log { msg, .. }) => errors.push(msg),
            Ok(_) => {}
            Err(_) => std::thread::sleep(Duration::from_millis(2)),
        }
    }
    let wall = t0.elapsed().as_secs_f64();
    let cpu = cpu_seconds() - cpu0;
    let _ = cap.send(CapMsg::Stop);
    if let Some(a) = &audio {
        let _ = a.send(crate::sckaudio::AudMsg::Set(false));
    }
    drop(tone_player);
    std::thread::sleep(Duration::from_millis(300));
    let st = stats.lock().unwrap().clone();
    if frames == 0 {
        return Err(format!("프레임 0개 (상태 capturing={state_capturing}) {}", errors.join(" / ")));
    }
    println!("송출 {}x{} (요청 fps {}, scale {}, {} kbps), 인코더 {}", dims.0, dims.1, p.fps, p.scale, p.bitrate / 1000, st.encoder);
    println!(
        "{:.1}초: 캡처 {}장 → 인코딩 {}장 ({:.1} fps), 키프레임 {}개, 평균 {:.1} KB/장, {:.0} kbps",
        wall,
        st.captured,
        frames,
        frames as f64 / wall,
        keys,
        bytes as f64 / frames as f64 / 1024.0,
        bytes as f64 * 8.0 / wall / 1000.0
    );
    println!(
        "첫 프레임 {:.0}ms, 평균 변환 {:.2}ms, 평균 인코딩 {:.1}ms, CPU {:.0}% (코어 1개 = 100%)",
        first.unwrap_or_default().as_secs_f64() * 1000.0,
        st.convert_us as f64 / st.captured.max(1) as f64 / 1000.0,
        st.encode_us as f64 / st.encoded.max(1) as f64 / 1000.0,
        cpu / wall * 100.0
    );
    println!("중간 키프레임 요청 → IDR: {}", if kf_seen_after { "받음" } else { "못 받음" });
    if audio.is_some() {
        let db = taildesk_media::audio::dbfs;
        println!(
            "소리: Opus 패킷 {apkts} ({:.1}/초, {:.0} kbps), 최대 {:.1} dBFS, 평균 RMS {:.1} dBFS, 소리 있는 프레임 {aloud}",
            apkts as f64 / wall,
            abytes as f64 * 8.0 / wall / 1000.0,
            db(apeak),
            db((arms_sum / apkts.max(1) as f64) as f32)
        );
    }
    if let Some(path) = dump {
        let (rgb, w, h) = decode_last(&stream_bytes)?;
        let mut bgra = vec![255u8; w * h * 4];
        for (o, i) in bgra.chunks_exact_mut(4).zip(rgb.chunks_exact(3)) {
            o[0] = i[2];
            o[1] = i[1];
            o[2] = i[0];
        }
        let (png, ..) = taildesk_media::encode_image(&bgra, w, h, w * 4, w, h, taildesk_media::ImageKind::Png).map_err(|e| e.to_string())?;
        std::fs::write(&path, png).map_err(|e| e.to_string())?;
        println!("마지막 프레임을 openh264 로 디코딩 → {path} ({w}x{h})");
    }
    if let Some(a) = anim {
        a.close();
    }
    Ok(())
}

/// (media) 시험음: 메모리 WAV(440Hz) 를 NSSound 로 아주 작은 볼륨으로 재생
struct TonePlayer(objc2::rc::Retained<objc2_app_kit::NSSound>);

// NSSound 는 재생·정지만 한다 (스레드 안전)
unsafe impl Send for TonePlayer {}

impl TonePlayer {
    /// 볼륨 0.0003 ≈ -70 dB → 사인파 진폭 0.5 기준 약 -76 dBFS (스피커로는 들리지 않음)
    const VOLUME: f32 = 0.0003;

    fn start(secs: f64) -> Option<Self> {
        let rate = 48_000u32;
        let frames = (rate as f64 * (secs + 1.0)) as usize;
        let mut wav = Vec::with_capacity(44 + frames * 4);
        let data_len = (frames * 4) as u32;
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_len).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&rate.to_le_bytes());
        wav.extend_from_slice(&(rate * 4).to_le_bytes());
        wav.extend_from_slice(&4u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_len.to_le_bytes());
        for i in 0..frames {
            let v = (16384.0 * (2.0 * std::f64::consts::PI * 440.0 * i as f64 / rate as f64).sin()) as i16;
            wav.extend_from_slice(&v.to_le_bytes());
            wav.extend_from_slice(&v.to_le_bytes());
        }
        let data = objc2_foundation::NSData::with_bytes(&wav);
        let snd = objc2_app_kit::NSSound::initWithData(<objc2_app_kit::NSSound as objc2::AllocAnyThread>::alloc(), &data)?;
        snd.setVolume(Self::VOLUME);
        if !snd.play() {
            println!("시험음 재생 실패");
            return None;
        }
        println!("시험음: 440Hz, 볼륨 {} (약 -76 dBFS, 들리지 않음)", Self::VOLUME);
        Some(Self(snd))
    }
}

impl Drop for TonePlayer {
    fn drop(&mut self) {
        self.0.stop();
    }
}

/// (media) 인코더 벤치: 화면 없이 합성 NV12 프레임(IOSurface 픽셀 버퍼, SCK 와 같은 종류)을 fps 박자로 넣어
/// 하드웨어(VideoToolbox, 복사 없음)와 소프트웨어(openh264, NV12→I420 복사 포함)의 CPU·fps 를 잰다.
/// `enc-bench [--width W] [--height H] [--fps F] [--seconds N] [--bitrate B] [--encoder hw|sw|both]`
fn enc_bench(args: &Args) -> Result<(), String> {
    use taildesk_media::{EncoderSettings, H264Encoder};
    let w = args.num::<usize>(&["--width"]).unwrap_or(2056) & !1;
    let h = args.num::<usize>(&["--height"]).unwrap_or(1328) & !1;
    let fps = args.num::<u32>(&["--fps"]).unwrap_or(30).clamp(1, 120);
    let secs = args.num::<f64>(&["--seconds"]).unwrap_or(10.0);
    let bitrate = args.num::<u32>(&["--bitrate"]).unwrap_or(8_000_000);
    let which = args.value(&["--encoder"]).unwrap_or_else(|| "both".into());
    // 움직이는 내용: 30장을 미리 만들어 돌려 쓴다 (만드는 비용은 재지 않음)
    let n = 30;
    let mut bufs = Vec::new();
    for t in 0..n {
        let mut y = vec![0u8; w * h];
        for r in 0..h {
            for c in 0..w {
                // 글자처럼 촘촘한 무늬 + 흐르는 띠 (화면 스크롤 비슷하게)
                let band = ((r + t * 7) / 24) % 2 == 0;
                y[r * w + c] = if band { (((r * 3 + t * 5) ^ (c * 7)) & 0xff) as u8 } else { (235 - ((c + t * 11) % 200)) as u8 };
            }
        }
        let uv: Vec<u8> = (0..w * h / 2).map(|i| 128u8.wrapping_add(((i / w + t) % 32) as u8)).collect();
        bufs.push(crate::vtenc::nv12_pixel_buffer(w, h, &y, &uv).ok_or("픽셀 버퍼를 만들 수 없음")?);
    }
    let s = EncoderSettings { bitrate, fps };
    let run = |hw: bool| -> Result<(), String> {
        let mut vt = if hw { Some(crate::vtenc::VtEncoder::new(w, h, s).map_err(|e| e.to_string())?) } else { None };
        let mut sw = H264Encoder::new(s);
        let mut i420 = Vec::new();
        let name = if hw { taildesk_media::VideoEncoder::name(vt.as_ref().unwrap()) } else { "openh264".into() };
        let interval = Duration::from_secs_f64(1.0 / fps as f64);
        let (mut frames, mut bytes, mut late, mut enc_us) = (0u64, 0u64, 0u64, 0u64);
        let cpu0 = cpu_seconds();
        let t0 = Instant::now();
        let mut next = t0;
        let epoch = Instant::now();
        while t0.elapsed().as_secs_f64() < secs {
            let now = Instant::now();
            if now < next {
                std::thread::sleep(next - now);
            }
            next += interval;
            if Instant::now() > next {
                late += 1; // 인코딩이 박자를 못 따라감
                next = Instant::now();
            }
            let pb = &bufs[frames as usize % n];
            let te = Instant::now();
            let out = match vt.as_mut() {
                Some(v) => v.encode_pixel_buffer(pb, epoch.elapsed().as_micros() as u64).map_err(|e| e.to_string())?,
                None => {
                    let (iw, ih) = unsafe { capture::pixel_buffer_to_i420(pb, &mut i420) }.ok_or("변환 실패")?;
                    sw.encode_i420_ref(&i420, iw, ih).map_err(|e| e.to_string())?.into_iter().collect()
                }
            };
            enc_us += te.elapsed().as_micros() as u64;
            frames += 1;
            bytes += out.iter().map(|f| f.data.len() as u64).sum::<u64>();
        }
        let wall = t0.elapsed().as_secs_f64();
        let cpu = cpu_seconds() - cpu0;
        println!(
            "[{name}] {w}x{h} 목표 {fps} fps: {:.1} fps, CPU {:.0}% (코어 1개 = 100%), 프레임당 {:.1}ms(인코딩 호출) · CPU {:.1}ms, {:.0} kbps, 박자 놓침 {late}",
            frames as f64 / wall,
            cpu / wall * 100.0,
            enc_us as f64 / frames.max(1) as f64 / 1000.0,
            cpu * 1000.0 / frames.max(1) as f64,
            bytes as f64 * 8.0 / wall / 1000.0
        );
        Ok(())
    };
    if which == "hw" || which == "both" {
        if let Err(e) = run(true) {
            println!("[하드웨어] 실패: {e}");
        }
    }
    if which == "sw" || which == "both" {
        run(false)?;
    }
    Ok(())
}

/// 계속 바뀌는 글자로 화면 변화를 만드는 시험 창 (stream-test --animate)
struct AnimWindow {
    stop: Arc<std::sync::atomic::AtomicBool>,
}

thread_local! {
    static ANIM: std::cell::RefCell<Option<(objc2::rc::Retained<objc2_app_kit::NSWindow>, objc2::rc::Retained<objc2_app_kit::NSTextField>)>> =
        const { std::cell::RefCell::new(None) };
}

impl AnimWindow {
    fn open(secs: f64) -> Self {
        use dispatch2::DispatchQueue;
        DispatchQueue::main().exec_sync(|| {
            use objc2::MainThreadOnly;
            use objc2_app_kit::{NSBackingStoreType, NSFont, NSTextField, NSWindow, NSWindowStyleMask};
            use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
            let mtm = objc2::MainThreadMarker::new().unwrap();
            let win = unsafe {
                NSWindow::initWithContentRect_styleMask_backing_defer(
                    NSWindow::alloc(mtm),
                    NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(960.0, 640.0)),
                    NSWindowStyleMask::Titled,
                    NSBackingStoreType::Buffered,
                    false,
                )
            };
            unsafe { win.setReleasedWhenClosed(false) };
            win.setTitle(&NSString::from_str("TailDesk 송출 시험 (곧 닫힘)"));
            let tf = NSTextField::wrappingLabelWithString(&NSString::from_str(""), mtm);
            tf.setFont(Some(&NSFont::monospacedDigitSystemFontOfSize_weight(13.0, 0.0)));
            win.setContentView(Some(&tf));
            win.center();
            win.orderFrontRegardless();
            ANIM.with(|a| *a.borrow_mut() = Some((win, tf)));
        });
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop2 = stop.clone();
        std::thread::spawn(move || {
            let t0 = Instant::now();
            let mut n: u64 = 0;
            while !stop2.load(Ordering::Relaxed) && t0.elapsed().as_secs_f64() < secs {
                n += 1;
                let mut text = String::new();
                for line in 0..34u64 {
                    let mut x = n.wrapping_mul(6364136223846793005).wrapping_add(line.wrapping_mul(1442695040888963407));
                    for _ in 0..100 {
                        x ^= x >> 13;
                        x = x.wrapping_mul(0x2545F4914F6CDD1D);
                        text.push((b'!' + (x % 90) as u8) as char);
                    }
                    text.push('\n');
                }
                dispatch2::DispatchQueue::main().exec_async(move || {
                    ANIM.with(|a| {
                        if let Some((_, tf)) = a.borrow().as_ref() {
                            tf.setStringValue(&objc2_foundation::NSString::from_str(&text));
                        }
                    });
                });
                std::thread::sleep(Duration::from_millis(16));
            }
        });
        Self { stop }
    }

    fn close(self) {
        self.stop.store(true, Ordering::Relaxed);
        dispatch2::DispatchQueue::main().exec_sync(|| {
            ANIM.with(|a| {
                if let Some((w, _)) = a.borrow_mut().take() {
                    w.close();
                }
            });
        });
    }
}

/// Annex-B H.264 (마지막 키프레임부터) → 마지막 그림 RGB
fn decode_last(data: &[u8]) -> Result<(Vec<u8>, usize, usize), String> {
    use openh264::formats::YUVSource;
    let mut dec = openh264::decoder::Decoder::new().map_err(|e| e.to_string())?;
    let mut last = None;
    for nal in openh264::nal_units(data) {
        if let Ok(Some(yuv)) = dec.decode(nal) {
            let (w, h) = yuv.dimensions();
            let mut rgb = vec![0u8; w * h * 3];
            yuv.write_rgb8(&mut rgb);
            last = Some((rgb, w, h));
        }
    }
    last.ok_or_else(|| "디코딩된 그림 없음".to_string())
}

fn fake_session(id: &str, device: &str, user: &str, kind: SessionKind, app: &str) -> SessionInfo {
    SessionInfo {
        id: id.into(),
        kind,
        device: device.into(),
        user: user.into(),
        addr: "100.64.0.1".into(),
        client: ClientInfo { name: String::new(), platform: "macos".into(), app: app.into() },
        view_only: false,
        since: taildesk_proto::now_ms(),
        last_active: taildesk_proto::now_ms(),
    }
}

fn banner_test(args: &Args) -> Result<(), String> {
    let (sh, mut rx) = shared();
    let secs = args.num::<f64>(&["--seconds"]).unwrap_or(8.0);
    let sessions = vec![
        fake_session("s-test1", "galaxy-s24", "tndnjstl@github", SessionKind::Viewer, "android-app"),
        fake_session("ai-test2", "macbook-pro", "tndnjstl@github", SessionKind::Ai, "cli"),
    ];
    let (shown_tx, shown_rx) = std::sync::mpsc::channel();
    crate::banner::update(sessions, sh.evt.clone(), move || {
        let _ = shown_tx.send(());
    });
    shown_rx.recv_timeout(Duration::from_secs(5)).map_err(|_| "배너가 뜨지 않음".to_string())?;
    println!("배너 표시됨 ({}초). [끊기] 를 누르면 아래에 출력됩니다.", secs);
    // 배너가 떠 있는 동안 스크린샷 → 배너가 찍히지 않아야 함
    std::thread::sleep(Duration::from_millis(500));
    match capture::capture_bgra(&sh, Some(0), 0.5) {
        Ok((bgra, w, h, stride, _)) => {
            let (img, ..) = taildesk_media::encode_image(&bgra, w, h, stride, w, h, taildesk_media::ImageKind::Png).map_err(|e| e.to_string())?;
            let _ = std::fs::write("/tmp/taildesk-banner-shot.png", img);
            println!("배너 떠 있는 동안 스크린샷: /tmp/taildesk-banner-shot.png ({w}x{h})");
        }
        Err(e) => println!("스크린샷 생략: {e}"),
    }
    if args.flag("--chat") {
        chat_check(&sh)?;
    }
    let t0 = Instant::now();
    while t0.elapsed().as_secs_f64() < secs {
        match rx.try_recv() {
            Ok(DesktopEvent::KickRequest { id }) => println!("KickRequest {{ id: {id} }}"),
            Ok(DesktopEvent::ChatReply { text }) => println!("ChatReply {{ text: {text:?} }}"),
            _ => {}
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let (tx, done) = std::sync::mpsc::channel();
    crate::banner::update(Vec::new(), sh.evt.clone(), || {});
    dispatch2::DispatchQueue::main().exec_async(move || {
        let _ = tx.send(());
    });
    let _ = done.recv_timeout(Duration::from_secs(2));
    println!("배너 숨김");
    Ok(())
}

/// 맨 앞 앱 (번들 id)
fn frontmost_app() -> String {
    objc2::rc::autoreleasepool(|_| {
        objc2_app_kit::NSWorkspace::sharedWorkspace()
            .frontmostApplication()
            .and_then(|a| a.bundleIdentifier())
            .map(|s| s.to_string())
            .unwrap_or_default()
    })
}

/// banner-test --chat: 채팅 메시지 2개를 배너에 보내고, 표시만 되고 포커스·활성화는 그대로인지 확인
fn chat_check(sh: &Shared) -> Result<(), String> {
    let before = frontmost_app();
    for (i, (from, text)) in [("galaxy-s24(tndnjstl@github)", "안녕하세요, 지금 화면 좀 볼게요"), ("macbook-pro(tndnjstl@github)", "두 번째 메시지\n줄바꿈은 한 줄로")].into_iter().enumerate() {
        crate::banner::chat(taildesk_proto::ChatMessage { id: i as u64 + 1, from: from.into(), from_id: format!("s-test{}", i + 1), text: text.into(), ts: taildesk_proto::now_ms() });
    }
    std::thread::sleep(Duration::from_millis(600));
    let (tx, st) = std::sync::mpsc::channel();
    crate::banner::probe(move |visible, key, open, lines| {
        let _ = tx.send((visible, key, open, lines));
    });
    let (visible, key, open, lines) = st.recv_timeout(Duration::from_secs(2)).map_err(|_| "배너 상태를 못 읽음".to_string())?;
    let after = frontmost_app();
    let active = objc2::rc::autoreleasepool(|_| objc2_app_kit::NSRunningApplication::currentApplication().isActive());
    println!("채팅 표시: 보임 {visible} / 대화 펼침 {open} / 줄 {lines} / 패널 key {key} / 우리 앱 활성 {active} / 맨 앞 앱 {before} → {after}");
    if crate::shared::debug_show_banner() {
        if let Ok((bgra, w, h, stride, _)) = capture::capture_bgra(sh, Some(0), 1.0) {
            if let Ok((img, ..)) = taildesk_media::encode_image(&bgra, w, h, stride, w, h, taildesk_media::ImageKind::Png) {
                let _ = std::fs::write("/tmp/taildesk-banner-chat.png", img);
                println!("채팅 배너 스크린샷: /tmp/taildesk-banner-chat.png ({w}x{h})");
            }
        }
    }
    if !(visible && open && lines == 2) {
        return Err("채팅이 배너에 표시되지 않음".into());
    }
    if key || active || before != after {
        return Err("채팅 표시가 포커스·활성화를 바꿈".into());
    }
    println!("답장 칸을 직접 눌러 입력하고 Enter 를 누르면 ChatReply 가 출력됩니다.");
    Ok(())
}

fn cursor_test(args: &Args) -> Result<(), String> {
    let (sh, _rx) = shared();
    let d = sh.current_display().ok_or("화면 없음")?;
    let (bgra, w, h, hx, hy) = crate::cursor::current_cursor_bgra(d.scale()).ok_or("커서 이미지를 못 얻음")?;
    let (png, id) = taildesk_media::cursor_png(&bgra, w, h, w * 4, hx, hy).map_err(|e| e.to_string())?;
    let out = args.value(&["-o"]).unwrap_or_else(|| "/tmp/taildesk-cursor.png".into());
    std::fs::write(&out, &png).map_err(|e| e.to_string())?;
    let (gx, gy) = crate::cursor::cursor_location();
    let (nx, ny, vis) = d.to_normalized(gx, gy);
    println!("커서 모양 id={id} {w}x{h} 핫스팟 ({hx},{hy}) → {out}");
    println!("커서 위치 전역 ({gx:.1},{gy:.1})pt → 화면 #{} ({nx:.4},{ny:.4}) 보임 {vis}", d.info.id);
    // 60Hz 위치 감시 스레드가 실제로 보내는지 1초 확인
    let (sh2, mut rx2) = shared();
    sh2.streaming.store(true, Ordering::Relaxed);
    crate::cursor::spawn(sh2.clone());
    std::thread::sleep(Duration::from_millis(1000));
    let (mut pos, mut shape) = (0, 0);
    while let Ok(e) = rx2.try_recv() {
        match e {
            DesktopEvent::CursorPos { .. } => pos += 1,
            DesktopEvent::Cursor(_) => shape += 1,
            _ => {}
        }
    }
    println!("1초 동안 이벤트: CursorPos {pos}개, Cursor {shape}개");
    Ok(())
}

fn clip_test() -> Result<(), String> {
    use crate::clipboard::{self, ClipMsg};
    let original = clipboard::read_text();
    let (sh, mut rx) = shared();
    let tx = clipboard::spawn(sh.clone());
    let wait_clip = |rx: &mut mpsc::UnboundedReceiver<DesktopEvent>, ms: u64| -> Vec<DesktopEvent> {
        std::thread::sleep(Duration::from_millis(ms));
        let mut v = Vec::new();
        while let Ok(e) = rx.try_recv() {
            v.push(e);
        }
        v
    };
    let mut ok = true;
    // 1) 우리가 넣은 건 되돌려 보내지 않음
    let _ = tx.send(ClipMsg::Set("TailDesk 시험: 우리가 넣음".into()));
    let ev = wait_clip(&mut rx, 1300);
    let echoed = ev.iter().any(|e| matches!(e, DesktopEvent::Clipboard { .. }));
    println!("SetClipboard 후 Clipboard 이벤트 되돌아옴: {echoed} (기대 false)");
    ok &= !echoed;
    // 2) Get
    let _ = tx.send(ClipMsg::Get(7));
    let ev = wait_clip(&mut rx, 200);
    let got = ev.iter().find_map(|e| match e {
        DesktopEvent::ClipboardReply { req: 7, text } => Some(text.clone()),
        _ => None,
    });
    println!("GetClipboard → {got:?}");
    ok &= got == Some(Some("TailDesk 시험: 우리가 넣음".into()));
    // 3) 다른 앱이 바꾸면 이벤트
    let _ = clipboard::write_text("TailDesk 시험: 다른 앱이 넣음");
    let ev = wait_clip(&mut rx, 1300);
    let seen = ev.iter().find_map(|e| match e {
        DesktopEvent::Clipboard { text } => Some(text.clone()),
        _ => None,
    });
    println!("외부 변경 감지 → {seen:?}");
    ok &= seen.as_deref() == Some("TailDesk 시험: 다른 앱이 넣음");
    // 되돌리기
    match original {
        Some(t) => {
            clipboard::write_text(&t);
        }
        None => {
            clipboard::write_text("");
        }
    }
    println!("원래 클립보드 내용으로 되돌림");
    if ok {
        Ok(())
    } else {
        Err("클립보드 시험 실패".into())
    }
}

fn input_test(args: &Args) -> Result<(), String> {
    let (sh, mut rx) = shared();
    println!("손쉬운 사용 권한: {}", crate::perms::accessibility());
    let mut inj = crate::input::Injector::new(sh.clone());
    let d = sh.current_display().ok_or("화면 없음")?;
    if let Some(v) = args.values("--move", 2) {
        let x: f64 = v[0].parse().map_err(|_| "--move X Y")?;
        let y: f64 = v[1].parse().map_err(|_| "--move X Y")?;
        inj.handle(d.info.id, InputEvent::MouseMove { x, y });
        std::thread::sleep(Duration::from_millis(50));
        let (gx, gy) = crate::cursor::cursor_location();
        println!("이동 → 커서 전역 ({gx:.1},{gy:.1}), 목표 {:?}", d.to_global(x, y));
    }
    if args.flag("--click") {
        inj.handle(d.info.id, InputEvent::MouseDown { b: 0 });
        inj.handle(d.info.id, InputEvent::MouseUp { b: 0 });
        println!("클릭");
    }
    if let Some(dy) = args.num::<f64>(&["--scroll"]) {
        inj.handle(d.info.id, InputEvent::Wheel { dx: 0.0, dy });
        println!("스크롤 dy={dy}");
    }
    if args.flag("--toggle-lang") {
        let before = crate::inputsource::current_id();
        inj.handle(d.info.id, InputEvent::KeyDown { c: "Lang1".into() });
        inj.handle(d.info.id, InputEvent::KeyUp { c: "Lang1".into() });
        println!("한/영: {before} → {}", crate::inputsource::current_id());
    }
    if let Some(code) = args.value(&["--key"]) {
        for c in code.split('+') {
            inj.handle(d.info.id, InputEvent::KeyDown { c: c.to_string() });
        }
        for c in code.split('+').rev() {
            inj.handle(d.info.id, InputEvent::KeyUp { c: c.to_string() });
        }
        println!("키 {code}");
    }
    if let Some(t) = args.value(&["--text"]) {
        inj.handle(d.info.id, InputEvent::Text { s: t.clone() });
        println!("텍스트 {t:?} (입력 소스 {})", crate::inputsource::current_id());
    }
    inj.release_all();
    while let Ok(e) = rx.try_recv() {
        if let DesktopEvent::Log { msg, .. } = e {
            println!("로그: {msg}");
        }
    }
    Ok(())
}
