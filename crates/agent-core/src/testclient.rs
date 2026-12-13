//! webrtc-rs 로 만든 **시험용 클라이언트** (예제 `testclient` 와 종단 시험이 같이 씀).
//!
//! `ws://호스트:포트/ws` 접속 → hello → offer 받아 answer → 영상 RTP 수신(프레임·키프레임·해상도 집계,
//! 원하면 Annex-B 로 저장) → control 메시지 기록 → (선택) 입력 시험 → 시간이 되면 bye.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures::{SinkExt, StreamExt};
use taildesk_proto::{
    fs_frame, fs_unframe, AgentControl, AgentSignal, ClientControl, ClientInfo, ClientSignal, FsRequest, FsResponse, IceCandidate, InputEvent, SessionInfo,
    SessionKind,
};
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use webrtc::api::interceptor_registry::register_default_interceptors;
use webrtc::api::setting_engine::SettingEngine;
use webrtc::api::APIBuilder;
use webrtc::data_channel::data_channel_message::DataChannelMessage;
use webrtc::data_channel::RTCDataChannel;
use webrtc::ice::mdns::MulticastDnsMode;
use webrtc::ice_transport::ice_candidate::{RTCIceCandidate, RTCIceCandidateInit};
use webrtc::ice_transport::ice_server::RTCIceServer;
use webrtc::peer_connection::policy::ice_transport_policy::RTCIceTransportPolicy;
use webrtc::interceptor::registry::Registry;
use webrtc::peer_connection::configuration::RTCConfiguration;
use webrtc::peer_connection::peer_connection_state::RTCPeerConnectionState;
use webrtc::peer_connection::sdp::session_description::RTCSessionDescription;
use webrtc::rtcp::payload_feedbacks::picture_loss_indication::PictureLossIndication;
use webrtc::rtp::codecs::h264::H264Packet;
use webrtc::rtp::packetizer::Depacketizer;
use webrtc::track::track_remote::TrackRemote;

use crate::h264;

/// 시험 클라이언트 설정
#[derive(Debug, Clone)]
pub struct Options {
    /// 예: `ws://127.0.0.1:47810/ws`
    pub url: String,
    /// 이만큼 받고 bye (초)
    pub seconds: f64,
    /// 받은 영상을 Annex-B(.h264)로 저장
    pub out: Option<PathBuf>,
    /// 연결되면 mm/md/mu/kd/ku/txt/wh + kf/ping 보내기
    pub input_test: bool,
    pub view_only: bool,
    /// hello 의 client.name
    pub name: String,
    /// sessions 를 받으면 다른 시청자 세션을 모두 끊기 (kick 시험)
    pub kick_others: bool,
    /// control 메시지를 표준 출력에 찍기 (cpos 제외)
    pub verbose: bool,
    /// 프레임을 이만큼 받으면 일찍 끝내기
    pub stop_after_frames: Option<u64>,
    /// 연결되면 file 채널로 파일 보내기 (결과는 control 의 fileStatus)
    pub send_file: Option<SendFile>,
    /// ICE 서버 (TailDesk 서버 `/api/ice` 의 TURN 등). 비어 있으면 테일넷 직접 연결만
    pub ice_servers: Vec<taildesk_proto::server::IceServer>,
    /// TURN 릴레이 후보만 쓰기 (`iceTransportPolicy = relay` 와 같음)
    pub relay_only: bool,
    /// 연결되면 차례로 실행할 단계 (파일 관리자·채팅·원격 동작 시험). 다 끝나면 일찍 끝낸다
    pub script: Vec<Step>,
}

