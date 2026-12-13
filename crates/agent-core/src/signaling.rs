//! `GET /ws` 시그널링 + 세션 하나(= WebSocket 하나 + RTCPeerConnection 하나).
//!
//! 끊긴 연결 정리 (몇 주 무중단 실행 대비):
//! - WebSocket: 15초마다 ping, 45초 동안 아무것도 못 받으면 종료 (폰 잠자기·네트워크 단절)
//! - WebSocket 쓰기가 10초 넘게 막히면 종료
//! - WebRTC: 30초 안에 연결 못 하면 종료, `disconnected` 10초 지속 또는 `failed` 면 종료
//! - control 채널: 보내기가 10초 넘게 막히거나 대기열(1024개)이 차면 종료.
//!   webrtc-sctp 는 보내기 대기열이 128KB 를 넘으면 `send` 가 상대의 ACK 를 기다리며 멈춘다.
//!   그래서 control 송신은 별도 태스크([`ctl_sender`])가 맡고, 세션 루프는 절대 막히지 않는다
//!   (막히면 ICE 끊김 이벤트도 못 받아 멈춘 클라이언트가 정리되지 않는다).
//! - 어떤 경로로 끝나든 [`ViewerGuard`] 가 세션을 목록에서 빼고(→ 배너·세션 목록 갱신, StopStream) PC 를 닫는다.
//!
//! 전송: 직접 온 WebSocket([`ws_handler`]) 과 TailDesk 서버 경유([`run_relayed`], `link.rs`) 가 같은 세션 코드를 쓴다
//! ([`SigSink`]/[`SigStream`] — axum WebSocket 메시지 모양의 Sink/Stream).

use std::collections::HashSet;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, State};
use axum::response::Response;
use base64::Engine;
use bytes::Bytes;
use futures::{Sink, SinkExt, Stream, StreamExt};
use taildesk_proto::{
    now_ms, AgentControl, AgentSignal, ClientControl, ClientInfo, ClientSignal, CursorShape, IceCandidate, InputEvent, SessionInfo, SessionKind, DC_CONTROL,
    DC_FILE, DC_FS, DC_INPUT,
};
use tokio::sync::mpsc;
use webrtc::data_channel::data_channel_init::RTCDataChannelInit;
use webrtc::data_channel::RTCDataChannel;
use webrtc::ice_transport::ice_candidate::{RTCIceCandidate, RTCIceCandidateInit};
use webrtc::peer_connection::configuration::RTCConfiguration;
use webrtc::peer_connection::peer_connection_state::RTCPeerConnectionState;
use webrtc::peer_connection::sdp::session_description::RTCSessionDescription;
use webrtc::peer_connection::RTCPeerConnection;
use webrtc::rtcp::payload_feedbacks::full_intra_request::FullIntraRequest;
use webrtc::rtcp::payload_feedbacks::picture_loss_indication::PictureLossIndication;
use webrtc::rtcp::receiver_report::ReceiverReport;
use webrtc::rtcp::sender_report::SenderReport;
use webrtc::rtp_transceiver::rtp_transceiver_direction::RTCRtpTransceiverDirection;
use webrtc::rtp_transceiver::RTCRtpTransceiverInit;
use webrtc::track::track_local::TrackLocal;

use crate::core::{new_session_id, Core, SessionMsg};
use crate::files::{file_task, FileMsg};
use crate::fsmgr::{fs_task, FsIn};
use crate::rtc::{candidate_address, first_mid};
use crate::sysinfo::{truncate, who};
use crate::tailscale::Whois;

const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const PING_EVERY: Duration = Duration::from_secs(15);
const RX_TIMEOUT: Duration = Duration::from_secs(45);
const DISCONNECTED_GRACE: Duration = Duration::from_secs(10);
const WS_SEND_TIMEOUT: Duration = Duration::from_secs(10);
const CHECK_EVERY: Duration = Duration::from_secs(1);
/// 세션별로 기억하는 커서 id 상한 (넘으면 비우고 다시 보냄)
const MAX_KNOWN_CURSORS: usize = 64;
/// 원격 설명 전에 쌓아 두는 ICE 후보 상한
const MAX_QUEUED_ICE: usize = 64;
/// control 채널이 이만큼 밀려 있으면 커서 위치는 건너뜀
const CPOS_SKIP_BUFFERED: usize = 32 * 1024;
/// control 송신 대기열 길이 (차면 상대가 멈춘 것으로 보고 세션 종료)
const CTL_QUEUE: usize = 1024;
/// control 메시지 하나 보내기 제한 시간
const CTL_SEND_TIMEOUT: Duration = Duration::from_secs(10);
/// 데이터 채널 읽기 버퍼 (메시지 하나의 최대 크기)
const DC_READ_BUF: usize = 256 * 1024;

