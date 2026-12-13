//! HTTP 라우팅·테일넷 게이트·CORS·API (`docs/PROTOCOL.md` 6장).
//!
//! | 메서드 · 경로 | 설명 |
//! |---|---|
//! | GET /api/info | [`ServerInfo`] |
//! | GET /api/devices | [`DevicesResponse`] — 전 기기 (tailscale + 에이전트) + 온라인·세션·문제 |
//! | GET /api/peers | 예전 클라이언트 호환 ([`PeersResponse`]) |
//! | GET /api/history?limit=200&device=… | [`HistoryResponse`] |
//! | GET /api/ice | [`IceConfig`] (TURN 자격) |
//! | DELETE /api/devices/{기기}/sessions/{세션} | 서버 경유 세션 끊기 |
//! | GET /agent | 에이전트 상시 연결 (WebSocket) |
//! | GET /ws/{기기} | 서버 경유 시그널링 (WebSocket) |
//! | GET /download/ | 설치 파일 |
//! | GET / | 웹 대시보드 (client/dist) |

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{ConnectInfo, Path, Query, Request, State};
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, delete, get};
use axum::{Json, Router};
use serde::Deserialize;
use taildesk_proto::server::{DevicesResponse, HistoryResponse, IceConfig, ServerInfo};
use taildesk_proto::{ApiError, OkResponse, PeerInfo, PeersResponse, DEFAULT_PORT};
use tower_http::cors::{Any, CorsLayer};

use crate::{download, hub, registry, web, App};

pub struct ApiErr(pub StatusCode, pub String);

impl IntoResponse for ApiErr {
    fn into_response(self) -> Response {
        (self.0, Json(ApiError { error: self.1 })).into_response()
    }
}

fn cors() -> CorsLayer {
    CorsLayer::new()
        .allow_origin(Any)
        .allow_methods([Method::GET, Method::POST, Method::DELETE, Method::OPTIONS])
        .allow_headers([header::CONTENT_TYPE])
        .max_age(Duration::from_secs(600))
        .allow_private_network(true)
}

/// 테일넷·루프백이 아니면 403 (CORS·라우팅보다 먼저)
async fn gate(State(app): State<Arc<App>>, ConnectInfo(addr): ConnectInfo<SocketAddr>, req: Request, next: Next) -> Response {
    let ip = taildesk_proto::net::canonical(addr.ip());
    if !app.cfg.allow_any_ip && !taildesk_proto::net::is_allowed(ip) {
        tracing::debug!("거절: {ip} {} {}", req.method(), req.uri().path());
        let mut res = (StatusCode::FORBIDDEN, Json(ApiError { error: format!("테일넷 주소에서만 접속할 수 있습니다 (요청 주소 {ip})") })).into_response();
        res.headers_mut().insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
        return res;
    }
    next.run(req).await
}

pub fn router(app: Arc<App>) -> Router {
    Router::new()
        .route("/agent", get(hub::agent_ws))
        .route("/ws/{id}", get(hub::client_ws))
        .route("/api/info", get(info))
        .route("/api/devices", get(devices))
        .route("/api/peers", get(peers))
        .route("/api/history", get(history))
        .route("/api/ice", get(ice))
        .route("/api/devices/{id}/sessions/{sid}", delete(kick))
        .route("/api", any(not_found))
        .route("/api/{*rest}", any(not_found))
        .route("/download", get(download::redirect))
        .route("/download/", get(download::index))
        .route("/download/{name}", get(download::file))
        .fallback(web::serve)
        .layer(cors())
        .layer(middleware::from_fn_with_state(app.clone(), gate))
        .with_state(app)
}

async fn not_found() -> ApiErr {
    ApiErr(StatusCode::NOT_FOUND, "없는 API 입니다 (docs/PROTOCOL.md 6장 참고)".into())
}

async fn info(State(app): State<Arc<App>>) -> Json<ServerInfo> {
    Json(app.server_info())
}

async fn devices(State(app): State<Arc<App>>, ConnectInfo(addr): ConnectInfo<SocketAddr>) -> Json<DevicesResponse> {
    let connected = app.hub.connected();
    let devices = app.registry.devices(&connected, Some(addr.ip()), &app.name());
    Json(DevicesResponse { server: app.server_info(), devices })
}

