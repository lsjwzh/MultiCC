use super::{creation, millis, session_run_state, shared, text, truth, App, Failure, Result};
use crate::{
    app::{directory_list, docs_memory_routes},
    ws_chat_native::lifecycle,
};
use multicc_core::{
    docs_memory_routes::{find_blocking_service, WorktreeServiceBlocker, WORKTREE_SUBDIR},
    js, mutagen_runtime, orchestration_store, service_routes,
    task_store::TaskStore,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    net::{Ipv4Addr, SocketAddr, TcpStream},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

const SESSION_FENCE: &str = "task-employee:session-fence";

#[derive(Clone, Copy)]
enum Operation {
    Hibernate,
    Restore,
}

impl Operation {
    fn transition(self) -> &'static str {
        match self {
            Self::Hibernate => "hibernating",
            Self::Restore => "thawing",
        }
    }

    fn completed(self) -> (&'static str, &'static str) {
        match self {
            Self::Hibernate => ("hibernated", "hibernated"),
            Self::Restore => ("awake", "resident"),
        }
    }
}

pub(super) fn env_number(name: &str, default: u64) -> Result<u64> {
    match std::env::var(name) {
        Ok(value) => value.parse().map_err(|_| format!("invalid {name}").into()),
        Err(std::env::VarError::NotPresent) => Ok(default),
        Err(error) => Err(format!("invalid {name}: {error}").into()),
    }
}

fn eligible(record: &Value) -> bool {
    record["kind"] == "chat"
        && truth(&record["taskBoundTaskId"])
        && ![
            "workspaceOwnerSessionId",
            "taskExecutionSlot",
            "ephemeral",
            "experimental",
            "experimentalMode",
            "loginFlow",
            "rebaseInProgress",
            "mergeInProgress",
        ]
        .iter()
        .any(|key| truth(&record[*key]))
        && !matches!(
            text(&record["type"]),
            "aux" | "gateway" | "worker" | "system" | "commander"
        )
        && !record["triggers"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|trigger| truth(&trigger["enabled"]))
        && !record["conflicts"]
            .as_array()
            .is_some_and(|conflicts| !conflicts.is_empty())
        && !matches!(
            text(session_run_state(record)),
            "running" | "queued" | "waiting" | "background"
        )
        && record["taskState"]["queueState"] != "running"
}

fn busy() -> Failure {
    Failure::new(409, "workspace_busy", "工作区正在使用")
}

pub(super) fn pause_failure(error: String) -> Failure {
    match error.as_str() {
        "session is still active" => busy(),
        "session not found" => Failure::new(404, "session_not_found", "会话不存在"),
        _ => error.into(),
    }
}

async fn snapshot(app: &App) -> Result<(Vec<Value>, Vec<Value>)> {
    let owner = app.session_records()?;
    Ok(tokio::task::spawn_blocking(move || {
        owner.read(|tables| {
            (
                tables.sessions.values().map(js::to_serde).collect(),
                tables.directories.values().map(js::to_serde).collect(),
            )
        })
    })
    .await
    .map_err(|error| error.to_string())??)
}

pub(super) async fn idle(app: &App, session: &str) -> Result<()> {
    let live = lifecycle::live(app, session).await;
    if ["streaming", "working", "queued", "background"]
        .iter()
        .any(|key| truth(&live[*key]))
    {
        return Err(busy());
    }
    let root = app.data_root.clone();
    let session = session.to_owned();
    tokio::task::spawn_blocking(move || queue_idle(&root, &session))
        .await
        .map_err(|error| error.to_string())?
}

pub(super) fn queue_idle(root: &Path, session: &str) -> Result<()> {
    let file = root.join("orchestration.sqlite");
    let queue = js::to_serde(&orchestration_store::chat_queue_snapshot(&file, session)?);
    if truth(&queue["active"]) || multicc_core::task_domain::num(&queue["queued"]) > 0.0 {
        return Err(busy());
    }
    Ok(())
}

