//! Serve the last Git probe while refreshing the session card in the background.
use super::directory_list::git;
use multicc_core::{session_git::loading_merge_state, task_domain::text};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::Path,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;

type ChangeObserver = Arc<dyn Fn() + Send + Sync>;

struct Entry {
    requested: Instant,
    state: Value,
    pending: bool,
}
pub(crate) struct Cache {
    entries: Mutex<HashMap<String, Entry>>,
    permits: Semaphore,
    generation: AtomicU64,
    observer: Mutex<Option<ChangeObserver>>,
}
impl Default for Cache {
    fn default() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            permits: Semaphore::new(2),
            generation: AtomicU64::new(0),
            observer: Mutex::new(None),
        }
    }
}

fn card_change_signature(state: &Value) -> (bool, u64) {
    if state.is_null()
        || state["reason"] == "loading"
        || (state["worktreeMissing"] == true && state["reason"] != "hibernated")
    {
        return (false, 0);
    }
    let dirty = state["dirty"] == true;
    let ahead = state["ahead"]
        .as_u64()
        .or_else(|| {
            state["ahead"]
                .as_f64()
                .filter(|n| n.is_finite() && *n > 0.0)
                .map(|n| n as u64)
        })
        .unwrap_or(0);
    (dirty, ahead)
}

fn workspace_probe_pending(session: &Value) -> bool {
    // The session row gets its path before `git worktree add` finishes. Do not
    // inspect that path until the lifecycle has published the awake state.
    matches!(
        session["workspaceState"].as_str(),
        Some("planned" | "hibernating" | "thawing")
    )
}

impl Cache {
    pub(crate) fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    pub(crate) fn has_observer(&self) -> bool {
        self.observer.lock().unwrap().is_some()
    }

    pub(crate) fn set_observer(&self, observer: ChangeObserver) {
        let mut slot = self.observer.lock().unwrap();
        if slot.is_none() {
            *slot = Some(observer);
        }
    }

    fn notify_change(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        let observer = self.observer.lock().unwrap().clone();
        if let Some(observer) = observer {
            observer();
        }
    }

    pub(crate) fn invalidate(&self, id: &str) {
        let removed = self.entries.lock().unwrap().remove(id);
        if removed.is_some() {
            self.notify_change();
        } else {
            // Even on an uncached session, a turn/merge mutation can turn a
            // previously-clean worktree dirty or ahead; bump generation so Air
            // triggers a fresh probe on its next sync.
            self.generation.fetch_add(1, Ordering::AcqRel);
        }
    }

    pub(crate) fn store(&self, id: &str, state: &Value) {
        if id.is_empty() {
            return;
        }
        if state["reason"] == "loading" {
            let removed = self.entries.lock().unwrap().remove(id).is_some();
            if removed {
                self.notify_change();
            }
            return;
        }
        let changed = {
            let mut entries = self.entries.lock().unwrap();
            let prev_sig = entries
                .get(id)
                .map(|e| card_change_signature(&e.state))
                .unwrap_or((false, 0));
            let next_sig = card_change_signature(state);
            entries.insert(
                id.to_owned(),
                Entry {
                    requested: Instant::now(),
                    state: state.clone(),
                    pending: false,
                },
            );
            prev_sig != next_sig
        };
        if changed {
            self.notify_change();
        }
    }

    pub(crate) fn get(self: &Arc<Self>, session: &Value, dir: &Value) -> Value {
        self.get_inner(session, dir, None)
    }

    /// Like `get`, but invokes `on_probe` when a newly spawned background probe
    /// completes (used by single-session `GET /api/sessions/:id/merge-status`
    /// to trigger an asynchronous fast-forward without blocking the response).
    pub(crate) fn get_and_then<F>(
        self: &Arc<Self>,
        session: &Value,
        dir: &Value,
        on_probe: F,
    ) -> Value
    where
        F: FnOnce(Value) + Send + 'static,
    {
        self.get_inner(session, dir, Some(Box::new(on_probe)))
    }

