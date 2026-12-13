//! (media) 원격 소리: WASAPI 루프백 (기본 출력 장치에서 나가는 소리) → 20ms Opus 패킷 → `DesktopEvent::Audio`.
//!
//! - 시청자 중 누구라도 소리를 켰을 때만(`SetAudio{on:true}`) 장치를 연다. 끄면 바로 닫는다.
//! - 공유 모드 + `LOOPBACK | AUTOCONVERTPCM | SRC_DEFAULT_QUALITY` 로 48kHz float 스테레오를 받는다
//!   (엔진이 변환). 안 되면 장치 믹스 형식으로 받아 직접 바꾼다 (float/16비트/24·32비트, 채널·표본율).
//! - 10ms 마다 읽는다. 아무 소리도 안 날 때 루프백은 패킷을 주지 않으므로 무음은 [`AudioPacer`] 가 벽시계로 채운다.
//! - 장치가 사라지거나(AUDCLNT_E_DEVICE_INVALIDATED) 기본 출력 장치가 바뀌면 다시 연다.

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use taildesk_media::audio::{AudioPacer, DEFAULT_BITRATE, SAMPLE_RATE};
use taildesk_proto::DesktopEvent;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
    WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
};
use windows::Win32::Media::Multimedia::WAVE_FORMAT_IEEE_FLOAT;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL, STGM_READ};

use super::{EventTx, MediaState};
use crate::win::util::mono_us;

pub enum AudioCmd {
    On(bool),
    Quit,
}

/// 소리 스레드 시작
pub fn spawn(events: EventTx, media: MediaState, rx: Receiver<AudioCmd>) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new().name("audio".into()).spawn(move || audio_loop(events, media, rx)).expect("audio thread")
}

pub fn channel() -> (Sender<AudioCmd>, Receiver<AudioCmd>) {
    std::sync::mpsc::channel()
}

const POLL: Duration = Duration::from_millis(10);
const REOPEN_AFTER: Duration = Duration::from_secs(3);
const DEFAULT_CHECK: Duration = Duration::from_secs(3);
const STATS_EVERY: Duration = Duration::from_secs(30);
/// 장치 버퍼 (100ns 단위) — 200ms
const BUFFER_HNS: i64 = 2_000_000;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Sample {
    F32,
    I16,
    I24,
    I32,
}

/// 열린 루프백 캡처
struct Loopback {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    id: String,
    name: String,
    sample: Sample,
    channels: usize,
    rate: u32,
    /// 48k 가 아니면 선형 보간
    resample: Option<Resampler>,
    /// 변환 버퍼 (교차 float)
    buf: Vec<f32>,
}

impl Drop for Loopback {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

fn device_id(dev: &IMMDevice) -> String {
    unsafe {
        match dev.GetId() {
            Ok(p) => {
                let s = p.to_string().unwrap_or_default();
                CoTaskMemFree(Some(p.0 as *const _));
                s
            }
            Err(_) => String::new(),
        }
    }
}

fn device_name(dev: &IMMDevice) -> String {
    unsafe {
        let Ok(store) = dev.OpenPropertyStore(STGM_READ) else { return String::new() };
        match store.GetValue(&PKEY_Device_FriendlyName) {
            Ok(v) => v.to_string(),
            Err(_) => String::new(),
        }
    }
}

fn default_device() -> windows::core::Result<IMMDevice> {
    unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        en.GetDefaultAudioEndpoint(eRender, eConsole)
    }
}

/// 기본 출력 장치 ID (바뀌었는지 보기용)
fn default_device_id() -> Option<String> {
    default_device().ok().map(|d| device_id(&d))
}

