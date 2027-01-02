use super::*;

pub const CATEGORIES: [&str; 12] = [
    "authentication_permission",
    "billing_quota",
    "rate_limit",
    "provider_transient",
    "network",
    "timeout",
    "invalid_request_model",
    "context_token_limit",
    "tool_protocol",
    "cancel_shutdown",
    "adapter_configuration",
    "unknown",
];

pub const API_ERROR_SIGNATURES: [&str; 6] = [
    "API Error",
    "503",
    "Connection closed",
    "Overloaded",
    "Internal server error",
    "The system is busy",
];

pub(super) const TRUSTED_TEXT_SOURCES: [&str; 21] = [
    "anthropic_event",
    "claude_result",
    "claude-exp_event",
    "codex_event",
    "codex-exp_event",
    "opencode_event",
    // A provider error the CLI swallowed but wrote to its own log. The text is
    // the provider's own error string, so it classifies exactly like an event:
    // dropping it here left every log-surfaced failure at category=unknown,
    // which is what kept Auto from switching lines on them.
    "opencode_log",
    "qoder_result",
    "zcode_event",
    "kimi_event",
    "codebuddy_result",
    "dsh_event",
    "grok_event",
    "agy_event",
    "commandcode_event",
    "pi_event",
    "builtin_event",
    "process_stderr",
    "aux_http",
    "host_interruption",
    "classifier_legacy",
];

pub(super) const NETWORK_CODES: [&str; 15] = [
    "econnreset",
    "econnrefused",
    "econnaborted",
    "enotfound",
    "eai_again",
    "epipe",
    "err_network",
    "fetch_failed",
    "socket_hang_up",
    "stale_connection",
    "network_down",
    "proxy_unavailable",
    "stream_suspended",
    "connection_closed_mid_response",
    "connection_closed_before_response",
];
pub(super) const TIMEOUT_CODES: [&str; 14] = [
    "etimedout",
    "timeout",
    "connect_timeout",
    "read_timeout",
    "overall_timeout",
    "deadline_exceeded",
    "und_err_connect_timeout",
    "headers_timeout",
    "watchdog",
    "stream_idle_timeout",
    "model_request_deadline",
    "model_connect_timeout",
    "response_stalled_mid_stream",
    "response_stalled_before_response",
];
pub(super) const CONTEXT_CODES: [&str; 6] = [
    "context_length_exceeded",
    "context_window_exceeded",
    "too_many_tokens",
    "max_tokens_exceeded",
    "max_output_tokens",
    "length_limit",
];
pub(super) const AUTH_CODES: [&str; 7] = [
    "authentication_error",
    "permission_denied",
    "unauthorized",
    "forbidden",
    "invalid_api_key",
    "invalid_authentication",
    "insufficient_scope",
];
pub(super) const BILLING_CODES: [&str; 6] = [
    "billing_error",
    "insufficient_balance",
    "insufficient_quota",
    "quota_exceeded",
    "usage_limit_exceeded",
    "credit_balance_exhausted",
];
pub(super) const RATE_CODES: [&str; 3] = ["rate_limit_error", "rate_limited", "too_many_requests"];
pub(super) const PROVIDER_TRANSIENT_CODES: [&str; 7] = [
    "server_error",
    "api_error",
    "overloaded",
    "overloaded_error",
    "internal_error",
    "internal_server_error",
    "server_error_mid_response",
];
pub(super) const CONFIG_CODES: [&str; 15] = [
    "provider_unavailable",
    "provider_config_invalid",
    "missing_provider",
    "missing_base_url",
    "spawn_failed",
    "cli_not_installed",
    "cli_resume_mismatch",
    "eacces",
    "enoent",
    "enoexec",
    "spawn_eacces",
    "spawn_enoent",
    "spawn_enoexec",
    "exit_13",
    crate::mutagen_runtime::AGY_WORKSPACE_SYNC_ERROR,
];
pub(super) const TOOL_CODES: [&str; 5] = [
    "invalid_tool_arguments",
    "tool_schema_error",
    "tool_protocol_error",
    "mcp_error",
    "function_call_error",
];

