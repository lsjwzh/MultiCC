//! Antigravity (`agy`) multi-account homes.
//!
//! agy keeps its whole login inside `$HOME/.gemini` and honours `HOME`, so an
//! account is simply a separate HOME directory. That mirrors the Claude
//! official-accounts layout (`~/.multicc/official-accounts/claude/<id>.home`
//! used as `CLAUDE_CONFIG_DIR`), except the whole HOME is redirected here.
//!
//! ```text
//! <home>/.multicc/official-accounts/agy/
//!     active.json          {"id":"<16 hex>"}
//!     <id>.json            {"id","label","createdAt","source"}
//!     <id>.home/.gemini/   the account's own agy state
//! ```
//!
//! This layout is the contract with Node (`src/routes/agy-accounts.js`) and the
//! gateway routes: all three read the same paths, no FFI in between. Tokens are
//! never returned — `login_status` only reports whether a usable credential is
//! present.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::account_subscription::{official_root, valid_account};
use crate::agy_remote::{parse_remote_target, RemoteAgyTarget};
use crate::auth_runtime::now_ms;
use crate::egress_plugin::{parse_egress_binding, EgressBinding};
use crate::provider_store;
use crate::state_file;

pub mod host_login;
pub mod win_cred;

const CLI: &str = "agy";
const ACTIVE_FILE: &str = "active.json";
const HOME_SUFFIX: &str = ".home";
const META_SUFFIX: &str = ".json";
const MAX_LABEL: usize = 64;
const DEFAULT_LABEL: &str = "反重力账号";
const DEFAULT_REMOTE_LABEL: &str = "远程 VPS 反重力";

/// `agy` 在 macOS / Linux / Windows 上均经 `zalando/go-keyring` 将 OAuth 令牌写入
/// 槽位（service=`gemini`, account=`antigravity`）：
/// - macOS：`/usr/bin/security` 遵守 `$HOME`，因此为每个新建账号创建独立的
///   `$HOME/Library/Keychains/login.keychain-db`（无超时自动锁 + spawn 前幂等解锁），
///   实现真正的并发多账号隔离且宿主钥匙串零污染；
/// - Linux：隔离 `XDG_*` 并清空 `DBUS_SESSION_BUS_ADDRESS` / `GNOME_KEYRING_CONTROL`，
///   让 `agy` 自动回落到 `$HOME/.gemini` 下的文件存储，实现并发多账号隔离；
/// - Windows：隔离 `USERPROFILE` / `APPDATA` / `LOCALAPPDATA`，并经 `win_cred` 使用
///   DPAPI 在切换/登录时自动备份与还原 Credential Manager 槽位。
#[cfg(target_os = "macos")]
const KEYCHAIN_SERVICE: &str = "gemini";
#[cfg(target_os = "macos")]
const KEYCHAIN_ACCOUNT: &str = "antigravity";

pub const KIND_LOCAL: &str = "local";
pub const KIND_REMOTE: &str = "remote";

/// 当前操作系统使用的本地 agy 多账号凭据隔离模式。
pub fn isolation_mode() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "keychain-per-account"
    }
    #[cfg(target_os = "linux")]
    {
        "file-per-account"
    }
    #[cfg(target_os = "windows")]
    {
        "credential-swap"
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        "home-only"
    }
}

/// 启动隔离账号 `agy` 子进程时需要注入与清除的环境变量集合。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountIsolationEnv {
    pub set: Vec<(String, String)>,
    pub unset: Vec<String>,
}

/// 构造某个隔离账号目录对应的三端环境变量：
/// - 所有平台：`HOME = <account_dir>`
/// - Linux：额外隔离 `XDG_CONFIG_HOME` / `XDG_DATA_HOME` / `XDG_CACHE_HOME`，
///   并移除 `DBUS_SESSION_BUS_ADDRESS` / `GNOME_KEYRING_CONTROL` / `GNOME_KEYRING_PID`，
///   防止多账号共享宿主的桌面 Secret Service 槽位；
/// - Windows：额外设置 `USERPROFILE` / `APPDATA` / `LOCALAPPDATA`。
pub fn account_isolation_env(account_dir: &Path) -> AccountIsolationEnv {
    account_isolation_env_for_os(account_dir, std::env::consts::OS)
}

/// 按显式 `os` 名（`"macos"` / `"linux"` / `"windows"`）生成隔离环境变量，便于跨平台单元测试。
pub fn account_isolation_env_for_os(account_dir: &Path, os: &str) -> AccountIsolationEnv {
    let dir_str = account_dir.to_string_lossy().into_owned();
    let mut set = vec![("HOME".to_owned(), dir_str.clone())];
    let mut unset = Vec::new();
    match os {
        "linux" => {
            set.push((
                "XDG_CONFIG_HOME".to_owned(),
                account_dir.join(".config").to_string_lossy().into_owned(),
            ));
            set.push((
                "XDG_DATA_HOME".to_owned(),
                account_dir
                    .join(".local")
                    .join("share")
                    .to_string_lossy()
                    .into_owned(),
            ));
            set.push((
                "XDG_CACHE_HOME".to_owned(),
                account_dir.join(".cache").to_string_lossy().into_owned(),
            ));
            unset.push("DBUS_SESSION_BUS_ADDRESS".to_owned());
            unset.push("GNOME_KEYRING_CONTROL".to_owned());
            unset.push("GNOME_KEYRING_PID".to_owned());
        }
        "windows" => {
            set.push(("USERPROFILE".to_owned(), dir_str));
            set.push((
                "APPDATA".to_owned(),
                account_dir
                    .join("AppData")
                    .join("Roaming")
                    .to_string_lossy()
                    .into_owned(),
            ));
            set.push((
                "LOCALAPPDATA".to_owned(),
                account_dir
                    .join("AppData")
                    .join("Local")
                    .to_string_lossy()
                    .into_owned(),
            ));
        }
        _ => {}
    }
    AccountIsolationEnv { set, unset }
}

