//! (media 추가) 원격 소리: Opus 인코더/디코더(libopus), 캡처 PCM → 20ms 패킷 박자 맞추기, 레벨 측정.
//!
//! 형식은 고정: **48kHz, 스테레오, 20ms(960 샘플) 프레임**. 플랫폼은 캡처한 PCM(f32)을 [`AudioPacer`] 에 넣고,
//! 10ms 남짓마다 [`AudioPacer::drain`] 해서 나온 패킷을 `DesktopEvent::Audio` 로 보낸다.
//!
//! 캡처 장치는 소리가 없으면 데이터를 아예 안 주기도 한다(윈도우 WASAPI 루프백). 그러면 패킷이 끊겨
//! 브라우저 지터 버퍼가 흔들리므로, 데이터가 60ms 넘게 안 오면 벽시계 박자에 맞춰 **무음 패킷**을 채운다.

use std::os::raw::c_int;
use std::time::{Duration, Instant};

use taildesk_opus_sys as ffi;

use crate::MediaError;

/// 표본화율
pub const SAMPLE_RATE: u32 = 48_000;
/// 채널 수
pub const CHANNELS: usize = 2;
/// 프레임 하나의 샘플 수 (채널당, 20ms)
pub const FRAME_SAMPLES: usize = 960;
/// 프레임 길이
pub const FRAME: Duration = Duration::from_millis(20);
/// 기본 Opus 비트레이트 (스테레오 음악·영상 소리에 충분)
pub const DEFAULT_BITRATE: u32 = 96_000;
/// 데이터가 이만큼 안 오면 장치가 조용한 것으로 보고 무음 패킷을 채운다
const SILENCE_AFTER: Duration = Duration::from_millis(60);
/// 버퍼에 이보다 많이 쌓이면(지연) 오래된 것을 버린다
const MAX_BUFFERED: usize = FRAME_SAMPLES * CHANNELS * 10;

fn opus_err(code: c_int) -> String {
    unsafe {
        let p = ffi::opus_strerror(code);
        if p.is_null() {
            format!("오류 {code}")
        } else {
            std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned()
        }
    }
}

/// libopus 버전 문자열 ("libopus 1.5.2")
pub fn opus_version() -> String {
    unsafe { std::ffi::CStr::from_ptr(ffi::opus_get_version_string()).to_string_lossy().into_owned() }
}

/// Opus 인코더 (48kHz 스테레오, 20ms 프레임).
pub struct OpusEncoder {
    st: *mut ffi::OpusEncoder,
    out: Vec<u8>,
}

// libopus 상태는 한 번에 한 스레드만 쓰면 안전하다 (&mut self 로만 접근)
unsafe impl Send for OpusEncoder {}

impl OpusEncoder {
    pub fn new(bitrate: u32) -> Result<Self, MediaError> {
        let mut err = 0;
        let st = unsafe { ffi::opus_encoder_create(SAMPLE_RATE as i32, CHANNELS as c_int, ffi::OPUS_APPLICATION_AUDIO, &mut err) };
        if st.is_null() || err != ffi::OPUS_OK {
            return Err(MediaError::Opus(opus_err(err)));
        }
        let e = Self { st, out: vec![0u8; 4000] };
        unsafe {
            ffi::opus_encoder_ctl(st, ffi::OPUS_SET_BITRATE_REQUEST, bitrate.clamp(16_000, 256_000) as i32);
            ffi::opus_encoder_ctl(st, ffi::OPUS_SET_COMPLEXITY_REQUEST, 8 as c_int);
            ffi::opus_encoder_ctl(st, ffi::OPUS_SET_SIGNAL_REQUEST, ffi::OPUS_SIGNAL_MUSIC);
            // 손실에 대비한 대역 내 FEC (SILK/혼합 모드에서만 효과) + 예상 손실 5%
            ffi::opus_encoder_ctl(st, ffi::OPUS_SET_INBAND_FEC_REQUEST, 1 as c_int);
            ffi::opus_encoder_ctl(st, ffi::OPUS_SET_PACKET_LOSS_PERC_REQUEST, 5 as c_int);
        }
        Ok(e)
    }