pub(super) const SDK_STARTUP_FAILURE_LABELS: [(&str, &str); 17] = [
    ("org_pin_api_key_conflict", "组织策略要求使用网关登录，但环境里配置了 Anthropic API Key/Token；请改用组织要求的登录方式或移除冲突的密钥"),
    ("provider_not_allowed", "当前 Provider 不在组织 managed settings 的 allowedProviders 允许列表中；请切换到被允许的 Provider，或请管理员调整策略"),
    ("org_verify_failed", "登录所属组织校验未通过（网络问题或令牌已失效）；请重新登录后重试"),
    ("org_pin_mismatch", "当前登录所属组织不受策略允许；请切换到组织允许的账号"),
    ("managed_settings_invalid", "组织 managed settings 策略文件无效；请检查 managed-settings.json 内容"),
    ("remote_settings_required_unavailable", "策略要求远程设置但当前获取失败；请检查网络后重试"),
    ("gateway_signin_required", "需要先登录网关；请完成网关登录后再使用该 Provider"),
    ("gateway_access_denied", "网关拒绝了本次访问；请确认网关账号权限"),
    ("proxy_invalid", "代理配置无效；请检查代理设置"),
    ("temp_dir_unusable", "临时目录不可用；请检查 TMPDIR 权限与磁盘空间"),
    ("cwd_unavailable", "工作目录不可用；请确认会话目录存在且可访问"),
    ("shell_tool_missing", "Windows 缺少 Shell 工具（Git Bash 未安装且 PowerShell 缺失或被关闭）；请安装 Git Bash 或启用 PowerShell"),
    ("session_held_by_background", "要恢复的会话仍在后台运行；请先结束该后台会话或稍后重试"),
    ("worktree_resume_refused", "会话 worktree 安全检查未通过，恢复被拒绝；请在新目录重开会话"),
    ("worktree_unverified", "会话 worktree 暂时无法校验；稍后重试可能成功"),
    ("cli_version_too_old", "Claude Code 版本过旧，低于 Anthropic 要求的最低版本；请升级 CLI"),
    ("bypass_root", "root 用户下不允许使用 bypassPermissions 模式；请改用非 root 用户运行"),
];

pub(super) const HOST_STOP_LABELS: [(&str, &str); 9] = [
    ("shutdown", "本轮因服务重启或关闭被中断"),
    ("server_shutting_down", "本轮因服务重启或关闭被中断"),
    ("sigint", "本轮因服务重启或关闭被中断"),
    ("sigterm", "本轮因服务重启或关闭被中断"),
    ("user_cancel", "本轮被用户取消"),
    ("new_user_message", "本轮因新消息被打断"),
    ("cli_switch", "本轮因切换 CLI 车道被中断"),
    ("relocate", "本轮因会话迁移被中断"),
    ("session_delete", "本轮因会话被删除而终止"),
];

pub(super) const NON_PROVIDER_SOURCES: [&str; 2] = ["host_interruption", "classifier_legacy"];

pub(super) const RETRYABLE: [&str; 5] = [
    "rate_limit",
    "provider_transient",
    "network",
    "timeout",
    "unknown",
];

pub(super) const RESET_UNIT_MS: [(&str, f64); 7] = [
    ("second", 1000.0),
    ("sec", 1000.0),
    ("minute", 60_000.0),
    ("min", 60_000.0),
    ("hour", 3_600_000.0),
    ("hr", 3_600_000.0),
    ("day", 86_400_000.0),
];
pub(super) const MAX_PARSED_RESET_MS: f64 = 30.0 * 86_400_000.0;

pub(super) const TRAILING_ENVELOPE_MAX_CONTENT: usize = 400;
pub(super) const TRAILING_ENVELOPE_TAIL_WINDOW: usize = 600;
pub(super) const MAX_TRAILING_ENVELOPE_CHAIN: usize = 8;

