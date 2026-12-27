//! Stage a new checkout while leaving the source available for state recovery.
use super::{checkout_head, common_dir, repo_lock, valid_id};
use crate::app::directory_list::{git, git_output, git_output_with_env, git_run};
use multicc_core::{docs_memory_routes::WORKTREE_SUBDIR, random_id, worktree_sync};
use std::{
    collections::HashSet,
    fs as sync_fs,
    io::{self, Read},
    path::{Component, Path, PathBuf},
};
use tokio::{fs, io::AsyncWriteExt, sync::OwnedMutexGuard};

pub(crate) struct WorktreeMigration {
    pub(crate) source_repo: PathBuf,
    pub(crate) source_worktree: PathBuf,
    pub(crate) source_branch: String,
    pub(crate) target_repo: PathBuf,
    pub(crate) target_session_id: String,
    /// A local target branch, a full ref or a full commit ID. None preserves source HEAD.
    pub(crate) target_base: Option<String>,
    pub(crate) carry_dirty: bool,
}

pub(crate) struct PreparedWorktree {
    pub(crate) source_head: String,
    pub(crate) path: PathBuf,
    pub(crate) branch: String,
    pub(crate) head: String,
    pub(crate) patch_bytes: usize,
    pub(crate) untracked_files: usize,
    pub(crate) ignored_paths: usize,
}

/// The lifecycle owner must reserve the target and hold source/target
/// admission fences until the durable binding is published. This stage only
/// prepares the destination. A retry may use the same compatible target.
pub(crate) async fn prepare_worktree_migration(
    migration: WorktreeMigration,
) -> Result<PreparedWorktree, String> {
    tokio::spawn(prepare(migration))
        .await
        .map_err(|err| err.to_string())?
}

async fn lock_repositories(
    source: &Path,
    target: &Path,
) -> Result<(OwnedMutexGuard<()>, Option<OwnedMutexGuard<()>>), String> {
    let source_key = common_dir(source).await?;
    let target_key = common_dir(target).await?;
    if source_key == target_key {
        return Ok((repo_lock(source).await.lock_owned().await, None));
    }
    let (first, second) = if source_key < target_key {
        (source, target)
    } else {
        (target, source)
    };
    Ok((
        repo_lock(first).await.lock_owned().await,
        Some(repo_lock(second).await.lock_owned().await),
    ))
}

async fn prepare(migration: WorktreeMigration) -> Result<PreparedWorktree, String> {
    if !valid_id(&migration.target_session_id) {
        return Err("WORKTREE_MIGRATION_INVALID_TARGET".into());
    }
    let source = fs::canonicalize(&migration.source_repo)
        .await
        .map_err(|err| err.to_string())?;
    let target = fs::canonicalize(&migration.target_repo)
        .await
        .map_err(|err| err.to_string())?;
    let _permits = lock_repositories(&source, &target).await?;
    let source_head = checkout_head(
        &source,
        &migration.source_worktree,
        &migration.source_branch,
    )
    .await?;
    let source_path = fs::canonicalize(&migration.source_worktree)
        .await
        .map_err(|err| err.to_string())?;
    let path = target
        .join(WORKTREE_SUBDIR)
        .join(&migration.target_session_id);
    let branch = format!("multicc/{}", migration.target_session_id);
    if source_path == path
        || (common_dir(&source).await? == common_dir(&target).await?
            && branch == migration.source_branch)
    {
        return Err("WORKTREE_MIGRATION_SAME_CHECKOUT".into());
    }
    let patch = working_patch(&source_path, false).await?;
    let untracked = untracked_paths(&source_path).await?;
    let ignored = git_output(
        &source_path,
        &[
            "ls-files",
            "-z",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
        ],
    )
    .await?;
    if !migration.carry_dirty && (!patch.is_empty() || !untracked.is_empty()) {
        return Err("WORKTREE_MIGRATION_SOURCE_DIRTY".into());
    }
    let head = target_head(
        &source,
        &target,
        &source_head,
        migration.target_base.as_deref(),
    )
    .await?;
    let top_path = git_run(&target, &["rev-parse", "--show-toplevel"]).await?;
    let top = fs::canonicalize(top_path.trim_end_matches(['\r', '\n']))
        .await
        .map_err(|err| err.to_string())?;

    let reference = format!("refs/heads/{branch}");
    let branches = git_run(
        &target,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            &reference,
        ],
    )
    .await?;
    let prefix = format!("{reference} ");
    if let Some(oid) = branches
        .lines()
        .find_map(|line| line.strip_prefix(prefix.as_str()))
    {
        if oid != head {
            return Err("WORKTREE_MIGRATION_TARGET_HEAD_CONFLICT".into());
        }
    }
    let (checkout, branch_for_git, base) = (path.clone(), branch.clone(), head.clone());
    let (actual, common) = tokio::task::spawn_blocking(move || {
        worktree_sync::materialize_planned(&top, &checkout, &branch_for_git, &base)
    })
    .await
    .map_err(|err| err.to_string())??;
    if actual != head {
        return Err("WORKTREE_MIGRATION_TARGET_HEAD_CONFLICT".into());
    }

    transfer(&source_path, &path, &common, &head, &patch, &untracked).await?;
    if checkout_head(&source, &source_path, &migration.source_branch).await? != source_head
        || working_patch(&source_path, false).await? != patch
        || untracked_paths(&source_path).await? != untracked
    {
        return Err("WORKTREE_MIGRATION_SOURCE_CHANGED".into());
    }
    Ok(PreparedWorktree {
        source_head,
        path,
        branch,
        head,
        patch_bytes: patch.len(),
        untracked_files: untracked.len(),
        ignored_paths: ignored
            .split(|byte| *byte == 0)
            .filter(|entry| !entry.is_empty())
            .count(),
    })
}

