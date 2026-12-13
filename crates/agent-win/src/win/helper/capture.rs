//! 화면 캡처 스레드 + 인코더 스레드.
//!
//! - 캡처: DXGI Desktop Duplication (ACCESS_LOST·데스크톱 전환·모드 변경 시 재생성), 실패하면 GDI BitBlt.
//! - 송출(StartStream~StopStream) 중에만 프레임을 가져오고 인코딩한다. 시청자가 0명이면 DXGI 복제·인코더·
//!   프레임 버퍼를 모두 내려놓는다(전체 화면 앱의 독립 플립 방해·메모리 점유 방지). 이때 이 스레드는
//!   300ms 마다 입력 데스크톱·상태만 가볍게 확인한다.
//! - 스크린샷은 송출과 무관: 필요할 때 복제를 만들어 한 장 받고, 5초 동안 재사용 후 내려놓는다.
//! - 인코딩은 별도 스레드(최신 프레임만 처리, 밀리면 중간 프레임은 버림).
//! - (media) 인코더는 하드웨어(Media Foundation MFT, GPU 색변환 NV12 를 그대로) 우선, 안 되거나 도중에 실패하면
//!   openh264 로 바꾼다. 비트레이트·fps 변경(SetEncoding)은 키프레임 없이 적용, 해상도(scale)가 바뀔 때만 키프레임.

use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail};
use taildesk_media::convert::{bgra_to_i420, even, scale_bgra, scaled_dims};
use taildesk_media::{encode_image, EncodedFrame, EncoderSettings, H264Encoder, ImageKind, MediaError, Picture, VideoEncoder};
use taildesk_proto::{DesktopEvent, DesktopState, DisplayInfo, EncodingParams, ImageFormat, Screenshot};
use windows::core::Interface;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource, DXGI_ERROR_WAIT_TIMEOUT,
    DXGI_OUTDUPL_FRAME_INFO,
};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, DIB_RGB_COLORS, HGDIOBJ, SRCCOPY,
};

use super::cursor::CursorTracker;
use super::gpu::GpuConv;
use super::desk::{proto_name, DeskTracker};
use super::{displays, EventTx, MediaState, Shared};
use crate::win::util::{from_wide, mono_us, session_user};

pub enum CapCmd {
    StartStream,
    StopStream,
    KeyFrame,
    SetDisplay(u32),
    SetEncoding(EncodingParams),
    Screenshot { req: u64, display: Option<u32>, scale: f64, format: ImageFormat, quality: u8 },
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameKind {
    /// 촘촘한 BGRA (stride = width*4)
    Bgra,
    /// I420 (Y, U, V 촘촘하게) — 이미 인코딩 크기 (selftest 비교용)
    I420,
    /// (media) NV12 (Y 다음 CbCr 교차, 촘촘하게) — GPU 변환 결과, 이미 인코딩 크기. 하드웨어 인코더에 그대로.
    Nv12,
}

pub struct Frame {
    pub data: Vec<u8>,
    pub width: usize,
    pub height: usize,
    pub kind: FrameKind,
}

// ---------------- DXGI ----------------

pub enum Grab {
    Frame(Frame),
    /// 화면 변화 없음(타임아웃 또는 포인터만 바뀜)
    NoChange,
    /// 복제를 다시 만들어야 함
    Lost(String),
}

pub struct Dupl {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    dup: IDXGIOutputDuplication,
    staging: Option<(ID3D11Texture2D, u32, u32)>,
    /// 만든 뒤 아직 실제 화면 이미지를 한 번도 못 받음
    pub fresh: bool,
    /// 만든 시각 (첫 화면이 안 오면 GDI 로 한 장 채우는 기준)
    pub created: Instant,
    /// GPU 색변환 (송출용). 실패하면 None + gpu_off
    gpu: Option<GpuConv>,
    gpu_off: bool,
    /// gpu.src 에 유효한 화면이 들어 있음
    gpu_src_valid: bool,
}

impl Dupl {
    /// `\\.\DISPLAY1` 같은 GDI 장치 이름의 출력을 복제
    pub fn new(device_name: &str) -> anyhow::Result<Dupl> {
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
            let mut i = 0;
            while let Ok(adapter) = factory.EnumAdapters1(i) {
                i += 1;
                let mut j = 0;
                while let Ok(output) = adapter.EnumOutputs(j) {
                    j += 1;
                    let desc = output.GetDesc()?;
                    if !from_wide(&desc.DeviceName).eq_ignore_ascii_case(device_name) {
                        continue;
                    }
                    let mut device = None;
                    let mut ctx = None;
                    D3D11CreateDevice(
                        &adapter,
                        D3D_DRIVER_TYPE_UNKNOWN,
                        HMODULE::default(),
                        D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                        None,
                        D3D11_SDK_VERSION,
                        Some(&mut device),
                        None,
                        Some(&mut ctx),
                    )?;
                    let device = device.ok_or_else(|| anyhow!("D3D11 장치 없음"))?;
                    let ctx = ctx.ok_or_else(|| anyhow!("D3D11 컨텍스트 없음"))?;
                    let o1: IDXGIOutput1 = output.cast()?;
                    let dup = o1.DuplicateOutput(&device)?;
                    return Ok(Dupl { device, ctx, dup, staging: None, fresh: true, created: Instant::now(), gpu: None, gpu_off: false, gpu_src_valid: false });
                }
            }
        }
        bail!("DXGI 출력 {device_name} 을 찾지 못함")
    }

