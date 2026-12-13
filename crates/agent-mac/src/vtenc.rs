//! (media) VideoToolbox 하드웨어 H.264 인코더.
//!
//! - 실시간·저지연: `EnableLowLatencyRateControl`(되면) + RealTime + 프레임 재정렬 없음(B 프레임 없음),
//!   Constrained Baseline(안 되면 Baseline) 프로파일. 키프레임은 요청할 때만 (ForceKeyFrame).
//! - 비트레이트·fps 는 세션을 다시 만들지 않고 바꾼다 (AverageBitRate·DataRateLimits·ExpectedFrameRate) → IDR 없음.
//! - 입력: SCK 가 준 NV12 CVPixelBuffer 를 그대로 넣는다 (복사 없음, [`VtEncoder::encode_pixel_buffer`]).
//!   공통 트레이트([`VideoEncoder`])의 메모리 그림(I420/NV12)은 세션 풀 버퍼에 복사해서 넣는다.
//! - 출력: AVCC(길이 접두) → Annex-B, 키프레임 앞에 SPS/PPS 를 붙인다.
//! - 인코딩은 비동기 콜백이지만, 넣은 프레임의 출력을 잠깐(최대 200ms) 기다려 동기처럼 쓴다.

use std::collections::VecDeque;
use std::ffi::{c_int, c_void};
use std::ptr::{null, null_mut, NonNull};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use objc2_core_foundation::{CFArray, CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_media::{
    kCMSampleAttachmentKey_NotSync, kCMTimeInvalid, kCMVideoCodecType_H264, CMSampleBuffer, CMTime,
    CMVideoFormatDescriptionGetH264ParameterSetAtIndex,
};
use objc2_core_video::{
    kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferPixelFormatTypeKey, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, CVPixelBuffer,
    CVPixelBufferCreate, CVPixelBufferGetBaseAddressOfPlane,
    CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferPool, CVPixelBufferUnlockBaseAddress,
};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString};
use objc2_video_toolbox::{
    kVTCompressionPropertyKey_AllowFrameReordering, kVTCompressionPropertyKey_AverageBitRate, kVTCompressionPropertyKey_DataRateLimits,
    kVTCompressionPropertyKey_EncoderID, kVTCompressionPropertyKey_ExpectedFrameRate, kVTCompressionPropertyKey_MaxKeyFrameInterval,
    kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration, kVTCompressionPropertyKey_ProfileLevel, kVTCompressionPropertyKey_RealTime,
    kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder, kVTEncodeFrameOptionKey_ForceKeyFrame,
    kVTProfileLevel_H264_Baseline_AutoLevel, kVTProfileLevel_H264_ConstrainedBaseline_AutoLevel,
    kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder, kVTVideoEncoderSpecification_EnableLowLatencyRateControl,
    VTCompressionSession, VTEncodeInfoFlags, VTSessionCopyProperty, VTSessionSetProperty,
};
use taildesk_media::{EncodedFrame, EncoderSettings, MediaError, Picture, VideoEncoder};

/// 넣은 프레임의 출력을 기다리는 최대 시간 (넘으면 다음 호출 때 같이 나온다)
const WAIT_OUTPUT: Duration = Duration::from_millis(200);

#[derive(Default)]
struct Out {
    frames: VecDeque<EncodedFrame>,
    /// 콜백이 불린 횟수 (출력·버림·오류 모두)
    done: u64,
    errors: u64,
    last_error: i32,
}

struct Ctx {
    out: Mutex<Out>,
    cv: Condvar,
    width: u32,
    height: u32,
}

/// 메모리 그림 → 풀 버퍼 복사용
struct PoolBuf(CFRetained<CVPixelBufferPool>);

pub struct VtEncoder {
    session: CFRetained<VTCompressionSession>,
    ctx: Arc<Ctx>,
    w: usize,
    h: usize,
    settings: EncoderSettings,
    force_kf: bool,
    submitted: u64,
    hardware: bool,
    low_latency: bool,
    encoder_id: String,
    pool: Option<PoolBuf>,
    scratch: Vec<u8>,
    clock: Instant,
    last_pts: i64,
}

// VTCompressionSession 은 한 스레드(캡처 스레드)에서만 쓴다. 콜백은 Ctx(Mutex) 만 만진다.
unsafe impl Send for VtEncoder {}

