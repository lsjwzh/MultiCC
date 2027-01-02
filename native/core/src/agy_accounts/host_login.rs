//! 把当前选中的 agy 账号同步到宿主机终端登录态，让用户在电脑终端里直接
//! 运行 `agy` 时也使用同一个账号（「本机终端线路」的 agy 槽位）。
//!
//! 宿主机终端登录由两部分组成：
//! - macOS：宿主登录钥匙串里的 `gemini/antigravity` 凭据；
//! - `~/.gemini` 下的登录状态文件（`google_accounts.json`、`oauth_creds.json`、
//!   `antigravity-cli/antigravity-oauth-token`、
//!   `antigravity-cli/cache/acp-auth-state.json`）。
//!
//! 首次切换到某个隔离账号前，先把宿主原有登录完整备份到账号根目录下的
//! `host-login-backup/`（含 0600 的钥匙串凭据副本）；切回「本机 agy 登录」
//! 时原样恢复，确保「不改动你电脑原来的终端配置」的承诺成立。
//!
//! Windows 的 Credential Manager 槽位由 [`super::win_cred`] 单独负责，
//! 这里仍负责同步宿主 `~/.gemini` 的登录状态文件。

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::account_subscription::valid_account;
use crate::auth_runtime::now_ms;
use crate::provider_store;
use crate::state_file;

use super::{account_home, account_root};

const BACKUP_DIR: &str = "host-login-backup";
const MANIFEST_FILE: &str = "manifest.json";
const FILES_DIR: &str = "files";
const KEYCHAIN_FILE: &str = "keychain.secret";

/// 宿主 `~/.gemini` 里属于“登录态”的文件，相对宿主 HOME。
/// 只同步登录凭据与账号标记，不碰用户的 agy 配置、会话与缓存。
const SYNC_FILES: &[&str] = &[
    ".gemini/google_accounts.json",
    ".gemini/oauth_creds.json",
    ".gemini/antigravity-cli/antigravity-oauth-token",
    ".gemini/antigravity-cli/cache/acp-auth-state.json",
];

#[cfg(target_os = "macos")]
const KEYCHAIN_SERVICE: &str = "gemini";
#[cfg(target_os = "macos")]
const KEYCHAIN_ACCOUNT: &str = "antigravity";
#[cfg(target_os = "macos")]
const KEYCHAIN_NOT_FOUND: i32 = 44;

fn backup_root(home: &Path) -> PathBuf {
    account_root(home).join(BACKUP_DIR)
}

fn manifest_path(home: &Path) -> PathBuf {
    backup_root(home).join(MANIFEST_FILE)
}

fn read_manifest(home: &Path) -> Option<Value> {
    provider_store::read(&manifest_path(home))
        .ok()
        .flatten()
        .filter(|value| value.is_object())
}

fn write_failure() -> String {
    "写入本机 agy 登录状态失败".to_owned()
}

fn write_secret_bytes(path: &Path, bytes: &[u8]) -> Result<(), String> {
    state_file::write_bytes_atomic(path, bytes, state_file::FILE_MODE, state_file::DIR_MODE)
        .map_err(|_| write_failure())
}

fn remove_file_if_present(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(write_failure()),
    }
}

fn copy_file_if_changed(src: &Path, dst: &Path) -> Result<(), String> {
    let bytes = fs::read(src).map_err(|_| "读取 agy 登录状态失败".to_owned())?;
    if fs::read(dst).ok().as_deref() == Some(bytes.as_slice()) {
        return Ok(());
    }
    write_secret_bytes(dst, &bytes)
}

fn copy_secret_bytes(src: &Path, dst: &Path) -> Result<(), String> {
    let bytes = fs::read(src).map_err(|_| "读取 agy 登录状态失败".to_owned())?;
    if fs::read(dst).ok().as_deref() == Some(bytes.as_slice()) {
        return Ok(());
    }
    write_secret_bytes(dst, &bytes)
}