// ---------------------------------------------------------------------------
// Canonical JavaScript regex sources. These are exactly the patterns of the
// pre-migration JS module (no `/i` flag); [`pattern`] turns one into the Rust
// engine's equivalent. `ERROR_ONLY_PREFIX_RE` and `TRAILING_ERROR_ENVELOPE_RE`
// are exported to JS from here, so the pattern text exists once.
// ---------------------------------------------------------------------------

pub const ERROR_ONLY_PREFIX_SOURCE: &str = r"^(?:api\s*error|failed to authenticate|error:|codex\s*(?:exec\s*|exp\s*)?(?:error|出错)|claude\s*(?:error|出错)|opencode\s*(?:error|出错)|qoder\s*(?:error|出错)|zcode\s*(?:error|出错)|kimi\s*(?:error|出错)|codebuddy\s*(?:error|出错)|dsh\s*(?:error|出错)|grok\s*(?:error|出错)|pi\s*(?:error|出错)|stream disconnected|connection (?:closed|reset|refused)|request (?:failed|timed out)|request rejected\s*\(\s*[45]\d\d\s*\)|rate limit|overloaded|internal server error|service unavailable|timeout|timed out|\[error\]|exceeded retry limit|response stalled)";

pub const TRAILING_ERROR_ENVELOPE_SOURCE: &str = r#"(?:^|[\n。：:；;.!?()（)）」』”’"])\s*(failed to authenticate\b[^\n]{0,80}?api\s*error\s*:|api\s*error\s*:)[^\n。！？]{0,400}\s*$"#;

pub(super) const QUOTA_EXHAUSTION: [&str; 13] = [
    r"\b402\b",
    r"insufficient (?:balance|quota|credit|funds)",
    r"\bbilling\b",
    r"usage limit",
    r"credit balance",
    r"exceed(?:ed|s|ing)?\b[^.\n]{0,60}?\bquota\b",
    r"\bquota\b[^\n]{0,40}?\b(?:exceeded|exhausted|reached|depleted|used up|resets?|will be reset|has been reset)\b",
    r"\b(?:weekly|daily|monthly|hourly|5-hour|five-hour|7-day|24-hour)\b[^.\n]{0,40}?\b(?:quota|limit)\b",
    r"waiting for the reset",
    r"upgrade your plan",
    r"purchase extra usage",
    r"\b(?:hit|reached)\s+your\s+limit\b",
    "额度不足|余额不足|剩余额度|额度已用尽|额度用尽|配额不足|配额已用尽|超出配额|用量上限",
];

pub(super) const MODEL_ENTITLEMENT: [&str; 6] = [
    r"usage credits? (?:are|is) required",
    r"extra usage (?:is|are) required",
    r"not available on (?:your|this) plan",
    r"not included in (?:your|this) plan",
    "暂未开放",
    "套餐不支持",
];

pub(super) const RESET_IN_TEXT_SOURCE: &str = r"\breset(?:s|ting)?\s+in\s+(\d+(?:\.\d+)?)\s*(seconds?|secs?|minutes?|mins?|hours?|hrs?|days?)\b";
pub(super) const RESET_IN_ZH_TEXT_SOURCE: &str =
    r"(?:约\s*)?((?:\d+\s*(?:天|小时|分钟?|秒)\s*)+)后(?:重置|恢复)";
pub(super) const RESET_AT_TEXT_SOURCE: &str = r"\breset(?:s|ting)?\s+(?:at|on)\s+(\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}(?::\d{2})?(?:\.\d+)?(?:\s*(?:Z|[+-]\d{2}:?\d{2}))?)";

pub(super) const QUOTA_GUARD_CODE_SOURCE: &str = r#""code"\s*:\s*"quota[_-]?guard"#;
pub(super) const QUOTA_GUARD_ERROR_SOURCE: &str = r#""error"\s*:\s*"[^"]{0,200}quota[ _-]?guard"#;

pub(super) const TRAILING_ENVELOPE_HEAD_SOURCE: &str =
    r"(?:failed to authenticate\b[^\n]{0,80}?api\s*error\s*:|api\s*error\s*:)";

