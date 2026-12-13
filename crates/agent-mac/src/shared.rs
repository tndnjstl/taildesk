//! 플랫폼 스레드들이 같이 보는 상태.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::RwLock;
use std::time::Instant;

use taildesk_proto::{DesktopEvent, DesktopState, MediaInfo};
use tokio::sync::mpsc::UnboundedSender;

use crate::displays::Display;

pub struct Shared {
    /// 플랫폼 → 코어 이벤트
    pub evt: UnboundedSender<DesktopEvent>,
    pub displays: RwLock<Vec<Display>>,
    /// 송출 중인 화면 번호 (displays 의 순번)
    pub current: AtomicU32,
    /// 시청자가 있어 송출해야 하는 상태 (StartStream ~ StopStream)
    pub streaming: AtomicBool,
    /// 실제로 캡처 스트림이 돌고 있음
    pub capturing: AtomicBool,
    /// 커서 모양을 다시 보내라는 표시 (키프레임 때)
    pub cursor_resend: AtomicBool,
    pub locked: AtomicBool,
    /// 권한 상태 (감시 스레드가 10초마다 갱신) → DesktopState.problems
    pub perm_screen: AtomicBool,
    pub perm_ax: AtomicBool,
    /// 마지막으로 보낸 상태 (같으면 다시 안 보냄)
    last_state: std::sync::Mutex<Option<DesktopState>>,
    /// 단조 시계 기준점 (Frame.ts_us)
    pub epoch: Instant,
    /// (media) 인코더·소리 정보 (바뀌면 DesktopEvent::MediaInfo)
    media: std::sync::Mutex<MediaInfo>,
}

impl Shared {
    pub fn new(evt: UnboundedSender<DesktopEvent>) -> Self {
        Self {
            evt,
            displays: RwLock::new(crate::displays::enumerate()),
            current: AtomicU32::new(0),
            streaming: AtomicBool::new(false),
            capturing: AtomicBool::new(false),
            cursor_resend: AtomicBool::new(true),
            locked: AtomicBool::new(false),
            perm_screen: AtomicBool::new(true),
            perm_ax: AtomicBool::new(true),
            last_state: std::sync::Mutex::new(None),
            epoch: Instant::now(),
            media: std::sync::Mutex::new(MediaInfo::default()),
        }
    }

    /// (media) 인코더·소리 정보를 고치고, 바뀌었으면 코어에 알린다
    pub fn set_media(&self, f: impl FnOnce(&mut MediaInfo)) {
        let mut m = self.media.lock().unwrap();
        let old = m.clone();
        f(&mut m);
        if *m != old {
            self.send(DesktopEvent::MediaInfo(m.clone()));
        }
    }

    /// (media) 지금 인코더·소리 정보를 다시 보낸다 (코어가 새로 붙었을 때)
    pub fn send_media(&self) {
        let m = self.media.lock().unwrap().clone();
        self.send(DesktopEvent::MediaInfo(m));
    }

    pub fn send(&self, e: DesktopEvent) {
        let _ = self.evt.send(e);
    }

    /// 현재 송출 화면 (없으면 None)
    pub fn current_display(&self) -> Option<Display> {
        let list = self.displays.read().unwrap();
        let i = self.current.load(Ordering::Relaxed) as usize;
        list.get(i).or_else(|| list.first()).cloned()
    }

    pub fn display(&self, id: u32) -> Option<Display> {
        self.displays.read().unwrap().get(id as usize).cloned()
    }

    pub fn now_us(&self) -> u64 {
        self.epoch.elapsed().as_micros() as u64
    }

    pub fn send_displays(&self) {
        let list: Vec<_> = self.displays.read().unwrap().iter().map(|d| d.info.clone()).collect();
        self.send(DesktopEvent::Displays { list, current: self.current.load(Ordering::Relaxed) });
    }

    pub fn state(&self) -> DesktopState {
        DesktopState {
            desktop: "default".into(),
            session_id: 0,
            user: current_user(),
            locked: self.locked.load(Ordering::Relaxed),
            capturing: self.capturing.load(Ordering::Relaxed),
            problems: self.problems(),
        }
    }

    /// 사용자에게 보여 줄 문제 (권한 없음 등)
    pub fn problems(&self) -> Vec<String> {
        let mut v = Vec::new();
        if !self.perm_screen.load(Ordering::Relaxed) {
            v.push("화면 기록 권한 없음 — 시스템 설정 > 개인정보 보호 및 보안 > 화면 및 시스템 오디오 기록에서 'TailDesk Agent' 켜기".into());
        }
        if !self.perm_ax.load(Ordering::Relaxed) {
            v.push("손쉬운 사용 권한 없음(원격 입력 불가) — 시스템 설정 > 개인정보 보호 및 보안 > 손쉬운 사용에서 'TailDesk Agent' 켜기".into());
        }
        v
    }

    /// 상태가 바뀌었으면(또는 force) State 이벤트
    pub fn publish_state(&self, force: bool) {
        let st = self.state();
        let mut last = self.last_state.lock().unwrap();
        if force || last.as_ref() != Some(&st) {
            *last = Some(st.clone());
            self.send(DesktopEvent::State(st));
        }
    }

    /// 플랫폼 쪽 알림성 로그. 코어와 같은 프로세스·같은 tracing 구독자라 `DesktopEvent::Log` 로 보내면
    /// 코어가 그대로 다시 찍어 두 줄이 된다 → tracing 으로 한 번만 남긴다.
    pub fn log(&self, level: &str, msg: impl Into<String>) {
        let msg = msg.into();
        match level {
            "error" => tracing::error!("{msg}"),
            "warn" => tracing::warn!("{msg}"),
            "debug" => tracing::debug!("{msg}"),
            _ => tracing::info!("{msg}"),
        }
    }
}

/// 로그인한 사용자 (짧은 이름)
pub fn current_user() -> String {
    std::env::var("USER").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| objc2_foundation::NSUserName().to_string())
}

/// 이 스레드의 QoS 를 올린다 (효율 코어로 밀려 인코딩·입력이 느려지는 것 방지)
pub fn set_thread_qos(interactive: bool) {
    let class = if interactive { libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE } else { libc::qos_class_t::QOS_CLASS_USER_INITIATED };
    unsafe {
        libc::pthread_set_qos_class_self_np(class, 0);
    }
}

/// 개발용: 배너가 캡처에 찍히게 (모양 확인)
pub fn debug_show_banner() -> bool {
    std::env::var_os("TAILDESK_DEBUG_SHOW_BANNER").is_some_and(|v| v != "0")
}
