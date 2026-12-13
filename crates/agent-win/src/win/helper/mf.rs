//! (media) Media Foundation 하드웨어 H.264 인코더 — GPU 의 인코더 MFT (NVIDIA NVENC, Intel Quick Sync, AMD AMF).
//!
//! - `MFTEnumEx(VIDEO_ENCODER, HARDWARE | SORTANDFILTER, NV12 → H264)` 로 찾은 순서대로 써 본다.
//! - 하드웨어 MFT 는 비동기: `MF_TRANSFORM_ASYNC_UNLOCK` 후 이벤트(`METransformNeedInput`/`HaveOutput`)를 따로 스레드에서
//!   받아 채널로 넘기고, 인코더 스레드가 NeedInput 만큼만 `ProcessInput`, HaveOutput 마다 `ProcessOutput` 한다.
//! - 입력은 시스템 메모리 NV12 (GPU 색변환 결과를 그대로). FFmpeg `mfenc.c` 와 같은 방식.
//! - ICodecAPI: 저지연(AVLowLatencyMode), CBR, B프레임 0, 평균 비트레이트(실행 중 변경), 강제 키프레임.
//!   Baseline 프로파일, 긴 GOP (키프레임은 요청할 때만).
//! - 출력은 Annex-B. IDR 앞에 SPS/PPS 가 없으면 저장해 둔 것을 붙이고, AUD·filler NAL 은 뺀다.
//! - fps 변경: 미디어 형식(프레임 레이트)을 바꾸려면 다시 만들어야 해서(→ IDR) 대신 평균 비트레이트를
//!   `목표 × 형식 fps / 새 fps` 로 보정한다 (하드웨어 레이트 제어는 형식의 fps 로 프레임당 예산을 잡음).
//! 어떤 단계든 실패하면 `Err` → 호출자(인코더 스레드)가 openh264 로 바꾼다.

use std::mem::ManuallyDrop;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use taildesk_media::{EncodedFrame, EncoderSettings, MediaError, Picture, VideoEncoder};
use windows::core::{Interface, GUID, HRESULT, PWSTR};
use windows::Win32::Media::MediaFoundation::{
    eAVEncCommonRateControlMode_CBR, eAVEncH264VProfile_Base, ICodecAPI, IMFActivate, IMFAttributes, IMFMediaEventGenerator, IMFMediaType,
    IMFSample, IMFShutdown, IMFTransform, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video, MFStartup,
    MFTEnumEx, MFVideoFormat_H264, MFVideoFormat_NV12, MFVideoInterlace_Progressive, CODECAPI_AVEncCommonMeanBitRate,
    CODECAPI_AVEncCommonRateControlMode, CODECAPI_AVEncMPVDefaultBPictureCount, CODECAPI_AVEncMPVGOPSize, CODECAPI_AVEncVideoForceKeyFrame,
    CODECAPI_AVLowLatencyMode, MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS, MEError, METransformHaveOutput, METransformNeedInput,
    MFSTARTUP_LITE, MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG, MFT_ENUM_FLAG_HARDWARE,
    MFT_ENUM_FLAG_SORTANDFILTER, MFT_FRIENDLY_NAME_Attribute, MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_END_OF_STREAM, MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MF_EVENT_TYPE, MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_E_TRANSFORM_STREAM_CHANGE, MF_LOW_LATENCY, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE,
    MF_MT_MAJOR_TYPE, MF_MT_MPEG2_PROFILE, MF_MT_MPEG_SEQUENCE_HEADER, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_TRANSFORM_ASYNC,
    MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};
use windows::Win32::System::Variant::VARIANT;

/// 강제로 소프트웨어(openh264) 인코더: `TAILDESK_ENCODER=software`
pub fn forced_software() -> bool {
    std::env::var("TAILDESK_ENCODER").map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "software" | "sw" | "openh264")).unwrap_or(false)
}

/// 이 스레드를 COM MTA 로 (여러 번 불러도 됨)
pub fn com_init() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

fn mf_startup() -> Result<(), MediaError> {
    static OK: OnceLock<bool> = OnceLock::new();
    if *OK.get_or_init(|| unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE).is_ok() }) {
        Ok(())
    } else {
        Err(MediaError::Hardware("MFStartup 실패".into()))
    }
}

fn hw(e: impl std::fmt::Display) -> MediaError {
    MediaError::Hardware(e.to_string())
}