/// 将隔离环境变量应用到标准库 `std::process::Command`。
pub fn apply_isolation_to_std_cmd(cmd: &mut std::process::Command, account_dir: &Path) {
    let env = account_isolation_env(account_dir);
    for (k, v) in env.set {
        cmd.env(k, v);
    }
    for k in env.unset {
        cmd.env_remove(k);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedAgyAccount {
    Local {
        home: PathBuf,
        egress_binding: Option<EgressBinding>,
    },
    Remote {
        id: String,
        label: String,
        remote: Box<RemoteAgyTarget>,
    },
}

/// Copied into a new account home. agy rebuilds caches (`brain`, `log`,
/// `cache`, `conversations`, `*.db`, `tmp`) on its own, and those are the files
/// that make a copy expensive and stale.
const IMPORT_FILES: &[&str] = &[
    "oauth_creds.json",
    "google_accounts.json",
    "settings.json",
    "trustedFolders.json",
    "projects.json",
    "state.json",
    "installation_id",
    "GEMINI.md",
];

const IMPORT_SUBDIRS: &[(&str, &[&str])] = &[
    ("config", &["config.json", "mcp_config.json"]),
    (
        "antigravity-cli",
        &["settings.json", "installation_id", "jetski_state.pbtxt"],
    ),
    ("antigravity-cli/cache", &["acp-auth-state.json"]),
];

/// `<home>/.multicc/official-accounts/agy`.
pub fn account_root(home: &Path) -> PathBuf {
    official_root(home).join(CLI)
}

/// `<root>/<id>.home`, or `None` when the id is not 16 lowercase hex — checked
/// before any join so a hostile id cannot walk out of the root.
pub fn account_home(home: &Path, id: &str) -> Option<PathBuf> {
    valid_account(id).then(|| account_root(home).join(format!("{id}{HOME_SUFFIX}")))
}

/// `<root>/<id>.json`.
pub fn meta_file(home: &Path, id: &str) -> Option<PathBuf> {
    valid_account(id).then(|| account_root(home).join(format!("{id}{META_SUFFIX}")))
}

fn active_file(home: &Path) -> PathBuf {
    account_root(home).join(ACTIVE_FILE)
}

/// The id in `active.json`, or `None` when agy runs on the machine's own login.
pub fn active_id(home: &Path) -> Option<String> {
    let value = provider_store::read(&active_file(home)).ok().flatten()?;
    let id = value.get("id")?.as_str()?.trim().to_owned();
    valid_account(&id).then_some(id)
}

/// Pin an account as active. `None` (or an empty id) removes the pin, which
/// sends agy back to the machine's own `$HOME`.
pub fn set_active(home: &Path, id: Option<&str>) -> Result<(), String> {
    let file = active_file(home);
    let id = id.map(str::trim).filter(|id| !id.is_empty());
    let Some(id) = id else {
        // 切回本机 agy 登录：先把宿主终端登录恢复成切换前的样子，再清掉全局钉选。
        host_login::activate(home, None)?;
        let _ = win_cred::activate_slot(&account_root(home), None);
        return remove_if_present(&file);
    };
    if !valid_account(id) {
        return Err("invalid account id".to_owned());
    }
    match meta_file(home, id) {
        Some(meta) if meta.is_file() => {}
        _ => return Err("unknown account".to_owned()),
    }
    if get_remote_account(home, id).is_none() {
        // 本机隔离账号：同时切换宿主终端里 `agy` 使用的登录态。
        host_login::activate(home, Some(id))?;
        let _ = win_cred::activate_slot(&account_root(home), Some(id));
    }
    state_file::write_json_atomic(&file, &json!({ "id": id })).map_err(|err| err.to_string())
}

/// The HOME a spawned `agy` should use. `None` means "the real HOME", i.e. the
/// CLI's own login, so callers only touch the environment for `Some`.
pub fn active_home(home: &Path) -> Option<PathBuf> {
    let id = active_id(home)?;
    let dir = account_home(home, &id)?;
    if !dir.is_dir() {
        return None;
    }
    prepare_account_storage(home, &id, &dir);
    host_login::reconcile_if_needed(home, &id);
    Some(dir)
}

fn read_meta(home: &Path, id: &str) -> Option<Value> {
    let meta = meta_file(home, id)?;
    if !meta.is_file() {
        return None;
    }
    provider_store::read(&meta).ok().flatten()
}

fn parse_remote_from_meta(id: &str, meta: &Value) -> Option<(String, RemoteAgyTarget)> {
    if meta.get("kind").and_then(Value::as_str) != Some(KIND_REMOTE) {
        return None;
    }
    let remote = parse_remote_target(meta.get("remote")?).ok()?;
    let label = meta
        .get("label")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(id)
        .to_owned();
    Some((label, remote))
}

fn egress_from_meta(meta: &Value) -> Option<EgressBinding> {
    parse_egress_binding(meta.get("egressBinding"))
        .ok()
        .flatten()
}

/// 读取账号绑定的专用出口身份（本机与远端 VPS 账号通用）。
pub fn get_account_egress(home: &Path, id: &str) -> Option<EgressBinding> {
    let id = id.trim();
    if !valid_account(id) {
        return None;
    }
    let meta = read_meta(home, id)?;
    egress_from_meta(&meta)
}

/// 读取远端 VPS 账号配置；若非远端账号或不存在则返回 `None`。
pub fn get_remote_account(home: &Path, id: &str) -> Option<(String, RemoteAgyTarget)> {
    let id = id.trim();
    if !valid_account(id) {
        return None;
    }
    let meta = read_meta(home, id)?;
    parse_remote_from_meta(id, &meta)
}

/// 是否至少配置了一个有效的远端 VPS `agy` 账号（用于未安装本机 `agy` 时仍放行车道可用性）。
pub fn has_remote_account(home: &Path) -> bool {
    let Ok(entries) = fs::read_dir(account_root(home)) else {
        return false;
    };
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Some(id) = name.strip_suffix(META_SUFFIX) else {
            continue;
        };
        if !valid_account(id) {
            continue;
        }
        if let Some(meta) = provider_store::read(&entry.path()).ok().flatten() {
            if parse_remote_from_meta(id, &meta).is_some() {
                return true;
            }
        }
    }
    false
}

/// Whether `id` is a registered agy account (either local with isolated `.home`
/// or a valid remote VPS account).
pub fn has_account(home: &Path, id: &str) -> bool {
    let id = id.trim();
    let Some(meta_path) = meta_file(home, id) else {
        return false;
    };
    if !meta_path.is_file() {
        return false;
    }
    if let Some(meta) = provider_store::read(&meta_path).ok().flatten() {
        if meta.get("kind").and_then(Value::as_str) == Some(KIND_REMOTE) {
            return parse_remote_from_meta(id, &meta).is_some();
        }
    }
    account_home(home, id).is_some_and(|dir| dir.is_dir())
}

/// 解析一次绑定/调用所指向的 `agy` 账号目标（本机隔离 HOME 或远端 VPS 目标）。
///
/// * `Some(id)` (非空): fail-closed，账号不存在、格式非法或目录/远端配置损坏时返回 `Err`。
/// * `None` / 空白: 沿用全局 `active.json`，未钉账号返回 `Ok(None)`（使用本机默认 `$HOME`）。
pub fn resolve_account(
    home: &Path,
    account_id: Option<&str>,
) -> Result<Option<ResolvedAgyAccount>, String> {
    let (id, explicit) = match account_id.map(str::trim).filter(|id| !id.is_empty()) {
        Some(id) => (id.to_owned(), true),
        None => match active_id(home) {
            Some(id) => (id, false),
            None => return Ok(None),
        },
    };
    if !valid_account(&id) {
        return if explicit {
            Err("invalid account id".to_owned())
        } else {
            Ok(None)
        };
    }
    let Some(meta_path) = meta_file(home, &id) else {
        return if explicit {
            Err("invalid account id".to_owned())
        } else {
            Ok(None)
        };
    };
    if !meta_path.is_file() {
        return if explicit {
            Err("unknown account".to_owned())
        } else {
            Ok(None)
        };
    }
    let meta = provider_store::read(&meta_path).ok().flatten();
    let egress_binding = meta.as_ref().and_then(egress_from_meta);
    if let Some(meta_val) = meta.as_ref() {
        if meta_val.get("kind").and_then(Value::as_str) == Some(KIND_REMOTE) {
            return match parse_remote_from_meta(&id, meta_val) {
                Some((label, remote)) => Ok(Some(ResolvedAgyAccount::Remote {
                    id,
                    label,
                    remote: Box::new(remote),
                })),
                None if explicit => Err("invalid remote account configuration".to_owned()),
                None => Ok(None),
            };
        }
    }
    match account_home(home, &id) {
        Some(dir) if dir.is_dir() => {
            prepare_account_storage(home, &id, &dir);
            Ok(Some(ResolvedAgyAccount::Local {
                home: dir,
                egress_binding,
            }))
        }
        _ if explicit => Err("unknown account".to_owned()),
        _ => Ok(None),
    }
}

/// Resolve the HOME a spawned `agy` should use for one binding.
///
/// * `Some(id)` (non-empty): fail-closed lookup — returns the account's own
///   `<id>.home` when valid and present, or `Err` so a deleted/invalid pick
///   never silently falls back to another account or the machine login.
/// * `None` / blank: follows the global `active.json` pin (`active_home`), or
///   `Ok(None)` to leave the real `$HOME` untouched.
pub fn resolve_home(home: &Path, account_id: Option<&str>) -> Result<Option<PathBuf>, String> {
    let Some(id) = account_id.map(str::trim).filter(|id| !id.is_empty()) else {
        return Ok(active_home(home));
    };
    if !valid_account(id) {
        return Err("invalid account id".to_owned());
    }
    match (meta_file(home, id), account_home(home, id)) {
        (Some(meta), Some(dir)) if meta.is_file() && dir.is_dir() => {
            prepare_account_storage(home, id, &dir);
            Ok(Some(dir))
        }
        _ => Err("unknown account".to_owned()),
    }
}

/// Whether the macOS login keychain under `target_home` holds agy's OAuth item.
/// Reads keychain metadata only (`security find-generic-password`, no `-w`),
/// never the secret. Passing `HOME=target_home` scopes the lookup to that
/// account's own isolated `Library/Keychains/login.keychain-db`.
#[cfg(target_os = "macos")]
fn keychain_credential_present(target_home: &Path) -> bool {
    std::process::Command::new("/usr/bin/security")
        .args([
            "find-generic-password",
            "-s",
            KEYCHAIN_SERVICE,
            "-a",
            KEYCHAIN_ACCOUNT,
        ])
        .env("HOME", target_home)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(not(target_os = "macos"))]
fn keychain_credential_present(_target_home: &Path) -> bool {
    false
}

/// 账号目录是否拥有自己的独立 macOS `login.keychain-db`（而非指向宿主的软链）。
#[cfg(target_os = "macos")]
pub fn has_isolated_macos_keychain(account_dir: &Path) -> bool {
    let keychains_dir = account_dir.join("Library").join("Keychains");
    let Ok(meta) = fs::symlink_metadata(&keychains_dir) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return false;
    }
    keychains_dir.join("login.keychain-db").is_file()
}

