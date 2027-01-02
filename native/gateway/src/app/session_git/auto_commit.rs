//! Per-turn Git auto-commit and auto-merge back to the base branch for
//! worktree-backed chat sessions with `autoCommit == true`.
//!
//! Runs asynchronously after a turn finishes cleanly (`phase == "succeeded"`,
//! `awaiting.is_none()`), using the same lock ordering as manual Git
//! transactions (`lifecycle` -> `repo_lock`) and the non-destructive
//! `multicc_core::session_git::transactions::Checkout::merge` implementation.

use std::{path::Path, sync::Arc};

use multicc_core::session_git::transactions;
use serde_json::{json, Value};

use super::{field, native};
use crate::app::{directory_list, session_merge, App};
use crate::ws_chat_native::lifecycle;

fn skipped(reason: &str) -> Value {
    json!({
        "ok": false,
        "skipped": true,
        "reason": reason,
    })
}

fn blocked_message(base: &str, result: &Value) -> String {
    let base = if base.is_empty() { "基分支" } else { base };
    let reasons: Vec<&str> = result
        .get("reasons")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let has = |word: &str| reasons.contains(&word);
    if has("base-dirty") {
        let files: Vec<&str> = result
            .get("dirtyFiles")
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let mut detail = String::new();
        if !files.is_empty() {
            let shown = files.iter().take(8).copied().collect::<Vec<_>>().join(", ");
            detail = format!("：{shown}");
        }
        if files.len() > 8 {
            detail.push_str(&format!(" 等 {} 个", files.len()));
        }
        format!(
            "⚠️ 自动提交未合并：主仓库（{base}）工作区有未提交改动，为免覆盖已暂停合并。请先在主仓库提交或清理{detail}；处理后下一轮结束会自动重试。"
        )
    } else if has("base-not-checked-out") {
        format!(
            "⚠️ 自动提交未合并：主仓库当前没有切在 {base} 分支上。请切回 {base} 后，下一轮结束会自动重试。"
        )
    } else if has("busy") || has("leased") || has("active") || has("git-operation-active") {
        "⚠️ 自动提交未合并：工作区正被其他 git 操作占用，下一轮结束会自动重试。".to_owned()
    } else {
        let fallback = if !reasons.is_empty() {
            reasons.join(", ")
        } else {
            field(result, "error").unwrap_or("未知原因").to_owned()
        };
        format!("⚠️ 自动提交未合并：{fallback}")
    }
}

/// Note appended to the status line when the commit policy kept temporary
/// output or user data out of Git.
fn excluded_note(result: &Value) -> Option<String> {
    let excluded = result.get("excluded")?;
    let count = excluded["count"].as_u64().filter(|count| *count > 0)?;
    let patterns: Vec<&str> = excluded["patterns"]
        .as_array()
        .map(|items| items.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let mut shown = patterns
        .iter()
        .take(6)
        .copied()
        .collect::<Vec<_>>()
        .join(", ");
    if patterns.len() > 6 || excluded["more"].as_u64().unwrap_or(0) > 0 {
        shown.push_str(" 等");
    }
    Some(format!(
        "🧹 已按入库规则把 {count} 个临时产物/用户数据文件留在本地、未提交（{shown}）；规则记在 .git/info/exclude，确需入库请手动 git add -f。"
    ))
}

fn status_message(base: &str, result: &Value) -> String {
    let message = status_line(base, result);
    match excluded_note(result) {
        Some(note) => format!("{message}\n{note}"),
        None => message,
    }
}

fn status_line(base: &str, result: &Value) -> String {
    if result["blocked"] == true {
        blocked_message(base, result)
    } else if result["ok"] == true {
        if result["merged"] == true {
            let commits = result["commits"].as_u64().unwrap_or(0);
            let suffix = if result["committed"] == true {
                "（含本次自动提交）"
            } else {
                ""
            };
            format!("✓ 自动提交完成：已合并 {commits} 个提交回基分支{suffix}")
        } else if let Some(message) = field(result, "message") {
            format!("✓ 自动提交：{message}")
        } else {
            "✓ 自动提交：没有新提交需要合并".to_owned()
        }
    } else if let Some(conflicts) = result
        .get("conflicts")
        .and_then(Value::as_array)
        .filter(|items| !items.is_empty())
    {
        let joined = conflicts
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        format!("⚠️ 自动提交冲突：请先手动合并。冲突文件：{joined}")
    } else {
        let error = field(result, "error").unwrap_or("unknown");
        format!("自动提交失败：{error}")
    }
}

struct InflightGuard {
    app: Arc<App>,
    id: String,
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        if let Ok(mut set) = self.app.inflight_auto_commit.lock() {
            set.remove(&self.id);
        }
    }
}

fn acquire_inflight(app: &Arc<App>, id: &str) -> Option<InflightGuard> {
    let mut set = app
        .inflight_auto_commit
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if !set.insert(id.to_owned()) {
        return None;
    }
    Some(InflightGuard {
        app: Arc::clone(app),
        id: id.to_owned(),
    })
}