/// 시그널링 보내는 쪽 (직접 WebSocket 의 SplitSink, 또는 서버 중계 채널)
pub(crate) type SigSink = Pin<Box<dyn Sink<Message, Error = axum::Error> + Send>>;
/// 시그널링 받는 쪽 (직접 WebSocket 의 SplitStream, 또는 서버 중계 채널)
pub(crate) type SigStream = Pin<Box<dyn Stream<Item = Result<Message, axum::Error>> + Send>>;

pub async fn ws_handler(State(core): State<Arc<Core>>, ConnectInfo(addr): ConnectInfo<SocketAddr>, ws: WebSocketUpgrade) -> Response {
    ws.max_message_size(1 << 20).on_upgrade(move |socket| run_session(core, socket, addr))
}

/// 콜백 → 세션 루프
enum Ev {
    PcState(RTCPeerConnectionState),
    LocalIce(RTCIceCandidateInit),
    CtlOpen,
    Ctl(Bytes),
}

/// 세션이 어떻게 끝나든 목록에서 빼기
struct ViewerGuard {
    core: Arc<Core>,
    id: String,
}

impl Drop for ViewerGuard {
    fn drop(&mut self) {
        self.core.remove_viewer(&self.id);
    }
}

struct WsOut {
    tx: SigSink,
}

impl WsOut {
    async fn send(&mut self, sig: &AgentSignal) -> bool {
        let Ok(text) = serde_json::to_string(sig) else { return false };
        matches!(tokio::time::timeout(WS_SEND_TIMEOUT, self.tx.send(Message::Text(text.into()))).await, Ok(Ok(())))
    }

    async fn close(&mut self) {
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            let _ = self.tx.send(Message::Close(None)).await;
            let _ = self.tx.close().await;
        })
        .await;
    }
}

async fn read_hello(rx: &mut SigStream) -> Option<(ClientInfo, bool)> {
    while let Some(m) = rx.next().await {
        match m.ok()? {
            Message::Text(t) => match serde_json::from_str::<ClientSignal>(t.as_str()) {
                Ok(ClientSignal::Hello { client, view_only, .. }) => return Some((client, view_only)),
                Ok(ClientSignal::Bye) => return None,
                _ => continue,
            },
            Message::Close(_) => return None,
            _ => continue,
        }
    }
    None
}

fn sanitize_client(c: ClientInfo) -> ClientInfo {
    ClientInfo { name: truncate(&c.name, 64), platform: truncate(&c.platform, 16), app: truncate(&c.app, 16) }
}

pub async fn run_session(core: Arc<Core>, socket: WebSocket, addr: SocketAddr) {
    let ip = taildesk_proto::net::canonical(addr.ip());
    let (wtx, wrx) = socket.split();
    run_io(core, Box::pin(wtx), Box::pin(wrx), ip, None).await;
}

/// TailDesk 서버가 중계한 세션. 접속자 신원(`whois`)은 서버가 tailscale whois 로 확인해 준 값을 그대로 쓴다.
pub(crate) async fn run_relayed(core: Arc<Core>, tx: SigSink, rx: SigStream, ip: IpAddr, whois: Whois) {
    run_io(core, tx, rx, taildesk_proto::net::canonical(ip), Some(whois)).await;
}