/// 예전 웹 클라이언트·앱이 서버 주소를 '저장한 호스트' 로 넣어도 기기 목록이 보이게 (`/api/peers` 모양)
async fn peers(State(app): State<Arc<App>>, ConnectInfo(addr): ConnectInfo<SocketAddr>) -> Json<PeersResponse> {
    let connected = app.hub.connected();
    let peers = app
        .registry
        .devices(&connected, Some(addr.ip()), &app.name())
        .into_iter()
        .filter(|d| d.port == 0 || d.port == DEFAULT_PORT)
        .map(|d| PeerInfo { name: d.name, dns_name: d.dns_name, ip: d.ip, os: d.os, online: d.online, is_self: false, taildesk: d.taildesk })
        .collect();
    Json(PeersResponse { peers })
}

#[derive(Deserialize)]
struct HistoryQuery {
    limit: Option<usize>,
    device: Option<String>,
}

async fn history(State(app): State<Arc<App>>, Query(q): Query<HistoryQuery>) -> Json<HistoryResponse> {
    let limit = q.limit.unwrap_or(200).clamp(1, crate::history::MAX_ENTRIES);
    let device = q.device.filter(|d| !d.trim().is_empty());
    Json(app.history.list(limit, device.as_deref(), |e| app.hub.session_live(&e.device_id, &e.session_id)))
}

async fn ice(State(app): State<Arc<App>>) -> Result<Json<IceConfig>, ApiErr> {
    app.ice().map(Json).ok_or_else(|| ApiErr(StatusCode::NOT_FOUND, "이 서버는 TURN 을 제공하지 않습니다".into()))
}

/// 서버에서 세션 끊기. 서버에 연결된 에이전트면 연결로, 아니면(예전 버전) 에이전트 API 를 직접 부른다.
async fn kick(State(app): State<Arc<App>>, ConnectInfo(addr): ConnectInfo<SocketAddr>, Path((id, sid)): Path<(String, String)>) -> Result<Json<OkResponse>, ApiErr> {
    let w = app.ts.whois(addr.ip(), &app.name()).await;
    let by = if w.user.is_empty() || w.user == w.device { w.device.clone() } else { format!("{}({})", w.device, w.user) };
    let connected = app.hub.connected();
    if let Some(key) = app.registry.resolve(&id, &connected).or_else(|| app.hub.key_of_device(&id)) {
        return match app.hub.kick(&key, &sid, &by).await {
            Ok(()) => Ok(Json(OkResponse { ok: true })),
            Err(e) => Err(ApiErr(StatusCode::NOT_FOUND, e)),
        };
    }
    // 서버에 연결 안 된 에이전트: 직접 (테일넷 주소일 때만)
    let (host, port) = registry::split_host_port(&id).ok_or_else(|| ApiErr(StatusCode::BAD_REQUEST, format!("잘못된 기기 id: {id}")))?;
    let ip: std::net::IpAddr = host.parse().map_err(|_| ApiErr(StatusCode::NOT_FOUND, format!("서버에 연결된 '{id}' 에이전트가 없습니다")))?;
    if !taildesk_proto::net::is_tailnet(ip) {
        return Err(ApiErr(StatusCode::BAD_REQUEST, "테일넷 주소가 아닙니다".into()));
    }
    let host_part = if ip.is_ipv6() { format!("[{ip}]") } else { ip.to_string() };
    let url = format!("http://{host_part}:{port}/api/sessions/{}", encode(&sid));
    let r = tokio::task::spawn_blocking(move || {
        let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(5)).user_agent("taildesk-server").build();
        match agent.delete(&url).call() {
            Ok(_) => Ok(()),
            Err(ureq::Error::Status(code, r)) => Err(r.into_json::<ApiError>().map(|e| e.error).unwrap_or_else(|_| format!("HTTP {code}"))),
            Err(e) => Err(format!("에이전트에 연결할 수 없습니다: {e}")),
        }
    })
    .await
    .map_err(|e| ApiErr(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    r.map(|_| Json(OkResponse { ok: true })).map_err(|e| ApiErr(StatusCode::BAD_GATEWAY, e))
}

fn encode(s: &str) -> String {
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