fn canonical_workspace_path(raw: &str) -> String {
    let mut current = PathBuf::from(raw);
    let mut tail = Vec::new();
    while !current.exists() {
        let Some(name) = current.file_name() else {
            return raw.to_owned();
        };
        tail.push(name.to_os_string());
        let Some(parent) = current.parent() else {
            return raw.to_owned();
        };
        if parent == current {
            return raw.to_owned();
        }
        current = parent.to_path_buf();
    }
    let Ok(mut resolved) = std::fs::canonicalize(&current) else {
        return raw.to_owned();
    };
    for part in tail.into_iter().rev() {
        resolved.push(part);
    }
    resolved.to_string_lossy().into_owned()
}

async fn active_worktree_service(app: &App, worktree: &Path) -> Option<WorktreeServiceBlocker> {
    let root = app.data_root.clone();
    let worktree = worktree.to_string_lossy().into_owned();
    let cached_routes = app.services.get().map(|runtime| runtime.enabled_routes());
    tokio::task::spawn_blocking(move || {
        let entries = docs_memory_routes::load_docs_registry(&root).ok()?;
        if entries.is_empty() {
            return None;
        }
        let enabled_routes = cached_routes.unwrap_or_else(|| {
            service_routes::Store::load(root.join("service-routes.json"))
                .ok()
                .and_then(|store| {
                    store
                        .list()
                        .get("routes")
                        .and_then(Value::as_array)
                        .cloned()
                })
                .unwrap_or_default()
                .into_iter()
                .filter(|route| route["enabled"] == true)
                .collect()
        });
        find_blocking_service(
            &worktree,
            &entries,
            &enabled_routes,
            canonical_workspace_path,
            |port| {
                let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
                TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok()
            },
            service_routes::process::is_managed_group_alive,
        )
    })
    .await
    .ok()
    .flatten()
}

pub(super) fn reserve(
    store: &mut TaskStore,
    record: &Value,
    base: &str,
    phase: &str,
) -> Result<Value> {
    let session = text(&record["id"]);
    let raw_path = text(&record["worktreePath"]);
    let path = canonical_workspace_path(raw_path);
    let request = format!("air-workspace:{phase}:{session}");
    creation::transaction(store, |store| {
        let binding = creation::get(store, "workspace:binding", session)?;
        let identity = format!("{:x}", Sha256::digest(path.as_bytes()));
        let id = binding["workspaceId"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("ws_{}", &identity[..32]));
        let mut workspace = creation::get(store, "workspace:record", &id)?;
        if workspace.is_null() && binding.is_null() {
            let residency = match text(&record["workspaceState"]) {
                "planned" => "planned",
                "hibernated" | "thawing" => "hibernated",
                _ if phase == "thawing" => "hibernated",
                _ => "resident",
            };
            creation::set(
                store,
                "workspace:record",
                &id,
                &json!({"id":id,"ownerId":session,
                "path":path,"dirId":record["dirId"],"branch":record["branch"],"baseRef":base,
                "residency":residency,"version":1,"pins":[],"createdAt":shared::now()}),
            )?;
        } else {
            let recorded_path = text(&workspace["path"]);
            let same_path = recorded_path == path
                || recorded_path == raw_path
                || canonical_workspace_path(recorded_path) == path;
            if workspace["ownerId"] != session
                || workspace["dirId"] != record["dirId"]
                || workspace["branch"] != record["branch"]
                || !same_path
            {
                return Err(Failure::new(
                    409,
                    "workspace_identity_conflict",
                    "工作区归属已变更",
                ));
            }
            if recorded_path != path {
                workspace["path"] = json!(path);
                workspace["version"] =
                    json!(workspace["version"].as_u64().unwrap_or(0).saturating_add(1));
                creation::set(store, "workspace:record", &id, &workspace)?;
            }
        }
        if binding.is_null() {
            creation::set(
                store,
                "workspace:binding",
                session,
                &json!({"sessionId":session,"workspaceId":id}),
            )?;
        }
        let previous = creation::get(store, "workspace:lease", &id)?;
        if previous["state"] == "reserved"
            && previous["sessionId"] == session
            && previous["requestId"] == request
        {
            store
                .writer_lease_assert_empty(&json!({"workspaceId":id}))
                .map_err(|_| busy())?;
            return Ok(previous);
        }
        let epoch = multicc_core::random_id::random_uuid_v4().map_err(|error| error.to_string())?;
        let result = store.workspace_acquire(&json!({"sessionId":session,"workspaceId":id,
            "epoch":epoch,"requestId":request,"now":shared::now(),
            "executionLimit":env_number("MULTICC_WORKSPACE_RUN_LIMIT",64)?,
            "residentLimit":env_number("MULTICC_WORKSPACE_RESIDENT_LIMIT",128)?,
            "restoreLimit":env_number("MULTICC_WORKSPACE_RESTORE_LIMIT",2)?}));
        result.map_err(|code| {
            if code.starts_with("workspace_") {
                Failure::new(409, code, "当前无法预留工作区")
            } else {
                code.into()
            }
        })
    })
}

