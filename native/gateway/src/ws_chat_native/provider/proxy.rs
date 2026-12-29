use super::*;

#[derive(Clone)]
pub(in crate::ws_chat_native) struct ProxySwitchOutcome {
    pub attempted_provider_ids: Vec<String>,
    pub active_provider: Provider,
}

#[derive(Clone)]
pub(in crate::ws_chat_native) struct ProxyFailoverContext {
    pub app: Arc<crate::app::App>,
    pub session_id: String,
    pub turn_id: String,
    pub record: V,
    pub prompt: String,
    pub session: Arc<tokio::sync::Mutex<super::super::Session>>,
    pub switch_outcome: Arc<tokio::sync::Mutex<Option<ProxySwitchOutcome>>>,
    pub switch_seq: Arc<std::sync::atomic::AtomicU32>,
}

#[derive(Clone)]
pub(in crate::ws_chat_native) enum ProxyFailoverResolver {
    Live(ProxyFailoverContext),
    #[cfg(test)]
    Static(Arc<Vec<Provider>>),
}

pub(in crate::ws_chat_native) struct Proxy {
    pub(super) stop: watch::Sender<bool>,
    pub(super) server: JoinHandle<()>,
    pub(super) fault_recorded: Arc<AtomicBool>,
    pub(super) failover_resolver: Arc<tokio::sync::RwLock<Option<ProxyFailoverResolver>>>,
}

impl Proxy {
    pub(in crate::ws_chat_native) fn fault_recorded_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.fault_recorded)
    }

    pub(in crate::ws_chat_native) async fn set_failover_context(
        &self,
        ctx: Option<ProxyFailoverContext>,
    ) {
        *self.failover_resolver.write().await = ctx.map(ProxyFailoverResolver::Live);
    }

    pub(in crate::ws_chat_native) async fn transfer_failover_context_from(&self, other: &Proxy) {
        let incoming = other.failover_resolver.read().await.clone();
        *self.failover_resolver.write().await = incoming;
    }

    #[cfg(test)]
    pub(super) async fn set_static_failover_candidates(&self, candidates: Vec<Provider>) {
        *self.failover_resolver.write().await =
            Some(ProxyFailoverResolver::Static(Arc::new(candidates)));
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.stop.send_replace(true);
        self.server.abort();
    }
}

pub(super) struct ProxyState {
    pub(super) active_provider: tokio::sync::RwLock<Provider>,
    pub(super) token: String,
    pub(super) stopped: watch::Receiver<bool>,
    pub(super) session: String,
    pub(super) fault_recorded: Arc<AtomicBool>,
    pub(super) hot_switched: AtomicBool,
    pub(super) failover_resolver: Arc<tokio::sync::RwLock<Option<ProxyFailoverResolver>>>,
}

pub(super) const MAX_PROXY_FAILOVER_HOPS: usize = 5;

pub(super) fn strip_model_context_suffix(model: &str) -> &str {
    let model = model.trim();
    model
        .rfind('[')
        .filter(|_| model.ends_with(']'))
        .map_or(model, |i| model[..i].trim_end())
}

pub(super) fn resolved_proxy_claude_model(provider: &Provider, fallback_model: &str) -> String {
    let raw = provider
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            MODEL_KEYS.iter().find_map(|key| {
                provider.env[*key]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
        })
        .unwrap_or(fallback_model);
    strip_model_context_suffix(raw).to_owned()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CodexCompactionMeta {
    pub phase: Option<String>,
    pub reason: Option<String>,
    pub trigger: Option<String>,
}

impl CodexCompactionMeta {
    pub(super) fn summary_label(&self, model: &str, remapped_from: Option<&str>) -> String {
        let stage = match self.phase.as_deref() {
            Some("pre_turn") => "Codex 预压缩阶段",
            _ => "Codex 上下文压缩阶段",
        };
        let mut details = Vec::new();
        if let Some(phase) = self.phase.as_deref().filter(|s| !s.is_empty()) {
            details.push(phase.to_owned());
        }
        if let Some(reason) = self.reason.as_deref().filter(|s| !s.is_empty()) {
            details.push(reason.to_owned());
        }
        let model = model.trim();
        if !model.is_empty() {
            if let Some(from) = remapped_from
                .map(str::trim)
                .filter(|s| !s.is_empty() && *s != model)
            {
                details.push(format!("模型: {model}，原请求: {from}"));
            } else {
                details.push(format!("模型: {model}"));
            }
        }
        if details.is_empty() {
            stage.to_owned()
        } else {
            format!("{stage}（{}）", details.join(" / "))
        }
    }
}

/// Detects Codex CLI context-compaction requests (in particular pre-turn
/// `model_downshift` compaction, where Codex sends the previous turn's
/// `turn_context.model` to summarize oversized history before switching to a
/// smaller-window model).
pub(super) fn parse_codex_compaction_meta(body: &Value) -> Option<CodexCompactionMeta> {
    let raw_meta = body["client_metadata"]["x-codex-turn-metadata"].as_str()?;
    let meta = serde_json::from_str::<Value>(raw_meta).ok()?;
    let is_compaction =
        meta["request_kind"].as_str() == Some("compaction") || meta["compaction"].is_object();
    if !is_compaction {
        return None;
    }
    let comp = &meta["compaction"];
    let clean = |key: &str| {
        comp[key]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
    };
    Some(CodexCompactionMeta {
        phase: clean("phase"),
        reason: clean("reason"),
        trigger: clean("trigger"),
    })
}

/// Remaps the model ONLY for Codex compaction requests whose `model` disagrees
/// with the active turn's target model (for example `gpt-6.2-sol` leaked by
/// Codex's `model_downshift` pre-turn compaction after switching providers).
///
/// Normal (non-compaction) requests are never gated against a model catalog so
/// users can freely enter brand-new custom model names before catalogs update.
pub(super) fn resolved_proxy_codex_compaction_model(
    request_model: &str,
    target_model: Option<&str>,
    compaction: Option<&CodexCompactionMeta>,
) -> Option<String> {
    compaction?;
    let target = target_model.map(str::trim).filter(|s| !s.is_empty())?;
    if request_model.trim() == target {
        return None;
    }
    Some(target.to_owned())
}

/// Annotates an upstream error returned during a Codex compaction request so
/// the user clearly sees that the failure happened during pre-turn/context
/// compaction rather than a normal turn.
pub(super) fn annotate_codex_compaction_error_body(
    raw_body: &str,
    compaction: &CodexCompactionMeta,
    model: &str,
    remapped_from: Option<&str>,
) -> String {
    let label = compaction.summary_label(model, remapped_from);
    let prefix = format!("{label}失败：");
    if let Ok(mut parsed) = serde_json::from_str::<Value>(raw_body) {
        if let Some(msg) = parsed
            .pointer_mut("/error/message")
            .and_then(|v| v.as_str().map(str::to_owned))
        {
            if !msg.starts_with(&prefix) {
                parsed["error"]["message"] = json!(format!("{prefix}{msg}"));
            }
            return parsed.to_string();
        }
        if let Some(msg) = parsed
            .get("error")
            .and_then(Value::as_str)
            .map(str::to_owned)
        {
            if !msg.starts_with(&prefix) {
                parsed["error"] = json!(format!("{prefix}{msg}"));
            }
            return parsed.to_string();
        }
        if let Some(msg) = parsed
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_owned)
        {
            if !msg.starts_with(&prefix) {
                parsed["message"] = json!(format!("{prefix}{msg}"));
            }
            return parsed.to_string();
        }
    }
    if raw_body.trim().is_empty() {
        format!("{label}失败")
    } else if raw_body.starts_with(&prefix) {
        raw_body.to_owned()
    } else {
        format!("{prefix}{raw_body}")
    }
}

