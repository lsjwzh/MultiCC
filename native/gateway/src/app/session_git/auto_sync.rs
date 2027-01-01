//! Best-effort automatic worktree synchronization onto the repository base branch.
//!
//! Splits worktree catch-up into two risk tiers so session opening stays
//! completely non-blocking (0ms added latency) while active work avoids stale
//! branches:
//! 1. **Background fast-forward only** (`SyncMode::FastForwardOnly`):
//!    Triggered asynchronously when viewing a single session's `merge-status`
//!    or after a clean no-op turn. Strictly requires `ahead == 0 && !dirty`
//!    and never rewrites history or blocks on locks.
//! 2. **Pre-turn safe rebase** (`SyncMode::FastForwardOrRebase`):
//!    Triggered in `prepare_turn` right before launching a turn. Uses
//!    non-blocking `try_lock` on `repo_lock`, skips dirty/pushed/active
//!    worktrees, creates a backup ref before rebasing, aborts losslessly on
//!    conflict, refreshes `merge_status`, and injects a short context notice
//!    so the agent knows to re-read modified files.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use multicc_core::worktree_sync::{self, SyncMode, SyncResult};
use serde_json::{json, Value};

use super::{field, native};
use crate::app::{directory_list, session_merge, App};
use crate::ws_chat_native::lifecycle;

const AUTO_SYNC_BACKUP_NAMESPACE: &str = "auto-sync-backups";

struct InflightGuard {
    app: Arc<App>,
    id: String,
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        if let Ok(mut set) = self.app.inflight_auto_sync.lock() {
            set.remove(&self.id);
        }
    }
}

fn acquire_inflight(app: &Arc<App>, owner_id: &str) -> Option<InflightGuard> {
    if app
        .inflight_auto_commit
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(owner_id)
    {
        return None;
    }
    let mut set = app
        .inflight_auto_sync
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if !set.insert(owner_id.to_owned()) {
        return None;
    }
    Some(InflightGuard {
        app: Arc::clone(app),
        id: owner_id.to_owned(),
    })
}

pub(crate) fn is_auto_sync_enabled(session: &Value) -> bool {
    session["autoSync"] != false
}

fn is_eligible_workspace_session(session: &Value) -> bool {
    if session.is_null() {
        return false;
    }
    if !is_auto_sync_enabled(session) {
        return false;
    }
    if matches!(field(session, "type"), Some("aux" | "gateway")) {
        return false;
    }
    if matches!(field(session, "kind"), Some(kind) if kind != "chat") {
        return false;
    }
    if matches!(
        field(session, "workspaceState"),
        Some("hibernated" | "hibernating" | "thawing")
    ) {
        return false;
    }
    field(session, "worktreePath").is_some_and(|p| !p.is_empty())
        && field(session, "branch").is_some_and(|b| !b.is_empty())
}

/// Returns `true` when a probed/cached `mergeState` indicates a clean worktree
/// that is strictly behind its base branch (`ahead == 0 && behind > 0`), OR a
/// clean ghost-diverged worktree whose `ahead` commits are all proven
/// patch-equivalent to commits already in the base branch (`equivalentAhead`).
pub(crate) fn should_trigger_background_ff(state: &Value) -> bool {
    if !state.is_object() {
        return false;
    }
    if state["worktreeMissing"] == true || state["conflict"] == true || state["dirty"] != false {
        return false;
    }
    if matches!(
        field(state, "reason"),
        Some("loading" | "hibernated" | "no-worktree")
    ) {
        return false;
    }
    let ahead = state["ahead"].as_u64().unwrap_or(0);
    let behind = state["behind"].as_u64().unwrap_or(0);
    let equivalent_ahead = state["equivalentAhead"] == true;
    (ahead == 0 && behind > 0) || (ahead > 0 && equivalent_ahead)
}

async fn worktree_busy(
    app: &App,
    worktree_path: &Value,
    ignore_session_id: Option<&str>,
    allow_shell_worker_for: Option<(&str, &str)>,
) -> bool {
    let Ok((_, sessions)) = directory_list::record_snapshot(app).await else {
        return true;
    };
    for row in sessions
        .iter()
        .filter(|s| directory_list::same_worktree_path(&s["worktreePath"], worktree_path))
    {
        let sid = field(row, "id").unwrap_or_default();
        if ignore_session_id == Some(sid) {
            continue;
        }
        let runtime = if allow_shell_worker_for.is_some() {
            app.native_chat.runtime(sid).await
        } else {
            let Some(runtime) = app.native_chat.try_runtime(sid).await else {
                return true;
            };
            runtime
        };
        let other_shell_busy = runtime.shell_worker
            && allow_shell_worker_for
                .is_none_or(|(owner_id, requested_id)| sid != owner_id && sid != requested_id);
        if runtime.active_turn_id.is_some() || other_shell_busy {
            return true;
        }
    }
    false
}