#[cfg(not(target_os = "macos"))]
pub fn has_isolated_macos_keychain(_account_dir: &Path) -> bool {
    false
}

/// 账号目录是否仍通过软链复用 macOS 宿主登录钥匙串（且没有文件态 `oauth_creds.json`）。
/// 宿主登录钥匙串受登录密码保护，非交互 SSH 会话无法解锁读取（exit 36 /
/// `User interaction is not allowed`），需重新网页授权登录升级为独立钥匙串后才能用于 SSH 借用。
#[cfg(target_os = "macos")]
pub fn is_shared_macos_keychain(account_dir: &Path) -> bool {
    if account_dir
        .join(".gemini")
        .join("oauth_creds.json")
        .is_file()
    {
        return false;
    }
    let keychains_dir = account_dir.join("Library").join("Keychains");
    fs::symlink_metadata(&keychains_dir).is_ok_and(|meta| meta.file_type().is_symlink())
}

#[cfg(not(target_os = "macos"))]
pub fn is_shared_macos_keychain(_account_dir: &Path) -> bool {
    false
}

/// 检查 macOS 钥匙串在当前会话中是否允许非交互读取 `gemini/antigravity` 凭据。
/// stdout 重定向到 null，绝不读取或输出密钥明文；仅识别 `User interaction is not allowed`（exit 36）。
#[cfg(target_os = "macos")]
pub fn verify_macos_keychain_readable(account_dir: &Path) -> Result<(), String> {
    if account_dir
        .join(".gemini")
        .join("oauth_creds.json")
        .is_file()
    {
        return Ok(());
    }
    let Ok(output) = std::process::Command::new("/usr/bin/security")
        .args([
            "find-generic-password",
            "-s",
            KEYCHAIN_SERVICE,
            "-a",
            KEYCHAIN_ACCOUNT,
            "-w",
        ])
        .env("HOME", account_dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .output()
    else {
        return Ok(());
    };
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    if output.status.code() == Some(36)
        || stderr
            .to_ascii_lowercase()
            .contains("user interaction is not allowed")
    {
        return Err("User interaction is not allowed".to_string());
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
pub fn verify_macos_keychain_readable(_account_dir: &Path) -> Result<(), String> {
    Ok(())
}

/// `{"loggedIn","email","expiresAt","credential"}` for one HOME directory.
///
/// A login counts as usable when any of these holds:
/// * `oauth_creds.json` carries an access token (file-backed layouts);
/// * Windows DPAPI credential snapshot `.gemini/.win-cred.dpapi` is present;
/// * metadata `loginVerifiedAt` is set — written when the web OAuth child exits 0;
/// * on macOS, this account owns an isolated `login.keychain-db` containing the
///   `gemini/antigravity` item;
/// * on macOS (machine default or legacy symlinked account), the keychain under
///   `target_home` holds agy's item **and** this HOME has its own login marker
///   (`google_accounts.json` email or `acp-auth-state.json` method), so a
///   brand-new empty account never inherits the machine-wide keychain login.
///
/// Never echoes a token: only presence, the address and the expiry.
fn status_of(target_home: &Path, meta: Option<&Value>, is_account_dir: bool) -> Value {
    let gemini = target_home.join(".gemini");
    let creds = provider_store::read(&gemini.join("oauth_creds.json"))
        .ok()
        .flatten();
    let has_token = creds
        .as_ref()
        .and_then(|value| value.get("access_token"))
        .and_then(Value::as_str)
        .is_some_and(|token| !token.is_empty());
    let expires_at = creds
        .as_ref()
        .and_then(|value| value.get("expiry_date"))
        .and_then(Value::as_i64)
        .map_or(Value::Null, |at| json!(at));
    let file_email = provider_store::read(&gemini.join("google_accounts.json"))
        .ok()
        .flatten()
        .and_then(|value| {
            value
                .get("active")
                .and_then(Value::as_str)
                .filter(|mail| !mail.is_empty())
                .map(str::to_owned)
        });
    let meta_email = meta
        .and_then(|value| value.get("loginEmail"))
        .and_then(Value::as_str)
        .filter(|mail| !mail.is_empty())
        .map(str::to_owned);
    let email = file_email.or(meta_email);
    let verified = meta
        .and_then(|value| value.get("loginVerifiedAt"))
        .and_then(Value::as_i64)
        .is_some_and(|at| at > 0);
    // agy records the chosen OAuth method here during sign-in; its presence
    // plus a live keychain item means this HOME really signed in on this Mac.
    let auth_method =
        provider_store::read(&gemini.join("antigravity-cli/cache/acp-auth-state.json"))
            .ok()
            .flatten()
            .and_then(|value| {
                value
                    .get("methodId")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .is_some_and(|method| !method.is_empty());
    let has_win_snapshot = is_account_dir && win_cred::has_snapshot(target_home);
    let has_win_local = !is_account_dir
        && !has_token
        && (email.is_some() || auth_method)
        && win_cred::active_slot_present();
    let isolated_kc = is_account_dir && has_isolated_macos_keychain(target_home);
    let isolated_keychain = !has_token && isolated_kc && keychain_credential_present(target_home);
    let shared_keychain = !has_token
        && !isolated_kc
        && !verified
        && (email.is_some() || auth_method)
        && keychain_credential_present(target_home);
    let logged_in = has_token
        || has_win_snapshot
        || has_win_local
        || isolated_keychain
        || verified
        || shared_keychain;
    let credential = if has_token {
        Some("oauth_creds")
    } else if has_win_snapshot || has_win_local {
        Some("win_dpapi")
    } else if isolated_keychain {
        Some("isolated_keychain")
    } else if verified {
        Some("verified")
    } else if shared_keychain {
        Some("keychain")
    } else {
        None
    };
    json!({
        "loggedIn": logged_in,
        "email": email.map_or(Value::Null, |mail| json!(mail)),
        "expiresAt": expires_at,
        "credential": credential.map_or(Value::Null, |kind| json!(kind)),
    })
}

/// Login state of one stored account.
pub fn login_status(home: &Path, id: &str) -> Value {
    match account_home(home, id) {
        Some(dir) => {
            let meta = read_meta(home, id);
            status_of(&dir, meta.as_ref(), true)
        }
        None => json!({ "loggedIn": false, "email": Value::Null, "expiresAt": Value::Null }),
    }
}

/// The machine's own `~/.gemini` login — what agy uses with no account pinned.
pub fn local_status(home: &Path) -> Value {
    status_of(home, None, false)
}

/// Persist that the web OAuth child for `id` exited successfully, so a later
/// status read trusts the credential-backed login even without `oauth_creds.json`.
/// On Windows, also captures the newly written Credential Manager slot into
/// this account's DPAPI-encrypted snapshot.
pub fn mark_login_verified(home: &Path, id: &str, email: Option<&str>) -> Result<(), String> {
    let id = id.trim();
    let Some(path) = meta_file(home, id) else {
        return Err("invalid account id".to_owned());
    };
    let _ = win_cred::capture_current_slot(&account_root(home), id);
    let mut record = provider_store::read(&path)
        .ok()
        .flatten()
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    let obj = record.as_object_mut().ok_or("invalid account metadata")?;
    obj.insert("loginVerifiedAt".to_owned(), json!(now_ms().floor() as i64));
    if let Some(email) = email.map(str::trim).filter(|mail| !mail.is_empty()) {
        obj.insert("loginEmail".to_owned(), json!(email));
    }
    state_file::write_json_atomic(&path, &record).map_err(|err| err.to_string())?;
    // 当前账号重新登录/刷新后，宿主终端的登录副本也同步到最新凭据。
    if active_id(home).as_deref() == Some(id) {
        let _ = host_login::activate(home, Some(id));
    }
    Ok(())
}

/// Smart routing gives every agy account a line of its own, the way each
/// Claude and Codex account has one: `agy-native:agy:<accountId>`. The bare
/// `agy-native:agy` stays the lane's line and means "the account this session
/// is on"; only the routing pool hands out the per-account ids.
pub const ACCOUNT_LINE_PREFIX: &str = "agy-native:agy:";

/// The routing line of one agy account.
pub fn account_line_id(account_id: &str) -> String {
    format!("{ACCOUNT_LINE_PREFIX}{}", account_id.trim())
}

/// The account a provider id names, when it is an agy account's own line.
pub fn line_account(provider_id: &str) -> Option<&str> {
    provider_id
        .strip_prefix(ACCOUNT_LINE_PREFIX)
        .filter(|id| valid_account(id))
}

/// Every account, oldest first, with its login state and whether it is active.
pub fn list_accounts(home: &Path) -> Vec<Value> {
    let Ok(entries) = fs::read_dir(account_root(home)) else {
        return vec![];
    };
    let active = active_id(home);
    let mut accounts: Vec<Value> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let id = name.strip_suffix(META_SUFFIX)?;
            if !valid_account(id) {
                return None;
            }
            let meta = provider_store::read(&entry.path())
                .ok()
                .flatten()
                .unwrap_or_else(|| json!({}));
            let label = meta
                .get("label")
                .and_then(Value::as_str)
                .filter(|label| !label.is_empty())
                .unwrap_or(id);
            let egress_val = egress_from_meta(&meta)
                .map(|b| b.to_value())
                .unwrap_or(Value::Null);
            if let Some((_, remote)) = parse_remote_from_meta(id, &meta) {
                let remote_logged_in = meta
                    .get("remoteLoggedIn")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let remote_email = meta
                    .get("remoteEmail")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| json!(s))
                    .unwrap_or(Value::Null);
                return Some(json!({
                    "id": id,
                    "kind": KIND_REMOTE,
                    "label": label,
                    "email": remote_email,
                    "loggedIn": remote_logged_in,
                    "expiresAt": Value::Null,
                    "createdAt": meta.get("createdAt").cloned().unwrap_or(Value::Null),
                    "source": meta.get("source").cloned().unwrap_or_else(|| json!("remote")),
                    "active": active.as_deref() == Some(id),
                    "egressBinding": Value::Null,
                    "remote": remote.redacted_for_list(),
                }));
            }
            let status = login_status(home, id);
            Some(json!({
                "id": id,
                "kind": KIND_LOCAL,
                "label": label,
                "email": status.get("email").cloned().unwrap_or(Value::Null),
                "loggedIn": status["loggedIn"],
                "expiresAt": status.get("expiresAt").cloned().unwrap_or(Value::Null),
                "createdAt": meta.get("createdAt").cloned().unwrap_or(Value::Null),
                "source": meta.get("source").cloned().unwrap_or(Value::Null),
                "active": active.as_deref() == Some(id),
                "egressBinding": egress_val,
            }))
        })
        .collect();
    accounts.sort_by(|left, right| {
        let key = |value: &Value| value["createdAt"].as_f64().unwrap_or(0.0);
        key(left)
            .partial_cmp(&key(right))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    accounts
}

fn random_id() -> Result<String, String> {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).map_err(|_| "OS random source unavailable".to_owned())?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn clean_label(label: &str) -> String {
    let trimmed = label.trim();
    if trimmed.is_empty() {
        return DEFAULT_LABEL.to_owned();
    }
    trimmed.chars().take(MAX_LABEL).collect()
}

/// A fresh account home with no credentials yet — the user signs in through
/// the ordinary agy OAuth flow, which writes into `<id>.home/.gemini`.
pub fn create_account(home: &Path, label: &str, source: &str) -> Result<Value, String> {
    create_account_with_egress(home, label, source, None)
}

pub fn create_account_with_egress(
    home: &Path,
    label: &str,
    source: &str,
    raw_egress: Option<&Value>,
) -> Result<Value, String> {
    let egress = parse_egress_binding(raw_egress)?;
    let id = random_id()?;
    let dir = account_home(home, &id).ok_or("invalid account id")?;
    let meta = meta_file(home, &id).ok_or("invalid account id")?;
    fs::create_dir_all(&dir).map_err(|err| err.to_string())?;
    set_dir_mode(&dir);
    if let Err(err) = init_isolated_account_storage(&dir) {
        let _ = fs::remove_dir_all(&dir);
        return Err(err);
    }
    ensure_host_skills_link(home, &dir);
    let mut record = json!({
        "id": id,
        "label": clean_label(label),
        "createdAt": now_ms().floor() as i64,
        "source": source,
    });
    if let Some(binding) = egress {
        record["egressBinding"] = binding.to_value();
    }
    if let Err(err) = state_file::write_json_atomic(&meta, &record) {
        let _ = fs::remove_dir_all(&dir);
        return Err(err.to_string());
    }
    Ok(record)
}

/// 创建一个远端 VPS 承载的 `agy` 账号（无需在本地建 `.home` 目录，也无需本机登录 `agy`）。
///
/// 若 `raw_remote.isolateHome == true` 且未手填 `remoteHome`，自动分配
/// `.multicc-remote/agy-accounts/<id>` 作为该账号在 VPS 上的独立 `$HOME`，
/// 并把初始 `remoteLoggedIn` 置为 `false` 供网页 OAuth 授权登录。
/// 创建远端 Host / VPS `agy` 账号引用。
///
/// 标准 Host/Client 分离约定：出口 IP 由远端 Host（VPS 上的 MultiCC）账号自己绑定与解析，
/// Client 侧绝不持久化或覆盖远端账号的 `egressBinding`。
pub fn create_remote_account(
    home: &Path,
    label: &str,
    raw_remote: &Value,
) -> Result<Value, String> {
    let mut remote = parse_remote_target(raw_remote)?;
    let isolate_home = remote.host_account_id.is_none()
        && raw_remote
            .get("isolateHome")
            .and_then(Value::as_bool)
            .unwrap_or(false);
    let id = random_id()?;
    if isolate_home && remote.remote_home.is_none() {
        remote.remote_home = Some(format!(".multicc-remote/agy-accounts/{id}"));
    }
    // SSH 借用码带的是 Host 借出的私钥：落到本机 0600 文件，账号里只记路径。
    if let Some(private_key) = raw_remote.get("identityKey").and_then(Value::as_str) {
        if remote.is_relay() {
            return Err("借道分享码不接受 SSH 私钥".to_string());
        }
        let path = crate::ssh_share::store_identity_key(home, &id, private_key)?;
        remote.ssh_identity_file = Some(path.to_string_lossy().into_owned());
    }
    let meta = meta_file(home, &id).ok_or("invalid account id")?;
    let effective_label = if label.trim().is_empty() {
        if let Some(host_label) = remote
            .host_account_label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            clean_label(host_label)
        } else if remote.is_relay() {
            let host = remote
                .relay_base_url
                .as_deref()
                .and_then(|u| url::Url::parse(u).ok())
                .and_then(|u| u.host_str().map(str::to_owned))
                .unwrap_or_else(|| "远程共享".to_string());
            clean_label(&format!("反重力借道 ({host})"))
        } else {
            clean_label(&format!("{DEFAULT_REMOTE_LABEL} ({})", remote.ssh_target))
        }
    } else {
        clean_label(label)
    };
    let record = json!({
        "id": id,
        "kind": KIND_REMOTE,
        "label": effective_label,
        "createdAt": now_ms().floor() as i64,
        "source": if remote.is_relay() { "relay" } else { "remote" },
        "remoteLoggedIn": !isolate_home,
        "remoteEmail": Value::Null,
        "remote": remote,
    });
    state_file::write_json_atomic(&meta, &record).map_err(|err| err.to_string())?;
    let mut public_record = record;
    public_record["remote"] = remote.redacted_for_list();
    Ok(public_record)
}

/// 取出本地（Host）反重力账号的显示名称（确认存在且为本机账号，用于生成借道分享码）。
pub fn get_local_account_label(home: &Path, id: &str) -> Option<String> {
    let id = id.trim();
    if !valid_account(id) {
        return None;
    }
    let dir = account_home(home, id)?;
    if !dir.is_dir() {
        return None;
    }
    let meta = read_meta(home, id)?;
    if meta.get("kind").and_then(Value::as_str) == Some(KIND_REMOTE) {
        return None;
    }
    let label = meta
        .get("label")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(id);
    Some(label.to_string())
}

/// 为通过分享码导入的 `agy` 远程借道账号重新编码原始 `mcrelay1.…` 分享码（用于「复制原始导入信息」）。
pub fn get_relay_import_code(home: &Path, id: &str) -> Result<(String, String), String> {
    let (label, remote) =
        get_remote_account(home, id).ok_or_else(|| "未找到对应的远程借道反重力账号".to_string())?;
    if !remote.is_relay() {
        return Err("这不是通过分享码导入的反重力借道账号".to_string());
    }
    let base_url = remote
        .relay_base_url
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "缺少借道地址".to_string())?;
    let token = remote
        .relay_auth_token
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "缺少借道安全凭据".to_string())?;
    let share_id = remote.relay_share_id.as_deref().unwrap_or("");
    let code = crate::provider_registry::encode_relay_share_code(
        &label,
        "agy",
        base_url,
        &[],
        share_id,
        token,
        "cli",
    );
    Ok((code, base_url.to_string()))
}

/// 更新本机（Host）反重力账号绑定的专用出口身份；传入 `None`/`null` 清除绑定。
/// 远端引用账号拒绝在 Client 侧修改出口，保证出口归属严格在 Host 侧。
pub fn update_account_egress(
    home: &Path,
    id: &str,
    raw_egress: Option<&Value>,
) -> Result<Value, String> {
    let id = id.trim();
    if !valid_account(id) {
        return Err("invalid account id".to_owned());
    }
    let egress = parse_egress_binding(raw_egress)?;
    let meta_path = meta_file(home, id).ok_or("invalid account id")?;
    let mut existing = provider_store::read(&meta_path)
        .map_err(|err| err.to_string())?
        .ok_or_else(|| "unknown account".to_owned())?;
    if existing.get("kind").and_then(Value::as_str) == Some(KIND_REMOTE) {
        return Err(
            "远程 Host 账号的出口 IP 由远端 Host（VPS 的 MultiCC）管理，请在 Host 端修改"
                .to_owned(),
        );
    }
    if let Some(obj) = existing.as_object_mut() {
        match egress {
            Some(binding) => {
                obj.insert("egressBinding".to_string(), binding.to_value());
            }
            None => {
                obj.remove("egressBinding");
            }
        }
    }
    state_file::write_json_atomic(&meta_path, &existing).map_err(|err| err.to_string())?;
    Ok(existing)
}

/// 更新远端 VPS 账号的登录状态与 Google 邮箱（网页 OAuth 授权完成后落盘）。
pub fn set_remote_login_meta(
    home: &Path,
    id: &str,
    logged_in: bool,
    email: Option<&str>,
) -> Result<(), String> {
    let id = id.trim();
    if !valid_account(id) {
        return Err("invalid account id".to_owned());
    }
    let meta_path = meta_file(home, id).ok_or("invalid account id")?;
    let mut existing = provider_store::read(&meta_path)
        .map_err(|err| err.to_string())?
        .ok_or_else(|| "unknown account".to_owned())?;
    if existing.get("kind").and_then(Value::as_str) != Some(KIND_REMOTE) {
        return Err("仅支持更新远端 VPS 反重力账号的登录状态".to_owned());
    }
    if let Some(obj) = existing.as_object_mut() {
        obj.insert("remoteLoggedIn".to_string(), json!(logged_in));
        if let Some(mail) = email.map(str::trim).filter(|s| !s.is_empty()) {
            obj.insert("remoteEmail".to_string(), json!(mail));
        }
    }
    state_file::write_json_atomic(&meta_path, &existing).map_err(|err| err.to_string())
}

/// 更新已有远端 VPS `agy` 账号的配置与显示名称。
pub fn update_remote_account(
    home: &Path,
    id: &str,
    label: Option<&str>,
    raw_remote: &Value,
) -> Result<Value, String> {
    let id = id.trim();
    if !valid_account(id) {
        return Err("invalid account id".to_owned());
    }
    let meta_path = meta_file(home, id).ok_or("invalid account id")?;
    let existing = provider_store::read(&meta_path)
        .map_err(|err| err.to_string())?
        .ok_or_else(|| "unknown account".to_owned())?;
    if existing.get("kind").and_then(Value::as_str) != Some(KIND_REMOTE) {
        return Err("仅支持更新远端 VPS 类型的反重力账号".to_owned());
    }
    let remote = parse_remote_target(raw_remote)?;
    let effective_label = match label.map(str::trim).filter(|s| !s.is_empty()) {
        Some(next) => clean_label(next),
        None => existing
            .get("label")
            .and_then(Value::as_str)
            .map(clean_label)
            .unwrap_or_else(|| clean_label(&remote.ssh_target)),
    };
    let record = json!({
        "id": id,
        "kind": KIND_REMOTE,
        "label": effective_label,
        "createdAt": existing.get("createdAt").cloned().unwrap_or_else(|| json!(now_ms().floor() as i64)),
        "source": "remote",
        "remote": remote,
    });
    state_file::write_json_atomic(&meta_path, &record).map_err(|err| err.to_string())?;
    Ok(record)
}

/// Copy this machine's signed-in `~/.gemini` into a new account home, so a
/// working login can be kept and switched back to later.
pub fn import_account(home: &Path, label: &str) -> Result<Value, String> {
    import_account_with_source(home, label, "import")
}

/// Same as [`import_account`], but records why the copy exists:
/// `share-local`（分享本机账号时自动建，撤销最后一条分享后可提示删除）或
/// `import-local`（用户主动“使用本机已登录的 agy”）。
pub fn import_account_with_source(
    home: &Path,
    label: &str,
    source_kind: &str,
) -> Result<Value, String> {
    // Only the three known origins; anything else degrades to the neutral one so
    // a request cannot stamp arbitrary labels into the share-cleanup logic.
    let source_kind = match source_kind {
        "share-local" | "import-local" => source_kind,
        _ => "import",
    };
    let source = home.join(".gemini");
    // 真实登录位置可能是 macOS 钥匙串 / Windows Credential Manager（无 oauth_creds.json），
    // 所以用与列表一致的判活结果做前置检查，而不是只看文件。
    let local = local_status(home);
    let local_logged_in = local
        .get("loggedIn")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let has_oauth_file = source.join("oauth_creds.json").is_file();
    if !local_logged_in && !has_oauth_file {
        return Err("本机尚未登录 agy，请先完成登录再导入".to_owned());
    }
    let record = create_account(home, label, source_kind)?;
    let id = record["id"]
        .as_str()
        .ok_or("invalid account id")?
        .to_owned();
    let account_dir = account_home(home, &id).ok_or("invalid account id")?;
    let target = account_dir.join(".gemini");
    let result = (|| {
        for name in IMPORT_FILES {
            copy_file(&source.join(name), &target.join(name))?;
        }
        for (dir, files) in IMPORT_SUBDIRS {
            for name in *files {
                copy_file(&source.join(dir).join(name), &target.join(dir).join(name))?;
            }
        }
        // 本机登录若仅存在 macOS 宿主钥匙串（无 oauth_creds.json），该导入副本通过
        // 软链复用宿主钥匙串以避免首次导入弹出系统密码授权框；新建账号或对该账号重新
        // 网页授权登录时都会切换为独立隔离的 login.keychain-db。
        let mut shared_keychain = false;
        if !has_oauth_file && local.get("credential").and_then(Value::as_str) == Some("keychain") {
            replace_with_macos_keychain_symlink(home, &account_dir)?;
            shared_keychain = true;
        }
        // Windows 上把当前宿主 Credential Manager 槽位立刻用 DPAPI 备份到该账号。
        if !has_oauth_file {
            let _ = win_cred::capture_current_slot(&account_root(home), &id);
        }
        // The label defaults to the imported account's own Google address so
        // the list is readable without opening anything; persist it so the
        // stored metadata and the answer agree.
        let status = login_status(home, &id);
        let email = status
            .get("email")
            .and_then(Value::as_str)
            .filter(|mail| !mail.is_empty())
            .or_else(|| {
                local
                    .get("email")
                    .and_then(Value::as_str)
                    .filter(|mail| !mail.is_empty())
            })
            .unwrap_or("");
        let resolved_label = if label.trim().is_empty() && !email.is_empty() {
            clean_label(email)
        } else {
            record["label"].as_str().unwrap_or(DEFAULT_LABEL).to_owned()
        };
        let mut updated = json!({
            "id": id,
            "label": resolved_label,
            "createdAt": record["createdAt"].clone(),
            "source": source_kind,
        });
        if shared_keychain || !has_oauth_file {
            updated["loginVerifiedAt"] = json!(now_ms().floor() as i64);
            if !email.is_empty() {
                updated["loginEmail"] = json!(email);
            }
        }
        if shared_keychain {
            updated["sharedKeychain"] = json!(true);
        }
        state_file::write_json_atomic(&meta_file(home, &id).ok_or("invalid account id")?, &updated)
            .map_err(|err| err.to_string())?;
        Ok::<Value, String>(updated)
    })();
    // A half-copied home would look like a usable account, so roll it back.
    if result.is_err() {
        let _ = fs::remove_dir_all(&account_dir);
        if let Some(meta) = meta_file(home, &id) {
            let _ = fs::remove_file(meta);
        }
    }
    result
}

/// 为新建的本地隔离账号准备三端存储环境：
/// - macOS：在 `<id>.home/Library/Keychains/login.keychain-db` 创建独立钥匙串
///   （空密码、`no-timeout`、`0600` 权限、已解锁），每个账号完全隔离且互不覆盖；
/// - Linux：创建 `.config` / `.local/share` / `.cache`（`0700`）；
/// - Windows：创建 `AppData\Roaming` / `AppData\Local`。
fn init_isolated_account_storage(account_dir: &Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        ensure_isolated_macos_keychain(account_dir)?;
    }
    #[cfg(target_os = "linux")]
    {
        ensure_linux_xdg_dirs(account_dir)?;
    }
    #[cfg(target_os = "windows")]
    {
        ensure_windows_appdata_dirs(account_dir)?;
    }
    let _ = account_dir;
    Ok(())
}

