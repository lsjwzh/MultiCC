//! Standalone binary ZIP handoff routes for `--no-node` mode:
//!
//! * `GET|HEAD /api/sessions/:id/bundle.zip`
//! * `POST     /api/sessions/import-zip`
//!
//! In `--node` mode these two routes are intentionally left unclaimed so they
//! continue to forward straight to the Node child (verified by
//! `tests/session_routes.rs::the_two_binary_bundle_routes_forward_to_node`).
//! In `--no-node` mode the front door claims them through
//! [`claim_standalone`] and serves them directly in Rust using
//! `multicc_core::handoff_zip` (PKZIP Store=0 + Deflate=8 + CRC32) and
//! `native::{export_bundle_full, import_bundle}`.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Request, Response};
use multicc_core::handoff_zip::{create_zip, looks_like_zip, read_zip, ZipInputEntry, ZipOptions};
use multicc_core::http_gate::{self, query_param, QueryParam};
use serde_json::{json, Value};

use super::native;
use super::{part, query_json, segments, Route};
use crate::app::express::{self, RequestCtx};
use crate::app::session_admin::guard_public_path;
use crate::app::App;

/// Maximum raw ZIP upload size accepted by `POST /api/sessions/import-zip`
/// (matches the 160 MB body limit in the retired Express route).
const MAX_ZIP_BODY_BYTES: usize = 160 * 1024 * 1024;