pub(super) fn should_proxy_failover(
    status: StatusCode,
    kind: multicc_core::route_health::FaultKind,
) -> bool {
    use multicc_core::route_health::FaultKind;
    matches!(
        kind,
        FaultKind::LoadConflict
            | FaultKind::QuotaExhausted
            | FaultKind::AuthError
            | FaultKind::TransientUpstream
            | FaultKind::ModelUnsupported
    ) || matches!(status.as_u16(), 429 | 502 | 503 | 504 | 529)
}

pub(super) fn is_thinking_signature_error(snippet: Option<&str>) -> bool {
    let Some(text) = snippet else {
        return false;
    };
    let lower = text.to_lowercase();
    (lower.contains("thinking")
        && (lower.contains("signature")
            || lower.contains("invalid")
            || lower.contains("unsupported")
            || lower.contains("modified")
            || lower.contains("redacted")))
        || lower.contains("invalid signature")
}

/// 当代理层在单轮中途把 Anthropic 请求切到另一条线路时，旧线路产出的带签名 `thinking` /
/// `redacted_thinking` 块可能不被新线路认可；移除顶层 `thinking` 参数和历史消息里的思考块，
/// 让新线路基于完整对话与工具记录无损续接。
pub(super) fn strip_anthropic_thinking_from_body(body: &mut Value) -> bool {
    let Some(obj) = body.as_object_mut() else {
        return false;
    };
    let mut changed = obj.remove("thinking").is_some();
    if let Some(messages) = obj.get_mut("messages").and_then(Value::as_array_mut) {
        for msg in messages.iter_mut() {
            let Some(blocks) = msg.get_mut("content").and_then(Value::as_array_mut) else {
                continue;
            };
            let before = blocks.len();
            blocks.retain(|block| {
                !matches!(
                    block.get("type").and_then(Value::as_str),
                    Some("thinking" | "redacted_thinking")
                )
            });
            if blocks.len() != before {
                changed = true;
                if blocks.is_empty() {
                    blocks.push(json!({"type": "text", "text": " "}));
                }
            }
        }
    }
    changed
}

pub(super) async fn pick_next_proxy_claude_provider(
    resolver: &ProxyFailoverResolver,
    tried_ids: &mut Vec<String>,
) -> Option<Provider> {
    match resolver {
        #[cfg(test)]
        ProxyFailoverResolver::Static(candidates) => {
            for cand in candidates.iter() {
                if !tried_ids.iter().any(|id| id == &cand.id) {
                    tried_ids.push(cand.id.clone());
                    return Some(cand.clone());
                }
            }
            None
        }
        ProxyFailoverResolver::Live(ctx) => {
            // 仅在 auto 选线池启用代理层热切；固定单线不擅自切走。
            let effective =
                effective_provider_selection(&ctx.app.data_root, &ctx.app.home_dir, &ctx.record)?;
            if effective.get("mode").and_then(Value::as_str) != Some("auto") {
                return None;
            }
            let use_cross_cli_rules = Provider::uses_cross_cli_smart_routing(&ctx.record)
                && Provider::has_custom_routing_rules_for(&ctx.app, &ctx.record);
            for _ in 0..8 {
                if use_cross_cli_rules {
                    let Ok(decision) = Provider::plan_smart_cross_cli_route(
                        &ctx.app,
                        &ctx.record,
                        &ctx.prompt,
                        tried_ids,
                        &[],
                        None,
                    )
                    .await
                    else {
                        return None;
                    };
                    let Some(plan) = decision.into_plan() else {
                        return None;
                    };
                    // 若用户自定义规则把其他 CLI（如 agy/codex）排在剩余 Claude 线路之前，
                    // 代理层让渡给轮次级中途续接切线，避免越权消耗中转站额度。
                    if plan.cli != "claude" {
                        return None;
                    }
                    if tried_ids.iter().any(|id| id == &plan.provider_id) {
                        return None;
                    }
                    tried_ids.push(plan.provider_id.clone());
                    if let Ok(Some(p)) = Provider::load_planned(&ctx.app, &ctx.record, &plan).await
                    {
                        if p.protocol == "claude"
                            && !p.is_native_claude_official()
                            && p.cli_relay(ctx.app.public_port()).is_none()
                        {
                            return Some(p);
                        }
                    }
                } else {
                    let Ok(Some(p)) = Provider::load_with_attempted(
                        &ctx.app,
                        &ctx.record,
                        Some(&ctx.prompt),
                        tried_ids,
                    )
                    .await
                    else {
                        return None;
                    };
                    if tried_ids.iter().any(|id| id == &p.id) {
                        return None;
                    }
                    tried_ids.push(p.id.clone());
                    if p.protocol == "claude" && p.cli_relay(ctx.app.public_port()).is_none() {
                        return Some(p);
                    }
                }
            }
            None
        }
    }
}

