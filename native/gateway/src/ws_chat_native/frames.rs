use super::{
    error_frame, is_role, optional_text,
    provider::{self, Provider},
    store, value, wire, Active, Host, Session, HISTORY_PAGE,
};
use crate::{app::App, ws_chat_hub::Attached};
use multicc_core::{
    api_error_policy, auth_runtime, chat_connect_replay, chat_history_frame, chat_task_state_frame,
    cli_capability, cli_switch, event_routes,
    http_gate::encode_uri_component,
    js::{self, JsValue as V},
    orchestration_store::SessionScheduleTruth,
    provider_error, quota_guard, task_state_reconcile,
};
use serde_json::{json, Value};

fn attach_history_turn_progress(row: &mut V) {
    if !is_role(row, "assistant") || row.get("turnProgress").is_some_and(|v| !v.is_nullish()) {
        return;
    }
    let Some(V::Array(tools)) = row.get("tools") else {
        return;
    };
    if tools.is_empty() {
        return;
    }
    let tools_val: Vec<Value> = tools.iter().map(js::to_serde).collect();
    let content = store::text(row, "content");
    let turn_id = store::text(row, "turnId");
    if let Some(progress) =
        multicc_core::turn_progress::live_trace::turn_progress_from_history_tools(
            &tools_val, &content, &turn_id,
        )
    {
        quota_guard::set(row, "turnProgress", value(progress));
    }
}

pub(super) fn history_page(
    id: &str,
    session: &Session,
    archive: bool,
    shell_history: Option<Vec<V>>,
) -> (Vec<V>, bool, bool, bool, V) {
    let stored = &session.stored;
    let record = &stored.record;
    let codex = store::is_codex(record);
    let mut token_usage = stored.token_usage.clone();
    let (mut page, has_more, scoped) = match shell_history {
        Some(mut history) => {
            let start = history.len().saturating_sub(HISTORY_PAGE);
            (history.split_off(start), start > 0, true)
        }
        None => {
            let is_visible = |row: &V| {
                archive
                    || !matches!(row.get("id"), Some(V::String(id)) if stored.hidden.contains(id))
            };
            let mut visible = stored
                .messages
                .iter()
                .enumerate()
                .rev()
                .filter(|(_, row)| is_visible(row));
            let mut page: Vec<_> = visible
                .by_ref()
                .take(HISTORY_PAGE)
                .map(|(index, row)| (index, row.clone()))
                .collect();
            page.reverse();
            if codex {
                let per_turn = store::is_codex_app(record);
                let mut usage = super::usage::History::default();
                let mut page_rows = page.iter_mut().peekable();
                for (index, row) in stored.messages.iter().enumerate() {
                    let projected = usage.observe(row, per_turn);
                    if page_rows.peek().is_some_and(|entry| entry.0 == index) {
                        let (_, row) = page_rows.next().expect("visible history row");
                        super::usage::wire_row(row, projected);
                    }
                }
                if !per_turn {
                    token_usage = usage.total();
                }
            }
            let page = page.into_iter().map(|(_, row)| row).collect();
            (page, visible.next().is_some(), false)
        }
    };
    for row in &mut page {
        attach_history_turn_progress(row);
    }
    let mut appended_live_tail = false;
    if let Some(active) = session.active.as_ref() {
        let now = auth_runtime::now_ms();
        let progress = active.live_trace.snapshot(now);
        if !active.content.is_empty()
            || !active.delta.is_empty()
            || !active.tools.is_empty()
            || progress.is_some()
        {
            let mut message = value(
                json!({"role":"assistant", "content":format!("{}{}", active.content,active.delta),
                "ts":now, "streaming":true}),
            );
            if scoped {
                quota_guard::set(&mut message, "sourceSessionId", V::from(id));
                if !active.id.is_empty() {
                    quota_guard::set(&mut message, "turnId", V::from(active.id.as_str()));
                }
                if let Some(task_id) = active.task.as_deref().filter(|task| !task.is_empty()) {
                    quota_guard::set(&mut message, "taskId", V::from(task_id));
                }
            }
            if !active.tools.is_empty() {
                quota_guard::set(&mut message, "tools", value(json!(active.tools)));
            }
            if let Some(progress) = progress {
                quota_guard::set(&mut message, "turnProgress", value(progress));
            }
            if page.last().is_some_and(|row| {
                is_role(row, "assistant")
                    && js::truthy_opt(row.get("_interim"))
                    && (!scoped || optional_text(row, "sourceSessionId").as_deref() == Some(id))
            }) {
                let tail = page.last_mut().expect("interim message");
                if let V::Object(fields) = message {
                    for (key, value) in fields {
                        quota_guard::set(tail, &key.as_str_lossy(), value);
                    }
                }
            } else {
                page.push(message);
            }
            appended_live_tail = true;
        }
    }
    (page, has_more, scoped, appended_live_tail, token_usage)
}

