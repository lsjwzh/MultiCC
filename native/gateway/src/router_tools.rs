//! The Gateway's internal Router MCP endpoint. Only the turn host can issue a
//! capability. The scheduler, wait and task owners remain the writers.

#[path = "router_tools/arguments.rs"]
mod arguments;
#[path = "router_tools/native_missing.rs"]
mod native_missing;

use std::collections::HashMap;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use axum::body::{to_bytes, Body, Bytes};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use multicc_core::{http_gate, router_mcp_catalog};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, watch};

use crate::app::{express::RequestCtx, orchestration_routes, App};
use crate::cli_relay_client::LocalRouterConfig;
use crate::router_mcp::{loopback_endpoint, CAPABILITY_HEADER, TOOL_PATH};

pub use arguments::{
    dispatch_owned_by, Call, Dispatch, DispatchMode, Receipt, ReceiptAction, Target,
    WaitRegistration,
};

const CAPABILITY_TTL: Duration = Duration::from_secs(8 * 60 * 60);
const MAX_BODY: usize = 50 * 1024 * 1024;

/// Facts from the execution owner after it has acquired the turn. No caller
/// input, request body or forwarding header can substitute any of these.
#[derive(Debug)]
pub struct Turn {
    pub session_id: String,
    pub turn_id: String,
    pub origin_dispatch_id: String,
    pub request_id: String,
    pub task_id: String,
    pub user_text: String,
    pub task_start: bool,
    pub image_bridge: bool,
    /// Whether this turn is authorized to invoke local MultiCC Agent desktop
    /// inspection / screenshot tools (`desktop_inspect`, `desktop_snap`).
    /// Denied by default for remote relay sessions and non-Unix hosts.
    pub desktop_access: bool,
}

pub struct Error {
    pub status: StatusCode,
    pub code: String,
    pub message: String,
    pub retryable: bool,
}

impl Error {
    pub fn new(status: StatusCode, code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            status,
            code: code.into(),
            message: message.into(),
            retryable: false,
        }
    }

    fn json(self, id: &str, streaming: bool) -> Value {
        if streaming {
            return json!({"type": "error", "code": self.code, "message": self.message,
                "retryable": self.retryable, "requestId": id});
        }
        json!({"ok": false, "code": self.code, "error": self.message,
            "retryable": self.retryable, "requestId": id})
    }

    fn response(self, id: &str) -> Response {
        (self.status, Json(self.json(id, false))).into_response()
    }
}

/// Live progress is optional. Dropping the waiting HTTP client stops progress
/// and observation. An owner that has admitted work must leave it recoverable.
#[derive(Clone)]
pub struct Progress(Option<mpsc::Sender<Value>>);

impl Progress {
    pub async fn send(&self, update: Value) -> bool {
        if let Some(sender) = &self.0 {
            return sender
                .send(json!({"type": "progress", "progress": update}))
                .await
                .is_ok();
        }
        true
    }
}

pub type CallFuture<'a> = Pin<Box<dyn Future<Output = Result<Value, Error>> + Send + 'a>>;

/// Implement on the existing owners. Return an admission only after the owner
/// has persisted it. Complete/cancel and result-version checks belong in the
/// same owner transaction as the mutation, so HTTP disconnects and retries do
/// not create another queue, wait registry or receipt ledger.
pub trait Owner: Send + Sync + 'static {
    fn call(&self, turn: Arc<Turn>, call: Call, progress: Progress) -> CallFuture<'_>;
}

struct AppOwner {
    app: Weak<App>,
    callback_origin: String,
}

