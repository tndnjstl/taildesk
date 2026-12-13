//! HTTP/WebSocket 서버: 바인드(IPv4 + IPv6), 테일넷 게이트, CORS, 라우팅, 종료 처리.

use std::future::Future;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, HeaderName, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, delete, get};
use axum::{Json, Router};
use socket2::{Domain, Protocol, Socket, Type};
use taildesk_proto::{ApiError, DesktopCommand};
use tokio::sync::watch;
use tower_http::cors::{Any, CorsLayer};

use crate::core::{event_loop, Core};
use crate::{api, signaling, web, AgentConfig, DesktopLink};

const EXPOSE: [&str; 6] = [
    "x-taildesk-width",
    "x-taildesk-height",
    "x-taildesk-image-width",
    "x-taildesk-image-height",
    "x-taildesk-display",
    "x-taildesk-scale",
];

/// 모든 응답 `Access-Control-Allow-Origin: *`, OPTIONS(사전 요청)은 여기서 바로 답한다.
fn cors() -> CorsLayer {
    CorsLayer::new()
        .allow_origin(Any)
        .allow_methods([Method::GET, Method::POST, Method::DELETE, Method::OPTIONS])
        .allow_headers([header::CONTENT_TYPE])
        .expose_headers(EXPOSE.map(HeaderName::from_static))
        .max_age(Duration::from_secs(600))
        // 크롬 Private Network Access (공개 출처 → 사설 주소)
        .allow_private_network(true)
}

/// 테일넷·루프백이 아니면 403 (CORS·라우팅보다 먼저).
async fn gate(State(core): State<Arc<Core>>, ConnectInfo(addr): ConnectInfo<SocketAddr>, req: Request, next: Next) -> Response {
    let ip = taildesk_proto::net::canonical(addr.ip());
    if !core.cfg.allow_any_ip && !taildesk_proto::net::is_allowed(ip) {
        tracing::debug!("거절: {ip} {} {}", req.method(), req.uri().path());
        let mut res = (StatusCode::FORBIDDEN, Json(ApiError { error: format!("테일넷 주소에서만 접속할 수 있습니다 (요청 주소 {ip})") })).into_response();
        res.headers_mut().insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
        return res;
    }
    next.run(req).await
}

pub fn router(core: Arc<Core>) -> Router {
    Router::new()
        .route("/ws", get(signaling::ws_handler))
        .route("/api/info", get(api::info))
        .route("/api/sessions", get(api::sessions))
        .route("/api/sessions/{id}", delete(api::kick))
        .route("/api/peers", get(api::peers))
        .route("/api/screenshot", get(api::screenshot))
        .route("/api/input", axum::routing::post(api::input))
        .route("/api/clipboard", get(api::clip_get).post(api::clip_set))
        .route("/api", any(api::not_found))
        .route("/api/{*rest}", any(api::not_found))
        .fallback(web::serve)
        .layer(cors())
        .layer(middleware::from_fn_with_state(core.clone(), gate))
        .with_state(core)
}

fn bind(addr: SocketAddr) -> std::io::Result<tokio::net::TcpListener> {
    let s = Socket::new(Domain::for_address(addr), Type::STREAM, Some(Protocol::TCP))?;
    if addr.is_ipv6() {
        // IPv4 는 따로 받으므로 v6 전용 (맥·리눅스는 기본이 듀얼스택이라 0.0.0.0 과 충돌)
        s.set_only_v6(true)?;
    }
    #[cfg(not(windows))]
    s.set_reuse_address(true)?; // 재시작 직후 TIME_WAIT 로 실패하지 않게 (윈도우는 의미가 달라 쓰지 않음)
    s.set_nonblocking(true)?;
    s.bind(&addr.into())?;
    s.listen(1024)?;
    tokio::net::TcpListener::from_std(s.into())
}

pub async fn run(config: AgentConfig, desktop: DesktopLink, shutdown: impl Future<Output = ()> + Send + 'static) -> anyhow::Result<()> {
    let port = config.port;
    let DesktopLink { commands, events } = desktop;
    let core = Core::new(config, commands)?;

    let l4 = bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, port))).map_err(|e| anyhow::anyhow!("포트 {port} 을(를) 열 수 없습니다 (0.0.0.0): {e}"))?;
    let l6 = match bind(SocketAddr::from((Ipv6Addr::UNSPECIFIED, port))) {
        Ok(l) => Some(l),
        Err(e) => {
            tracing::warn!("IPv6 [::]:{port} 바인드 실패 (무시): {e}");
            None
        }
    };
    tracing::info!(
        "TailDesk 에이전트 v{} — http://0.0.0.0:{port}{} (테일넷{}만 허용, 웹 클라이언트 {})",
        env!("CARGO_PKG_VERSION"),
        if l6.is_some() { " + [::]" } else { "" },
        if core.cfg.allow_any_ip { " 제한 없음 — 개발용 any-ip" } else { "·루프백" },
        if web::available() { "있음" } else { "없음" }
    );

    // tailscale 상태: 시작할 때 + 1분마다 (내 이름·주소)
    let status_task = {
        let core = core.clone();
        tokio::spawn(async move {
            loop {
                let s = core.ts.status().await;
                core.apply_status(s.as_ref());
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
        })
    };

    // TailDesk 서버 상시 연결 (설정했을 때만). 서버가 없어도 아래 직접 접속은 그대로 동작한다.
    let link_task = core.cfg.server.clone().map(|url| tokio::spawn(crate::link::run(core.clone(), url)));

    let (stop_tx, stop_rx) = watch::channel(false);
    let app = router(core.clone()).into_make_service_with_connect_info::<SocketAddr>();
    let mut servers = Vec::new();
    for l in std::iter::once(l4).chain(l6) {
        let mut rx = stop_rx.clone();
        let app = app.clone();
        servers.push(tokio::spawn(async move {
            let stop = async move {
                let _ = rx.wait_for(|v| *v).await;
            };
            if let Err(e) = axum::serve(l, app).with_graceful_shutdown(stop).await {
                tracing::error!("서버 오류: {e}");
            }
        }));
    }

    let mut events_task = tokio::spawn(event_loop(core.clone(), events));
    let platform_gone = tokio::select! {
        _ = shutdown => false,
        _ = &mut events_task => true,
    };
    let reason = if platform_gone { "원격 PC 의 화면 연결이 끊겨 에이전트가 멈췄습니다" } else { "에이전트가 종료되었습니다" };
    tracing::info!("종료 중: {reason}");

    core.close_all(reason);
    // 세션들이 kicked 를 보내고 정리될 때까지 잠깐 기다림
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while core.viewer_count() > 0 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let _ = stop_tx.send(true);
    for s in servers {
        let abort = s.abort_handle();
        if tokio::time::timeout(Duration::from_secs(3), s).await.is_err() {
            abort.abort();
        }
    }
    status_task.abort();
    if let Some(t) = link_task {
        t.abort();
    }
    core.send(DesktopCommand::Banner { sessions: vec![] });
    core.send(DesktopCommand::StopStream);
    core.send(DesktopCommand::Shutdown);
    if !platform_gone {
        // 플랫폼이 Shutdown 을 처리하고 이벤트 채널을 닫을 때까지 잠깐 기다림 (안 닫으면 1초 뒤 그냥 끝냄)
        if tokio::time::timeout(Duration::from_secs(1), &mut events_task).await.is_err() {
            events_task.abort();
        }
    }
    if platform_gone {
        anyhow::bail!("{reason}");
    }
    Ok(())
}