fn publish_targets(app: &App, owner_id: &str, requested_id: &str, event: Value) {
    lifecycle::publish(app, owner_id, event.clone());
    if requested_id != owner_id {
        lifecycle::publish(app, requested_id, event);
    }
}

async fn refresh_and_publish_merge_state(
    app: &Arc<App>,
    owner_id: &str,
    requested_id: &str,
    dir: &Value,
    session: &Value,
) {
    app.session_merge.invalidate(owner_id);
    if requested_id != owner_id {
        app.session_merge.invalidate(requested_id);
    }
    let merge_state = session_merge::probe(dir, session).await;
    app.session_merge.store(owner_id, &merge_state);
    publish_targets(
        app,
        owner_id,
        requested_id,
        json!({
            "type": "merge_status",
            "sessionId": owner_id,
            "mergeState": merge_state,
        }),
    );
    let app_for_air = Arc::clone(app);
    tokio::spawn(async move {
        let _ = crate::app::air_routes::native::refresh_after_write(&app_for_air).await;
    });
}

fn format_turn_system_notice(result: &SyncResult) -> Option<String> {
    let base = result.base_branch.as_deref().unwrap_or("main");
    if result.updated() {
        let behind = result.behind;
        let ahead = result.ahead;
        return Some(match result.action {
            "rebase" => format!("✓ 已自动 rebase 到 {base} 最新提交（同步 +{behind} 个提交）"),
            "fast_forward" if behind == 0 && ahead > 0 => {
                format!("✓ 已自动对齐到 {base} 最新提交（清理 {ahead} 条已合入等价提交）")
            }
            "fast_forward" => format!("✓ 已自动快进到 {base} 最新提交（同步 +{behind} 个提交）"),
            _ => return None,
        });
    }
    match result.code {
        Some("wake_sync_conflict") => Some(format!(
            "⚠️ 自动 rebase 到 {base} 发现冲突，已无损回滚；本轮将继续基于当前分支执行，如需对齐请手动处理"
        )),
        Some("wake_sync_recovery_required") => Some(format!(
            "⚠️ 自动同步到 {base} 异常中断且未能自动恢复工作区，请检查 git status 后再操作"
        )),
        _ => None,
    }
}

fn format_turn_prompt_notice(result: &SyncResult) -> Option<String> {
    if !result.updated() {
        return None;
    }
    let base = result.base_branch.as_deref().unwrap_or("main");
    let behind = result.behind;
    let ahead = result.ahead;
    if result.action == "fast_forward" && behind == 0 && ahead > 0 {
        return Some(format!(
            "[Worktree auto-sync] 本会话工作区分支已自动对齐到基分支 {base} 最新提交（清理 {ahead} 条已合入等价提交）。\n\n"
        ));
    }
    let mode_label = if result.action == "rebase" {
        "rebase"
    } else {
        "fast-forward"
    };
    Some(format!(
        "[Worktree auto-sync] 本会话工作区分支已自动同步到基分支 {base} 最新提交（方式：{mode_label}，同步 +{behind} 个提交）。如果你此前读取过仓库中的文件，修改前请重新读取相关文件以确认最新内容。\n\n"
    ))
}

/// Spawn a non-blocking background `ff-only` sync for a single session.
pub(crate) fn spawn_background_ff_only(app: Arc<App>, session_id: String) {
    tokio::spawn(async move {
        let _ = retry_fast_forward_only(app, session_id, false).await;
    });
}

/// Attempts for one triggered `ff-only` sync: turn finalization and the
/// winding-down shell worker briefly hold the lifecycle/session/repo locks,
/// and a single try-lock pass would then skip the sync permanently with no
/// later re-trigger.
const FF_ONLY_ATTEMPTS: usize = 8;
const FF_ONLY_RETRY_DELAY_MS: u64 = 250;

