use super::*;
use crate::router_mcp::{loopback_endpoint, CAPABILITY_HEADER, TOOL_PATH};
use multicc_core::{js, session_question};
use sha2::{Digest, Sha256};

pub const ALLOW_ONCE: &str = "允许本次执行";

/// ECMAScript `String.prototype.trim` semantics, matching the task-shell
/// normalizer. Rust `str::trim` keeps U+FEFF/ZWNBSP and would let a shared
/// user smuggle the approval answer past the gateway guard.
pub fn is_allow_once_answer(text: &str) -> bool {
    js::JsString::from_rust_str(text).trim().utf8_lossy_bytes() == ALLOW_ONCE.as_bytes()
}

fn command_digest(command: &str) -> String {
    format!("{:x}", Sha256::digest(command.as_bytes()))
}

fn command_preview(command: &str) -> String {
    let flat: String = command
        .chars()
        .filter(|ch| *ch != '\n' && *ch != '\r')
        .take(120)
        .collect();
    if command.chars().count() > 120 {
        format!("{flat}…")
    } else {
        flat
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ApprovalMeta {
    pub(super) approval_id: String,
    /// Redacted-for-display preview only; the full command never persists.
    command: String,
    command_digest: String,
    requested_cwd: String,
    pub(super) target_path: PathBuf,
    pub(super) created_at_ms: u64,
    pub(super) status: String,
    turn_id: String,
    request_id: String,
}

impl ApprovalMeta {
    fn question(&self) -> Value {
        json!({
            "question": format!("远程会话申请在工作区范围外执行命令。\n目标目录：{}\n命令：{}\n批准编号：{}",
                self.target_path.display(), self.command, self.approval_id),
            "options": ["拒绝", ALLOW_ONCE],
            "reason": "仅允许在此目录执行一次所示命令。"
        })
    }

    fn question_id(&self, session: &str) -> Result<String, String> {
        let signal = session_question::tool_signal(
            session,
            &self.turn_id,
            &js::from_serde(&self.question()),
        )
        .map_err(|_| "审批问题无效或过长")?;
        js::to_serde(&signal)["requestId"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| "审批问题缺少编号".into())
    }
}

pub(super) async fn load_approval_meta(dir: &Path, approval_id: &str) -> Option<ApprovalMeta> {
    let text = tokio::fs::read(dir.join(format!("{approval_id}.json")))
        .await
        .ok()?;
    let mut meta: ApprovalMeta = serde_json::from_slice(&text).ok()?;
    if meta.approval_id != approval_id {
        return None;
    }
    if dir.join(format!("{approval_id}.used")).exists() {
        meta.status = "consumed".into();
    } else if now_ms().saturating_sub(meta.created_at_ms) > APPROVAL_TTL_MS {
        meta.status = "expired".into();
    }
    Some(meta)
}

/// Drop expired approval records so inline credentials in command previews do
/// not linger in the temp directory beyond the approval TTL.
pub(super) async fn cleanup_expired(dir: &Path) {
    let mut rd = match tokio::fs::read_dir(dir).await {
        Ok(rd) => rd,
        Err(_) => return,
    };
    while let Ok(Some(entry)) = rd.next_entry().await {
        let stem = entry
            .file_name()
            .to_string_lossy()
            .trim_end_matches(".json")
            .to_string();
        if !valid_prefixed_id(&stem, "appr") {
            continue;
        }
        let Some(meta) = load_approval_meta(dir, &stem).await else {
            continue;
        };
        if meta.status == "expired" {
            let _ = tokio::fs::remove_file(dir.join(format!("{stem}.json"))).await;
            let _ = tokio::fs::remove_file(dir.join(format!("{stem}.used"))).await;
        }
    }
}

enum Decision {
    Allowed(PathBuf),
    Pending(ApprovalMeta),
}

async fn authorize(state: &ServerState, req: &HostExecRequest) -> Result<Decision, String> {
    let router = state
        .local_router
        .as_ref()
        .filter(|cfg| cfg.is_valid() && !cfg.session_id.is_empty() && !cfg.turn_id.is_empty())
        .ok_or("本机审批通道不可用")?;
    let cwd = req.cwd.as_deref().unwrap_or_default().trim();
    if cwd.is_empty() || req.env.as_ref().is_some_and(|env| !env.is_empty()) {
        return Err("越界命令必须指定目录，且不支持额外环境变量".into());
    }
    let path = tokio::fs::canonicalize(state.local_root.join(cwd))
        .await
        .map_err(|_| "目标目录不存在")?;
    if !path.is_dir()
        || path.to_str().is_none()
        || cwd.chars().any(char::is_control)
        || path.to_string_lossy().chars().any(char::is_control)
        || req
            .command
            .chars()
            .any(|ch| ch.is_control() && ch != '\n' && ch != '\t')
    {
        return Err("审批目标目录或命令无效".into());
    }
    let dir = &state.approvals_dir;
    if let Some(id) = req.approval_id.as_deref() {
        if !valid_prefixed_id(id, "appr") {
            return Err("审批编号无效".into());
        }
        let meta = load_approval_meta(dir, id).await.ok_or("审批不存在")?;
        if meta.status != "awaiting_approval" {
            return Err("审批已被消费或已过期".into());
        }
        if meta.turn_id == router.turn_id
            || router.approved_question_id != meta.request_id
            || meta.question_id(&router.session_id)? != meta.request_id
        {
            return Err("仅在用户明确允许本次执行后的答复回合可重试".into());
        }
        if meta.command_digest != command_digest(&req.command)
            || meta.requested_cwd != cwd
            || meta.target_path != path
        {
            return Err("命令或目标目录与获批内容不一致".into());
        }
        tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dir.join(format!("{id}.used")))
            .await
            .map_err(|_| "审批已被消费或无法锁定")?;
        return Ok(Decision::Allowed(path));
    }
    let mut meta = ApprovalMeta {
        approval_id: new_prefixed_id("appr")?,
        command: command_preview(&req.command),
        command_digest: command_digest(&req.command),
        requested_cwd: cwd.to_owned(),
        target_path: path,
        created_at_ms: now_ms(),
        status: "awaiting_approval".into(),
        turn_id: router.turn_id.clone(),
        request_id: String::new(),
    };
    meta.request_id = meta.question_id(&router.session_id)?;
    let record = dir.join(format!("{}.json", meta.approval_id));
    write_json_atomic(
        &record,
        &serde_json::to_value(&meta).map_err(|err| err.to_string())?,
    )?;
    let endpoint = loopback_endpoint(&router.base_url).ok_or("审批地址无效")?;
    let receipt = async {
        reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(15))
            .build()
            .ok()?
            .post(format!("http://{endpoint}{TOOL_PATH}wait_for_user_answer"))
            .header(CAPABILITY_HEADER, &router.capability)
            .json(&json!({"arguments":meta.question()}))
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?
            .json::<Value>()
            .await
            .ok()
    }
    .await
    .unwrap_or_default();
    if receipt["ok"] != true
        || receipt["result"]["ok"] != true
        || receipt["result"]["status"] != "waiting_reply_signal_recorded"
        || receipt["result"]["request_id"] != meta.request_id
    {
        let _ = tokio::fs::remove_file(record).await;
        return Err("未收到本机审批卡登记回执，命令未执行".into());
    }
    Ok(Decision::Pending(meta))
}

