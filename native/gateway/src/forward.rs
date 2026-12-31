//! Pure-Rust HTTP/1 + WebSocket connection dispatcher.
//!
//! Each accepted client connection is served by hyper's HTTP/1 server, driving
//! an [`axum::Router`] that routes every HTTP and WebSocket surface natively
//! and answers unmatched paths with 404 Not Found.

use std::convert::Infallible;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::Extension;
use axum::http::{Request, Response, StatusCode};
use axum::routing::get;
use axum::Router;
use hyper::body::Incoming;
use hyper::service::Service as HyperService;
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;
use tower::Service as TowerService;

use crate::app::App;

/// Test-only native route, exposed only when `MULTICC_GATEWAY_TEST_ROUTES=1`.
pub const TEST_ROUTE: &str = "/__gateway_test/native";
pub const TEST_ROUTE_BODY: &str = "multicc-gateway: answered by the rust front door\n";

/// Standard 404 answer for unmatched routes.
const NOT_FOUND_BODY: &str = r#"{"error":"Not found","code":"not_found"}"#;

/// Per-connection peer and local socket addresses attached to every request.
#[derive(Clone, Copy)]
pub struct UpstreamHandle {
    client: SocketAddr,
    local: SocketAddr,
}

impl UpstreamHandle {
    pub fn new(client: SocketAddr, local: SocketAddr) -> Self {
        Self { client, local }
    }

    pub(crate) fn addresses(&self) -> (SocketAddr, SocketAddr) {
        (self.client, self.local)
    }
}

/// The router driven by every accepted client connection.
pub fn native_routes(app: Arc<App>) -> Router {
    let mut router = Router::new();
    if std::env::var("MULTICC_GATEWAY_TEST_ROUTES").ok().as_deref() == Some("1") {
        router = router
            .route(TEST_ROUTE, get(|| async { TEST_ROUTE_BODY }))
            .route(
                crate::ws_probe::PATH,
                axum::routing::any(crate::ws_probe::handle),
            )
            .layer(Extension(Arc::new(crate::ws_registry::Registry::default())))
            .layer(Extension(Arc::new(crate::ws_chat_hub::ChatHub::default())));
    }
    router.fallback(dispatch).layer(Extension(app))
}

fn is_websocket_upgrade(headers: &hyper::HeaderMap) -> bool {
    let has_upgrade = headers
        .get("upgrade")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| !value.trim().is_empty());
    let connection_token = headers
        .get("connection")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .split(',')
                .any(|token| token.trim().eq_ignore_ascii_case("upgrade"))
        });
    has_upgrade && connection_token
}

