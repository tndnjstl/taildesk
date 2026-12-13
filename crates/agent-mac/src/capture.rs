//! ScreenCaptureKit 캡처 → H.264 인코딩(송출), 스크린샷.
//!
//! - 송출: 화면마다 SCStream 하나. 해상도는 기본 **논리 해상도(포인트)** × EncodingParams.scale 로
//!   SCK(GPU)가 줄여서 준다. 픽셀 형식은 NV12(BT.601 제한범위) → I420 은 복사만 하면 된다.
//! - SCK 는 화면 변화가 없으면 프레임을 안 준다 → 마지막 프레임(I420)을 보관했다가 KeyFrame 때 재인코딩.
//! - 우리 앱(배너)은 필터에서 빼서 원격 화면에 안 찍힌다.
//! - 스크린샷: SCScreenshotManager 로 물리 픽셀 × scale 크기 BGRA 를 받아 PNG/JPEG.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{define_class, msg_send, AllocAnyThread, DefinedClass};
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::{kCGColorSpaceSRGB, kCGDisplayStreamYCbCrMatrix_ITU_R_601_4};
use objc2_core_media::{CMSampleBuffer, CMTime};
use objc2_core_video::{
    kCVPixelFormatType_32BGRA, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
    CVPixelBuffer, CVPixelBufferGetBaseAddress, CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRow,
    CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferGetHeight, CVPixelBufferGetHeightOfPlane, CVPixelBufferGetPixelFormatType,
    CVPixelBufferGetWidth, CVPixelBufferGetWidthOfPlane, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
    CVPixelBufferUnlockBaseAddress,
};
use objc2_foundation::{NSArray, NSDictionary, NSError, NSNumber, NSObject, NSObjectProtocol, NSString};
use objc2_screen_capture_kit::{
    SCContentFilter, SCFrameStatus, SCRunningApplication, SCScreenshotManager, SCShareableContent, SCStream, SCStreamConfiguration,
    SCStreamDelegate, SCStreamFrameInfoStatus, SCStreamOutput, SCStreamOutputType, SCWindow,
};
use taildesk_media::{encode_image, EncoderSettings, H264Encoder, ImageKind};
use taildesk_proto::{DesktopEvent, EncodingParams, ImageFormat, Screenshot};

use crate::displays::Display;
use crate::shared::Shared;

/// 캡처 스레드로 가는 메시지
#[derive(Debug)]
pub enum CapMsg {
    Start,
    Stop,
    KeyFrame,
    SetDisplay(u32),
    SetEncoding(EncodingParams),
    /// 새 프레임이 슬롯에 들어옴
    FrameReady,
    /// 스트림이 스스로 멈춤 (오류, 화면 꺼짐, 권한 회수 …)
    StreamEnded { gen: u64, error: String },
    /// 화면 구성이 바뀜 (shared.displays 갱신 후)
    DisplaysChanged,
    /// 배너가 새로 떴음 → 필터(우리 앱 제외) 다시 적용
    RefreshFilter,
}

/// I420 한 장
pub struct RawFrame {
    pub i420: Vec<u8>,
    pub w: usize,
    pub h: usize,
    pub ts_us: u64,
}

/// SCK 콜백 → 캡처 스레드 사이 최신 프레임 한 칸 (밀리면 오래된 건 버림)
pub struct FrameSlot {
    gen: AtomicU64,
    latest: Mutex<Option<RawFrame>>,
    spare: Mutex<Vec<Vec<u8>>>,
}

impl FrameSlot {
    fn new() -> Self {
        Self { gen: AtomicU64::new(0), latest: Mutex::new(None), spare: Mutex::new(Vec::new()) }
    }
    fn take_spare(&self) -> Vec<u8> {
        self.spare.lock().unwrap().pop().unwrap_or_default()
    }
    fn give_back(&self, v: Vec<u8>) {
        let mut s = self.spare.lock().unwrap();
        if s.len() < 3 {
            s.push(v);
        }
    }
}

/// 송출 통계 (시험 모드·로그용)
#[derive(Debug, Default, Clone)]
pub struct Stats {
    pub captured: u64,
    pub encoded: u64,
    pub keyframes: u64,
    pub bytes: u64,
    pub encode_us: u64,
    pub convert_us: u64,
    pub width: usize,
    pub height: usize,
}

pub type SharedStats = Arc<Mutex<Stats>>;

