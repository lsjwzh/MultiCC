//! The session-management route cluster retired from `src/routes/session-memory.js`,
//! `session-bundle.js`, `session-lifecycle.js`, `session-create.js`,
//! `session-meta.js` and `session-profile.js`:
//!
//! * `GET|HEAD|PUT|DELETE /api/sessions/:id/memory`
//! * `POST                 /api/sessions/:id/memory/action`
//! * `GET|HEAD             /api/sessions/:id/bundle`
//! * `POST                 /api/sessions/import`
//! * `DELETE               /api/sessions/:id`
//! * `POST                 /api/sessions/:id/relocate`
//! * `POST                 /api/sessions/:id/restart`
//! * `POST                 /api/sessions/:id/restart-spawn`
//! * `POST                 /api/sessions/:id/vendor-login-terminal`
//! * `PUT                  /api/directories/:id/role-workers/:presetId`
//! * `POST                 /api/directories/:id/sessions`
//! * `POST                 /api/sessions/:id/notes`
//! * `GET|HEAD             /api/sessions/:id/liveness`
//! * `GET|HEAD             /api/sessions/:id/notes`
//! * `PATCH                /api/sessions/:id`
//! * `POST                 /api/sessions/:id/fork`
//!
//! Path matching, `:id`/`:presetId` decoding, query/body reads, the Express
//! `OPTIONS` answer and the internal execution-slot guard live here and in
//! `multicc_core::session_routes`. The handlers themselves are stateful and
//! process-local in a way Rust cannot see: they read the session/directory
//! `Map`s, spawn and kill CLI children, build a git bundle, encrypt with
//! `crypto`, stage configuration, fork transcripts, broadcast WebSocket frames
//! and append audit events. Node keeps exactly those facts behind one host
//! port, `POST /api/__host/session-routes` (`src/routes/session-routes-host.js`),
//! which answers `{ status, body }` — the status and JSON body the retired
//! Express handler produced — so the public contract stays byte-identical.
//!
//! Two routes deliberately stay in Node: `GET /api/sessions/:id/bundle.zip`
//! (`res.send` of an in-memory zip whose bytes carry timestamps) and
//! `POST /api/sessions/import-zip` (a raw 160 MB body). See
//! `multicc_core::session_routes`.
//!
//! The fifteen `/api/sessions/:id/…` routes (and `PATCH`/`DELETE` on the shared
//! `/api/sessions/:id` shape) all sat under the
//! `app.use('/api/sessions/:id', publicSessionAccessGuard)` mount session-admin
//! migrated, so they answer an internal execution slot with the very same
//! `{error:'session not found'}` 404 — before any business logic and before
//! `OPTIONS`. The guard helpers are reused verbatim from
//! [`super::session_admin`].
//!
//! Every write handler awaits one or more host round trips that mutate records,
//! workspaces or child processes; [`App::session_routes_write`] serializes them
//! the way the single Node event-loop thread did.

// Express refusals are values here (`Err(Response)`), so the error variant is a
// full response body; the same shape is allowed in `native/addon` and
// `native/cdpd` rather than boxing every refusal at every call site.
#![allow(clippy::result_large_err)]

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Response};
use multicc_core::http_gate::{query_param, QueryParam};
use multicc_core::session_routes;
pub use multicc_core::session_routes::Route;
use serde_json::{Map, Value};

use crate::app::express::{self, RequestCtx};
use crate::app::session_admin::guard_public_path_native;
use crate::cli_bin::{self, TerminalCommand, TerminalOptions};

mod native;
mod zip_bundle;
use crate::app::App;
pub(crate) use native::{
    check_directory_removal, destroy_for_directory, destroy_task_session, retry_directory_cleanup,
};
pub use zip_bundle::{
    claim_standalone, handle_standalone, handle_standalone_request, StandaloneRoute,
};

