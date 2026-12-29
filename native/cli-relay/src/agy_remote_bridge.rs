//! `multicc-gateway agy-remote-bridge` — 远端 VPS `agy` 单回合桥接器 + 连通性探针。
//!
//! 执行流程（对上层完全透明，stdout 输出标准 `agy --output-format stream-json` NDJSON）：
//! 1. 解析目标配置（优先读环境变量 `MULTICC_AGY_REMOTE_ACCOUNT_JSON`，不暴露于 argv）；
//! 2. 定位既有 Mutagen 会话，SSH 引导远端 VPS 并检查其工作区，新会话按需创建目录；
//! 3. 若 `fileMode == "mutagen"`，校验两端工作区并完成启动前同步；
//! 4. 在本机 `127.0.0.1:0` 启动一次性 Host-Exec 环回服务（256-bit 随机 Bearer Token + 严格
//!    工作区路径越狱防护），并在每次命令前后自动 `mutagen sync flush`；
//! 5. 通过 `ssh -R 127.0.0.1:<remotePort>:127.0.0.1:<localPort>` 建立反向隧道，经 stdin
//!    安全下发远端 `agy --settings '{"permissions":{"deny":["command(*)"]}}'` 命令并透传 NDJSON；
//! 6. 回合结束后再次 `mutagen sync flush`，关闭环回服务并以远端 `agy` 的退出码退出。

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::Mutex;

use multicc_core::agy_remote::{
    build_remote_agy_exec_command, build_remote_bootstrap_script, mutagen_session_name,
    parse_remote_target, posix_shell_quote, remote_workspace_rel_or_abs, workspace_hash,
    RemoteAgyTarget, RemoteExecSpec, RemoteRouterEnv, RemoteWorkspaceRecord,
    DEFAULT_REMOTE_AGY_BIN, FILE_MODE_MUTAGEN, REMOTE_COMMON_PATH_EXPORT,
};
#[cfg(unix)]
use multicc_core::mutagen_runtime::managed_mutagen_data_dir;
use multicc_core::mutagen_runtime::{
    executable_name, has_complete_managed_install, managed_mutagen_agents, managed_mutagen_bin,
    managed_mutagen_dir, release_asset_for, resolve_mutagen_bin, AGY_WORKSPACE_SYNC_ERROR,
    MUTAGEN_VERSION,
};

use crate::host_exec::{
    generate_token, start_host_exec_server_with_router, AsyncHook, HostExecServerConfig,
};

mod mutagen_session;
mod remote_gc;
mod secrets;

const REMOTE_WS_MARKER: &str = "MULTICC_REMOTE_WS=";

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

pub fn ssh_bin() -> String {
    std::env::var("MULTICC_SSH_BIN")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "ssh".to_string())
}

fn mutagen_bin() -> String {
    resolve_mutagen_bin(home_dir().as_deref())
}

fn mutagen_install_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

pub fn build_ssh_base_args(target: &RemoteAgyTarget) -> Vec<String> {
    let mut args = vec![
        "-T".to_string(),
        "-o".to_string(),
        "BatchMode=yes".to_string(),
        "-o".to_string(),
        "StrictHostKeyChecking=accept-new".to_string(),
        "-o".to_string(),
        "ServerAliveInterval=15".to_string(),
        "-o".to_string(),
        "ServerAliveCountMax=3".to_string(),
        "-o".to_string(),
        "ConnectTimeout=20".to_string(),
    ];
    if let Some(port) = target.ssh_port {
        args.push("-p".to_string());
        args.push(port.to_string());
    }
    if let Some(key) = &target.ssh_identity_file {
        args.push("-i".to_string());
        args.push(key.clone());
        args.push("-o".to_string());
        args.push("IdentitiesOnly=yes".to_string());
    }
    args
}

/// 发出一条符合 `agy --output-format stream-json` 协议的错误帧，确保 MultiCC
/// 聊天视图能清晰展示远端桥接失败原因（如缺少 mutagen / SSH 不可达）。
fn emit_bridge_error(message: &str) {
    emit_bridge_result_error(message, "remote_bridge_error");
}

fn emit_bridge_result_error(message: &str, reason: &str) {
    let evt = json!({
        "event": "result",
        "result": {
            "conversation_id": "",
            "status": "ERROR",
            "error": message,
            "finished_reason": reason,
        }
    });
    println!("{evt}");
}

fn resolve_or_create_machine_id(explicit: Option<&str>) -> String {
    if let Some(id) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return multicc_core::agy_remote::sanitize_id_segment(id);
    }
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
        .map(PathBuf::from);
    let id_file = home.map(|h| h.join(".multicc").join("remote-machine-id"));
    if let Some(path) = &id_file {
        if let Ok(raw) = std::fs::read_to_string(path) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return multicc_core::agy_remote::sanitize_id_segment(trimmed);
            }
        }
    }
    let mut rand = [0u8; 4];
    let _ = getrandom::fill(&mut rand);
    let suffix: String = rand.iter().map(|b| format!("{b:02x}")).collect();
    let host = std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .unwrap_or_else(|_| std::env::consts::OS.to_string());
    let host_clean = multicc_core::agy_remote::sanitize_id_segment(&host);
    let short_host: String = host_clean.chars().take(12).collect();
    let generated = format!("{short_host}-{suffix}");
    if let Some(path) = id_file {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(path, format!("{generated}\n"));
    }
    generated
}

fn pick_remote_port() -> u16 {
    let mut bytes = [0u8; 2];
    let _ = getrandom::fill(&mut bytes);
    let n = u16::from_le_bytes(bytes);
    32_000 + (n % 26_000)
}

fn parse_target_from_json(raw: &str) -> Result<RemoteAgyTarget, String> {
    let value: Value =
        serde_json::from_str(raw).map_err(|err| format!("远程 VPS 配置 JSON 解析失败: {err}"))?;
    let target_val = value.get("remote").unwrap_or(&value);
    parse_remote_target(target_val)
}

/// 拆分 `agy` 原始 argv：分离 `-p <prompt>` 中的 prompt 与其余标志。
fn split_agy_args_and_prompt(raw: &[String]) -> (Vec<String>, String) {
    if let Some(pos) = raw.iter().rposition(|a| a == "-p") {
        if pos + 1 < raw.len() {
            let mut flags = raw[..=pos].to_vec();
            let prompt = raw[pos + 1].clone();
            if pos + 2 < raw.len() {
                flags.extend_from_slice(&raw[pos + 2..]);
            }
            return (flags, prompt);
        }
    }
    if let Some((last, rest)) = raw.split_last() {
        return (rest.to_vec(), last.clone());
    }
    (Vec::new(), String::new())
}

pub async fn run_ssh_script(
    target: &RemoteAgyTarget,
    script: &str,
    timeout: Duration,
) -> Result<(i32, String, String), String> {
    let mut args = build_ssh_base_args(target);
    args.push(target.ssh_target.clone());
    args.push("--".to_string());
    args.push("sh".to_string());
    args.push("-s".to_string());

    let mut child = Command::new(ssh_bin())
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env_remove("MULTICC_AGY_REMOTE_ACCOUNT_JSON")
        .env_remove("MULTICC_DATA_ROOT")
        .env_remove("MULTICC_HOST_EXEC_IDENTITY")
        .env_remove("MULTICC_ROUTER_CAPABILITY")
        .spawn()
        .map_err(|err| format!("无法启动 SSH 客户端 ({}): {err}", ssh_bin()))?;

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(script.as_bytes()).await;
        let _ = stdin.write_all(b"\n").await;
        drop(stdin);
    }

    let output = tokio::time::timeout(timeout, child.wait_with_output())
        .await
        .map_err(|_| "SSH 连接超时，请检查网络、SSH 密钥或 VPS 状态".to_string())?
        .map_err(|err| format!("等待 SSH 返回失败: {err}"))?;

    Ok((
        output.status.code().unwrap_or(1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    ))
}