impl Owner for AppOwner {
    fn call(&self, turn: Arc<Turn>, call: Call, progress: Progress) -> CallFuture<'_> {
        let callback_origin = self.callback_origin.clone();
        Box::pin(async move {
            let app = self.app.upgrade().ok_or_else(|| {
                Error::new(
                    StatusCode::CONFLICT,
                    "gateway_stopping",
                    "Gateway is stopping",
                )
            })?;
            if matches!(&call, Call::ListSecrets) {
                return list_secret_metadata(&app, &turn).await;
            }
            if let Call::DesktopInspect(payload) = call {
                return call_desktop_agent(&app, &turn, payload, false).await;
            }
            if let Call::DesktopSnap(payload) = call {
                return call_desktop_agent(&app, &turn, payload, true).await;
            }
            if orchestration_routes::background_delivery::handles_call(&call) {
                return orchestration_routes::background_delivery::router(
                    &app,
                    &turn,
                    call,
                    &callback_origin,
                )
                .await;
            }
            if let Some(result) =
                crate::app::cross_machine_dispatch::router(&app, &turn, &call, &progress).await
            {
                return result;
            }
            if let Some(result) = native_missing::handle(&app, &turn, &call).await {
                return result;
            }
            orchestration_routes::dispatch(&app, turn, call, progress)
                .await
                .unwrap_or_else(|| {
                    Err(Error::new(
                        StatusCode::CONFLICT,
                        "tool_unavailable",
                        "This tool has no active owner in this gateway",
                    ))
                })
        })
    }
}

async fn list_secret_metadata(app: &App, turn: &Arc<Turn>) -> Result<Value, Error> {
    use multicc_core::vault_store::AuditContext;

    let unavailable = || {
        Error::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "vault_unavailable",
            "Cannot read secret metadata",
        )
    };
    let allowed = secret_allowlist(app, turn).await?;
    let vault = app.auth.local_vault().ok_or_else(unavailable)?;
    let turn = Arc::clone(turn);
    let entries = tokio::task::spawn_blocking(move || {
        vault.list(AuditContext {
            source: "router-mcp",
            session_id: Some(&turn.session_id),
            turn_id: Some(&turn.turn_id),
            task_id: (!turn.task_id.is_empty()).then_some(turn.task_id.as_str()),
        })
    })
    .await
    .map_err(|_| unavailable())?
    .map_err(|_| unavailable())?;
    let entries = multicc_core::js::to_serde(&entries);
    let secrets: Vec<Value> = entries.as_array().into_iter().flatten().filter(|entry| {
        entry["name"].as_str().is_some_and(|name| secret_allowed(&allowed, name))
    }).map(|entry| {
        json!({"name":entry["name"],"description":entry["description"],"updatedAt":entry["updatedAt"]})
    }).collect();
    Ok(json!({"secrets":secrets}))
}