pub(super) async fn publish_proxy_hot_switch(
    ctx: &ProxyFailoverContext,
    prev_provider_id: &str,
    prev_provider_name: &str,
    new_provider: &Provider,
    reason_code: &str,
) {
    let seq = ctx.switch_seq.fetch_add(1, Ordering::AcqRel) + 1;
    let switch_reason = format!("proxy_{reason_code}");
    {
        let mut guard = ctx.switch_outcome.lock().await;
        match guard.as_mut() {
            Some(existing) => {
                if !prev_provider_id.is_empty()
                    && !existing
                        .attempted_provider_ids
                        .iter()
                        .any(|id| id == prev_provider_id)
                {
                    existing
                        .attempted_provider_ids
                        .push(prev_provider_id.to_owned());
                }
                existing.active_provider = new_provider.clone();
            }
            None => {
                let mut attempted_provider_ids = Vec::new();
                if !prev_provider_id.is_empty() {
                    attempted_provider_ids.push(prev_provider_id.to_owned());
                }
                *guard = Some(ProxySwitchOutcome {
                    attempted_provider_ids,
                    active_provider: new_provider.clone(),
                });
            }
        }
    }
    let next_meta_routing = new_provider.smart_route.as_ref().map(|m| &m.routing);
    let mut switch_routing = json!({
        "source": "smart_switch",
        "evaluatorSource": "proxy_failover",
        "evaluatorModel": next_meta_routing
            .and_then(|r| r.get("evaluatorModel"))
            .cloned()
            .unwrap_or(Value::Null),
        "tier": next_meta_routing
            .and_then(|r| r.get("tier"))
            .cloned()
            .unwrap_or(Value::Null),
        "tierLabel": next_meta_routing
            .and_then(|r| r.get("tierLabel"))
            .cloned()
            .unwrap_or(Value::Null),
        "evalReason": "代理层单次请求 429/上游故障热切，本轮上下文与工具状态无损续接",
        "fallbackReason": Value::Null,
        "reasonCode": switch_reason,
        "prevProviderName": (!prev_provider_name.is_empty()).then_some(prev_provider_name),
        "latencyMs": Value::Null,
        "cacheLocked": false,
    });
    if let Some(summary) = next_meta_routing.and_then(|r| r.get("reasonSummary")) {
        switch_routing["reasonSummary"] = summary.clone();
    }
    let switch_auto_route = new_provider.auto_route_payload("switched", Some(switch_routing));

    let host = &ctx.app.native_chat;
    let mut state = ctx.session.lock().await;
    let Some(active) = state.active.as_mut().filter(|a| a.id == ctx.turn_id) else {
        return;
    };
    let next_attempt_no = match active.route.scope.get("attemptNo") {
        Some(V::Number(n)) if n.is_finite() && *n >= 1.0 => (*n as u32) + 1,
        _ => 2,
    };
    let prev_smart_tier = active.route.smart_tier.clone();
    let Ok(mut next_route) = host.route_attempt(
        &ctx.turn_id,
        next_attempt_no,
        &ctx.record,
        Some(new_provider),
    ) else {
        return;
    };
    if next_route.smart_tier.is_none() {
        next_route.smart_tier = prev_smart_tier;
    }
    let mut switched = next_route.event(&ctx.session_id, "switched", "none");
    multicc_core::quota_guard::set(&mut switched, "reasonCode", V::from(switch_reason.as_str()));
    active.route = next_route;
    let active_task_id = active.task.clone();
    host.publish(&ctx.session_id, active.attribute(switched), false);

    if let Some((payload, content)) = switch_auto_route {
        let note_client_msg_id = format!("auto-route-{}-proxy-{seq}", ctx.turn_id);
        let (note_row, auto_route_frame) = super::super::build_auto_route_artifacts(
            &ctx.turn_id,
            &note_client_msg_id,
            active_task_id.as_deref(),
            payload,
            content,
        );
        if let Err(error) = super::super::save_row(&mut state.stored, note_row).await {
            eprintln!(
                "[multicc-gateway] unable to persist proxy hot-switch auto_route note ({}): {error}",
                ctx.session_id
            );
        } else {
            let app_refresh = ctx.app.clone();
            tokio::spawn(async move {
                let _ = crate::app::air_routes::native::refresh_after_write(&app_refresh).await;
            });
        }
        if let Some(active) = state.active.as_ref().filter(|a| a.id == ctx.turn_id) {
            host.publish(&ctx.session_id, active.attribute(auto_route_frame), false);
        }
    }
    eprintln!(
        "[multicc-gateway] proxy hot-switch #{seq} for {}: {} -> {} ({})",
        ctx.session_id, prev_provider_id, new_provider.id, switch_reason
    );
}

pub(super) fn keys(env: &Value) -> impl Iterator<Item = JsString> + '_ {
    ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"]
        .into_iter()
        .filter_map(|key| env[key].as_str())
        .filter(|secret| !secret.is_empty())
        .map(JsString::from_rust_str)
}