fn finish(root: &Path, lease: &Value, residency: Option<&str>) -> Result<()> {
    let mut store = shared::store(root)?;
    creation::transaction(&mut store, |store| {
        let id = text(&lease["workspaceId"]);
        let session = text(&lease["sessionId"]);
        let fence = creation::get(store, SESSION_FENCE, session)?;
        if fence["airWorkspaceLeaseId"] != lease["id"] || fence["sessionId"] != session {
            return Err(busy());
        }
        let mut workspace = creation::get(store, "workspace:record", id)?;
        if let Some(residency) = residency {
            if workspace["ownerId"] != lease["sessionId"] {
                return Err("workspace ownership changed during maintenance"
                    .to_owned()
                    .into());
            }
            if workspace["residency"] != residency {
                workspace["residency"] = json!(residency);
                workspace["version"] =
                    json!(workspace["version"].as_u64().unwrap_or(0).saturating_add(1));
                creation::set(store, "workspace:record", id, &workspace)?;
            }
        }
        store.workspace_transition(
            &json!({"workspaceId":id,"leaseId":lease["id"],"epoch":lease["epoch"],
            "state":"released","now":shared::now(),"fields":{"materializing":false}}),
        )?;
        shared::store_call(
            store,
            json!({"op":"remove","kind":SESSION_FENCE,"id":session}),
        )?;
        Ok(())
    })
}

fn same_workspace(before: &Value, current: &Value) -> bool {
    [
        "id",
        "dirId",
        "worktreePath",
        "branch",
        "taskBoundTaskId",
        "workspaceOwnerSessionId",
    ]
    .iter()
    .all(|key| before[*key] == current[*key])
}

async fn maintain(app: &Arc<App>, record: Value, operation: Operation) -> Result<Value> {
    let app = app.clone();
    tokio::spawn(async move { maintain_paused(&app, record, operation).await })
        .await
        .map_err(|error| error.to_string())?
}