// `payload` is only mutated on unix; the non-unix shim returns early.
#[allow(unused_mut)]
async fn call_desktop_agent(
    app: &App,
    turn: &Arc<Turn>,
    mut payload: Value,
    is_snap: bool,
) -> Result<Value, Error> {
    #[cfg(not(unix))]
    {
        let _ = (app, turn, payload, is_snap);
        return Err(Error::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "desktop_agent_unsupported",
            "router-mcp desktop tools currently require a Unix MultiCC Agent socket",
        ));
    }
    #[cfg(unix)]
    {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::UnixStream;

        let sock = std::env::var_os("MULTICC_AGENT_SOCK")
            .filter(|v| !v.is_empty())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| app.home_dir.join(".multicc/agent/agent.sock"));

        // Connect to MultiCC Agent FIRST so an offline Agent causes zero
        // local directory or filesystem side effects.
        let requested_display_index = payload.get("displayIndex").is_some();
        let requested_filename = payload
            .as_object_mut()
            .and_then(|obj| obj.remove("filename"))
            .and_then(|v| v.as_str().map(str::to_owned));

        let io_fut = async {
            let mut stream = UnixStream::connect(&sock).await.map_err(|err| {
                Error::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "desktop_agent_unavailable",
                    format!(
                        "MultiCC Agent is not reachable at {}: {err}. Do not fall back to screencapture/osascript.",
                        sock.display()
                    ),
                )
            })?;

            if is_snap {
                let raw_sid: String = turn
                    .session_id
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                            c
                        } else {
                            '_'
                        }
                    })
                    .collect();
                let safe_sid = if raw_sid.is_empty() || raw_sid == "." || raw_sid == ".." {
                    "session".to_string()
                } else {
                    raw_sid
                };
                let assist_root = app.home_dir.join(".multicc/assist");
                if let Ok(meta) = std::fs::symlink_metadata(&assist_root) {
                    if meta.file_type().is_symlink() {
                        return Err(Error::new(
                            StatusCode::FORBIDDEN,
                            "desktop_capture_dir_symlink",
                            "refusing to write capture under symlinked assist directory",
                        ));
                    }
                }
                let dir = assist_root.join(&safe_sid);
                if let Ok(meta) = std::fs::symlink_metadata(&dir) {
                    if meta.file_type().is_symlink() {
                        return Err(Error::new(
                            StatusCode::FORBIDDEN,
                            "desktop_capture_dir_symlink",
                            "refusing to write capture under symlinked session directory",
                        ));
                    }
                }
                std::fs::create_dir_all(&dir).map_err(|err| {
                    Error::new(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "desktop_capture_dir_failed",
                        format!("failed to prepare session capture directory: {err}"),
                    )
                })?;
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
                }
                let file_name = match requested_filename {
                    Some(name) => name,
                    None => {
                        let ts = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_millis())
                            .unwrap_or(0);
                        let nonce = multicc_core::random_id::random_uuid_v4()
                            .map(|u| u.chars().take(8).collect::<String>())
                            .unwrap_or_else(|_| std::process::id().to_string());
                        format!("snap_{ts}_{nonce}.png")
                    }
                };
                let out_path = dir.join(file_name);
                if out_path.exists() {
                    return Err(Error::new(
                        StatusCode::CONFLICT,
                        "desktop_capture_exists",
                        format!(
                            "capture destination already exists ({}); omit filename or choose a fresh name",
                            out_path.display()
                        ),
                    ));
                }
                payload["path"] = json!(out_path.to_string_lossy());
                payload["exclusive"] = json!(true);
            }
            payload["session"] = json!(turn.session_id);

            let line = format!("{}\n", payload);
            stream.write_all(line.as_bytes()).await.map_err(|err| {
                Error::new(
                    StatusCode::BAD_GATEWAY,
                    "desktop_agent_io",
                    format!("failed to write to MultiCC Agent: {err}"),
                )
            })?;
            let _ = stream.flush().await;
            let mut reader = BufReader::new(stream);
            let mut reply = String::new();
            reader.read_line(&mut reply).await.map_err(|err| {
                Error::new(
                    StatusCode::BAD_GATEWAY,
                    "desktop_agent_io",
                    format!("failed to read MultiCC Agent reply: {err}"),
                )
            })?;
            let mut parsed: Value = serde_json::from_str(reply.trim()).map_err(|err| {
                Error::new(
                    StatusCode::BAD_GATEWAY,
                    "desktop_agent_invalid_reply",
                    format!("invalid JSON from MultiCC Agent: {err}"),
                )
            })?;
            if parsed.get("ok") == Some(&Value::Bool(false))
                && parsed
                    .get("error")
                    .and_then(Value::as_str)
                    .is_some_and(|e| e.contains("unknown op"))
            {
                parsed["hint"] = json!(
                    "Running MultiCC Agent predates displays/windows op; rebuild or restart MultiCC Agent to enable it."
                );
            }
            if is_snap
                && requested_display_index
                && parsed.get("ok") == Some(&Value::Bool(true))
                && parsed.get("displayId").is_none()
            {
                return Err(Error::new(
                    StatusCode::CONFLICT,
                    "desktop_agent_outdated",
                    "Running MultiCC Agent did not confirm displayIndex selection (predates multi-display snap); rebuild/restart MultiCC Agent before targeting secondary displays.",
                ));
            }
            if is_snap
                && parsed.get("ok") == Some(&Value::Bool(true))
                && parsed.get("path").is_none()
            {
                parsed["path"] = payload["path"].clone();
            }
            Ok(parsed)
        };

        tokio::time::timeout(Duration::from_secs(18), io_fut)
            .await
            .map_err(|_| {
                Error::new(
                    StatusCode::GATEWAY_TIMEOUT,
                    "desktop_agent_timeout",
                    "MultiCC Agent did not respond within 18s",
                )
            })?
    }
}

