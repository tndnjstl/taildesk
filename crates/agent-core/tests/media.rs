//! (media) 원격 소리·자동 화질 종단 시험 — testagent(가짜 데스크톱) ↔ testclient (같은 프로세스).
//!
//! - 소리: 끈 시청자에게는 Opus 패킷이 가지 않고, 켜면 testdesk 의 440Hz 사인파(-10 dBFS)가 디코드돼 레벨이 맞는지
//! - 자동 화질: 클라이언트가 영상 RTP 를 인위적으로 버리면(수신 보고서 손실) 목표 비트레이트가 내려가고, 손실이 멈추면 다시 오르는지

mod common;

use std::time::Duration;

use common::{wait_until, Agent};
use taildesk_agent_core::testclient::{self, LossPlan, Options};

fn opts(url: &str, name: &str, seconds: f64) -> Options {
    Options { url: url.into(), name: name.into(), seconds, ..Default::default() }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn audio_on_off() {
    common::init_log();
    let agent = Agent::start(false).await;
    let url = agent.ws();

    // /api/info 에 media
    let info = agent.json("/api/info").await;
    assert_eq!(info["media"]["videoEncoder"], "openh264", "{info}");
    assert_eq!(info["media"]["audio"], true, "{info}");
    assert_eq!(info["media"]["auto"], true, "기본은 자동 화질");

    // ── 소리를 켜지 않은 시청자: 트랙은 있지만 패킷은 없다 ──
    let r = testclient::run(opts(&url, "무음", 2.5)).await.unwrap();
    assert!(r.ok(), "{:?}", r.errors);
    assert!(r.audio.offered, "offer SDP 에 Opus 소리 트랙이 있어야 함");
    assert_eq!(r.audio.rtp_packets, 0, "소리를 켜지 않으면 보내지 않음");
    assert!(r.has_control("audio") && r.has_control("media"), "{:?}", r.control_counts);
    assert_eq!(agent.probe.stats().audio_packets, 0, "아무도 켜지 않으면 캡처 안 함");

    // ── 소리 켠 시청자 ──
    let r = testclient::run(Options { audio: true, ..opts(&url, "소리", 4.0) }).await.unwrap();
    let a = &r.audio;
    println!(
        "[소리] RTP {} 손실 {} 디코드 {} 오류 {} 첫 패킷 {:?}ms 최대 {:.3} RMS {:.3} 소리 프레임 {}",
        a.rtp_packets, a.lost_packets, a.decoded, a.decode_errors, a.first_packet_ms, a.peak, a.rms, a.loud_frames
    );
    assert!(r.ok(), "{:?}", r.errors);
    assert!(a.track && a.offered);
    assert_eq!(a.codec.to_ascii_lowercase(), "audio/opus");
    // 4초면 20ms 패킷 ~200개. 디버그 빌드는 openh264·webrtc 가 -O0 라 느려 기준을 낮춘다
    let need = if cfg!(debug_assertions) { 25 } else { 150 };
    assert!(a.rtp_packets >= need, "20ms 패킷 {need}개 이상: {}", a.rtp_packets);
    assert_eq!(a.lost_packets, 0);
    assert_eq!(a.decode_errors, 0);
    assert_eq!(a.decoded, a.rtp_packets);
    assert!((0.25..0.45).contains(&a.peak), "사인파 진폭 0.316 근처: {}", a.peak);
    assert!((0.18..0.27).contains(&a.rms), "사인파 RMS 0.223 근처: {}", a.rms);
    assert!(a.loud_frames * 10 >= a.decoded * 9, "대부분 프레임에 소리: {}/{}", a.loud_frames, a.decoded);
    let on = r.control.iter().any(|c| matches!(c, taildesk_agent_core::proto::AgentControl::Audio { on: true, available: true }));
    assert!(on, "audio on 응답");
    let m = &r.media.last().expect("media 상태").1;
    assert!(m.audio && !m.audio_source.is_empty(), "{m:?}");

    // 시청자가 나가면 소리 캡처도 멈춘다
    assert!(wait_until(5.0, || !agent.probe.stats().audio_on).await, "소리 캡처 멈춤");
    let sent = agent.probe.stats().audio_packets;
    assert!(sent >= a.rtp_packets, "보낸 {sent} ≥ 받은 {}", a.rtp_packets);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(agent.probe.stats().audio_packets, sent, "멈춘 뒤 더 보내지 않음");
    agent.stop().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn abr_reacts_to_loss() {
    common::init_log();
    let agent = Agent::start(false).await;
    let url = agent.ws();
    let cap = agent.json("/api/info").await["media"]["targetBitrate"].as_u64().unwrap() as u32;
    assert!(cap >= 1_000_000, "{cap}");

    // 2초 뒤부터 5초 동안 영상 RTP 20% 버림 → 내려감, 그 뒤 손실 0 이 5초 넘게 이어지면 → 올라감
    let loss = LossPlan { rate: 0.2, start: 2.0, secs: 5.0 };
    let r = testclient::run(Options { loss: Some(loss), ..opts(&url, "손실", 17.0) }).await.unwrap();
    let hist = r.target_history();
    println!(
        "[자동 화질] 버린 RTP {} / 받은 {} · 목표 변화 {}",
        r.injected_drops,
        r.rtp_packets,
        hist.iter().map(|(t, b)| format!("{:.1}s {}k", *t as f64 / 1000.0, b / 1000)).collect::<Vec<_>>().join(" → ")
    );
    assert!(r.connected, "{:?}", r.errors);
    assert!(r.injected_drops >= 5, "손실 주입이 돼야 함: {}", r.injected_drops);
    let (min_at, min) = hist.iter().copied().min_by_key(|x| x.1).unwrap();
    assert!(min <= cap * 7 / 10, "손실 20% 면 목표가 내려가야 함: 상한 {cap}, 최저 {min}");
    assert!(min_at < 11_000, "손실 구간(2~7초) 근처에서 내려감: {min_at}ms");
    let last = hist.last().unwrap().1;
    assert!(last > min, "손실이 멈추면 다시 올라가야 함: 최저 {min}, 마지막 {last}");
    let worst_loss = r.media.iter().map(|(_, m)| m.loss).fold(0.0, f64::max);
    assert!(worst_loss > 0.05, "media 에 손실률이 보여야 함: {worst_loss}");
    assert!(agent.probe.stats().encoding_updates >= 2, "SetEncoding 으로 인코더에 전달");
    agent.stop().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rtt_from_receiver_reports() {
    common::init_log();
    let agent = Agent::start(false).await;
    let url = agent.ws();

    // 클라이언트가 받은 SR 을 150ms 늦게 처리 → RR 의 DLSR 이 그만큼 짧아져 에이전트가 재는 RTT ≈ 150ms
    let client = tokio::spawn(testclient::run(Options { rtcp_delay_ms: 150, ..opts(&url, "지연", 8.0) }));
    let mut seen = 0;
    for _ in 0..60 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        seen = agent.json("/api/info").await["media"]["rttMs"].as_u64().unwrap_or(0);
        if seen > 0 {
            break;
        }
    }
    let r = client.await.unwrap().unwrap();
    let rtts: Vec<u32> = r.media.iter().map(|(_, m)| m.rtt_ms).collect();
    println!("[RTT] /api/info {seen}ms · 클라이언트가 받은 media RTT {rtts:?}");
    assert!(r.ok(), "{:?}", r.errors);
    assert!((100..400).contains(&seen), "/api/info 의 RTT 가 주입한 지연(150ms) 근처여야 함: {seen}");
    // 목표가 그대로여도 통계 패널용 media 가 다시 와서 RTT 가 보여야 함
    assert!(rtts.iter().any(|&ms| (100..400).contains(&ms)), "클라이언트에 RTT 가 전달돼야 함: {rtts:?}");
    agent.stop().await.unwrap();
}