async fn shares_root_commit(source: &Path, target: &Path) -> bool {
    let Some(source_roots) = git(source, &["rev-list", "--max-parents=0", "HEAD"]).await else {
        return false;
    };
    let Some(target_roots) = git(target, &["rev-list", "--max-parents=0", "HEAD"]).await else {
        return false;
    };
    let roots: HashSet<&str> = source_roots
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    target_roots
        .lines()
        .map(str::trim)
        .any(|line| !line.is_empty() && roots.contains(line))
}

async fn target_head(
    source: &Path,
    target: &Path,
    head: &str,
    base: Option<&str>,
) -> Result<String, String> {
    if let Some(base) = base {
        let commit = format!("{base}^{{commit}}");
        return git_run(
            target,
            &["rev-parse", "--verify", "--end-of-options", &commit],
        )
        .await
        .map(|head| head.trim().to_owned());
    }
    let commit = format!("{head}^{{commit}}");
    if git(
        target,
        &["rev-parse", "--verify", "--end-of-options", &commit],
    )
    .await
    .is_none()
    {
        if !shares_root_commit(source, target).await {
            return Err("WORKTREE_MIGRATION_UNRELATED_REPO".into());
        }
        let source_arg = worktree_sync::strip_windows_verbatim(source);
        let source_arg = source_arg
            .to_str()
            .ok_or("WORKTREE_MIGRATION_INVALID_SOURCE")?;
        git_run(
            target,
            &[
                "fetch",
                "--no-tags",
                "--no-write-fetch-head",
                "--",
                source_arg,
                head,
            ],
        )
        .await?;
    }
    Ok(head.to_owned())
}

async fn working_patch(worktree: &Path, index_only: bool) -> Result<Vec<u8>, String> {
    let mut args = vec![
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--binary",
        "--full-index",
    ];
    if index_only {
        args.push("--cached");
    }
    args.extend(["HEAD", "--"]);
    git_output(worktree, &args).await
}

async fn untracked_paths(worktree: &Path) -> Result<Vec<PathBuf>, String> {
    let listing = git_output(
        worktree,
        &["ls-files", "--others", "--exclude-standard", "-z"],
    )
    .await?;
    listing
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            #[cfg(unix)]
            let path = {
                use std::os::unix::ffi::OsStrExt;
                PathBuf::from(std::ffi::OsStr::from_bytes(entry))
            };
            #[cfg(not(unix))]
            let path = PathBuf::from(std::str::from_utf8(entry).map_err(|err| err.to_string())?);
            if !path
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
            {
                return Err("WORKTREE_MIGRATION_UNSAFE_PATH".into());
            }
            Ok(path)
        })
        .collect()
}

struct TempDirectory(PathBuf);
impl Drop for TempDirectory {
    fn drop(&mut self) {
        let _ = sync_fs::remove_dir_all(&self.0);
    }
}