async fn run_io(core: Arc<Core>, wtx: SigSink, mut wrx: SigStream, ip: IpAddr, relayed: Option<Whois>) {
    let mut out = WsOut { tx: wtx };

    let Ok(Some((client, view_only))) = tokio::time::timeout(HELLO_TIMEOUT, read_hello(&mut wrx)).await else {
        tracing::debug!("{ip}: hello 없이 끊김");
        out.close().await;
        return;
    };
    let whois = match relayed {
        Some(w) => w,
        None => core.ts.whois(ip).await,
    };
    let id = new_session_id();
    let t = now_ms();
    let info = SessionInfo {
        id: id.clone(),
        kind: SessionKind::Viewer,
        device: whois.device.clone(),
        user: whois.user.clone(),
        addr: ip.to_string(),
        client: sanitize_client(client),
        view_only,
        since: t,
        last_active: t,
    };
    let (stx, srx) = mpsc::unbounded_channel();
    if let Err(e) = core.add_viewer(info.clone(), stx) {
        out.send(&AgentSignal::Error { message: e }).await;
        out.close().await;
        return;
    }
    let guard = ViewerGuard { core: core.clone(), id: id.clone() };
    if !out.send(&AgentSignal::Welcome { session_id: id.clone(), host: core.host_info(), you: info.clone() }).await {
        out.close().await;
        return;
    }

    let (ev_tx, ev_rx) = mpsc::unbounded_channel();
    let pc = match setup_pc(&core, &id, ev_tx).await {
        Ok(p) => p,
        Err(e) => {
            tracing::error!("세션 {id}: WebRTC 준비 실패: {e:#}");
            out.send(&AgentSignal::Error { message: format!("WebRTC 준비 실패: {e}") }).await;
            out.close().await;
            return;
        }
    };

    let end = drive(&core, &id, &pc, &mut out, wrx, srx, ev_rx, ip).await;
    if let Some(sig) = end {
        out.send(&sig).await;
    }
    out.close().await;
    drop(guard); // 목록에서 빼기 → 배너·세션 목록 갱신, 필요하면 StopStream
    pc.file_task.abort();
    pc.fs_task.abort();
    pc.rtcp_task.abort();
    pc.audio_rtcp_task.abort();
    pc.ctl_task.abort();
    for r in pc.readers.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
        r.abort();
    }
    crate::rtc::close_pc(&pc.pc).await;
}

struct Peer {
    pc: Arc<RTCPeerConnection>,
    ctl: CtlOut,
    ctl_task: tokio::task::JoinHandle<()>,
    file_task: tokio::task::JoinHandle<()>,
    /// 파일 관리자 (fs 채널)
    fs_task: tokio::task::JoinHandle<()>,
    rtcp_task: tokio::task::JoinHandle<()>,
    /// (media) 소리 송신기의 RTCP 읽기 (읽어 줘야 인터셉터가 돈다)
    audio_rtcp_task: tokio::task::JoinHandle<()>,
    readers: Readers,
}

/// detach 한 데이터 채널의 읽기 태스크들 (세션 끝에 abort)
type Readers = Arc<std::sync::Mutex<Vec<tokio::task::AbortHandle>>>;

/// 데이터 채널이 열리면 detach 해서 큰 버퍼로 직접 읽는다.
///
/// webrtc-rs 0.12 의 기본 읽기 루프는 버퍼가 65535 바이트라, 정확히 64KiB(65536) 메시지가 오면
/// 채널을 닫아 버린다. 우리 SDP 에는 `a=max-message-size` 가 없으므로 브라우저는 64KiB 까지 보낼 수 있다.
fn read_detached<F, Fut>(dc: &Arc<RTCDataChannel>, readers: &Readers, on_open: Option<Box<dyn Fn() + Send + Sync>>, on_msg: F)
where
    F: Fn(Bytes, bool) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let weak = Arc::downgrade(dc);
    let readers = readers.clone();
    let on_msg = Arc::new(on_msg);
    dc.on_open(Box::new(move || {
        let weak = weak.clone();
        let readers = readers.clone();
        let on_msg = on_msg.clone();
        if let Some(f) = &on_open {
            f();
        }
        Box::pin(async move {
            let Some(dc) = weak.upgrade() else { return };
            let raw = match dc.detach().await {
                Ok(r) => r,
                Err(e) => {
                    tracing::warn!("데이터 채널 {} detach 실패: {e}", dc.label());
                    return;
                }
            };
            let label = dc.label().to_string();
            let task = tokio::spawn(async move {
                let mut buf = vec![0u8; DC_READ_BUF];
                loop {
                    match raw.read_data_channel(&mut buf).await {
                        // (0, false) = 스트림 끝 (빈 바이너리 메시지와 구분 불가 — webrtc-rs 기본 루프와 같은 처리)
                        Ok((0, false)) => break,
                        Ok((n, is_string)) => on_msg(Bytes::copy_from_slice(&buf[..n]), is_string).await,
                        Err(e) => {
                            tracing::debug!("데이터 채널 {label} 읽기 끝: {e}");
                            break;
                        }
                    }
                }
            });
            readers.lock().unwrap_or_else(|e| e.into_inner()).push(task.abort_handle());
        })
    }));
}

