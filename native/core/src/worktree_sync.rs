//! Best-effort synchronization before a restored workspace is handed to a runner.
//! The caller holds the repository actor lease for the entire operation.

use crate::git_history;
use fs2::FileExt;
use serde::Serialize;
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    path::Path,
    process::Stdio,
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncMode {
    FastForwardOnly,
    FastForwardOrRebase,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncResult {
    pub ok: bool,
    pub action: &'static str,
    pub code: Option<&'static str>,
    pub backup_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_branch: Option<String>,
    pub ahead: u64,
    pub behind: u64,
}

impl SyncResult {
    pub fn updated(&self) -> bool {
        self.ok && matches!(self.action, "fast_forward" | "rebase")
    }
}

fn outcome(
    action: &'static str,
    code: Option<&'static str>,
    backup_ref: Option<String>,
    base_branch: Option<String>,
    ahead: u64,
    behind: u64,
) -> SyncResult {
    SyncResult {
        ok: code.is_none(),
        action,
        code,
        backup_ref,
        base_branch,
        ahead,
        behind,
    }
}

pub use crate::git_binary::strip_windows_verbatim;

/// Compare stored checkout claims, including legacy ordinary Windows paths.
/// Only for detecting other owners, never for authorizing a filesystem action.
pub fn same_worktree_path(left: &str, right: &str) -> bool {
    #[cfg(windows)]
    {
        left == right || windows_worktree_key(left) == windows_worktree_key(right)
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}

#[cfg(any(windows, test))]
fn windows_worktree_key(path: &str) -> String {
    let path = path.replace('/', "\\");
    crate::git_binary::windows_realpath_text(&path)
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

// Git only touches local refs. Bound every subprocess and drain its pipes on
// worker threads so neither large output nor a stuck helper can pin admission.
fn git(cwd: &Path, args: &[&str], env: &BTreeMap<String, String>) -> Result<String, String> {
    let mut child = crate::git_binary::command_in(cwd)
        .args(["-c", "core.hooksPath=", "-c", "commit.gpgSign=false"])
        .args(args)
        .envs(env)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_EDITOR", "true")
        .env("GIT_SEQUENCE_EDITOR", "true")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| "wake_sync_git_failed".to_owned())?;
    let mut stdout = child.stdout.take().ok_or("wake_sync_git_failed")?;
    let mut stderr = child.stderr.take().ok_or("wake_sync_git_failed")?;
    let out = thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).map(|_| bytes)
    });
    let err = thread::spawn(move || std::io::copy(&mut stderr, &mut std::io::sink()));
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if start.elapsed() < Duration::from_secs(120) => {
                thread::sleep(Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break Err("wake_sync_git_failed".to_owned());
            }
        }
    };
    let bytes = out
        .join()
        .map_err(|_| "wake_sync_git_failed")?
        .map_err(|_| "wake_sync_git_failed")?;
    let _ = err.join();
    if !status?.success() {
        return Err("wake_sync_git_failed".into());
    }
    String::from_utf8(bytes).map_err(|_| "wake_sync_git_failed".into())
}

fn read(cwd: &Path, args: &[&str]) -> Result<String, String> {
    git(cwd, args, &BTreeMap::new()).map(|text| text.trim().to_owned())
}

/// Called with the durable workspace restore lease held. An interrupted
/// creation can be reused only after verifying both the branch and repository.
pub fn materialize_planned(
    repo: &Path,
    worktree: &Path,
    branch: &str,
    base_ref: &str,
) -> Result<(String, std::path::PathBuf), String> {
    let common = |cwd: &Path| -> Result<_, String> {
        let path = read(cwd, &["rev-parse", "--git-common-dir"])?;
        fs::canonicalize(cwd.join(path)).map_err(|_| "workspace_repo_unavailable".into())
    };
    let repo_common = common(repo)?;
    if fs::canonicalize(read(repo, &["rev-parse", "--show-toplevel"])?).ok()
        != Some(repo.to_owned())
    {
        return Err("workspace_repo_mismatch".into());
    }
    let parent = worktree.parent().ok_or("workspace_path_unresolved")?;
    fs::create_dir_all(parent).map_err(|_| "workspace_path_unresolved")?;
    if fs::canonicalize(parent).ok().as_deref() != Some(parent) {
        return Err("workspace_path_mismatch".into());
    }
    exclude_worktree_dir(&repo_common)?;
    let branch_ref = format!("refs/heads/{branch}");
    if !worktree
        .try_exists()
        .map_err(|_| "workspace_path_unresolved")?
    {
        let worktree_arg = strip_windows_verbatim(worktree);
        let path = worktree_arg.to_str().ok_or("workspace_path_unresolved")?;
        let base = read(
            repo,
            &[
                "rev-parse",
                "--verify",
                "--end-of-options",
                &format!("{base_ref}^{{commit}}"),
            ],
        )?;
        if read(repo, &["show-ref", "--verify", &branch_ref]).is_ok() {
            read(repo, &["worktree", "add", "--", path, branch])?;
        } else {
            read(repo, &["worktree", "add", "-b", branch, "--", path, &base])?;
        }
    }
    if fs::canonicalize(worktree).ok().as_deref() != Some(worktree)
        || fs::canonicalize(read(worktree, &["rev-parse", "--show-toplevel"])?)
            .ok()
            .as_deref()
            != Some(worktree)
        || read(worktree, &["symbolic-ref", "--quiet", "HEAD"])? != branch_ref
        || common(worktree)? != repo_common
    {
        return Err("workspace_identity_conflict".into());
    }
    Ok((read(worktree, &["rev-parse", "HEAD"])?, repo_common))
}