async fn dispatch(
    Extension(upstream): Extension<UpstreamHandle>,
    Extension(app): Extension<Arc<App>>,
    mut request: Request<Body>,
) -> Response<Body> {
    if crate::ws_machines::claims(request.uri().path()) && is_websocket_upgrade(request.headers()) {
        if !app.auth.has_local() {
            return crate::app::auth_runtime_unavailable();
        }
        return crate::ws_machines::handle_for_peer(app, upstream.addresses().0.ip(), request)
            .await;
    }
    // 反重力（agy）借道分享码 WebSocket 入口：`/agy-proxy/<16hex>/turn`。
    if crate::ws_agy_relay::claims_ws(request.uri().path())
        && is_websocket_upgrade(request.headers())
    {
        let (peer, _local) = upstream.addresses();
        let router_mcp = crate::cli_relay_bridge::RouterMcpSpec::resolve(&app.package_root, None);
        return crate::ws_agy_relay::handle_ws(&app, peer, router_mcp, request).await;
    }
    // Claude Code CLI 级借道 WebSocket 入口：`/claude-proxy/<providerId>/remote/cli-turn`。
    if crate::ws_claude_relay::claims_ws(request.uri().path())
        && is_websocket_upgrade(request.headers())
    {
        let (peer, local) = upstream.addresses();
        let public_port = if local.port() != 0 {
            local.port()
        } else {
            app.public_port()
        };
        let router_mcp = crate::cli_relay_bridge::RouterMcpSpec::resolve(&app.package_root, None);
        return crate::ws_claude_relay::handle_ws(&app, peer, public_port, router_mcp, request)
            .await;
    }
    // Codex CLI 级借道 WebSocket 入口：`/codex-proxy/<providerId>/cli-turn`。
    if crate::ws_codex_relay::claims_ws(request.uri().path())
        && is_websocket_upgrade(request.headers())
    {
        let (peer, local) = upstream.addresses();
        let public_port = if local.port() != 0 {
            local.port()
        } else {
            app.public_port()
        };
        let router_mcp = crate::cli_relay_bridge::RouterMcpSpec::resolve(&app.package_root, None);
        return crate::ws_codex_relay::handle_ws(&app, peer, public_port, router_mcp, request)
            .await;
    }
    if crate::ws_remote_screen::RemoteScreenWs::claims(request.uri().path())
        && is_websocket_upgrade(request.headers())
    {
        if !app.auth.has_local() {
            return crate::app::auth_runtime_unavailable();
        }
        let Some(screen) = app.remote_ws.get().cloned() else {
            return remote_screen_unavailable();
        };
        let (peer, _local) = upstream.addresses();
        return screen.handle(app, peer.ip(), request).await;
    }
    if app.auth.has_local() && crate::app::voice_native::proxy::claims(request.uri().path()) {
        let (peer, _) = upstream.addresses();
        return crate::app::voice_native::proxy::handle(app, request, peer).await;
    }
    if app.auth.has_local()
        && crate::ws_voice::claims_ws(request.uri().path())
        && is_websocket_upgrade(request.headers())
    {
        let (peer, _) = upstream.addresses();
        return crate::ws_voice::handle_ws(app, peer, request).await;
    }
    if app.auth.has_local()
        && crate::ws_skydive::claims(request.uri().path())
        && is_websocket_upgrade(request.headers())
    {
        let (peer, _) = upstream.addresses();
        return crate::ws_skydive::handle(app, peer, request).await;
    }
    if app.auth.has_local()
        && crate::ws_tts::claims_ws(request.uri().path())
        && is_websocket_upgrade(request.headers())
    {
        let (peer, _) = upstream.addresses();
        return crate::ws_tts::handle_ws(app, peer, request).await;
    }
    if app.auth.has_local() && crate::ws_voice::claims_stt(request.method(), request.uri().path()) {
        let (peer, _) = upstream.addresses();
        return crate::ws_voice::handle_stt(app, request, peer).await;
    }
    if app.auth.has_local()
        && crate::app::workspace_stream::claims(&request)
        && is_websocket_upgrade(request.headers())
    {
        let (peer, _) = upstream.addresses();
        return crate::app::workspace_stream::upgrade(app, peer.ip(), request).await;
    }
    if app.auth.has_local()
        && crate::ws_terminal::claims(request.uri())
        && is_websocket_upgrade(request.headers())
    {
        let (peer, _) = upstream.addresses();
        return crate::ws_terminal::handle_ws(app, peer, request).await;
    }
    if (crate::ws_chat::claims(request.uri().path()) || crate::ws_chat::claims_air(request.uri()))
        && is_websocket_upgrade(request.headers())
    {
        let (peer, local) = upstream.addresses();
        return crate::ws_chat::handle(app, peer, local, request).await;
    }
    if app.auth.has_local() && crate::app::claims_machine_proxy(request.uri().path()) {
        return crate::app::handle_machine_proxy(&app, request, upstream.addresses().0).await;
    }
    if let Some(resolved) = crate::app::artifacts::claim_async(
        app.clone(),
        request.method(),
        request.uri(),
        request.headers(),
    )
    .await
    {
        request.extensions_mut().insert(resolved);
        return crate::app::handle(app, crate::app::Route::Artifacts, request, upstream.client)
            .await;
    }
    if crate::router_tools::claim(request.method(), request.uri().path()) {
        let (parts, body) = request.into_parts();
        let ctx = crate::app::express::RequestCtx::new(&parts);
        let Some(tools) = app.router_tools.get() else {
            return crate::app::express::error(&ctx, 404, "Router tools are unavailable");
        };
        let (peer, local) = upstream.addresses();
        return tools.handle(&ctx, body, peer, local).await;
    }
    if let Some(route) = crate::app::claim_uri(request.method(), request.uri())
        .or_else(|| crate::app::cron_list::claim(request.method(), request.uri().path()))
        .or_else(|| {
            crate::app::resident_channels::im::claim(request.method(), request.uri().path())
                .map(crate::app::Route::ImChannel)
        })
        .or_else(|| crate::app::plugins::claim_standalone(request.method(), request.uri().path()))
        .or_else(|| {
            crate::app::cli_tools_native::claim(request.method(), request.uri().path())
                .map(crate::app::Route::CliTools)
        })
    {
        return crate::app::handle(app, route, request, upstream.client).await;
    }
    if let Some(route) =
        crate::app::session_routes::claim_standalone(request.method(), request.uri().path())
    {
        return crate::app::session_routes::handle_standalone_request(
            app,
            route,
            request,
            upstream.client,
        )
        .await;
    }
    if crate::app::provider_relay::claims_codex_voice_transcribe(
        request.method(),
        request.uri().path(),
    ) {
        let (peer, _) = upstream.addresses();
        return crate::app::provider_relay::handle_codex_voice_transcribe(app, request, peer).await;
    }
    if crate::app::provider_relay::claims_inference(request.uri().path()) {
        let (peer, _) = upstream.addresses();
        return crate::app::provider_relay::handle_inference(app, request, peer).await;
    }
    if let Some(resolved) =
        crate::app::static_web_root::claim(&app, request.method(), request.uri(), request.headers())
    {
        request.extensions_mut().insert(resolved);
        return crate::app::handle(
            app,
            crate::app::Route::StaticWebRoot,
            request,
            upstream.client,
        )
        .await;
    }
    if crate::app::artifacts::is_read(request.method(), request.uri(), request.headers()) {
        request
            .extensions_mut()
            .insert(crate::app::artifacts::Resolved::Denied);
        return crate::app::handle(app, crate::app::Route::Artifacts, request, upstream.client)
            .await;
    }
    not_found_response(request.method() == hyper::Method::HEAD)
}

