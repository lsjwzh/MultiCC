//! CLI-agnostic 本地真机执行服务（Host Exec Loopback Server）与 Rust 原生 stdio MCP 桥接。
//!
//! 任何远端/容器承载的编码 Agent（首期 `agy`，后续可扩展到 Claude Code / Codex / Gemini）
//! 均可通过 SSH 反向端口转发回连到本机临时启动的 `127.0.0.1:<ephemeral>` HTTP 服务，
//! 凭单回合 256-bit 随机 Bearer Token 在受工作区路径越狱保护的范围内执行真机命令与文件操作。

use std::future::Future;
use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::Mutex;

use base64::engine::general_purpose::{STANDARD as BASE64, URL_SAFE_NO_PAD};
use base64::Engine;
use multicc_core::exact_secret::{normalize_secrets, redact_fragments, Secrets};
use multicc_core::host_exec::{
    apply_fs_edit, clamp_timeout_ms, lexical_normalize, map_remote_to_local_cwd,
    map_remote_to_local_path, truncate_utf8_bytes, verify_bearer_token, HostExecRequest,
    HostExecResponse, HostFsEditRequest, HostFsListRequest, HostFsReadRequest, HostFsWriteRequest,
    HostViewImageRequest, MAX_OUTPUT_BYTES,
};
use multicc_core::js::JsString;
use multicc_core::vault_store::{valid_name, EXCLUDED};

use crate::cli_relay_attachments::{image_media_type_for_path, MAX_RELAY_IMAGE_BYTES};
use crate::cli_relay_skills::{client_home_dir, default_readonly_skill_roots};

pub type AsyncHook =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> + Send + Sync>;

/// A locally supplied snapshot; never accept this from the remote request.
#[derive(Default)]
pub struct HostExecSecrets {
    pub allowed: Vec<(String, String)>,
    pub denied: Vec<String>,
}

pub type SecretEnvHook = Arc<
    dyn Fn() -> Pin<Box<dyn Future<Output = Result<HostExecSecrets, String>> + Send>> + Send + Sync,
>;

pub struct HostExecRouter {
    pub base_url: String,
    pub capability: String,
}

pub struct HostExecServerConfig {
    pub local_root: PathBuf,
    pub remote_root: String,
    pub file_mode: String,
    pub token: String,
    pub data_root: Option<PathBuf>,
    pub before_exec: Option<AsyncHook>,
    pub after_exec: Option<AsyncHook>,
    pub secrets: Option<SecretEnvHook>,
    pub router: Option<HostExecRouter>,
}

struct ServerState {
    local_root: PathBuf,
    canonical_root: Option<PathBuf>,
    canonical_temp_dir: Option<PathBuf>,
    /// MultiCC 纳管目录（当前 worktree 对应的主仓库根目录 + `directories.json` 登记目录），
    /// 在服务启动时快照。允许跨纳管目录读/写/执行命令，写操作会排除其他会话的兄弟 worktree。
    managed_roots: Vec<PathBuf>,
    /// 只读技能根目录，在服务启动时（每回合一次）快照。
    readonly_roots: Vec<PathBuf>,
    remote_root: String,
    file_mode: String,
    token: String,
    before_exec: Option<AsyncHook>,
    after_exec: Option<AsyncHook>,
    secrets: Option<SecretEnvHook>,
    router: Option<HostExecRouter>,
    exec_lock: Mutex<()>,
}

/// 生成 256-bit 随机十六进制 Bearer Token（每回合一次性使用）。
pub fn generate_token() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| "系统随机源不可用".to_string())?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn unauthorized_response(headers: &HeaderMap, expected: &str) -> Option<Response> {
    let auth = headers.get("authorization").and_then(|v| v.to_str().ok());
    if verify_bearer_token(auth, expected) {
        None
    } else {
        Some(
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "ok": false, "error": "unauthorized" })),
            )
                .into_response(),
        )
    }
}

/// 拒绝将文件系统根目录、`$HOME` 或 `$HOME` 的祖先目录作为宽泛纳管根，
/// 防止错误配置把整台机器放开。
fn is_unsafe_broad_root(canon: &Path, canonical_home: Option<&Path>) -> bool {
    if canon.parent().is_none() {
        return true;
    }
    if let Some(home) = canonical_home {
        if home.starts_with(canon) {
            return true;
        }
    }
    false
}

fn push_managed_root(roots: &mut Vec<PathBuf>, candidate: &Path, canonical_home: Option<&Path>) {
    let Ok(canon) = std::fs::canonicalize(candidate) else {
        return;
    };
    if !canon.is_dir() || is_unsafe_broad_root(&canon, canonical_home) {
        return;
    }
    if !roots.contains(&canon) {
        roots.push(canon);
    }
}

