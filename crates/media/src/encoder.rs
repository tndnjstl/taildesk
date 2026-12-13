//! openh264 래퍼. 화면 공유용 설정(ScreenContentRealTime, Baseline, 비트레이트 제어).

use openh264::encoder::{
    BitRate, Complexity, Encoder, EncoderConfig, FrameRate, FrameType, IntraFramePeriod, Profile, RateControlMode, UsageType,
};
use openh264::formats::YUVSlices;
use openh264::{OpenH264API, Timestamp};

use crate::convert::{bgra_to_i420, even, scale_bgra, scaled_dims};
use crate::MediaError;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EncoderSettings {
    /// bps
    pub bitrate: u32,
    pub fps: u32,
}

impl Default for EncoderSettings {
    fn default() -> Self {
        Self { bitrate: 8_000_000, fps: 30 }
    }
}

/// 인코딩된 액세스 유닛 (Annex-B, 시작코드 포함). 키프레임이면 SPS/PPS 포함.
#[derive(Debug, Clone)]
pub struct EncodedFrame {
    pub data: Vec<u8>,
    pub keyframe: bool,
    pub width: u32,
    pub height: u32,
}

pub struct H264Encoder {
    settings: EncoderSettings,
    enc: Option<Encoder>,
    dims: (usize, usize),
    want_idr: bool,
    clock: std::time::Instant,
    last_ts: u64,
    /// encode_bgra 용 I420 버퍼 (재사용)
    scratch: Vec<u8>,
}

impl H264Encoder {
    pub fn new(settings: EncoderSettings) -> Self {
        Self { settings, enc: None, dims: (0, 0), want_idr: true, clock: std::time::Instant::now(), last_ts: 0, scratch: Vec::new() }
    }

    pub fn settings(&self) -> EncoderSettings {
        self.settings
    }

    /// 설정 변경 → 다음 프레임에서 인코더 재생성(IDR 로 시작).
    pub fn set_settings(&mut self, s: EncoderSettings) {
        if s != self.settings {
            self.settings = s;
            self.enc = None;
            self.want_idr = true;
        }
    }

    /// 다음 출력 프레임을 IDR 로. (인코더가 프레임을 건너뛰어도 IDR 이 나올 때까지 유지)
    pub fn request_keyframe(&mut self) {
        self.want_idr = true;
    }

    fn make(&self, w: usize, h: usize) -> Result<Encoder, MediaError> {
        let fps = self.settings.fps.clamp(1, 120);
        let cfg = EncoderConfig::new()
            .bitrate(BitRate::from_bps(self.settings.bitrate.clamp(100_000, 100_000_000)))
            .max_frame_rate(FrameRate::from_hz(fps as f32))
            .usage_type(UsageType::ScreenContentRealTime)
            .rate_control_mode(RateControlMode::Bitrate)
            .profile(Profile::Baseline)
            .complexity(Complexity::Low)
            .skip_frames(true)
            .adaptive_quantization(false)
            .background_detection(false)
            // 크기 제한 슬라이스(≈RTP 패킷 1개) → openh264 가 슬라이스를 여러 스레드로 인코딩 (1080p 약 20% 빠름),
            // 패킷 손실 시 피해도 슬라이스 하나로 줄어든다.
            .max_slice_len(1100)
            .num_threads(0)
            .intra_frame_period(IntraFramePeriod::from_num_frames(0));
        let _ = (w, h);
        Encoder::with_api_config(OpenH264API::from_source(), cfg).map_err(|e| MediaError::H264(e.to_string()))
    }

    /// I420(촘촘한 Y,U,V) 한 장 인코딩. 건너뛴 프레임이면 None.
    pub fn encode_i420(&mut self, yuv: Vec<u8>, width: usize, height: usize) -> Result<Option<EncodedFrame>, MediaError> {
        self.encode_i420_ref(&yuv, width, height)
    }

