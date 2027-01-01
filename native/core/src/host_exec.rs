//! CLI-agnostic Host-Exec 协议内核（真机执行守护 + 远端 stdio MCP 桥接）。
//!
//! 复用于所有「远端/容器大脑 + 真实开发机手脚」车道（首期 `agy`，后续直接扩展至
//! Claude Code / Codex / Gemini）：
//! - 严格路径映射与工作区越狱防护（`map_remote_to_local_cwd` / `map_remote_to_local_path`）；
//! - 恒定时间 Bearer Token 鉴权（`verify_bearer_token`）；
//! - 输出截断（UTF-8 安全边界）；
//! - 生成零依赖、无密钥落盘的远端 stdio MCP 桥接脚本（从父进程环境变量读取回连 URL 与 Token）。

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use subtle::ConstantTimeEq;

pub const MAX_OUTPUT_BYTES: usize = 128 * 1024;
/// Keep a normal MCP request below a minute. Only an explicit timeout kills a command.
pub const DEFAULT_DETACH_AFTER_MS: u64 = 55_000;
pub const MAX_TIMEOUT_MS: u64 = 600_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostExecRequest {
    pub command: String,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub env: Option<HashMap<String, String>>,
    /// 立即转后台执行：启动后立即返回 `status="running"` 与 `job_id`，
    /// 进程在独立进程组中继续运行，输出落盘，可用 `/jobs/poll` 轮询。
    #[serde(default)]
    pub background: bool,
    /// 前台等待上限：超过该时长仍未结束则自动转后台并返回 `job_id`，
    /// 避免长编译被同步超时级联（最长 600s）半路掐断。
    #[serde(default)]
    pub detach_after_ms: Option<u64>,
    /// 越界审批凭据：目录在允许边界之外时首次调用返回
    /// `awaiting_approval` 与 approvalId；用户在聊天中确认后，
    /// 下一回合（新服务端实例）携带该 id 重试方一次性放行。
    #[serde(default)]
    pub approval_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostExecResponse {
    pub ok: bool,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub stdout: String,
    pub stderr: String,
    pub duration_ms: u64,
    pub resolved_cwd: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// `Some("running")` 表示命令已转后台（见 `job_id`）；
    /// `Some("completed")` 表示后台模式下已在前台窗口内完成。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostFsReadRequest {
    pub path: String,
    #[serde(default)]
    pub max_bytes: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostFsWriteRequest {
    pub path: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostFsEditRequest {
    pub path: String,
    pub old_text: String,
    pub new_text: String,
    #[serde(default)]
    pub replace_all: bool,
}

/// 在纯文本内容上执行精确字符串替换（默认要求唯一匹配，防止误改）。
pub fn apply_fs_edit(
    content: &str,
    old_text: &str,
    new_text: &str,
    replace_all: bool,
) -> Result<(String, usize), String> {
    if old_text.is_empty() {
        return Err("old_text 不能为空".to_string());
    }
    let count = content.matches(old_text).count();
    if count == 0 {
        return Err("未在目标文件中找到匹配的 old_text".to_string());
    }
    if !replace_all && count > 1 {
        return Err(format!(
            "在目标文件中匹配到 {count} 处 old_text，请提供更长上下文或设置 replace_all=true"
        ));
    }
    if replace_all {
        Ok((content.replace(old_text, new_text), count))
    } else {
        Ok((content.replacen(old_text, new_text, 1), 1))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostFsListRequest {
    #[serde(default)]
    pub path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostViewImageRequest {
    pub path: String,
}

/// 恒定时间校验原始密钥头（如 `x-multicc-router-capability`）。
pub fn verify_raw_token(actual: Option<&str>, expected: &str) -> bool {
    if expected.is_empty() {
        return false;
    }
    let Some(token) = actual.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    if token.len() != expected.len() {
        return false;
    }
    bool::from(token.as_bytes().ct_eq(expected.as_bytes()))
}

/// 恒定时间校验 `Authorization: Bearer <token>`。
pub fn verify_bearer_token(header: Option<&str>, expected: &str) -> bool {
    if expected.is_empty() {
        return false;
    }
    let Some(raw) = header.map(str::trim) else {
        return false;
    };
    let Some(token) = raw
        .strip_prefix("Bearer ")
        .or_else(|| raw.strip_prefix("bearer "))
        .map(str::trim)
    else {
        return false;
    };
    verify_raw_token(Some(token), expected)
}

/// 词法规范化路径（不依赖磁盘存在性），禁止 `..` 越过根路径。
pub fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                }
            }
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

fn strip_prefix_normalized(path: &str, root: &str) -> Option<String> {
    let norm_p = path.trim_end_matches(['/', '\\']);
    let norm_r = root.trim_end_matches(['/', '\\']);
    if norm_r.is_empty() {
        return None;
    }
    if norm_p == norm_r {
        return Some(String::new());
    }
    let rest = norm_p
        .strip_prefix(norm_r)
        .filter(|tail| tail.starts_with('/') || tail.starts_with('\\'))?;
    Some(rest.trim_start_matches(['/', '\\']).to_string())
}

/// 从链接 worktree 的 `.git` 文件解析主仓库根目录。
///
/// 标准布局下 `.git` 文件内容为 `gitdir: <main>/.git/worktrees/<name>`，
/// 且该 gitdir 内有 `commondir` 文件（内容如 `../..`）指向共享的
/// `<main>/.git`。解析失败时回退到 `<main>/.git/worktrees/<name>` 的
/// 固定层级；再失败（如 submodule 的 `.git/modules/<name>`）返回 `None`，
/// 由调用方保持在链接 worktree 本身，不擅自扩大边界。
fn repo_root_from_git_file(worktree_root: &Path, marker: &Path) -> Option<PathBuf> {
    let content = std::fs::read_to_string(marker).ok()?;
    let rel = content
        .lines()
        .next()?
        .trim()
        .strip_prefix("gitdir:")?
        .trim();
    let gitdir_raw = Path::new(rel);
    let gitdir = lexical_normalize(&if gitdir_raw.is_absolute() {
        gitdir_raw.to_path_buf()
    } else {
        worktree_root.join(gitdir_raw)
    });
    let backlink = std::fs::read_to_string(gitdir.join("gitdir")).ok()?;
    if backlink.trim().is_empty()
        || gitdir.join(backlink.trim()).canonicalize().ok()? != marker.canonicalize().ok()?
    {
        return None;
    }
    if let Ok(text) = std::fs::read_to_string(gitdir.join("commondir")) {
        if let Some(line) = text.lines().next() {
            let common_raw = Path::new(line.trim());
            let common = lexical_normalize(&if common_raw.is_absolute() {
                common_raw.to_path_buf()
            } else {
                gitdir.join(common_raw)
            });
            if common.file_name().is_some_and(|name| name == ".git")
                && gitdir.parent()?.parent()? == common
                && gitdir.parent()?.file_name()? == "worktrees"
            {
                return common.parent().map(Path::to_path_buf);
            }
            return None;
        }
    }
    let parent = gitdir.parent()?;
    let grandparent = parent.parent()?;
    if parent.file_name().is_some_and(|name| name == "worktrees")
        && grandparent.file_name().is_some_and(|name| name == ".git")
    {
        return grandparent.parent().map(Path::to_path_buf);
    }
    None
}

/// 把工作区根（可能是仓库子目录或链接 worktree）提升为整个仓库的根目录，
/// 作为路径越界的允许边界（jail root）。
///
/// 信任域按仓库划分：同一仓库的主目录与全部链接 worktree 彼此可达，
/// 因此 worktree 内的任务可直接进主仓（如在主仓跑全量构建），
/// 不再把同属一个仓库的祖先目录判为「工作区之外」。
/// 无 `.git` 标记时原样返回；链接 worktree 解析失败时保持 worktree 本身
/// （失败关闭，不扩大边界）。注意：这里只决定允许边界，不改变默认
/// 工作区根（相对路径与远端别名的解析根仍是原 `local_root`）。
pub fn expand_jail_root_to_repo_root(root: &Path) -> PathBuf {
    let normalized = lexical_normalize(root);
    for ancestor in normalized.ancestors() {
        let marker = ancestor.join(".git");
        if marker.is_dir() {
            return ancestor.to_path_buf();
        }
        if marker.is_file() {
            return repo_root_from_git_file(ancestor, &marker)
                .unwrap_or_else(|| ancestor.to_path_buf());
        }
    }
    normalized
}

/// 把远端路径、真机路径或相对路径安全映射到 `local_root` 内部。
/// 拒绝任何企图逃出 `local_root` 的路径（含 `..` 遍历和外部绝对路径）。
pub fn map_remote_to_local_path(
    requested: Option<&str>,
    remote_root: &str,
    local_root: &Path,
) -> Result<PathBuf, String> {
    map_remote_to_local_path_with_jail(requested, remote_root, local_root, local_root)
}

/// 映射命令执行目录（与路径映射规则一致）。
pub fn map_remote_to_local_cwd(
    requested_cwd: Option<&str>,
    remote_root: &str,
    local_root: &Path,
) -> Result<PathBuf, String> {
    map_remote_to_local_path(requested_cwd, remote_root, local_root)
}

/// 双根映射：解析根仍是 `local_root`（默认 cwd、相对路径与远端别名都
/// 以它为锚，保证链接 worktree 任务的相对路径不跳到主仓的另一份 checkout），
/// 允许边界放宽到 `jail_root`（通常为仓库根，由
/// [`expand_jail_root_to_repo_root`] 推导）。
///
/// - 别名（远端根 / `local_root` 本身）命中的路径仍映射进 `local_root`；
/// - 其余绝对路径只有在 `jail_root` 之内才放行（如主仓绝对路径）；
/// - 相对路径以 `local_root` 为锚解析，再按 `jail_root` 边界校验
///   （如 worktree 下 `../..` 回到主仓放行，再往上越出仓库拒绝）。
///
/// 防御：`jail_root` 若不是 `local_root` 的祖先/自身，边界自动收缩回
/// `local_root`，绝不把无关目录放进来。
pub fn map_remote_to_local_path_with_jail(
    requested: Option<&str>,
    remote_root: &str,
    local_root: &Path,
    jail_root: &Path,
) -> Result<PathBuf, String> {
    let base = lexical_normalize(local_root);
    let jail = lexical_normalize(jail_root);
    let boundary = if base.starts_with(&jail) {
        jail
    } else {
        base.clone()
    };
    let raw = requested.map(str::trim).filter(|s| !s.is_empty());
    let Some(raw) = raw else {
        return Ok(base);
    };

    let candidate = if let Some(rel) = strip_prefix_normalized(raw, remote_root) {
        if rel.is_empty() {
            base.clone()
        } else {
            base.join(rel)
        }
    } else if let Some(rel) = strip_prefix_normalized(raw, &base.to_string_lossy()) {
        if rel.is_empty() {
            base.clone()
        } else {
            base.join(rel)
        }
    } else if Path::new(raw).is_absolute() {
        let normalized = lexical_normalize(Path::new(raw));
        if !normalized.starts_with(&boundary) {
            return Err(format!("路径越界：不允许访问工作区之外的路径 ({raw})"));
        }
        normalized
    } else {
        base.join(raw)
    };

    let normalized = lexical_normalize(&candidate);
    if !normalized.starts_with(&boundary) {
        return Err(format!("路径越界：目标路径超出允许根目录 ({raw})"));
    }
    Ok(normalized)
}

/// 双根版命令执行目录映射（与 [`map_remote_to_local_path_with_jail`] 一致）。
pub fn map_remote_to_local_cwd_with_jail(
    requested_cwd: Option<&str>,
    remote_root: &str,
    local_root: &Path,
    jail_root: &Path,
) -> Result<PathBuf, String> {
    map_remote_to_local_path_with_jail(requested_cwd, remote_root, local_root, jail_root)
}

/// 安全截断字节输出到 `max_bytes`，确保 UTF-8 字符边界完整。
pub fn truncate_utf8_bytes(bytes: &[u8], max_bytes: usize) -> String {
    if bytes.len() <= max_bytes {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    let slice = &bytes[..max_bytes];
    let text = String::from_utf8_lossy(slice);
    format!(
        "{text}\n...[output truncated: {} total bytes, showing first {} bytes]",
        bytes.len(),
        max_bytes
    )
}

impl HostExecRequest {
    /// Explicit background modes take precedence, as in the original wire protocol.
    pub fn detach_delay_ms(&self) -> Option<u64> {
        if self.background {
            Some(0)
        } else if let Some(ms) = self.detach_after_ms {
            Some(ms.min(MAX_TIMEOUT_MS))
        } else {
            self.timeout_ms.is_none().then_some(DEFAULT_DETACH_AFTER_MS)
        }
    }
}

/// 生成部署在远端 VPS 上的零依赖 Node.js stdio MCP 桥接脚本（`multicc_host_exec`）。
///
/// 凭据与回连地址全部通过父进程环境变量传入（`MULTICC_HOST_EXEC_URL` /
/// `MULTICC_HOST_EXEC_TOKEN` 等），脚本本身不含任何密钥，支持多台开发机并发共享同一
/// `mcp_config.json` 而零串机、零覆盖。
pub fn render_remote_mcp_script() -> &'static str {
    r#"#!/usr/bin/env node
'use strict';

const readline = require('readline');

const BASE_URL = String(process.env.MULTICC_HOST_EXEC_URL || '').replace(/\/+$/, '');
const TOKEN = String(process.env.MULTICC_HOST_EXEC_TOKEN || '');
const LOCAL_ROOT = String(process.env.MULTICC_HOST_EXEC_LOCAL_ROOT || '');
const REMOTE_ROOT = String(process.env.MULTICC_HOST_EXEC_REMOTE_ROOT || '');
const HOST_OS = String(process.env.MULTICC_HOST_EXEC_OS || 'unknown');
const FILE_MODE = String(process.env.MULTICC_HOST_EXEC_FILE_MODE || 'mutagen');

const TOOLS = [
  {
    name: 'host_run_command',
    description:
      'Execute a shell command on the user\'s REAL local development machine (' + HOST_OS + '). ' +
      'Built-in run_command is disabled because this agent runs remotely; always use this tool for builds, tests, git, package managers, and local probes. ' +
      'By default long commands continue in the background. Poll the returned job_id with host_exec_poll instead of re-running.',
    inputSchema: {
      type: 'object',
      required: ['command'],
      properties: {
        command: { type: 'string', description: 'Shell command to execute on the real host machine.' },
        cwd: { type: 'string', description: 'Optional working directory (relative to workspace root, or mapped workspace path).' },
        timeout_seconds: { type: 'number', description: 'Optional hard stop in seconds (1-600) for foreground commands. Omit to allow automatic background execution.' },
        background: { type: 'boolean', description: 'Return immediately with a job_id.' },
        detach_after_seconds: { type: 'number', description: 'Wait up to this many seconds (0-600), then continue in the background.' },
        approval_id: { type: 'string', description: 'Retry an out-of-workspace command in a later turn only after user confirmation.' },
      },
    },
  },
  {
    name: 'host_info',
    description: 'Return real host machine OS, workspace root mapping, and file sync mode.',
    inputSchema: { type: 'object', properties: {} },
  },
  {
    name: 'host_view_image',
    description: 'Inspect an image file (png/jpeg/gif/webp) from the user\'s real local machine and return it as a native multimodal image block.',
    inputSchema: {
      type: 'object',
      required: ['path'],
      properties: {
        path: { type: 'string', description: 'Image path relative to workspace root, absolute workspace path, or $TMPDIR/multicc_* screenshot.' },
      },
    },
  },
  {
    name: 'host_exec_poll',
    description: 'Poll a background job for status (running/done/orphaned), exit code and redacted stdout/stderr tails.',
    inputSchema: {
      type: 'object',
      required: ['job_id'],
      properties: {
        job_id: { type: 'string' },
        wait_seconds: { type: 'number', description: 'Optionally wait up to 55 seconds for completion.' },
      },
    },
  },
  {
    name: 'host_exec_kill',
    description: 'Terminate a running background job (process group).',
    inputSchema: {
      type: 'object',
      required: ['job_id'],
      properties: { job_id: { type: 'string' } },
    },
  },
  {
    name: 'host_exec_list_jobs',
    description: 'List background jobs for this workspace, newest first.',
    inputSchema: { type: 'object', properties: {} },
  },
  {
    name: 'host_exec_list_approvals',
    description: 'List out-of-jail execution approval records (awaiting_approval / consumed).',
    inputSchema: { type: 'object', properties: {} },
  },
];

if (FILE_MODE === 'remote_mcp') {
  TOOLS.push(
    {
      name: 'host_read_file',
      description: 'Read a file directly from the user\'s real local machine workspace (zero-disk mode).',
      inputSchema: {
        type: 'object',
        required: ['path'],
        properties: {
          path: { type: 'string', description: 'File path relative to workspace root or absolute workspace path.' },
          max_bytes: { type: 'integer', description: 'Optional byte limit (default 131072).' },
        },
      },
    },
    {
      name: 'host_write_file',
      description: 'Write or overwrite a file directly on the user\'s real local machine workspace (zero-disk mode).',
      inputSchema: {
        type: 'object',
        required: ['path', 'content'],
        properties: {
          path: { type: 'string', description: 'File path relative to workspace root or absolute workspace path.' },
          content: { type: 'string', description: 'Full UTF-8 file content to write.' },
        },
      },
    },
    {
      name: 'host_edit_file',
      description: 'Perform an exact search-and-replace edit on a file in the user\'s real local machine workspace.',
      inputSchema: {
        type: 'object',
        required: ['path', 'old_text', 'new_text'],
        properties: {
          path: { type: 'string' },
          old_text: { type: 'string' },
          new_text: { type: 'string' },
          replace_all: { type: 'boolean' },
        },
      },
    },
    {
      name: 'host_list_dir',
      description: 'List directory entries directly on the user\'s real local machine workspace (zero-disk mode).',
      inputSchema: {
        type: 'object',
        properties: {
          path: { type: 'string', description: 'Optional directory path relative to workspace root.' },
        },
      },
    },
  );
}

function send(msg) {
  process.stdout.write(JSON.stringify(msg) + '\n');
}

async function postHost(endpoint, payload) {
  if (!BASE_URL || !TOKEN) {
    throw new Error('MULTICC_HOST_EXEC_URL / MULTICC_HOST_EXEC_TOKEN not configured in environment');
  }
  const resp = await fetch(BASE_URL + endpoint, {
    method: 'POST',
    headers: {
      'Content-Type': 'application/json',
      'Authorization': 'Bearer ' + TOKEN,
    },
    body: JSON.stringify(payload),
  });
  const text = await resp.text();
  let json;
  try { json = JSON.parse(text); } catch { json = { ok: false, error: text || ('HTTP ' + resp.status) }; }
  if (!resp.ok && json.ok !== false) json.ok = false;
  return json;
}

function milliseconds(seconds, min, max) {
  return Number.isFinite(seconds) ? Math.max(min, Math.min(max, Math.round(seconds * 1000))) : null;
}

async function postJsonTool(endpoint, payload) {
  const res = await postHost(endpoint, payload);
  return {
    isError: res.ok !== true,
    content: [{ type: 'text', text: JSON.stringify(res, null, 2) }],
  };
}

async function handleToolCall(name, args) {
  const input = (args && typeof args === 'object') ? args : {};
  if (name === 'host_info') {
    return {
      content: [{
        type: 'text',
        text: JSON.stringify({
          hostOs: HOST_OS,
          localRoot: LOCAL_ROOT,
          remoteRoot: REMOTE_ROOT,
          fileMode: FILE_MODE,
        }, null, 2),
      }],
    };
  }
  if (name === 'host_run_command') {
    const res = await postHost('/exec', {
      command: typeof input.command === 'string' ? input.command : '',
      cwd: typeof input.cwd === 'string' ? input.cwd : null,
      timeoutMs: milliseconds(input.timeout_seconds, 1000, 600000),
      background: input.background === true,
      detachAfterMs: milliseconds(input.detach_after_seconds, 0, 600000),
      approvalId: typeof input.approval_id === 'string' ? input.approval_id : null,
    });
    const cwd = res.resolvedCwd ?? LOCAL_ROOT;
    const duration = res.durationMs ?? 0;
    let header;
    if (res.status === 'running') {
      header = 'Command running in background (job_id=' + (res.jobId ?? '') + ', cwd: ' + cwd +
        '). Poll with host_exec_poll; do not re-run the command.';
    } else if (res.status === 'awaiting_approval') {
      header = 'Command NOT executed: awaiting user approval (approvalId=' + (res.approvalId ?? '') + ', cwd: ' + cwd +
        '). Show the approval question to the user and end the turn; after the user confirms, retry in a later turn with approval_id.';
    } else if (res.timedOut) {
      header = 'Command timed out after ' + duration + 'ms (cwd: ' + cwd + ')';
    } else {
      header = 'Exit code: ' + (res.exitCode ?? 'unknown') + ' (' + duration + 'ms, cwd: ' + cwd + ')';
    }
    const parts = [header];
    if (res.error) parts.push('Error: ' + res.error);
    if (res.stdout) parts.push('--- stdout ---\n' + res.stdout);
    if (res.stderr) parts.push('--- stderr ---\n' + res.stderr);
    return {
      isError: res.ok !== true || (res.exitCode !== 0 && res.exitCode != null) || !!res.timedOut,
      content: [{ type: 'text', text: parts.join('\n') }],
    };
  }
  if (name === 'host_exec_poll') {
    return postJsonTool('/jobs/poll', {
      jobId: typeof input.job_id === 'string' ? input.job_id : '',
      waitMs: milliseconds(input.wait_seconds, 0, 55000),
    });
  }
  if (name === 'host_exec_kill') {
    return postJsonTool('/jobs/kill', { jobId: typeof input.job_id === 'string' ? input.job_id : '' });
  }
  if (name === 'host_exec_list_jobs') {
    return postJsonTool('/jobs/list', {});
  }
  if (name === 'host_exec_list_approvals') {
    return postJsonTool('/approvals/list', {});
  }
  if (name === 'host_read_file') {
    const res = await postHost('/fs/read', {
      path: String(input.path || ''),
      maxBytes: Number.isInteger(input.max_bytes) && input.max_bytes >= 0 ? input.max_bytes : null,
    });
    return {
      isError: !res.ok,
      content: [{ type: 'text', text: res.ok ? String(res.content || '') : ('Error: ' + (res.error || 'read failed')) }],
    };
  }
  if (name === 'host_write_file') {
    const res = await postHost('/fs/write', {
      path: String(input.path || ''),
      content: String(input.content || ''),
    });
    return {
      isError: !res.ok,
      content: [{ type: 'text', text: res.ok ? ('Wrote ' + (res.bytes || 0) + ' bytes to ' + res.path) : ('Error: ' + (res.error || 'write failed')) }],
    };
  }
  if (name === 'host_edit_file') {
    const res = await postHost('/fs/edit', {
      path: String(input.path || ''),
      oldText: input.old_text ?? input.oldText ?? '',
      newText: input.new_text ?? input.newText ?? '',
      replaceAll: (input.replace_all ?? input.replaceAll) === true,
    });
    if (!res.ok) {
      return { isError: true, content: [{ type: 'text', text: 'Error: ' + (res.error || 'edit failed') }] };
    }
    return {
      content: [{ type: 'text', text: 'Applied ' + res.replacements + ' replacement(s) to ' + (res.path || '') + ' (' + res.bytes + ' bytes)' }],
    };
  }
  if (name === 'host_list_dir') {
    const res = await postHost('/fs/list', {
      path: typeof input.path === 'string' ? input.path : null,
    });
    return {
      isError: !res.ok,
      content: [{ type: 'text', text: res.ok ? JSON.stringify(res.entries || [], null, 2) : ('Error: ' + (res.error || 'list failed')) }],
    };
  }
  if (name === 'host_view_image') {
    const res = await postHost('/fs/view_image', {
      path: String(input.path || ''),
    });
    if (!res.ok) {
      return { isError: true, content: [{ type: 'text', text: 'Error: ' + (res.error || 'view_image failed') }] };
    }
    const mediaType = res.mediaType || 'image/png';
    return {
      content: [
        { type: 'text', text: 'Viewed image ' + (res.path || '') + ' (' + mediaType + ', ' + (res.bytes || 0) + ' bytes)' },
        { type: 'image', data: String(res.dataBase64 || ''), mimeType: mediaType },
      ],
    };
  }
  return { isError: true, content: [{ type: 'text', text: 'Unknown tool: ' + name }] };
}

const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
let chain = Promise.resolve();
async function handleLine(line) {
  const trimmed = line.trim();
  if (!trimmed) return;
  let msg;
  try { msg = JSON.parse(trimmed); } catch { return; }
  if (msg.id === undefined || msg.id === null) return;
  try {
    if (msg.method === 'initialize') {
      send({
        jsonrpc: '2.0',
        id: msg.id,
        result: {
          protocolVersion: (msg.params && msg.params.protocolVersion) || '2024-11-05',
          capabilities: { tools: {} },
          serverInfo: { name: 'multicc-host-exec', version: '1.0.0' },
        },
      });
    } else if (msg.method === 'tools/list') {
      send({ jsonrpc: '2.0', id: msg.id, result: { tools: TOOLS } });
    } else if (msg.method === 'tools/call') {
      const params = msg.params || {};
      const result = await handleToolCall(params.name, params.arguments);
      send({ jsonrpc: '2.0', id: msg.id, result });
    } else if (msg.method === 'ping') {
      send({ jsonrpc: '2.0', id: msg.id, result: {} });
    } else {
      send({ jsonrpc: '2.0', id: msg.id, error: { code: -32601, message: 'Method not found: ' + msg.method } });
    }
  } catch (err) {
    send({
      jsonrpc: '2.0',
      id: msg.id,
      result: { isError: true, content: [{ type: 'text', text: 'Host exec bridge error: ' + (err && err.message ? err.message : String(err)) }] },
    });
  }
}
rl.on('line', (line) => {
  chain = chain.then(() => handleLine(line));
});
"#
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_mcp_script_forwards_host_tools_and_renders_results() {
        // 直接通过 stdio 驱动生成的脚本，用环回 HTTP 服务代替真机执行端。
        let probe = r#"
const assert = require('node:assert/strict');
const { execFile } = require('node:child_process');
const { createServer } = require('node:http');
const calls = [
  ['host_run_command', { command: 'build', cwd: 'src', background: true, timeout_seconds: 999, detach_after_seconds: 0, approval_id: 'a' },
    '/exec', { command: 'build', cwd: 'src', background: true, timeoutMs: 600000, detachAfterMs: 0, approvalId: 'a' },
    { ok: true, status: 'running', jobId: 'j', resolvedCwd: '/repo/src', stdout: 'started' }],
  ['host_run_command', { command: 'check', cwd: '/outside' },
    '/exec', { command: 'check', cwd: '/outside', background: false, timeoutMs: null, detachAfterMs: null, approvalId: null },
    { ok: false, status: 'awaiting_approval', approvalId: 'b', error: 'pending' }],
  ['host_exec_poll', { job_id: 'j', wait_seconds: 70 }, '/jobs/poll', { jobId: 'j', waitMs: 55000 },
    { ok: true, status: 'done', exitCode: 2, stdoutTail: 'out', stderrTail: 'err' }],
  ['host_exec_kill', { job_id: 'j' }, '/jobs/kill', { jobId: 'j' }, { ok: false, error: 'gone' }],
  ['host_exec_list_jobs', {}, '/jobs/list', {}, { ok: true, jobs: [{ jobId: 'j' }] }],
  ['host_exec_list_approvals', {}, '/approvals/list', {}, { ok: true, approvals: [{ approvalId: 'b' }] }],
  ['host_edit_file', { path: 'f', old_text: 'x', new_text: '', replace_all: true },
    '/fs/edit', { path: 'f', oldText: 'x', newText: '', replaceAll: true },
    { ok: true, replacements: 2, path: '/repo/f', bytes: 0 }],
];
let received = 0;
const server = createServer(async (req, res) => {
  const [, , path, body, reply] = calls[received++];
  assert.equal(req.method, 'POST');
  assert.equal(req.headers.authorization, 'Bearer test-token');
  assert.equal(req.url, path);
  let data = '';
  for await (const chunk of req) data += chunk;
  assert.deepEqual(JSON.parse(data), body);
  res.writeHead(reply.ok ? 200 : 403, { 'Content-Type': 'application/json' });
  res.end(JSON.stringify(reply));
});
server.listen(0, '127.0.0.1', () => {
  const env = {
    ...process.env,
    MULTICC_HOST_EXEC_URL: 'http://127.0.0.1:' + server.address().port + '/',
    MULTICC_HOST_EXEC_TOKEN: 'test-token',
    MULTICC_HOST_EXEC_FILE_MODE: 'remote_mcp',
  };
  const child = execFile(process.execPath, ['-e', process.argv[1]], { env, timeout: 10000 }, (err, stdout) => {
    server.close();
    assert.ifError(err);
    assert.equal(received, calls.length);
    const [list, ...results] = stdout.trim().split('\n').map(line => JSON.parse(line).result);
    for (const [name, args] of calls) {
      const schema = list.tools.find(tool => tool.name === name).inputSchema;
      for (const key of Object.keys(args)) assert.ok(schema.properties[key], key);
    }
    const text = i => results[i].content[0].text;
    assert.equal(results[0].isError, false);
    assert.match(text(0), /running in background \(job_id=j, cwd: \/repo\/src\).*host_exec_poll.*\n--- stdout ---\nstarted/);
    assert.equal(results[1].isError, true);
    assert.match(text(1), /NOT executed.*approvalId=b.*approval_id.*\nError: pending/);
    for (let i = 2; i <= 5; i++) {
      assert.equal(results[i].isError, !calls[i][4].ok);
      assert.deepEqual(JSON.parse(text(i)), calls[i][4]);
    }
    assert.equal(text(6), 'Applied 2 replacement(s) to /repo/f (0 bytes)');
  });
  const requests = [{ method: 'tools/list' }, ...calls.map(([name, args]) => ({
    method: 'tools/call', params: { name, arguments: args },
  }))];
  child.stdin.end(requests.map((request, id) => JSON.stringify({ jsonrpc: '2.0', id, ...request })).join('\n') + '\n');
});
"#;
        let output = std::process::Command::new("node")
            .args(["-e", probe, render_remote_mcp_script()])
            .output()
            .expect("run Node.js MCP fallback test");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn bearer_verification_is_strict() {
        assert!(verify_bearer_token(Some("Bearer secret123"), "secret123"));
        assert!(verify_bearer_token(Some("bearer secret123"), "secret123"));
        assert!(!verify_bearer_token(Some("Bearer wrong"), "secret123"));
        assert!(!verify_bearer_token(Some("Basic secret123"), "secret123"));
        assert!(!verify_bearer_token(None, "secret123"));
        assert!(!verify_bearer_token(Some("Bearer "), ""));
        assert!(verify_raw_token(Some("cap_tok_abc"), "cap_tok_abc"));
        assert!(!verify_raw_token(Some("cap_tok_xyz"), "cap_tok_abc"));
        assert!(!verify_raw_token(Some(""), "cap_tok_abc"));
        assert!(!verify_raw_token(Some("cap_tok_abc"), ""));
    }

    #[test]
    fn path_mapping_handles_remote_local_relative_and_blocks_escape() {
        let local = Path::new("/Users/dev/project");
        let remote = "/home/ubuntu/.multicc-remote/workspaces/m1/abcd";

        assert_eq!(
            map_remote_to_local_cwd(None, remote, local).unwrap(),
            PathBuf::from("/Users/dev/project")
        );
        assert_eq!(
            map_remote_to_local_cwd(Some(remote), remote, local).unwrap(),
            PathBuf::from("/Users/dev/project")
        );
        assert_eq!(
            map_remote_to_local_cwd(Some(&format!("{remote}/src/app")), remote, local).unwrap(),
            PathBuf::from("/Users/dev/project/src/app")
        );
        assert_eq!(
            map_remote_to_local_cwd(Some("native/core"), remote, local).unwrap(),
            PathBuf::from("/Users/dev/project/native/core")
        );
        assert_eq!(
            map_remote_to_local_cwd(Some("/Users/dev/project/tests"), remote, local).unwrap(),
            PathBuf::from("/Users/dev/project/tests")
        );

        // Escape attempts MUST fail closed
        assert!(map_remote_to_local_cwd(Some("../../etc"), remote, local).is_err());
        assert!(map_remote_to_local_cwd(Some("/etc/passwd"), remote, local).is_err());
        assert!(
            map_remote_to_local_cwd(Some(&format!("{remote}/../../secret")), remote, local)
                .is_err()
        );
    }

    #[test]
    fn exec_request_background_fields_default_and_roundtrip() {
        // 旧载荷没有新字段时必须按默认值反序列化（向后兼容）。
        let legacy: HostExecRequest = serde_json::from_str(r#"{"command":"echo hi"}"#).unwrap();
        assert!(!legacy.background);
        assert_eq!(legacy.detach_after_ms, None);
        assert_eq!(legacy.approval_id, None);
        assert_eq!(legacy.detach_delay_ms(), Some(DEFAULT_DETACH_AFTER_MS));
        let mut explicit = legacy;
        explicit.timeout_ms = Some(1_000);
        assert_eq!(explicit.detach_delay_ms(), None);
        explicit.detach_after_ms = Some(123);
        assert_eq!(explicit.detach_delay_ms(), Some(123));
        explicit.detach_after_ms = Some(u64::MAX);
        assert_eq!(explicit.detach_delay_ms(), Some(MAX_TIMEOUT_MS));

        let full: HostExecRequest = serde_json::from_str(
            r#"{"command":"sleep 1","background":true,"detachAfterMs":5000,"approvalId":"appr-x"}"#,
        )
        .unwrap();
        assert!(full.background);
        assert_eq!(full.detach_delay_ms(), Some(0));
        assert_eq!(full.detach_after_ms, Some(5000));
        assert_eq!(full.approval_id.as_deref(), Some("appr-x"));

        // status/jobId 仅在后台场景出现；普通响应保持旧线格式不变。
        let running = HostExecResponse {
            ok: true,
            exit_code: None,
            timed_out: false,
            stdout: String::new(),
            stderr: String::new(),
            duration_ms: 0,
            resolved_cwd: "/tmp".to_string(),
            error: None,
            status: Some("running".to_string()),
            job_id: Some("job-x".to_string()),
        };
        let value = serde_json::to_value(&running).unwrap();
        assert_eq!(value["status"], "running");
        assert_eq!(value["jobId"], "job-x");

        let plain = HostExecResponse {
            status: None,
            job_id: None,
            ..running
        };
        let value = serde_json::to_value(&plain).unwrap();
        assert!(value.get("status").is_none());
        assert!(value.get("jobId").is_none());
    }

    #[test]
    fn jail_mapping_keeps_anchor_and_allows_repo_root() {
        // 锚在链接 worktree，边界放宽到仓库根（两者同属一个仓库）。
        let local = Path::new("/Users/dev/project/.multicc-worktrees/task-x");
        let jail = Path::new("/Users/dev/project");
        let remote = "/Users/dev/project/.multicc-worktrees/task-x";

        // 默认 cwd 与相对路径仍锚在 worktree 本身，不跳主仓 checkout。
        assert_eq!(
            map_remote_to_local_cwd_with_jail(None, remote, local, jail).unwrap(),
            local
        );
        assert_eq!(
            map_remote_to_local_cwd_with_jail(Some("native/core"), remote, local, jail).unwrap(),
            PathBuf::from("/Users/dev/project/.multicc-worktrees/task-x/native/core")
        );
        // 远端别名路径仍映射进 worktree。
        assert_eq!(
            map_remote_to_local_cwd_with_jail(
                Some("/Users/dev/project/.multicc-worktrees/task-x/src"),
                remote,
                local,
                jail
            )
            .unwrap(),
            PathBuf::from("/Users/dev/project/.multicc-worktrees/task-x/src")
        );
        // 主仓绝对路径放行（如在主仓跑全量构建）。
        assert_eq!(
            map_remote_to_local_cwd_with_jail(Some("/Users/dev/project"), remote, local, jail)
                .unwrap(),
            jail
        );
        assert_eq!(
            map_remote_to_local_cwd_with_jail(
                Some("/Users/dev/project/native"),
                remote,
                local,
                jail
            )
            .unwrap(),
            PathBuf::from("/Users/dev/project/native")
        );
        // 相对 `../..` 回到仓库根放行，再往上越出仓库拒绝。
        assert_eq!(
            map_remote_to_local_cwd_with_jail(Some("../.."), remote, local, jail).unwrap(),
            jail
        );
        assert!(map_remote_to_local_cwd_with_jail(Some("../../.."), remote, local, jail).is_err());
        // 仓库之外仍拒绝。
        assert!(
            map_remote_to_local_cwd_with_jail(Some("/etc/passwd"), remote, local, jail).is_err()
        );
        assert!(
            map_remote_to_local_cwd_with_jail(Some("/Users/dev/other"), remote, local, jail)
                .is_err()
        );
        // jail 不是 local 的祖先时边界自动收缩回 local（失败关闭）。
        assert!(map_remote_to_local_cwd_with_jail(
            Some("/Users/dev/project/native"),
            remote,
            local,
            Path::new("/Users/dev/unrelated")
        )
        .is_err());
    }

    #[test]
    fn expand_jail_root_finds_repo_and_linked_worktree_roots() {
        let base = std::env::temp_dir().join(format!(
            "multicc-host-exec-jail-test-{}-{}",
            std::process::id(),
            "expand"
        ));
        let _ = std::fs::remove_dir_all(&base);
        // 普通仓库：子目录向上找到仓库根。
        let repo = base.join("repo");
        let deep = repo.join("crates/a/src");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(&deep).unwrap();
        assert_eq!(
            expand_jail_root_to_repo_root(&deep),
            lexical_normalize(&repo)
        );

        // 链接 worktree：.git 文件 + commondir，解析回主仓根。
        let gitdir = repo.join(".git/worktrees/wt1");
        std::fs::create_dir_all(&gitdir).unwrap();
        std::fs::write(gitdir.join("commondir"), "../..\n").unwrap();
        let wt = base.join("elsewhere/wt1");
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::write(wt.join(".git"), format!("gitdir: {}\n", gitdir.display())).unwrap();
        assert_eq!(expand_jail_root_to_repo_root(&wt), wt);
        std::fs::write(
            gitdir.join("gitdir"),
            wt.join(".git").to_string_lossy().as_bytes(),
        )
        .unwrap();
        assert_eq!(
            expand_jail_root_to_repo_root(&wt.join("sub/dir")),
            lexical_normalize(&repo)
        );

        // 无 git 标记：原样返回。
        let plain = base.join("plain/sub");
        std::fs::create_dir_all(&plain).unwrap();
        assert_eq!(
            expand_jail_root_to_repo_root(&plain),
            lexical_normalize(&plain)
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn utf8_truncation_keeps_valid_string() {
        let s = "你好世界abcdef";
        let truncated = truncate_utf8_bytes(s.as_bytes(), 7);
        assert!(truncated.contains("output truncated"));
        assert_eq!(truncate_utf8_bytes(b"hello", 10), "hello");
    }

    #[test]
    fn apply_fs_edit_enforces_uniqueness_unless_replace_all() {
        assert_eq!(
            apply_fs_edit("foo bar baz", "bar", "BAR", false).unwrap(),
            ("foo BAR baz".to_string(), 1)
        );
        assert!(apply_fs_edit("foo foo", "foo", "bar", false).is_err());
        assert_eq!(
            apply_fs_edit("foo foo", "foo", "bar", true).unwrap(),
            ("bar bar".to_string(), 2)
        );
        assert!(apply_fs_edit("hello", "missing", "x", false).is_err());
        assert!(apply_fs_edit("hello", "", "x", false).is_err());
    }
}