async fn maintain_paused(app: &App, record: Value, operation: Operation) -> Result<Value> {
    let session = text(&record["id"]);
    let dir = directory_list::ensure_workspace_directory(app, text(&record["dirId"])).await?;
    let path = PathBuf::from(text(&record["worktreePath"]));
    let branch = text(&record["branch"]);
    let id = branch
        .strip_prefix("multicc/")
        .filter(|id| *id == session)
        .ok_or_else(|| Failure::new(409, "invalid_worktree_branch", "工作树分支与会话不匹配"))?;
    let parent = path
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| Failure::new(409, "invalid_worktree_path", "工作树路径无效"))?;
    if tokio::fs::canonicalize(parent).await.ok().as_ref() != Some(&dir.path)
        || path.parent().and_then(Path::file_name) != Some(std::ffi::OsStr::new(WORKTREE_SUBDIR))
        || path.file_name() != Some(std::ffi::OsStr::new(id))
    {
        return Err(Failure::new(
            409,
            "invalid_worktree_path",
            "工作树路径与项目不匹配",
        ));
    }
    let policy = match operation {
        Operation::Hibernate => lifecycle::PausePolicy::Idle,
        Operation::Restore => lifecycle::PausePolicy::Restore,
    };
    let (pause, _) = lifecycle::pause_and_wait(app, session, policy)
        .await
        .map_err(pause_failure)?;
    let mutagen_lock = if matches!(operation, Operation::Hibernate) {
        idle(app, session).await?;
        let lock =
            mutagen_runtime::lock_sync_worktree(Some(&app.home_dir), &path, Duration::from_secs(1))
                .await
                .map_err(|error| {
                    let message = format!("无法获取工作区的 Mutagen 同步锁，已跳过休眠：{error}");
                    eprintln!(
                        "[multicc/hibernation] skipping worktree {} ({message})",
                        path.display()
                    );
                    Failure::new(409, "workspace_mutagen_lock_unavailable", message)
                })?;
        Some(lock)
    } else {
        None
    };
    let mutagen_blocker = if mutagen_lock.is_some() && record["workspaceState"] != "hibernating" {
        if let Some(blocker) = active_worktree_service(app, &path).await {
            eprintln!(
                "[multicc/hibernation] skipping worktree {} (occupied by active service {} '{}' [{}])",
                path.display(),
                blocker.id,
                blocker.title,
                blocker.reason
            );
            return Err(Failure::new(
                409,
                "workspace_service_active",
                format!(
                    "工作区正被运行中的服务「{}」占用，已跳过休眠",
                    blocker.title
                ),
            ));
        }
        match mutagen_runtime::worktree_has_sync_session(Some(&app.home_dir), &path).await {
            Ok(false) => None,
            Ok(true) => Some(Failure::new(
                409,
                "workspace_mutagen_linked",
                "工作区仍关联 Mutagen 同步会话，已跳过休眠",
            )),
            Err(error) => Some(Failure::new(
                409,
                "workspace_mutagen_status_unavailable",
                format!("无法确认工作区的 Mutagen 同步状态，已跳过休眠：{error}"),
            )),
        }
    } else {
        None
    };
    let root = app.data_root.clone();
    let prior = record.clone();
    let base = dir.base_branch.clone();
    let lease = tokio::task::spawn_blocking(move || {
        let mut store = shared::store(&root)?;
        creation::transaction(&mut store, |store| {
            let session = text(&prior["id"]);
            let current = creation::get(store, SESSION_FENCE, session)?;
            // The durable fence may already exist when the session still reports awake.
            // Finish an existing transition through the normal recovery path.
            if current.is_null() {
                if let Some(blocker) = mutagen_blocker {
                    eprintln!(
                        "[multicc/hibernation] skipping worktree {} ({})",
                        text(&prior["worktreePath"]),
                        blocker.message
                    );
                    return Err(blocker);
                }
            }
            if !current.is_null() && current["airWorkspacePhase"] != operation.transition() {
                return Err(busy());
            }
            let lease = reserve(store, &prior, &base, operation.transition())?;
            if !current.is_null() && current["airWorkspaceLeaseId"] != lease["id"] {
                return Err(busy());
            }
            creation::set(
                store,
                SESSION_FENCE,
                session,
                &json!({"sessionId":session,"taskId":prior["taskBoundTaskId"],
                "airWorkspacePhase":operation.transition(),"airWorkspaceLeaseId":lease["id"]}),
            )?;
            Ok::<_, Failure>(lease)
        })
    })
    .await
    .map_err(|error| error.to_string())??;
    let transition = operation.transition();
    if matches!(operation, Operation::Hibernate) {
        if let Err(error) = idle(app, session).await {
            let root = app.data_root.clone();
            if record["workspaceState"] != transition {
                tokio::task::spawn_blocking(move || finish(&root, &lease, None))
                    .await
                    .map_err(|error| error.to_string())??;
            }
            return Err(error);
        }
    }
    let expected = record.clone();
    let changed = lifecycle::change_paused(app, session, &pause, move |current, busy| {
        if busy
            || !same_workspace(&expected, current)
            || current["workspaceState"] != expected["workspaceState"]
        {
            return Err("workspace identity changed during maintenance".into());
        }
        current["workspaceState"] = json!(transition);
        current["airWorkspaceMaintenance"] = json!(transition);
        current["workspaceStateUpdatedAt"] = json!(shared::now());
        current["workspaceStateErrorCode"] = Value::Null;
        Ok(())
    })
    .await;
    if let Err(error) = changed {
        let root = app.data_root.clone();
        if record["workspaceState"] != transition {
            tokio::task::spawn_blocking(move || finish(&root, &lease, None))
                .await
                .map_err(|error| error.to_string())??;
        }
        return Err(error.into());
    }
    // After durable preparation the lease is retained on error. Replaying the
    // same operation verifies the identity and uses the existing reservation.
    if matches!(operation, Operation::Hibernate) {
        idle(app, session).await?;
    }
    let result = match operation {
        Operation::Hibernate => directory_list::detach_worktree(&dir.path, &path, branch)
            .await
            .map_err(|err| {
                directory_list::WorkspaceError::from_worktree_error(
                    &dir.name, &dir.path, branch, &path, err,
                )
            })?,
        Operation::Restore => {
            let auto_sync = record["autoSync"] != false;
            let worktree = directory_list::restore_worktree_with_sync(
                &dir.path,
                id,
                &dir.base_branch,
                auto_sync,
            )
            .await
            .map_err(|err| {
                    directory_list::WorkspaceError::from_worktree_error(
                        &dir.name, &dir.path, branch, &path, err,
                    )
                })?;
            let head = directory_list::validate_worktree(&dir.path, &worktree, branch)
                .await
                .map_err(|err| {
                    directory_list::WorkspaceError::from_worktree_error(
                        &dir.name, &dir.path, branch, &worktree, err,
                    )
                })?;
            json!({"worktreePath":worktree,"head":head})
        }
    };
    drop(mutagen_lock);
    let (state, residency) = operation.completed();
    let expected = record.clone();
    let saved = result.clone();
    let root = app.data_root.clone();
    // Leave the transitional session state durable until the checkout and its
    // residency agree. A restart between these writes can repeat the Git step.
    tokio::task::spawn_blocking(move || finish(&root, &lease, Some(residency)))
        .await
        .map_err(|error| error.to_string())??;
    let commit = move |current: &mut Value, busy| {
        if busy || !same_workspace(&expected, current) || current["workspaceState"] != transition {
            return Err("workspace identity changed during maintenance".into());
        }
        if matches!(operation, Operation::Hibernate) {
            current["hibernatedAt"] = json!(shared::now());
            current["hibernateSnapshot"] = saved["snapshot"].clone();
            if saved["removedUnknownIgnored"]
                .as_array()
                .is_some_and(|rows| !rows.is_empty())
            {
                current["hibernateRemovedIgnored"] =
                    json!({"at":shared::now(),"entries":saved["removedUnknownIgnored"]});
            }
        } else {
            current["hibernatedAt"] = Value::Null;
        }
        current["workspaceState"] = json!(state);
        if let Some(fields) = current.as_object_mut() {
            fields.shift_remove("airWorkspaceMaintenance");
        }
        current["workspaceStateUpdatedAt"] = json!(shared::now());
        current["workspaceStateErrorCode"] = Value::Null;
        Ok(())
    };
    let updated = if matches!(operation, Operation::Restore) {
        lifecycle::change_restored_workspace(app, session, &pause, move |_, current, busy| {
            commit(current, busy)
        })
        .await?
    } else {
        lifecycle::change_paused(app, session, &pause, commit).await?
    };
    lifecycle::publish(
        app,
        session,
        json!({"type":"session_updated","sessionId":session,"workspaceState":state}),
    );
    Ok(updated)
}