    pub fn grab(&mut self, timeout_ms: u32, reuse: Option<Vec<u8>>) -> Grab {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut res: Option<IDXGIResource> = None;
        if let Err(e) = unsafe { self.dup.AcquireNextFrame(timeout_ms, &mut info, &mut res) } {
            if e.code() == DXGI_ERROR_WAIT_TIMEOUT {
                return Grab::NoChange;
            }
            return Grab::Lost(format!("AcquireNextFrame: {e}"));
        }
        let out = if info.LastPresentTime == 0 || res.is_none() {
            Ok(None)
        } else {
            self.copy_out(res.as_ref().unwrap(), reuse)
        };
        drop(res);
        let rel = unsafe { self.dup.ReleaseFrame() };
        match (out, rel) {
            (Ok(Some(f)), _) => {
                self.fresh = false;
                Grab::Frame(f)
            }
            (Ok(None), Ok(())) => Grab::NoChange,
            (Ok(None), Err(e)) => Grab::Lost(format!("ReleaseFrame: {e}")),
            (Err(e), _) => Grab::Lost(format!("복사: {e}")),
        }
    }

    fn copy_out(&mut self, res: &IDXGIResource, reuse: Option<Vec<u8>>) -> windows::core::Result<Option<Frame>> {
        let tex: ID3D11Texture2D = res.cast()?;
        self.read_bgra(&tex, reuse)
    }

    /// 텍스처(BGRA) → CPU
    fn read_bgra(&mut self, tex: &ID3D11Texture2D, reuse: Option<Vec<u8>>) -> windows::core::Result<Option<Frame>> {
        unsafe {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            tex.GetDesc(&mut desc);
            let (w, h) = (desc.Width, desc.Height);
            if self.staging.as_ref().map(|s| (s.1, s.2)) != Some((w, h)) {
                let sd = D3D11_TEXTURE2D_DESC {
                    Width: w,
                    Height: h,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: desc.Format,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    MiscFlags: 0,
                };
                let mut st = None;
                self.device.CreateTexture2D(&sd, None, Some(&mut st))?;
                self.staging = st.map(|t| (t, w, h));
            }
            let Some((staging, _, _)) = self.staging.as_ref() else { return Ok(None) };
            self.ctx.CopyResource(staging, tex);
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
            let (wu, hu) = (w as usize, h as usize);
            let row = wu * 4;
            let mut data = reuse.unwrap_or_default();
            data.resize(row * hu, 0);
            let pitch = m.RowPitch as usize;
            let src = m.pData as *const u8;
            for y in 0..hu {
                std::ptr::copy_nonoverlapping(src.add(y * pitch), data.as_mut_ptr().add(y * row), row);
            }
            self.ctx.Unmap(staging, 0);
            Ok(Some(Frame { data, width: wu, height: hu, kind: FrameKind::Bgra }))
        }
    }

    /// 송출용: 새 화면이면 GPU 에서 `scale` 로 줄여 NV12 로 (GPU 를 못 쓰면 BGRA).
    pub fn grab_stream(&mut self, timeout_ms: u32, scale: f64, reuse: Option<Vec<u8>>) -> Grab {
        if self.gpu_off {
            return self.grab(timeout_ms, reuse);
        }
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut res: Option<IDXGIResource> = None;
        if let Err(e) = unsafe { self.dup.AcquireNextFrame(timeout_ms, &mut info, &mut res) } {
            if e.code() == DXGI_ERROR_WAIT_TIMEOUT {
                return Grab::NoChange;
            }
            return Grab::Lost(format!("AcquireNextFrame: {e}"));
        }
        let out: anyhow::Result<Option<Frame>> = (|| {
            if info.LastPresentTime == 0 || res.is_none() {
                return Ok(None);
            }
            let tex: ID3D11Texture2D = res.as_ref().unwrap().cast()?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { tex.GetDesc(&mut desc) };
            let (dw, dh) = taildesk_media::convert::scaled_dims(desc.Width as usize, desc.Height as usize, scale);
            let want = ((desc.Width, desc.Height), (dw as u32, dh as u32));
            if self.gpu.as_ref().map(|g| (g.src_dims, g.dst_dims)) != Some(want) {
                self.gpu = None;
                self.gpu_src_valid = false;
                match GpuConv::new(&self.device, &self.ctx, desc.Format, desc.Width, desc.Height, dw as u32, dh as u32) {
                    Ok(g) => {
                        tracing::info!("GPU 색변환 사용: {}x{} → {dw}x{dh} (NV12)", desc.Width, desc.Height);
                        self.gpu = Some(g);
                    }
                    Err(e) => {
                        tracing::warn!("GPU 색변환 불가 → CPU 변환: {e:#}");
                        self.gpu_off = true;
                        return self.copy_out(res.as_ref().unwrap(), reuse.clone()).map_err(Into::into);
                    }
                }
            }
            let g = self.gpu.as_ref().unwrap();
            unsafe { self.ctx.CopyResource(&g.src, &tex) };
            self.gpu_src_valid = true;
            match g.convert_nv12(&self.ctx, reuse.clone()) {
                Ok(data) => Ok(Some(Frame { data, width: dw, height: dh, kind: FrameKind::Nv12 })),
                Err(e) => {
                    tracing::warn!("GPU 색변환 실패 → CPU 변환: {e:#}");
                    self.gpu = None;
                    self.gpu_off = true;
                    self.gpu_src_valid = false;
                    self.copy_out(res.as_ref().unwrap(), reuse.clone()).map_err(Into::into)
                }
            }
        })();
        drop(res);
        let rel = unsafe { self.dup.ReleaseFrame() };
        match (out, rel) {
            (Ok(Some(f)), _) => {
                self.fresh = false;
                Grab::Frame(f)
            }
            (Ok(None), Ok(())) => Grab::NoChange,
            (Ok(None), Err(e)) => Grab::Lost(format!("ReleaseFrame: {e}")),
            (Err(e), _) => Grab::Lost(format!("복사: {e}")),
        }
    }

    /// GPU 에 보관한 마지막 화면을 BGRA 로 (송출 중 스크린샷용)
    pub fn last_bgra(&mut self) -> Option<Frame> {
        if !self.gpu_src_valid {
            return None;
        }
        let src = self.gpu.as_ref()?.src.clone();
        self.read_bgra(&src, None).ok().flatten()
    }