fn publish_targets(app: &App, owner_id: &str, requested_id: &str, event: Value) {
    lifecycle::publish(app, owner_id, event.clone());
    if requested_id != owner_id {
        lifecycle::publish(app, requested_id, event);
    }
}

fn invalidate_merge(app: &App, owner_id: &str, requested_id: &str) {
    app.session_merge.invalidate(owner_id);
    if requested_id != owner_id {
        app.session_merge.invalidate(requested_id);
    }
}

fn is_eligible_chat(session: &Value) -> bool {
    if session["autoCommit"] != true {
        return false;
    }
    if matches!(field(session, "type"), Some("aux" | "gateway")) {
        return false;
    }
    !matches!(field(session, "kind"), Some(kind) if kind != "chat")
}

/// Spawn a non-blocking post-turn auto-commit & merge task for `session_id`.
///
/// When `autoCommit` is disabled or the turn made no local file changes
/// (`nothing_to_merge`), opportunistically fast-forward clean worktrees that
/// have fallen behind their base branch.
pub(crate) fn spawn_after_turn(app: Arc<App>, session_id: String) {
    tokio::spawn(async move {
        let result = run(Arc::clone(&app), session_id.clone()).await;
        if matches!(
            field(&result, "reason"),
            Some("nothing_to_merge" | "auto_commit_off")
        ) {
            let _ = super::auto_sync::run_fast_forward_only_after_turn(app, session_id).await;
        }
    });
}

/// Execute one post-turn auto-commit & merge pass for `requested_session_id`.
///
/// Safe to invoke directly in tests and after turn settlement.
pub(crate) async fn run(app: Arc<App>, requested_session_id: String) -> Value {
    let Some((session, dir)) =
        native::snapshot(&app, Some(&requested_session_id), None, true).await
    else {
        return skipped("session_not_found");
    };
    if session.is_null() {
        return skipped("session_not_found");
    }
    if !is_eligible_chat(&session) {
        return skipped("auto_commit_off");
    }
    let Some(worktree) = field(&session, "worktreePath").filter(|p| !p.is_empty()) else {
        return skipped("no_worktree");
    };
    let Some(branch) = field(&session, "branch").filter(|b| !b.is_empty()) else {
        return skipped("no_worktree");
    };
    if !native::exists(&session, "worktreePath").await {
        return skipped("no_worktree");
    }
    if field(&session, "workspaceState") == Some("hibernated") {
        return skipped("hibernated");
    }
    if dir.is_null() || field(&dir, "path").is_none_or(str::is_empty) {
        return skipped("directory_not_found");
    }
    let owner_id = field(&session, "id")
        .filter(|s| !s.is_empty())
        .unwrap_or(&requested_session_id)
        .to_owned();
    let Some(_inflight) = acquire_inflight(&app, &owner_id) else {
        return skipped("inflight");
    };

    invalidate_merge(&app, &owner_id, &requested_session_id);
    let preflight = session_merge::probe(&dir, &session).await;
    let has_dirty = preflight["dirty"] == true;
    let has_ahead = preflight["ahead"].as_u64().unwrap_or(0) > 0;
    let has_conflict = preflight["conflict"] == true;
    if !has_dirty && !has_ahead && !has_conflict {
        return json!({
            "ok": true,
            "merged": false,
            "skipped": true,
            "reason": "nothing_to_merge",
        });
    }

    let repo_str = field(&dir, "path").unwrap_or_default().to_owned();
    let repo = Path::new(&repo_str);
    let tree = Path::new(worktree);

    // Same lock ordering as manual Git transactions and restore: lifecycle
    // before repository lock.
    let _lifecycle = app.native_chat.lock_lifecycle(&owner_id).await;
    let repo_lock = directory_list::repo_lock(repo).await;
    let _permit = repo_lock.lock().await;

    // Re-read after acquiring locks in case the session was toggled, moved,
    // hibernated, or another turn started while we waited.
    let Some((current, current_dir)) =
        native::snapshot(&app, Some(&requested_session_id), None, true).await
    else {
        return skipped("session_not_found");
    };
    if current.is_null() || !is_eligible_chat(&current) {
        return skipped("auto_commit_off");
    }
    if field(&current, "workspaceState") == Some("hibernated") {
        return skipped("hibernated");
    }
    if current["id"] != session["id"]
        || current["worktreePath"] != session["worktreePath"]
        || current["branch"] != session["branch"]
        || current_dir["path"] != dir["path"]
        || current_dir["baseBranch"] != dir["baseBranch"]
    {
        return skipped("workspace_changed");
    }

    let branch_base = native::base(&current_dir).await;

    // Never touch the worktree while an active turn is executing in any
    // session sharing this worktree. An idle parked resident process on the
    // owning session is not an active turn and is kept warm.
    if let Ok((_, sessions)) = directory_list::record_snapshot(&app).await {
        let mut busy = false;
        for row in sessions.iter().filter(|s| {
            directory_list::same_worktree_path(&s["worktreePath"], &current["worktreePath"])
        }) {
            let sid = field(row, "id").unwrap_or_default();
            let runtime = app.native_chat.runtime(sid).await;
            let other_shell_busy =
                sid != owner_id && sid != requested_session_id && runtime.shell_worker;
            if runtime.active_turn_id.is_some() || other_shell_busy {
                busy = true;
                break;
            }
        }
        if busy {
            let result = json!({
                "ok": false,
                "blocked": true,
                "reasons": ["busy"],
                "error": "worktree is in use by a session",
            });
            report(
                &app,
                &owner_id,
                &requested_session_id,
                &branch_base,
                &result,
            );
            return result;
        }
    }

    let outcome = match transactions::Checkout::open(repo, tree, &branch_base, branch).await {
        Ok(checkout) => checkout.merge().await,
        Err(error) => Err(error),
    };

    let result = match outcome {
        Ok(result) => result,
        Err(error) => {
            eprintln!("[multicc] auto-commit merge {owner_id} failed: {error}");
            json!({
                "ok": false,
                "error": error,
            })
        }
    };

    invalidate_merge(&app, &owner_id, &requested_session_id);
    app.git_push_states.invalidate(repo).await;

    let merge_state = session_merge::probe(&current_dir, &current).await;
    app.session_merge.store(&owner_id, &merge_state);
    publish_targets(
        &app,
        &owner_id,
        &requested_session_id,
        json!({
            "type": "merge_status",
            "sessionId": owner_id,
            "mergeState": merge_state,
        }),
    );

    report(
        &app,
        &owner_id,
        &requested_session_id,
        &branch_base,
        &result,
    );
    let _ = crate::app::air_routes::native::refresh_after_write(&app).await;
    result
}

