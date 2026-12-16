//! MultiCC 托管版 Mutagen 运行时解析与官方 Release 下载元信息（CLI 无关，供 agy / Claude 等远程 VPS 车道共用）。
//!
//! 约定：
//! - 托管安装目录：`<home>/.multicc/bin/mutagen/`
//!   - 主二进制：`mutagen`（Windows 为 `mutagen.exe`）
//!   - 配套远端代理包：`mutagen-agents.tar.gz`（Mutagen 强制要求与主程序同目录）
//! - 查找优先级：`MULTICC_MUTAGEN_BIN` 环境变量 → 托管版 `~/.multicc/bin/mutagen/mutagen` → 系统 `PATH` 中的 `mutagen`。
//! - 不随 MultiCC 安装包分发 Mutagen 二进制（规避 ~97MB 体积膨胀与 SSPL 随包分发风险），改为按需下载。

use serde::Deserialize;
use std::{
    fs::{File, TryLockError},
    io::ErrorKind,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

pub const MUTAGEN_VERSION: &str = "v0.18.1";
pub const MUTAGEN_RELEASE_BASE: &str =
    "https://github.com/mutagen-io/mutagen/releases/download/v0.18.1";
pub const AGY_WORKSPACE_SYNC_ERROR: &str = "agy_workspace_sync_error";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MutagenReleaseAsset {
    pub version: &'static str,
    pub filename: &'static str,
    pub is_zip: bool,
}

impl MutagenReleaseAsset {
    pub fn download_url(&self, base_override: Option<&str>) -> String {
        let base = base_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(MUTAGEN_RELEASE_BASE)
            .trim_end_matches('/');
        format!("{base}/{}", self.filename)
    }
}

/// 根据目标操作系统和 CPU 架构返回 Mutagen 官方 Release 资产名。
pub fn release_asset_for(os: &str, arch: &str) -> Result<MutagenReleaseAsset, String> {
    let (filename, is_zip) = match (os, arch) {
        ("macos", "aarch64") => ("mutagen_darwin_arm64_v0.18.1.tar.gz", false),
        ("macos", "x86_64") => ("mutagen_darwin_amd64_v0.18.1.tar.gz", false),
        ("linux", "x86_64") => ("mutagen_linux_amd64_v0.18.1.tar.gz", false),
        ("linux", "aarch64") => ("mutagen_linux_arm64_v0.18.1.tar.gz", false),
        ("windows", "x86_64") => ("mutagen_windows_amd64_v0.18.1.zip", true),
        ("windows", "aarch64") => ("mutagen_windows_arm64_v0.18.1.zip", true),
        _ => {
            return Err(format!(
                "暂不支持自动下载 Mutagen 的平台：{os}/{arch}，请手动安装 mutagen 并加入 PATH"
            ))
        }
    };
    Ok(MutagenReleaseAsset {
        version: MUTAGEN_VERSION,
        filename,
        is_zip,
    })
}

pub fn executable_name(is_windows: bool) -> &'static str {
    if is_windows {
        "mutagen.exe"
    } else {
        "mutagen"
    }
}

/// `<home>/.multicc/bin/mutagen`
pub fn managed_mutagen_dir(home: &Path) -> PathBuf {
    home.join(".multicc").join("bin").join("mutagen")
}

/// `<home>/.multicc/bin/mutagen/mutagen(.exe)`
pub fn managed_mutagen_bin(home: &Path) -> PathBuf {
    managed_mutagen_dir(home).join(executable_name(cfg!(windows)))
}

/// `<home>/.multicc/bin/mutagen/mutagen-agents.tar.gz`
pub fn managed_mutagen_agents(home: &Path) -> PathBuf {
    managed_mutagen_dir(home).join("mutagen-agents.tar.gz")
}

/// 托管目录中主程序与 `mutagen-agents.tar.gz` 均齐备时才视为托管安装完整。
pub fn has_complete_managed_install(home: &Path) -> bool {
    managed_mutagen_bin(home).is_file() && managed_mutagen_agents(home).is_file()
}

