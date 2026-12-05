//! Validate the workspace, prepare Git metadata, and discover its base branch.
use super::directory_list::{base_branch, git, git_run, repo_lock};
use multicc_core::{docs_memory_routes::WORKTREE_SUBDIR, random_id};
use std::{
    fs as blocking_fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tokio::{fs, io::AsyncWriteExt};

pub(super) struct Failure {
    pub(super) message: String,
    pub(super) fix: Option<&'static str>,
}

fn git_error(error: String) -> Failure {
    let lower = error.to_ascii_lowercase();
    let (prefix, fix) = if [
        "xcode-select:",
        "xcrun: error:",
        "no developer tools were found",
        "invalid active developer path",
        "command line tools are missing",
    ]
    .iter()
    .any(|fragment| lower.contains(fragment))
    {
        (
            "macOS 缺少可用的 Git 命令。请安装命令行开发者工具，或选择免 CLT 安装 Git。",
            "install-developer-tools",
        )
    } else if [
        "permission denied",
        "operation not permitted",
        "unable to get current working directory",
        "read-only file system",
    ]
    .iter()
    .any(|fragment| lower.contains(fragment))
    {
        (
            "MultiCC 访问或写入该目录时被拒绝。请检查目录权限、属主和 macOS 完全磁盘访问权限。",
            "open-disk-access",
        )
    } else if lower.contains("author identity unknown")
        || lower.contains("unable to auto-detect email address")
        || lower.contains("empty ident name")
        || lower.contains("committer identity unknown")
    {
        (
            "Git 提交身份配置无效，请设置 user.name 和 user.email。",
            "fix-git-identity",
        )
    } else if lower.contains("无法运行 git")
        && (lower.contains("no such file")
            || lower.contains("program not found")
            || lower.contains("os error 2"))
    {
        ("找不到 Git 命令。", "fix-git-missing")
    } else {
        ("无法将目录初始化为 git 仓库:", "open-ops-terminal")
    };
    Failure {
        message: format!("{prefix} {error}"),
        fix: Some(fix),
    }
}

fn suitability(repo: PathBuf, tracked: Option<String>) -> io::Result<Option<&'static str>> {
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut files = 0u64;
    let mut bytes = 0u64;
    let mut count = |size: u64| {
        files += 1;
        bytes = bytes.saturating_add(size);
        if files > 50_000 {
            Some("该目录文件过多（超过 50000 个），不适合作为 session 目录，请选择具体的项目目录")
        } else if bytes > 2 * 1024 * 1024 * 1024 {
            Some("该目录体积过大（超过 2GB），不适合作为 session 目录，请选择具体的项目目录")
        } else {
            None
        }
    };
    let expired = "该目录过大（扫描超时），不适合作为 session 目录，请选择具体的项目目录";
    if let Some(found) = tracked {
        for file in found.split_terminator('\0') {
            if Instant::now() > deadline {
                return Ok(Some(expired));
            }
            if let Ok(meta) = blocking_fs::metadata(repo.join(file)) {
                if meta.is_file() {
                    if let Some(reason) = count(meta.len()) {
                        return Ok(Some(reason));
                    }
                }
            }
        }
        return Ok(None);
    }
    let mut dirs = vec![repo];
    while let Some(dir) = dirs.pop() {
        for item in blocking_fs::read_dir(dir)? {
            if Instant::now() > deadline {
                return Ok(Some(expired));
            }
            let item = item?;
            let name = item.file_name();
            if name == ".git" || name == WORKTREE_SUBDIR {
                continue;
            }
            let kind = item.file_type()?;
            if kind.is_dir() && !item.path().join(".git").exists() {
                dirs.push(item.path());
            } else if kind.is_file() {
                if let Some(reason) = count(item.metadata()?.len()) {
                    return Ok(Some(reason));
                }
            }
        }
    }
    Ok(None)
}

async fn ensure_excluded(path: &Path) -> Result<(), Failure> {
    let common = git_run(path, &["rev-parse", "--git-common-dir"])
        .await
        .map_err(git_error)?;
    let exclude = path
        .join(common.trim_end_matches(['\r', '\n']))
        .join("info")
        .join("exclude");
    let before = match fs::read(&exclude).await {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(err) => return Err(git_error(err.to_string())),
    };
    let entry = format!("{WORKTREE_SUBDIR}/");
    if String::from_utf8_lossy(&before)
        .lines()
        .any(|line| line.trim() == entry)
    {
        return Ok(());
    }
    fs::create_dir_all(exclude.parent().expect("info parent"))
        .await
        .map_err(|err| git_error(err.to_string()))?;
    let prefix = if before.is_empty() || before.ends_with(b"\n") {
        ""
    } else {
        "\n"
    };
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&exclude)
        .await
        .map_err(|err| git_error(err.to_string()))?;
    file.write_all(format!("{prefix}{entry}\n").as_bytes())
        .await
        .map_err(|err| git_error(err.to_string()))
}

pub(super) async fn ensure_ready(path: &Path) -> Result<String, Failure> {
    let path = fs::canonicalize(path)
        .await
        .map_err(|err| git_error(err.to_string()))?;
    let lock = repo_lock(&path).await;
    let _permit = lock.lock().await;
    let probe = path.join(format!(
        ".multicc-probe-{}",
        random_id::random_uuid_v4().map_err(|err| git_error(err.to_string()))?
    ));
    fs::create_dir(&probe)
        .await
        .map_err(|err| git_error(err.to_string()))?;
    fs::remove_dir(&probe)
        .await
        .map_err(|err| git_error(err.to_string()))?;
    let repo = git_run(&path, &["rev-parse", "--is-inside-work-tree"]).await;
    let is_repo = match repo {
        Ok(out) => out.trim() == "true",
        Err(err) if err.to_ascii_lowercase().contains("not a git repository") => false,
        Err(err) => return Err(git_error(err)),
    };
    let records = if is_repo {
        git_run(&path, &["ls-files", "-o", "-m", "-z", "--exclude-standard"])
            .await
            .ok()
    } else {
        None
    };
    let scan_root = path.clone();
    let unsuitable = tokio::task::spawn_blocking(move || suitability(scan_root, records))
        .await
        .map_err(|err| git_error(err.to_string()))?
        .map_err(|err| git_error(err.to_string()))?;
    if let Some(message) = unsuitable {
        return Err(Failure {
            message: message.into(),
            fix: None,
        });
    }
    if !is_repo {
        git_run(&path, &["init"]).await.map_err(git_error)?;
    }
    ensure_excluded(&path).await?;
    if git(&path, &["rev-parse", "--verify", "HEAD"])
        .await
        .is_none()
    {
        // Git applies the user's standard author/committer configuration.
        git_run(&path, &["add", "-A"]).await.map_err(git_error)?;
        git_run(
            &path,
            &[
                "commit",
                "--allow-empty",
                "-m",
                "chore: initialize repository",
            ],
        )
        .await
        .map_err(git_error)?;
    }
    Ok(base_branch(&path).await)
}
