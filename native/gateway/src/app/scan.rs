//! `GET/HEAD /api/scan/history`, retired from `src/routes/scan.js`.
//!
//! The query rule — `parseInt(req.query.limit, 10) || 20` — is
//! `multicc_core::system_info::scan_history_limit`. The ring itself is Node's
//! in-memory classify state, so the native host operation applies the `maxPasses` cap and
//! calls the live array’s `slice(0, limit)` (including negative limits) and answers `{ seq, kept, passes }`; this side reassembles and
//! validates that DTO. See `src/routes/host-read-host.js`.

use axum::body::Body;
use axum::http::Response;
use multicc_core::http_gate::query_value;
use multicc_core::system_info;
use serde_json::{json, Value};

use crate::app::express::{self, RequestCtx};
use crate::host_port;

/// The host port the Node child serves (`src/routes/host-read-host.js`).
const HOST_PATH: &str = "/api/__host/scan-history";

fn unavailable(ctx: &RequestCtx) -> Response<Body> {
    express::json(
        ctx,
        503,
        &json!({
            "error": "扫描历史接口尚未就绪，请更新原生模块",
            "code": "rust_backend_unavailable",
        }),
        &[],
    )
}

/// `GET /api/scan/history`.
pub async fn history(ctx: &RequestCtx, host: u16) -> Response<Body> {
    let limit = system_info::scan_history_limit(&query_value(&ctx.original_url, "limit"));
    let answer = host_port::call(
        host,
        HOST_PATH,
        &json!({ "op": "snapshot", "limit": limit }),
    )
    .await;
    match answer {
        // seq/kept are counts, passes the sliced ring; anything else is a
        // stale Node and gets the standard unavailable shape.
        Ok(value)
            if value.get("seq").is_some_and(Value::is_number)
                && value.get("kept").is_some_and(Value::is_number)
                && value.get("passes").is_some_and(Value::is_array) =>
        {
            express::json(
                ctx,
                200,
                &json!({
                    "seq": value["seq"],
                    "kept": value["kept"],
                    "passes": value["passes"],
                }),
                &[],
            )
        }
        Ok(_) => unavailable(ctx),
        Err(_) => unavailable(ctx),
    }
}

/// Bounded scan history. The classifier records finished passes in this store.
#[derive(Default)]
pub struct ScanHistory {
    state: std::sync::Mutex<HistoryState>,
}

#[derive(Default)]
struct HistoryState {
    sequence: u64,
    passes: std::collections::VecDeque<Value>,
    active: Option<ScanJobStatus>,
    latest: Option<ScanJobStatus>,
}

#[derive(Clone)]
pub struct ScanJobStatus {
    pub id: String,
    pub state: &'static str,
    pub root: String,
    pub scanned_files: u64,
    pub scanned_bytes: u64,
    pub reason: Option<String>,
    pub pass: Option<u64>,
    pub started_at: u64,
    pub finished_at: Option<u64>,
}

impl ScanJobStatus {
    fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "state": self.state,
            "root": self.root,
            "scannedFiles": self.scanned_files,
            "scannedBytes": self.scanned_bytes,
            "reason": self.reason,
            "pass": self.pass,
            "startedAt": self.started_at,
            "finishedAt": self.finished_at,
        })
    }
}

impl ScanHistory {
    pub fn record(&self, pass: Value) -> u64 {
        let mut state = self.state.lock().unwrap();
        let Some(mut pass) = pass.as_object().cloned() else {
            return state.sequence;
        };
        state.sequence = state.sequence.saturating_add(1);
        pass.insert("pass".into(), json!(state.sequence));
        if let Some(decisions) = pass.get_mut("decisions").and_then(Value::as_array_mut) {
            if decisions.len() > 400 {
                decisions.truncate(400);
                pass.insert("decisionsTruncated".into(), Value::Bool(true));
            }
        }
        state.passes.push_front(Value::Object(pass));
        state.passes.truncate(100);
        state.sequence
    }

    pub fn start_job(&self, root: &std::path::Path) -> ScanJobStatus {
        let now = multicc_core::auth_runtime::now_ms().max(0.0) as u64;
        let mut state = self.state.lock().unwrap();
        let id = format!("scan-{now}-{}", state.sequence.saturating_add(1));
        let job = ScanJobStatus {
            id,
            state: "running",
            root: root.to_string_lossy().into_owned(),
            scanned_files: 0,
            scanned_bytes: 0,
            reason: None,
            pass: None,
            started_at: now,
            finished_at: None,
        };
        state.active = Some(job.clone());
        state.latest = Some(job.clone());
        job
    }

