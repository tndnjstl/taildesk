//! 코어 공유 상태: 세션 목록, 화면·품질·커서 상태, 키프레임 제한, 플랫폼 요청/응답, 이벤트 루프.
//!
//! 잠금은 `std::sync::Mutex` 이며 **await 를 넘겨 잡지 않는다**. 세션 태스크와는 채널로만 대화한다.
//! 경과 시간은 모두 단조 시계(`Instant`)로 잰다 (`since`/`lastActive` 는 표시용 벽시계 ms).

use std::collections::{BTreeMap, HashMap};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use taildesk_proto::{
    now_ms, AgentControl, ClientInfo, CursorShape, DesktopCommand, DesktopEvent, DesktopState, DisplayInfo, EncodingParams, HostInfo, InputEvent,
    MediaInfo, MediaStatus, SessionInfo, SessionKind, PROTOCOL_VERSION,
};
use tokio::sync::{mpsc, oneshot};
use webrtc::api::API;
use webrtc::media::Sample;
use webrtc::rtp::extension::playout_delay_extension::PlayoutDelayExtension;
use webrtc::rtp::extension::HeaderExtension;
use webrtc::track::track_local::track_local_static_sample::TrackLocalStaticSample;

use crate::abr::{Abr, Signal, ViewerNet};
use crate::sysinfo::who;
use crate::tailscale::{Status, Tailscale, Whois};
use crate::AgentConfig;

/// 키프레임 요청 최소 간격
pub const KEYFRAME_MIN_GAP: Duration = Duration::from_millis(500);
/// 커서 위치 전송 최소 간격 (≈60Hz)
pub const CPOS_MIN_GAP: Duration = Duration::from_millis(16);
/// AI 세션: 마지막 호출 후 이 시간이 지나면 사라짐
pub const AI_IDLE: Duration = Duration::from_secs(60);
/// AI 세션을 끊으면 그 주소의 API 를 이 시간 동안 차단
pub const AI_BLOCK: Duration = Duration::from_secs(10 * 60);
/// 동시 시청자 상한
pub const MAX_VIEWERS: usize = 32;
/// AI 세션·차단 목록 상한
/// 접속 직후 보내는 클립보드 텍스트 상한 (control 메시지는 64KiB 를 넘을 수 없다)
const CLIP_ON_CONNECT_MAX: usize = 60 * 1024;
const MAX_AI: usize = 128;
const MAX_BLOCKED: usize = 1024;
/// (media) 자동 화질 + 소프트웨어 인코더(openh264)면 fps 상한 (CPU 보호). 하드웨어 인코더면 사용자 상한 그대로.
pub const SOFTWARE_AUTO_MAX_FPS: u32 = 30;
/// (media) 자동 화질 판정 주기
pub const ABR_TICK: Duration = Duration::from_secs(1);

/// 코어 → 세션 태스크.
#[derive(Debug)]
pub enum SessionMsg {
    /// control 채널로 그대로 보낼 메시지
    Control(AgentControl),
    /// 커서 모양 (세션이 이미 보낸 id 면 cursorId 로 보냄)
    Cursor(Arc<CursorShape>),
    /// 세션 끊기 (사유)
    Kick(String),
    /// 에이전트 재시작으로 끊기 (kicked 가 아니라 클라가 저절로 다시 붙게)
    Restart,
}

struct Viewer {
    info: SessionInfo,
    tx: mpsc::UnboundedSender<SessionMsg>,
    /// WebRTC 연결 완료 → 송출 대상
    connected: bool,
    last_touch: Instant,
    /// (media) 이 세션 전용 소리 트랙 (소리를 켰을 때만 패킷을 쓴다)
    audio: Arc<TrackLocalStaticSample>,
    audio_on: bool,
    /// (media) RTCP 수신 보고로 본 네트워크 상태
    net: ViewerNet,
}

struct AiSession {
    info: SessionInfo,
    ip: IpAddr,
    last: Instant,
}

#[derive(Default, Clone)]
struct HostBase {
    name: String,
    hostname: String,
    ips: Vec<String>,
    dns_name: String,
}

struct State {
    host: HostBase,
    displays: Vec<DisplayInfo>,
    current: u32,
    desk: DesktopState,
    enc: EncodingParams,
    viewers: BTreeMap<String, Viewer>,
    ai: BTreeMap<String, AiSession>,
    /// 주소 → 차단 해제 시각
    blocked: HashMap<IpAddr, Instant>,
    streaming: bool,
    kf_last: Option<Instant>,
    kf_scheduled: bool,
    cursor: Option<Arc<CursorShape>>,
    cpos: Option<(f64, f64, bool)>,
    /// (media) 자동 화질 켜짐 (enc = 사용자 상한, abr = 실제 목표)
    auto: bool,
    abr: Abr,
    /// (media) 플랫폼이 알려 준 인코더·소리 정보
    media: MediaInfo,
    /// (media) 플랫폼 소리 캡처 켜 둔 상태
    audio_on: bool,
    /// (media) 마지막으로 시청자에게 보낸 media 상태 (손실·RTT 가 바뀌면 2초마다 다시 보냄)
    media_sent: Option<(Instant, MediaStatus)>,
}

/// (media) 목표가 그대로여도 손실·RTT 가 바뀌었으면 이 간격으로 media 를 다시 보낸다
const MEDIA_REFRESH: Duration = Duration::from_secs(2);