/// 按优先级解析本机应调用的 `mutagen` 路径：
/// 1. `MULTICC_MUTAGEN_BIN` 显式覆盖；
/// 2. `<home>/.multicc/bin/mutagen/mutagen(.exe)`（需同时存在 `mutagen-agents.tar.gz`）；
/// 3. 回退到系统 `PATH` 中的 `"mutagen"`。
pub fn resolve_mutagen_bin_with_env(env_override: Option<&str>, home: Option<&Path>) -> String {
    if let Some(bin) = env_override.map(str::trim).filter(|s| !s.is_empty()) {
        return bin.to_string();
    }
    if let Some(h) = home {
        if has_complete_managed_install(h) {
            return managed_mutagen_bin(h).to_string_lossy().into_owned();
        }
    }
    executable_name(cfg!(windows)).to_string()
}

pub fn resolve_mutagen_bin(home: Option<&Path>) -> String {
    let env_override = std::env::var("MULTICC_MUTAGEN_BIN").ok();
    resolve_mutagen_bin_with_env(env_override.as_deref(), home)
}

pub fn managed_mutagen_data_dir(home: &Path) -> PathBuf {
    home.join(".multicc").join("mutagen-data")
}

/// Initialization and worktree removal must hold the same lock while checking
/// for or creating sessions. Resolve the parent so its lock key survives removal.
pub async fn lock_sync_worktree(
    home: Option<&Path>,
    worktree: &Path,
    timeout: Duration,
) -> Result<File, String> {
    let identity = match (worktree.parent(), worktree.file_name()) {
        (Some(parent), Some(name)) => tokio::fs::canonicalize(parent)
            .await
            .map(|parent| parent.join(name))
            .unwrap_or_else(|_| worktree.to_path_buf()),
        _ => worktree.to_path_buf(),
    };
    let key = crate::agy_remote::workspace_hash(&identity.to_string_lossy());
    let dir = home
        .map(|home| home.join(".multicc"))
        .unwrap_or_else(std::env::temp_dir)
        .join("mutagen-worktree-locks");
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|error| format!("无法创建 Mutagen 工作区锁目录: {error}"))?;
    let lock = tokio::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(format!("{key}.lock")))
        .await
        .map_err(|error| format!("无法打开 Mutagen 工作区锁: {error}"))?
        .into_std()
        .await;

    tokio::time::timeout(timeout, async {
        loop {
            match lock.try_lock() {
                Ok(()) => return Ok(lock),
                Err(TryLockError::WouldBlock) => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(error) => return Err(format!("无法获取 Mutagen 工作区锁: {error}")),
            }
        }
    })
    .await
    .map_err(|_| "工作区正在初始化 Mutagen 同步或执行休眠回收".to_owned())?
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MutagenSyncEndpoint {
    pub protocol: String,
    pub path: PathBuf,
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub port: u16,
    #[serde(default)]
    pub scanned: bool,
    #[serde(default)]
    pub directories: u64,
    #[serde(default)]
    pub files: u64,
    #[serde(default)]
    pub symbolic_links: u64,
}

#[derive(Debug, Deserialize)]
pub struct MutagenSyncSession {
    pub identifier: String,
    #[serde(default)]
    pub name: String,
    pub status: String,
    pub paused: bool,
    pub alpha: MutagenSyncEndpoint,
    pub beta: MutagenSyncEndpoint,
}

