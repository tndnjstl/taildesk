//! Rust → Kotlin 으로 넘기는 '할 일'([`Op`]) 과 그 대기열([`OpQueue`]).
//!
//! Kotlin(AgentService 의 명령 스레드)이 `nativePoll(timeoutMs)` 로 하나씩 꺼내 간다. 형식은 JSON 한 줄:
//!
//! | JSON | 뜻 (Kotlin 이 할 일) |
//! |---|---|
//! | `{"op":"stream","on":true}` | 송출 시작/중지 (인코더 켜기/끄기, VirtualDisplay 는 유지) |
//! | `{"op":"keyFrame"}` | 다음 프레임 IDR (`PARAMETER_KEY_REQUEST_SYNC_FRAME`) |
//! | `{"op":"encoding","bitrate":8000000,"fps":30,"scale":1.0}` | 비트레이트(즉시)·fps·배율(인코더 다시 만들기) |
//! | `{"op":"display","id":0}` | 화면 선택 (폰은 0번 하나라 무시) |
//! | `{"op":"screenshot","req":1,"scale":0.5,"format":"png","quality":80}` | 스크린샷 → `nativeScreenshot(req, …)` |
//! | `{"op":"setClip","text":"…"}` / `{"op":"getClip","req":2}` | 클립보드 쓰기 / 읽어서 `{"ev":"clipboardReply"}` |
//! | `{"op":"sessions","list":[SessionInfo]}` | 접속자 목록 (알림 = 배너 대체) |
//! | `{"op":"touch","a":"down"\|"move"\|"up"\|"cancel","x":0.5,"y":0.5}` | 한 손가락 터치 (0~1, 지금 화면 방향 기준) |
//! | `{"op":"scroll","x":0.5,"y":0.5,"dx":0,"dy":1}` | 휠 (칸 단위, dy>0 = 아래로 = 손가락은 위로 쓸기) |
//! | `{"op":"global","a":"back"\|"home"\|"recents"\|"notifications"\|"quickSettings"\|"powerDialog"\|"lockScreen"\|"screenshot"}` | 접근성 전역 동작 |
//! | `{"op":"text","s":"안녕"}` | 포커스된 입력칸 커서 자리에 글자 넣기 |
//! | `{"op":"key","k":"enter"\|"backspace"\|…,"shift":false}` | 편집 키 ([`EditKey`]) |
//! | `{"op":"volume","d":1}` / `{"op":"media","k":"playPause"}` | 소리 크기(1 크게, -1 작게, 0 음소거 전환) / 미디어 키 |
//! | `{"op":"closed"}` | 에이전트가 멈춤 → 명령 스레드 끝내기 |

