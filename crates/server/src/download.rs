//! 설치 파일 받기: `GET /download/` (목록 페이지) · `GET /download/{파일}`.
//!
//! 파일은 `<데이터>/download/` 에 둔다 (`scripts/deploy-server.sh` 가 저장소 `dist/` 의 APK·윈도우 설치 파일·맥 앱 zip 을 올림).
//! 폰에서 목록 페이지를 열어 APK 를 누르면 바로 설치할 수 있게 `application/vnd.android.package-archive` 로 보낸다.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use tokio::io::AsyncReadExt;

use crate::App;

struct Item {
    name: String,
    size: u64,
    modified: u64,
}

fn dir(app: &App) -> PathBuf {
    app.cfg.data_dir.join("download")
}

/// 보여 줄 수 있는 파일 이름인가 (숨김·경로 문자 금지)
fn safe_name(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('.') && !name.contains(['/', '\\', '\0']) && name != ".."
}

fn list(app: &App) -> Vec<Item> {
    let mut v: Vec<Item> = std::fs::read_dir(dir(app))
        .map(|rd| {
            rd.filter_map(Result::ok)
                .filter_map(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    let m = e.metadata().ok()?;
                    (m.is_file() && safe_name(&name)).then(|| Item {
                        name,
                        size: m.len(),
                        modified: m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort_by(|a, b| rank(&a.name).cmp(&rank(&b.name)).then(a.name.cmp(&b.name)));
    v
}

fn ext(name: &str) -> String {
    name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default()
}

fn rank(name: &str) -> u8 {
    match ext(name).as_str() {
        "apk" => 0,
        "exe" | "msi" => 1,
        "zip" | "dmg" | "pkg" => 2,
        _ => 3,
    }
}

/// 파일 설명 (한국어)
fn describe(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    match ext(name).as_str() {
        "apk" => "안드로이드 앱 — 폰에서 누르면 내려받아 설치합니다 (처음이면 '출처를 알 수 없는 앱' 허용)",
        "exe" if lower.contains("agent") => "윈도우 에이전트 — 관리자 명령 창에서 `install` 로 설치",
        "exe" => "윈도우 클라이언트",
        "msi" => "윈도우 설치 관리자",
        "zip" if lower.contains("agent") => "맥 에이전트 앱 (압축 풀어 응용 프로그램 폴더로)",
        "zip" => "맥 앱 (압축 풀어 응용 프로그램 폴더로)",
        "dmg" | "pkg" => "맥 설치 파일",
        _ => "",
    }
}

fn mime(name: &str) -> String {
    match ext(name).as_str() {
        "apk" => "application/vnd.android.package-archive".into(),
        "exe" => "application/vnd.microsoft.portable-executable".into(),
        "msi" => "application/x-msi".into(),
        "zip" => "application/zip".into(),
        "dmg" => "application/x-apple-diskimage".into(),
        _ => mime_guess::from_path(name).first_or_octet_stream().to_string(),
    }
}

fn size_text(n: u64) -> String {
    match n {
        0..1024 => format!("{n} B"),
        1024..1_048_576 => format!("{:.0} KB", n as f64 / 1024.0),
        _ => format!("{:.1} MB", n as f64 / 1_048_576.0),
    }
}

/// 유닉스 초 → "2026-12-13 14:25" (UTC+9, 한국 시간)
fn time_text(secs: u64) -> String {
    if secs == 0 {
        return String::new();
    }
    let t = secs as i64 + 9 * 3600;
    let days = t.div_euclid(86400);
    let rem = t.rem_euclid(86400);
    // 1970-01-01 부터 날짜 (Howard Hinnant 의 civil_from_days)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}", rem / 3600, rem % 3600 / 60)
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn url_part(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub async fn redirect() -> Redirect {
    Redirect::permanent("/download/")
}

pub async fn index(State(app): State<Arc<App>>) -> Response {
    let items = list(&app);
    let rows: String = if items.is_empty() {
        "<p class=empty>아직 올라온 설치 파일이 없습니다. 맥에서 <code>scripts/deploy-server.sh</code> 를 실행하면 저장소 <code>dist/</code> 의 파일이 올라옵니다.</p>".into()
    } else {
        items
            .iter()
            .map(|i| {
                format!(
                    "<a class=item href=\"/download/{}\" download><div class=name>{}</div><div class=desc>{}</div><div class=meta>{} · {}</div></a>",
                    url_part(&i.name),
                    esc(&i.name),
                    esc(describe(&i.name)),
                    size_text(i.size),
                    time_text(i.modified)
                )
            })
            .collect()
    };
    let html = format!(
        r#"<!doctype html>
<html lang="ko"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<meta name="color-scheme" content="dark light"><title>TailDesk 설치 파일</title>
<style>
body{{font-family:system-ui,-apple-system,"Apple SD Gothic Neo","Malgun Gothic",sans-serif;max-width:40rem;margin:0 auto;padding:1.2rem;line-height:1.5;background:#0b0d12;color:#e8eaf0}}
h1{{font-size:1.4rem;margin:.4rem 0 1rem}} a{{color:#8fb4ff}} code{{background:#1b1f2a;padding:.1rem .3rem;border-radius:4px}}
.item{{display:block;text-decoration:none;color:inherit;background:#151924;border:1px solid #262c3b;border-radius:12px;padding:1rem 1.1rem;margin:.7rem 0}}
.item:active,.item:hover{{border-color:#4f8cff}} .name{{font-weight:600;font-size:1.1rem;color:#8fb4ff}} .desc{{margin:.2rem 0;color:#c4c9d6}} .meta{{font-size:.85rem;color:#8a91a3}}
.empty{{color:#8a91a3}} footer{{margin-top:1.5rem;font-size:.85rem;color:#8a91a3}}
</style></head><body>
<h1>TailDesk 설치 파일</h1>
{rows}
<footer><a href="/">← TailDesk 대시보드</a> · 서버 {name}</footer>
</body></html>"#,
        name = esc(&app.name())
    );
    let mut res = Html(html).into_response();
    res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    res
}

pub async fn file(State(app): State<Arc<App>>, Path(name): Path<String>) -> Response {
    if !safe_name(&name) {
        return (StatusCode::BAD_REQUEST, "잘못된 파일 이름입니다").into_response();
    }
    let path = dir(&app).join(&name);
    let f = match tokio::fs::File::open(&path).await {
        Ok(f) => f,
        Err(_) => return (StatusCode::NOT_FOUND, "없는 파일입니다").into_response(),
    };
    let len = match f.metadata().await {
        Ok(m) if m.is_file() => m.len(),
        _ => return (StatusCode::NOT_FOUND, "없는 파일입니다").into_response(),
    };
    // 64KiB 씩 읽어 흘려 보낸다 (큰 설치 파일도 메모리에 다 올리지 않음)
    let stream = futures::stream::unfold(f, |mut f| async move {
        let mut buf = vec![0u8; 64 * 1024];
        match f.read(&mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok::<_, std::io::Error>(bytes::Bytes::from(buf)), f))
            }
            Err(e) => Some((Err(e), f)),
        }
    });
    let mut res = Response::new(Body::from_stream(stream));
    let h = res.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&mime(&name)) {
        h.insert(header::CONTENT_TYPE, v);
    }
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    let ascii: String = name.chars().map(|c| if c.is_ascii_graphic() && c != '"' && c != '\\' { c } else { '_' }).collect();
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{ascii}\"; filename*=UTF-8''{}", url_part(&name))) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        assert!(safe_name("TailDesk.apk") && !safe_name(".secret") && !safe_name("a/b") && !safe_name(""));
        assert_eq!(mime("TailDesk.apk"), "application/vnd.android.package-archive");
        assert_eq!(mime("x.ZIP"), "application/zip");
        assert_eq!(size_text(1142776), "1.1 MB");
        assert_eq!(time_text(0), "");
        assert_eq!(time_text(1_765_603_500), "2025-12-13 14:25");
        assert!(rank("a.apk") < rank("b.exe") && rank("b.exe") < rank("c.zip"));
        assert_eq!(url_part("맥 앱.zip"), "%EB%A7%A5%20%EC%95%B1.zip");
    }
}