pub(super) const STRONG_HEAD_SOURCES: [&str; 4] = [
    r"^api\s*error\s*:\s*[45]\d\d\b",
    r"^api\s*error\s*:\s*request rejected\s*\(\s*\d{3}\s*\)",
    r"^api\s*error\s*:\s*(?:the operation timed out|unable to connect to api|connection error|response stalled\b)",
    r"^failed to authenticate\b",
];

pub(super) const ENVELOPE_STATUS_SOURCE: &str = r"\b([45]\d\d)\b";

pub(super) const HARMLESS_STDERR_LINE_SOURCES: [&str; 7] = [
    r"failed to load skill \[[^\]]*\]:?\s*missing ",
    r"codex_core::util: \w+ without active item\b",
    r"codex_core::util: Custom tool call output is missing for call id:",
    r"failed to refresh available models",
    r"failed to renew cache TTL",
    r"state db returned stale rollout path for thread",
    r"^Reading additional input from stdin\.\.\.$",
];

pub(super) const CLAUDE_ERROR_ENVELOPE_CODES: [(&str, &str); 5] = [
    (
        "response_stalled_mid_stream",
        r"response stalled mid-stream",
    ),
    (
        "response_stalled_before_response",
        r"response stalled while thinking",
    ),
    ("server_error_mid_response", r"server error mid-response"),
    (
        "connection_closed_mid_response",
        r"connection closed mid-response",
    ),
    (
        "connection_closed_before_response",
        r"connection closed while thinking",
    ),
];

pub(super) const TEXT_FALLBACK_AUTH_SOURCE: &str = r"\b(?:401|403)\b|unauthori[sz]ed|forbidden|authentication (?:failed|required)|failed to authenticate|authorization failed|invalid api key|insufficient scope|please (?:use|run)\s*\/login|please log\s*in again|oauth token revoked|token (?:has been |was )?revoked|credentials? (?:have been |were )?revoked|not logged in|login required|未登录|请先登录|尚未登录";
pub(super) const TEXT_FALLBACK_RATE_SOURCE: &str = r"\b429\b|rate limit|too many requests";
pub(super) const TEXT_FALLBACK_CONTEXT_SOURCE: &str = r"context (?:window|length)|too many tokens|maximum context|max(?:imum)? output tokens?|token limit";
pub(super) const TEXT_FALLBACK_TOOL_SOURCE: &str = r"invalid tool|tool (?:schema|arguments?|protocol)|mcp (?:error|failed)|function (?:arguments?|call) error";
pub(super) const TEXT_FALLBACK_CANCEL_SOURCE: &str =
    r"cancelled by user|canceled by user|server (?:is )?shutting down|sigterm|sigint";
pub(super) const TEXT_FALLBACK_INVALID_SESSION_SOURCE: &str =
    r"invalid session id\. must be a valid uuid\b";
pub const TEXT_FALLBACK_NO_SESSION_SOURCE: &str = r"no conversation found with session id\b";
pub(super) const TEXT_FALLBACK_AGY_NO_CONVERSATION_SOURCE: &str =
    r#"\bconversation\s+(?:"[^"\r\n]+"|'[^'\r\n]+'|\[id\]|[^\s\r\n]+)\s+not found\b"#;
pub(super) const TEXT_FALLBACK_CODEX_NO_ROLLOUT_SOURCE: &str = r"no rollout found for thread id\b|cannot change this thread's model provider\b|uses model provider\b[^\n]{0,160}?which is no longer configured";
pub(super) const TEXT_FALLBACK_SESSION_BUSY_SOURCE: &str =
    r"\bsession id\s+\S+\s+is already in use\b";
pub(super) const TEXT_FALLBACK_CONFIG_SOURCE: &str = r"provider (?:config|configuration).*(?:missing|invalid)|missing (?:provider|base url)|cli not installed|spawn failed|\b(?:eacces|enoent|enoexec)\b|\bexit(?:ed)?(?:\s+(?:code|status))?\s*[:=]?\s*-13\b";
pub(super) const TEXT_FALLBACK_TIMEOUT_SOURCE: &str =
    r"etimedout|timed? out|timeout|deadline exceeded|response stalled|stream idle";
