//! MediaCodec 출력 버퍼 → 코어가 원하는 H.264 액세스 유닛(`DesktopEvent::Frame`).
//!
//! - MediaCodec 은 SPS/PPS 를 `BUFFER_FLAG_CODEC_CONFIG` 버퍼로 **따로** 한 번 내보낸다.
//!   코어·브라우저는 키프레임마다 SPS/PPS 가 앞에 있어야 하므로(새 시청자가 중간에 붙음) 기억해 뒀다가 붙인다.
//!   (`KEY_PREPEND_HEADER_TO_SYNC_FRAMES` 를 지원하는 기기면 이미 붙어 있으니 그대로 둔다)
//! - 안드로이드 AVC 인코더 출력은 Annex-B 지만, 혹시 길이 접두(AVCC) 형식이면 Annex-B 로 바꾼다.
//! - 송출 시작 직후엔 키프레임이 올 때까지 P 프레임을 버린다 (코어 규약: 시작 직후 키프레임 필수).

use taildesk_agent_core::h264::{nal_type, split_annexb};
use taildesk_proto::DesktopEvent;

/// `MediaCodec.BUFFER_FLAG_KEY_FRAME`
pub const FLAG_KEY: i32 = 1;
/// `MediaCodec.BUFFER_FLAG_CODEC_CONFIG`
pub const FLAG_CONFIG: i32 = 2;
/// `MediaCodec.BUFFER_FLAG_END_OF_STREAM`
pub const FLAG_EOS: i32 = 4;

const START: [u8; 4] = [0, 0, 0, 1];

fn has_start_code(d: &[u8]) -> bool {
    d.starts_with(&[0, 0, 1]) || d.starts_with(&[0, 0, 0, 1])
}

/// 4바이트 길이 접두(AVCC) → Annex-B. 형식이 맞지 않으면 None.
fn avcc_to_annexb(d: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(d.len() + 16);
    let mut i = 0usize;
    while i < d.len() {
        let len = u32::from_be_bytes(d.get(i..i + 4)?.try_into().ok()?) as usize;
        i += 4;
        if len == 0 || i + len > d.len() {
            return None;
        }
        out.extend_from_slice(&START);
        out.extend_from_slice(&d[i..i + len]);
        i += len;
    }
    (!out.is_empty()).then_some(out)
}

/// Annex-B 로 맞추기 (이미 Annex-B 면 복사만)
pub fn to_annexb(d: &[u8]) -> Vec<u8> {
    if has_start_code(d) {
        return d.to_vec();
    }
    avcc_to_annexb(d).unwrap_or_else(|| d.to_vec())
}

#[derive(Debug, Default)]
pub struct FrameAssembler {
    /// 마지막 SPS/PPS (Annex-B)
    config: Vec<u8>,
    need_key: bool,
    last_ts: u64,
    pub frames: u64,
    pub keyframes: u64,
    pub bytes: u64,
    pub dropped: u64,
}

impl FrameAssembler {
    pub fn new() -> Self {
        Self { need_key: true, ..Default::default() }
    }

    /// 송출 시작: 키프레임부터 받는다
    pub fn restart(&mut self) {
        self.need_key = true;
    }

    /// 새 인코더 (해상도 변경 등): 이전 SPS/PPS 버리고 키프레임부터
    pub fn reset_config(&mut self) {
        self.config.clear();
        self.need_key = true;
    }

    pub fn has_config(&self) -> bool {
        !self.config.is_empty()
    }

