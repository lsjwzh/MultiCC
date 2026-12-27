//! Durable standalone registry. Retention traverses only local publication
//! files, with the same shared scan budget across primary and legacy roots.
use super::{super::App, Reply, ReplyError, Route};
use futures_util::{stream, StreamExt};
use multicc_core::artifact_retention::retained;
use multicc_core::{
    docs_memory_routes::{
        artifact_id_from_url, doc_id, is_worktree_path, iso_time, normalize_dir, sanitize_incoming,
        service_worktree_warning, sort_views, task_id_for, url_needs_host, valid_artifact_id,
        validate_entry, view, worktree_session_id, ResolvedUrl, ViewFacts, MAX_ENTRIES,
    },
    js::{self, serde::truthy, JsString},
    service_routes::process,
    task_store::TaskStore,
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use url::Url;

const FILE: &str = "docs_registry.json";
const PROBE_INTERVAL: Duration = Duration::from_secs(30);
const SCAN_FAILED: &str = "artifact dependencies could not be verified; registry eviction skipped";

type RegistryStamp = (u64, u128, u64);
type RegistryCacheMap = HashMap<PathBuf, (RegistryStamp, Arc<Vec<Value>>)>;

fn registry_cache() -> &'static std::sync::Mutex<RegistryCacheMap> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<RegistryCacheMap>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

fn registry_stamp(path: &Path) -> Option<RegistryStamp> {
    let meta = fs::metadata(path).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let mtime = meta
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_nanos();
        Some((meta.len(), mtime, meta.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        None
    }
}

pub(super) fn load_arc(root: &Path) -> Result<Arc<Vec<Value>>, String> {
    let path = root.join(FILE);
    let stamp = registry_stamp(&path);
    if let Some(stamp) = stamp {
        if let Ok(cache) = registry_cache().lock() {
            if let Some((cached_stamp, entries)) = cache.get(&path) {
                if *cached_stamp == stamp {
                    return Ok(Arc::clone(entries));
                }
            }
        }
    }
    let mut entries: Vec<Value> = match fs::read(&path) {
        Ok(bytes) => multicc_core::json_lenient::from_slice(&bytes).map_err(|e| e.to_string())?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Arc::new(Vec::new())),
        Err(e) => return Err(e.to_string()),
    };
    for entry in &mut entries {
        if entry["pinned"] == true && entry.get("permanent").is_none() {
            entry["permanent"] = json!(true);
        }
    }
    let arc = Arc::new(entries);
    if let Some(stamp) = stamp {
        if let Ok(mut cache) = registry_cache().lock() {
            if cache.len() >= 16 && !cache.contains_key(&path) {
                cache.clear();
            }
            cache.insert(path, (stamp, Arc::clone(&arc)));
        }
    }
    Ok(arc)
}

pub(super) fn load(root: &Path) -> Result<Vec<Value>, String> {
    Ok((*load_arc(root)?).clone())
}

fn save(root: &Path, entries: &[Value]) -> Result<(), String> {
    use multicc_core::state_file::{write_bytes_atomic_traced, WriteStage, DIR_MODE, FILE_MODE};
    let path = root.join(FILE);
    let bytes = serde_json::to_vec_pretty(entries).map_err(|error| error.to_string())?;
    let result = match write_bytes_atomic_traced(&path, &bytes, FILE_MODE, DIR_MODE) {
        // The replacement is visible after rename. Reporting a failed commit
        // here would make start() kill the already registered process.
        Err(error)
            if matches!(
                error.stage,
                WriteStage::ChmodTarget | WriteStage::OpenDirectory | WriteStage::FsyncDirectory
            ) =>
        {
            eprintln!("[multicc/docs-registry] post-rename I/O: {}", error.error);
            Ok(())
        }
        result => result.map_err(|error| error.error.to_string()),
    };
    if let Ok(mut cache) = registry_cache().lock() {
        cache.remove(&path);
    }
    result
}

fn views(
    app: &App,
    roots: &[PathBuf],
    entries: &[Value],
    selected: &[Value],
) -> Result<Vec<Value>, String> {
    let keep = retained(entries, roots)
        .or_else(|_| retained(entries, &[]))
        .map_err(|e| e.to_string())?;
    let ids = selected
        .iter()
        .filter_map(task_id_for)
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();
    let titles = TaskStore::document_task_titles(&app.data_root.join("task-shells.sqlite"), &ids)?;
    let mut session_dirs = HashMap::new();
    if selected.iter().any(|e| {
        e["sessionId"].is_string()
            && normalize_dir(e.get("dir")).is_none()
            && normalize_dir(e.get("cwd")).is_none()
    }) {
        session_dirs = app.session_records()?.read(|tables| {
            let dirs: HashMap<_, _> = tables
                .directories
                .values()
                .map(js::to_serde)
                .filter_map(|row| {
                    Some((
                        row["id"].as_str()?.to_owned(),
                        normalize_dir(row.get("path"))?,
                    ))
                })
                .collect();
            tables
                .sessions
                .values()
                .map(js::to_serde)
                .filter_map(|row| {
                    let dir = dirs.get(row["dirId"].as_str()?)?;
                    Some((row["id"].as_str()?.to_owned(), dir.clone()))
                })
                .collect()
        })?;
    }
    let mut views = selected
        .iter()
        .map(|e| {
            let artifact = super::artifact_of(e);
            let id = artifact.as_str().filter(|id| valid_artifact_id(id));
            let facts = ViewFacts {
                session_dir: e["sessionId"]
                    .as_str()
                    .and_then(|id| session_dirs.get(id))
                    .cloned(),
                task_title: task_id_for(e)
                    .as_ref()
                    .and_then(Value::as_str)
                    .and_then(|id| titles.get(id))
                    .cloned()
                    .unwrap_or(Value::Null),
                exists: artifact
                    .as_str()
                    .map(|_| id.is_some_and(|id| roots.iter().any(|r| r.join(id).is_dir()))),
                retained: id.is_some_and(|id| keep.contains(id)),
            };
            let mut public = view(e, &facts);
            if let Some(object) = public.as_object_mut() {
                object.remove(process::IDENTITY_FIELD);
            }
            public
        })
        .collect::<Vec<_>>();
    sort_views(&mut views);
    Ok(views)
}

fn register(app: &App, roots: &[PathBuf], entries: &mut Vec<Value>, request: &Value) -> Reply {
    let mut request = request.clone();
    let session_id = request["sessionId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .map(str::to_owned);
    let (session, session_dir) = if let Some(id) = &session_id {
        app.session_records()
            .and_then(|records| {
                records.read(|tables| {
                    let session = tables
                        .sessions
                        .get(&JsString::from(id.as_str()))
                        .map(js::to_serde);
                    let directory = session
                        .as_ref()
                        .and_then(|row| row["dirId"].as_str())
                        .and_then(|id| tables.directories.get(&JsString::from(id)))
                        .map(js::to_serde)
                        .and_then(|row| normalize_dir(row.get("path")));
                    (session, directory)
                })
            })
            .map_err(ReplyError::storage)?
    } else {
        (None, None)
    };
    if !truthy(&request["dir"]) {
        let dir = normalize_dir(request.get("cwd")).or(session_dir);
        if let (Some(dir), Some(request)) = (dir, request.as_object_mut()) {
            request.insert("dir".into(), json!(dir));
        }
    }
    if !truthy(&request["taskId"]) {
        if let Some(id) = session_id.as_deref() {
            let task =
                TaskStore::document_session_task(&app.data_root.join("task-shells.sqlite"), id)
                    .map_err(ReplyError::storage)?
                    .or_else(|| {
                        session
                            .as_ref()?
                            .get("taskBoundTaskId")?
                            .as_str()
                            .map(str::to_owned)
                    });
            if let (Some(task), Some(request)) = (task, request.as_object_mut()) {
                request.insert("taskId".into(), json!(task));
            }
        }
    }
    let mut entry = sanitize_incoming(&request, &json!({}), url_verdict(&request));
    entry
        .as_object_mut()
        .unwrap()
        .entry("kind")
        .or_insert(json!("page"));
    if !truthy(&entry["source"]) {
        entry["source"] = json!("agent");
    }
    validate(&entry)?;
    if let Some(id) = artifact_id_from_url(entry["url"].as_str()) {
        entry["artifactId"] = json!(id);
    }
    let now = super::now_ms();
    let existing = entries.iter().position(|row| row["url"] == entry["url"]);
    if let Some(index) = existing {
        let current = &mut entries[index];
        for (key, value) in entry.as_object().unwrap() {
            current[key] = value.clone();
        }
        current["updatedAt"] = json!(iso_time(now));
        let entry = current.clone();
        commit_view(app, roots, entries, &entry, 200)
    } else {
        if entries.len() >= MAX_ENTRIES {
            // The new row can keep an older artifact through a dependency.
            entries.push(entry.clone());
            let keep = retained(entries, roots).map_err(|_| ReplyError::new(400, SCAN_FAILED))?;
            entries.pop();
            let victim = entries.iter().position(|row| {
                !truthy(&row["permanent"])
                    && !artifact_id_from_url(row["url"].as_str())
                        .is_some_and(|id| keep.contains(&id))
            });
            let Some(victim) = victim else {
                return Err(ReplyError::new(
                    400,
                    "registry is full (all entries permanent)",
                ));
            };
            entries.remove(victim);
        }
        let mut random = [0; 8];
        loop {
            getrandom::fill(&mut random).map_err(ReplyError::storage)?;
            let sample = (u64::from_le_bytes(random) >> 11) as f64 / (1_u64 << 53) as f64;
            entry["id"] = json!(doc_id(now, sample));
            if !entries.iter().any(|row| row["id"] == entry["id"]) {
                break;
            }
        }
        entry["createdAt"] = json!(iso_time(now));
        entries.push(entry.clone());
        commit_view(app, roots, entries, &entry, 201)
    }
}

fn validate(entry: &Value) -> Result<(), ReplyError> {
    validate_entry(entry).map_or(Ok(()), |error| Err(ReplyError::new(400, error)))
}

fn url_verdict(request: &Value) -> ResolvedUrl {
    match url_needs_host(request.get("url")) {
        Some(raw) => ResolvedUrl::Host(
            Url::parse(&raw)
                .ok()
                .filter(|url| matches!(url.scheme(), "http" | "https"))
                .map(|url| url.to_string()),
        ),
        None => ResolvedUrl::Inline,
    }
}

fn view_entry(
    app: &App,
    roots: &[PathBuf],
    rows: &[Value],
    entry: &Value,
) -> Result<Value, ReplyError> {
    let views =
        views(app, roots, rows, std::slice::from_ref(entry)).map_err(ReplyError::storage)?;
    views
        .into_iter()
        .next()
        .ok_or_else(|| ReplyError::storage("entry view missing"))
}

pub(super) fn worktree_cwd_needing_restore(root: &Path, id: &str) -> Option<(Vec<String>, String)> {
    let rows = load(root).ok()?;
    let row = rows.into_iter().find(|row| row["id"] == id)?;
    if row["kind"] != "service" {
        return None;
    }
    let cwd = row["cwd"].as_str().filter(|s| !s.is_empty())?;
    if !is_worktree_path(cwd) || Path::new(cwd).is_dir() {
        return None;
    }
    let mut sessions = Vec::new();
    if let Some(name) = worktree_session_id(cwd) {
        sessions.push(name);
    }
    if let Some(sid) = row["sessionId"].as_str().filter(|s| !s.is_empty()) {
        if !sessions.iter().any(|existing| existing == sid) {
            sessions.push(sid.to_owned());
        }
    }
    if sessions.is_empty() {
        return None;
    }
    Some((sessions, cwd.to_owned()))
}

fn commit_view(app: &App, roots: &[PathBuf], rows: &[Value], entry: &Value, status: u16) -> Reply {
    let mut view = view_entry(app, roots, rows, entry)?;
    save(&app.data_root, rows).map_err(ReplyError::storage)?;
    if let Some(warning) = service_worktree_warning(entry) {
        if let Some(object) = view.as_object_mut() {
            object.insert("warning".into(), json!(warning));
        }
    }
    Ok((status, view))
}

pub(super) fn request(app: &App, roots: &[PathBuf], route: Route, id: &str, body: &Value) -> Reply {
    let root = &app.data_root;
    let mut rows = load(root).map_err(ReplyError::storage)?;
    if route == Route::DocsListGet {
        return Ok((
            200,
            json!(views(app, roots, &rows, &rows).map_err(ReplyError::storage)?),
        ));
    }
    if route == Route::DocsRegisterPost {
        return register(app, roots, &mut rows, body);
    }
    let index = rows
        .iter()
        .position(|row| row["id"] == id)
        .ok_or_else(|| ReplyError::new(404, "entry not found"))?;
    match route {
        Route::DocsEntryPatch => {
            let mut entry = sanitize_incoming(body, &rows[index], url_verdict(body));
            validate(&entry)?;
            entry["artifactId"] = json!(artifact_id_from_url(entry["url"].as_str()));
            entry["updatedAt"] = json!(super::current_iso());
            rows[index] = entry.clone();
            commit_view(app, roots, &rows, &entry, 200)
        }
        Route::DocsEntryDelete => {
            let removed = rows.remove(index);
            let view = view_entry(app, roots, &rows, &removed)?;
            save(root, &rows).map_err(ReplyError::storage)?;
            Ok((200, json!({ "ok": true, "removed": view })))
        }
        Route::DocsStartPost | Route::DocsStopPost => {
            let entry = rows[index].clone();
            // Resolve fallible view inputs before starting or stopping a process.
            let mut public = view_entry(app, roots, &rows, &entry)?;
            let commit = |next: &Value| {
                rows[index] = next.clone();
                save(root, &rows)
            };
            let next = if route == Route::DocsStartPost {
                process::start(root, &entry, commit)
            } else {
                process::stop(root, &entry, commit)
            }
            .map_err(|error| ReplyError::new(error.status, error.message))?;
            for key in [
                "pid",
                "pidSource",
                "status",
                "startedAt",
                "stoppedAt",
                "logFile",
            ] {
                if let Some(value) = next.get(key) {
                    public[key] = value.clone();
                }
            }
            Ok((200, public))
        }
        Route::DocsLogGet => {
            let text = if rows[index]["kind"] == "service" {
                process::tail(root, &rows[index])
                    .map_err(|error| ReplyError::new(error.status, error.message))?
            } else {
                String::new()
            };
            Ok((
                200,
                json!(if text.is_empty() {
                    "(no log yet)".to_owned()
                } else {
                    text
                }),
            ))
        }
        _ => unreachable!("registry route"),
    }
}

async fn probe_port(port: u16) -> bool {
    matches!(
        tokio::time::timeout(
            Duration::from_secs(2),
            tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port))
        )
        .await,
        Ok(Ok(_))
    )
}