/// control 채널 보내기 창구. 막히지 않는다(넘치면 `stalled` 표시).
struct CtlOut {
    tx: mpsc::Sender<(bool, String)>,
    stalled: Arc<AtomicBool>,
}

impl CtlOut {
    fn send(&self, msg: &AgentControl) {
        let cpos = matches!(msg, AgentControl::Cpos { .. });
        // 밀려 있으면 커서 위치는 버림 (다음 위치가 곧 온다)
        if cpos && self.tx.capacity() < CTL_QUEUE / 2 {
            return;
        }
        let Ok(t) = serde_json::to_string(msg) else { return };
        if self.tx.try_send((cpos, t)).is_err() {
            self.stalled.store(true, Ordering::Relaxed);
        }
    }

    fn stalled(&self) -> bool {
        self.stalled.load(Ordering::Relaxed)
    }
}

async fn ctl_sender(dc: Arc<RTCDataChannel>, mut rx: mpsc::Receiver<(bool, String)>, stalled: Arc<AtomicBool>) {
    while let Some((cpos, t)) = rx.recv().await {
        if cpos && dc.buffered_amount().await > CPOS_SKIP_BUFFERED {
            continue;
        }
        match tokio::time::timeout(CTL_SEND_TIMEOUT, dc.send_text(t)).await {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => tracing::debug!("control 보내기 실패: {e}"),
            Err(_) => {
                stalled.store(true, Ordering::Relaxed);
                return;
            }
        }
    }
}

