//! Local Git operations. Callers hold the repository's write lease across a
//! transaction, including validation, publication and integration cleanup.
use super::error_text;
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

    pub async fn merge(&self) -> Result<Value, String> {
        self.validate_tree().await?;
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
        let subject = read(&self.tree, &["log", "-1", "--format=%s", source]).await?;
        let message = format!("chore(merge): {subject}");
        if let Err(error) = read(path, &["merge", "--no-ff", "-m", &message, source]).await {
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
        let head = read(path, &["rev-parse", "HEAD"]).await?;
        if checked_branch(&self.repo).await? != self.base_ref()
            || read(&self.repo, &["rev-parse", "HEAD"]).await? != base_head
            || !status(&self.repo).await?.is_empty()
            || operation(&self.repo, OPERATIONS).await?
        {
            return Ok(blocked(
                "base-changed",
                "base worktree changed during integration",
            ));
        }
        read(&self.repo, &["merge", "--ff-only", &head]).await?;
        let synced = checked_branch(&self.tree).await.ok().as_deref()
            == Some(self.branch_ref().as_str())
            && read(&self.tree, &["rev-parse", "HEAD"])
                .await
                .ok()
                .as_deref()
                == Some(source)
            && status(&self.tree).await.is_ok_and(|s| s.is_empty())
            && read(&self.tree, &["merge", "--ff-only", &head])
                .await
                .is_ok();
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
            let reference = format!("refs/multicc/sync-backups/{}/{source}", self.branch);
            read(
                &self.tree,
                &["update-ref", "--create-reflog", &reference, &source],
            )
            .await?;
            backup = json!({"ref":reference,"commit":source});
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