impl Loopback {
    fn open() -> anyhow::Result<Loopback> {
        unsafe {
            let dev = default_device()?;
            let id = device_id(&dev);
            let name = device_name(&dev);
            let flags = AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            // 1) 48kHz float 스테레오 (엔진이 변환)
            let want = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16,
                nChannels: 2,
                nSamplesPerSec: SAMPLE_RATE,
                nAvgBytesPerSec: SAMPLE_RATE * 8,
                nBlockAlign: 8,
                wBitsPerSample: 32,
                cbSize: 0,
            };
            let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
            let (client, sample, channels, rate) = match client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, BUFFER_HNS, 0, &want, None) {
                Ok(()) => (client, Sample::F32, 2usize, SAMPLE_RATE),
                Err(e) => {
                    tracing::info!("소리: 48kHz float 요청 실패({e}) → 장치 믹스 형식으로");
                    // 2) 믹스 형식 그대로 (새 클라이언트)
                    let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
                    let mix = client.GetMixFormat()?;
                    let parsed = parse_format(mix);
                    let r = client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, BUFFER_HNS, 0, mix, None);
                    CoTaskMemFree(Some(mix as *const _));
                    r?;
                    let (sample, channels, rate) = parsed.ok_or_else(|| anyhow::anyhow!("모르는 믹스 형식"))?;
                    (client, sample, channels, rate)
                }
            };
            let capture: IAudioCaptureClient = client.GetService()?;
            client.Start()?;
            let resample = (rate != SAMPLE_RATE).then(|| Resampler::new(rate, SAMPLE_RATE));
            Ok(Loopback { client, capture, id, name, sample, channels, rate, resample, buf: Vec::new() })
        }
    }

    /// 쌓인 패킷을 모두 읽어 pacer 에. 읽은 프레임 수
    fn read(&mut self, pacer: &mut AudioPacer, now: Instant) -> windows::core::Result<usize> {
        let mut total = 0;
        unsafe {
            loop {
                let n = self.capture.GetNextPacketSize()?;
                if n == 0 {
                    break;
                }
                let mut data: *mut u8 = std::ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                self.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                let fr = frames as usize;
                let ch = self.channels.max(1);
                self.buf.clear();
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    self.buf.resize(fr * 2, 0.0);
                } else {
                    let count = fr * ch;
                    match self.sample {
                        Sample::F32 => {
                            let s = std::slice::from_raw_parts(data as *const f32, count);
                            stereo(s.iter().copied(), ch, &mut self.buf);
                        }
                        Sample::I16 => {
                            let s = std::slice::from_raw_parts(data as *const i16, count);
                            stereo(s.iter().map(|&v| v as f32 / 32768.0), ch, &mut self.buf);
                        }
                        Sample::I32 => {
                            let s = std::slice::from_raw_parts(data as *const i32, count);
                            stereo(s.iter().map(|&v| v as f32 / 2_147_483_648.0), ch, &mut self.buf);
                        }
                        Sample::I24 => {
                            let s = std::slice::from_raw_parts(data, count * 3);
                            stereo(
                                s.chunks_exact(3).map(|b| (((b[0] as i32) << 8 | (b[1] as i32) << 16 | (b[2] as i32) << 24) >> 8) as f32 / 8_388_608.0),
                                ch,
                                &mut self.buf,
                            );
                        }
                    }
                }
                self.capture.ReleaseBuffer(frames)?;
                total += fr;
                match self.resample.as_mut() {
                    Some(r) => {
                        let out = r.process(&self.buf);
                        pacer.push_interleaved(&out, 2, now);
                    }
                    None => pacer.push_interleaved(&self.buf, 2, now),
                }
            }
        }
        Ok(total)
    }
}

/// 교차 PCM (채널 아무거나) → 교차 스테레오 (모노는 복사, 3채널 이상은 앞 두 채널)
fn stereo(it: impl Iterator<Item = f32>, ch: usize, out: &mut Vec<f32>) {
    if ch == 2 {
        out.extend(it);
        return;
    }
    let v: Vec<f32> = it.collect();
    for f in v.chunks_exact(ch) {
        let l = f[0];
        let r = if ch >= 2 { f[1] } else { f[0] };
        out.push(l);
        out.push(r);
    }
}

