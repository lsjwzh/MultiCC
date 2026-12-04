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
                        return Some(reason);
                    }
                }
            }
        }
        None
    }
}