/// 当 `local_root` 位于 git worktree（或 `<main_repo>/.multicc-worktrees/<task>`）内时，
/// 自动探测其对应的主仓库根目录。
fn detect_worktree_main_repo(
    local_root: &Path,
    canonical_home: Option<&Path>,
) -> Option<PathBuf> {
    let canon = std::fs::canonicalize(local_root).ok()?;

    // 1. 标准 git worktree：向上查找 `.git` 文件并解析 `gitdir:` + `commondir`。
    for ancestor in canon.ancestors() {
        let dot_git = ancestor.join(".git");
        if dot_git.is_file() {
            if let Ok(raw) = std::fs::read_to_string(&dot_git) {
                if let Some(gitdir_raw) = raw
                    .lines()
                    .find_map(|line| line.trim().strip_prefix("gitdir:"))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let gitdir_path = if Path::new(gitdir_raw).is_absolute() {
                        PathBuf::from(gitdir_raw)
                    } else {
                        ancestor.join(gitdir_raw)
                    };
                    if let Ok(canon_gitdir) = std::fs::canonicalize(&gitdir_path) {
                        let common_git = std::fs::read_to_string(canon_gitdir.join("commondir"))
                            .ok()
                            .and_then(|rel| {
                                let trimmed = rel.trim();
                                (!trimmed.is_empty()).then(|| {
                                    let p = if Path::new(trimmed).is_absolute() {
                                        PathBuf::from(trimmed)
                                    } else {
                                        canon_gitdir.join(trimmed)
                                    };
                                    std::fs::canonicalize(p).ok()
                                })
                            })
                            .flatten()
                            .or_else(|| {
                                let parent = canon_gitdir.parent()?;
                                if parent.file_name().and_then(|s| s.to_str()) == Some("worktrees")
                                {
                                    parent.parent().map(Path::to_path_buf)
                                } else {
                                    None
                                }
                            });
                        if let Some(common_git) = common_git {
                            if common_git.file_name().and_then(|s| s.to_str()) == Some(".git") {
                                if let Some(main_repo) = common_git
                                    .parent()
                                    .and_then(|p| std::fs::canonicalize(p).ok())
                                {
                                    if main_repo.is_dir()
                                        && !is_unsafe_broad_root(&main_repo, canonical_home)
                                    {
                                        return Some(main_repo);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            break;
        }
        if dot_git.is_dir() {
            break;
        }
    }

    // 2. MultiCC `.multicc-worktrees/<task>` 目录约定兜底（要求主仓含 `.git`）。
    for ancestor in canon.ancestors() {
        if ancestor.file_name().and_then(|s| s.to_str()) == Some(".multicc-worktrees") {
            if let Some(main_repo) = ancestor
                .parent()
                .and_then(|p| std::fs::canonicalize(p).ok())
            {
                if main_repo.is_dir()
                    && !is_unsafe_broad_root(&main_repo, canonical_home)
                    && main_repo.join(".git").exists()
                {
                    return Some(main_repo);
                }
            }
            break;
        }
    }

    None
}

/// 收集当前会话可访问的 MultiCC 纳管根目录快照：
/// 1. 当前 worktree 对应的主仓库根目录；
/// 2. `MULTICC_HOST_EXEC_MANAGED_DIRS` 显式追加的目录；
/// 3. `<data_root>/directories.json` 中登记的全部 MultiCC 纳管目录。
fn load_managed_roots(local_root: &Path, data_root: Option<&Path>) -> Vec<PathBuf> {
    let canonical_home = client_home_dir().and_then(|h| std::fs::canonicalize(h).ok());
    let mut roots = Vec::new();

    if let Some(main_repo) = detect_worktree_main_repo(local_root, canonical_home.as_deref()) {
        push_managed_root(&mut roots, &main_repo, canonical_home.as_deref());
    }

    if let Ok(extra) = std::env::var("MULTICC_HOST_EXEC_MANAGED_DIRS") {
        let sep = if cfg!(windows) { ';' } else { ':' };
        for part in extra.split(sep) {
            let trimmed = part.trim();
            if !trimmed.is_empty() {
                let expanded = expand_tilde_path(trimmed);
                push_managed_root(&mut roots, Path::new(&expanded), canonical_home.as_deref());
            }
        }
    }

    let effective_data_root = data_root.map(Path::to_path_buf).or_else(|| {
        std::env::var_os("MULTICC_DATA_ROOT")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    });
    if let Some(root) = effective_data_root {
        let registry = root.join("directories.json");
        if let Ok(raw) = std::fs::read_to_string(&registry) {
            if let Ok(Value::Array(items)) = serde_json::from_str::<Value>(&raw) {
                for item in items {
                    if let Some(path) = item
                        .get("path")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        let expanded = expand_tilde_path(path);
                        push_managed_root(
                            &mut roots,
                            Path::new(&expanded),
                            canonical_home.as_deref(),
                        );
                    }
                }
            }
        }
    }

    roots
}

/// 递归解析目标路径（即使末级文件尚未创建，也会对最近已存在祖先及悬空符号链接做真实路径解析），
/// 确保符号链接无法指向允许目录之外。
fn canonicalize_nearest_existing(target: &Path, depth: u8) -> Result<PathBuf, String> {
    if depth > 16 {
        return Err(format!("路径越界：符号链接嵌套过深 ({})", target.display()));
    }
    let clean = lexical_normalize(target);
    let mut cursor = clean.clone();
    let mut tail = Vec::new();
    loop {
        match std::fs::symlink_metadata(&cursor) {
            Ok(meta) => match std::fs::canonicalize(&cursor) {
                Ok(mut resolved) => {
                    for part in tail.into_iter().rev() {
                        resolved.push(part);
                    }
                    return Ok(resolved);
                }
                Err(_) if meta.file_type().is_symlink() => {
                    let link_target = std::fs::read_link(&cursor)
                        .map_err(|err| format!("无法校验符号链接目标: {err}"))?;
                    let mut next = if link_target.is_absolute() {
                        link_target
                    } else {
                        cursor
                            .parent()
                            .unwrap_or_else(|| Path::new("/"))
                            .join(link_target)
                    };
                    for part in tail.into_iter().rev() {
                        next.push(part);
                    }
                    return canonicalize_nearest_existing(&next, depth + 1);
                }
                Err(err) => {
                    return Err(format!("无法校验目标路径: {err}"));
                }
            },
            Err(_) => {
                if let Some(name) = cursor.file_name() {
                    tail.push(name.to_os_string());
                }
                if !cursor.pop() {
                    return Ok(clean);
                }
            }
        }
    }
}

fn is_in_workspace_or_managed(canonical: &Path, state: &ServerState) -> bool {
    if let Some(root) = state.canonical_root.as_deref() {
        if canonical.starts_with(root) {
            return true;
        }
    }
    state
        .managed_roots
        .iter()
        .any(|allowed| canonical.starts_with(allowed))
}

/// 判断规范化路径是否落在其他会话的 `.multicc-worktrees` 目录中（当前会话自己的 worktree 除外）。
/// 用于对写操作（`host_write_file` / `host_edit_file`）加防呆护栏，避免并行会话互相写脏。
fn is_other_worktree_path(canonical: &Path, canonical_local_root: Option<&Path>) -> bool {
    if let Some(own) = canonical_local_root {
        if canonical.starts_with(own) {
            return false;
        }
    }
    canonical
        .components()
        .any(|c| matches!(c, Component::Normal(part) if part == ".multicc-worktrees"))
}

/// 共享临时目录下只认自己创建的条目：仅看文件名前缀挡不住同机其他用户
/// 抢先放置同名文件。
#[cfg(unix)]
fn temp_entry_owned_by_current_user(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path)
        .map(|meta| meta.uid() == unsafe { libc::geteuid() })
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn temp_entry_owned_by_current_user(_path: &Path) -> bool {
    true
}

fn expand_tilde_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
    {
        if let Some(home) = client_home_dir() {
            return home.join(rest).to_string_lossy().into_owned();
        }
    }
    trimmed.to_string()
}

fn map_candidate_path(requested: Option<&str>, state: &ServerState) -> Result<PathBuf, String> {
    let expanded = requested.map(expand_tilde_path);
    let raw_opt = expanded.as_deref().map(str::trim).filter(|s| !s.is_empty());
    if let Ok(ws_path) = map_remote_to_local_path(raw_opt, &state.remote_root, &state.local_root) {
        return Ok(ws_path);
    }
    let Some(raw) = raw_opt else {
        return Ok(lexical_normalize(&state.local_root));
    };
    let path = Path::new(raw);
    if path.is_absolute() {
        Ok(lexical_normalize(path))
    } else {
        Ok(lexical_normalize(&state.local_root.join(path)))
    }
}

/// 解析命令执行目录（`host_run_command` 的 `cwd`）：
/// 允许当前工作区及全部 MultiCC 纳管目录（含主仓库与其他已登记项目）。
fn resolve_exec_cwd(requested: Option<&str>, state: &ServerState) -> Result<PathBuf, String> {
    let raw_display = requested.map(str::trim).filter(|s| !s.is_empty());
    if raw_display.is_none() {
        let base = map_remote_to_local_cwd(None, &state.remote_root, &state.local_root)?;
        if state.canonical_root.is_some() {
            let resolved = canonicalize_nearest_existing(&base, 0)?;
            if !is_in_workspace_or_managed(&resolved, state) {
                return Err(format!(
                    "路径越界：符号链接指向工作区之外 ({})",
                    base.display()
                ));
            }
            return Ok(resolved);
        }
        return Ok(base);
    }
    if state.canonical_root.is_none() && state.managed_roots.is_empty() {
        return map_remote_to_local_cwd(raw_display, &state.remote_root, &state.local_root);
    }
    let candidate = map_candidate_path(raw_display, state)?;
    let resolved = canonicalize_nearest_existing(&candidate, 0)?;
    if is_in_workspace_or_managed(&resolved, state) {
        return Ok(resolved);
    }
    Err(format!(
        "路径越界：不允许在工作区或 MultiCC 纳管目录之外执行命令 ({})",
        raw_display.unwrap_or_default()
    ))
}

/// 解析写操作路径（`host_write_file` / `host_edit_file`）：
/// 1. 允许当前工作区与 MultiCC 纳管目录（如主仓共享配置、其他纳管项目）；
/// 2. 禁止直接写入其他会话的兄弟 worktree（防并行任务互相写脏）；
/// 3. 禁止写入只读技能目录或任意非纳管目录。
fn resolve_writable_path(requested: &str, state: &ServerState) -> Result<PathBuf, String> {
    let trimmed = requested.trim();
    if trimmed.is_empty() {
        return Err("路径不能为空".to_string());
    }
    if state.canonical_root.is_none() && state.managed_roots.is_empty() {
        return map_remote_to_local_path(Some(trimmed), &state.remote_root, &state.local_root);
    }
    let candidate = map_candidate_path(Some(trimmed), state)?;
    let resolved = canonicalize_nearest_existing(&candidate, 0)?;
    if !is_in_workspace_or_managed(&resolved, state) {
        return Err(format!(
            "路径越界：不允许写入工作区或 MultiCC 纳管目录之外的路径 ({trimmed})"
        ));
    }
    if is_other_worktree_path(&resolved, state.canonical_root.as_deref()) {
        return Err(format!(
            "路径越界：不允许直接写入其他会话的 worktree 目录 ({trimmed})"
        ));
    }
    Ok(resolved)
}

/// 解析只读访问路径（供 `host_read_file`、`host_list_dir`、`host_view_image` 共用）：
/// 1. 当前工作区 `local_root` 及全部 MultiCC 纳管目录（含主仓库与已登记项目）；
/// 2. 只读白名单根目录（如 `~/.agents/skills`、`~/.claude/skills` 等）内的已存在路径；
/// 3. （仅 `allow_multicc_temp=true` 时）OS 临时目录中以 `multicc_` 开头的截图/上传图片。
fn resolve_readonly_path(
    requested: Option<&str>,
    state: &ServerState,
    allow_multicc_temp: bool,
) -> Result<PathBuf, String> {
    let raw_display = requested.map(str::trim).filter(|s| !s.is_empty());
    if raw_display.is_none() {
        let base = map_remote_to_local_path(None, &state.remote_root, &state.local_root)?;
        if state.canonical_root.is_some() {
            let resolved = canonicalize_nearest_existing(&base, 0)?;
            if !is_in_workspace_or_managed(&resolved, state) {
                return Err(format!(
                    "路径越界：符号链接指向工作区之外 ({})",
                    base.display()
                ));
            }
            return Ok(resolved);
        }
        return Ok(base);
    }
    let raw = raw_display.unwrap_or_default();
    let candidate = map_candidate_path(Some(raw), state)?;
    if state.canonical_root.is_some() || !state.managed_roots.is_empty() {
        let resolved = canonicalize_nearest_existing(&candidate, 0)?;
        if is_in_workspace_or_managed(&resolved, state) {
            return Ok(resolved);
        }
        if resolved.exists() {
            if state
                .readonly_roots
                .iter()
                .any(|allowed_root| resolved.starts_with(allowed_root))
            {
                return Ok(resolved);
            }
            if allow_multicc_temp {
                if let Some(tmp_root) = state.canonical_temp_dir.as_deref() {
                    if resolved.starts_with(tmp_root)
                        && resolved
                            .file_name()
                            .and_then(|s| s.to_str())
                            .is_some_and(|n| n.starts_with("multicc_"))
                        && temp_entry_owned_by_current_user(&resolved)
                    {
                        return Ok(resolved);
                    }
                }
            }
        }
    } else if let Ok(ws_path) =
        map_remote_to_local_path(Some(raw), &state.remote_root, &state.local_root)
    {
        return Ok(ws_path);
    } else if let Ok(canonical) = std::fs::canonicalize(&candidate) {
        if state
            .readonly_roots
            .iter()
            .any(|allowed_root| canonical.starts_with(allowed_root))
        {
            return Ok(canonical);
        }
    }
    Err(format!(
        "路径越界：不允许访问工作区、MultiCC 纳管目录或只读技能目录之外的路径 ({raw})"
    ))
}

async fn handle_health(State(state): State<Arc<ServerState>>, headers: HeaderMap) -> Response {
    if let Some(resp) = unauthorized_response(&headers, &state.token) {
        return resp;
    }
    (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
}

async fn handle_info(State(state): State<Arc<ServerState>>, headers: HeaderMap) -> Response {
    if let Some(resp) = unauthorized_response(&headers, &state.token) {
        return resp;
    }
    let managed_roots: Vec<String> = state
        .managed_roots
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "hostOs": std::env::consts::OS,
            "hostArch": std::env::consts::ARCH,
            "localRoot": state.local_root.to_string_lossy(),
            "remoteRoot": state.remote_root,
            "fileMode": state.file_mode,
            "managedRoots": managed_roots,
        })),
    )
        .into_response()
}

async fn handle_exec(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    Json(req): Json<HostExecRequest>,
) -> Response {
    if let Some(resp) = unauthorized_response(&headers, &state.token) {
        return resp;
    }
    if req.command.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "command 不能为空" })),
        )
            .into_response();
    }

    let resolved_cwd = match resolve_exec_cwd(req.cwd.as_deref(), &state) {
        Ok(dir) => dir,
        Err(err) => {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "ok": false, "error": err })),
            )
                .into_response();
        }
    };

    let _guard = state.exec_lock.lock().await;
    let started = Instant::now();

    if let Some(hook) = &state.before_exec {
        if let Err(err) = hook().await {
            return (
                StatusCode::OK,
                Json(HostExecResponse {
                    ok: false,
                    exit_code: None,
                    timed_out: false,
                    stdout: String::new(),
                    stderr: String::new(),
                    duration_ms: started.elapsed().as_millis() as u64,
                    resolved_cwd: resolved_cwd.to_string_lossy().into_owned(),
                    error: Some(format!("命令执行前同步失败: {err}")),
                }),
            )
                .into_response();
        }
    }

    let secrets = if let Some(hook) = &state.secrets {
        match hook().await {
            Ok(secrets) => secrets,
            Err(_) => {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(json!({
                        "ok": false, "error": "本机密钥策略或保险箱不可用，命令未执行"
                    })),
                )
                    .into_response();
            }
        }
    } else {
        HostExecSecrets::default()
    };

    let policy_decision = multicc_core::session_policy::evaluate_command(&req.command);
    multicc_core::session_policy::record_decision_from_env(
        "host_exec",
        &req.command,
        &policy_decision,
        None,
        None,
        None,
    );
    let effective_command: std::borrow::Cow<'_, str> = match policy_decision {
        multicc_core::session_policy::PolicyDecision::Allow => {
            std::borrow::Cow::Borrowed(req.command.as_str())
        }
        multicc_core::session_policy::PolicyDecision::Rewrite {
            command: rewritten, ..
        } => std::borrow::Cow::Owned(rewritten),
        multicc_core::session_policy::PolicyDecision::Deny { reason, .. } => {
            return (
                StatusCode::OK,
                Json(HostExecResponse {
                    ok: false,
                    exit_code: Some(126),
                    timed_out: false,
                    stdout: String::new(),
                    stderr: reason,
                    duration_ms: started.elapsed().as_millis() as u64,
                    resolved_cwd: resolved_cwd.to_string_lossy().into_owned(),
                    error: Some("blocked by multicc desktop guard".to_string()),
                }),
            )
                .into_response();
        }
    };

    let timeout_ms = clamp_timeout_ms(req.timeout_ms);
    #[cfg(windows)]
    let mut cmd = {
        use std::os::windows::process::CommandExt;
        let mut c = Command::new("cmd.exe");
        c.args(["/D", "/S", "/C"]);
        c.as_std_mut()
            .raw_arg(format!("\"{}\"", effective_command.as_ref()));
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        c
    };
    #[cfg(not(windows))]
    let mut cmd = {
        if multicc_core::session_policy::should_sandbox_leaf_command(effective_command.as_ref()) {
            let mut c = Command::new("/usr/bin/sandbox-exec");
            c.args([
                "-p",
                multicc_core::session_policy::SEATBELT_PROFILE,
                "/bin/sh",
                "-c",
                effective_command.as_ref(),
            ]);
            c
        } else {
            let mut c = Command::new("/bin/sh");
            c.args(["-c", effective_command.as_ref()]);
            c
        }
    };
    cmd.current_dir(&resolved_cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env_remove("MULTICC_AGY_REMOTE_ACCOUNT_JSON")
        .env_remove("MULTICC_DATA_ROOT")
        .env_remove("MULTICC_HOST_EXEC_IDENTITY")
        .env_remove("MULTICC_HOST_EXEC_TOKEN")
        .env_remove("MULTICC_BASE_URL")
        .env_remove("MULTICC_ROUTER_CAPABILITY");
    if let Some(extra_env) = &req.env {
        for (k, v) in extra_env {
            let key = k.trim();
            if valid_name(key) && !key.starts_with("MULTICC_") {
                cmd.env(key, v);
            }
        }
    }

    // Denied vault names must not leak via the bridge's inherited environment
    // or a request-provided override. The vault overlay itself is set-if-absent.
    for key in &secrets.denied {
        if valid_name(key) && !EXCLUDED.iter().any(|prefix| key.starts_with(prefix)) {
            cmd.env_remove(key);
        }
    }
    let mut redact_values = Vec::new();
    if let Some(router) = &state.router {
        cmd.env("MULTICC_BASE_URL", &router.base_url)
            .env("MULTICC_ROUTER_CAPABILITY", &router.capability);
        redact_values.push(JsString::from_rust_str(&router.capability));
    }
    for (key, value) in &secrets.allowed {
        if !valid_name(key)
            || EXCLUDED.iter().any(|prefix| key.starts_with(prefix))
            || secrets.denied.contains(key)
            || value.is_empty()
            || value.contains('\0')
        {
            continue;
        }
        redact_values.push(JsString::from_rust_str(value));
        let override_value = req.env.as_ref().and_then(|env| {
            env.iter()
                .find(|(name, _)| name.trim() == key)
                .map(|(_, value)| value)
        });
        let inherited = std::env::var_os(key);
        if let Some(existing) = override_value {
            redact_values.push(JsString::from_rust_str(existing));
        } else if let Some(existing) = inherited {
            redact_values.push(JsString::from_rust_str(&existing.to_string_lossy()));
        } else {
            cmd.env(key, value);
        }
    }
    let mut forms = Vec::new();
    for value in redact_values {
        if value.len() >= 6 {
            let bytes = value.utf8_lossy_bytes();
            forms.push(JsString::from_rust_str(&BASE64.encode(&bytes)));
            forms.push(JsString::from_rust_str(&URL_SAFE_NO_PAD.encode(&bytes)));
            forms.push(JsString::from_rust_str(
                &multicc_core::http_gate::encode_uri_component(&value.to_string_lossy()),
            ));
            let quoted = multicc_core::js::json_quote(&value);
            if quoted.len() >= 2 {
                forms.push(JsString::from_rust_str(&quoted[1..quoted.len() - 1]));
            }
        }
        forms.push(value);
    }
    let redactions = normalize_secrets(forms);

    let child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            return (
                StatusCode::OK,
                Json(HostExecResponse {
                    ok: false,
                    exit_code: None,
                    timed_out: false,
                    stdout: String::new(),
                    stderr: String::new(),
                    duration_ms: started.elapsed().as_millis() as u64,
                    resolved_cwd: resolved_cwd.to_string_lossy().into_owned(),
                    error: Some(format!("无法启动本机命令: {err}")),
                }),
            )
                .into_response();
        }
    };

    let (ok, exit_code, timed_out, stdout, stderr, mut error) =
        match tokio::time::timeout(Duration::from_millis(timeout_ms), child.wait_with_output())
            .await
        {
            Ok(Ok(output)) => {
                let code = output.status.code();
                (
                    true,
                    code,
                    false,
                    redact_output(&output.stdout, &redactions),
                    redact_output(&output.stderr, &redactions),
                    None,
                )
            }
            Ok(Err(err)) => (
                false,
                None,
                false,
                String::new(),
                String::new(),
                Some(format!("等待命令结果失败: {err}")),
            ),
            Err(_) => (
                false,
                None,
                true,
                String::new(),
                String::new(),
                Some(format!("命令执行超过 {timeout_ms}ms 已终止")),
            ),
        };

    if let Some(hook) = &state.after_exec {
        if let Err(err) = hook().await {
            let note = format!("命令执行后同步警告: {err}");
            error = Some(match error {
                Some(prev) => format!("{prev}; {note}"),
                None => note,
            });
        }
    }

    (
        StatusCode::OK,
        Json(HostExecResponse {
            ok,
            exit_code,
            timed_out,
            stdout,
            stderr,
            duration_ms: started.elapsed().as_millis() as u64,
            resolved_cwd: resolved_cwd.to_string_lossy().into_owned(),
            error,
        }),
    )
        .into_response()
}

