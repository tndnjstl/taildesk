//! HTTP API (`docs/PROTOCOL.md` 4장). AI·CLI·대시보드용.
//!
//! screenshot/input/clipboard 호출은 주소별 AI 세션으로 묶여 세션 목록·배너에 보인다.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::rejection::QueryRejection;
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use taildesk_proto::{
    ApiError, ClientInfo, ClipboardBody, DesktopCommand, DesktopEvent, HostInfo, ImageFormat, InputRequest, OkResponse, PeerInfo, PeersResponse,
    ScreenshotQuery, SessionInfo, DEFAULT_PORT,
};

use crate::actions::{plan, Geometry, Step};
use crate::core::Core;
use crate::sysinfo::{truncate, who};

const SCREENSHOT_TIMEOUT: Duration = Duration::from_secs(10);
const CLIPBOARD_TIMEOUT: Duration = Duration::from_secs(5);
const PEER_INFO_TIMEOUT: Duration = Duration::from_millis(800);

pub struct ApiErr(pub StatusCode, pub String);

impl IntoResponse for ApiErr {
    fn into_response(self) -> Response {
        (self.0, Json(ApiError { error: self.1 })).into_response()
    }
}

fn bad(msg: impl Into<String>) -> ApiErr {
    ApiErr(StatusCode::BAD_REQUEST, msg.into())
}

