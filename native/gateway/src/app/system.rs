//! `GET/HEAD /api/server-info`, `GET/HEAD /api/version-check` and
//! `GET/HEAD /api/debug/codex-proxy-trace`, retired from `src/routes/system.js`.
//!
//! The rules — LAN address ranking, semver comparison, remote tag selection,
//! the DTO shapes and their key order — live in `multicc_core::system_info`.
//! Node keeps only what a front-door process cannot know: its own network
//! interfaces, port/bind, uptime, the cached install version, the Codex proxy
//! trace ring, and `git ls-remote` (repo-actor owns the git environment: the
//! runtime-patched PATH, the non-interactive env and the per-repo queue). All
//! of that crosses the host port ([`crate::host_port`]); see
//! `src/routes/host-read-host.js` for that side.
//!
//! The GitHub release fetch moved here and uses the front door's shared
//! outbound client ([`crate::outbound`]), so it follows the same proxy policy
//! as the Node runtime (loopback direct, `NO_PROXY` direct, HTTP(S) proxy
//! otherwise); the certificate story is native roots plus
//! `NODE_EXTRA_CA_CERTS`. Redirects stay unfolded, like the retired
//! `https.get`. One test hook exists: `MULTICC_VERSION_CHECK_RELEASES_URL`
//! retargets the fetch (and may be plain HTTP), which is how the integration
//! tests and the differential harness script the upstream answer.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::Response;
use multicc_core::http_gate::query_value;
use multicc_core::system_info;
use serde_json::{json, Value};
use url::Url;

use crate::app::express::{self, RequestCtx};
use crate::app::App;
use crate::host_port;
use crate::outbound::{Outbound, Request};

/// The host port the Node child serves (`src/routes/host-read-host.js`).
const HOST_PATH: &str = "/api/__host/system";

const RELEASES_URL: &str = "https://api.github.com/repos/lsjwzh/MultiCC/releases/latest";

/// Node's `https.get(…, { timeout: 15000 })` is a socket-inactivity timeout;
/// this is a whole-request deadline instead (documented in docs/gateway.md §9).
const FETCH_TIMEOUT: Duration = Duration::from_secs(15);

fn unavailable(ctx: &RequestCtx) -> Response<Body> {
    express::json(
        ctx,
        503,
        &json!({
            "error": "主机信息接口尚未就绪，请更新原生模块",
            "code": "rust_backend_unavailable",
        }),
        &[],
    )
}

/// Read the public listener and process facts from their owner in standalone mode.
pub async fn local_server_info(
    app: &Arc<App>,
    ctx: &RequestCtx,
    auth_required: bool,
) -> Response<Body> {
    let app = Arc::clone(app);
    let result = tokio::task::spawn_blocking(move || {
        let mut interfaces = serde_json::Map::new();
        for interface in if_addrs::get_if_addrs()? {
            if let std::net::IpAddr::V4(ip) = interface.ip() {
                let internal = interface.is_loopback();
                let entries = interfaces
                    .entry(interface.name)
                    .or_insert_with(|| Value::Array(Vec::new()));
                entries
                    .as_array_mut()
                    .expect("interface entries are arrays")
                    .push(json!({"family":"IPv4","internal":internal,"address":ip.to_string()}));
            }
        }
        let uptime = app.started.elapsed().as_millis() as i64;
        let started = chrono::Utc::now() - chrono::Duration::milliseconds(uptime);
        let version = read_install_metadata(&app)
            .map(|(version, _)| version)
            .unwrap_or_else(|| "0.0.0".to_owned());
        Ok::<_, std::io::Error>(system_info::server_info(&json!({
            "interfaces":interfaces, "bindHost":app.bind_host, "port":app.public_port,
            "authRequired":auth_required,"version":version,"uptimeMs":uptime,
            "startedAt":started.to_rfc3339_opts(chrono::SecondsFormat::Millis,true)
        })))
    })
    .await;
    match result {
        Ok(Ok(info)) => express::json(ctx, 200, &info, &[]),
        _ => express::error(ctx, 500, "cannot read network interfaces"),
    }
}

