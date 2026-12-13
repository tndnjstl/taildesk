//! `selftest`: 헬퍼 기능 점검 (세션·사용자·입력 데스크톱·유휴 시간·화면 목록·캡처 1장·커서·인코딩 속도).
//! `console-run`: 개발용 — SYSTEM 으로 실행될 때 이 exe 를 콘솔 세션에 띄운다 (헬퍼와 같은 경로 시험).

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use anyhow::Context;
use taildesk_media::{encode_image, EncoderSettings, H264Encoder, ImageKind};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorInfo, CURSORINFO};

use super::helper::capture::{gdi_grab, Dupl, Frame, Grab};
use super::helper::{cursor, desk, displays};
use super::util;

/// 콘솔 세션 유휴 시간(초) — 이 프로세스가 그 세션에 있어야 의미 있음
pub fn idle_seconds() -> Option<f64> {
    let mut li = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    unsafe {
        if !GetLastInputInfo(&mut li).as_bool() {
            return None;
        }
        Some(GetTickCount().wrapping_sub(li.dwTime) as f64 / 1000.0)
    }
}

pub fn selftest(args: &[String]) -> anyhow::Result<()> {
    super::helper::set_dpi_awareness();
    let out_path = super::arg_value(args, "--out");
    let png_path = super::arg_value(args, "--png");
    let bench: usize = super::arg_value(args, "--bench").and_then(|v| v.parse().ok()).unwrap_or(0);
    let mut r = String::new();
    let session = util::current_session_id();
    let _ = writeln!(r, "taildesk-agent {} selftest", env!("CARGO_PKG_VERSION"));
    let _ = writeln!(r, "pid {} 세션 {} 세션사용자 '{}' OS {}", std::process::id(), session, util::session_user(session), util::os_version());
    let _ = writeln!(r, "콘솔 세션 {:?}", super::session::console_session());
    let _ = writeln!(r, "입력 데스크톱 {:?}", desk::input_desktop_name());
    match idle_seconds() {
        Some(s) => {
            let _ = writeln!(r, "유휴 {s:.1}초 (GetLastInputInfo)");
        }
        None => {
            let _ = writeln!(r, "유휴 시간 조회 실패");
        }
    }
    let missing: Vec<&str> = taildesk_proto::keys::SUPPORTED_CODES.iter().copied().filter(|c| super::helper::input::key_def(c).is_none()).collect();
    let _ = writeln!(r, "키 매핑: {}개 중 빠짐 {:?}", taildesk_proto::keys::SUPPORTED_CODES.len(), missing);
    // 이 스레드를 입력 데스크톱으로
    let mut dt = desk::DeskTracker::new();
    let moved = dt.check();
    let _ = writeln!(r, "스레드 데스크톱 → {} (옮김 {moved})", dt.name());
    let _ = writeln!(r, "배너 창: {}", banner_probe());
    let list = displays::enumerate();
    for d in &list {
        let _ = writeln!(r, "화면 {} {} {}x{} @({},{}) 배율 {} 주화면 {}", d.id, d.name, d.width, d.height, d.x, d.y, d.scale, d.primary);
    }
    let _ = writeln!(r, "가상 데스크톱 {:?}", displays::virtual_screen());
    let mut ci = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
    if unsafe { GetCursorInfo(&mut ci) }.is_ok() {
        let shape = cursor::cursor_bgra(ci.hCursor).map(|(_, w, h, hx, hy)| format!("{w}x{h} 핫스팟 {hx},{hy}"));
        let _ = writeln!(r, "커서 ({},{}) flags {:#x} 모양 {:?}", ci.ptScreenPos.x, ci.ptScreenPos.y, ci.flags.0, shape);
    }

    // 캡처
    let mut frame: Option<Frame> = None;
    if let Some(d) = list.first() {
        let t = Instant::now();
        match Dupl::new(&d.name) {
            Ok(mut dp) => {
                let made = t.elapsed();
                let t2 = Instant::now();
                while t2.elapsed() < Duration::from_millis(1500) {
                    match dp.grab(200, None) {
                        Grab::Frame(f) => {
                            frame = Some(f);
                            break;
                        }
                        Grab::NoChange => {}
                        Grab::Lost(e) => {
                            let _ = writeln!(r, "DXGI 끊김: {e}");
                            break;
                        }
                    }
                }
                let _ = writeln!(r, "DXGI 복제 생성 {:.1}ms, 첫 화면 {:.1}ms, 성공 {}", made.as_secs_f64() * 1e3, t2.elapsed().as_secs_f64() * 1e3, frame.is_some());
            }
            Err(e) => {
                let _ = writeln!(r, "DXGI 실패: {e}");
            }
        }
        let t = Instant::now();
        match gdi_grab(d) {
            Ok(g) => {
                let _ = writeln!(r, "GDI 캡처 {:.1}ms, 평균 밝기 {:.1}", t.elapsed().as_secs_f64() * 1e3, mean(&g));
                if frame.is_none() {
                    frame = Some(g);
                }
            }
            Err(e) => {
                let _ = writeln!(r, "GDI 실패: {e}");
            }
        }
    }
    // GPU 색변환 검증: 같은 화면을 GPU(I420) 와 CPU(BGRA→I420) 로 바꿔 비교
    if let Some(d) = list.first() {
        match Dupl::new(&d.name) {
            Ok(mut dp) => {
                let t = Instant::now();
                let mut done = false;
                while t.elapsed() < Duration::from_millis(1500) && !done {
                    match dp.grab_both(200, 1.0) {
                        Ok(Some((gi, bg))) => {
                            done = true;
                            let (w, h) = (gi.width, gi.height);
                            let mut cpu = vec![0u8; w * h * 3 / 2];
                            taildesk_media::convert::bgra_to_i420(&bg.data, w, h, bg.width * 4, &mut cpu)?;
                            let diff = |a: &[u8], b: &[u8]| a.iter().zip(b).map(|(x, y)| (*x as i32 - *y as i32).abs() as u64).sum::<u64>() as f64 / a.len().max(1) as f64;
                            let (ya, uva) = gi.data.split_at(w * h);
                            let (yb, uvb) = cpu.split_at(w * h);
                            let _ = writeln!(r, "GPU 색변환 {w}x{h}: CPU 대비 평균 차이 Y {:.2} UV {:.2} (0~255)", diff(ya, yb), diff(uva, uvb));
                        }
                        Ok(None) => {}
                        Err(e) => {
                            let _ = writeln!(r, "GPU 색변환 실패: {e:#}");
                            done = true;
                        }
                    }
                }
                if let Some(ms) = dp.bench_convert(20) {
                    let _ = writeln!(r, "GPU 변환+NV12 읽기+I420 풀기 (1.0배): 평균 {ms:.2}ms");
                }
                // 0.5배
                let t = Instant::now();
                while t.elapsed() < Duration::from_millis(1500) {
                    if let Ok(Some(_)) = dp.grab_both(200, 0.5) {
                        if let Some(ms) = dp.bench_convert(20) {
                            let _ = writeln!(r, "GPU 변환 (0.5배 축소 포함): 평균 {ms:.2}ms");
                        }
                        break;
                    }
                }
            }
            Err(e) => {
                let _ = writeln!(r, "GPU 시험용 DXGI 실패: {e}");
            }
        }
    }
    if let Some(f) = &frame {
        let _ = writeln!(r, "캡처 {}x{} 평균 밝기 {:.1} (0 이면 검은 화면)", f.width, f.height, mean(f));
        if let Some(p) = &png_path {
            let t = Instant::now();
            let (png, w, h) = encode_image(&f.data, f.width, f.height, f.width * 4, f.width / 2, f.height / 2, ImageKind::Png)?;
            std::fs::write(p, &png).with_context(|| format!("{p} 쓰기"))?;
            let _ = writeln!(r, "PNG(1/2) {w}x{h} {}KB {:.1}ms → {p}", png.len() / 1024, t.elapsed().as_secs_f64() * 1e3);
        }
        if bench > 0 {
            let mut e = H264Encoder::new(EncoderSettings { bitrate: 8_000_000, fps: 30 });
            let (w, h) = (f.width, f.height);
            let mut times = Vec::new();
            let mut bytes = 0usize;
            let mut buf = f.data.clone();
            for t in 0..bench {
                // 움직이는 흰 사각형 (실제 화면처럼 일부만 바뀜)
                buf.copy_from_slice(&f.data);
                let ox = (t * 17) % w.saturating_sub(300).max(1);
                for y in 200..500.min(h) {
                    for x in ox..(ox + 300).min(w) {
                        buf[(y * w + x) * 4..(y * w + x) * 4 + 4].copy_from_slice(&[255, 255, 255, 255]);
                    }
                }
                let t0 = Instant::now();
                if let Some(o) = e.encode_bgra(&buf, w, h, w * 4, 1.0)? {
                    bytes += o.data.len();
                }
                times.push(t0.elapsed().as_secs_f64() * 1e3);
            }
            // 색변환(BGRA→I420)만
            let mut yuv = vec![0u8; (w & !1) * (h & !1) * 3 / 2];
            let t0 = Instant::now();
            for _ in 0..10 {
                taildesk_media::convert::bgra_to_i420(&buf, w & !1, h & !1, w * 4, &mut yuv)?;
            }
            let conv = t0.elapsed().as_secs_f64() * 1e3 / 10.0;
            // 축소(0.5) 경로
            let t0 = Instant::now();
            for _ in 0..5 {
                let _ = taildesk_media::convert::scale_bgra(&buf, w, h, w * 4, w / 2, h / 2)?;
            }
            let sc = t0.elapsed().as_secs_f64() * 1e3 / 5.0;
            let _ = writeln!(r, "BGRA→I420 {w}x{h}: {conv:.1}ms, 0.5배 축소(scale_bgra): {sc:.1}ms");
            // 단일 스레드 인코더 비교
            {
                let mut e1 = H264Encoder::new(EncoderSettings { bitrate: 8_000_000, fps: 30 });
                let _ = &mut e1;
            }
            times.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let avg = times.iter().sum::<f64>() / times.len() as f64;
            let _ = writeln!(
                r,
                "H.264 {w}x{h} {bench}프레임: 평균 {avg:.1}ms 중앙 {:.1}ms 최대 {:.1}ms, 평균 {}KB/프레임",
                times[times.len() / 2],
                times[times.len() - 1],
                bytes / bench / 1024
            );
            // (media) 하드웨어 인코더 (Media Foundation MFT): 같은 화면, 입력 → 출력까지 시간
            super::helper::mf::com_init();
            match super::helper::mf::MfEncoder::new(EncoderSettings { bitrate: 8_000_000, fps: 30 }) {
                Ok(mut hwe) => {
                    use taildesk_media::{Picture, VideoEncoder};
                    let (ew, eh) = (w & !1, h & !1);
                    let mut yuv = vec![0u8; ew * eh * 3 / 2];
                    let mut times = Vec::new();
                    let (mut bytes, mut outs, mut keys) = (0usize, 0usize, 0usize);
                    let mut err = None;
                    for t in 0..bench {
                        buf.copy_from_slice(&f.data);
                        let ox = (t * 17) % w.saturating_sub(300).max(1);
                        for y in 200..500.min(h) {
                            for x in ox..(ox + 300).min(w) {
                                buf[(y * w + x) * 4..(y * w + x) * 4 + 4].copy_from_slice(&[255, 255, 255, 255]);
                            }
                        }
                        taildesk_media::convert::bgra_to_i420(&buf, ew, eh, w * 4, &mut yuv)?;
                        let t0 = Instant::now();
                        match hwe.encode(&Picture::I420 { data: &yuv, width: ew, height: eh }) {
                            Ok(v) => {
                                for o in v {
                                    outs += 1;
                                    bytes += o.data.len();
                                    keys += o.keyframe as usize;
                                }
                            }
                            Err(e) => {
                                err = Some(e.to_string());
                                break;
                            }
                        }
                        times.push(t0.elapsed().as_secs_f64() * 1e3);
                        // 30fps 박자 (하드웨어 레이트 제어가 실제 간격을 보게)
                        std::thread::sleep(Duration::from_millis(33));
                    }
                    if let Some(e) = err {
                        let _ = writeln!(r, "하드웨어 H.264 ({}) 실패: {e}", hwe.name());
                    } else if !times.is_empty() {
                        times.sort_by(|a, b| a.partial_cmp(b).unwrap());
                        let avg = times.iter().sum::<f64>() / times.len() as f64;
                        let _ = writeln!(
                            r,
                            "하드웨어 H.264 ({}) {ew}x{eh} {bench}프레임: 입력→출력 평균 {avg:.1}ms 중앙 {:.1}ms 최대 {:.1}ms, 출력 {outs} (키 {keys}), 평균 {}KB/프레임",
                            hwe.name(),
                            times[times.len() / 2],
                            times[times.len() - 1],
                            bytes / outs.max(1) / 1024
                        );
                    }
                }
                Err(e) => {
                    let _ = writeln!(r, "하드웨어 H.264 없음: {e}");
                }
            }
        }
    }
    print!("{r}");
    if let Some(p) = out_path {
        std::fs::write(&p, r.as_bytes()).with_context(|| format!("{p} 쓰기"))?;
    }
    Ok(())
}

