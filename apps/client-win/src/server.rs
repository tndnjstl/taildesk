//! 127.0.0.1 HTTP 서버: 내장 웹 클라이언트(SPA) + 같은 출처 `/api/peers` + 앱 전용 `/__taildesk/*`.

use std::convert::Infallible;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use futures::{Stream, StreamExt};
use rust_embed::RustEmbed;

/// 웹 클라이언트 빌드 결과. 없으면(아직 빌드 전) 빈 채로 컴파일되고 안내 페이지를 보여준다.
#[derive(RustEmbed)]
#[folder = "../../client/dist/"]
#[allow_missing = true]
struct Dist;

pub const PING_BODY: &str = "taildesk-client";

/// 열린 클라이언트 창 수 (창마다 `/__taildesk/alive` SSE 연결 하나).
pub struct Alive {
    count: AtomicUsize,
    ever: AtomicBool,
    last_change: Mutex<Instant>,
    started: Instant,
}

impl Alive {
    pub fn new() -> Self {
        Alive {
            count: AtomicUsize::new(0),
            ever: AtomicBool::new(false),
            last_change: Mutex::new(Instant::now()),
            started: Instant::now(),
        }
    }
    pub fn count(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }
    pub fn ever_connected(&self) -> bool {
        self.ever.load(Ordering::SeqCst)
    }
    pub fn since_change(&self) -> Duration {
        self.last_change.lock().unwrap().elapsed()
    }
    pub fn since_start(&self) -> Duration {
        self.started.elapsed()
    }
}

struct AliveGuard(Arc<Alive>);

impl AliveGuard {
    fn new(a: Arc<Alive>) -> Self {
        a.count.fetch_add(1, Ordering::SeqCst);
        a.ever.store(true, Ordering::SeqCst);
        *a.last_change.lock().unwrap() = Instant::now();
        AliveGuard(a)
    }
}

impl Drop for AliveGuard {
    fn drop(&mut self) {
        self.0.count.fetch_sub(1, Ordering::SeqCst);
        *self.0.last_change.lock().unwrap() = Instant::now();
    }
}

#[derive(Clone)]
struct AppState {
    alive: Arc<Alive>,
    port: u16,
}

pub fn router(alive: Arc<Alive>, port: u16) -> Router {
    let state = AppState { alive, port };
    Router::new()
        .route("/api/peers", get(api_peers))
        .route("/__taildesk/ping", get(|| async { PING_BODY }))
        .route("/__taildesk/status", get(status))
        .route("/__taildesk/alive", get(alive_sse))
        .route("/__taildesk/shell.js", get(shell_js))
        .route("/__taildesk/clipboard", get(clip_get).post(clip_set))
        .fallback(get(static_file))
        .layer(middleware::from_fn_with_state(state.clone(), host_guard))
        .with_state(state)
}

/// DNS 리바인딩 방지: Host 가 127.0.0.1/localhost 가 아니면 거절.
async fn host_guard(State(st): State<AppState>, req: Request, next: Next) -> Response {
    let ok = match req.headers().get(header::HOST).and_then(|h| h.to_str().ok()) {
        None => true,
        Some(h) => {
            let (host, port) = match h.rsplit_once(':') {
                Some((a, b)) => (a, b.parse::<u16>().ok()),
                None => (h, None),
            };
            matches!(host, "127.0.0.1" | "localhost" | "[::1]") && port.is_none_or(|p| p == st.port)
        }
    };
    if ok {
        next.run(req).await
    } else {
        (StatusCode::FORBIDDEN, "forbidden").into_response()
    }
}

async fn api_peers() -> Response {
    let mut resp = match crate::peers::collect().await {
        Ok(r) => Json(r).into_response(),
        Err(e) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    };
    let h = resp.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json; charset=utf-8"));
    resp
}

/// 상태 (시험용): 열린 창 수 등
async fn status(State(st): State<AppState>) -> Response {
    Json(serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "port": st.port,
        "windows": st.alive.count(),
        "everConnected": st.alive.ever_connected(),
        "uptimeSecs": st.alive.since_start().as_secs(),
        "webClient": Dist::get("index.html").is_some(),
    }))
    .into_response()
}

