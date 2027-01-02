//! Local Git operations. Callers hold the repository's write lease across a
//! transaction, including validation, publication and integration cleanup.
use super::{commit_policy, error_text};
use crate::{publication, random_id};
use serde_json::{json, Value};
use std::{
    io,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    fs,
    io::{AsyncRead, AsyncReadExt},
    process::Command,
};

const BUFFER: usize = 4 * 1024 * 1024;

pub async fn git(repo: &Path, args: &[&str], limit: usize, raw: bool) -> Value {
    async fn collect(reader: impl AsyncRead + Unpin, limit: usize) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        reader
            .take((limit + 1) as u64)
            .read_to_end(&mut bytes)
            .await?;
        if bytes.len() > limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "maxBuffer exceeded",
            ));
        }
        Ok(bytes)
    }
    let run = async {
        let mut child = Command::from(crate::git_binary::command_in(repo))
            .args(["--no-optional-locks", "-c", "core.fsmonitor=false"])
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_EDITOR", "true")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        tokio::try_join!(collect(stdout, limit), collect(stderr, limit), child.wait())
    };
    match tokio::time::timeout(Duration::from_secs(120), run).await {
        Ok(Ok((stdout, _, status))) if status.success() => {
            let text = String::from_utf8_lossy(&stdout);
            let text = if raw { text.as_ref() } else { text.trim() };
            json!({"ok":true,"stdout":text})
        }
        Ok(Ok((_, stderr, status))) => json!({
            "ok":false,"stderr":String::from_utf8_lossy(&stderr),"message":format!("Git exited with {status}")
        }),
        Ok(Err(error)) => json!({
            "ok":false,"message":error.to_string(),"maxBuffer":error.kind()==io::ErrorKind::InvalidData
        }),
        Err(_) => json!({"ok":false,"message":"Git operation timed out"}),
    }
}

async fn run(repo: &Path, args: &[&str]) -> Result<String, String> {
    let value = git(repo, args, BUFFER, true).await;
    value["stdout"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| error_text(value["stderr"].as_str(), value["message"].as_str()))
}

async fn read(repo: &Path, args: &[&str]) -> Result<String, String> {
    run(repo, args).await.map(|text| text.trim().to_owned())
}