async fn handle_fs_read(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    Json(req): Json<HostFsReadRequest>,
) -> Response {
    if let Some(resp) = unauthorized_response(&headers, &state.token) {
        return resp;
    }
    let path = match resolve_readonly_path(Some(req.path.as_str()), &state, false) {
        Ok(path) => path,
        Err(err) => {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "ok": false, "error": err })),
            )
                .into_response();
        }
    };
    let max_bytes = req
        .max_bytes
        .unwrap_or(MAX_OUTPUT_BYTES)
        .clamp(1, 1024 * 1024);
    match tokio::fs::read(&path).await {
        Ok(bytes) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "path": path.to_string_lossy(),
                "bytes": bytes.len(),
                "content": truncate_utf8_bytes(&bytes, max_bytes),
            })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::OK,
            Json(json!({ "ok": false, "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn handle_fs_write(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    Json(req): Json<HostFsWriteRequest>,
) -> Response {
    if let Some(resp) = unauthorized_response(&headers, &state.token) {
        return resp;
    }
    let path = match resolve_writable_path(&req.path, &state) {
        Ok(path) => path,
        Err(err) => {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "ok": false, "error": err })),
            )
                .into_response();
        }
    };
    if let Some(parent) = path.parent() {
        if let Err(err) = tokio::fs::create_dir_all(parent).await {
            return (
                StatusCode::OK,
                Json(json!({ "ok": false, "error": err.to_string() })),
            )
                .into_response();
        }
    }
    let bytes = req.content.as_bytes();
    match tokio::fs::write(&path, bytes).await {
        Ok(()) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "path": path.to_string_lossy(),
                "bytes": bytes.len(),
            })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::OK,
            Json(json!({ "ok": false, "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn handle_fs_edit(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    Json(req): Json<HostFsEditRequest>,
) -> Response {
    if let Some(resp) = unauthorized_response(&headers, &state.token) {
        return resp;
    }
    let path = match resolve_writable_path(&req.path, &state) {
        Ok(path) => path,
        Err(err) => {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "ok": false, "error": err })),
            )
                .into_response();
        }
    };
    let raw = match tokio::fs::read_to_string(&path).await {
        Ok(s) => s,
        Err(err) => {
            return (
                StatusCode::OK,
                Json(json!({ "ok": false, "error": format!("读取待编辑文件失败: {err}") })),
            )
                .into_response();
        }
    };
    let (updated, replacements) =
        match apply_fs_edit(&raw, &req.old_text, &req.new_text, req.replace_all) {
            Ok(pair) => pair,
            Err(err) => {
                return (StatusCode::OK, Json(json!({ "ok": false, "error": err })))
                    .into_response();
            }
        };
    let bytes = updated.as_bytes();
    match tokio::fs::write(&path, bytes).await {
        Ok(()) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "path": path.to_string_lossy(),
                "replacements": replacements,
                "bytes": bytes.len(),
            })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::OK,
            Json(json!({ "ok": false, "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn handle_fs_list(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    Json(req): Json<HostFsListRequest>,
) -> Response {
    if let Some(resp) = unauthorized_response(&headers, &state.token) {
        return resp;
    }
    let path = match resolve_readonly_path(req.path.as_deref(), &state, false) {
        Ok(path) => path,
        Err(err) => {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "ok": false, "error": err })),
            )
                .into_response();
        }
    };
    let mut rd = match tokio::fs::read_dir(&path).await {
        Ok(rd) => rd,
        Err(err) => {
            return (
                StatusCode::OK,
                Json(json!({ "ok": false, "error": err.to_string() })),
            )
                .into_response();
        }
    };
    let mut entries = Vec::new();
    while let Ok(Some(entry)) = rd.next_entry().await {
        if entries.len() >= 500 {
            break;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let meta = entry.metadata().await.ok();
        let kind = match meta.as_ref() {
            Some(m) if m.is_dir() => "dir",
            Some(m) if m.is_file() => "file",
            _ => "other",
        };
        let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
        entries.push(json!({ "name": name, "kind": kind, "size": size }));
    }
    entries.sort_by(|a, b| {
        let ka = a["name"].as_str().unwrap_or("");
        let kb = b["name"].as_str().unwrap_or("");
        ka.cmp(kb)
    });
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "path": path.to_string_lossy(),
            "entries": entries,
        })),
    )
        .into_response()
}