fn cf<T: AsRef<CFType>>(v: &T) -> &CFType {
    v.as_ref()
}

fn num_i32(v: i32) -> CFRetained<CFNumber> {
    CFNumber::new_i32(v)
}

impl VtEncoder {
    /// 세션 만들기. 저지연 모드가 안 되면 일반 하드웨어 모드로 한 번 더.
    pub fn new(width: usize, height: usize, s: EncoderSettings) -> Result<Self, MediaError> {
        if width < 16 || height < 16 || width % 2 != 0 || height % 2 != 0 {
            return Err(MediaError::Hardware(format!("크기 {width}x{height} 은(는) 안 됨")));
        }
        match Self::create(width, height, s, true) {
            Ok(e) => Ok(e),
            Err(e1) => {
                tracing::debug!("VideoToolbox 저지연 모드 실패({e1}) → 일반 모드");
                Self::create(width, height, s, false)
            }
        }
    }

    fn create(width: usize, height: usize, s: EncoderSettings, low_latency: bool) -> Result<Self, MediaError> {
        let ctx = Arc::new(Ctx { out: Mutex::new(Out::default()), cv: Condvar::new(), width: width as u32, height: height as u32 });
        let t = CFBoolean::new(true);
        let spec = if low_latency {
            unsafe {
                CFDictionary::<CFString, CFType>::from_slices(
                    &[kVTVideoEncoderSpecification_EnableLowLatencyRateControl, kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder],
                    &[cf(t), cf(t)],
                )
            }
        } else {
            unsafe { CFDictionary::<CFString, CFType>::from_slices(&[kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder], &[cf(t)]) }
        };
        let fmt = num_i32(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange as i32);
        let src = unsafe { CFDictionary::<CFString, CFType>::from_slices(&[kCVPixelBufferPixelFormatTypeKey], &[cf(&*fmt)]) };
        let mut raw: *mut VTCompressionSession = null_mut();
        let st = unsafe {
            VTCompressionSession::create(
                None,
                width as i32,
                height as i32,
                kCMVideoCodecType_H264,
                Some(spec.as_opaque()),
                Some(src.as_opaque()),
                None,
                Some(on_output),
                Arc::as_ptr(&ctx) as *mut c_void,
                NonNull::from(&mut raw),
            )
        };
        let Some(ptr) = NonNull::new(raw).filter(|_| st == 0) else {
            return Err(MediaError::Hardware(format!("VTCompressionSessionCreate 실패 ({st})")));
        };
        // Create 규칙 → 우리가 소유
        let session = unsafe { CFRetained::from_raw(ptr) };
        let mut e = Self {
            session,
            ctx,
            w: width,
            h: height,
            settings: s,
            force_kf: true,
            submitted: 0,
            hardware: false,
            low_latency,
            encoder_id: String::new(),
            pool: None,
            scratch: Vec::new(),
            clock: Instant::now(),
            last_pts: -1,
        };
        unsafe {
            if !e.set(kVTCompressionPropertyKey_RealTime, cf(t)) {
                tracing::debug!("VideoToolbox: RealTime 설정 실패");
            }
            if !e.set(kVTCompressionPropertyKey_AllowFrameReordering, cf(CFBoolean::new(false))) {
                return Err(MediaError::Hardware("프레임 재정렬(B 프레임)을 끌 수 없음".into()));
            }
            if !e.set(kVTCompressionPropertyKey_ProfileLevel, cf(kVTProfileLevel_H264_ConstrainedBaseline_AutoLevel))
                && !e.set(kVTCompressionPropertyKey_ProfileLevel, cf(kVTProfileLevel_H264_Baseline_AutoLevel))
            {
                return Err(MediaError::Hardware("Baseline 프로파일을 쓸 수 없음".into()));
            }
            // 키프레임은 요청할 때만 (openh264 설정과 같게: 주기 IDR 없음 ≈ 1시간)
            let fps = s.fps.clamp(1, 120) as i32;
            e.set(kVTCompressionPropertyKey_MaxKeyFrameInterval, cf(&*num_i32(fps * 3600)));
            e.set(kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration, cf(&*CFNumber::new_f64(3600.0)));
            e.apply_rate(s);
            let _ = e.session.prepare_to_encode_frames();
            // 저지연 인코더(…h264.rtvc)는 이 속성을 알려 주지 않지만 하드웨어(AVE) 전용이다
            e.hardware = e.copy_bool(kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder).unwrap_or(low_latency);
            e.encoder_id = e.copy_string(kVTCompressionPropertyKey_EncoderID).unwrap_or_default();
        }
        if !e.hardware {
            // 소프트웨어 VT 는 openh264 보다 나을 게 없다 → 폴백하게 실패 처리
            return Err(MediaError::Hardware(format!("하드웨어 인코더가 아님 ({})", e.encoder_id)));
        }
        tracing::debug!("VideoToolbox 세션 {width}x{height} (저지연 {low_latency}, {})", e.encoder_id);
        Ok(e)
    }