fn exclude_worktree_dir(common_dir: &Path) -> Result<(), String> {
    let info = common_dir.join("info");
    let unavailable = |_| "workspace_git_exclude_unavailable".to_owned();
    fs::create_dir_all(&info).map_err(unavailable)?;
    let mut file = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(info.join("exclude"))
        .map_err(unavailable)?;
    FileExt::lock_exclusive(&file).map_err(unavailable)?;
    let mut existing = Vec::new();
    file.read_to_end(&mut existing).map_err(unavailable)?;
    let entry = format!("{}/", crate::docs_memory_routes::WORKTREE_SUBDIR);
    if !String::from_utf8_lossy(&existing)
        .lines()
        .any(|line| line.trim() == entry)
    {
        let newline = if existing.is_empty() || existing.ends_with(b"\n") {
            ""
        } else {
            "\n"
        };
        file.write_all(format!("{newline}{entry}\n").as_bytes())
            .map_err(unavailable)?;
        file.sync_data().map_err(unavailable)?;
    }
    Ok(())
}

const MAX_EQUIVALENT_SCAN_COMMITS: u64 = 256;

fn verify_synced(worktree: &Path, base_oid: &str) -> Result<(), String> {
    read(worktree, &["merge-base", "--is-ancestor", base_oid, "HEAD"])?;
    if !read(
        worktree,
        &["status", "--porcelain", "--ignore-submodules=none"],
    )?
    .is_empty()
    {
        return Err("wake_sync_incomplete".into());
    }
    Ok(())
}

fn trees_equal(worktree: &Path, left: &str, right: &str) -> bool {
    let Ok(left_tree) = read(
        worktree,
        &["rev-parse", "--verify", &format!("{left}^{{tree}}")],
    ) else {
        return false;
    };
    let Ok(right_tree) = read(
        worktree,
        &["rev-parse", "--verify", &format!("{right}^{{tree}}")],
    ) else {
        return false;
    };
    !left_tree.is_empty() && left_tree == right_tree
}

/// Code returned when the worktree tip moved while a synchronization was in
/// flight (for example a concurrent commit from the session or user).
const HEAD_MOVED: &str = "wake_sync_head_moved";

/// The user or an agent can commit in the worktree at any time, independently
/// of the repository lease. Never mutate a checkout whose live HEAD no longer
/// matches the OID captured at the start of the synchronization.
fn head_moved(worktree: &Path, expected: &str) -> bool {
    match read(worktree, &["rev-parse", "--verify", "HEAD^{commit}"]) {
        Ok(live) => live != expected,
        Err(_) => true,
    }
}

fn is_clean_merge_commit(worktree: &Path, commit: &str) -> bool {
    let Ok(line) = read(worktree, &["rev-list", "--parents", "-n", "1", commit]) else {
        return false;
    };
    let parts: Vec<&str> = line.split_whitespace().collect();
    // Conservatively treat octopus merges (>2 parents) as non-trivial.
    if parts.len() != 3 {
        return false;
    }
    let Ok(merge_tree_out) = read(
        worktree,
        &["merge-tree", "--write-tree", parts[1], parts[2]],
    ) else {
        return false;
    };
    let Some(expected_tree) = merge_tree_out.lines().next().map(str::trim) else {
        return false;
    };
    let Ok(actual_tree) = read(
        worktree,
        &["rev-parse", "--verify", &format!("{commit}^{{tree}}")],
    ) else {
        return false;
    };
    !expected_tree.is_empty() && expected_tree == actual_tree
}

fn all_merges_clean(worktree: &Path, base_oid: &str, head: &str) -> bool {
    let Ok(merges) = read(
        worktree,
        &["rev-list", "--merges", &format!("{base_oid}..{head}")],
    ) else {
        return false;
    };
    merges
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .all(|commit| is_clean_merge_commit(worktree, commit))
}

fn commit_has_file_changes(worktree: &Path, commit: &str) -> bool {
    read(
        worktree,
        &["diff-tree", "--no-commit-id", "--name-only", "-r", commit],
    )
    .map(|out| !out.is_empty())
    .unwrap_or(false)
}

fn cherry_marks_equivalent(cherry_output: &str, commit: &str) -> bool {
    cherry_output.lines().any(|line| {
        let mut parts = line.split_whitespace();
        parts.next() == Some("-") && parts.next() == Some(commit)
    })
}

