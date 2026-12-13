//! 코어 쪽 추가 기능 상태: 채팅 기록, 원격 동작(화면 잠그기·입력 차단·재시작), 클립보드 이미지,
//! 콘솔 사용자 폴더·휴지통 요청. (파일 관리자 채널 처리는 [`crate::fsmgr`])

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use taildesk_proto::{now_ms, ActionKind, AgentControl, ChatMessage, DesktopCommand, DesktopEvent, RemoteAction, SessionKind, UserDirs};

use crate::core::Core;
use crate::sysinfo::who;

/// control `features` 로 알리는 기능 목록
pub const FEATURES: &[&str] = &["fs", "chat", "actions", "clipImage"];
/// 기억하는 채팅 수 (새로 붙은 시청자에게 보냄)
const CHAT_HISTORY: usize = 50;
/// 이보다 오래된 채팅은 새 시청자에게 보내지 않음
const CHAT_HISTORY_MAX_AGE_MS: u64 = 6 * 3600 * 1000;
const CHAT_MAX_CHARS: usize = 2000;
const USER_DIRS_TIMEOUT: Duration = Duration::from_secs(3);
const TRASH_TIMEOUT: Duration = Duration::from_secs(120);
const ACTION_TIMEOUT: Duration = Duration::from_secs(10);

struct ClipImg {
    seq: u64,
    png: Arc<Vec<u8>>,
    width: u32,
    height: u32,
}

#[derive(Default)]
pub struct FeatState {
    chat: Mutex<VecDeque<ChatMessage>>,
    next_chat: AtomicU64,
    clip: Mutex<Option<ClipImg>>,
    clip_seq: AtomicU64,
    /// 입력 차단 중이면 Some(켠 사람)
    blocked: Mutex<Option<String>>,
    /// 플랫폼이 재시작을 받아들임 → 종료 때 시청자에게 kicked 대신 '다시 연결' 을 알림
    pub(crate) restarting: AtomicBool,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn chat_msg(m: &ChatMessage) -> AgentControl {
    AgentControl::Chat { id: m.id, from: m.from.clone(), from_id: m.from_id.clone(), text: m.text.clone(), ts: m.ts }
}

fn notice(level: &str, text: impl Into<String>) -> AgentControl {
    AgentControl::Notice { level: level.into(), text: text.into() }
}

impl Core {
    /// control 이 열린 직후: 기능 목록, 최근 채팅, 클립보드 이미지 알림, 입력 차단 상태
    pub fn send_feature_initial(&self, id: &str) {
        self.send_to(id, AgentControl::Features { list: FEATURES.iter().map(|s| s.to_string()).collect() });
        let now = now_ms();
        let hist: Vec<ChatMessage> = lock(&self.feat.chat).iter().filter(|m| now.saturating_sub(m.ts) < CHAT_HISTORY_MAX_AGE_MS).cloned().collect();
        for m in &hist {
            self.send_to(id, chat_msg(m));
        }
        if let Some(c) = lock(&self.feat.clip).as_ref() {
            self.send_to(id, AgentControl::ClipImage { seq: c.seq, size: c.png.len() as u64, width: c.width, height: c.height });
        }
        if let Some(by) = lock(&self.feat.blocked).clone() {
            self.send_to(id, AgentControl::InputBlocked { on: true, by });
        }
    }

    fn push_chat(&self, from: String, from_id: String, text: String) -> ChatMessage {
        let m = ChatMessage { id: self.feat.next_chat.fetch_add(1, Ordering::Relaxed) + 1, from, from_id, text, ts: now_ms() };
        {
            let mut h = lock(&self.feat.chat);
            if h.len() >= CHAT_HISTORY {
                h.pop_front();
            }
            h.push_back(m.clone());
        }
        self.broadcast(chat_msg(&m));
        m
    }