/// 하드웨어 H.264 인코더 MFT 들 (좋은 순서)
fn enum_hw() -> Result<Vec<IMFActivate>, MediaError> {
    mf_startup()?;
    let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
    let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_H264 };
    let mut pp: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut n = 0u32;
    unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG(MFT_ENUM_FLAG_HARDWARE.0 | MFT_ENUM_FLAG_SORTANDFILTER.0),
            Some(&input),
            Some(&output),
            &mut pp,
            &mut n,
        )
        .map_err(|e| hw(format!("MFTEnumEx: {e}")))?;
        let mut v = Vec::new();
        if !pp.is_null() {
            for i in 0..n as usize {
                if let Some(a) = (*pp.add(i)).take() {
                    v.push(a);
                }
            }
            CoTaskMemFree(Some(pp as *const _));
        }
        Ok(v)
    }
}

fn friendly_name(a: &IMFAttributes) -> String {
    unsafe {
        let mut p = PWSTR::null();
        let mut len = 0u32;
        if a.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut p, &mut len).is_err() || p.is_null() {
            return "하드웨어 H.264 MFT".into();
        }
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

/// 첫 번째 하드웨어 인코더 이름 (없으면 None) — 시작할 때 MediaInfo 용
pub fn probe() -> Option<String> {
    let list = enum_hw().ok()?;
    list.first().map(|a| friendly_name(a))
}

enum EvMsg {
    NeedInput,
    HaveOutput,
    Error(HRESULT),
    Ended(HRESULT),
}

struct SendGen(IMFMediaEventGenerator);
// 이벤트 생성기는 MTA 객체 (스레드 무관)
unsafe impl Send for SendGen {}

fn pack(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | lo as u64
}

/// 설정된 MFT 하나 (크기 고정)
struct Session {
    mft: IMFTransform,
    activate: IMFActivate,
    codec: Option<ICodecAPI>,
    events: Option<Receiver<EvMsg>>,
    in_id: u32,
    out_id: u32,
    provides_samples: bool,
    out_size: u32,
    need_input: u32,
    dims: (usize, usize),
    /// 미디어 형식에 넣은 fps (레이트 제어 기준)
    mt_fps: u32,
    t0: Instant,
    last_ts: i64,
}

impl Session {
    fn new(activate: IMFActivate, w: usize, h: usize, s: EncoderSettings) -> Result<Session, MediaError> {
        unsafe {
            let mft: IMFTransform = activate.ActivateObject().map_err(|e| hw(format!("ActivateObject: {e}")))?;
            let attrs = mft.GetAttributes().ok();
            let is_async = attrs.as_ref().is_some_and(|a| a.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0);
            if let Some(a) = &attrs {
                if is_async {
                    a.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1).map_err(|e| hw(format!("ASYNC_UNLOCK: {e}")))?;
                }
                let _ = a.SetUINT32(&MF_LOW_LATENCY, 1);
            }
            let (mut ins, mut outs) = ([0u32], [0u32]);
            let (in_id, out_id) = match mft.GetStreamIDs(&mut ins, &mut outs) {
                Ok(()) => (ins[0], outs[0]),
                Err(_) => (0, 0),
            };
            let codec: Option<ICodecAPI> = mft.cast().ok();
            let fps = s.fps.clamp(1, 120);
            let (wu, hu) = (w as u32, h as u32);
            if let Some(c) = &codec {
                configure_codec(c, s.bitrate, fps);
            }
            // 출력 형식 먼저 (인코더 규칙)
            let ot: IMFMediaType = MFCreateMediaType().map_err(hw)?;
            ot.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(hw)?;
            ot.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264).map_err(hw)?;
            ot.SetUINT32(&MF_MT_AVG_BITRATE, s.bitrate.max(100_000)).map_err(hw)?;
            ot.SetUINT64(&MF_MT_FRAME_SIZE, pack(wu, hu)).map_err(hw)?;
            ot.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1)).map_err(hw)?;
            ot.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1)).map_err(hw)?;
            ot.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).map_err(hw)?;
            ot.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Base.0 as u32).map_err(hw)?;
            mft.SetOutputType(out_id, &ot, 0).map_err(|e| hw(format!("SetOutputType: {e}")))?;
            // 입력 형식 NV12
            let it: IMFMediaType = MFCreateMediaType().map_err(hw)?;
            it.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(hw)?;
            it.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).map_err(hw)?;
            it.SetUINT64(&MF_MT_FRAME_SIZE, pack(wu, hu)).map_err(hw)?;
            it.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1)).map_err(hw)?;
            it.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1)).map_err(hw)?;
            it.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).map_err(hw)?;
            if let Err(e) = mft.SetInputType(in_id, &it, 0) {
                // 인코더가 내놓는 입력 형식 중 NV12 를 골라 크기만 맞춘다
                let mut done = false;
                for i in 0..64 {
                    let Ok(t) = mft.GetInputAvailableType(in_id, i) else { break };
                    if t.GetGUID(&MF_MT_SUBTYPE).ok() != Some(MFVideoFormat_NV12) {
                        continue;
                    }
                    let _ = t.SetUINT64(&MF_MT_FRAME_SIZE, pack(wu, hu));
                    let _ = t.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1));
                    if mft.SetInputType(in_id, &t, 0).is_ok() {
                        done = true;
                        break;
                    }
                }
                if !done {
                    return Err(hw(format!("SetInputType(NV12 {w}x{h}): {e}")));
                }
            }
            // 형식을 정한 뒤 한 번 더 (일부 인코더는 형식 설정 때 값을 초기화)
            if let Some(c) = &codec {
                configure_codec(c, s.bitrate, fps);
            }
            let info = mft.GetOutputStreamInfo(out_id).map_err(hw)?;
            let provides_samples = info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32 != 0;
            let events = if is_async {
                let generator: IMFMediaEventGenerator = mft.cast().map_err(|e| hw(format!("이벤트 생성기: {e}")))?;
                let g = SendGen(generator);
                let (tx, rx) = channel();
                std::thread::Builder::new()
                    .name("mf-events".into())
                    .spawn(move || {
                        let g = g;
                        com_init();
                        loop {
                            match g.0.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0)) {
                                Ok(ev) => {
                                    let t = MF_EVENT_TYPE(ev.GetType().unwrap_or(0) as i32);
                                    let status = ev.GetStatus().unwrap_or(HRESULT(0));
                                    let m = if t == METransformNeedInput {
                                        EvMsg::NeedInput
                                    } else if t == METransformHaveOutput {
                                        EvMsg::HaveOutput
                                    } else if t == MEError || status.is_err() {
                                        EvMsg::Error(status)
                                    } else {
                                        continue;
                                    };
                                    if tx.send(m).is_err() {
                                        break;
                                    }
                                }
                                Err(e) => {
                                    // MFT 를 내리면 MF_E_SHUTDOWN 으로 끝남
                                    let _ = tx.send(EvMsg::Ended(e.code()));
                                    break;
                                }
                            }
                        }
                    })
                    .map_err(hw)?;
                Some(rx)
            } else {
                None
            };
            mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0).map_err(hw)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0).map_err(hw)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0).map_err(hw)?;
            Ok(Session {
                mft,
                activate,
                codec,
                events,
                in_id,
                out_id,
                provides_samples,
                out_size: info.cbSize,
                need_input: 0,
                dims: (w, h),
                mt_fps: fps,
                t0: Instant::now(),
                last_ts: -1,
            })
        }
    }

    fn set_value(&self, key: &GUID, v: VARIANT) -> bool {
        self.codec.as_ref().is_some_and(|c| unsafe { c.SetValue(key, &v).is_ok() })
    }

    /// 비동기 이벤트 처리: `until` 이 참이 되거나 시간이 다 될 때까지
    fn pump(&mut self, timeout: Duration, outs: &mut Vec<Vec<u8>>, until: impl Fn(&Session, usize) -> bool) -> Result<(), MediaError> {
        let start_outs = outs.len();
        let deadline = Instant::now() + timeout;
        loop {
            if until(self, outs.len() - start_outs) {
                return Ok(());
            }
            let Some(rx) = self.events.as_ref() else { return Ok(()) };
            let left = deadline.saturating_duration_since(Instant::now());
            let m = if left.is_zero() {
                match rx.try_recv() {
                    Ok(m) => m,
                    Err(_) => return Ok(()),
                }
            } else {
                match rx.recv_timeout(left) {
                    Ok(m) => m,
                    Err(RecvTimeoutError::Timeout) => return Ok(()),
                    Err(RecvTimeoutError::Disconnected) => return Err(hw("이벤트 스레드 끝남")),
                }
            };
            match m {
                EvMsg::NeedInput => self.need_input += 1,
                EvMsg::HaveOutput => {
                    self.process_output(outs)?;
                }
                EvMsg::Error(hr) => return Err(hw(format!("MFT 오류 이벤트 {hr:?}"))),
                EvMsg::Ended(hr) => return Err(hw(format!("MFT 이벤트 끝남 {hr:?}"))),
            }
        }
    }

    /// 출력 하나 꺼내기. Ok(false) = 더 없음
    fn process_output(&mut self, outs: &mut Vec<Vec<u8>>) -> Result<bool, MediaError> {
        unsafe {
            let sample: Option<IMFSample> = if self.provides_samples {
                None
            } else {
                let s = MFCreateSample().map_err(hw)?;
                let size = self.out_size.max((self.dims.0 * self.dims.1 * 3 / 2) as u32);
                let b = MFCreateMemoryBuffer(size).map_err(hw)?;
                s.AddBuffer(&b).map_err(hw)?;
                Some(s)
            };
            let mut buf = [MFT_OUTPUT_DATA_BUFFER { dwStreamID: self.out_id, pSample: ManuallyDrop::new(sample), dwStatus: 0, pEvents: ManuallyDrop::new(None) }];
            let mut status = 0u32;
            let r = self.mft.ProcessOutput(0, &mut buf, &mut status);
            let [b0] = buf;
            let sample = ManuallyDrop::into_inner(b0.pSample);
            drop(ManuallyDrop::into_inner(b0.pEvents));
            if let Err(e) = r {
                if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT {
                    return Ok(false);
                }
                if e.code() == MF_E_TRANSFORM_STREAM_CHANGE {
                    // 출력 형식 다시 정하기
                    let t = self.mft.GetOutputAvailableType(self.out_id, 0).map_err(hw)?;
                    self.mft.SetOutputType(self.out_id, &t, 0).map_err(hw)?;
                    if let Ok(info) = self.mft.GetOutputStreamInfo(self.out_id) {
                        self.provides_samples =
                            info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32 != 0;
                        self.out_size = info.cbSize;
                    }
                    return Ok(true);
                }
                return Err(hw(format!("ProcessOutput: {e}")));
            }
            let Some(s) = sample else { return Ok(true) };
            let b = s.ConvertToContiguousBuffer().map_err(hw)?;
            let mut p: *mut u8 = std::ptr::null_mut();
            let mut len = 0u32;
            b.Lock(&mut p, None, Some(&mut len)).map_err(hw)?;
            let data = if p.is_null() { Vec::new() } else { std::slice::from_raw_parts(p, len as usize).to_vec() };
            let _ = b.Unlock();
            if !data.is_empty() {
                outs.push(data);
            }
            Ok(true)
        }
    }

    /// 출력 형식의 시퀀스 헤더(SPS/PPS, Annex-B)
    fn sequence_header(&self) -> Option<Vec<u8>> {
        unsafe {
            let t = self.mft.GetOutputCurrentType(self.out_id).ok()?;
            let n = t.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER).ok()?;
            let mut v = vec![0u8; n as usize];
            t.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut v, None).ok()?;
            Some(v)
        }
    }

    fn input_sample(&mut self, nv12: &[u8], fps: u32) -> Result<IMFSample, MediaError> {
        unsafe {
            let len = nv12.len() as u32;
            let b = MFCreateMemoryBuffer(len).map_err(hw)?;
            let mut p: *mut u8 = std::ptr::null_mut();
            b.Lock(&mut p, None, None).map_err(hw)?;
            std::ptr::copy_nonoverlapping(nv12.as_ptr(), p, nv12.len());
            b.Unlock().map_err(hw)?;
            b.SetCurrentLength(len).map_err(hw)?;
            let s = MFCreateSample().map_err(hw)?;
            s.AddBuffer(&b).map_err(hw)?;
            // 100ns 단위, 단조 증가
            let dur = 10_000_000i64 / fps.max(1) as i64;
            let ts = (self.t0.elapsed().as_nanos() / 100) as i64;
            let ts = ts.max(self.last_ts + 1);
            self.last_ts = ts;
            s.SetSampleTime(ts).map_err(hw)?;
            s.SetSampleDuration(dur).map_err(hw)?;
            Ok(s)
        }
    }

    /// NV12 한 장 넣고 나온 출력들. `kf` 면 이 프레임을 IDR 로.
    fn encode(&mut self, nv12: &[u8], fps: u32, kf: bool) -> Result<(Vec<Vec<u8>>, bool), MediaError> {
        let mut outs = Vec::new();
        if kf {
            self.set_value(&CODECAPI_AVEncVideoForceKeyFrame, VARIANT::from(1u32));
        }
        if self.events.is_some() {
            // 쌓인 이벤트 먼저
            self.pump(Duration::ZERO, &mut outs, |_, _| false)?;
            if self.need_input == 0 {
                self.pump(Duration::from_millis(100), &mut outs, |s, _| s.need_input > 0)?;
            }
            if self.need_input == 0 {
                // 인코더가 밀림 → 이 프레임은 건너뜀
                return Ok((outs, false));
            }
            let sample = self.input_sample(nv12, fps)?;
            unsafe { self.mft.ProcessInput(self.in_id, &sample, 0) }.map_err(|e| hw(format!("ProcessInput: {e}")))?;
            self.need_input -= 1;
            // 저지연 모드면 보통 수 ms 안에 나온다
            self.pump(Duration::from_millis(60), &mut outs, |_, n| n > 0)?;
        } else {
            let sample = self.input_sample(nv12, fps)?;
            let mut r = unsafe { self.mft.ProcessInput(self.in_id, &sample, 0) };
            if r.as_ref().is_err_and(|e| e.code() == MF_E_NOTACCEPTING) {
                while self.process_output(&mut outs)? {}
                r = unsafe { self.mft.ProcessInput(self.in_id, &sample, 0) };
            }
            r.map_err(|e| hw(format!("ProcessInput: {e}")))?;
            while self.process_output(&mut outs)? {}
        }
        Ok((outs, true))
    }
}