async fn setup_pc(core: &Arc<Core>, id: &str, ev_tx: mpsc::UnboundedSender<Ev>) -> anyhow::Result<Peer> {
    // ICE 서버 = TailDesk 서버의 TURN (서버에 연결돼 있을 때만, 없으면 빈 목록 → 테일넷 직접 연결만)
    let pc = Arc::new(core.api.new_peer_connection(RTCConfiguration { ice_servers: core.link.ice_servers(), ..Default::default() }).await?);
    let track: Arc<dyn TrackLocal + Send + Sync> = core.video.clone();
    let tr = pc
        .add_transceiver_from_track(track, Some(RTCRtpTransceiverInit { direction: RTCRtpTransceiverDirection::Sendonly, send_encodings: vec![] }))
        .await?;
    // PLI/FIR → 키프레임. 송신이 시작되지 않은 채 닫히면 read_rtcp 가 영영 안 끝날 수 있으므로
    // (webrtc-rs Notify 경쟁) 세션이 끝날 때 직접 abort 한다.
    // (media) 수신 보고(RR)의 영상 SSRC 블록 → 자동 화질
    let sender = tr.sender().await;
    let video_ssrc = sender.get_parameters().await.encodings.first().map(|e| e.ssrc);
    let rtcp_task = {
        let core = core.clone();
        let id = id.to_string();
        tokio::spawn(async move {
            while let Ok((pkts, _)) = sender.read_rtcp().await {
                for p in pkts {
                    let any = p.as_any();
                    if any.is::<PictureLossIndication>() || any.is::<FullIntraRequest>() {
                        core.request_keyframe();
                    } else if let Some(rr) = any.downcast_ref::<ReceiverReport>() {
                        for r in rr.reports.iter().filter(|r| Some(r.ssrc) == video_ssrc) {
                            core.report_rtcp(&id, r);
                        }
                    } else if let Some(sr) = any.downcast_ref::<SenderReport>() {
                        for r in sr.reports.iter().filter(|r| Some(r.ssrc) == video_ssrc) {
                            core.report_rtcp(&id, r);
                        }
                    }
                }
            }
        })
    };
    // (media) 소리: 세션 전용 트랙 (소리를 켰을 때만 패킷이 간다). 구버전 클라는 m=audio 를 받기만 하고 무시한다.
    let audio_track: Arc<dyn TrackLocal + Send + Sync> = core.viewer_audio_track(id).ok_or_else(|| anyhow::anyhow!("세션 없음"))?;
    let atr = pc
        .add_transceiver_from_track(audio_track, Some(RTCRtpTransceiverInit { direction: RTCRtpTransceiverDirection::Sendonly, send_encodings: vec![] }))
        .await?;
    let audio_sender = atr.sender().await;
    let audio_rtcp_task = tokio::spawn(async move { while audio_sender.read_rtcp().await.is_ok() {} });

    let ordered = || Some(RTCDataChannelInit { ordered: Some(true), ..Default::default() });
    let input = pc.create_data_channel(DC_INPUT, ordered()).await?;
    let control = pc.create_data_channel(DC_CONTROL, ordered()).await?;
    let file = pc.create_data_channel(DC_FILE, ordered()).await?;

    let readers: Readers = Default::default();
    {
        let core = core.clone();
        let id = id.to_string();
        read_detached(&input, &readers, None, move |data, is_string| {
            if is_string {
                match serde_json::from_slice::<InputEvent>(&data) {
                    Ok(ev) => core.viewer_input(&id, ev),
                    Err(e) => tracing::debug!("input 해석 실패: {e}"),
                }
            }
            async {}
        });
    }
    {
        let tx = ev_tx.clone();
        let opened = ev_tx.clone();
        read_detached(&control, &readers, Some(Box::new(move || drop(opened.send(Ev::CtlOpen)))), move |data, is_string| {
            if is_string {
                let _ = tx.send(Ev::Ctl(data));
            }
            async {}
        });
    }
    let (ftx, frx) = mpsc::channel::<FileMsg>(64);
    read_detached(&file, &readers, None, move |data, is_string| {
        let ftx = ftx.clone();
        async move {
            let msg = if is_string { FileMsg::Text(data) } else { FileMsg::Binary(data) };
            // 디스크가 느리면 여기서 기다림 → SCTP 수신이 늦어져 보내는 쪽이 속도를 줄인다
            let _ = ftx.send(msg).await;
        }
    });
    let file_task = tokio::spawn(file_task(core.clone(), id.to_string(), frx));

    // 파일 관리자: 같은 채널로 응답·내려받기 데이터를 보낸다 (detach 해도 RTCDataChannel::send 는 그대로 동작)
    let fs = pc.create_data_channel(DC_FS, ordered()).await?;
    let (fstx, fsrx) = mpsc::channel::<FsIn>(64);
    read_detached(&fs, &readers, None, move |data, is_string| {
        let fstx = fstx.clone();
        async move {
            let msg = if is_string { FsIn::Text(data) } else { FsIn::Binary(data) };
            let _ = fstx.send(msg).await;
        }
    });
    let fs_task = tokio::spawn(fs_task(core.clone(), id.to_string(), fs, fsrx));

    {
        let tx = ev_tx.clone();
        pc.on_peer_connection_state_change(Box::new(move |s| {
            let _ = tx.send(Ev::PcState(s));
            Box::pin(async {})
        }));
        let tx = ev_tx;
        pc.on_ice_candidate(Box::new(move |c: Option<RTCIceCandidate>| {
            if let Some(c) = c {
                if let Ok(j) = c.to_json() {
                    let _ = tx.send(Ev::LocalIce(j));
                }
            }
            Box::pin(async {})
        }));
    }
    let (ctx, crx) = mpsc::channel(CTL_QUEUE);
    let stalled = Arc::new(AtomicBool::new(false));
    let ctl_task = tokio::spawn(ctl_sender(control, crx, stalled.clone()));
    Ok(Peer { pc, ctl: CtlOut { tx: ctx, stalled }, ctl_task, file_task, fs_task, rtcp_task, audio_rtcp_task, readers })
}

/// 원격 후보 걸러내기: 빈 후보·mDNS(.local)·허용되지 않은 주소는 버린다.
fn accept_remote_candidate(c: &IceCandidate, allow_any: bool) -> bool {
    if c.candidate.trim().is_empty() {
        return false;
    }
    match candidate_address(&c.candidate) {
        Some(a) if a.ends_with(".local") => false,
        Some(a) => match a.trim_matches(|ch| ch == '[' || ch == ']').parse::<IpAddr>() {
            Ok(ip) => allow_any || taildesk_proto::net::is_allowed(ip),
            Err(_) => false,
        },
        None => false,
    }
}