pub(super) fn latest_turn_id(stored: &super::Stored) -> Option<String> {
    stored
        .record
        .get("taskState")
        .and_then(|task| optional_text(task, "userInputSignalTurnId"))
        .or_else(|| {
            stored
                .messages
                .iter()
                .rev()
                .find_map(|row| optional_text(row, "turnId"))
        })
}

pub(super) fn reconciled_task_state_seed(
    stored: &super::Stored,
    schedule_truth: Option<&SessionScheduleTruth>,
    work_category: Option<&V>,
    streaming: bool,
) -> Option<V> {
    let persisted_serde = stored.record.get("taskState").map(js::to_serde);
    let work_category_serde = work_category.map(js::to_serde);
    let latest_ts = task_state_reconcile::latest_success_assistant_ts_from_js(&stored.messages);
    let reconciled = task_state_reconcile::reconcile_task_state(
        persisted_serde.as_ref(),
        schedule_truth,
        work_category_serde.as_ref(),
        streaming,
        latest_ts,
    );
    let reconciled_js = (!reconciled.is_null()).then(|| js::from_serde(&reconciled));
    let seed_facts = task_state_facts_for(stored, reconciled_js.as_ref());
    chat_task_state_frame::seed(reconciled_js.as_ref(), &seed_facts)
}