// axum `Response` is intentionally returned inline so HTTP error paths stay
// allocation-free on the hot allow-once path.
#[allow(clippy::result_large_err)]
pub(super) async fn authorize_cwd(
    state: &ServerState,
    req: &HostExecRequest,
    reason: String,
) -> Result<PathBuf, Response> {
    let body = match authorize(state, req).await {
        Ok(Decision::Allowed(path)) => return Ok(path),
        Ok(Decision::Pending(meta)) => json!({
            "ok":false,"status":"awaiting_approval","approvalId":meta.approval_id,
            "resolvedCwd":meta.target_path,"error":"已向用户发送审批卡。请结束本轮，用户明确允许后使用原命令、目录和审批编号重试。"
        }),
        Err(error) => json!({"ok":false,"error":format!("{reason}。{error}")}),
    };
    Err((StatusCode::FORBIDDEN, Json(body)).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allow_once_matching_uses_js_trim() {
        assert!(is_allow_once_answer(&format!("\u{FEFF}{ALLOW_ONCE}")));
        assert!(is_allow_once_answer(&format!("{ALLOW_ONCE}\u{FEFF}")));
        assert!(is_allow_once_answer(&format!("  {ALLOW_ONCE}\u{00A0}")));
        assert!(!is_allow_once_answer(ALLOW_ONCE.trim_start_matches('允')));
        assert!(!is_allow_once_answer(""));
    }

    #[test]
    fn command_preview_flattens_and_truncates() {
        let short = command_preview("echo hello");
        assert_eq!(short, "echo hello");
        let long = command_preview(&format!("cargo build\n--release {}", "x".repeat(300)));
        assert_eq!(long.chars().count(), 121);
        assert!(long.ends_with('…'));
        assert!(!long.contains('\n'));
    }

    #[test]
    fn command_digest_is_stable_and_sensitive() {
        let digest = command_digest("npm run build:production");
        assert_eq!(digest, command_digest("npm run build:production"));
        assert_ne!(digest, command_digest("npm run build:production --force"));
        assert_eq!(digest.len(), 64);
    }
}
