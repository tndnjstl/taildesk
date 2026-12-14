//! (media) 시스템 소리: ScreenCaptureKit 오디오 → Opus 20ms 패킷 → DesktopEvent::Audio.
//!
//! - 영상과 별개인 SCStream 하나 (capturesAudio, excludesCurrentProcessAudio, 48kHz 스테레오).
//!   영상 스트림이 화면 바꿈·설정 변경으로 다시 시작해도 소리는 끊기지 않는다.
//!   영상 쪽은 쓰지 않으므로 아주 작게(64x64, 1fps) 받아 버린다.
//! - 코어가 SetAudio{on:true} 를 보낼 때만(소리를 켠 시청자가 있을 때만) 스트림을 연다.
//! - SCK 콜백에서 PCM 을 [`AudioPacer`] 에 넣고, 이 모듈의 스레드가 10ms 마다 꺼내 보낸다
//!   (조용하면 SCK 가 버퍼를 안 줄 수 있어 무음 패킷은 AudioPacer 가 채운다).
//! - 권한: 화면 기록 권한(“화면 및 시스템 오디오 기록”)과 같다.

use std::ptr::{null_mut, NonNull};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::ProtocolObject;
use objc2::{define_class, msg_send, AllocAnyThread, DefinedClass};
use objc2_core_audio_types::{
    kAudioFormatFlagIsFloat, kAudioFormatFlagIsNonInterleaved, kAudioFormatFlagIsSignedInteger, kAudioFormatLinearPCM, AudioBuffer, AudioBufferList,
};
use objc2_core_foundation::CFRetained;
use objc2_core_media::{CMAudioFormatDescriptionGetStreamBasicDescription, CMBlockBuffer, CMSampleBuffer, CMTime};
use objc2_foundation::{NSError, NSObject, NSObjectProtocol};
use objc2_screen_capture_kit::{SCStream, SCStreamConfiguration, SCStreamDelegate, SCStreamOutput, SCStreamOutputType};
use taildesk_media::audio::{AudioPacer, CHANNELS, DEFAULT_BITRATE, SAMPLE_RATE};
use taildesk_proto::DesktopEvent;

use crate::capture::{explain, make_filter, shareable_content, wait_err};
use crate::shared::Shared;

/// 이 맥의 소리 출처 이름 (MediaInfo.audio_source)
pub const SOURCE: &str = "ScreenCaptureKit 시스템 소리";

/// 시험용: 이 프로세스가 내는 소리도 잡기 (stream-test --tone). 평소엔 false (배너 등 우리 소리는 빼고 보낸다)
pub static INCLUDE_SELF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 소리 스레드로 가는 메시지
#[derive(Debug)]
pub enum AudMsg {
    Set(bool),
    /// 스트림이 스스로 멈춤
    Ended { gen: u64, error: String },
}

pub struct AudioIvars {
    pacer: Arc<Mutex<AudioPacer>>,
    gen: u64,
    current: Arc<AtomicU64>,
    tx: Sender<AudMsg>,
}

define_class!(
    // SAFETY: NSObject 는 하위 클래스 제약이 없고, Drop 을 구현하지 않는다.
    #[unsafe(super(NSObject))]
    #[name = "TDAudioOutput"]
    #[ivars = AudioIvars]
    pub struct AudioOutput;

    unsafe impl NSObjectProtocol for AudioOutput {}

    unsafe impl SCStreamOutput for AudioOutput {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn did_output(&self, _stream: &SCStream, sample: &CMSampleBuffer, ty: SCStreamOutputType) {
            if ty == SCStreamOutputType::Audio {
                autoreleasepool(|_| self.on_audio(sample));
            }
        }
    }

    unsafe impl SCStreamDelegate for AudioOutput {
        #[unsafe(method(stream:didStopWithError:))]
        fn did_stop(&self, _stream: &SCStream, error: &NSError) {
            let iv = self.ivars();
            let _ = iv.tx.send(AudMsg::Ended { gen: iv.gen, error: error.localizedDescription().to_string() });
        }
    }
);