    /// 시험용: GPU 사본을 n 번 변환해 평균 ms
    pub fn bench_convert(&mut self, n: usize) -> Option<f64> {
        let g = self.gpu.as_ref()?;
        let t = Instant::now();
        let mut buf = None;
        for _ in 0..n {
            buf = Some(g.convert_nv12(&self.ctx, buf.take()).ok()?);
        }
        Some(t.elapsed().as_secs_f64() * 1e3 / n as f64)
    }

    /// 시험용: 한 화면을 GPU(NV12 → I420 으로 풀어서)·CPU(BGRA) 양쪽으로
    pub fn grab_both(&mut self, timeout_ms: u32, scale: f64) -> anyhow::Result<Option<(Frame, Frame)>> {
        match self.grab_stream(timeout_ms, scale, None) {
            Grab::Frame(f) if f.kind == FrameKind::Nv12 => {
                let (w, h) = (f.width, f.height);
                let mut i420 = Vec::new();
                let (y, uv) = f.data.split_at(w * h);
                taildesk_media::convert::nv12_to_i420(y, w, uv, w, w, h, &mut i420)?;
                Ok(self.last_bgra().map(|b| (Frame { data: i420, width: w, height: h, kind: FrameKind::I420 }, b)))
            }
            Grab::Frame(_) => anyhow::bail!("GPU 경로 꺼짐"),
            Grab::NoChange => Ok(None),
            Grab::Lost(e) => anyhow::bail!(e),
        }
    }
}

// ---------------- GDI ----------------

pub fn gdi_grab(d: &DisplayInfo) -> anyhow::Result<Frame> {
    let (w, h) = (d.width as i32, d.height as i32);
    if w <= 0 || h <= 0 {
        bail!("화면 크기 0");
    }
    unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() {
            bail!("GetDC 실패");
        }
        let mem = CreateCompatibleDC(Some(screen));
        let mut bmi = BITMAPINFO::default();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let res = match CreateDIBSection(Some(mem), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(hbm) => {
                let old = SelectObject(mem, HGDIOBJ(hbm.0));
                let r = BitBlt(mem, 0, 0, w, h, Some(screen), d.x, d.y, SRCCOPY | CAPTUREBLT);
                let out = match r {
                    Ok(()) if !bits.is_null() => {
                        let n = (w * h * 4) as usize;
                        let data = std::slice::from_raw_parts(bits as *const u8, n).to_vec();
                        Ok(Frame { data, width: w as usize, height: h as usize, kind: FrameKind::Bgra })
                    }
                    Ok(()) => Err(anyhow!("DIB 비트 없음")),
                    Err(e) => Err(anyhow!("BitBlt: {e}")),
                };
                SelectObject(mem, old);
                let _ = DeleteObject(HGDIOBJ(hbm.0));
                out
            }
            Err(e) => Err(anyhow!("CreateDIBSection: {e}")),
        };
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        res
    }
}

// ---------------- 인코더 스레드 ----------------

#[derive(Default)]
struct EncSlot {
    frame: Option<Arc<Frame>>,
    keyframe: bool,
    params: Option<EncodingParams>,
    reset: bool,
    quit: bool,
}

#[derive(Default, Clone, Copy)]
pub struct EncStats {
    pub frames: u64,
    pub keyframes: u64,
    pub bytes: u64,
    pub enc_us_total: u64,
    pub enc_us_max: u64,
    pub skipped: u64,
}

#[derive(Clone)]
pub struct EncHandle {
    inner: Arc<(Mutex<EncSlot>, Condvar)>,
    pub stats: Arc<Mutex<EncStats>>,
}

impl EncHandle {
    pub fn spawn(events: EventTx, media: MediaState) -> EncHandle {
        let h = EncHandle { inner: Arc::new((Mutex::new(EncSlot::default()), Condvar::new())), stats: Arc::new(Mutex::new(EncStats::default())) };
        let h2 = h.clone();
        std::thread::Builder::new().name("encoder".into()).spawn(move || encoder_loop(h2, events, media)).expect("encoder thread");
        h
    }
    fn with(&self, f: impl FnOnce(&mut EncSlot)) {
        let (m, cv) = &*self.inner;
        if let Ok(mut g) = m.lock() {
            f(&mut g);
        }
        cv.notify_one();
    }
    pub fn push(&self, frame: Arc<Frame>, keyframe: bool) {
        self.with(|s| {
            s.frame = Some(frame);
            s.keyframe |= keyframe;
        });
    }
    pub fn set_params(&self, p: EncodingParams) {
        self.with(|s| s.params = Some(p));
    }
    /// 인코더를 내려놓는다(메모리 반환). 다음 프레임에서 새로 만듦.
    pub fn reset(&self) {
        self.with(|s| {
            s.frame = None;
            s.keyframe = false;
            s.reset = true;
        });
    }
    pub fn quit(&self) {
        self.with(|s| s.quit = true);
    }
}

fn settings(p: &EncodingParams) -> EncoderSettings {
    EncoderSettings { bitrate: p.bitrate, fps: p.fps.clamp(1, 60) }
}

/// (media) 하드웨어(MF) 우선, 안 되면 openh264
fn make_encoder(s: EncoderSettings, hw_ok: &mut bool) -> Box<dyn VideoEncoder> {
    if *hw_ok {
        match super::mf::MfEncoder::new(s) {
            Ok(e) => return Box::new(e),
            Err(e) => {
                tracing::info!("하드웨어 인코더를 쓸 수 없음 → openh264: {e}");
                *hw_ok = false;
            }
        }
    }
    Box::new(H264Encoder::new(s))
}

