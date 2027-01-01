//! Git materialization and safe cleanup shared by the directory and task lifecycles.
use super::{base_branch, git, git_output, git_run};
use crate::app::{directory_routes, App};
use multicc_core::{docs_memory_routes::WORKTREE_SUBDIR, random_id, worktree_sync};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    future::Future,
    path::{Component, Path, PathBuf},
    pin::Pin,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock, Weak,
    },
    time::Duration,
};
use tokio::fs;

#[path = "directory_hibernate.rs"]
mod hibernate;
#[path = "directory_migration.rs"]
mod migration;
pub(crate) use migration::{prepare_worktree_migration, WorktreeMigration};

type RepoLock = tokio::sync::Mutex<()>;
static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Weak<RepoLock>>>> = OnceLock::new();

pub(crate) async fn repo_lock(repo: &Path) -> Arc<RepoLock> {
    let key = common_dir(repo).await.unwrap_or_else(|_| repo.to_owned());
    let mut locks = LOCKS
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    locks.retain(|_, lock| lock.strong_count() > 0);
    if let Some(lock) = locks.get(&key).and_then(Weak::upgrade) {
        return lock;
    }
    let lock = Arc::new(RepoLock::new(()));
    locks.insert(key, Arc::downgrade(&lock));
    lock
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('.')
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

/// Create or validate an existing managed worktree. A retry uses the original
/// session branch so commits made before a crash remain reachable.
pub(crate) async fn create_worktree(
    repo: &Path,
    id: &str,
    base_branch: &str,
) -> Result<PathBuf, String> {
    materialize(repo, id, base_branch, false, false).await
}

/// Restore a hibernated checkout only if the saved branch is still present,
/// then run best-effort wake-sync onto `base_branch` while holding the
/// repository lease.
pub(crate) async fn restore_worktree(
    repo: &Path,
    id: &str,
    base_branch: &str,
) -> Result<PathBuf, String> {
    materialize(repo, id, base_branch, true, true).await
}

/// Restore a hibernated checkout while respecting the session's `autoSync` flag.
pub(crate) async fn restore_worktree_with_sync(
    repo: &Path,
    id: &str,
    base_branch: &str,
    auto_sync: bool,
) -> Result<PathBuf, String> {
    materialize(repo, id, base_branch, true, auto_sync).await
}

/// Validate a persisted checkout before making it runnable again.
pub(crate) async fn validate_worktree(
    repo: &Path,
    path: &Path,
    branch: &str,
) -> Result<String, String> {
    let repo = fs::canonicalize(repo)
        .await
        .map_err(|err| err.to_string())?;
    let lock = repo_lock(&repo).await;
    let _permit = lock.lock().await;
    checkout_head(&repo, path, branch).await
}

async fn checkout_head(repo: &Path, path: &Path, branch: &str) -> Result<String, String> {
    let id = branch
        .strip_prefix("multicc/")
        .filter(|id| valid_id(id))
        .ok_or("WORKTREE_BRANCH_MISMATCH")?;
    let path = fs::canonicalize(path)
        .await
        .map_err(|err| format!("WORKTREE_PATH_MISSING: {err}"))?;
    if path != repo.join(WORKTREE_SUBDIR).join(id)
        || common_dir(&path).await? != common_dir(repo).await?
    {
        return Err("WORKTREE_IDENTITY_CONFLICT".into());
    }
    let reference = format!("refs/heads/{branch}");
    let registered = registrations(repo)
        .await?
        .into_iter()
        .find(|entry| entry.path == path)
        .ok_or("WORKTREE_NOT_REGISTERED")?;
    if registered.branch.as_deref() != Some(reference.as_str()) {
        return Err("WORKTREE_BRANCH_MISMATCH".into());
    }
    let head = git_run(&path, &["rev-parse", "--verify", "HEAD^{commit}"]).await?;
    if registered.head.as_deref() != Some(head.trim()) {
        return Err("WORKTREE_HEAD_CHANGED".into());
    }
    Ok(head.trim().to_owned())
}

async fn materialize(
    repo: &Path,
    id: &str,
    base_branch: &str,
    require_existing: bool,
    run_wake_sync: bool,
) -> Result<PathBuf, String> {
    if !valid_id(id) {
        return Err("invalid worktree id".into());
    }
    let repo = fs::canonicalize(repo)
        .await
        .map_err(|err| err.to_string())?;
    let top = git_run(&repo, &["rev-parse", "--show-toplevel"]).await?;
    let top = fs::canonicalize(top.trim_end_matches(['\r', '\n']))
        .await
        .map_err(|err| err.to_string())?;
    let lock = repo_lock(&repo).await;
    let id = id.to_owned();
    let base = if require_existing {
        format!("refs/heads/multicc/{id}")
    } else {
        format!("refs/heads/{base_branch}")
    };
    let permit = lock.lock_owned().await;
    if require_existing {
        let reference = format!("refs/heads/multicc/{id}");
        git_run(&repo, &["show-ref", "--verify", "--hash", &reference])
            .await
            .map_err(|err| format!("WORKTREE_BRANCH_MISSING: {err}"))?;
    }
    let base_branch_name = (!base_branch.is_empty()).then(|| base_branch.to_owned());
    // The worker owns the permit, including if the requesting future is cancelled.
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let path = repo.join(WORKTREE_SUBDIR).join(&id);
        let branch = format!("multicc/{id}");
        worktree_sync::materialize_planned(&top, &path, &branch, &base)?;
        if require_existing && run_wake_sync {
            match worktree_sync::synchronize(&top, &path, &branch, base_branch_name.as_deref()) {
                Ok(sync) if sync.code == Some("wake_sync_recovery_required") => {
                    return Err("wake_sync_recovery_required".into());
                }
                Ok(sync) if !sync.ok => {
                    eprintln!(
                        "[multicc] wake_sync skipped for {branch}: {} ({:?})",
                        sync.action, sync.code
                    );
                }
                Ok(_) => {}
                Err(err) => {
                    eprintln!("[multicc] wake_sync failed for {branch}: {err}");
                }
            }
        }
        Ok(path)
    })
    .await
    .map_err(|err| err.to_string())?
}

