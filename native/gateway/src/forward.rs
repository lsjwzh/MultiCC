//! §6: L7 forwarding.
//!
//! Each accepted client connection is served by hyper's HTTP/1 server, which
//! drives an [`axum::Router`]. Native routes answer in Rust; everything else
//! falls back to Node over **one dedicated upstream connection that belongs to
//! that client connection**: opened lazily on the first forwarded request with
//! a PROXY v1 line in front, reused for later requests, and never shared with
//! another client (src/request-locality.js trusts the socket's remote address).
//!
//! Request and response bodies are streamed frame by frame; nothing is
//! buffered. WebSocket-style upgrades are spliced: the 101 response goes back
//! to the client and both upgraded byte streams are joined with
//! `copy_bidirectional`.

use std::convert::Infallible;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::Extension;
use axum::http::{Request, Response, StatusCode};
use axum::routing::get;
use axum::Router;
use hyper::body::Incoming;
use hyper::client::conn::http1::{Builder as ClientBuilder, SendRequest};
use hyper::service::Service as HyperService;
use hyper_util::rt::TokioIo;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use tower::Service as TowerService;

use crate::app::App;
use crate::proxy_header::format_proxy_header;

/// §6: while Node is down, retry the upstream connection every 100ms.
const UPSTREAM_RETRY: Duration = Duration::from_millis(100);

/// Test-only native route, exposed only when `MULTICC_GATEWAY_TEST_ROUTES=1`
/// (see docs/gateway.md §6). Production routers have no native routes yet.
pub const TEST_ROUTE: &str = "/__gateway_test/native";
pub const TEST_ROUTE_BODY: &str = "multicc-gateway: answered by the rust front door\n";
/// Test-only route that exercises the real host-port client (`host_port::call`)
/// so `--no-node` can prove it fails immediately instead of after the 60s
/// budget. It is not a production route.
pub const HOST_PORT_TEST_ROUTE: &str = "/__gateway_test/host-port";
const HOST_PORT_TEST_BODY: &str =
    r#"{"error":"host port unavailable","code":"rust_backend_unavailable"}"#;

/// docs/gateway.md §8.1: the answer for every request the Rust front door does
/// not own when it was started with `--no-node`. No retry window is entered.
const NODE_ABSENT_BODY: &str = concat!(
    r#"{"error":"This route is served by the Node runtime, which this front door was started without (--no-node).","#,
    r#""code":"node_runtime_absent"}"#
);

/// Why a forwarded request could not reach Node.
enum ForwardError {
    /// No upstream connection could be opened within the wait: answer 503.
    Unavailable,
    /// An upstream connection existed but the request could not be sent: 502.
    Failed,
}

/// One client connection's dedicated upstream connection(s) to Node.
///
/// Cloned per request through a request extension. The state is shared only
/// between requests of the same accepted client connection.
#[derive(Clone)]
pub struct UpstreamHandle {
    state: Arc<UpstreamState>,
}

struct UpstreamState {
    /// The current connection, if one is open. `None` after Node closed it, a
    /// send failed, or the connection was consumed by an upgrade.
    sender: Mutex<Option<SendRequest<Body>>>,
    /// The internal port of the Node process currently being supervised. Read
    /// per connection so a relaunch on a new port is picked up.
    port: Arc<AtomicU16>,
    /// How long to keep retrying a Node that is starting up.
    wait: Duration,
    /// The real client address and this front door's local address: the two
    /// addresses of the PROXY v1 line (§5).
    client: SocketAddr,
    local: SocketAddr,
    /// `--no-node` (§8.1): there is no child, so the fallback fails closed
    /// immediately instead of waiting for an upstream that will never exist.
    node_absent: bool,
}

impl UpstreamHandle {
    pub fn new(
        port: Arc<AtomicU16>,
        wait: Duration,
        client: SocketAddr,
        local: SocketAddr,
    ) -> Self {
        Self {
            state: Arc::new(UpstreamState {
                sender: Mutex::new(None),
                port,
                wait,
                client,
                local,
                node_absent: false,
            }),
        }
    }

    /// `serve --no-node`: no Node child exists anywhere in this process.
    pub fn absent(client: SocketAddr, local: SocketAddr) -> Self {
        Self {
            state: Arc::new(UpstreamState {
                sender: Mutex::new(None),
                port: Arc::new(AtomicU16::new(0)),
                wait: Duration::ZERO,
                client,
                local,
                node_absent: true,
            }),
        }
    }