pub(super) async fn forward(State(state): State<Arc<ProxyState>>, req: Request) -> Response {
    let base_provider = state.active_provider.read().await.clone();
    let (head, body) = req.into_parts();
    let (capability, path) = if base_provider.protocol == "codex" {
        let capability = head
            .headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .unwrap_or("");
        (capability, head.uri.path().trim_start_matches('/'))
    } else {
        let Some(route) = head
            .uri
            .path()
            .trim_start_matches('/')
            .split_once('/')
            .or_else(|| {
                (head.method == Method::HEAD)
                    .then_some((head.uri.path().trim_start_matches('/'), ""))
            })
        else {
            return StatusCode::NOT_FOUND.into_response();
        };
        route
    };
    if !timing_safe_equal_text(capability, &state.token) {
        return StatusCode::NOT_FOUND.into_response();
    }
    if head.method == Method::HEAD && path.is_empty() {
        return StatusCode::OK.into_response();
    }
    if !matches!(
        (base_provider.protocol, head.method.as_str(), path),
        ("claude", "POST", "v1/messages" | "v1/messages/count_tokens")
            | ("claude", "GET", "v1/models")
            | ("codex", "POST", "responses" | "sub/responses")
    ) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let mut stopped = state.stopped.clone();
    if *stopped.borrow() {
        return StatusCode::GONE.into_response();
    }
    let mut raw = match tokio::select! {
        _ = stopped.changed() => return StatusCode::GONE.into_response(),
        bytes = to_bytes(body, MAX_REQUEST) => bytes
    } {
        Ok(bytes) => match std::str::from_utf8(&bytes) {
            Ok(text) => text.to_owned(),
            Err(_) => return StatusCode::BAD_REQUEST.into_response(),
        },
        Err(_) => {
            return payload_too_large_response(
                format!(
                    "请求体超过本地代理最大读取上限（{}），无法安全转发；请压缩上下文或新建会话后重试。",
                    multicc_cpr::payload_prune::format_mib(MAX_REQUEST)
                ),
                None,
                None,
                MAX_REQUEST,
            );
        }
    };
    let mut body: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
    let prune_protocol = match (base_provider.protocol, head.method.as_str(), path) {
        ("codex", "POST", "responses" | "sub/responses") => {
            Some(multicc_cpr::payload_prune::Protocol::CodexResponses)
        }
        ("claude", "POST", "v1/messages" | "v1/messages/count_tokens") => {
            Some(multicc_cpr::payload_prune::Protocol::ClaudeMessages)
        }
        _ => None,
    };
    let proxy_prune_policy = multicc_cpr::payload_prune::PrunePolicy::local_proxy();
    let incoming_raw_len = raw.len();
    if let Some(proto) = prune_protocol {
        if let Some(report) = multicc_cpr::payload_prune::prune_parsed_if_needed(
            proto,
            &mut body,
            &mut raw,
            proxy_prune_policy,
        ) {
            eprintln!(
                "[multicc-gateway] pruned {} old tool image(s) ({} entry/entries, {} kept) from {} request ({}): {} -> {}",
                report.pruned_images,
                report.pruned_entries,
                report.kept_images,
                base_provider.protocol,
                state.session,
                multicc_cpr::payload_prune::format_mib(report.before_bytes),
                multicc_cpr::payload_prune::format_mib(report.after_bytes),
            );
        }
        if raw.len() > proxy_prune_policy.max_forward_bytes {
            return payload_too_large_response(
                format!(
                    "请求体过大（原始 {}，裁剪旧工具图片后仍为 {}，超过本地代理上限 {}）。文本上下文或单条工具输出过长，请压缩上下文后重试。",
                    multicc_cpr::payload_prune::format_mib(incoming_raw_len),
                    multicc_cpr::payload_prune::format_mib(raw.len()),
                    multicc_cpr::payload_prune::format_mib(proxy_prune_policy.max_forward_bytes),
                ),
                Some(incoming_raw_len),
                Some(raw.len()),
                proxy_prune_policy.max_forward_bytes,
            );
        }
    }
    let mut is_subagent = false;
    let mut role = "main".to_owned();
    let mut agent_role = String::new();
    let mut route_name = "main".to_owned();
    let mut api_path = format!("/{path}");
    let mut model = body["model"].as_str().unwrap_or("").to_owned();

    if base_provider.protocol == "claude" {
        if let Some(encoded) = model
            .strip_prefix("cpr:")
            .or_else(|| model.strip_prefix("ccfw:"))
        {
            if let Some((sub_id, sub_model)) = encoded.split_once(':') {
                let (sub_id, sub_model) = (sub_id.trim(), sub_model.trim());
                if let Some(sub) = base_provider
                    .subagent
                    .as_deref()
                    .filter(|sub| sub.id == sub_id && !sub_model.is_empty())
                {
                    let wire_model = resolve_claude_subagent_model(&sub.env, sub_model);
                    if let Some(obj) = body.as_object_mut() {
                        obj.insert("model".into(), json!(wire_model));
                        raw = body.to_string();
                    }
                    model = wire_model;
                    is_subagent = true;
                    role = "sub".to_owned();
                    agent_role = "default".to_owned();
                    route_name = "default".to_owned();
                }
            }
        }
    } else if base_provider.protocol == "codex" && path == "sub/responses" {
        api_path = "/responses".to_owned();
        if base_provider.subagent.is_some() {
            is_subagent = true;
            role = "sub".to_owned();
            agent_role = "default".to_owned();
            route_name = "default".to_owned();
        }
    }

    let resolver = state.failover_resolver.read().await.clone();
    let failover_enabled = resolver.is_some()
        && !is_subagent
        && base_provider.protocol == "claude"
        && head.method == Method::POST
        && path == "v1/messages";
    let headers = head
        .headers
        .iter()
        .filter_map(|(name, value)| value.to_str().ok().map(|value| (name.as_str(), value)))
        .collect::<std::collections::BTreeMap<_, _>>();
    let query = head
        .uri
        .query()
        .map_or_else(String::new, |query| format!("?{query}"));
    let is_stream = body["stream"] == true;
    let was_hot_switched = !is_subagent
        && base_provider.protocol == "claude"
        && state.hot_switched.load(Ordering::Acquire);
    let original_provider_id = base_provider.id.clone();
    let original_provider_name = base_provider.name.clone();
    let original_model = model.clone();
    let original_body = body.clone();
    let mut current_provider = base_provider;
    let mut current_model = model;
    let mut current_body = body;
    let mut current_raw = raw;
    let mut codex_compaction: Option<CodexCompactionMeta> = None;
    let mut codex_compaction_remapped_from: Option<String> = None;
    if was_hot_switched && head.method == Method::POST && path == "v1/messages" {
        let mapped_model = resolved_proxy_claude_model(&current_provider, &original_model);
        if !mapped_model.is_empty() && mapped_model != current_model {
            if let Some(obj) = current_body.as_object_mut() {
                obj.insert("model".into(), json!(mapped_model));
                current_raw = current_body.to_string();
            }
            current_model = mapped_model;
        }
    } else if current_provider.protocol == "codex"
        && head.method == Method::POST
        && matches!(path, "responses" | "sub/responses")
    {
        codex_compaction = parse_codex_compaction_meta(&current_body);
        let target_model = if is_subagent {
            let sub = current_provider
                .subagent
                .as_deref()
                .expect("subagent checked above");
            Some(sub.model.as_str())
        } else {
            current_provider.model.as_deref()
        };
        if let Some(mapped_model) = resolved_proxy_codex_compaction_model(
            &current_model,
            target_model,
            codex_compaction.as_ref(),
        ) {
            eprintln!(
                "[multicc-gateway] remapped codex compaction model for {} ({}): {} -> {}",
                state.session,
                if is_subagent { "subagent" } else { "main" },
                if current_model.is_empty() {
                    "<empty>"
                } else {
                    current_model.as_str()
                },
                mapped_model,
            );
            if !current_model.trim().is_empty() {
                codex_compaction_remapped_from = Some(current_model.clone());
            }
            if let Some(obj) = current_body.as_object_mut() {
                obj.insert("model".into(), json!(mapped_model));
                // Codex `model_downshift` compaction copies GPT-6.x-only fields
                // such as `reasoning.context = "all_turns"` from the previous
                // turn's model; strip it when remapping to the active turn model.
                if let Some(reasoning) = obj.get_mut("reasoning").and_then(Value::as_object_mut) {
                    reasoning.remove("context");
                }
                current_raw = current_body.to_string();
            }
            current_model = mapped_model;
        }
    }
    let mut tried_ids = vec![current_provider.id.clone()];
    let mut hop: usize = 0;
    let mut stripped_thinking_for_hop = false;
    let mut pruned_on_upstream_413 = false;
    let mut retried_same_provider_network = false;
    let mut last_fault_reason = String::from("rate_limit");
    let live_app = match resolver.as_ref() {
        Some(ProxyFailoverResolver::Live(ctx)) => Some(ctx.app.as_ref()),
        _ => None,
    };

    loop {
        let (
            selected_provider,
            selected_provider_id,
            selected_provider_name,
            selected_codex_credential,
            selected_claude_official_token,
        ) = if is_subagent {
            let sub = current_provider
                .subagent
                .as_deref()
                .expect("subagent checked above");
            (
                &sub.provider,
                sub.id.clone(),
                sub.name.clone(),
                sub.codex_credential.as_ref(),
                sub.claude_official_token.as_deref(),
            )
        } else {
            (
                &current_provider.provider,
                current_provider.id.clone(),
                current_provider.name.clone(),
                current_provider.codex_credential.as_ref(),
                current_provider.claude_official_token.as_deref(),
            )
        };

        let route = plan::Route {
            protocol: current_provider.protocol.into(),
            provider_id: selected_provider_id.clone(),
            main_provider_id: current_provider.id.clone(),
            session_id: state.session.clone(),
            role: role.clone(),
            agent_role: agent_role.clone(),
            route_name: route_name.clone(),
            model: current_model.clone(),
            api_path: api_path.clone(),
            query: query.clone(),
            is_stream,
        };
        let mut plan_input = json!({"route":route,"provider":selected_provider,
            "body":current_raw,"headers":headers,"method":head.method.as_str(),"codexCredential":selected_codex_credential});
        if let Some(token) = selected_claude_official_token {
            plan_input["officialViaProxy"] = json!(true);
            plan_input["officialProviderId"] = json!(selected_provider_id);
            plan_input["officialToken"] = json!(token);
            #[cfg(test)]
            let base_override = current_provider
                .official_base_url
                .clone()
                .or_else(claude_official_base_url);
            #[cfg(not(test))]
            let base_override = claude_official_base_url();
            if let Some(base) = base_override {
                plan_input["officialBaseUrl"] = json!(base);
            }
        }
        let planned = match plan::prepare(plan_input) {
            Ok(plan) => plan,
            Err(error) => return upstream_error(error),
        };
        let planned_url = planned["plan"]["url"].as_str().map(ToOwned::to_owned);
        let exchange = match Exchange::new(planned["plan"].to_string()) {
            Ok(exchange) => exchange,
            Err(error) => return upstream_error(error),
        };
        let opened = match tokio::select! {
            _ = stopped.changed() => return StatusCode::GONE.into_response(),
            result = exchange.open() => result,
        } {
            Ok(value) => value,
            Err(error) => {
                let now_ms = auth_runtime::now_ms();
                let current_target = crate::ws_chat_native::network_guard::resolve_provider_egress(
                    live_app,
                    current_provider.protocol,
                    selected_provider,
                    planned_url.as_deref(),
                )
                .await;
                let mut fault_report = multicc_core::route_health::FaultReport {
                    cli: current_provider.protocol.to_string(),
                    provider_id: selected_provider_id.clone(),
                    provider_name: Some(selected_provider_name.clone()),
                    model: (!current_model.is_empty())
                        .then(|| current_model.clone())
                        .or_else(|| current_provider.model.clone()),
                    category: Some("network".to_string()),
                    message: Some(error.clone()),
                    egress_key: Some(current_target.egress_key.clone()),
                    ..Default::default()
                };
                let net_diag = crate::ws_chat_native::network_guard::diagnose_network_failure(
                    Some(&current_provider.data_root),
                    &fault_report,
                    &current_target,
                    now_ms,
                )
                .await;
                if net_diag.is_network_fault {
                    fault_report.network_scope = Some(net_diag.scope.as_str().to_string());
                }
                let analysis = multicc_core::route_health::record_failure(
                    Some(&current_provider.data_root),
                    &fault_report,
                    now_ms,
                );
                // 本机断网：绝不热切，避免把候选池全打爆。
                if net_diag.block_failover {
                    state.fault_recorded.store(true, Ordering::Release);
                    return upstream_error(error);
                }
                // 预检显示出口此刻已通且未触发关联熔断：先原地短退避重试 1 次保住 Prompt Cache。
                if net_diag.should_retry_same_provider
                    && !retried_same_provider_network
                    && !analysis.correlated_egress_fault
                {
                    retried_same_provider_network = true;
                    tokio::select! {
                        _ = stopped.changed() => return StatusCode::GONE.into_response(),
                        _ = tokio::time::sleep(Duration::from_millis(800)) => {}
                    }
                    continue;
                }
                let require_diff_egress =
                    net_diag.require_different_egress || analysis.correlated_egress_fault;
                if failover_enabled && hop < MAX_PROXY_FAILOVER_HOPS {
                    if let Some(res) = resolver.as_ref() {
                        let mut picked = None;
                        for _ in 0..8 {
                            let Some(cand) =
                                pick_next_proxy_claude_provider(res, &mut tried_ids).await
                            else {
                                break;
                            };
                            let cand_target = cand.egress_target(live_app).await;
                            let viable = crate::ws_chat_native::network_guard::candidate_viable_for_network_failover(
                                Some(&current_provider.data_root),
                                &current_target.egress_key,
                                &cand_target,
                                net_diag.is_network_fault,
                                require_diff_egress,
                                auth_runtime::now_ms(),
                            )
                            .await;
                            if viable {
                                picked = Some(cand);
                                break;
                            }
                        }
                        if let Some(next_p) = picked {
                            last_fault_reason = analysis.kind.as_str().to_owned();
                            let next_model = resolved_proxy_claude_model(&next_p, &original_model);
                            current_body = original_body.clone();
                            if let Some(obj) = current_body.as_object_mut() {
                                obj.insert("model".into(), json!(next_model));
                                current_raw = current_body.to_string();
                            }
                            current_model = next_model;
                            current_provider = next_p;
                            stripped_thinking_for_hop = false;
                            retried_same_provider_network = false;
                            hop += 1;
                            continue;
                        }
                    }
                }
                state.fault_recorded.store(true, Ordering::Release);
                let error = match codex_compaction.as_ref() {
                    Some(compaction) => format!(
                        "{}失败：{error}",
                        compaction.summary_label(
                            &current_model,
                            codex_compaction_remapped_from.as_deref()
                        )
                    ),
                    None => error,
                };
                return upstream_error(error);
            }
        };
        let status = opened["status"]
            .as_u64()
            .and_then(|n| u16::try_from(n).ok())
            .and_then(|n| StatusCode::from_u16(n).ok())
            .unwrap_or(StatusCode::BAD_GATEWAY);
        if status.is_redirection() {
            return upstream_error("UPSTREAM_REDIRECT_REFUSED".into());
        }
        if opened["headers"]["content-encoding"]
            .as_str()
            .is_some_and(|value| !value.eq_ignore_ascii_case("identity"))
        {
            if status.as_u16() >= 400 {
                state.fault_recorded.store(true, Ordering::Release);
                multicc_core::route_health::record_failure(
                    Some(&current_provider.data_root),
                    &multicc_core::route_health::FaultReport {
                        cli: current_provider.protocol.to_string(),
                        provider_id: selected_provider_id.clone(),
                        provider_name: Some(selected_provider_name.clone()),
                        model: (!current_model.is_empty())
                            .then(|| current_model.clone())
                            .or_else(|| current_provider.model.clone()),
                        http_status: Some(status.as_u16()),
                        message: Some(format!("HTTP {}", status.as_u16())),
                        ..Default::default()
                    },
                    auth_runtime::now_ms(),
                );
            }
            return upstream_error("UPSTREAM_ENCODING_UNSUPPORTED".into());
        }
        let secrets = normalize_secrets(current_provider.secrets());
        let mut prefetched: Option<Vec<u8>> = None;
        if status.as_u16() >= 400 {
            let error_body = match tokio::select! {
                _ = stopped.changed() => return StatusCode::GONE.into_response(),
                result = exchange.error_body() => result,
            } {
                Ok(body) => body,
                Err(error) => {
                    let analysis = multicc_core::route_health::record_failure(
                        Some(&current_provider.data_root),
                        &multicc_core::route_health::FaultReport {
                            cli: current_provider.protocol.to_string(),
                            provider_id: selected_provider_id.clone(),
                            provider_name: Some(selected_provider_name.clone()),
                            model: (!current_model.is_empty())
                                .then(|| current_model.clone())
                                .or_else(|| current_provider.model.clone()),
                            http_status: Some(status.as_u16()),
                            message: Some(format!("HTTP {}: {error}", status.as_u16())),
                            ..Default::default()
                        },
                        auth_runtime::now_ms(),
                    );
                    if failover_enabled
                        && hop < MAX_PROXY_FAILOVER_HOPS
                        && should_proxy_failover(status, analysis.kind)
                    {
                        if let Some(res) = resolver.as_ref() {
                            if let Some(next_p) =
                                pick_next_proxy_claude_provider(res, &mut tried_ids).await
                            {
                                last_fault_reason = analysis.kind.as_str().to_owned();
                                let next_model =
                                    resolved_proxy_claude_model(&next_p, &original_model);
                                current_body = original_body.clone();
                                if let Some(obj) = current_body.as_object_mut() {
                                    obj.insert("model".into(), json!(next_model));
                                    current_raw = current_body.to_string();
                                }
                                current_model = next_model;
                                current_provider = next_p;
                                stripped_thinking_for_hop = false;
                                hop += 1;
                                continue;
                            }
                        }
                    }
                    state.fault_recorded.store(true, Ordering::Release);
                    let error = match codex_compaction.as_ref() {
                        Some(compaction) => format!(
                            "{}失败：{error}",
                            compaction.summary_label(
                                &current_model,
                                codex_compaction_remapped_from.as_deref()
                            )
                        ),
                        None => error,
                    };
                    return upstream_error(error);
                }
            };
            let (err_code, err_snippet) = extract_error_snippet(&error_body.data, &secrets);
            if status == StatusCode::PAYLOAD_TOO_LARGE && !pruned_on_upstream_413 {
                if let Some(proto) = prune_protocol {
                    if let Some(report) = multicc_cpr::payload_prune::prune_value_for_upstream_413(
                        proto,
                        &mut current_body,
                        &mut current_raw,
                    ) {
                        eprintln!(
                            "[multicc-gateway] upstream returned 413 for {} ({}); pruned {} tool image(s) ({} -> {}) and retrying once",
                            current_provider.protocol,
                            state.session,
                            report.pruned_images,
                            multicc_cpr::payload_prune::format_mib(report.before_bytes),
                            multicc_cpr::payload_prune::format_mib(report.after_bytes),
                        );
                        pruned_on_upstream_413 = true;
                        continue;
                    }
                }
            }
            if failover_enabled
                && (hop > 0 || was_hot_switched)
                && status == StatusCode::BAD_REQUEST
                && !stripped_thinking_for_hop
                && is_thinking_signature_error(err_snippet.as_deref())
                && strip_anthropic_thinking_from_body(&mut current_body)
            {
                current_raw = current_body.to_string();
                stripped_thinking_for_hop = true;
                continue;
            }
            let raw_message = match err_snippet {
                Some(snippet) => format!("HTTP {}: {snippet}", status.as_u16()),
                None => format!("HTTP {}", status.as_u16()),
            };
            let message = match codex_compaction.as_ref() {
                Some(compaction) => format!(
                    "{}失败（{raw_message}）",
                    compaction
                        .summary_label(&current_model, codex_compaction_remapped_from.as_deref())
                ),
                None => raw_message,
            };
            let analysis = multicc_core::route_health::record_failure(
                Some(&current_provider.data_root),
                &multicc_core::route_health::FaultReport {
                    cli: current_provider.protocol.to_string(),
                    provider_id: selected_provider_id.clone(),
                    provider_name: Some(selected_provider_name.clone()),
                    model: (!current_model.is_empty())
                        .then(|| current_model.clone())
                        .or_else(|| current_provider.model.clone()),
                    http_status: Some(status.as_u16()),
                    code: err_code,
                    message: Some(message),
                    ..Default::default()
                },
                auth_runtime::now_ms(),
            );
            if failover_enabled
                && hop < MAX_PROXY_FAILOVER_HOPS
                && should_proxy_failover(status, analysis.kind)
            {
                if let Some(res) = resolver.as_ref() {
                    if let Some(next_p) = pick_next_proxy_claude_provider(res, &mut tried_ids).await
                    {
                        last_fault_reason = analysis.kind.as_str().to_owned();
                        let next_model = resolved_proxy_claude_model(&next_p, &original_model);
                        current_body = original_body.clone();
                        if let Some(obj) = current_body.as_object_mut() {
                            obj.insert("model".into(), json!(next_model));
                            current_raw = current_body.to_string();
                        }
                        current_model = next_model;
                        current_provider = next_p;
                        stripped_thinking_for_hop = false;
                        hop += 1;
                        continue;
                    }
                }
            }
            state.fault_recorded.store(true, Ordering::Release);
            if error_body.complete {
                let mut decoder = Utf8Decoder::default();
                let mut redactor = StreamRedactor::new(current_provider.secrets());
                let mut text = decoder.feed(&error_body.data);
                text.push_str(&decoder.finish());
                let mut output = redactor.push(&JsString::from_rust_str(&text));
                output.push(&redactor.flush());
                let raw_output = output.to_string_lossy();
                let (final_body, body_rewritten) = match codex_compaction.as_ref() {
                    Some(compaction) => (
                        annotate_codex_compaction_error_body(
                            &raw_output,
                            compaction,
                            &current_model,
                            codex_compaction_remapped_from.as_deref(),
                        ),
                        true,
                    ),
                    None => (raw_output, false),
                };
                let mut response = (status, Body::from(final_body)).into_response();
                copy_sanitized_headers(&opened["headers"], &secrets, response.headers_mut());
                if body_rewritten {
                    response
                        .headers_mut()
                        .remove(axum::http::header::CONTENT_LENGTH);
                }
                return response;
            }
            prefetched = Some(error_body.data);
        } else if status.is_success() {
            let ok_egress = crate::ws_chat_native::network_guard::resolve_provider_egress(
                live_app,
                current_provider.protocol,
                selected_provider,
                planned_url.as_deref(),
            )
            .await
            .egress_key;
            multicc_core::route_health::record_success_with_egress(
                Some(&current_provider.data_root),
                current_provider.protocol,
                &selected_provider_id,
                (!current_model.is_empty())
                    .then_some(current_model.as_str())
                    .or(current_provider.model.as_deref()),
                Some(ok_egress.as_str()),
                auth_runtime::now_ms(),
            );
            if hop > 0 {
                // 本轮后续请求直接走新健康线路，避免反复撞上冷却中的旧线路。
                *state.active_provider.write().await = current_provider.clone();
                state.hot_switched.store(true, Ordering::Release);
                state.fault_recorded.store(false, Ordering::Release);
                if let Some(ProxyFailoverResolver::Live(ctx)) = resolver.as_ref() {
                    publish_proxy_hot_switch(
                        ctx,
                        &original_provider_id,
                        &original_provider_name,
                        &current_provider,
                        &last_fault_reason,
                    )
                    .await;
                }
            }
        }
        let source = ProviderBody {
            exchange,
            stopped,
            idle_timeout: Duration::from_millis(current_provider.stream_idle_timeout_ms()),
            decoder: Utf8Decoder::default(),
            redactor: StreamRedactor::new(current_provider.secrets()),
            prefetched,
            done: false,
        };
        let mut response = (
            status,
            Body::from_stream(stream::unfold(source, ProviderBody::next)),
        )
            .into_response();
        copy_sanitized_headers(&opened["headers"], &secrets, response.headers_mut());
        return response;
    }
}