#[derive(Default, Debug, PartialEq, Eq)]
struct Registration {
    path: PathBuf,
    branch: Option<String>,
    head: Option<String>,
}

// `git worktree list --porcelain -z` requires Git >= 2.36. Older Git binaries
// (e.g. macOS 11 system Git 2.28) reject `-z` with a localized "unknown switch"
// error; once detected, skip `-z` for subsequent calls in this process.
static WORKTREE_LIST_Z_UNSUPPORTED: AtomicBool = AtomicBool::new(false);

fn parse_registrations(raw: &[u8], nul_delimited: bool) -> Vec<Registration> {
    let mut rows = Vec::<Registration>::new();
    let delimiter = if nul_delimited { 0 } else { b'\n' };
    for field in raw.split(|byte| *byte == delimiter) {
        let field = if nul_delimited {
            field
        } else {
            field.strip_suffix(b"\r").unwrap_or(field)
        };
        if let Some(path) = field.strip_prefix(b"worktree ") {
            #[cfg(unix)]
            let path = {
                use std::os::unix::ffi::OsStrExt;
                PathBuf::from(std::ffi::OsStr::from_bytes(path))
            };
            #[cfg(not(unix))]
            let path = PathBuf::from(String::from_utf8_lossy(path).into_owned());
            rows.push(Registration {
                path,
                ..Registration::default()
            });
        } else if let (Some(branch), Some(row)) = (field.strip_prefix(b"branch "), rows.last_mut())
        {
            row.branch = Some(String::from_utf8_lossy(branch).into_owned());
        } else if let (Some(head), Some(row)) = (field.strip_prefix(b"HEAD "), rows.last_mut()) {
            row.head = Some(String::from_utf8_lossy(head).into_owned());
        }
    }
    rows
}

async fn canonicalize_registration_path(path: PathBuf) -> PathBuf {
    if let Ok(canonical) = fs::canonicalize(&path).await {
        return canonical;
    }
    let mut missing = Vec::new();
    let mut cursor = path.as_path();
    while let (Some(parent), Some(name)) = (cursor.parent(), cursor.file_name()) {
        missing.push(name.to_os_string());
        if let Ok(mut canonical) = fs::canonicalize(parent).await {
            for part in missing.into_iter().rev() {
                canonical.push(part);
            }
            return canonical;
        }
        cursor = parent;
    }
    path
}