impl AudioOutput {
    fn new(ivars: AudioIvars) -> Retained<Self> {
        let this = Self::alloc().set_ivars(ivars);
        unsafe { msg_send![super(this), init] }
    }

    fn on_audio(&self, sample: &CMSampleBuffer) {
        let iv = self.ivars();
        if iv.current.load(Ordering::Acquire) != iv.gen {
            return;
        }
        unsafe {
            if !sample.is_valid() {
                return;
            }
            let Some(fd) = sample.format_description() else { return };
            let asbd = CMAudioFormatDescriptionGetStreamBasicDescription(&fd);
            if asbd.is_null() {
                return;
            }
            let asbd = *asbd;
            if asbd.mFormatID != kAudioFormatLinearPCM {
                return;
            }
            // AudioBufferList (크기를 먼저 묻고, 8바이트 정렬 저장소에 받는다)
            let mut need = 0usize;
            sample.audio_buffer_list_with_retained_block_buffer(&mut need, null_mut(), 0, None, None, 0, null_mut());
            if need < size_of::<AudioBufferList>() {
                return;
            }
            let mut storage = vec![0u64; need.div_ceil(8)];
            let abl = storage.as_mut_ptr() as *mut AudioBufferList;
            let mut bb: *mut CMBlockBuffer = null_mut();
            // kCMSampleBufferFlag_AudioBufferList_Assure16ByteAlignment = 1
            let st = sample.audio_buffer_list_with_retained_block_buffer(null_mut(), abl, need, None, None, 1, &mut bb);
            if st != 0 {
                return;
            }
            // 블록 버퍼를 다 쓸 때까지 잡아 둔다 (Create 규칙)
            let _keep: Option<CFRetained<CMBlockBuffer>> = NonNull::new(bb).map(|p| CFRetained::from_raw(p));
            let n = (*abl).mNumberBuffers as usize;
            let bufs: &[AudioBuffer] = std::slice::from_raw_parts((*abl).mBuffers.as_ptr(), n);
            let now = Instant::now();
            let float = asbd.mFormatFlags & kAudioFormatFlagIsFloat != 0;
            let planar = asbd.mFormatFlags & kAudioFormatFlagIsNonInterleaved != 0;
            let ch = asbd.mChannelsPerFrame.max(1) as usize;
            let mut p = iv.pacer.lock().unwrap_or_else(|e| e.into_inner());
            if float && asbd.mBitsPerChannel == 32 {
                let as_f32 = |b: &AudioBuffer| -> &[f32] {
                    if b.mData.is_null() {
                        &[]
                    } else {
                        std::slice::from_raw_parts(b.mData as *const f32, b.mDataByteSize as usize / 4)
                    }
                };
                if planar {
                    let planes: Vec<&[f32]> = bufs.iter().map(as_f32).collect();
                    p.push_planar(&planes, now);
                } else if let Some(b) = bufs.first() {
                    p.push_interleaved(as_f32(b), ch, now);
                }
            } else if asbd.mFormatFlags & kAudioFormatFlagIsSignedInteger != 0 && asbd.mBitsPerChannel == 16 && !planar {
                if let Some(b) = bufs.first().filter(|b| !b.mData.is_null()) {
                    p.push_i16(std::slice::from_raw_parts(b.mData as *const i16, b.mDataByteSize as usize / 2), ch, now);
                }
            }
        }
    }
}

struct Active {
    stream: Retained<SCStream>,
    output: Retained<AudioOutput>,
}

struct Audio {
    shared: Arc<Shared>,
    tx: Sender<AudMsg>,
    queue: DispatchRetained<DispatchQueue>,
    pacer: Arc<Mutex<AudioPacer>>,
    current: Arc<AtomicU64>,
    next_gen: u64,
    want: bool,
    active: Option<Active>,
    last_attempt: Option<Instant>,
    fails: u32,
    sent: u64,
    log_at: Instant,
}