/// Retained 를 스레드 너머로 보내기 위한 상자 (SCK 객체는 스레드 안전하게 설계됨)
struct SendBox<T>(T);
unsafe impl<T> Send for SendBox<T> {}

// ───────────────────────── 픽셀 변환 ─────────────────────────

/// NV12(Y 평면 + CbCr 교차 평면) → I420. w,h 짝수.
pub fn nv12_to_i420(y: &[u8], y_stride: usize, uv: &[u8], uv_stride: usize, w: usize, h: usize, out: &mut Vec<u8>) {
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
}

/// CVPixelBuffer(NV12 또는 BGRA) → I420. 돌려주는 값: (w, h)
unsafe fn pixel_buffer_to_i420(pb: &CVPixelBuffer, out: &mut Vec<u8>) -> Option<(usize, usize)> {
    if CVPixelBufferLockBaseAddress(pb, CVPixelBufferLockFlags::ReadOnly) != 0 {
        return None;
    }
    let fmt = CVPixelBufferGetPixelFormatType(pb);
    let res = if fmt == kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange || fmt == kCVPixelFormatType_420YpCbCr8BiPlanarFullRange {
        let w = CVPixelBufferGetWidthOfPlane(pb, 0) & !1;
        let h = CVPixelBufferGetHeightOfPlane(pb, 0) & !1;
        let (ys, uvs) = (CVPixelBufferGetBytesPerRowOfPlane(pb, 0), CVPixelBufferGetBytesPerRowOfPlane(pb, 1));
        let (yp, uvp) = (CVPixelBufferGetBaseAddressOfPlane(pb, 0) as *const u8, CVPixelBufferGetBaseAddressOfPlane(pb, 1) as *const u8);
        if w < 2 || h < 2 || yp.is_null() || uvp.is_null() {
            None
        } else {
            let y = std::slice::from_raw_parts(yp, ys * h);
            let uv = std::slice::from_raw_parts(uvp, uvs * (h / 2));
            nv12_to_i420(y, ys, uv, uvs, w, h, out);
            Some((w, h))
        }
    } else if fmt == kCVPixelFormatType_32BGRA {
        let w = CVPixelBufferGetWidth(pb) & !1;
        let h = CVPixelBufferGetHeight(pb) & !1;
        let stride = CVPixelBufferGetBytesPerRow(pb);
        let p = CVPixelBufferGetBaseAddress(pb) as *const u8;
        if w < 2 || h < 2 || p.is_null() {
            None
        } else {
            let src = std::slice::from_raw_parts(p, stride * h);
            out.resize(w * h * 3 / 2, 0);
            taildesk_media::convert::bgra_to_i420(src, w, h, stride, out).ok().map(|_| (w, h))
        }
    } else {
        None
    };
    CVPixelBufferUnlockBaseAddress(pb, CVPixelBufferLockFlags::ReadOnly);
    res
}

/// CVPixelBuffer(BGRA) → 복사본 (data, w, h, stride)
unsafe fn pixel_buffer_bgra(pb: &CVPixelBuffer) -> Result<(Vec<u8>, usize, usize, usize), String> {
    if CVPixelBufferLockBaseAddress(pb, CVPixelBufferLockFlags::ReadOnly) != 0 {
        return Err("픽셀 버퍼 잠금 실패".into());
    }
    let fmt = CVPixelBufferGetPixelFormatType(pb);
    let (w, h, stride) = (CVPixelBufferGetWidth(pb), CVPixelBufferGetHeight(pb), CVPixelBufferGetBytesPerRow(pb));
    let p = CVPixelBufferGetBaseAddress(pb) as *const u8;
    let r = if fmt != kCVPixelFormatType_32BGRA || p.is_null() || w == 0 || h == 0 {
        Err(format!("예상 밖 픽셀 형식 {fmt:#x}"))
    } else {
        Ok((std::slice::from_raw_parts(p, stride * h).to_vec(), w, h, stride))
    };
    CVPixelBufferUnlockBaseAddress(pb, CVPixelBufferLockFlags::ReadOnly);
    r
}

/// 샘플 버퍼의 SCFrameStatus
unsafe fn frame_status(sb: &CMSampleBuffer) -> Option<isize> {
    let arr = sb.sample_attachments_array(false)?;
    let arr: &NSArray<NSDictionary<NSString, AnyObject>> = &*(CFRetained::as_ptr(&arr).as_ptr() as *const NSArray<NSDictionary<NSString, AnyObject>>);
    let dict = arr.firstObject()?;
    let v = dict.objectForKey(SCStreamFrameInfoStatus)?;
    let n = v.downcast_ref::<NSNumber>()?;
    Some(n.integerValue())
}

