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
//! `multicc_core::handoff_zip` (PKZIP Store=0 + Deflate=8 + CRC32),
//! `multicc_core::handoff_env` (multi-scope memory waterfall, skills, assets,
//! `HANDOFF.md`), and `native::{export_bundle_full, import_bundle_with_zip}`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{atomic::AtomicU64, Arc};

use axum::body::Body;
use axum::http::{Method, Request, Response};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use multicc_core::handoff_env;
use multicc_core::handoff_zip::{
    assert_safe_entry_name, create_zip, looks_like_zip, read_zip, ZipInputEntry, ZipOptions,
};
use multicc_core::http_gate::{self, query_param, QueryParam};
use multicc_core::skills::{self, BundledSkills};
use serde_json::{json, Map, Value};

use super::native;
use super::{part, query_json, segments, Route};
use crate::app::express::{self, RequestCtx};
use crate::app::session_admin::guard_public_path;
use crate::app::App;

/// Maximum raw ZIP upload size accepted by `POST /api/sessions/import-zip`
/// (matches the 160 MB body limit in the retired Express route).
const MAX_ZIP_BODY_BYTES: usize = 160 * 1024 * 1024;
const MAX_GIT_BUNDLE_BYTES: usize = 100 * 1024 * 1024;
const PROJECT_DOC_FILES: &[&str] = &["CLAUDE.md", "AGENTS.md"];
const PROJECT_DOC_CAP: u64 = 256 * 1024;

const SUPPORTED_SCOPES: &[&str] = &["session", "shared", "project", "task", "cli", "machine"];
const DEFAULT_SCOPES: &[&str] = &["session", "shared", "task", "cli", "machine"];

const SOURCE_TASK_STAMP_FIELDS: &[&str] = &[
    "taskId",
    "taskName",
    "taskShortCode",
    "taskStart",
    "taskSource",
    "taskText",
    "auxRunId",
];

const IMPORT_QUERY_KEYS: &[&str] = &[
    "passphrase",
    "dirId",
    "targetSessionId",
    "envOnly",
    "label",
    "targetProviderId",
];

static ASSET_COUNTER: AtomicU64 = AtomicU64::new(0);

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

// ── Shared Handoff Export / Import Helpers ──────────────────────────────────

pub(super) struct ExportOptions {
    pub(super) scopes: Vec<String>,
    pub(super) skills_mode: String,
    pub(super) explicit_skills: Vec<String>,
    pub(super) include_git: bool,
    pub(super) include_context: bool,
}

pub(super) fn parse_export_options(query: &Value) -> ExportOptions {
    let scopes: Vec<String> = match query.get("scopes").and_then(Value::as_str) {
        Some(raw) if !raw.trim().is_empty() => {
            let parsed: Vec<String> = raw
                .split(',')
                .map(str::trim)
                .filter(|s| SUPPORTED_SCOPES.contains(s))
                .map(str::to_owned)
                .collect();
            if parsed.is_empty() {
                vec!["session".to_owned()]
            } else {
                parsed
            }
        }
        _ => DEFAULT_SCOPES.iter().map(|s| (*s).to_owned()).collect(),
    };
    let explicit_skills: Vec<String> = query
        .get("skills")
        .and_then(Value::as_str)
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    let skills_mode = query
        .get("skillsMode")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .unwrap_or_else(|| {
            if explicit_skills.is_empty() {
                "auto".to_owned()
            } else {
                "explicit".to_owned()
            }
        });
    ExportOptions {
        scopes,
        skills_mode,
        explicit_skills,
        include_git: query["git"].as_str() != Some("0"),
        include_context: query["context"].as_str() != Some("0"),
    }
}

pub(super) fn is_safe_segment(value: &str) -> bool {
    let trimmed = value.trim();
    !trimmed.is_empty()
        && trimmed != "."
        && trimmed != ".."
        && !trimmed.contains(['/', '\\', '\0'])
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

pub(super) fn scope_dir_for(
    mem_root: &Path,
    dir_id: &str,
    session_id: &str,
    cli: &str,
    task_id: Option<&str>,
    scope: &str,
) -> Option<PathBuf> {
    match scope {
        "session" => {
            if is_safe_segment(dir_id) && is_safe_segment(session_id) {
                Some(mem_root.join(dir_id).join("sessions").join(session_id))
            } else {
                None
            }
        }
        "shared" => is_safe_segment(dir_id).then(|| mem_root.join(dir_id).join("_shared")),
        "project" => {
            if !is_safe_segment(dir_id) {
                return None;
            }
            let project_dir = mem_root.join(dir_id).join("_project");
            if project_dir.is_dir() {
                Some(project_dir)
            } else {
                Some(mem_root.join(dir_id).join("_shared"))
            }
        }
        "task" => {
            let tid = task_id.filter(|s| is_safe_segment(s))?;
            is_safe_segment(dir_id).then(|| mem_root.join(dir_id).join("tasks").join(tid))
        }
        "cli" => is_safe_segment(cli).then(|| mem_root.join("_cli").join(cli)),
        "machine" => Some(mem_root.join("_machine")),
        _ => None,
    }
}

pub(super) fn collect_memory_waterfall(
    mem_root: &Path,
    dir_id: &str,
    session_id: &str,
    cli: &str,
    task_id: Option<&str>,
    scopes: &[String],
    limits: &handoff_env::Limits,
) -> Value {
    let specs: Vec<Value> = scopes
        .iter()
        .map(|scope| {
            let dir = scope_dir_for(mem_root, dir_id, session_id, cli, task_id, scope);
            json!({
                "scope": scope,
                "dir": dir.map(|p| p.to_string_lossy().into_owned()),
            })
        })
        .collect();
    handoff_env::collect_scopes(&Value::Array(specs), limits)
}

pub(super) fn scope_file_counts(memory_scopes: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    if let Some(obj) = memory_scopes.as_object() {
        for (scope, entry) in obj {
            let count = entry
                .get("files")
                .and_then(Value::as_object)
                .map(|m| m.len())
                .unwrap_or(0);
            out.insert(scope.clone(), json!(count));
        }
    }
    out
}

pub(super) fn load_builtin_rule_text(package_root: &Path) -> String {
    let rule_path = package_root
        .join("skills")
        .join("multicc-artifact")
        .join("references")
        .join("registration-rule.md");
    fs::read_to_string(rule_path)
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
}

pub(super) fn collect_referenced_skills(
    home_dir: &Path,
    package_root: &Path,
    project_roots: &[PathBuf],
    memory_scopes: &Value,
    messages: &Value,
    options: &ExportOptions,
    limits: &handoff_env::Limits,
) -> Vec<Value> {
    let skills_mode = options.skills_mode.as_str();
    if skills_mode == "none" {
        return Vec::new();
    }
    let bundled = BundledSkills::new(package_root.join("skills"));
    let installed = skills::installed(home_dir, project_roots, &bundled);
    let names: Vec<String> = if skills_mode == "explicit" {
        options.explicit_skills.clone()
    } else {
        let corpus = handoff_env::corpus(memory_scopes, messages, limits);
        let detected = handoff_env::detect(&corpus, &installed);
        let mut set: BTreeSet<String> = detected
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        if skills_mode != "auto" {
            for name in &options.explicit_skills {
                set.insert(name.clone());
            }
        }
        set.into_iter().collect()
    };
    if names.is_empty() {
        return Vec::new();
    }
    let collected = handoff_env::collect_skills(&installed, &json!(names), limits);
    collected
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|skill| skill.is_object() && skill["missing"] != true)
        .collect()
}