pub struct Core {
    pub cfg: AgentConfig,
    pub ts: Tailscale,
    pub api: API,
    pub video: Arc<TrackLocalStaticSample>,
    /// TailDesk 서버 연결 상태 (TURN 자격 등). 서버를 안 쓰면 비어 있음.
    pub link: crate::link::Shared,
    cmd: mpsc::UnboundedSender<DesktopCommand>,
    st: Mutex<State>,
    pending: Mutex<HashMap<u64, oneshot::Sender<DesktopEvent>>>,
    next_req: AtomicU64,
    closing: AtomicBool,
    /// 채팅·원격 동작·클립보드 이미지 상태 (crate::features)
    pub(crate) feat: crate::features::FeatState,
}

/// 세션 id 에 쓸 짧은 무작위 문자열
pub fn new_session_id() -> String {
    let u = uuid::Uuid::new_v4().simple().to_string();
    format!("s-{}", &u[..12])
}

/// AI 세션 id: `ai-100-127-226-94`
pub fn ai_session_id(ip: IpAddr) -> String {
    format!("ai-{}", ip.to_string().replace(['.', ':'], "-"))
}

impl Core {
    pub fn new(cfg: AgentConfig, cmd: mpsc::UnboundedSender<DesktopCommand>) -> anyhow::Result<Arc<Self>> {
        let ts = Tailscale::new(cfg.tailscale_bin.clone());
        let api = crate::rtc::build_api(cfg.allow_any_ip)?;
        let hostname = crate::sysinfo::hostname();
        let host = HostBase { name: cfg.name.clone().unwrap_or_else(|| hostname.clone()), hostname, ips: vec![], dns_name: String::new() };
        Ok(Arc::new(Self {
            cfg,
            ts,
            api,
            video: crate::rtc::video_track(),
            link: Default::default(),
            cmd,
            st: Mutex::new(State {
                host,
                displays: vec![],
                current: 0,
                desk: DesktopState { desktop: "unknown".into(), ..Default::default() },
                enc: EncodingParams::default(),
                viewers: BTreeMap::new(),
                ai: BTreeMap::new(),
                blocked: HashMap::new(),
                streaming: false,
                kf_last: None,
                kf_scheduled: false,
                cursor: None,
                cpos: None,
                auto: true,
                abr: Abr::new(EncodingParams::default().bitrate, SOFTWARE_AUTO_MAX_FPS.min(EncodingParams::default().fps)),
                media: MediaInfo::default(),
                audio_on: false,
                media_sent: None,
            }),
            pending: Mutex::new(HashMap::new()),
            next_req: AtomicU64::new(1),
            closing: AtomicBool::new(false),
            feat: Default::default(),
        }))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        // 어떤 태스크가 잠근 채로 패닉해도 에이전트는 계속 돈다
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn send(&self, c: DesktopCommand) {
        if self.cmd.send(c).is_err() {
            tracing::debug!("플랫폼 명령 채널이 닫혀 있음");
        }
    }

    pub fn is_closing(&self) -> bool {
        self.closing.load(Ordering::SeqCst)
    }

    // ───────────── 호스트 정보 ─────────────

    pub fn apply_status(&self, status: Option<&Status>) {
        let mut st = self.lock();
        if let Some(s) = status {
            st.host.ips = s.me.ips.clone();
            st.host.dns_name = s.me.dns_name.clone();
            if self.cfg.name.is_none() {
                let n = s.me.short_name();
                if !n.is_empty() {
                    st.host.name = n;
                }
            }
        }
    }

    pub fn host_info(&self) -> HostInfo {
        let st = self.lock();
        HostInfo {
            name: st.host.name.clone(),
            hostname: st.host.hostname.clone(),
            os: self.cfg.os.clone(),
            os_version: self.cfg.os_version.clone(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            protocol: PROTOCOL_VERSION,
            tailscale_ips: st.host.ips.clone(),
            dns_name: st.host.dns_name.clone(),
            displays: st.displays.clone(),
            current_display: st.current,
            state: st.desk.clone(),
            sessions: sessions_of(&st),
            media: media_status_of(&st),
        }
    }

    /// (media) 인코딩·소리 상태
    pub fn media_status(&self) -> MediaStatus {
        media_status_of(&self.lock())
    }

    /// (media) 지금 적용된 품질 메시지 (사용자 상한 + 자동 여부)
    pub fn quality(&self) -> AgentControl {
        let st = self.lock();
        quality_msg(st.enc, st.auto)
    }

    pub fn displays(&self) -> (Vec<DisplayInfo>, u32) {
        let st = self.lock();
        (st.displays.clone(), st.current)
    }

    /// 사용자가 고른 품질 상한 (실제 인코딩 목표는 [`Core::media_status`])
    #[allow(dead_code)]
    pub fn encoding(&self) -> EncodingParams {
        self.lock().enc
    }

    pub fn desktop_state(&self) -> DesktopState {
        self.lock().desk.clone()
    }

    pub fn cursor(&self) -> (Option<Arc<CursorShape>>, Option<(f64, f64, bool)>) {
        let st = self.lock();
        (st.cursor.clone(), st.cpos)
    }

    // ───────────── 세션 ─────────────

    pub fn sessions(&self) -> Vec<SessionInfo> {
        sessions_of(&self.lock())
    }

    pub fn session(&self, id: &str) -> Option<SessionInfo> {
        let st = self.lock();
        st.viewers.get(id).map(|v| v.info.clone()).or_else(|| st.ai.get(id).map(|a| a.info.clone()))
    }

    pub fn viewer_count(&self) -> usize {
        self.lock().viewers.len()
    }

    #[cfg(test)]
    pub fn is_streaming(&self) -> bool {
        self.lock().streaming
    }

    /// 세션 목록이 바뀜 → 모든 시청자에 `sessions`, 플랫폼에 `Banner`.
    pub fn notify_sessions(&self) {
        let st = self.lock();
        let list = sessions_of(&st);
        for (id, v) in &st.viewers {
            let _ = v.tx.send(SessionMsg::Control(AgentControl::Sessions { list: list.clone(), self_id: id.clone() }));
        }
        self.send(DesktopCommand::Banner { sessions: list.clone() });
        drop(st);
        // TailDesk 서버 접속 기록 (서버를 안 쓰면 아무것도 안 함)
        self.link.sessions_changed(list);
    }

    pub fn broadcast(&self, msg: AgentControl) {
        let st = self.lock();
        for v in st.viewers.values() {
            let _ = v.tx.send(SessionMsg::Control(msg.clone()));
        }
    }

    pub fn send_to(&self, id: &str, msg: AgentControl) {
        if let Some(v) = self.lock().viewers.get(id) {
            let _ = v.tx.send(SessionMsg::Control(msg));
        }
    }

    /// 새 세션에 지금 원격 클립보드를 한 번 보낸다 (control 채널이 열린 직후).
    /// 데이터채널 메시지 상한(64KiB) 때문에 너무 긴 텍스트는 보내지 않는다.
    pub fn send_clipboard_to(self: &Arc<Self>, id: &str) {
        let core = self.clone();
        let id = id.to_string();
        tokio::spawn(async move {
            if let Ok(DesktopEvent::ClipboardReply { text: Some(text), .. }) = core.request(|req| DesktopCommand::GetClipboard { req }, Duration::from_secs(3)).await {
                if !text.is_empty() && text.len() <= CLIP_ON_CONNECT_MAX {
                    core.send_to(&id, AgentControl::Clip { text });
                }
            }
        });
    }

    /// 시청자 등록. 너무 많거나 종료 중이면 Err(사유).
    pub fn add_viewer(&self, info: SessionInfo, tx: mpsc::UnboundedSender<SessionMsg>) -> Result<(), String> {
        if self.is_closing() {
            return Err("에이전트가 종료 중입니다".into());
        }
        {
            let mut st = self.lock();
            if st.viewers.len() >= MAX_VIEWERS {
                return Err(format!("동시 접속이 너무 많습니다 (최대 {MAX_VIEWERS})"));
            }
            tracing::info!("세션 시작: {} {} [{}] {}", info.id, who(&info.device, &info.user), info.addr, info.client.app);
            st.viewers.insert(
                info.id.clone(),
                Viewer { info, tx, connected: false, last_touch: Instant::now(), audio: crate::rtc::audio_track(), audio_on: false, net: ViewerNet::default() },
            );
        }
        self.notify_sessions();
        Ok(())
    }

    /// 시청자 제거 (세션 종료 시 반드시 호출). 보기 전용이 아니었으면 눌린 키·버튼을 모두 뗀다.
    pub fn remove_viewer(self: &Arc<Self>, id: &str) {
        let removed = {
            let mut st = self.lock();
            let r = st.viewers.remove(id);
            if let Some(v) = &r {
                if !v.info.view_only {
                    let display = st.current;
                    self.send(DesktopCommand::Input { display, event: InputEvent::ReleaseAll });
                }
            }
            r
        };
        if let Some(v) = removed {
            tracing::info!("세션 종료: {} {}", id, who(&v.info.device, &v.info.user));
            self.update_streaming();
            self.update_audio();
            self.notify_sessions();
            self.feat_after_viewer_removed();
        }
    }

    /// WebRTC 연결 완료 → 송출 대상에 포함, 키프레임 요청.
    pub fn viewer_connected(self: &Arc<Self>, id: &str) {
        let changed = {
            let mut st = self.lock();
            match st.viewers.get_mut(id) {
                Some(v) if !v.connected => {
                    v.connected = true;
                    true
                }
                _ => false,
            }
        };
        if changed {
            self.update_streaming();
            self.update_audio();
            self.request_keyframe();
        }
    }

    // ───────────── (media) 소리 ─────────────

    /// 세션의 소리 트랙 (PeerConnection 에 붙일 것)
    pub fn viewer_audio_track(&self, id: &str) -> Option<Arc<TrackLocalStaticSample>> {
        self.lock().viewers.get(id).map(|v| v.audio.clone())
    }

    /// 세션 소리 켜기/끄기 → 돌려주는 값: (적용된 on, 원격 PC 가 소리를 보낼 수 있는가)
    pub fn set_audio(&self, id: &str, on: bool) -> (bool, bool) {
        let r = {
            let mut st = self.lock();
            let avail = st.media.audio;
            match st.viewers.get_mut(id) {
                Some(v) => {
                    if v.audio_on != on {
                        tracing::info!("세션 {id}: 소리 {}", if on { "켬" } else { "끔" });
                    }
                    v.audio_on = on;
                    (on, avail)
                }
                None => (false, avail),
            }
        };
        self.update_audio();
        r
    }

    /// 소리를 켠(연결된) 시청자가 있으면 플랫폼 소리 캡처 켜기, 없으면 끄기
    fn update_audio(&self) {
        let changed = {
            let mut st = self.lock();
            let want = st.viewers.values().any(|v| v.connected && v.audio_on);
            if want != st.audio_on {
                st.audio_on = want;
                tracing::info!("소리 캡처 {}", if want { "시작" } else { "중지" });
                self.send(DesktopCommand::SetAudio { on: want });
                true
            } else {
                false
            }
        };
        if changed {
            self.broadcast_media();
        }
    }

    // ───────────── (media) 자동 화질 ─────────────

    /// RTCP 수신 보고(영상 SSRC 블록) 반영
    pub fn report_rtcp(&self, id: &str, block: &webrtc::rtcp::reception_report::ReceptionReport) {
        let ntp = crate::abr::ntp_mid32(std::time::SystemTime::now());
        let mut st = self.lock();
        if let Some(v) = st.viewers.get_mut(id) {
            let r = v.net.on_report(block, Instant::now(), ntp);
            tracing::trace!("세션 {id}: RR 손실 {:.1}% (패킷 {:?}) 지터 {:.1}ms RTT {:?}", r.loss * 100.0, r.expected, r.jitter_ms, r.rtt_ms);
        }
    }

    /// 1초마다: 가장 나쁜 시청자 기준으로 목표 비트레이트·fps 조절, 바뀌면 플랫폼·시청자에 알림
    pub fn abr_tick(&self) {
        let now = Instant::now();
        let change = {
            let mut st = self.lock();
            let signal = st.viewers.values().filter(|v| v.connected).filter_map(|v| v.net.signal(now)).reduce(Signal::worst);
            let (cap, cap_fps) = (st.enc.bitrate, cap_fps(&st));
            if st.auto {
                st.abr.update(now, cap, cap_fps, signal).then(|| (effective(&st), signal))
            } else {
                st.abr.last_signal = signal;
                None
            }
        };
        if let Some((p, sig)) = change {
            let s = sig.unwrap_or_default();
            tracing::info!(
                "자동 화질: 목표 {} kbps · {} fps (손실 {:.1}% · RTT {:.0}ms · 대기 {:.0}ms · 지터 {:.0}ms)",
                p.bitrate / 1000,
                p.fps,
                s.raw_loss * 100.0,
                s.rtt_ms,
                s.queue_ms,
                s.jitter_ms
            );
            self.send(DesktopCommand::SetEncoding(p));
            self.broadcast_media();
        } else {
            // 목표는 그대로지만 손실·RTT 가 바뀌었으면 (통계 패널용) 가끔 다시 알린다
            let stale = {
                let st = self.lock();
                let m = media_status_of(&st);
                st.viewers.values().any(|v| v.connected)
                    && st.media_sent.as_ref().is_none_or(|(t, last)| now.saturating_duration_since(*t) >= MEDIA_REFRESH && *last != m)
            };
            if stale {
                self.broadcast_media();
            }
        }
    }

    /// 모든 시청자에 media 상태
    pub fn broadcast_media(&self) {
        let m = {
            let mut st = self.lock();
            let m = media_status_of(&st);
            st.media_sent = Some((Instant::now(), m.clone()));
            m
        };
        self.broadcast(AgentControl::Media(m));
    }

    /// 송출 대상 수에 따라 StartStream/StopStream.
    pub fn update_streaming(self: &Arc<Self>) {
        let mut st = self.lock();
        let n = st.viewers.values().filter(|v| v.connected).count();
        if n > 0 && !st.streaming {
            st.streaming = true;
            tracing::info!("송출 시작 (시청자 {n}명)");
            self.send(DesktopCommand::StartStream);
            st.kf_last = Some(Instant::now());
            self.send(DesktopCommand::KeyFrame);
        } else if n == 0 && st.streaming {
            st.streaming = false;
            tracing::info!("송출 중지 (시청자 0명)");
            self.send(DesktopCommand::StopStream);
        }
    }

    /// 키프레임 요청 (500ms 에 1번. 그 안에 또 오면 500ms 지점에 한 번 더 보낸다).
    pub fn request_keyframe(self: &Arc<Self>) {
        let mut st = self.lock();
        if !st.streaming {
            return;
        }
        let now = Instant::now();
        match st.kf_last {
            Some(t) if now.saturating_duration_since(t) < KEYFRAME_MIN_GAP => {
                if !st.kf_scheduled {
                    st.kf_scheduled = true;
                    let at = t + KEYFRAME_MIN_GAP;
                    let me = Arc::clone(self);
                    tokio::spawn(async move {
                        tokio::time::sleep_until(at.into()).await;
                        let mut st = me.lock();
                        st.kf_scheduled = false;
                        if st.streaming {
                            st.kf_last = Some(Instant::now());
                            me.send(DesktopCommand::KeyFrame);
                        }
                    });
                }
            }
            _ => {
                st.kf_last = Some(now);
                self.send(DesktopCommand::KeyFrame);
            }
        }
    }

    /// 시청자 입력. 보기 전용이면 버린다.
    pub fn viewer_input(&self, id: &str, event: InputEvent) {
        let mut st = self.lock();
        let display = st.current;
        let Some(v) = st.viewers.get_mut(id) else { return };
        if v.info.view_only {
            return;
        }
        let now = Instant::now();
        if now.saturating_duration_since(v.last_touch) >= Duration::from_secs(1) {
            v.last_touch = now;
            v.info.last_active = now_ms();
        }
        self.send(DesktopCommand::Input { display, event });
    }

    pub fn is_view_only(&self, id: &str) -> bool {
        self.lock().viewers.get(id).map(|v| v.info.view_only).unwrap_or(true)
    }

    /// 보기 전용 바꾸기. 바뀌었으면 true.
    pub fn set_view_only(&self, id: &str, on: bool) -> bool {
        let changed = {
            let mut st = self.lock();
            let display = st.current;
            match st.viewers.get_mut(id) {
                Some(v) if v.info.view_only != on => {
                    v.info.view_only = on;
                    if on {
                        self.send(DesktopCommand::Input { display, event: InputEvent::ReleaseAll });
                    }
                    true
                }
                _ => false,
            }
        };
        if changed {
            self.notify_sessions();
        }
        changed
    }

    /// 세션 끊기 (시청자·AI 모두). 찾았으면 true.
    pub fn kick(&self, id: &str, reason: &str) -> bool {
        {
            let st = self.lock();
            if let Some(v) = st.viewers.get(id) {
                tracing::info!("세션 끊기: {id} — {reason}");
                let _ = v.tx.send(SessionMsg::Kick(reason.to_string()));
                return true;
            }
        }
        let removed = {
            let mut st = self.lock();
            let r = st.ai.remove(id);
            if let Some(a) = &r {
                if st.blocked.len() >= MAX_BLOCKED {
                    let now = Instant::now();
                    st.blocked.retain(|_, until| *until > now);
                }
                if st.blocked.len() < MAX_BLOCKED {
                    st.blocked.insert(a.ip, Instant::now() + AI_BLOCK);
                }
            }
            r
        };
        if let Some(a) = removed {
            tracing::info!("AI 세션 끊기: {id} ({}) — {reason}; 10분 차단", a.ip);
            self.notify_sessions();
            return true;
        }
        false
    }

    /// 모든 시청자 끊기 (종료 시).
    pub fn close_all(&self, reason: &str) {
        self.closing.store(true, Ordering::SeqCst);
        let restart = self.feat.restarting.load(Ordering::SeqCst);
        let st = self.lock();
        for v in st.viewers.values() {
            let _ = v.tx.send(if restart { SessionMsg::Restart } else { SessionMsg::Kick(reason.to_string()) });
        }
    }

    /// AI/API 호출 기록. 차단된 주소면 Err(한국어 사유).
    pub fn touch_ai(&self, ip: IpAddr, whois: &Whois, client: ClientInfo) -> Result<(), String> {
        let ip = taildesk_proto::net::canonical(ip);
        let id = ai_session_id(ip);
        let now = Instant::now();
        let is_new = {
            let mut st = self.lock();
            if let Some(until) = st.blocked.get(&ip).copied() {
                if until > now {
                    let left = until.saturating_duration_since(now).as_secs();
                    return Err(format!(
                        "이 주소({ip})의 AI/API 접근은 원격 PC 에서 끊겨 차단되었습니다 ({}분 {}초 뒤 해제)",
                        left / 60,
                        left % 60
                    ));
                }
                st.blocked.remove(&ip);
            }
            match st.ai.get_mut(&id) {
                Some(a) => {
                    a.last = now;
                    a.info.last_active = now_ms();
                    false
                }
                None => {
                    if st.ai.len() >= MAX_AI {
                        // 가장 오래 쉰 것부터 정리
                        if let Some(oldest) = st.ai.iter().min_by_key(|(_, a)| a.last).map(|(k, _)| k.clone()) {
                            st.ai.remove(&oldest);
                        }
                    }
                    let t = now_ms();
                    let info = SessionInfo {
                        id: id.clone(),
                        kind: SessionKind::Ai,
                        device: whois.device.clone(),
                        user: whois.user.clone(),
                        addr: ip.to_string(),
                        client,
                        view_only: false,
                        since: t,
                        last_active: t,
                    };
                    tracing::info!("AI 세션 시작: {id} {}", who(&whois.device, &whois.user));
                    st.ai.insert(id, AiSession { info, ip, last: now });
                    true
                }
            }
        };
        if is_new {
            self.notify_sessions();
        }
        Ok(())
    }

    /// 주기 정리: 쉬는 AI 세션, 지난 차단, whois 캐시.
    pub fn janitor(&self) {
        let now = Instant::now();
        let expired = {
            let mut st = self.lock();
            let before = st.ai.len();
            st.ai.retain(|id, a| {
                let keep = now.saturating_duration_since(a.last) < AI_IDLE;
                if !keep {
                    tracing::info!("AI 세션 만료: {id}");
                }
                keep
            });
            st.blocked.retain(|_, until| *until > now);
            before != st.ai.len()
        };
        self.ts.purge();
        if expired {
            self.notify_sessions();
        }
    }

    // ───────────── 화면·품질 ─────────────

    /// 송출 화면 바꾸기 (모든 시청자 공통). 없는 화면이면 false.
    pub fn select_display(self: &Arc<Self>, id: u32) -> bool {
        let msg = {
            let mut st = self.lock();
            if !st.displays.is_empty() && !st.displays.iter().any(|d| d.id == id) {
                return false;
            }
            st.current = id;
            AgentControl::Displays { list: st.displays.clone(), current: id }
        };
        self.send(DesktopCommand::SetDisplay { id });
        self.broadcast(msg);
        self.request_keyframe();
        true
    }

    /// 품질 (None 은 그대로). 적용된 값을 모든 시청자에 알린다.
    /// (media) auto = 자동 화질 켜기/끄기. 상한이 바뀌면 자동 화질 목표도 상한에서 다시 시작한다.
    pub fn set_quality(&self, bitrate: Option<u32>, fps: Option<u32>, scale: Option<f64>, auto: Option<bool>) {
        let (enc, eff, auto) = {
            let mut st = self.lock();
            if let Some(a) = auto {
                st.auto = a;
            }
            if let Some(b) = bitrate {
                st.enc.bitrate = b.clamp(100_000, 100_000_000);
            }
            if let Some(f) = fps {
                st.enc.fps = f.clamp(1, 60);
            }
            if let Some(s) = scale {
                if s.is_finite() {
                    st.enc.scale = s.clamp(0.25, 1.0);
                }
            }
            let (cap, cap_fps) = (st.enc.bitrate, cap_fps(&st));
            st.abr.reset(cap, cap_fps);
            (st.enc, effective(&st), st.auto)
        };
        tracing::info!("품질: 상한 {} kbps · {} fps · 배율 {} · 자동 {}", enc.bitrate / 1000, enc.fps, enc.scale, if auto { "켬" } else { "끔" });
        self.send(DesktopCommand::SetEncoding(eff));
        self.broadcast(quality_msg(enc, auto));
        self.broadcast_media();
    }

    // ───────────── 플랫폼 요청/응답 ─────────────

    /// 요청형 명령 보내고 응답 기다리기.
    pub async fn request(&self, make: impl FnOnce(u64) -> DesktopCommand, timeout: Duration) -> Result<DesktopEvent, String> {
        let req = self.next_req.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).insert(req, tx);
        self.send(make(req));
        let r = tokio::time::timeout(timeout, rx).await;
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&req);
        match r {
            Ok(Ok(ev)) => Ok(ev),
            Ok(Err(_)) => Err("데스크톱 응답 채널이 닫혔습니다".into()),
            Err(_) => Err(format!("데스크톱이 {}초 안에 응답하지 않았습니다", timeout.as_secs())),
        }
    }