/// Returns `true` ONLY when every commit in `base_oid..head` is provably already
/// present in `base_oid` (e.g. a worktree branched from an older `main` before
/// `main` was rebased onto upstream):
/// - `ahead` is bounded (`1..=MAX_EQUIVALENT_SCAN_COMMITS`).
/// - `head` shares a merge-base with `base_oid` and contains no remote commits.
/// - Every merge commit in `base_oid..head` is a clean unmodified 2-parent merge.
/// - Every non-merge commit in `base_oid..head` has non-empty file changes (so
///   intentional `--allow-empty` commits are preserved) and is patch-equivalent
///   (`git cherry` `-`) to an existing commit in `base_oid`.
/// - When `base_oid..head` contains only merge commits, `head^{tree} == base_oid^{tree}`.
fn all_ahead_equivalent_to_base(worktree: &Path, head: &str, base_oid: &str, ahead: u64) -> bool {
    if ahead == 0 || ahead > MAX_EQUIVALENT_SCAN_COMMITS {
        return false;
    }
    if read(worktree, &["merge-base", head, base_oid]).is_err() {
        return false;
    }
    let Ok((all, local)) = git_history::count_range(worktree, &format!("{base_oid}..{head}"))
    else {
        return false;
    };
    if all != local {
        return false;
    }
    // `ahead` must describe exactly the commits in `base_oid..head`; otherwise
    // it came from a different (stale) tip and the range is not trustworthy.
    if all != ahead as usize {
        return false;
    }
    if !all_merges_clean(worktree, base_oid, head) {
        return false;
    }
    let Ok(non_merges_raw) = read(
        worktree,
        &["rev-list", "--no-merges", &format!("{base_oid}..{head}")],
    ) else {
        return false;
    };
    let non_merges: Vec<&str> = non_merges_raw
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if non_merges.is_empty() {
        return trees_equal(worktree, head, base_oid);
    }
    let Ok(bulk_cherry) = read(worktree, &["cherry", base_oid, head]) else {
        return false;
    };
    for commit in non_merges {
        if !commit_has_file_changes(worktree, commit) {
            return false;
        }
        if cherry_marks_equivalent(&bulk_cherry, commit) {
            continue;
        }
        // When an earlier merge on `head` already brought in the upstream twin
        // of `commit`, `git cherry <base_oid> <head>` cannot see that twin in
        // `head..base_oid`. Re-check `commit` directly against `base_oid`.
        let Ok(single_cherry) = read(worktree, &["cherry", base_oid, commit]) else {
            return false;
        };
        if !cherry_marks_equivalent(&single_cherry, commit) {
            return false;
        }
    }
    true
}

/// Read-only probe used by `session_merge` to distinguish clean ghost-diverged
/// worktrees (every `ahead` commit already patch-equivalent in `base_branch`)
/// from branches with genuine unmerged work.
pub fn is_equivalent_only_ahead(worktree: &Path, base_branch: &str) -> bool {
    if base_branch.is_empty() {
        return false;
    }
    let Ok(head) = read(worktree, &["rev-parse", "--verify", "HEAD^{commit}"]) else {
        return false;
    };
    let Ok(base_oid) = read(
        worktree,
        &[
            "rev-parse",
            "--verify",
            &format!("refs/heads/{base_branch}^{{commit}}"),
        ],
    ) else {
        return false;
    };
    let Ok(counts) = read(
        worktree,
        &[
            "rev-list",
            "--left-right",
            "--count",
            &format!("{head}...{base_oid}"),
        ],
    ) else {
        return false;
    };
    let mut parts = counts
        .split_whitespace()
        .filter_map(|n| n.parse::<u64>().ok());
    let ahead = parts.next().unwrap_or(0);
    let behind = parts.next().unwrap_or(0);
    if ahead == 0 || ahead > MAX_EQUIVALENT_SCAN_COMMITS {
        return false;
    }
    if behind == 0 && !trees_equal(worktree, &head, &base_oid) {
        return false;
    }
    all_ahead_equivalent_to_base(worktree, &head, &base_oid, ahead)
}

fn align_equivalent_to_base(
    worktree: &Path,
    branch: &str,
    head: &str,
    base_oid: &str,
    backup_namespace: &str,
) -> Result<String, String> {
    if head_moved(worktree, head) {
        return Err(HEAD_MOVED.to_owned());
    }
    let namespace = if backup_namespace.is_empty() {
        "wake-backups"
    } else {
        backup_namespace
    };
    let backup = format!("refs/multicc/{namespace}/{branch}/{head}");
    read(worktree, &["update-ref", "--create-reflog", &backup, head])?;
    if head_moved(worktree, head) {
        return Err(HEAD_MOVED.to_owned());
    }
    git(worktree, &["reset", "--keep", base_oid], &BTreeMap::new())?;
    verify_synced(worktree, base_oid)?;
    Ok(backup)
}

pub fn synchronize(
    repo: &Path,
    worktree: &Path,
    branch: &str,
    base: Option<&str>,
) -> Result<SyncResult, String> {
    synchronize_with_mode(
        repo,
        worktree,
        branch,
        base,
        SyncMode::FastForwardOrRebase,
        "wake-backups",
    )
}