pub(super) const TEXT_FALLBACK_NETWORK_SOURCE: &str = r"enotfound|dns|tls|certificate|econnreset|connection reset|connection closed|connection ?refused|unable to connect|socket hang|network error|fetch failed|stream disconnected|proxy_unavailable|circuit-breaker cooldown|代理处于熔断冷却";
pub(super) const TEXT_FALLBACK_TRANSIENT_SOURCE: &str = r"\b(?:500|502|503|504|529)\b|overloaded|at capacity|server error|internal server error|service unavailable|bad gateway|system is busy";
pub(super) const TEXT_FALLBACK_INVALID_SOURCE: &str = r"\b(?:400|404|409|422)\b|invalid request|validation error|unsupported model|model not found|unprocessable";

// ---------------------------------------------------------------------------
// ECMAScript string and number helpers.
// ---------------------------------------------------------------------------

/// One JS regex source turned into the `regex` crate's equivalent over the
/// UTF-16 unit view.
pub(super) fn pattern(source: &str, ci: bool) -> String {
    let chars: Vec<char> = source.chars().collect();
    let mut out = String::with_capacity(source.len() + 16);
    let mut in_class = false;
    let mut index = 0;
    while index < chars.len() {
        let c = chars[index];
        if c == '\\' {
            let Some(&next) = chars.get(index + 1) else {
                out.push(c);
                break;
            };
            match next {
                's' => {
                    if in_class {
                        out.push_str(SPACE);
                    } else {
                        out.push('[');
                        out.push_str(SPACE);
                        out.push(']');
                    }
                }
                'w' => {
                    if in_class {
                        out.push_str(WORD);
                    } else {
                        out.push('[');
                        out.push_str(WORD);
                        out.push(']');
                    }
                }
                'd' => {
                    if in_class {
                        out.push_str("0-9");
                    } else {
                        out.push_str("[0-9]");
                    }
                }
                'b' => out.push_str("(?-u:\\b)"),
                '/' => out.push('/'),
                other => {
                    out.push('\\');
                    out.push(other);
                }
            }
            index += 2;
            continue;
        }
        match c {
            '[' => {
                in_class = true;
                out.push(c);
            }
            ']' if in_class => {
                in_class = false;
                out.push(c);
            }
            '.' if !in_class => out.push_str("[^\\n\\r\u{2028}\u{2029}]"),
            c if ci && c.is_ascii_alphabetic() => {
                // JS `/i` without `u` folds ASCII letters onto ASCII letters
                // only, so an explicit pair is exact. No source uses a letter
                // range inside a class, where duplication would change it.
                let lower = c.to_ascii_lowercase();
                let upper = c.to_ascii_uppercase();
                if in_class {
                    out.push(lower);
                    out.push(upper);
                } else {
                    out.push('[');
                    out.push(lower);
                    out.push(upper);
                    out.push(']');
                }
            }
            _ => out.push(c),
        }
        index += 1;
    }
    out
}

pub(super) fn compile(source: &str, ci: bool) -> Regex {
    Regex::new(&pattern(source, ci)).expect("api error policy regex")
}

/// The "No conversation found with session ID" detector, shared with
/// `missing_resume_recovery` so both consumers compile one source string with
/// one exact semantics (ASCII word boundary, not the Unicode one). Callers run
/// it over lowercased text, exactly like [`text_fallback_category`].
pub fn no_session_regex() -> &'static Regex {
    static NO_SESSION_SHARED: OnceLock<Regex> = OnceLock::new();
    NO_SESSION_SHARED.get_or_init(|| compile(TEXT_FALLBACK_NO_SESSION_SOURCE, false))
}

/// Detect CLI output reporting that a session UUID is already locked/in use
/// (e.g. `Error: Session ID <uuid> is already in use.`). Reuses
/// [`TEXT_FALLBACK_SESSION_BUSY_SOURCE`] compiled once with JS-compatible
/// case-insensitive ASCII matching.
pub fn is_session_id_in_use(text: &str) -> bool {
    static SESSION_BUSY_SHARED: OnceLock<Regex> = OnceLock::new();
    let regex =
        SESSION_BUSY_SHARED.get_or_init(|| compile(TEXT_FALLBACK_SESSION_BUSY_SOURCE, true));
    regex.is_match(text)
}