fn mean(f: &Frame) -> f64 {
    let mut s = 0u64;
    let mut n = 0u64;
    for p in f.data.chunks_exact(4).step_by(97) {
        s += p[0] as u64 + p[1] as u64 + p[2] as u64;
        n += 3;
    }
    if n == 0 {
        0.0
    } else {
        s as f64 / n as f64
    }
}

/// `console-run [--wait 초] -- <명령…>`: SYSTEM 으로 돌 때 이 exe 를 콘솔 세션에 띄우고 끝날 때까지 기다림.
pub fn console_run(args: &[String]) -> anyhow::Result<()> {
    let wait: u32 = super::arg_value(args, "--wait").and_then(|v| v.parse().ok()).unwrap_or(60);
    let pos = args.iter().position(|a| a == "--").context("-- 뒤에 명령 필요")?;
    let cmd: Vec<String> = args[pos + 1..]
        .iter()
        .map(|a| if a.contains(' ') { format!("\"{a}\"") } else { a.clone() })
        .collect();
    let session = super::session::console_session().context("콘솔 세션 없음")?;
    let exe = util::current_exe();
    let child = super::session::spawn_in_session(session, &exe, &cmd.join(" "))?;
    println!("세션 {session} 에 pid {} 실행: {}", child.pid, cmd.join(" "));
    if child.wait(wait * 1000) {
        println!("종료 코드 {:?}", child.exit_code());
    } else {
        println!("{wait}초 안에 안 끝나 종료시킴");
        child.kill();
    }
    Ok(())
}