fn cursor_msg(shape: &CursorShape) -> AgentControl {
    AgentControl::Cursor {
        id: shape.id.clone(),
        png: base64::engine::general_purpose::STANDARD.encode(&shape.png),
        hx: shape.hx,
        hy: shape.hy,
        w: shape.w,
        h: shape.h,
    }
}

#[allow(clippy::too_many_arguments)]
async fn drive(
    core: &Arc<Core>,
    id: &str,
    peer: &Peer,
    out: &mut WsOut,
    mut wrx: SigStream,
    mut srx: mpsc::UnboundedReceiver<SessionMsg>,
    mut ev_rx: mpsc::UnboundedReceiver<Ev>,
    ip: IpAddr,
) -> Option<AgentSignal> {
    let pc = &peer.pc;
    let ctl = &peer.ctl;

    // offer
    let sdp = async {
        let offer = pc.create_offer(None).await?;
        pc.set_local_description(offer.clone()).await?;
        anyhow::Ok(pc.local_description().await.map(|d| d.sdp).unwrap_or(offer.sdp))
    }
    .await;
    let sdp = match sdp {
        Ok(s) => s,
        Err(e) => return Some(AgentSignal::Error { message: format!("offer 생성 실패: {e}") }),
    };
    let mid = first_mid(&sdp);
    if !out.send(&AgentSignal::Offer { sdp }).await {
        return None;
    }

    let allow_any = core.cfg.allow_any_ip;
    let mut remote_set = false;
    let mut queued: Vec<RTCIceCandidateInit> = Vec::new();
    let mut known_cursors: HashSet<String> = HashSet::new();
    let mut ctl_open = false;
    let mut connected = false;
    let started = Instant::now();
    let mut last_rx = Instant::now();
    let mut last_ping = Instant::now();
    let mut disconnected_since: Option<Instant> = None;
    let mut check = tokio::time::interval(CHECK_EVERY);
    check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            m = wrx.next() => {
                let Some(Ok(m)) = m else { return None };
                last_rx = Instant::now();
                match m {
                    Message::Text(t) => match serde_json::from_str::<ClientSignal>(t.as_str()) {
                        Ok(ClientSignal::Answer { sdp }) => {
                            let r = async {
                                pc.set_remote_description(RTCSessionDescription::answer(sdp)?).await?;
                                anyhow::Ok(())
                            }.await;
                            if let Err(e) = r {
                                return Some(AgentSignal::Error { message: format!("answer 를 적용할 수 없습니다: {e}") });
                            }
                            remote_set = true;
                            for c in queued.drain(..) {
                                if let Err(e) = pc.add_ice_candidate(c).await {
                                    tracing::debug!("ICE 후보 추가 실패: {e}");
                                }
                            }
                        }
                        Ok(ClientSignal::Ice { candidate }) => {
                            if accept_remote_candidate(&candidate, allow_any) {
                                let init = RTCIceCandidateInit {
                                    candidate: candidate.candidate,
                                    sdp_mid: candidate.sdp_mid,
                                    sdp_mline_index: candidate.sdp_mline_index,
                                    username_fragment: candidate.username_fragment,
                                };
                                if remote_set {
                                    if let Err(e) = pc.add_ice_candidate(init).await {
                                        tracing::debug!("ICE 후보 추가 실패: {e}");
                                    }
                                } else if queued.len() < MAX_QUEUED_ICE {
                                    queued.push(init);
                                }
                            }
                        }
                        Ok(ClientSignal::Bye) => return None,
                        Ok(ClientSignal::Hello { .. }) => {}
                        Err(e) => tracing::debug!("세션 {id}: 알 수 없는 시그널: {e}"),
                    },
                    Message::Close(_) => return None,
                    _ => {}
                }
            }
            ev = ev_rx.recv() => {
                let Some(ev) = ev else { return None };
                match ev {
                    Ev::LocalIce(c) => {
                        let sig = AgentSignal::Ice { candidate: IceCandidate {
                            candidate: c.candidate,
                            sdp_mid: mid.clone().or(c.sdp_mid),
                            sdp_mline_index: Some(0),
                            username_fragment: c.username_fragment,
                        }};
                        if !out.send(&sig).await {
                            return None;
                        }
                    }
                    Ev::PcState(s) => {
                        tracing::debug!("세션 {id}: PeerConnection {s}");
                        match s {
                            RTCPeerConnectionState::Connected => {
                                if !connected {
                                    tracing::info!("세션 {id}: WebRTC 연결됨 ({} ms)", started.elapsed().as_millis());
                                }
                                connected = true;
                                disconnected_since = None;
                                core.viewer_connected(id);
                            }
                            RTCPeerConnectionState::Disconnected => {
                                disconnected_since.get_or_insert_with(Instant::now);
                            }
                            RTCPeerConnectionState::Failed => {
                                return Some(AgentSignal::Error { message: "WebRTC 연결이 끊어졌습니다".into() });
                            }
                            RTCPeerConnectionState::Closed => return None,
                            _ => {}
                        }
                    }
                    Ev::CtlOpen => {
                        ctl_open = true;
                        send_initial(core, id, ctl, &mut known_cursors);
                        core.send_clipboard_to(id);
                    }
                    Ev::Ctl(data) => {
                        if let Some(end) = handle_control(core, id, ctl, &data) {
                            return Some(end);
                        }
                    }
                }
            }
            m = srx.recv() => {
                let Some(m) = m else { return None };
                match m {
                    SessionMsg::Kick(reason) => return Some(AgentSignal::Kicked { reason }),
                    SessionMsg::Restart => return Some(AgentSignal::Error { message: "에이전트를 다시 시작합니다 — 잠시 뒤 자동으로 다시 연결합니다".into() }),
                    SessionMsg::Control(c) => {
                        if ctl_open {
                            ctl.send(&c);
                        }
                    }
                    SessionMsg::Cursor(shape) => {
                        if ctl_open {
                            send_cursor(ctl, &shape, &mut known_cursors);
                        }
                    }
                }
            }
            _ = check.tick() => {
                let now = Instant::now();
                if ctl.stalled() {
                    tracing::info!("세션 {id} ({ip}): control 채널이 막힘 → 정리");
                    return Some(AgentSignal::Error { message: "제어 채널이 응답하지 않아 연결을 정리합니다".into() });
                }
                if now.saturating_duration_since(last_rx) > RX_TIMEOUT {
                    tracing::info!("세션 {id} ({ip}): {}초 동안 응답 없음 → 정리", RX_TIMEOUT.as_secs());
                    return None;
                }
                if now.saturating_duration_since(last_ping) >= PING_EVERY {
                    last_ping = now;
                    if !matches!(tokio::time::timeout(WS_SEND_TIMEOUT, out.tx.send(Message::Ping(Bytes::new()))).await, Ok(Ok(()))) {
                        return None;
                    }
                }
                if !connected && now.saturating_duration_since(started) > CONNECT_TIMEOUT {
                    return Some(AgentSignal::Error { message: format!("WebRTC 연결을 {}초 안에 맺지 못했습니다", CONNECT_TIMEOUT.as_secs()) });
                }
                if let Some(t) = disconnected_since {
                    if now.saturating_duration_since(t) > DISCONNECTED_GRACE {
                        return Some(AgentSignal::Error { message: "WebRTC 연결이 끊어졌습니다 (응답 없음)".into() });
                    }
                }
            }
        }
    }
}