/// WAVEFORMATEX(또는 EXTENSIBLE) → (표본 형식, 채널, 표본율)
unsafe fn parse_format(p: *const WAVEFORMATEX) -> Option<(Sample, usize, u32)> {
    if p.is_null() {
        return None;
    }
    let f = std::ptr::read_unaligned(p);
    let (tag, bits, ch, rate) = (f.wFormatTag as u32, f.wBitsPerSample, f.nChannels as usize, f.nSamplesPerSec);
    // WAVE_FORMAT_EXTENSIBLE(0xFFFE) 이면 SubFormat 의 첫 값이 형식 태그
    let kind = if tag == 0xFFFE && f.cbSize >= 22 {
        let x = std::ptr::read_unaligned(p as *const WAVEFORMATEXTENSIBLE);
        x.SubFormat.data1
    } else {
        tag
    };
    let sample = match (kind, bits) {
        (3, 32) => Sample::F32,
        (1, 16) => Sample::I16,
        (1, 24) => Sample::I24,
        (1, 32) => Sample::I32,
        _ => return None,
    };
    (ch > 0 && rate > 0).then_some((sample, ch, rate))
}

/// 선형 보간 표본율 변환 (교차 스테레오)
struct Resampler {
    step: f64,
    pos: f64,
    last: [f32; 2],
}

impl Resampler {
    fn new(from: u32, to: u32) -> Self {
        Self { step: from as f64 / to as f64, pos: 0.0, last: [0.0; 2] }
    }

    fn process(&mut self, input: &[f32]) -> Vec<f32> {
        let n = input.len() / 2;
        let mut out = Vec::with_capacity((n as f64 / self.step) as usize * 2 + 4);
        if n == 0 {
            return out;
        }
        // pos: 이 블록 기준 위치 (-1 = 지난 블록의 마지막 표본)
        let last = self.last;
        let get = |i: isize, c: usize| if i < 0 { last[c] } else { input[i as usize * 2 + c] };
        while self.pos < (n - 1) as f64 {
            let i = self.pos.floor() as isize;
            let t = (self.pos - i as f64) as f32;
            for c in 0..2 {
                let (a, b) = (get(i, c), get(i + 1, c));
                out.push(a + (b - a) * t);
            }
            self.pos += self.step;
        }
        self.pos -= n as f64;
        self.last = [input[(n - 1) * 2], input[(n - 1) * 2 + 1]];
        out
    }
}