async fn canonicalize_registrations(rows: Vec<Registration>) -> Vec<Registration> {
    let mut out = Vec::with_capacity(rows.len());
    for mut row in rows {
        row.path = canonicalize_registration_path(row.path).await;
        out.push(row);
    }
    out
}

async fn registrations(repo: &Path) -> Result<Vec<Registration>, String> {
    if !WORKTREE_LIST_Z_UNSUPPORTED.load(Ordering::Relaxed) {
        match git_output(repo, &["worktree", "list", "--porcelain", "-z"]).await {
            Ok(raw) => return Ok(canonicalize_registrations(parse_registrations(&raw, true)).await),
            Err(first_err) => {
                if let Ok(raw) = git_output(repo, &["worktree", "list", "--porcelain"]).await {
                    WORKTREE_LIST_Z_UNSUPPORTED.store(true, Ordering::Relaxed);
                    return Ok(canonicalize_registrations(parse_registrations(&raw, false)).await);
                }
                return Err(first_err);
            }
        }
    }
    let raw = git_output(repo, &["worktree", "list", "--porcelain"]).await?;
    Ok(canonicalize_registrations(parse_registrations(&raw, false)).await)
}

async fn common_dir(repo: &Path) -> Result<PathBuf, String> {
    let common = git_run(repo, &["rev-parse", "--git-common-dir"]).await?;
    fs::canonicalize(repo.join(common.trim_end_matches(['\r', '\n'])))
        .await
        .map_err(|err| err.to_string())
}

async fn backup(
    repo: &Path,
    path: &Path,
    reference: &str,
    oid: &str,
    present: bool,
) -> Result<Value, String> {
    let operation = random_id::prefixed_id("worktree-remove").map_err(|err| err.to_string())?;
    let name = reference
        .strip_prefix("refs/heads/multicc/")
        .ok_or("invalid worktree branch")?;
    let backup_ref = format!("refs/multicc/backups/{name}/{operation}");
    let dir = common_dir(repo)
        .await?
        .join("multicc-backups")
        .join(operation);
    fs::create_dir_all(&dir)
        .await
        .map_err(|err| err.to_string())?;
    git_run(repo, &["update-ref", &backup_ref, oid]).await?;
    let bundle = dir.join("repository.bundle");
    let bundle_arg = worktree_sync::strip_windows_verbatim(&bundle);
    let bundle_arg = bundle_arg.to_str().ok_or("invalid backup path")?;
    git_run(repo, &["bundle", "create", bundle_arg, &backup_ref]).await?;
    let mut result = json!({"ref":backup_ref, "bundle":bundle, "patch":null, "backupDir":dir});
    if !present {
        return Ok(result);
    }
    let patch = git_output(path, &["diff", "--binary", "HEAD", "--"]).await?;
    if !patch.is_empty() {
        let path = dir.join("dirty.patch");
        fs::write(&path, patch)
            .await
            .map_err(|err| err.to_string())?;
        result["patch"] = json!(path);
    }
    let untracked = git_output(path, &["ls-files", "--others", "--exclude-standard", "-z"]).await?;
    if untracked.is_empty() {
        return Ok(result);
    }
    let mut list = untracked.clone();
    list.iter_mut()
        .filter(|byte| **byte == 0)
        .for_each(|byte| *byte = b'\n');
    fs::write(dir.join("untracked-files.txt"), list)
        .await
        .map_err(|err| err.to_string())?;
    for item in untracked
        .split(|byte| *byte == 0)
        .filter(|item| !item.is_empty())
    {
        #[cfg(unix)]
        let item = {
            use std::os::unix::ffi::OsStrExt;
            Path::new(std::ffi::OsStr::from_bytes(item))
        };
        #[cfg(not(unix))]
        let item = Path::new(std::str::from_utf8(item).map_err(|err| err.to_string())?);
        if !item
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
        {
            return Err("invalid untracked backup path".into());
        }
        let src = path.join(item);
        let dst = dir.join("untracked").join(item);
        fs::create_dir_all(dst.parent().ok_or("invalid backup path")?)
            .await
            .map_err(|err| err.to_string())?;
        let metadata = fs::symlink_metadata(&src)
            .await
            .map_err(|err| err.to_string())?;
        if metadata.is_symlink() {
            #[cfg_attr(windows, allow(unused_variables))] // re-linking a symlink is unix-only
            let target = fs::read_link(&src).await.map_err(|err| err.to_string())?;
            #[cfg(unix)]
            fs::symlink(target, dst)
                .await
                .map_err(|err| err.to_string())?;
            #[cfg(not(unix))]
            return Err("无法备份未跟踪的符号链接".into());
        } else if metadata.is_file() {
            fs::copy(src, dst).await.map_err(|err| err.to_string())?;
        } else {
            return Err("无法备份未跟踪目录或特殊文件".into());
        }
    }
    Ok(result)
}

