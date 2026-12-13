//! (media 추가) 영상 인코더 공통 인터페이스.
//!
//! 구현: [`crate::H264Encoder`](openh264, 소프트웨어 — 어디서나 되는 대체 경로),
//! 맥 `agent-mac::vt`(VideoToolbox), 윈도우 `agent-win::helper::mf`(Media Foundation 하드웨어 MFT).
//! 출력은 모두 Annex-B 액세스 유닛(키프레임이면 SPS/PPS 포함), 브라우저가 디코딩할 수 있는 Baseline 계열, B프레임 없음.
//!
//! 규칙:
//! - [`VideoEncoder::set_rate`] 는 **키프레임 없이** 비트레이트·fps 만 바꾼다 (자동 화질이 초당 최대 1번 부른다).
//! - [`VideoEncoder::request_keyframe`] 뒤 처음 나오는 출력은 IDR.
//! - 하드웨어 인코더는 출력이 늦게 나올 수 있어 `encode` 가 0개 이상 프레임을 돌려준다 (순서대로 모두 보내야 함).

use crate::{EncodedFrame, EncoderSettings, MediaError};

/// 인코더 입력 한 장 (크기는 짝수).
#[derive(Debug, Clone, Copy)]
pub enum Picture<'a> {
    /// 촘촘한 I420 (Y, U, V)
    I420 { data: &'a [u8], width: usize, height: usize },
    /// NV12 (Y 평면 + CbCr 교차 평면), 행 간격 지정
    Nv12 { y: &'a [u8], y_stride: usize, uv: &'a [u8], uv_stride: usize, width: usize, height: usize },
}

impl Picture<'_> {
    pub fn dims(&self) -> (usize, usize) {
        match *self {
            Picture::I420 { width, height, .. } | Picture::Nv12 { width, height, .. } => (width, height),
        }
    }

    /// 촘촘한 NV12 한 덩어리(Y 다음 UV)에서
    pub fn nv12_packed(data: &[u8], width: usize, height: usize) -> Picture<'_> {
        let (y, uv) = data.split_at((width * height).min(data.len()));
        Picture::Nv12 { y, y_stride: width, uv, uv_stride: width, width, height }
    }
}

/// 영상 인코더.
pub trait VideoEncoder: Send {
    /// 로그·`/api/info` 에 보일 이름 ("openh264", "VideoToolbox", MFT 이름 …)
    fn name(&self) -> String;
    /// 하드웨어 인코더인가
    fn hardware(&self) -> bool;
    fn settings(&self) -> EncoderSettings;
    /// 비트레이트·fps 실시간 변경 (키프레임 없이)
    fn set_rate(&mut self, s: EncoderSettings);
    /// 다음 출력을 IDR 로
    fn request_keyframe(&mut self);
    /// 한 장 인코딩. 크기가 바뀌면 내부에서 다시 만들고 IDR 로 시작한다.
    fn encode(&mut self, pic: &Picture<'_>) -> Result<Vec<EncodedFrame>, MediaError>;
}

impl VideoEncoder for crate::H264Encoder {
    fn name(&self) -> String {
        "openh264".into()
    }
    fn hardware(&self) -> bool {
        false
    }
    fn settings(&self) -> EncoderSettings {
        crate::H264Encoder::settings(self)
    }
    fn set_rate(&mut self, s: EncoderSettings) {
        self.set_settings(s);
    }
    fn request_keyframe(&mut self) {
        crate::H264Encoder::request_keyframe(self);
    }
    fn encode(&mut self, pic: &Picture<'_>) -> Result<Vec<EncodedFrame>, MediaError> {
        let r = match *pic {
            Picture::I420 { data, width, height } => self.encode_i420_ref(data, width, height)?,
            Picture::Nv12 { y, y_stride, uv, uv_stride, width, height } => self.encode_nv12(y, y_stride, uv, uv_stride, width, height)?,
        };
        Ok(r.into_iter().collect())
    }
}
