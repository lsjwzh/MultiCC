//! 远端 VPS `agy` 承载配置、工作区映射、Mutagen 忽略规则与远端命令构造。
//!
//! 设计目标：
//! - 多台本地开发机（A / B / C）无需安装 `agy`，并发共用同一 VPS 上的同一个 `agy` 账号；
//! - 按 `<machine_id>/<workspace_hash>` 在 VPS 隔离纯源码目录，构建产物（`node_modules`、
//!   `target/` 等）留在本地真机；
//! - 远端 `agy` 禁用内置 `command(*)`（通过官方 `--settings` deny 规则），全部终端命令
//!   通过 `multicc_host_exec` stdio MCP 经反向隧道回连真机执行；
//! - 凭据（`MULTICC_HOST_EXEC_TOKEN` / URL）仅走环境变量不落盘，多机共用同一
//!   `mcp_config.json` 绝不串机。

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub const FILE_MODE_MUTAGEN: &str = "mutagen";
pub const FILE_MODE_REMOTE_MCP: &str = "remote_mcp";
pub const TRANSPORT_SSH: &str = "ssh";
pub const TRANSPORT_RELAY: &str = "relay";
pub const DEFAULT_REMOTE_AGY_BIN: &str = "agy";
pub const DEFAULT_REMOTE_WORKSPACE_BASE: &str = ".multicc-remote/workspaces";
/// 非交互 SSH 登录往往只有 `/usr/bin:/bin:/usr/sbin:/sbin`，补齐 macOS Homebrew 与用户本地 bin 目录，
/// 确保无需修改远端 `~/.zshenv` 即可找到 `agy` 与 `node`。
pub const REMOTE_COMMON_PATH_EXPORT: &str =
    "export PATH=\"$HOME/.local/bin:/opt/homebrew/bin:/usr/local/bin:$PATH\"; ";

/// 纯源码同步默认忽略规则：排除大体积依赖、构建产物与二进制，确保跨网只同步纯源码。
pub const DEFAULT_MUTAGEN_IGNORES: &[&str] = &[
    "node_modules",
    "target",
    "native/target",
    "dist",
    "build",
    ".next",
    ".nuxt",
    ".venv",
    "venv",
    "__pycache__",
    ".multicc-worktrees",
    ".DS_Store",
    "*.apk",
    "*.ipa",
    "*.node",
    "*.dylib",
    "*.so",
    "*.dll",
    "*.exe",
    "*.zip",
    "*.tar.gz",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteAgyTarget {
    /// 传输方式：`"ssh"`（默认，Host/Client SSH + Mutagen/MCP）或 `"relay"`（借道分享码 WebSocket，免 SSH）。
    #[serde(default = "default_transport")]
    pub transport: String,
    #[serde(default)]
    pub ssh_target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssh_port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssh_identity_file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_agy_bin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_home: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_workspace_base: Option<String>,
    /// 远端副本保留期（天）：`None` 用默认 14 天，`Some(0)` 关闭自动回收。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_workspace_retention_days: Option<u64>,
    #[serde(default = "default_file_mode")]
    pub file_mode: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_ignores: Vec<String>,
    /// 标准 Host/Client 分离模式：关联的远端 Host（MultiCC「多电脑」ID，供 UI 展示）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_machine_id: Option<String>,
    /// 标准 Host/Client 分离模式：远端 Host（VPS 上的 MultiCC）本地 `agy` 账号 16hex ID。
    /// 设置后，Client 侧绝不管理出口 IP；执行时由 VPS 上的 `multicc-gateway agy-host-exec`
    /// 直接读取 Host 账号 HOME 并实时解析 Host 绑定的 `chrome-proxy-launcher` 出口（fail-closed）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_account_id: Option<String>,
    /// 远端 Host 账号显示名称快照（仅用于 Client UI 展示）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_account_label: Option<String>,
    /// 远端 Host 账号绑定的出口身份名快照（仅用于 Client UI 只读展示，运行期以 Host 实时配置为准）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_egress_profile: Option<String>,
    /// 借道分享码模式：远端 MultiCC 的 `/agy-proxy/<accountId>` 地址。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relay_base_url: Option<String>,
    /// 借道分享码模式：独立可撤销凭据 `mcr1.<shareId>.<secret>`（列表接口自动脱敏不返回明文）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relay_auth_token: Option<String>,
    /// 借道分享码模式：对应的分享记录 ID（用于「复制原始导入信息」重新编码分享码）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relay_share_id: Option<String>,
}

impl RemoteAgyTarget {
    pub fn is_relay(&self) -> bool {
        self.transport == TRANSPORT_RELAY
    }

    /// 远端副本保留期（天），0 表示用户显式关闭了自动回收。
    pub fn retention_days(&self) -> u64 {
        self.remote_workspace_retention_days
            .unwrap_or(DEFAULT_REMOTE_WORKSPACE_RETENTION_DAYS)
    }

    /// 面向列表 API 的脱敏 JSON：绝不向浏览器明文回传 `relayAuthToken`，仅标出 `hasRelayToken`。
    pub fn redacted_for_list(&self) -> Value {
        let mut val = serde_json::to_value(self).unwrap_or_else(|_| json!({}));
        if let Some(obj) = val.as_object_mut() {
            let has_token = obj
                .remove("relayAuthToken")
                .and_then(|v| v.as_str().map(|s| !s.trim().is_empty()))
                .unwrap_or(false);
            if self.is_relay() {
                obj.insert("hasRelayToken".to_string(), json!(has_token));
            }
        }
        val
    }
}

fn default_transport() -> String {
    TRANSPORT_SSH.to_string()
}

fn default_file_mode() -> String {
    FILE_MODE_MUTAGEN.to_string()
}

fn reject_control_or_newline(value: &str, field: &str) -> Result<(), String> {
    if value
        .chars()
        .any(|c| c.is_control() || c == '\n' || c == '\r')
    {
        return Err(format!("{field} 包含非法控制字符"));
    }
    Ok(())
}

/// 校验并归一化远端 VPS / 借道分享 `agy` 目标配置（防 SSH 选项注入与畸形字段）。
pub fn parse_remote_target(raw: &Value) -> Result<RemoteAgyTarget, String> {
    let obj = raw
        .as_object()
        .ok_or_else(|| "remote 配置必须是 JSON 对象".to_string())?;

    let clean_opt = |key: &str, allow_spaces: bool| -> Result<Option<String>, String> {
        let Some(val) = obj.get(key).and_then(Value::as_str) else {
            return Ok(None);
        };
        let trimmed = val.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        reject_control_or_newline(trimmed, key)?;
        if !allow_spaces && trimmed.chars().any(char::is_whitespace) {
            return Err(format!("{key} 不能包含空白字符"));
        }
        Ok(Some(trimmed.to_string()))
    };

    let raw_transport = obj
        .get("transport")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let relay_base_raw = clean_opt("relayBaseUrl", false)?.or(clean_opt("baseUrl", false)?);
    let is_relay = matches!(raw_transport, Some(TRANSPORT_RELAY))
        || (raw_transport.is_none() && relay_base_raw.is_some());

    if is_relay {
        let base_raw = relay_base_raw.ok_or_else(|| {
            "借道分享缺少 relayBaseUrl（应为 http(s)://.../agy-proxy/<id>）".to_string()
        })?;
        let parsed = url::Url::parse(&base_raw)
            .map_err(|_| "借道地址 relayBaseUrl 不是合法的 http(s) URL".to_string())?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err("借道地址 relayBaseUrl 仅支持 http:// 或 https://".to_string());
        }
        let segs: Vec<&str> = parsed.path().split('/').filter(|s| !s.is_empty()).collect();
        if segs.first().copied() != Some("agy-proxy")
            || segs
                .get(1)
                .copied()
                .is_none_or(|id| !crate::account_subscription::valid_account(id))
        {
            return Err("借道地址必须指向 /agy-proxy/<16位账号ID>".to_string());
        }
        let normalized_base = format!(
            "{}/agy-proxy/{}",
            parsed.origin().ascii_serialization(),
            segs[1]
        );
        let token = clean_opt("relayAuthToken", false)?
            .or(clean_opt("authToken", false)?)
            .ok_or_else(|| "借道分享缺少安全凭据（relayAuthToken）".to_string())?;
        if !(8..=256).contains(&token.len()) || !token.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
            return Err("借道凭据格式无效".to_string());
        }
        let relay_share_id = clean_opt("relayShareId", false)?;
        let host_egress_profile = clean_opt("hostEgressProfile", true)?;
        return Ok(RemoteAgyTarget {
            transport: TRANSPORT_RELAY.to_string(),
            ssh_target: String::new(),
            ssh_port: None,
            ssh_identity_file: None,
            remote_agy_bin: None,
            remote_home: None,
            remote_workspace_base: None,
            remote_workspace_retention_days: None,
            file_mode: FILE_MODE_REMOTE_MCP.to_string(),
            extra_ignores: Vec::new(),
            host_machine_id: None,
            host_account_id: Some(segs[1].to_string()),
            host_account_label: None,
            host_egress_profile,
            relay_base_url: Some(normalized_base),
            relay_auth_token: Some(token),
            relay_share_id,
        });
    }

    if let Some(other) = raw_transport.filter(|t| *t != TRANSPORT_SSH) {
        return Err(format!(
            "不支持的 transport: {other}（仅支持 ssh 或 relay）"
        ));
    }

    let ssh_target = obj
        .get("sshTarget")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "请填写 SSH 目标（如 ubuntu@1.2.3.4 或 SSH Config 别名）".to_string())?;
    reject_control_or_newline(ssh_target, "sshTarget")?;
    if ssh_target.starts_with('-') || ssh_target.chars().any(char::is_whitespace) {
        return Err("sshTarget 不能以 '-' 开头或包含空白字符".to_string());
    }

    let ssh_port = match obj.get("sshPort") {
        None | Some(Value::Null) => None,
        Some(Value::Number(n)) => {
            let port = n
                .as_u64()
                .and_then(|p| u16::try_from(p).ok())
                .filter(|&p| p >= 1)
                .ok_or_else(|| "sshPort 必须是 1-65535 的整数".to_string())?;
            Some(port)
        }
        Some(Value::String(s)) if s.trim().is_empty() => None,
        Some(Value::String(s)) => {
            let port = s
                .trim()
                .parse::<u16>()
                .ok()
                .filter(|&p| p >= 1)
                .ok_or_else(|| "sshPort 必须是 1-65535 的整数".to_string())?;
            Some(port)
        }
        Some(_) => return Err("sshPort 必须是 1-65535 的整数".to_string()),
    };

    let ssh_identity_file = clean_opt("sshIdentityFile", true)?;
    let remote_agy_bin = clean_opt("remoteAgyBin", false)?;
    let remote_home = clean_opt("remoteHome", true)?;
    let remote_workspace_base = clean_opt("remoteWorkspaceBase", false)?;
    let remote_workspace_retention_days = parse_retention_days(obj)?;
    let host_machine_id = clean_opt("hostMachineId", false)?;
    let host_account_id = clean_opt("hostAccountId", false)?;
    if let Some(ref hid) = host_account_id {
        if !crate::account_subscription::valid_account(hid) {
            return Err("hostAccountId 必须是 16 位十六进制 Host 账号 ID".to_string());
        }
    }
    let host_account_label = clean_opt("hostAccountLabel", true)?;
    let host_egress_profile = clean_opt("hostEgressProfile", true)?;

    let file_mode = match obj
        .get("fileMode")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None | Some(FILE_MODE_MUTAGEN) => FILE_MODE_MUTAGEN.to_string(),
        Some(FILE_MODE_REMOTE_MCP) => FILE_MODE_REMOTE_MCP.to_string(),
        Some(other) => {
            return Err(format!(
                "不支持的 fileMode: {other}（仅支持 mutagen 或 remote_mcp）"
            ))
        }
    };

    let mut extra_ignores = Vec::new();
    if let Some(arr) = obj.get("extraIgnores").and_then(Value::as_array) {
        for item in arr {
            if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                reject_control_or_newline(s, "extraIgnores")?;
                extra_ignores.push(s.to_string());
            }
        }
    }

    Ok(RemoteAgyTarget {
        transport: TRANSPORT_SSH.to_string(),
        ssh_target: ssh_target.to_string(),
        ssh_port,
        ssh_identity_file,
        remote_agy_bin,
        remote_home,
        remote_workspace_base,
        remote_workspace_retention_days,
        file_mode,
        extra_ignores,
        host_machine_id,
        host_account_id,
        host_account_label,
        host_egress_profile,
        relay_base_url: None,
        relay_auth_token: None,
        relay_share_id: None,
    })
}