/// Only explicit pre-removal failures can release a task's deletion barrier.
/// Git or worker failures during removal can leave a partially removed tree.
#[derive(Debug)]
pub(crate) enum WorktreeRemovalError {
    Dirty,
    Unmerged,
    Backup(String),
    Preflight(String),
    Incomplete(String),
}

impl WorktreeRemovalError {
    pub(crate) fn into_message(self) -> String {
        match self {
            Self::Dirty => "worktree removal refused: dirty".into(),
            Self::Unmerged => "worktree removal refused: unmerged".into(),
            Self::Backup(error) | Self::Preflight(error) | Self::Incomplete(error) => error,
        }
    }
}

impl From<String> for WorktreeRemovalError {
    fn from(error: String) -> Self {
        Self::Preflight(error)
    }
}

impl From<&str> for WorktreeRemovalError {
    fn from(error: &str) -> Self {
        Self::Preflight(error.into())
    }
}

enum Cleanup {
    Detach,
    Delete { base: String, force: bool },
}

async fn cleanup(
    repo: PathBuf,
    path: PathBuf,
    branch: String,
    action: Cleanup,
) -> Result<Value, WorktreeRemovalError> {
    let id = branch
        .strip_prefix("multicc/")
        .filter(|id| valid_id(id))
        .ok_or("invalid worktree branch")?;
    let expected = repo.join(WORKTREE_SUBDIR).join(id);
    // Older records may store a symlink spelling for the repository root.
    let parent = path.parent().ok_or("invalid worktree path")?;
    let root = parent.parent().ok_or("invalid worktree path")?;
    let resolved_root = fs::canonicalize(root)
        .await
        .map_err(|err| err.to_string())?;
    if resolved_root != repo
        || parent.file_name() != expected.parent().and_then(Path::file_name)
        || path.file_name() != expected.file_name()
    {
        return Err("worktree path does not match the repository and branch".into());
    }
    let lock = repo_lock(&repo).await;
    let _permit = lock.lock().await;
    let reference = format!("refs/heads/{branch}");
    let rows = registrations(&repo).await?;
    let registered = rows.iter().find(|row| row.path == expected);
    if registered.is_some_and(|row| row.branch.as_deref() != Some(reference.as_str()))
        || rows
            .iter()
            .any(|row| row.path != expected && row.branch.as_deref() == Some(reference.as_str()))
    {
        return Err("worktree branch does not match its Git registration".into());
    }
    let present = match fs::symlink_metadata(&expected).await {
        Ok(meta) if meta.is_dir() && !meta.is_symlink() => true,
        Ok(_) => return Err("worktree path is not a directory".into()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
        Err(err) => return Err(err.to_string().into()),
    };
    if present
        && (registered.is_none()
            || fs::canonicalize(&expected).await.ok().as_ref() != Some(&expected))
    {
        return Err("worktree path does not match its Git registration".into());
    }
    let oid = git(&repo, &["show-ref", "--verify", "--hash", &reference]).await;
    if present && oid.is_none() {
        return Err("worktree branch is missing".into());
    }
    let (base, force) = match action {
        Cleanup::Detach => {
            let original = oid.ok_or("worktree branch is missing")?;
            let mut result = if present {
                hibernate::snapshot(&expected).await?
            } else {
                json!({"ok":true, "detached":true, "committed":false,
                    "snapshot":original, "removedUnknownIgnored":[]})
            };
            if registered.is_some() {
                remove_checkout(&repo, &expected, false).await?;
            }
            if fs::symlink_metadata(&expected).await.is_ok() {
                return Err("worktree checkout still exists after detach".into());
            }
            let snapshot = git_run(&repo, &["show-ref", "--verify", "--hash", &reference]).await?;
            result["snapshot"] = json!(snapshot.trim());
            return Ok(result);
        }
        Cleanup::Delete { base, force } => (base, force),
    };
    let dirty = present
        && !git_run(
            &expected,
            &["status", "--porcelain", "--ignore-submodules=none"],
        )
        .await?
        .is_empty();
    if dirty && !force {
        return Err(WorktreeRemovalError::Dirty);
    }
    let mut saved = Value::Null;
    if let Some(oid) = &oid {
        let base_ref = format!("refs/heads/{base}");
        if base_ref == reference {
            return Err("refusing to remove the base branch".into());
        }
        if force {
            saved = backup(&repo, &expected, &reference, oid, present)
                .await
                .map_err(WorktreeRemovalError::Backup)?;
        } else {
            let unique = git_run(
                &repo,
                &["rev-list", "--count", &format!("{base_ref}..{oid}"), "--"],
            )
            .await?;
            if unique.trim() != "0" {
                return Err(WorktreeRemovalError::Unmerged);
            }
        }
    }
    // Once Git starts removal, even a failure may have changed the checkout.
    async {
        if registered.is_some() {
            remove_checkout(&repo, &expected, force).await?;
        }
        if let Some(oid) = oid {
            // A changed ref belongs to a newer operation. Delete only the inspected tip.
            git_run(&repo, &["update-ref", "-d", &reference, &oid]).await?;
        }
        Ok(json!({"ok":true,"removed":true,"backup":saved}))
    }
    .await
    .map_err(WorktreeRemovalError::Incomplete)
}

async fn remove_checkout(repo: &Path, path: &Path, force: bool) -> Result<(), String> {
    let path = worktree_sync::strip_windows_verbatim(path);
    let path = path.to_str().ok_or("invalid worktree path")?;
    let mut args = vec!["worktree", "remove"];
    if force {
        args.extend(["--force", "--force"]);
    }
    args.extend(["--", path]);
    git_run(repo, &args).await.map(|_| ())
}

pub(crate) async fn remove_worktree_report(
    repo: &Path,
    path: &Path,
    branch: &str,
    base_branch: &str,
    force: bool,
) -> Result<Value, String> {
    remove_worktree(repo, path, branch, base_branch, force)
        .await
        .map_err(WorktreeRemovalError::into_message)
}

pub(crate) async fn remove_worktree(
    repo: &Path,
    path: &Path,
    branch: &str,
    base_branch: &str,
    force: bool,
) -> Result<Value, WorktreeRemovalError> {
    let repo = fs::canonicalize(repo)
        .await
        .map_err(|err| err.to_string())?;
    tokio::spawn(cleanup(
        repo,
        path.to_owned(),
        branch.to_owned(),
        Cleanup::Delete {
            base: base_branch.to_owned(),
            force,
        },
    ))
    .await
    .map_err(|err| WorktreeRemovalError::Incomplete(err.to_string()))?
}

/// Hibernation snapshots local changes and removes the checkout, keeping its branch.
pub(crate) async fn detach_worktree(
    repo: &Path,
    path: &Path,
    branch: &str,
) -> Result<Value, String> {
    let repo = fs::canonicalize(repo)
        .await
        .map_err(|err| err.to_string())?;
    tokio::spawn(cleanup(
        repo,
        path.to_owned(),
        branch.to_owned(),
        Cleanup::Detach,
    ))
    .await
    .map_err(|err| err.to_string())?
    .map_err(WorktreeRemovalError::into_message)
}

/// The active task-store owner supplies task checkout locations, including
/// planned and hibernated workspaces. The scanner also reads session claims.
pub(crate) type TaskWorktreePaths =
    for<'a> fn(&'a App) -> Pin<Box<dyn Future<Output = Result<Vec<PathBuf>, String>> + Send + 'a>>;

