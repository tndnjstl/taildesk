//! 로그: 안드로이드에선 logcat(태그 `TailDeskAgent`), 그리고 앱 화면에 보여 줄 최근 로그 고리 버퍼.

use std::collections::VecDeque;
use std::io::Write;
use std::sync::{Mutex, Once};

use tracing::{Level, Metadata};
use tracing_subscriber::fmt::MakeWriter;

const RING_MAX: usize = 300;
static RING: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
static INIT: Once = Once::new();

/// 앱 화면용 최근 로그에 한 줄 더하기
pub fn remember(line: &str) {
    let line = line.trim_end();
    if line.is_empty() {
        return;
    }
    let mut r = RING.lock().unwrap_or_else(|e| e.into_inner());
    if r.len() >= RING_MAX {
        r.pop_front();
    }
    r.push_back(line.to_string());
}

/// 최근 로그 (오래된 것부터, 최대 `n` 줄)
pub fn recent(n: usize) -> Vec<String> {
    let r = RING.lock().unwrap_or_else(|e| e.into_inner());
    r.iter().skip(r.len().saturating_sub(n)).cloned().collect()
}

#[cfg(target_os = "android")]
mod logcat {
    use std::ffi::{c_char, c_int, CString};

    #[link(name = "log")]
    extern "C" {
        fn __android_log_write(prio: c_int, tag: *const c_char, text: *const c_char) -> c_int;
    }

    pub fn write(prio: i32, text: &str) {
        let tag = c"TailDeskAgent";
        let Ok(msg) = CString::new(text.replace('\0', " ")) else { return };
        // SAFETY: 두 포인터 모두 NUL 로 끝나는 살아 있는 C 문자열
        unsafe {
            __android_log_write(prio, tag.as_ptr(), msg.as_ptr());
        }
    }
}

/// 줄 하나를 모았다가 버려질 때 logcat + 고리 버퍼로
pub struct LineWriter {
    buf: Vec<u8>,
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    prio: i32,
}

impl Write for LineWriter {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.buf.extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Drop for LineWriter {
    fn drop(&mut self) {
        let s = String::from_utf8_lossy(&self.buf);
        remember(&s);
        #[cfg(target_os = "android")]
        logcat::write(self.prio, s.trim_end());
        #[cfg(not(target_os = "android"))]
        eprint!("{s}");
    }
}

pub struct Maker;

fn prio(level: &Level) -> i32 {
    // android/log.h: VERBOSE 2, DEBUG 3, INFO 4, WARN 5, ERROR 6
    match *level {
        Level::TRACE => 2,
        Level::DEBUG => 3,
        Level::INFO => 4,
        Level::WARN => 5,
        Level::ERROR => 6,
    }
}

impl<'a> MakeWriter<'a> for Maker {
    type Writer = LineWriter;
    fn make_writer(&'a self) -> LineWriter {
        LineWriter { buf: Vec::with_capacity(256), prio: 4 }
    }
    fn make_writer_for(&'a self, meta: &Metadata<'_>) -> LineWriter {
        LineWriter { buf: Vec::with_capacity(256), prio: prio(meta.level()) }
    }
}

/// 전역 로그 설정 (한 번만). 이미 다른 구독자가 있으면(시험) 그대로 둔다.
pub fn init() {
    INIT.call_once(|| {
        let filter = tracing_subscriber::EnvFilter::new(taildesk_agent_core::LOG_FILTER);
        let _ = tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(Maker)
            .with_ansi(false)
            .with_target(false)
            .try_init();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_keeps_last_lines() {
        for i in 0..(RING_MAX + 5) {
            remember(&format!("줄 {i}\n"));
        }
        remember("   ");
        let r = recent(3);
        assert_eq!(r.len(), 3);
        assert_eq!(r[2], format!("줄 {}", RING_MAX + 4));
        assert!(recent(10_000).len() <= RING_MAX);
    }
}