/// Generic missing/expired native session detector for non-Claude/Codex/AGY CLIs
/// (e.g. ZCode, Kimi, Qoder, CodeBuddy, Pi, Dsh, CommandCode, OpenCode, Grok).
const TEXT_FALLBACK_GENERIC_MISSING_SESSION_SOURCE: &str = concat!(
    r#"\bsession(?:\s+id|\s+file)?\s+(?:"[^"\r\n]+"|'[^'\r\n]+'|\[id\]|[^\s\r\n]+)\s+(?:not found|does not exist|no longer exists|expired|is invalid)\b"#,
    r"|\bsession\s+(?:not found|does not exist|no longer exists|expired)\b",
    r"|\bconversation\s+(?:not found|does not exist|no longer exists|expired)\b",
    r#"|\bthread\s+(?:"[^"\r\n]+"|'[^'\r\n]+'|\[id\]|[^\s\r\n]+)\s+not found\b"#,
    r"|\bthread\s+(?:not found|does not exist)\b",
    r"|\b(?:no such|unknown|missing|invalid)\s+(?:session|conversation|thread)(?:\s+id)?\b",
    r"|\b(?:failed to|cannot|could not|unable to)\s+(?:resume|load)\s+(?:session|conversation|thread)\b",
    r"|\bzcode_invalid_session_id\b"
);

/// Detect CLI output reporting that the native session/conversation/thread ID
/// passed for resume no longer exists or cannot be resumed on the active CLI.
/// Never matches "session id ... is already in use" or generic "model not found".
pub fn is_missing_native_session(_cli: &str, text: &str) -> bool {
    if text.trim().is_empty() || is_session_id_in_use(text) {
        return false;
    }
    static INVALID_SESSION_RE: OnceLock<Regex> = OnceLock::new();
    static AGY_NO_CONV_RE: OnceLock<Regex> = OnceLock::new();
    static CODEX_NO_ROLLOUT_RE: OnceLock<Regex> = OnceLock::new();
    static GENERIC_MISSING_RE: OnceLock<Regex> = OnceLock::new();
    let lower = text.to_lowercase();
    no_session_regex().is_match(&lower)
        || INVALID_SESSION_RE
            .get_or_init(|| compile(TEXT_FALLBACK_INVALID_SESSION_SOURCE, false))
            .is_match(&lower)
        || AGY_NO_CONV_RE
            .get_or_init(|| compile(TEXT_FALLBACK_AGY_NO_CONVERSATION_SOURCE, false))
            .is_match(&lower)
        || CODEX_NO_ROLLOUT_RE
            .get_or_init(|| compile(TEXT_FALLBACK_CODEX_NO_ROLLOUT_SOURCE, false))
            .is_match(&lower)
        || GENERIC_MISSING_RE
            .get_or_init(|| compile(TEXT_FALLBACK_GENERIC_MISSING_SESSION_SOURCE, false))
            .is_match(&lower)
}

pub(super) fn compiled(
    cell: &'static OnceLock<Vec<Regex>>,
    sources: &[&str],
    ci: bool,
) -> &'static [Regex] {
    cell.get_or_init(|| sources.iter().map(|source| compile(source, ci)).collect())
}

pub(super) fn any_match(regexes: &[Regex], text: &JsString) -> bool {
    let view = to_unit_view(text);
    regexes.iter().any(|regex| regex.is_match(&view))
}

/// The capture groups of the first match of `regex` in `text`.
pub(super) fn first_captures(regex: &Regex, text: &JsString) -> Option<Vec<Option<JsString>>> {
    let view = to_unit_view(text);
    let found = regex.captures(&view)?;
    Some(
        (1..found.len())
            .map(|index| found.get(index).map(|m| from_unit_view(m.as_str())))
            .collect(),
    )
}