// ───────────────────────── SCK 출력 객체 ─────────────────────────

pub struct OutputIvars {
    slot: Arc<FrameSlot>,
    tx: Sender<CapMsg>,
    gen: u64,
    shared: Arc<Shared>,
    stats: SharedStats,
}

define_class!(
    // SAFETY: NSObject 는 하위 클래스 제약이 없고, Drop 을 구현하지 않는다.
    #[unsafe(super(NSObject))]
    #[name = "TDStreamOutput"]
    #[ivars = OutputIvars]
    pub struct StreamOutput;

    unsafe impl NSObjectProtocol for StreamOutput {}

    unsafe impl SCStreamOutput for StreamOutput {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn did_output(&self, _stream: &SCStream, sample: &CMSampleBuffer, ty: SCStreamOutputType) {
            if ty == SCStreamOutputType::Screen {
                autoreleasepool(|_| self.on_sample(sample));
            }
        }
    }

    unsafe impl SCStreamDelegate for StreamOutput {
        #[unsafe(method(stream:didStopWithError:))]
        fn did_stop(&self, _stream: &SCStream, error: &NSError) {
            let iv = self.ivars();
            let _ = iv.tx.send(CapMsg::StreamEnded { gen: iv.gen, error: error.localizedDescription().to_string() });
        }
    }
);

impl StreamOutput {
    fn new(ivars: OutputIvars) -> Retained<Self> {
        let this = Self::alloc().set_ivars(ivars);
        unsafe { msg_send![super(this), init] }
    }

    fn on_sample(&self, sample: &CMSampleBuffer) {
        let iv = self.ivars();
        if iv.slot.gen.load(Ordering::Acquire) != iv.gen {
            return; // 예전 스트림
        }
        unsafe {
            if !sample.is_valid() {
                return;
            }
            match frame_status(sample) {
                Some(s) if s == SCFrameStatus::Complete.0 => {}
                Some(_) => return, // Idle(변화 없음)/Blank/Suspended …
                None => {}
            }
            let Some(ib) = sample.image_buffer() else { return };
            let ts_us = iv.shared.now_us();
            let t0 = Instant::now();
            let mut buf = iv.slot.take_spare();
            let Some((w, h)) = pixel_buffer_to_i420(&ib, &mut buf) else {
                iv.slot.give_back(buf);
                return;
            };
            {
                let mut st = iv.stats.lock().unwrap();
                st.captured += 1;
                st.convert_us += t0.elapsed().as_micros() as u64;
            }
            let was_empty = {
                let mut latest = iv.slot.latest.lock().unwrap();
                let old = latest.replace(RawFrame { i420: buf, w, h, ts_us });
                match old {
                    Some(o) => {
                        iv.slot.give_back(o.i420);
                        false
                    }
                    None => true,
                }
            };
            if was_empty {
                let _ = iv.tx.send(CapMsg::FrameReady);
            }
        }
    }
}

// ───────────────────────── SCK 도우미 ─────────────────────────

/// 완료 블록(오류만 받는)을 기다린다
fn wait_err(timeout: Duration, f: impl FnOnce(&block2::DynBlock<dyn Fn(*mut NSError)>)) -> Result<(), String> {
    let (tx, rx) = std::sync::mpsc::channel::<Result<(), String>>();
    let blk = RcBlock::new(move |err: *mut NSError| {
        let r = if err.is_null() { Ok(()) } else { Err(unsafe { (*err).localizedDescription().to_string() }) };
        let _ = tx.send(r);
    });
    f(&blk);
    rx.recv_timeout(timeout).map_err(|_| "ScreenCaptureKit 응답 시간 초과".to_string())?
}

/// 권한 오류면 안내 문구를 붙인다
fn explain(err: String) -> String {
    let l = err.to_lowercase();
    if l.contains("declined") || l.contains("tcc") || l.contains("permission") || l.contains("not authorized") || err.contains("권한") || err.contains("거부")
    {
        format!("화면 기록 권한이 없습니다 ({err}) — {}", crate::perms::SCREEN_HINT)
    } else {
        err
    }
}