    /// 프레임 하나(교차 스테레오 960×2 샘플) → Opus 패킷
    pub fn encode(&mut self, pcm: &[f32]) -> Result<Vec<u8>, MediaError> {
        if pcm.len() != FRAME_SAMPLES * CHANNELS {
            return Err(MediaError::BadSize(format!("pcm {} 샘플 (기대 {})", pcm.len(), FRAME_SAMPLES * CHANNELS)));
        }
        let n = unsafe { ffi::opus_encode_float(self.st, pcm.as_ptr(), FRAME_SAMPLES as c_int, self.out.as_mut_ptr(), self.out.len() as i32) };
        if n < 0 {
            return Err(MediaError::Opus(opus_err(n)));
        }
        Ok(self.out[..n as usize].to_vec())
    }
}

impl Drop for OpusEncoder {
    fn drop(&mut self) {
        unsafe { ffi::opus_encoder_destroy(self.st) };
    }
}

/// Opus 디코더 (시험 클라이언트가 받은 소리의 레벨을 재는 용도).
pub struct OpusDecoder {
    st: *mut ffi::OpusDecoder,
    pcm: Vec<f32>,
}

unsafe impl Send for OpusDecoder {}

impl OpusDecoder {
    pub fn new() -> Result<Self, MediaError> {
        let mut err = 0;
        let st = unsafe { ffi::opus_decoder_create(SAMPLE_RATE as i32, CHANNELS as c_int, &mut err) };
        if st.is_null() || err != ffi::OPUS_OK {
            return Err(MediaError::Opus(opus_err(err)));
        }
        Ok(Self { st, pcm: vec![0f32; 5760 * CHANNELS] })
    }

    /// 패킷 → 교차 스테레오 PCM (빌림)
    pub fn decode(&mut self, packet: &[u8]) -> Result<&[f32], MediaError> {
        let n = unsafe { ffi::opus_decode_float(self.st, packet.as_ptr(), packet.len() as i32, self.pcm.as_mut_ptr(), 5760, 0) };
        if n < 0 {
            return Err(MediaError::Opus(opus_err(n)));
        }
        Ok(&self.pcm[..n as usize * CHANNELS])
    }
}

impl Drop for OpusDecoder {
    fn drop(&mut self) {
        unsafe { ffi::opus_decoder_destroy(self.st) };
    }
}

/// 샘플들의 (최대 절댓값, RMS)
pub fn level(pcm: &[f32]) -> (f32, f32) {
    if pcm.is_empty() {
        return (0.0, 0.0);
    }
    let mut peak = 0f32;
    let mut sum = 0f64;
    for &s in pcm {
        peak = peak.max(s.abs());
        sum += (s as f64) * (s as f64);
    }
    (peak, (sum / pcm.len() as f64).sqrt() as f32)
}

/// 선형 크기 → dBFS (0 이면 -120)
pub fn dbfs(v: f32) -> f32 {
    if v <= 1e-6 {
        -120.0
    } else {
        20.0 * v.log10()
    }
}

/// 인코딩된 소리 패킷
#[derive(Debug, Clone)]
pub struct AudioPacket {
    pub data: Vec<u8>,
    /// 채널당 샘플 수 (960)
    pub samples: u32,
    /// 이 패킷 원본의 최대 절댓값 (0~1)
    pub peak: f32,
    /// 무음을 채운 패킷인가
    pub filler: bool,
}

/// 누적 통계 (로그용)
#[derive(Debug, Clone, Copy, Default)]
pub struct AudioStats {
    pub packets: u64,
    pub filler_packets: u64,
    pub bytes: u64,
    /// 받은 PCM 샘플 수 (채널당)
    pub samples_in: u64,
    /// 너무 밀려 버린 샘플 수 (채널당)
    pub dropped: u64,
    /// 최근 최대 레벨 (0~1, [`AudioPacer::take_peak`] 로 비움)
    pub peak: f32,
}

/// 캡처 PCM 을 받아 20ms Opus 패킷으로 만든다 (무음 채우기·지연 제한 포함).
pub struct AudioPacer {
    enc: OpusEncoder,
    /// 아직 인코딩 안 한 교차 스테레오 샘플
    buf: Vec<f32>,
    /// 박자 기준 시각 (첫 drain) — 이 뒤로 보낸 프레임 수와 비교
    epoch: Option<Instant>,
    sent: u64,
    last_data: Option<Instant>,
    pub stats: AudioStats,
}