/// 소리 스레드 시작. 돌려주는 값: 메시지 송신단 (Set(true/false))
pub fn spawn(shared: Arc<Shared>) -> Sender<AudMsg> {
    let (tx, rx) = std::sync::mpsc::channel();
    let tx2 = tx.clone();
    std::thread::Builder::new()
        .name("td-audio".into())
        .spawn(move || {
            crate::shared::set_thread_qos(true);
            let pacer = match AudioPacer::new(DEFAULT_BITRATE) {
                Ok(p) => p,
                Err(e) => {
                    shared.log("warn", format!("Opus 인코더를 만들 수 없어 소리를 보내지 않음: {e}"));
                    shared.set_media(|m| m.audio = false);
                    return;
                }
            };
            let mut a = Audio {
                shared,
                tx: tx2,
                queue: DispatchQueue::new("com.tndnjstl.taildesk.sck-audio", None),
                pacer: Arc::new(Mutex::new(pacer)),
                current: Arc::new(AtomicU64::new(0)),
                next_gen: 1,
                want: false,
                active: None,
                last_attempt: None,
                fails: 0,
                sent: 0,
                log_at: Instant::now(),
            };
            a.run(rx);
        })
        .expect("소리 스레드");
    tx
}

impl Audio {
    fn run(&mut self, rx: Receiver<AudMsg>) {
        loop {
            let timeout = if self.active.is_some() {
                Duration::from_millis(10)
            } else if self.want {
                Duration::from_millis(500)
            } else {
                Duration::from_secs(3600)
            };
            match rx.recv_timeout(timeout) {
                Ok(m) => autoreleasepool(|_| self.handle(m)),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    self.stop();
                    return;
                }
            }
            if self.want && self.active.is_none() {
                let backoff = Duration::from_secs((2u64 << self.fails.min(4)).min(30));
                if self.last_attempt.is_none_or(|t| t.elapsed() >= backoff) {
                    autoreleasepool(|_| self.try_start());
                }
            }
            if self.active.is_some() {
                self.pump();
            }
        }
    }

    fn handle(&mut self, m: AudMsg) {
        match m {
            AudMsg::Set(on) => {
                if on == self.want {
                    return;
                }
                self.want = on;
                if on {
                    self.fails = 0;
                    self.last_attempt = None;
                } else {
                    self.stop();
                }
            }
            AudMsg::Ended { gen, error } => {
                if self.current.load(Ordering::Acquire) == gen && self.active.is_some() {
                    self.shared.log("warn", format!("소리 캡처가 멈춤: {error}"));
                    self.current.store(0, Ordering::Release);
                    self.active = None;
                    self.last_attempt = Some(Instant::now());
                }
            }
        }
    }

    /// 쌓인 PCM → Opus 패킷 → 코어
    fn pump(&mut self) {
        let now = Instant::now();
        let pkts = {
            let mut p = self.pacer.lock().unwrap_or_else(|e| e.into_inner());
            p.drain(now)
        };
        match pkts {
            Ok(pkts) => {
                for k in pkts {
                    self.sent += 1;
                    self.shared.send(DesktopEvent::Audio { data: k.data, ts_us: self.shared.now_us(), samples: k.samples });
                }
            }
            Err(e) => tracing::warn!("Opus 인코딩 실패: {e}"),
        }
        if self.log_at.elapsed() >= Duration::from_secs(30) {
            self.log_at = Instant::now();
            let mut p = self.pacer.lock().unwrap_or_else(|e| e.into_inner());
            let peak = p.take_peak();
            let st = &p.stats;
            tracing::debug!(
                "소리: 패킷 {} (무음 채움 {}), {:.1} KB, 버림 {} 샘플, 최근 최대 {:.1} dBFS",
                st.packets,
                st.filler_packets,
                st.bytes as f64 / 1024.0,
                st.dropped,
                taildesk_media::audio::dbfs(peak)
            );
        }
    }

    fn try_start(&mut self) {
        self.last_attempt = Some(Instant::now());
        match self.start() {
            Ok(()) => self.fails = 0,
            Err(e) => {
                self.fails += 1;
                if self.fails <= 3 || self.fails % 10 == 0 {
                    self.shared.log("warn", format!("소리 캡처 시작 실패({}번째): {e}", self.fails));
                }
            }
        }
    }

    fn start(&mut self) -> Result<(), String> {
        let d = crate::power::ensure_awake(&self.shared, "소리 캡처", Duration::from_secs(4)).ok_or(crate::capture::NO_DISPLAY)?;
        let content = shareable_content()?;
        let filter = make_filter(&content, d.cg)?;
        let cfg = unsafe {
            let cfg = SCStreamConfiguration::new();
            // 영상은 쓰지 않는다 → 최소 크기·1fps
            cfg.setWidth(64);
            cfg.setHeight(64);
            cfg.setMinimumFrameInterval(CMTime::new(1, 1));
            cfg.setQueueDepth(3);
            cfg.setShowsCursor(false);
            cfg.setCapturesAudio(true);
            cfg.setSampleRate(SAMPLE_RATE as isize);
            cfg.setChannelCount(CHANNELS as isize);
            cfg.setExcludesCurrentProcessAudio(!INCLUDE_SELF.load(Ordering::Relaxed));
            cfg
        };
        let gen = self.next_gen;
        self.next_gen += 1;
        self.current.store(gen, Ordering::Release);
        self.pacer.lock().unwrap_or_else(|e| e.into_inner()).reset();
        let output = AudioOutput::new(AudioIvars { pacer: self.pacer.clone(), gen, current: self.current.clone(), tx: self.tx.clone() });
        let proto: &ProtocolObject<dyn SCStreamOutput> = ProtocolObject::from_ref(&*output);
        let delegate: &ProtocolObject<dyn SCStreamDelegate> = ProtocolObject::from_ref(&*output);
        let stream = unsafe { SCStream::initWithFilter_configuration_delegate(SCStream::alloc(), &filter, &cfg, Some(delegate)) };
        unsafe {
            stream
                .addStreamOutput_type_sampleHandlerQueue_error(proto, SCStreamOutputType::Audio, Some(&self.queue))
                .map_err(|e| format!("소리 출력 추가 실패: {}", e.localizedDescription()))?;
            // 영상 출력이 없으면 SCK 가 프레임마다 오류 로그를 남긴다 → 같은 객체로 받아 버림
            let _ = stream.addStreamOutput_type_sampleHandlerQueue_error(proto, SCStreamOutputType::Screen, Some(&self.queue));
        }
        wait_err(Duration::from_secs(8), |b| unsafe { stream.startCaptureWithCompletionHandler(Some(b)) }).map_err(explain)?;
        tracing::info!("소리 캡처 시작 ({SOURCE}, {} Hz 스테레오 → Opus {} kbps)", SAMPLE_RATE, DEFAULT_BITRATE / 1000);
        self.active = Some(Active { stream, output });
        Ok(())
    }

    fn stop(&mut self) {
        self.current.store(0, Ordering::Release);
        if let Some(a) = self.active.take() {
            let stream = &a.stream;
            if let Err(e) = wait_err(Duration::from_secs(3), |b| unsafe { stream.stopCaptureWithCompletionHandler(Some(b)) }) {
                tracing::debug!("소리 캡처 중지: {e}");
            }
            let proto: &ProtocolObject<dyn SCStreamOutput> = ProtocolObject::from_ref(&*a.output);
            unsafe {
                let _ = a.stream.removeStreamOutput_type_error(proto, SCStreamOutputType::Audio);
                let _ = a.stream.removeStreamOutput_type_error(proto, SCStreamOutputType::Screen);
            }
            let p = self.pacer.lock().unwrap_or_else(|e| e.into_inner());
            tracing::info!(
                "소리 캡처 중지 (보낸 패킷 {}, 그중 무음 채움 {}, 받은 샘플 {})",
                self.sent,
                p.stats.filler_packets,
                p.stats.samples_in
            );
        }
    }
}