/// 시험 단계 ([`Options::script`])
#[derive(Debug, Clone)]
pub enum Step {
    /// fs 요청을 보내고 그 id 의 마지막 응답(places·list done·ok·error·dlEnd)까지 기다림. 내려받기는 자동 ack
    Fs(FsRequest),
    /// fs 요청만 보냄 (기다리지 않음)
    FsNoWait(FsRequest),
    /// 앞서 보낸 id 의 마지막 응답 기다리기
    Wait(u32),
    /// 클립보드 이미지 올리기 (putClipImage + 바이너리) 후 응답 기다림
    PutClipImage { id: u32, png: Vec<u8> },
    /// control 메시지 보내기
    Control(ClientControl),
    /// file 채널로 올리기 → fileStatus 기다림
    Upload(SendFile),
    Sleep(u64),
}

/// 파일 보내기 시험
#[derive(Debug, Clone)]
pub struct SendFile {
    pub name: String,
    pub data: Vec<u8>,
    /// 바이너리 메시지 하나의 크기 (기본 proto::FILE_CHUNK)
    pub chunk: usize,
    /// 저장할 원격 폴더 (없으면 다운로드 폴더)
    pub dir: Option<String>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            url: "ws://127.0.0.1:47810/ws".into(),
            seconds: 5.0,
            out: None,
            input_test: false,
            view_only: false,
            name: "testclient".into(),
            kick_others: false,
            verbose: false,
            stop_after_frames: None,
            send_file: None,
            ice_servers: vec![],
            relay_only: false,
            script: Vec::new(),
        }
    }
}

/// 결과
#[derive(Debug, Clone, Default)]
pub struct Report {
    pub session_id: String,
    pub you: Option<SessionInfo>,
    pub host_name: String,
    pub connected: bool,
    pub connect_ms: Option<u64>,
    pub first_frame_ms: Option<u64>,
    pub frames: u64,
    pub keyframes: u64,
    pub broken_frames: u64,
    pub rtp_packets: u64,
    pub lost_packets: u64,
    pub bytes: u64,
    /// 마지막으로 본 해상도 (SPS)
    pub resolution: Option<(u32, u32)>,
    /// 본 해상도들 (바뀐 순서)
    pub resolutions: Vec<(u32, u32)>,
    /// 받은 control 메시지 (cpos 제외, 최대 2000개)
    pub control: Vec<AgentControl>,
    /// 종류별 개수 (cpos 포함)
    pub control_counts: BTreeMap<String, u64>,
    /// 동시에 본 시청자 세션 수의 최댓값
    pub max_viewers_seen: usize,
    pub kicked: Option<String>,
    pub errors: Vec<String>,
    pub inputs_sent: u64,
    pub elapsed_ms: u64,
    /// 이 클라가 만든 ICE 후보 종류 (host / srflx / relay …, 만든 순서)
    pub local_candidates: Vec<String>,
    /// 받은 fs 응답 (순서대로)
    pub fs: Vec<FsResponse>,
    /// 내려받은 데이터 (요청 id → 바이트)
    pub downloads: BTreeMap<u32, Vec<u8>>,
    /// script 를 끝까지 실행함
    pub script_done: bool,
}

impl Report {
    /// fs 응답 중 이 id 의 마지막 것
    pub fn fs_final(&self, id: u32) -> Option<&FsResponse> {
        self.fs.iter().rev().find(|r| fs_id(r) == id)
    }
}

fn fs_id(r: &FsResponse) -> u32 {
    match r {
        FsResponse::Places { id, .. }
        | FsResponse::List { id, .. }
        | FsResponse::Ok { id, .. }
        | FsResponse::Error { id, .. }
        | FsResponse::DlBegin { id, .. }
        | FsResponse::DlEnd { id, .. } => *id,
    }
}

fn fs_is_final(r: &FsResponse) -> bool {
    match r {
        FsResponse::List { done, .. } => *done,
        FsResponse::DlBegin { .. } => false,
        _ => true,
    }
}