/// 클립보드 API 는 우리 페이지만: 사용자 헤더(다른 출처면 사전 요청에서 막힘) + Origin 확인
fn clip_allowed(st: &AppState, headers: &axum::http::HeaderMap) -> bool {
    if headers.get("x-taildesk").and_then(|v| v.to_str().ok()) != Some("1") {
        return false;
    }
    match headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        None => true,
        Some(o) => o == format!("http://127.0.0.1:{}", st.port) || o == format!("http://localhost:{}", st.port),
    }
}

async fn clip_get(State(st): State<AppState>, headers: axum::http::HeaderMap) -> Response {
    if !clip_allowed(&st, &headers) {
        return (StatusCode::FORBIDDEN, "forbidden").into_response();
    }
    match tokio::task::spawn_blocking(crate::platform::clipboard_read).await {
        Ok(Ok(text)) => Json(serde_json::json!({ "text": text })).into_response(),
        Ok(Err(e)) => (StatusCode::NOT_IMPLEMENTED, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

async fn clip_set(State(st): State<AppState>, headers: axum::http::HeaderMap, body: axum::body::Bytes) -> Response {
    if !clip_allowed(&st, &headers) {
        return (StatusCode::FORBIDDEN, "forbidden").into_response();
    }
    let text = match serde_json::from_slice::<serde_json::Value>(&body) {
        Ok(v) => v.get("text").and_then(|t| t.as_str()).unwrap_or("").to_string(),
        Err(_) => return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": "JSON 이 아닙니다" }))).into_response(),
    };
    match tokio::task::spawn_blocking(move || crate::platform::clipboard_write(&text)).await {
        Ok(Ok(())) => Json(serde_json::json!({ "ok": true })).into_response(),
        Ok(Err(e)) => (StatusCode::NOT_IMPLEMENTED, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e.to_string() }))).into_response(),
    }
}

async fn alive_sse(State(st): State<AppState>) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let guard = AliveGuard::new(st.alive.clone());
    let first = futures::stream::once(async { Ok(Event::default().event("hello").data("ok")) });
    // guard 는 스트림 상태로 들고 있다가, 창이 닫혀 연결이 끊기면 스트림과 함께 drop 된다
    let rest = futures::stream::unfold(guard, |g| async move {
        tokio::time::sleep(Duration::from_secs(15)).await;
        Some((Ok(Event::default().comment("keepalive")), g))
    });
    Sse::new(first.chain(rest))
}

/// 페이지에 넣는 앱 스크립트: 창 생존 신호 + 네이티브 다리.
const SHELL_JS: &str = r#"(function () {
  "use strict";
  // 창이 열려 있는 동안 연결 유지 → 모든 창이 닫히면 TailDesk.exe 가 끝난다
  try { window.__taildeskAlive = new EventSource("/__taildesk/alive"); } catch (e) {}
  if (window.taildeskNative) return;
  var isWin = /Windows/i.test(navigator.userAgent);
  function clip(method, body) {
    return fetch("/__taildesk/clipboard", {
      method: method, cache: "no-store", body: body,
      headers: body ? { "x-taildesk": "1", "content-type": "application/json" } : { "x-taildesk": "1" }
    }).then(function (r) { if (!r.ok) throw new Error("HTTP " + r.status); return r.json(); });
  }
  window.taildeskNative = {
    platform: isWin ? "windows" : (/Mac OS X/i.test(navigator.userAgent) ? "macos" : "windows"),
    app: "win-app",
    // 같은 출처 /api/peers 가 각 기기의 TailDesk 정보까지 채워 주므로 다리는 null
    // → 웹 클라이언트가 ② 같은 출처 /api/peers 를 쓴다 (docs/PROTOCOL.md 5장)
    peers: function () { return Promise.resolve(null); },
    // 클립보드는 로컬 서버(TailDesk.exe)가 OS 클립보드를 직접 읽고 쓴다 → Edge 권한 요청 없음
    clipboardRead: function () {
      return clip("GET").then(function (j) { return j && typeof j.text === "string" ? j.text : ""; }, function () {
        return navigator.clipboard && navigator.clipboard.readText ? navigator.clipboard.readText() : "";
      });
    },
    clipboardWrite: function (text) {
      return clip("POST", JSON.stringify({ text: text == null ? "" : String(text) })).then(function () {}, function () {
        return navigator.clipboard && navigator.clipboard.writeText ? navigator.clipboard.writeText(String(text)) : undefined;
      });
    }
  };
})();
"#;