// The opening burst carries every stream handle the chat frame needs in one hop.
#[allow(clippy::too_many_arguments)]
pub(super) async fn initial_frames(
    app: &App,
    id: &str,
    session: &Session,
    attached: &Attached,
    archive: bool,
    shell_history: Option<Vec<V>>,
    task_shell: bool,
    schedule_truth: Option<&SessionScheduleTruth>,
    work_category: Option<&V>,
) -> Vec<String> {
    let stored = &session.stored;
    let record = &stored.record;
    let cli = store::cli(record);
    let streaming = session.active.is_some();
    let active_turn_id = session.active.as_ref().map(|active| active.id.clone());
    let turn_id = active_turn_id.clone().or_else(|| latest_turn_id(stored));
    let route = session
        .active
        .as_ref()
        .map(|active| js::to_serde(&active.route.init_snapshot()));
    let active_route = session.active.as_ref().map(|active| &active.route);
    let provider_selection = provider::selection(record).ok().flatten();
    let last_route = provider_selection
        .as_ref()
        .and_then(|_| provider::last_route(record));
    let codex = store::is_codex(record);
    let provider_id = active_route
        .and_then(|route| optional_text(&route.scope, "providerId"))
        .or_else(|| {
            last_route
                .as_ref()
                .and_then(|route| route["providerId"].as_str().map(ToOwned::to_owned))
        })
        .or_else(|| optional_text(record, "provider").filter(|id| !codex || id != "_default_"))
        .or_else(|| codex.then(|| super::codex::DEFAULT_PROVIDER_ID.into()));
    let record = record.clone();
    let provider = if codex && active_route.is_none() {
        Provider::load_codex(&app.data_root, &app.home_dir, &record)
            .await
            .ok()
            .flatten()
    } else if store::is_claude(&record) && provider_id.is_some() {
        Provider::load_fixed(&app.data_root, &app.home_dir, &record)
            .await
            .ok()
            .flatten()
    } else if !store::is_claude(&record) && !codex && active_route.is_none() {
        Provider::load_vendor(&app.data_root, &app.home_dir, &record)
            .await
            .ok()
            .flatten()
    } else {
        None
    };
    let provider_name = active_route
        .map(|route| js::to_serde(&route.provider_name))
        .or_else(|| {
            last_route
                .as_ref()
                .map(|route| route["providerName"].clone())
        })
        .or_else(|| provider.as_ref().map(|provider| json!(provider.name)))
        .or_else(|| {
            provider_id
                .as_deref()
                .and_then(|id| {
                    super::provider::resolve_provider_name_in(&app.data_root, &app.home_dir, id)
                })
                .map(Value::String)
        })
        .or_else(|| {
            (codex && provider_id.as_deref() == Some(super::codex::DEFAULT_PROVIDER_ID))
                .then(|| json!(super::codex::DEFAULT_PROVIDER_NAME))
        });
    let base_url_provider_id = if provider_selection.is_some() {
        active_route
            .and_then(|route| optional_text(&route.scope, "providerId"))
            .or_else(|| {
                last_route
                    .as_ref()
                    .and_then(|route| route["providerId"].as_str().map(ToOwned::to_owned))
            })
    } else {
        provider_id.clone()
    };
    let provider_base_url = match base_url_provider_id {
        Some(pid) => {
            let (root, home) = (app.data_root.clone(), app.home_dir.clone());
            let preferred = if codex { "codex" } else { "claude" };
            super::shell::blocking(move || {
                Ok(
                    multicc_core::provider_catalog_snapshot::resolve_provider_base_url(
                        &root, &home, preferred, &pid,
                    ),
                )
            })
            .await
            .ok()
            .flatten()
        }
        None => None,
    };
    let effective_model = active_route
        .and_then(|route| match &route.model {
            V::String(model) => Some(model.to_string_lossy()),
            _ => None,
        })
        .or_else(|| provider.and_then(|provider| provider.model))
        .or_else(|| optional_text(&record, "model"));
    let (effective_effort, cli_availability) =
        super::launch::init_facts(app, &record, effective_model.as_deref()).await;
    let clis = event_routes::client_clis();
    let raw = js::to_serde(&record);
    let mut remembered = raw["cliStates"].clone();
    if !store::is_claude(&record) {
        if !remembered.is_object() {
            remembered = json!({});
        }
        let mut active = remembered[&cli].clone();
        if !active.is_object() {
            active = json!({});
        }
        active["cliSessionId"] = json!(stored.native_id);
        active["provider"] = json!(provider_id);
        for key in ["model", "effort", "agent"] {
            active[key] = raw[key].clone();
        }
        remembered[&cli] = active;
    }
    let cli_states = cli_switch::state_summary(&json!({
        "cliStates":remembered,
        "providerlessClis":clis.iter().filter(|cli| cli_capability::is_providerless(cli)).collect::<Vec<_>>()
    })).unwrap_or_else(|_| json!({}));
    let windows = match provider_id.as_ref().filter(|_| codex) {
        Some(provider) => {
            let root = app.data_root.clone();
            let id = id.to_owned();
            let provider = provider.clone();
            super::shell::blocking(move || super::usage::windows(&root, &id, &provider))
                .await
                .unwrap_or(Value::Null)
        }
        None => Value::Null,
    };
    let mut frames = vec![value(json!({
        "type":"system", "subtype":"init", "cwd":stored.cwd, "session":id, "session_id":id,
        "cli":cli, "is_streaming":streaming, "taskShell":task_shell, "turnId":turn_id,
        "activeTurnId":active_turn_id,
        "model":optional_text(&record,"model"), "effectiveModel":effective_model,
        "effort":optional_text(&record,"effort"), "effectiveEffort":effective_effort,
        "agent":optional_text(&record,"agent"), "providerRouteProtocolVersion":1,
        "providerRoute":route, "providerId":provider_id, "providerName":provider_name,
        "providerBaseUrl":provider_base_url,
        "providerSelection":provider_selection, "autoProvider":last_route,
        "providerTokenWindows":windows, "cliAccounts":raw["cliAccounts"],
        "cliStates":cli_states, "cliAvailability":cli_availability, "pendingCliHandoff":null,
    }))];
    let (page, has_more, scoped, appended_live_tail, token_usage) =
        history_page(id, session, archive, shell_history);
    let fitted = chat_history_frame::fit(&page, has_more, &Default::default());
    let seed = reconciled_task_state_seed(stored, schedule_truth, work_category, streaming);
    let facts = chat_connect_replay::Facts {
        replay_messages: fitted.messages.len(),
        // A scoped page can merge durable rows from multiple executions, so a
        // prior assistant row is not proof that this socket has seen the active
        // session's in-progress tail. Once `history_page` appends/promotes the
        // active execution's streaming tail, treat it as the authoritative tail
        // so reconnects neither duplicate text nor drop prefixes past
        // `REPLAY_CAPACITY`.
        last_message_is_assistant: (!scoped || appended_live_tail)
            && fitted
                .messages
                .last()
                .is_some_and(|row| is_role(row, "assistant")),
        is_streaming: streaming,
        buffered_events: attached.replay.len(),
        has_token_usage: !token_usage.is_nullish(),
        has_task_state_seed: seed.is_some(),
    };
    let mut burst = false;
    for step in chat_connect_replay::plan(&facts) {
        match step {
            chat_connect_replay::Step::ChatHistory => frames.push(V::object(vec![
                ("type", V::from("chat_history")),
                ("messages", V::Array(fitted.messages.clone())),
                ("tokenUsage", token_usage.clone()),
                ("hasMore", V::Bool(fitted.has_more)),
            ])),
            chat_connect_replay::Step::ClearBuffer => app.native_chat.hub.clear_replay(id),
            chat_connect_replay::Step::ReplayBurst { .. } => burst = true,
            chat_connect_replay::Step::TaskStateSeed => frames.extend(seed.iter().cloned()),
        }
    }
    let mut frames: Vec<_> = frames.iter().filter_map(wire).collect();
    if burst {
        frames.extend(
            attached
                .replay
                .iter()
                .filter_map(|frame| std::str::from_utf8(frame).ok().map(ToOwned::to_owned)),
        );
    }
    let unattended = if archive {
        Value::Null
    } else if let Ok(records) = app.session_records() {
        crate::app::unattended_runtime::chat_state(&records, id)
            .await
            .unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    frames.extend(
        [
            json!({"type":"background_tasks","tasks":[]}),
            json!({"type":"unattended_state","unattended":unattended}),
        ]
        .into_iter()
        .filter_map(|frame| wire(&value(frame))),
    );
    frames
}

fn task_state_facts_for(stored: &super::Stored, task: Option<&V>) -> chat_task_state_frame::Facts {
    chat_task_state_frame::Facts {
        task_short_code: stored
            .messages
            .iter()
            .rev()
            .filter(|row| task.and_then(|task| task.get("taskId")) == row.get("taskId"))
            .find_map(|row| optional_text(row, "taskShortCode"))
            .unwrap_or_default(),
        ..Default::default()
    }
}

fn task_state_facts(stored: &super::Stored) -> chat_task_state_frame::Facts {
    task_state_facts_for(stored, stored.record.get("taskState"))
}

pub(super) fn task_state(stored: &super::Stored) -> Option<V> {
    let task = stored.record.get("taskState");
    let facts = task_state_facts(stored);
    chat_task_state_frame::seed(task, &facts)
}

/// Unconditional live-broadcast `task_state` payload. Unlike `task_state()`
/// (which gates initial WS connect seeds via `chat_task_state_frame::seed`),
/// live turn transitions must still publish `apiError: null` even when `goal`
/// is empty and `phase` is `"idle"`.
pub(super) fn task_state_payload(stored: &super::Stored) -> V {
    let task = stored.record.get("taskState");
    let facts = task_state_facts(stored);
    chat_task_state_frame::payload(task, &facts)
}

pub(crate) fn task_state_payload_from_record(record: &V) -> V {
    let task = record.get("taskState");
    let facts = chat_task_state_frame::Facts::default();
    chat_task_state_frame::payload(task, &facts)
}

pub(super) fn task_short_code(stored: &super::Stored) -> String {
    task_state_facts(stored).task_short_code
}

pub(crate) fn notify_json(
    phase: &str,
    goal: &str,
    classify_state: Option<&str>,
    goal_state: Option<&str>,
    short_code: &str,
    custom_message: Option<&str>,
) -> Value {
    let (state, default_classify, label) = match phase {
        "succeeded" => ("succeeded", "D", "执行成功"),
        "released" | "cancelled" => ("cancelled", "E", "已取消"),
        "failed" | "error" => ("error", "E", "API 异常，未自动重试"),
        "waiting" => ("waiting", "W", "等待交互"),
        "background" => ("waiting", "B", "后台等待"),
        _ => ("running", "P", "处理中"),
    };
    let classify = classify_state
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default_classify);
    let trimmed_goal = goal.trim();
    let trimmed_code = short_code.trim();
    let message = match custom_message.map(str::trim).filter(|s| !s.is_empty()) {
        Some(explicit) => explicit.to_owned(),
        None if trimmed_goal.is_empty() => label.to_owned(),
        None if state == "error" => format!("出现异常：{trimmed_goal}"),
        None => format!("{label}：{trimmed_goal}"),
    };
    let mut frame = json!({
        "type": "notify",
        "state": state,
        "classifyState": classify,
        "message": message,
        "taskShortCode": trimmed_code,
        "taskGoal": trimmed_goal,
    });
    if classify == "D" {
        let normalized_goal_state = goal_state
            .map(str::trim)
            .filter(|s| matches!(*s, "achieved" | "interact"));
        frame["goalState"] = normalized_goal_state
            .map(|s| json!(s))
            .unwrap_or(Value::Null);
        frame["voiceMessage"] = json!(multicc_core::push_routes::format_completion_voice(
            trimmed_code,
            trimmed_goal,
        ));
    }
    frame
}