const RECLAIM_FAILURE_COOLDOWN: Duration = Duration::from_secs(30 * 60);

fn reclaim_failure_cooldowns(
) -> &'static std::sync::Mutex<std::collections::HashMap<String, std::time::Instant>> {
    static COOLDOWNS: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, std::time::Instant>>,
    > = std::sync::OnceLock::new();
    COOLDOWNS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn is_reclaim_skip(error: &Failure) -> bool {
    error.status == 409
        && matches!(
            error.code.as_str(),
            "workspace_busy"
                | "workspace_service_active"
                | "workspace_mutagen_linked"
                | "workspace_mutagen_lock_unavailable"
                | "workspace_mutagen_status_unavailable"
                | "workspace_restore_capacity"
                | "workspace_resident_capacity"
                | "workspace_execution_capacity"
                | "workspace_lease_unavailable"
        )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RestoreError {
    pub(crate) status: u16,
    pub(crate) code: String,
    pub(crate) message: String,
}

impl RestoreError {
    fn from_failure(error: Failure) -> Self {
        let message = if error.message.trim().is_empty() || error.message == "Request failed" {
            error.code.clone()
        } else {
            error.message
        };
        Self {
            status: error.status,
            code: error.code,
            message,
        }
    }
}

impl std::fmt::Display for RestoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.message.is_empty() {
            f.write_str(&self.code)
        } else {
            f.write_str(&self.message)
        }
    }
}