/// 공유 가능한 화면·앱 목록 (권한 없으면 오류)
fn shareable_content() -> Result<Retained<SCShareableContent>, String> {
    let (tx, rx) = std::sync::mpsc::channel::<Result<SendBox<Retained<SCShareableContent>>, String>>();
    let blk = RcBlock::new(move |content: *mut SCShareableContent, err: *mut NSError| {
        let r = match unsafe { Retained::retain(content) } {
            Some(c) => Ok(SendBox(c)),
            None => Err(if err.is_null() { "화면 목록을 받지 못함".to_string() } else { unsafe { (*err).localizedDescription().to_string() } }),
        };
        let _ = tx.send(r);
    });
    unsafe { SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(false, true, &blk) };
    match rx.recv_timeout(Duration::from_secs(8)) {
        Ok(Ok(b)) => Ok(b.0),
        Ok(Err(e)) => Err(explain(e)),
        Err(_) => Err(explain("ScreenCaptureKit 응답 시간 초과 (권한 확인 창이 떠 있을 수 있음)".into())),
    }
}

/// 이 화면 전체, 단 우리 앱(배너) 창은 뺀 필터
fn make_filter(content: &SCShareableContent, cg: u32) -> Result<Retained<SCContentFilter>, String> {
    unsafe {
        let displays = content.displays();
        let disp = displays.iter().find(|d| d.displayID() == cg).ok_or_else(|| format!("SCK 화면 목록에 {cg} 이 없음"))?;
        let pid = std::process::id() as i32;
        let mine: Vec<Retained<SCRunningApplication>> = if crate::shared::debug_show_banner() {
            Vec::new()
        } else {
            content.applications().iter().filter(|a| a.processID() == pid).collect()
        };
        let apps = NSArray::from_retained_slice(&mine);
        let none: Retained<NSArray<SCWindow>> = NSArray::new();
        Ok(SCContentFilter::initWithDisplay_excludingApplications_exceptingWindows(SCContentFilter::alloc(), &disp, &apps, &none))
    }
}

fn make_config(w: usize, h: usize, fps: u32, pixel_format: u32) -> Retained<SCStreamConfiguration> {
    unsafe {
        let cfg = SCStreamConfiguration::new();
        cfg.setWidth(w);
        cfg.setHeight(h);
        cfg.setMinimumFrameInterval(CMTime::new(1, fps.clamp(1, 120) as i32));
        cfg.setPixelFormat(pixel_format);
        cfg.setShowsCursor(false);
        cfg.setQueueDepth(5);
        cfg.setCapturesAudio(false);
        cfg.setColorSpaceName(kCGColorSpaceSRGB);
        if pixel_format != kCVPixelFormatType_32BGRA {
            cfg.setColorMatrix(kCGDisplayStreamYCbCrMatrix_ITU_R_601_4);
        }
        cfg
    }
}

/// 송출 해상도: 기본 논리 해상도(포인트) × scale (짝수). TAILDESK_MAC_NATIVE=1 이면 물리 픽셀 기준.
pub fn stream_dims(d: &Display, scale: f64) -> (usize, usize) {
    let native = std::env::var_os("TAILDESK_MAC_NATIVE").is_some_and(|v| v != "0");
    let (mut bw, mut bh) = if native { (d.px.0 as f64, d.px.1 as f64) } else { (d.bounds.2, d.bounds.3) };
    // 소프트웨어 인코딩 한계: 약 2560x1600 넘으면 줄임
    let max_area = 2560.0 * 1600.0;
    if bw * bh > max_area {
        let k = (max_area / (bw * bh)).sqrt();
        bw *= k;
        bh *= k;
    }
    let s = if scale.is_finite() { scale.clamp(0.1, 1.0) } else { 1.0 };
    let even = |v: f64| ((v.round() as usize) & !1).max(2);
    (even(bw * s), even(bh * s))
}

// ───────────────────────── 캡처 스레드 ─────────────────────────

struct Active {
    stream: Retained<SCStream>,
    output: Retained<StreamOutput>,
    gen: u64,
    cg: u32,
    dims: (usize, usize),
    fps: u32,
}

struct Capturer {
    shared: Arc<Shared>,
    tx: Sender<CapMsg>,
    slot: Arc<FrameSlot>,
    queue: DispatchRetained<DispatchQueue>,
    params: EncodingParams,
    encoder: H264Encoder,
    active: Option<Active>,
    want: bool,
    last: Option<RawFrame>,
    kf_pending: Option<u32>,
    last_encode: Instant,
    last_ts: u64,
    next_gen: u64,
    last_attempt: Option<Instant>,
    fails: u32,
    stats: SharedStats,
    stats_log: Instant,
}