async fn listener_pid(port: u16) -> Option<u32> {
    #[cfg(not(unix))]
    {
        let _ = port;
        None
    }
    #[cfg(unix)]
    {
        let mut command = tokio::process::Command::new("lsof");
        command.args(["-nP", &format!("-tiTCP:{port}"), "-sTCP:LISTEN"]);
        command.stdin(std::process::Stdio::null());
        command.kill_on_drop(true);
        let output = tokio::time::timeout(Duration::from_secs(3), command.output())
            .await
            .ok()?
            .ok()?;
        if !output.status.success() {
            return None;
        }
        std::str::from_utf8(&output.stdout)
            .ok()?
            .lines()
            .next()?
            .trim()
            .parse()
            .ok()
    }
}

pub(super) async fn refresh(app: &Arc<App>) -> Result<(), String> {
    let root = app.data_root.clone();
    let rows = tokio::task::spawn_blocking(move || load(&root))
        .await
        .map_err(|error| error.to_string())??;
    let updates: Vec<_> = stream::iter(rows.into_iter().filter(|row| row["kind"] == "service"))
        .map(|row| async move {
            let port = row["port"]
                .as_u64()
                .and_then(|n| u16::try_from(n).ok())
                .or_else(|| Url::parse(row["url"].as_str()?).ok()?.port())
                .filter(|n| *n != 0);
            let Some(port) = port else {
                return (row, json!({"status":"unknown"}));
            };
            let up = probe_port(port).await;
            let now = super::current_iso();
            let mut patch =
                json!({"status":if up {"up"} else {"down"}, "port":port, "lastCheckAt":now});
            if up {
                patch["lastUpAt"] = json!(now);
                if row["pidSource"] != "spawned" {
                    if let Some(pid) = listener_pid(port).await {
                        patch["pid"] = json!(pid);
                        patch["pidSource"] = json!("observed");
                    }
                }
            }
            (row, patch)
        })
        .buffer_unordered(16)
        .collect()
        .await;
    if updates.is_empty() {
        return Ok(());
    }
    let app = app.clone();
    tokio::task::spawn_blocking(move || {
        let _guard = app.docs_memory_write.blocking_lock();
        let mut rows = load(&app.data_root)?;
        let mut changed = false;
        for (prior, patch) in updates {
            // A result measured before a registry edit cannot overwrite it.
            if let Some(row) = rows.iter_mut().find(|row| **row == prior) {
                for (key, value) in patch.as_object().unwrap() {
                    if row[key] != *value {
                        row[key] = value.clone();
                        changed = true;
                    }
                }
            }
        }
        if changed {
            save(&app.data_root, &rows)?;
        }
        Ok(())
    })
    .await
    .map_err(|error| error.to_string())?
}

pub(super) async fn run(app: Arc<App>) {
    let mut tick = tokio::time::interval(PROBE_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        if let Err(error) = refresh(&app).await {
            eprintln!("[multicc/docs-registry] probe: {error}");
        }
    }
}
