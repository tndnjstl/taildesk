//! (media 추가) 자동 화질 — 적응형 비트레이트.
//!
//! 각 시청자의 RTCP 수신 보고(RR: 손실률·지터, LSR/DLSR 로 RTT)를 [`ViewerNet`] 에 모으고, 1초마다
//! **가장 나쁜 시청자** 기준으로 공통 인코딩 목표(비트레이트·fps)를 정한다. 인코딩은 모든 시청자 공통(1회 인코딩 → 팬아웃)이라
//! 한 명이라도 손실이 크면 모두 낮춘다.
//!
//! 규칙 (상한 = 사용자가 고른 품질):
//! - 손실 > 5% → 20% 낮춤 (최대 초당 1번)
//! - 손실 < 1% 가 5초 이어지면 → 10% 올림 (상한까지)
//! - 1~5% → 그대로
//! - 지연 신호: RTT 가 최근 30초 최소값보다 250ms 넘게 크거나 지터 > 50ms 면 올리지 않음, 500ms 넘게 크면 10% 낮춤 (2초에 1번)
//! - 패킷이 적은 구간(10개 미만, 정지 화면)의 손실률은 손실 3개 이상일 때만 믿는다
//! - fps: 목표가 상한의 절반 아래로 내려가면 비율만큼 줄인다 (최소 10fps) — 프레임당 비트를 지켜 화질 유지
//! - 하한 200 kbps

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use webrtc::rtcp::reception_report::ReceptionReport;

pub const MIN_BITRATE: u32 = 200_000;
pub const MIN_FPS: u32 = 10;
/// 손실이 이보다 크면 낮춘다
pub const LOSS_HIGH: f64 = 0.05;
/// 손실이 이보다 작게 [`GOOD_HOLD`] 이어지면 올린다
pub const LOSS_LOW: f64 = 0.01;
pub const GOOD_HOLD: Duration = Duration::from_secs(5);
pub const DOWN_FACTOR: f64 = 0.8;
pub const UP_FACTOR: f64 = 1.1;
const DOWN_GAP: Duration = Duration::from_secs(1);
const DELAY_DOWN_GAP: Duration = Duration::from_secs(2);
const DELAY_DOWN_FACTOR: f64 = 0.9;
/// 이보다 오래된 보고는 무시
pub const REPORT_FRESH: Duration = Duration::from_secs(4);
const RTT_WINDOW: Duration = Duration::from_secs(30);
const RTT_HOLD_MS: f64 = 250.0;
const RTT_DOWN_MS: f64 = 500.0;
const JITTER_HOLD_MS: f64 = 50.0;
/// 영상 RTP 시계 (90kHz)
const VIDEO_CLOCK: f64 = 90_000.0;

/// RR 한 장에서 읽은 값
#[derive(Debug, Clone, Copy)]
pub struct NetReport {
    /// 0~1 (지난 보고 이후 구간)
    pub loss: f64,
    /// 그 구간에 기대한 패킷 수 (모르면 None)
    pub expected: Option<u32>,
    pub jitter_ms: f64,
    pub rtt_ms: Option<f64>,
    pub at: Instant,
}

impl NetReport {
    /// 구간 손실률을 믿을 만한가 (패킷이 너무 적으면 1개 손실도 큰 비율이 된다)
    pub fn reliable(&self) -> bool {
        match self.expected {
            Some(n) => n >= 10 || self.loss * n as f64 >= 2.5,
            None => true,
        }
    }
}

/// 시청자 한 명의 네트워크 상태
#[derive(Debug, Default)]
pub struct ViewerNet {
    pub last: Option<NetReport>,
    prev_seq: Option<u32>,
    rtts: VecDeque<(Instant, f64)>,
    pub reports: u64,
}

/// 지금 벽시계의 NTP 64비트 값 중 가운데 32비트 (RTCP LSR/DLSR 단위 = 1/65536초)
pub fn ntp_mid32(now: std::time::SystemTime) -> u32 {
    let d = now.duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let secs = d.as_secs() + 2_208_988_800; // 1900 → 1970
    let frac = ((d.subsec_nanos() as u64) << 32) / 1_000_000_000;
    let ntp = (secs << 32) | frac;
    (ntp >> 16) as u32
}

impl ViewerNet {
    /// 영상 SSRC 에 대한 수신 보고 블록 하나 반영
    pub fn on_report(&mut self, r: &ReceptionReport, now: Instant, ntp_now_mid: u32) -> NetReport {
        let expected = self.prev_seq.map(|p| r.last_sequence_number.wrapping_sub(p)).filter(|&n| n < 1_000_000);
        self.prev_seq = Some(r.last_sequence_number);
        let rtt_ms = if r.last_sender_report != 0 {
            let units = ntp_now_mid.wrapping_sub(r.last_sender_report).wrapping_sub(r.delay);
            let ms = units as f64 * 1000.0 / 65536.0;
            (ms < 10_000.0).then_some(ms)
        } else {
            None
        };
        if let Some(ms) = rtt_ms {
            self.rtts.push_back((now, ms));
        }
        while self.rtts.front().is_some_and(|(t, _)| now.saturating_duration_since(*t) > RTT_WINDOW) {
            self.rtts.pop_front();
        }
        let rep = NetReport { loss: r.fraction_lost as f64 / 256.0, expected, jitter_ms: r.jitter as f64 * 1000.0 / VIDEO_CLOCK, rtt_ms, at: now };
        self.last = Some(rep);
        self.reports += 1;
        rep
    }