fn report(app: &App, owner_id: &str, requested_id: &str, base_branch: &str, result: &Value) {
    if result["blocked"] == true {
        let reasons = result
            .get("reasons")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| field(result, "error").unwrap_or("unknown").to_owned());
        eprintln!("[multicc] auto-commit merge {owner_id} blocked: {reasons}");
    }
    let message = status_message(base_branch, result);
    publish_targets(
        app,
        owner_id,
        requested_id,
        json!({
            "type": "system",
            "subtype": "auto_commit",
            "message": message,
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_blocked_and_success_messages() {
        let dirty = json!({
            "ok": false,
            "blocked": true,
            "reasons": ["base-dirty"],
            "dirtyFiles": ["a.rs", "b.rs"],
        });
        let msg = status_message("main", &dirty);
        assert!(msg.contains("主仓库（main）工作区有未提交改动"));
        assert!(msg.contains("a.rs, b.rs"));

        let wrong_branch = json!({
            "ok": false,
            "blocked": true,
            "reasons": ["base-not-checked-out"],
        });
        assert!(status_message("develop", &wrong_branch).contains("没有切在 develop 分支上"));

        let busy = json!({
            "ok": false,
            "blocked": true,
            "reasons": ["busy"],
        });
        assert!(status_message("main", &busy).contains("被其他 git 操作占用"));

        let merged = json!({
            "ok": true,
            "merged": true,
            "committed": true,
            "commits": 2,
        });
        assert_eq!(
            status_message("main", &merged),
            "✓ 自动提交完成：已合并 2 个提交回基分支（含本次自动提交）"
        );

        let preserved = json!({"ok":true,"merged":false,"syncedBack":false,
            "message":"基分支已包含这些改动，已保留分叉的远端提交历史"});
        assert!(status_message("main", &preserved).contains("已保留分叉的远端提交历史"));

        let conflicts = json!({
            "ok": false,
            "conflicts": ["src/lib.rs", "README.md"],
        });
        assert!(status_message("main", &conflicts).contains("src/lib.rs, README.md"));
    }

    #[test]
    fn formats_dirty_files_cap_over_eight() {
        let files: Vec<String> = (1..=10).map(|i| format!("f{i}.txt")).collect();
        let dirty = json!({
            "ok": false,
            "blocked": true,
            "reasons": ["base-dirty"],
            "dirtyFiles": files,
        });
        let msg = blocked_message("main", &dirty);
        assert!(msg.contains("f8.txt"));
        assert!(!msg.contains("f9.txt"));
        assert!(msg.contains("等 10 个"));
    }

    #[test]
    fn appends_excluded_note() {
        let result = json!({
            "ok": true,
            "merged": true,
            "committed": true,
            "commits": 1,
            "excluded": {"count": 3, "patterns": ["tmp/", "debug.log"], "more": 0},
        });
        let msg = status_message("main", &result);
        assert!(msg.starts_with("✓ 自动提交完成"));
        assert!(msg.contains("3 个临时产物/用户数据文件"));
        assert!(msg.contains("tmp/, debug.log"));
        let plain = json!({"ok": true, "merged": false});
        assert!(!status_message("main", &plain).contains("🧹"));
    }
}