fn secret_allowed(allowed: &Option<Vec<String>>, name: &str) -> bool {
    allowed
        .as_ref()
        .is_none_or(|names| names.iter().any(|entry| entry == name))
}

async fn secret_allowlist(app: &App, turn: &Turn) -> Result<Option<Vec<String>>, Error> {
    let unavailable = || {
        Error::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "secret_policy_unavailable",
            "Cannot verify session secret policy",
        )
    };
    let owner = app.session_records().map_err(|_| unavailable())?;
    let root = app.data_root.clone();
    let session = turn.session_id.clone();
    tokio::task::spawn_blocking(move || {
        let record = owner
            .session(&multicc_core::js::JsString::from(session.as_str()))
            .map_err(|_| ())?
            .ok_or(())?;
        let identity = multicc_core::secret_policy::Identity::from_record(
            &multicc_core::js::to_serde(&record),
        )
        .ok_or(())?;
        multicc_core::secret_policy::allowed(&root, &session, &identity).map_err(|_| ())
    })
    .await
    .map_err(|_| unavailable())?
    .map_err(|_| unavailable())
}

pub(crate) fn install(app: &Arc<App>, bound: SocketAddr) -> Result<(), &'static str> {
    let endpoint = match bound.ip() {
        std::net::IpAddr::V4(ip) if ip.is_unspecified() => {
            SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, bound.port()))
        }
        std::net::IpAddr::V6(ip) if ip.is_unspecified() => {
            SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, bound.port()))
        }
        _ if loopback_endpoint(&format!("http://{bound}")) == Some(bound) => bound,
        _ => return Ok(()),
    };
    let callback_origin = std::env::var("MULTICC_CALLBACK_ORIGIN")
        .ok()
        .map(|value| value.trim().trim_end_matches('/').to_owned())
        .filter(|value| value.starts_with("http://") || value.starts_with("https://"))
        .unwrap_or_else(|| format!("http://{endpoint}"));
    let tools = RouterTools::new(
        endpoint,
        Arc::new(AppOwner {
            app: Arc::downgrade(app),
            callback_origin,
        }),
    )?;
    app.router_tools
        .set(tools)
        .map_err(|_| "Router tools already installed")
}

type TokenKey = [u8; 32];

struct Entry {
    turn: Arc<Turn>,
    expires: Instant,
    revoke: watch::Sender<()>,
}

#[derive(Default)]
struct Entries {
    by_token: HashMap<TokenKey, Entry>,
    by_session: HashMap<String, TokenKey>,
}

struct Capabilities {
    endpoint: SocketAddr,
    entries: Mutex<Entries>,
}

/// Keep this in the active turn through CLI startup and execution. Dropping it
/// also interrupts any still-open sync observations for that turn.
pub struct Lease {
    entries: Arc<Capabilities>,
    turn: Arc<Turn>,
    token: String,
    base_url: String,
}

impl Lease {
    pub(crate) fn local_config(&self) -> LocalRouterConfig {
        LocalRouterConfig {
            approved_question_id: String::new(),
            base_url: self.base_url.clone(),
            capability: self.token.clone(),
            session_id: self.turn.session_id.clone(),
            turn_id: self.turn.turn_id.clone(),
            origin_dispatch_id: self.turn.origin_dispatch_id.clone(),
            image_bridge: if self.turn.image_bridge { "1" } else { "0" }.into(),
        }
    }