fn parse_retention_days(obj: &serde_json::Map<String, Value>) -> Result<Option<u64>, String> {
    let invalid = || {
        format!(
            "remoteWorkspaceRetentionDays 必须是 0-{MAX_REMOTE_WORKSPACE_RETENTION_DAYS} 的整数天（0 表示不回收）"
        )
    };
    let raw = match obj.get("remoteWorkspaceRetentionDays") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Number(n)) => n.as_u64(),
        Some(Value::String(s)) if s.trim().is_empty() => return Ok(None),
        Some(Value::String(s)) => s.trim().parse::<u64>().ok(),
        Some(_) => None,
    };
    raw.filter(|days| *days <= MAX_REMOTE_WORKSPACE_RETENTION_DAYS)
        .map(Some)
        .ok_or_else(invalid)
}

/// 单引号安全转义（POSIX sh / bash / zsh 通用）。
pub fn posix_shell_quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for ch in value.chars() {
        if ch == '\'' {
            out.push_str("'\"'\"'");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

pub fn workspace_hash(local_cwd: &str) -> String {
    let digest = Sha256::digest(local_cwd.as_bytes());
    let mut hex = String::with_capacity(12);
    for b in &digest[..6] {
        hex.push_str(&format!("{b:02x}"));
    }
    hex
}

pub fn sanitize_id_segment(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(32)
        .collect();
    if cleaned.is_empty() {
        "local".to_string()
    } else {
        cleaned
    }
}

/// 计算远端 VPS 上按 `<machine_id>/<workspace_hash>` 隔离的工作区相对或绝对路径。
pub fn remote_workspace_rel_or_abs(
    base: Option<&str>,
    machine_id: &str,
    local_cwd: &str,
) -> String {
    let root = base
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_REMOTE_WORKSPACE_BASE)
        .trim_end_matches('/');
    let mid = sanitize_id_segment(machine_id);
    let wh = workspace_hash(local_cwd);
    format!("{root}/{mid}/{wh}")
}

/// 生成稳定的 Mutagen 会话名（每台开发机每个目录唯一）。
pub fn mutagen_session_name(machine_id: &str, local_cwd: &str) -> String {
    let mid: String = sanitize_id_segment(machine_id)
        .to_ascii_lowercase()
        .chars()
        .take(12)
        .collect();
    format!("multicc-{mid}-{}", workspace_hash(local_cwd))
}

/// 远端副本登记目录名：与各 `<workspace_hash>` 同机同级，位于所有 Mutagen 同步根之外，
/// 因此登记信息既不会被同步回本地真机，也不会被 `<workspace_hash>` 的回收波及。
pub const REMOTE_WORKSPACE_REGISTRY_DIR: &str = ".multicc-registry";
/// 远端副本默认保留期：连续多少天未被任何回合使用后可回收（0 表示永不回收）。
pub const DEFAULT_REMOTE_WORKSPACE_RETENTION_DAYS: u64 = 14;
/// 保留期上限，避免把远端副本永久钉死在磁盘上又看不出是配置失误。
pub const MAX_REMOTE_WORKSPACE_RETENTION_DAYS: u64 = 3650;

/// 远端副本登记项：由本地真机在每轮引导时写入远端。
/// `last_used_at` 取本地时钟，回收判定也在本地比较，远端时钟漂移不影响结论。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteWorkspaceRecord {
    pub hash: String,
    #[serde(default)]
    pub local_root: String,
    #[serde(default)]
    pub session_name: String,
    #[serde(default)]
    pub last_used_at: u64,
}