pub(super) fn notify(phase: &str, goal: &str) -> V {
    value(notify_json(phase, goal, None, None, "", None))
}

pub(crate) fn notify_frame(
    phase: &str,
    goal: &str,
    classify_state: Option<&str>,
    goal_state: Option<&str>,
    short_code: &str,
    custom_message: Option<&str>,
) -> (V, Value) {
    let raw = notify_json(
        phase,
        goal,
        classify_state,
        goal_state,
        short_code,
        custom_message,
    );
    (value(raw.clone()), raw)
}

fn error_source_for_cli(cli: &V) -> &'static str {
    let raw = js::js_to_string(cli).to_string_lossy();
    match cli_capability::name_of(&raw).as_str() {
        "claude" => "claude_result",
        "codex" => "codex_event",
        "opencode" => "opencode_event",
        "qoder" => "qoder_result",
        "zcode" => "zcode_event",
        "kimi" => "kimi_event",
        "codebuddy" => "codebuddy_result",
        "dsh" => "dsh_event",
        "grok" => "grok_event",
        "agy" => "agy_event",
        "commandcode" => "commandcode_event",
        "pi" => "pi_event",
        "builtin" => "builtin_event",
        _ => "claude_result",
    }
}

pub(super) fn classify_provider_error(
    cli: &V,
    safe_message: &V,
    code: Option<&str>,
    fence: &str,
    elapsed_ms: f64,
    now: f64,
) -> V {
    let source = error_source_for_cli(cli);
    let raw = value(json!({"message":js::to_serde(safe_message),"code":code}));
    let args = json!({"source":source,"provider":js::to_serde(cli),"error":js::to_serde(&raw)});
    let failure = provider_error::classify(&args.to_string())
        .ok()
        .and_then(|raw| js::json_parse(&raw).ok())
        .unwrap_or(V::Null);
    let context = value(json!({
        "source":source,"provider":js::to_serde(cli),"attempt":1,"maxAttempts":1,
        "phase":if fence == "none" { "before_first_token" } else { "after_first_token" },
        "partialOutput":fence == "visible_output","sideEffects":fence == "tool_intent",
        "turnElapsedMs":elapsed_ms
    }));
    api_error_policy::decide(
        &raw,
        &context,
        &api_error_policy::NormalizeDeps {
            source: source.into(),
            provider: js::js_to_string(cli),
            upstream: V::Null,
            failure,
            rejection: V::Null,
            now,
            known: false,
        },
        &|_| f64::NAN,
        &mut || 0.0,
    )
}

