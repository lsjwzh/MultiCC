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
    let counts = read(
        worktree,
        &[
            "rev-list",
            "--left-right",
            "--count",
            &format!("HEAD...{base_oid}"),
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
    if behind == 0 {
        return Ok(outcome("current", None, None, Some(base), ahead, 0));
    }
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
    let env = BTreeMap::new();
    let namespace = if backup_namespace.is_empty() {
        "wake-backups"
    } else {
        backup_namespace
    };
    let backup = format!("refs/multicc/{namespace}/{branch}/{head}");
    read(worktree, &["update-ref", "--create-reflog", &backup, &head])?;
    let result = git(
        worktree,
        &[
            "-c",
            "rebase.autoStash=false",
            "-c",
            "rebase.updateRefs=false",
            "rebase",
            "--no-autostash",
            "--rebase-merges",
            &base_oid,
        ],
        &env,
    );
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
}
