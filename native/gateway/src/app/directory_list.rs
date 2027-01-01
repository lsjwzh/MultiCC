//! The standalone directory card reads both StateStore tables and local Git refs.
use std::{
    collections::HashMap,
    ffi::OsStr,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::{Duration, Instant},
};

use multicc_core::{
    directory_routes::{counts_for, with_fields},
    durable_state,
    js::{self, JsValue},
    session_records::RecordTables,
};
use serde_json::{json, Value};
use tokio::sync::Mutex;

pub(crate) use super::directory_routes::{
    ensure_workspace_directory, initialize as initialize_directories, WorkspaceError,
};

#[path = "directory_worktrees.rs"]
mod worktrees;
pub(super) use worktrees::repo_lock;
pub(crate) use worktrees::{
    create_worktree, detach_worktree, prepare_worktree_migration, remove_worktree,
    remove_worktree_report, restore_worktree, restore_worktree_with_sync, validate_worktree,
    OrphanScanner, WorktreeMigration, WorktreeRemovalError,
};

/// Compare ownership claims only. Keep record revision checks byte-exact.
pub(crate) fn same_worktree_path(left: &Value, right: &Value) -> bool {
    match (left.as_str(), right.as_str()) {
        (Some(a), Some(b)) => multicc_core::worktree_sync::same_worktree_path(a, b),
        _ => left == right,
    }
}

const PUSH_FRESH_TTL: Duration = Duration::from_secs(60);
const PUSH_STALE_TTL: Duration = Duration::from_secs(600);

#[derive(Clone)]
struct PushEntry {
    at: Instant,
    state: Value,
    pending: bool,
}

#[derive(Default)]
pub(super) struct PushStates {
    pub(super) operations: super::repo_operations::Operations,
    entries: Arc<Mutex<HashMap<(PathBuf, String), PushEntry>>>,
}

impl PushStates {
    pub(super) async fn invalidate(&self, path: &Path) {
        self.entries
            .lock()
            .await
            .retain(|(repo, _), _| repo != path);
    }

    async fn get(app: &Arc<super::App>, path: &Path, branch: &str) -> Value {
        let key = (path.to_owned(), branch.to_owned());
        {
            let mut entries = app.git_push_states.entries.lock().await;
            entries.retain(|_, entry| entry.pending || entry.at.elapsed() < PUSH_STALE_TTL);
            if let Some(entry) = entries.get_mut(&key) {
                if entry.pending || entry.at.elapsed() < PUSH_FRESH_TTL {
                    return entry.state.clone();
                }
                // Stale-while-revalidate: serve cached state immediately and
                // coalesce a single background refresh.
                entry.pending = true;
                let stale = entry.state.clone();
                let app_bg = Arc::clone(app);
                let path_bg = path.to_owned();
                let branch_bg = branch.to_owned();
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    handle.spawn(async move {
                        let _queued = app_bg.git_push_states.operations.depth.enter();
                        let operation = app_bg.git_push_states.operations.start(&path_bg);
                        let state = push_state(&path_bg, &branch_bg).await;
                        if let Some(operation) = operation {
                            operation.finish();
                        }
                        app_bg.git_push_states.entries.lock().await.insert(
                            (path_bg, branch_bg),
                            PushEntry {
                                at: Instant::now(),
                                state,
                                pending: false,
                            },
                        );
                    });
                } else {
                    entry.pending = false;
                }
                return stale;
            }
        }
        let _queued = app.git_push_states.operations.depth.enter();
        let operation = app.git_push_states.operations.start(path);
        let state = push_state(path, branch).await;
        if let Some(operation) = operation {
            operation.finish();
        }
        let mut entries = app.git_push_states.entries.lock().await;
        entries.insert(
            key,
            PushEntry {
                at: Instant::now(),
                state: state.clone(),
                pending: false,
            },
        );
        state
    }
}

pub(crate) async fn git(cwd: &Path, args: &[&str]) -> Option<String> {
    git_run(cwd, args)
        .await
        .ok()
        .map(|text| text.trim().to_owned())
}

pub(super) async fn git_run(cwd: &Path, args: &[&str]) -> Result<String, String> {
    let output = git_output(cwd, args).await?;
    Ok(String::from_utf8_lossy(&output).into_owned())
}

