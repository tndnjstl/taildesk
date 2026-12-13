//! 내장 웹 대시보드 (`client/dist`) 서빙 — agent-core 의 web.rs 와 같은 방식. SPA: 없는 경로는 index.html.
//!
//! - 릴리스 빌드: 파일을 exe 안에 넣는다.
//! - 디버그 빌드: 실행 중에 디스크(`client/dist`)에서 읽는다 → 클라이언트를 다시 빌드하면 바로 반영.
//! - `client/dist` 가 없으면 안내 페이지.

use axum::body::Body;
use axum::http::{header, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use rust_embed::RustEmbed;

#[derive(RustEmbed)]
#[folder = "../../client/dist"]
#[allow_missing = true]
struct Assets;

const NOT_BUILT: &str = r#"<!doctype html>
<html lang="ko"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>TailDesk</title>
<style>body{font-family:system-ui,-apple-system,"Apple SD Gothic Neo","Malgun Gothic",sans-serif;max-width:40rem;margin:4rem auto;padding:0 1rem;line-height:1.6;color:#222}
code{background:#f2f2f2;padding:.1rem .3rem;border-radius:4px}</style></head>
<body><h1>TailDesk 서버</h1>
<p><b>웹 클라이언트가 빌드되지 않았습니다.</b></p>
<p><code>client/</code> 에서 <code>npm install &amp;&amp; npm run build</code> 로 <code>client/dist</code> 를 만든 뒤 서버를 다시 빌드하세요 (<code>scripts/deploy-server.sh</code> 가 해 줍니다).</p>
<p>서버 자체는 동작 중입니다: <a href="/api/info">/api/info</a> · <a href="/api/devices">/api/devices</a> · <a href="/api/history">/api/history</a> · <a href="/download/">설치 파일</a></p>
</body></html>"#;

/// 빌드된 웹 클라이언트가 있는지
pub fn available() -> bool {
    Assets::get("index.html").is_some()
}

fn asset(path: &str) -> Option<Response> {
    let file = Assets::get(path)?;
    let mime = mime_guess::from_path(path).first_or_octet_stream();
    let mut res = Response::new(Body::from(file.data.into_owned()));
    if let Ok(v) = HeaderValue::from_str(mime.as_ref()) {
        res.headers_mut().insert(header::CONTENT_TYPE, v);
    }
    // Vite 가 이름에 해시를 붙이는 assets/ 는 오래 캐시, 나머지(index.html 등)는 매번 확인
    let cache = if path.starts_with("assets/") { "public, max-age=31536000, immutable" } else { "no-cache" };
    res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    Some(res)
}

pub async fn serve(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };
    if path.split('/').any(|seg| seg == "..") {
        return StatusCode::BAD_REQUEST.into_response();
    }
    if let Some(r) = asset(path) {
        return r;
    }
    let last = path.rsplit('/').next().unwrap_or("");
    if last.contains('.') && path != "index.html" {
        // 없는 정적 파일 (js/css 등) → 404 (index.html 을 주면 MIME 혼동)
        return (StatusCode::NOT_FOUND, "없는 파일입니다").into_response();
    }
    if let Some(r) = asset("index.html") {
        return r;
    }
    let mut res = Response::new(Body::from(NOT_BUILT));
    res.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    res
}