/// 캡처 스레드 시작. 돌려주는 값: 메시지 송신단
pub fn spawn(shared: Arc<Shared>, stats: SharedStats) -> Sender<CapMsg> {
    let (tx, rx) = std::sync::mpsc::channel();
    let tx2 = tx.clone();
    std::thread::Builder::new()
        .name("td-capture".into())
        .spawn(move || {
            crate::shared::set_thread_qos(true);
            let params = EncodingParams::default();
            let mut c = Capturer {
                shared,
                tx: tx2,
                slot: Arc::new(FrameSlot::new()),
                queue: DispatchQueue::new("com.tndnjstl.taildesk.sck", None),
                params,
                encoder: H264Encoder::new(EncoderSettings { bitrate: params.bitrate, fps: params.fps }),
                active: None,
                want: false,
                last: None,
                kf_pending: None,
                last_encode: Instant::now(),
                last_ts: 0,
                next_gen: 1,
                last_attempt: None,
                fails: 0,
                stats,
                stats_log: Instant::now(),
            };
            c.run(rx);
        })
        .expect("캡처 스레드");
    tx
}

impl Capturer {
    fn run(&mut self, rx: Receiver<CapMsg>) {
        loop {
            let timeout = if self.kf_pending.is_some() { Duration::from_millis(60) } else { Duration::from_millis(500) };
            match rx.recv_timeout(timeout) {
                Ok(m) => autoreleasepool(|_| self.handle(m)),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    self.stop_stream();
                    return;
                }
            }
            autoreleasepool(|_| self.tick());
        }
    }

    fn handle(&mut self, m: CapMsg) {
        match m {
            CapMsg::Start => {
                self.want = true;
                self.shared.streaming.store(true, Ordering::Relaxed);
                self.shared.cursor_resend.store(true, Ordering::Relaxed);
                self.encoder = H264Encoder::new(EncoderSettings { bitrate: self.params.bitrate, fps: self.params.fps });
                self.kf_pending = Some(0);
                self.fails = 0;
                if self.active.is_none() {
                    self.try_start();
                }
            }
            CapMsg::Stop => {
                self.want = false;
                self.shared.streaming.store(false, Ordering::Relaxed);
                self.kf_pending = None;
                self.stop_stream();
                if let Some(f) = self.last.take() {
                    self.slot.give_back(f.i420);
                }
            }
            CapMsg::KeyFrame => {
                self.encoder.request_keyframe();
                self.shared.cursor_resend.store(true, Ordering::Relaxed);
                self.kf_pending = Some(0);
                self.reencode_last();
            }
            CapMsg::SetDisplay(id) => {
                let n = self.shared.displays.read().unwrap().len() as u32;
                if id < n {
                    let old = self.shared.current.swap(id, Ordering::Relaxed);
                    if old != id && self.active.is_some() {
                        self.restart();
                    }
                } else {
                    tracing::warn!("없는 화면 번호 {id} (화면 {n}개)");
                }
                self.shared.send_displays();
            }
            CapMsg::SetEncoding(p) => {
                let old = self.params;
                self.params = p;
                self.encoder.set_settings(EncoderSettings { bitrate: p.bitrate, fps: p.fps });
                if let Some(a) = &self.active {
                    let d = self.shared.current_display();
                    let dims = d.as_ref().map(|d| stream_dims(d, p.scale)).unwrap_or(a.dims);
                    if dims != a.dims || p.fps.clamp(1, 120) != a.fps {
                        self.update_config(dims, p.fps.clamp(1, 120));
                    }
                }
                if old != p {
                    tracing::info!("인코딩 설정: {} kbps, {} fps, scale {}", p.bitrate / 1000, p.fps, p.scale);
                }
            }
            CapMsg::FrameReady => {
                let f = self.slot.latest.lock().unwrap().take();
                if let Some(f) = f {
                    if self.want {
                        self.encode(&f, false);
                    }
                    if let Some(old) = self.last.replace(f) {
                        self.slot.give_back(old.i420);
                    }
                }
            }
            CapMsg::StreamEnded { gen, error } => {
                if self.active.as_ref().is_some_and(|a| a.gen == gen) {
                    self.shared.log("warn", format!("캡처 스트림이 멈춤: {error}"));
                    self.active = None;
                    self.slot.gen.store(0, Ordering::Release);
                    self.set_capturing(false);
                    self.last_attempt = Some(Instant::now());
                }
            }
            CapMsg::DisplaysChanged => {
                let n = self.shared.displays.read().unwrap().len() as u32;
                if self.shared.current.load(Ordering::Relaxed) >= n {
                    self.shared.current.store(0, Ordering::Relaxed);
                }
                if let (Some(a), Some(d)) = (&self.active, self.shared.current_display()) {
                    if a.cg != d.cg || a.dims != stream_dims(&d, self.params.scale) {
                        self.restart();
                    }
                }
            }
            CapMsg::RefreshFilter => {
                if let Some(a) = &self.active {
                    match shareable_content().and_then(|c| make_filter(&c, a.cg)) {
                        Ok(f) => {
                            let stream = &a.stream;
                            if let Err(e) = wait_err(Duration::from_secs(3), |b| unsafe { stream.updateContentFilter_completionHandler(&f, Some(b)) }) {
                                tracing::debug!("필터 갱신 실패: {e}");
                            }
                        }
                        Err(e) => tracing::debug!("필터 갱신 실패: {e}"),
                    }
                }
            }
        }
    }

    fn tick(&mut self) {
        // 스트림을 원하는데 없음 → 다시 시도 (권한 대기, 화면 깨어남 …), 실패할수록 천천히
        if self.want && self.active.is_none() {
            let backoff = Duration::from_secs((2u64 << self.fails.min(4)).min(30));
            if self.last_attempt.is_none_or(|t| t.elapsed() >= backoff) {
                self.try_start();
            }
        }
        // 키프레임 대기 중인데 새 프레임이 안 옴 → 마지막 프레임 재인코딩
        if let Some(n) = self.kf_pending {
            if n >= 20 {
                self.kf_pending = None;
            } else if self.last_encode.elapsed() >= Duration::from_millis(60) {
                self.kf_pending = Some(n + 1);
                self.reencode_last();
            }
        }
        if self.want && self.stats_log.elapsed() >= Duration::from_secs(30) {
            self.stats_log = Instant::now();
            let st = self.stats.lock().unwrap().clone();
            tracing::debug!(
                "송출 {}x{}: 캡처 {} 인코딩 {} (키 {}) {:.1}MB, 평균 인코딩 {:.1}ms",
                st.width,
                st.height,
                st.captured,
                st.encoded,
                st.keyframes,
                st.bytes as f64 / 1e6,
                st.encode_us as f64 / st.encoded.max(1) as f64 / 1000.0
            );
        }
    }

    fn reencode_last(&mut self) {
        if !self.want {
            return;
        }
        if let Some(f) = self.last.take() {
            self.encode(&f, true);
            self.last = Some(f);
        }
    }

    fn encode(&mut self, f: &RawFrame, again: bool) {
        let t0 = Instant::now();
        let mut buf = self.slot.take_spare();
        buf.clear();
        buf.extend_from_slice(&f.i420);
        let r = self.encoder.encode_i420(buf, f.w, f.h);
        self.last_encode = Instant::now();
        match r {
            Ok(Some(ef)) => {
                if ef.keyframe {
                    self.kf_pending = None;
                }
                let ts = if again { self.shared.now_us() } else { f.ts_us }.max(self.last_ts + 1);
                self.last_ts = ts;
                {
                    let mut st = self.stats.lock().unwrap();
                    st.encoded += 1;
                    st.keyframes += ef.keyframe as u64;
                    st.bytes += ef.data.len() as u64;
                    st.encode_us += t0.elapsed().as_micros() as u64;
                    st.width = ef.width as usize;
                    st.height = ef.height as usize;
                }
                self.shared.send(DesktopEvent::Frame { data: ef.data, keyframe: ef.keyframe, ts_us: ts, width: ef.width, height: ef.height });
            }
            Ok(None) => {}
            Err(e) => tracing::warn!("인코딩 실패: {e}"),
        }
    }

    fn set_capturing(&self, on: bool) {
        self.shared.capturing.store(on, Ordering::Relaxed);
        self.shared.publish_state(false);
    }

    fn try_start(&mut self) {
        self.last_attempt = Some(Instant::now());
        match self.start_stream() {
            Ok(()) => {
                self.fails = 0;
            }
            Err(e) => {
                self.fails += 1;
                if self.fails <= 3 || self.fails % 10 == 0 {
                    self.shared.log("warn", format!("캡처 시작 실패({}번째): {e}", self.fails));
                }
                self.set_capturing(false);
            }
        }
    }

    fn start_stream(&mut self) -> Result<(), String> {
        let d = self.shared.current_display().ok_or("화면이 없음")?;
        let content = shareable_content()?;
        let filter = make_filter(&content, d.cg)?;
        let dims = stream_dims(&d, self.params.scale);
        let fps = self.params.fps.clamp(1, 120);
        let cfg = make_config(dims.0, dims.1, fps, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange);
        let gen = self.next_gen;
        self.next_gen += 1;
        self.slot.gen.store(gen, Ordering::Release);
        let output = StreamOutput::new(OutputIvars {
            slot: self.slot.clone(),
            tx: self.tx.clone(),
            gen,
            shared: self.shared.clone(),
            stats: self.stats.clone(),
        });
        let proto: &ProtocolObject<dyn SCStreamOutput> = ProtocolObject::from_ref(&*output);
        let delegate: &ProtocolObject<dyn SCStreamDelegate> = ProtocolObject::from_ref(&*output);
        let stream = unsafe { SCStream::initWithFilter_configuration_delegate(SCStream::alloc(), &filter, &cfg, Some(delegate)) };
        unsafe { stream.addStreamOutput_type_sampleHandlerQueue_error(proto, SCStreamOutputType::Screen, Some(&self.queue)) }
            .map_err(|e| format!("출력 추가 실패: {}", e.localizedDescription()))?;
        wait_err(Duration::from_secs(8), |b| unsafe { stream.startCaptureWithCompletionHandler(Some(b)) }).map_err(explain)?;
        tracing::info!("캡처 시작: 화면 {} ({}x{}pt → {}x{}), {} fps", d.info.id, d.bounds.2, d.bounds.3, dims.0, dims.1, fps);
        self.active = Some(Active { stream, output, gen, cg: d.cg, dims, fps });
        self.set_capturing(true);
        Ok(())
    }

    fn update_config(&mut self, dims: (usize, usize), fps: u32) {
        let Some(a) = &mut self.active else { return };
        let cfg = make_config(dims.0, dims.1, fps, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange);
        let stream = &a.stream;
        match wait_err(Duration::from_secs(3), |b| unsafe { stream.updateConfiguration_completionHandler(&cfg, Some(b)) }) {
            Ok(()) => {
                a.dims = dims;
                a.fps = fps;
                self.encoder.request_keyframe();
                self.kf_pending = Some(0);
                tracing::info!("캡처 설정 변경: {}x{}, {} fps", dims.0, dims.1, fps);
            }
            Err(e) => {
                tracing::warn!("캡처 설정 변경 실패({e}) → 다시 시작");
                self.restart();
            }
        }
    }

    fn restart(&mut self) {
        self.stop_stream();
        if let Some(f) = self.last.take() {
            self.slot.give_back(f.i420);
        }
        self.encoder.request_keyframe();
        self.kf_pending = Some(0);
        if self.want {
            self.try_start();
        }
    }

    fn stop_stream(&mut self) {
        if let Some(a) = self.active.take() {
            self.slot.gen.store(0, Ordering::Release);
            let stream = &a.stream;
            if let Err(e) = wait_err(Duration::from_secs(3), |b| unsafe { stream.stopCaptureWithCompletionHandler(Some(b)) }) {
                tracing::debug!("캡처 중지: {e}");
            }
            let proto: &ProtocolObject<dyn SCStreamOutput> = ProtocolObject::from_ref(&*a.output);
            let _ = unsafe { a.stream.removeStreamOutput_type_error(proto, SCStreamOutputType::Screen) };
            tracing::info!("캡처 중지");
        }
        if let Some(f) = self.slot.latest.lock().unwrap().take() {
            self.slot.give_back(f.i420);
        }
        self.set_capturing(false);
    }
}