    /// 최근 30초 최소 RTT
    pub fn min_rtt(&self) -> Option<f64> {
        self.rtts.iter().map(|(_, r)| *r).reduce(f64::min)
    }

    /// 지금 판정에 쓸 요약 (보고가 오래됐으면 None)
    pub fn signal(&self, now: Instant) -> Option<Signal> {
        let r = self.last.filter(|r| now.saturating_duration_since(r.at) <= REPORT_FRESH)?;
        let queue = match (r.rtt_ms, self.min_rtt()) {
            (Some(rtt), Some(min)) => (rtt - min).max(0.0),
            _ => 0.0,
        };
        Some(Signal { loss: if r.reliable() { r.loss } else { 0.0 }, raw_loss: r.loss, queue_ms: queue, jitter_ms: r.jitter_ms, rtt_ms: r.rtt_ms.unwrap_or(0.0) })
    }
}

/// 판정용 요약 (여러 시청자면 나쁜 쪽으로 합친다)
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Signal {
    /// 믿을 만한 손실률 (패킷이 적은 구간은 0)
    pub loss: f64,
    /// 보고 그대로의 손실률 (표시용)
    pub raw_loss: f64,
    /// RTT - 최근 최소 RTT (대기열 지연 추정)
    pub queue_ms: f64,
    pub jitter_ms: f64,
    pub rtt_ms: f64,
}

impl Signal {
    pub fn worst(a: Signal, b: Signal) -> Signal {
        Signal {
            loss: a.loss.max(b.loss),
            raw_loss: a.raw_loss.max(b.raw_loss),
            queue_ms: a.queue_ms.max(b.queue_ms),
            jitter_ms: a.jitter_ms.max(b.jitter_ms),
            rtt_ms: a.rtt_ms.max(b.rtt_ms),
        }
    }
}

/// 공통 인코딩 목표
#[derive(Debug, Clone)]
pub struct Abr {
    pub target: u32,
    pub fps: u32,
    good_since: Option<Instant>,
    last_down: Option<Instant>,
    /// 마지막 판정에 쓴 신호 (표시용)
    pub last_signal: Option<Signal>,
}

/// 목표 비트레이트에 맞춘 fps: 상한의 절반 아래면 비율만큼 (최소 10)
pub fn fps_for(target: u32, cap: u32, cap_fps: u32) -> u32 {
    let cap_fps = cap_fps.max(1);
    let ratio = target as f64 / cap.max(1) as f64;
    if ratio >= 0.5 {
        cap_fps
    } else {
        ((cap_fps as f64 * ratio / 0.5).round() as u32).clamp(MIN_FPS.min(cap_fps), cap_fps)
    }
}

impl Abr {
    pub fn new(cap: u32, cap_fps: u32) -> Self {
        Self { target: cap, fps: cap_fps, good_since: None, last_down: None, last_signal: None }
    }

    /// 상한이 바뀌었거나 자동이 꺼짐 → 목표 = 상한
    pub fn reset(&mut self, cap: u32, cap_fps: u32) {
        self.target = cap;
        self.fps = cap_fps;
        self.good_since = None;
        self.last_down = None;
    }