pub fn synchronize_with_mode(
    repo: &Path,
    worktree: &Path,
    branch: &str,
    base: Option<&str>,
    mode: SyncMode,
    backup_namespace: &str,
) -> Result<SyncResult, String> {
    let skip_plain = |code| Ok(outcome("skipped", Some(code), None, None, 0, 0));
    let canonical_repo = fs::canonicalize(repo).ok();
    let canonical_worktree = fs::canonicalize(worktree).ok();
    if canonical_repo.is_some() && canonical_repo == canonical_worktree {
        return skip_plain("wake_sync_main_repo");
    }
    let meta = read(
        worktree,
        &[
            "rev-parse",
            "--show-toplevel",
            "--git-dir",
            "--git-common-dir",
            "HEAD",
        ],
    )?;
    let meta_lines: Vec<&str> = meta.lines().collect();
    if meta_lines.len() != 4 {
        return Err("wake_sync_git_failed".into());
    }
    let (top, git_dir_raw, wt_common_raw, head) = (
        meta_lines[0],
        meta_lines[1],
        meta_lines[2],
        meta_lines[3].to_owned(),
    );
    if fs::canonicalize(top).ok() != canonical_worktree
        || read(worktree, &["symbolic-ref", "--quiet", "HEAD"]).ok()
            != Some(format!("refs/heads/{branch}"))
    {
        return skip_plain("wake_sync_branch_mismatch");
    }
    let repo_common_raw = read(repo, &["rev-parse", "--git-common-dir"])?;
    let repo_common =
        fs::canonicalize(repo.join(repo_common_raw)).map_err(|_| "wake_sync_git_failed")?;
    let wt_common =
        fs::canonicalize(worktree.join(wt_common_raw)).map_err(|_| "wake_sync_git_failed")?;
    if repo_common != wt_common {
        return skip_plain("wake_sync_branch_mismatch");
    }
    let git_dir = worktree.join(git_dir_raw);
    for marker in [
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "BISECT_START",
        "rebase-merge",
        "rebase-apply",
        "sequencer",
    ] {
        if git_dir
            .join(marker)
            .try_exists()
            .map_err(|_| "wake_sync_git_failed")?
        {
            return skip_plain("wake_sync_git_operation_active");
        }
    }
    let base = match base.filter(|name| !name.is_empty()) {
        Some(name) => name.to_owned(),
        None => read(repo, &["symbolic-ref", "--quiet", "--short", "HEAD"])
            .unwrap_or_else(|_| "main".into()),
    };
    if base == branch {
        return Ok(outcome("current", None, None, Some(base), 0, 0));
    }
    let base_ref = format!("refs/heads/{base}");
    let base_oid = match read(
        worktree,
        &["rev-parse", "--verify", &format!("{base_ref}^{{commit}}")],
    ) {
        Ok(oid) => oid,
        Err(_) => {
            return Ok(outcome(
                "skipped",
                Some("wake_sync_base_missing"),
                None,
                Some(base),
                0,
                0,
            ))
        }
    };
    // Count against the captured `head` OID, not the live `HEAD` ref: a commit
    // landing between the snapshot and this read would otherwise mix two tips
    // (wrong `ahead` paired with a stale `head`) and can trick the equivalence
    // check into resetting away real local commits.
    let counts = read(
        worktree,
        &[
            "rev-list",
            "--left-right",
            "--count",
            &format!("{head}...{base_oid}"),
        ],
    )?;
    let counts: Vec<_> = counts.split_whitespace().collect();
    if counts.len() != 2 {
        return Err("wake_sync_git_failed".into());
    }
    let ahead = counts[0]
        .parse::<u64>()
        .map_err(|_| "wake_sync_git_failed".to_owned())?;
    let behind = counts[1]
        .parse::<u64>()
        .map_err(|_| "wake_sync_git_failed".to_owned())?;
    if head_moved(worktree, &head) {
        return Ok(outcome(
            "skipped",
            Some(HEAD_MOVED),
            None,
            Some(base),
            ahead,
            behind,
        ));
    }
    if behind == 0 {
        if ahead > 0
            && read(
                worktree,
                &[
                    "status",
                    "--porcelain",
                    "--untracked-files=all",
                    "--ignore-submodules=none",
                ],
            )?
            .is_empty()
            && trees_equal(worktree, &head, &base_oid)
            && all_ahead_equivalent_to_base(worktree, &head, &base_oid, ahead)
        {
            if head_moved(worktree, &head) {
                return Ok(outcome(
                    "skipped",
                    Some(HEAD_MOVED),
                    None,
                    Some(base),
                    ahead,
                    0,
                ));
            }
            return Ok(
                match align_equivalent_to_base(worktree, branch, &head, &base_oid, backup_namespace)
                {
                    Ok(backup) => outcome("fast_forward", None, Some(backup), Some(base), ahead, 0),
                    Err(err) if err == HEAD_MOVED => {
                        outcome("skipped", Some(HEAD_MOVED), None, Some(base), ahead, 0)
                    }
                    Err(err) => return Err(err),
                },
            );
        }
        return Ok(outcome("current", None, None, Some(base), ahead, 0));
    }
    if !read(
        worktree,
        &[
            "status",
            "--porcelain",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ],
    )?
    .is_empty()
    {
        if mode == SyncMode::FastForwardOnly && ahead > 0 {
            return Ok(outcome(
                "skipped",
                Some("auto_sync_ahead_requires_rebase"),
                None,
                Some(base),
                ahead,
                behind,
            ));
        }
        return Ok(outcome(
            "skipped",
            Some("wake_sync_dirty"),
            None,
            Some(base),
            ahead,
            behind,
        ));
    }
    if ahead == 0 {
        if head_moved(worktree, &head) {
            return Ok(outcome(
                "skipped",
                Some(HEAD_MOVED),
                None,
                Some(base),
                ahead,
                behind,
            ));
        }
        git(
            worktree,
            &["merge", "--ff-only", &base_oid],
            &BTreeMap::new(),
        )?;
        verify_synced(worktree, &base_oid)?;
        return Ok(outcome("fast_forward", None, None, Some(base), 0, behind));
    }
    // A disconnected history is not a safe automatic replay target.
    if read(worktree, &["merge-base", "HEAD", &base_oid]).is_err() {
        return Ok(outcome(
            "skipped",
            Some("wake_sync_unrelated_history"),
            None,
            Some(base),
            ahead,
            behind,
        ));
    }
    // Never rewrite remote commits during an automatic rebase.
    let (all, local) = match git_history::count_range(worktree, &format!("{base_oid}..HEAD")) {
        Ok(counts) => counts,
        Err(_) => {
            return Ok(outcome(
                "skipped",
                Some("wake_sync_git_failed"),
                None,
                Some(base),
                ahead,
                behind,
            ))
        }
    };
    // Rebase would rewrite remote commits that are not already in the base.
    // Leave them for an explicit history-preserving merge instead.
    if all != local {
        return Ok(outcome(
            "skipped",
            Some("wake_sync_remote_history"),
            None,
            Some(base),
            ahead,
            behind,
        ));
    }
    // If every local commit in `base_oid..HEAD` is already patch-equivalent in
    // `base_oid` (e.g. `main` was rebased onto upstream while this worktree sat
    // idle), align cleanly to `base_oid` even in background `FastForwardOnly`
    // mode, saving a durable backup ref first.
    if all_ahead_equivalent_to_base(worktree, &head, &base_oid, ahead) {
        if head_moved(worktree, &head) {
            return Ok(outcome(
                "skipped",
                Some(HEAD_MOVED),
                None,
                Some(base),
                ahead,
                behind,
            ));
        }
        return Ok(
            match align_equivalent_to_base(worktree, branch, &head, &base_oid, backup_namespace) {
                Ok(backup) => outcome(
                    "fast_forward",
                    None,
                    Some(backup),
                    Some(base),
                    ahead,
                    behind,
                ),
                Err(err) if err == HEAD_MOVED => {
                    outcome("skipped", Some(HEAD_MOVED), None, Some(base), ahead, behind)
                }
                Err(err) => return Err(err),
            },
        );
    }
    if mode == SyncMode::FastForwardOnly {
        return Ok(outcome(
            "skipped",
            Some("auto_sync_ahead_requires_rebase"),
            None,
            Some(base),
            ahead,
            behind,
        ));
    }
    if head_moved(worktree, &head) {
        return Ok(outcome(
            "skipped",
            Some(HEAD_MOVED),
            None,
            Some(base),
            ahead,
            behind,
        ));
    }
    let env = BTreeMap::new();
    let namespace = if backup_namespace.is_empty() {
        "wake-backups"
    } else {
        backup_namespace
    };
    let backup = format!("refs/multicc/{namespace}/{branch}/{head}");
    read(worktree, &["update-ref", "--create-reflog", &backup, &head])?;
    if head_moved(worktree, &head) {
        return Ok(outcome(
            "skipped",
            Some(HEAD_MOVED),
            Some(backup),
            Some(base),
            ahead,
            behind,
        ));
    }
    // Only pass `--rebase-merges` when a merge commit in `base_oid..HEAD`
    // carries non-trivial merge edits; clean merges from an older `main`
    // topology linearize cleanly without leaving empty ghost merge commits.
    let preserve_merges = !all_merges_clean(worktree, &base_oid, &head);
    let mut rebase_args = vec![
        "-c",
        "rebase.autoStash=false",
        "-c",
        "rebase.updateRefs=false",
        "rebase",
        "--no-autostash",
    ];
    if preserve_merges {
        rebase_args.push("--rebase-merges");
    } else {
        rebase_args.push("--empty=drop");
    }
    rebase_args.push(&base_oid);
    let result = git(worktree, &rebase_args, &env);
    if result.is_err() {
        let conflicted = !read(worktree, &["diff", "--name-only", "--diff-filter=U"])
            .unwrap_or_default()
            .is_empty();
        // This invocation began with no Git operation, so any rebase here is
        // ours. Abort restores the retained session tip and its snapshot bytes.
        let aborted = read(worktree, &["rebase", "--abort"]).is_ok();
        let restored = read(worktree, &["rev-parse", "HEAD"]).ok() == Some(head)
            && read(worktree, &["status", "--porcelain"]).is_ok_and(|s| s.is_empty())
            && (!conflicted || aborted);
        return Ok(outcome(
            "skipped",
            Some(if !restored {
                "wake_sync_recovery_required"
            } else if conflicted {
                "wake_sync_conflict"
            } else {
                "wake_sync_rebase_failed"
            }),
            Some(backup),
            Some(base),
            ahead,
            behind,
        ));
    }
    verify_synced(worktree, &base_oid)?;
    Ok(outcome(
        "rebase",
        None,
        Some(backup),
        Some(base),
        ahead,
        behind,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn git_ok(cwd: &Path, args: &[&str]) -> String {
        let out = crate::git_binary::command_in(cwd)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "commit.gpgSign=false",
            ])
            .args(args)
            .output()
            .expect("run git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    #[test]
    fn windows_checkout_claims_match_ordinary_and_verbatim_spellings() {
        for (plain, canonical) in [
            (
                r"c:/项目 repo/.multicc-worktrees/s1/",
                r"\\?\C:\项目 repo\.multicc-worktrees\s1",
            ),
            (r"\\Server\Share\checkout", r"\\?\UNC\server\share\checkout"),
        ] {
            assert_eq!(windows_worktree_key(plain), windows_worktree_key(canonical));
            assert_eq!(same_worktree_path(plain, canonical), cfg!(windows));
        }
        assert_ne!(
            windows_worktree_key(r"C:\repo"),
            windows_worktree_key(r"D:\repo")
        );
        assert_ne!(
            windows_worktree_key(r"\\a\share"),
            windows_worktree_key(r"\\b\share")
        );
        assert!(!same_worktree_path("repo/a", "repo/ab"));
    }

    #[test]
    fn keeps_plain_git_paths_unchanged() {
        let path = Path::new("workspace/repository.bundle");
        assert_eq!(strip_windows_verbatim(path).as_ref(), path);
    }

    #[cfg(windows)]
    #[test]
    fn strips_verbatim_windows_git_paths() {
        assert_eq!(
            strip_windows_verbatim(Path::new(r"\\?\C:\workspace\repository.bundle")).as_ref(),
            Path::new(r"C:\workspace\repository.bundle")
        );
        assert_eq!(
            strip_windows_verbatim(Path::new(r"\\?\UNC\server\share\repository.bundle")).as_ref(),
            Path::new(r"\\server\share\repository.bundle")
        );
    }

    fn init_repo_with_worktree(tag: &str, branch: &str) -> (PathBuf, PathBuf) {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let repo = std::env::temp_dir().join(format!(
            "multicc-worktree-sync-{tag}-{}-{nanos}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&repo);
        fs::create_dir_all(&repo).unwrap();
        git_ok(&repo, &["init", "-b", "main"]);
        git_ok(&repo, &["config", "core.autocrlf", "false"]);
        git_ok(&repo, &["config", "user.name", "Test"]);
        git_ok(&repo, &["config", "user.email", "test@example.com"]);
        fs::write(repo.join("base.txt"), "v1\n").unwrap();
        git_ok(&repo, &["add", "base.txt"]);
        git_ok(&repo, &["commit", "-m", "initial"]);
        let wt = repo.join(".multicc-worktrees").join("wt1");
        fs::create_dir_all(wt.parent().unwrap()).unwrap();
        git_ok(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                branch,
                wt.to_str().unwrap(),
                "main",
            ],
        );
        (repo.canonicalize().unwrap(), wt.canonicalize().unwrap())
    }

    #[test]
    fn fast_forward_only_syncs_clean_behind_and_skips_ahead() {
        let (repo, wt) = init_repo_with_worktree("ff-only", "multicc/ff");
        fs::write(repo.join("base.txt"), "v2\n").unwrap();
        git_ok(&repo, &["add", "base.txt"]);
        git_ok(&repo, &["commit", "-m", "main v2"]);

        let res = synchronize_with_mode(
            &repo,
            &wt,
            "multicc/ff",
            Some("main"),
            SyncMode::FastForwardOnly,
            "auto-sync-backups",
        )
        .unwrap();
        assert!(res.updated());
        assert_eq!(res.action, "fast_forward");
        assert_eq!(res.base_branch.as_deref(), Some("main"));
        assert_eq!(res.ahead, 0);
        assert_eq!(res.behind, 1);
        assert_eq!(fs::read_to_string(wt.join("base.txt")).unwrap(), "v2\n");

        // Now diverge: 1 commit on wt, 1 commit on main.
        fs::write(wt.join("feat.txt"), "feat\n").unwrap();
        git_ok(&wt, &["add", "feat.txt"]);
        git_ok(&wt, &["commit", "-m", "feat"]);
        fs::write(repo.join("base.txt"), "v3\n").unwrap();
        git_ok(&repo, &["add", "base.txt"]);
        git_ok(&repo, &["commit", "-m", "main v3"]);

        let skipped = synchronize_with_mode(
            &repo,
            &wt,
            "multicc/ff",
            Some("main"),
            SyncMode::FastForwardOnly,
            "auto-sync-backups",
        )
        .unwrap();
        assert!(!skipped.ok);
        assert_eq!(skipped.action, "skipped");
        assert_eq!(skipped.code, Some("auto_sync_ahead_requires_rebase"));
        assert_eq!(skipped.ahead, 1);
        assert_eq!(skipped.behind, 1);
        assert_eq!(fs::read_to_string(wt.join("base.txt")).unwrap(), "v2\n");

        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn rebase_mode_rebases_cleanly_and_aborts_on_conflict() {
        let (repo, wt) = init_repo_with_worktree("rebase", "multicc/rb");
        fs::write(wt.join("feat.txt"), "feat\n").unwrap();
        git_ok(&wt, &["add", "feat.txt"]);
        git_ok(&wt, &["commit", "-m", "feat"]);

        fs::write(repo.join("base.txt"), "v2\n").unwrap();
        git_ok(&repo, &["add", "base.txt"]);
        git_ok(&repo, &["commit", "-m", "main v2"]);
        let main_head = git_ok(&repo, &["rev-parse", "HEAD"]);

        let rebased = synchronize_with_mode(
            &repo,
            &wt,
            "multicc/rb",
            Some("main"),
            SyncMode::FastForwardOrRebase,
            "auto-sync-backups",
        )
        .unwrap();
        assert!(rebased.updated());
        assert_eq!(rebased.action, "rebase");
        assert_eq!(rebased.ahead, 1);
        assert_eq!(rebased.behind, 1);
        assert!(rebased
            .backup_ref
            .as_deref()
            .is_some_and(|r| r.starts_with("refs/multicc/auto-sync-backups/multicc/rb/")));
        git_ok(&wt, &["merge-base", "--is-ancestor", &main_head, "HEAD"]);
        assert_eq!(fs::read_to_string(wt.join("base.txt")).unwrap(), "v2\n");
        assert_eq!(fs::read_to_string(wt.join("feat.txt")).unwrap(), "feat\n");

        // Now create a conflict on base.txt.
        fs::write(wt.join("base.txt"), "wt-edit\n").unwrap();
        git_ok(&wt, &["add", "base.txt"]);
        git_ok(&wt, &["commit", "-m", "wt edit"]);
        let wt_head_before = git_ok(&wt, &["rev-parse", "HEAD"]);

        fs::write(repo.join("base.txt"), "main-edit\n").unwrap();
        git_ok(&repo, &["add", "base.txt"]);
        git_ok(&repo, &["commit", "-m", "main edit"]);

        let conflicted = synchronize_with_mode(
            &repo,
            &wt,
            "multicc/rb",
            Some("main"),
            SyncMode::FastForwardOrRebase,
            "auto-sync-backups",
        )
        .unwrap();
        assert!(!conflicted.ok);
        assert_eq!(conflicted.action, "skipped");
        assert_eq!(conflicted.code, Some("wake_sync_conflict"));
        assert_eq!(git_ok(&wt, &["rev-parse", "HEAD"]), wt_head_before);
        assert!(git_ok(&wt, &["status", "--porcelain"]).is_empty());

        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn skips_dirty_and_main_repo_and_fast_paths_current() {
        let (repo, wt) = init_repo_with_worktree("guards", "multicc/guards");

        // Main repo guard.
        let main_skip = synchronize_with_mode(
            &repo,
            &repo,
            "main",
            Some("main"),
            SyncMode::FastForwardOrRebase,
            "auto-sync-backups",
        )
        .unwrap();
        assert_eq!(main_skip.code, Some("wake_sync_main_repo"));

        // Dirty file while behind == 0 fast-paths to current without touching worktree.
        fs::write(wt.join("untracked.tmp"), "scratch\n").unwrap();
        let current = synchronize_with_mode(
            &repo,
            &wt,
            "multicc/guards",
            Some("main"),
            SyncMode::FastForwardOrRebase,
            "auto-sync-backups",
        )
        .unwrap();
        assert!(current.ok);
        assert_eq!(current.action, "current");
        assert_eq!(current.behind, 0);

        // Once main advances, dirty worktree is skipped.
        fs::write(repo.join("base.txt"), "v2\n").unwrap();
        git_ok(&repo, &["add", "base.txt"]);
        git_ok(&repo, &["commit", "-m", "main v2"]);
        let dirty_skip = synchronize_with_mode(
            &repo,
            &wt,
            "multicc/guards",
            Some("main"),
            SyncMode::FastForwardOrRebase,
            "auto-sync-backups",
        )
        .unwrap();
        assert!(!dirty_skip.ok);
        assert_eq!(dirty_skip.code, Some("wake_sync_dirty"));

        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn fast_forward_only_aligns_pure_equivalent_ghost_divergence_after_base_rebase() {
        let (repo, wt) = init_repo_with_worktree("ghost-ff", "multicc/ghost");

        // Simulate local main having commit A, then worktree fast-forwards to A.
        let initial = git_ok(&repo, &["rev-parse", "HEAD"]);
        fs::write(repo.join("local.txt"), "local-change\n").unwrap();
        git_ok(&repo, &["add", "local.txt"]);
        git_ok(&repo, &["commit", "-m", "local A"]);
        let local_a = git_ok(&repo, &["rev-parse", "HEAD"]);
        git_ok(&wt, &["merge", "--ff-only", &local_a]);

        // Simulate dual-machine sync rebasing main onto an upstream commit U,
        // rewriting local A into patch-equivalent A'.
        git_ok(&repo, &["checkout", "-b", "upstream-tmp", &initial]);
        fs::write(repo.join("upstream.txt"), "upstream-change\n").unwrap();
        git_ok(&repo, &["add", "upstream.txt"]);
        git_ok(&repo, &["commit", "-m", "upstream U"]);
        let upstream_u = git_ok(&repo, &["rev-parse", "HEAD"]);
        git_ok(&repo, &["checkout", "main"]);
        git_ok(&repo, &["rebase", &upstream_u]);
        git_ok(&repo, &["branch", "-D", "upstream-tmp"]);
        let new_main = git_ok(&repo, &["rev-parse", "HEAD"]);
        assert_ne!(new_main, local_a);

        // Worktree now appears ahead 1 / behind 2, but has zero unique work.
        assert!(is_equivalent_only_ahead(&wt, "main"));

        let res = synchronize_with_mode(
            &repo,
            &wt,
            "multicc/ghost",
            Some("main"),
            SyncMode::FastForwardOnly,
            "auto-sync-backups",
        )
        .unwrap();
        assert!(res.updated());
        assert_eq!(res.action, "fast_forward");
        assert!(res
            .backup_ref
            .as_deref()
            .is_some_and(|r| r.starts_with("refs/multicc/auto-sync-backups/multicc/ghost/")));
        assert_eq!(git_ok(&wt, &["rev-parse", "HEAD"]), new_main);
        assert_eq!(
            git_ok(&wt, &["rev-list", "--left-right", "--count", "HEAD...main"]),
            "0\t0"
        );
        assert_eq!(
            fs::read_to_string(wt.join("upstream.txt")).unwrap(),
            "upstream-change\n"
        );
        assert_eq!(
            fs::read_to_string(wt.join("local.txt")).unwrap(),
            "local-change\n"
        );

        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn stale_head_snapshot_cannot_align_away_a_concurrent_commit() {
        let (repo, wt) = init_repo_with_worktree("stale-head", "multicc/stale");
        let initial = git_ok(&repo, &["rev-parse", "HEAD"]);

        // The sync captured `head = initial` before this commit landed, while a
        // live count against HEAD would report ahead = 1. The equivalence check
        // must reject the inconsistent pair instead of reporting the empty
        // `initial..initial` range as "equivalent".
        fs::write(wt.join("feature.txt"), "feat\n").unwrap();
        git_ok(&wt, &["add", "feature.txt"]);
        git_ok(&wt, &["commit", "-m", "worktree feat"]);
        let feature = git_ok(&wt, &["rev-parse", "HEAD"]);

        assert!(!all_ahead_equivalent_to_base(&wt, &initial, &initial, 1));

        // Alignment also refuses to touch a checkout whose live HEAD moved past
        // the captured snapshot, keeping the commit reachable from the branch.
        let err = align_equivalent_to_base(
            &wt,
            "multicc/stale",
            &initial,
            &initial,
            "auto-sync-backups",
        )
        .unwrap_err();
        assert_eq!(err, HEAD_MOVED);
        assert_eq!(git_ok(&wt, &["rev-parse", "HEAD"]), feature);
        assert_eq!(
            git_ok(&wt, &["rev-list", "--left-right", "--count", "HEAD...main"]),
            "1\t0"
        );

        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn cleans_ghost_merge_when_behind_is_zero_and_linearizes_clean_merges_on_rebase() {
        let (repo, wt) = init_repo_with_worktree("ghost-merge", "multicc/gm");
        let initial = git_ok(&repo, &["rev-parse", "HEAD"]);

        // Create pre-rebase commit A on side branch and patch-equivalent A' on main.
        git_ok(&repo, &["checkout", "-b", "pre-rebase", &initial]);
        fs::write(repo.join("shared.txt"), "same-content\n").unwrap();
        git_ok(&repo, &["add", "shared.txt"]);
        git_ok(&repo, &["commit", "-m", "A"]);
        let old_a = git_ok(&repo, &["rev-parse", "HEAD"]);

        git_ok(&repo, &["checkout", "main"]);
        fs::write(repo.join("other.txt"), "other\n").unwrap();
        git_ok(&repo, &["add", "other.txt"]);
        git_ok(&repo, &["commit", "-m", "other"]);
        fs::write(repo.join("shared.txt"), "same-content\n").unwrap();
        git_ok(&repo, &["add", "shared.txt"]);
        git_ok(&repo, &["commit", "-m", "A prime"]);
        let main_head = git_ok(&repo, &["rev-parse", "HEAD"]);

        // Put worktree at an empty merge of main_head + old_a (ahead 2 / behind 0).
        git_ok(&wt, &["merge", "--ff-only", &main_head]);
        git_ok(&wt, &["merge", "--no-ff", "-m", "ghost merge", &old_a]);
        assert_eq!(
            git_ok(&wt, &["rev-list", "--left-right", "--count", "HEAD...main"]),
            "2\t0"
        );
        assert!(is_equivalent_only_ahead(&wt, "main"));

        let cleaned = synchronize_with_mode(
            &repo,
            &wt,
            "multicc/gm",
            Some("main"),
            SyncMode::FastForwardOnly,
            "auto-sync-backups",
        )
        .unwrap();
        assert!(cleaned.updated());
        assert_eq!(cleaned.action, "fast_forward");
        assert_eq!(git_ok(&wt, &["rev-parse", "HEAD"]), main_head);
        assert_eq!(
            git_ok(&wt, &["rev-list", "--left-right", "--count", "HEAD...main"]),
            "0\t0"
        );

        // Now recreate ghost merge + a real unique commit, advance main, and rebase:
        // linear rebase drops the ghost merge + duplicate commit and keeps only the unique commit.
        git_ok(&wt, &["merge", "--no-ff", "-m", "ghost merge 2", &old_a]);
        fs::write(wt.join("unique.txt"), "mine\n").unwrap();
        git_ok(&wt, &["add", "unique.txt"]);
        git_ok(&wt, &["commit", "-m", "unique work"]);
        assert!(!is_equivalent_only_ahead(&wt, "main"));

        fs::write(repo.join("new_main.txt"), "main-next\n").unwrap();
        git_ok(&repo, &["add", "new_main.txt"]);
        git_ok(&repo, &["commit", "-m", "main next"]);
        let main_next = git_ok(&repo, &["rev-parse", "HEAD"]);

        let rebased = synchronize_with_mode(
            &repo,
            &wt,
            "multicc/gm",
            Some("main"),
            SyncMode::FastForwardOrRebase,
            "auto-sync-backups",
        )
        .unwrap();
        assert!(rebased.updated());
        assert_eq!(rebased.action, "rebase");
        assert_eq!(
            git_ok(&wt, &["rev-list", "--left-right", "--count", "HEAD...main"]),
            "1\t0"
        );
        git_ok(&wt, &["merge-base", "--is-ancestor", &main_next, "HEAD"]);
        assert_eq!(fs::read_to_string(wt.join("unique.txt")).unwrap(), "mine\n");
        assert_eq!(
            fs::read_to_string(wt.join("new_main.txt")).unwrap(),
            "main-next\n"
        );

        git_ok(&repo, &["branch", "-D", "pre-rebase"]);
        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn never_treats_allow_empty_or_ours_merge_as_equivalent() {
        let (repo, wt) = init_repo_with_worktree("safe-equiv", "multicc/safe");

        // 1. Intentional --allow-empty commit must never be dropped.
        git_ok(&wt, &["commit", "--allow-empty", "-m", "marker"]);
        assert!(!is_equivalent_only_ahead(&wt, "main"));

        // 2. Clean branch with `-s ours` merge that discarded a main commit must not be dropped.
        let (repo2, wt2) = init_repo_with_worktree("safe-ours", "multicc/ours");
        fs::write(repo2.join("main_only.txt"), "keep-me\n").unwrap();
        git_ok(&repo2, &["add", "main_only.txt"]);
        git_ok(&repo2, &["commit", "-m", "main feature"]);
        let main_feat = git_ok(&repo2, &["rev-parse", "HEAD"]);
        git_ok(
            &wt2,
            &["merge", "-s", "ours", "-m", "discard main", &main_feat],
        );
        assert!(!is_equivalent_only_ahead(&wt2, "main"));

        let _ = fs::remove_dir_all(&repo);
        let _ = fs::remove_dir_all(&repo2);
    }
}