    fn resolve(&self, req: u64, ev: DesktopEvent) {
        if let Some(tx) = self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&req) {
            let _ = tx.send(ev);
        }
    }

    #[cfg(test)]
    pub fn pending_len(&self) -> usize {
        self.pending.lock().unwrap().len()
    }

    // ───────────── 플랫폼 이벤트 ─────────────

    /// Ready: 현재 상태를 다시 보낸다.
    fn on_ready(&self) {
        let mut st = self.lock();
        tracing::info!("데스크톱 준비됨 → 상태 재전송");
        self.send(DesktopCommand::SetEncoding(effective(&st)));
        self.send(DesktopCommand::SetDisplay { id: st.current });
        self.send(DesktopCommand::Banner { sessions: sessions_of(&st) });
        if st.streaming {
            self.send(DesktopCommand::StartStream);
            st.kf_last = Some(Instant::now());
            self.send(DesktopCommand::KeyFrame);
        }
        if st.audio_on {
            self.send(DesktopCommand::SetAudio { on: true });
        }
        drop(st);
        self.feat_on_ready();
    }

    fn handle_event(self: &Arc<Self>, ev: DesktopEvent, video: &mut VideoClock) -> Option<Out> {
        match ev {
            DesktopEvent::Ready => self.on_ready(),
            DesktopEvent::Frame { data, keyframe: _, ts_us, width: _, height: _ } => {
                return Some(Out::Video(Sample { data: Bytes::from(data), duration: video.duration(ts_us), ..Default::default() }));
            }
            DesktopEvent::Audio { data, ts_us: _, samples } => {
                let tracks: Vec<_> = self.lock().viewers.values().filter(|v| v.connected && v.audio_on).map(|v| v.audio.clone()).collect();
                if tracks.is_empty() {
                    return None;
                }
                let duration = Duration::from_micros(samples.max(1) as u64 * 1_000_000 / 48_000);
                return Some(Out::Audio(Sample { data: Bytes::from(data), duration, ..Default::default() }, tracks));
            }
            DesktopEvent::MediaInfo(info) => {
                let changed = {
                    let mut st = self.lock();
                    if st.media != info {
                        tracing::info!(
                            "인코더: {}{} / 소리: {}",
                            if info.video_encoder.is_empty() { "?" } else { &info.video_encoder },
                            if info.hardware { " (하드웨어)" } else { "" },
                            if info.audio { info.audio_source.as_str() } else { "없음" }
                        );
                        st.media = info;
                        true
                    } else {
                        false
                    }
                };
                if changed {
                    self.broadcast_media();
                }
            }
            DesktopEvent::Cursor(shape) => {
                let shape = Arc::new(shape);
                let st = {
                    let mut st = self.lock();
                    st.cursor = Some(shape.clone());
                    st
                };
                for v in st.viewers.values() {
                    let _ = v.tx.send(SessionMsg::Cursor(shape.clone()));
                }
            }
            DesktopEvent::CursorPos { .. } => {} // 이벤트 루프에서 제한 처리
            DesktopEvent::Displays { list, current } => {
                let msg = {
                    let mut st = self.lock();
                    st.displays = list.clone();
                    st.current = current;
                    AgentControl::Displays { list, current }
                };
                self.broadcast(msg);
            }
            DesktopEvent::State(s) => {
                self.lock().desk = s.clone();
                self.broadcast(AgentControl::State { state: s });
            }
            DesktopEvent::Clipboard { text } => {
                self.clear_clip_image();
                self.broadcast(AgentControl::Clip { text })
            }
            ev @ DesktopEvent::ClipboardReply { req, .. } => self.resolve(req, ev),
            ev @ DesktopEvent::Screenshot { req, .. } => self.resolve(req, ev),
            ev @ DesktopEvent::DownloadDir { req, .. } => self.resolve(req, ev),
            ev @ DesktopEvent::UserDirs { req, .. } => self.resolve(req, ev),
            ev @ DesktopEvent::TrashDone { req, .. } => self.resolve(req, ev),
            ev @ DesktopEvent::ActionResult { req, .. } => self.resolve(req, ev),
            DesktopEvent::ChatReply { text } => self.chat_from_local(&text),
            DesktopEvent::InputBlocked { on, reason } => self.on_input_blocked(on, &reason),
            DesktopEvent::ClipboardImage { png, width, height } => self.on_clip_image(png, width, height),
            DesktopEvent::KickRequest { id } => {
                if !self.kick(&id, "원격 PC 화면에서 연결을 끊었습니다") {
                    tracing::warn!("배너 끊기: 세션 {id} 없음");
                }
            }
            DesktopEvent::Log { level, msg } => match level.as_str() {
                "error" => tracing::error!(target: "desktop", "{msg}"),
                "warn" => tracing::warn!(target: "desktop", "{msg}"),
                "debug" => tracing::debug!(target: "desktop", "{msg}"),
                "trace" => tracing::trace!(target: "desktop", "{msg}"),
                _ => tracing::info!(target: "desktop", "{msg}"),
            },
        }
        None
    }
}