pub(super) fn provider_failure(
    host: &Host,
    id: &str,
    turn: &Active,
    detail: &str,
    code: Option<&str>,
    fence: &str,
) -> V {
    let fallback = error_frame("chat_provider_error", detail);
    if turn.task.is_none() {
        host.publish(id, turn.attempt_frame(fallback), false);
        return V::Null;
    }
    let safe = super::property(&fallback, "error");
    eprintln!(
        "[multicc-gateway] native provider failed ({id}): {}",
        js::js_to_string(&safe).to_string_lossy()
    );
    let now = auth_runtime::now_ms();
    let cli = super::property(&turn.route.scope, "cli");
    let elapsed = turn.start.elapsed().as_millis() as f64;
    let decision = classify_provider_error(&cli, &safe, code, fence, elapsed, now);
    let message = V::String(api_error_policy::retry_notice(&decision));
    let details = decision.get("error").unwrap_or(&V::Null);
    let mut durable = V::object(vec![
        ("category", super::property(details, "category")),
        ("provider", cli),
        (
            "providerId",
            super::property(&turn.route.scope, "providerId"),
        ),
        ("providerName", turn.route.provider_name.clone()),
    ]);
    for name in [
        "code",
        "httpStatus",
        "retryable",
        "safeToRetry",
        "retryAfterMs",
        "phase",
        "partialOutput",
    ] {
        quota_guard::set(&mut durable, name, super::property(details, name));
    }
    for (name, source) in [
        ("attempt", &decision),
        ("maxAttempts", details),
        ("action", &decision),
        ("reason", &decision),
        ("retryAt", &decision),
        ("userAction", details),
        ("rootCause", details),
        ("param", details),
        ("budgetExhaustedBy", &decision),
    ] {
        quota_guard::set(
            &mut durable,
            name,
            source.get(name).cloned().unwrap_or(V::Null),
        );
    }
    quota_guard::set(&mut durable, "turnElapsedMs", V::Number(elapsed));
    quota_guard::set(&mut durable, "at", V::Number(now));
    let mut policy = V::object(vec![
        ("type", V::from("api_error_policy")),
        ("state", V::from("failed")),
        ("message", message.clone()),
    ]);
    if let V::Object(fields) = &durable {
        for (key, field) in fields {
            quota_guard::set(&mut policy, &key.as_str_lossy(), field.clone());
        }
    }
    host.publish(id, turn.attribute(policy), false);
    host.publish(
        id,
        turn.attribute(V::object(vec![
            ("type", V::from("system")),
            ("subtype", V::from("warning")),
            ("message", message),
        ])),
        false,
    );
    durable
}