// ───────────────────────── 스크린샷 ─────────────────────────

/// 스크린샷을 별도 스레드에서 찍어 DesktopEvent::Screenshot 으로 답한다.
pub fn screenshot_async(shared: Arc<Shared>, req: u64, display: Option<u32>, scale: f64, format: ImageFormat, quality: u8) {
    std::thread::Builder::new()
        .name("td-shot".into())
        .spawn(move || {
            let result = autoreleasepool(|_| take_screenshot(&shared, display, scale, format, quality));
            if let Err(e) = &result {
                tracing::warn!("스크린샷 실패: {e}");
            }
            shared.send(DesktopEvent::Screenshot { req, result });
        })
        .expect("스크린샷 스레드");
}

/// 스크린샷 한 장 (BGRA) — (data, w, h, stride, 화면)
pub fn capture_bgra(shared: &Shared, display: Option<u32>, scale: f64) -> Result<(Vec<u8>, usize, usize, usize, Display), String> {
    let idx = display.unwrap_or_else(|| shared.current.load(Ordering::Relaxed));
    let d = shared.display(idx).ok_or_else(|| format!("없는 화면 번호 {idx}"))?;
    let content = shareable_content()?;
    let filter = make_filter(&content, d.cg)?;
    let s = if scale.is_finite() { scale.clamp(0.05, 1.0) } else { 1.0 };
    let w = ((d.px.0 as f64 * s).round() as usize).max(1);
    let h = ((d.px.1 as f64 * s).round() as usize).max(1);
    let cfg = make_config(w, h, 1, kCVPixelFormatType_32BGRA);
    type ShotResult = Result<(Vec<u8>, usize, usize, usize), String>;
    let (tx, rx) = std::sync::mpsc::channel::<ShotResult>();
    let blk = RcBlock::new(move |sb: *mut CMSampleBuffer, err: *mut NSError| {
        let r = if sb.is_null() {
            Err(if err.is_null() { "스크린샷 실패".to_string() } else { unsafe { (*err).localizedDescription().to_string() } })
        } else {
            unsafe {
                match (*sb).image_buffer() {
                    Some(ib) => pixel_buffer_bgra(&ib),
                    None => Err("이미지 없음".to_string()),
                }
            }
        };
        let _ = tx.send(r);
    });
    unsafe { SCScreenshotManager::captureSampleBufferWithFilter_configuration_completionHandler(&filter, &cfg, Some(&blk)) };
    let (data, bw, bh, stride) = rx.recv_timeout(Duration::from_secs(10)).map_err(|_| "스크린샷 시간 초과".to_string())?.map_err(explain)?;
    Ok((data, bw, bh, stride, d))
}