async fn handle_fs_view_image(
    State(state): State<Arc<ServerState>>,
    headers: HeaderMap,
    Json(req): Json<HostViewImageRequest>,
) -> Response {
    if let Some(resp) = unauthorized_response(&headers, &state.token) {
        return resp;
    }
    let path = match resolve_readonly_path(Some(req.path.as_str()), &state, true) {
        Ok(path) => path,
        Err(err) => {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "ok": false, "error": err })),
            )
                .into_response();
        }
    };
    let Some(media_type) = image_media_type_for_path(&path) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "error": "仅支持查看 png/jpg/jpeg/gif/webp 格式图片"
            })),
        )
            .into_response();
    };
    // 打开后在同一句柄上取元数据再限长读取，避免「先 stat 后按路径重开」的 TOCTOU。
    let file = match tokio::fs::File::open(&path).await {
        Ok(f) => f,
        Err(err) => {
            return (
                StatusCode::OK,
                Json(json!({ "ok": false, "error": format!("打开图片失败: {err}") })),
            )
                .into_response();
        }
    };
    let meta = match file.metadata().await {
        Ok(m) => m,
        Err(err) => {
            return (
                StatusCode::OK,
                Json(json!({ "ok": false, "error": format!("读取图片元数据失败: {err}") })),
            )
                .into_response();
        }
    };
    if !meta.is_file() || meta.len() == 0 {
        return (
            StatusCode::OK,
            Json(json!({ "ok": false, "error": "目标不是有效的非空图片文件" })),
        )
            .into_response();
    }
    if meta.len() as usize > MAX_RELAY_IMAGE_BYTES {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({
                "ok": false,
                "error": format!("图片体积超过 {} MiB 限制", MAX_RELAY_IMAGE_BYTES / (1024 * 1024))
            })),
        )
            .into_response();
    }
    // 即使 stat 通过也按上限截断读取：文件可能在检查后被追加。
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    match file
        .take(MAX_RELAY_IMAGE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .await
    {
        Ok(_) if bytes.len() > MAX_RELAY_IMAGE_BYTES => (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({
                "ok": false,
                "error": format!("图片体积超过 {} MiB 限制", MAX_RELAY_IMAGE_BYTES / (1024 * 1024))
            })),
        )
            .into_response(),
        Ok(_) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "path": path.to_string_lossy(),
                "mediaType": media_type,
                "bytes": bytes.len(),
                "dataBase64": BASE64.encode(&bytes),
            })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::OK,
            Json(json!({ "ok": false, "error": err.to_string() })),
        )
            .into_response(),
    }
}

fn redact_output(output: &[u8], secrets: &Secrets) -> String {
    // Redact before truncating so a secret crossing the output limit cannot leak.
    let text = String::from_utf8_lossy(output);
    let parts = redact_fragments(vec![JsString::from_rust_str(&text)], secrets);
    truncate_utf8_bytes(parts[0].to_string_lossy().as_bytes(), MAX_OUTPUT_BYTES)
}