/// Post-turn variant of `run_fast_forward_only`: mirrors `auto_commit::run`'s
/// busy check by allowing the owning session's winding-down `shell_worker`
/// once `active_turn_id` is cleared.
pub(crate) async fn run_fast_forward_only_after_turn(
    app: Arc<App>,
    requested_session_id: String,
) -> Option<SyncResult> {
    retry_fast_forward_only(app, requested_session_id, true).await
}

/// Run one `ff-only` sync pass, retrying briefly while the attempt cannot
/// make progress. `None` (contention or changed eligibility) retries; a
/// completed attempt returns immediately, EXCEPT a transient `wake_sync_dirty`
/// skip right after a turn: the winding-down shell worker can still be
/// flushing its final writes when turn finalization spawns this sync, and a
/// single dirty pass would then skip the fast-forward permanently with no
/// later re-trigger. A legitimately dirty worktree simply stays dirty across
/// the bounded retries and is returned as-is.
async fn retry_fast_forward_only(
    app: Arc<App>,
    requested_session_id: String,
    allow_self_shell_worker: bool,
) -> Option<SyncResult> {
    let mut last = None;
    for attempt in 1..=FF_ONLY_ATTEMPTS {
        last = run_fast_forward_only_inner(
            Arc::clone(&app),
            requested_session_id.clone(),
            allow_self_shell_worker,
        )
        .await;
        let transiently_dirty = matches!(&last, Some(res) if res.code == Some("wake_sync_dirty"));
        if last.is_some() && !transiently_dirty {
            return last;
        }
        if attempt < FF_ONLY_ATTEMPTS {
            tokio::time::sleep(std::time::Duration::from_millis(FF_ONLY_RETRY_DELAY_MS)).await;
        }
    }
    eprintln!(
        "[multicc] background ff-only sync {requested_session_id} skipped after {FF_ONLY_ATTEMPTS} attempts (locks or turn wind-down stayed busy)"
    );
    last
}

async fn run_fast_forward_only_inner(
    app: Arc<App>,
    requested_session_id: String,
    allow_self_shell_worker: bool,
) -> Option<SyncResult> {
    let (session, dir) = native::snapshot(&app, Some(&requested_session_id), None, true).await?;
    if !is_eligible_workspace_session(&session) || !native::exists(&session, "worktreePath").await {
        return None;
    }
    if dir.is_null() || field(&dir, "path").is_none_or(str::is_empty) {
        return None;
    }
    let owner_id = field(&session, "id")
        .filter(|s| !s.is_empty())
        .unwrap_or(&requested_session_id)
        .to_owned();
    let _inflight = acquire_inflight(&app, &owner_id)?;
    let _lifecycle = if allow_self_shell_worker {
        app.native_chat.lock_lifecycle(&owner_id).await
    } else {
        app.native_chat.try_lock_lifecycle(&owner_id)?
    };

    // Re-read after acquiring lifecycle lock in case state changed.
    let (current, current_dir) =
        native::snapshot(&app, Some(&requested_session_id), None, true).await?;
    if !is_eligible_workspace_session(&current)
        || current["id"] != session["id"]
        || current["worktreePath"] != session["worktreePath"]
        || current["branch"] != session["branch"]
        || current_dir["path"] != dir["path"]
        || current_dir["baseBranch"] != dir["baseBranch"]
    {
        return None;
    }
    let allow_shell =
        allow_self_shell_worker.then_some((owner_id.as_str(), requested_session_id.as_str()));
    if worktree_busy(&app, &current["worktreePath"], None, allow_shell).await {
        return None;
    }

    let repo_path = PathBuf::from(field(&current_dir, "path")?);
    let tree_path = PathBuf::from(field(&current, "worktreePath")?);
    let branch = field(&current, "branch")?.to_owned();
    let base_branch = native::base(&current_dir).await;

    let repo_lock = directory_list::repo_lock(&repo_path).await;
    let Ok(permit) = repo_lock.try_lock_owned() else {
        return None;
    };

    let sync_result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        worktree_sync::synchronize_with_mode(
            &repo_path,
            &tree_path,
            &branch,
            Some(&base_branch),
            SyncMode::FastForwardOnly,
            AUTO_SYNC_BACKUP_NAMESPACE,
        )
    })
    .await
    .ok()?;

    match sync_result {
        Ok(res) => {
            if res.updated() {
                refresh_and_publish_merge_state(
                    &app,
                    &owner_id,
                    &requested_session_id,
                    &current_dir,
                    &current,
                )
                .await;
            }
            Some(res)
        }
        Err(err) => {
            eprintln!("[multicc] background ff-only sync {owner_id} failed: {err}");
            None
        }
    }
}