/// User-Agent 로 AI 세션의 클라이언트 정보 추정
fn client_from_headers(h: &HeaderMap) -> ClientInfo {
    let ua = h.get(header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or("");
    if ua.starts_with("taildesk-cli") {
        ClientInfo { name: "taildesk CLI".into(), platform: "cli".into(), app: "cli".into() }
    } else if ua.is_empty() {
        ClientInfo { name: "HTTP API".into(), platform: String::new(), app: "api".into() }
    } else {
        ClientInfo { name: truncate(ua, 48), platform: String::new(), app: "api".into() }
    }
}

/// AI 세션 기록 + 차단 확인
async fn ai_gate(core: &Core, addr: SocketAddr, headers: &HeaderMap) -> Result<(), ApiErr> {
    let whois = core.ts.whois(addr.ip()).await;
    core.touch_ai(addr.ip(), &whois, client_from_headers(headers)).map_err(|e| ApiErr(StatusCode::FORBIDDEN, e))
}

pub async fn info(State(core): State<Arc<Core>>) -> Json<HostInfo> {
    Json(core.host_info())
}

pub async fn sessions(State(core): State<Arc<Core>>) -> Json<Vec<SessionInfo>> {
    Json(core.sessions())
}

pub async fn kick(State(core): State<Arc<Core>>, ConnectInfo(addr): ConnectInfo<SocketAddr>, Path(id): Path<String>) -> Result<Json<OkResponse>, ApiErr> {
    let w = core.ts.whois(addr.ip()).await;
    let reason = format!("{} 님이 연결을 끊었습니다", who(&w.device, &w.user));
    if core.kick(&id, &reason) {
        Ok(Json(OkResponse { ok: true }))
    } else {
        Err(ApiErr(StatusCode::NOT_FOUND, format!("세션을 찾을 수 없습니다: {id}")))
    }
}

pub async fn not_found() -> ApiErr {
    ApiErr(StatusCode::NOT_FOUND, "없는 API 입니다 (docs/PROTOCOL.md 4장 참고)".into())
}

// ───────────── peers ─────────────

fn fetch_info(ip: String) -> Option<HostInfo> {
    let agent = ureq::AgentBuilder::new().timeout(PEER_INFO_TIMEOUT).build();
    let url = format!("http://{ip}:{DEFAULT_PORT}/api/info");
    agent.get(&url).set("User-Agent", "taildesk-agent").call().ok()?.into_json::<HostInfo>().ok()
}

pub async fn peers(State(core): State<Arc<Core>>) -> Json<PeersResponse> {
    let status = core.ts.status().await;
    core.apply_status(status.as_ref());
    let me = core.host_info();
    let Some(status) = status else {
        let ip = me.tailscale_ips.first().cloned().unwrap_or_else(|| "127.0.0.1".into());
        return Json(PeersResponse {
            peers: vec![PeerInfo {
                name: me.name.clone(),
                dns_name: me.dns_name.clone(),
                ip,
                os: core.cfg.os.clone(),
                online: true,
                is_self: true,
                taildesk: Some(me),
            }],
        });
    };
    let mut list = vec![PeerInfo {
        name: status.me.short_name(),
        dns_name: status.me.dns_name.clone(),
        ip: status.me.ipv4().unwrap_or_default(),
        os: status.me.os.clone(),
        online: true,
        is_self: true,
        taildesk: Some(me),
    }];
    let mut jobs = Vec::new();
    for p in &status.peers {
        let ip = p.ipv4().unwrap_or_default();
        let job = if p.online && !ip.is_empty() {
            let ip2 = ip.clone();
            Some(tokio::task::spawn_blocking(move || fetch_info(ip2)))
        } else {
            None
        };
        jobs.push((PeerInfo { name: p.short_name(), dns_name: p.dns_name.clone(), ip, os: p.os.clone(), online: p.online, is_self: false, taildesk: None }, job));
    }
    for (mut info, job) in jobs {
        if let Some(j) = job {
            // fetch_info 자체에 0.8초 제한이 있지만, 혹시 몰라 한 번 더 감싼다
            if let Ok(Ok(Some(h))) = tokio::time::timeout(Duration::from_millis(1500), j).await {
                info.taildesk = Some(h);
            }
        }
        list.push(info);
    }
    list[1..].sort_by(|a, b| b.online.cmp(&a.online).then(b.taildesk.is_some().cmp(&a.taildesk.is_some())).then(a.name.cmp(&b.name)));
    Json(PeersResponse { peers: list })
}

// ───────────── screenshot ─────────────

fn fmt_scale(v: f64) -> String {
    let r = (v * 10_000.0).round() / 10_000.0;
    format!("{r}")
}

pub async fn screenshot(
    State(core): State<Arc<Core>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    q: Result<Query<ScreenshotQuery>, QueryRejection>,
) -> Result<Response, ApiErr> {
    let Query(q) = q.map_err(|e| bad(format!("잘못된 쿼리: {e} (예: ?display=0&scale=0.5&format=png|jpeg&quality=80)")))?;
    ai_gate(&core, addr, &headers).await?;
    let scale = q.scale.unwrap_or(1.0);
    if !scale.is_finite() || scale <= 0.0 {
        return Err(bad("scale 은 0 보다 커야 합니다 (0.05~1.0)"));
    }
    let scale = scale.clamp(0.05, 1.0);
    let format = q.format.unwrap_or_default();
    let quality = q.quality.unwrap_or(80).clamp(1, 100);
    if let Some(d) = q.display {
        let (list, _) = core.displays();
        if !list.is_empty() && !list.iter().any(|x| x.id == d) {
            let ids: Vec<String> = list.iter().map(|x| x.id.to_string()).collect();
            return Err(bad(format!("화면 {d} 이(가) 없습니다 (있는 화면: {})", ids.join(", "))));
        }
    }
    let ev = core
        .request(|req| DesktopCommand::Screenshot { req, display: q.display, scale, format, quality }, SCREENSHOT_TIMEOUT)
        .await
        .map_err(|e| ApiErr(StatusCode::GATEWAY_TIMEOUT, format!("스크린샷 실패: {e}")))?;
    let shot = match ev {
        DesktopEvent::Screenshot { result: Ok(s), .. } => s,
        DesktopEvent::Screenshot { result: Err(e), .. } => return Err(ApiErr(StatusCode::INTERNAL_SERVER_ERROR, format!("스크린샷 실패: {e}"))),
        _ => return Err(ApiErr(StatusCode::INTERNAL_SERVER_ERROR, "스크린샷 실패: 잘못된 응답".into())),
    };
    let applied = if shot.native_width > 0 { shot.width as f64 / shot.native_width as f64 } else { scale };
    let ct = match shot.format {
        ImageFormat::Png => "image/png",
        ImageFormat::Jpeg => "image/jpeg",
    };
    let mut res = Response::new(Body::from(shot.data));
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(ct));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    let mut put = |k: &'static str, v: String| {
        if let Ok(v) = HeaderValue::from_str(&v) {
            h.insert(k, v);
        }
    };
    put("x-taildesk-width", shot.native_width.to_string());
    put("x-taildesk-height", shot.native_height.to_string());
    put("x-taildesk-image-width", shot.width.to_string());
    put("x-taildesk-image-height", shot.height.to_string());
    put("x-taildesk-display", shot.display.to_string());
    put("x-taildesk-scale", fmt_scale(applied));
    Ok(res)
}