/// `workspace_hash` 产出固定 12 位小写十六进制，回收前按同一形状复核，
/// 确保永远不会把 `.multicc-registry` 或任何人工目录当成可回收副本。
pub fn is_workspace_hash(value: &str) -> bool {
    value.len() == 12
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// 从远端工作区绝对路径 `<base>/<machine_id>/<hash>` 推出同机登记目录与该副本的哈希段。
/// 只接受绝对路径：回收永远基于远端引导实际返回的真实路径，不基于本地拼接的相对路径。
pub fn split_remote_workspace_path(remote_workspace_abs: &str) -> Option<(String, String)> {
    let (parent, hash) = remote_workspace_abs.rsplit_once('/')?;
    if !parent.starts_with('/') || parent.len() < 2 || !is_workspace_hash(hash) {
        return None;
    }
    Some((
        format!("{parent}/{REMOTE_WORKSPACE_REGISTRY_DIR}"),
        hash.to_string(),
    ))
}

/// 纯决策：挑出可回收的远端副本。
/// - 永不回收本轮正在使用的 `keep`；
/// - 永不回收 `in_use` 中仍被本地同步会话正常引用的副本；
/// - 仅回收最后使用时间早于保留期的副本；缺少时间基准（`last_used_at == 0`）的一律留待下轮补登记；
/// - `retention_days` 为 0 时整体关闭回收。
pub fn plan_remote_workspace_sweep(
    records: &[RemoteWorkspaceRecord],
    now: u64,
    retention_days: u64,
    keep: &str,
    in_use: &[String],
) -> Vec<String> {
    if retention_days == 0 {
        return Vec::new();
    }
    let cutoff = now.saturating_sub(retention_days.saturating_mul(86_400));
    records
        .iter()
        .filter(|record| {
            is_workspace_hash(&record.hash)
                && record.hash != keep
                && !in_use.iter().any(|hash| hash == &record.hash)
                && record.last_used_at > 0
                && record.last_used_at < cutoff
        })
        .map(|record| record.hash.clone())
        .collect()
}

pub fn resolve_mutagen_ignores(extra: &[String]) -> Vec<String> {
    let mut out: Vec<String> = DEFAULT_MUTAGEN_IGNORES
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    for item in extra {
        if !out.iter().any(|existing| existing == item) {
            out.push(item.clone());
        }
    }
    out
}

/// 构造传给远端 `agy --settings` 的权限 JSON：
/// - 仅禁用内置 `command(*)`，确保终端命令统一经 `host_run_command` 在用户本机执行；
/// - 放开内置 `read_file`/`write_file` 等文件工具，避免拦截 Host 侧暂存附件（如图片）或临时文件的读取。
pub fn build_remote_permissions_settings(_file_mode: &str) -> String {
    json!({
        "permissions": {
            "deny": ["command(*)"]
        }
    })
    .to_string()
}

/// 给发往远端 `agy` 的 prompt 附加清晰的执行环境说明。
pub fn wrap_remote_prompt(
    prompt: &str,
    local_root: &str,
    remote_root: &str,
    local_os: &str,
    file_mode: &str,
) -> String {
    let guidance = if file_mode == FILE_MODE_REMOTE_MCP {
        format!(
            "[Remote execution environment]\n\
You are running on a remote host, while the user's real workspace lives on their {local_os} machine at `{local_root}`.\n\
Built-in `run_command` is disabled by policy. Use `call_mcp_tool` with `ServerName: \"multicc_host_exec\"` (or the `mcp_multicc_host_exec_*` alias if exposed) to access the user's real workspace and run commands:\n\
- `host_run_command`: {{\"command\": \"<shell command>\", \"cwd\": \"<optional relative, workspace, or MultiCC-managed path>\"}}\n\
- `host_read_file`: {{\"path\": \"<relative, workspace, or MultiCC-managed path>\"}}\n\
- `host_edit_file`: {{\"path\": \"<relative, workspace, or MultiCC-managed path>\", \"old_text\": \"<exact match>\", \"new_text\": \"<replacement>\", \"replace_all\": false}}\n\
- `host_write_file`: {{\"path\": \"<relative, workspace, or MultiCC-managed path>\", \"content\": \"<utf-8 text>\"}}\n\
- `host_list_dir`: {{\"path\": \"<optional relative, workspace, or MultiCC-managed path>\"}}\n\
- `host_view_image`: {{\"path\": \"<image path on the user's real machine>\"}}\n\
Built-in file tools (`read_file`, `write_file`) remain available for staged attachments or temporary files on the remote host (e.g. inside `{remote_root}`).\n\
[End of remote execution environment]\n\n"
        )
    } else {
        format!(
            "[Remote execution environment]\n\
Your workspace files in `{remote_root}` are live-synced with the user's real {local_os} machine at `{local_root}` (source files only; build artifacts/dependencies live on the user's machine).\n\
You may use native file tools (`read_file`, `edit_file`, `write_file`, `grep_search`, `find_by_name`) directly on `{remote_root}`.\n\
Built-in `run_command` is intentionally disabled. For ALL shell, build, test, git, or local service commands, call `mcp_multicc_host_exec_host_run_command` — it automatically flushes file sync and executes on the user's real {local_os} machine.\n\
[End of remote execution environment]\n\n"
        )
    };
    let commands = "Omit `timeout_seconds` unless a hard stop is required. If a command returns a job_id, use `host_exec_poll` with that `job_id` until it finishes. Do not re-run it.";
    format!("{guidance}{commands}\n\n{prompt}")
}

/// 构造远端 `HOME` 切换与目录创建片段：
/// - 绝对路径：直接 `export HOME='/path'`；
/// - `~/...` 或相对路径（如 `.multicc-remote/agy-accounts/<id>`）：按远端登录 `$HOME` 展开；
/// - 自动 `mkdir -p "$HOME"`，用户无需手工在 VPS 上建目录。
pub fn render_remote_home_export(remote_home: Option<&str>) -> String {
    let Some(raw) = remote_home.map(str::trim).filter(|s| !s.is_empty()) else {
        return String::new();
    };
    let tail = "mkdir -p \"$HOME/.config\" \"$HOME/.local/share\" \"$HOME/.cache\"; \
export XDG_CONFIG_HOME=\"$HOME/.config\" XDG_DATA_HOME=\"$HOME/.local/share\" XDG_CACHE_HOME=\"$HOME/.cache\"; \
unset DBUS_SESSION_BUS_ADDRESS GNOME_KEYRING_CONTROL GNOME_KEYRING_PID; ";
    if raw.starts_with('/') {
        format!("export HOME={}; {tail}", posix_shell_quote(raw))
    } else {
        let rel = raw.strip_prefix("~/").unwrap_or(raw);
        format!("export HOME=\"$HOME/\"{}; {tail}", posix_shell_quote(rel))
    }
}

/// 从 `agy acp --login` 的输出行中提取 Google OAuth 授权链接。
pub fn extract_google_oauth_url(line: &str) -> Option<String> {
    let idx = line.find("https://accounts.google.com/o/oauth2/")?;
    let tail = &line[idx..];
    let url = tail
        .split(|c: char| c.is_whitespace() || c == '"' || c == '\'' || c == ')' || c == '>')
        .next()
        .unwrap_or("")
        .trim();
    if url.len() > 40 {
        Some(url.to_string())
    } else {
        None
    }
}

/// 校验并清理用户粘贴的授权码或完整回调 URL（防注入控制字符与换行）。
pub fn sanitize_oauth_callback(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("请粘贴 Google 授权码或浏览器回调地址".to_string());
    }
    if trimmed.len() > 8192 {
        return Err("粘贴内容过长，请确认只复制了授权码或回调链接".to_string());
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err("粘贴内容包含非法换行或控制字符".to_string());
    }
    Ok(trimmed.to_string())
}