    /// 1초마다. `signal` = 모든 시청자 중 나쁜 쪽 (보고가 없으면 None). 목표가 바뀌었으면 true.
    pub fn update(&mut self, now: Instant, cap: u32, cap_fps: u32, signal: Option<Signal>) -> bool {
        let (old_t, old_f) = (self.target, self.fps);
        let floor = MIN_BITRATE.min(cap);
        self.last_signal = signal;
        if let Some(s) = signal {
            let can_down = |gap: Duration, last: Option<Instant>| last.is_none_or(|t| now.saturating_duration_since(t) >= gap);
            if s.loss > LOSS_HIGH {
                self.good_since = None;
                if can_down(DOWN_GAP, self.last_down) {
                    self.target = ((self.target as f64 * DOWN_FACTOR) as u32).max(floor);
                    self.last_down = Some(now);
                }
            } else if s.queue_ms > RTT_DOWN_MS {
                self.good_since = None;
                if can_down(DELAY_DOWN_GAP, self.last_down) {
                    self.target = ((self.target as f64 * DELAY_DOWN_FACTOR) as u32).max(floor);
                    self.last_down = Some(now);
                }
            } else if s.loss < LOSS_LOW && s.queue_ms <= RTT_HOLD_MS && s.jitter_ms <= JITTER_HOLD_MS {
                let since = *self.good_since.get_or_insert(now);
                if now.saturating_duration_since(since) >= GOOD_HOLD && self.target < cap {
                    self.target = ((self.target as f64 * UP_FACTOR).round() as u32).max(self.target + 1).min(cap);
                    self.good_since = Some(now);
                }
            } else {
                self.good_since = None;
            }
        }
        self.target = self.target.clamp(floor, cap.max(floor));
        self.fps = fps_for(self.target, cap, cap_fps);
        (old_t, old_f) != (self.target, self.fps)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sig(loss: f64) -> Option<Signal> {
        Some(Signal { loss, raw_loss: loss, ..Default::default() })
    }

    #[test]
    fn loss_lowers_then_recovers() {
        let t0 = Instant::now();
        let cap = 10_000_000;
        let mut a = Abr::new(cap, 60);
        // 손실 10% → 1초마다 20%씩
        assert!(a.update(t0, cap, 60, sig(0.10)));
        assert_eq!(a.target, 8_000_000);
        assert!(!a.update(t0 + Duration::from_millis(500), cap, 60, sig(0.10)), "1초 안에는 한 번만");
        assert!(a.update(t0 + Duration::from_secs(1), cap, 60, sig(0.10)));
        assert_eq!(a.target, 6_400_000);
        for i in 2..40 {
            a.update(t0 + Duration::from_secs(i), cap, 60, sig(0.2));
        }
        assert_eq!(a.target, MIN_BITRATE, "하한");
        assert_eq!(a.fps, MIN_FPS, "목표가 낮으면 fps 도 낮춤");
        // 3% → 그대로
        let t1 = t0 + Duration::from_secs(50);
        assert!(!a.update(t1, cap, 60, sig(0.03)));
        // 0% 5초 → 10% 올림, 다시 5초 → 또
        let mut ups = 0;
        for i in 1..=11 {
            if a.update(t1 + Duration::from_secs(i), cap, 60, sig(0.0)) {
                ups += 1;
            }
        }
        assert_eq!(ups, 2);
        assert_eq!(a.target, 242_000);
        // 보고 없음 → 그대로
        assert!(!a.update(t1 + Duration::from_secs(30), cap, 60, None));
        // 상한까지만
        let mut b = Abr::new(cap, 30);
        b.target = 9_500_000;
        b.update(t0, cap, 30, sig(0.0));
        b.update(t0 + Duration::from_secs(5), cap, 30, sig(0.0));
        assert_eq!(b.target, cap);
        assert_eq!(b.fps, 30);
    }

    #[test]
    fn delay_and_fps() {
        let t0 = Instant::now();
        let cap = 8_000_000;
        let mut a = Abr::new(cap, 30);
        let s = Some(Signal { queue_ms: 600.0, ..Default::default() });
        assert!(a.update(t0, cap, 30, s));
        assert_eq!(a.target, 7_200_000);
        assert!(!a.update(t0 + Duration::from_secs(1), cap, 30, s), "지연 신호는 2초에 한 번");
        // 큰 지터 → 올리지 않음
        a.target = 4_000_000;
        let j = Some(Signal { jitter_ms: 80.0, ..Default::default() });
        for i in 0..10 {
            a.update(t0 + Duration::from_secs(10 + i), cap, 30, j);
        }
        assert_eq!(a.target, 4_000_000);
        assert_eq!(fps_for(8_000_000, 8_000_000, 60), 60);
        assert_eq!(fps_for(4_000_000, 8_000_000, 60), 60);
        assert_eq!(fps_for(2_000_000, 8_000_000, 60), 30);
        assert_eq!(fps_for(100_000, 8_000_000, 60), 10);
        assert_eq!(fps_for(100_000, 8_000_000, 5), 5);
    }

    #[test]
    fn report_parsing() {
        let now = Instant::now();
        let mut v = ViewerNet::default();
        let ntp = ntp_mid32(std::time::SystemTime::now());
        // LSR = 지금 - 100ms, DLSR = 20ms → RTT 80ms
        let lsr = ntp.wrapping_sub(6554);
        let rr = |seq: u32, lost: u8| ReceptionReport {
            ssrc: 1,
            fraction_lost: lost,
            total_lost: 0,
            last_sequence_number: seq,
            jitter: 900,
            last_sender_report: lsr,
            delay: 1311,
        };
        let r = v.on_report(&rr(1000, 0), now, ntp);
        assert!(r.expected.is_none());
        assert!((r.rtt_ms.unwrap() - 80.0).abs() < 1.0, "{r:?}");
        assert!((r.jitter_ms - 10.0).abs() < 1e-9);
        // 패킷 5개 구간에서 1개 손실(20%) → 믿지 않음
        let r = v.on_report(&rr(1005, 51), now, ntp);
        assert_eq!(r.expected, Some(5));
        assert!(!r.reliable());
        assert_eq!(v.signal(now).unwrap().loss, 0.0);
        // 패킷 200개 구간 10% → 믿음
        v.on_report(&rr(1205, 26), now, ntp);
        let s = v.signal(now).unwrap();
        assert!((s.loss - 26.0 / 256.0).abs() < 1e-9);
        assert!(v.signal(now + Duration::from_secs(10)).is_none(), "오래된 보고");
    }
}