// ───────────── input ─────────────

pub async fn input(State(core): State<Arc<Core>>, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, body: Bytes) -> Result<Json<OkResponse>, ApiErr> {
    let req: InputRequest = serde_json::from_slice(&body).map_err(|e| bad(format!("요청 JSON 을 해석할 수 없습니다: {e}")))?;
    ai_gate(&core, addr, &headers).await?;
    let (list, current) = core.displays();
    let display = req.display.unwrap_or(current);
    let d = match list.iter().find(|x| x.id == display) {
        Some(d) => d.clone(),
        None if list.is_empty() => return Err(ApiErr(StatusCode::SERVICE_UNAVAILABLE, "화면 정보가 아직 없습니다 (데스크톱 준비 중)".into())),
        None => {
            let ids: Vec<String> = list.iter().map(|x| x.id.to_string()).collect();
            return Err(bad(format!("화면 {display} 이(가) 없습니다 (있는 화면: {})", ids.join(", "))));
        }
    };
    let scale = req.scale.unwrap_or(1.0);
    if !scale.is_finite() || scale <= 0.0 {
        return Err(bad("scale 은 0 보다 커야 합니다"));
    }
    let steps = plan(&req.actions, Geometry { width: d.width, height: d.height, scale }).map_err(bad)?;
    // 요청한 쪽이 중간에 끊겨도 (버튼이 눌린 채 남지 않게) 끝까지 실행
    let core2 = core.clone();
    let job = tokio::spawn(async move {
        for s in steps {
            match s {
                Step::Ev(event) => core2.send(DesktopCommand::Input { display, event }),
                Step::Sleep(ms) => tokio::time::sleep(Duration::from_millis(ms)).await,
            }
        }
    });
    let _ = job.await;
    Ok(Json(OkResponse { ok: true }))
}

// ───────────── clipboard ─────────────

pub async fn clip_get(State(core): State<Arc<Core>>, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap) -> Result<Json<ClipboardBody>, ApiErr> {
    ai_gate(&core, addr, &headers).await?;
    match core.request(|req| DesktopCommand::GetClipboard { req }, CLIPBOARD_TIMEOUT).await {
        Ok(DesktopEvent::ClipboardReply { text, .. }) => Ok(Json(ClipboardBody { text: text.unwrap_or_default() })),
        Ok(_) => Err(ApiErr(StatusCode::INTERNAL_SERVER_ERROR, "클립보드: 잘못된 응답".into())),
        Err(e) => Err(ApiErr(StatusCode::GATEWAY_TIMEOUT, format!("클립보드 읽기 실패: {e}"))),
    }
}

pub async fn clip_set(State(core): State<Arc<Core>>, ConnectInfo(addr): ConnectInfo<SocketAddr>, headers: HeaderMap, body: Bytes) -> Result<Json<OkResponse>, ApiErr> {
    let b: ClipboardBody = serde_json::from_slice(&body).map_err(|e| bad(format!("요청 JSON 을 해석할 수 없습니다: {e} (예: {{\"text\":\"…\"}})")))?;
    ai_gate(&core, addr, &headers).await?;
    core.send(DesktopCommand::SetClipboard { text: b.text });
    Ok(Json(OkResponse { ok: true }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scale_fmt() {
        assert_eq!(fmt_scale(0.5), "0.5");
        assert_eq!(fmt_scale(1.0), "1");
        assert_eq!(fmt_scale(640.0 / 1281.0), "0.4996");
    }
}
