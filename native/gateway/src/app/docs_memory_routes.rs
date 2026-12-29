//! Document registry, memory browser and workspace notes HTTP surface.
//!
//! * `src/docs-registry.js` — `GET|POST /api/docs-registry`,
//!   `PATCH|DELETE /api/docs-registry/:id`,
//!   `POST /api/docs-registry/:id/start|stop`,
//!   `GET|HEAD /api/docs-registry/:id/log`
//! * `src/routes/memory-browser.js` — `GET|HEAD /api/memory/graph`,
//!   `GET|HEAD /api/memory/tree`, `GET|HEAD|PUT|DELETE /api/memory/file`
//! * `src/memo/router.js` — `GET|PUT /api/directories/:id/memo`,
//!   `POST /api/directories/:id/memo/send`
//! * `src/notes-store.js` — `GET|HEAD /api/directories/:id/events`

#![allow(clippy::result_large_err)]

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Response};
use multicc_core::docs_memory_routes::{artifact_id_from_url, iso_time, normalize_dir};
use multicc_core::http_gate::{error_dto, query_value};
use multicc_core::js::serde::{js_string, truthy};
use multicc_core::quota_routes::query_json;
use serde_json::{json, Map, Value};

use crate::app::express::{self, RequestCtx};
use crate::app::App;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Route {
    DocsListGet,
    DocsRegisterPost,
    DocsEntryPatch,
    DocsEntryDelete,
    DocsStartPost,
    DocsStopPost,
    DocsLogGet,
    MemGraphGet,
    MemTreeGet,
    MemFileGet,
    MemFilePut,
    MemFileDelete,
    MemoGet,
    MemoPut,
    MemoSendPost,
    NotesEventsGet,
    /// Express's automatic OPTIONS: the union of the methods registered on the
    /// exact path, with `HEAD` after each `GET`, in registration order.
    Options {
        allow: &'static str,
    },
}