fn req_id(r: &FsRequest) -> u32 {
    match r {
        FsRequest::Places { id }
        | FsRequest::List { id, .. }
        | FsRequest::Mkdir { id, .. }
        | FsRequest::Rename { id, .. }
        | FsRequest::Delete { id, .. }
        | FsRequest::Download { id, .. }
        | FsRequest::Ack { id, .. }
        | FsRequest::Cancel { id }
        | FsRequest::ClipImage { id, .. }
        | FsRequest::PutClipImage { id, .. } => *id,
    }
}

enum ScriptIn {
    Fs(bool, Bytes),
    FileStatus,
}

struct Script {
    fs: Arc<RTCDataChannel>,
    control: Arc<RTCDataChannel>,
    file: Arc<RTCDataChannel>,
    rx: mpsc::UnboundedReceiver<ScriptIn>,
    rep: Shared,
    /// 내려받기 id → 받은 바이트 (ack 용)
    got: BTreeMap<u32, u64>,
    acked: BTreeMap<u32, u64>,
}

impl Script {
    async fn send_fs(&self, r: &FsRequest) -> anyhow::Result<()> {
        self.fs.send_text(serde_json::to_string(r)?).await?;
        Ok(())
    }

    /// id 의 마지막 응답까지 받기 (그사이 다른 id 응답·데이터도 기록)
    async fn wait(&mut self, id: u32) -> anyhow::Result<()> {
        loop {
            let m = tokio::time::timeout(Duration::from_secs(60), self.rx.recv()).await.map_err(|_| anyhow::anyhow!("fs 응답 {id} 시간 초과"))?;
            let Some(m) = m else { anyhow::bail!("채널 닫힘") };
            let ScriptIn::Fs(is_text, data) = m else { continue };
            if is_text {
                let r: FsResponse = serde_json::from_slice(&data)?;
                let rid = fs_id(&r);
                let fin = fs_is_final(&r);
                {
                    let mut rep = lock(&self.rep);
                    if matches!(r, FsResponse::DlBegin { .. }) {
                        rep.downloads.insert(rid, Vec::new());
                    }
                    rep.fs.push(r);
                }
                if rid == id && fin {
                    return Ok(());
                }
            } else if let Some((did, chunk)) = fs_unframe(&data) {
                lock(&self.rep).downloads.entry(did).or_default().extend_from_slice(chunk);
                let g = self.got.entry(did).or_default();
                *g += chunk.len() as u64;
                let g = *g;
                let a = self.acked.entry(did).or_default();
                if g - *a >= 1 << 20 {
                    *a = g;
                    self.send_fs(&FsRequest::Ack { id: did, received: g }).await?;
                }
            }
        }
    }

    async fn run(&mut self, steps: Vec<Step>) -> anyhow::Result<()> {
        for step in steps {
            match step {
                Step::Fs(r) => {
                    let id = req_id(&r);
                    self.send_fs(&r).await?;
                    self.wait(id).await?;
                }
                Step::FsNoWait(r) => self.send_fs(&r).await?,
                Step::Wait(id) => self.wait(id).await?,
                Step::PutClipImage { id, png } => {
                    self.send_fs(&FsRequest::PutClipImage { id, size: png.len() as u64 }).await?;
                    for c in png.chunks(taildesk_proto::FS_CHUNK - 4) {
                        self.fs.send(&Bytes::from(fs_frame(id, c))).await?;
                    }
                    self.wait(id).await?;
                }
                Step::Control(c) => {
                    self.control.send_text(serde_json::to_string(&c)?).await?;
                }
                Step::Upload(f) => {
                    send_file(self.file.clone(), f, self.rep.clone()).await;
                    loop {
                        match tokio::time::timeout(Duration::from_secs(60), self.rx.recv()).await {
                            Ok(Some(ScriptIn::FileStatus)) => break,
                            Ok(Some(_)) => continue,
                            _ => anyhow::bail!("fileStatus 를 받지 못함"),
                        }
                    }
                }
                Step::Sleep(ms) => tokio::time::sleep(Duration::from_millis(ms)).await,
            }
        }
        Ok(())
    }
}