    pub fn process_env(&self) -> [(&'static str, &str); 6] {
        [
            ("MULTICC_SESSION_ID", &self.turn.session_id),
            ("MULTICC_BASE_URL", &self.base_url),
            ("MULTICC_TURN_ID", &self.turn.turn_id),
            ("MULTICC_ORIGIN_DISPATCH_ID", &self.turn.origin_dispatch_id),
            ("MULTICC_ROUTER_CAPABILITY", &self.token),
            (
                "MULTICC_IMAGE_BRIDGE",
                if self.turn.image_bridge { "1" } else { "0" },
            ),
        ]
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let key = token_key(&self.token);
        if let Ok(mut entries) = self.entries.entries.lock() {
            entries.by_token.remove(&key);
            if entries.by_session.get(&self.turn.session_id) == Some(&key) {
                entries.by_session.remove(&self.turn.session_id);
            }
        }
    }
}

fn token_key(token: &str) -> TokenKey {
    Sha256::digest(token.as_bytes()).into()
}

pub struct RouterTools {
    capabilities: Arc<Capabilities>,
    owner: Arc<dyn Owner>,
    catalog: Value,
}

/// Claim the route even for an unknown tool so it cannot fall through to a
/// public or Node route and opt into a different authentication policy.
pub fn claim(method: &Method, path: &str) -> bool {
    method == Method::POST && path.starts_with(TOOL_PATH)
}

impl RouterTools {
    pub fn new(endpoint: SocketAddr, owner: Arc<dyn Owner>) -> Result<Self, &'static str> {
        if loopback_endpoint(&format!("http://{endpoint}")) != Some(endpoint) {
            return Err("Router tools require a bound loopback endpoint");
        }
        Ok(Self {
            capabilities: Arc::new(Capabilities {
                endpoint,
                entries: Mutex::default(),
            }),
            owner,
            catalog: router_mcp_catalog::catalog(true),
        })
    }