    fn get_inner(
        self: &Arc<Self>,
        session: &Value,
        dir: &Value,
        on_probe: Option<Box<dyn FnOnce(Value) + Send>>,
    ) -> Value {
        let id = text(&session["id"]).to_owned();
        if id.is_empty()
            || dir.is_null()
            || text(&session["worktreePath"]).is_empty()
            || text(&session["branch"]).is_empty()
        {
            return json!({"mergeReady":false,"dirty":false,"ahead":0,"behind":0,"reason":"no-worktree"});
        }
        let mut entries = self.entries.lock().unwrap();
        if workspace_probe_pending(session) {
            let removed = entries.remove(&id).is_some();
            drop(entries);
            if removed {
                self.notify_change();
            }
            return loading_merge_state();
        }
        entries.retain(|_, v| v.pending || v.requested.elapsed() < Duration::from_secs(900));
        if let Some(e) = entries.get(&id) {
            if e.pending || e.requested.elapsed() < Duration::from_secs(180) {
                return e.state.clone();
            }
        }
        let state = entries
            .get(&id)
            .map(|e| e.state.clone())
            .unwrap_or_else(loading_merge_state);
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return state;
        };
        let requested = Instant::now();
        entries.insert(
            id.clone(),
            Entry {
                requested,
                state: state.clone(),
                pending: true,
            },
        );
        let cache = self.clone();
        let dir = dir.clone();
        let session = session.clone();
        handle.spawn(async move {
            let _permit = cache.permits.acquire().await;
            let next = probe(&dir, &session).await;
            let probed = next.clone();
            let changed = {
                let mut entries = cache.entries.lock().unwrap();
                if entries.get(&id).is_some_and(|e| e.requested == requested) {
                    let prev_sig = entries
                        .get(&id)
                        .map(|entry| card_change_signature(&entry.state))
                        .unwrap_or((false, 0));
                    let next_sig = card_change_signature(&next);
                    if next["reason"] == "loading" {
                        entries.remove(&id);
                    } else if let Some(entry) = entries.get_mut(&id) {
                        *entry = Entry {
                            requested: Instant::now(),
                            state: next,
                            pending: false,
                        };
                    }
                    prev_sig != next_sig
                } else {
                    false
                }
            };
            if changed {
                cache.notify_change();
            }
            if let Some(callback) = on_probe {
                callback(probed);
            }
        });
        state
    }
}
/// Read the current symbolic branch from `<repo>/.git/HEAD` without spawning git.
/// Returns `None` when `.git` is missing, unreadable, detached, or a gitdir file
/// pointing to a non-standard layout (caller can fall back to `git symbolic-ref`).
fn read_head_branch(repo: &Path) -> Option<String> {
    let dot_git = repo.join(".git");
    let head_path = if dot_git.is_dir() {
        dot_git.join("HEAD")
    } else if dot_git.is_file() {
        let raw = std::fs::read_to_string(&dot_git).ok()?;
        let gitdir = raw.trim().strip_prefix("gitdir:")?.trim();
        let resolved = Path::new(gitdir);
        let dir = if resolved.is_absolute() {
            resolved.to_owned()
        } else {
            repo.join(resolved)
        };
        dir.join("HEAD")
    } else {
        return None;
    };
    let head = std::fs::read_to_string(head_path).ok()?;
    let branch = head.trim().strip_prefix("ref: refs/heads/")?.trim();
    (!branch.is_empty()).then(|| branch.to_owned())
}

/// Resolve the gitdir for a worktree or main repo directly from `<tree>/.git`.
fn resolve_gitdir(tree: &Path) -> Option<std::path::PathBuf> {
    let dot_git = tree.join(".git");
    if dot_git.is_dir() {
        return Some(dot_git);
    }
    if dot_git.is_file() {
        let raw = std::fs::read_to_string(&dot_git).ok()?;
        let gitdir = raw.trim().strip_prefix("gitdir:")?.trim();
        if gitdir.is_empty() {
            return None;
        }
        let resolved = Path::new(gitdir);
        return Some(if resolved.is_absolute() {
            resolved.to_owned()
        } else {
            tree.join(resolved)
        });
    }
    None
}