#[derive(Default)]
pub(crate) struct OrphanScanner {
    scan: tokio::sync::Mutex<()>,
    report: Mutex<Option<Value>>,
}

async fn claim_path(claimed: &mut HashSet<PathBuf>, path: &Path) {
    if !path.as_os_str().is_empty() {
        // Missing checkouts can still have a live record. Keep their lexical
        // location and resolve an ancestor symlink where it is possible.
        claimed.insert(path.to_owned());
        if let Ok(real) = fs::canonicalize(path).await {
            claimed.insert(real);
        } else if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
            if let Ok(real) = fs::canonicalize(parent).await {
                claimed.insert(real.join(name));
            }
        }
    }
}

async fn claimed_paths(app: &App, tasks: TaskWorktreePaths) -> Result<HashSet<PathBuf>, String> {
    let mut claimed = HashSet::new();
    let paths = super::read_records(app, |tables| {
        use multicc_core::js::JsValue;
        let mut paths = Vec::new();
        let mut add = |record: &JsValue| {
            if let Some(JsValue::String(path)) = record.get("worktreePath") {
                paths.push(PathBuf::from(path.to_string_lossy()));
            }
        };
        for row in tables.sessions.worktree_candidates() {
            add(row);
            if let Some(JsValue::Array(retired)) = row.get("retiredWorktrees") {
                for worktree in retired {
                    add(worktree);
                }
            }
        }
        paths
    })
    .await?;
    for path in paths {
        claim_path(&mut claimed, &path).await;
    }
    for path in tasks(app).await? {
        claim_path(&mut claimed, &path).await;
    }
    Ok(claimed)
}