    unsafe fn set(&self, key: &CFString, v: &CFType) -> bool {
        VTSessionSetProperty(cf(&*self.session), key, Some(v)) == 0
    }

    unsafe fn copy_prop(&self, key: &CFString) -> Option<CFRetained<CFType>> {
        let mut v: *const CFType = null();
        let st = VTSessionCopyProperty(cf(&*self.session), key, None, (&mut v as *mut *const CFType).cast());
        if st != 0 {
            return None;
        }
        NonNull::new(v as *mut CFType).map(|p| CFRetained::from_raw(p))
    }

    unsafe fn copy_bool(&self, key: &CFString) -> Option<bool> {
        let v = self.copy_prop(key)?;
        v.downcast_ref::<CFBoolean>().map(|b| b.value())
    }

    unsafe fn copy_string(&self, key: &CFString) -> Option<String> {
        let v = self.copy_prop(key)?;
        v.downcast_ref::<CFString>().map(|s| s.to_string())
    }

    /// 비트레이트·fps (세션 재생성 없음)
    fn apply_rate(&mut self, s: EncoderSettings) -> bool {
        let bps = s.bitrate.max(50_000);
        let fps = s.fps.clamp(1, 120);
        unsafe {
            let mut ok = self.set(kVTCompressionPropertyKey_AverageBitRate, cf(&*num_i32(bps as i32)));
            // 1초에 평균의 1.5배까지 (순간 폭주 제한, 지연 방지)
            let bytes = CFNumber::new_f64(bps as f64 / 8.0 * 1.5);
            let secs = CFNumber::new_f64(1.0);
            let lim = CFArray::<CFNumber>::from_retained_objects(&[bytes, secs]);
            if !self.set(kVTCompressionPropertyKey_DataRateLimits, cf(&*lim)) {
                tracing::debug!("VideoToolbox: DataRateLimits 설정 실패");
            }
            ok &= self.set(kVTCompressionPropertyKey_ExpectedFrameRate, cf(&*num_i32(fps as i32)));
            if !ok {
                tracing::debug!("VideoToolbox: 비트레이트/fps 설정 일부 실패 ({bps} bps, {fps} fps)");
            }
            ok
        }
    }

    pub fn dims(&self) -> (usize, usize) {
        (self.w, self.h)
    }

    /// SCK 가 준 픽셀 버퍼를 그대로 인코딩 (크기가 세션과 같아야 함)
    pub fn encode_pixel_buffer(&mut self, pb: &CVPixelBuffer, ts_us: u64) -> Result<Vec<EncodedFrame>, MediaError> {
        let pts = (ts_us as i64).max(self.last_pts + 1);
        self.last_pts = pts;
        let errors_before = self.ctx.out.lock().unwrap().errors;
        let props = self.force_kf.then(|| unsafe {
            CFDictionary::<CFString, CFType>::from_slices(&[kVTEncodeFrameOptionKey_ForceKeyFrame], &[cf(CFBoolean::new(true))])
        });
        let mut flags = VTEncodeInfoFlags(0);
        let st = unsafe {
            self.session.encode_frame(
                pb,
                CMTime::new(pts, 1_000_000),
                kCMTimeInvalid,
                props.as_deref().map(|d| d.as_opaque()),
                null_mut(),
                &mut flags,
            )
        };
        if st != 0 {
            return Err(MediaError::Hardware(format!("VTCompressionSessionEncodeFrame 실패 ({st})")));
        }
        self.submitted += 1;
        let deadline = Instant::now() + WAIT_OUTPUT;
        let mut o = self.ctx.out.lock().unwrap();
        while o.done < self.submitted {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            o = self.ctx.cv.wait_timeout(o, left).unwrap().0;
        }
        if o.errors > errors_before {
            let code = o.last_error;
            o.frames.clear();
            return Err(MediaError::Hardware(format!("VideoToolbox 인코딩 오류 ({code})")));
        }
        let frames: Vec<EncodedFrame> = o.frames.drain(..).collect();
        if frames.iter().any(|f| f.keyframe) {
            self.force_kf = false;
        }
        Ok(frames)
    }