/// 把 `source_home` 的登录状态文件应用到 `target_home`：源于 `source_home`
/// 存在的文件原样复制，缺失的从 `target_home` 删除，避免两个账号的登录态混合。
fn apply_files(source_home: &Path, target_home: &Path) -> Result<(), String> {
    for rel in SYNC_FILES {
        let src = source_home.join(rel);
        let dst = target_home.join(rel);
        if src.is_file() {
            copy_file_if_changed(&src, &dst)?;
        } else {
            remove_file_if_present(&dst)?;
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn read_keychain(target_home: &Path) -> Result<Option<String>, String> {
    let out = std::process::Command::new("/usr/bin/security")
        .args([
            "find-generic-password",
            "-s",
            KEYCHAIN_SERVICE,
            "-a",
            KEYCHAIN_ACCOUNT,
            "-w",
        ])
        .env("HOME", target_home)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .output()
        .map_err(|_| "无法读取 agy 钥匙串凭据".to_owned())?;
    if !out.status.success() {
        if out.status.code() == Some(KEYCHAIN_NOT_FOUND) {
            return Ok(None);
        }
        return Err("无法读取 agy 钥匙串凭据".to_owned());
    }
    let secret = String::from_utf8_lossy(&out.stdout)
        .trim_end_matches(&['\r', '\n'][..])
        .to_owned();
    Ok((!secret.is_empty()).then_some(secret))
}

#[cfg(not(target_os = "macos"))]
fn read_keychain(_target_home: &Path) -> Result<Option<String>, String> {
    Ok(None)
}

#[cfg(target_os = "macos")]
fn write_keychain(target_home: &Path, secret: &str) -> Result<(), String> {
    use std::io::Write;

    let hex: String = secret
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    // 用 `security -i` 的十六进制 -X 形式写入，密钥不进 argv / 日志。
    let command = format!(
        "add-generic-password -U -a \"{KEYCHAIN_ACCOUNT}\" -s \"{KEYCHAIN_SERVICE}\" -X \"{hex}\"\n"
    );
    let mut child = std::process::Command::new("/usr/bin/security")
        .arg("-i")
        .env("HOME", target_home)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|_| "无法写入 agy 钥匙串凭据".to_owned())?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "无法写入 agy 钥匙串凭据".to_owned())?;
    stdin
        .write_all(command.as_bytes())
        .map_err(|_| "无法写入 agy 钥匙串凭据".to_owned())?;
    drop(stdin);
    let status = child
        .wait()
        .map_err(|_| "无法写入 agy 钥匙串凭据".to_owned())?;
    if status.success() {
        Ok(())
    } else {
        Err("无法写入 agy 钥匙串凭据".to_owned())
    }
}

#[cfg(not(target_os = "macos"))]
fn write_keychain(_target_home: &Path, _secret: &str) -> Result<(), String> {
    Ok(())
}

#[cfg(target_os = "macos")]
fn delete_keychain(target_home: &Path) -> Result<(), String> {
    let out = std::process::Command::new("/usr/bin/security")
        .args([
            "delete-generic-password",
            "-s",
            KEYCHAIN_SERVICE,
            "-a",
            KEYCHAIN_ACCOUNT,
        ])
        .env("HOME", target_home)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .map_err(|_| "无法清理 agy 钥匙串凭据".to_owned())?;
    if out.status.success() || out.status.code() == Some(KEYCHAIN_NOT_FOUND) {
        Ok(())
    } else {
        Err("无法清理 agy 钥匙串凭据".to_owned())
    }
}

#[cfg(not(target_os = "macos"))]
fn delete_keychain(_target_home: &Path) -> Result<(), String> {
    Ok(())
}

/// 只在宿主钥匙串内容与目标不同时写入/删除，避免无谓的钥匙串改动。
fn apply_keychain(source_home: &Path, target_home: &Path) -> Result<(), String> {
    let source = read_keychain(source_home)?;
    let current = read_keychain(target_home)?;
    if source == current {
        return Ok(());
    }
    match source {
        Some(secret) => write_keychain(target_home, &secret),
        None => delete_keychain(target_home),
    }
}

fn ensure_backup(home: &Path) -> Result<(), String> {
    if read_manifest(home).is_some() {
        return Ok(());
    }
    let root = backup_root(home);
    // 上次备份写入中断留下的半成品不能当备份用，重来。
    let _ = fs::remove_dir_all(&root);
    let files_root = root.join(FILES_DIR);
    fs::create_dir_all(&files_root).map_err(|_| "无法备份本机 agy 登录状态".to_owned())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&root, fs::Permissions::from_mode(state_file::DIR_MODE));
        let _ = fs::set_permissions(
            &files_root,
            fs::Permissions::from_mode(state_file::DIR_MODE),
        );
    }

    let mut files = Vec::new();
    for rel in SYNC_FILES {
        let src = home.join(rel);
        if !src.is_file() {
            continue;
        }
        let dst = files_root.join(rel);
        copy_secret_bytes(&src, &dst)?;
        files.push(*rel);
    }

    let keychain = match read_keychain(home)? {
        Some(secret) => {
            write_secret_bytes(&root.join(KEYCHAIN_FILE), secret.as_bytes())?;
            true
        }
        None => false,
    };

    let manifest = json!({
        "version": 1,
        "files": files,
        "keychain": keychain,
        "createdAt": now_ms(),
    });
    state_file::write_json_atomic(&manifest_path(home), &manifest)
        .map_err(|_| "无法备份本机 agy 登录状态".to_owned())
}