impl OrphanScanner {
    #[allow(dead_code)]
    // kept: not reachable from the Rust front door yet; wiring lands with the remaining no-node batches
    pub(crate) fn report(&self) -> Option<Value> {
        self.report
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clone()
    }

    pub(crate) fn start(
        self: Arc<Self>,
        app: Arc<App>,
        tasks: TaskWorktreePaths,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let mut ticks = tokio::time::interval_at(
                tokio::time::Instant::now() + Duration::from_secs(45),
                Duration::from_secs(86_400),
            );
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let delete = std::env::var("MULTICC_WORKTREE_ORPHAN_DELETE").as_deref() == Ok("1");
            loop {
                ticks.tick().await;
                if let Err(err) = self.run(&app, tasks, delete).await {
                    eprintln!("[multicc] worktree_orphan_scan_failed: {err}");
                }
            }
        })
    }

    pub(crate) async fn run(
        &self,
        app: &App,
        tasks: TaskWorktreePaths,
        delete: bool,
    ) -> Result<Value, String> {
        let _flight = self.scan.lock().await;
        let mut orphans = Vec::new();
        let mut scanned = HashSet::new();
        for dir in directory_routes::directories(app).await? {
            let Some(path) = dir["path"].as_str() else {
                continue;
            };
            let Ok(repo) = fs::canonicalize(path).await else {
                continue;
            };
            if !scanned.insert(repo.clone()) {
                continue;
            }
            let lock = repo_lock(&repo).await;
            let _permit = lock.lock().await;
            let entries = match registrations(&repo).await {
                Ok(entries) => entries,
                Err(err) => {
                    eprintln!(
                        "[multicc] worktree_orphan_scan_failed for {}: {err}",
                        repo.display()
                    );
                    continue;
                }
            };
            let base = match dir["baseBranch"].as_str().filter(|value| !value.is_empty()) {
                Some(base) => base.to_owned(),
                None => base_branch(&repo).await,
            };
            let managed = repo.join(WORKTREE_SUBDIR);
            let mut claimed = claimed_paths(app, tasks).await?;
            for entry in entries
                .into_iter()
                .filter(|entry| entry.path.parent() == Some(managed.as_path()))
            {
                if claimed.contains(&entry.path) {
                    continue;
                }
                let branch = entry
                    .branch
                    .as_deref()
                    .and_then(|name| name.strip_prefix("refs/heads/"));
                let ahead = match entry.head {
                    Some(head) => git(
                        &repo,
                        &[
                            "rev-list",
                            "--count",
                            &format!("refs/heads/{base}..{head}"),
                            "--",
                        ],
                    )
                    .await
                    .and_then(|count| count.parse::<u64>().ok()),
                    None => None,
                };
                let status = git_run(
                    &entry.path,
                    &["status", "--porcelain", "--ignore-submodules=none"],
                )
                .await;
                let clean = status.is_ok_and(|status| status.is_empty());
                let mut row = json!({"dirId":dir["id"], "path":entry.path, "branch":branch,
                    "ahead":ahead, "dirty":!clean, "removed":false});
                if delete && clean && ahead == Some(0) {
                    // Recheck the session and task owners immediately before
                    // removing a checkout. A failed read aborts the scan.
                    claimed = claimed_paths(app, tasks).await?;
                    if claimed.contains(&entry.path) {
                        continue;
                    }
                    let path = worktree_sync::strip_windows_verbatim(&entry.path);
                    let Some(path) = path.to_str() else {
                        row["removeError"] = json!("invalid worktree path");
                        orphans.push(row);
                        continue;
                    };
                    if fs::canonicalize(&entry.path).await.ok().as_ref() == Some(&entry.path) {
                        match git_run(&repo, &["worktree", "remove", "--", path]).await {
                            Ok(_) => row["removed"] = json!(true),
                            Err(err) => row["removeError"] = json!(err),
                        }
                    }
                }
                orphans.push(row);
            }
        }
        let removed = orphans.iter().filter(|row| row["removed"] == true).count();
        let report = json!({
            "at":multicc_core::docs_memory_routes::iso_time(crate::app::now_ms()),
            "deleteOrphans":delete, "total":orphans.len(), "removed":removed, "orphans":orphans
        });
        *self.report.lock().unwrap_or_else(|err| err.into_inner()) = Some(report.clone());
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn git_sync(cwd: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(worktree_sync::strip_windows_verbatim(cwd))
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

    pub(super) fn init_repo(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "multicc-wake-sync-{tag}-{}-{nanos}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        git_sync(&dir, &["init", "-b", "main"]);
        // The wake-sync rebase runs without the per-call identity this helper
        // passes, and CI runners have no global one.
        git_sync(&dir, &["config", "core.autocrlf", "false"]);
        git_sync(&dir, &["config", "user.name", "Test"]);
        git_sync(&dir, &["config", "user.email", "test@example.com"]);
        std::fs::write(dir.join("base.txt"), "v1\n").unwrap();
        git_sync(&dir, &["add", "base.txt"]);
        git_sync(&dir, &["commit", "-m", "initial"]);
        dir.canonicalize().unwrap()
    }

    #[tokio::test]
    async fn restore_worktree_fast_forwards_and_rebases_cleanly_onto_base() {
        let repo = init_repo("rebase");
        let wt = create_worktree(&repo, "s1", "main").await.unwrap();
        // Make a clean commit on the worktree branch.
        std::fs::write(wt.join("feature.txt"), "feat\n").unwrap();
        git_sync(&wt, &["add", "feature.txt"]);
        git_sync(&wt, &["commit", "-m", "worktree commit"]);

        // Hibernate (detach) the worktree while keeping its branch.
        detach_worktree(&repo, &wt, "multicc/s1").await.unwrap();
        assert!(!wt.exists());

        // Advance `main` with a non-conflicting commit.
        std::fs::write(repo.join("base.txt"), "v2\n").unwrap();
        git_sync(&repo, &["add", "base.txt"]);
        git_sync(&repo, &["commit", "-m", "base advance"]);
        let base_head = git_sync(&repo, &["rev-parse", "HEAD"]);

        // Wake the worktree: materialize + wake-sync should rebase cleanly onto `main`.
        let restored = restore_worktree(&repo, "s1", "main").await.unwrap();
        assert_eq!(restored, wt);
        assert_eq!(
            std::fs::read_to_string(wt.join("base.txt")).unwrap(),
            "v2\n"
        );
        assert_eq!(
            std::fs::read_to_string(wt.join("feature.txt")).unwrap(),
            "feat\n"
        );
        // `main` must now be an ancestor of the restored worktree HEAD.
        git_sync(&wt, &["merge-base", "--is-ancestor", &base_head, "HEAD"]);
        assert!(git_sync(&wt, &["status", "--porcelain"]).is_empty());

        let _ = std::fs::remove_dir_all(&repo);
    }

    #[tokio::test]
    async fn restore_worktree_falls_back_non_destructively_on_conflict() {
        let repo = init_repo("conflict");
        let wt = create_worktree(&repo, "s2", "main").await.unwrap();
        // Modify the same file on the worktree branch.
        std::fs::write(wt.join("base.txt"), "worktree-change\n").unwrap();
        git_sync(&wt, &["add", "base.txt"]);
        git_sync(&wt, &["commit", "-m", "worktree edit"]);
        let wt_head_before = git_sync(&wt, &["rev-parse", "HEAD"]);

        detach_worktree(&repo, &wt, "multicc/s2").await.unwrap();

        // Conflicting edit on `main`.
        std::fs::write(repo.join("base.txt"), "main-change\n").unwrap();
        git_sync(&repo, &["add", "base.txt"]);
        git_sync(&repo, &["commit", "-m", "main edit"]);

        // Restore must succeed non-destructively, preserving the original worktree commit cleanly.
        let restored = restore_worktree(&repo, "s2", "main").await.unwrap();
        assert_eq!(restored, wt);
        assert_eq!(git_sync(&wt, &["rev-parse", "HEAD"]), wt_head_before);
        assert_eq!(
            std::fs::read_to_string(wt.join("base.txt")).unwrap(),
            "worktree-change\n"
        );
        assert!(git_sync(&wt, &["status", "--porcelain"]).is_empty());

        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn parse_registrations_matches_between_nul_and_newline_porcelain() {
        let nul_raw = concat!(
            "worktree /Users/test/工作区 my repo\0",
            "HEAD 1111111111111111111111111111111111111111\0",
            "branch refs/heads/main\0",
            "\0",
            "worktree /Users/test/工作区 my repo/.multicc-worktrees/s1\0",
            "HEAD 2222222222222222222222222222222222222222\0",
            "detached\0",
            "\0",
        )
        .as_bytes();
        let lf_raw = concat!(
            "worktree /Users/test/工作区 my repo\n",
            "HEAD 1111111111111111111111111111111111111111\n",
            "branch refs/heads/main\n",
            "\n",
            "worktree /Users/test/工作区 my repo/.multicc-worktrees/s1\n",
            "HEAD 2222222222222222222222222222222222222222\n",
            "detached\n",
            "\n",
        )
        .as_bytes();
        let crlf_raw = String::from_utf8_lossy(lf_raw).replace('\n', "\r\n");

        let from_nul = parse_registrations(nul_raw, true);
        let from_lf = parse_registrations(lf_raw, false);
        let from_crlf = parse_registrations(crlf_raw.as_bytes(), false);

        assert_eq!(from_nul.len(), 2);
        assert_eq!(from_nul, from_lf);
        assert_eq!(from_nul, from_crlf);
        assert_eq!(
            from_nul[0].path,
            PathBuf::from("/Users/test/工作区 my repo")
        );
        assert_eq!(from_nul[0].branch.as_deref(), Some("refs/heads/main"));
        assert_eq!(from_nul[1].branch, None);
        assert_eq!(
            from_nul[1].head.as_deref(),
            Some("2222222222222222222222222222222222222222")
        );
    }

    #[tokio::test]
    async fn registrations_fallback_matches_live_worktree_list() {
        let repo = init_repo("porcelain-compat");
        let relative = format!("{WORKTREE_SUBDIR}/compat1");
        git_sync(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "multicc/compat1",
                &relative,
                "main",
            ],
        );
        let wt = repo.join(relative).canonicalize().unwrap();

        let live = registrations(&repo).await.unwrap();
        let plain_raw = git_output(&repo, &["worktree", "list", "--porcelain"])
            .await
            .unwrap();
        let from_plain = canonicalize_registrations(parse_registrations(&plain_raw, false)).await;

        assert_eq!(live, from_plain);
        assert!(live.iter().any(|entry| {
            entry.branch.as_deref() == Some("refs/heads/multicc/compat1") && entry.path == wt
        }));

        let _ = std::fs::remove_dir_all(&repo);
    }
}