/// `pipe-test`: 개발용(SYSTEM 전용). 코어 없이 서비스 쪽 감독(supervisor)을 띄워 실제 헬퍼 경로를 시험한다:
/// 콘솔 세션 헬퍼 기동 → 파이프(SYSTEM 전용) → Hello → Ready → 화면 목록/상태 → 스크린샷 → (송출 N초) → (배너 N초) → 종료.
pub fn pipe_test(args: &[String]) -> anyhow::Result<()> {
    use taildesk_proto::{DesktopCommand, DesktopEvent, EncodingParams, ImageFormat, SessionInfo, SessionKind};
    use tokio::sync::mpsc::unbounded_channel;

    super::logging::init_file("pipetest.log");
    let out_path = super::arg_value(args, "--out");
    let png_path = super::arg_value(args, "--png");
    let stream_secs: u64 = super::arg_value(args, "--stream").and_then(|v| v.parse().ok()).unwrap_or(0);
    let banner_secs: u64 = super::arg_value(args, "--banner").and_then(|v| v.parse().ok()).unwrap_or(0);
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    let report = rt.block_on(async move {
        let mut r = String::new();
        let (cmd_tx, cmd_rx) = unbounded_channel();
        let (ev_tx, mut ev_rx) = unbounded_channel::<DesktopEvent>();
        let (_ctl_tx, ctl_rx) = unbounded_channel();
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
        let sup = tokio::spawn(super::supervisor::supervise(cmd_rx, ev_tx, ctl_rx, stop_rx));
        let t0 = Instant::now();
        // 헬퍼 없을 때 스크린샷 → 즉시 오류여야 함
        let _ = cmd_tx.send(DesktopCommand::Screenshot { req: 99, display: None, scale: 0.5, format: ImageFormat::Png, quality: 80 });
        let mut ready = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(25);
        while let Ok(Some(ev)) = tokio::time::timeout_at(deadline, ev_rx.recv()).await {
            match ev {
                DesktopEvent::Ready => {
                    let _ = writeln!(r, "Ready {:.0}ms", t0.elapsed().as_secs_f64() * 1e3);
                    ready = true;
                    break;
                }
                DesktopEvent::Screenshot { req, result } => {
                    let _ = writeln!(r, "헬퍼 전 스크린샷 req {req}: {:?}", result.err());
                }
                other => {
                    let _ = writeln!(r, "이벤트 {}", summarize(&other));
                }
            }
        }
        if !ready {
            let _ = writeln!(r, "Ready 를 못 받음");
            let _ = stop_tx.send(true);
            let _ = sup.await;
            return r;
        }
        let send = |c: DesktopCommand| {
            let _ = cmd_tx.send(c);
        };
        send(DesktopCommand::SetEncoding(EncodingParams::default()));
        send(DesktopCommand::SetDisplay { id: 0 });
        send(DesktopCommand::Banner { sessions: vec![] });
        let ts = Instant::now();
        send(DesktopCommand::Screenshot { req: 1, display: None, scale: 0.5, format: ImageFormat::Png, quality: 80 });
        send(DesktopCommand::GetClipboard { req: 2 });
        send(DesktopCommand::GetDownloadDir { req: 3 });
        let mut got = 0;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while got < 3 {
            let Ok(Some(ev)) = tokio::time::timeout_at(deadline, ev_rx.recv()).await else { break };
            match ev {
                DesktopEvent::Screenshot { req, result } => {
                    got += 1;
                    match result {
                        Ok(s) => {
                            let _ = writeln!(r, "스크린샷 req {req}: {}x{} (원본 {}x{}) {}KB {:.0}ms", s.width, s.height, s.native_width, s.native_height, s.data.len() / 1024, ts.elapsed().as_secs_f64() * 1e3);
                            if let Some(p) = &png_path {
                                let _ = std::fs::write(p, &s.data);
                            }
                        }
                        Err(e) => {
                            let _ = writeln!(r, "스크린샷 실패: {e}");
                        }
                    }
                }
                DesktopEvent::ClipboardReply { req, text } => {
                    got += 1;
                    let _ = writeln!(r, "클립보드 req {req}: {}", text.map(|t| format!("{}자", t.chars().count())).unwrap_or("없음".into()));
                }
                DesktopEvent::DownloadDir { req, path } => {
                    got += 1;
                    let _ = writeln!(r, "다운로드 폴더 req {req}: {path:?}");
                }
                other => {
                    let _ = writeln!(r, "이벤트 {}", summarize(&other));
                }
            }
        }
        if stream_secs > 0 {
            let t = Instant::now();
            send(DesktopCommand::StartStream);
            send(DesktopCommand::KeyFrame);
            let (mut n, mut kf, mut bytes, mut first) = (0u64, 0u64, 0u64, None);
            let mut dims = (0, 0);
            let mut cursors = 0;
            let mut cpos = 0;
            let mut kf_req_at: Option<Instant> = None;
            let mut kf_latency = None;
            let deadline = tokio::time::Instant::now() + Duration::from_secs(stream_secs);
            while let Ok(Some(ev)) = tokio::time::timeout_at(deadline, ev_rx.recv()).await {
                match ev {
                    DesktopEvent::Frame { data, keyframe, width, height, .. } => {
                        n += 1;
                        bytes += data.len() as u64;
                        dims = (width, height);
                        if keyframe {
                            kf += 1;
                            if let Some(at) = kf_req_at.take() {
                                kf_latency = Some(at.elapsed());
                            }
                        }
                        if first.is_none() {
                            first = Some(t.elapsed());
                        }
                        // 중간에 키프레임 요청 (정지 화면에서도 IDR 이 나오는지)
                        if n == 5 {
                            send(DesktopCommand::KeyFrame);
                            kf_req_at = Some(Instant::now());
                        }
                    }
                    DesktopEvent::Cursor(_) => cursors += 1,
                    DesktopEvent::CursorPos { .. } => cpos += 1,
                    other => {
                        let _ = writeln!(r, "이벤트 {}", summarize(&other));
                    }
                }
            }
            send(DesktopCommand::StopStream);
            let secs = t.elapsed().as_secs_f64();
            let _ = writeln!(
                r,
                "송출 {secs:.1}s: 프레임 {n} ({:.1}fps) 키 {kf} {:?} 첫 프레임 {:?} 키프레임 요청→IDR {:?} {:.0}kbps 커서모양 {cursors} 커서위치 {cpos}",
                n as f64 / secs,
                dims,
                first,
                kf_latency,
                bytes as f64 * 8.0 / 1000.0 / secs
            );
        }
        if banner_secs > 0 {
            let s = SessionInfo {
                id: "s-pipetest".into(),
                kind: SessionKind::Viewer,
                device: "macbook-pro".into(),
                user: "tndnjstl@github".into(),
                addr: "100.64.0.1".into(),
                ..Default::default()
            };
            send(DesktopCommand::Banner { sessions: vec![s] });
            tokio::time::sleep(Duration::from_secs(banner_secs)).await;
            send(DesktopCommand::Banner { sessions: vec![] });
            let _ = writeln!(r, "배너 {banner_secs}초 표시 후 숨김");
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        while let Ok(ev) = ev_rx.try_recv() {
            let _ = writeln!(r, "이벤트 {}", summarize(&ev));
        }
        let _ = stop_tx.send(true);
        let _ = tokio::time::timeout(Duration::from_secs(8), sup).await;
        let _ = writeln!(r, "종료 {:.1}s", t0.elapsed().as_secs_f64());
        r
    });
    print!("{report}");
    if let Some(p) = out_path {
        std::fs::write(&p, report.as_bytes())?;
    }
    Ok(())
}

fn summarize(ev: &taildesk_proto::DesktopEvent) -> String {
    use taildesk_proto::DesktopEvent::*;
    #[allow(unreachable_patterns)]
    match ev {
        Displays { list, current } => format!("Displays {} 개 current {current}: {:?}", list.len(), list.iter().map(|d| format!("{} {}x{} scale {}", d.name, d.width, d.height, d.scale)).collect::<Vec<_>>()),
        State(s) => format!("State {s:?}"),
        Frame { width, height, keyframe, data, .. } => format!("Frame {width}x{height} kf {keyframe} {}B", data.len()),
        Cursor(c) => format!("Cursor {} {}x{}", c.id, c.w, c.h),
        CursorPos { x, y, visible } => format!("CursorPos {x:.3},{y:.3} {visible}"),
        Clipboard { text } => format!("Clipboard {}자", text.chars().count()),
        Log { level, msg } => format!("Log {level} {msg}"),
        KickRequest { id } => format!("KickRequest {id}"),
        Ready => "Ready".into(),
        other => format!("{:?}", std::mem::discriminant(other)),
    }
}

/// `user-run -- <명령줄>`: 개발용(SYSTEM 전용). 콘솔 사용자 권한으로 실행하고 pid 를 출력/기록.
pub fn user_run(args: &[String]) -> anyhow::Result<()> {
    let out = super::arg_value(args, "--out");
    let pos = args.iter().position(|a| a == "--").context("-- 뒤에 명령 필요")?;
    let cmd = args[pos + 1..].join(" ");
    let pid = super::session::spawn_as_console_user(&cmd)?;
    let msg = format!("pid {pid}: {cmd}\n");
    print!("{msg}");
    if let Some(p) = out {
        std::fs::write(p, msg)?;
    }
    Ok(())
}

/// 같은 데스크톱의 배너 창(TailDeskBanner) 상태: 보임·위치·캡처 제외 속성
fn banner_probe() -> String {
    use windows::core::w;
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, GetWindowDisplayAffinity, GetWindowRect, IsWindowVisible};
    unsafe {
        let Ok(h) = FindWindowW(w!("TailDeskBanner"), None) else { return "없음".into() };
        let mut rc = RECT::default();
        let _ = GetWindowRect(h, &mut rc);
        let mut aff = 0u32;
        let _ = GetWindowDisplayAffinity(h, &mut aff);
        format!(
            "있음 보임={} 위치=({},{})-({},{}) 크기 {}x{} 표시속성={:#x}{}",
            IsWindowVisible(h).as_bool(),
            rc.left,
            rc.top,
            rc.right,
            rc.bottom,
            rc.right - rc.left,
            rc.bottom - rc.top,
            aff,
            if aff == 0x11 { "(WDA_EXCLUDEFROMCAPTURE)" } else { "" }
        )
    }
}