pub fn quality_msg(enc: EncodingParams, auto: bool) -> AgentControl {
    AgentControl::Quality { max_bitrate: enc.bitrate, max_fps: enc.fps, scale: enc.scale, auto }
}

/// (media) 이벤트 루프가 트랙에 쓸 것
pub enum Out {
    Video(Sample),
    /// 소리 패킷 + 소리를 켠 세션들의 트랙
    Audio(Sample, Vec<Arc<TrackLocalStaticSample>>),
}

/// (media) 자동 화질의 fps 상한: 자동 + 소프트웨어 인코더면 30fps 로 묶는다 (CPU 보호)
fn cap_fps(st: &State) -> u32 {
    if st.auto && !st.media.hardware {
        st.enc.fps.min(SOFTWARE_AUTO_MAX_FPS)
    } else {
        st.enc.fps
    }
}

/// (media) 플랫폼에 보낼 실제 인코딩 값
fn effective(st: &State) -> EncodingParams {
    if st.auto {
        EncodingParams { bitrate: st.abr.target, fps: st.abr.fps, scale: st.enc.scale }
    } else {
        st.enc
    }
}

fn media_status_of(st: &State) -> MediaStatus {
    let e = effective(st);
    let s = st.abr.last_signal.unwrap_or_default();
    MediaStatus {
        video_encoder: st.media.video_encoder.clone(),
        hardware: st.media.hardware,
        target_bitrate: e.bitrate,
        target_fps: e.fps,
        auto: st.auto,
        loss: (s.raw_loss * 1000.0).round() / 1000.0,
        rtt_ms: s.rtt_ms.round() as u32,
        audio: st.media.audio,
        audio_on: st.audio_on,
        audio_source: st.media.audio_source.clone(),
    }
}