/// Either the existing-session check resolved `$multicc_workspace`, or this turn creates
/// the directory and resolves it here; registration and the result marker then both read
/// the one absolute path the remote actually reported.
fn compose_bootstrap_script(
    check: Option<&str>,
    bootstrap: &str,
    ws_expr: &str,
    touch: &str,
) -> String {
    let prologue = match check {
        Some(check) => format!("{check}\n{bootstrap}\n"),
        None => format!(
            "set -e\n{bootstrap}\nmkdir -p {ws_expr}\ncd {ws_expr}\nmulticc_workspace=\"$(pwd)\"\n"
        ),
    };
    format!("{prologue}{touch}printf '{REMOTE_WS_MARKER}%s\\n' \"$multicc_workspace\"\n")
}

async fn bootstrap_remote_workspace(
    target: &RemoteAgyTarget,
    remote_ws_rel_or_abs: &str,
    existing: Option<(&str, bool)>,
    record: &RemoteWorkspaceRecord,
) -> Result<String, String> {
    let ws_expr = if remote_ws_rel_or_abs.starts_with('/') {
        posix_shell_quote(remote_ws_rel_or_abs)
    } else {
        format!("\"$HOME/\"{}", posix_shell_quote(remote_ws_rel_or_abs))
    };
    let bootstrap = if target.host_account_id.is_some() {
        String::new()
    } else {
        build_remote_bootstrap_script(target.remote_home.as_deref())
    };
    let check = existing.map(|(expected_path, require_contents)| {
        mutagen_session::remote_workspace_check_script(
            target,
            remote_ws_rel_or_abs,
            expected_path,
            require_contents,
        )
    });
    let full_script = compose_bootstrap_script(
        check.as_deref(),
        &bootstrap,
        &ws_expr,
        &remote_gc::touch_script(record),
    );

    let (code, stdout, stderr) =
        run_ssh_script(target, &full_script, Duration::from_secs(30)).await?;
    if code != 0 {
        let detail = stderr.trim();
        let detail = if detail.is_empty() {
            stdout.trim()
        } else {
            detail
        };
        return Err(format!(
            "远端 VPS 引导失败（exit {code}）: {}",
            if detail.is_empty() {
                if target.host_account_id.is_some() {
                    "请确认已配置免密 SSH 且远端工作区目录可写"
                } else {
                    "请确认已配置免密 SSH 且远端已安装 Node.js"
                }
            } else {
                detail
            }
        ));
    }

    for line in stdout.lines().rev() {
        if let Some(path) = line.strip_prefix(REMOTE_WS_MARKER) {
            let trimmed = path.trim();
            if !trimmed.is_empty() {
                return Ok(trimmed.to_string());
            }
        }
    }
    if existing.is_some() {
        return Err("远端 SSH 引导未返回 Mutagen 工作区绝对路径".into());
    }
    Ok(remote_ws_rel_or_abs.to_string())
}