    /// 시청자가 보낸 채팅 → 모든 시청자 + 원격 PC 배너
    pub fn chat_from_viewer(&self, id: &str, text: &str) -> Result<(), String> {
        let text = clean_chat(text)?;
        let from = self.session(id).map(|s| who(&s.device, &s.user)).unwrap_or_else(|| "시청자".into());
        tracing::info!("채팅 [{from}] {} 글자", text.chars().count());
        let m = self.push_chat(from, id.to_string(), text);
        self.send(DesktopCommand::Chat { msg: m });
        Ok(())
    }

    /// 원격 PC 앞의 사람이 배너에서 답장
    pub fn chat_from_local(&self, text: &str) {
        let Ok(text) = clean_chat(text) else { return };
        let user = self.desktop_state().user;
        let from = if user.is_empty() { "원격 PC".to_string() } else { format!("{user} (원격 PC)") };
        tracing::info!("채팅 [원격 PC] {} 글자", text.chars().count());
        self.push_chat(from, "local".into(), text);
    }

    /// 콘솔 사용자 폴더들. 플랫폼이 답하지 않으면 이 프로세스 기준 홈.
    pub async fn user_dirs(&self) -> UserDirs {
        if let Ok(DesktopEvent::UserDirs { dirs: Some(d), .. }) = self.request(|req| DesktopCommand::GetUserDirs { req }, USER_DIRS_TIMEOUT).await {
            if !d.home.is_empty() {
                return d;
            }
        }
        let home = crate::fsmgr::fallback_home();
        let sub = |n: &str| {
            let p = std::path::Path::new(&home).join(n);
            if p.is_dir() {
                p.to_string_lossy().into_owned()
            } else {
                String::new()
            }
        };
        UserDirs { user: String::new(), desktop: sub("Desktop"), documents: sub("Documents"), downloads: sub("Downloads"), home: home.clone() }
    }

    /// 휴지통으로 (플랫폼이 처리). 지원하지 않으면 Err.
    pub async fn trash(&self, paths: Vec<String>) -> Result<(), String> {
        match self.request(|req| DesktopCommand::Trash { req, paths }, TRASH_TIMEOUT).await {
            Ok(DesktopEvent::TrashDone { error: None, .. }) => Ok(()),
            Ok(DesktopEvent::TrashDone { error: Some(e), .. }) => Err(e),
            Ok(_) => Err("잘못된 응답".into()),
            Err(_) => Err("이 원격 PC 에서는 휴지통을 쓸 수 없습니다".into()),
        }
    }

    // ───────────── 클립보드 이미지 ─────────────

    pub fn on_clip_image(&self, png: Vec<u8>, width: u32, height: u32) {
        let seq = self.feat.clip_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let size = png.len() as u64;
        tracing::info!("원격 클립보드 이미지 {width}x{height} ({size} 바이트)");
        *lock(&self.feat.clip) = Some(ClipImg { seq, png: Arc::new(png), width, height });
        self.broadcast(AgentControl::ClipImage { seq, size, width, height });
    }

    pub fn clip_image(&self, seq: u64) -> Option<Arc<Vec<u8>>> {
        lock(&self.feat.clip).as_ref().filter(|c| c.seq == seq).map(|c| c.png.clone())
    }

    /// 원격 클립보드가 텍스트로 바뀌면 이미지는 더 이상 유효하지 않음
    pub fn clear_clip_image(&self) {
        lock(&self.feat.clip).take();
    }

    // ───────────── 원격 동작 ─────────────

    fn set_blocked(&self, on: bool, by: String) {
        let changed = {
            let mut b = lock(&self.feat.blocked);
            let was = b.is_some();
            *b = if on { Some(by.clone()) } else { None };
            was != on
        };
        if changed {
            self.broadcast(AgentControl::InputBlocked { on, by });
        }
    }

    /// 플랫폼이 알려 온 입력 차단 변화 (예: Ctrl+Alt+Del 로 풀림)
    pub fn on_input_blocked(&self, on: bool, reason: &str) {
        tracing::info!("입력 차단 {} ({reason})", if on { "켜짐" } else { "풀림" });
        let was = lock(&self.feat.blocked).is_some();
        self.set_blocked(on, String::new());
        if was && !on && !reason.is_empty() {
            self.broadcast(notice("warn", format!("원격 PC 의 입력 차단이 풀렸습니다: {reason}")));
        }
    }