/// Standard 404 Not Found response for unmatched routes.
/// Preserves HTTP/1.1 Keep-Alive (no forced `Connection: close`).
pub(crate) fn not_found_response(is_head: bool) -> Response<Body> {
    let body = if is_head {
        Body::empty()
    } else {
        Body::from(NOT_FOUND_BODY)
    };
    Response::builder()
        .status(StatusCode::NOT_FOUND)
        .header("content-type", "application/json; charset=utf-8")
        .header("content-length", NOT_FOUND_BODY.len().to_string())
        .body(body)
        .expect("static not-found response")
}

fn remote_screen_unavailable() -> Response<Body> {
    Response::builder()
        .status(StatusCode::SERVICE_UNAVAILABLE)
        .header("content-type", "application/json")
        .header("connection", "close")
        .body(Body::from(r#"{"ok":false,"error":"remote-unavailable"}"#))
        .expect("static remote-screen unavailable response")
}

/// Serves one accepted client connection: preserve header case, keep-alive on,
/// upgrades enabled.
pub async fn serve_connection(stream: TcpStream, router: Router, upstream: UpstreamHandle) {
    let mut builder = hyper::server::conn::http1::Builder::new();
    builder.preserve_header_case(true);
    let service = ConnectionService { router, upstream };
    let _ = builder
        .serve_connection(TokioIo::new(stream), service)
        .with_upgrades()
        .await;
}

#[derive(Clone)]
struct ConnectionService {
    router: Router,
    upstream: UpstreamHandle,
}

impl HyperService<Request<Incoming>> for ConnectionService {
    type Response = Response<Body>;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn call(&self, request: Request<Incoming>) -> Self::Future {
        let restart_probe = request.uri().path() == "/readyz";
        let mut request = request.map(Body::new);
        request.extensions_mut().insert(self.upstream);
        let mut router = self.router.clone();
        Box::pin(async move {
            match TowerService::call(&mut router, request).await {
                Ok(mut response) => {
                    if restart_probe {
                        if let Ok(value) = std::process::id().to_string().parse() {
                            response
                                .headers_mut()
                                .insert("x-multicc-gateway-pid", value);
                        }
                        if let Some(generation) = crate::restart_generation() {
                            if !generation.is_empty()
                                && generation.len() <= 128
                                && generation
                                    .bytes()
                                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                            {
                                if let Ok(value) = generation.parse() {
                                    response
                                        .headers_mut()
                                        .insert("x-multicc-restart-generation", value);
                                }
                            }
                        }
                    }
                    Ok(response)
                }
                Err(never) => match never {},
            }
        })
    }
}