/// 프레임 → 인코더 입력 (BGRA 는 여기서 줄이고 I420 으로)
fn encode_frame(e: &mut dyn VideoEncoder, f: &Frame, scale: f64, scratch: &mut Vec<u8>) -> Result<Vec<EncodedFrame>, MediaError> {
    match f.kind {
        FrameKind::Nv12 => e.encode(&Picture::nv12_packed(&f.data, f.width, f.height)),
        FrameKind::I420 => e.encode(&Picture::I420 { data: &f.data, width: f.width, height: f.height }),
        FrameKind::Bgra => {
            let (w, h) = scaled_dims(f.width, f.height, scale);
            scratch.resize(w * h * 3 / 2, 0);
            if w == even(f.width) && h == even(f.height) {
                bgra_to_i420(&f.data, w, h, f.width * 4, scratch)?;
            } else {
                let small = scale_bgra(&f.data, f.width, f.height, f.width * 4, w, h)?;
                bgra_to_i420(&small, w, h, w * 4, scratch)?;
            }
            e.encode(&Picture::I420 { data: scratch, width: w, height: h })
        }
    }
}

fn encoder_loop(h: EncHandle, events: EventTx, media: MediaState) {
    super::mf::com_init();
    let (m, cv) = &*h.inner;
    // (media) 처음 알릴 인코더: 하드웨어 MFT 가 있으면 그 이름 (실제로는 첫 프레임에 정해짐)
    let mut hw_ok = !super::mf::forced_software();
    match hw_ok.then(super::mf::probe).flatten() {
        Some(name) => media.set_video(&name, true),
        None => {
            if hw_ok {
                tracing::info!("하드웨어 H.264 인코더 없음 → openh264");
            } else {
                tracing::info!("TAILDESK_ENCODER=software → openh264");
            }
            hw_ok = false;
            media.set_video("openh264", false);
        }
    }
    let mut enc: Option<Box<dyn VideoEncoder>> = None;
    let mut scratch: Vec<u8> = Vec::new();
    let mut params = EncodingParams::default();
    // 레이트 제어가 프레임을 건너뛰면(출력 없음) 같은 화면을 잠시 뒤 다시 인코딩 (정지 화면이 덜 그려진 채 남지 않게)
    let mut retry: Option<(Arc<Frame>, u32)> = None;
    loop {
        let (frame, kf, tries) = {
            let Ok(mut g) = m.lock() else { return };
            loop {
                if g.quit {
                    return;
                }
                if g.reset {
                    g.reset = false;
                    enc = None;
                    retry = None;
                }
                if let Some(p) = g.params.take() {
                    params = p;
                    if let Some(e) = enc.as_mut() {
                        // 키프레임 없이 비트레이트·fps 만 (자동 화질)
                        e.set_rate(settings(&params));
                    }
                }
                if let Some(f) = g.frame.take() {
                    let kf = std::mem::take(&mut g.keyframe);
                    retry = None;
                    break (f, kf, 0);
                }
                if let Some((f, n)) = retry.take() {
                    let wait = Duration::from_millis((1000 / params.fps.clamp(1, 60) as u64).max(15));
                    let (ng, to) = match cv.wait_timeout(g, wait) {
                        Ok(v) => v,
                        Err(_) => return,
                    };
                    g = ng;
                    if to.timed_out() && g.frame.is_none() && !g.quit && !g.reset {
                        break (f, false, n);
                    }
                    if !g.reset {
                        retry = Some((f, n));
                    }
                    continue;
                }
                g = match cv.wait(g) {
                    Ok(g) => g,
                    Err(_) => return,
                };
            }
        };
        let e = enc.get_or_insert_with(|| make_encoder(settings(&params), &mut hw_ok));
        if kf {
            e.request_keyframe();
        }
        let t0 = Instant::now();
        let mut r = encode_frame(e.as_mut(), &frame, params.scale, &mut scratch);
        if let Err(err) = &r {
            if e.hardware() {
                tracing::warn!("하드웨어 인코더 실패 → openh264 로 바꿈: {err}");
                hw_ok = false;
                let mut sw: Box<dyn VideoEncoder> = Box::new(H264Encoder::new(settings(&params)));
                sw.request_keyframe();
                r = encode_frame(sw.as_mut(), &frame, params.scale, &mut scratch);
                enc = Some(sw);
            }
        }
        if let Some(e) = enc.as_ref() {
            // 실제 MFT 이름은 첫 프레임에 정해진다 (바뀔 때만 보냄)
            media.set_video(&e.name(), e.hardware());
        }
        let us = t0.elapsed().as_micros() as u64;
        let mut st = h.stats.lock().map(|g| *g).unwrap_or_default();
        st.enc_us_total += us;
        st.enc_us_max = st.enc_us_max.max(us);
        match r {
            Ok(outs) if !outs.is_empty() => {
                for out in outs {
                    st.frames += 1;
                    st.bytes += out.data.len() as u64;
                    if out.keyframe {
                        st.keyframes += 1;
                    }
                    let _ = events.send(DesktopEvent::Frame {
                        data: out.data,
                        keyframe: out.keyframe,
                        ts_us: mono_us(),
                        width: out.width,
                        height: out.height,
                    });
                }
            }
            Ok(_) => {
                st.skipped += 1;
                if tries < 10 {
                    retry = Some((frame, tries + 1));
                }
            }
            Err(err) => tracing::warn!("인코딩 실패: {err}"),
        }
        if let Ok(mut g) = h.stats.lock() {
            *g = st;
        }
    }
}

// ---------------- 캡처 스레드 ----------------

/// (개발용) `TAILDESK_DEV_MOTION=1`: 성능 측정용 합성 움직임
fn dev_motion() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("TAILDESK_DEV_MOTION").is_ok_and(|v| v == "1"))
}

