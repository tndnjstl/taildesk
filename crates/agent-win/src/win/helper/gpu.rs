//! GPU 색변환·축소: D3D11 Video Processor 로 BGRA → NV12 (BT.601 제한범위, media 의 CPU 변환과 같은 해석),
//! NV12 만 CPU 로 읽어와 I420 으로 풀어 인코더에 넘긴다.
//!
//! CPU 경로(BGRA 8MB 읽기 + 색변환 ~8ms + 축소 ~13ms) 대신 GPU 에서 처리하고 1080p 기준 3MB 만 읽는다.
//! 어떤 단계든 실패하면 호출자가 CPU 경로로 돌아간다.

use anyhow::{anyhow, Context};
use windows::core::Interface;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, ID3D11VideoContext, ID3D11VideoContext1, ID3D11VideoDevice,
    ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView,
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ,
    D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
    D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_COLOR_SPACE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
    D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601, DXGI_FORMAT, DXGI_FORMAT_NV12,
    DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};

pub struct GpuConv {
    vctx: ID3D11VideoContext,
    vp: ID3D11VideoProcessor,
    /// 마지막 바탕화면 사본 (BGRA, GPU). 스크린샷·재인코딩 때 다시 읽을 수 있다.
    pub src: ID3D11Texture2D,
    in_view: ID3D11VideoProcessorInputView,
    out_view: ID3D11VideoProcessorOutputView,
    nv12: ID3D11Texture2D,
    staging: ID3D11Texture2D,
    pub src_dims: (u32, u32),
    pub dst_dims: (u32, u32),
    _en: ID3D11VideoProcessorEnumerator,
}

fn tex(device: &ID3D11Device, w: u32, h: u32, fmt: DXGI_FORMAT, staging: bool, bind: u32) -> anyhow::Result<ID3D11Texture2D> {
    let d = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: fmt,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: if staging { D3D11_USAGE_STAGING } else { D3D11_USAGE_DEFAULT },
        BindFlags: bind,
        CPUAccessFlags: if staging { D3D11_CPU_ACCESS_READ.0 as u32 } else { 0 },
        MiscFlags: 0,
    };
    let mut t = None;
    unsafe { device.CreateTexture2D(&d, None, Some(&mut t))? };
    t.ok_or_else(|| anyhow!("텍스처 생성 실패"))
}