/// 构造在远端 VPS 上启动 `agy acp --login` 无浏览器交互授权的脚本。
///
/// 设置 `SSH_CONNECTION` + 清空 `DISPLAY` 强制 `agy` 走官方 `https://antigravity.google/oauth-callback`
/// 链接 + stdin 粘贴授权码/回调 URL 流程（无需端口转发、无需本地浏览器、无需 PTY）。
/// 若账号绑定了出口代理，通过 `remote_proxy_url` 在登录换票阶段即锁定同一出口 IP。
pub fn build_remote_login_script(
    remote_agy_bin: &str,
    remote_home: Option<&str>,
    remote_proxy_url: Option<&str>,
) -> String {
    let home_export = render_remote_home_export(remote_home);
    let proxy_export = crate::egress_plugin::render_remote_proxy_exports(remote_proxy_url);
    let agy = posix_shell_quote(remote_agy_bin);
    format!(
        r#"{home_export}{proxy_export}set -e
rm -f "$HOME/.gemini/oauth_creds.json"
SSH_CONNECTION="1 1 1 1" DISPLAY="" BROWSER="/bin/false" {agy} acp --login
if [ -f "$HOME/.gemini/google_accounts.json" ]; then
  printf '\nMULTICC_LOGIN_ACCOUNTS_JSON=%s\n' "$(tr -d '\n\r' < "$HOME/.gemini/google_accounts.json")"
fi
"#,
        home_export = home_export,
        proxy_export = proxy_export,
        agy = agy,
    )
}

/// 构造在远端 VPS 上幂等部署 `host-exec-mcp.cjs` 并注册进 `$HOME/.gemini/config/mcp_config.json` 的 shell 脚本（仅用于裸 SSH VPS，非 Host/Client 分离模式）。
pub fn build_remote_bootstrap_script(remote_home: Option<&str>) -> String {
    let script_b64 = base64::engine::general_purpose::STANDARD
        .encode(crate::host_exec::render_remote_mcp_script().as_bytes());
    let home_export = render_remote_home_export(remote_home);
    let catalog =
        base64::engine::general_purpose::STANDARD.encode(include_str!("router_mcp_catalog.json"));
    let router_script =
        include_str!("remote_router_mcp.cjs").replace("__MULTICC_ROUTER_CATALOG__", &catalog);
    let router_b64 = base64::engine::general_purpose::STANDARD.encode(router_script);
    format!(
        r#"{path_export}{home_export}set -e
mkdir -p "$HOME/.multicc-remote/bin" "$HOME/.gemini/config"
SCRIPT="$HOME/.multicc-remote/bin/host-exec-mcp.cjs"
printf '%s' {b64} | base64 -d > "$SCRIPT.tmp"
chmod 700 "$SCRIPT.tmp"
mv -f "$SCRIPT.tmp" "$SCRIPT"
ROUTER_SCRIPT="$HOME/.multicc-remote/bin/router-mcp.cjs"
printf '%s' {router_b64} | base64 -d > "$ROUTER_SCRIPT.tmp"
chmod 700 "$ROUTER_SCRIPT.tmp"
mv -f "$ROUTER_SCRIPT.tmp" "$ROUTER_SCRIPT"
NODE_BIN="$(command -v node || true)"
if [ -z "$NODE_BIN" ]; then
  echo "MULTICC_REMOTE_BOOTSTRAP_ERROR: node is required on the remote VPS for multicc_host_exec MCP" >&2
  exit 12
fi
"$NODE_BIN" -e '
const fs = require("fs"), path = require("path");
const cfgPath = path.join(process.env.HOME, ".gemini", "config", "mcp_config.json");
let root = {{}};
if (fs.existsSync(cfgPath)) {{
  const raw = fs.readFileSync(cfgPath, "utf8").trim();
  if (raw) {{
    const parsed = JSON.parse(raw);
    if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) root = parsed;
  }}
}}
if (!root.mcpServers || typeof root.mcpServers !== "object" || Array.isArray(root.mcpServers)) root.mcpServers = {{}};
const desired = {{ command: process.execPath, args: [process.argv[1]] }};
const desiredRouter = {{ command: process.execPath, args: [process.argv[2]] }};
if (JSON.stringify(root.mcpServers.multicc_host_exec) !== JSON.stringify(desired) || JSON.stringify(root.mcpServers.multicc_router) !== JSON.stringify(desiredRouter)) {{
  root.mcpServers.multicc_host_exec = desired;
  root.mcpServers.multicc_router = desiredRouter;
  fs.writeFileSync(cfgPath, JSON.stringify(root, null, 2) + "\n", "utf8");
}}
' "$SCRIPT" "$ROUTER_SCRIPT"
"#,
        path_export = REMOTE_COMMON_PATH_EXPORT,
        home_export = home_export,
        b64 = posix_shell_quote(&script_b64),
        router_b64 = posix_shell_quote(&router_b64),
    )
}

pub struct RemoteRouterEnv<'a> {
    pub base_url: &'a str,
    pub capability: &'a str,
    pub session_id: &'a str,
    pub turn_id: &'a str,
    pub origin_dispatch_id: &'a str,
    pub image_bridge: &'a str,
}

pub struct RemoteExecSpec<'a> {
    pub remote_agy_bin: &'a str,
    pub remote_home: Option<&'a str>,
    /// 标准 Host/Client 分离模式：VPS（Host）上的 MultiCC 本地账号 16hex ID。
    /// 设置后直接委托 Host 的 `multicc-gateway agy-host-exec` 读取 Host 账号 HOME 与出口绑定。
    pub host_account_id: Option<&'a str>,
    pub remote_workspace_path: &'a str,
    pub local_root: &'a str,
    pub local_os: &'a str,
    pub file_mode: &'a str,
    pub host_exec_url: &'a str,
    pub host_exec_token: &'a str,
    pub router: Option<RemoteRouterEnv<'a>>,
    pub agy_args: &'a [String],
    pub prompt: &'a str,
}