impl AudioPacer {
    pub fn new(bitrate: u32) -> Result<Self, MediaError> {
        Ok(Self { enc: OpusEncoder::new(bitrate)?, buf: Vec::with_capacity(MAX_BUFFERED), epoch: None, sent: 0, last_data: None, stats: AudioStats::default() })
    }

    /// 박자·버퍼 초기화 (소리 다시 켤 때)
    pub fn reset(&mut self) {
        self.buf.clear();
        self.epoch = None;
        self.sent = 0;
        self.last_data = None;
    }

    fn note_input(&mut self, frames: usize, now: Instant) {
        self.stats.samples_in += frames as u64;
        if frames > 0 {
            self.last_data = Some(now);
        }
        if self.buf.len() > MAX_BUFFERED {
            let drop = self.buf.len() - FRAME_SAMPLES * CHANNELS * 2;
            let drop = drop - drop % CHANNELS;
            self.buf.drain(..drop);
            self.stats.dropped += (drop / CHANNELS) as u64;
        }
    }

    /// 교차 PCM (채널 수 아무거나: 1 이면 양쪽에 복사, 3 이상이면 앞 두 채널)
    pub fn push_interleaved(&mut self, pcm: &[f32], channels: usize, now: Instant) {
        let ch = channels.max(1);
        let frames = pcm.len() / ch;
        match ch {
            2 => self.buf.extend_from_slice(&pcm[..frames * 2]),
            1 => {
                for &s in &pcm[..frames] {
                    self.buf.push(s);
                    self.buf.push(s);
                }
            }
            _ => {
                for f in pcm.chunks_exact(ch) {
                    self.buf.push(f[0]);
                    self.buf.push(f[1]);
                }
            }
        }
        self.note_input(frames, now);
    }

    /// 평면 PCM (채널별 배열). 1채널이면 양쪽에 복사.
    pub fn push_planar(&mut self, chans: &[&[f32]], now: Instant) {
        let Some(l) = chans.first() else { return };
        let r = chans.get(1).copied().unwrap_or(l);
        let n = l.len().min(r.len());
        for i in 0..n {
            self.buf.push(l[i]);
            self.buf.push(r[i]);
        }
        self.note_input(n, now);
    }

    /// 16비트 정수 교차 PCM
    pub fn push_i16(&mut self, pcm: &[i16], channels: usize, now: Instant) {
        let f: Vec<f32> = pcm.iter().map(|&s| s as f32 / 32768.0).collect();
        self.push_interleaved(&f, channels, now);
    }

    fn encode_one(&mut self, filler: bool) -> Result<AudioPacket, MediaError> {
        let n = FRAME_SAMPLES * CHANNELS;
        if self.buf.len() < n {
            self.buf.resize(n, 0.0);
        }
        let (peak, _) = level(&self.buf[..n]);
        let data = self.enc.encode(&self.buf[..n])?;
        self.buf.drain(..n);
        self.sent += 1;
        self.stats.packets += 1;
        self.stats.bytes += data.len() as u64;
        if filler {
            self.stats.filler_packets += 1;
        }
        self.stats.peak = self.stats.peak.max(peak);
        Ok(AudioPacket { data, samples: FRAME_SAMPLES as u32, peak, filler })
    }

    /// 쌓인 소리를 패킷으로. 장치가 조용하면(데이터 60ms+ 없음) 벽시계에 맞춰 무음 패킷을 채운다.
    pub fn drain(&mut self, now: Instant) -> Result<Vec<AudioPacket>, MediaError> {
        let epoch = *self.epoch.get_or_insert(now);
        let mut out = Vec::new();
        while self.buf.len() >= FRAME_SAMPLES * CHANNELS {
            out.push(self.encode_one(false)?);
        }
        // 지금까지 보냈어야 할 프레임 수
        let due = (now.saturating_duration_since(epoch).as_micros() / FRAME.as_micros()) as u64;
        let idle = self.last_data.is_none_or(|t| now.saturating_duration_since(t) >= SILENCE_AFTER);
        if idle {
            // 무음 채우기 (남은 조각은 앞부분으로 쓰고 나머지를 0 으로)
            while self.sent + 1 < due {
                out.push(self.encode_one(true)?);
            }
        } else if self.sent + 10 < due {
            // 장치 시계가 벽시계보다 느림 → 박자 기준을 옮긴다 (무음을 끼워 넣지 않음)
            self.epoch = Some(now - FRAME * self.sent as u32);
        }
        if self.sent > due + 10 {
            // 장치 시계가 더 빠름 → 기준을 앞으로
            self.epoch = Some(now.checked_sub(FRAME * self.sent as u32).unwrap_or(epoch));
        }
        Ok(out)
    }