async fn transfer(
    source: &Path,
    target: &Path,
    common: &Path,
    head: &str,
    patch: &[u8],
    untracked: &[PathBuf],
) -> Result<(), String> {
    let expected_files: HashSet<_> = untracked.iter().map(PathBuf::as_path).collect();
    if untracked_paths(target)
        .await?
        .iter()
        .any(|path| !expected_files.contains(path.as_path()))
    {
        return Err("WORKTREE_MIGRATION_TARGET_DIRTY".into());
    }
    let actual_patch = working_patch(target, false).await?;
    let index_patch = working_patch(target, true).await?;
    if patch.is_empty() {
        if !actual_patch.is_empty() || !index_patch.is_empty() {
            return Err("WORKTREE_MIGRATION_TARGET_DIRTY".into());
        }
    } else {
        let operation = random_id::prefixed_id("migration").map_err(|err| err.to_string())?;
        let dir = common.join(operation);
        #[cfg_attr(windows, allow(unused_mut))] // mutated only by the unix mode() call
        let mut options = fs::DirBuilder::new();
        #[cfg(unix)]
        options.mode(0o700);
        options.create(&dir).await.map_err(|err| err.to_string())?;
        let temp = TempDirectory(dir);
        let patch_path = temp.0.join("carry.patch");
        let index = temp.0.join("index");
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        let mut file = options
            .open(&patch_path)
            .await
            .map_err(|err| err.to_string())?;
        file.write_all(patch).await.map_err(|err| err.to_string())?;
        file.flush().await.map_err(|err| err.to_string())?;
        drop(file);
        let patch_arg = worktree_sync::strip_windows_verbatim(&patch_path);
        let patch = patch_arg
            .to_str()
            .ok_or("WORKTREE_MIGRATION_INVALID_TARGET")?;
        let index = worktree_sync::strip_windows_verbatim(&index);
        let env = [("GIT_INDEX_FILE", index.as_os_str())];
        git_output_with_env(target, &["read-tree", head], &env).await?;
        git_output_with_env(
            target,
            &["apply", "--cached", "--whitespace=nowarn", "--", patch],
            &env,
        )
        .await
        .map_err(|err| format!("WORKTREE_MIGRATION_PATCH_CONFLICT: {err}"))?;
        let tree = git_output_with_env(target, &["write-tree"], &env).await?;
        let tree = std::str::from_utf8(&tree)
            .map_err(|err| err.to_string())?
            .trim();
        let expected = git_output(
            target,
            &[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--binary",
                "--full-index",
                head,
                tree,
                "--",
            ],
        )
        .await?;
        if actual_patch.is_empty() && index_patch.is_empty() && !expected.is_empty() {
            git_run(
                target,
                &["apply", "--index", "--whitespace=nowarn", "--", patch],
            )
            .await
            .map_err(|err| format!("WORKTREE_MIGRATION_PATCH_CONFLICT: {err}"))?;
        } else if actual_patch != expected || index_patch != expected {
            return Err("WORKTREE_MIGRATION_TARGET_DIRTY".into());
        }
        if working_patch(target, false).await? != expected
            || working_patch(target, true).await? != expected
        {
            return Err("WORKTREE_MIGRATION_TARGET_PATCH_UNVERIFIED".into());
        }
    }

    let (source, target, paths) = (source.to_owned(), target.to_owned(), untracked.to_vec());
    tokio::task::spawn_blocking(move || {
        for path in paths {
            copy_untracked(&source, &target, &path).map_err(|err| {
                format!(
                    "WORKTREE_MIGRATION_UNTRACKED_CONFLICT: {}: {err}",
                    path.display()
                )
            })?;
        }
        Ok(())
    })
    .await
    .map_err(|err| err.to_string())?
}