/// 构造在远端 VPS 上执行一次 `agy --output-format stream-json` 回合的完整 POSIX shell 命令。
/// `agy_args` 应为原始 `agy` 参数（不含 `-p` 后的 prompt；若末尾带 `-p`，自动在其前插入 `--settings`）。
pub fn build_remote_agy_exec_command(spec: &RemoteExecSpec<'_>) -> String {
    let settings_json = build_remote_permissions_settings(spec.file_mode);
    let wrapped_prompt = wrap_remote_prompt(
        spec.prompt,
        spec.local_root,
        spec.remote_workspace_path,
        spec.local_os,
        spec.file_mode,
    );

    let mut final_args: Vec<String> = Vec::with_capacity(spec.agy_args.len() + 4);
    let mut inserted_settings = false;
    let mut idx = 0;
    while idx < spec.agy_args.len() {
        let arg = &spec.agy_args[idx];
        // Strip any local-host `--settings` injected for local Agy (e.g. local
        // desktop-guard hook paths that do not exist on the remote VPS) so the
        // remote Agy receives a single authoritative permissions settings JSON.
        if arg == "--settings" {
            idx += if idx + 1 < spec.agy_args.len() { 2 } else { 1 };
            continue;
        }
        if arg.starts_with("--settings=") {
            idx += 1;
            continue;
        }
        if !inserted_settings && arg == "-p" {
            final_args.push("--settings".to_string());
            final_args.push(settings_json.clone());
            inserted_settings = true;
        }
        final_args.push(arg.clone());
        idx += 1;
    }
    if !inserted_settings {
        final_args.push("--settings".to_string());
        final_args.push(settings_json);
        final_args.push("-p".to_string());
    }
    final_args.push(wrapped_prompt);

    let mut env_parts = Vec::new();
    env_parts.push(format!(
        "MULTICC_HOST_EXEC_URL={}",
        posix_shell_quote(spec.host_exec_url)
    ));
    env_parts.push(format!(
        "MULTICC_HOST_EXEC_TOKEN={}",
        posix_shell_quote(spec.host_exec_token)
    ));
    env_parts.push(format!(
        "MULTICC_HOST_EXEC_LOCAL_ROOT={}",
        posix_shell_quote(spec.local_root)
    ));
    env_parts.push(format!(
        "MULTICC_HOST_EXEC_REMOTE_ROOT={}",
        posix_shell_quote(spec.remote_workspace_path)
    ));
    env_parts.push(format!(
        "MULTICC_HOST_EXEC_OS={}",
        posix_shell_quote(spec.local_os)
    ));
    env_parts.push(format!(
        "MULTICC_HOST_EXEC_FILE_MODE={}",
        posix_shell_quote(spec.file_mode)
    ));

    if let Some(router) = &spec.router {
        for (key, value) in [
            ("MULTICC_BASE_URL", router.base_url),
            ("MULTICC_ROUTER_CAPABILITY", router.capability),
            ("MULTICC_SESSION_ID", router.session_id),
            ("MULTICC_TURN_ID", router.turn_id),
            ("MULTICC_ORIGIN_DISPATCH_ID", router.origin_dispatch_id),
            ("MULTICC_IMAGE_BRIDGE", router.image_bridge),
        ] {
            env_parts.push(format!("{key}={}", posix_shell_quote(value)));
        }
    } else {
        for key in [
            "MULTICC_BASE_URL",
            "MULTICC_ROUTER_CAPABILITY",
            "MULTICC_SESSION_ID",
            "MULTICC_TURN_ID",
            "MULTICC_ORIGIN_DISPATCH_ID",
            "MULTICC_IMAGE_BRIDGE",
        ] {
            env_parts.push(format!("{key}=''"));
        }
    }

    let ws_expr = if spec.remote_workspace_path.starts_with('/') {
        posix_shell_quote(spec.remote_workspace_path)
    } else {
        format!(
            "\"$HOME/\"{}",
            posix_shell_quote(spec.remote_workspace_path)
        )
    };

    let quoted_args: Vec<String> = final_args.iter().map(|a| posix_shell_quote(a)).collect();

    if let Some(host_account_id) = spec
        .host_account_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        // 标准 Host/Client 分离模式：由 VPS（Host）侧 MultiCC 的 `agy-host-exec` 读取
        // Host 账号 HOME 与 Host 绑定的 `chrome-proxy-launcher` 出口（零绕路、多机同 IP、fail-closed），
        // 并通过纯 Rust `multicc-gateway host-exec-mcp` 提供 MCP，零 Node.js 强依赖。
        let host_id_q = posix_shell_quote(host_account_id);
        let agy_q = posix_shell_quote(spec.remote_agy_bin);
        let env_joined = env_parts.join(" ");
        let args_joined = quoted_args.join(" ");
        // Older Host gateways register host-exec but not router-mcp. Register the
        // credential-free entry before invoking them when a JSON runtime exists.
        let router_compat = if spec.router.is_some() {
            format!(
                r#"ACCOUNT_BASE="${{MULTICC_AGY_ACCOUNTS_HOME:-$ORIG_HOME}}"
if command -v python3 >/dev/null 2>&1; then
  python3 -c 'import json,os,re,sys,tempfile
base,account,gw=sys.argv[1:]
if not re.fullmatch("[0-9a-f]{{16}}",account): sys.exit(1)
home=os.path.join(base,".multicc","official-accounts","agy",account+".home")
if not os.path.isdir(home): sys.exit(0)
path=os.path.join(home,".gemini","config","mcp_config.json")
os.makedirs(os.path.dirname(path),exist_ok=True)
try:
 with open(path,encoding="utf-8") as f: root=json.load(f)
except FileNotFoundError: root={{}}
if not isinstance(root,dict) or not isinstance(root.setdefault("mcpServers",{{}}),dict): sys.exit("invalid MCP configuration")
desired={{"command":gw,"args":["router-mcp"]}}
if root["mcpServers"].get("multicc_router") != desired:
 root["mcpServers"]["multicc_router"]=desired
 fd,tmp=tempfile.mkstemp(dir=os.path.dirname(path),prefix=".mcp_config.")
 try:
  with os.fdopen(fd,"w",encoding="utf-8") as f: json.dump(root,f,ensure_ascii=False,indent=2); f.write("\n")
  os.replace(tmp,path)
 finally:
  if os.path.exists(tmp): os.unlink(tmp)' "$ACCOUNT_BASE" {host_id_q} "$HOST_GW"
elif command -v node >/dev/null 2>&1; then
  node -e 'const fs=require("fs"),path=require("path");const [base,id,gw]=process.argv.slice(1);if(!/^[0-9a-f]{{16}}$/.test(id))process.exit(1);const h=path.join(base,".multicc","official-accounts","agy",id+".home");if(!fs.existsSync(h))process.exit(0);const p=path.join(h,".gemini","config","mcp_config.json");fs.mkdirSync(path.dirname(p),{{recursive:true}});let r={{}};try{{r=JSON.parse(fs.readFileSync(p,"utf8"))}}catch(e){{if(e.code!=="ENOENT")throw e}}if(!r||typeof r!=="object"||Array.isArray(r))throw Error("invalid MCP configuration");r.mcpServers??={{}};if(!r.mcpServers||typeof r.mcpServers!=="object"||Array.isArray(r.mcpServers))throw Error("invalid MCP configuration");const d={{command:gw,args:["router-mcp"]}};if(JSON.stringify(r.mcpServers.multicc_router)!==JSON.stringify(d)){{r.mcpServers.multicc_router=d;const t=p+"."+process.pid+".tmp";try{{fs.writeFileSync(t,JSON.stringify(r,null,2)+"\n",{{mode:0o600}});fs.renameSync(t,p)}}finally{{if(fs.existsSync(t))fs.unlinkSync(t)}}}}' "$ACCOUNT_BASE" {host_id_q} "$HOST_GW"
fi
"#
            )
        } else {
            String::new()
        };
        return format!(
            r#"{path_export}set -e
ORIG_HOME="$HOME"
HOST_GW="${{MULTICC_HOST_GATEWAY_BIN:-}}"
HOST_PLUGINS="${{MULTICC_HOST_PLUGINS_DIR:-}}"
if [ -z "$HOST_GW" ]; then
  ENV_FILE="$ORIG_HOME/.multicc/host-runtime.env"
  MANIFEST="$ORIG_HOME/.multicc/host-runtime.json"
  if [ -f "$ENV_FILE" ]; then
    . "$ENV_FILE" 2>/dev/null || true
    HOST_GW="${{MULTICC_HOST_GATEWAY_BIN:-}}"
    if [ -z "$HOST_PLUGINS" ]; then
      HOST_PLUGINS="${{MULTICC_HOST_PLUGINS_DIR:-}}"
    fi
  fi
  if [ -z "$HOST_GW" ] && [ -f "$MANIFEST" ]; then
    if command -v jq >/dev/null 2>&1; then
      HOST_GW="$(jq -r '.gatewayBin // ""' "$MANIFEST" 2>/dev/null || true)"
      if [ -z "$HOST_PLUGINS" ]; then
        HOST_PLUGINS="$(jq -r '.pluginsDir // ""' "$MANIFEST" 2>/dev/null || true)"
      fi
    elif command -v python3 >/dev/null 2>&1; then
      HOST_GW="$(python3 -c 'import json,sys; d=json.load(open(sys.argv[1],encoding="utf-8")); sys.stdout.write(str(d.get("gatewayBin") or ""))' "$MANIFEST" 2>/dev/null || true)"
      if [ -z "$HOST_PLUGINS" ]; then
        HOST_PLUGINS="$(python3 -c 'import json,sys; d=json.load(open(sys.argv[1],encoding="utf-8")); sys.stdout.write(str(d.get("pluginsDir") or ""))' "$MANIFEST" 2>/dev/null || true)"
      fi
    elif command -v node >/dev/null 2>&1; then
      HOST_GW="$(node -e 'const fs=require("fs");const j=JSON.parse(fs.readFileSync(process.argv[1],"utf8"));process.stdout.write(String(j.gatewayBin||""));' "$MANIFEST" 2>/dev/null || true)"
      if [ -z "$HOST_PLUGINS" ]; then
        HOST_PLUGINS="$(node -e 'const fs=require("fs");const j=JSON.parse(fs.readFileSync(process.argv[1],"utf8"));process.stdout.write(String(j.pluginsDir||""));' "$MANIFEST" 2>/dev/null || true)"
      fi
    fi
  fi
  if [ -z "$HOST_GW" ]; then
    if [ ! -f "$ENV_FILE" ] && [ ! -f "$MANIFEST" ]; then
      echo "未检测到 VPS（Host）上的 MultiCC 运行时信息（~/.multicc/host-runtime.env / host-runtime.json），请先在 VPS 上启动 MultiCC" >&2
    else
      echo "无法解析 VPS（Host）上的 MultiCC 运行时信息，请重启 VPS 上的 MultiCC 以生成 ~/.multicc/host-runtime.env" >&2
    fi
    exit 14
  fi
fi
if [ -z "$HOST_GW" ] || [ ! -x "$HOST_GW" ]; then
  echo "VPS（Host）上的 multicc-gateway 不可用（$HOST_GW），请重启 VPS 上的 MultiCC" >&2
  exit 14
fi
{router_compat}mkdir -p {ws} && cd {ws}
if [ -n "$HOST_PLUGINS" ]; then
  exec env {env_joined} "$HOST_GW" agy-host-exec --account-id {host_id_q} --plugins-dir "$HOST_PLUGINS" --host-exec-mcp native --bin {agy_q} -- {args_joined}
else
  exec env {env_joined} "$HOST_GW" agy-host-exec --account-id {host_id_q} --host-exec-mcp native --bin {agy_q} -- {args_joined}
fi"#,
            path_export = REMOTE_COMMON_PATH_EXPORT,
            router_compat = router_compat,
            ws = ws_expr,
            env_joined = env_joined,
            host_id_q = host_id_q,
            agy_q = agy_q,
            args_joined = args_joined,
        );
    }

    format!(
        "{}set -e; {} mkdir -p {ws} && cd {ws} && exec env {} {} {}",
        REMOTE_COMMON_PATH_EXPORT,
        render_remote_home_export(spec.remote_home),
        env_parts.join(" "),
        posix_shell_quote(spec.remote_agy_bin),
        quoted_args.join(" "),
        ws = ws_expr,
    )
}