const IMPORT_QUERY_KEYS: &[&str] = &[
    "passphrase",
    "dirId",
    "targetSessionId",
    "envOnly",
    "label",
    "targetProviderId",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StandaloneRoute {
    BundleZipGet,
    ImportZipPost,
}

/// Claim `GET|HEAD /api/sessions/:id/bundle.zip` and
/// `POST /api/sessions/import-zip`. Callers should invoke this only when
/// `!app.node_enabled` so `--node` forwarding behavior stays unchanged.
pub fn claim_standalone(method: &Method, path: &str) -> Option<StandaloneRoute> {
    let parts = segments(path)?;
    if !part(&parts, 0).eq_ignore_ascii_case("sessions") {
        return None;
    }
    match parts.len() {
        2 if part(&parts, 1).eq_ignore_ascii_case("import-zip") && *method == Method::POST => {
            Some(StandaloneRoute::ImportZipPost)
        }
        3 if part(&parts, 2).eq_ignore_ascii_case("bundle.zip")
            && matches!(*method, Method::GET | Method::HEAD) =>
        {
            Some(StandaloneRoute::BundleZipGet)
        }
        _ => None,
    }
}

/// Complete front-door entry point for `forward.rs` when `!app.node_enabled`:
/// enforces the same auth snapshot, shutdown, and peer/login gate as
/// `crate::app::handle`, then runs [`handle_standalone`] with the raw body.
pub async fn handle_standalone_request(
    app: Arc<App>,
    route: StandaloneRoute,
    request: Request<Body>,
    client: SocketAddr,
) -> Response<Body> {
    let (parts, body) = request.into_parts();
    let ctx = RequestCtx::new(&parts);
    let peer = client.ip().to_string();

    if !app.node_enabled && !app.auth.has_local() {
        return Response::builder()
            .status(503)
            .header("Content-Type", "application/json")
            .header("Connection", "close")
            .body(Body::from(concat!(
                r#"{"error":"Authentication state is held by the Node runtime, which this front door was started without (--no-node).","#,
                r#""code":"node_runtime_absent"}"#
            )))
            .expect("static auth absent response");
    }

    let snapshot = match app.auth.snapshot().await {
        Ok(snapshot) => snapshot,
        Err(_) => return express::error(&ctx, 503, "authentication runtime unavailable"),
    };
    if snapshot.shutting_down {
        return express::json(
            &ctx,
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
    if let Some(refusal) = app.gate(&ctx, &peer, &snapshot).await {
        return refusal;
    }

    handle_standalone(&app, route, &ctx, body).await
}

/// Post-gate handler for `app/mod.rs` (runs before `express::json_body` so
/// binary ZIP and multipart payloads are read verbatim).
pub async fn handle_standalone(
    app: &Arc<App>,
    route: StandaloneRoute,
    ctx: &RequestCtx,
    body: Body,
) -> Response<Body> {
    match route {
        StandaloneRoute::BundleZipGet => {
            drop(body);
            handle_export_zip(app, ctx).await
        }
        StandaloneRoute::ImportZipPost => {
            let _directory = app.directory_write.lock().await;
            let _serialized = app.session_routes_write.lock().await;
            handle_import_zip(app, ctx, body).await
        }
    }
}

fn handoff_filename(exported_at: &str) -> String {
    let mut digits = String::with_capacity(16);
    for ch in exported_at.chars() {
        if ch.is_ascii_digit() {
            digits.push(ch);
            if digits.len() == 14 {
                break;
            }
        }
    }
    let stamp = if digits.len() == 14 {
        format!("{}-{}", &digits[..8], &digits[8..14])
    } else {
        "export".to_string()
    };
    format!("multicc-handoff-{stamp}.zip")
}

fn try_create_git_bundle(worktree: &Path, base_branch: &str) -> Option<Vec<u8>> {
    if !worktree.is_dir() || base_branch.is_empty() {
        return None;
    }
    let range = format!("refs/heads/{base_branch}..HEAD");
    let count_out = Command::new("git")
        .current_dir(worktree)
        .args(["rev-list", "--count", &range])
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !count_out.status.success() {
        return None;
    }
    let ahead: usize = String::from_utf8_lossy(&count_out.stdout)
        .trim()
        .parse()
        .unwrap_or(0);
    if ahead == 0 {
        return None;
    }
    let nonce = multicc_core::random_id::random_uuid_v4().ok()?;
    let tmp_path = std::env::temp_dir().join(format!("multicc-handoff-git-{nonce}.bundle"));
    let tmp_str = tmp_path.to_string_lossy().into_owned();
    let created = Command::new("git")
        .current_dir(worktree)
        .args(["bundle", "create", &tmp_str, &range])
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .output()
        .ok();
    let bytes = created
        .filter(|out| out.status.success())
        .and_then(|_| std::fs::read(&tmp_path).ok())
        .filter(|data| !data.is_empty());
    let _ = std::fs::remove_file(&tmp_path);
    bytes
}

async fn handle_export_zip(app: &Arc<App>, ctx: &RequestCtx) -> Response<Body> {
    let parts = segments(&ctx.path).unwrap_or_default();
    let id = match guard_public_path(app, ctx, 0, part(&parts, 1), false).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let query = query_json(ctx);
    let include_git = query["git"].as_str() != Some("0");
    let include_context = query["context"].as_str() != Some("0");
    let scopes: Vec<String> = query["scopes"]
        .as_str()
        .unwrap_or("session")
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();

    let exported = match native::export_bundle_full(app, &id, &query).await {
        Ok(bundle) => bundle,
        Err(error) => {
            let (status, value) = native::error_to_response(Route::BundleExportGet, Err(error));
            return express::json(ctx, status, &value, &[]);
        }
    };

    let filename = handoff_filename(&exported.exported_at);
    let built = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, String> {
        let git_bundle = if include_git {
            match (&exported.worktree_path, exported.base_branch.as_deref()) {
                (Some(wt), Some(base)) => try_create_git_bundle(wt, base),
                _ => None,
            }
        } else {
            None
        };
        let has_git_bundle = git_bundle.is_some();

        let summary = json!({
            "format": "multicc-session-handoff",
            "v": 3,
            "version": 1,
            "createdAt": exported.exported_at,
            "cli": exported.cli,
            "counts": {
                "messages": exported.message_count,
                "memoryFiles": exported.memory_file_count,
                "scopes": scopes,
                "skills": 0,
                "assets": 0,
                "assetBytes": 0,
            },
            "layers": {
                "env": true,
                "context": include_context,
                "code": has_git_bundle,
            },
            "hasGitBundle": has_git_bundle,
            "note": if has_git_bundle {
                Value::Null
            } else {
                Value::String("no unmerged branch commits".into())
            },
        });
        let meta_bytes = serde_json::to_vec_pretty(&summary).map_err(|e| e.to_string())?;
        let bundle_bytes = serde_json::to_vec(&exported.envelope).map_err(|e| e.to_string())?;

        let mut entries = vec![
            ZipInputEntry {
                name: "meta.json".to_string(),
                data: meta_bytes,
                mode: Some(0o100644),
            },
            ZipInputEntry {
                name: "bundle.json".to_string(),
                data: bundle_bytes,
                mode: Some(0o100644),
            },
        ];
        if let Some(git_bytes) = git_bundle {
            entries.push(ZipInputEntry {
                name: "git.bundle".to_string(),
                data: git_bytes,
                mode: Some(0o100644),
            });
        }
        create_zip(&entries, ZipOptions::default())
    })
    .await;

    match built {
        Ok(Ok(zip_bytes)) => {
            let disposition = format!("attachment; filename=\"{filename}\"");
            express::send(
                ctx,
                200,
                "application/zip",
                zip_bytes,
                &[("Content-Disposition", disposition.as_str())],
            )
        }
        Ok(Err(error)) => express::json(
            ctx,
            500,
            &json!({ "error": format!("bundle failed: {error}") }),
            &[],
        ),
        Err(error) => express::json(
            ctx,
            500,
            &json!({ "error": format!("bundle failed: {error}") }),
            &[],
        ),
    }
}

fn multipart_boundary(content_type: &str) -> Option<String> {
    let mut parts = content_type.split(';');
    let essence = parts.next()?.trim().to_ascii_lowercase();
    if essence != "multipart/form-data" {
        return None;
    }
    for param in parts {
        let Some((name, value)) = param.split_once('=') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case("boundary") {
            let trimmed = value.trim().trim_matches('"');
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn find_bytes(haystack: &[u8], needle: &[u8], start: usize) -> Option<usize> {
    if needle.is_empty() || start >= haystack.len() || haystack.len() - start < needle.len() {
        return None;
    }
    haystack[start..]
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|pos| start + pos)
}

fn parse_disposition_param(header: &str, param: &str) -> Option<String> {
    let target = format!("{param}=");
    for segment in header.split(';').skip(1) {
        let trimmed = segment.trim();
        if trimmed.len() > target.len() && trimmed[..target.len()].eq_ignore_ascii_case(&target) {
            let raw = trimmed[target.len()..].trim();
            let unquoted = raw
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or(raw);
            return Some(unquoted.to_string());
        }
    }
    None
}

struct ParsedMultipart {
    zip_bytes: Option<Vec<u8>>,
    fields: HashMap<String, String>,
}

fn parse_multipart(raw: &[u8], boundary: &str) -> ParsedMultipart {
    let delimiter = format!("--{boundary}");
    let delim_bytes = delimiter.as_bytes();
    let mut fields = HashMap::new();
    let mut zip_bytes: Option<Vec<u8>> = None;
    let mut fallback_file: Option<Vec<u8>> = None;

    let Some(mut cursor) = find_bytes(raw, delim_bytes, 0) else {
        return ParsedMultipart { zip_bytes, fields };
    };
    while cursor < raw.len() {
        cursor += delim_bytes.len();
        if raw.get(cursor..cursor + 2) == Some(b"--") {
            break;
        }
        if raw.get(cursor..cursor + 2) == Some(b"\r\n") {
            cursor += 2;
        } else if raw.get(cursor) == Some(&b'\n') {
            cursor += 1;
        }
        let next_delim = find_bytes(raw, delim_bytes, cursor);
        let part_end = match next_delim {
            Some(pos) => {
                if pos >= 2 && &raw[pos - 2..pos] == b"\r\n" {
                    pos - 2
                } else if pos >= 1 && raw[pos - 1] == b'\n' {
                    pos - 1
                } else {
                    pos
                }
            }
            None => raw.len(),
        };
        if cursor < part_end {
            let part = &raw[cursor..part_end];
            let (header_bytes, body_bytes) = if let Some(split) = find_bytes(part, b"\r\n\r\n", 0) {
                (&part[..split], &part[split + 4..])
            } else if let Some(split) = find_bytes(part, b"\n\n", 0) {
                (&part[..split], &part[split + 2..])
            } else {
                (&[][..], part)
            };
            let header_text = String::from_utf8_lossy(header_bytes);
            let mut field_name = None;
            let mut has_filename = false;
            for line in header_text.lines() {
                if let Some((k, v)) = line.split_once(':') {
                    if k.trim().eq_ignore_ascii_case("content-disposition") {
                        field_name = parse_disposition_param(v, "name");
                        has_filename = parse_disposition_param(v, "filename").is_some();
                    }
                }
            }
            let is_zip_field = looks_like_zip(body_bytes);
            if is_zip_field && zip_bytes.is_none() {
                zip_bytes = Some(body_bytes.to_vec());
            } else if has_filename
                || field_name.as_deref().is_some_and(|n| {
                    matches!(
                        n.to_ascii_lowercase().as_str(),
                        "file" | "bundle" | "zip" | "archive"
                    )
                })
            {
                if fallback_file.is_none() {
                    fallback_file = Some(body_bytes.to_vec());
                }
            } else if let Some(name) = field_name {
                fields.insert(name, String::from_utf8_lossy(body_bytes).into_owned());
            }
        }
        match next_delim {
            Some(pos) => cursor = pos,
            None => break,
        }
    }

    if zip_bytes.is_none() {
        zip_bytes = fallback_file;
    }
    ParsedMultipart { zip_bytes, fields }
}

async fn handle_import_zip(app: &Arc<App>, ctx: &RequestCtx, body: Body) -> Response<Body> {
    let raw = match express::collect(body, MAX_ZIP_BODY_BYTES).await {
        Ok(bytes) => bytes,
        Err(error) => return express::error(ctx, error.status, error.reason),
    };

    let mut form_fields: HashMap<String, String> = HashMap::new();
    let zip_bytes = match ctx.headers.get("content-type").and_then(multipart_boundary) {
        Some(boundary) => {
            let parsed = parse_multipart(&raw, &boundary);
            form_fields = parsed.fields;
            parsed.zip_bytes.unwrap_or_default()
        }
        None => raw,
    };

    if zip_bytes.is_empty() || !looks_like_zip(&zip_bytes) {
        return express::json(
            ctx,
            400,
            &json!({
                "error": "body is not a zip bundle (POST the bundle.zip bytes with Content-Type: application/zip)"
            }),
            &[],
        );
    }

    let extracted = tokio::task::spawn_blocking(move || -> Result<Value, String> {
        let entries = read_zip(&zip_bytes, ZipOptions::default())?;
        let manifest_entry = entries
            .iter()
            .find(|entry| entry.name == "bundle.json")
            .or_else(|| entries.iter().find(|entry| entry.name == "manifest.json"))
            .ok_or_else(|| "bundle.json entry missing from zip archive".to_string())?;
        let parsed: Value = serde_json::from_slice(&manifest_entry.data)
            .map_err(|_| "invalid JSON in bundle.json".to_string())?;
        if !parsed.is_object() {
            return Err("bundle.json must contain a JSON object".to_string());
        }
        Ok(parsed)
    })
    .await;

    let mut merged = match extracted {
        Ok(Ok(Value::Object(map))) => map,
        Ok(Ok(_)) => {
            return express::json(
                ctx,
                400,
                &json!({ "error": "invalid zip bundle: bundle.json must be a JSON object" }),
                &[],
            );
        }
        Ok(Err(error)) => {
            return express::json(
                ctx,
                400,
                &json!({ "error": format!("invalid zip bundle: {error}") }),
                &[],
            );
        }
        Err(error) => {
            return express::json(
                ctx,
                500,
                &json!({ "error": format!("zip decode failed: {error}") }),
                &[],
            );
        }
    };

    // Merge multipart text fields first, then query string parameters (query
    // string parameters take precedence, matching chat-handoff.js / Dart).
    for key in IMPORT_QUERY_KEYS {
        if let Some(value) = form_fields.get(*key) {
            if !value.is_empty() {
                merged.insert((*key).to_string(), Value::String(value.clone()));
            }
        }
        if let QueryParam::Text(text) = query_param(&ctx.original_url, key) {
            merged.insert((*key).to_string(), Value::String(text));
        }
    }

    let result = native::import_bundle(app, &Value::Object(merged)).await;
    let (status, value) = native::error_to_response(Route::ImportPost, result);
    express::json(ctx, status, &value, &[])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claim_standalone_matches_bundle_zip_and_import_zip() {
        assert_eq!(
            claim_standalone(&Method::GET, "/api/sessions/s1/bundle.zip"),
            Some(StandaloneRoute::BundleZipGet)
        );
        assert_eq!(
            claim_standalone(&Method::HEAD, "/api/Sessions/s1/Bundle.ZIP/"),
            Some(StandaloneRoute::BundleZipGet)
        );
        assert_eq!(
            claim_standalone(&Method::POST, "/api/sessions/s1/bundle.zip"),
            None
        );
        assert_eq!(
            claim_standalone(&Method::POST, "/api/sessions/import-zip"),
            Some(StandaloneRoute::ImportZipPost)
        );
        assert_eq!(
            claim_standalone(&Method::POST, "/api/Sessions/Import-Zip/"),
            Some(StandaloneRoute::ImportZipPost)
        );
        assert_eq!(
            claim_standalone(&Method::GET, "/api/sessions/import-zip"),
            None
        );
        assert_eq!(
            claim_standalone(&Method::GET, "/api/sessions/s1/bundle"),
            None
        );
    }

    #[test]
    fn handoff_filename_uses_safe_timestamp_shape() {
        assert_eq!(
            handoff_filename("2026-12-06T04:10:47.123Z"),
            "multicc-handoff-20261206-041047.zip"
        );
        assert_eq!(handoff_filename(""), "multicc-handoff-export.zip");
    }

    #[test]
    fn multipart_parser_extracts_zip_and_fields() {
        let zip = create_zip(
            &[ZipInputEntry {
                name: "bundle.json".into(),
                data: br#"{"salt":"a","iv":"b","ct":"c","tag":"d"}"#.to_vec(),
                mode: Some(0o100644),
            }],
            ZipOptions::default(),
        )
        .expect("create zip");
        let boundary = "----WebKitFormBoundary1234";
        let mut body = Vec::new();
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"passphrase\"\r\n\r\nsecret123\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"handoff.zip\"\r\nContent-Type: application/zip\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(&zip);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

        assert_eq!(
            multipart_boundary(&format!("multipart/form-data; boundary={boundary}")).as_deref(),
            Some(boundary)
        );
        let parsed = parse_multipart(&body, boundary);
        assert_eq!(
            parsed.fields.get("passphrase").map(String::as_str),
            Some("secret123")
        );
        assert_eq!(parsed.zip_bytes.as_deref(), Some(zip.as_slice()));
    }
}