/// The query keys any route in the cluster reads. Express parses the whole
/// query string; sending only the keys the retired handlers touched keeps the
/// payload small and the shapes plain (every one of them is a scalar).
const QUERY_KEYS: &[&str] = &[
    "passphrase",
    "scopes",
    "skillsMode",
    "skills",
    "git",
    "context",
    "probe",
    "force",
];

pub fn claim(method: &Method, path: &str) -> Option<Route> {
    session_routes::claim(method.as_str(), path)
}

/// Session identity reserved by the task owner. Older bound sessions can have
/// an unrelated session ID, whereas allocations use the task-derived ID.
#[derive(Clone, Copy)]
pub(crate) struct TaskSessionBinding<'a> {
    pub(crate) task_id: &'a str,
    pub(crate) session_id: &'a str,
    pub(crate) dir_id: &'a str,
}

#[allow(dead_code)]
// kept: not reachable from the Rust front door yet; wiring lands with the remaining no-node batches
pub(crate) struct TaskSessionRequest<'a> {
    pub(crate) binding: TaskSessionBinding<'a>,
    pub(crate) title: &'a str,
    pub(crate) runtime: &'a Value,
    pub(crate) workspace_base_commit: Option<&'a str>,
    pub(crate) workspace_owner_session_id: Option<&'a str>,
    pub(crate) assignee_employee_id: Option<&'a str>,
    pub(crate) assignee_snapshot: Option<&'a Value>,
}

#[allow(dead_code)]
// kept: not reachable from the Rust front door yet; wiring lands with the remaining no-node batches
pub(crate) struct TaskSessionAllocation {
    pub(crate) record: Value,
    /// Git head for a resident checkout. Planned workspaces have no baseline yet.
    pub(crate) baseline: Option<Value>,
    pub(crate) reused: bool,
}

/// Called with a durable TaskStore reservation. Publish task readiness only
/// after this returns the committed session record.
#[allow(dead_code)]
// kept: not reachable from the Rust front door yet; wiring lands with the remaining no-node batches
pub(crate) async fn allocate_task_session(
    app: &App,
    request: TaskSessionRequest<'_>,
) -> Result<TaskSessionAllocation, String> {
    let _directory = app.directory_write.lock().await;
    native::allocate_task_session(app, request).await
}

#[allow(dead_code)]
// kept: not reachable from the Rust front door yet; wiring lands with the remaining no-node batches
pub(crate) async fn bind_task_session(
    app: &App,
    binding: TaskSessionBinding<'_>,
) -> Result<bool, String> {
    let _directory = app.directory_write.lock().await;
    native::change_task_binding(app, binding, true).await
}

/// Preserve the session and its history. Clear the task's scheduler/registry
/// ownership before invoking this operation.
#[allow(dead_code)]
// kept: not reachable from the Rust front door yet; wiring lands with the remaining no-node batches
pub(crate) async fn unbind_task_session(
    app: &App,
    binding: TaskSessionBinding<'_>,
) -> Result<bool, String> {
    native::change_task_binding(app, binding, false).await
}