    /// 최근 최대 레벨을 꺼내고 비운다
    pub fn take_peak(&mut self) -> f32 {
        std::mem::take(&mut self.stats.peak)
    }
}

/// 시험용 사인파 (교차 스테레오), `phase` 는 이어 쓰기용 표본 번호
pub fn sine(freq: f32, amp: f32, frames: usize, phase: &mut u64) -> Vec<f32> {
    let mut v = Vec::with_capacity(frames * CHANNELS);
    for _ in 0..frames {
        let t = *phase as f32 / SAMPLE_RATE as f32;
        let s = (t * freq * std::f32::consts::TAU).sin() * amp;
        v.push(s);
        v.push(s);
        *phase += 1;
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pacer_encodes_and_fills_silence() {
        let mut p = AudioPacer::new(DEFAULT_BITRATE).unwrap();
        let mut dec = OpusDecoder::new().unwrap();
        let t0 = Instant::now();
        let mut phase = 0;
        // 10ms 씩 200ms 분량 → 패킷 10개
        let mut pkts = Vec::new();
        for i in 0..20 {
            let now = t0 + Duration::from_millis(i * 10);
            p.push_interleaved(&sine(440.0, 0.5, 480, &mut phase), 2, now);
            pkts.extend(p.drain(now).unwrap());
        }
        assert_eq!(pkts.len(), 10);
        assert!(pkts.iter().all(|k| !k.filler && k.samples == 960));
        let mut rms = 0.0;
        for k in &pkts {
            rms = level(dec.decode(&k.data).unwrap()).1;
        }
        assert!(rms > 0.2, "디코드한 소리가 너무 작음 {rms}");
        // 장치가 조용해짐 (데이터 없음) → 벽시계대로 무음 패킷
        let mut filler = 0;
        for i in 20..60 {
            let now = t0 + Duration::from_millis(i * 10);
            for k in p.drain(now).unwrap() {
                assert!(k.filler);
                assert!(k.peak == 0.0);
                filler += 1;
            }
        }
        assert!((17..=20).contains(&filler), "무음 패킷 {filler}");
        // 다시 소리
        let now = t0 + Duration::from_millis(600);
        p.push_mono_like(&mut phase, now);
        let got = p.drain(now).unwrap();
        assert_eq!(got.len(), 1);
        assert!(!got[0].filler && got[0].peak > 0.4);
        // 모노 입력·평면 입력
        let mono: Vec<f32> = vec![0.25; 960];
        p.push_interleaved(&mono, 1, now);
        let k = p.drain(now).unwrap();
        assert_eq!(k.len(), 1);
        assert!((k[0].peak - 0.25).abs() < 1e-6);
        let l = vec![0.1f32; 960];
        p.push_planar(&[&l], now);
        assert_eq!(p.drain(now).unwrap().len(), 1);
    }

    impl AudioPacer {
        fn push_mono_like(&mut self, phase: &mut u64, now: Instant) {
            let s = sine(1000.0, 0.5, 960, phase);
            self.push_interleaved(&s, 2, now);
        }
    }

    #[test]
    fn levels() {
        assert_eq!(level(&[]), (0.0, 0.0));
        let (p, r) = level(&[0.5, -0.5]);
        assert!((p - 0.5).abs() < 1e-6 && (r - 0.5).abs() < 1e-6);
        assert!((dbfs(1.0)).abs() < 1e-6);
        assert_eq!(dbfs(0.0), -120.0);
        assert!(opus_version().contains("1.5"));
    }
}
