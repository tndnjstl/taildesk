//! WebRTC 공통 설정: MediaEngine(H.264·Opus 고정 PT), SettingEngine(테일넷 후보만, mDNS 끔), 영상·소리 트랙.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use webrtc::api::interceptor_registry::{configure_nack, configure_rtcp_reports};
use webrtc::api::media_engine::{MediaEngine, MIME_TYPE_H264, MIME_TYPE_OPUS};
use webrtc::api::setting_engine::SettingEngine;
use webrtc::api::{APIBuilder, API};
use webrtc::ice::mdns::MulticastDnsMode;
use webrtc::ice::network_type::NetworkType;
use webrtc::ice_transport::ice_gathering_state::RTCIceGatheringState;
use webrtc::interceptor::registry::Registry;
use webrtc::peer_connection::RTCPeerConnection;
use webrtc::rtp_transceiver::RTCPFeedback;
use webrtc::rtp_transceiver::rtp_codec::{RTCRtpCodecCapability, RTCRtpCodecParameters, RTCRtpHeaderExtensionCapability, RTPCodecType};
use webrtc::track::track_local::track_local_static_sample::TrackLocalStaticSample;

/// 브라우저 공통 지원 H.264 (Constrained Baseline 3.1, 패킷화 모드 1).
pub const H264_FMTP: &str = "packetization-mode=1;profile-level-id=42e01f;level-asymmetry-allowed=1";
/// 고정 페이로드 타입 (에이전트가 offer 하므로 클라가 그대로 따른다)
pub const H264_PT: u8 = 102;
/// (media 추가) 원격 소리: Opus 48kHz 스테레오. 페이로드 타입은 브라우저 관례대로 111.
pub const OPUS_PT: u8 = 111;
pub const OPUS_FMTP: &str = "minptime=10;useinbandfec=1;stereo=1;sprop-stereo=1";
/// 지연 최소화: 브라우저가 받은 프레임을 바로 그리게 한다 (크롬 원격 데스크톱과 같은 방식)
pub const PLAYOUT_DELAY_URI: &str = "http://www.webrtc.org/experiments/rtp-hdrext/playout-delay";

pub fn h264_capability() -> RTCRtpCodecCapability {
    RTCRtpCodecCapability {
        mime_type: MIME_TYPE_H264.to_owned(),
        clock_rate: 90_000,
        channels: 0,
        sdp_fmtp_line: H264_FMTP.to_owned(),
        rtcp_feedback: vec![
            RTCPFeedback { typ: "ccm".into(), parameter: "fir".into() },
            RTCPFeedback { typ: "nack".into(), parameter: "".into() },
            RTCPFeedback { typ: "nack".into(), parameter: "pli".into() },
        ],
    }
}

pub fn opus_capability() -> RTCRtpCodecCapability {
    RTCRtpCodecCapability { mime_type: MIME_TYPE_OPUS.to_owned(), clock_rate: 48_000, channels: 2, sdp_fmtp_line: OPUS_FMTP.to_owned(), rtcp_feedback: vec![] }
}

/// H.264 + Opus 를 등록한 MediaEngine (에이전트·시험 클라이언트 공통).
pub fn media_engine() -> anyhow::Result<MediaEngine> {
    let mut m = MediaEngine::default();
    m.register_codec(RTCRtpCodecParameters { capability: h264_capability(), payload_type: H264_PT, ..Default::default() }, RTPCodecType::Video)?;
    m.register_codec(RTCRtpCodecParameters { capability: opus_capability(), payload_type: OPUS_PT, ..Default::default() }, RTPCodecType::Audio)?;
    m.register_header_extension(RTCRtpHeaderExtensionCapability { uri: PLAYOUT_DELAY_URI.to_owned() }, RTPCodecType::Video, None)?;
    Ok(m)
}