pub(super) fn read_repo_remote(dir_path: Option<&Path>) -> Option<String> {
    let dir = dir_path.filter(|p| p.is_dir())?;
    let out = Command::new("git")
        .current_dir(dir)
        .args(["remote", "get-url", "origin"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (!text.is_empty()).then_some(text)
}

pub(super) fn read_project_docs(worktree: Option<&Path>) -> Map<String, Value> {
    let mut docs = Map::new();
    let Some(dir) = worktree.filter(|p| p.is_dir()) else {
        return docs;
    };
    for name in PROJECT_DOC_FILES {
        let path = dir.join(name);
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() || meta.len() > PROJECT_DOC_CAP {
            continue;
        }
        if let Ok(content) = fs::read_to_string(&path) {
            docs.insert((*name).to_owned(), Value::String(content));
        }
    }
    docs
}

pub(super) fn sanitize_asset_zip_name(raw_name: &str, index: usize) -> String {
    let sanitized: String = raw_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = sanitized.trim_start_matches('.');
    let leaf = if trimmed.is_empty() {
        "asset".to_owned()
    } else if sanitized.starts_with('.') {
        format!("dot-{trimmed}")
    } else {
        sanitized
    };
    format!("assets/{index:03}-{leaf}")
}

/// Convert inline skills, assets, and git bundle into ZIP entries and return
/// the v3 referential views (`zip_skills`, `zip_assets`, `git_bundle_zip`,
/// `extra_entries`).
pub(super) fn prepare_zip_references(
    skills: &[Value],
    assets: &Value,
    git_bundle: Option<&[u8]>,
    git_note: Option<&str>,
) -> (Vec<Value>, Value, Value, Vec<ZipInputEntry>) {
    let mut extra_entries: Vec<ZipInputEntry> = Vec::new();
    let mut seen_entry_names: HashSet<String> = HashSet::new();

    let mut zip_skills = Vec::new();
    for skill in skills {
        let Some(skill_name) = handoff_env::skill_name(&skill["name"]) else {
            continue;
        };
        let mut ref_files = Vec::new();
        if let Some(files) = skill["files"].as_array() {
            for file in files {
                let Some(rel) = handoff_env::safe_relative(&file["rel"]) else {
                    continue;
                };
                if rel == "." {
                    continue;
                }
                let rel_slash = rel.replace('\\', "/");
                let zip_ref = format!("skills/{skill_name}/{rel_slash}");
                if assert_safe_entry_name(&zip_ref).is_err()
                    || !seen_entry_names.insert(zip_ref.clone())
                {
                    continue;
                }
                let encoding = file["encoding"].as_str().unwrap_or("utf8");
                let content = file["content"].as_str().unwrap_or("");
                let bytes = if encoding == "base64" {
                    B64.decode(content).unwrap_or_default()
                } else {
                    content.as_bytes().to_vec()
                };
                let size = bytes.len();
                extra_entries.push(ZipInputEntry {
                    name: zip_ref.clone(),
                    data: bytes,
                    mode: Some(0o100644),
                });
                ref_files.push(json!({
                    "rel": rel_slash,
                    "encoding": encoding,
                    "size": size,
                    "zipRef": zip_ref,
                }));
            }
        }
        let mut skill_obj = skill.clone();
        if let Some(map) = skill_obj.as_object_mut() {
            map.insert("files".to_owned(), Value::Array(ref_files));
        }
        zip_skills.push(skill_obj);
    }

    let mut ref_assets = Vec::new();
    let mut asset_total_bytes = 0u64;
    if let Some(files) = assets["files"].as_array() {
        for (idx, file) in files.iter().enumerate() {
            let name = file["name"].as_str().unwrap_or("asset");
            let zip_ref = sanitize_asset_zip_name(name, idx);
            if assert_safe_entry_name(&zip_ref).is_err()
                || !seen_entry_names.insert(zip_ref.clone())
            {
                continue;
            }
            let content = file["content"].as_str().unwrap_or("");
            let Ok(bytes) = B64.decode(content) else {
                continue;
            };
            let size = bytes.len() as u64;
            asset_total_bytes = asset_total_bytes.saturating_add(size);
            extra_entries.push(ZipInputEntry {
                name: zip_ref.clone(),
                data: bytes,
                mode: Some(0o100644),
            });
            ref_assets.push(json!({
                "path": file["path"],
                "name": name,
                "size": size,
                "zipRef": zip_ref,
            }));
        }
    }
    let zip_assets = json!({
        "files": ref_assets,
        "skipped": assets.get("skipped").cloned().unwrap_or_else(|| json!([])),
        "totalBytes": asset_total_bytes,
        "truncated": assets["truncated"] == true,
    });

    let git_bundle_zip = if let Some(git_bytes) = git_bundle {
        if seen_entry_names.insert("git.bundle".to_owned()) {
            extra_entries.push(ZipInputEntry {
                name: "git.bundle".to_owned(),
                data: git_bytes.to_vec(),
                mode: Some(0o100644),
            });
        }
        json!({
            "zipRef": "git.bundle",
            "note": git_note,
        })
    } else {
        Value::Null
    };

    (zip_skills, zip_assets, git_bundle_zip, extra_entries)
}

/// Encrypt a bundle payload into the canonical PBKDF2 + AES-256-GCM envelope.
pub(super) fn seal_bundle_envelope(
    passphrase: &str,
    session_id: &str,
    payload: &Value,
    counts: Option<Value>,
) -> Result<Value, String> {
    use ring::rand::{SecureRandom, SystemRandom};

    let plaintext = serde_json::to_vec(payload).map_err(|e| e.to_string())?;
    let rng = SystemRandom::new();
    let mut salt = [0u8; 16];
    let mut iv = [0u8; 12];
    rng.fill(&mut salt)
        .map_err(|_| "bundle salt entropy unavailable".to_owned())?;
    rng.fill(&mut iv)
        .map_err(|_| "bundle IV entropy unavailable".to_owned())?;
    let sealed = multicc_core::session_bundle::seal(passphrase.as_bytes(), &salt, iv, plaintext)
        .map_err(|e| e.to_owned())?;
    if sealed.len() < 16 {
        return Err("bundle encryption output truncated".to_owned());
    }
    let split = sealed.len() - 16;
    let ct = &sealed[..split];
    let tag = &sealed[split..];
    let mut envelope = json!({
        "version": 1,
        "format": "multicc-session-bundle",
        "alg": "aes-256-gcm",
        "kdf": "pbkdf2-sha256",
        "sessionId": session_id,
        "salt": B64.encode(salt),
        "iv": B64.encode(iv),
        "ct": B64.encode(ct),
        "tag": B64.encode(tag),
    });
    if let Some(counts) = counts {
        envelope["counts"] = counts;
    }
    Ok(envelope)
}

/// Strip source machine task-attribution fields and mark archived assistant
/// entries, matching legacy `stripSourceTaskStamps`.
pub(super) fn strip_source_task_stamps(message: &Value, merge_mode: bool) -> Value {
    let mut clean = message.clone();
    if let Some(obj) = clean.as_object_mut() {
        for field in SOURCE_TASK_STAMP_FIELDS {
            obj.remove(*field);
        }
        let is_assistant = obj.get("role").and_then(Value::as_str) == Some("assistant");
        let is_interim = obj
            .get("_interim")
            .is_some_and(multicc_core::js::serde::truthy);
        if is_assistant && !is_interim {
            obj.insert("_handoffArchive".to_owned(), Value::Bool(true));
        }
        if merge_mode {
            obj.remove("id");
        }
    }
    clean
}

/// Rehydrate `skills`, `assets`, and `git.bundle` from extracted ZIP entries
/// into the decrypted payload so the unified restore path handles both v2 JSON
/// bundles and v3 ZIP archives (including standalone `skills/...`, `assets/...`,
/// and `git.bundle` entries).
pub(super) fn rehydrate_zip_payload(
    payload: &mut Value,
    entries: &HashMap<String, Vec<u8>>,
) -> Option<Vec<u8>> {
    let mut consumed_skill_entries: HashSet<String> = HashSet::new();
    let mut consumed_asset_entries: HashSet<String> = HashSet::new();

    // 1) Rehydrate referenced skills from `payload["skills"]`.
    let mut hydrated_skills: Vec<Value> = Vec::new();
    let mut listed_skill_names: HashSet<String> = HashSet::new();
    if let Some(skills_arr) = payload.get("skills").and_then(Value::as_array) {
        for skill in skills_arr {
            let mut next_skill = skill.clone();
            if let Some(name) = skill.get("name").and_then(Value::as_str) {
                listed_skill_names.insert(name.to_owned());
            }
            if let Some(files) = skill.get("files").and_then(Value::as_array) {
                let mut next_files = Vec::new();
                for file in files {
                    if let Some(zip_ref) = file.get("zipRef").and_then(Value::as_str) {
                        if assert_safe_entry_name(zip_ref).is_ok() && zip_ref.starts_with("skills/")
                        {
                            if let Some(data) = entries.get(zip_ref) {
                                consumed_skill_entries.insert(zip_ref.to_owned());
                                let encoding = file
                                    .get("encoding")
                                    .and_then(Value::as_str)
                                    .unwrap_or("utf8");
                                let content = if encoding == "base64" {
                                    B64.encode(data)
                                } else {
                                    String::from_utf8_lossy(data).into_owned()
                                };
                                next_files.push(json!({
                                    "rel": file["rel"],
                                    "encoding": encoding,
                                    "content": content,
                                }));
                            }
                        }
                    } else if file.get("content").is_some() {
                        next_files.push(file.clone());
                    }
                }
                if let Some(obj) = next_skill.as_object_mut() {
                    obj.insert("files".to_owned(), Value::Array(next_files));
                }
            }
            hydrated_skills.push(next_skill);
        }
    }

    // Also synthesize any raw `skills/<name>/<rel>` entries not explicitly listed.
    let mut extra_skills: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for (entry_name, data) in entries {
        if consumed_skill_entries.contains(entry_name) {
            continue;
        }
        let Some(rest) = entry_name.strip_prefix("skills/") else {
            continue;
        };
        let Some((skill_name, rel)) = rest.split_once('/') else {
            continue;
        };
        if listed_skill_names.contains(skill_name) || rel.is_empty() {
            continue;
        }
        let is_binary = data.contains(&0) || std::str::from_utf8(data).is_err();
        let (encoding, content) = if is_binary {
            ("base64", B64.encode(data))
        } else {
            ("utf8", String::from_utf8_lossy(data).into_owned())
        };
        extra_skills
            .entry(skill_name.to_owned())
            .or_default()
            .push(json!({
                "rel": rel,
                "encoding": encoding,
                "content": content,
            }));
    }
    for (name, files) in extra_skills {
        hydrated_skills.push(json!({
            "name": name,
            "files": files,
        }));
    }
    if !hydrated_skills.is_empty() {
        payload["skills"] = Value::Array(hydrated_skills);
    }

    // 2) Rehydrate referenced assets from `payload["assets"]`.
    let mut hydrated_assets: Vec<Value> = Vec::new();
    let mut skipped_assets: Vec<Value> = payload
        .get("assets")
        .and_then(|a| a.get("skipped"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut total_bytes = 0u64;
    if let Some(files) = payload
        .get("assets")
        .and_then(|a| a.get("files"))
        .and_then(Value::as_array)
    {
        for file in files {
            if let Some(zip_ref) = file.get("zipRef").and_then(Value::as_str) {
                if assert_safe_entry_name(zip_ref).is_err() || !zip_ref.starts_with("assets/") {
                    skipped_assets.push(json!({
                        "path": file.get("path").cloned().unwrap_or_else(|| json!(zip_ref)),
                        "reason": "unsafe asset zipRef rejected",
                    }));
                    continue;
                }
                match entries.get(zip_ref) {
                    Some(data) => {
                        consumed_asset_entries.insert(zip_ref.to_owned());
                        total_bytes = total_bytes.saturating_add(data.len() as u64);
                        hydrated_assets.push(json!({
                            "path": file["path"],
                            "name": file["name"],
                            "size": data.len(),
                            "encoding": "base64",
                            "content": B64.encode(data),
                        }));
                    }
                    None => {
                        skipped_assets.push(json!({
                            "path": file.get("path").cloned().unwrap_or_else(|| json!(zip_ref)),
                            "reason": "referenced asset entry missing from zip",
                        }));
                    }
                }
            } else if file.get("content").is_some() {
                total_bytes = total_bytes.saturating_add(file["size"].as_u64().unwrap_or(0));
                hydrated_assets.push(file.clone());
            }
        }
    }

    // Also include any standalone `assets/<rel>` entries not already listed.
    let mut standalone_assets: Vec<(&String, &Vec<u8>)> = entries
        .iter()
        .filter(|(name, _)| name.starts_with("assets/") && !consumed_asset_entries.contains(*name))
        .collect();
    standalone_assets.sort_by_key(|(name, _)| *name);
    for (entry_name, data) in standalone_assets {
        let rel = entry_name.strip_prefix("assets/").unwrap_or("");
        if rel.is_empty() || assert_safe_entry_name(entry_name).is_err() {
            skipped_assets.push(json!({
                "path": entry_name,
                "reason": "unsafe asset entry name",
            }));
            continue;
        }
        total_bytes = total_bytes.saturating_add(data.len() as u64);
        hydrated_assets.push(json!({
            "path": entry_name,
            "name": rel,
            "size": data.len(),
            "encoding": "base64",
            "content": B64.encode(data),
        }));
    }
    if !hydrated_assets.is_empty() || !skipped_assets.is_empty() {
        payload["assets"] = json!({
            "files": hydrated_assets,
            "skipped": skipped_assets,
            "totalBytes": total_bytes,
        });
    }

    // 3) Rehydrate `git.bundle`.
    let zip_git_ref = payload
        .get("gitBundleZip")
        .and_then(|g| g.get("zipRef"))
        .and_then(Value::as_str)
        .filter(|r| assert_safe_entry_name(r).is_ok() && *r == "git.bundle");
    if let Some(git_ref) = zip_git_ref {
        if let Some(bytes) = entries.get(git_ref) {
            if !bytes.is_empty() {
                return Some(bytes.clone());
            }
        }
    }
    if let Some(bytes) = entries.get("git.bundle") {
        if !bytes.is_empty() {
            return Some(bytes.clone());
        }
    }
    payload
        .get("gitBundleB64")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .and_then(|b64| B64.decode(b64).ok())
        .filter(|bytes| !bytes.is_empty())
}

/// Restore carried skills into `agents_skills_dir` without ever clobbering
/// existing local skills.
pub(super) fn restore_handoff_skills(skills: &Value, agents_skills_dir: &Path) -> Value {
    if !skills.as_array().is_some_and(|arr| !arr.is_empty()) {
        return json!([]);
    }
    handoff_env::restore_skills(skills, agents_skills_dir, &handoff_env::Limits::default())
}

pub(super) struct RestoredAssets {
    pub(super) mapping: Value,
    pub(super) restored: usize,
    pub(super) skipped: usize,
    pub(super) bytes: u64,
}

fn is_safe_asset_leaf(raw_name: &str) -> bool {
    if raw_name.is_empty()
        || raw_name.starts_with('.')
        || raw_name.contains(['\\', '\0'])
        || Path::new(raw_name).is_absolute()
    {
        return false;
    }
    if raw_name
        .split('/')
        .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return false;
    }
    handoff_env::safe_relative(&json!(raw_name)).is_some_and(|rel| !rel.is_empty() && rel != ".")
}

/// Extract assets safely into `dest_dir` (rejecting path traversal and
/// enforcing size caps), returning mapping and accurate `{ restored, skipped, bytes }`.
pub(super) fn restore_handoff_assets(assets: &Value, dest_dir: &Path) -> RestoredAssets {
    let limits = handoff_env::Limits::default();
    let mut skipped = assets
        .get("skipped")
        .and_then(Value::as_array)
        .map(|a| a.len())
        .unwrap_or(0);
    let Some(files) = assets.get("files").and_then(Value::as_array) else {
        return RestoredAssets {
            mapping: json!([]),
            restored: 0,
            skipped,
            bytes: 0,
        };
    };
    if files.is_empty() {
        return RestoredAssets {
            mapping: json!([]),
            restored: 0,
            skipped,
            bytes: 0,
        };
    }

    let mut safe_files = Vec::new();
    let mut running_bytes = 0u64;
    for asset in files {
        let Some(raw_name) = asset.get("name").and_then(Value::as_str) else {
            skipped += 1;
            continue;
        };
        if !is_safe_asset_leaf(raw_name) {
            skipped += 1;
            continue;
        }
        let Some(content_b64) = asset.get("content").and_then(Value::as_str) else {
            skipped += 1;
            continue;
        };
        let Ok(decoded) = B64.decode(content_b64) else {
            skipped += 1;
            continue;
        };
        let size = decoded.len() as u64;
        if size > limits.asset_file || running_bytes.saturating_add(size) > limits.asset_total {
            skipped += 1;
            continue;
        }
        running_bytes = running_bytes.saturating_add(size);
        safe_files.push(asset.clone());
    }

    if safe_files.is_empty() {
        return RestoredAssets {
            mapping: json!([]),
            restored: 0,
            skipped,
            bytes: 0,
        };
    }

    let _ = fs::create_dir_all(dest_dir);
    let now = crate::app::now_ms().max(0) as u64;
    let filtered = json!({ "files": safe_files });
    let mapping = handoff_env::restore_assets(&filtered, dest_dir, &ASSET_COUNTER, now);
    let restored_entries = mapping.as_array().map(Vec::as_slice).unwrap_or(&[]);
    let restored = restored_entries.len();
    skipped += safe_files.len().saturating_sub(restored);
    let bytes: u64 = restored_entries
        .iter()
        .filter_map(|m| m.get("to").and_then(Value::as_str))
        .filter_map(|p| fs::metadata(p).ok())
        .map(|meta| meta.len())
        .sum();

    RestoredAssets {
        mapping,
        restored,
        skipped,
        bytes,
    }
}

/// Restore non-session memory scopes (`shared`, `project`, `task`, `cli`,
/// `machine`) non-clobberingly into their canonical directories.
pub(super) fn restore_memory_scopes_to_disk(
    memory_scopes: &Value,
    mem_root: &Path,
    dir_id: Option<&str>,
    session_dir: Option<&Path>,
    cli: &str,
    provenance: &Value,
) -> Value {
    if !memory_scopes.is_object() {
        return json!({});
    }
    let shared_dir = dir_id
        .filter(|d| is_safe_segment(d))
        .map(|d| mem_root.join(d).join("_shared"));
    let project_dir = dir_id.filter(|d| is_safe_segment(d)).map(|d| {
        let p = mem_root.join(d).join("_project");
        if p.is_dir() {
            p
        } else {
            mem_root.join(d).join("_shared")
        }
    });
    let cli_dir = is_safe_segment(cli).then(|| mem_root.join("_cli").join(cli));
    let machine_dir = mem_root.join("_machine");

    let targets = json!({
        "machine": {
            "dir": machine_dir.to_string_lossy(),
            "prefix": "",
        },
        "cli": {
            "dir": cli_dir.map(|p| p.to_string_lossy().into_owned()),
            "prefix": "",
        },
        "shared": {
            "dir": shared_dir.map(|p| p.to_string_lossy().into_owned()),
            "prefix": "",
        },
        "project": {
            "dir": project_dir.map(|p| p.to_string_lossy().into_owned()),
            "prefix": "",
        },
        "task": {
            "dir": session_dir.map(|p| p.to_string_lossy().into_owned()),
            "prefix": "task-",
        },
    });
    handoff_env::restore_memory(memory_scopes, &targets, provenance)
}

// ── Git Bundle Export & Restore ─────────────────────────────────────────────

pub(super) struct GitRestoreOutcome {
    pub(super) restored: bool,
    pub(super) git_ref: Option<String>,
    pub(super) git_branch: Option<String>,
    pub(super) note: Option<String>,
}

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn run_git(cwd: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    Command::new("git")
        .current_dir(cwd)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("git spawn failed: {e}"))
}

fn resolve_base_branch(worktree: &Path, hint: Option<&str>) -> Option<String> {
    if let Some(base) = hint.map(str::trim).filter(|s| !s.is_empty()) {
        if run_git(worktree, &["rev-parse", "--verify", base]).is_ok_and(|o| o.status.success()) {
            return Some(base.to_owned());
        }
    }
    if let Ok(out) = run_git(
        worktree,
        &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
    ) {
        if out.status.success() {
            let raw = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            let stripped = raw.strip_prefix("origin/").unwrap_or(&raw);
            if !stripped.is_empty()
                && run_git(worktree, &["rev-parse", "--verify", stripped])
                    .is_ok_and(|o| o.status.success())
            {
                return Some(stripped.to_owned());
            }
        }
    }
    for candidate in ["main", "master"] {
        if run_git(worktree, &["rev-parse", "--verify", candidate])
            .is_ok_and(|o| o.status.success())
        {
            return Some(candidate.to_owned());
        }
    }
    None
}

pub(super) fn try_create_git_bundle(
    worktree: &Path,
    branch: Option<&str>,
    base_branch: Option<&str>,
) -> (Option<Vec<u8>>, String) {
    if !worktree.is_dir() {
        return (
            None,
            "no worktree/branch on disk — bundle has no git payload".to_owned(),
        );
    }
    let Some(base) = resolve_base_branch(worktree, base_branch) else {
        return (
            None,
            "base branch not found — bundle has no git payload".to_owned(),
        );
    };
    let tip = branch
        .map(str::trim)
        .filter(|b| {
            !b.is_empty()
                && run_git(
                    worktree,
                    &["rev-parse", "--verify", &format!("refs/heads/{b}")],
                )
                .is_ok_and(|o| o.status.success())
        })
        .unwrap_or("HEAD");
    let range = format!("{base}..{tip}");
    let Ok(count_out) = run_git(worktree, &["rev-list", "--count", &range]) else {
        return (None, "git rev-list failed".to_owned());
    };
    if !count_out.status.success() {
        return (None, "git rev-list failed".to_owned());
    }
    let ahead: usize = String::from_utf8_lossy(&count_out.stdout)
        .trim()
        .parse()
        .unwrap_or(0);
    if ahead == 0 {
        return (
            None,
            format!(
                "no unique commits vs {base} (already merged) — target's main has the work; no git payload needed"
            ),
        );
    }
    let nonce = multicc_core::random_id::random_uuid_v4()
        .unwrap_or_else(|_| format!("{}", crate::app::now_ms()));
    let tmp_guard =
        TempFileGuard(std::env::temp_dir().join(format!("multicc-handoff-git-{nonce}.bundle")));
    let tmp_str = tmp_guard.0.to_string_lossy().into_owned();
    let exclude_base = format!("^{base}");
    let created = run_git(
        worktree,
        &["bundle", "create", &tmp_str, tip, &exclude_base],
    );
    let Ok(out) = created else {
        return (None, "git bundle create failed".to_owned());
    };
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return (None, format!("git bundle failed: {stderr}"));
    }
    let Ok(bytes) = fs::read(&tmp_guard.0) else {
        return (None, "git bundle read failed".to_owned());
    };
    if bytes.is_empty() {
        return (None, "git bundle produced empty output".to_owned());
    }
    if bytes.len() > MAX_GIT_BUNDLE_BYTES {
        let mb = bytes.len() as f64 / (1024.0 * 1024.0);
        return (
            None,
            format!(
                "git bundle too large ({mb:.1}MB > {}MB cap) — skipped; merge excess back to base first",
                MAX_GIT_BUNDLE_BYTES / (1024 * 1024)
            ),
        );
    }
    let kb = bytes.len() / 1024;
    let note = format!("{ahead} unique commits, {kb}KB bundle");
    (Some(bytes), note)
}

fn select_bundle_ref(list_heads_stdout: &str, source_branch: Option<&str>) -> Option<String> {
    let refs: Vec<String> = list_heads_stdout
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let _sha = parts.next()?;
            let ref_name = parts.next()?;
            Some(ref_name.to_owned())
        })
        .collect();
    if refs.is_empty() {
        return None;
    }
    if let Some(branch) = source_branch.map(str::trim).filter(|b| !b.is_empty()) {
        let full = if branch.starts_with("refs/") {
            branch.to_owned()
        } else {
            format!("refs/heads/{branch}")
        };
        if let Some(found) = refs.iter().find(|r| *r == &full) {
            return Some(found.clone());
        }
    }
    refs.iter()
        .find(|r| r.starts_with("refs/heads/"))
        .or_else(|| refs.iter().find(|r| r.as_str() == "HEAD"))
        .or_else(|| refs.first())
        .cloned()
}