impl Report {
    /// 성공 = 프레임을 하나 이상 받았고 오류가 없음 (kick 은 오류 아님)
    pub fn ok(&self) -> bool {
        self.frames > 0 && self.errors.is_empty()
    }

    pub fn has_control(&self, kind: &str) -> bool {
        self.control_counts.get(kind).copied().unwrap_or(0) > 0
    }
}

fn kind_of(c: &AgentControl) -> String {
    serde_json::to_value(c).ok().and_then(|v| v.get("t").and_then(|t| t.as_str()).map(str::to_string)).unwrap_or_default()
}

enum Ev {
    LocalIce(RTCIceCandidateInit),
    PcState(RTCPeerConnectionState),
    Dc(Arc<RTCDataChannel>),
    DcOpen(String),
    Ctl(AgentControl),
    Fs(bool, Bytes),
}

type Shared = Arc<Mutex<Report>>;

fn lock(r: &Shared) -> std::sync::MutexGuard<'_, Report> {
    r.lock().unwrap_or_else(|e| e.into_inner())
}

async fn read_video(track: Arc<TrackRemote>, rep: Shared, started: Instant, out: Option<PathBuf>) {
    let mut file = match &out {
        Some(p) => match tokio::fs::File::create(p).await {
            Ok(f) => Some(f),
            Err(e) => {
                lock(&rep).errors.push(format!("저장 파일을 만들 수 없음 {}: {e}", p.display()));
                None
            }
        },
        None => None,
    };
    let mut depkt = H264Packet::default();
    let mut frame: Vec<u8> = Vec::new();
    let mut last_seq: Option<u16> = None;
    let mut broken = false;
    let mut cur_ts: Option<u32> = None;
    while let Ok((pkt, _)) = track.read_rtp().await {
        let seq = pkt.header.sequence_number;
        {
            let mut r = lock(&rep);
            r.rtp_packets += 1;
            r.bytes += pkt.payload.len() as u64;
            if let Some(l) = last_seq {
                let gap = seq.wrapping_sub(l);
                if gap != 1 && gap < 0x8000 {
                    r.lost_packets += (gap - 1) as u64;
                    broken = true;
                }
            }
        }
        last_seq = Some(seq);
        if cur_ts.is_some_and(|t| t != pkt.header.timestamp) {
            // 마커 없이 다음 프레임이 옴 → 앞 프레임 버림
            frame.clear();
            broken = true;
        }
        cur_ts = Some(pkt.header.timestamp);
        match depkt.depacketize(&pkt.payload) {
            Ok(b) => frame.extend_from_slice(&b),
            Err(_) => broken = true,
        }
        if pkt.header.marker {
            let data = std::mem::take(&mut frame);
            let mut save: Option<Vec<u8>> = None;
            cur_ts = None;
            {
            let mut r = lock(&rep);
            if broken || data.is_empty() || h264::split_annexb(&data).is_empty() {
                r.broken_frames += 1;
            } else {
                r.frames += 1;
                if r.first_frame_ms.is_none() {
                    r.first_frame_ms = Some(started.elapsed().as_millis() as u64);
                }
                if h264::is_keyframe(&data) {
                    r.keyframes += 1;
                }
                if let Some(res) = h264::resolution(&data) {
                    if r.resolution != Some(res) {
                        r.resolutions.push(res);
                    }
                    r.resolution = Some(res);
                }
                save = Some(data);
            }
            }
            broken = false;
            if let (Some(f), Some(d)) = (file.as_mut(), save.take()) {
                let _ = f.write_all(&d).await;
            }
        }
    }
    if let Some(mut f) = file {
        let _ = f.flush().await;
    }
}

async fn send_dc(dc: &Option<Arc<RTCDataChannel>>, json: String) -> bool {
    match dc {
        Some(d) => d.send_text(json).await.is_ok(),
        None => false,
    }
}