    /// 메모리 그림 → 세션 풀 버퍼(NV12)에 복사해서 인코딩
    fn encode_picture(&mut self, pic: &Picture<'_>) -> Result<Vec<EncodedFrame>, MediaError> {
        let (w, h) = pic.dims();
        if (w, h) != (self.w, self.h) {
            return Err(MediaError::Hardware(format!("크기가 다름: 세션 {}x{}, 그림 {w}x{h}", self.w, self.h)));
        }
        if self.pool.is_none() {
            let p = unsafe { self.session.pixel_buffer_pool() }.ok_or_else(|| MediaError::Hardware("픽셀 버퍼 풀 없음".into()))?;
            self.pool = Some(PoolBuf(p));
        }
        let pool = &self.pool.as_ref().unwrap().0;
        let mut raw: *mut CVPixelBuffer = null_mut();
        let st = unsafe { CVPixelBufferPool::create_pixel_buffer(None, pool, NonNull::from(&mut raw)) };
        let Some(ptr) = NonNull::new(raw).filter(|_| st == 0) else {
            return Err(MediaError::Hardware(format!("풀 버퍼 만들기 실패 ({st})")));
        };
        let pb: CFRetained<CVPixelBuffer> = unsafe { CFRetained::from_raw(ptr) };
        // I420 이면 NV12 로 먼저
        let (y, ys, uv, uvs) = match *pic {
            Picture::Nv12 { y, y_stride, uv, uv_stride, .. } => (y, y_stride, uv, uv_stride),
            Picture::I420 { data, width, height } => {
                taildesk_media::convert::i420_to_nv12(data, width, height, &mut self.scratch)?;
                let (y, uv) = self.scratch.split_at(width * height);
                (y, width, uv, width)
            }
        };
        unsafe {
            if CVPixelBufferLockBaseAddress(&pb, CVPixelBufferLockFlags(0)) != 0 {
                return Err(MediaError::Hardware("풀 버퍼 잠금 실패".into()));
            }
            for (plane, src, sstride, rows) in [(0usize, y, ys, h), (1, uv, uvs, h / 2)] {
                let dst = CVPixelBufferGetBaseAddressOfPlane(&pb, plane) as *mut u8;
                let dstride = CVPixelBufferGetBytesPerRowOfPlane(&pb, plane);
                if dst.is_null() {
                    continue;
                }
                for r in 0..rows {
                    let s = &src[r * sstride..r * sstride + w];
                    std::ptr::copy_nonoverlapping(s.as_ptr(), dst.add(r * dstride), w);
                }
            }
            CVPixelBufferUnlockBaseAddress(&pb, CVPixelBufferLockFlags(0));
        }
        let ts = self.clock.elapsed().as_micros() as u64;
        self.encode_pixel_buffer(&pb, ts)
    }
}

impl Drop for VtEncoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.session.complete_frames(kCMTimeInvalid);
            self.session.invalidate();
        }
    }
}

impl VideoEncoder for VtEncoder {
    fn name(&self) -> String {
        if self.low_latency {
            "VideoToolbox H.264 (저지연)".into()
        } else {
            "VideoToolbox H.264".into()
        }
    }
    fn hardware(&self) -> bool {
        self.hardware
    }
    fn settings(&self) -> EncoderSettings {
        self.settings
    }
    fn set_rate(&mut self, s: EncoderSettings) {
        if s != self.settings {
            self.settings = s;
            self.apply_rate(s);
        }
    }
    fn request_keyframe(&mut self) {
        self.force_kf = true;
    }
    fn encode(&mut self, pic: &Picture<'_>) -> Result<Vec<EncodedFrame>, MediaError> {
        self.encode_picture(pic)
    }
}