/// Listing all sessions distinguishes an empty selection from a failed inventory query.
pub async fn list_sync_sessions(
    bin: &str,
    data_dir: Option<&Path>,
    ssh_dir: Option<&Path>,
    disable_autostart: bool,
) -> Result<Vec<MutagenSyncSession>, String> {
    let mut command = tokio::process::Command::new(bin);
    command
        .args(["sync", "list", "--template", "{{json .}}"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env_remove("MULTICC_ROUTER_CAPABILITY")
        .env_remove("MULTICC_DATA_ROOT")
        .env_remove("MULTICC_HOST_EXEC_IDENTITY");
    if let Some(dir) = data_dir {
        command.env("MUTAGEN_DATA_DIRECTORY", dir);
    }
    if let Some(dir) = ssh_dir {
        command.env("MUTAGEN_SSH_PATH", dir);
    }
    if disable_autostart {
        command.env("MUTAGEN_DISABLE_AUTOSTART", "1");
    }

    let output = tokio::time::timeout(Duration::from_secs(5), command.output())
        .await
        .map_err(|_| "查询 Mutagen 同步会话超时".to_owned())?
        .map_err(|error| format!("无法执行 Mutagen 同步会话查询: {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail: String = stderr.trim().chars().take(256).collect();
        return Err(format!(
            "查询 Mutagen 同步会话失败 ({}): {detail}",
            output.status
        ));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("无法解析 Mutagen 同步会话列表: {error}"))
}

async fn has_saved_sync_sessions(data_dir: &Path) -> Result<bool, String> {
    let mut entries = match tokio::fs::read_dir(data_dir.join("sessions")).await {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(format!("无法检查 Mutagen 会话记录: {error}")),
    };
    entries
        .next_entry()
        .await
        .map(|entry| entry.is_some())
        .map_err(|error| format!("无法读取 Mutagen 会话记录: {error}"))
}

/// A worktree is still in use while any saved sync session references it.
/// An unavailable daemon with saved sessions leaves the answer unknown.
pub async fn worktree_has_sync_session(
    home: Option<&Path>,
    worktree: &Path,
) -> Result<bool, String> {
    let default_dir = std::env::var_os("MUTAGEN_DATA_DIRECTORY")
        .map(PathBuf::from)
        .or_else(|| home.map(|home| home.join(".mutagen")));
    let managed_dir = home.map(managed_mutagen_data_dir);
    let bin = resolve_mutagen_bin(home);
    let canonical_worktree = tokio::fs::canonicalize(worktree)
        .await
        .unwrap_or_else(|_| worktree.to_path_buf());

    for dir in [managed_dir.as_ref(), default_dir.as_ref()]
        .into_iter()
        .flatten()
    {
        if !has_saved_sync_sessions(dir).await? {
            continue;
        }
        for session in list_sync_sessions(&bin, Some(dir), None, true).await? {
            for endpoint in [session.alpha, session.beta] {
                if endpoint.protocol != "local" {
                    continue;
                }
                if endpoint.path.starts_with(worktree)
                    || tokio::fs::canonicalize(&endpoint.path)
                        .await
                        .is_ok_and(|path| path.starts_with(&canonical_worktree))
                {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn release_assets_map_supported_platforms_and_reject_unknown() {
        let mac = release_asset_for("macos", "aarch64").unwrap();
        assert_eq!(mac.filename, "mutagen_darwin_arm64_v0.18.1.tar.gz");
        assert!(!mac.is_zip);
        assert_eq!(
            mac.download_url(None),
            "https://github.com/mutagen-io/mutagen/releases/download/v0.18.1/mutagen_darwin_arm64_v0.18.1.tar.gz"
        );
        assert_eq!(
            mac.download_url(Some("http://127.0.0.1:9999/")),
            "http://127.0.0.1:9999/mutagen_darwin_arm64_v0.18.1.tar.gz"
        );

        let win = release_asset_for("windows", "x86_64").unwrap();
        assert!(win.is_zip);
        assert_eq!(win.filename, "mutagen_windows_amd64_v0.18.1.zip");

        assert!(release_asset_for("freebsd", "riscv64").is_err());
    }

    #[test]
    fn resolve_mutagen_bin_prefers_env_then_complete_managed_then_path() {
        let dir = std::env::temp_dir().join(format!(
            "multicc-mutagen-rt-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(managed_mutagen_dir(&dir)).unwrap();

        // Missing both files -> falls back to PATH binary name
        assert_eq!(
            resolve_mutagen_bin_with_env(None, Some(&dir)),
            executable_name(cfg!(windows))
        );

        // Only binary without agents bundle -> still falls back
        fs::write(managed_mutagen_bin(&dir), b"bin").unwrap();
        assert_eq!(
            resolve_mutagen_bin_with_env(None, Some(&dir)),
            executable_name(cfg!(windows))
        );

        // Complete install -> picks managed binary
        fs::write(managed_mutagen_agents(&dir), b"agents").unwrap();
        assert_eq!(
            resolve_mutagen_bin_with_env(None, Some(&dir)),
            managed_mutagen_bin(&dir).to_string_lossy()
        );

        // Explicit env override always wins
        assert_eq!(
            resolve_mutagen_bin_with_env(Some("/custom/mutagen"), Some(&dir)),
            "/custom/mutagen"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