fn copy_untracked(source: &Path, target: &Path, relative: &Path) -> io::Result<()> {
    let from = source.join(relative);
    let to = target.join(relative);
    let source_parent = from
        .parent()
        .ok_or_else(|| io::Error::other("missing source parent"))?;
    if !sync_fs::canonicalize(source_parent)?.starts_with(source) {
        return Err(io::Error::other("source file escaped checkout"));
    }
    let parent = to
        .parent()
        .ok_or_else(|| io::Error::other("missing checkout parent"))?;
    for part in parent.ancestors().take_while(|path| *path != target) {
        if sync_fs::symlink_metadata(part).is_ok_and(|meta| meta.is_symlink()) {
            return Err(io::Error::other("checkout parent is a symbolic link"));
        }
    }
    sync_fs::create_dir_all(parent)?;
    if !sync_fs::canonicalize(parent)?.starts_with(target) {
        return Err(io::Error::other("destination escaped checkout"));
    }
    let source = sync_fs::symlink_metadata(&from)?;
    match sync_fs::symlink_metadata(&to) {
        Ok(dest)
            if source.is_symlink()
                && dest.is_symlink()
                && sync_fs::read_link(&from)? == sync_fs::read_link(&to)? =>
        {
            return Ok(())
        }
        Ok(dest)
            if source.is_file()
                && dest.is_file()
                && source.len() == dest.len()
                && identical(&from, &to, source.len())? =>
        {
            return Ok(())
        }
        Ok(_) => {
            return Err(io::Error::other(
                "destination already contains other content",
            ))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    if source.is_symlink() {
        let link = sync_fs::read_link(&from)?;
        #[cfg(unix)]
        return std::os::unix::fs::symlink(link, to);
        #[cfg(windows)]
        return if from.is_dir() {
            std::os::windows::fs::symlink_dir(link, to)
        } else {
            std::os::windows::fs::symlink_file(link, to)
        };
        #[cfg(not(any(unix, windows)))]
        return Err(io::Error::other("symbolic links are unavailable"));
    }
    if !source.is_file() {
        return Err(io::Error::other("unsupported untracked file type"));
    }
    let mut input = sync_fs::File::open(&from)?;
    let mut output = sync_fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&to)?;
    if let Err(err) =
        io::copy(&mut input, &mut output).and_then(|_| output.set_permissions(source.permissions()))
    {
        drop(output);
        let _ = sync_fs::remove_file(&to);
        return Err(err);
    }
    Ok(())
}

fn identical(from: &Path, to: &Path, mut remaining: u64) -> io::Result<bool> {
    let (mut from, mut to) = (sync_fs::File::open(from)?, sync_fs::File::open(to)?);
    let (mut left, mut right) = ([0u8; 8192], [0u8; 8192]);
    while remaining > 0 {
        let count = remaining.min(left.len() as u64) as usize;
        from.read_exact(&mut left[..count])?;
        to.read_exact(&mut right[..count])?;
        if left[..count] != right[..count] {
            return Ok(false);
        }
        remaining -= count as u64;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn run_git(repo: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(worktree_sync::strip_windows_verbatim(repo))
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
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

    fn init_repo(dir: &Path, file: &str, content: &str) {
        sync_fs::create_dir_all(dir).unwrap();
        run_git(dir, &["init", "-b", "main"]);
        run_git(dir, &["config", "user.email", "test@example.com"]);
        run_git(dir, &["config", "user.name", "Test"]);
        sync_fs::write(dir.join(file), content).unwrap();
        run_git(dir, &["add", "."]);
        run_git(dir, &["commit", "-m", "init"]);
    }

    #[tokio::test]
    async fn carry_changes_uses_a_separate_index_and_preserves_the_source() {
        let repo = super::super::tests::init_repo("迁移 patch");
        let source = super::super::create_worktree(&repo, "source", "main")
            .await
            .unwrap();
        sync_fs::write(source.join("base.txt"), "staged\n").unwrap();
        run_git(&source, &["add", "base.txt"]);
        sync_fs::write(source.join("base.txt"), "working\n").unwrap();
        sync_fs::write(source.join("新 file.txt"), "extra\n").unwrap();

        let prepared = prepare_worktree_migration(WorktreeMigration {
            source_repo: repo.clone(),
            source_worktree: source.clone(),
            source_branch: "multicc/source".into(),
            target_repo: repo.clone(),
            target_session_id: "destination".into(),
            target_base: None,
            carry_dirty: true,
        })
        .await
        .unwrap();

        assert_eq!(run_git(&source, &["show", ":base.txt"]), "staged");
        assert_eq!(
            sync_fs::read_to_string(source.join("base.txt")).unwrap(),
            "working\n"
        );
        assert_eq!(run_git(&prepared.path, &["show", ":base.txt"]), "working");
        assert_eq!(
            sync_fs::read_to_string(prepared.path.join("新 file.txt")).unwrap(),
            "extra\n"
        );
        assert_eq!(run_git(&repo, &["show", ":base.txt"]), "v1");
        assert!(!sync_fs::read_dir(repo.join(".git"))
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with("migration-")));
        let _ = sync_fs::remove_dir_all(repo);
    }

    #[tokio::test]
    async fn target_head_refuses_fetching_unrelated_repo_when_target_base_is_none() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "multicc-dir-migration-unrelated-{}-{nanos}",
            std::process::id()
        ));
        let source = root.join("source");
        let target = root.join("target");
        init_repo(&source, "src.txt", "source repo\n");
        init_repo(&target, "dst.txt", "target repo\n");

        let source_wt = source.join(WORKTREE_SUBDIR).join("s1");
        sync_fs::create_dir_all(source_wt.parent().unwrap()).unwrap();
        run_git(
            &source,
            &[
                "worktree",
                "add",
                "-b",
                "multicc/s1",
                source_wt.to_str().unwrap(),
                "main",
            ],
        );
        let source_head = run_git(&source_wt, &["rev-parse", "HEAD"]);

        let err = prepare_worktree_migration(WorktreeMigration {
            source_repo: source.clone(),
            source_worktree: source_wt,
            source_branch: "multicc/s1".into(),
            target_repo: target.clone(),
            target_session_id: "s1".into(),
            target_base: None,
            carry_dirty: false,
        })
        .await
        .err()
        .expect("unrelated repo migration without target_base must be refused");

        assert_eq!(err, "WORKTREE_MIGRATION_UNRELATED_REPO");
        assert!(
            git(&target, &["cat-file", "-t", &source_head])
                .await
                .is_none(),
            "source commit must not be fetched into unrelated target repo"
        );
        let _ = sync_fs::remove_dir_all(&root);
    }
}