pub(super) async fn reclaim(app: &Arc<App>, request: &Value) -> Result<Value> {
    let directory = request["dirId"].as_str().filter(|dir| !dir.is_empty());
    let force = request["force"] == true;
    let (sessions, directories) = snapshot(app).await?;
    if directory.is_some_and(|id| !directories.iter().any(|dir| dir["id"] == id)) {
        return Err(Failure::new(404, "directory_not_found", "目录不存在"));
    }
    let dir_exists: std::collections::HashMap<&str, bool> = directories
        .iter()
        .filter_map(|dir| {
            let id = dir["id"].as_str()?;
            let path = text(&dir["path"]);
            Some((id, !path.is_empty() && Path::new(path).is_dir()))
        })
        .collect();
    let idle_ms = if force {
        0
    } else {
        env_number("MULTICC_SESSION_HIBERNATE_IDLE_MS", 6 * 60 * 60 * 1000)?
    };
    let limit = env_number("MULTICC_SESSION_HIBERNATE_BATCH_SIZE", 16)?.clamp(1, 64);
    let now = shared::now();
    let mut candidates = sessions
        .iter()
        .filter(|record| {
            if directory.is_some_and(|id| record["dirId"] != id)
                || !eligible(record)
                || text(&record["worktreePath"]).is_empty()
                || text(&record["branch"]).is_empty()
                || !matches!(
                    text(&record["workspaceState"]),
                    "" | "awake" | "hibernating"
                )
                || sessions.iter().any(|other| {
                    other["id"] != record["id"]
                        && (other["workspaceOwnerSessionId"] == record["id"]
                            || directory_list::same_worktree_path(
                                &other["worktreePath"],
                                &record["worktreePath"],
                            ))
                })
            {
                return false;
            }
            let last = millis(&record["lastWorkAt"])
                .as_i64()
                .or_else(|| millis(&record["createdAt"]).as_i64())
                .unwrap_or(now);
            record["workspaceState"] == "hibernating"
                || now.saturating_sub(last).max(0) as u64 >= idle_ms
        })
        .collect::<Vec<_>>();
    candidates.sort_by_key(|record| millis(&record["lastWorkAt"]).as_i64().unwrap_or(now));
    let considered = candidates.len();
    let mut hibernated = 0;
    let mut skipped = 0;
    let mut failed = 0;
    for record in candidates {
        if hibernated == limit {
            break;
        }
        let sid = text(&record["id"]);
        let dir_id = text(&record["dirId"]);
        if !dir_exists.get(dir_id).copied().unwrap_or(false)
            || (record["workspaceState"] == "awake"
                && !Path::new(text(&record["worktreePath"])).exists())
        {
            skipped += 1;
            continue;
        }
        if !force {
            if let Ok(mut cooldowns) = reclaim_failure_cooldowns().lock() {
                cooldowns.retain(|_, at| at.elapsed() < RECLAIM_FAILURE_COOLDOWN);
                if cooldowns.contains_key(sid) {
                    skipped += 1;
                    continue;
                }
            }
        }
        match maintain(app, record.clone(), Operation::Hibernate).await {
            Ok(_) => {
                hibernated += 1;
                if let Ok(mut cooldowns) = reclaim_failure_cooldowns().lock() {
                    cooldowns.remove(sid);
                }
            }
            Err(error) if is_reclaim_skip(&error) => skipped += 1,
            Err(error) => {
                eprintln!(
                    "[multicc/air] reclaim {}: {} ({})",
                    sid, error.code, error.message
                );
                if let Ok(mut cooldowns) = reclaim_failure_cooldowns().lock() {
                    cooldowns.insert(sid.to_owned(), std::time::Instant::now());
                }
                failed += 1;
            }
        }
    }
    Ok(
        json!({"kind":"reclaimed","result":{"ok":true,"idleMs":idle_ms,"considered":considered,
        "hibernated":hibernated,"skipped":skipped,"failed":failed}}),
    )
}