/// ICodecAPI 설정 (지원 안 하는 값은 조용히 넘어감)
fn configure_codec(c: &ICodecAPI, bitrate: u32, fps: u32) {
    unsafe {
        let set = |k: &GUID, v: VARIANT| c.SetValue(k, &v).is_ok();
        set(&CODECAPI_AVLowLatencyMode, VARIANT::from(true));
        set(&CODECAPI_AVEncCommonRateControlMode, VARIANT::from(eAVEncCommonRateControlMode_CBR.0 as u32));
        set(&CODECAPI_AVEncCommonMeanBitRate, VARIANT::from(bitrate.max(100_000)));
        set(&CODECAPI_AVEncMPVDefaultBPictureCount, VARIANT::from(0u32));
        // 키프레임은 요청할 때만: 긴 GOP (안 받아 주면 1분)
        if !set(&CODECAPI_AVEncMPVGOPSize, VARIANT::from(1_000_000u32)) {
            set(&CODECAPI_AVEncMPVGOPSize, VARIANT::from(fps * 60));
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            if let Ok(sd) = self.mft.cast::<IMFShutdown>() {
                let _ = sd.Shutdown();
            }
            let _ = self.activate.ShutdownObject();
        }
    }
}

// ---------------- Annex-B 정리 ----------------