/// 每次解析/启动本地隔离账号前幂等确保三端存储就绪：
/// - macOS：若是存量软链账号保持兼容；若已有独立 `login.keychain-db` 则幂等解锁
///   （防重启后锁定）；若缺失则补建独立钥匙串；
/// - Linux：确保 XDG 目录存在；
/// - Windows：确保 AppData 目录存在并切换 Credential Manager 槽位到该账号。
fn prepare_account_storage(home: &Path, id: &str, account_dir: &Path) {
    ensure_host_skills_link(home, account_dir);
    #[cfg(target_os = "macos")]
    {
        let _ = home;
        let dst = account_dir.join("Library").join("Keychains");
        if fs::symlink_metadata(&dst).is_ok_and(|meta| meta.file_type().is_symlink()) {
            return;
        }
        let _ = ensure_isolated_macos_keychain(account_dir);
    }
    #[cfg(target_os = "linux")]
    {
        let _ = (home, id);
        let _ = ensure_linux_xdg_dirs(account_dir);
    }
    #[cfg(target_os = "windows")]
    {
        let _ = ensure_windows_appdata_dirs(account_dir);
        let _ = win_cred::activate_slot(&account_root(home), Some(id));
    }
    let _ = (home, id, account_dir);
}

/// 让隔离的 agy 账号 HOME 能直接看到宿主的 `~/.agents/skills`：
/// `agy` 会原生扫描 `$HOME/.agents/skills/<name>/SKILL.md`，因此在隔离目录内建立
/// `<id>.home/.agents/skills -> <host_home>/.agents/skills` 的软链（Windows 下用
/// 目录符号链接 / junction 兜底）。若宿主尚无该目录则跳过，下次 `resolve_account` /
/// `prepare_account_storage` 会幂等补齐；删除账号时只摘除软链本身，绝不触碰宿主技能目录。
fn ensure_host_skills_link(home: &Path, account_dir: &Path) {
    let src = home.join(".agents").join("skills");
    if !src.is_dir() {
        return;
    }
    let dst_parent = account_dir.join(".agents");
    if fs::create_dir_all(&dst_parent).is_err() {
        return;
    }
    set_dir_mode(&dst_parent);
    let dst = dst_parent.join("skills");
    if let Ok(meta) = fs::symlink_metadata(&dst) {
        if meta.file_type().is_symlink() {
            if fs::read_link(&dst).ok().as_deref() == Some(src.as_path()) {
                return;
            }
            let _ = remove_symlink_only(&dst);
        } else {
            // 用户自己在该隔离目录建了真实 skills 目录时不覆盖。
            return;
        }
    }
    #[cfg(unix)]
    {
        let _ = std::os::unix::fs::symlink(&src, &dst);
    }
    #[cfg(windows)]
    {
        // Use a native NTFS junction (no Developer Mode required, no cmd.exe console flash).
        let target = fs::canonicalize(&src).unwrap_or_else(|_| src.clone());
        if crate::codex_homes::junction::create(&target, &dst).is_err() {
            let _ = std::os::windows::fs::symlink_dir(&src, &dst);
        }
    }
}