    fn node_absent(&self) -> bool {
        self.state.node_absent
    }

    /// The client's address and this front door's local address: the two
    /// addresses of the PROXY line, and what the chat bridge reports to Node.
    pub(crate) fn addresses(&self) -> (SocketAddr, SocketAddr) {
        (self.state.client, self.state.local)
    }

    /// Forwards `request` over this connection's upstream connection, opening
    /// one (or a replacement) when needed.
    async fn send(&self, request: Request<Body>) -> Result<Response<Incoming>, ForwardError> {
        let mut state = self.state.sender.lock().await;
        let mut pending = Some(request);
        // Two attempts: the second always uses a fresh connection, which is
        // what makes a keep-alive connection Node closed mid-flight recover.
        for _ in 0..2 {
            if state.is_none() {
                *state = self.open().await;
            }
            let Some(sender) = state.as_mut() else {
                return Err(ForwardError::Unavailable);
            };
            // Wait for the connection to accept another request (it is idle
            // after the previous response), or notice that Node closed it.
            if sender.ready().await.is_err() {
                *state = None;
                continue;
            }
            let Some(request) = pending.take() else {
                return Err(ForwardError::Failed);
            };
            match sender.try_send_request(request).await {
                Ok(response) => return Ok(response),
                Err(mut error) => {
                    *state = None;
                    pending = error.take_message();
                    if pending.is_none() {
                        return Err(ForwardError::Failed);
                    }
                }
            }
        }
        Err(ForwardError::Failed)
    }

    /// Drops the cached sender: the upstream connection is gone or consumed
    /// (an upgrade took its IO).
    async fn discard(&self) {
        *self.state.sender.lock().await = None;
    }

    /// §6: connect to `127.0.0.1:<port>`, write the PROXY line first, then
    /// handshake HTTP/1 (preserving header case) and spawn the connection
    /// task. Retries every 100ms until the wait expires.
    async fn open(&self) -> Option<SendRequest<Body>> {
        let deadline = Instant::now() + self.state.wait;
        loop {
            let port = self.state.port.load(Ordering::SeqCst);
            if port != 0 {
                if let Some(sender) = self.connect(port).await {
                    return Some(sender);
                }
            }
            if Instant::now() >= deadline {
                return None;
            }
            tokio::time::sleep(UPSTREAM_RETRY).await;
        }
    }

    async fn connect(&self, port: u16) -> Option<SendRequest<Body>> {
        let mut stream = TcpStream::connect(SocketAddr::from(([127, 0, 0, 1], port)))
            .await
            .ok()?;
        let _ = stream.set_nodelay(true);
        let proxy = format_proxy_header(self.state.client, self.state.local);
        stream.write_all(proxy.as_bytes()).await.ok()?;
        let (sender, connection) = ClientBuilder::new()
            .preserve_header_case(true)
            .handshake::<_, Body>(TokioIo::new(stream))
            .await
            .ok()?;
        // The connection task drives the socket for every request on it (and
        // completes when Node closes the connection or it is upgraded).
        // `.with_upgrades()` is what lets a 101 response hand us the IO.
        tokio::spawn(async move {
            let _ = connection.with_upgrades().await;
        });
        Some(sender)
    }
}

/// The router driven by every accepted client connection: native routes first,
/// Node as the fallback.
pub fn native_routes(app: Arc<App>) -> Router {
    let mut router = Router::new();
    if std::env::var("MULTICC_GATEWAY_TEST_ROUTES").ok().as_deref() == Some("1") {
        router = router
            .route(TEST_ROUTE, get(|| async { TEST_ROUTE_BODY }))
            .route(HOST_PORT_TEST_ROUTE, get(host_port_probe))
            .route(
                crate::ws_probe::PATH,
                axum::routing::any(crate::ws_probe::handle),
            )
            .layer(Extension(Arc::new(crate::ws_registry::Registry::default())))
            .layer(Extension(Arc::new(crate::ws_chat_hub::ChatHub::default())));
    }
    router.fallback(dispatch).layer(Extension(app))
}