    pub fn issue(&self, turn: Turn) -> Result<Lease, &'static str> {
        if turn.session_id.is_empty() || turn.turn_id.is_empty() {
            return Err("Router tools require an active turn");
        }
        let mut random = [0; 32];
        getrandom::fill(&mut random).map_err(|_| "Router capability generation failed")?;
        let token = URL_SAFE_NO_PAD.encode(random);
        let key = token_key(&token);
        let turn = Arc::new(turn);
        let mut entries = self
            .capabilities
            .entries
            .lock()
            .map_err(|_| "Router capability store failed")?;
        if let Some(prior) = entries.by_session.insert(turn.session_id.clone(), key) {
            entries.by_token.remove(&prior);
        }
        entries.by_token.insert(
            key,
            Entry {
                turn: turn.clone(),
                expires: Instant::now() + CAPABILITY_TTL,
                revoke: watch::channel(()).0,
            },
        );
        Ok(Lease {
            entries: self.capabilities.clone(),
            turn,
            token,
            base_url: format!("http://{}", self.capabilities.endpoint),
        })
    }

    fn authorize(
        &self,
        ctx: &RequestCtx,
        peer: SocketAddr,
        local: SocketAddr,
    ) -> Result<(Arc<Turn>, watch::Receiver<()>, Instant), Error> {
        let origin = format!("http://{}", ctx.headers.get("host").unwrap_or_default());
        if local != self.capabilities.endpoint
            || !http_gate::is_local_request(&peer.ip().to_string(), &ctx.headers)
            || loopback_endpoint(&origin) != Some(self.capabilities.endpoint)
        {
            return Err(Error::new(
                StatusCode::FORBIDDEN,
                "local_only",
                "Router tools require the expected loopback listener",
            ));
        }
        let invalid = || {
            Error::new(
                StatusCode::UNAUTHORIZED,
                "invalid_capability",
                "router capability is invalid",
            )
        };
        let token = ctx
            .headers
            .get(CAPABILITY_HEADER)
            .filter(|value| value.len() == 43)
            .ok_or_else(invalid)?;
        let entries = self.capabilities.entries.lock().map_err(|_| invalid())?;
        let entry = entries
            .by_token
            .get(&token_key(token))
            .ok_or_else(invalid)?;
        if Instant::now() >= entry.expires {
            return Err(Error::new(
                StatusCode::UNAUTHORIZED,
                "expired_capability",
                "router capability has expired",
            ));
        }
        Ok((entry.turn.clone(), entry.revoke.subscribe(), entry.expires))
    }

    pub async fn handle(
        &self,
        ctx: &RequestCtx,
        body: Body,
        peer: SocketAddr,
        local: SocketAddr,
    ) -> Response {
        let id = &ctx.ids.0;
        let (turn, mut revoked, expires) = match self.authorize(ctx, peer, local) {
            Ok(scope) => scope,
            Err(error) => return error.response(id),
        };
        let tool = ctx.path.strip_prefix(TOOL_PATH).unwrap_or_default();
        let definition = ["tools", "hidden"].into_iter().find_map(|key| {
            self.catalog[key]
                .as_array()?
                .iter()
                .find(|item| item["name"] == tool)
        });
        let Some(definition) = definition else {
            return Error::new(StatusCode::NOT_FOUND, "unknown_tool", "unknown router tool")
                .response(id);
        };
        if tool == "generate_image" && !turn.image_bridge {
            return Error::new(
                StatusCode::CONFLICT,
                "image_generation_unavailable",
                "image generation is unavailable for this session",
            )
            .response(id);
        }
        if matches!(tool, "desktop_inspect" | "desktop_snap") && !turn.desktop_access {
            return Error::new(
                StatusCode::FORBIDDEN,
                "desktop_access_denied",
                "local desktop tools are not authorized for this session",
            )
            .response(id);
        }
        let call = async {
            let bytes = to_bytes(body, MAX_BODY).await.map_err(|_| {
                Error::new(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "payload_too_large",
                    "Router request body exceeds the limit",
                )
            })?;
            let body: Value = serde_json::from_slice(&bytes)
                .map_err(|_| arguments::invalid("Invalid JSON request body"))?;
            let arguments = body.get("arguments").cloned().unwrap_or_else(|| json!({}));
            arguments::map(&turn, tool, &definition["inputSchema"], arguments)
        };
        let call = match tokio::select! {
            biased;
            _ = revoked.changed() => Err(inactive()),
            _ = tokio::time::sleep_until(expires.into()) => Err(inactive()),
            call = call => call,
        } {
            Ok(call) => call,
            Err(error) => return error.response(id),
        };
        if call.streaming() {
            return self.stream(turn, call, revoked, expires, id.clone());
        }
        match tokio::select! {
            biased;
            _ = revoked.changed() => Err(inactive()),
            _ = tokio::time::sleep_until(expires.into()) => Err(inactive()),
            result = self.owner.call(turn, call, Progress(None)) => result,
        } {
            Ok(result) => {
                Json(json!({"ok": true, "result": result, "requestId": id})).into_response()
            }
            Err(error) => error.response(id),
        }
    }

    fn stream(
        &self,
        turn: Arc<Turn>,
        call: Call,
        mut revoked: watch::Receiver<()>,
        expires: Instant,
        id: String,
    ) -> Response {
        let owner = self.owner.clone();
        let (send, receive) = mpsc::channel(32);
        tokio::spawn(async move {
            let result = tokio::select! {
                biased;
                _ = send.closed() => return,
                _ = revoked.changed() => Err(inactive()),
                _ = tokio::time::sleep_until(expires.into()) => Err(inactive()),
                result = owner.call(turn, call, Progress(Some(send.clone()))) => result,
            };
            let frame = match result {
                Ok(result) => json!({"type": "result", "result": result, "requestId": id}),
                Err(error) => error.json(&id, true),
            };
            let _ = send.send(frame).await;
        });
        let stream = futures_util::stream::unfold(receive, |mut receive| async move {
            let mut line = receive.recv().await?.to_string();
            line.push('\n');
            Some((
                Ok::<Bytes, std::convert::Infallible>(Bytes::from(line)),
                receive,
            ))
        });
        (
            [
                ("content-type", "application/x-ndjson; charset=utf-8"),
                ("cache-control", "no-store"),
            ],
            Body::from_stream(stream),
        )
            .into_response()
    }
}

fn inactive() -> Error {
    Error::new(
        StatusCode::CONFLICT,
        "turn_not_active",
        "router tools require an active turn",
    )
}

#[cfg(test)]
mod secret_policy_tests {
    use super::*;
    use crate::args::ServeOptions;
    use multicc_core::{
        employee_store::{db_path_for, EmployeeStore},
        js,
        network_policy::NetworkPolicy,
        session_records::SessionRecords,
        task_store::TaskStore,
    };