pub(super) async fn probe(d: &Value, s: &Value) -> Value {
    let mut state =
        json!({"mergeReady":false,"dirty":false,"ahead":0,"behind":0,"reason":"no-worktree"});
    if d.is_null() {
        state.as_object_mut().unwrap().remove("behind");
        return state;
    }
    let repo = Path::new(text(&d["path"]));
    let branch = text(&s["branch"]);
    let tree = text(&s["worktreePath"]);
    if tree.is_empty() || branch.is_empty() {
        return state;
    }
    if workspace_probe_pending(s) {
        return loading_merge_state();
    }
    let tree = Path::new(tree);
    let current = match read_head_branch(repo) {
        Some(branch) => branch,
        None => git(repo, &["symbolic-ref", "--short", "HEAD"])
            .await
            .unwrap_or_else(|| "main".into()),
    };
    let base = d["baseBranch"]
        .as_str()
        .filter(|b| !b.is_empty())
        .unwrap_or(&current);
    state["baseBranch"] = json!(base);
    state["branch"] = json!(branch);
    if !tree.exists() {
        if s["workspaceState"] == "hibernated" {
            state["reason"] = "hibernated".into();
            let range = format!("refs/heads/{base}...refs/heads/{branch}");
            let counts = git(repo, &["rev-list", "--left-right", "--count", &range, "--"])
                .await
                .unwrap_or_default();
            let mut parts = counts
                .split_whitespace()
                .filter_map(|n| n.parse::<u64>().ok());
            let behind = parts.next().unwrap_or(0);
            let ahead = parts.next().unwrap_or(0);
            let content = ahead > 0
                && git(repo, &["diff", "--quiet", &range, "--"])
                    .await
                    .is_none();
            state["behind"] = json!(behind);
            if content {
                state["ahead"] = json!(ahead);
            }
        }
        state["worktreeMissing"] = true.into();
        return state;
    }
    let mut in_rebase = false;
    if let Some(gitdir) = resolve_gitdir(tree) {
        in_rebase = gitdir.join("rebase-merge").exists() || gitdir.join("rebase-apply").exists();
    } else {
        for rebase in ["rebase-merge", "rebase-apply"] {
            if let Some(path) = git(tree, &["rev-parse", "--git-path", rebase]).await {
                if tree.join(path).exists() {
                    in_rebase = true;
                    break;
                }
            }
        }
    }
    if in_rebase {
        let files = git(tree, &["diff", "--name-only", "--diff-filter=U"])
            .await
            .unwrap_or_default();
        return json!({"mergeReady":false,"dirty":true,"ahead":0,"behind":0,"baseBranch":base,"branch":branch,"baseCheckedOut":true,"conflict":true,"conflictFiles":files.lines().collect::<Vec<_>>()});
    }
    let range = format!("refs/heads/{base}...refs/heads/{branch}");
    let rev_args = ["rev-list", "--left-right", "--count", &range, "--"];
    let (status_out, counts_out) =
        tokio::join!(git(tree, &["status", "--porcelain"]), git(repo, &rev_args),);
    let dirty = status_out.is_some_and(|s| !s.is_empty());
    let counts = counts_out.unwrap_or_default();
    let mut parts = counts
        .split_whitespace()
        .filter_map(|n| n.parse::<u64>().ok());
    let behind = parts.next().unwrap_or(0);
    let ahead = parts.next().unwrap_or(0);
    let equivalent_ahead = if !dirty && current == base && ahead > 0 && ahead <= 256 {
        let tree_path = tree.to_path_buf();
        let base_name = base.to_owned();
        tokio::task::spawn_blocking(move || {
            multicc_core::worktree_sync::is_equivalent_only_ahead(&tree_path, &base_name)
        })
        .await
        .unwrap_or(false)
    } else {
        false
    };
    let content = ahead > 0
        && !equivalent_ahead
        && git(repo, &["diff", "--quiet", &range, "--"])
            .await
            .is_none();
    let mut out = json!({"mergeReady":(dirty||content)&&current==base,"dirty":dirty,"ahead":ahead,"behind":behind,"baseBranch":base,"branch":branch,"baseCheckedOut":current==base,"conflict":false});
    if equivalent_ahead {
        out["equivalentAhead"] = json!(true);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_states_during_checkout_are_pending() {
        for state in ["planned", "hibernating", "thawing"] {
            assert!(workspace_probe_pending(&json!({"workspaceState": state})));
        }
        assert!(!workspace_probe_pending(
            &json!({"workspaceState": "awake"})
        ));
    }

    #[tokio::test]
    async fn probe_does_not_report_checkout_intermediate_files_as_dirty() {
        let session = json!({
            "id": "s1",
            "workspaceState": "planned",
            "worktreePath": "/tmp/not-materialized-yet",
            "branch": "multicc/s1"
        });
        let state = probe(
            &json!({"path": "/tmp/repository", "baseBranch": "main"}),
            &session,
        )
        .await;
        assert_eq!(state["reason"], "loading");
        assert_eq!(state["dirty"], false);
        assert_eq!(state["mergeReady"], false);
    }

    #[tokio::test]
    async fn cache_drops_old_dirty_state_while_workspace_is_pending() {
        let cache = Arc::new(Cache::default());
        cache.store(
            "s1",
            &json!({"mergeReady": true, "dirty": true, "ahead": 0}),
        );
        let state = cache.get(
            &json!({
                "id": "s1",
                "workspaceState": "planned",
                "worktreePath": "/tmp/not-materialized-yet",
                "branch": "multicc/s1"
            }),
            &json!({"path": "/tmp/repository"}),
        );
        assert_eq!(state["reason"], "loading");
        assert_eq!(state["dirty"], false);
    }
}