fn restore_backup(home: &Path) -> Result<(), String> {
    let Some(manifest) = read_manifest(home) else {
        return Ok(());
    };
    let root = backup_root(home);
    let backed_up: Vec<&str> = manifest
        .get("files")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    for rel in SYNC_FILES {
        let dst = home.join(rel);
        if backed_up.contains(rel) {
            copy_secret_bytes(&root.join(FILES_DIR).join(rel), &dst)?;
        } else {
            remove_file_if_present(&dst)?;
        }
    }

    let had_keychain = manifest
        .get("keychain")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if had_keychain {
        let secret = fs::read_to_string(root.join(KEYCHAIN_FILE))
            .map_err(|_| "读取本机 agy 登录备份失败".to_owned())?;
        write_keychain(home, &secret)?;
    } else {
        delete_keychain(home)?;
    }

    fs::remove_dir_all(&root).map_err(|_| "清理本机 agy 登录备份失败".to_owned())
}

/// 把选中的隔离账号（`Some(id)`）应用到宿主机终端登录态，或切回宿主原有登录
/// （`None`）。
///
/// 首次切换时自动备份宿主原有登录；之后重复调用只做差异写入。
pub fn activate(home: &Path, target: Option<&str>) -> Result<(), String> {
    match target.map(str::trim).filter(|id| !id.is_empty()) {
        Some(id) => {
            if !valid_account(id) {
                return Err("invalid account id".to_owned());
            }
            let dir = account_home(home, id).ok_or("invalid account id")?;
            if !dir.is_dir() {
                return Err("unknown account".to_owned());
            }
            ensure_backup(home)?;
            apply_files(&dir, home)?;
            apply_keychain(&dir, home)
        }
        None => restore_backup(home),
    }
}

/// 旧版本只在 `active.json` 里记了当前账号，没有同步过宿主终端。
/// 首次触达时把宿主现有登录备份下来并补齐同步；已有备份则不再重复写入。
pub fn reconcile_if_needed(home: &Path, active: &str) {
    if read_manifest(home).is_some() {
        return;
    }
    let _ = activate(home, Some(active));
}

/// 仅用于测试与状态检查：本机终端登录备份是否存在。
pub fn has_backup(home: &Path) -> bool {
    read_manifest(home).is_some()
}