    /// 데스크톱 백엔드가 새로 붙음(윈도우 헬퍼 재시작 등) → 차단은 풀린 상태
    pub fn feat_on_ready(&self) {
        if lock(&self.feat.blocked).is_some() {
            self.on_input_blocked(false, "원격 화면 연결이 다시 시작됨");
        }
    }

    /// 시청자가 나감: 조작할 수 있는 시청자가 아무도 없으면 입력 차단을 푼다 (원격 PC 가 막힌 채 남지 않게)
    pub fn feat_after_viewer_removed(self: &Arc<Self>) {
        if lock(&self.feat.blocked).is_none() {
            return;
        }
        let controllers = self.sessions().iter().filter(|s| s.kind == SessionKind::Viewer && !s.view_only).count();
        if controllers > 0 {
            return;
        }
        tracing::info!("조작하는 시청자가 없어 입력 차단을 풉니다");
        self.set_blocked(false, String::new());
        let core = self.clone();
        tokio::spawn(async move {
            let _ = core.request(|req| DesktopCommand::Action { req, action: RemoteAction::BlockInput { on: false } }, ACTION_TIMEOUT).await;
        });
    }

    /// 시청자의 원격 동작 요청. 결과는 그 시청자에게 notice 로.
    pub fn remote_action(self: &Arc<Self>, id: &str, kind: ActionKind) {
        if self.is_view_only(id) {
            self.send_to(id, notice("warn", "보기 전용 세션은 원격 동작을 쓸 수 없습니다"));
            return;
        }
        let by = self.session(id).map(|s| who(&s.device, &s.user)).unwrap_or_default();
        let action = match kind {
            ActionKind::LockScreen => RemoteAction::LockScreen,
            ActionKind::BlockInput => RemoteAction::BlockInput { on: true },
            ActionKind::UnblockInput => RemoteAction::BlockInput { on: false },
            ActionKind::RestartAgent => RemoteAction::RestartAgent,
        };
        tracing::info!("원격 동작 {action:?} 요청: {by}");
        let core = self.clone();
        let id = id.to_string();
        tokio::spawn(async move {
            let r = core.request(|req| DesktopCommand::Action { req, action }, ACTION_TIMEOUT).await;
            match r {
                Ok(DesktopEvent::ActionResult { result: Ok(msg), .. }) => {
                    if let RemoteAction::BlockInput { on } = action {
                        core.set_blocked(on, by.clone());
                    }
                    if matches!(action, RemoteAction::RestartAgent) {
                        core.feat.restarting.store(true, Ordering::SeqCst);
                        core.broadcast(notice("warn", format!("{by} 님이 에이전트를 다시 시작합니다 — 잠시 뒤 자동으로 다시 연결됩니다")));
                    } else if !msg.is_empty() {
                        core.send_to(&id, notice("info", msg));
                    }
                }
                Ok(DesktopEvent::ActionResult { result: Err(e), .. }) => core.send_to(&id, notice("error", e)),
                Ok(_) => core.send_to(&id, notice("error", "잘못된 응답")),
                Err(_) => core.send_to(&id, notice("error", "원격 PC 가 이 동작을 지원하지 않거나 응답하지 않습니다")),
            }
        });
    }
}

fn clean_chat(text: &str) -> Result<String, String> {
    let t = text.trim();
    if t.is_empty() {
        return Err("빈 메시지".into());
    }
    let t: String = t.chars().filter(|c| !c.is_control() || *c == '\n').take(CHAT_MAX_CHARS).collect();
    Ok(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_text() {
        assert!(clean_chat("  ").is_err());
        assert_eq!(clean_chat(" 안녕\u{7}\n하세요 ").unwrap(), "안녕\n하세요");
        assert_eq!(clean_chat(&"가".repeat(5000)).unwrap().chars().count(), CHAT_MAX_CHARS);
    }
}