pub(super) struct ProviderBody {
    pub(super) exchange: Exchange,
    pub(super) stopped: watch::Receiver<bool>,
    pub(super) idle_timeout: Duration,
    pub(super) decoder: Utf8Decoder,
    pub(super) redactor: StreamRedactor,
    pub(super) prefetched: Option<Vec<u8>>,
    pub(super) done: bool,
}

impl ProviderBody {
    pub(super) async fn next(mut self) -> Option<(io::Result<Bytes>, Self)> {
        if self.done || *self.stopped.borrow() {
            return None;
        }
        loop {
            if let Some(first) = self.prefetched.take() {
                let text = self.decoder.feed(&first);
                let output = self.redactor.push(&JsString::from_rust_str(&text));
                if !output.is_empty() {
                    return Some((Ok(Bytes::from(output.to_string_lossy())), self));
                }
                continue;
            }
            let chunk = match tokio::select! {
                _ = self.stopped.changed() => return None,
                result = tokio::time::timeout(self.idle_timeout, self.exchange.read()) => result
                    .unwrap_or_else(|_| Err("UPSTREAM_IDLE_TIMEOUT".into())),
            } {
                Ok(chunk) => chunk,
                Err(error) => {
                    self.done = true;
                    return Some((Err(io::Error::other(error)), self));
                }
            };
            let mut text = self.decoder.feed(&chunk.data);
            self.done = chunk.meta["done"] == true;
            if self.done {
                text.push_str(&self.decoder.finish());
            }
            let mut output = self.redactor.push(&JsString::from_rust_str(&text));
            if self.done {
                output.push(&self.redactor.flush());
            }
            if !output.is_empty() {
                return Some((Ok(Bytes::from(output.to_string_lossy())), self));
            }
            if self.done {
                return None;
            }
        }
    }
}