pub(super) async fn git_output(cwd: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    git_output_with_env(cwd, args, &[]).await
}

pub(super) async fn git_output_with_env(
    cwd: &Path,
    args: &[&str],
    env: &[(&str, &OsStr)],
) -> Result<Vec<u8>, String> {
    let child = tokio::process::Command::from(multicc_core::git_binary::command_in(cwd))
        .args(["--no-optional-locks", "-c", "core.fsmonitor=false"])
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .envs(env.iter().copied())
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|err| format!("无法运行 Git: {err}"))?;
    let out = tokio::time::timeout(Duration::from_secs(120), child.wait_with_output())
        .await
        .map_err(|_| "Git 操作超时".to_owned())?
        .map_err(|err| err.to_string())?;
    if out.status.success() {
        return Ok(out.stdout);
    }
    let message = String::from_utf8_lossy(&out.stderr);
    if message.trim().is_empty() {
        Err(format!("Git 操作失败 ({})", out.status))
    } else {
        Err(message.trim().to_owned())
    }
}

pub(super) async fn base_branch(path: &Path) -> String {
    git(path, &["symbolic-ref", "--short", "HEAD"])
        .await
        .unwrap_or_else(|| "main".into())
}

async fn count(path: &Path, range: &str) -> u64 {
    git(path, &["rev-list", "--count", range, "--"])
        .await
        .and_then(|n| n.parse().ok())
        .unwrap_or_default()
}

pub(super) async fn push_state(path: &Path, requested: &str) -> Value {
    if !path.is_dir() {
        return json!({"available":false,"hasRemote":false,"ahead":0,"behind":0,"dirty":0,"reason":"not-a-git-repository"});
    }
    let has_dot_git = path.join(".git").exists();
    if !has_dot_git
        && git(path, &["rev-parse", "--is-inside-work-tree"])
            .await
            .as_deref()
            != Some("true")
    {
        return json!({"available":false,"hasRemote":false,"ahead":0,"behind":0,"dirty":0,"reason":"not-a-git-repository"});
    }
    let branch = if requested.is_empty() {
        base_branch(path).await
    } else {
        requested.to_owned()
    };
    let local_ref = format!("refs/heads/{branch}");
    let show_ref_args = ["show-ref", "--verify", "--quiet", &local_ref];
    let (dirty_out, local_exists, remotes_out) = tokio::join!(
        git(path, &["status", "--porcelain"]),
        git(path, &show_ref_args),
        git(path, &["remote"]),
    );
    let dirty = dirty_out.unwrap_or_default().lines().count();
    if local_exists.is_none() {
        return json!({"available":false,"hasRemote":false,"ahead":0,"behind":0,"dirty":dirty,"reason":"no-branch"});
    }
    let remotes = remotes_out.unwrap_or_default();
    let Some(first) = remotes.lines().next() else {
        return json!({"available":true,"hasRemote":false,"branch":branch,"ahead":0,"behind":0,"dirty":dirty,"reason":"no-remote"});
    };
    let remote_key = format!("branch.{branch}.remote");
    let merge_key = format!("branch.{branch}.merge");
    let upstream_args = ["for-each-ref", "--format=%(upstream:short)", &local_ref];
    let remote_args = ["config", "--get", &remote_key];
    let merge_args = ["config", "--get", &merge_key];
    let (upstream_out, configured_remote, configured_merge) = tokio::join!(
        git(path, &upstream_args),
        git(path, &remote_args),
        git(path, &merge_args),
    );
    let upstream = upstream_out.unwrap_or_default();
    let configured = !upstream.is_empty()
        && configured_remote
            .as_deref()
            .zip(configured_merge.as_deref())
            .filter(|(remote, _)| remotes.lines().any(|name| name == *remote))
            .and_then(|(_, merge)| merge.strip_prefix("refs/heads/"))
            .is_some();
    let (remote, remote_branch) = if configured {
        (
            configured_remote.as_deref().unwrap_or(first),
            configured_merge
                .as_deref()
                .and_then(|r| r.strip_prefix("refs/heads/"))
                .unwrap_or(&branch),
        )
    } else {
        (
            if remotes.lines().any(|r| r == "origin") {
                "origin"
            } else {
                first
            },
            branch.as_str(),
        )
    };
    let remote_ref = format!("refs/remotes/{remote}/{remote_branch}");
    let exists = git(
        path,
        &["rev-parse", "--verify", "--end-of-options", &remote_ref],
    )
    .await
    .is_some();
    let (ahead, behind) = if exists {
        let range = format!("{remote_ref}...{local_ref}");
        let counts = git(path, &["rev-list", "--left-right", "--count", &range, "--"])
            .await
            .unwrap_or_default();
        let mut parts = counts
            .split_whitespace()
            .filter_map(|n| n.parse::<u64>().ok());
        let behind = parts.next().unwrap_or(0);
        let ahead = parts.next().unwrap_or(0);
        (ahead, behind)
    } else {
        (count(path, &local_ref).await, 0)
    };
    json!({"available":true,"hasRemote":true,"branch":branch,"remote":remote,"remoteBranch":remote_branch,
        "upstream":(!upstream.is_empty()).then_some(&upstream),"upstreamConfigured":configured,
        "remoteBranchExists":exists,"ahead":ahead,"behind":behind,"dirty":dirty})
}