    #[tokio::test]
    async fn router_secrets_obey_live_session_employee_policy() {
        let root = std::env::temp_dir().join(format!(
            "multicc-router-policy-{}-{}",
            std::process::id(),
            multicc_core::random_id::random_uuid_v4().unwrap()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let options = ServeOptions {
            cwd: root.clone(),
            stdin_lifeline: false,
            ephemeral_loopback: false,
        };
        let policy = NetworkPolicy {
            host: "127.0.0.1".into(),
            port: 0,
            development: false,
            allow_remote: false,
            access_token: String::new(),
            lan_only: false,
        };
        let mut app = App::from_env(&options, &policy);
        app.data_root = root.clone();
        app.auth.initialize_native(&root, None).unwrap();
        let records = Arc::new(SessionRecords::open(&root).unwrap());
        let mut employees = EmployeeStore::open(&db_path_for(&root)).unwrap();
        let employee = employees.create(&json!({"name":"tester", "secretsPolicy":"allowlist", "allowedSecrets":["APP_KEY"]})).unwrap();
        records.mutate("test", |tables| {
            tables.sessions.insert(js::from_serde(&json!({"id":"bound", "kind":"chat", "worktreePath":root, "taskBoundTaskId":"tsk_test", "assigneeEmployeeId":employee.id})))?;
            tables.sessions.insert(js::from_serde(&json!({"id":"ordinary", "kind":"chat", "cwd":root})))?;
            Ok(())
        }).unwrap();
        app.session_records.set(records).ok().unwrap();
        let mut tasks = TaskStore::open(root.join("task-shells.sqlite").to_str().unwrap()).unwrap();
        let task = json!({"id":"tsk_test", "sessionId":"bound", "assigneeEmployeeId":employee.id});
        tasks
            .run(
                &json!({"op":"set", "kind":"task", "id":"tsk_test", "body":task.to_string()})
                    .to_string(),
            )
            .unwrap();
        std::fs::write(root.join("secrets.json"), json!([{"name":"APP_KEY","value":"demo-alpha"},{"name":"OTHER_KEY","value":"demo-beta"}]).to_string()).unwrap();
        let app = Arc::new(app);
        let turn = |session: &str| {
            Arc::new(Turn {
                session_id: session.into(),
                turn_id: "turn1".into(),
                origin_dispatch_id: String::new(),
                request_id: String::new(),
                task_id: String::new(),
                user_text: String::new(),
                task_start: false,
                image_bridge: false,
                desktop_access: true,
            })
        };
        let bound = turn("bound");
        let listing = list_secret_metadata(&app, &bound).await.ok().unwrap();
        assert_eq!(listing["secrets"].as_array().unwrap().len(), 1);
        assert_eq!(listing["secrets"][0]["name"], "APP_KEY");
        let ordinary = list_secret_metadata(&app, &turn("ordinary"))
            .await
            .ok()
            .unwrap();
        assert_eq!(ordinary["secrets"].as_array().unwrap().len(), 2);
        for call in [
            Call::RunWithSecrets(json!({"command":"true", "secrets":["OTHER_KEY"]})),
            Call::HttpWithSecret(json!({"url":"https://example.com/?q={{secret:OTHER_KEY}}"})),
        ] {
            let result = native_missing::handle(&app, &bound, &call).await.unwrap();
            assert!(matches!(result, Err(error) if error.status == StatusCode::FORBIDDEN));
        }
        let mismatched = json!({"id":"tsk_test", "sessionId":"bound", "assigneeEmployeeId":null});
        tasks
            .run(
                &json!({"op":"set", "kind":"task", "id":"tsk_test", "body":mismatched.to_string()})
                    .to_string(),
            )
            .unwrap();
        assert!(
            matches!(list_secret_metadata(&app, &bound).await, Err(error) if error.status == StatusCode::SERVICE_UNAVAILABLE)
        );
        drop(tasks);
        drop(app);
        drop(employees);
        std::fs::remove_dir_all(root).unwrap();
    }
}