/// Invoke before acquiring the chat writer or an in-memory session lock.
pub(crate) async fn restore(
    app: &Arc<App>,
    session: &str,
) -> std::result::Result<Option<Value>, RestoreError> {
    let owner = app
        .session_records()
        .map_err(|error| RestoreError::from_failure(error.into()))?;
    let key = js::JsString::from(session);
    let needs_restore = tokio::task::spawn_blocking(move || {
        Ok::<_, String>(owner.session(&key)?.is_some_and(|record| {
            matches!(
                record.get("workspaceState"),
                Some(js::JsValue::String(phase))
                    if matches!(phase.as_str_lossy().as_ref(), "hibernating" | "hibernated" | "thawing")
            )
        }))
    })
    .await
    .map_err(|error| RestoreError::from_failure(error.to_string().into()))?
    .map_err(|error| RestoreError::from_failure(error.into()))?;
    if !needs_restore {
        return Ok(None);
    }
    let lock = app.task_routes_write.lock().await;
    let (sessions, _) = snapshot(app).await.map_err(RestoreError::from_failure)?;
    let Some(record) = sessions.into_iter().find(|record| record["id"] == session) else {
        return Ok(None);
    };
    let record = match text(&record["workspaceState"]) {
        "hibernating" => maintain(app, record, Operation::Hibernate)
            .await
            .map_err(RestoreError::from_failure)?,
        "hibernated" | "thawing" => record,
        _ => return Ok(None),
    };
    let restored = maintain(app, record, Operation::Restore)
        .await
        .map_err(RestoreError::from_failure)?;
    drop(lock);
    if let Err(error) = super::refresh_after_write(app).await {
        eprintln!("[multicc/air] refresh after workspace restore: {error}");
    }
    Ok(Some(restored))
}

pub(super) async fn recover_pending(app: &Arc<App>, fences: &Value) -> Result<Vec<Value>> {
    let (sessions, _) = snapshot(app).await?;
    let mut outcomes = Vec::new();
    for record in sessions {
        let phase = fences
            .as_array()
            .into_iter()
            .flatten()
            .find(|fence| {
                fence["sessionId"] == record["id"] && !fence["airWorkspacePhase"].is_null()
            })
            .map(|fence| text(&fence["airWorkspacePhase"]))
            .unwrap_or(text(&record["airWorkspaceMaintenance"]));
        let state = text(&record["workspaceState"]);
        let operation = match phase {
            "hibernating" if matches!(state, "" | "awake" | "hibernating") => Operation::Hibernate,
            "thawing" if matches!(state, "hibernated" | "thawing") => Operation::Restore,
            _ => continue,
        };
        let session = record["id"].clone();
        let outcome = match maintain(app, record, operation).await {
            Ok(_) => {
                json!({"sessionId":session,"workspaceState":operation.completed().0,"ok":true})
            }
            Err(error) => {
                json!({"sessionId":session,"workspaceState":operation.transition(),"ok":false,"error":error.code})
            }
        };
        outcomes.push(outcome);
    }
    Ok(outcomes)
}