async fn shell_js() -> Response {
    let mut r = SHELL_JS.into_response();
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/javascript; charset=utf-8"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    r
}

const MISSING_HTML: &str = r#"<!doctype html><html lang="ko"><head><meta charset="utf-8"><title>TailDesk</title></head>
<body style="font-family:system-ui,sans-serif;padding:2em;background:#111;color:#ddd">
<h2>TailDesk</h2><p>이 빌드에는 웹 클라이언트(client/dist)가 들어 있지 않습니다.</p>
<p><code>npm --prefix client ci &amp;&amp; npm --prefix client run build</code> 후 다시 빌드하세요.</p>
</body></html>"#;

fn inject_shell(html: &[u8]) -> Vec<u8> {
    let tag = r#"<script src="/__taildesk/shell.js"></script>"#;
    let text = String::from_utf8_lossy(html);
    let lower = text.to_ascii_lowercase();
    // <head ...> 바로 뒤 (모듈 스크립트보다 먼저 실행되게)
    if let Some(start) = lower.find("<head") {
        if let Some(end) = lower[start..].find('>') {
            let at = start + end + 1;
            return format!("{}{}{}", &text[..at], tag, &text[at..]).into_bytes();
        }
    }
    format!("{tag}{text}").into_bytes()
}

fn content_type(path: &str) -> String {
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".html") || lower.ends_with(".htm") {
        return "text/html; charset=utf-8".into();
    }
    if lower.ends_with(".js") || lower.ends_with(".mjs") {
        return "text/javascript; charset=utf-8".into();
    }
    if lower.ends_with(".css") {
        return "text/css; charset=utf-8".into();
    }
    if lower.ends_with(".json") || lower.ends_with(".webmanifest") {
        return "application/json; charset=utf-8".into();
    }
    mime_guess::from_path(path).first_or_octet_stream().essence_str().to_string()
}

fn serve_index() -> Response {
    let body = match Dist::get("index.html") {
        Some(f) => inject_shell(&f.data),
        None => inject_shell(MISSING_HTML.as_bytes()),
    };
    Response::builder()
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-cache")
        .body(Body::from(body))
        .unwrap()
}

async fn static_file(req: Request) -> Response {
    let raw = req.uri().path();
    let path = percent_decode(raw.trim_start_matches('/'));
    if path.is_empty() || path == "index.html" {
        return serve_index();
    }
    if path.split('/').any(|seg| seg == "..") {
        return (StatusCode::BAD_REQUEST, "bad path").into_response();
    }
    if let Some(f) = Dist::get(&path) {
        let cache = if path.starts_with("assets/") {
            "public, max-age=31536000, immutable"
        } else {
            "no-cache"
        };
        return Response::builder()
            .header(header::CONTENT_TYPE, content_type(&path))
            .header(header::CACHE_CONTROL, cache)
            .body(Body::from(f.data.into_owned()))
            .unwrap();
    }
    let last = path.rsplit('/').next().unwrap_or("");
    if path.starts_with("api/") || path.starts_with("__taildesk/") || last.contains('.') {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    }
    // SPA: 없는 경로는 index.html
    serve_index()
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = |c: u8| (c as char).to_digit(16);
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inject() {
        let out = String::from_utf8(inject_shell(b"<!doctype html><html><head lang=\"ko\"><title>x</title></head></html>")).unwrap();
        assert!(out.contains(r#"<head lang="ko"><script src="/__taildesk/shell.js"></script><title>"#));
    }

    #[test]
    fn decode() {
        assert_eq!(percent_decode("a%20b"), "a b");
        assert_eq!(percent_decode("%"), "%");
        assert_eq!(percent_decode("ab%2"), "ab%2");
        assert_eq!(percent_decode("%ED%95%9C"), "한");
    }
}
