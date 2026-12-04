//! Artifact publication and serving. Each public URL grants access within one
//! artifact directory, with the primary data root checked before the legacy root.

use std::{
    io,
    path::{Component, Path, PathBuf},
    sync::Arc,
};

use axum::body::Body;
use axum::http::{HeaderMap, Method, Response, Uri};
use multicc_core::artifact_cleanup::files::{self, ArtifactFile, Entry};
use multicc_core::auth_runtime::Snapshot;
use multicc_core::http_gate::{self, is_private_network_address, query_param, QueryParam};
use multicc_core::http_send::{self, Header, SendPlan};
use multicc_core::static_web::{self, PathPlan};

use super::download;
use super::express::{self, RequestCtx};
use super::App;
use serde_json::json;

/// Resolution carried to the handler so a file stays scoped to the directory
/// opened during the claim.
#[derive(Clone)]
pub enum Resolved {
    File {
        file: Arc<ArtifactFile>,
        name: String,
    },
    Directory {
        location: String,
    },
    Failed {
        code: &'static str,
        detail: String,
    },
    Denied,
}

/// `index: 'index.html'`, the only index the retired mount registered.
const INDEX: &str = "index.html";

/// Express mounted the router at `/artifacts` case-insensitively; the matched
/// prefix is stripped before `serve-static` sees the path, and a bare
/// `/artifacts` left `req.url` as `/`.
fn strip_prefix(path: &str) -> Option<&str> {
    const PREFIX: &str = "/artifacts";
    let (head, rest) = path.split_at_checked(PREFIX.len())?;
    if !head.eq_ignore_ascii_case(PREFIX) {
        return None;
    }
    if rest.is_empty() {
        return Some("/");
    }
    rest.starts_with('/').then_some(rest)
}

/// The two roots in mount order, deduplicated like `servedRoots()`'s `Set`.
pub(super) fn served_roots(app: &App) -> Vec<PathBuf> {
    let primary = app.data_root.join("artifacts");
    let legacy = app.home_dir.join(".multicc").join("artifacts");
    if primary == legacy {
        vec![primary]
    } else {
        vec![primary, legacy]
    }
}