    /// 출력 버퍼 하나. 코어로 보낼 프레임이 되면 Some.
    pub fn push(&mut self, data: &[u8], flags: i32, pts_us: i64, width: u32, height: u32) -> Option<DesktopEvent> {
        if data.is_empty() {
            return None;
        }
        let mut data = to_annexb(data);
        let nals: Vec<u8> = split_annexb(&data).iter().map(|n| nal_type(n)).collect();
        let has_sps = nals.contains(&7);
        let has_idr = nals.contains(&5);
        if flags & FLAG_CONFIG != 0 && !has_idr {
            // SPS/PPS 만 있는 설정 버퍼
            self.config = data;
            return None;
        }
        if has_sps {
            // 키프레임에 붙어 온 SPS/PPS 도 기억 (다음 키프레임용)
            let cfg: Vec<u8> = split_annexb(&data)
                .into_iter()
                .filter(|n| matches!(nal_type(n), 7 | 8))
                .flat_map(|n| START.iter().copied().chain(n.iter().copied()))
                .collect();
            if !cfg.is_empty() {
                self.config = cfg;
            }
        }
        let keyframe = has_idr || (flags & FLAG_KEY != 0 && nals.iter().all(|&t| t != 1));
        if keyframe && !has_sps && !self.config.is_empty() {
            let mut v = Vec::with_capacity(self.config.len() + data.len());
            v.extend_from_slice(&self.config);
            v.extend_from_slice(&data);
            data = v;
        }
        if self.need_key {
            if !keyframe {
                self.dropped += 1;
                return None;
            }
            self.need_key = false;
        }
        let mut ts = pts_us.max(0) as u64;
        if self.frames > 0 && ts <= self.last_ts {
            ts = self.last_ts + 1;
        }
        self.last_ts = ts;
        self.frames += 1;
        if keyframe {
            self.keyframes += 1;
        }
        self.bytes += data.len() as u64;
        Some(DesktopEvent::Frame { data, keyframe, ts_us: ts, width, height })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use taildesk_agent_core::h264::{is_keyframe, resolution};
    use taildesk_media::{EncoderSettings, H264Encoder};

    /// openh264 출력 → MediaCodec 처럼 (설정 버퍼, IDR 만, P 프레임) 으로 나누기
    pub fn split_like_mediacodec(au: &[u8]) -> (Vec<u8>, Vec<u8>) {
        let mut cfg = Vec::new();
        let mut rest = Vec::new();
        for n in split_annexb(au) {
            let dst = if matches!(nal_type(n), 7 | 8) { &mut cfg } else { &mut rest };
            dst.extend_from_slice(&START);
            dst.extend_from_slice(n);
        }
        (cfg, rest)
    }

    fn frame(ev: DesktopEvent) -> (Vec<u8>, bool, u64) {
        match ev {
            DesktopEvent::Frame { data, keyframe, ts_us, .. } => (data, keyframe, ts_us),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn avcc_conversion() {
        let avcc = [0, 0, 0, 2, 0x67, 1, 0, 0, 0, 1, 0x68];
        assert_eq!(to_annexb(&avcc), vec![0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68]);
        // 이미 Annex-B
        let ab = [0, 0, 1, 0x65, 9];
        assert_eq!(to_annexb(&ab), ab.to_vec());
        // 어느 쪽도 아니면 그대로
        let junk = [0, 0, 0, 9, 1];
        assert_eq!(to_annexb(&junk), junk.to_vec());
    }

    #[test]
    fn prepends_config_and_waits_for_key() {
        let (w, h) = (320usize, 240usize);
        let mut enc = H264Encoder::new(EncoderSettings { bitrate: 500_000, fps: 30 });
        let mut img = vec![60u8; w * h * 4];
        let first = enc.encode_bgra(&img, w, h, w * 4, 1.0).unwrap().unwrap();
        assert!(is_keyframe(&first.data));
        // 조금씩 바꿔 가며 P 프레임 하나 얻기 (큰 변화는 장면 전환 IDR 이 될 수 있음)
        let p = (1..10)
            .find_map(|t| {
                img[t * 400..t * 400 + 64].iter_mut().for_each(|p| *p = 200);
                enc.encode_bgra(&img, w, h, w * 4, 1.0).unwrap().filter(|f| !f.keyframe)
            })
            .expect("P 프레임");
        assert!(!is_keyframe(&p.data));

        let (cfg, idr) = split_like_mediacodec(&first.data);
        let mut fa = FrameAssembler::new();
        // 키프레임 전 P 프레임은 버림
        assert!(fa.push(&p.data, 0, 10, 320, 240).is_none());
        assert_eq!(fa.dropped, 1);
        // 설정 버퍼는 프레임 아님
        assert!(fa.push(&cfg, FLAG_CONFIG, 0, 320, 240).is_none());
        assert!(fa.has_config());
        let (d, key, ts) = frame(fa.push(&idr, FLAG_KEY, 1000, 320, 240).unwrap());
        assert!(key);
        assert_eq!(ts, 1000);
        assert_eq!(resolution(&d), Some((320, 240)), "SPS 가 앞에 붙어야 함");
        assert!(d.starts_with(&cfg));
        let (d2, key2, ts2) = frame(fa.push(&p.data, 0, 900, 320, 240).unwrap());
        assert!(!key2);
        assert_eq!(d2, p.data);
        assert_eq!(ts2, 1001, "시각은 줄어들지 않음");
        // 이미 SPS 가 붙은 키프레임은 그대로
        let (d3, key3, _) = frame(fa.push(&first.data, FLAG_KEY, 2000, 320, 240).unwrap());
        assert!(key3);
        assert_eq!(d3, first.data);
        assert_eq!((fa.frames, fa.keyframes), (3, 2));
        // 다시 시작 → 키프레임부터
        fa.restart();
        assert!(fa.push(&p.data, 0, 3000, 320, 240).is_none());
        // 새 인코더 → 설정 잊음
        fa.reset_config();
        assert!(!fa.has_config());
    }

    #[test]
    fn idr_without_flag_and_empty() {
        let mut fa = FrameAssembler::new();
        assert!(fa.push(&[], FLAG_EOS, 0, 1, 1).is_none());
        // 플래그 없이 와도 IDR NAL 이면 키프레임
        let (_, key, _) = frame(fa.push(&[0, 0, 0, 1, 0x65, 0x88, 0x80], 0, 5, 16, 16).unwrap());
        assert!(key);
    }
}
