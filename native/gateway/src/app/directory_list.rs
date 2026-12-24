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
    ensure_workspace_directory, initialize as initialize_directories,
};

#[path = "directory_worktrees.rs"]
mod worktrees;
pub(super) use worktrees::repo_lock;
pub(crate) use worktrees::{
    create_worktree, detach_worktree, prepare_worktree_migration, remove_worktree,
    remove_worktree_report, restore_worktree, validate_worktree, OrphanScanner, WorktreeMigration,
};

#[derive(Default)]
pub(super) struct PushStates {
    pub(super) operations: super::repo_operations::Operations,
    entries: Mutex<HashMap<(PathBuf, String), (Instant, Value)>>,
}

impl PushStates {
    pub(super) async fn invalidate(&self, path: &Path) {
        self.entries
            .lock()
            .await
            .retain(|(repo, _), _| repo != path);
    }

    async fn get(&self, path: &Path, branch: &str) -> Value {
        let key = (path.to_owned(), branch.to_owned());
        {
            let mut entries = self.entries.lock().await;
            entries.retain(|_, (at, _)| at.elapsed() < Duration::from_secs(10));
            if let Some((_, state)) = entries.get(&key) {
                return state.clone();
            }
        }
        let _queued = self.operations.depth.enter();
        let operation = self.operations.start(path);
        let state = push_state(path, branch).await;
        if let Some(operation) = operation {
            operation.finish();
        }
        let mut entries = self.entries.lock().await;
        entries.insert(key, (Instant::now(), state.clone()));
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
    let child = tokio::process::Command::new(multicc_core::git_binary::git_program())
        .current_dir(cwd)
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
    if git(path, &["rev-parse", "--is-inside-work-tree"])
        .await
        .as_deref()
        != Some("true")
    {
        return json!({"available":false,"hasRemote":false,"ahead":0,"behind":0,"dirty":0,"reason":"not-a-git-repository"});
    }
    let dirty = git(path, &["status", "--porcelain"])
        .await
        .unwrap_or_default()
        .lines()
        .count();
    let branch = if requested.is_empty() {
        base_branch(path).await
    } else {
        requested.to_owned()
    };
    let local_ref = format!("refs/heads/{branch}");
    if git(path, &["show-ref", "--verify", "--quiet", &local_ref])
        .await
        .is_none()
    {
        return json!({"available":false,"hasRemote":false,"ahead":0,"behind":0,"dirty":dirty,"reason":"no-branch"});
    }
    let remotes = git(path, &["remote"]).await.unwrap_or_default();
    let Some(first) = remotes.lines().next() else {
        return json!({"available":true,"hasRemote":false,"branch":branch,"ahead":0,"behind":0,"dirty":dirty,"reason":"no-remote"});
    };
    let upstream = git(
        path,
        &["for-each-ref", "--format=%(upstream:short)", &local_ref],
    )
    .await
    .unwrap_or_default();
    let configured_remote = git(
        path,
        &["config", "--get", &format!("branch.{branch}.remote")],
    )
    .await;
    let configured_merge = git(
        path,
        &["config", "--get", &format!("branch.{branch}.merge")],
    )
    .await;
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
        (
            count(path, &format!("{remote_ref}..{local_ref}")).await,
            count(path, &format!("{local_ref}..{remote_ref}")).await,
        )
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
        async move { app.git_push_states.get(&path, &branch).await }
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
