use super::*;
use crate::router_mcp::{loopback_endpoint, CAPABILITY_HEADER, TOOL_PATH};
use multicc_core::{js, session_question};

pub const ALLOW_ONCE: &str = "允许本次执行";

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ApprovalMeta {
    pub(super) approval_id: String,
    command: String,
    requested_cwd: String,
    target_path: PathBuf,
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
        if meta.command != req.command || meta.requested_cwd != cwd || meta.target_path != path {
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
        command: req.command.clone(),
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