/// `qs`'s lenient percent decoding for a query key or value: `+` is a space,
/// valid `%xx` sequences decode, malformed ones stay literal.
fn query_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'+' {
            out.push(b' ');
            index += 1;
        } else if byte == b'%' && index + 2 < bytes.len() {
            let hex = |b: u8| (b as char).to_digit(16);
            match (hex(bytes[index + 1]), hex(bytes[index + 2])) {
                (Some(high), Some(low)) => {
                    out.push((high * 16 + low) as u8);
                    index += 3;
                }
                _ => {
                    out.push(byte);
                    index += 1;
                }
            }
        } else {
            out.push(byte);
            index += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Express's `req.query` for the two keys the headers middleware read: the
/// attachment only happens when the parsed value is exactly the string `1`,
/// so a repeated key — an array to `qs`, never `=== '1'` — does not count,
/// and neither does a bracketed key (`download[]=1` parses to an array too).
fn download_requested(query: &str) -> bool {
    let values = |wanted: &str| -> Vec<String> {
        let mut found = Vec::new();
        for pair in query.split('&') {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            if query_decode(key) == wanted {
                found.push(query_decode(value));
            }
        }
        found
    };
    values("download") == ["1"] || values("dl") == ["1"]
}

/// `path.basename(req.path)` inside the retired mount: the request path minus
/// the prefix, still percent-encoded, with trailing slashes ignored and an
/// empty result mapped to `download`. The middleware then removed the
/// header-hostile characters (`"`, CR, LF).
fn download_basename(stripped: &str) -> String {
    let trimmed = stripped.trim_end_matches('/');
    let base = trimmed.rsplit('/').next().unwrap_or("");
    let base = if base.is_empty() { "download" } else { base };
    base.chars()
        .filter(|c| !matches!(c, '"' | '\r' | '\n'))
        .collect()
}

/// The `attachment; filename="..."` value the headers middleware would have
/// stamped on this request, or `None` when neither query flag is `1`.
fn download_disposition(ctx: &RequestCtx) -> Option<String> {
    let query = ctx
        .original_url
        .split_once('?')
        .map(|(_, query)| query)
        .unwrap_or("");
    if !download_requested(query) {
        return None;
    }
    let stripped = strip_prefix(&ctx.path).unwrap_or("/");
    Some(format!(
        "attachment; filename=\"{}\"",
        download_basename(stripped)
    ))
}

pub fn is_publish(method: &Method, path: &str) -> bool {
    *method == Method::POST && path == "/api/artifacts"
}

/// The mounted serving routes still precede generic static handling.
pub fn claim(app: &App, method: &Method, uri: &Uri, headers: &HeaderMap) -> Option<Resolved> {
    if !matches!(*method, Method::GET | Method::HEAD) || headers.contains_key("upgrade") {
        return None;
    }
    let stripped = strip_prefix(uri.path())?;
    let original = uri.path_and_query()?.as_str();
    let decoded = static_web::decode_uri_component(stripped);
    if decoded
        .as_ref()
        .is_some_and(|path| path.split(['/', '\\']).any(|part| part == ".."))
    {
        return Some(Resolved::Denied);
    }
    let (relative, index) = match static_web::path_plan(stripped) {
        PathPlan::Index { directory } => (directory, true),
        PathPlan::File { relative } => (relative, false),
        PathPlan::Fallthrough { .. } => return (!app.node_enabled).then_some(Resolved::Denied),
    };
    if relative
        .split(['/', '\\'])
        .any(|part| part.starts_with('.'))
    {
        return (!app.node_enabled).then_some(Resolved::Denied);
    }
    let roots = served_roots(app);
    let location = static_web::directory_location(original);
    resolve(&roots, &relative, index, location)
}

pub async fn claim_async(
    app: Arc<App>,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
) -> Option<Resolved> {
    if !is_read(method, uri, headers) {
        return None;
    }
    let (method, uri) = (method.clone(), uri.clone());
    match tokio::task::spawn_blocking(move || claim(&app, &method, &uri, &HeaderMap::new())).await {
        Ok(result) => result,
        Err(error) => Some(Resolved::Failed {
            code: "EIO",
            detail: error.to_string(),
        }),
    }
}

/// Checked after the public web root has declined a request in standalone mode.
pub fn is_read(method: &Method, uri: &Uri, headers: &HeaderMap) -> bool {
    matches!(*method, Method::GET | Method::HEAD)
        && !headers.contains_key("upgrade")
        && strip_prefix(uri.path()).is_some()
}

fn resolve(roots: &[PathBuf], relative: &str, index: bool, location: String) -> Option<Resolved> {
    let (id, rest) = relative.split_once('/').unwrap_or((relative, ""));
    let mut components = Path::new(id).components();
    if !matches!(components.next(), Some(Component::Normal(_))) || components.next().is_some() {
        return None;
    }
    let name = if index {
        if rest.is_empty() {
            INDEX.to_owned()
        } else {
            format!("{rest}/{INDEX}")
        }
    } else {
        rest.to_owned()
    };
    for root in roots {
        match files::lookup(root, id, &name) {
            Ok(Entry::File(file)) => {
                return Some(Resolved::File {
                    file: Arc::new(file),
                    name,
                })
            }
            Ok(Entry::Directory) if !index => return Some(Resolved::Directory { location }),
            Ok(Entry::Directory) => continue,
            Err(error) => {
                let (status, code) = download::fs_error(&error);
                if error.raw_os_error().is_none() && error.kind() == io::ErrorKind::PermissionDenied
                    || error.raw_os_error() == Some(symlink_loop_error())
                {
                    return Some(Resolved::Denied);
                }
                if status != 404 {
                    return Some(Resolved::Failed {
                        code,
                        detail: error.to_string(),
                    });
                }
            }
        }
    }
    None
}

#[cfg(unix)]
fn symlink_loop_error() -> i32 {
    libc::ELOOP
}
#[cfg(not(unix))]
fn symlink_loop_error() -> i32 {
    -1
}

pub async fn publish(
    app: &App,
    ctx: &RequestCtx,
    peer: &str,
    snapshot: &Snapshot,
    body: Body,
) -> Response<Body> {
    if let Some(refusal) = app.gate(ctx, peer, snapshot).await {
        return refusal;
    }
    if !multicc_core::service_routes::same_origin_host(
        ctx.headers.get("origin"),
        ctx.headers.get("host"),
    ) {
        return express::json(ctx, 403, &json!({"error": "origin_mismatch"}), &[]);
    }
    let name = match query_param(&ctx.original_url, "name") {
        QueryParam::Text(name)
            if !name.is_empty()
                && name.len() <= 200
                && !name.starts_with('.')
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte)) =>
        {
            name
        }
        _ => return express::json(ctx, 400, &json!({"error": "invalid_artifact_name"}), &[]),
    };
    let Some(slot) = super::file_transfer::Admission::acquire() else {
        return express::json(ctx, 429, &json!({"error": "artifact_upload_busy"}), &[]);
    };
    let bytes = match super::file_transfer::collect_complete(ctx, body, 25 * 1024 * 1024).await {
        Ok(bytes) => bytes,
        Err(error) => return express::error(ctx, error.status, error.reason),
    };
    let snapshot = match app.auth.snapshot().await {
        Ok(snapshot) => snapshot,
        Err(_) => return express::error(ctx, 503, "authentication runtime unavailable"),
    };
    if snapshot.shutting_down {
        return express::json(
            ctx,
            503,
            &http_gate::error_dto(
                "SERVER_SHUTTING_DOWN",
                "server is shutting down",
                &[],
                &ctx.ids,
            ),
            &[("Retry-After", "1")],
        );
    }
    if let Some(refusal) = app.gate(ctx, peer, &snapshot).await {
        return refusal;
    }
    let root = app.data_root.join("artifacts");
    let result = tokio::task::spawn_blocking(move || {
        let _slot = slot;
        for _ in 0..3 {
            let mut entropy = [0u8; 16];
            getrandom::fill(&mut entropy).map_err(|error| io::Error::other(error.to_string()))?;
            let id: String = entropy.iter().map(|byte| format!("{byte:02x}")).collect();
            match files::publish(&root, &id, &name, &bytes) {
                Ok(()) => {
                    let path = root.join(&id).join(&name);
                    let url = format!("/artifacts/{id}/{name}");
                    return Ok(json!({"id": id, "name": name, "path": path, "url": url}));
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::from(io::ErrorKind::AlreadyExists))
    })
    .await;
    match result {
        Ok(Ok(value)) => express::json(ctx, 201, &value, &[("Cache-Control", "no-store")]),
        Ok(Err(error)) => express::error(ctx, 500, &error.to_string()),
        Err(error) => express::error(ctx, 500, &error.to_string()),
    }
}

/// The two headers the retired mount's `setHeaders` stamped on every served
/// file, plus the conditional attachment disposition.
fn preset(disposition: Option<&str>) -> Vec<Header> {
    let mut preset = vec![
        Header::new("Cache-Control", "no-store, must-revalidate"),
        Header::new("X-Content-Type-Options", "nosniff"),
    ];
    if let Some(value) = disposition {
        preset.push(Header::new("Content-Disposition", value));
    }
    preset
}

/// `express.static(root, options)` for a resolved file.
async fn serve_file(
    ctx: &RequestCtx,
    file: Arc<ArtifactFile>,
    name: &str,
    disposition: Option<&str>,
) -> Response<Body> {
    let header = |name: &str| ctx.headers.get(name).map(str::to_string);
    let plan = http_send::plan_with_preset(
        name,
        &file.stat,
        ctx.method.as_str(),
        &header,
        &preset(disposition),
    );
    if let SendPlan::File {
        head_only: false,
        ref headers,
        ..
    } = plan
    {
        match tokio::task::spawn_blocking(move || file.open()).await {
            Ok(Ok(opened)) => {
                return download::write_open_plan(ctx, tokio::fs::File::from_std(opened), plan)
                    .await;
            }
            Ok(Err(error)) => {
                let (status, code) = download::fs_error(&error);
                if status == 404
                    || (error.raw_os_error().is_none()
                        && error.kind() == io::ErrorKind::PermissionDenied)
                {
                    return express::not_found(ctx);
                }
                return download::error_after_send(
                    ctx,
                    status,
                    Some(code),
                    headers,
                    &error.to_string(),
                );
            }
            Err(error) => return express::error(ctx, 500, &error.to_string()),
        }
    }
    if matches!(&plan, SendPlan::Error { status: 404, .. }) {
        return express::not_found(ctx);
    }
    download::write_plan(ctx, name, plan).await
}

/// The 301 `serve-static` writes for a directory without a trailing slash: a
/// raw-`http` response, not `res.redirect`. The headers middleware ran first,
/// so its attachment disposition rides along when the query asked for it.
fn directory(ctx: &RequestCtx, location: &str, disposition: Option<&str>) -> Response<Body> {
    let body = static_web::directory_document(location);
    let mut builder = express::with_base_headers(Response::builder().status(301), ctx);
    builder = express::header(builder, "Content-Type", "text/html; charset=UTF-8");
    builder = express::header(builder, "Content-Length", &body.len().to_string());
    builder = express::header(builder, "Content-Security-Policy", "default-src 'none'");
    builder = express::header(builder, "X-Content-Type-Options", "nosniff");
    if let Some(value) = disposition {
        builder = express::header(builder, "Content-Disposition", value);
    }
    builder = express::header(builder, "Location", location);
    express::log_request(ctx, 301);
    let body = if express::is_head(ctx) {
        Body::empty()
    } else {
        Body::from(body)
    };
    builder.body(body).expect("static response parts")
}

pub async fn handle(
    app: &App,
    ctx: &RequestCtx,
    peer: &str,
    snapshot: &Snapshot,
    resolved: Option<&Resolved>,
) -> Response<Body> {
    // Node's `gate('peer')` runs for every path, public ones included.
    if app.lan_only && !is_private_network_address(peer) {
        return express::json(
            ctx,
            403,
            &http_gate::public_peer_rejected_dto(&ctx.ids),
            &[],
        );
    }
    // The capability `<id>` cannot log in: exactly the shared HTTP-entry
    // exemptions skip the ordinary gate; everything else keeps it. The regex
    // is case-sensitive even though this router's mount point was not.
    let public =
        multicc_core::http_entry::public_path(ctx.method.as_str(), &ctx.path.as_str().into());
    if !public {
        if let Some(refusal) = app.gate(ctx, peer, snapshot).await {
            return refusal;
        }
    }
    let disposition = download_disposition(ctx);
    match resolved {
        Some(Resolved::File { file, name }) => {
            serve_file(ctx, file.clone(), name, disposition.as_deref()).await
        }
        Some(Resolved::Denied) => express::not_found(ctx),
        Some(Resolved::Directory { location }) => directory(ctx, location, disposition.as_deref()),
        Some(Resolved::Failed { code, detail }) => {
            let headers = match disposition {
                Some(value) => vec![Header::new("Content-Disposition", &value)],
                None => Vec::new(),
            };
            download::error_after_send(ctx, 500, Some(code), &headers, detail)
        }
        // `claim` is the only producer and it never claims without one.
        None => express::error(ctx, 500, "artifacts claimed without a resolution"),
    }
}