fn audio_loop(events: EventTx, media: MediaState, rx: Receiver<AudioCmd>) {
    super::mf::com_init();
    let mut on = false;
    let mut cap: Option<Loopback> = None;
    let mut pacer: Option<AudioPacer> = None;
    let mut retry_at: Option<Instant> = None;
    let mut last_err = String::new();
    let mut default_at = Instant::now();
    let mut stats_at = Instant::now();
    let mut sent = 0u64;
    let mut frames_in = 0u64;
    loop {
        let cmd = if on {
            match rx.recv_timeout(POLL) {
                Ok(c) => Some(c),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match rx.recv() {
                Ok(c) => Some(c),
                Err(_) => break,
            }
        };
        match cmd {
            Some(AudioCmd::Quit) => break,
            Some(AudioCmd::On(v)) => {
                if v != on {
                    tracing::info!("소리 {}", if v { "켬 (WASAPI 루프백)" } else { "끔 — 장치 닫음" });
                }
                on = v;
                if on {
                    if pacer.is_none() {
                        match AudioPacer::new(DEFAULT_BITRATE) {
                            Ok(p) => pacer = Some(p),
                            Err(e) => {
                                tracing::warn!("Opus 인코더를 만들 수 없음: {e}");
                                on = false;
                            }
                        }
                    }
                    if let Some(p) = pacer.as_mut() {
                        p.reset();
                    }
                    retry_at = None;
                    stats_at = Instant::now();
                    sent = 0;
                    frames_in = 0;
                } else {
                    cap = None;
                    pacer = None;
                }
                continue;
            }
            None => {}
        }
        if !on {
            continue;
        }
        let now = Instant::now();
        // 기본 출력 장치가 바뀌었으면 다시 연다
        if cap.is_some() && default_at.elapsed() >= DEFAULT_CHECK {
            default_at = Instant::now();
            if let (Some(c), Some(id)) = (cap.as_ref(), default_device_id()) {
                if c.id != id {
                    tracing::info!("소리: 기본 출력 장치가 바뀜 → 다시 엶");
                    cap = None;
                    retry_at = None;
                }
            }
        }
        if cap.is_none() && retry_at.is_none_or(|t| now >= t) {
            match Loopback::open() {
                Ok(c) => {
                    tracing::info!("소리 장치 열림: {} ({:?} {}ch {}Hz{})", c.name, c.sample, c.channels, c.rate, if c.resample.is_some() { ", 표본율 변환" } else { "" });
                    let src = if c.name.is_empty() { "WASAPI 루프백".to_string() } else { format!("WASAPI 루프백: {}", c.name) };
                    media.update(|m| {
                        m.audio = true;
                        m.audio_source = src;
                    });
                    last_err.clear();
                    default_at = Instant::now();
                    cap = Some(c);
                }
                Err(e) => {
                    let msg = format!("{e:#}");
                    if msg != last_err {
                        tracing::warn!("소리 장치를 열 수 없음 (무음으로 보냄, {}초 뒤 다시): {msg}", REOPEN_AFTER.as_secs());
                        last_err = msg;
                    }
                    retry_at = Some(now + REOPEN_AFTER);
                }
            }
        }
        let Some(p) = pacer.as_mut() else { continue };
        if let Some(c) = cap.as_mut() {
            match c.read(p, now) {
                Ok(n) => frames_in += n as u64,
                Err(e) => {
                    tracing::warn!("소리 읽기 실패 → 다시 엶: {e}");
                    cap = None;
                    retry_at = Some(now + Duration::from_millis(500));
                }
            }
        }
        match p.drain(now) {
            Ok(pkts) => {
                for k in pkts {
                    sent += 1;
                    let _ = events.send(DesktopEvent::Audio { data: k.data, ts_us: mono_us(), samples: k.samples });
                }
            }
            Err(e) => tracing::warn!("Opus 인코딩 실패: {e}"),
        }
        if stats_at.elapsed() >= STATS_EVERY {
            let secs = stats_at.elapsed().as_secs_f64();
            let peak = p.take_peak();
            tracing::info!(
                "소리 {:.0}s: 패킷 {} ({:.1}/s), 장치 프레임 {}, 최대 레벨 {:.1} dBFS",
                secs,
                sent,
                sent as f64 / secs,
                frames_in,
                taildesk_media::audio::dbfs(peak)
            );
            stats_at = Instant::now();
            sent = 0;
            frames_in = 0;
        }
    }
    drop(cap);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resample_44k_to_48k() {
        let mut r = Resampler::new(44_100, 48_000);
        let mut total = 0;
        for _ in 0..100 {
            let block: Vec<f32> = (0..441).flat_map(|i| [i as f32, -(i as f32)]).collect();
            total += r.process(&block).len() / 2;
        }
        // 1초 = 48000 ± 2
        assert!((47_990..=48_010).contains(&total), "{total}");
    }

    #[test]
    fn stereo_mix() {
        let mut o = Vec::new();
        stereo([1.0f32, 2.0].into_iter(), 1, &mut o);
        assert_eq!(o, vec![1.0, 1.0, 2.0, 2.0]);
        o.clear();
        stereo([1.0f32, 2.0, 3.0, 4.0, 5.0, 6.0].into_iter(), 3, &mut o);
        assert_eq!(o, vec![1.0, 2.0, 4.0, 5.0]);
    }
}