pub(super) fn copy_sanitized_headers(
    headers: &Value,
    secrets: &Secrets,
    dest: &mut axum::http::HeaderMap,
) {
    if let Some(headers) = headers.as_object() {
        for (name, value) in headers
            .iter()
            .filter(|(name, _)| !matches!(name.as_str(), "content-encoding" | "location"))
        {
            let value = sanitized_header(value, secrets);
            if let (Ok(name), Some(value)) = (HeaderName::from_bytes(name.as_bytes()), value) {
                dest.insert(name, value);
            }
        }
    }
}

pub(super) fn extract_error_snippet(
    raw: &[u8],
    secrets: &Secrets,
) -> (Option<String>, Option<String>) {
    if raw.is_empty() {
        return (None, None);
    }
    let parsed = serde_json::from_slice::<Value>(raw).ok();
    let code = parsed.as_ref().and_then(|value| {
        let field = value.pointer("/error/code").or_else(|| value.get("code"))?;
        match field {
            Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        }
    });
    let message = parsed
        .as_ref()
        .and_then(|value| {
            value
                .pointer("/error/message")
                .and_then(Value::as_str)
                .or_else(|| value.get("message").and_then(Value::as_str))
                .or_else(|| value.get("error").and_then(Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        })
        .or_else(|| {
            let text = String::from_utf8_lossy(&raw[..raw.len().min(2048)]);
            let trimmed = text.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        })
        .map(|text| {
            let parts = redact_fragments(vec![JsString::from_rust_str(&text)], secrets);
            let redacted = parts.first().map(JsString::to_string_lossy).unwrap_or(text);
            let mut truncated: String = redacted.chars().take(512).collect();
            if redacted.chars().count() > 512 {
                truncated.push_str("...");
            }
            truncated
        });
    (code, message)
}

impl Drop for ProviderBody {
    fn drop(&mut self) {
        self.exchange.abort();
    }
}

pub(super) fn sanitized_header(value: &Value, secrets: &Secrets) -> Option<HeaderValue> {
    let parts = redact_fragments(vec![JsString::from_rust_str(value.as_str()?)], secrets);
    HeaderValue::from_str(&parts.first()?.to_string_lossy()).ok()
}

pub(super) fn payload_too_large_response(
    message: String,
    before_bytes: Option<usize>,
    after_bytes: Option<usize>,
    max_bytes: usize,
) -> Response {
    (
        StatusCode::PAYLOAD_TOO_LARGE,
        axum::Json(multicc_cpr::payload_prune::payload_too_large_body(
            message,
            before_bytes,
            after_bytes,
            max_bytes,
        )),
    )
        .into_response()
}

pub(super) fn upstream_error(message: String) -> Response {
    (
        StatusCode::BAD_GATEWAY,
        axum::Json(json!({
            "type":"error","error":{"type":"api_error","message":message}
        })),
    )
        .into_response()
}