/// Safely restore a `git.bundle` into `worktree` matching legacy
/// `gitImportSessionBundle`:
/// 1. Refuses if repositories have differing remotes.
/// 2. Refuses if `worktree` has uncommitted changes (never clobbers user work).
/// 3. Verifies bundle via `git bundle verify`.
/// 4. Fetches bundle ref into a temporary `refs/multicc/import/<id>` ref.
/// 5. Replays unique commits via `git cherry-pick` (linear) or `git merge --no-ff`
///    (merge topology), aborting cleanly on conflict and always deleting the temp ref.
pub(super) fn restore_git_bundle(
    worktree: &Path,
    bundle_bytes: &[u8],
    source_branch: Option<&str>,
    source_remote: Option<&str>,
    target_repo_dir: Option<&Path>,
) -> GitRestoreOutcome {
    if bundle_bytes.is_empty() {
        return GitRestoreOutcome {
            restored: false,
            git_ref: None,
            git_branch: None,
            note: Some("no git payload in bundle".to_owned()),
        };
    }
    if !worktree.is_dir() {
        return GitRestoreOutcome {
            restored: false,
            git_ref: None,
            git_branch: None,
            note: Some(
                "target session has no worktree/branch — the code layer was not applied".to_owned(),
            ),
        };
    }
    let target_remote = read_repo_remote(target_repo_dir.or(Some(worktree)));
    let src_remote_val = source_remote.map(|s| json!(s)).unwrap_or(Value::Null);
    let tgt_remote_val = target_remote
        .as_deref()
        .map(|s| json!(s))
        .unwrap_or(Value::Null);
    if handoff_env::same_repository(&src_remote_val, &tgt_remote_val) == Value::Bool(false) {
        let src_norm = handoff_env::remote(&src_remote_val).unwrap_or_else(|| "source".to_owned());
        let tgt_norm = handoff_env::remote(&tgt_remote_val).unwrap_or_else(|| "target".to_owned());
        return GitRestoreOutcome {
            restored: false,
            git_ref: None,
            git_branch: None,
            note: Some(format!(
                "skipped: this directory is a different repository ({src_norm} → {tgt_norm}) — the code layer only replays onto the repository it came from"
            )),
        };
    }

    // Refuse on dirty worktree so uncommitted user work is never clobbered.
    match run_git(worktree, &["status", "--porcelain"]) {
        Ok(out) if out.status.success() => {
            if !String::from_utf8_lossy(&out.stdout).trim().is_empty() {
                return GitRestoreOutcome {
                    restored: false,
                    git_ref: None,
                    git_branch: None,
                    note: Some("bundle import requires a clean target worktree".to_owned()),
                };
            }
        }
        Ok(out) => {
            return GitRestoreOutcome {
                restored: false,
                git_ref: None,
                git_branch: None,
                note: Some(format!(
                    "git status failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                )),
            };
        }
        Err(err) => {
            return GitRestoreOutcome {
                restored: false,
                git_ref: None,
                git_branch: None,
                note: Some(err),
            };
        }
    }

    let nonce = multicc_core::random_id::random_uuid_v4()
        .unwrap_or_else(|_| format!("{}", crate::app::now_ms()));
    let safe_nonce: String = nonce
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let tmp_guard =
        TempFileGuard(std::env::temp_dir().join(format!("multicc-import-{safe_nonce}.bundle")));
    if let Err(err) = fs::write(&tmp_guard.0, bundle_bytes) {
        return GitRestoreOutcome {
            restored: false,
            git_ref: None,
            git_branch: None,
            note: Some(format!("failed to stage git bundle: {err}")),
        };
    }
    let tmp_str = tmp_guard.0.to_string_lossy().into_owned();

    // 1. Verify bundle integrity and prerequisite commits.
    match run_git(worktree, &["bundle", "verify", &tmp_str]) {
        Ok(out) if out.status.success() => {}
        Ok(out) => {
            return GitRestoreOutcome {
                restored: false,
                git_ref: None,
                git_branch: None,
                note: Some(format!(
                    "git bundle verify failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                )),
            };
        }
        Err(err) => {
            return GitRestoreOutcome {
                restored: false,
                git_ref: None,
                git_branch: None,
                note: Some(err),
            };
        }
    }

    // 2. Discover bundle ref via `git bundle list-heads`.
    let source_ref = match run_git(worktree, &["bundle", "list-heads", &tmp_str]) {
        Ok(out) if out.status.success() => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            match select_bundle_ref(&stdout, source_branch) {
                Some(r) => r,
                None => {
                    return GitRestoreOutcome {
                        restored: false,
                        git_ref: None,
                        git_branch: None,
                        note: Some("git bundle contained no refs".to_owned()),
                    };
                }
            }
        }
        Ok(out) => {
            return GitRestoreOutcome {
                restored: false,
                git_ref: None,
                git_branch: None,
                note: Some(format!(
                    "git bundle list-heads failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                )),
            };
        }
        Err(err) => {
            return GitRestoreOutcome {
                restored: false,
                git_ref: None,
                git_branch: None,
                note: Some(err),
            };
        }
    };

    // 3. Fetch into temporary ref and always clean it up before returning.
    let incoming_ref = format!("refs/multicc/import/{safe_nonce}");
    let refspec = format!("+{source_ref}:{incoming_ref}");
    match run_git(worktree, &["fetch", "--no-tags", &tmp_str, &refspec]) {
        Ok(out) if out.status.success() => {}
        Ok(out) => {
            return GitRestoreOutcome {
                restored: false,
                git_ref: None,
                git_branch: None,
                note: Some(format!(
                    "git fetch from bundle failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                )),
            };
        }
        Err(err) => {
            return GitRestoreOutcome {
                restored: false,
                git_ref: None,
                git_branch: None,
                note: Some(err),
            };
        }
    }

    let outcome = (|| -> GitRestoreOutcome {
        let merge_base = match run_git(worktree, &["merge-base", "HEAD", &incoming_ref]) {
            Ok(out) if out.status.success() => {
                String::from_utf8_lossy(&out.stdout).trim().to_owned()
            }
            _ => {
                return GitRestoreOutcome {
                    restored: false,
                    git_ref: None,
                    git_branch: None,
                    note: Some(
                        "git restore failed: no common merge base with target branch".to_owned(),
                    ),
                };
            }
        };
        let range = format!("{merge_base}..{incoming_ref}");
        let commits: Vec<String> = match run_git(worktree, &["rev-list", "--reverse", &range]) {
            Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout)
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect(),
            _ => Vec::new(),
        };
        if commits.is_empty() {
            return GitRestoreOutcome {
                restored: false,
                git_ref: None,
                git_branch: None,
                note: Some("bundle contained no new commits".to_owned()),
            };
        }
        let has_merges = run_git(worktree, &["rev-list", "--min-parents=2", &range])
            .ok()
            .filter(|o| o.status.success())
            .is_some_and(|o| !String::from_utf8_lossy(&o.stdout).trim().is_empty());

        if has_merges {
            match run_git(
                worktree,
                &[
                    "merge",
                    "--no-ff",
                    "-m",
                    "chore(workspace): restore imported session history",
                    &incoming_ref,
                ],
            ) {
                Ok(out) if out.status.success() => {}
                Ok(out) => {
                    let _ = run_git(worktree, &["merge", "--abort"]);
                    return GitRestoreOutcome {
                        restored: false,
                        git_ref: None,
                        git_branch: None,
                        note: Some(format!(
                            "git restore failed: {}",
                            String::from_utf8_lossy(&out.stderr).trim()
                        )),
                    };
                }
                Err(err) => {
                    let _ = run_git(worktree, &["merge", "--abort"]);
                    return GitRestoreOutcome {
                        restored: false,
                        git_ref: None,
                        git_branch: None,
                        note: Some(err),
                    };
                }
            }
        } else {
            let mut args: Vec<&str> = Vec::with_capacity(commits.len() + 1);
            args.push("cherry-pick");
            for commit in &commits {
                args.push(commit.as_str());
            }
            match run_git(worktree, &args) {
                Ok(out) if out.status.success() => {}
                Ok(out) => {
                    let _ = run_git(worktree, &["cherry-pick", "--abort"]);
                    return GitRestoreOutcome {
                        restored: false,
                        git_ref: None,
                        git_branch: None,
                        note: Some(format!(
                            "git restore failed: {}",
                            String::from_utf8_lossy(&out.stderr).trim()
                        )),
                    };
                }
                Err(err) => {
                    let _ = run_git(worktree, &["cherry-pick", "--abort"]);
                    return GitRestoreOutcome {
                        restored: false,
                        git_ref: None,
                        git_branch: None,
                        note: Some(err),
                    };
                }
            }
        }

        let head = run_git(worktree, &["rev-parse", "HEAD"])
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .filter(|s| !s.is_empty());
        let branch = run_git(worktree, &["rev-parse", "--abbrev-ref", "HEAD"])
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .filter(|s| !s.is_empty());

        GitRestoreOutcome {
            restored: true,
            git_ref: head,
            git_branch: branch,
            note: None,
        }
    })();

    let _ = run_git(worktree, &["update-ref", "-d", &incoming_ref]);
    outcome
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

async fn handle_export_zip(app: &Arc<App>, ctx: &RequestCtx) -> Response<Body> {
    let parts = segments(&ctx.path).unwrap_or_default();
    let id = match guard_public_path(app, ctx, 0, part(&parts, 1), false).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let query = query_json(ctx);

    let exported = match native::export_bundle_full(app, &id, &query, true).await {
        Ok(bundle) => bundle,
        Err(error) => {
            let (status, value) = native::error_to_response(Route::BundleExportGet, Err(error));
            return express::json(ctx, status, &value, &[]);
        }
    };

    let filename = handoff_filename(&exported.exported_at);
    let built = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, String> {
        let summary = json!({
            "format": "multicc-session-handoff",
            "v": 3,
            "version": 1,
            "createdAt": exported.exported_at,
            "cli": exported.cli,
            "counts": {
                "messages": exported.message_count,
                "memoryFiles": exported.memory_file_count,
                "scopes": exported.scope_counts,
                "skills": exported.skill_count,
                "assets": exported.asset_count,
                "assetBytes": exported.asset_bytes,
            },
            "layers": {
                "env": true,
                "context": exported.include_context,
                "code": exported.has_git_bundle,
            },
            "hasGitBundle": exported.has_git_bundle,
            "note": exported.git_note,
        });
        let meta_bytes = serde_json::to_vec_pretty(&summary).map_err(|e| e.to_string())?;
        let bundle_bytes = serde_json::to_vec(&exported.envelope).map_err(|e| e.to_string())?;

        let mut entries = Vec::with_capacity(2 + exported.extra_zip_entries.len());
        entries.push(ZipInputEntry {
            name: "meta.json".to_string(),
            data: meta_bytes,
            mode: Some(0o100644),
        });
        entries.push(ZipInputEntry {
            name: "bundle.json".to_string(),
            data: bundle_bytes,
            mode: Some(0o100644),
        });
        entries.extend(exported.extra_zip_entries);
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

    let extracted = tokio::task::spawn_blocking(
        move || -> Result<(Value, HashMap<String, Vec<u8>>), String> {
            let entries = read_zip(&zip_bytes, ZipOptions::default())?;
            let mut by_name = HashMap::with_capacity(entries.len());
            for entry in entries {
                by_name.insert(entry.name, entry.data);
            }
            let manifest_bytes = by_name
                .get("bundle.json")
                .or_else(|| by_name.get("manifest.json"))
                .ok_or_else(|| "bundle.json entry missing from zip archive".to_string())?;
            let parsed: Value = serde_json::from_slice(manifest_bytes)
                .map_err(|_| "invalid JSON in bundle.json".to_string())?;
            if !parsed.is_object() {
                return Err("bundle.json must contain a JSON object".to_string());
            }
            Ok((parsed, by_name))
        },
    )
    .await;

    let (mut merged, zip_entries) = match extracted {
        Ok(Ok((Value::Object(map), entries))) => (map, entries),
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

    let result =
        native::import_bundle_with_zip(app, &Value::Object(merged), Some(zip_entries)).await;
    let (status, value) = native::error_to_response(Route::ImportPost, result);
    express::json(ctx, status, &value, &[])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    struct TempDirGuard(PathBuf);

    impl TempDirGuard {
        fn new(prefix: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            loop {
                let candidate = std::env::temp_dir().join(format!(
                    "multicc-zip-bundle-test-{prefix}-{}-{}",
                    std::process::id(),
                    SEQ.fetch_add(1, Ordering::Relaxed)
                ));
                match fs::create_dir(&candidate) {
                    Ok(()) => return Self(candidate),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(e) => panic!("create temp test dir: {e}"),
                }
            }
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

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

    #[test]
    fn multi_scope_memory_round_trip_preserves_local_files() {
        let src_root = TempDirGuard::new("mem-src");
        let dst_root = TempDirGuard::new("mem-dst");

        // Populate source waterfall: session, shared, cli, machine, task.
        fs::create_dir_all(src_root.0.join("dir1/sessions/s1")).unwrap();
        fs::create_dir_all(src_root.0.join("dir1/_shared")).unwrap();
        fs::create_dir_all(src_root.0.join("dir1/tasks/tsk_1")).unwrap();
        fs::create_dir_all(src_root.0.join("_cli/claude")).unwrap();
        fs::create_dir_all(src_root.0.join("_machine")).unwrap();

        fs::write(src_root.0.join("dir1/sessions/s1/NOTES.md"), "session note").unwrap();
        fs::write(src_root.0.join("dir1/_shared/MEMORY.md"), "shared note").unwrap();
        fs::write(src_root.0.join("dir1/tasks/tsk_1/GOAL.md"), "task goal").unwrap();
        fs::write(src_root.0.join("_cli/claude/TIPS.md"), "cli tips").unwrap();
        fs::write(src_root.0.join("_machine/HOST.md"), "machine host").unwrap();

        // Pre-seed a local machine file on destination to verify non-clobber.
        fs::create_dir_all(dst_root.0.join("_machine")).unwrap();
        fs::write(dst_root.0.join("_machine/HOST.md"), "local machine wins").unwrap();

        let scopes = vec![
            "session".into(),
            "shared".into(),
            "task".into(),
            "cli".into(),
            "machine".into(),
        ];
        let collected = collect_memory_waterfall(
            &src_root.0,
            "dir1",
            "s1",
            "claude",
            Some("tsk_1"),
            &scopes,
            &handoff_env::Limits::default(),
        );
        let counts = scope_file_counts(&collected);
        assert_eq!(counts["session"], 1);
        assert_eq!(counts["shared"], 1);
        assert_eq!(counts["task"], 1);
        assert_eq!(counts["cli"], 1);
        assert_eq!(counts["machine"], 1);

        let dst_session_dir = dst_root.0.join("dir2/sessions/s2");
        let provenance = json!({
            "sessionId": "s1",
            "label": "demo",
            "cli": "claude",
            "exportedAt": "2026-12-06T00:00:00Z",
        });
        let report = restore_memory_scopes_to_disk(
            &collected,
            &dst_root.0,
            Some("dir2"),
            Some(&dst_session_dir),
            "claude",
            &provenance,
        );

        assert_eq!(
            fs::read_to_string(dst_root.0.join("_machine/HOST.md")).unwrap(),
            "local machine wins"
        );
        assert_eq!(report["machine"]["skipped"].as_array().unwrap().len(), 1);
        assert!(fs::read_to_string(dst_root.0.join("_cli/claude/TIPS.md"))
            .unwrap()
            .contains("cli tips"));
        assert!(
            fs::read_to_string(dst_root.0.join("dir2/_shared/MEMORY.md"))
                .unwrap()
                .contains("shared note")
        );
        assert_eq!(
            fs::read_to_string(dst_session_dir.join("task-GOAL.md")).unwrap(),
            "task goal"
        );
    }

    #[test]
    fn zip_skills_round_trip_and_non_clobber_restore() {
        let src_home = TempDirGuard::new("skills-src");
        let dst_skills = TempDirGuard::new("skills-dst");

        let new_skill_dir = src_home.0.join(".agents/skills/handoff-fresh");
        let conflict_skill_dir = src_home.0.join(".agents/skills/handoff-local");
        fs::create_dir_all(&new_skill_dir).unwrap();
        fs::create_dir_all(&conflict_skill_dir).unwrap();
        fs::write(new_skill_dir.join("SKILL.md"), "# fresh skill\n").unwrap();
        fs::write(conflict_skill_dir.join("SKILL.md"), "# incoming version\n").unwrap();

        // Pre-install `handoff-local` on destination with different local content.
        fs::create_dir_all(dst_skills.0.join("handoff-local")).unwrap();
        fs::write(
            dst_skills.0.join("handoff-local/SKILL.md"),
            "# local version must stay\n",
        )
        .unwrap();

        let limits = handoff_env::Limits::default();
        let messages = json!([
            { "role": "user", "content": "Please use handoff-fresh and handoff-local skills" }
        ]);
        let skills_collected = collect_referenced_skills(
            &src_home.0,
            &src_home.0,
            &[],
            &json!({}),
            &messages,
            &parse_export_options(&json!({"skillsMode": "auto"})),
            &limits,
        );
        assert_eq!(skills_collected.len(), 2);

        let (zip_skills, zip_assets, git_zip, extra) =
            prepare_zip_references(&skills_collected, &json!({"files": []}), None, None);
        let mut payload = json!({
            "v": 3,
            "skills": zip_skills,
            "assets": zip_assets,
            "gitBundleZip": git_zip,
        });
        let zip_bytes = create_zip(&extra, ZipOptions::default()).expect("create skills zip");
        let extracted = read_zip(&zip_bytes, ZipOptions::default()).expect("read skills zip");
        let by_name: HashMap<String, Vec<u8>> =
            extracted.into_iter().map(|e| (e.name, e.data)).collect();

        let _ = rehydrate_zip_payload(&mut payload, &by_name);
        let results = restore_handoff_skills(&payload["skills"], &dst_skills.0);
        let arr = results.as_array().unwrap();
        assert_eq!(arr.len(), 2);

        // New skill installed verbatim.
        assert_eq!(
            fs::read_to_string(dst_skills.0.join("handoff-fresh/SKILL.md")).unwrap(),
            "# fresh skill\n"
        );
        // Existing local skill was NOT clobbered.
        assert_eq!(
            fs::read_to_string(dst_skills.0.join("handoff-local/SKILL.md")).unwrap(),
            "# local version must stay\n"
        );
    }

    #[test]
    fn assets_extraction_rejects_path_traversal_and_counts_bytes() {
        let src_dir = TempDirGuard::new("assets-src");
        let dst_dir = TempDirGuard::new("assets-dst");

        let img_path = src_dir.0.join("shot.png");
        let img_bytes = b"\x89PNG\r\n\x1a\nfake-png-payload";
        fs::write(&img_path, img_bytes).unwrap();

        let zip_entries: HashMap<String, Vec<u8>> =
            HashMap::from([("assets/000-shot.png".to_owned(), img_bytes.to_vec())]);
        let mut payload = json!({
            "assets": {
                "files": [
                    {
                        "path": img_path.to_string_lossy(),
                        "name": "shot.png",
                        "size": img_bytes.len(),
                        "zipRef": "assets/000-shot.png",
                    },
                    {
                        "path": "/etc/passwd",
                        "name": "../../etc/passwd",
                        "size": 10,
                        "zipRef": "../etc/passwd",
                    },
                    {
                        "path": "/tmp/evil.png",
                        "name": "../escape.png",
                        "size": img_bytes.len(),
                        "zipRef": "assets/000-shot.png",
                    },
                ],
                "skipped": [],
            }
        });

        let _ = rehydrate_zip_payload(&mut payload, &zip_entries);
        let restored = restore_handoff_assets(&payload["assets"], &dst_dir.0);
        assert_eq!(restored.restored, 1);
        assert_eq!(restored.skipped, 2);
        assert_eq!(restored.bytes, img_bytes.len() as u64);

        let dest_path = restored.mapping[0]["to"].as_str().unwrap();
        assert!(Path::new(dest_path).starts_with(&dst_dir.0));
        assert_eq!(fs::read(dest_path).unwrap(), img_bytes);
    }

    #[test]
    fn git_bundle_export_and_restore_round_trip_and_dirty_guard() {
        let work = TempDirGuard::new("git-bundle");
        let src_repo = work.0.join("src");
        let dst_repo = work.0.join("dst");
        fs::create_dir_all(&src_repo).unwrap();

        let git_ok = |cwd: &Path, args: &[&str]| {
            let out = run_git(cwd, args).expect("spawn git");
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };

        git_ok(&src_repo, &["init", "-b", "main"]);
        git_ok(&src_repo, &["config", "user.email", "test@example.com"]);
        git_ok(&src_repo, &["config", "user.name", "Test User"]);
        git_ok(&src_repo, &["config", "core.autocrlf", "false"]);
        fs::write(src_repo.join("base.txt"), "base\n").unwrap();
        git_ok(&src_repo, &["add", "base.txt"]);
        git_ok(&src_repo, &["commit", "-m", "initial"]);

        // Clone base to destination before feature commits are made.
        git_ok(
            &work.0,
            &[
                "clone",
                src_repo.to_str().unwrap(),
                dst_repo.to_str().unwrap(),
            ],
        );
        git_ok(&dst_repo, &["config", "user.email", "test@example.com"]);
        git_ok(&dst_repo, &["config", "user.name", "Test User"]);
        git_ok(&dst_repo, &["config", "core.autocrlf", "false"]);
        // Remove local-path origin so remote comparison doesn't block local clone.
        git_ok(&dst_repo, &["remote", "remove", "origin"]);

        // Make a feature branch with a unique commit on source.
        git_ok(&src_repo, &["checkout", "-b", "feat/handoff"]);
        fs::write(src_repo.join("feature.txt"), "hello from handoff\n").unwrap();
        git_ok(&src_repo, &["add", "feature.txt"]);
        git_ok(&src_repo, &["commit", "-m", "add feature"]);

        let (exported, note) = try_create_git_bundle(&src_repo, Some("feat/handoff"), Some("main"));
        let exported = exported.unwrap_or_else(|| panic!("expected git bundle, note={note}"));
        assert!(!exported.is_empty());

        // Pack into ZIP and rehydrate.
        let zip_bytes = create_zip(
            &[ZipInputEntry {
                name: "git.bundle".into(),
                data: exported.clone(),
                mode: Some(0o100644),
            }],
            ZipOptions::default(),
        )
        .expect("zip git bundle");
        let extracted = read_zip(&zip_bytes, ZipOptions::default()).expect("read zip");
        let by_name: HashMap<String, Vec<u8>> =
            extracted.into_iter().map(|e| (e.name, e.data)).collect();
        let mut payload = json!({
            "gitBundleZip": { "zipRef": "git.bundle", "note": note }
        });
        let rehydrated = rehydrate_zip_payload(&mut payload, &by_name).expect("git.bundle bytes");
        assert_eq!(rehydrated, exported);

        // 1. Dirty worktree must be refused without clobbering uncommitted work.
        fs::write(dst_repo.join("base.txt"), "uncommitted local edit\n").unwrap();
        let dirty = restore_git_bundle(
            &dst_repo,
            &rehydrated,
            Some("feat/handoff"),
            None,
            Some(&dst_repo),
        );
        assert!(!dirty.restored);
        assert!(dirty
            .note
            .as_deref()
            .unwrap_or("")
            .contains("clean target worktree"));
        assert_eq!(
            fs::read_to_string(dst_repo.join("base.txt")).unwrap(),
            "uncommitted local edit\n"
        );

        // 2. Clean worktree restores the commit cleanly and sets gitRef/gitBranch.
        git_ok(&dst_repo, &["checkout", "--", "base.txt"]);
        let clean = restore_git_bundle(
            &dst_repo,
            &rehydrated,
            Some("feat/handoff"),
            None,
            Some(&dst_repo),
        );
        assert!(
            clean.restored,
            "expected restore success, got {:?}",
            clean.note
        );
        assert!(clean.git_ref.is_some());
        assert_eq!(clean.git_branch.as_deref(), Some("main"));
        assert_eq!(
            fs::read_to_string(dst_repo.join("feature.txt")).unwrap(),
            "hello from handoff\n"
        );
    }
}