/// 在 `127.0.0.1:0` 启动一次性真机执行 HTTP 服务。
pub async fn start_host_exec_server(
    config: HostExecServerConfig,
) -> Result<(SocketAddr, tokio::task::JoinHandle<()>), String> {
    let canonical_root = std::fs::canonicalize(&config.local_root).ok();
    let canonical_temp_dir = std::fs::canonicalize(std::env::temp_dir()).ok();
    let managed_roots = load_managed_roots(&config.local_root, config.data_root.as_deref());
    let readonly_roots = default_readonly_skill_roots();
    let state = Arc::new(ServerState {
        local_root: config.local_root,
        canonical_root,
        canonical_temp_dir,
        managed_roots,
        readonly_roots,
        remote_root: config.remote_root,
        file_mode: config.file_mode,
        token: config.token,
        before_exec: config.before_exec,
        after_exec: config.after_exec,
        secrets: config.secrets,
        router: config.router,
        exec_lock: Mutex::new(()),
    });

    let app = Router::new()
        .route("/health", get(handle_health))
        .route("/info", get(handle_info))
        .route("/exec", post(handle_exec))
        .route("/fs/read", post(handle_fs_read))
        .route("/fs/write", post(handle_fs_write))
        .route("/fs/edit", post(handle_fs_edit))
        .route("/fs/list", post(handle_fs_list))
        .route("/fs/view_image", post(handle_fs_view_image))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|err| format!("无法监听本机 Host-Exec 环回端口: {err}"))?;
    let addr = listener
        .local_addr()
        .map_err(|err| format!("无法获取 Host-Exec 监听地址: {err}"))?;
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((addr, handle))
}

/// Rust 原生 stdio MCP server（`multicc-gateway host-exec-mcp`），供已安装 `multicc-gateway`
/// 的远端机器零 Node 依赖运行；协议与 `render_remote_mcp_script()` 完全一致。
pub async fn serve_mcp_stdio() -> i32 {
    let base_url = std::env::var("MULTICC_HOST_EXEC_URL")
        .unwrap_or_default()
        .trim_end_matches('/')
        .to_string();
    let token = std::env::var("MULTICC_HOST_EXEC_TOKEN").unwrap_or_default();
    let local_root = std::env::var("MULTICC_HOST_EXEC_LOCAL_ROOT").unwrap_or_default();
    let remote_root = std::env::var("MULTICC_HOST_EXEC_REMOTE_ROOT").unwrap_or_default();
    let host_os = std::env::var("MULTICC_HOST_EXEC_OS").unwrap_or_else(|_| "unknown".to_string());
    let file_mode =
        std::env::var("MULTICC_HOST_EXEC_FILE_MODE").unwrap_or_else(|_| "mutagen".to_string());

    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(610))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());

    let mut tools = vec![
        json!({
            "name": "host_run_command",
            "description": format!("Execute a shell command on the user's REAL local development machine ({host_os})."),
            "inputSchema": {
                "type": "object",
                "required": ["command"],
                "properties": {
                    "command": { "type": "string" },
                    "cwd": { "type": "string" },
                    "timeout_seconds": { "type": "number" }
                }
            }
        }),
        json!({
            "name": "host_info",
            "description": "Return real host machine OS, workspace root mapping, and file sync mode.",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "host_view_image",
            "description": "Inspect an image file (png/jpeg/gif/webp) from the user's real local machine and return it as a native multimodal image block.",
            "inputSchema": {
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": { "type": "string" }
                }
            }
        }),
    ];
    if file_mode == "remote_mcp" {
        tools.push(json!({
            "name": "host_read_file",
            "description": "Read a file directly from the user's real local machine workspace.",
            "inputSchema": {
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": { "type": "string" },
                    "max_bytes": { "type": "integer" }
                }
            }
        }));
        tools.push(json!({
            "name": "host_write_file",
            "description": "Write a file directly on the user's real local machine workspace.",
            "inputSchema": {
                "type": "object",
                "required": ["path", "content"],
                "properties": {
                    "path": { "type": "string" },
                    "content": { "type": "string" }
                }
            }
        }));
        tools.push(json!({
            "name": "host_edit_file",
            "description": "Perform an exact search-and-replace edit on a file in the user's real local machine workspace (much cheaper than rewriting whole files).",
            "inputSchema": {
                "type": "object",
                "required": ["path", "old_text", "new_text"],
                "properties": {
                    "path": { "type": "string" },
                    "old_text": { "type": "string" },
                    "new_text": { "type": "string" },
                    "replace_all": { "type": "boolean" }
                }
            }
        }));
        tools.push(json!({
            "name": "host_list_dir",
            "description": "List directory entries on the user's real local machine workspace.",
            "inputSchema": {
                "type": "object",
                "properties": { "path": { "type": "string" } }
            }
        }));
    }

    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut stdout = tokio::io::stdout();

    while let Ok(Some(line)) = lines.next_line().await {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let Some(id) = msg.get("id").filter(|v| !v.is_null()).cloned() else {
            continue;
        };
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let response = match method {
            "initialize" => {
                let proto = msg
                    .pointer("/params/protocolVersion")
                    .and_then(Value::as_str)
                    .unwrap_or("2024-11-05");
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": proto,
                        "capabilities": { "tools": {} },
                        "serverInfo": { "name": "multicc-host-exec", "version": "1.0.0" }
                    }
                })
            }
            "tools/list" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "tools": tools }
            }),
            "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
            "tools/call" => {
                let name = msg
                    .pointer("/params/name")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let args = msg
                    .pointer("/params/arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let result = call_mcp_tool(
                    &client,
                    &base_url,
                    &token,
                    &host_os,
                    &local_root,
                    &remote_root,
                    &file_mode,
                    name,
                    &args,
                )
                .await;
                json!({ "jsonrpc": "2.0", "id": id, "result": result })
            }
            other => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": format!("Method not found: {other}") }
            }),
        };
        if let Ok(mut encoded) = serde_json::to_string(&response) {
            encoded.push('\n');
            if stdout.write_all(encoded.as_bytes()).await.is_err() {
                break;
            }
            let _ = stdout.flush().await;
        }
    }
    0
}