fn sessions_of(st: &State) -> Vec<SessionInfo> {
    let mut v: Vec<SessionInfo> = st.viewers.values().map(|v| v.info.clone()).chain(st.ai.values().map(|a| a.info.clone())).collect();
    v.sort_by(|a, b| a.since.cmp(&b.since).then_with(|| a.id.cmp(&b.id)));
    v
}

/// 프레임 ts 차이 → 샘플 길이.
pub struct VideoClock {
    last_ts: Option<u64>,
}

impl VideoClock {
    pub fn new() -> Self {
        Self { last_ts: None }
    }

    pub fn duration(&mut self, ts_us: u64) -> Duration {
        let d = match self.last_ts {
            Some(p) if ts_us > p => Duration::from_micros((ts_us - p).min(5_000_000)),
            _ => Duration::from_millis(33),
        };
        self.last_ts = Some(ts_us);
        d.max(Duration::from_millis(1))
    }
}

/// 플랫폼 이벤트 처리 루프. 이벤트 채널이 닫히면 돌아온다.
pub async fn event_loop(core: Arc<Core>, mut events: mpsc::UnboundedReceiver<DesktopEvent>) {
    let mut clock = VideoClock::new();
    let mut cpos_last = Instant::now() - Duration::from_secs(1);
    let mut cpos_dirty: Option<(f64, f64, bool)> = None;
    let mut janitor = tokio::time::interval(Duration::from_secs(5));
    janitor.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut abr = tokio::time::interval(ABR_TICK);
    abr.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let playout = || [HeaderExtension::PlayoutDelay(PlayoutDelayExtension { min_delay: 0, max_delay: 0 })];
    loop {
        let flush_at = cpos_last + CPOS_MIN_GAP;
        tokio::select! {
            ev = events.recv() => {
                let Some(ev) = ev else { break };
                if let DesktopEvent::CursorPos { x, y, visible } = ev {
                    core.lock().cpos = Some((x, y, visible));
                    if Instant::now() >= flush_at {
                        cpos_last = Instant::now();
                        cpos_dirty = None;
                        core.broadcast(AgentControl::Cpos { x, y, vis: visible });
                    } else {
                        cpos_dirty = Some((x, y, visible));
                    }
                    continue;
                }
                match core.handle_event(ev, &mut clock) {
                    Some(Out::Video(sample)) => {
                        if let Err(e) = core.video.write_sample_with_extensions(&sample, &playout()).await {
                            tracing::trace!("영상 쓰기 일부 실패: {e}");
                        }
                    }
                    Some(Out::Audio(sample, tracks)) => {
                        for t in tracks {
                            if let Err(e) = t.write_sample(&sample).await {
                                tracing::trace!("소리 쓰기 실패: {e}");
                            }
                        }
                    }
                    None => {}
                }
            }
            _ = tokio::time::sleep_until(flush_at.into()), if cpos_dirty.is_some() => {
                if let Some((x, y, vis)) = cpos_dirty.take() {
                    cpos_last = Instant::now();
                    core.broadcast(AgentControl::Cpos { x, y, vis });
                }
            }
            _ = janitor.tick() => core.janitor(),
            _ = abr.tick() => core.abr_tick(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn core() -> (Arc<Core>, mpsc::UnboundedReceiver<DesktopCommand>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let cfg = AgentConfig { tailscale_bin: Some("/nonexistent/tailscale".into()), ..Default::default() };
        (Core::new(cfg, tx).unwrap(), rx)
    }

    fn drain(rx: &mut mpsc::UnboundedReceiver<DesktopCommand>) -> Vec<DesktopCommand> {
        let mut v = vec![];
        while let Ok(c) = rx.try_recv() {
            v.push(c);
        }
        v
    }

    fn viewer(id: &str) -> SessionInfo {
        SessionInfo { id: id.into(), device: "dev".into(), user: "u".into(), ..Default::default() }
    }

    #[tokio::test]
    async fn stream_start_stop_and_keyframe_throttle() {
        let (c, mut rx) = core();
        let (stx, mut srx) = mpsc::unbounded_channel();
        c.add_viewer(viewer("s-a"), stx).unwrap();
        assert!(matches!(srx.try_recv().unwrap(), SessionMsg::Control(AgentControl::Sessions { .. })));
        let cmds = drain(&mut rx);
        assert!(cmds.iter().any(|c| matches!(c, DesktopCommand::Banner { sessions } if sessions.len() == 1)));
        assert!(!cmds.iter().any(|c| matches!(c, DesktopCommand::StartStream)));
        c.viewer_connected("s-a");
        let cmds = drain(&mut rx);
        assert_eq!(cmds.iter().filter(|c| matches!(c, DesktopCommand::StartStream)).count(), 1);
        assert_eq!(cmds.iter().filter(|c| matches!(c, DesktopCommand::KeyFrame)).count(), 1, "{cmds:?}");
        // 500ms 안의 요청은 한 번으로 모아서 나중에
        c.request_keyframe();
        c.request_keyframe();
        assert!(drain(&mut rx).is_empty());
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert_eq!(drain(&mut rx).iter().filter(|c| matches!(c, DesktopCommand::KeyFrame)).count(), 1);
        // 마지막 시청자 나감 → rel + StopStream + Banner(빈 목록)
        c.remove_viewer("s-a");
        let cmds = drain(&mut rx);
        assert!(cmds.iter().any(|c| matches!(c, DesktopCommand::Input { event: InputEvent::ReleaseAll, .. })));
        assert!(cmds.iter().any(|c| matches!(c, DesktopCommand::StopStream)));
        assert!(cmds.iter().any(|c| matches!(c, DesktopCommand::Banner { sessions } if sessions.is_empty())));
        assert!(!c.is_streaming());
    }

    #[tokio::test]
    async fn ai_sessions_block_and_expire() {
        let (c, mut rx) = core();
        let ip: IpAddr = "100.127.226.94".parse().unwrap();
        let w = Whois { device: "mac".into(), user: "me".into() };
        c.touch_ai(ip, &w, ClientInfo::default()).unwrap();
        let s = c.sessions();
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].id, "ai-100-127-226-94");
        assert_eq!(s[0].kind, SessionKind::Ai);
        assert!(drain(&mut rx).iter().any(|c| matches!(c, DesktopCommand::Banner { sessions } if sessions.len() == 1)));
        assert!(c.kick("ai-100-127-226-94", "test"));
        assert!(c.sessions().is_empty());
        let e = c.touch_ai(ip, &w, ClientInfo::default()).unwrap_err();
        assert!(e.contains("차단"), "{e}");
        // 다른 주소는 괜찮음
        c.touch_ai("100.64.0.9".parse().unwrap(), &w, ClientInfo::default()).unwrap();
        // 만료
        c.lock().ai.values_mut().for_each(|a| a.last = Instant::now() - AI_IDLE - Duration::from_secs(1));
        c.janitor();
        assert!(c.sessions().is_empty());
    }

    #[tokio::test]
    async fn request_timeout_cleans_pending() {
        let (c, _rx) = core();
        let r = c.request(|req| DesktopCommand::GetClipboard { req }, Duration::from_millis(50)).await;
        assert!(r.is_err());
        assert_eq!(c.pending_len(), 0);
    }

    #[test]
    fn video_clock() {
        let mut v = VideoClock::new();
        assert_eq!(v.duration(1_000_000), Duration::from_millis(33));
        assert_eq!(v.duration(1_050_000), Duration::from_millis(50));
        assert_eq!(v.duration(1_050_000), Duration::from_millis(33));
        assert_eq!(v.duration(100_000_000), Duration::from_secs(5));
    }
}