/// Test-only: calls the same host-port client every migrating route uses, so a
/// `--no-node` run can prove a route that needs the Node host fails at once.
async fn host_port_probe(Extension(upstream): Extension<UpstreamHandle>) -> Response<Body> {
    let port = upstream.state.port.load(Ordering::SeqCst);
    let called = crate::host_port::call(
        port,
        "/api/__host/gateway-probe",
        &serde_json::json!({ "op": "probe" }),
    )
    .await;
    let (status, body) = match called {
        Ok(_) => (StatusCode::OK, r#"{"ok":true}"#),
        Err(_) => (StatusCode::SERVICE_UNAVAILABLE, HOST_PORT_TEST_BODY),
    };
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .header("connection", "close")
        .body(Body::from(body))
        .expect("static host-port probe response")
}

/// The condition under which Node's HTTP server emitted its `upgrade` event.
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

/// §8: a route the front door owns is answered here; everything else, and
/// every other method on those paths, goes to Node exactly as before.
async fn dispatch(
    Extension(upstream): Extension<UpstreamHandle>,
    Extension(app): Extension<Arc<App>>,
    mut request: Request<Body>,
) -> Response<Body> {
    // The machines WS bridge is terminated here, so it is claimed before any
    // HTTP layer. Only a real upgrade is claimed: Node's `upgrade` event fired
    // on `Upgrade` + a `Connection: upgrade` token, and a plain GET on the
    // same path fell through to Express exactly as it still falls through to
    // Node here.
    if crate::ws_machines::claims(request.uri().path()) && is_websocket_upgrade(request.headers()) {
        // §8.1: with no Node child and no locally owned authentication
        // runtime there is nobody who can redeem the ticket, so the refusal
        // stays the immediate `node_runtime_absent` every other
        // Node-dependent route answers — not a 101 followed by a close frame
        // once the control wire times out.
        if upstream.node_absent() && !app.auth.has_local() {
            return forward(upstream, request, None).await;
        }
        return crate::ws_machines::handle_for_peer(app, upstream.addresses().0.ip(), request)
            .await;
    }
    // 反重力（agy）借道分享码 WebSocket 入口：`/agy-proxy/<16hex>/turn`。
    // 升级前先走 provider_relay::admission 校验 mcr1 分享凭据与撤销状态，拒绝则直接返回 HTTP 401/403。
    if crate::ws_agy_relay::claims_ws(request.uri().path())
        && is_websocket_upgrade(request.headers())
    {
        let (peer, _local) = upstream.addresses();
        let host_port = upstream.state.port.load(Ordering::SeqCst);
        if app.node_enabled && (upstream.node_absent() || host_port == 0) {
            return forward(upstream, request, None).await;
        }
        let router_mcp = crate::cli_relay_bridge::RouterMcpSpec::resolve(
            &app.package_root,
            app.node_bin.as_deref(),
        );
        return crate::ws_agy_relay::handle_ws(&app, peer, host_port, router_mcp, request).await;
    }
    // Claude Code CLI 级借道 WebSocket 入口：`/claude-proxy/<providerId>/remote/cli-turn`。
    if crate::ws_claude_relay::claims_ws(request.uri().path())
        && is_websocket_upgrade(request.headers())
    {
        let (peer, local) = upstream.addresses();
        let host_port = upstream.state.port.load(Ordering::SeqCst);
        if app.node_enabled && (upstream.node_absent() || host_port == 0) {
            return forward(upstream, request, None).await;
        }
        let public_port = if local.port() != 0 {
            local.port()
        } else {
            app.public_port()
        };
        let router_mcp = crate::cli_relay_bridge::RouterMcpSpec::resolve(
            &app.package_root,
            app.node_bin.as_deref(),
        );
        return crate::ws_claude_relay::handle_ws(
            &app,
            peer,
            host_port,
            public_port,
            router_mcp,
            request,
        )
        .await;
    }
    // Codex CLI 级借道 WebSocket 入口：`/codex-proxy/<providerId>/cli-turn`。
    if crate::ws_codex_relay::claims_ws(request.uri().path())
        && is_websocket_upgrade(request.headers())
    {
        let (peer, local) = upstream.addresses();
        let host_port = upstream.state.port.load(Ordering::SeqCst);
        if app.node_enabled && (upstream.node_absent() || host_port == 0) {
            return forward(upstream, request, None).await;
        }
        let public_port = if local.port() != 0 {
            local.port()
        } else {
            app.public_port()
        };
        let router_mcp = crate::cli_relay_bridge::RouterMcpSpec::resolve(
            &app.package_root,
            app.node_bin.as_deref(),
        );
        return crate::ws_codex_relay::handle_ws(
            &app,
            peer,
            host_port,
            public_port,
            router_mcp,
            request,
        )
        .await;
    }
    // `/ws/remote-screen`: the exact path the retired `remote-screen-rust.js`
    // attached to. Like the machines bridge, only a real upgrade is claimed; a
    // plain GET on the path still falls through to Express/Node.
    if crate::ws_remote_screen::RemoteScreenWs::claims(request.uri().path())
        && is_websocket_upgrade(request.headers())
    {
        // §8.1: with no Node child and no locally owned authentication runtime
        // there is nobody who can redeem the ticket, so keep the immediate
        // `node_runtime_absent` answer instead of a 101 followed by a close.
        if upstream.node_absent() && !app.auth.has_local() {
            return forward(upstream, request, None).await;
        }
        let Some(screen) = app.remote_ws.get().cloned() else {
            // Unreachable in production: `daemon::serve` installs the bridge
            // before the router exists. Fail closed rather than fall back to
            // Node — the child is the front door's own.
            return remote_screen_unavailable();
        };
        let (peer, _local) = upstream.addresses();
        return screen.handle(app, peer.ip(), request).await;
    }
    if !app.node_enabled
        && app.auth.has_local()
        && crate::app::voice_native::proxy::claims(request.uri().path())
    {
        let (peer, _) = upstream.addresses();
        return crate::app::voice_native::proxy::handle(app, request, peer).await;
    }
    if !app.node_enabled
        && app.auth.has_local()
        && crate::ws_voice::claims_ws(request.uri().path())
        && is_websocket_upgrade(request.headers())
    {
        let (peer, _) = upstream.addresses();
        return crate::ws_voice::handle_ws(app, peer, request).await;
    }
    if !app.node_enabled
        && app.auth.has_local()
        && crate::ws_tts::claims_ws(request.uri().path())
        && is_websocket_upgrade(request.headers())
    {
        let (peer, _) = upstream.addresses();
        return crate::ws_tts::handle_ws(app, peer, request).await;
    }
    if !app.node_enabled
        && app.auth.has_local()
        && crate::ws_voice::claims_stt(request.method(), request.uri().path())
    {
        let (peer, _) = upstream.addresses();
        return crate::ws_voice::handle_stt(app, request, peer).await;
    }
    if !app.node_enabled
        && app.auth.has_local()
        && crate::app::workspace_stream::claims(&request)
        && is_websocket_upgrade(request.headers())
    {
        let (peer, _) = upstream.addresses();
        return crate::app::workspace_stream::upgrade(app, peer.ip(), request).await;
    }
    if !app.node_enabled
        && app.auth.has_local()
        && crate::ws_terminal::claims(request.uri())
        && is_websocket_upgrade(request.headers())
    {
        let (peer, _) = upstream.addresses();
        return crate::ws_terminal::handle_ws(app, peer, request).await;
    }
    if (crate::ws_chat::claims(request.uri().path())
        || (upstream.node_absent() && crate::ws_chat::claims_air(request.uri())))
        && is_websocket_upgrade(request.headers())
    {
        let (peer, local) = upstream.addresses();
        return crate::ws_chat::handle(app, peer, local, request).await;
    }
    if !app.node_enabled
        && app.auth.has_local()
        && crate::app::claims_machine_proxy(request.uri().path())
    {
        return crate::app::handle_machine_proxy(&app, request, upstream.addresses().0).await;
    }
    // `/artifacts` was mounted before every other static layer in Node
    // (`artifacts.mount(app)` ahead of the public/ static mount), so its
    // claim runs first here: the global `.apk`/`.ipa` guard inside
    // `claim_uri` must never see an artifact download, and a miss in both
    // artifact roots still falls through to the public/ root below, exactly
    // like the retired chain. The resolution rides the request so the
    // filesystem is read once.
    if let Some(resolved) = crate::app::artifacts::claim_async(
        app.clone(),
        request.method(),
        request.uri(),
        request.headers(),
    )
    .await
    {
        let host = upstream.state.port.load(Ordering::SeqCst);
        request.extensions_mut().insert(resolved);
        return crate::app::handle(
            app,
            crate::app::Route::Artifacts,
            request,
            upstream.state.client,
            host,
            upstream,
        )
        .await;
    }
    if !app.node_enabled && crate::router_tools::claim(request.method(), request.uri().path()) {
        let (parts, body) = request.into_parts();
        let ctx = crate::app::express::RequestCtx::new(&parts);
        let Some(tools) = app.router_tools.get() else {
            return crate::app::express::error(&ctx, 404, "Router tools are unavailable");
        };
        let (peer, local) = upstream.addresses();
        return tools.handle(&ctx, body, peer, local).await;
    }
    if let Some(route) = crate::app::claim_uri(request.method(), request.uri())
        .or_else(|| {
            crate::app::cron_list::claim(!app.node_enabled, request.method(), request.uri().path())
        })
        .or_else(|| {
            crate::app::resident_channels::im::claim(
                !app.node_enabled,
                request.method(),
                request.uri().path(),
            )
            .map(crate::app::Route::ImChannel)
        })
        .or_else(|| {
            if app.node_enabled {
                None
            } else {
                crate::app::plugins::claim_standalone(request.method(), request.uri().path())
            }
        })
        .or_else(|| {
            if app.node_enabled {
                None
            } else {
                crate::app::cli_tools_native::claim(request.method(), request.uri().path())
                    .map(crate::app::Route::CliTools)
            }
        })
    {
        let host = upstream.state.port.load(Ordering::SeqCst);
        return crate::app::handle(app, route, request, upstream.state.client, host, upstream)
            .await;
    }
    if !app.node_enabled {
        if let Some(route) =
            crate::app::session_routes::claim_standalone(request.method(), request.uri().path())
        {
            return crate::app::session_routes::handle_standalone_request(
                app,
                route,
                request,
                upstream.state.client,
            )
            .await;
        }
    }
    if !app.node_enabled && crate::app::provider_relay::claims_inference(request.uri().path()) {
        let (peer, _) = upstream.addresses();
        return crate::app::provider_relay::handle_inference(app, request, peer).await;
    }
    // The `public/` static web root is claimed last and only when the two
    // retired layers actually resolve a response, because `serve-static`'s
    // `fallthrough: true` turned everything else into a plain `next()` that
    // still has to reach Node. The resolution rides the request so the
    // filesystem is read once.
    if let Some(resolved) =
        crate::app::static_web_root::claim(&app, request.method(), request.uri(), request.headers())
    {
        let host = upstream.state.port.load(Ordering::SeqCst);
        request.extensions_mut().insert(resolved);
        return crate::app::handle(
            app,
            crate::app::Route::StaticWebRoot,
            request,
            upstream.state.client,
            host,
            upstream,
        )
        .await;
    }
    if upstream.node_absent()
        && crate::app::artifacts::is_read(request.method(), request.uri(), request.headers())
    {
        let host = upstream.state.port.load(Ordering::SeqCst);
        request
            .extensions_mut()
            .insert(crate::app::artifacts::Resolved::Denied);
        return crate::app::handle(
            app,
            crate::app::Route::Artifacts,
            request,
            upstream.state.client,
            host,
            upstream,
        )
        .await;
    }
    forward(upstream, request, None).await
}

/// §6: the fallback. Streams the request to Node and the response back.
/// `pub(crate)` so a claimed route whose retired handler itself ended in
/// `next()` (the APK download's local-file branch) can finish the request the
/// same way after its own successors decline it.
pub(crate) async fn forward(
    upstream: UpstreamHandle,
    mut request: Request<Body>,
    air_root: Option<&std::path::Path>,
) -> Response<Body> {
    // §8.1: with `--no-node` there is nothing to wait for, so the refusal is
    // immediate (no 100ms retry loop, no upstream-wait window). This covers
    // ordinary HTTP and WebSocket upgrades alike: the upgrade request is a
    // request like any other up to the point where Node would answer 101.
    if upstream.node_absent() {
        return node_runtime_absent();
    }
    // Taken before the request is forwarded: the upgrade belongs to the client
    // connection, not to Node's request extensions.
    let client_upgrade = hyper::upgrade::on(&mut request);
    let mut response = match upstream.send(request).await {
        Ok(response) => response,
        Err(failure) => {
            // Node may have died before it could report a failed write. Only
            // diagnose exhaustion here when the data volume has zero bytes available.
            if let Some(root) = air_root {
                let root = root.to_owned();
                if tokio::task::spawn_blocking(move || {
                    multicc_core::air_routes::data_volume_full(&root)
                })
                .await
                .unwrap_or(false)
                {
                    let (code, message) = multicc_core::air_routes::DISK_FULL_ISSUE;
                    return Response::builder()
                        .status(StatusCode::INSUFFICIENT_STORAGE)
                        .header("content-type", "application/json")
                        .header("cache-control", "no-store")
                        .header("connection", "close")
                        .body(Body::from(
                            serde_json::json!({"ok":false,"code":code,"message":message})
                                .to_string(),
                        ))
                        .expect("static Air storage response");
                }
            }
            return error_response(match failure {
                ForwardError::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
                ForwardError::Failed => StatusCode::BAD_GATEWAY,
            });
        }
    };
    if response.status() == StatusCode::SWITCHING_PROTOCOLS {
        // §6: both sides upgraded; join the raw byte streams and let the
        // upstream connection go (its IO now belongs to the upgrade).
        let upstream_upgrade = hyper::upgrade::on(&mut response);
        upstream.discard().await;
        tokio::spawn(async move {
            let (client_io, upstream_io) = match tokio::try_join!(client_upgrade, upstream_upgrade)
            {
                Ok(pair) => pair,
                Err(_) => return,
            };
            let mut client_io = TokioIo::new(client_io);
            let mut upstream_io = TokioIo::new(upstream_io);
            let _ = tokio::io::copy_bidirectional(&mut client_io, &mut upstream_io).await;
        });
    }
    response.map(Body::new)
}

/// §8.1: the synthetic answer for a request the front door would have
/// forwarded to Node, when it runs `--no-node`. `Connection: close` tears the
/// client connection down afterwards, exactly like the 503 upstream answer.
fn node_runtime_absent() -> Response<Body> {
    Response::builder()
        .status(StatusCode::SERVICE_UNAVAILABLE)
        .header("content-type", "application/json")
        .header("connection", "close")
        .body(Body::from(NODE_ABSENT_BODY))
        .expect("static node-absent response")
}

/// Fail-closed answer for a `/ws/remote-screen` upgrade when the daemon did not
/// install the bridge. This is unreachable in production (`daemon::serve` sets
/// it before the router exists); it never falls back to Node, because the
/// `multicc-remote` child is the front door's own.
fn remote_screen_unavailable() -> Response<Body> {
    Response::builder()
        .status(StatusCode::SERVICE_UNAVAILABLE)
        .header("content-type", "application/json")
        .header("connection", "close")
        .body(Body::from(r#"{"ok":false,"error":"remote-unavailable"}"#))
        .expect("static remote-screen unavailable response")
}

/// §6: the synthetic answer when Node cannot be reached (503) or accepted the
/// connection but not the request (502). `Connection: close` tears the client
/// connection down afterwards.
pub(crate) fn error_response(status: StatusCode) -> Response<Body> {
    let mut builder = Response::builder()
        .status(status)
        .header("connection", "close");
    if status == StatusCode::SERVICE_UNAVAILABLE {
        builder = builder.header("retry-after", "2");
    }
    builder.body(Body::empty()).expect("static error response")
}

/// Serves one accepted client connection: preserve header case, keep-alive on,
/// upgrades enabled.
pub async fn serve_connection(stream: TcpStream, router: Router, upstream: UpstreamHandle) {
    let mut builder = hyper::server::conn::http1::Builder::new();
    builder.preserve_header_case(true);
    let service = ConnectionService { router, upstream };
    // `.with_upgrades()` lets a 101 response hand the raw socket over.
    let _ = builder
        .serve_connection(TokioIo::new(stream), service)
        .with_upgrades()
        .await;
}

/// hyper's service for one client connection: injects the per-connection
/// upstream handle into every request, then runs the router.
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
        request.extensions_mut().insert(self.upstream.clone());
        let mut router = self.router.clone();
        Box::pin(async move {
            match TowerService::call(&mut router, request).await {
                Ok(mut response) => {
                    if restart_probe {
                        // Local lifecycle clients must prove they reached the
                        // gateway they discovered before sending restart.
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