fn send_cursor(dc: &CtlOut, shape: &CursorShape, known: &mut HashSet<String>) {
    if known.contains(&shape.id) {
        dc.send(&AgentControl::CursorId { id: shape.id.clone() });
    } else {
        if known.len() >= MAX_KNOWN_CURSORS {
            known.clear();
        }
        known.insert(shape.id.clone());
        dc.send(&cursor_msg(shape));
    }
}

/// control 열리자마자: displays → sessions → state → quality → 커서 → viewOnly (그다음 클립보드는 따로)
fn send_initial(core: &Arc<Core>, id: &str, dc: &CtlOut, known: &mut HashSet<String>) {
    let (list, current) = core.displays();
    dc.send(&AgentControl::Displays { list, current });
    dc.send(&AgentControl::Sessions { list: core.sessions(), self_id: id.to_string() });
    dc.send(&AgentControl::State { state: core.desktop_state() });
    dc.send(&core.quality());
    // (media) 인코더·자동 화질·소리 상태
    let media = core.media_status();
    dc.send(&AgentControl::Audio { on: false, available: media.audio });
    dc.send(&AgentControl::Media(media));
    let (shape, pos) = core.cursor();
    if let Some(shape) = shape {
        send_cursor(dc, &shape, known);
    }
    if let Some((x, y, vis)) = pos {
        dc.send(&AgentControl::Cpos { x, y, vis });
    }
    dc.send(&AgentControl::ViewOnly { on: core.is_view_only(id) });
    // 추가 기능 목록·최근 채팅 등 (세션 대기열을 거쳐 이어서 감)
    core.send_feature_initial(id);
}