async fn probe_mutagen_version(bin: &str) -> Option<String> {
    let out = tokio::time::timeout(
        Duration::from_secs(5),
        Command::new(bin)
            .arg("version")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !out.status.success() {
        return None;
    }
    let ver = String::from_utf8_lossy(&out.stdout).trim().to_string();
    Some(if ver.is_empty() {
        "installed".to_string()
    } else {
        ver.lines().next().unwrap_or("installed").trim().to_string()
    })
}

async fn check_mutagen_available() -> Result<(), String> {
    let bin = mutagen_bin();
    match probe_mutagen_version(&bin).await {
        Some(_) => Ok(()),
        None => Err(
            "本机未检测到 mutagen。请在「Provider 配置 → 反重力账号」点击「一键安装 Mutagen」（将自动下载到 ~/.multicc/bin/mutagen/），或将该远程 VPS 账号切换为「纯远程 MCP（零落盘）」模式。".to_string(),
        ),
    }
}

/// 探测本机 Mutagen 安装状态（优先检测 MultiCC 托管版 `~/.multicc/bin/mutagen/`）。
pub async fn mutagen_status_for(home: Option<&Path>) -> Value {
    let managed_ready = home.is_some_and(has_complete_managed_install);
    let bin = resolve_mutagen_bin(home);
    let version = probe_mutagen_version(&bin).await;
    let installed = version.is_some();
    json!({
        "installed": installed,
        "managed": installed && managed_ready,
        "path": if installed { json!(bin) } else { Value::Null },
        "version": version.map_or(Value::Null, |v| json!(v)),
        "targetVersion": MUTAGEN_VERSION,
    })
}

pub async fn mutagen_status() -> Value {
    mutagen_status_for(home_dir().as_deref()).await
}

/// 按需下载官方 Mutagen 压缩包并安装到 `<home>/.multicc/bin/mutagen/`（不打进 MultiCC 安装包）。
pub async fn install_managed_mutagen_to(
    home: &Path,
    base_url_override: Option<&str>,
) -> Result<Value, String> {
    let _guard = mutagen_install_lock().lock().await;

    let asset = release_asset_for(std::env::consts::OS, std::env::consts::ARCH)?;
    let env_base = std::env::var("MULTICC_MUTAGEN_DOWNLOAD_BASE").ok();
    let url = asset.download_url(base_url_override.or(env_base.as_deref()));

    let target_dir = managed_mutagen_dir(home);
    tokio::fs::create_dir_all(&target_dir)
        .await
        .map_err(|err| format!("无法创建 Mutagen 托管目录: {err}"))?;

    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let staging_dir = target_dir.join(format!(".staging-{}-{nonce}", std::process::id()));
    tokio::fs::create_dir_all(&staging_dir)
        .await
        .map_err(|err| format!("无法创建临时解压目录: {err}"))?;

    let result: Result<Value, String> = async {
        // 允许走本机系统/环境变量 HTTP(S)_PROXY，方便国内环境通过代理下载 GitHub Release。
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(300))
            .build()
            .map_err(|err| format!("初始化下载客户端失败: {err}"))?;

        let resp = client
            .get(&url)
            .header("User-Agent", "MultiCC-Mutagen-Installer")
            .send()
            .await
            .map_err(|err| format!("下载 Mutagen 失败（{url}）: {err}"))?;
        if !resp.status().is_success() {
            return Err(format!(
                "下载 Mutagen 失败（HTTP {}，{url}）",
                resp.status().as_u16()
            ));
        }

        let archive_path = staging_dir.join(asset.filename);
        let bytes = resp
            .bytes()
            .await
            .map_err(|err| format!("读取 Mutagen 安装包失败: {err}"))?;
        tokio::fs::write(&archive_path, &bytes)
            .await
            .map_err(|err| format!("写入 Mutagen 临时文件失败: {err}"))?;

        let extract_out = if asset.is_zip {
            Command::new("powershell")
                .args([
                    "-NoProfile",
                    "-Command",
                    &format!(
                        "Expand-Archive -Force -LiteralPath '{}' -DestinationPath '{}'",
                        archive_path.display(),
                        staging_dir.display()
                    ),
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .output()
                .await
                .map_err(|err| format!("调用 PowerShell 解压 zip 失败: {err}"))?
        } else {
            Command::new("tar")
                .arg("-xzf")
                .arg(&archive_path)
                .arg("-C")
                .arg(&staging_dir)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .output()
                .await
                .map_err(|err| format!("调用 tar 解压失败: {err}"))?
        };
        if !extract_out.status.success() {
            let detail = String::from_utf8_lossy(&extract_out.stderr);
            return Err(format!("解压 Mutagen 安装包失败: {}", detail.trim()));
        }

        let bin_name = executable_name(cfg!(windows));
        let staged_bin = staging_dir.join(bin_name);
        let staged_agents = staging_dir.join("mutagen-agents.tar.gz");
        if !staged_bin.is_file() || !staged_agents.is_file() {
            return Err(format!(
                "解压结果缺少必要文件（需要 {bin_name} 与 mutagen-agents.tar.gz）"
            ));
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&staged_bin, std::fs::Permissions::from_mode(0o755));
        }

        // 先试跑 version 验证二进制与本机架构匹配。
        let version = probe_mutagen_version(&staged_bin.to_string_lossy())
            .await
            .ok_or_else(|| {
                "下载的 Mutagen 二进制无法在本机运行，请检查系统架构或手动安装".to_string()
            })?;

        let final_bin = managed_mutagen_bin(home);
        let final_agents = managed_mutagen_agents(home);
        tokio::fs::rename(&staged_agents, &final_agents)
            .await
            .map_err(|err| format!("落盘 mutagen-agents.tar.gz 失败: {err}"))?;
        tokio::fs::rename(&staged_bin, &final_bin)
            .await
            .map_err(|err| format!("落盘 {bin_name} 失败: {err}"))?;

        Ok(json!({
            "installed": true,
            "managed": true,
            "path": final_bin.to_string_lossy(),
            "version": version,
            "targetVersion": MUTAGEN_VERSION,
        }))
    }
    .await;

    let _ = tokio::fs::remove_dir_all(&staging_dir).await;
    result
}

pub async fn install_managed_mutagen() -> Result<Value, String> {
    let home =
        home_dir().ok_or_else(|| "无法定位 HOME 目录，无法安装托管版 Mutagen".to_string())?;
    install_managed_mutagen_to(&home, None).await
}

#[cfg(unix)]
fn resolve_real_binary(name: &str, exclude_dir: &Path) -> String {
    if name == "ssh" {
        if let Ok(explicit) = std::env::var("MULTICC_SSH_BIN") {
            let trimmed = explicit.trim();
            if !trimmed.is_empty() && !Path::new(trimmed).starts_with(exclude_dir) {
                return trimmed.to_string();
            }
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            if dir == exclude_dir {
                continue;
            }
            let cand = dir.join(name);
            if cand.is_file() {
                return cand.to_string_lossy().into_owned();
            }
        }
    }
    format!("/usr/bin/{name}")
}

#[cfg(unix)]
fn render_mutagen_ssh_wrapper(real_ssh: &str, routes_path: &Path) -> String {
    format!(
        r#"#!/bin/sh
REAL_SSH={real_ssh}
ROUTES={routes}
PORT='22'
LOGIN=''
DEST=''
HAS_I=0
SKIP=0
EXPECT=''
for arg in "$@"; do
  if [ -n "$EXPECT" ]; then
    if [ "$EXPECT" = "p" ]; then PORT="$arg"; fi
    if [ "$EXPECT" = "l" ]; then LOGIN="$arg"; fi
    EXPECT=''
    continue
  fi
  if [ "$SKIP" -eq 1 ]; then
    if [ -z "$DEST" ]; then DEST="$arg"; fi
    continue
  fi
  case "$arg" in
    --) SKIP=1 ;;
    -p) EXPECT='p' ;;
    -p*) PORT="${{arg#-p}}" ;;
    -l) EXPECT='l' ;;
    -l*) LOGIN="${{arg#-l}}" ;;
    -i) HAS_I=1; EXPECT='skip' ;;
    -i*) HAS_I=1 ;;
    -B|-b|-c|-D|-E|-e|-F|-I|-J|-L|-m|-O|-o|-P|-Q|-R|-S|-W|-w) EXPECT='skip' ;;
    -*) ;;
    *)
      if [ -z "$DEST" ]; then DEST="$arg"; fi
      ;;
  esac
done
TARGET="$DEST"
case "$DEST" in
  *@*) ;;
  *)
    if [ -n "$LOGIN" ] && [ -n "$DEST" ]; then
      TARGET="${{LOGIN}}@${{DEST}}"
    fi
    ;;
esac
if [ "$HAS_I" -eq 0 ] && [ -n "$TARGET" ] && [ -f "$ROUTES" ]; then
  KEY_FILE=$(awk -F '\t' -v t="$TARGET" -v p="$PORT" '$1 == t && $2 == p {{ print $3; exit }}' "$ROUTES")
  if [ -n "$KEY_FILE" ] && [ -f "$KEY_FILE" ]; then
    exec "$REAL_SSH" -i "$KEY_FILE" -o IdentitiesOnly=yes -o StrictHostKeyChecking=accept-new -o BatchMode=yes "$@"
  fi
fi
exec "$REAL_SSH" "$@"
"#,
        real_ssh = posix_shell_quote(real_ssh),
        routes = posix_shell_quote(&routes_path.to_string_lossy()),
    )
}

#[cfg(unix)]
fn render_mutagen_scp_wrapper(real_scp: &str, routes_path: &Path) -> String {
    format!(
        r#"#!/bin/sh
REAL_SCP={real_scp}
ROUTES={routes}
PORT='22'
DEST=''
HAS_I=0
EXPECT=''
for arg in "$@"; do
  if [ -n "$EXPECT" ]; then
    if [ "$EXPECT" = "P" ]; then PORT="$arg"; fi
    EXPECT=''
    continue
  fi
  case "$arg" in
    -P) EXPECT='P' ;;
    -P*) PORT="${{arg#-P}}" ;;
    -i) HAS_I=1; EXPECT='skip' ;;
    -i*) HAS_I=1 ;;
    -c|-F|-J|-l|-o|-S) EXPECT='skip' ;;
    -*) ;;
    *:*)
      DEST="${{arg%%:*}}"
      ;;
  esac
done
if [ "$HAS_I" -eq 0 ] && [ -n "$DEST" ] && [ -f "$ROUTES" ]; then
  KEY_FILE=$(awk -F '\t' -v t="$DEST" -v p="$PORT" '$1 == t && $2 == p {{ print $3; exit }}' "$ROUTES")
  if [ -n "$KEY_FILE" ] && [ -f "$KEY_FILE" ]; then
    exec "$REAL_SCP" -i "$KEY_FILE" -o IdentitiesOnly=yes -o StrictHostKeyChecking=accept-new -o BatchMode=yes "$@"
  fi
fi
exec "$REAL_SCP" "$@"
"#,
        real_scp = posix_shell_quote(real_scp),
        routes = posix_shell_quote(&routes_path.to_string_lossy()),
    )
}