/// (NAL 타입, 시작코드 포함 범위)
fn nal_units(d: &[u8]) -> Vec<(u8, std::ops::Range<usize>)> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= d.len() {
        if d[i] == 0 && d[i + 1] == 0 && d[i + 2] == 1 {
            let s = if i > 0 && d[i - 1] == 0 { i - 1 } else { i };
            starts.push((s, i + 3));
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut v = Vec::new();
    for (k, &(s, h)) in starts.iter().enumerate() {
        let end = starts.get(k + 1).map(|x| x.0).unwrap_or(d.len());
        if h < end {
            v.push((d[h] & 0x1f, s..end));
        }
    }
    v
}

/// AUD(9)·filler(12) 제거, SPS/PPS 기억, IDR 앞에 SPS/PPS 보장. (정리한 데이터, IDR 인가)
fn fix_annexb(data: &[u8], params: &mut Vec<u8>, header: impl FnOnce() -> Option<Vec<u8>>) -> (Vec<u8>, bool) {
    let nals = nal_units(data);
    let has = |t: u8| nals.iter().any(|(x, _)| *x == t);
    let idr = has(5);
    if has(7) && has(8) {
        params.clear();
        for (t, r) in &nals {
            if *t == 7 || *t == 8 {
                params.extend_from_slice(&data[r.clone()]);
            }
        }
    }
    let mut out = Vec::with_capacity(data.len() + params.len());
    if idr && !has(7) {
        if params.is_empty() {
            if let Some(h) = header() {
                *params = h;
            }
        }
        out.extend_from_slice(params);
    }
    for (t, r) in &nals {
        if *t != 9 && *t != 12 {
            out.extend_from_slice(&data[r.clone()]);
        }
    }
    (out, idr)
}

// ---------------- VideoEncoder ----------------

/// 하드웨어 H.264 인코더. 크기가 정해지는 첫 프레임에 MFT 를 만든다.
pub struct MfEncoder {
    settings: EncoderSettings,
    session: Option<Session>,
    name: String,
    want_idr: bool,
    /// IDR 을 요청한 뒤 지나간 입력 수 (안 나오면 다시 요청)
    idr_wait: u32,
    params: Vec<u8>,
    nv12: Vec<u8>,
    /// 출력 없이 넣은 입력 수 (연속)
    dry: u32,
}

// COM 객체는 MTA 에서 만들어 인코더 스레드에서만 쓴다
unsafe impl Send for MfEncoder {}

/// 출력 없이 이만큼 넣으면 고장으로 보고 소프트웨어로 바꾼다
const DRY_LIMIT: u32 = 30;

impl MfEncoder {
    /// 하드웨어 인코더가 하나라도 있으면 Ok (실제 생성은 첫 프레임에)
    pub fn new(settings: EncoderSettings) -> Result<MfEncoder, MediaError> {
        let list = enum_hw()?;
        let first = list.first().ok_or_else(|| hw("하드웨어 H.264 인코더 MFT 없음"))?;
        let name = friendly_name(first);
        Ok(MfEncoder { settings, session: None, name, want_idr: true, idr_wait: 0, params: Vec::new(), nv12: Vec::new(), dry: 0 })
    }

    fn open(&mut self, w: usize, h: usize) -> Result<(), MediaError> {
        self.session = None;
        let mut last = String::new();
        for a in enum_hw()? {
            let name = friendly_name(&a);
            match Session::new(a, w, h, self.settings) {
                Ok(s) => {
                    tracing::info!("하드웨어 인코더: {name} ({w}x{h}, {} kbps, {} fps)", self.settings.bitrate / 1000, self.settings.fps);
                    self.name = name;
                    self.session = Some(s);
                    self.params.clear();
                    self.want_idr = true;
                    self.idr_wait = 0;
                    self.dry = 0;
                    self.apply_rate();
                    return Ok(());
                }
                Err(e) => {
                    tracing::warn!("하드웨어 인코더 {name} 설정 실패: {e}");
                    last = format!("{name}: {e}");
                }
            }
        }
        Err(hw(if last.is_empty() { "하드웨어 H.264 인코더 MFT 없음".to_string() } else { last }))
    }

    /// 평균 비트레이트 (형식 fps 와 다른 fps 보정)
    fn apply_rate(&mut self) {
        let Some(s) = self.session.as_ref() else { return };
        let fps = self.settings.fps.clamp(1, 120);
        let ratio = (s.mt_fps as f64 / fps as f64).clamp(0.25, 4.0);
        let mean = ((self.settings.bitrate as f64 * ratio) as u32).max(100_000);
        if !s.set_value(&CODECAPI_AVEncCommonMeanBitRate, VARIANT::from(mean)) {
            tracing::debug!("하드웨어 인코더 비트레이트 변경 실패 ({mean})");
        }
    }
}

impl VideoEncoder for MfEncoder {
    fn name(&self) -> String {
        self.name.clone()
    }
    fn hardware(&self) -> bool {
        true
    }
    fn settings(&self) -> EncoderSettings {
        self.settings
    }
    fn set_rate(&mut self, s: EncoderSettings) {
        if s != self.settings {
            self.settings = s;
            self.apply_rate();
        }
    }
    fn request_keyframe(&mut self) {
        self.want_idr = true;
        self.idr_wait = 0;
    }
    fn encode(&mut self, pic: &Picture<'_>) -> Result<Vec<EncodedFrame>, MediaError> {
        let (w, h) = pic.dims();
        if w % 2 != 0 || h % 2 != 0 || w == 0 || h == 0 {
            return Err(MediaError::BadSize(format!("{w}x{h}")));
        }
        if self.session.as_ref().map(|s| s.dims) != Some((w, h)) {
            self.open(w, h)?;
        }
        // 촘촘한 NV12 로
        let mut nv12 = std::mem::take(&mut self.nv12);
        let conv = match *pic {
            Picture::Nv12 { y, y_stride, uv, uv_stride, .. } if y_stride == w && uv_stride == w && y.len() >= w * h && uv.len() >= w * h / 2 => {
                nv12.clear();
                nv12.extend_from_slice(&y[..w * h]);
                nv12.extend_from_slice(&uv[..w * h / 2]);
                Ok(())
            }
            Picture::Nv12 { y, y_stride, uv, uv_stride, .. } => {
                if y_stride < w || uv_stride < w || y.len() < y_stride * (h - 1) + w || uv.len() < uv_stride * (h / 2 - 1) + w {
                    Err(MediaError::BadSize(format!("nv12 {w}x{h} stride {y_stride}/{uv_stride}")))
                } else {
                    nv12.clear();
                    for r in 0..h {
                        nv12.extend_from_slice(&y[r * y_stride..r * y_stride + w]);
                    }
                    for r in 0..h / 2 {
                        nv12.extend_from_slice(&uv[r * uv_stride..r * uv_stride + w]);
                    }
                    Ok(())
                }
            }
            Picture::I420 { data, .. } => taildesk_media::convert::i420_to_nv12(data, w, h, &mut nv12),
        };
        if let Err(e) = conv {
            self.nv12 = nv12;
            return Err(e);
        }
        let kf = self.want_idr && self.idr_wait == 0;
        let fps = self.settings.fps.clamp(1, 120);
        let r = self.session.as_mut().expect("session").encode(&nv12, fps, kf);
        self.nv12 = nv12;
        let (outs, accepted) = r?;
        if self.want_idr && accepted {
            self.idr_wait += 1;
            if self.idr_wait > 5 {
                // 요청이 먹지 않음 → 다시
                self.idr_wait = 0;
            }
        }
        if outs.is_empty() {
            if accepted {
                self.dry += 1;
                if self.dry >= DRY_LIMIT {
                    return Err(hw(format!("{} 가 {DRY_LIMIT}프레임 동안 출력이 없음", self.name)));
                }
            }
            return Ok(Vec::new());
        }
        self.dry = 0;
        let mut frames = Vec::with_capacity(outs.len());
        for o in outs {
            let session = self.session.as_ref();
            let (data, idr) = fix_annexb(&o, &mut self.params, || session.and_then(|s| s.sequence_header()));
            if data.is_empty() {
                continue;
            }
            if idr {
                self.want_idr = false;
                self.idr_wait = 0;
            }
            frames.push(EncodedFrame { data, keyframe: idr, width: w as u32, height: h as u32 });
        }
        Ok(frames)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn annexb_fix() {
        let sps = [0, 0, 0, 1, 0x67, 1, 2];
        let pps = [0, 0, 0, 1, 0x68, 3];
        let aud = [0, 0, 0, 1, 0x09, 0xf0];
        let idr = [0, 0, 1, 0x65, 9, 9, 9];
        let p = [0, 0, 0, 1, 0x41, 7, 7];
        let mut params = Vec::new();
        // 첫 IDR 에 SPS/PPS 있음 → 기억
        let first: Vec<u8> = [&aud[..], &sps, &pps, &idr].concat();
        let (d, k) = fix_annexb(&first, &mut params, || None);
        assert!(k);
        assert_eq!(d, [&sps[..], &pps, &idr].concat());
        assert_eq!(params, [&sps[..], &pps].concat());
        // P 프레임은 그대로 (AUD 만 빠짐)
        let (d, k) = fix_annexb(&[&aud[..], &p].concat(), &mut params, || None);
        assert!(!k);
        assert_eq!(d, p.to_vec());
        // SPS 없는 IDR → 붙임
        let (d, k) = fix_annexb(&idr, &mut params, || None);
        assert!(k);
        assert_eq!(d, [&sps[..], &pps, &idr].concat());
        // 처음부터 없으면 형식의 헤더
        let mut empty = Vec::new();
        let (d, _) = fix_annexb(&idr, &mut empty, || Some([&sps[..], &pps].concat()));
        assert_eq!(d, [&sps[..], &pps, &idr].concat());
    }
}