fn notice(level: &str, text: impl Into<String>) -> AgentControl {
    AgentControl::Notice { level: level.into(), text: text.into() }
}

fn handle_control(core: &Arc<Core>, id: &str, dc: &CtlOut, data: &[u8]) -> Option<AgentSignal> {
    let msg = match serde_json::from_slice::<ClientControl>(data) {
        Ok(m) => m,
        Err(e) => {
            tracing::debug!("세션 {id}: control 해석 실패: {e}");
            return None;
        }
    };
    match msg {
        ClientControl::Display { id: d } => {
            if !core.select_display(d) {
                dc.send(&notice("warn", format!("화면 {d} 이(가) 없습니다")));
            }
        }
        ClientControl::Clip { text } => {
            if core.is_view_only(id) {
                dc.send(&notice("warn", "보기 전용 세션은 클립보드를 보낼 수 없습니다"));
            } else {
                core.send(taildesk_proto::DesktopCommand::SetClipboard { text });
            }
        }
        ClientControl::Kf => core.request_keyframe(),
        ClientControl::Quality { max_bitrate, max_fps, scale, auto } => core.set_quality(max_bitrate, max_fps, scale, auto),
        ClientControl::Kick { id: target } => {
            let me = core.session(id);
            let by = me.map(|m| who(&m.device, &m.user)).unwrap_or_else(|| "다른 사용자".into());
            let reason = format!("{by} 님이 연결을 끊었습니다");
            if !core.kick(&target, &reason) {
                dc.send(&notice("warn", format!("세션을 찾을 수 없습니다: {target}")));
            }
        }
        ClientControl::ViewOnly { on } => {
            core.set_view_only(id, on);
            dc.send(&AgentControl::ViewOnly { on: core.is_view_only(id) });
        }
        ClientControl::Ping { ts } => dc.send(&AgentControl::Pong { ts }),
        ClientControl::Audio { on } => {
            let (on, available) = core.set_audio(id, on);
            dc.send(&AgentControl::Audio { on, available });
        }
        ClientControl::Chat { text } => {
            if let Err(e) = core.chat_from_viewer(id, &text) {
                tracing::debug!("채팅 무시: {e}");
            }
        }
        ClientControl::Action { action } => core.remote_action(id, action),
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(s: &str) -> IceCandidate {
        IceCandidate { candidate: s.into(), sdp_mid: Some("0".into()), sdp_mline_index: Some(0), username_fragment: None }
    }

    #[test]
    fn remote_candidate_filter() {
        assert!(accept_remote_candidate(&cand("candidate:1 1 udp 2122260223 100.64.1.2 5000 typ host"), false));
        assert!(accept_remote_candidate(&cand("candidate:1 1 udp 2122260223 127.0.0.1 5000 typ host"), false));
        assert!(accept_remote_candidate(&cand("candidate:1 1 udp 2122260223 fd7a:115c:a1e0::1 5000 typ host"), false));
        assert!(!accept_remote_candidate(&cand("candidate:1 1 udp 2122260223 192.168.0.5 5000 typ host"), false));
        assert!(accept_remote_candidate(&cand("candidate:1 1 udp 2122260223 192.168.0.5 5000 typ host"), true));
        assert!(!accept_remote_candidate(&cand("candidate:1 1 udp 2122260223 0b5a-41.local 5000 typ host"), true));
        assert!(!accept_remote_candidate(&cand(""), true));
        // TURN 릴레이 후보 = 서버의 테일넷 주소 → 허용
        assert!(accept_remote_candidate(&cand("candidate:9 1 udp 16777215 100.115.34.104 49170 typ relay raddr 100.127.226.94 rport 51000"), false));
    }
}