/// Read both record tables from the shared owner before awaiting other work.
pub(crate) async fn read_records<T: Send + 'static>(
    app: &super::App,
    read: impl FnOnce(&RecordTables) -> T + Send + 'static,
) -> Result<T, String> {
    let owner = app.session_records()?;
    tokio::task::spawn_blocking(move || owner.read(read))
        .await
        .map_err(|err| err.to_string())?
}

pub(super) fn directory_json(row: &JsValue) -> Value {
    let mut value = js::to_serde(row);
    if let Value::Object(fields) = &mut value {
        // 03 stores unfinished resource cleanup on the durable parent row.
        fields.shift_remove("_pendingSessionCleanup");
    }
    value
}

pub(crate) async fn record_snapshot(app: &super::App) -> Result<(Vec<Value>, Vec<Value>), String> {
    read_records(app, |tables| {
        (
            tables.directories.values().map(directory_json).collect(),
            tables.sessions.values().map(js::to_serde).collect(),
        )
    })
    .await
}

/// Compatibility read for callers outside the directory lifecycle. Gateway
/// directory and workspace operations use read_records or record_snapshot.
pub(crate) fn records(path: &Path) -> Result<Vec<Value>, String> {
    let rows = match durable_state::load_or_recover(path)? {
        Some(JsValue::Array(rows)) => rows,
        None => return Ok(vec![]),
        _ => return Err("invalid record table".into()),
    };
    // Restore the same insertion-ordered Map as the host, including replacement
    // of duplicate IDs present in older state files.
    let mut indexed = HashMap::new();
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let id = js::js_to_string(row.get("id").unwrap_or(&JsValue::Undefined));
        let pos = *indexed.entry(id).or_insert(out.len());
        let value = js::to_serde(&row);
        if pos == out.len() {
            out.push(value);
        } else {
            out[pos] = value;
        }
    }
    Ok(out)
}

pub async fn list(app: &Arc<super::App>) -> Result<Value, String> {
    use futures_util::stream::{self, StreamExt};
    let dirs = read_records(app, |tables| {
        tables
            .directories
            .values()
            .map(|row| {
                let dir = directory_json(row);
                let counts = dir["id"].as_str().map_or_else(
                    || counts_for(&[]),
                    |id| tables.sessions.directory_counts(id),
                );
                with_fields(&dir, vec![("counts", counts)])
            })
            .collect::<Vec<_>>()
    })
    .await?;
    let targets: Vec<(PathBuf, String)> = dirs
        .iter()
        .map(|dir| {
            (
                PathBuf::from(dir["path"].as_str().unwrap_or_default()),
                dir["baseBranch"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect();
    let states: Vec<Value> = stream::iter(targets.into_iter().map(|(path, branch)| {
        let app = app.clone();
        async move { PushStates::get(&app, &path, &branch).await }
    }))
    .buffered(6)
    .collect()
    .await;
    let mut result = Vec::with_capacity(dirs.len());
    for (dir, state) in dirs.into_iter().zip(states) {
        result.push(with_fields(&dir, vec![("pushState", state)]));
    }
    Ok(Value::Array(result))
}