const DESK_CHECK: Duration = Duration::from_millis(300);
const DISPLAY_POLL: Duration = Duration::from_secs(2);
const USER_POLL: Duration = Duration::from_secs(2);
const SHOT_LINGER: Duration = Duration::from_secs(5);
const DXGI_RETRY: Duration = Duration::from_secs(3);
const STATS_EVERY: Duration = Duration::from_secs(10);
/// 새 복제가 이만큼 첫 화면을 안 주면(모니터 꺼짐·화면 변화 없음) 송출 첫 장은 GDI 로 채운다
const FIRST_FRAME_WAIT: Duration = Duration::from_millis(500);

struct Capture {
    events: EventTx,
    shared: Arc<Shared>,
    desk: DeskTracker,
    displays: Vec<DisplayInfo>,
    current: u32,
    dup: Option<Dupl>,
    dxgi_retry_at: Option<Instant>,
    last_dxgi_err: String,
    /// 마지막 화면 (송출 중이거나 스크린샷 직후에만 보관)
    last: Option<Arc<Frame>>,
    spare: Option<Vec<u8>>,
    streaming: bool,
    params: EncodingParams,
    enc: EncHandle,
    media: MediaState,
    /// (개발용) 움직임 프레임 번호
    motion_t: u64,
    cursor: CursorTracker,
    kf_pending: bool,
    next_due: Instant,
    linger_until: Option<Instant>,
    session: u32,
    user: String,
    user_at: Instant,
    display_at: Instant,
    state: Option<DesktopState>,
    healthy: bool,
    captured: u64,
    stats_at: Instant,
    stats_prev: EncStats,
    captured_prev: u64,
}

pub fn spawn(events: EventTx, shared: Arc<Shared>, rx: Receiver<CapCmd>, media: MediaState) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("capture".into())
        .spawn(move || {
            let enc = EncHandle::spawn(events.clone(), media.clone());
            let now = Instant::now();
            let mut c = Capture {
                events,
                shared,
                desk: DeskTracker::new(),
                displays: Vec::new(),
                current: 0,
                dup: None,
                dxgi_retry_at: None,
                last_dxgi_err: String::new(),
                last: None,
                spare: None,
                streaming: false,
                params: EncodingParams::default(),
                enc: enc.clone(),
                media,
                motion_t: 0,
                cursor: CursorTracker::new(),
                kf_pending: false,
                next_due: now,
                linger_until: None,
                session: crate::win::util::current_session_id(),
                user: String::new(),
                user_at: now - USER_POLL,
                display_at: now - DISPLAY_POLL,
                state: None,
                healthy: true,
                captured: 0,
                stats_at: now,
                stats_prev: EncStats::default(),
                captured_prev: 0,
            };
            c.desk.check();
            c.poll_displays(true);
            c.update_state();
            c.run(rx);
            enc.quit();
        })
        .expect("capture thread")
}