async fn common(repo: &Path) -> Result<PathBuf, String> {
    let path = read(
        repo,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .await?;
    fs::canonicalize(path).await.map_err(|e| e.to_string())
}

async fn root(path: &Path) -> Result<PathBuf, String> {
    let actual = read(path, &["rev-parse", "--show-toplevel"]).await?;
    fs::canonicalize(actual).await.map_err(|e| e.to_string())
}

async fn checked_branch(path: &Path) -> Result<String, String> {
    read(path, &["symbolic-ref", "--quiet", "HEAD"]).await
}

async fn operation(path: &Path, markers: &[&str]) -> Result<bool, String> {
    for marker in markers {
        let location = read(path, &["rev-parse", "--git-path", marker]).await?;
        if fs::try_exists(path.join(location))
            .await
            .map_err(|e| e.to_string())?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn status(path: &Path) -> Result<String, String> {
    run(
        path,
        &[
            "status",
            "--porcelain",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ],
    )
    .await
}

async fn count(path: &Path, range: &str) -> Result<u64, String> {
    read(path, &["rev-list", "--count", range, "--"])
        .await?
        .parse::<u64>()
        .map_err(|e| e.to_string())
}

async fn conflicts(path: &Path) -> Vec<String> {
    read(path, &["diff", "--name-only", "--diff-filter=U", "-z"])
        .await
        .unwrap_or_default()
        .split('\0')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Untracked (`??`) paths from `git status --porcelain -z` output.
fn untracked(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut entries = raw.split('\0');
    while let Some(entry) = entries.next() {
        let Some(code) = entry.get(..3) else {
            continue;
        };
        if code.as_bytes()[..2]
            .iter()
            .any(|b| matches!(b, b'R' | b'C'))
        {
            // Rename/copy entries carry the original path as the next field.
            entries.next();
        }
        if code == "?? " && entry.len() > 3 {
            out.push(entry[3..].to_owned());
        }
    }
    out
}

/// Keep temporary output and user data out of automatic commits: classify
/// the untracked paths of `path` with [`commit_policy`] and record rejected
/// ones in the repository-wide `info/exclude` (shared by all worktrees), so
/// `git add -A` and dirty checks ignore them while the files stay on disk.
async fn exclude_uncommittable(path: &Path) -> Result<Vec<commit_policy::Skip>, String> {
    let raw = run(
        path,
        &[
            "status",
            "--porcelain",
            "-z",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ],
    )
    .await?;
    let candidates = untracked(&raw);
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    let listed = git(path, &["ls-files", "-z", "--cached"], 16 * BUFFER, true).await;
    let listed = listed["stdout"]
        .as_str()
        .ok_or_else(|| error_text(listed["stderr"].as_str(), listed["message"].as_str()))?;
    let tracked = commit_policy::Tracked::from_ls_files(listed);
    let mut skipped = Vec::new();
    for candidate in candidates {
        let size = fs::symlink_metadata(path.join(&candidate))
            .await
            .ok()
            .filter(|meta| meta.is_file())
            .map(|meta| meta.len());
        if let Some(skip) = commit_policy::classify(&candidate, size, &tracked) {
            skipped.push(skip);
        }
    }
    if skipped.is_empty() {
        return Ok(skipped);
    }
    let location = read(path, &["rev-parse", "--git-path", "info/exclude"]).await?;
    let file = path.join(location);
    let existing = match fs::read_to_string(&file).await {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error.to_string()),
    };
    let patterns: Vec<String> = skipped.iter().map(|skip| skip.pattern.clone()).collect();
    if let Some(next) = commit_policy::merge_exclude_block(&existing, &patterns) {
        if let Some(parent) = file.parent() {
            fs::create_dir_all(parent)
                .await
                .map_err(|e| e.to_string())?;
        }
        fs::write(&file, next).await.map_err(|e| e.to_string())?;
    }
    Ok(skipped)
}

fn blocked(reason: &str, error: impl Into<String>) -> Value {
    json!({"ok":false,"blocked":true,"reasons":[reason],"error":error.into()})
}

const REBASE: &[&str] = &["rebase-merge", "rebase-apply"];
const OPERATIONS: &[&str] = &[
    "MERGE_HEAD",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    "BISECT_START",
    "rebase-merge",
    "rebase-apply",
    "sequencer",
];

pub struct Checkout {
    repo: PathBuf,
    tree: PathBuf,
    base: String,
    branch: String,
}

impl Checkout {
    pub async fn open(repo: &Path, tree: &Path, base: &str, branch: &str) -> Result<Self, String> {
        let repo = fs::canonicalize(repo).await.map_err(|e| e.to_string())?;
        let tree = fs::canonicalize(tree).await.map_err(|e| e.to_string())?;
        if repo == tree
            || root(&repo).await? != repo
            || root(&tree).await? != tree
            || common(&repo).await? != common(&tree).await?
            || branch == base
            || branch.is_empty()
        {
            return Err("worktree does not belong to the registered repository and branch".into());
        }
        let base = if base.is_empty() {
            checked_branch(&repo)
                .await?
                .strip_prefix("refs/heads/")
                .ok_or("base branch is not checked out")?
                .to_owned()
        } else {
            base.to_owned()
        };
        if base == branch {
            return Err("session branch equals the base branch".into());
        }
        let this = Self {
            repo,
            tree,
            base,
            branch: branch.to_owned(),
        };
        read(
            &this.repo,
            &["show-ref", "--verify", "--hash", &this.base_ref()],
        )
        .await?;
        read(
            &this.repo,
            &["show-ref", "--verify", "--hash", &this.branch_ref()],
        )
        .await?;
        Ok(this)
    }

    fn base_ref(&self) -> String {
        format!("refs/heads/{}", self.base)
    }
    fn branch_ref(&self) -> String {
        format!("refs/heads/{}", self.branch)
    }

    async fn validate_tree(&self) -> Result<(), String> {
        if checked_branch(&self.tree).await? != self.branch_ref() {
            return Err("worktree branch does not match the registered branch".into());
        }
        Ok(())
    }

    /// Auto-commit the worktree and merge it back into the base branch.
    ///
    /// Before anything is staged, untracked temporary output and user data
    /// (see [`commit_policy`]) in both checkouts is moved into the shared
    /// `info/exclude`, so only code and intentionally versioned artifacts
    /// are committed and stray runtime files never block the merge.
    pub async fn merge(&self) -> Result<Value, String> {
        self.validate_tree().await?;
        // The base side is best effort: on failure the dirty gate below still
        // protects it. The session side must succeed before `git add -A`.
        let mut skipped = exclude_uncommittable(&self.repo).await.unwrap_or_default();
        skipped.extend(exclude_uncommittable(&self.tree).await?);
        let mut result = self.merge_filtered().await?;
        if !skipped.is_empty() && result.is_object() {
            result["excluded"] = commit_policy::summary(&skipped);
        }
        Ok(result)
    }

    async fn merge_filtered(&self) -> Result<Value, String> {
        if checked_branch(&self.repo).await? != self.base_ref() {
            return Ok(blocked(
                "base-not-checked-out",
                format!("base branch '{}' is not checked out", self.base),
            ));
        }
        let base_head = read(&self.repo, &["rev-parse", "HEAD"]).await?;
        let base_status = status(&self.repo).await?;
        if !base_status.is_empty() {
            let files = base_status
                .lines()
                .filter_map(|line| line.get(3..))
                .collect::<Vec<_>>();
            let mut out = blocked("base-dirty", "base worktree is dirty");
            out["dirtyFiles"] = json!(files);
            return Ok(out);
        }
        if operation(&self.repo, OPERATIONS).await? || operation(&self.tree, OPERATIONS).await? {
            return Ok(blocked(
                "git-operation-active",
                "a Git operation is already in progress",
            ));
        }
        let dirty = status(&self.tree).await?;
        let committed = !dirty.is_empty();
        if committed {
            read(&self.tree, &["add", "-A", "--"]).await?;
            read(
                &self.tree,
                &["commit", "-m", &publication::quick_commit_message(&dirty)],
            )
            .await?;
        }
        let source = read(&self.tree, &["rev-parse", "HEAD"]).await?;
        let ahead = count(&self.repo, &format!("{base_head}..{source}")).await?;
        if ahead == 0 {
            return Ok(
                json!({"ok":true,"merged":false,"committed":committed,"message":"没有新提交需要合并"}),
            );
        }
        // Publish the existing tip, including when it only advances history.
        // A fetched upstream tip must not acquire a new local merge parent.
        if count(&self.repo, &format!("{source}..{base_head}")).await? == 0 {
            return self
                .publish(&base_head, &source, &source, ahead, committed)
                .await;
        }
        let id = random_id::prefixed_id("merge").map_err(|e| e.to_string())?;
        let temp = std::env::temp_dir().join(id);
        fs::create_dir(&temp).await.map_err(|e| e.to_string())?;
        let path = temp.join("integration");
        let checkout = crate::git_binary::strip_windows_verbatim(&path);
        let Some(checkout) = checkout.to_str() else {
            let _ = fs::remove_dir(&temp).await;
            return Err("invalid integration worktree path".into());
        };
        let added = read(
            &self.repo,
            &["worktree", "add", "--detach", "--", checkout, &base_head],
        )
        .await;
        let was_added = added.is_ok();
        let mut result = match added {
            Ok(_) => {
                self.integrate(&path, &base_head, &source, ahead, committed)
                    .await
            }
            Err(error) => Err(error),
        };
        if was_added {
            if let Err(error) = read(
                &self.repo,
                &["worktree", "remove", "--force", "--", checkout],
            )
            .await
            {
                if let Ok(result) = &mut result {
                    result["cleanupPending"] = json!(true);
                    result["cleanupError"] = json!(error);
                } else {
                    result = Err(format!(
                        "{}; integration cleanup failed: {error}",
                        result.unwrap_err()
                    ));
                }
            }
        }
        let _ = fs::remove_dir(&temp).await;
        result
    }

    async fn integrate(
        &self,
        path: &Path,
        base_head: &str,
        source: &str,
        ahead: u64,
        committed: bool,
    ) -> Result<Value, String> {
        // Compare the actual merge result, not just the tips. The base may
        // contain unrelated changes in addition to a replay of this patch.
        if let Err(error) = read(
            path,
            &["merge", "--no-ff", "--no-commit", "--no-autostash", source],
        )
        .await
        {
            let files = conflicts(path).await;
            let diff = git(
                path,
                &["diff", "--no-color", "--diff-filter=U"],
                1024 * 1024,
                true,
            )
            .await;
            return Ok(json!({"ok":false,"committed":committed,"conflicts":files,
                "conflictDiff":diff["stdout"].as_str().unwrap_or_default(),"error":error}));
        }
        if read(path, &["write-tree"]).await? == read(path, &["rev-parse", "HEAD^{tree}"]).await? {
            return self
                .sync_equivalent(base_head, source, ahead, committed)
                .await;
        }
        let subject = read(path, &["log", "-1", "--format=%s", source]).await?;
        let mut title = subject.as_str();
        while let Some(rest) = title.strip_prefix("chore(merge):") {
            title = rest.trim_start();
        }
        let message = format!("chore(merge): {title}");
        read(path, &["commit", "-m", &message]).await?;
        let head = read(path, &["rev-parse", "HEAD"]).await?;
        self.publish(base_head, source, &head, ahead, committed)
            .await
    }

    async fn unchanged(path: &Path, branch: &str, head: &str) -> Result<bool, String> {
        Ok(checked_branch(path).await? == branch
            && read(path, &["rev-parse", "HEAD"]).await? == head
            && status(path).await?.is_empty()
            && !operation(path, OPERATIONS).await?)
    }

    async fn sync_equivalent(
        &self,
        base_head: &str,
        source: &str,
        ahead: u64,
        committed: bool,
    ) -> Result<Value, String> {
        let mut result = json!({"ok":true,"merged":false,"committed":committed,
            "syncedBack":false,"reason":"already-integrated","message":"基分支已包含这些改动"});
        // Never realign a branch containing commits shared with a remote.
        let range = format!("{base_head}..{source}");
        let local = read(
            &self.repo,
            &["rev-list", "--count", &range, "--not", "--remotes", "--"],
        )
        .await?;
        if local != ahead.to_string() {
            result["reason"] = json!("remote-history");
            result["message"] = json!("基分支已包含这些改动，已保留分叉的远端提交历史");
            return Ok(result);
        }
        if !Self::unchanged(&self.repo, &self.base_ref(), base_head).await?
            || !Self::unchanged(&self.tree, &self.branch_ref(), source).await?
        {
            return Ok(blocked(
                "checkout-changed",
                "checkout changed during integration",
            ));
        }
        // Keep a recovery ref before aligning the clean local session. Git
        // refuses the checkout if a new base file would overwrite ignored data.
        result["backup"] = self.backup(source).await?;
        read(
            &self.tree,
            &[
                "checkout",
                "--no-overwrite-ignore",
                "-B",
                &self.branch,
                base_head,
            ],
        )
        .await?;
        result["syncedBack"] = json!(true);
        Ok(result)
    }

    async fn backup(&self, source: &str) -> Result<Value, String> {
        let reference = format!("refs/multicc/sync-backups/{}/{source}", self.branch);
        read(
            &self.tree,
            &["update-ref", "--create-reflog", &reference, source],
        )
        .await?;
        Ok(json!({"ref":reference,"commit":source}))
    }

    async fn publish(
        &self,
        base_head: &str,
        source: &str,
        head: &str,
        ahead: u64,
        committed: bool,
    ) -> Result<Value, String> {
        if !Self::unchanged(&self.repo, &self.base_ref(), base_head).await? {
            return Ok(blocked(
                "base-changed",
                "base worktree changed during integration",
            ));
        }
        let args = [
            "merge",
            "--ff-only",
            "--no-autostash",
            "--no-overwrite-ignore",
            head,
        ];
        read(&self.repo, &args).await?;
        let synced = Self::unchanged(&self.tree, &self.branch_ref(), source)
            .await
            .unwrap_or(false)
            && (source == head || read(&self.tree, &args).await.is_ok());
        Ok(
            json!({"ok":true,"merged":true,"committed":committed,"commits":ahead,"syncedBack":synced}),
        )
    }

    pub async fn sync(&self, force: bool) -> Result<Value, String> {
        if operation(&self.tree, REBASE).await? {
            return Ok(json!({"ok":false,"conflicts":conflicts(&self.tree).await,
                "rebaseInProgress":true,"error":"worktree 仍处于 rebase 冲突中"}));
        }
        self.validate_tree().await?;
        if operation(&self.tree, OPERATIONS).await? {
            return Ok(blocked(
                "git-operation-active",
                "a Git operation is already in progress",
            ));
        }
        let source = read(&self.tree, &["rev-parse", "HEAD"]).await?;
        let base = read(&self.repo, &["rev-parse", &self.base_ref()]).await?;
        let ahead = count(&self.tree, &format!("{base}..{source}")).await?;
        let behind = count(&self.tree, &format!("{source}..{base}")).await?;
        let dirty = !status(&self.tree).await?.is_empty();
        let mut reasons = Vec::new();
        if dirty {
            reasons.push("dirty");
        }
        if ahead > 0 && !force {
            reasons.push("unmerged");
        }
        if !reasons.is_empty() {
            return Ok(
                json!({"ok":false,"skipped":true,"blocked":true,"reasons":reasons,
                "safety":{"dirty":dirty,"ahead":ahead,"behind":behind,"unmerged":ahead},
                "error":format!("sync/rebase refused: {}", reasons.join(", "))}),
            );
        }
        if behind == 0 {
            return Ok(
                json!({"ok":true,"merged":false,"committed":false,"backup":null,"message":"已是最新，无需同步"}),
            );
        }
        let mut backup = Value::Null;
        if ahead == 0 {
            read(&self.tree, &["merge", "--ff-only", &base]).await?;
        } else {
            backup = self.backup(&source).await?;
            if let Err(error) = read(
                &self.tree,
                &["merge", "--no-ff", "--no-edit", "--no-autostash", &base],
            )
            .await
            {
                let files = conflicts(&self.tree).await;
                let abort_ok = !operation(&self.tree, &["MERGE_HEAD"]).await?
                    || read(&self.tree, &["merge", "--abort"]).await.is_ok();
                let restored = abort_ok
                    && read(&self.tree, &["rev-parse", "HEAD"])
                        .await
                        .ok()
                        .as_deref()
                        == Some(source.as_str())
                    && status(&self.tree).await.is_ok_and(|s| s.is_empty());
                return Ok(
                    json!({"ok":false,"blocked":true,"conflicts":files,"backup":backup,
                    "rebaseInProgress":false,"rollbackRestored":restored,"error":error}),
                );
            }
        }
        Ok(
            json!({"ok":true,"merged":true,"committed":false,"commits":behind,"baseBranch":self.base,"backup":backup}),
        )
    }

    pub async fn resolve_rebase(&self, abort: bool) -> Result<Value, String> {
        if !operation(&self.tree, REBASE).await? {
            return Ok(json!({"ok":false,"error":"当前没有进行中的 rebase"}));
        }
        // A detached worktree may contain a rebase started by the user. Accept
        // only a rebase whose saved original branch is the registered branch.
        let mut matches_branch = false;
        for marker in REBASE {
            let name = format!("{marker}/head-name");
            let path = read(&self.tree, &["rev-parse", "--git-path", &name]).await?;
            if fs::read_to_string(self.tree.join(path))
                .await
                .ok()
                .is_some_and(|s| s.trim() == self.branch_ref())
            {
                matches_branch = true;
            }
        }
        if !matches_branch {
            return Ok(blocked(
                "workspace-branch-mismatch",
                "rebase branch does not match the registered branch",
            ));
        }
        if abort {
            read(&self.tree, &["rebase", "--abort"]).await?;
            return Ok(json!({"ok":true,"aborted":true}));
        }
        let files = conflicts(&self.tree).await;
        if !files.is_empty() {
            return Ok(
                json!({"ok":false,"conflicts":files,"rebaseInProgress":true,"error":"仍有冲突文件"}),
            );
        }
        match read(
            &self.tree,
            &["-c", "rebase.updateRefs=false", "rebase", "--continue"],
        )
        .await
        {
            Ok(_) => {
                Ok(json!({"ok":true,"continued":true,"done":!operation(&self.tree, REBASE).await?}))
            }
            Err(error) => Ok(
                json!({"ok":false,"conflicts":conflicts(&self.tree).await,"rebaseInProgress":true,"error":error}),
            ),
        }
    }
}

#[cfg(test)]
#[path = "transaction_tests.rs"]
mod tests;