#[allow(clippy::too_many_arguments)]
async fn call_mcp_tool(
    client: &reqwest::Client,
    base_url: &str,
    token: &str,
    host_os: &str,
    local_root: &str,
    remote_root: &str,
    file_mode: &str,
    name: &str,
    args: &Value,
) -> Value {
    if name == "host_info" {
        return json!({
            "content": [{
                "type": "text",
                "text": serde_json::to_string_pretty(&json!({
                    "hostOs": host_os,
                    "localRoot": local_root,
                    "remoteRoot": remote_root,
                    "fileMode": file_mode,
                })).unwrap_or_default()
            }]
        });
    }
    if base_url.is_empty() || token.is_empty() {
        return json!({
            "isError": true,
            "content": [{ "type": "text", "text": "MULTICC_HOST_EXEC_URL / MULTICC_HOST_EXEC_TOKEN missing" }]
        });
    }

    let post_json = |endpoint: &str, body: Value| {
        let url = format!("{base_url}{endpoint}");
        let auth = format!("Bearer {token}");
        let payload = serde_json::to_vec(&body).unwrap_or_default();
        async move {
            let resp = client
                .post(url)
                .header("Authorization", auth)
                .header("Content-Type", "application/json")
                .body(payload)
                .send()
                .await
                .map_err(|err| err.to_string())?;
            let bytes = resp.bytes().await.map_err(|err| err.to_string())?;
            serde_json::from_slice::<Value>(&bytes).map_err(|err| err.to_string())
        }
    };

    match name {
        "host_run_command" => {
            let timeout_ms = args
                .get("timeout_seconds")
                .and_then(Value::as_f64)
                .map(|s| (s * 1000.0).round().clamp(1000.0, 600_000.0) as u64);
            let body = json!({
                "command": args.get("command").and_then(Value::as_str).unwrap_or(""),
                "cwd": args.get("cwd").and_then(Value::as_str),
                "timeoutMs": timeout_ms,
            });
            match post_json("/exec", body).await {
                Ok(res) => {
                    let timed_out = res
                        .get("timedOut")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let exit_code = res.get("exitCode").and_then(Value::as_i64);
                    let dur = res.get("durationMs").and_then(Value::as_u64).unwrap_or(0);
                    let cwd = res
                        .get("resolvedCwd")
                        .and_then(Value::as_str)
                        .unwrap_or(local_root);
                    let mut parts = vec![if timed_out {
                        format!("Command timed out after {dur}ms (cwd: {cwd})")
                    } else {
                        format!(
                            "Exit code: {} ({dur}ms, cwd: {cwd})",
                            exit_code
                                .map(|c| c.to_string())
                                .unwrap_or_else(|| "unknown".into())
                        )
                    }];
                    if let Some(err) = res.get("error").and_then(Value::as_str) {
                        parts.push(format!("Error: {err}"));
                    }
                    if let Some(out) = res
                        .get("stdout")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        parts.push(format!("--- stdout ---\n{out}"));
                    }
                    if let Some(err) = res
                        .get("stderr")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        parts.push(format!("--- stderr ---\n{err}"));
                    }
                    let is_err = !res.get("ok").and_then(Value::as_bool).unwrap_or(false)
                        || timed_out
                        || exit_code.is_some_and(|c| c != 0);
                    json!({
                        "isError": is_err,
                        "content": [{ "type": "text", "text": parts.join("\n") }]
                    })
                }
                Err(err) => json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": format!("Host exec failed: {err}") }]
                }),
            }
        }
        "host_read_file" => {
            let body = json!({
                "path": args.get("path").and_then(Value::as_str).unwrap_or(""),
                "maxBytes": args.get("max_bytes").and_then(Value::as_u64),
            });
            match post_json("/fs/read", body).await {
                Ok(res) if res.get("ok").and_then(Value::as_bool) == Some(true) => json!({
                    "content": [{ "type": "text", "text": res.get("content").and_then(Value::as_str).unwrap_or("") }]
                }),
                Ok(res) => json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": format!("Error: {}", res.get("error").and_then(Value::as_str).unwrap_or("read failed")) }]
                }),
                Err(err) => json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": format!("Error: {err}") }]
                }),
            }
        }
        "host_write_file" => {
            let body = json!({
                "path": args.get("path").and_then(Value::as_str).unwrap_or(""),
                "content": args.get("content").and_then(Value::as_str).unwrap_or(""),
            });
            match post_json("/fs/write", body).await {
                Ok(res) if res.get("ok").and_then(Value::as_bool) == Some(true) => json!({
                    "content": [{ "type": "text", "text": format!("Wrote {} bytes to {}", res["bytes"], res["path"].as_str().unwrap_or("")) }]
                }),
                Ok(res) => json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": format!("Error: {}", res.get("error").and_then(Value::as_str).unwrap_or("write failed")) }]
                }),
                Err(err) => json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": format!("Error: {err}") }]
                }),
            }
        }
        "host_edit_file" => {
            let body = json!({
                "path": args.get("path").and_then(Value::as_str).unwrap_or(""),
                "oldText": args.get("old_text").or_else(|| args.get("oldText")).and_then(Value::as_str).unwrap_or(""),
                "newText": args.get("new_text").or_else(|| args.get("newText")).and_then(Value::as_str).unwrap_or(""),
                "replaceAll": args.get("replace_all").or_else(|| args.get("replaceAll")).and_then(Value::as_bool).unwrap_or(false),
            });
            match post_json("/fs/edit", body).await {
                Ok(res) if res.get("ok").and_then(Value::as_bool) == Some(true) => json!({
                    "content": [{
                        "type": "text",
                        "text": format!(
                            "Applied {} replacement(s) to {} ({} bytes)",
                            res["replacements"],
                            res["path"].as_str().unwrap_or(""),
                            res["bytes"]
                        )
                    }]
                }),
                Ok(res) => json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": format!("Error: {}", res.get("error").and_then(Value::as_str).unwrap_or("edit failed")) }]
                }),
                Err(err) => json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": format!("Error: {err}") }]
                }),
            }
        }
        "host_list_dir" => {
            let body = json!({ "path": args.get("path").and_then(Value::as_str) });
            match post_json("/fs/list", body).await {
                Ok(res) if res.get("ok").and_then(Value::as_bool) == Some(true) => json!({
                    "content": [{ "type": "text", "text": serde_json::to_string_pretty(&res["entries"]).unwrap_or_default() }]
                }),
                Ok(res) => json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": format!("Error: {}", res.get("error").and_then(Value::as_str).unwrap_or("list failed")) }]
                }),
                Err(err) => json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": format!("Error: {err}") }]
                }),
            }
        }
        "host_view_image" => {
            let body = json!({ "path": args.get("path").and_then(Value::as_str).unwrap_or("") });
            match post_json("/fs/view_image", body).await {
                Ok(res) if res.get("ok").and_then(Value::as_bool) == Some(true) => {
                    let resolved = res.get("path").and_then(Value::as_str).unwrap_or("");
                    let media_type = res
                        .get("mediaType")
                        .and_then(Value::as_str)
                        .unwrap_or("image/png");
                    let bytes = res.get("bytes").and_then(Value::as_u64).unwrap_or(0);
                    let data = res.get("dataBase64").and_then(Value::as_str).unwrap_or("");
                    json!({
                        "content": [
                            {
                                "type": "text",
                                "text": format!("Viewed image {resolved} ({media_type}, {bytes} bytes)")
                            },
                            {
                                "type": "image",
                                "data": data,
                                "mimeType": media_type
                            }
                        ]
                    })
                }
                Ok(res) => json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": format!("Error: {}", res.get("error").and_then(Value::as_str).unwrap_or("view_image failed")) }]
                }),
                Err(err) => json!({
                    "isError": true,
                    "content": [{ "type": "text", "text": format!("Error: {err}") }]
                }),
            }
        }
        other => json!({
            "isError": true,
            "content": [{ "type": "text", "text": format!("Unknown tool: {other}") }]
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn output_redaction_precedes_truncation_at_secret_boundary() {
        let secret = "secret-crosses-output-limit";
        let input = format!("{}{secret}", "x".repeat(MAX_OUTPUT_BYTES - 4));
        let secrets = normalize_secrets([JsString::from_rust_str(secret)]);
        let output = redact_output(input.as_bytes(), &secrets);
        assert!(!output.contains("secr"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn host_exec_secrets_apply_policy_preserve_overrides_and_redact_output() {
        let token = generate_token().unwrap();
        let (addr, handle) = start_host_exec_server(HostExecServerConfig {
            local_root: std::env::temp_dir(),
            remote_root: "/remote".into(),
            file_mode: "remote_mcp".into(),
            token: token.clone(),
            data_root: None,
            before_exec: None,
            after_exec: None,
            router: Some(HostExecRouter {
                base_url: "http://127.0.0.1:12345".into(),
                capability: "temporary-router-secret".into(),
            }),
            secrets: Some(Arc::new(|| {
                Box::pin(async {
                    Ok(HostExecSecrets {
                        allowed: vec![
                            ("MULTICC_TEST_VAULT".into(), "excluded-value".into()),
                            ("INJECT_TEST_KEY".into(), "secret+value/123".into()),
                            ("OVERRIDE_TEST_KEY".into(), "vault-value-123".into()),
                            ("bad-name".into(), "invalid-value".into()),
                        ],
                        denied: vec!["DENIED_TEST_KEY".into(), "HOME".into()],
                    })
                })
            })),
        })
        .await
        .unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let response: Value = client.post(format!("http://{addr}/exec"))
            .bearer_auth(&token)
            .json(&json!({
                "command": "test \"$INJECT_TEST_KEY\" = 'secret+value/123' && test \"$OVERRIDE_TEST_KEY\" = 'override-value-123' && test -z \"$DENIED_TEST_KEY\" && test -z \"$HOME\" && test -z \"$MULTICC_TEST_VAULT\" && test \"$MULTICC_BASE_URL\" = 'http://127.0.0.1:12345' && test \"$MULTICC_ROUTER_CAPABILITY\" = 'temporary-router-secret' && printf '%s' \"$MULTICC_ROUTER_CAPABILITY\" && printf '%s %s' \"$INJECT_TEST_KEY\" 'c2VjcmV0K3ZhbHVlLzEyMw==' && printf '%s' \"$OVERRIDE_TEST_KEY\" >&2",
                "env": {"DENIED_TEST_KEY":"remote-value", "OVERRIDE_TEST_KEY":"override-value-123"}
            })).send().await.unwrap().json().await.unwrap();
        assert_eq!(response["exitCode"], 0, "{response}");
        let stdout = response["stdout"].as_str().unwrap();
        let stderr = response["stderr"].as_str().unwrap();
        assert!(!stdout.contains("temporary-router-secret"));
        assert!(!stdout.contains("secret+value/123"));
        assert!(!stdout.contains("c2VjcmV0K3ZhbHVlLzEyMw=="));
        assert!(!stderr.contains("override-value-123"));
        handle.abort();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn host_exec_secrets_failure_refuses_to_run_command() {
        let token = generate_token().unwrap();
        let (addr, handle) = start_host_exec_server(HostExecServerConfig {
            local_root: std::env::temp_dir(),
            remote_root: "/remote".into(),
            file_mode: "remote_mcp".into(),
            token: token.clone(),
            data_root: None,
            before_exec: None,
            after_exec: None,
            secrets: Some(Arc::new(|| Box::pin(async { Err("audit failed".into()) }))),
            router: None,
        })
        .await
        .unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let response = client
            .post(format!("http://{addr}/exec"))
            .bearer_auth(token)
            .json(&json!({"command":"exit 0"}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = response.text().await.unwrap();
        assert!(!body.contains("audit failed"));
        handle.abort();
    }

    #[tokio::test]
    async fn host_exec_server_runs_commands_fs_ops_and_enforces_auth_and_jail() {
        let dir = std::env::temp_dir().join(format!(
            "multicc-host-exec-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(dir.join("sub")).unwrap();

        let before_count = Arc::new(AtomicUsize::new(0));
        let after_count = Arc::new(AtomicUsize::new(0));
        let b = before_count.clone();
        let a = after_count.clone();
        let token = generate_token().unwrap();

        let (addr, handle) = start_host_exec_server(HostExecServerConfig {
            local_root: dir.clone(),
            remote_root: "/remote/ws/demo".to_string(),
            file_mode: "remote_mcp".to_string(),
            token: token.clone(),
            data_root: None,
            before_exec: Some(Arc::new(move || {
                let b = b.clone();
                Box::pin(async move {
                    b.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                })
            })),
            after_exec: Some(Arc::new(move || {
                let a = a.clone();
                Box::pin(async move {
                    a.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                })
            })),
            secrets: None,
            router: None,
        })
        .await
        .unwrap();

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let base = format!("http://{addr}");
        let post_raw = |url: String, auth: Option<&str>, body: Value| {
            let mut req = client
                .post(url)
                .header("Content-Type", "application/json")
                .body(serde_json::to_vec(&body).unwrap());
            if let Some(a) = auth {
                req = req.header("Authorization", a);
            }
            req.send()
        };

        // Unauthorized request must get 401
        let unauth = post_raw(
            format!("{base}/exec"),
            None,
            json!({ "command": "echo nope" }),
        )
        .await
        .unwrap();
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        // Authorized fs/write + fs/read + fs/list
        let auth = format!("Bearer {token}");
        let w: Value = serde_json::from_slice(
            &post_raw(
                format!("{base}/fs/write"),
                Some(&auth),
                json!({ "path": "sub/hello.txt", "content": "hello host" }),
            )
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap(),
        )
        .unwrap();
        assert_eq!(w["ok"], true);

        let r: Value = serde_json::from_slice(
            &post_raw(
                format!("{base}/fs/read"),
                Some(&auth),
                json!({ "path": "/remote/ws/demo/sub/hello.txt" }),
            )
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap(),
        )
        .unwrap();
        assert_eq!(r["ok"], true);
        assert_eq!(r["content"], "hello host");

        // Authorized fs/edit replaces exact text in-place
        let e: Value = serde_json::from_slice(
            &post_raw(
                format!("{base}/fs/edit"),
                Some(&auth),
                json!({
                    "path": "/remote/ws/demo/sub/hello.txt",
                    "oldText": "host",
                    "newText": "edited-host",
                }),
            )
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap(),
        )
        .unwrap();
        assert_eq!(e["ok"], true);
        assert_eq!(e["replacements"], 1);
        assert_eq!(
            std::fs::read_to_string(dir.join("sub/hello.txt")).unwrap(),
            "hello edited-host"
        );
        // Restore original content before subsequent cat assertion
        let _ = post_raw(
            format!("{base}/fs/edit"),
            Some(&auth),
            json!({
                "path": "sub/hello.txt",
                "oldText": "edited-host",
                "newText": "host",
            }),
        )
        .await
        .unwrap();

        // Escape attempt must be 403
        let esc = post_raw(
            format!("{base}/fs/read"),
            Some(&auth),
            json!({ "path": "../../etc/passwd" }),
        )
        .await
        .unwrap();
        assert_eq!(esc.status(), StatusCode::FORBIDDEN);

        // Authorized /exec maps remote cwd to local dir and runs before/after hooks
        let exec: Value = serde_json::from_slice(
            &post_raw(
                format!("{base}/exec"),
                Some(&auth),
                json!({
                    "command": "cat hello.txt",
                    "cwd": "/remote/ws/demo/sub"
                }),
            )
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap(),
        )
        .unwrap();
        assert_eq!(exec["ok"], true);
        assert_eq!(exec["exitCode"], 0);
        assert_eq!(exec["stdout"].as_str().unwrap().trim(), "hello host");
        assert_eq!(before_count.load(Ordering::SeqCst), 1);
        assert_eq!(after_count.load(Ordering::SeqCst), 1);

        handle.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn host_exec_allows_readonly_skill_dirs_and_view_image_while_blocking_writes() {
        let _guard = crate::egress_runtime::TEST_ENV_LOCK.lock().await;
        let base_dir = std::env::temp_dir().join(format!(
            "multicc-host-exec-ro-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let ws = base_dir.join("ws");
        let ro_skills = base_dir.join("skills-ro");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(ro_skills.join("my-skill")).unwrap();
        std::fs::write(
            ro_skills.join("my-skill").join("SKILL.md"),
            "---\nname: my-skill\n---\n# Hello Skill\n",
        )
        .unwrap();
        let img_bytes: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        std::fs::write(ws.join("screen.png"), img_bytes).unwrap();

        std::env::set_var("MULTICC_HOST_EXEC_READONLY_DIRS", &ro_skills);
        let token = generate_token().unwrap();
        let (addr, handle) = start_host_exec_server(HostExecServerConfig {
            local_root: ws.clone(),
            remote_root: ws.to_string_lossy().into_owned(),
            file_mode: "remote_mcp".to_string(),
            token: token.clone(),
            data_root: None,
            before_exec: None,
            after_exec: None,
            secrets: None,
            router: None,
        })
        .await
        .unwrap();
        std::env::remove_var("MULTICC_HOST_EXEC_READONLY_DIRS");

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let base = format!("http://127.0.0.1:{}", addr.port());
        let auth = format!("Bearer {token}");
        let skill_md = ro_skills.join("my-skill").join("SKILL.md");
        let post_val = |url: String, body: Value| {
            let c = client.clone();
            let a = auth.clone();
            async move {
                c.post(url)
                    .header("Authorization", a)
                    .header("Content-Type", "application/json")
                    .body(serde_json::to_vec(&body).unwrap())
                    .send()
                    .await
                    .unwrap()
            }
        };

        // 1. Reading SKILL.md inside readonly skill root succeeds
        let read_resp = post_val(
            format!("{base}/fs/read"),
            json!({ "path": skill_md.to_string_lossy() }),
        )
        .await;
        assert_eq!(read_resp.status(), StatusCode::OK);
        let read_json: Value = serde_json::from_slice(&read_resp.bytes().await.unwrap()).unwrap();
        assert_eq!(read_json["ok"], true);
        assert!(read_json["content"]
            .as_str()
            .unwrap()
            .contains("Hello Skill"));

        // 2. Writing into readonly skill root MUST be forbidden (403)!
        let write_resp = post_val(
            format!("{base}/fs/write"),
            json!({ "path": skill_md.to_string_lossy(), "content": "hacked" }),
        )
        .await;
        assert_eq!(write_resp.status(), StatusCode::FORBIDDEN);

        // 3. /fs/view_image returns base64 + mediaType
        let img_resp = post_val(
            format!("{base}/fs/view_image"),
            json!({ "path": "screen.png" }),
        )
        .await;
        assert_eq!(img_resp.status(), StatusCode::OK);
        let img_json: Value = serde_json::from_slice(&img_resp.bytes().await.unwrap()).unwrap();
        assert_eq!(img_json["ok"], true);
        assert_eq!(img_json["mediaType"], "image/png");
        assert_eq!(img_json["bytes"], img_bytes.len() as u64);
        assert!(!img_json["dataBase64"].as_str().unwrap().is_empty());

        handle.abort();
        let _ = std::fs::remove_dir_all(&base_dir);
    }

    #[test]
    #[cfg(unix)]
    fn temp_entry_ownership_only_accepts_entries_we_created() {
        let dir = std::env::temp_dir().join(format!(
            "multicc-host-exec-owner-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mine = dir.join("multicc_shot.png");
        std::fs::write(&mine, b"x").unwrap();

        assert!(temp_entry_owned_by_current_user(&mine));
        // 不存在的路径不能因为前缀而放行。
        assert!(!temp_entry_owned_by_current_user(
            &dir.join("multicc_missing.png")
        ));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn host_exec_allows_managed_roots_and_main_repo_while_guarding_sibling_worktrees() {
        let _guard = crate::egress_runtime::TEST_ENV_LOCK.lock().await;
        let base_dir = std::env::temp_dir().join(format!(
            "multicc-host-exec-managed-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let main_repo = base_dir.join("main-repo");
        let own_wt = main_repo.join(".multicc-worktrees").join("task-own");
        let sibling_wt = main_repo.join(".multicc-worktrees").join("task-sibling");
        let other_project = base_dir.join("other-project");
        let other_wt = other_project.join(".multicc-worktrees").join("task-other");
        let outside_dir = base_dir.join("outside-unmanaged");
        let data_root = base_dir.join("data-root");

        std::fs::create_dir_all(main_repo.join(".git").join("worktrees").join("task-own")).unwrap();
        std::fs::create_dir_all(main_repo.join("config")).unwrap();
        std::fs::create_dir_all(&own_wt).unwrap();
        std::fs::create_dir_all(&sibling_wt).unwrap();
        std::fs::create_dir_all(&other_project).unwrap();
        std::fs::create_dir_all(&other_wt).unwrap();
        std::fs::create_dir_all(&outside_dir).unwrap();
        std::fs::create_dir_all(&data_root).unwrap();

        // Standard git worktree metadata pointing to main_repo/.git
        std::fs::write(
            main_repo
                .join(".git")
                .join("worktrees")
                .join("task-own")
                .join("commondir"),
            "../..\n",
        )
        .unwrap();
        std::fs::write(
            own_wt.join(".git"),
            format!(
                "gitdir: {}\n",
                main_repo
                    .join(".git")
                    .join("worktrees")
                    .join("task-own")
                    .display()
            ),
        )
        .unwrap();

        std::fs::write(main_repo.join("config").join("shared.env"), "FOO=bar\n").unwrap();
        std::fs::write(sibling_wt.join("note.txt"), "sibling-secret\n").unwrap();
        std::fs::write(other_project.join("README.md"), "other-project-doc\n").unwrap();
        std::fs::write(other_wt.join("wip.txt"), "other-wt-wip\n").unwrap();
        std::fs::write(outside_dir.join("private.txt"), "do-not-touch\n").unwrap();

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(
                main_repo.join("config").join("shared.env"),
                own_wt.join("linked-shared.env"),
            )
            .unwrap();
            std::os::unix::fs::symlink(
                sibling_wt.join("note.txt"),
                own_wt.join("linked-sibling.txt"),
            )
            .unwrap();
            std::os::unix::fs::symlink(
                outside_dir.join("new-outside.txt"),
                own_wt.join("dangling-outside.txt"),
            )
            .unwrap();
        }

        // Register other_project + unsafe "/" and HOME (both unsafe ones must be ignored!)
        let home_str = client_home_dir()
            .map(|h| h.to_string_lossy().into_owned())
            .unwrap_or_default();
        std::fs::write(
            data_root.join("directories.json"),
            json!([
                { "id": "d-other", "name": "other", "path": other_project.to_string_lossy() },
                { "id": "d-root", "name": "root", "path": "/" },
                { "id": "d-home", "name": "home", "path": home_str }
            ])
            .to_string(),
        )
        .unwrap();

        let token = generate_token().unwrap();
        let (addr, handle) = start_host_exec_server(HostExecServerConfig {
            local_root: own_wt.clone(),
            remote_root: "/remote/ws/task-own".to_string(),
            file_mode: "remote_mcp".to_string(),
            token: token.clone(),
            data_root: Some(data_root.clone()),
            before_exec: None,
            after_exec: None,
            secrets: None,
            router: None,
        })
        .await
        .unwrap();

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let base = format!("http://{addr}");
        let auth = format!("Bearer {token}");
        let post_val = |url: String, body: Value| {
            let c = client.clone();
            let a = auth.clone();
            async move {
                c.post(url)
                    .header("Authorization", a)
                    .header("Content-Type", "application/json")
                    .body(serde_json::to_vec(&body).unwrap())
                    .send()
                    .await
                    .unwrap()
            }
        };

        // 0. /info exposes canonical managedRoots (main_repo + other_project, never / or HOME)
        let info: Value = client
            .get(format!("{base}/info"))
            .header("Authorization", &auth)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let managed = info["managedRoots"].as_array().unwrap();
        let canon_main = std::fs::canonicalize(&main_repo)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let canon_other = std::fs::canonicalize(&other_project)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert!(managed.iter().any(|v| v.as_str() == Some(canon_main.as_str())));
        assert!(managed.iter().any(|v| v.as_str() == Some(canon_other.as_str())));
        assert!(!managed.iter().any(|v| v.as_str() == Some("/")));

        // 1. Main repo: exec cwd + read + write + edit all succeed
        let exec_main: Value = post_val(
            format!("{base}/exec"),
            json!({ "command": "cat config/shared.env", "cwd": main_repo.to_string_lossy() }),
        )
        .await
        .json()
        .await
        .unwrap();
        assert_eq!(exec_main["exitCode"], 0, "{exec_main}");
        assert_eq!(exec_main["stdout"].as_str().unwrap().trim(), "FOO=bar");

        let read_main: Value = post_val(
            format!("{base}/fs/read"),
            json!({ "path": main_repo.join("config/shared.env").to_string_lossy() }),
        )
        .await
        .json()
        .await
        .unwrap();
        assert_eq!(read_main["ok"], true);
        assert_eq!(read_main["content"], "FOO=bar\n");

        let write_main = post_val(
            format!("{base}/fs/write"),
            json!({ "path": main_repo.join("config/new.env").to_string_lossy(), "content": "A=1\n" }),
        )
        .await;
        assert_eq!(write_main.status(), StatusCode::OK);
        assert_eq!(
            std::fs::read_to_string(main_repo.join("config/new.env")).unwrap(),
            "A=1\n"
        );

        let edit_main = post_val(
            format!("{base}/fs/edit"),
            json!({
                "path": main_repo.join("config/new.env").to_string_lossy(),
                "oldText": "A=1",
                "newText": "A=2"
            }),
        )
        .await;
        assert_eq!(edit_main.status(), StatusCode::OK);
        assert_eq!(
            std::fs::read_to_string(main_repo.join("config/new.env")).unwrap(),
            "A=2\n"
        );

        // 2. Other MultiCC-managed project from directories.json: read + write + exec cwd succeed
        let read_other: Value = post_val(
            format!("{base}/fs/read"),
            json!({ "path": other_project.join("README.md").to_string_lossy() }),
        )
        .await
        .json()
        .await
        .unwrap();
        assert_eq!(read_other["ok"], true);
        assert_eq!(read_other["content"], "other-project-doc\n");

        let write_other = post_val(
            format!("{base}/fs/write"),
            json!({ "path": other_project.join("created.txt").to_string_lossy(), "content": "ok" }),
        )
        .await;
        assert_eq!(write_other.status(), StatusCode::OK);

        let exec_other: Value = post_val(
            format!("{base}/exec"),
            json!({ "command": "cat README.md", "cwd": other_project.to_string_lossy() }),
        )
        .await
        .json()
        .await
        .unwrap();
        assert_eq!(exec_other["exitCode"], 0, "{exec_other}");

        // 3. Sibling worktrees: read & exec cwd allowed, write & edit FORBIDDEN (both direct & via symlink)
        let read_sibling = post_val(
            format!("{base}/fs/read"),
            json!({ "path": sibling_wt.join("note.txt").to_string_lossy() }),
        )
        .await;
        assert_eq!(read_sibling.status(), StatusCode::OK);

        let exec_sibling = post_val(
            format!("{base}/exec"),
            json!({ "command": "cat note.txt", "cwd": sibling_wt.to_string_lossy() }),
        )
        .await;
        assert_eq!(exec_sibling.status(), StatusCode::OK);

        let write_sibling = post_val(
            format!("{base}/fs/write"),
            json!({ "path": sibling_wt.join("note.txt").to_string_lossy(), "content": "clobber" }),
        )
        .await;
        assert_eq!(write_sibling.status(), StatusCode::FORBIDDEN);

        let edit_sibling = post_val(
            format!("{base}/fs/edit"),
            json!({
                "path": sibling_wt.join("note.txt").to_string_lossy(),
                "oldText": "sibling",
                "newText": "hacked"
            }),
        )
        .await;
        assert_eq!(edit_sibling.status(), StatusCode::FORBIDDEN);

        let write_other_wt = post_val(
            format!("{base}/fs/write"),
            json!({ "path": other_wt.join("wip.txt").to_string_lossy(), "content": "clobber" }),
        )
        .await;
        assert_eq!(write_other_wt.status(), StatusCode::FORBIDDEN);

        #[cfg(unix)]
        {
            // Symlink inside own worktree -> main repo shared file: read & edit allowed
            let read_link = post_val(
                format!("{base}/fs/read"),
                json!({ "path": "linked-shared.env" }),
            )
            .await;
            assert_eq!(read_link.status(), StatusCode::OK);

            // Symlink inside own worktree -> sibling worktree: write FORBIDDEN
            let write_sibling_link = post_val(
                format!("{base}/fs/write"),
                json!({ "path": "linked-sibling.txt", "content": "clobber" }),
            )
            .await;
            assert_eq!(write_sibling_link.status(), StatusCode::FORBIDDEN);

            // Dangling symlink inside own worktree -> outside unmanaged dir: write FORBIDDEN
            let write_dangling = post_val(
                format!("{base}/fs/write"),
                json!({ "path": "dangling-outside.txt", "content": "escape" }),
            )
            .await;
            assert_eq!(write_dangling.status(), StatusCode::FORBIDDEN);
            assert!(!outside_dir.join("new-outside.txt").exists());
        }

        // 4. Outside unmanaged directory: read, write, edit, exec cwd all FORBIDDEN
        assert_eq!(
            post_val(
                format!("{base}/fs/read"),
                json!({ "path": outside_dir.join("private.txt").to_string_lossy() }),
            )
            .await
            .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            post_val(
                format!("{base}/fs/write"),
                json!({ "path": outside_dir.join("private.txt").to_string_lossy(), "content": "x" }),
            )
            .await
            .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            post_val(
                format!("{base}/exec"),
                json!({ "command": "pwd", "cwd": outside_dir.to_string_lossy() }),
            )
            .await
            .status(),
            StatusCode::FORBIDDEN
        );

        handle.abort();
        let _ = std::fs::remove_dir_all(&base_dir);
    }
}