/// 构造在远端 Host 上运行只读 `agy` 子命令（如 `agy acp` 模型目录探测、
/// `agy -p /usage --output-format json` 用量探测）的 POSIX shell 脚本。
///
/// 优先使用 `host_account_id` 委托 Host 的 `multicc-gateway agy-host-exec`（自动挂载
/// 账号隔离 `.home` 与专用出口代理）；优先读取 `host-runtime.env`，不存在时依次回退
/// `jq`/`python3`/`node` 解析 `host-runtime.json`；若仍不可用则回退到隔离 `.home` 目录
/// 或 `remote_home` / 默认 `$HOME`。
pub fn build_remote_agy_command_script(
    remote_agy_bin: &str,
    remote_home: Option<&str>,
    host_account_id: Option<&str>,
    args: &[&str],
) -> String {
    let agy_q = posix_shell_quote(remote_agy_bin);
    let args_joined = args
        .iter()
        .map(|a| posix_shell_quote(a))
        .collect::<Vec<_>>()
        .join(" ");
    if let Some(account_id) = host_account_id.map(str::trim).filter(|s| !s.is_empty()) {
        let id_q = posix_shell_quote(account_id);
        return format!(
            r#"{path_export}ORIG_HOME="$HOME"
HOST_GW="${{MULTICC_HOST_GATEWAY_BIN:-}}"
HOST_PLUGINS="${{MULTICC_HOST_PLUGINS_DIR:-}}"
if [ -z "$HOST_GW" ]; then
  ENV_FILE="$ORIG_HOME/.multicc/host-runtime.env"
  MANIFEST="$ORIG_HOME/.multicc/host-runtime.json"
  if [ -f "$ENV_FILE" ]; then
    . "$ENV_FILE" 2>/dev/null || true
    HOST_GW="${{MULTICC_HOST_GATEWAY_BIN:-}}"
    if [ -z "$HOST_PLUGINS" ]; then
      HOST_PLUGINS="${{MULTICC_HOST_PLUGINS_DIR:-}}"
    fi
  fi
  if [ -z "$HOST_GW" ] && [ -f "$MANIFEST" ]; then
    if command -v jq >/dev/null 2>&1; then
      HOST_GW="$(jq -r '.gatewayBin // ""' "$MANIFEST" 2>/dev/null || true)"
      if [ -z "$HOST_PLUGINS" ]; then
        HOST_PLUGINS="$(jq -r '.pluginsDir // ""' "$MANIFEST" 2>/dev/null || true)"
      fi
    elif command -v python3 >/dev/null 2>&1; then
      HOST_GW="$(python3 -c 'import json,sys; d=json.load(open(sys.argv[1],encoding="utf-8")); sys.stdout.write(str(d.get("gatewayBin") or ""))' "$MANIFEST" 2>/dev/null || true)"
      if [ -z "$HOST_PLUGINS" ]; then
        HOST_PLUGINS="$(python3 -c 'import json,sys; d=json.load(open(sys.argv[1],encoding="utf-8")); sys.stdout.write(str(d.get("pluginsDir") or ""))' "$MANIFEST" 2>/dev/null || true)"
      fi
    elif command -v node >/dev/null 2>&1; then
      HOST_GW="$(node -e 'const fs=require("fs");const j=JSON.parse(fs.readFileSync(process.argv[1],"utf8"));process.stdout.write(String(j.gatewayBin||""));' "$MANIFEST" 2>/dev/null || true)"
      if [ -z "$HOST_PLUGINS" ]; then
        HOST_PLUGINS="$(node -e 'const fs=require("fs");const j=JSON.parse(fs.readFileSync(process.argv[1],"utf8"));process.stdout.write(String(j.pluginsDir||""));' "$MANIFEST" 2>/dev/null || true)"
      fi
    fi
  fi
fi
if [ -n "$HOST_GW" ] && [ -x "$HOST_GW" ]; then
  if [ -n "$HOST_PLUGINS" ]; then
    exec "$HOST_GW" agy-host-exec --account-id {id_q} --plugins-dir "$HOST_PLUGINS" --bin {agy_q} -- {args_joined}
  else
    exec "$HOST_GW" agy-host-exec --account-id {id_q} --bin {agy_q} -- {args_joined}
  fi
fi
ISO_HOME="$ORIG_HOME/.multicc/official-accounts/agy/"{id_q}".home"
if [ -d "$ISO_HOME" ]; then
  export HOME="$ISO_HOME"
  mkdir -p "$HOME/.config" "$HOME/.local/share" "$HOME/.cache"
  export XDG_CONFIG_HOME="$HOME/.config" XDG_DATA_HOME="$HOME/.local/share" XDG_CACHE_HOME="$HOME/.cache"
  unset DBUS_SESSION_BUS_ADDRESS GNOME_KEYRING_CONTROL GNOME_KEYRING_PID
fi
exec {agy_q} {args_joined}"#,
            path_export = REMOTE_COMMON_PATH_EXPORT,
            id_q = id_q,
            agy_q = agy_q,
            args_joined = args_joined,
        );
    }
    format!(
        "{}{}exec {} {}",
        REMOTE_COMMON_PATH_EXPORT,
        render_remote_home_export(remote_home),
        agy_q,
        args_joined,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_remote_target_validates_ssh_target_and_defaults() {
        let parsed = parse_remote_target(&json!({
            "sshTarget": "ubuntu@10.0.0.5",
            "sshPort": 2222,
            "extraIgnores": ["*.log"]
        }))
        .unwrap();
        assert_eq!(parsed.ssh_target, "ubuntu@10.0.0.5");
        assert_eq!(parsed.ssh_port, Some(2222));
        assert_eq!(parsed.file_mode, "mutagen");
        assert_eq!(parsed.extra_ignores, vec!["*.log"]);

        assert!(parse_remote_target(&json!({ "sshTarget": "-oProxyCommand=bad" })).is_err());
        assert!(parse_remote_target(&json!({ "sshTarget": "host with space" })).is_err());
        assert!(parse_remote_target(&json!({ "sshTarget": "vps", "fileMode": "ftp" })).is_err());
    }

    fn record(hash: &str, last_used_at: u64) -> RemoteWorkspaceRecord {
        RemoteWorkspaceRecord {
            hash: hash.to_string(),
            local_root: "/Users/me/app".to_string(),
            session_name: format!("multicc-macos-aaaa-{hash}"),
            last_used_at,
        }
    }

    #[test]
    fn only_generated_hash_names_are_recognized_as_reclaimable_replicas() {
        assert!(is_workspace_hash(&workspace_hash("/Users/me/app")));
        assert!(is_workspace_hash("0123456789ab"));
        assert!(!is_workspace_hash("0123456789AB"));
        assert!(!is_workspace_hash("0123456789ab0"));
        assert!(!is_workspace_hash("0123456789a"));
        assert!(!is_workspace_hash(REMOTE_WORKSPACE_REGISTRY_DIR));
        assert!(!is_workspace_hash(".."));
        assert!(!is_workspace_hash(""));

        let registry =
            format!("/home/vps/.multicc-remote/workspaces/mac-a/{REMOTE_WORKSPACE_REGISTRY_DIR}");
        assert_eq!(
            split_remote_workspace_path("/home/vps/.multicc-remote/workspaces/mac-a/0123456789ab"),
            Some((registry, "0123456789ab".to_string()))
        );
        // A relative path, a non-hash leaf or a root-level leaf never yields a sweep target.
        assert_eq!(
            split_remote_workspace_path(".multicc-remote/workspaces/mac-a/0123456789ab"),
            None
        );
        assert_eq!(
            split_remote_workspace_path("/home/vps/workspaces/scratch"),
            None
        );
        assert_eq!(split_remote_workspace_path("/0123456789ab"), None);
        assert_eq!(split_remote_workspace_path("0123456789ab"), None);
    }

    #[test]
    fn sweep_spares_the_current_replica_live_sessions_and_anything_inside_retention() {
        let now = 30 * 86_400;
        let keep = "aaaaaaaaaaaa";
        let records = vec![
            record(keep, 1),
            record("bbbbbbbbbbbb", 1),
            record("cccccccccccc", now - 13 * 86_400),
            record("dddddddddddd", now - 15 * 86_400),
            record("eeeeeeeeeeee", 0),
            record("not-a-hash", 1),
        ];
        let in_use = vec!["bbbbbbbbbbbb".to_string()];

        // Default retention: only the long-idle replica with a known baseline is reclaimed.
        assert_eq!(
            plan_remote_workspace_sweep(
                &records,
                now,
                DEFAULT_REMOTE_WORKSPACE_RETENTION_DAYS,
                keep,
                &in_use
            ),
            vec!["dddddddddddd".to_string()]
        );
        // Zero disables reclaiming entirely.
        assert!(plan_remote_workspace_sweep(&records, now, 0, keep, &in_use).is_empty());
        // Dropping the live session and shortening retention widens the set, but the
        // current replica and the one without a baseline stay regardless.
        assert_eq!(
            plan_remote_workspace_sweep(&records, now, 12, keep, &[]),
            vec![
                "bbbbbbbbbbbb".to_string(),
                "cccccccccccc".to_string(),
                "dddddddddddd".to_string()
            ]
        );
        // A clock far behind the recorded timestamps must not reclaim everything.
        assert!(plan_remote_workspace_sweep(&records, 0, 1, keep, &[]).is_empty());
    }

    #[test]
    fn retention_days_accepts_integers_and_digit_strings_only() {
        let base =
            |value: Value| json!({"sshTarget": "user@host", "remoteWorkspaceRetentionDays": value});
        let days = |value: Value| {
            parse_remote_target(&base(value))
                .map(|target| target.retention_days())
                .map_err(|err| err.contains("remoteWorkspaceRetentionDays"))
        };
        assert_eq!(
            parse_remote_target(&json!({"sshTarget": "user@host"}))
                .unwrap()
                .retention_days(),
            DEFAULT_REMOTE_WORKSPACE_RETENTION_DAYS
        );
        assert_eq!(days(json!(0)), Ok(0));
        assert_eq!(days(json!(30)), Ok(30));
        assert_eq!(days(json!("30")), Ok(30));
        assert_eq!(days(json!("")), Ok(DEFAULT_REMOTE_WORKSPACE_RETENTION_DAYS));
        assert_eq!(
            days(json!(null)),
            Ok(DEFAULT_REMOTE_WORKSPACE_RETENTION_DAYS)
        );
        assert_eq!(days(json!(-1)), Err(true));
        assert_eq!(days(json!(1.5)), Err(true));
        assert_eq!(days(json!("7 days")), Err(true));
        assert_eq!(days(json!(true)), Err(true));
        assert_eq!(
            days(json!(MAX_REMOTE_WORKSPACE_RETENTION_DAYS + 1)),
            Err(true)
        );
    }

    #[test]
    fn remote_workspace_and_mutagen_session_are_isolated_per_machine_and_cwd() {
        let ws_a = remote_workspace_rel_or_abs(None, "mac-a", "/Users/me/app");
        let ws_b = remote_workspace_rel_or_abs(None, "mac-b", "/Users/me/app");
        assert_ne!(ws_a, ws_b);
        assert!(ws_a.starts_with(".multicc-remote/workspaces/mac-a/"));
        assert!(ws_b.starts_with(".multicc-remote/workspaces/mac-b/"));

        let s_a = mutagen_session_name("mac-a", "/Users/me/app");
        let s_b = mutagen_session_name("mac-b", "/Users/me/app");
        assert_ne!(s_a, s_b);
    }

    #[cfg(unix)]
    #[test]
    fn host_exec_script_registers_router_for_older_gateway() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!(
            "multicc-host-router-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let account_home = root.join(".multicc/official-accounts/agy/0123456789abcdef.home");
        let config_dir = account_home.join(".gemini/config");
        std::fs::create_dir_all(&config_dir).unwrap();
        let config = config_dir.join("mcp_config.json");
        std::fs::write(&config, r#"{"mcpServers":{"custom":{"command":"custom"}}}"#).unwrap();
        let gateway = root.join("old-gateway");
        std::fs::write(&gateway, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&gateway, std::fs::Permissions::from_mode(0o700)).unwrap();
        let workspace = root.join("workspace");
        let script = build_remote_agy_exec_command(&RemoteExecSpec {
            remote_agy_bin: "agy",
            remote_home: None,
            host_account_id: Some("0123456789abcdef"),
            remote_workspace_path: workspace.to_str().unwrap(),
            local_root: "/local",
            local_os: "darwin",
            file_mode: FILE_MODE_MUTAGEN,
            host_exec_url: "http://127.0.0.1:1234",
            host_exec_token: "host-token",
            router: Some(RemoteRouterEnv {
                base_url: "http://127.0.0.1:5678",
                capability: "temporary-token",
                session_id: "sess",
                turn_id: "turn",
                origin_dispatch_id: "dispatch",
                image_bridge: "1",
            }),
            agy_args: &["-p".into()],
            prompt: "hello",
        });
        assert!(script.contains("MULTICC_ROUTER_CAPABILITY='temporary-token'"));
        assert!(script.contains("MULTICC_SESSION_ID='sess'"));
        let status = std::process::Command::new("sh")
            .arg("-c")
            .arg(script)
            .env("HOME", &root)
            .env("MULTICC_HOST_GATEWAY_BIN", &gateway)
            .env_remove("MULTICC_AGY_ACCOUNTS_HOME")
            .status()
            .unwrap();
        assert!(status.success());
        let config: Value = serde_json::from_slice(&std::fs::read(config).unwrap()).unwrap();
        assert_eq!(config["mcpServers"]["custom"]["command"], "custom");
        assert_eq!(
            config["mcpServers"]["multicc_router"],
            json!({"command":gateway.to_str().unwrap(), "args":["router-mcp"]})
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn remote_prompt_explains_background_completion() {
        for mode in [FILE_MODE_REMOTE_MCP, FILE_MODE_MUTAGEN] {
            let prompt = wrap_remote_prompt("hello", "/local", "/remote", "linux", mode);
            assert!(prompt.contains("host_exec_poll"));
            assert!(prompt.contains("timeout_seconds"));
            assert!(!prompt.contains("timeoutMs"));
            assert!(prompt.ends_with("hello"));
        }
    }

    #[test]
    fn remote_exec_command_denies_builtin_command_and_injects_host_exec_env() {
        let cmd = build_remote_agy_exec_command(&RemoteExecSpec {
            remote_agy_bin: "agy",
            remote_home: Some("/home/ubuntu/.agy-acct-1"),
            host_account_id: None,
            remote_workspace_path: ".multicc-remote/workspaces/mac-a/1234567890ab",
            local_root: "/Users/dev/proj",
            local_os: "darwin",
            file_mode: FILE_MODE_MUTAGEN,
            host_exec_url: "http://127.0.0.1:41234",
            host_exec_token: "tok_secret_abc",
            router: None,
            agy_args: &[
                "--output-format".into(),
                "stream-json".into(),
                "--dangerously-skip-permissions".into(),
                "--model".into(),
                "gemini-4-neon".into(),
                "-p".into(),
            ],
            prompt: "run tests",
        });
        assert!(cmd.contains("MULTICC_HOST_EXEC_URL='http://127.0.0.1:41234'"));
        assert!(cmd.contains("MULTICC_HOST_EXEC_TOKEN='tok_secret_abc'"));
        assert!(!cmd.contains("HTTPS_PROXY="));
        assert!(cmd.contains("command(*)"));
        assert!(cmd.contains("mcp_multicc_host_exec_host_run_command"));
        assert!(cmd.contains("run tests"));

        let host_cmd = build_remote_agy_exec_command(&RemoteExecSpec {
            remote_agy_bin: "agy",
            remote_home: None,
            host_account_id: Some("0123456789abcdef"),
            remote_workspace_path: ".multicc-remote/workspaces/mac-a/1234567890ab",
            local_root: "/Users/dev/proj",
            local_os: "darwin",
            file_mode: FILE_MODE_MUTAGEN,
            host_exec_url: "http://127.0.0.1:41234",
            host_exec_token: "tok_secret_abc",
            router: None,
            agy_args: &["-p".into()],
            prompt: "hello host",
        });
        assert!(host_cmd.contains("host-runtime.env"));
        assert!(host_cmd.contains("host-runtime.json"));
        assert!(host_cmd.contains("command -v jq"));
        assert!(host_cmd.contains("command -v python3"));
        assert!(host_cmd.contains("agy-host-exec --account-id '0123456789abcdef'"));
        assert!(host_cmd.contains("--host-exec-mcp native"));
        assert!(!host_cmd.contains("host-exec-mcp.cjs"));
        assert!(!host_cmd.contains("NODE_BIN"));
        assert!(!host_cmd.contains("HTTPS_PROXY="));

        // 裸 SSH VPS（无 host_account_id）仍然保留原有隔离 HOME 与直接执行 agy 行为
        assert!(cmd.contains("export HOME='/home/ubuntu/.agy-acct-1'"));
        assert!(cmd.contains("exec env "));
        assert!(!cmd.contains("agy-host-exec"));
        assert!(!cmd.contains("host-runtime.env"));

        let host_probe_cmd = build_remote_agy_command_script(
            "agy",
            None,
            Some("0123456789abcdef"),
            &["-p", "/usage", "--output-format", "json"],
        );
        assert!(host_probe_cmd.contains("host-runtime.env"));
        assert!(host_probe_cmd.contains("host-runtime.json"));
        assert!(host_probe_cmd.contains("command -v jq"));
        assert!(host_probe_cmd.contains("command -v python3"));
        assert!(host_probe_cmd.contains("agy-host-exec --account-id '0123456789abcdef'"));
        assert!(!host_probe_cmd.contains("host-exec-mcp.cjs"));
        assert!(!host_probe_cmd.contains("NODE_BIN"));

        let bare_probe_cmd = build_remote_agy_command_script(
            "agy",
            Some("/home/ubuntu/.agy-acct-1"),
            None,
            &["-p", "/usage", "--output-format", "json"],
        );
        assert!(bare_probe_cmd.contains("export HOME='/home/ubuntu/.agy-acct-1'"));
        assert!(bare_probe_cmd.contains("exec 'agy' '-p' '/usage' '--output-format' 'json'"));
        assert!(!bare_probe_cmd.contains("host-runtime.env"));
    }

    #[test]
    fn remote_home_export_and_oauth_helpers_work() {
        assert_eq!(render_remote_home_export(None), "");
        assert!(render_remote_home_export(Some("/home/u/a1")).contains("export HOME='/home/u/a1'"));
        assert!(
            render_remote_home_export(Some(".multicc-remote/agy-accounts/abcd"))
                .contains("export HOME=\"$HOME/\"'.multicc-remote/agy-accounts/abcd'")
        );
        let url = extract_google_oauth_url(
            "  https://accounts.google.com/o/oauth2/auth?client_id=abc&state=xyz  ",
        )
        .unwrap();
        assert_eq!(
            url,
            "https://accounts.google.com/o/oauth2/auth?client_id=abc&state=xyz"
        );
        assert!(sanitize_oauth_callback("4/0AfJohX...").is_ok());
        assert!(
            sanitize_oauth_callback("https://antigravity.google/oauth-callback?code=123").is_ok()
        );
        assert!(sanitize_oauth_callback("").is_err());
        assert!(sanitize_oauth_callback("abc\ndef").is_err());
    }

    #[test]
    fn remote_agy_exec_strips_local_settings_and_emits_single_remote_permissions() {
        let local_args = vec![
            "--output-format".to_string(),
            "stream-json".to_string(),
            "--settings".to_string(),
            r#"{"hooks":{"PreToolUse":[{"matcher":"run_command","hooks":[{"type":"command","command":"/Users/local/hook"}]}]}}"#.to_string(),
            "-p".to_string(),
        ];
        let cmd = build_remote_agy_exec_command(&RemoteExecSpec {
            remote_agy_bin: "agy",
            remote_home: None,
            host_account_id: None,
            remote_workspace_path: "/tmp/ws",
            local_root: "/Users/local/ws",
            local_os: "macos",
            file_mode: FILE_MODE_REMOTE_MCP,
            host_exec_url: "http://127.0.0.1:9999",
            host_exec_token: "tok",
            router: None,
            agy_args: &local_args,
            prompt: "hello",
        });
        assert_eq!(
            cmd.matches("'--settings'").count(),
            1,
            "must emit exactly one --settings: {cmd}"
        );
        assert!(
            !cmd.contains("/Users/local/hook"),
            "must strip local hook path: {cmd}"
        );
        assert!(
            cmd.contains("command(*)"),
            "must keep remote deny permissions: {cmd}"
        );
        assert!(
            !cmd.contains("read_file(*)") && !cmd.contains("write_file(*)"),
            "remote_mcp must not deny built-in file tools: {cmd}"
        );
    }

    #[test]
    fn remote_mcp_settings_allow_builtin_file_tools_and_prompt_mentions_view_image() {
        let settings: Value =
            serde_json::from_str(&build_remote_permissions_settings(FILE_MODE_REMOTE_MCP)).unwrap();
        let deny = settings["permissions"]["deny"].as_array().unwrap();
        assert_eq!(deny, &[json!("command(*)")]);

        let prompt = wrap_remote_prompt(
            "check image",
            "/local",
            "/remote",
            "macos",
            FILE_MODE_REMOTE_MCP,
        );
        assert!(prompt.contains("host_view_image"));
        assert!(prompt.contains("/remote"));
        assert!(!prompt.contains("ALL disabled by policy"));
    }
}