/// 에이전트용 API. `allow_any_ip` 가 아니면 테일넷·루프백 후보만 만든다.
pub fn build_api(allow_any_ip: bool) -> anyhow::Result<API> {
    let mut m = media_engine()?;
    let mut reg = Registry::new();
    reg = configure_nack(reg, &mut m);
    reg = configure_rtcp_reports(reg);
    let mut s = SettingEngine::default();
    s.set_ip_filter(Box::new(move |ip: IpAddr| allow_any_ip || taildesk_proto::net::is_allowed(ip)));
    s.set_include_loopback_candidate(true);
    // 브라우저 mDNS(.local) 후보는 풀지 않는다 → 브라우저의 연결 확인 요청이 오면 prflx 로 연결됨
    s.set_ice_multicast_dns_mode(MulticastDnsMode::Disabled);
    s.set_network_types(vec![NetworkType::Udp4, NetworkType::Udp6]);
    // prflx 후보밖에 없는 경우(브라우저)에도 바로 지명하도록 대기 시간 0
    s.set_host_acceptance_min_wait(Some(Duration::ZERO));
    s.set_prflx_acceptance_min_wait(Some(Duration::ZERO));
    // 끊김 감지: 5초 응답 없으면 disconnected, 15초면 failed
    s.set_ice_timeouts(Some(Duration::from_secs(5)), Some(Duration::from_secs(15)), Some(Duration::from_secs(2)));
    // 데이터 채널은 detach 해서 직접 읽는다 (signaling::read_detached — 기본 읽기 버퍼 65535 바이트 문제)
    s.detach_data_channels();
    Ok(APIBuilder::new().with_media_engine(m).with_interceptor_registry(reg).with_setting_engine(s).build())
}

/// 모든 PeerConnection 이 공유하는 영상 트랙 (인코딩 1회 → 팬아웃).
pub fn video_track() -> Arc<TrackLocalStaticSample> {
    Arc::new(TrackLocalStaticSample::new(h264_capability(), "screen".to_owned(), "taildesk".to_owned()))
}

/// (media 추가) 세션마다 따로 두는 소리 트랙 — 소리를 켠 세션에만 패킷을 쓴다.
///
/// 스트림 id 를 영상("taildesk")과 다르게 둔다 — 같으면 브라우저가 립싱크를 맞추려고
/// 영상 재생을 소리 지터 버퍼만큼 늦출 수 있다 (원격 데스크톱은 영상 지연이 더 중요).
pub fn audio_track() -> Arc<TrackLocalStaticSample> {
    Arc::new(TrackLocalStaticSample::new(opus_capability(), "audio".to_owned(), "taildesk-audio".to_owned()))
}

/// PeerConnection 안전하게 닫기.
///
/// webrtc-ice 0.12 는 후보 수집(gathering) 도중에 닫으면, 닫힌 뒤에 수집된 후보(UDP 소켓 + 수신 태스크)를
/// 영영 닫지 않는다 (`add_candidate` 가 닫힘 여부를 확인하지 않음). 접속 직후 끊기는 클라가 몇 주 쌓이면
/// 소켓·태스크가 샌다 → 수집 중이면 끝날 때까지(최대 3초, 호스트 후보뿐이라 보통 수 ms) 기다렸다가 닫는다.
pub async fn close_pc(pc: &RTCPeerConnection) {
    if pc.ice_gathering_state() == RTCIceGatheringState::Gathering {
        let mut done = pc.gathering_complete_promise().await;
        let _ = tokio::time::timeout(Duration::from_secs(3), done.recv()).await;
    }
    if tokio::time::timeout(Duration::from_secs(5), pc.close()).await.is_err() {
        tracing::warn!("PeerConnection 닫기 시간 초과");
    }
}

/// ICE 후보 문자열에서 주소 부분. ("candidate:1 1 udp 2122260223 100.1.2.3 5000 typ host …")
pub fn candidate_address(c: &str) -> Option<&str> {
    let c = c.strip_prefix("a=").unwrap_or(c);
    let mut it = c.split_whitespace();
    it.next()?; // candidate:foundation
    it.next()?; // component
    it.next()?; // transport
    it.next()?; // priority
    it.next()
}

/// SDP 첫 번째 `a=mid:` 값.
pub fn first_mid(sdp: &str) -> Option<String> {
    sdp.lines().find_map(|l| l.trim().strip_prefix("a=mid:").map(|m| m.trim().to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn candidate_parse() {
        assert_eq!(candidate_address("candidate:1 1 udp 2122260223 100.64.1.2 5000 typ host"), Some("100.64.1.2"));
        assert_eq!(candidate_address("candidate:1 1 udp 2122260223 abcd.local 5000 typ host"), Some("abcd.local"));
        assert_eq!(candidate_address(""), None);
        assert_eq!(first_mid("v=0\r\nm=video 9\r\na=mid:0\r\na=mid:1\r\n").as_deref(), Some("0"));
    }
}