#[derive(Clone, Copy)]
enum Seg {
    Lit(&'static str),
    Param,
}
use Seg::{Lit, Param};

struct Layer {
    segs: &'static [Seg],
    method: &'static str,
    kind: Route,
}

/// Registration order of the retired mounts: the notes store, the memo router,
/// the memory browser and finally the docs registry (server.js line order).
static LAYERS: &[Layer] = &[
    Layer {
        segs: &[Lit("directories"), Param, Lit("events")],
        method: "GET",
        kind: Route::NotesEventsGet,
    },
    Layer {
        segs: &[Lit("directories"), Param, Lit("memo")],
        method: "GET",
        kind: Route::MemoGet,
    },
    Layer {
        segs: &[Lit("directories"), Param, Lit("memo")],
        method: "PUT",
        kind: Route::MemoPut,
    },
    Layer {
        segs: &[Lit("directories"), Param, Lit("memo"), Lit("send")],
        method: "POST",
        kind: Route::MemoSendPost,
    },
    Layer {
        segs: &[Lit("memory"), Lit("graph")],
        method: "GET",
        kind: Route::MemGraphGet,
    },
    Layer {
        segs: &[Lit("memory"), Lit("tree")],
        method: "GET",
        kind: Route::MemTreeGet,
    },
    Layer {
        segs: &[Lit("memory"), Lit("file")],
        method: "GET",
        kind: Route::MemFileGet,
    },
    Layer {
        segs: &[Lit("memory"), Lit("file")],
        method: "PUT",
        kind: Route::MemFilePut,
    },
    Layer {
        segs: &[Lit("memory"), Lit("file")],
        method: "DELETE",
        kind: Route::MemFileDelete,
    },
    Layer {
        segs: &[Lit("docs-registry")],
        method: "GET",
        kind: Route::DocsListGet,
    },
    Layer {
        segs: &[Lit("docs-registry")],
        method: "POST",
        kind: Route::DocsRegisterPost,
    },
    Layer {
        segs: &[Lit("docs-registry"), Param],
        method: "PATCH",
        kind: Route::DocsEntryPatch,
    },
    Layer {
        segs: &[Lit("docs-registry"), Param],
        method: "DELETE",
        kind: Route::DocsEntryDelete,
    },
    Layer {
        segs: &[Lit("docs-registry"), Param, Lit("start")],
        method: "POST",
        kind: Route::DocsStartPost,
    },
    Layer {
        segs: &[Lit("docs-registry"), Param, Lit("stop")],
        method: "POST",
        kind: Route::DocsStopPost,
    },
    Layer {
        segs: &[Lit("docs-registry"), Param, Lit("log")],
        method: "GET",
        kind: Route::DocsLogGet,
    },
];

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

fn layer_matches(segs: &[Seg], parts: &[&str]) -> bool {
    segs.len() == parts.len()
        && segs.iter().zip(parts).all(|(seg, part)| match seg {
            Seg::Lit(name) => part.eq_ignore_ascii_case(name),
            Seg::Param => !part.is_empty(),
        })
}

pub fn claim(method: &Method, path: &str) -> Option<Route> {
    let parts = segments(path)?;
    if method.as_str() == "OPTIONS" {
        let allow = allow_for(&parts)?;
        return Some(Route::Options { allow });
    }
    let wanted = if method.as_str() == "HEAD" {
        "GET"
    } else {
        method.as_str()
    };
    LAYERS
        .iter()
        .find(|layer| layer.method == wanted && layer_matches(layer.segs, &parts))
        .map(|layer| layer.kind)
}

/// Express's automatic OPTIONS body and `Allow` header for this path.
/// This cluster's own share of Express's automatic `OPTIONS` `Allow` for the
/// front-door union across clusters (`super::OPTIONS_SOURCES`).
pub fn options_share(path: &str) -> Option<String> {
    let parts = segments(path)?;
    allow_for(&parts).map(str::to_string)
}

fn allow_for(parts: &[&str]) -> Option<&'static str> {
    let mut methods: Vec<&'static str> = Vec::new();
    let mut matched = false;
    for layer in LAYERS {
        if !layer_matches(layer.segs, parts) {
            continue;
        }
        matched = true;
        if !methods.contains(&layer.method) {
            methods.push(layer.method);
        }
        if layer.method == "GET" && !methods.contains(&"HEAD") {
            methods.push("HEAD");
        }
    }
    if !matched {
        return None;
    }
    // The registered unions are static; spelling them out keeps the header a
    // plain &'static str for `super::options`.
    Some(match methods.join(",").as_str() {
        "GET,HEAD" => "GET,HEAD",
        "GET,HEAD,POST" => "GET,HEAD,POST",
        "GET,HEAD,PUT" => "GET,HEAD,PUT",
        "GET,HEAD,PUT,DELETE" => "GET,HEAD,PUT,DELETE",
        "PATCH,DELETE" => "PATCH,DELETE",
        "POST" => "POST",
        _ => "GET,HEAD",
    })
}

fn part<'a>(parts: &[&'a str], index: usize) -> &'a str {
    parts.get(index).copied().unwrap_or("")
}

fn param(ctx: &RequestCtx, raw: &str) -> Result<String, Response<Body>> {
    super::download::decode_uri_component(raw)
        .ok_or_else(|| express::error(ctx, 400, "Failed to decode param"))
}

/// `req.body || {}` for the retired handlers (`req.body` is already parsed).
fn request_value(body: &Value) -> Value {
    match body {
        Value::Object(_) | Value::Array(_) => body.clone(),
        _ => Value::Object(Map::new()),
    }
}

/// `req.query[name]` as the JSON value Express would expose.
fn q_json(ctx: &RequestCtx, name: &str) -> Option<Value> {
    query_json(&query_value(&ctx.original_url, name))
}

mod memory;
pub(crate) mod notes;
mod registry;

pub(crate) fn load_docs_registry(root: &std::path::Path) -> Result<Vec<Value>, String> {
    registry::load(root)
}

pub(crate) fn load_docs_registry_arc(
    root: &std::path::Path,
) -> Result<std::sync::Arc<Vec<Value>>, String> {
    registry::load_arc(root)
}

type Reply = Result<(u16, Value), ReplyError>;

#[derive(Debug)]
struct ReplyError {
    status: u16,
    value: Value,
    code: Option<&'static str>,
}