    /// I420 를 빌려서 인코딩 (복사 없음). 버퍼를 재사용하는 캡처 루프용.
    pub fn encode_i420_ref(&mut self, yuv: &[u8], width: usize, height: usize) -> Result<Option<EncodedFrame>, MediaError> {
        if width % 2 != 0 || height % 2 != 0 || yuv.len() != width * height * 3 / 2 {
            return Err(MediaError::BadSize(format!("i420 {width}x{height} len {}", yuv.len())));
        }
        if self.enc.is_none() || self.dims != (width, height) {
            self.enc = Some(self.make(width, height)?);
            self.dims = (width, height);
            self.want_idr = true;
        }
        let enc = self.enc.as_mut().expect("encoder");
        if self.want_idr {
            enc.force_intra_frame();
        }
        let (yp, uv) = yuv.split_at(width * height);
        let (up, vp) = uv.split_at(width * height / 4);
        let src = YUVSlices::new((yp, up, vp), (width, height), (width, width / 2, width / 2));
        // 레이트 제어용 시각: 실제 경과 시간, 단 프레임마다 최소 1/fps 씩 증가
        let step = 1000 / self.settings.fps.clamp(1, 120) as u64;
        let ts = (self.clock.elapsed().as_millis() as u64).max(self.last_ts + step);
        self.last_ts = ts;
        let bs = enc.encode_at(&src, Timestamp::from_millis(ts)).map_err(|e| MediaError::H264(e.to_string()))?;
        let ft = bs.frame_type();
        if std::env::var_os("TAILDESK_MEDIA_DEBUG").is_some() {
            eprintln!("[media] {width}x{height} ts={ts} type={ft:?}");
        }
        let out = match ft {
            FrameType::Skip | FrameType::Invalid => None,
            _ => {
                let data = bs.to_vec();
                if data.is_empty() {
                    None
                } else {
                    // 디코더가 새로 시작할 수 있는 건 IDR 뿐
                    let keyframe = ft == FrameType::IDR;
                    Some(EncodedFrame { data, keyframe, width: width as u32, height: height as u32 })
                }
            }
        };
        if let Some(f) = &out {
            if f.keyframe {
                self.want_idr = false;
            }
        }
        Ok(out)
    }

    /// BGRA 한 장 인코딩. `scale`(0.05~1.0)만큼 줄여서 인코딩한다.
    pub fn encode_bgra(&mut self, bgra: &[u8], width: usize, height: usize, stride: usize, scale: f64) -> Result<Option<EncodedFrame>, MediaError> {
        let (w, h) = scaled_dims(width, height, scale);
        let mut yuv = std::mem::take(&mut self.scratch);
        yuv.resize(w * h * 3 / 2, 0);
        if w == even(width) && h == even(height) {
            // 크기 그대로(홀수면 마지막 1픽셀 잘라냄)
            bgra_to_i420(bgra, w, h, stride, &mut yuv)?;
        } else {
            let small = scale_bgra(bgra, width, height, stride, w, h)?;
            bgra_to_i420(&small, w, h, w * 4, &mut yuv)?;
        }
        let r = self.encode_i420_ref(&yuv, w, h);
        self.scratch = yuv;
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 고정 배경 + t 에 따라 움직이는 작은 사각형 (실제 화면처럼 일부만 바뀜)
    fn frame(w: usize, h: usize, t: u8) -> Vec<u8> {
        let mut v = vec![0u8; w * h * 4];
        for (i, p) in v.chunks_exact_mut(4).enumerate() {
            let x = (i % w) as u8;
            let y = (i / w) as u8;
            p.copy_from_slice(&[x, y, 255 - x, 255]);
        }
        let ox = (t as usize * 3) % (w - 20);
        for y in 10..26 {
            for x in ox..ox + 16 {
                v[(y * w + x) * 4..(y * w + x) * 4 + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
        v
    }

    #[test]
    fn encodes_idr_then_p() {
        let mut e = H264Encoder::new(EncoderSettings { bitrate: 2_000_000, fps: 30 });
        let (w, h) = (320, 240);
        let f0 = e.encode_bgra(&frame(w, h, 0), w, h, w * 4, 1.0).unwrap().expect("first frame");
        assert!(f0.keyframe);
        assert_eq!(&f0.data[..4], &[0, 0, 0, 1]);
        // SPS(7) 포함
        assert!(f0.data.windows(5).any(|s| s[..4] == [0, 0, 0, 1] && s[4] & 0x1f == 7));
        let mut got_p = false;
        for t in 1..5 {
            if let Some(f) = e.encode_bgra(&frame(w, h, t), w, h, w * 4, 1.0).unwrap() {
                if !f.keyframe {
                    got_p = true;
                }
            }
        }
        assert!(got_p);
        e.request_keyframe();
        let mut idr = false;
        for t in 0..5 {
            if let Some(f) = e.encode_bgra(&frame(w, h, 99 + t), w, h, w * 4, 1.0).unwrap() {
                if f.keyframe {
                    idr = true;
                    break;
                }
            }
        }
        assert!(idr);
        // 축소 + 홀수 크기
        let f = e.encode_bgra(&frame(321, 241, 3), 321, 241, 321 * 4, 0.5).unwrap().unwrap();
        assert_eq!((f.width, f.height), (160, 120));
        assert!(f.keyframe, "크기가 바뀌면 IDR");
    }
}