pub(crate) async fn overview(app: &App) -> std::result::Result<Value, String> {
    let (sessions, directories) = snapshot(app).await.map_err(|error| error.message)?;
    let idle_ms = env_number("MULTICC_SESSION_HIBERNATE_IDLE_MS", 6 * 60 * 60 * 1000)
        .unwrap_or(6 * 60 * 60 * 1000);
    let batch_size = env_number("MULTICC_SESSION_HIBERNATE_BATCH_SIZE", 16)
        .unwrap_or(16)
        .clamp(1, 64);

    let mut buckets: std::collections::BTreeMap<String, Value> = std::collections::BTreeMap::new();
    let mut dir_order: Vec<String> = Vec::with_capacity(directories.len());
    for dir in &directories {
        let Some(id) = dir["id"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        dir_order.push(id.to_owned());
        buckets.insert(
            id.to_owned(),
            json!({
                "id": id,
                "path": dir["path"],
                "awake": 0u64,
                "hibernated": 0u64,
                "transitioning": 0u64,
                "planned": 0u64,
                "total": 0u64,
            }),
        );
    }

    let mut total_awake = 0u64;
    let mut total_hibernated = 0u64;
    let mut audit: Vec<Value> = Vec::new();
    for record in &sessions {
        if record["kind"] == "chat" {
            if let Some(dir_id) = record["dirId"].as_str() {
                if let Some(bucket) = buckets.get_mut(dir_id) {
                    let state = record["workspaceState"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .unwrap_or("awake");
                    let key = match state {
                        "awake" => {
                            total_awake += 1;
                            "awake"
                        }
                        "hibernated" => {
                            total_hibernated += 1;
                            "hibernated"
                        }
                        "planned" => "planned",
                        _ => "transitioning",
                    };
                    for field in ["total", key] {
                        let next = bucket[field].as_u64().unwrap_or(0) + 1;
                        bucket[field] = json!(next);
                    }
                }
            }
        }
        let removed = &record["hibernateRemovedIgnored"];
        if truth(&removed["at"]) && removed["entries"].is_array() {
            audit.push(json!({
                "sessionId": record["id"],
                "title": if record["title"].is_null() { Value::Null } else { record["title"].clone() },
                "at": removed["at"],
                "entries": removed["entries"],
            }));
        }
    }
    audit.sort_by(|a, b| {
        let left = a["at"].as_str().unwrap_or("");
        let right = b["at"].as_str().unwrap_or("");
        right.cmp(left)
    });
    audit.truncate(20);

    let dirs: Vec<Value> = dir_order
        .into_iter()
        .filter_map(|id| buckets.remove(&id))
        .filter(|bucket| bucket["total"].as_u64().unwrap_or(0) > 0)
        .collect();

    Ok(json!({
        "status": {
            "enabled": true,
            "idleMs": idle_ms,
            "batchSize": batch_size,
        },
        "totals": {
            "awake": total_awake,
            "hibernated": total_hibernated,
        },
        "directories": dirs,
        "removedIgnoredAudit": audit,
        "orphans": Value::Null,
    }))
}

pub(crate) async fn sweep(
    app: &Arc<App>,
    include_orphans: bool,
) -> std::result::Result<Value, String> {
    let reclaimed = reclaim(app, &json!({}))
        .await
        .map_err(|error| error.message)?;
    let sweep = reclaimed.get("result").cloned().unwrap_or_else(|| {
        json!({
            "ok": true,
            "considered": 0,
            "hibernated": 0,
            "skipped": 0,
            "failed": 0,
        })
    });
    let orphans = if include_orphans {
        json!({ "scanned": 0, "orphans": [] })
    } else {
        Value::Null
    };
    Ok(json!({
        "ok": true,
        "sweep": sweep,
        "orphans": orphans,
    }))
}