    pub fn update_progress(&self, id: &str, files: u64, bytes: u64) {
        let mut state = self.state.lock().unwrap();
        if let Some(job) = state.active.as_mut().filter(|j| j.id == id) {
            job.scanned_files = files;
            job.scanned_bytes = bytes;
            state.latest = Some(job.clone());
        }
    }

    pub fn finish_job(&self, id: &str, files: u64, bytes: u64, reason: Option<&str>) -> u64 {
        let now = multicc_core::auth_runtime::now_ms().max(0.0) as u64;
        let mut state = self.state.lock().unwrap();
        state.sequence = state.sequence.saturating_add(1);
        let seq = state.sequence;
        let (root, started_at) = state
            .active
            .as_ref()
            .filter(|j| j.id == id)
            .map(|j| (j.root.clone(), j.started_at))
            .unwrap_or_else(|| (String::new(), now));
        let job = ScanJobStatus {
            id: id.to_owned(),
            state: if reason.is_some() {
                "failed"
            } else {
                "completed"
            },
            root: root.clone(),
            scanned_files: files,
            scanned_bytes: bytes,
            reason: reason.map(str::to_owned),
            pass: Some(seq),
            started_at,
            finished_at: Some(now),
        };
        if state.active.as_ref().is_some_and(|j| j.id == id) {
            state.active = None;
        }
        state.latest = Some(job);
        let pass = json!({
            "pass": seq,
            "kind": "workspace-scan",
            "root": root,
            "scannedFiles": files,
            "scannedBytes": bytes,
            "reason": reason,
            "startedAt": started_at,
            "finishedAt": now,
            "decisions": [],
        });
        state.passes.push_front(pass);
        state.passes.truncate(100);
        seq
    }

    pub fn status_snapshot(&self) -> Value {
        let state = self.state.lock().unwrap();
        json!({
            "running": state.active.is_some(),
            "seq": state.sequence,
            "kept": state.passes.len(),
            "active": state.active.as_ref().map(ScanJobStatus::to_json),
            "latest": state.latest.as_ref().map(ScanJobStatus::to_json),
        })
    }

    fn snapshot(&self, limit: f64) -> Value {
        let state = self.state.lock().unwrap();
        let kept = state.passes.len();
        let take = if limit < 0.0 {
            kept.saturating_sub((-limit) as usize)
        } else {
            (limit as usize).min(kept)
        };
        json!({
            "seq": state.sequence,
            "kept": kept,
            "passes": state.passes.iter().take(take).collect::<Vec<_>>(),
        })
    }
}

pub fn local_history(ctx: &RequestCtx, history: &ScanHistory) -> Response<Body> {
    let limit = system_info::scan_history_limit(&query_value(&ctx.original_url, "limit"));
    express::json(ctx, 200, &history.snapshot(limit), &[])
}

pub fn local_status(ctx: &RequestCtx, history: &ScanHistory) -> Response<Body> {
    express::json(ctx, 200, &history.status_snapshot(), &[])
}

pub async fn local_run(
    app: &std::sync::Arc<crate::app::App>,
    ctx: &RequestCtx,
    body: &Value,
) -> Response<Body> {
    let requested = body
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let root = match requested {
        Some(raw) => {
            let candidate = std::path::PathBuf::from(raw);
            if !candidate.is_absolute() {
                return express::json(
                    ctx,
                    400,
                    &json!({"error":"scan path must be absolute"}),
                    &[],
                );
            }
            match candidate.canonicalize() {
                Ok(dir) if dir.is_dir() => dir,
                _ => {
                    return express::json(
                        ctx,
                        400,
                        &json!({"error":"scan path is not an accessible directory"}),
                        &[],
                    )
                }
            }
        }
        None => app.package_root.clone(),
    };
    let job = app.scan_history.start_job(&root);
    let job_id = job.id.clone();
    let app_bg = std::sync::Arc::clone(app);
    tokio::spawn(async move {
        let scan_root = root.clone();
        let app_prog = std::sync::Arc::clone(&app_bg);
        let progress_id = job_id.clone();
        let outcome = tokio::task::spawn_blocking(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            let mut budget = ScanBudget {
                deadline,
                files: 0,
                bytes: 0,
            };
            let reason =
                budget.tree_with_progress(scan_root, ".multicc-worktrees", |files, bytes| {
                    app_prog
                        .scan_history
                        .update_progress(&progress_id, files, bytes);
                });
            (budget.files, budget.bytes, reason)
        })
        .await;
        match outcome {
            Ok((files, bytes, reason)) => {
                app_bg
                    .scan_history
                    .finish_job(&job_id, files, bytes, reason);
            }
            Err(_) => {
                app_bg
                    .scan_history
                    .finish_job(&job_id, 0, 0, Some("scan-worker-failed"));
            }
        }
    });
    express::json(ctx, 202, &json!({"ok":true,"job":job.to_json()}), &[])
}