/// Settle old panes and persist the login session under terminal admission.
pub(crate) async fn open_login_terminal(app: &Arc<App>, cli: &str) -> Result<Value, String> {
    let (app, cli) = (app.clone(), cli.to_owned());
    tokio::spawn(async move {
        let _directory = app.directory_write.lock().await;
        let _write = app.session_routes_write.lock().await;
        native::open_login_terminal(&app, &cli).await
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Stop the old terminal and persist its reset. Use restart_terminal when the
/// replacement must start under the same admission lock.
#[allow(dead_code)]
// kept: not reachable from the Rust front door yet; wiring lands with the remaining no-node batches
pub(crate) async fn prepare_terminal_restart(app: &App, id: &str) -> Result<Value, String> {
    native::prepare_terminal_workspace(app, id).await?;
    let _directory = app.directory_write.lock().await;
    let _write = app.session_routes_write.lock().await;
    native::prepare_terminal_restart(app, id).await
}

/// Supply resolved provider overrides in options and keep cwd and the account
/// environment on the TerminalSpec owned by the PTY caller.
pub(crate) fn terminal_command_for_session<'a>(
    record: &'a Value,
    options: TerminalOptions<'a>,
) -> Result<TerminalCommand, String> {
    let command = provider_terminal_command(record, options)?;
    if cfg!(windows) {
        return command.for_windows_pty();
    }
    Ok(command)
}

fn provider_terminal_command<'a>(
    record: &'a Value,
    mut options: TerminalOptions<'a>,
) -> Result<TerminalCommand, String> {
    if let Some(flow) = record["loginFlow"].as_str() {
        return cli_bin::login_terminal_command(flow, options.executable)?
            .ok_or_else(|| native::fail(400, "unknown login terminal"));
    }
    options.cli = record["cli"]
        .as_str()
        .ok_or_else(|| native::fail(400, "terminal CLI is missing"))?;
    options.model = options.model.or_else(|| record["model"].as_str());
    options.effort = options.effort.or_else(|| record["effort"].as_str());
    options.agent = options.agent.or_else(|| record["agent"].as_str());
    options.session_id = options
        .session_id
        .or_else(|| record["cliSessionId"].as_str());
    options.agy_account = options
        .agy_account
        .or_else(|| record["cliAccounts"]["agy"].as_str());
    options.claude_workflow |= record["claudeWorkflow"] == true;
    let builtin = options.cli == "builtin";
    if builtin && !record["providerSelection"].is_null() {
        return Err(native::fail(400, "内置终端请选择固定线路"));
    }
    let mut command = cli_bin::terminal_command(options)?;
    if builtin {
        if let Some(id) = record["provider"]
            .as_str()
            .filter(|id| !matches!(*id, "" | "_default_"))
        {
            command.args.push("--provider".into());
            command.args.push(id.into());
        }
    }
    Ok(command)
}

pub(crate) async fn restart_managed_terminal(app: &Arc<App>, id: &str) -> Result<Value, String> {
    let (app, id) = (app.clone(), id.to_owned());
    tokio::spawn(async move {
        native::prepare_terminal_workspace(&app, &id).await?;
        let _directory = app.directory_write.lock().await;
        let _write = app.session_routes_write.lock().await;
        native::restart_managed_terminal(&app, &id).await
    })
    .await
    .map_err(|error| error.to_string())?
}

pub(crate) async fn attach_or_start_terminal(
    app: &Arc<App>,
    id: &str,
) -> Result<(crate::terminal::TerminalHandle, String), String> {
    let (app, id) = (app.clone(), id.to_owned());
    tokio::spawn(async move {
        let _directory = app.directory_write.lock().await;
        let _write = app.session_routes_write.lock().await;
        native::attach_or_start_terminal(&app, &id).await
    })
    .await
    .map_err(|error| error.to_string())?
}

#[allow(dead_code)]
// kept: not reachable from the Rust front door yet; wiring lands with the remaining no-node batches
pub(crate) async fn restart_terminal<F>(
    app: &Arc<App>,
    id: &str,
    build: impl FnOnce(Value) -> F + Send + 'static,
) -> Result<Value, String>
where
    F: std::future::Future<Output = Result<crate::terminal::TerminalSpec, String>> + Send + 'static,
{
    let (app, id) = (app.clone(), id.to_owned());
    tokio::spawn(async move {
        native::prepare_terminal_workspace(&app, &id).await?;
        let _directory = app.directory_write.lock().await;
        let _write = app.session_routes_write.lock().await;
        native::restart_terminal(&app, &id, build).await
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Run before taking the chat state mutex or admitting a turn.
#[allow(dead_code)]
// kept: not reachable from the Rust front door yet; wiring lands with the remaining no-node batches
pub(crate) async fn restore_session_workspace(app: &Arc<App>, id: &str) -> Result<Value, String> {
    let (app, id) = (app.clone(), id.to_owned());
    tokio::spawn(async move { native::restore_session_workspace(&app, &id).await })
        .await
        .map_err(|error| error.to_string())?
}

/// Commit the workspace prepared by the worktree owner under its restore lease.
/// The caller holds directory_write from checkout validation through this commit.
#[allow(dead_code)]
// kept: not reachable from the Rust front door yet; wiring lands with the remaining no-node batches
pub(crate) async fn commit_workspace_recovery(
    app: &App,
    id: &str,
    expected: &Value,
    restored: &Value,
) -> Result<Value, String> {
    native::commit_workspace_recovery(app, id, expected, restored).await
}

pub(crate) async fn release_agy_account(app: &App, id: &str) -> Result<(), String> {
    release_agy_account_references(app, id).await.map(|_| ())
}

/// The legacy release route also reports how many session records changed.
pub(crate) async fn release_agy_account_references(app: &App, id: &str) -> Result<usize, String> {
    release_cli_account_references(app, "agy", id).await
}

pub(crate) async fn release_cli_account_references(
    app: &App,
    cli: &str,
    id: &str,
) -> Result<usize, String> {
    let _write = app.session_routes_write.lock().await;
    crate::ws_chat_native::lifecycle::release_cli_account_references(app, cli, id).await
}

pub(crate) async fn open_codebuddy_login_terminal(
    app: &App,
    label: &str,
    login_env: Option<Value>,
) -> Result<Value, String> {
    let _write = app.session_routes_write.lock().await;
    native::open_codebuddy_login_terminal(app, label, login_env).await
}

/// 调用方（`provider_sessions::{delete, reassign}`）已经持有 `app.session_routes_write` 锁，
/// 此处不得再次加锁，否则会触发同任务死锁。
pub(crate) async fn patch_provider_session(
    app: &App,
    id: &str,
    row: &Value,
    body: &Value,
    dry_run: bool,
    require_idle: bool,
) -> Result<Value, String> {
    native::patch_provider_session(app, id, row, body, dry_run, require_idle).await
}

/// 调用方（`provider_sessions::delete`）已经持有 `app.session_routes_write` 锁，
/// 此处不得再次加锁，否则会触发同任务死锁。
pub(crate) async fn detach_provider_session(
    app: &App,
    id: &str,
    kind: &str,
    provider_id: &str,
) -> Result<Value, String> {
    native::detach_provider_session(app, id, kind, provider_id).await
}

/// This cluster's own share of Express's automatic `OPTIONS` `Allow` for the
/// front-door union (`super::OPTIONS_SOURCES`): `/api/sessions/:id` contributes
/// `PATCH,DELETE`, the `import` literals `PATCH,POST,DELETE`, and so on.
pub fn options_share(path: &str) -> Option<String> {
    session_routes::options_share(path).map(|(allow, _)| allow.to_string())
}

/// Segment view of `/api/<rest>`, one optional trailing slash removed. Kept in
/// lockstep with `multicc_core::session_routes`.
fn segments(path: &str) -> Option<Vec<&str>> {
    let rest = path.strip_prefix("/api/")?;
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    if rest.is_empty() {
        return None;
    }
    let parts: Vec<&str> = rest.split('/').collect();
    if parts.iter().any(|part| part.is_empty()) {
        return None;
    }
    Some(parts)
}

fn part<'a>(parts: &[&'a str], index: usize) -> &'a str {
    parts.get(index).copied().unwrap_or("")
}

/// `decodeURIComponent` for one parameter; `None` is Express's 400.
fn decoded(ctx: &RequestCtx, raw: &str) -> Result<String, Response<Body>> {
    super::download::decode_uri_component(raw)
        .ok_or_else(|| express::error(ctx, 400, "Failed to decode param"))
}

/// `req.query` for the scalar keys this cluster reads. A repeated or nested key
/// (`QueryParam::Other`) is only ever compared against a string in the retired
/// handlers, for which `undefined` and an array/object are indistinguishable on
/// every branch this cluster takes, so it is omitted.
fn query_json(ctx: &RequestCtx) -> Value {
    let mut object = Map::new();
    for name in QUERY_KEYS {
        if let QueryParam::Text(text) = query_param(&ctx.original_url, name) {
            object.insert((*name).to_string(), Value::String(text));
        }
    }
    Value::Object(object)
}

/// The `:id` (or directory `:id`) segment index that the guard mount observes.
/// Every `/api/sessions/…` shape is under it; `/api/directories/…` is not.
fn guard_index(parts: &[&str]) -> Option<usize> {
    if parts.len() >= 2 && part(parts, 0).eq_ignore_ascii_case("sessions") {
        Some(1)
    } else {
        None
    }
}

pub async fn handle(
    app: &Arc<App>,
    route: Route,
    ctx: &RequestCtx,
    body: &Value,
) -> Response<Body> {
    // Directory cascade already holds directory_write when it enters the
    // session writer. Take the locks in that order for standalone mutations.
    let _directory = if matches!(
        route,
        Route::DirectorySessionCreatePost
            | Route::ImportPost
            | Route::VendorLoginPost
            | Route::ForkPost
            | Route::RelocatePost
            | Route::SessionDelete
    ) {
        Some(app.directory_write.lock().await)
    } else {
        None
    };
    // The native terminal replacement keeps both locks in its own task.
    let _serialized = if route.is_write() && route != Route::RestartPost {
        Some(app.session_routes_write.lock().await)
    } else {
        None
    };
    answer(app, ctx, route, body).await
}

async fn answer(app: &Arc<App>, ctx: &RequestCtx, route: Route, body: &Value) -> Response<Body> {
    let parts = segments(&ctx.path).unwrap_or_default();

    if let Route::Options {
        allow,
        guard_segment,
    } = route
    {
        if let Some(index) = guard_segment {
            if let Err(response) =
                guard_public_path_native(app, ctx, part(&parts, index), false).await
            {
                return response;
            }
        }
        return super::options(ctx, allow);
    }

    let id = if let Some(index) = guard_index(&parts) {
        match guard_public_path_native(app, ctx, part(&parts, index), false).await {
            Ok(id) => Some(id),
            Err(response) => return response,
        }
    } else if part(&parts, 0).eq_ignore_ascii_case("directories") {
        match decoded(ctx, part(&parts, 1)) {
            Ok(value) => Some(value),
            Err(response) => return response,
        }
    } else {
        None
    };
    if matches!(route, Route::RoleWorkersPut) {
        if let Err(response) = decoded(ctx, part(&parts, 3)) {
            return response;
        }
    }

    let query = query_json(ctx);
    match native::handle(app, route, ctx, id.as_deref().unwrap_or(""), body, &query).await {
        Some(response) => response,
        None => express::error(ctx, 500, "session route has no native handler"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claim_delegates_to_the_kernel() {
        assert_eq!(
            claim(&Method::GET, "/api/sessions/s1/memory"),
            Some(Route::MemoryGet)
        );
        assert_eq!(
            claim(&Method::PATCH, "/api/sessions/s1"),
            Some(Route::SessionPatch)
        );
        assert_eq!(claim(&Method::GET, "/api/sessions/s1"), None);
        assert_eq!(
            claim(&Method::POST, "/api/directories/d1/sessions"),
            Some(Route::DirectorySessionCreatePost)
        );
    }

    #[test]
    fn guard_index_only_covers_the_sessions_prefix() {
        assert_eq!(guard_index(&["sessions", "s1", "memory"]), Some(1));
        assert_eq!(guard_index(&["directories", "d1", "sessions"]), None);
        assert_eq!(guard_index(&["sessions"]), None);
    }
}