fn take_screenshot(shared: &Shared, display: Option<u32>, scale: f64, format: ImageFormat, quality: u8) -> Result<Screenshot, String> {
    let (data, w, h, stride, d) = capture_bgra(shared, display, scale)?;
    let kind = match format {
        ImageFormat::Png => ImageKind::Png,
        ImageFormat::Jpeg => ImageKind::Jpeg(quality.clamp(1, 100)),
    };
    let (img, iw, ih) = encode_image(&data, w, h, stride, w, h, kind).map_err(|e| e.to_string())?;
    Ok(Screenshot { data: img, format, display: d.info.id, width: iw, height: ih, native_width: d.px.0, native_height: d.px.1 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nv12_to_i420_with_stride() {
        let (w, h) = (4, 2);
        let ys = 8; // 줄 끝 여유
        let uvs = 6;
        let mut y = vec![0u8; ys * h];
        for r in 0..h {
            for c in 0..w {
                y[r * ys + c] = (r * 10 + c) as u8;
            }
        }
        let mut uv = vec![0u8; uvs];
        uv[..4].copy_from_slice(&[100, 200, 101, 201]);
        let mut out = Vec::new();
        nv12_to_i420(&y, ys, &uv, uvs, w, h, &mut out);
        assert_eq!(out.len(), 12);
        assert_eq!(&out[..8], &[0, 1, 2, 3, 10, 11, 12, 13]);
        assert_eq!(&out[8..10], &[100, 101]); // U
        assert_eq!(&out[10..12], &[200, 201]); // V
    }

    #[test]
    fn dims_logical_and_scaled() {
        let d = Display {
            info: Default::default(),
            cg: 1,
            bounds: (0.0, 0.0, 1512.0, 982.0),
            px: (3024, 1964),
        };
        assert_eq!(stream_dims(&d, 1.0), (1512, 982));
        assert_eq!(stream_dims(&d, 0.5), (756, 490));
        let big = Display { bounds: (0.0, 0.0, 3840.0, 2160.0), px: (3840, 2160), ..d };
        let (w, h) = stream_dims(&big, 1.0);
        assert!(w * h <= 2560 * 1600 && w % 2 == 0 && h % 2 == 0, "{w}x{h}");
    }
}