/// `GET /api/server-info`: Node reports its own facts, Rust ranks and renders.
pub async fn server_info(ctx: &RequestCtx, host: u16) -> Response<Body> {
    let facts = match host_port::call(host, HOST_PATH, &json!({ "op": "server-info" })).await {
        Ok(value) => value,
        Err(_) => return unavailable(ctx),
    };
    express::json(ctx, 200, &system_info::server_info(&facts), &[])
}

/// `GET /api/debug/codex-proxy-trace`: the limit rule is Rust's
/// (`Number(…)` + `Number.isInteger && > 0`, capped at 200); the ring is
/// Node's, and the host applies the slice it was given.
pub async fn codex_proxy_trace(ctx: &RequestCtx, host: u16) -> Response<Body> {
    let limit = system_info::proxy_trace_limit(&query_value(&ctx.original_url, "limit"));
    let answer = host_port::call(host, HOST_PATH, &json!({ "op": "trace", "limit": limit })).await;
    match answer {
        Ok(value) => match value.get("entries") {
            Some(entries @ Value::Array(_)) => {
                express::json(ctx, 200, &json!({ "entries": entries }), &[])
            }
            _ => unavailable(ctx),
        },
        Err(_) => unavailable(ctx),
    }
}

/// The Codex proxy can admit an entry and update it when streaming completes.
#[derive(Default)]
pub struct ProxyTrace {
    state: Mutex<TraceState>,
}

#[derive(Default)]
struct TraceState {
    seq: u64,
    entries: VecDeque<Value>,
}

impl ProxyTrace {
    /// Entries carry only the public trace fields. The caller passes an
    /// already parsed route and identifiers, never headers or an entire URL.
    pub fn record(&self, facts: &Value) -> u64 {
        let mut state = self.state.lock().unwrap();
        state.seq = state.seq.saturating_add(1);
        let seq = state.seq;
        let short_text = |field: &str, limit: usize| {
            facts[field]
                .as_str()
                .map(|text| text.chars().take(limit).collect::<String>())
        };
        let route = short_text("route", 128).filter(|route| !route.contains(['?', '#']));
        state.entries.push_front(json!({
            "seq": seq,
            "at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            "requestId": short_text("requestId", 128),
            "method": short_text("method", 12),
            "route": route,
            "providerId": short_text("providerId", 120),
            "session": short_text("session", 120),
            "role": short_text("role", 32),
            "model": short_text("model", 80),
            "stage": null,
            "status": null,
            "durationMs": null,
            "ended": false,
            "aborted": false,
            "expressResponded": null,
        }));
        state.entries.truncate(200);
        seq
    }

    pub fn finish(
        &self,
        seq: u64,
        stage: Option<&str>,
        status: Option<u16>,
        duration_ms: u64,
        aborted: bool,
        responded: bool,
    ) {
        let mut state = self.state.lock().unwrap();
        if let Some(entry) = state
            .entries
            .iter_mut()
            .find(|entry| entry["seq"].as_u64() == Some(seq))
        {
            if entry["ended"] == false {
                entry["stage"] =
                    json!(stage.map(|value| value.chars().take(80).collect::<String>()));
                entry["status"] = json!(status);
                entry["durationMs"] = json!(duration_ms);
                entry["ended"] = Value::Bool(true);
                entry["aborted"] = Value::Bool(aborted);
                entry["expressResponded"] = Value::Bool(responded);
            }
        }
    }
}

pub fn local_codex_proxy_trace(ctx: &RequestCtx, trace: &ProxyTrace) -> Response<Body> {
    let limit = system_info::proxy_trace_limit(&query_value(&ctx.original_url, "limit"));
    let entries: Vec<_> = trace
        .state
        .lock()
        .unwrap()
        .entries
        .iter()
        .take(limit as usize)
        .cloned()
        .collect();
    express::json(ctx, 200, &json!({"entries":entries}), &[])
}

/// The frozen fallback DTO: `res.json({ ...DEFAULT_VERSION_RESULT })` after
/// `readInstallMetadata` threw.
fn default_version_result(ctx: &RequestCtx) -> Response<Body> {
    express::json(
        ctx,
        200,
        &system_info::version_check(&json!({
            "current": "0.0.0",
            "channel": "dev",
            "latest": null,
            "apiError": true,
        })),
        &[],
    )
}