impl ReplyError {
    fn new(status: u16, error: impl Into<String>) -> Self {
        Self {
            status,
            value: json!({"error":error.into()}),
            code: None,
        }
    }

    fn storage(error: impl std::fmt::Display) -> Self {
        Self::new(500, error.to_string())
    }

    fn memo(status: u16, code: &'static str, message: &'static str) -> Self {
        let mut error = Self::new(status, message);
        error.code = Some(code);
        error
    }

    fn response(self, ctx: &RequestCtx) -> Response<Body> {
        let value = match self.code {
            Some(code) => error_dto(
                code,
                self.value["error"].as_str().unwrap_or("internal_error"),
                &[],
                &ctx.ids,
            ),
            None => self.value,
        };
        express::json(ctx, self.status, &value, &[])
    }
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn reply(ctx: &RequestCtx, result: Reply) -> Response<Body> {
    match result {
        Ok((status, value)) => express::json(ctx, status, &value, &[]),
        Err(error) => error.response(ctx),
    }
}

pub(crate) async fn run_service_probes(app: Arc<App>) {
    registry::run(app).await;
}

fn artifact_of(entry: &Value) -> Value {
    if let Some(stored) = entry.get("artifactId") {
        if truthy(stored) {
            return stored.clone();
        }
    }
    artifact_id_from_url(entry.get("url").and_then(Value::as_str))
        .map(Value::String)
        .unwrap_or(Value::Null)
}

fn ok(ctx: &RequestCtx, value: Value) -> Response<Body> {
    express::json(ctx, 200, &value, &[])
}

fn current_iso() -> String {
    iso_time(now_ms())
}

fn list_response(ctx: &RequestCtx, views: Vec<Value>) -> Response<Body> {
    let raw = q_json(ctx, "dir");
    match raw {
        None => ok(ctx, Value::Array(views)),
        Some(raw) => match normalize_dir(Some(&raw)) {
            Some(wanted) => ok(
                ctx,
                Value::Array(
                    views
                        .into_iter()
                        .filter(|view| view.get("dir").and_then(Value::as_str) == Some(&wanted))
                        .collect(),
                ),
            ),
            // A scoped request that cannot be normalized answers [] rather
            // than the whole registry.
            None => ok(ctx, Value::Array(Vec::new())),
        },
    }
}

/// `req.query.rel ? String(req.query.rel) : ''`.
fn query_rel(ctx: &RequestCtx) -> String {
    match q_json(ctx, "rel") {
        Some(value) if truthy(&value) => js_string(&value),
        _ => String::new(),
    }
}

pub async fn handle(
    app: &Arc<App>,
    route: Route,
    ctx: &RequestCtx,
    body: &Value,
) -> Response<Body> {
    if let Route::Options { allow } = route {
        return super::options(ctx, allow);
    }
    let parts = segments(&ctx.path).unwrap_or_default();
    let id = match param(ctx, part(&parts, 1)) {
        Ok(id) => id,
        Err(response) => return response,
    };
    let is_registry = parts
        .first()
        .is_some_and(|part| part.eq_ignore_ascii_case("docs-registry"));
    if route == Route::DocsListGet {
        // Keep the on-demand result fresh even when the periodic probe has not
        // seen a newly registered or externally stopped service yet.
        if let Err(error) = registry::refresh(app).await {
            return ReplyError::storage(error).response(ctx);
        }
    }
    if route == Route::DocsStartPost {
        let root = app.data_root.clone();
        let entry_id = id.clone();
        if let Ok(Some((sessions, cwd))) = tokio::task::spawn_blocking(move || {
            registry::worktree_cwd_needing_restore(&root, &entry_id)
        })
        .await
        {
            for session_id in sessions {
                match crate::app::air_routes::native::workspace::restore(app, &session_id).await {
                    Ok(Some(_)) => {
                        eprintln!(
                            "[multicc/docs-registry] auto-thawed worktree {session_id} before starting service {id} ({cwd})"
                        );
                        break;
                    }
                    Ok(None) => {}
                    Err(error) => eprintln!(
                        "[multicc/docs-registry] could not auto-thaw worktree {session_id} for service {id}: {} ({})",
                        error.code, error.message
                    ),
                }
            }
        }
    }
    let rel = query_rel(ctx);
    let dir = q_json(ctx, "dirId").filter(truthy).as_ref().map(js_string);
    let body = request_value(body);
    let worker = app.clone();
    let result = tokio::task::spawn_blocking(move || {
        // The worker owns the guard through commit, including if the HTTP
        // connection is dropped while a start or a file write is in flight.
        let _guard = if matches!(
            route,
            Route::MemGraphGet | Route::MemTreeGet | Route::DocsListGet
        ) {
            None
        } else {
            Some(worker.docs_memory_write.blocking_lock())
        };
        if is_registry {
            let roots = super::artifacts::served_roots(&worker);
            registry::request(&worker, &roots, route, &id, &body)
        } else {
            match route {
                Route::MemoGet | Route::MemoPut | Route::MemoSendPost | Route::NotesEventsGet => {
                    notes::directory(&worker, route, &id, &body)
                }
                _ => memory::browser(&worker, route, &rel, dir.as_deref(), &body),
            }
        }
    })
    .await
    .unwrap_or_else(|error| Err(ReplyError::storage(error)));
    match (route, result) {
        (Route::DocsListGet, Ok((_, Value::Array(views)))) => list_response(ctx, views),
        (Route::DocsStartPost, Ok((status, value))) => {
            let worker = app.clone();
            tokio::spawn(async move {
                if let Err(error) = registry::refresh(&worker).await {
                    eprintln!("[multicc/docs-registry] probe: {error}");
                }
            });
            express::json(ctx, status, &value, &[])
        }
        (Route::DocsLogGet, Ok((_, Value::String(text)))) => express::send(
            ctx,
            200,
            "text/plain; charset=utf-8",
            text.into_bytes(),
            &[],
        ),
        (Route::MemoSendPost, Ok((_, prepared))) => {
            let id = prepared["sessionId"].as_str().unwrap_or_default();
            let text = prepared["text"].as_str().unwrap_or_default();
            match notes::send_memo(app, id, text).await {
                Ok(()) => ok(ctx, json!({"ok":true, "sentTo":id})),
                Err(error) => {
                    eprintln!("[multicc/memo] native turn admission: {error}");
                    ReplyError::memo(500, "internal_error", "internal_error").response(ctx)
                }
            }
        }
        (_, result) => reply(ctx, result),
    }
}

pub(crate) fn owns_session(route: multicc_core::session_routes::Route) -> bool {
    use multicc_core::session_routes::Route::*;
    matches!(
        route,
        MemoryGet | MemoryPut | MemoryDelete | MemoryActionPost
    )
}

pub(crate) async fn handle_session(
    app: &Arc<App>,
    route: multicc_core::session_routes::Route,
    ctx: &RequestCtx,
    id: &str,
    body: &Value,
) -> Response<Body> {
    let app = app.clone();
    let id = id.to_owned();
    let body = request_value(body);
    let result = tokio::task::spawn_blocking(move || {
        let _guard = app.docs_memory_write.blocking_lock();
        let session = app
            .session_records()
            .and_then(|records| records.session(&multicc_core::js::JsString::from(id.as_str())))
            .map_err(ReplyError::storage)?
            .as_ref()
            .map(multicc_core::js::to_serde)
            .filter(|row| row["taskExecutionSlot"] != true)
            .ok_or_else(|| ReplyError::new(404, "session not found"))?;
        memory::session(&app, route, &session, &body)
    })
    .await
    .unwrap_or_else(|error| Err(ReplyError::storage(error)));
    reply(ctx, result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allow(path: &str) -> Option<&'static str> {
        match claim(&Method::OPTIONS, path) {
            Some(Route::Options { allow }) => Some(allow),
            _ => None,
        }
    }

    #[test]
    fn claims_the_sixteen_paths_and_their_automatic_options() {
        let routes = [
            ("GET", "/api/docs-registry", Route::DocsListGet),
            ("POST", "/api/docs-registry", Route::DocsRegisterPost),
            ("PATCH", "/api/docs-registry/d1", Route::DocsEntryPatch),
            ("DELETE", "/api/docs-registry/d1", Route::DocsEntryDelete),
            ("POST", "/api/docs-registry/d1/start", Route::DocsStartPost),
            ("POST", "/api/docs-registry/d1/stop", Route::DocsStopPost),
            ("GET", "/api/docs-registry/d1/log", Route::DocsLogGet),
            ("GET", "/api/memory/graph", Route::MemGraphGet),
            ("GET", "/api/memory/tree", Route::MemTreeGet),
            ("GET", "/api/memory/file", Route::MemFileGet),
            ("PUT", "/api/memory/file", Route::MemFilePut),
            ("DELETE", "/api/memory/file", Route::MemFileDelete),
            ("GET", "/api/directories/d1/memo", Route::MemoGet),
            ("PUT", "/api/directories/d1/memo", Route::MemoPut),
            ("POST", "/api/directories/d1/memo/send", Route::MemoSendPost),
            ("GET", "/api/directories/d1/events", Route::NotesEventsGet),
        ];
        for (method, path, route) in routes {
            let method = Method::from_bytes(method.as_bytes()).unwrap();
            assert_eq!(claim(&method, path), Some(route), "{method} {path}");
        }
        // HEAD is dispatched to the GET branch.
        assert_eq!(
            claim(&Method::HEAD, "/api/memory/file"),
            Some(Route::MemFileGet)
        );
        assert_eq!(
            claim(&Method::HEAD, "/api/docs-registry/d1/log"),
            Some(Route::DocsLogGet)
        );
    }

    #[test]
    fn options_allow_is_the_registration_order_union() {
        assert_eq!(allow("/api/docs-registry"), Some("GET,HEAD,POST"));
        assert_eq!(allow("/api/docs-registry/d1"), Some("PATCH,DELETE"));
        assert_eq!(allow("/api/docs-registry/d1/start"), Some("POST"));
        assert_eq!(allow("/api/docs-registry/d1/stop"), Some("POST"));
        assert_eq!(allow("/api/docs-registry/d1/log"), Some("GET,HEAD"));
        assert_eq!(allow("/api/memory/graph"), Some("GET,HEAD"));
        assert_eq!(allow("/api/memory/tree"), Some("GET,HEAD"));
        assert_eq!(allow("/api/memory/file"), Some("GET,HEAD,PUT,DELETE"));
        assert_eq!(allow("/api/directories/d1/memo"), Some("GET,HEAD,PUT"));
        assert_eq!(allow("/api/directories/d1/memo/send"), Some("POST"));
        assert_eq!(allow("/api/directories/d1/events"), Some("GET,HEAD"));
    }

    #[test]
    fn literal_segments_are_case_insensitive_and_trailing_slash_is_optional() {
        assert_eq!(
            claim(&Method::GET, "/api/Docs-Registry/"),
            Some(Route::DocsListGet)
        );
        assert_eq!(
            claim(&Method::GET, "/api/MEMORY/File"),
            Some(Route::MemFileGet)
        );
        assert_eq!(
            claim(&Method::GET, "/api/docs-registry/d1/log/"),
            Some(Route::DocsLogGet)
        );
        // A parameter is one non-empty segment and nothing else may match.
        assert_eq!(claim(&Method::GET, "/api/docs-registry//log"), None);
        assert_eq!(claim(&Method::GET, "/api/docs-registry/d1/log/x"), None);
        assert_eq!(claim(&Method::GET, "/api/docs-registry/d1"), None);
        assert_eq!(claim(&Method::GET, "/api/memory"), None);
        assert_eq!(claim(&Method::GET, "/api/memory/file/x"), None);
    }

    #[test]
    fn the_directory_claims_do_not_shadow_session_admin_or_voice_gateway() {
        // `/api/directories/:id/sessions|workspace|voice-gateway` stay with the
        // clusters that already own them; only the memo/events shapes land here.
        assert_eq!(claim(&Method::GET, "/api/directories/d1/sessions"), None);
        assert_eq!(claim(&Method::GET, "/api/directories/d1/workspace"), None);
        assert_eq!(
            claim(&Method::GET, "/api/directories/d1/voice-gateway"),
            None
        );
        assert_eq!(
            claim(&Method::GET, "/api/directories/d1/memo"),
            Some(Route::MemoGet)
        );
    }
}