#[cfg(unix)]
fn prepare_mutagen_ssh_env_in(
    home: &Path,
    target: &RemoteAgyTarget,
) -> Result<Option<(PathBuf, PathBuf)>, String> {
    let Some(key_path) = target
        .ssh_identity_file
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(None);
    };
    use std::os::unix::fs::PermissionsExt;

    let data_dir = managed_mutagen_data_dir(home);
    let ssh_dir = home.join(".multicc").join("mutagen-ssh");
    std::fs::create_dir_all(&data_dir)
        .map_err(|err| format!("创建 Mutagen 数据目录失败: {err}"))?;
    std::fs::create_dir_all(&ssh_dir)
        .map_err(|err| format!("创建 Mutagen SSH 包装目录失败: {err}"))?;
    let _ = std::fs::set_permissions(&data_dir, std::fs::Permissions::from_mode(0o700));
    let _ = std::fs::set_permissions(&ssh_dir, std::fs::Permissions::from_mode(0o700));

    let routes_path = ssh_dir.join("routes.tsv");
    let port = target.ssh_port.unwrap_or(22).to_string();
    let existing = std::fs::read_to_string(&routes_path).unwrap_or_default();
    let mut lines: Vec<String> = existing
        .lines()
        .filter(|line| {
            let mut cols = line.split('\t');
            let Some(t) = cols.next() else { return false };
            let Some(p) = cols.next() else { return false };
            !(t == target.ssh_target && p == port)
        })
        .map(ToString::to_string)
        .collect();
    lines.push(format!("{}\t{}\t{}", target.ssh_target, port, key_path));
    let routes_text = format!("{}\n", lines.join("\n"));
    multicc_core::state_file::write_text_atomic(&routes_path, &routes_text, 0o600, 0o700)
        .map_err(|err| format!("写入 Mutagen SSH 密钥路由表失败: {err}"))?;

    let real_ssh = resolve_real_binary("ssh", &ssh_dir);
    let real_scp = resolve_real_binary("scp", &ssh_dir);
    let ssh_wrapper = ssh_dir.join("ssh");
    let scp_wrapper = ssh_dir.join("scp");
    multicc_core::state_file::write_text_atomic(
        &ssh_wrapper,
        &render_mutagen_ssh_wrapper(&real_ssh, &routes_path),
        0o700,
        0o700,
    )
    .map_err(|err| format!("写入 Mutagen SSH 包装脚本失败: {err}"))?;
    multicc_core::state_file::write_text_atomic(
        &scp_wrapper,
        &render_mutagen_scp_wrapper(&real_scp, &routes_path),
        0o700,
        0o700,
    )
    .map_err(|err| format!("写入 Mutagen SCP 包装脚本失败: {err}"))?;

    Ok(Some((data_dir, ssh_dir)))
}

#[cfg(not(unix))]
fn prepare_mutagen_ssh_env_in(
    _home: &Path,
    _target: &RemoteAgyTarget,
) -> Result<Option<(PathBuf, PathBuf)>, String> {
    Ok(None)
}

fn prepare_mutagen_ssh_env(target: &RemoteAgyTarget) -> Result<Option<(PathBuf, PathBuf)>, String> {
    if target.ssh_identity_file.is_none() {
        return Ok(None);
    }
    let home = home_dir()
        .ok_or_else(|| "无法定位 HOME 目录，无法配置 Mutagen SSH 借用私钥".to_string())?;
    prepare_mutagen_ssh_env_in(&home, target)
}

fn apply_mutagen_ssh_env(cmd: &mut Command, env_dirs: &Option<(PathBuf, PathBuf)>) {
    cmd.env_remove("MULTICC_ROUTER_CAPABILITY")
        .env_remove("MULTICC_DATA_ROOT")
        .env_remove("MULTICC_HOST_EXEC_IDENTITY");
    if let Some((data_dir, ssh_dir)) = env_dirs {
        cmd.env("MUTAGEN_DATA_DIRECTORY", data_dir)
            .env("MUTAGEN_SSH_PATH", ssh_dir);
    }
}