use std::collections::VecDeque;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use taildesk_proto::SessionInfo;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TouchAction {
    Down,
    Move,
    Up,
    /// 연결 끊김·포커스 잃음: 진행 중인 터치를 (클릭 없이) 끝낸다
    Cancel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum GlobalAction {
    Back,
    Home,
    Recents,
    Notifications,
    QuickSettings,
    PowerDialog,
    LockScreen,
    Screenshot,
}

/// 입력칸 편집 키
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum EditKey {
    Enter,
    Backspace,
    Delete,
    Tab,
    Left,
    Right,
    Up,
    Down,
    End,
    PageUp,
    PageDown,
    SelectAll,
    Copy,
    Cut,
    Paste,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum MediaKey {
    PlayPause,
    Next,
    Previous,
    Stop,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "op", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Op {
    Stream { on: bool },
    KeyFrame,
    Encoding { bitrate: u32, fps: u32, scale: f64 },
    Display { id: u32 },
    Screenshot { req: u64, scale: f64, format: &'static str, quality: u8 },
    SetClip { text: String },
    GetClip { req: u64 },
    Sessions { list: Vec<SessionInfo> },
    Touch { a: TouchAction, x: f64, y: f64 },
    Scroll { x: f64, y: f64, dx: f64, dy: f64 },
    Global { a: GlobalAction },
    Text { s: String },
    Key { k: EditKey, shift: bool },
    Volume { d: i32 },
    Media { k: MediaKey },
    /// 시청자가 보낸 채팅 → 폰 알림 (답장은 KotlinEvent::ChatReply)
    Chat { from: String, text: String },
    Closed,
}

impl Op {
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| r#"{"op":"invalid"}"#.into())
    }
}

/// 대기열이 이만큼 쌓이면 (Kotlin 이 멈춤) 오래된 터치 이동·휠부터 버린다
const MAX_QUEUE: usize = 4096;

/// [`OpQueue::poll`] 결과
#[derive(Debug, PartialEq)]
pub enum Polled {
    Op(Op),
    Timeout,
    /// 에이전트가 멈춤 (다시 시작하면 열린다)
    Closed,
}

#[derive(Default)]
struct Q {
    ops: VecDeque<Op>,
    closed: bool,
}

/// 여러 스레드가 넣고(명령 중계) 한 스레드가 꺼내는(Kotlin) 대기열.
///
/// 넣을 때 합치기: 연달은 `touch move` 는 마지막 것만, 같은 자리 `scroll` 은 더하기, 연달은 `text` 는 이어 붙이기.
/// (Kotlin 이 잠깐 밀려도 동작이 쌓이지 않고, 빠른 타자도 입력칸에 한 번에 들어간다.)
#[derive(Default)]
pub struct OpQueue {
    q: Mutex<Q>,
    cv: Condvar,
}

impl OpQueue {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Q> {
        self.q.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn push(&self, op: Op) {
        let mut q = self.lock();
        if q.closed {
            return;
        }
        let merged = match (q.ops.back_mut(), &op) {
            (Some(Op::Touch { a: TouchAction::Move, x, y }), Op::Touch { a: TouchAction::Move, x: nx, y: ny }) => {
                *x = *nx;
                *y = *ny;
                true
            }
            (Some(Op::Scroll { x, y, dx, dy }), Op::Scroll { x: nx, y: ny, dx: ndx, dy: ndy }) if (*x - nx).abs() < 0.02 && (*y - ny).abs() < 0.02 => {
                *dx += ndx;
                *dy += ndy;
                true
            }
            (Some(Op::Text { s }), Op::Text { s: ns }) if s.len() + ns.len() <= 4096 => {
                s.push_str(ns);
                true
            }
            _ => false,
        };
        if !merged {
            if q.ops.len() >= MAX_QUEUE {
                // 오래된 이동·휠부터 버린다 (없으면 가장 오래된 것)
                let idx = q.ops.iter().position(|o| matches!(o, Op::Touch { a: TouchAction::Move, .. } | Op::Scroll { .. })).unwrap_or(0);
                q.ops.remove(idx);
            }
            q.ops.push_back(op);
        }
        drop(q);
        self.cv.notify_one();
    }

    /// 하나 꺼내기. 없으면 `timeout` 까지 기다린다.
    pub fn poll(&self, timeout: Duration) -> Polled {
        let deadline = Instant::now() + timeout;
        let mut q = self.lock();
        loop {
            if let Some(op) = q.ops.pop_front() {
                return Polled::Op(op);
            }
            if q.closed {
                return Polled::Closed;
            }
            let now = Instant::now();
            if now >= deadline {
                return Polled::Timeout;
            }
            q = self.cv.wait_timeout(q, deadline - now).map(|(g, _)| g).unwrap_or_else(|e| e.into_inner().0);
        }
    }

    /// 닫기: 남은 것 버리고 기다리는 쪽을 깨운다 (`Closed`)
    pub fn close(&self) {
        let mut q = self.lock();
        q.closed = true;
        q.ops.clear();
        drop(q);
        self.cv.notify_all();
    }

    /// 다시 열기 (에이전트 시작)
    pub fn reopen(&self) {
        let mut q = self.lock();
        q.closed = false;
        q.ops.clear();
    }

    pub fn len(&self) -> usize {
        self.lock().ops.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn op(p: Polled) -> Op {
        match p {
            Polled::Op(o) => o,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn json_shapes() {
        assert_eq!(Op::Stream { on: true }.to_json(), r#"{"op":"stream","on":true}"#);
        assert_eq!(Op::KeyFrame.to_json(), r#"{"op":"keyFrame"}"#);
        assert_eq!(Op::Touch { a: TouchAction::Down, x: 0.5, y: 0.25 }.to_json(), r#"{"op":"touch","a":"down","x":0.5,"y":0.25}"#);
        assert_eq!(Op::Global { a: GlobalAction::QuickSettings }.to_json(), r#"{"op":"global","a":"quickSettings"}"#);
        assert_eq!(Op::Key { k: EditKey::SelectAll, shift: false }.to_json(), r#"{"op":"key","k":"selectAll","shift":false}"#);
        assert_eq!(Op::GetClip { req: 7 }.to_json(), r#"{"op":"getClip","req":7}"#);
        assert_eq!(
            Op::Screenshot { req: 3, scale: 0.5, format: "jpeg", quality: 80 }.to_json(),
            r#"{"op":"screenshot","req":3,"scale":0.5,"format":"jpeg","quality":80}"#
        );
        assert_eq!(Op::Media { k: MediaKey::PlayPause }.to_json(), r#"{"op":"media","k":"playPause"}"#);
        assert_eq!(Op::Closed.to_json(), r#"{"op":"closed"}"#);
        let s = Op::Sessions { list: vec![SessionInfo { id: "s-1".into(), device: "mac".into(), ..Default::default() }] }.to_json();
        assert!(s.starts_with(r#"{"op":"sessions","list":[{"id":"s-1","kind":"viewer","device":"mac""#), "{s}");
    }

    #[test]
    fn merge_moves_scroll_text() {
        let q = OpQueue::new();
        q.push(Op::Touch { a: TouchAction::Down, x: 0.1, y: 0.1 });
        q.push(Op::Touch { a: TouchAction::Move, x: 0.2, y: 0.2 });
        q.push(Op::Touch { a: TouchAction::Move, x: 0.3, y: 0.3 });
        q.push(Op::Touch { a: TouchAction::Up, x: 0.3, y: 0.3 });
        q.push(Op::Scroll { x: 0.5, y: 0.5, dx: 0.0, dy: 1.0 });
        q.push(Op::Scroll { x: 0.5, y: 0.5, dx: 0.0, dy: 2.0 });
        q.push(Op::Scroll { x: 0.9, y: 0.9, dx: 0.0, dy: 1.0 });
        q.push(Op::Text { s: "안".into() });
        q.push(Op::Text { s: "녕".into() });
        assert_eq!(q.len(), 6);
        let d = Duration::ZERO;
        assert_eq!(op(q.poll(d)), Op::Touch { a: TouchAction::Down, x: 0.1, y: 0.1 });
        assert_eq!(op(q.poll(d)), Op::Touch { a: TouchAction::Move, x: 0.3, y: 0.3 });
        assert_eq!(op(q.poll(d)), Op::Touch { a: TouchAction::Up, x: 0.3, y: 0.3 });
        assert_eq!(op(q.poll(d)), Op::Scroll { x: 0.5, y: 0.5, dx: 0.0, dy: 3.0 });
        assert_eq!(op(q.poll(d)), Op::Scroll { x: 0.9, y: 0.9, dx: 0.0, dy: 1.0 });
        assert_eq!(op(q.poll(d)), Op::Text { s: "안녕".into() });
        assert_eq!(q.poll(Duration::from_millis(20)), Polled::Timeout);
    }

    #[test]
    fn close_wakes_waiter_and_reopen() {
        let q = std::sync::Arc::new(OpQueue::new());
        let q2 = q.clone();
        let t = std::thread::spawn(move || q2.poll(Duration::from_secs(10)));
        std::thread::sleep(Duration::from_millis(50));
        q.close();
        assert_eq!(t.join().unwrap(), Polled::Closed);
        q.push(Op::KeyFrame); // 닫힌 뒤엔 버림
        assert_eq!(q.poll(Duration::ZERO), Polled::Closed);
        q.reopen();
        q.push(Op::KeyFrame);
        assert_eq!(op(q.poll(Duration::ZERO)), Op::KeyFrame);
    }

    #[test]
    fn bounded() {
        let q = OpQueue::new();
        for i in 0..(MAX_QUEUE + 10) {
            q.push(Op::GetClip { req: i as u64 });
        }
        assert_eq!(q.len(), MAX_QUEUE);
        // 가장 오래된 것이 버려졌다
        assert_eq!(op(q.poll(Duration::ZERO)), Op::GetClip { req: 10 });
    }
}