async fn send_file(dc: Arc<RTCDataChannel>, f: SendFile, rep: Shared) {
    let r = async {
        let id = "f1".to_string();
        let begin = taildesk_proto::FileControl::Begin { id: id.clone(), name: f.name.clone(), size: f.data.len() as u64, dir: f.dir.clone() };
        dc.send_text(serde_json::to_string(&begin)?).await?;
        for c in f.data.chunks(f.chunk.max(1)) {
            while dc.buffered_amount().await > 1 << 20 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            dc.send(&Bytes::copy_from_slice(c)).await?;
        }
        dc.send_text(serde_json::to_string(&taildesk_proto::FileControl::End { id })?).await?;
        anyhow::Ok(())
    }
    .await;
    if let Err(e) = r {
        lock(&rep).errors.push(format!("파일 보내기 실패: {e}"));
    }
}

async fn input_test(input: Option<Arc<RTCDataChannel>>, control: Option<Arc<RTCDataChannel>>, rep: Shared) {
    let mut n = 0u64;
    let mut send = |e: InputEvent| {
        let s = serde_json::to_string(&e).unwrap();
        let input = input.clone();
        n += 1;
        async move { send_dc(&input, s).await }
    };
    for i in 0..=20 {
        send(InputEvent::MouseMove { x: i as f64 / 20.0, y: 0.5 }).await;
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    for e in [
        InputEvent::MouseDown { b: 0 },
        InputEvent::MouseUp { b: 0 },
        InputEvent::Wheel { dx: 0.0, dy: 120.0 },
        InputEvent::KeyDown { c: "KeyA".into() },
        InputEvent::KeyUp { c: "KeyA".into() },
        InputEvent::Text { s: "안녕 TailDesk".into() },
    ] {
        send(e).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    for c in [ClientControl::Kf, ClientControl::Ping { ts: 1.5 }] {
        send_dc(&control, serde_json::to_string(&c).unwrap()).await;
    }
    lock(&rep).inputs_sent = n;
}

/// 시험 클라이언트 실행. 연결 자체가 안 되면 Err, 나머지 문제는 `Report.errors` 에.
pub async fn run(opts: Options) -> anyhow::Result<Report> {
    let started = Instant::now();
    let rep: Shared = Arc::new(Mutex::new(Report::default()));
    let (ws, _) = tokio::time::timeout(Duration::from_secs(10), tokio_tungstenite::connect_async(opts.url.as_str()))
        .await
        .map_err(|_| anyhow::anyhow!("WebSocket 접속 시간 초과: {}", opts.url))??;
    let (mut wtx, mut wrx) = ws.split();
    let hello = ClientSignal::Hello {
        client: ClientInfo { name: opts.name.clone(), platform: "cli".into(), app: "testclient".into() },
        view_only: opts.view_only,
        version: taildesk_proto::PROTOCOL_VERSION,
    };
    wtx.send(Message::Text(serde_json::to_string(&hello)?.into())).await?;

    let mut m = crate::rtc::media_engine()?;
    let reg = register_default_interceptors(Registry::new(), &mut m)?;
    let mut s = SettingEngine::default();
    s.set_ice_multicast_dns_mode(MulticastDnsMode::Disabled);
    s.set_include_loopback_candidate(true);
    let api = APIBuilder::new().with_media_engine(m).with_interceptor_registry(reg).with_setting_engine(s).build();
    let cfg = RTCConfiguration {
        ice_servers: opts
            .ice_servers
            .iter()
            .map(|s| RTCIceServer { urls: s.urls.clone(), username: s.username.clone(), credential: s.credential.clone() })
            .collect(),
        ice_transport_policy: if opts.relay_only { RTCIceTransportPolicy::Relay } else { RTCIceTransportPolicy::All },
        ..Default::default()
    };
    let pc = Arc::new(api.new_peer_connection(cfg).await?);

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<Ev>();
    {
        let tx = ev_tx.clone();
        pc.on_ice_candidate(Box::new(move |c: Option<RTCIceCandidate>| {
            if let Some(j) = c.and_then(|c| c.to_json().ok()) {
                let _ = tx.send(Ev::LocalIce(j));
            }
            Box::pin(async {})
        }));
        let tx = ev_tx.clone();
        pc.on_peer_connection_state_change(Box::new(move |s| {
            let _ = tx.send(Ev::PcState(s));
            Box::pin(async {})
        }));
        let tx = ev_tx.clone();
        pc.on_data_channel(Box::new(move |dc: Arc<RTCDataChannel>| {
            // 핸들러는 여기서 바로 붙인다 (나중에 붙이면 처음 메시지를 놓침)
            let label = dc.label().to_string();
            let t2 = tx.clone();
            let l2 = label.clone();
            dc.on_open(Box::new(move || {
                let _ = t2.send(Ev::DcOpen(l2));
                Box::pin(async {})
            }));
            if label == taildesk_proto::DC_FS {
                let t4 = tx.clone();
                dc.on_message(Box::new(move |m: DataChannelMessage| {
                    let _ = t4.send(Ev::Fs(m.is_string, m.data));
                    Box::pin(async {})
                }));
            }
            if label == taildesk_proto::DC_CONTROL {
                let t3 = tx.clone();
                dc.on_message(Box::new(move |m: DataChannelMessage| {
                    if let Ok(c) = serde_json::from_slice::<AgentControl>(&m.data) {
                        let _ = t3.send(Ev::Ctl(c));
                    }
                    Box::pin(async {})
                }));
            }
            let _ = tx.send(Ev::Dc(dc));
            Box::pin(async {})
        }));
        let rep2 = rep.clone();
        let out = opts.out.clone();
        let pc_weak = Arc::downgrade(&pc);
        pc.on_track(Box::new(move |track, _, _| {
            let rep = rep2.clone();
            let out = out.clone();
            let pc_weak = pc_weak.clone();
            tokio::spawn(read_video(track.clone(), rep.clone(), started, out));
            // 2초 안에 키프레임이 없으면 PLI (PLI 경로 시험 겸)
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(2)).await;
                if lock(&rep).keyframes == 0 {
                    if let Some(pc) = pc_weak.upgrade() {
                        let _ = pc.write_rtcp(&[Box::new(PictureLossIndication { sender_ssrc: 0, media_ssrc: track.ssrc() })]).await;
                    }
                }
            });
            Box::pin(async {})
        }));
    }

    let mut input: Option<Arc<RTCDataChannel>> = None;
    let mut file: Option<Arc<RTCDataChannel>> = None;
    let mut file_started = false;
    let mut fs: Option<Arc<RTCDataChannel>> = None;
    let mut script_tx: Option<mpsc::UnboundedSender<ScriptIn>> = None;
    let mut script_steps = Some(opts.script.clone()).filter(|s| !s.is_empty());
    let mut control: Option<Arc<RTCDataChannel>> = None;
    let mut open: Vec<String> = Vec::new();
    let mut remote_set = false;
    let mut queued: Vec<RTCIceCandidateInit> = Vec::new();
    let mut connected = false;
    let mut input_started = false;
    let mut kicked_others = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs_f64(opts.seconds.max(0.1));
    let mut tick = tokio::time::interval(Duration::from_millis(100));

    let mut send_bye = true;
    loop {
        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => break,
            _ = tick.tick() => {
                if !opts.script.is_empty() && lock(&rep).script_done {
                    break;
                }
                if let Some(n) = opts.stop_after_frames {
                    if lock(&rep).frames >= n {
                        break;
                    }
                }
            }
            m = wrx.next() => {
                let Some(Ok(m)) = m else {
                    lock(&rep).errors.push("WebSocket 이 끊겼습니다".into());
                    send_bye = false;
                    break;
                };
                let Message::Text(t) = m else { continue };
                let sig: AgentSignal = match serde_json::from_str(t.as_str()) {
                    Ok(s) => s,
                    Err(e) => {
                        lock(&rep).errors.push(format!("알 수 없는 시그널: {e}"));
                        continue;
                    }
                };
                match sig {
                    AgentSignal::Welcome { session_id, host, you } => {
                        if opts.verbose {
                            println!("[welcome] 세션 {session_id}, 호스트 {} ({}), 나 = {}({}) {}", host.name, host.os, you.device, you.user, you.addr);
                        }
                        let mut r = lock(&rep);
                        r.session_id = session_id;
                        r.host_name = host.name;
                        r.you = Some(you);
                    }
                    AgentSignal::Offer { sdp } => {
                        pc.set_remote_description(RTCSessionDescription::offer(sdp)?).await?;
                        let answer = pc.create_answer(None).await?;
                        pc.set_local_description(answer.clone()).await?;
                        let sdp = pc.local_description().await.map(|d| d.sdp).unwrap_or(answer.sdp);
                        wtx.send(Message::Text(serde_json::to_string(&ClientSignal::Answer { sdp })?.into())).await?;
                        remote_set = true;
                        for c in queued.drain(..) {
                            let _ = pc.add_ice_candidate(c).await;
                        }
                    }
                    AgentSignal::Ice { candidate } => {
                        let init = RTCIceCandidateInit {
                            candidate: candidate.candidate,
                            sdp_mid: candidate.sdp_mid,
                            sdp_mline_index: candidate.sdp_mline_index,
                            username_fragment: candidate.username_fragment,
                        };
                        if remote_set {
                            if let Err(e) = pc.add_ice_candidate(init).await {
                                lock(&rep).errors.push(format!("ICE 후보 추가 실패: {e}"));
                            }
                        } else {
                            queued.push(init);
                        }
                    }
                    AgentSignal::Kicked { reason } => {
                        if opts.verbose {
                            println!("[kicked] {reason}");
                        }
                        lock(&rep).kicked = Some(reason);
                        send_bye = false;
                        break;
                    }
                    AgentSignal::Error { message } => {
                        if opts.verbose {
                            println!("[error] {message}");
                        }
                        lock(&rep).errors.push(message);
                    }
                }
            }
            ev = ev_rx.recv() => {
                let Some(ev) = ev else { break };
                match ev {
                    Ev::LocalIce(c) => {
                        if let Some(typ) = c.candidate.split_whitespace().skip_while(|w| *w != "typ").nth(1) {
                            lock(&rep).local_candidates.push(typ.to_string());
                        }
                        let sig = ClientSignal::Ice { candidate: IceCandidate {
                            candidate: c.candidate,
                            sdp_mid: c.sdp_mid,
                            sdp_mline_index: c.sdp_mline_index,
                            username_fragment: c.username_fragment,
                        }};
                        wtx.send(Message::Text(serde_json::to_string(&sig)?.into())).await?;
                    }
                    Ev::PcState(s) => {
                        if opts.verbose {
                            println!("[pc] {s}");
                        }
                        match s {
                            RTCPeerConnectionState::Connected => {
                                connected = true;
                                let mut r = lock(&rep);
                                r.connected = true;
                                r.connect_ms.get_or_insert(started.elapsed().as_millis() as u64);
                            }
                            RTCPeerConnectionState::Failed => {
                                lock(&rep).errors.push("PeerConnection 실패".into());
                                break;
                            }
                            _ => {}
                        }
                    }
                    Ev::Dc(dc) => match dc.label() {
                        taildesk_proto::DC_CONTROL => control = Some(dc),
                        taildesk_proto::DC_INPUT => input = Some(dc),
                        taildesk_proto::DC_FILE => file = Some(dc),
                        taildesk_proto::DC_FS => fs = Some(dc),
                        _ => {}
                    },
                    Ev::DcOpen(l) => open.push(l),
                    Ev::Fs(is_text, data) => {
                        if let Some(t) = &script_tx {
                            let _ = t.send(ScriptIn::Fs(is_text, data));
                        }
                    }
                    Ev::Ctl(c) => {
                        if let (Some(t), AgentControl::FileStatus { .. }) = (&script_tx, &c) {
                            let _ = t.send(ScriptIn::FileStatus);
                        }
                        let kind = kind_of(&c);
                        if opts.verbose && kind != "cpos" {
                            let mut s = serde_json::to_string(&c).unwrap_or_default();
                            if s.len() > 200 {
                                s = format!("{}…", s.chars().take(200).collect::<String>());
                            }
                            println!("[control] {s}");
                        }
                        let mut kick: Vec<String> = Vec::new();
                        {
                            let mut r = lock(&rep);
                            *r.control_counts.entry(kind.clone()).or_default() += 1;
                            if let AgentControl::Sessions { list, self_id } = &c {
                                let viewers = list.iter().filter(|s| s.kind == SessionKind::Viewer).count();
                                r.max_viewers_seen = r.max_viewers_seen.max(viewers);
                                if opts.kick_others && !kicked_others {
                                    kick = list.iter().filter(|s| s.kind == SessionKind::Viewer && &s.id != self_id).map(|s| s.id.clone()).collect();
                                }
                            }
                            if kind != "cpos" && r.control.len() < 2000 {
                                r.control.push(c);
                            }
                        }
                        if !kick.is_empty() {
                            kicked_others = true;
                            for id in kick {
                                send_dc(&control, serde_json::to_string(&ClientControl::Kick { id })?).await;
                            }
                        }
                    }
                }
                if opts.input_test && !input_started && connected && open.iter().any(|l| l == taildesk_proto::DC_INPUT) && open.iter().any(|l| l == taildesk_proto::DC_CONTROL) {
                    input_started = true;
                    tokio::spawn(input_test(input.clone(), control.clone(), rep.clone()));
                }
                let all_open = [taildesk_proto::DC_CONTROL, taildesk_proto::DC_FILE, taildesk_proto::DC_FS].iter().all(|l| open.iter().any(|o| o == l));
                if connected && all_open && script_steps.is_some() {
                    if let (Some(f), Some(c), Some(fl)) = (fs.clone(), control.clone(), file.clone()) {
                        let (stx, srx) = mpsc::unbounded_channel();
                        script_tx = Some(stx);
                        let steps = script_steps.take().unwrap();
                        let rep2 = rep.clone();
                        tokio::spawn(async move {
                            let mut sc = Script { fs: f, control: c, file: fl, rx: srx, rep: rep2.clone(), got: BTreeMap::new(), acked: BTreeMap::new() };
                            let r = sc.run(steps).await;
                            let mut rep = lock(&rep2);
                            if let Err(e) = r {
                                rep.errors.push(format!("script: {e}"));
                            }
                            rep.script_done = true;
                        });
                    }
                }
                if let (Some(f), false, true) = (&opts.send_file, file_started, connected) {
                    if let Some(dc) = file.clone().filter(|_| open.iter().any(|l| l == taildesk_proto::DC_FILE)) {
                        file_started = true;
                        tokio::spawn(send_file(dc, f.clone(), rep.clone()));
                    }
                }
            }
        }
    }

    if send_bye {
        let _ = wtx.send(Message::Text(serde_json::to_string(&ClientSignal::Bye)?.into())).await;
    }
    let _ = tokio::time::timeout(Duration::from_secs(2), wtx.close()).await;
    crate::rtc::close_pc(&pc).await;
    let mut r = lock(&rep).clone();
    r.elapsed_ms = started.elapsed().as_millis() as u64;
    if !r.connected && r.kicked.is_none() {
        r.errors.push("WebRTC 연결이 되지 않았습니다".into());
    }
    Ok(r)
}