/// 连通性探针（供 `POST /api/agy/accounts/:id/test` 调用）。
pub async fn probe_remote_target(target: &RemoteAgyTarget) -> Value {
    if target.is_relay() {
        return crate::agy_relay_client::probe_relay_target(target).await;
    }
    let agy_bin = target
        .remote_agy_bin
        .as_deref()
        .unwrap_or(DEFAULT_REMOTE_AGY_BIN);
    let home_export =
        multicc_core::agy_remote::render_remote_home_export(target.remote_home.as_deref());
    let host_check = if let Some(host_id) = target
        .host_account_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let host_id_q = posix_shell_quote(host_id);
        format!(
            r#"
HOST_RUNTIME_OK=0
HOST_ACCOUNT_OK=0
HOST_KEYCHAIN_LOCKED=0
GW_BIN=""
ENV_FILE="$ORIG_HOME/.multicc/host-runtime.env"
MANIFEST="$ORIG_HOME/.multicc/host-runtime.json"
if [ -f "$ENV_FILE" ]; then
  . "$ENV_FILE" 2>/dev/null || true
  GW_BIN="${{MULTICC_HOST_GATEWAY_BIN:-}}"
fi
if [ -z "$GW_BIN" ] && [ -f "$MANIFEST" ]; then
  if command -v jq >/dev/null 2>&1; then
    GW_BIN="$(jq -r '.gatewayBin // ""' "$MANIFEST" 2>/dev/null || true)"
  elif command -v python3 >/dev/null 2>&1; then
    GW_BIN="$(python3 -c 'import json,sys; d=json.load(open(sys.argv[1],encoding="utf-8")); sys.stdout.write(str(d.get("gatewayBin") or ""))' "$MANIFEST" 2>/dev/null || true)"
  elif [ "$HAS_NODE" = "1" ]; then
    GW_BIN="$(node -e 'const fs=require("fs");const j=JSON.parse(fs.readFileSync(process.argv[1],"utf8"));process.stdout.write(String(j.gatewayBin||""));' "$MANIFEST" 2>/dev/null || true)"
  fi
fi
if [ -n "$GW_BIN" ] && [ -x "$GW_BIN" ]; then
  HOST_RUNTIME_OK=1
fi
ACCT_HOME="$ORIG_HOME/.multicc/official-accounts/agy/"{host_id_q}".home"
if [ -d "$ACCT_HOME" ]; then
  HOST_ACCOUNT_OK=1
  if [ "$(uname -s 2>/dev/null || true)" = "Darwin" ] && [ -L "$ACCT_HOME/Library/Keychains" ] && [ ! -f "$ACCT_HOME/.gemini/oauth_creds.json" ]; then
    KC_ERR="$(HOME="$ACCT_HOME" /usr/bin/security find-generic-password -s gemini -a antigravity -w 2>&1 >/dev/null; echo "EXIT=$?")"
    case "$KC_ERR" in
      *"User interaction is not allowed"*|*"EXIT=36"*) HOST_KEYCHAIN_LOCKED=1 ;;
    esac
  fi
fi
printf 'HOST_RUNTIME_OK=%s\nHOST_ACCOUNT_OK=%s\nHOST_KEYCHAIN_LOCKED=%s\n' "$HOST_RUNTIME_OK" "$HOST_ACCOUNT_OK" "$HOST_KEYCHAIN_LOCKED"
"#,
            host_id_q = host_id_q,
        )
    } else {
        String::new()
    };
    let script = format!(
        r#"{path_export}ORIG_HOME="$HOME"
{home_export}
AGY_VER="$({agy} --version 2>&1 | head -n 1 || true)"
NODE_VER="$(node -v 2>&1 | head -n 1 || true)"
HAS_AGY=0
command -v {agy} >/dev/null 2>&1 && HAS_AGY=1
HAS_NODE=0
command -v node >/dev/null 2>&1 && HAS_NODE=1
printf 'HAS_AGY=%s\nAGY_VER=%s\nHAS_NODE=%s\nNODE_VER=%s\n' "$HAS_AGY" "$AGY_VER" "$HAS_NODE" "$NODE_VER"
{host_check}"#,
        path_export = REMOTE_COMMON_PATH_EXPORT,
        home_export = home_export,
        agy = posix_shell_quote(agy_bin),
        host_check = host_check,
    );

    let mutagen_needed = target.file_mode == FILE_MODE_MUTAGEN;
    let mutagen_ok = if mutagen_needed {
        check_mutagen_available().await.is_ok()
    } else {
        true
    };

    let has_host_account = target
        .host_account_id
        .as_deref()
        .map(str::trim)
        .is_some_and(|s| !s.is_empty());

    match run_ssh_script(target, &script, Duration::from_secs(15)).await {
        Ok((0, stdout, _)) => {
            let mut has_agy = false;
            let mut has_node = false;
            let mut agy_version = String::new();
            let mut node_version = String::new();
            let mut host_runtime_ok = !has_host_account;
            let mut host_account_ok = !has_host_account;
            let mut host_keychain_locked = false;
            for line in stdout.lines() {
                if let Some(v) = line.strip_prefix("HAS_AGY=") {
                    has_agy = v.trim() == "1";
                } else if let Some(v) = line.strip_prefix("AGY_VER=") {
                    agy_version = v.trim().to_string();
                } else if let Some(v) = line.strip_prefix("HAS_NODE=") {
                    has_node = v.trim() == "1";
                } else if let Some(v) = line.strip_prefix("NODE_VER=") {
                    node_version = v.trim().to_string();
                } else if let Some(v) = line.strip_prefix("HOST_RUNTIME_OK=") {
                    host_runtime_ok = v.trim() == "1";
                } else if let Some(v) = line.strip_prefix("HOST_ACCOUNT_OK=") {
                    host_account_ok = v.trim() == "1";
                } else if let Some(v) = line.strip_prefix("HOST_KEYCHAIN_LOCKED=") {
                    host_keychain_locked = v.trim() == "1";
                }
            }
            let auth_ok = !host_keychain_locked;
            let node_required = !has_host_account;
            let ok = has_agy
                && (!node_required || has_node)
                && mutagen_ok
                && host_runtime_ok
                && host_account_ok
                && auth_ok;
            let mut issues = Vec::new();
            if !has_agy {
                issues.push(format!("远端未找到 `{agy_bin}` 命令"));
            }
            if node_required && !has_node {
                issues.push("远端未找到 `node`（Host-Exec MCP 桥接需要 Node.js）".to_string());
            }
            if !mutagen_ok {
                issues.push(
                    "本机未安装 `mutagen`（可执行 brew install mutagen-io/mutagen/mutagen 或切到纯远程 MCP 模式）"
                        .to_string(),
                );
            }
            if has_host_account && !host_runtime_ok {
                issues.push(
                    "未检测到远端 Host 的 MultiCC 运行时（~/.multicc/host-runtime.env / host-runtime.json 或 multicc-gateway 不可用），请确认 Host 电脑已启动 MultiCC"
                        .to_string(),
                );
            }
            if has_host_account && !host_account_ok {
                issues.push(format!(
                    "远端 Host 上未找到反重力账号（{}），请确认该账号未被删除",
                    target.host_account_id.as_deref().unwrap_or("")
                ));
            }
            if host_keychain_locked {
                issues.push(
                    "远端 macOS Host 账号当前复用宿主登录钥匙串，非交互 SSH 会话无法读取凭据（User interaction is not allowed）。请在 Host 电脑的 MultiCC「反重力账号」里对该账号重新执行一次「网页授权登录」（会自动升级为独立钥匙串）后再使用"
                        .to_string(),
                );
            }
            json!({
                "ok": ok,
                "sshOk": true,
                "agyOk": has_agy,
                "agyVersion": if agy_version.is_empty() { Value::Null } else { json!(agy_version) },
                "nodeOk": has_node,
                "nodeVersion": if node_version.is_empty() { Value::Null } else { json!(node_version) },
                "mutagenNeeded": mutagen_needed,
                "mutagenOk": mutagen_ok,
                "hostRuntimeOk": host_runtime_ok,
                "hostAccountOk": host_account_ok,
                "authOk": auth_ok,
                "error": if issues.is_empty() { Value::Null } else { json!(issues.join("；")) },
            })
        }
        Ok((code, stdout, stderr)) => {
            let detail = if stderr.trim().is_empty() {
                stdout.trim()
            } else {
                stderr.trim()
            };
            json!({
                "ok": false,
                "sshOk": false,
                "agyOk": false,
                "nodeOk": false,
                "mutagenNeeded": mutagen_needed,
                "mutagenOk": mutagen_ok,
                "error": format!("SSH 连接失败（exit {code}）: {detail}"),
            })
        }
        Err(err) => json!({
            "ok": false,
            "sshOk": false,
            "agyOk": false,
            "nodeOk": false,
            "mutagenNeeded": mutagen_needed,
            "mutagenOk": mutagen_ok,
            "error": err,
        }),
    }
}