/// Best-effort pre-turn synchronization (`ff-only` or lossless `rebase`).
///
/// Called from `turn_prepare::prepare_turn` while the caller owns admission
/// for `requested_session_id` (and holds its `Session` mutex). Never blocks
/// on `repo_lock`, `lifecycle`, or sibling session locks, so deadlock and
/// contention stalls are impossible.
pub(crate) async fn sync_before_turn(app: &Arc<App>, requested_session_id: &str) -> Option<String> {
    let (session, dir) = native::snapshot(app, Some(requested_session_id), None, true).await?;
    if !is_eligible_workspace_session(&session) || !native::exists(&session, "worktreePath").await {
        return None;
    }
    if dir.is_null() || field(&dir, "path").is_none_or(str::is_empty) {
        return None;
    }
    let owner_id = field(&session, "id")
        .filter(|s| !s.is_empty())
        .unwrap_or(requested_session_id)
        .to_owned();
    let _inflight = acquire_inflight(app, &owner_id)?;
    if worktree_busy(
        app,
        &session["worktreePath"],
        Some(requested_session_id),
        None,
    )
    .await
    {
        return None;
    }

    let repo_str = field(&dir, "path")?;
    let tree_str = field(&session, "worktreePath")?;
    let branch = field(&session, "branch")?.to_owned();
    let repo_path = Path::new(repo_str).to_path_buf();
    let tree_path = Path::new(tree_str).to_path_buf();
    let base_branch = native::base(&dir).await;

    let repo_lock = directory_list::repo_lock(&repo_path).await;
    let Ok(permit) = repo_lock.try_lock_owned() else {
        return None;
    };

    let sync_result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        worktree_sync::synchronize_with_mode(
            &repo_path,
            &tree_path,
            &branch,
            Some(&base_branch),
            SyncMode::FastForwardOrRebase,
            AUTO_SYNC_BACKUP_NAMESPACE,
        )
    })
    .await;

    let res = match sync_result {
        Ok(Ok(res)) => res,
        Ok(Err(err)) => {
            eprintln!("[multicc] pre-turn auto_sync {owner_id} failed: {err}");
            return None;
        }
        Err(err) => {
            eprintln!("[multicc] pre-turn auto_sync {owner_id} join error: {err}");
            return None;
        }
    };

    if res.updated() {
        refresh_and_publish_merge_state(app, &owner_id, requested_session_id, &dir, &session).await;
    } else if res.code == Some("wake_sync_recovery_required") {
        eprintln!(
            "[multicc] pre-turn auto_sync {owner_id} requires recovery (backup={:?})",
            res.backup_ref
        );
    }

    if let Some(message) = format_turn_system_notice(&res) {
        publish_targets(
            app,
            &owner_id,
            requested_session_id,
            json!({
                "type": "system",
                "subtype": "auto_sync",
                "message": message,
                "action": res.action,
                "code": res.code,
                "baseBranch": res.base_branch,
                "behind": res.behind,
            }),
        );
    }

    format_turn_prompt_notice(&res)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_ff_predicate_only_accepts_clean_behind_without_ahead() {
        assert!(should_trigger_background_ff(&json!({
            "mergeReady": false,
            "dirty": false,
            "ahead": 0,
            "behind": 2,
            "conflict": false,
        })));
        assert!(!should_trigger_background_ff(&json!({
            "mergeReady": false,
            "dirty": false,
            "ahead": 1,
            "behind": 2,
            "conflict": false,
        })));
        assert!(!should_trigger_background_ff(&json!({
            "mergeReady": true,
            "dirty": true,
            "ahead": 0,
            "behind": 2,
            "conflict": false,
        })));
        assert!(!should_trigger_background_ff(&json!({
            "mergeReady": false,
            "dirty": false,
            "ahead": 0,
            "behind": 0,
            "conflict": false,
        })));
        assert!(!should_trigger_background_ff(&json!({
            "mergeReady": false,
            "dirty": false,
            "ahead": 0,
            "behind": 3,
            "worktreeMissing": true,
            "reason": "hibernated",
        })));
        assert!(!should_trigger_background_ff(&json!({
            "mergeReady": false,
            "dirty": false,
            "ahead": 0,
            "behind": 1,
            "reason": "loading",
        })));
        // Ghost-diverged worktree whose ahead commits are all patch-equivalent in base
        // is eligible for background cleanup even when ahead > 0 (or behind == 0).
        assert!(should_trigger_background_ff(&json!({
            "mergeReady": false,
            "dirty": false,
            "ahead": 16,
            "behind": 18,
            "equivalentAhead": true,
            "conflict": false,
        })));
        assert!(should_trigger_background_ff(&json!({
            "mergeReady": false,
            "dirty": false,
            "ahead": 2,
            "behind": 0,
            "equivalentAhead": true,
            "conflict": false,
        })));
        assert!(!should_trigger_background_ff(&json!({
            "mergeReady": true,
            "dirty": true,
            "ahead": 2,
            "behind": 1,
            "equivalentAhead": true,
            "conflict": false,
        })));
    }

    #[test]
    fn auto_sync_toggle_defaults_on_and_disables_eligibility_when_false() {
        let base_session = json!({
            "id": "s1",
            "kind": "chat",
            "worktreePath": "/tmp/wt",
            "branch": "multicc/s1",
            "workspaceState": "awake",
        });
        assert!(is_auto_sync_enabled(&base_session));
        assert!(is_eligible_workspace_session(&base_session));

        let mut pinned = base_session.clone();
        pinned["autoSync"] = json!(false);
        assert!(!is_auto_sync_enabled(&pinned));
        assert!(!is_eligible_workspace_session(&pinned));
    }

    #[test]
    fn formats_turn_notices_for_rebase_ff_and_conflict() {
        let ghost_aligned = SyncResult {
            ok: true,
            action: "fast_forward",
            code: None,
            backup_ref: Some("refs/multicc/auto-sync-backups/b/123".into()),
            base_branch: Some("main".into()),
            ahead: 2,
            behind: 0,
        };
        assert_eq!(
            format_turn_system_notice(&ghost_aligned).as_deref(),
            Some("✓ 已自动对齐到 main 最新提交（清理 2 条已合入等价提交）")
        );
        assert!(format_turn_prompt_notice(&ghost_aligned)
            .unwrap()
            .contains("清理 2 条已合入等价提交"));
        let rebased = SyncResult {
            ok: true,
            action: "rebase",
            code: None,
            backup_ref: Some("refs/multicc/auto-sync-backups/b/123".into()),
            base_branch: Some("main".into()),
            ahead: 2,
            behind: 3,
        };
        assert_eq!(
            format_turn_system_notice(&rebased).as_deref(),
            Some("✓ 已自动 rebase 到 main 最新提交（同步 +3 个提交）")
        );
        let prompt = format_turn_prompt_notice(&rebased).unwrap();
        assert!(prompt.contains("[Worktree auto-sync]"));
        assert!(prompt.contains("rebase"));
        assert!(prompt.contains("+3"));

        let ff = SyncResult {
            ok: true,
            action: "fast_forward",
            code: None,
            backup_ref: None,
            base_branch: Some("develop".into()),
            ahead: 0,
            behind: 1,
        };
        assert_eq!(
            format_turn_system_notice(&ff).as_deref(),
            Some("✓ 已自动快进到 develop 最新提交（同步 +1 个提交）")
        );
        assert!(format_turn_prompt_notice(&ff)
            .unwrap()
            .contains("fast-forward"));

        let conflict = SyncResult {
            ok: false,
            action: "skipped",
            code: Some("wake_sync_conflict"),
            backup_ref: Some("refs/multicc/auto-sync-backups/b/123".into()),
            base_branch: Some("main".into()),
            ahead: 1,
            behind: 1,
        };
        assert!(format_turn_system_notice(&conflict)
            .unwrap()
            .contains("发现冲突，已无损回滚"));
        assert!(format_turn_prompt_notice(&conflict).is_none());

        let dirty = SyncResult {
            ok: false,
            action: "skipped",
            code: Some("wake_sync_dirty"),
            backup_ref: None,
            base_branch: Some("main".into()),
            ahead: 0,
            behind: 1,
        };
        assert!(format_turn_system_notice(&dirty).is_none());
        assert!(format_turn_prompt_notice(&dirty).is_none());
    }
}