/// 출력 콜백 (VideoToolbox 내부 스레드)
unsafe extern "C-unwind" fn on_output(refcon: *mut c_void, _frame: *mut c_void, status: i32, _flags: VTEncodeInfoFlags, sb: *mut CMSampleBuffer) {
    let ctx = &*(refcon as *const Ctx);
    let r = if status != 0 {
        Err(status)
    } else if sb.is_null() {
        Ok(None) // 버린 프레임
    } else {
        Ok(to_annexb(&*sb))
    };
    let mut o = ctx.out.lock().unwrap_or_else(|e| e.into_inner());
    o.done += 1;
    match r {
        Ok(Some((data, keyframe))) => o.frames.push_back(EncodedFrame { data, keyframe, width: ctx.width, height: ctx.height }),
        Ok(None) => {}
        Err(code) => {
            o.errors += 1;
            o.last_error = code;
        }
    }
    ctx.cv.notify_all();
}

/// 키프레임인가 (NotSync 첨부가 없으면 키프레임)
unsafe fn is_sync(sb: &CMSampleBuffer) -> bool {
    let Some(arr) = sb.sample_attachments_array(false) else { return true };
    let arr: &NSArray<NSDictionary<NSString, objc2::runtime::AnyObject>> =
        &*(CFRetained::as_ptr(&arr).as_ptr() as *const NSArray<NSDictionary<NSString, objc2::runtime::AnyObject>>);
    let Some(d) = arr.firstObject() else { return true };
    let key: &NSString = &*(kCMSampleAttachmentKey_NotSync as *const CFString as *const NSString);
    match d.objectForKey(key) {
        Some(v) => !v.downcast_ref::<NSNumber>().is_some_and(|n| n.boolValue()),
        None => true,
    }
}

/// AVCC 샘플 → Annex-B (키프레임이면 SPS/PPS 를 앞에)
unsafe fn to_annexb(sb: &CMSampleBuffer) -> Option<(Vec<u8>, bool)> {
    let key = is_sync(sb);
    let bb = sb.data_buffer()?;
    let len = bb.data_length();
    if len == 0 {
        return None;
    }
    let mut avcc = vec![0u8; len];
    if bb.copy_data_bytes(0, len, NonNull::new(avcc.as_mut_ptr().cast())?) != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(len + 128);
    let mut hl: c_int = 4;
    if let Some(fd) = sb.format_description() {
        let mut count = 0usize;
        if CMVideoFormatDescriptionGetH264ParameterSetAtIndex(&fd, 0, null_mut(), null_mut(), &mut count, &mut hl) == 0 && key {
            for i in 0..count {
                let (mut p, mut n) = (null::<u8>(), 0usize);
                if CMVideoFormatDescriptionGetH264ParameterSetAtIndex(&fd, i, &mut p, &mut n, null_mut(), null_mut()) == 0 && !p.is_null() {
                    out.extend_from_slice(&[0, 0, 0, 1]);
                    out.extend_from_slice(std::slice::from_raw_parts(p, n));
                }
            }
        }
    }
    let hl = if (1..=4).contains(&hl) { hl as usize } else { 4 };
    let mut i = 0;
    while i + hl <= len {
        let n = avcc[i..i + hl].iter().fold(0usize, |a, &b| (a << 8) | b as usize);
        i += hl;
        if n == 0 || i + n > len {
            break;
        }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(&avcc[i..i + n]);
        i += n;
    }
    Some((out, key))
}