fn remove_symlink_only(path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        if fs::remove_dir(path).is_ok() {
            return Ok(());
        }
    }
    fs::remove_file(path)
}

/// 在对本机账号发起网页 OAuth 登录前准备彻底隔离的凭据存储：
/// - macOS：若该账号仍是历史软链，摘除软链并升级为独立 `login.keychain-db`，
///   确保新一次授权只写入本账号钥匙串、绝不覆盖宿主或其他账号；
/// - Linux：确保独立 XDG 目录存在；
/// - Windows：先回存旧 owner 凭据并清空 Credential Manager 槽位。
pub fn prepare_isolated_login_storage(home: &Path, id: &str) -> Result<PathBuf, String> {
    let id = id.trim();
    if !valid_account(id) {
        return Err("invalid account id".to_owned());
    }
    let dir = account_home(home, id).ok_or("invalid account id")?;
    fs::create_dir_all(&dir).map_err(|err| err.to_string())?;
    set_dir_mode(&dir);
    #[cfg(target_os = "macos")]
    {
        let dst = dir.join("Library").join("Keychains");
        if fs::symlink_metadata(&dst).is_ok_and(|meta| meta.file_type().is_symlink()) {
            fs::remove_file(&dst).map_err(|err| err.to_string())?;
        }
        ensure_isolated_macos_keychain(&dir)?;
        // 若曾标记为 sharedKeychain，升级后清除该标记。
        if let Some(meta_path) = meta_file(home, id) {
            if let Some(mut record) = provider_store::read(&meta_path)
                .ok()
                .flatten()
                .filter(Value::is_object)
            {
                if let Some(obj) = record.as_object_mut() {
                    if obj.remove("sharedKeychain").is_some() {
                        let _ = state_file::write_json_atomic(&meta_path, &record);
                    }
                }
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        ensure_linux_xdg_dirs(&dir)?;
    }
    #[cfg(target_os = "windows")]
    {
        ensure_windows_appdata_dirs(&dir)?;
        win_cred::prepare_clean_login_slot(&account_root(home), id)?;
    }
    Ok(dir)
}

#[cfg(target_os = "macos")]
fn ensure_isolated_macos_keychain(account_dir: &Path) -> Result<(), String> {
    let keychains_dir = account_dir.join("Library").join("Keychains");
    fs::create_dir_all(&keychains_dir).map_err(|err| err.to_string())?;
    set_dir_mode(&account_dir.join("Library"));
    set_dir_mode(&keychains_dir);
    let kc = keychains_dir.join("login.keychain-db");
    if !kc.is_file() {
        let create = std::process::Command::new("/usr/bin/security")
            .args(["create-keychain", "-p", ""])
            .arg(&kc)
            .env("HOME", account_dir)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .output()
            .map_err(|err| format!("创建隔离钥匙串失败: {err}"))?;
        if !create.status.success() && !kc.is_file() {
            let msg = String::from_utf8_lossy(&create.stderr);
            return Err(format!("创建隔离钥匙串失败: {}", msg.trim()));
        }
        let _ = std::process::Command::new("/usr/bin/security")
            .arg("set-keychain-settings")
            .arg(&kc)
            .env("HOME", account_dir)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&kc, fs::Permissions::from_mode(state_file::FILE_MODE));
        }
    }
    let _ = std::process::Command::new("/usr/bin/security")
        .args(["unlock-keychain", "-p", ""])
        .arg(&kc)
        .env("HOME", account_dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    Ok(())
}

/// 仅用于导入本机钥匙串登录：将副本的 `Library/Keychains` 替换为指向宿主钥匙串的软链。
/// 删除账号时 `remove_dir_all` 只删软链本身，不触碰真实 Keychains 内容。
#[cfg(target_os = "macos")]
fn replace_with_macos_keychain_symlink(home: &Path, account_dir: &Path) -> Result<(), String> {
    let src = home.join("Library").join("Keychains");
    if !src.exists() {
        return Ok(());
    }
    let dst_lib = account_dir.join("Library");
    fs::create_dir_all(&dst_lib).map_err(|err| err.to_string())?;
    set_dir_mode(&dst_lib);
    let dst = dst_lib.join("Keychains");
    if let Ok(meta) = fs::symlink_metadata(&dst) {
        if meta.file_type().is_symlink() || meta.is_file() {
            let _ = fs::remove_file(&dst);
        } else if meta.is_dir() {
            let _ = fs::remove_dir_all(&dst);
        }
    }
    std::os::unix::fs::symlink(&src, &dst).map_err(|err| err.to_string())
}

#[cfg(not(target_os = "macos"))]
fn replace_with_macos_keychain_symlink(_home: &Path, _account_dir: &Path) -> Result<(), String> {
    Ok(())
}

#[cfg(target_os = "linux")]
fn ensure_linux_xdg_dirs(account_dir: &Path) -> Result<(), String> {
    for rel in [".config", ".local/share", ".cache"] {
        let dir = account_dir.join(rel);
        fs::create_dir_all(&dir).map_err(|err| err.to_string())?;
        set_dir_mode(&dir);
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn ensure_windows_appdata_dirs(account_dir: &Path) -> Result<(), String> {
    for rel in ["AppData\\Roaming", "AppData\\Local"] {
        fs::create_dir_all(account_dir.join(rel)).map_err(|err| err.to_string())?;
    }
    Ok(())
}

pub fn delete_account(home: &Path, id: &str) -> Result<(), String> {
    if !valid_account(id) {
        return Err("invalid account id".to_owned());
    }
    let dir = account_home(home, id).ok_or("invalid account id")?;
    let meta = meta_file(home, id).ok_or("invalid account id")?;
    if !meta.is_file() && !dir.is_dir() {
        return Err("unknown account".to_owned());
    }
    if active_id(home).as_deref() == Some(id) {
        // 先恢复宿主原有 agy 登录，避免终端停在已删除账号的凭据上。
        host_login::activate(home, None)?;
        let _ = win_cred::activate_slot(&account_root(home), None);
    }
    win_cred::release_deleted_owner(&account_root(home), id);
    if dir.is_dir() {
        // 先显式摘除指向宿主 `~/.agents/skills` 的软链/联接，再删除目录，双保险不触碰宿主技能。
        let skills_link = dir.join(".agents").join("skills");
        if fs::symlink_metadata(&skills_link).is_ok_and(|m| m.file_type().is_symlink()) {
            let _ = remove_symlink_only(&skills_link);
        }
        fs::remove_dir_all(&dir).map_err(|err| err.to_string())?;
    }
    remove_if_present(&meta)?;
    if active_id(home).as_deref() == Some(id) {
        remove_if_present(&active_file(home))?;
    }
    Ok(())
}

/// Resolve the home directory used to locate `~/.multicc/official-accounts/agy`.
/// Honors `MULTICC_AGY_ACCOUNTS_HOME` before falling back to `fallback`.
pub fn effective_home(fallback: &Path) -> PathBuf {
    std::env::var_os("MULTICC_AGY_ACCOUNTS_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| fallback.to_path_buf())
}

fn read_google_active_email(target_home: &Path) -> Option<String> {
    provider_store::read(&target_home.join(".gemini").join("google_accounts.json"))
        .ok()
        .flatten()
        .and_then(|value| {
            value
                .get("active")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|mail| !mail.is_empty())
                .map(str::to_owned)
        })
}

fn short_account_fallback(id: &str) -> String {
    let prefix: String = id.chars().take(6).collect();
    format!("账号 {prefix}")
}

/// Lightweight read-only index of Antigravity account display names.
///
/// Built solely from JSON files on disk (never spawns `security` or CLI tools),
/// making it safe for hot snapshot endpoints such as `GET /api/air`.
#[derive(Debug, Clone, Default)]
pub struct AgyAccountNameIndex {
    accounts: std::collections::HashMap<String, String>,
    active_id: Option<String>,
    local_email: Option<String>,
}

impl AgyAccountNameIndex {
    pub fn load(home: &Path) -> Self {
        let active_id = active_id(home);
        let local_email = read_google_active_email(home);
        let mut accounts = std::collections::HashMap::new();
        if let Ok(entries) = fs::read_dir(account_root(home)) {
            for entry in entries.flatten() {
                if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
                    continue;
                }
                let Ok(name) = entry.file_name().into_string() else {
                    continue;
                };
                let Some(id) = name.strip_suffix(META_SUFFIX) else {
                    continue;
                };
                if !valid_account(id) {
                    continue;
                }
                let meta = provider_store::read(&entry.path())
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| json!({}));
                let label = meta
                    .get("label")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty() && *value != id)
                    .map(str::to_owned);
                let email = meta
                    .get("remoteEmail")
                    .or_else(|| meta.get("loginEmail"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned)
                    .or_else(|| {
                        account_home(home, id).and_then(|dir| read_google_active_email(&dir))
                    });
                let display = label
                    .or(email)
                    .unwrap_or_else(|| short_account_fallback(id));
                accounts.insert(id.to_owned(), display);
            }
        }
        Self {
            accounts,
            active_id,
            local_email,
        }
    }

    /// Resolve the pill display name for an `agy` session:
    /// - Explicit `account_id`: matched account name, or `"账号 <6-char>"` fallback.
    /// - Unpinned (`None` / empty): global active account name → machine `~/.gemini`
    ///   email → `"本机默认"` when multiple accounts exist → `None` otherwise.
    pub fn resolve(&self, account_id: Option<&str>) -> Option<String> {
        let pinned = account_id.map(str::trim).filter(|id| !id.is_empty());
        if let Some(id) = pinned {
            return Some(
                self.accounts
                    .get(id)
                    .cloned()
                    .unwrap_or_else(|| short_account_fallback(id)),
            );
        }
        if let Some(active) = self.active_id.as_deref() {
            if let Some(name) = self.accounts.get(active) {
                return Some(name.clone());
            }
        }
        if let Some(email) = self.local_email.as_ref() {
            return Some(email.clone());
        }
        if !self.accounts.is_empty() {
            return Some("本机默认".to_owned());
        }
        None
    }
}

/// Paths whose mtime/size changes invalidate cached [`AgyAccountNameIndex`] views.
pub fn metadata_watch_paths(home: &Path) -> Vec<PathBuf> {
    let root = account_root(home);
    let mut paths = vec![
        root.clone(),
        active_file(home),
        home.join(".gemini").join("google_accounts.json"),
    ];
    if let Ok(entries) = fs::read_dir(&root) {
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
                continue;
            }
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            let Some(id) = name.strip_suffix(META_SUFFIX) else {
                continue;
            };
            if !valid_account(id) {
                continue;
            }
            paths.push(entry.path());
            if let Some(dir) = account_home(home, id) {
                paths.push(dir.join(".gemini").join("google_accounts.json"));
            }
        }
    }
    paths.sort();
    paths
}

fn copy_file(from: &Path, to: &Path) -> Result<(), String> {
    match fs::read(from) {
        Ok(bytes) => {
            state_file::write_bytes_atomic(to, &bytes, state_file::FILE_MODE, state_file::DIR_MODE)
                .map_err(|err| err.to_string())
        }
        // An optional file that is absent here is simply not part of the account.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.to_string()),
    }
}

fn remove_if_present(file: &Path) -> Result<(), String> {
    match fs::remove_file(file) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.to_string()),
    }
}

fn set_dir_mode(dir: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(state_file::DIR_MODE));
    }
    #[cfg(not(unix))]
    let _ = dir;
}

#[cfg(test)]
mod tests;