impl GpuConv {
    /// src: 바탕화면 크기·형식, dst: 인코딩 크기(짝수)
    pub fn new(device: &ID3D11Device, ctx: &ID3D11DeviceContext, src_fmt: DXGI_FORMAT, sw: u32, sh: u32, dw: u32, dh: u32) -> anyhow::Result<GpuConv> {
        unsafe {
            let vdev: ID3D11VideoDevice = device.cast().context("ID3D11VideoDevice")?;
            let vctx: ID3D11VideoContext = ctx.cast().context("ID3D11VideoContext")?;
            let rate = DXGI_RATIONAL { Numerator: 30, Denominator: 1 };
            let cd = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: rate,
                InputWidth: sw,
                InputHeight: sh,
                OutputFrameRate: rate,
                OutputWidth: dw,
                OutputHeight: dh,
                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
            };
            let en = vdev.CreateVideoProcessorEnumerator(&cd).context("CreateVideoProcessorEnumerator")?;
            let caps = en.CheckVideoProcessorFormat(DXGI_FORMAT_NV12).context("NV12 확인")?;
            if caps & 2 == 0 {
                // D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_OUTPUT
                anyhow::bail!("NV12 출력 미지원");
            }
            let vp = vdev.CreateVideoProcessor(&en, 0).context("CreateVideoProcessor")?;
            let src = tex(device, sw, sh, src_fmt, false, (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32)?;
            let nv12 = tex(device, dw, dh, DXGI_FORMAT_NV12, false, D3D11_BIND_RENDER_TARGET.0 as u32)?;
            let staging = tex(device, dw, dh, DXGI_FORMAT_NV12, true, 0)?;
            let ivd = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 } },
            };
            let mut iv = None;
            vdev.CreateVideoProcessorInputView(&src, &en, &ivd, Some(&mut iv)).context("입력 뷰")?;
            let ovd = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
            };
            let mut ov = None;
            vdev.CreateVideoProcessorOutputView(&nv12, &en, &ovd, Some(&mut ov)).context("출력 뷰")?;
            // 색공간: 입력 RGB 전체범위 → 출력 YCbCr BT.601 제한범위 (media::convert 와 같은 해석)
            if let Ok(v1) = vctx.cast::<ID3D11VideoContext1>() {
                v1.VideoProcessorSetStreamColorSpace1(&vp, 0, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
                v1.VideoProcessorSetOutputColorSpace1(&vp, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601);
            } else {
                // 비트필드: Usage:1 RGB_Range:1 YCbCr_Matrix:1 xvYCC:1 Nominal_Range:2
                vctx.VideoProcessorSetStreamColorSpace(&vp, 0, &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 });
                vctx.VideoProcessorSetOutputColorSpace(&vp, &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 1 << 4 });
            }
            vctx.VideoProcessorSetStreamFrameFormat(&vp, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            vctx.VideoProcessorSetStreamAutoProcessingMode(&vp, 0, false);
            let srect = RECT { left: 0, top: 0, right: sw as i32, bottom: sh as i32 };
            let drect = RECT { left: 0, top: 0, right: dw as i32, bottom: dh as i32 };
            vctx.VideoProcessorSetStreamSourceRect(&vp, 0, true, Some(&srect));
            vctx.VideoProcessorSetStreamDestRect(&vp, 0, true, Some(&drect));
            vctx.VideoProcessorSetOutputTargetRect(&vp, true, Some(&drect));
            Ok(GpuConv {
                vctx,
                vp,
                src,
                in_view: iv.ok_or_else(|| anyhow!("입력 뷰 없음"))?,
                out_view: ov.ok_or_else(|| anyhow!("출력 뷰 없음"))?,
                nv12,
                staging,
                src_dims: (sw, sh),
                dst_dims: (dw, dh),
                _en: en,
            })
        }
    }

    /// `src`(바탕화면 사본)를 변환해 I420 (Y, U, V 촘촘하게) 으로 돌려준다.
    pub fn convert(&self, ctx: &ID3D11DeviceContext, reuse: Option<Vec<u8>>) -> anyhow::Result<Vec<u8>> {
        unsafe {
            let stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: std::mem::ManuallyDrop::new(Some(self.in_view.clone())),
                ..Default::default()
            };
            let streams = [stream];
            let r = self.vctx.VideoProcessorBlt(&self.vp, &self.out_view, 0, &streams);
            // ManuallyDrop 안의 참조를 놓아준다
            let [mut s] = streams;
            std::mem::ManuallyDrop::drop(&mut s.pInputSurface);
            r.context("VideoProcessorBlt")?;
            ctx.CopyResource(&self.staging, &self.nv12);
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            ctx.Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut m)).context("NV12 Map")?;
            let (w, h) = (self.dst_dims.0 as usize, self.dst_dims.1 as usize);
            let pitch = m.RowPitch as usize;
            let base = m.pData as *const u8;
            let mut out = reuse.unwrap_or_default();
            out.resize(w * h * 3 / 2, 0);
            let (yp, uv) = out.split_at_mut(w * h);
            let (up, vp) = uv.split_at_mut(w * h / 4);
            for y in 0..h {
                std::ptr::copy_nonoverlapping(base.add(y * pitch), yp.as_mut_ptr().add(y * w), w);
            }
            let uvbase = base.add(pitch * h);
            let cw = w / 2;
            for y in 0..h / 2 {
                let row = std::slice::from_raw_parts(uvbase.add(y * pitch), w);
                let ur = &mut up[y * cw..(y + 1) * cw];
                let vr = &mut vp[y * cw..(y + 1) * cw];
                for x in 0..cw {
                    ur[x] = row[x * 2];
                    vr[x] = row[x * 2 + 1];
                }
            }
            ctx.Unmap(&self.staging, 0);
            Ok(out)
        }
    }
}