pub(super) fn require_shell_route(session_id: &str) -> V {
    V::object(vec![
        ("type", V::from("error")),
        ("code", V::from("task_shell_route_required")),
        ("error", V::from("请从任务会话入口发送消息或操作任务。")),
        (
            "url",
            V::from(format!(
                "/chat.html?session={}",
                encode_uri_component(session_id)
            )),
        ),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notify_json_includes_rich_fields_and_preserves_legacy_keys() {
        let d_achieved = notify_json(
            "succeeded",
            "修复推送通知",
            Some("D"),
            Some("achieved"),
            "AB12",
            None,
        );
        assert_eq!(d_achieved["type"], "notify");
        assert_eq!(d_achieved["state"], "succeeded");
        assert_eq!(d_achieved["classifyState"], "D");
        assert_eq!(d_achieved["goalState"], "achieved");
        assert_eq!(d_achieved["taskShortCode"], "AB12");
        assert_eq!(d_achieved["taskGoal"], "修复推送通知");
        assert_eq!(d_achieved["message"], "执行成功：修复推送通知");
        assert_eq!(
            d_achieved["voiceMessage"],
            "任务 AB12，修复推送通知，本轮执行成功"
        );

        let w = notify_json("waiting", "确认方案", Some("W"), None, "CD34", None);
        assert_eq!(w["state"], "waiting");
        assert_eq!(w["classifyState"], "W");
        assert!(w.get("goalState").is_none());
        assert!(w.get("voiceMessage").is_none());

        let e = notify_json("failed", "", Some("E"), None, "", Some("上游 503"));
        assert_eq!(e["state"], "error");
        assert_eq!(e["classifyState"], "E");
        assert_eq!(e["message"], "上游 503");

        let cancelled = notify_json("released", "构建", None, None, "", None);
        assert_eq!(cancelled["state"], "cancelled");
        assert_eq!(cancelled["classifyState"], "E");
        assert_eq!(cancelled["message"], "已取消：构建");
    }

    #[test]
    fn opencode_capacity_error_classifies_as_provider_transient_and_allows_failover() {
        let msg = V::from("AI_APICallError: Upstream request failed: [prefill_cap_refused] the cell is at capacity; retry shortly (after 5 s)");
        let decision = classify_provider_error(
            &V::from("opencode"),
            &msg,
            None,
            "none",
            12_000.0,
            1_793_949_000_000.0,
        );
        let decision_json = js::to_serde(&decision);
        assert_eq!(decision_json["error"]["category"], "provider_transient");
        let safety = multicc_core::auto_provider_policy::failover_safety_of(&json!({
            "decision": decision_json,
            "attempt": {
                "replayFence": "none",
                "visibleOutputObserved": false,
                "toolIntentObserved": false,
                "sideEffectObserved": false,
            }
        }));
        assert_eq!(safety["ok"], true);
        assert_eq!(safety["reason"], "failover_provider_transient");
    }
}