/// 入口：`multicc-gateway agy-remote-bridge --local-cwd <dir> [--machine-id <id>] [--target-json <json>] -- <agy args...>`
pub async fn serve(args: &[String]) -> i32 {
    let mut local_cwd: Option<String> = None;
    let mut machine_id_arg: Option<String> = None;
    let mut target_json_arg: Option<String> = None;
    let mut agy_args: Vec<String> = Vec::new();

    let mut idx = 0usize;
    while idx < args.len() {
        match args[idx].as_str() {
            "--local-cwd" => {
                idx += 1;
                if idx < args.len() {
                    local_cwd = Some(args[idx].clone());
                }
            }
            "--machine-id" => {
                idx += 1;
                if idx < args.len() {
                    machine_id_arg = Some(args[idx].clone());
                }
            }
            "--target-json" => {
                idx += 1;
                if idx < args.len() {
                    target_json_arg = Some(args[idx].clone());
                }
            }
            "--" => {
                agy_args.extend_from_slice(&args[idx + 1..]);
                break;
            }
            other => {
                agy_args.push(other.to_string());
            }
        }
        idx += 1;
    }

    let target_raw = target_json_arg
        .or_else(|| std::env::var("MULTICC_AGY_REMOTE_ACCOUNT_JSON").ok())
        .unwrap_or_default();
    if target_raw.trim().is_empty() {
        emit_bridge_error("缺少远端 VPS 反重力账号配置（MULTICC_AGY_REMOTE_ACCOUNT_JSON）");
        return 1;
    }
    let target = match parse_target_from_json(&target_raw) {
        Ok(target) => target,
        Err(err) => {
            emit_bridge_error(&err);
            return 1;
        }
    };

    let local_root = match local_cwd
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
    {
        Some(dir) => dir,
        None => {
            emit_bridge_error("无法解析本地工作区目录");
            return 1;
        }
    };
    let local_root_str = local_root.to_string_lossy().into_owned();
    if target.is_relay() {
        let (flags, prompt) = split_agy_args_and_prompt(&agy_args);
        return crate::agy_relay_client::serve_relay_turn(&target, &local_root, &flags, &prompt)
            .await;
    }
    let machine_id = resolve_or_create_machine_id(machine_id_arg.as_deref());
    let remote_ws_rel = remote_workspace_rel_or_abs(
        target.remote_workspace_base.as_deref(),
        &machine_id,
        &local_root_str,
    );
    let session_name = mutagen_session_name(&machine_id, &local_root_str);
    let record = RemoteWorkspaceRecord {
        hash: workspace_hash(&local_root_str),
        local_root: local_root_str.clone(),
        session_name: if target.file_mode == FILE_MODE_MUTAGEN {
            session_name.clone()
        } else {
            String::new()
        },
        last_used_at: remote_gc::now_secs(),
    };
    let (remote_abs_ws, mutagen_session) = if target.file_mode == FILE_MODE_MUTAGEN {
        if let Err(err) = check_mutagen_available().await {
            emit_bridge_result_error(&err, AGY_WORKSPACE_SYNC_ERROR);
            return 1;
        }
        match mutagen_session::initialize(
            &target,
            &session_name,
            &local_root,
            &remote_ws_rel,
            &record,
        )
        .await
        {
            Ok((ws, session)) => (ws, Some(session)),
            Err(err) => {
                emit_bridge_result_error(&err, AGY_WORKSPACE_SYNC_ERROR);
                return 1;
            }
        }
    } else {
        match bootstrap_remote_workspace(&target, &remote_ws_rel, None, &record).await {
            Ok(ws) => (ws, None),
            Err(err) => {
                emit_bridge_error(&err);
                return 1;
            }
        }
    };

    let token = match generate_token() {
        Ok(t) => t,
        Err(err) => {
            emit_bridge_error(&err);
            return 1;
        }
    };

    let flush_hook: Option<AsyncHook> = mutagen_session.as_ref().map(|session| {
        let session = session.clone();
        let hook: AsyncHook = Arc::new(move || {
            let session = session.clone();
            Box::pin(async move { session.flush().await })
        });
        hook
    });

    let local_router = crate::cli_relay_client::LocalRouterConfig::from_env();
    let router_proxy = if let Some(config) = local_router.clone() {
        match crate::agy_router_proxy::start(config).await {
            Ok(proxy) => Some(proxy),
            Err(err) => {
                emit_bridge_error(&err);
                return 1;
            }
        }
    } else {
        None
    };

    let (local_addr, server_handle) = match start_host_exec_server_with_router(
        HostExecServerConfig {
            data_root: None,
            local_root: local_root.clone(),
            remote_root: remote_abs_ws.clone(),
            file_mode: target.file_mode.clone(),
            token: token.clone(),
            before_exec: flush_hook.clone(),
            after_exec: flush_hook,
            secrets: Some(secrets::host_exec_secrets_from_env()),
            router: router_proxy
                .as_ref()
                .map(|proxy| crate::host_exec::HostExecRouter {
                    base_url: format!("http://{}", proxy.addr),
                    capability: proxy.token.clone(),
                }),
        },
        local_router,
    )
    .await
    {
        Ok(pair) => pair,
        Err(err) => {
            emit_bridge_error(&err);
            return 1;
        }
    };

    let (flags, prompt) = split_agy_args_and_prompt(&agy_args);
    let remote_agy_bin = target
        .remote_agy_bin
        .as_deref()
        .unwrap_or(DEFAULT_REMOTE_AGY_BIN);

    // 反向隧道远端监听端口（测试可通过 MULTICC_REMOTE_TUNNEL_PORT 固定或覆盖）。
    let remote_port = std::env::var("MULTICC_REMOTE_TUNNEL_PORT")
        .ok()
        .and_then(|v| v.parse::<u16>().ok())
        .filter(|&p| p >= 1)
        .unwrap_or_else(pick_remote_port);

    // 在单元测试无真实 sshd 隧道场景下允许直连本机环回端口，生产环境始终走 127.0.0.1:<remote_port>。
    let host_exec_url = if std::env::var("MULTICC_REMOTE_DIRECT_LOOPBACK").as_deref() == Ok("1") {
        format!("http://127.0.0.1:{}", local_addr.port())
    } else {
        format!("http://127.0.0.1:{remote_port}")
    };

    let router_port = router_proxy.as_ref().map(|_| {
        let mut port = pick_remote_port();
        while port == remote_port {
            port = pick_remote_port();
        }
        port
    });
    let router_url = router_proxy.as_ref().zip(router_port).map(|(proxy, port)| {
        let actual_port = if std::env::var("MULTICC_REMOTE_DIRECT_LOOPBACK").as_deref() == Ok("1") {
            proxy.addr.port()
        } else {
            port
        };
        format!("http://127.0.0.1:{actual_port}")
    });

    // 出口代理完全由远端 Host（VPS 上的 MultiCC）通过 `agy-host-exec` 本地解析与注入，
    // Client 侧仅转发 host_exec 和受限 Router 流量，VPS 普通出口不绕回开发机。
    let remote_script = build_remote_agy_exec_command(&RemoteExecSpec {
        remote_agy_bin,
        remote_home: target.remote_home.as_deref(),
        host_account_id: target.host_account_id.as_deref(),
        remote_workspace_path: &remote_abs_ws,
        local_root: &local_root_str,
        local_os: std::env::consts::OS,
        file_mode: &target.file_mode,
        host_exec_url: &host_exec_url,
        host_exec_token: &token,
        router: router_proxy
            .as_ref()
            .zip(router_url.as_deref())
            .map(|(proxy, url)| RemoteRouterEnv {
                base_url: url,
                capability: &proxy.token,
                session_id: &proxy.config.session_id,
                turn_id: &proxy.config.turn_id,
                origin_dispatch_id: &proxy.config.origin_dispatch_id,
                image_bridge: &proxy.config.image_bridge,
            }),
        agy_args: &flags,
        prompt: &prompt,
    });

    let mut ssh_args = build_ssh_base_args(&target);
    ssh_args.push("-o".to_string());
    ssh_args.push("ExitOnForwardFailure=yes".to_string());
    ssh_args.push("-R".to_string());
    ssh_args.push(format!(
        "127.0.0.1:{remote_port}:127.0.0.1:{}",
        local_addr.port()
    ));
    if let Some((proxy, port)) = router_proxy.as_ref().zip(router_port) {
        ssh_args.push("-R".to_string());
        ssh_args.push(format!("127.0.0.1:{port}:127.0.0.1:{}", proxy.addr.port()));
    }
    ssh_args.push(target.ssh_target.clone());
    ssh_args.push("--".to_string());
    ssh_args.push("sh".to_string());
    ssh_args.push("-s".to_string());

    let mut child = match Command::new(ssh_bin())
        .args(&ssh_args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env_remove("MULTICC_AGY_REMOTE_ACCOUNT_JSON")
        .env_remove("MULTICC_DATA_ROOT")
        .env_remove("MULTICC_HOST_EXEC_IDENTITY")
        .env_remove("MULTICC_ROUTER_CAPABILITY")
        .spawn()
    {
        Ok(c) => c,
        Err(err) => {
            server_handle.abort();
            emit_bridge_error(&format!("无法启动 SSH 反向隧道: {err}"));
            return 1;
        }
    };

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(remote_script.as_bytes()).await;
        let _ = stdin.write_all(b"\n").await;
        drop(stdin);
    }

    let child_stdout = child.stdout.take();
    let child_stderr = child.stderr.take();

    let stderr_task = tokio::spawn(async move {
        let mut collected = String::new();
        if let Some(err_stream) = child_stderr {
            let mut reader = BufReader::new(err_stream).lines();
            let mut out = tokio::io::stderr();
            while let Ok(Some(line)) = reader.next_line().await {
                let _ = out.write_all(line.as_bytes()).await;
                let _ = out.write_all(b"\n").await;
                if collected.len() < 4096 {
                    if !collected.is_empty() {
                        collected.push('\n');
                    }
                    collected.push_str(&line);
                }
            }
        }
        collected
    });

    let mut saw_result_event = false;
    if let Some(out_stream) = child_stdout {
        let mut reader = BufReader::new(out_stream).lines();
        let mut out = tokio::io::stdout();
        while let Ok(Some(line)) = reader.next_line().await {
            if !saw_result_event && line.contains("\"event\"") && line.contains("\"result\"") {
                if let Ok(v) = serde_json::from_str::<Value>(&line) {
                    if v.get("event").and_then(Value::as_str) == Some("result") {
                        saw_result_event = true;
                    }
                }
            }
            let _ = out.write_all(line.as_bytes()).await;
            let _ = out.write_all(b"\n").await;
            let _ = out.flush().await;
        }
    }

    let status_code = match child.wait().await {
        Ok(status) => status.code().unwrap_or(1),
        Err(_) => 1,
    };
    let stderr_tail = stderr_task.await.unwrap_or_default();

    if let Some(session) = mutagen_session.as_ref() {
        if let Err(err) = session.flush().await {
            eprintln!("[agy-remote-bridge] post-turn mutagen flush warning: {err}");
        }
    }

    server_handle.abort();
    drop(router_proxy);

    // Reclaiming idle replicas runs after the turn has fully delivered its result, so a
    // slow or failing sweep can never degrade the turn itself.
    if let Err(err) = remote_gc::maybe_sweep(
        &target,
        &remote_abs_ws,
        mutagen_session
            .as_ref()
            .map(mutagen_session::ActiveSession::cli),
    )
    .await
    {
        eprintln!("[agy-remote-bridge] remote workspace sweep warning: {err}");
    }

    if status_code != 0 && !saw_result_event {
        let detail = stderr_tail.trim();
        let message = if detail.is_empty() {
            format!("远端 VPS agy 执行异常退出（exit {status_code}）")
        } else {
            format!("远端 VPS agy 执行异常（exit {status_code}）：{detail}")
        };
        emit_bridge_error(&message);
    }

    status_code
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use axum::routing::get;
    use axum::Router;
    use std::os::unix::fs::PermissionsExt;

    #[tokio::test]
    async fn bootstrap_creates_the_workspace_and_registers_it_outside_the_synced_root() {
        let home = std::env::temp_dir().join(format!(
            "multicc-bootstrap-compose-{}-{}",
            std::process::id(),
            remote_gc::now_secs()
        ));
        std::fs::create_dir_all(&home).unwrap();
        let local_root = "/Users/me/it's mine/app";
        let machine = "mac-a";
        let remote_ws_rel = remote_workspace_rel_or_abs(None, machine, local_root);
        let record = RemoteWorkspaceRecord {
            hash: workspace_hash(local_root),
            local_root: local_root.to_string(),
            session_name: mutagen_session_name(machine, local_root),
            last_used_at: 1_700_000_000,
        };
        let script = compose_bootstrap_script(
            None,
            "",
            &format!("\"$HOME/\"{}", posix_shell_quote(&remote_ws_rel)),
            &remote_gc::touch_script(&record),
        );

        let out = std::process::Command::new("sh")
            .args(["-c", &script])
            .env("HOME", &home)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        let workspace = home.join(&remote_ws_rel);
        let registry = workspace
            .parent()
            .unwrap()
            .join(multicc_core::agy_remote::REMOTE_WORKSPACE_REGISTRY_DIR);
        let registered = std::fs::read_to_string(registry.join(format!("{}.json", record.hash)));
        let synced_entries = std::fs::read_dir(&workspace).map(|dir| dir.count());
        std::fs::remove_dir_all(&home).unwrap();

        assert_eq!(out.status.code(), Some(0));
        // The marker reports the resolved absolute path, not the `$HOME`-relative form.
        assert_eq!(
            stdout.trim(),
            format!("{REMOTE_WS_MARKER}{}", workspace.to_string_lossy())
        );
        // The replica is registered one level up, so the synced root stays empty.
        assert_eq!(synced_entries.unwrap(), 0);
        assert_eq!(
            serde_json::from_str::<RemoteWorkspaceRecord>(registered.unwrap().trim()).unwrap(),
            record
        );
    }

    #[tokio::test]
    async fn install_managed_mutagen_downloads_extracts_verifies_and_activates() {
        let root = std::env::temp_dir().join(format!(
            "multicc-mutagen-install-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let src_dir = root.join("src");
        let home_dir = root.join("home");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&home_dir).unwrap();

        let fake_mutagen = src_dir.join("mutagen");
        std::fs::write(&fake_mutagen, "#!/bin/sh\necho 0.18.1-test\n").unwrap();
        std::fs::set_permissions(&fake_mutagen, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(src_dir.join("mutagen-agents.tar.gz"), b"fake-agents").unwrap();

        let asset = release_asset_for(std::env::consts::OS, std::env::consts::ARCH).unwrap();
        let archive_path = root.join(asset.filename);
        let status = std::process::Command::new("tar")
            .arg("-czf")
            .arg(&archive_path)
            .arg("-C")
            .arg(&src_dir)
            .arg("mutagen")
            .arg("mutagen-agents.tar.gz")
            .status()
            .unwrap();
        assert!(status.success());
        let archive_bytes = Arc::new(std::fs::read(&archive_path).unwrap());

        let bytes_for_route = archive_bytes.clone();
        let route_path = format!("/{}", asset.filename);
        let app = Router::new().route(
            &route_path,
            get(move || {
                let b = bytes_for_route.clone();
                async move { b.as_ref().clone() }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        // Before install, managed directory is absent.
        assert!(!has_complete_managed_install(&home_dir));

        let base = format!("http://{addr}");
        let installed = install_managed_mutagen_to(&home_dir, Some(&base))
            .await
            .unwrap();
        assert_eq!(installed["installed"], true);
        assert_eq!(installed["managed"], true);
        assert_eq!(installed["version"], "0.18.1-test");
        assert!(has_complete_managed_install(&home_dir));

        let st = mutagen_status_for(Some(&home_dir)).await;
        assert_eq!(st["installed"], true);
        assert_eq!(st["managed"], true);
        assert_eq!(st["version"], "0.18.1-test");

        srv.abort();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn mutagen_ssh_wrapper_injects_borrowed_key_for_matching_target_and_port() {
        let root = std::env::temp_dir().join(format!(
            "multicc-mutagen-ssh-wrap-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let home = root.join("home");
        let bin_dir = root.join("bin");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&bin_dir).unwrap();

        let key_file = root.join("agy-test.key");
        std::fs::write(&key_file, "FAKE-KEY\n").unwrap();

        let fake_real_ssh = bin_dir.join("fake-real-ssh");
        std::fs::write(&fake_real_ssh, "#!/bin/sh\nprintf '%s\\n' \"$*\"\n").unwrap();
        std::fs::set_permissions(&fake_real_ssh, std::fs::Permissions::from_mode(0o755)).unwrap();

        let target = parse_remote_target(&json!({
            "transport": "ssh",
            "sshTarget": "Zhuanz@ssh-api.example.com",
            "sshPort": 32303,
            "sshIdentityFile": key_file.to_string_lossy(),
            "fileMode": "mutagen",
        }))
        .unwrap();

        let (data_dir, ssh_dir) = prepare_mutagen_ssh_env_in(&home, &target)
            .unwrap()
            .expect("expected isolated mutagen dirs");
        assert!(data_dir.ends_with(".multicc/mutagen-data"));
        assert!(ssh_dir.ends_with(".multicc/mutagen-ssh"));

        let routes_path = ssh_dir.join("routes.tsv");
        assert_eq!(
            std::fs::metadata(&routes_path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );

        // Rewrite wrapper pointing to fake_real_ssh so we can inspect injected args deterministically.
        let wrapper = ssh_dir.join("ssh");
        let scp_wrapper = ssh_dir.join("scp");
        std::fs::write(
            &wrapper,
            render_mutagen_ssh_wrapper(&fake_real_ssh.to_string_lossy(), &routes_path),
        )
        .unwrap();
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(
            &scp_wrapper,
            render_mutagen_scp_wrapper(&fake_real_ssh.to_string_lossy(), &routes_path),
        )
        .unwrap();
        std::fs::set_permissions(&scp_wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();

        // 1) user@host + -p port style
        let out1 = std::process::Command::new(&wrapper)
            .args([
                "-o",
                "ConnectTimeout=10",
                "-p",
                "32303",
                "Zhuanz@ssh-api.example.com",
                "--",
                "echo",
                "ok",
            ])
            .output()
            .unwrap();
        assert!(out1.status.success());
        let args1 = String::from_utf8_lossy(&out1.stdout);
        assert!(
            args1.contains(&format!("-i {}", key_file.display())),
            "expected -i injected: {args1}"
        );
        assert!(args1.contains("IdentitiesOnly=yes"));
        assert!(args1.contains("StrictHostKeyChecking=accept-new"));

        // 2) Mutagen `-l user -p port host` style
        let out2 = std::process::Command::new(&wrapper)
            .args(["-l", "Zhuanz", "-p", "32303", "ssh-api.example.com", "sh"])
            .output()
            .unwrap();
        assert!(out2.status.success());
        let args2 = String::from_utf8_lossy(&out2.stdout);
        assert!(
            args2.contains(&format!("-i {}", key_file.display())),
            "expected -i injected for -l user style: {args2}"
        );

        // 3) Unregistered host passes through untouched without -i
        let out3 = std::process::Command::new(&wrapper)
            .args(["-p", "22", "other@host.test", "echo", "hi"])
            .output()
            .unwrap();
        assert!(out3.status.success());
        let args3 = String::from_utf8_lossy(&out3.stdout);
        assert!(
            !args3.contains("-i "),
            "unexpected -i for foreign host: {args3}"
        );

        // 4) scp -P 32303 local Zhuanz@ssh-api.example.com:/tmp/file
        let out4 = std::process::Command::new(&scp_wrapper)
            .args(["-P", "32303", "/tmp/a", "Zhuanz@ssh-api.example.com:/tmp/b"])
            .output()
            .unwrap();
        assert!(out4.status.success());
        let args4 = String::from_utf8_lossy(&out4.stdout);
        assert!(
            args4.contains(&format!("-i {}", key_file.display())),
            "expected -i injected for scp: {args4}"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn probe_remote_target_reports_locked_macos_host_keychain() {
        let _guard = crate::egress_runtime::TEST_ENV_LOCK.lock().await;
        let root = std::env::temp_dir().join(format!(
            "multicc-probe-keychain-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let fake_ssh = root.join("fake-ssh");
        std::fs::write(
            &fake_ssh,
            "#!/bin/sh\ncat >/dev/null\nprintf 'HAS_AGY=1\\nAGY_VER=1.5.20\\nHAS_NODE=1\\nNODE_VER=v22.0.0\\nHOST_RUNTIME_OK=1\\nHOST_ACCOUNT_OK=1\\nHOST_KEYCHAIN_LOCKED=1\\n'\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake_ssh, std::fs::Permissions::from_mode(0o755)).unwrap();

        let prev_ssh = std::env::var_os("MULTICC_SSH_BIN");
        std::env::set_var("MULTICC_SSH_BIN", &fake_ssh);
        let target = parse_remote_target(&json!({
            "transport": "ssh",
            "sshTarget": "pan@example.test",
            "sshPort": 28295,
            "fileMode": "remote_mcp",
            "hostAccountId": "b06e5a5d56ee047a",
        }))
        .unwrap();
        let res = probe_remote_target(&target).await;
        if let Some(prev) = prev_ssh {
            std::env::set_var("MULTICC_SSH_BIN", prev);
        } else {
            std::env::remove_var("MULTICC_SSH_BIN");
        }
        let _ = std::fs::remove_dir_all(&root);

        assert_eq!(res["ok"], json!(false));
        assert_eq!(res["sshOk"], json!(true));
        assert_eq!(res["hostRuntimeOk"], json!(true));
        assert_eq!(res["hostAccountOk"], json!(true));
        assert_eq!(res["authOk"], json!(false));
        assert!(res["error"]
            .as_str()
            .is_some_and(|e| e.contains("宿主登录钥匙串") && e.contains("网页授权登录")));
    }

    #[tokio::test]
    async fn probe_remote_target_host_mode_succeeds_without_node() {
        let _guard = crate::egress_runtime::TEST_ENV_LOCK.lock().await;
        let root = std::env::temp_dir().join(format!(
            "multicc-probe-no-node-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let captured_script = root.join("probe-script.sh");
        let fake_ssh = root.join("fake-ssh");
        std::fs::write(
            &fake_ssh,
            format!(
                "#!/bin/sh\ncat > {}\nprintf 'HAS_AGY=1\\nAGY_VER=1.5.20\\nHAS_NODE=0\\nNODE_VER=\\nHOST_RUNTIME_OK=1\\nHOST_ACCOUNT_OK=1\\nHOST_KEYCHAIN_LOCKED=0\\n'\n",
                posix_shell_quote(&captured_script.to_string_lossy())
            ),
        )
        .unwrap();
        std::fs::set_permissions(&fake_ssh, std::fs::Permissions::from_mode(0o755)).unwrap();

        let prev_ssh = std::env::var_os("MULTICC_SSH_BIN");
        std::env::set_var("MULTICC_SSH_BIN", &fake_ssh);
        let target = parse_remote_target(&json!({
            "transport": "ssh",
            "sshTarget": "pan@example.test",
            "sshPort": 28295,
            "fileMode": "remote_mcp",
            "hostAccountId": "b06e5a5d56ee047a",
        }))
        .unwrap();
        let res = probe_remote_target(&target).await;
        if let Some(prev) = prev_ssh {
            std::env::set_var("MULTICC_SSH_BIN", prev);
        } else {
            std::env::remove_var("MULTICC_SSH_BIN");
        }
        let script = std::fs::read_to_string(&captured_script).unwrap();
        let _ = std::fs::remove_dir_all(&root);

        assert!(script.contains("host-runtime.env"));
        assert!(script.contains("command -v jq"));
        assert!(script.contains("command -v python3"));
        assert_eq!(res["ok"], json!(true));
        assert_eq!(res["sshOk"], json!(true));
        assert_eq!(res["agyOk"], json!(true));
        assert_eq!(res["nodeOk"], json!(false));
        assert_eq!(res["hostRuntimeOk"], json!(true));
        assert_eq!(res["hostAccountOk"], json!(true));
        assert_eq!(res["authOk"], json!(true));
        assert_eq!(res["error"], Value::Null);
    }
}