/// `readInstallMetadata` on the package root the front door itself resolved.
/// Any failure (missing or malformed package.json) maps to the default DTO,
/// exactly the retired handler's catch.
pub(super) fn read_install_metadata(app: &App) -> Option<(String, String)> {
    let package_json = match std::fs::read_to_string(app.package_root.join("multicc-release.json"))
    {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::read_to_string(app.package_root.join("package.json")).ok()?
        }
        Err(_) => return None,
    };
    let channel_sidecar = std::fs::read_to_string(app.package_root.join(".multicc_channel")).ok();
    system_info::install_metadata(&package_json, channel_sidecar.as_deref())
}

fn release_source_override() -> Option<String> {
    std::env::var("MULTICC_VERSION_CHECK_RELEASES_URL")
        .ok()
        .filter(|value| !value.is_empty())
}

/// `fetchLatestRelease`: the shared outbound client with the two documented
/// headers and no status check — the retired code parsed the body whatever
/// the status, so a 404 with a JSON body was a quiet "no tag", not an error.
pub(super) async fn fetch_latest_release(outbound: &Outbound) -> Result<Option<String>, ()> {
    let url = release_source_override().unwrap_or_else(|| RELEASES_URL.to_owned());
    let url = Url::parse(&url).map_err(|_| ())?;
    let mut request = Request::get(url, FETCH_TIMEOUT);
    request.headers = vec![
        (
            "user-agent".to_string(),
            "multicc-version-check/1.0".to_string(),
        ),
        (
            "accept".to_string(),
            "application/vnd.github+json".to_string(),
        ),
    ];
    request.max_body = Some(1024 * 1024);
    let reply = outbound.send(request).await.map_err(|_| ())?;
    let parsed: Value = serde_json::from_slice(&reply.body).map_err(|_| ())?;
    // `release && release.tag_name ? release.tag_name : null`.
    Ok(match parsed.get("tag_name") {
        Some(Value::String(tag)) if !tag.is_empty() => Some(tag.clone()),
        _ => None,
    })
}

/// `GET /api/version-check`. This route never 503s: the retired handler caught
/// everything into the frozen default DTO, and a failed tag discovery (API
/// error or git fallback miss) is data, not an outage.
pub async fn version_check(app: &Arc<App>, ctx: &RequestCtx, host: u16) -> Response<Body> {
    let install = {
        let app = Arc::clone(app);
        tokio::task::spawn_blocking(move || read_install_metadata(&app)).await
    };
    let Ok(Some((current, channel))) = install else {
        return default_version_result(ctx);
    };
    let mut latest: Option<String> = None;
    let mut api_error = false;
    match fetch_latest_release(&app.outbound).await {
        Ok(tag) => latest = tag,
        Err(_) => api_error = true,
    }
    if latest.is_none() {
        latest = if app.node_enabled {
            host_port::call(host, HOST_PATH, &json!({"op":"ls-remote"}))
                .await
                .ok()
                .filter(|answer| answer["ok"] == true)
                .and_then(|answer| {
                    system_info::latest_tag_from_remote(
                        answer["output"].as_str().unwrap_or_default(),
                    )
                })
        } else if release_source_override().is_none() {
            local_latest_tag(app).await
        } else {
            // A configured standalone source owns the result, including a
            // missing tag. Keep fixture checks on their configured source.
            None
        };
    }
    express::json(
        ctx,
        200,
        &system_info::version_check(&json!({
            "current": current,
            "channel": channel,
            "latest": latest,
            "apiError": api_error,
        })),
        &[],
    )
}

async fn local_latest_tag(app: &App) -> Option<String> {
    let program = super::host_ops_routes::resolve_git_executable(&app.home_dir).await?;
    let mut git = tokio::process::Command::new(program);
    git.current_dir(&app.package_root)
        .env("HOME", &app.home_dir)
        .args([
            "ls-remote",
            "--tags",
            "https://github.com/lsjwzh/MultiCC.git",
            "refs/tags/v*",
        ])
        .env("GIT_TERMINAL_PROMPT", "0")
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null());
    let answer = tokio::time::timeout(FETCH_TIMEOUT, git.output())
        .await
        .ok()?
        .ok()?;
    if answer.status.success() {
        system_info::latest_tag_from_remote(&String::from_utf8_lossy(&answer.stdout))
    } else {
        None
    }
}
