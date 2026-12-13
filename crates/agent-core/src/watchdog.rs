//! 자기 감시(워치독): 프로세스는 살아 있는데 멈춘 경우까지 "에이전트가 꺼지지 않게".
//!
//! 별도 OS 스레드(tokio 밖)가 [`INTERVAL`] 마다 루프백으로 자기 `/api/info` 를 불러 본다.
//! [`MAX_FAILS`] 번 연속(약 1분) 응답이 없으면 로그를 남기고 [`EXIT_CODE`] 로 프로세스를 끝낸다.
//! → 맥은 launchd `KeepAlive`, 윈도우는 SCM 실패 동작(재시작)이 바로 다시 띄운다.
//!
//! - 시작 직후 [`START_DELAY`] 동안은 보지 않는다 (포트 열기·코어 재시작 대기).
//! - 잠자기·시계 변경으로 벽시계가 크게 건너뛰면 실패 횟수를 새로 센다 (깨어난 직후 오판 방지).
//! - HTTP 응답이 오기만 하면(4xx·5xx 포함) 살아 있는 것으로 본다.
//! - 돌려받은 [`Watchdog`] 을 버리면(drop) 멈춘다. 정상 종료 중에는 끝내지 않는다.
//! - 안드로이드는 쓰지 않는다 (앱 프로세스를 끝내면 화면 공유 동의가 풀림).

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

/// 시작 뒤 첫 확인까지
pub const START_DELAY: Duration = Duration::from_secs(60);
/// 확인 간격
pub const INTERVAL: Duration = Duration::from_secs(20);
/// 확인 한 번의 제한 시간 (연결·응답 각각)
pub const TIMEOUT: Duration = Duration::from_secs(10);
/// 이만큼 연속으로 응답이 없으면 끝낸다
pub const MAX_FAILS: u32 = 3;
/// 멈춤으로 끝낼 때 종료 코드 (sysexits `EX_SOFTWARE`). launchd·SCM 모두 비정상 종료로 보고 다시 띄운다.
pub const EXIT_CODE: i32 = 70;

/// 감시 중인 동안 들고 있는 값. drop 하면 감시가 멈춘다.
#[must_use = "버리면 감시가 바로 멈춥니다"]
pub struct Watchdog {
    stop: Arc<AtomicBool>,
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// 이 프로세스의 에이전트(`port`)를 감시한다. 멈추면 프로세스를 끝낸다.
pub fn start(port: u16) -> Watchdog {
    let timing = Timing { start_delay: START_DELAY, interval: INTERVAL, max_fails: MAX_FAILS };
    spawn(timing, move || alive(port, TIMEOUT), || {
        tracing::error!(
            "자기 감시: {}초 넘게 응답이 없어 프로세스를 끝냅니다 (자동으로 다시 시작됨)",
            INTERVAL.as_secs() * u64::from(MAX_FAILS)
        );
        std::process::exit(EXIT_CODE);
    })
}

/// 루프백 `127.0.0.1:port` 에 `GET /api/info` 를 보내 HTTP 응답이 오는지.
pub fn alive(port: u16, timeout: Duration) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut s) = TcpStream::connect_timeout(&addr, timeout) else { return false };
    let _ = s.set_read_timeout(Some(timeout));
    let _ = s.set_write_timeout(Some(timeout));
    if s.write_all(b"GET /api/info HTTP/1.0\r\nHost: 127.0.0.1\r\nUser-Agent: taildesk-watchdog\r\n\r\n").is_err() {
        return false;
    }
    let mut head = [0u8; 5];
    s.read_exact(&mut head).is_ok() && &head == b"HTTP/"
}

#[derive(Clone, Copy)]
struct Timing {
    start_delay: Duration,
    interval: Duration,
    max_fails: u32,
}