/// Inspect bounded filesystem facts for workspace registration. Caller owns
/// authorization, canonical-root selection and the trusted Git invocation.
pub async fn directory_suitability(
    root: std::path::PathBuf,
    worktree_dir: String,
    git_files: Option<Vec<u8>>,
) -> std::io::Result<Option<&'static str>> {
    tokio::task::spawn_blocking(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        let mut budget = ScanBudget {
            deadline,
            files: 0,
            bytes: 0,
        };
        match git_files {
            Some(files) => budget.git_files(&root, &files),
            None => budget.tree(root, &worktree_dir),
        }
    })
    .await
    .map_err(std::io::Error::other)
}

struct ScanBudget {
    deadline: std::time::Instant,
    files: u64,
    bytes: u64,
}

impl ScanBudget {
    fn count(&mut self, length: u64) -> Option<&'static str> {
        self.files += 1;
        self.bytes = self.bytes.saturating_add(length);
        if self.files > 50_000 {
            Some("too-many-files")
        } else if self.bytes > 2 * 1024 * 1024 * 1024 {
            Some("too-large")
        } else {
            None
        }
    }

    fn git_files(&mut self, root: &std::path::Path, records: &[u8]) -> Option<&'static str> {
        use std::path::{Component, Path};
        for raw in records
            .split(|byte| *byte == 0)
            .filter(|raw| !raw.is_empty())
        {
            if std::time::Instant::now() > self.deadline {
                return Some("scan-timeout");
            }
            #[cfg(unix)]
            let path = {
                use std::os::unix::ffi::OsStrExt;
                Path::new(std::ffi::OsStr::from_bytes(raw))
            };
            #[cfg(not(unix))]
            let Ok(path) = std::str::from_utf8(raw).map(Path::new) else {
                continue;
            };
            if !path
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
            {
                continue;
            }
            let Some(stat) = root
                .join(path)
                .canonicalize()
                .ok()
                .filter(|path| path.starts_with(root))
                .and_then(|path| path.metadata().ok())
                .filter(|stat| stat.is_file())
            else {
                continue;
            };
            if let Some(reason) = self.count(stat.len()) {
                return Some(reason);
            }
        }
        None
    }

    fn tree(&mut self, root: std::path::PathBuf, worktree_dir: &str) -> Option<&'static str> {
        self.tree_with_progress(root, worktree_dir, |_, _| {})
    }

    fn tree_with_progress(
        &mut self,
        root: std::path::PathBuf,
        worktree_dir: &str,
        mut on_progress: impl FnMut(u64, u64),
    ) -> Option<&'static str> {
        let mut dirs = vec![root];
        while let Some(dir) = dirs.pop() {
            if std::time::Instant::now() > self.deadline {
                return Some("scan-timeout");
            }
            let Ok(entries) = std::fs::read_dir(dir) else {
                continue;
            };
            for entry in entries {
                if std::time::Instant::now() > self.deadline {
                    return Some("scan-timeout");
                }
                let Ok(entry) = entry else { continue };
                if entry.file_name() == ".git" || entry.file_name() == worktree_dir {
                    continue;
                }
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                if kind.is_dir() {
                    let child = entry.path();
                    if !child.join(".git").exists() {
                        dirs.push(child);
                    }
                } else if kind.is_file() {
                    if let Some(reason) =
                        self.count(entry.metadata().map(|stat| stat.len()).unwrap_or(0))
                    {
                        on_progress(self.files, self.bytes);
                        return Some(reason);
                    }
                    if self.files.is_multiple_of(16) {
                        on_progress(self.files, self.bytes);
                    }
                }
            }
        }
        on_progress(self.files, self.bytes);
        None
    }
}