/// IOSurface 기반 NV12(420v) 픽셀 버퍼를 만들어 채운다 (SCK 가 주는 것과 같은 종류 — 시험·벤치용)
pub fn nv12_pixel_buffer(w: usize, h: usize, y: &[u8], uv: &[u8]) -> Option<CFRetained<CVPixelBuffer>> {
    let fmt = num_i32(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange as i32);
    let io = CFDictionary::<CFString, CFType>::from_slices(&[], &[]);
    let attrs = unsafe {
        CFDictionary::<CFString, CFType>::from_slices(&[kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferIOSurfacePropertiesKey], &[cf(&*fmt), cf(&*io)])
    };
    let mut raw: *mut CVPixelBuffer = null_mut();
    let st = unsafe { CVPixelBufferCreate(None, w, h, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, Some(attrs.as_opaque()), NonNull::from(&mut raw)) };
    let pb: CFRetained<CVPixelBuffer> = unsafe { CFRetained::from_raw(NonNull::new(raw).filter(|_| st == 0)?) };
    unsafe {
        if CVPixelBufferLockBaseAddress(&pb, CVPixelBufferLockFlags(0)) != 0 {
            return None;
        }
        for (plane, src, rows) in [(0usize, y, h), (1, uv, h / 2)] {
            let dst = CVPixelBufferGetBaseAddressOfPlane(&pb, plane) as *mut u8;
            let dstride = CVPixelBufferGetBytesPerRowOfPlane(&pb, plane);
            for r in 0..rows.min(src.len() / w) {
                std::ptr::copy_nonoverlapping(src[r * w..].as_ptr(), dst.add(r * dstride), w);
            }
        }
        CVPixelBufferUnlockBaseAddress(&pb, CVPixelBufferLockFlags(0));
    }
    Some(pb)
}

/// 이 맥에서 하드웨어 H.264 를 쓸 수 있나 (작은 세션을 만들어 봄)
pub fn probe() -> Result<String, String> {
    VtEncoder::new(640, 360, EncoderSettings { bitrate: 1_000_000, fps: 30 }).map(|e| e.name()).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Annex-B 에 SPS(NAL 7)가 있나
    fn has_sps(d: &[u8]) -> bool {
        d.windows(5).any(|w| w[..4] == [0, 0, 0, 1] && w[4] & 0x1f == 7)
    }

    fn pattern(w: usize, h: usize, t: usize) -> Vec<u8> {
        let mut v = vec![0u8; w * h * 3 / 2];
        for r in 0..h {
            for c in 0..w {
                v[r * w + c] = (((r + t * 3) ^ (c + t)) & 0xff) as u8;
            }
        }
        for (i, b) in v[w * h..].iter_mut().enumerate() {
            *b = 128u8.wrapping_add((i % 13) as u8);
        }
        v
    }

    #[test]
    fn vt_encode_decode() {
        let (w, h) = (640, 360);
        let mut e = match VtEncoder::new(w, h, EncoderSettings { bitrate: 2_000_000, fps: 30 }) {
            Ok(e) => e,
            Err(err) => {
                println!("VideoToolbox 하드웨어 없음 → 건너뜀: {err}");
                return;
            }
        };
        println!("{} [{}]", e.name(), e.encoder_id);
        let mut dec = openh264::decoder::Decoder::new().unwrap();
        let mut keys = Vec::new();
        let mut decoded = 0;
        let mut bytes = [0usize; 40];
        for t in 0..40 {
            if t == 20 {
                e.set_rate(EncoderSettings { bitrate: 800_000, fps: 15 });
            }
            if t == 30 {
                e.request_keyframe();
            }
            let data = pattern(w, h, t);
            let out = e.encode(&Picture::I420 { data: &data, width: w, height: h }).unwrap();
            for f in out {
                bytes[t] += f.data.len();
                assert!(f.data.starts_with(&[0, 0, 0, 1]), "Annex-B");
                assert!(!f.data.is_empty());
                if f.keyframe {
                    keys.push(t);
                    assert!(has_sps(&f.data), "키프레임에 SPS");
                }
                if let Ok(Some(_)) = dec.decode(&f.data) {
                    decoded += 1;
                }
            }
        }
        // 2 Mbps·30fps ≈ 8.3KB/프레임 → 0.8 Mbps·15fps ≈ 6.7KB/프레임
        let before: usize = bytes[10..20].iter().sum::<usize>() / 10;
        let after: usize = bytes[24..30].iter().sum::<usize>() / 6;
        println!("키프레임 {keys:?}, 디코드 {decoded}, 프레임당 바이트 {before} → {after}");
        assert!(after < before, "비트레이트를 낮추면 프레임이 작아져야 함: {before} → {after}");
        assert_eq!(keys.first(), Some(&0), "첫 프레임은 키프레임");
        assert!(!keys.contains(&20), "비트레이트·fps 변경으로 IDR 이 나오면 안 됨: {keys:?}");
        assert!(keys.contains(&30), "요청한 키프레임: {keys:?}");
        assert!(keys.len() <= 3, "주기 IDR 없음: {keys:?}");
        assert!(decoded >= 35, "디코드 {decoded}");
    }
}