fn spawn(t: Timing, mut check: impl FnMut() -> bool + Send + 'static, on_hang: impl FnOnce() + Send + 'static) -> Watchdog {
    let stop = Arc::new(AtomicBool::new(false));
    let s = stop.clone();
    let res = std::thread::Builder::new().name("td-watchdog".into()).spawn(move || {
        if !nap(&s, t.start_delay) {
            return;
        }
        let mut fails = 0u32;
        let mut last = SystemTime::now();
        loop {
            // 잠자기·시계 변경: 벽시계가 간격의 3배 넘게 건너뛰거나 거꾸로 가면 새로 센다
            let now = SystemTime::now();
            if now.duration_since(last).map_or(true, |d| d > t.interval * 3) {
                fails = 0;
            }
            last = now;
            if check() {
                if fails > 0 {
                    tracing::info!("자기 감시: 응답 회복");
                }
                fails = 0;
            } else {
                fails += 1;
                tracing::warn!("자기 감시: 응답 없음 ({fails}/{})", t.max_fails);
                if fails >= t.max_fails {
                    if !s.load(Ordering::SeqCst) {
                        on_hang();
                    }
                    return;
                }
            }
            if !nap(&s, t.interval) {
                return;
            }
        }
    });
    if let Err(e) = res {
        tracing::warn!("자기 감시 스레드를 만들 수 없음: {e}");
    }
    Watchdog { stop }
}

/// `d` 동안 자되 멈춤 신호를 자주 확인한다. 멈추라는 신호면 false.
fn nap(stop: &AtomicBool, d: Duration) -> bool {
    let end = Instant::now() + d;
    loop {
        if stop.load(Ordering::SeqCst) {
            return false;
        }
        let now = Instant::now();
        if now >= end {
            return true;
        }
        std::thread::sleep((end - now).min(Duration::from_millis(200)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::mpsc;

    fn fast(max_fails: u32) -> Timing {
        Timing { start_delay: Duration::ZERO, interval: Duration::from_millis(10), max_fails }
    }

    #[test]
    fn hang_fires_after_max_fails() {
        let (tx, rx) = mpsc::channel();
        let calls = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let c = calls.clone();
        let _w = spawn(fast(3), move || {
            c.fetch_add(1, Ordering::SeqCst);
            false
        }, move || tx.send(()).unwrap());
        rx.recv_timeout(Duration::from_secs(5)).expect("멈춤 감지");
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn healthy_never_fires_and_one_miss_is_forgiven() {
        let (tx, rx) = mpsc::channel();
        let mut n = 0u32;
        // 실패 2번 → 성공 → 실패 2번 … 연속 3번은 없음
        let _w = spawn(fast(3), move || {
            n += 1;
            n % 3 == 0
        }, move || tx.send(()).unwrap());
        assert!(rx.recv_timeout(Duration::from_millis(400)).is_err());
    }

    #[test]
    fn drop_stops_before_firing() {
        let (tx, rx) = mpsc::channel();
        let t = Timing { start_delay: Duration::from_millis(300), interval: Duration::from_millis(10), max_fails: 1 };
        let w = spawn(t, || false, move || tx.send(()).unwrap());
        drop(w);
        assert!(rx.recv_timeout(Duration::from_millis(700)).is_err());
    }

    #[test]
    fn alive_sees_http_and_not_closed_port() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for (i, s) in l.incoming().enumerate() {
                let mut s = s.unwrap();
                let mut buf = [0u8; 256];
                let _ = s.read(&mut buf);
                assert!(buf.starts_with(b"GET /api/info HTTP/1.0\r\n"));
                // 4xx 도 살아 있는 것
                let body: &[u8] = if i == 0 { b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok" } else { b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n" };
                let _ = s.write_all(body);
                if i == 1 {
                    break;
                }
            }
        });
        assert!(alive(port, Duration::from_secs(2)));
        assert!(alive(port, Duration::from_secs(2)));

        let closed = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        assert!(!alive(closed, Duration::from_millis(500)));
    }

    #[test]
    fn alive_times_out_on_silent_server() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let hold = std::thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            std::thread::sleep(Duration::from_millis(600));
            drop(s);
        });
        let t = Instant::now();
        assert!(!alive(port, Duration::from_millis(200)));
        assert!(t.elapsed() < Duration::from_millis(550));
        hold.join().unwrap();
    }
}