impl Capture {
    fn run(&mut self, rx: Receiver<CapCmd>) {
        loop {
            // 1) 명령 (송출 중이면 다음 일정까지만 기다림)
            let wait = if self.streaming {
                self.next_due.saturating_duration_since(Instant::now()).min(Duration::from_millis(16))
            } else {
                DESK_CHECK
            };
            let first = if wait.is_zero() {
                rx.try_recv().map_err(|e| match e {
                    std::sync::mpsc::TryRecvError::Empty => RecvTimeoutError::Timeout,
                    std::sync::mpsc::TryRecvError::Disconnected => RecvTimeoutError::Disconnected,
                })
            } else {
                rx.recv_timeout(wait)
            };
            match first {
                Ok(cmd) => {
                    if !self.handle(cmd) {
                        return;
                    }
                    while let Ok(cmd) = rx.try_recv() {
                        if !self.handle(cmd) {
                            return;
                        }
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            // 2) 데스크톱·화면·상태 (가벼움)
            let mut dup = self.dup.take();
            if self.desk.check_every_with(DESK_CHECK, || drop(dup.take())) {
                self.on_desktop_changed();
            } else {
                self.dup = dup;
            }
            if self.display_at.elapsed() >= DISPLAY_POLL {
                self.poll_displays(false);
            }
            self.update_state();
            // 3) 송출
            if self.streaming {
                if let Some(d) = self.display().cloned() {
                    self.cursor.poll(&d, &self.events);
                }
                if Instant::now() >= self.next_due {
                    self.stream_tick();
                }
                self.log_stats();
            } else if self.linger_until.is_some_and(|t| Instant::now() >= t) {
                self.release();
            }
        }
    }

    fn display(&self) -> Option<&DisplayInfo> {
        self.displays.get(self.current as usize).or_else(|| self.displays.first())
    }

    /// false = 끝내기
    fn handle(&mut self, cmd: CapCmd) -> bool {
        match cmd {
            CapCmd::StartStream => {
                if !self.streaming {
                    tracing::info!("송출 시작");
                }
                self.streaming = true;
                self.kf_pending = true;
                self.next_due = Instant::now();
                self.linger_until = None;
                self.cursor.reset();
                self.stats_at = Instant::now();
                self.stats_prev = self.enc.stats.lock().map(|g| *g).unwrap_or_default();
                self.captured_prev = self.captured;
            }
            CapCmd::StopStream => {
                if self.streaming {
                    tracing::info!("송출 중지 — 캡처·인코더 해제");
                }
                self.streaming = false;
                self.enc.reset();
                self.release();
            }
            CapCmd::KeyFrame => {
                self.kf_pending = true;
            }
            CapCmd::SetDisplay(id) => {
                if (id as usize) < self.displays.len() && id != self.current {
                    tracing::info!("송출 화면 → {id}");
                    self.current = id;
                    self.shared.current.store(id, Ordering::Relaxed);
                    self.dup = None;
                    self.last = None;
                    self.kf_pending = true;
                    self.cursor.reset();
                }
                let _ = self.events.send(DesktopEvent::Displays { list: self.displays.clone(), current: self.current });
            }
            CapCmd::SetEncoding(p) => {
                let fps_changed = p.fps != self.params.fps;
                // (media) 비트레이트·fps 는 자동 화질이 수시로 바꾼다 → 키프레임 없이. 해상도가 바뀔 때만 키프레임.
                if p.scale != self.params.scale {
                    self.kf_pending = true;
                }
                self.params = p;
                self.enc.set_params(p);
                if fps_changed {
                    self.next_due = Instant::now();
                }
            }
            CapCmd::Screenshot { req, display, scale, format, quality } => self.screenshot(req, display, scale, format, quality),
            CapCmd::Quit => return false,
        }
        true
    }

    fn release(&mut self) {
        if self.dup.is_some() {
            tracing::debug!("DXGI 복제 해제");
        }
        self.dup = None;
        self.last = None;
        self.spare = None;
        self.linger_until = None;
    }

    fn on_desktop_changed(&mut self) {
        // 데스크톱이 바뀌면 복제는 무효
        self.dup = None;
        self.dxgi_retry_at = None;
        self.kf_pending = self.streaming;
        self.cursor.reset();
        self.poll_displays(true);
    }

    fn poll_displays(&mut self, force_send: bool) {
        self.display_at = Instant::now();
        let list = displays::enumerate();
        if list.is_empty() {
            return;
        }
        let changed = list != self.displays;
        if changed {
            let old = self.display().cloned();
            if self.current as usize >= list.len() {
                self.current = 0;
                self.shared.current.store(0, Ordering::Relaxed);
            }
            let new = list.get(self.current as usize).cloned();
            if old.as_ref().map(|d| (&d.name, d.x, d.y, d.width, d.height)) != new.as_ref().map(|d| (&d.name, d.x, d.y, d.width, d.height)) {
                self.dup = None;
                self.last = None;
                self.kf_pending = self.streaming;
            }
            tracing::info!("화면 목록: {}", list.iter().map(|d| format!("{}={}x{}@{},{}", d.name, d.width, d.height, d.x, d.y)).collect::<Vec<_>>().join(", "));
            self.displays = list.clone();
            if let Ok(mut g) = self.shared.displays.write() {
                *g = list;
            }
        }
        if changed || force_send {
            let _ = self.events.send(DesktopEvent::Displays { list: self.displays.clone(), current: self.current });
        }
    }

    fn update_state(&mut self) {
        if self.user_at.elapsed() >= USER_POLL {
            self.user_at = Instant::now();
            self.user = session_user(self.session);
        }
        let raw = self.desk.name().to_string();
        let mut desktop = proto_name(&raw);
        if self.user.is_empty() && desktop == "winlogon" {
            desktop = "login".into();
        }
        let st = DesktopState {
            desktop,
            session_id: self.session,
            user: self.user.clone(),
            locked: !raw.eq_ignore_ascii_case("default"),
            capturing: self.streaming && self.healthy,
            problems: self.problems(),
        };
        if self.state.as_ref() != Some(&st) {
            tracing::info!("상태: desktop={} user={} locked={} capturing={}", st.desktop, st.user, st.locked, st.capturing);
            self.state = Some(st.clone());
            let _ = self.events.send(DesktopEvent::State(st));
        }
    }

    /// 사용자에게 보여 줄 문제 (DesktopState.problems)
    fn problems(&self) -> Vec<String> {
        let mut v = Vec::new();
        if !self.healthy {
            v.push("화면을 가져올 수 없음 (DXGI·GDI 캡처 모두 실패)".to_string());
        } else if self.streaming && self.dup.is_none() && !self.last_dxgi_err.is_empty() {
            v.push("DXGI 화면 복제를 쓸 수 없어 GDI 로 대체 중 (느림)".to_string());
        }
        v
    }

    fn ensure_dup(&mut self) -> bool {
        if self.dup.is_some() {
            return true;
        }
        if self.dxgi_retry_at.is_some_and(|t| Instant::now() < t) {
            return false;
        }
        let Some(d) = self.display().cloned() else { return false };
        match Dupl::new(&d.name) {
            Ok(dp) => {
                tracing::info!("DXGI 복제 생성: {} ({}x{}, 데스크톱 {})", d.name, d.width, d.height, self.desk.name());
                self.dup = Some(dp);
                self.dxgi_retry_at = None;
                self.last_dxgi_err.clear();
                true
            }
            Err(e) => {
                let msg = e.to_string();
                if msg != self.last_dxgi_err {
                    tracing::warn!("DXGI 복제 실패 → GDI 대체: {msg}");
                    self.last_dxgi_err = msg;
                }
                self.dxgi_retry_at = Some(Instant::now() + DXGI_RETRY);
                false
            }
        }
    }

    /// 한 장 가져오기. Some = 새 화면, None = 변화 없음/실패.
    /// `for_stream` 이면 GPU 경로(I420, 인코딩 크기)를 우선 쓴다.
    fn grab(&mut self, timeout_ms: u32, for_stream: bool) -> Option<Frame> {
        if self.ensure_dup() {
            let reuse = self.spare.take();
            let scale = self.params.scale;
            let dup = self.dup.as_mut().unwrap();
            let g = if for_stream { dup.grab_stream(timeout_ms, scale, reuse) } else { dup.grab(timeout_ms, reuse) };
            match g {
                Grab::Frame(f) => {
                    self.healthy = true;
                    return Some(f);
                }
                Grab::NoChange => {
                    self.healthy = true;
                    return None;
                }
                Grab::Lost(why) => {
                    tracing::info!("DXGI 복제 다시 만듦: {why}");
                    self.dup = None;
                    self.last = None;
                    self.kf_pending = self.streaming;
                    if self.desk.check() {
                        self.on_desktop_changed();
                    }
                    // (복제는 위에서 이미 내려놓았으므로 데스크톱 이동이 안전)
                    // 바로 한 번 더 (실패하면 다음 틱에 GDI)
                    if self.ensure_dup() {
                        let scale = self.params.scale;
                        let g = self.dup.as_mut().map(|d| if for_stream { d.grab_stream(timeout_ms.min(50), scale, None) } else { d.grab(timeout_ms.min(50), None) });
                        if let Some(Grab::Frame(f)) = g {
                            return Some(f);
                        }
                    }
                    return None;
                }
            }
        }
        // GDI 대체 (변화 비교)
        let d = self.display()?.clone();
        match gdi_grab(&d) {
            Ok(f) => {
                self.healthy = true;
                if self.last.as_ref().is_some_and(|l| l.kind == f.kind && l.width == f.width && l.height == f.height && l.data == f.data) {
                    None
                } else {
                    Some(f)
                }
            }
            Err(e) => {
                if self.healthy {
                    tracing::warn!("GDI 캡처 실패: {e}");
                }
                self.healthy = false;
                None
            }
        }
    }

    fn set_last(&mut self, f: Frame) -> Arc<Frame> {
        let a = Arc::new(f);
        if let Some(old) = self.last.replace(a.clone()) {
            if let Ok(fr) = Arc::try_unwrap(old) {
                self.spare = Some(fr.data);
            }
        }
        a
    }

    fn stream_tick(&mut self) {
        let interval = Duration::from_micros(1_000_000 / self.params.fps.clamp(1, 60) as u64);
        // 새 복제의 첫 화면은 조금 기다려서 받는다
        let motion = dev_motion();
        let fresh = self.dup.as_ref().is_none_or(|d| d.fresh);
        // (개발용 움직임: 화면 변화를 기다리지 않고 박자대로 합성 프레임을 내도록 짧게)
        let timeout = if motion {
            1
        } else if fresh {
            100
        } else {
            16
        };
        match self.grab(timeout, true) {
            Some(f) => {
                self.captured += 1;
                let a = self.set_last(f);
                let kf = std::mem::take(&mut self.kf_pending);
                let a = if motion { Arc::new(self.motion_frame(&a)) } else { a };
                self.enc.push(a, kf);
                // 박자 유지: 예정 시각 기준으로 다음 시각을 잡는다 (끝난 시각 기준이면 대기·변환 시간만큼 fps 가 깎임).
                // 한 간격 넘게 늦었으면(화면 변화가 뜸했던 경우) 지금부터 다시 센다 — 몰아서 찍지 않음.
                let now = Instant::now();
                self.next_due = if now.saturating_duration_since(self.next_due) < interval {
                    self.next_due + interval
                } else {
                    now + interval
                };
            }
            None => {
                // 모니터가 꺼져 있으면 DWM 이 합성을 멈춰 DXGI 가 첫 화면조차 주지 않는다 → GDI 로 한 장
                // (시청자가 입력을 넣으면 모니터가 켜지고 DXGI 가 다시 프레임을 준다)
                if self.last.is_none() && self.dup.as_ref().is_some_and(|d| d.fresh && d.created.elapsed() >= FIRST_FRAME_WAIT) {
                    if let Some(d) = self.display().cloned() {
                        match gdi_grab(&d) {
                            Ok(f) => {
                                tracing::info!("DXGI 첫 화면 없음(모니터 꺼짐?) → GDI 한 장으로 채움");
                                self.captured += 1;
                                let a = self.set_last(f);
                                self.kf_pending = false;
                                self.enc.push(a, true);
                                self.next_due = Instant::now() + interval;
                                return;
                            }
                            Err(e) => tracing::debug!("GDI 한 장 실패: {e}"),
                        }
                    }
                }
                if self.kf_pending {
                    if let Some(l) = self.last.clone() {
                        self.kf_pending = false;
                        self.enc.push(l, true);
                    }
                }
                if self.dup.is_none() {
                    // GDI 경로: 다음 프레임 시각까지 쉼
                    self.next_due = Instant::now() + interval;
                }
                // (개발용) 화면이 그대로여도 움직이는 사각형을 그려 fps 만큼 인코딩 — 성능 측정용
                if motion && Instant::now() >= self.next_due {
                    if let Some(l) = self.last.clone() {
                        self.captured += 1;
                        let kf = std::mem::take(&mut self.kf_pending);
                        let fr = Arc::new(self.motion_frame(&l));
                        self.enc.push(fr, kf);
                        let now = Instant::now();
                        self.next_due = if now.saturating_duration_since(self.next_due) < interval { self.next_due + interval } else { now + interval };
                    }
                }
            }
        }
    }

    /// (개발용, `TAILDESK_DEV_MOTION=1`) 마지막 화면 위에 움직이는 잡음 사각형 — 사람이 쓰는 PC 를 건드리지 않고
    /// 연속 움직임에서 인코더 CPU·fps·비트레이트 제어를 재기 위한 것 (잡음이라 목표 비트레이트까지 쓴다).
    /// 캡처한 화면 자체는 바꾸지 않는다.
    fn motion_frame(&mut self, base: &Frame) -> Frame {
        self.motion_t += 1;
        let (w, h) = (base.width, base.height);
        let mut data = base.data.clone();
        let (rw, rh) = ((w / 6).max(2), (h / 4).max(2));
        let x0 = (self.motion_t as usize * (w / 90).max(1)) % w.saturating_sub(rw).max(1);
        let y0 = h / 3;
        let mut r = self.motion_t.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut noise = || {
            r ^= r << 13;
            r ^= r >> 7;
            r ^= r << 17;
            16 + (r % 220) as u8
        };
        for y in y0..(y0 + rh).min(h) {
            for x in x0..(x0 + rw).min(w) {
                let v = noise();
                match base.kind {
                    FrameKind::Bgra => data[(y * w + x) * 4..(y * w + x) * 4 + 4].copy_from_slice(&[v, v, v, 255]),
                    // Y 평면만 (NV12·I420 모두 Y 가 앞)
                    FrameKind::Nv12 | FrameKind::I420 => data[y * w + x] = v,
                }
            }
        }
        Frame { data, width: w, height: h, kind: base.kind }
    }

    fn log_stats(&mut self) {
        if self.stats_at.elapsed() < STATS_EVERY {
            return;
        }
        let secs = self.stats_at.elapsed().as_secs_f64();
        let st = self.enc.stats.lock().map(|g| *g).unwrap_or_default();
        let p = self.stats_prev;
        let n = st.frames - p.frames + st.skipped - p.skipped;
        let avg = if n > 0 { (st.enc_us_total - p.enc_us_total) as f64 / n as f64 / 1000.0 } else { 0.0 };
        tracing::info!(
            "송출 {:.0}s: 캡처 {} ({:.1}fps), 인코딩 출력 {} (키 {}), 건너뜀 {}, 인코딩 평균 {:.1}ms 최대 {:.1}ms, {:.0} kbps (목표 {} kbps·{}fps), 방식 {}, 인코더 {}",
            secs,
            self.captured - self.captured_prev,
            (self.captured - self.captured_prev) as f64 / secs,
            st.frames - p.frames,
            st.keyframes - p.keyframes,
            st.skipped - p.skipped,
            avg,
            st.enc_us_max as f64 / 1000.0,
            (st.bytes - p.bytes) as f64 * 8.0 / 1000.0 / secs,
            self.params.bitrate / 1000,
            self.params.fps,
            if self.dup.is_some() { "DXGI" } else { "GDI" },
            self.media.video_name(),
        );
        if let Ok(mut g) = self.enc.stats.lock() {
            g.enc_us_max = 0;
        }
        self.stats_prev = self.enc.stats.lock().map(|g| *g).unwrap_or_default();
        self.captured_prev = self.captured;
        self.stats_at = Instant::now();
    }

    /// 지금 화면 (스크린샷용). 송출 중이면 마지막 프레임을 갱신해서 씀.
    fn fresh_frame(&mut self) -> Option<Arc<Frame>> {
        if self.streaming {
            // 송출 중: 프레임을 가로채지 않고 마지막 화면을 쓴다
            if let Some(f) = self.dup.as_mut().and_then(|d| d.last_bgra()) {
                return Some(Arc::new(f));
            }
            if let Some(l) = self.last.as_ref().filter(|l| l.kind == FrameKind::Bgra) {
                return Some(l.clone());
            }
        }
        let deadline = Instant::now() + Duration::from_millis(1000);
        loop {
            let fresh = self.dup.as_ref().is_none_or(|d| d.fresh) || self.last.as_ref().is_none_or(|l| l.kind != FrameKind::Bgra);
            let timeout = if fresh { 200 } else { 0 };
            if let Some(f) = self.grab(timeout, false) {
                let a = self.set_last(f);
                if self.streaming {
                    // 이 화면도 송출에 반영
                    self.enc.push(a.clone(), std::mem::take(&mut self.kf_pending));
                }
                return Some(a);
            }
            let still_fresh = self.dup.as_ref().is_some_and(|d| d.fresh);
            if !still_fresh && self.last.as_ref().is_some_and(|l| l.kind == FrameKind::Bgra) {
                return self.last.clone();
            }
            if self.dup.is_none() && self.last.is_none() {
                // DXGI 를 못 쓰는 상황: GDI 한 장
                let d = self.display()?.clone();
                return gdi_grab(&d).ok().map(|f| self.set_last(f));
            }
            if Instant::now() >= deadline {
                // 복제가 첫 화면을 안 줌 → GDI
                let d = self.display()?.clone();
                return gdi_grab(&d).ok().map(|f| self.set_last(f)).or_else(|| self.last.clone().filter(|l| l.kind == FrameKind::Bgra));
            }
        }
    }

    fn screenshot(&mut self, req: u64, display: Option<u32>, scale: f64, format: ImageFormat, quality: u8) {
        let did = display.unwrap_or(self.current);
        let Some(d) = self.displays.get(did as usize).cloned() else {
            let _ = self.events.send(DesktopEvent::Screenshot { req, result: Err(format!("화면 {did} 없음")) });
            return;
        };
        let frame = if did == self.current {
            let f = self.fresh_frame();
            if !self.streaming {
                self.linger_until = Some(Instant::now() + SHOT_LINGER);
            }
            f
        } else {
            // 다른 화면: 일회성
            let mut f = None;
            if let Ok(mut dp) = Dupl::new(&d.name) {
                let t = Instant::now();
                while t.elapsed() < Duration::from_millis(800) {
                    if let Grab::Frame(fr) = dp.grab(200, None) {
                        f = Some(fr);
                        break;
                    }
                }
            }
            f.or_else(|| gdi_grab(&d).ok()).map(Arc::new)
        };
        let Some(frame) = frame else {
            let _ = self.events.send(DesktopEvent::Screenshot { req, result: Err("화면을 캡처하지 못했습니다".into()) });
            return;
        };
        let events = self.events.clone();
        let _ = std::thread::Builder::new().name("shot".into()).spawn(move || {
            let s = if scale.is_finite() { scale.clamp(0.05, 1.0) } else { 1.0 };
            let ow = ((frame.width as f64 * s).round() as usize).max(1);
            let oh = ((frame.height as f64 * s).round() as usize).max(1);
            let kind = match format {
                ImageFormat::Png => ImageKind::Png,
                ImageFormat::Jpeg => ImageKind::Jpeg(quality.clamp(1, 100)),
            };
            let result = encode_image(&frame.data, frame.width, frame.height, frame.width * 4, ow, oh, kind)
                .map(|(data, w, h)| Screenshot {
                    data,
                    format,
                    display: did,
                    width: w,
                    height: h,
                    native_width: frame.width as u32,
                    native_height: frame.height as u32,
                })
                .map_err(|e| e.to_string());
            let _ = events.send(DesktopEvent::Screenshot { req, result });
        });
    }
}
