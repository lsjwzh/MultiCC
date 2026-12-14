//! Turn execution, in-turn failover loop, writer park/stop verification, and
//! Codex thread persistence for `ws_chat_native`.
//!
//! Extracted from `ws_chat_native.rs` to isolate the multi-attempt provider
//! execution pipeline (`run_turn`) into explicit stages and pure helpers:
//! 1. `compose_provider_prompt`: combines reference seed, user prompt, and
//!    subtask hint.
//! 2. `inspect_attempt_failure`: classifies whether a completed attempt failed
//!    and extracts failure detail / code / explicit error lines.
//! 3. `build_failover_runner`: constructs the next Claude / Codex / vendor CLI
//!    runner + proxy for same-CLI or cross-CLI failover.
//! 4. `build_switch_routing_metadata`: builds the `smart_switch` metadata JSON
//!    for failover attempt notes.
//! 5. `park_or_verify_writer_stop`: parks a resident Claude lane or verifies
//!    the writer stop proof and arms unverified recovery on mismatch.

use std::borrow::Cow;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

use multicc_core::{
    api_contract, auth_runtime, chat_turn_host,
    js::{self, JsString, JsValue as V},
    quota_guard, random_id,
};
use serde_json::{json, Value};
use tokio::sync::{oneshot, Mutex};

use crate::app::App;

use super::{
    apply_auto_cross_cli_switch_record, build_auto_route_artifacts, claude_resident, cli_runner,
    codex, finish, frames, history, launch, lifecycle, observe, optional_text, prompt_assembly,
    property, provider, question, save_row, shell, spawn_unverified_reconciler, store,
    turn_finalization::classify_replay_fence, turn_runtime, usage, ClaudeResident, RunningTurn,
    Session, TurnEnd, TurnRunner, UnverifiedRecovery,
};

pub(super) fn compose_provider_prompt<'a>(
    reference_seed: &str,
    prompt: &'a str,
    prefer_subtasks: bool,
) -> Cow<'a, str> {
    let mut provider_prompt = if reference_seed.is_empty() {
        Cow::Borrowed(prompt)
    } else {
        Cow::Owned(format!("{reference_seed}{prompt}"))
    };
    if prefer_subtasks {
        provider_prompt
            .to_mut()
            .push_str(multicc_core::message_composer::SUBTASK_HINT);
    }
    provider_prompt
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AttemptFailure {
    detail: String,
    code: Option<String>,
    explicit_errors: Option<String>,
}

/// Allocates the Claude `user` message UUID for one execution attempt.
///
/// Attempt 1 consumes the initial UUID from `turn_prepare`. Every subsequent
/// retry/failover attempt inside the same turn MUST receive a fresh UUID v4:
/// attempt 1 may have already persisted its `user` entry into the native
/// `.jsonl` transcript before the upstream API failed, and Claude Code's
/// `--resume` stream-json handler silently deduplicates a repeated `uuid`
/// (emitting only `command_lifecycle: completed` and never calling the API).
fn next_attempt_prompt_uuid(initial: &mut Option<String>) -> Result<String, String> {
    if let Some(uuid) = initial.take() {
        Ok(uuid)
    } else {
        random_id::random_uuid_v4()
            .map_err(|error| format!("failed to allocate prompt uuid: {error}"))
    }
}

fn inspect_attempt_failure(
    outcome: &chat_turn_host::Outcome,
    observed_err: Option<String>,
) -> Option<AttemptFailure> {
    match outcome {
        chat_turn_host::Outcome::Result(event)
            if chat_turn_host::completed_result(event) && observed_err.is_none() =>
        {
            None
        }
        chat_turn_host::Outcome::WaitingForUser | chat_turn_host::Outcome::Cancelled => None,
        chat_turn_host::Outcome::Result(event) => {
            let explicit_errors = event["errors"]
                .as_array()
                .map(|errors| {
                    errors
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .filter(|s| !s.trim().is_empty());
            let detail = observed_err
                .or_else(|| explicit_errors.clone())
                .filter(|s| !s.is_empty())
                .or_else(|| event["result"].as_str().map(ToOwned::to_owned))
                .unwrap_or_default();
            Some(AttemptFailure {
                detail,
                code: event["subtype"].as_str().map(ToOwned::to_owned),
                explicit_errors,
            })
        }
        chat_turn_host::Outcome::Failed(error) => Some(AttemptFailure {
            detail: error.clone(),
            code: None,
            explicit_errors: Some(error.clone()),
        }),
    }
}

fn build_switch_routing_metadata(
    next_meta_routing: Option<&Value>,
    switch_reason_code: &str,
    prev_provider_name: &str,
) -> Value {
    let mut out = json!({
        "source": "smart_switch",
        "evaluatorSource": "failover",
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
        "evalReason": next_meta_routing
            .and_then(|r| r.get("evalReason"))
            .cloned()
            .unwrap_or(Value::Null),
        "fallbackReason": next_meta_routing
            .and_then(|r| r.get("fallbackReason"))
            .cloned()
            .unwrap_or(Value::Null),
        "reasonCode": switch_reason_code,
        "prevProviderName": (!prev_provider_name.is_empty()).then_some(prev_provider_name),
        "latencyMs": next_meta_routing
            .and_then(|r| r.get("latencyMs"))
            .cloned()
            .unwrap_or(Value::Null),
        "cacheLocked": false,
    });
    if let Some(summary) = next_meta_routing.and_then(|r| r.get("reasonSummary")) {
        out["reasonSummary"] = summary.clone();
    }
    if let Some(trace) = next_meta_routing.and_then(|r| r.get("trace")) {
        out["trace"] = trace.clone();
    }
    out
}

pub(super) async fn run_turn(
    app: &Arc<App>,
    id: &str,
    session: &Arc<Mutex<Session>>,
    mut launched: RunningTurn,
    prompt: &str,
    scheduled: Option<(&shell::Writer, &shell::Delivery)>,
) -> TurnEnd {
    let host = &app.native_chat;
    let turn_id = launched.turn_id.clone();
    let mut provider_prompt =
        compose_provider_prompt(&launched.reference_seed, prompt, launched.prefer_subtasks);
    let base_provider_prompt = provider_prompt.clone();
    let mut parked_resident: Option<ClaudeResident> = None;
    let mut prior_guard: Option<String> = None;
    let max_failover_attempts = provider::Provider::max_failover_attempts(&launched.record);
    let execution: Result<chat_turn_host::RunResult, String> = async {
        let remote_progress = if let Some(operation) =
            scheduled.and_then(|(_, delivery)| delivery.origin_dispatch.as_deref())
        {
            match crate::app::cross_machine_dispatch::remote_progress(app, id, operation).await {
                Ok(progress) => progress,
                Err(error) => {
                    eprintln!("[multicc-gateway] unable to bind cross-machine progress: {error}");
                    None
                }
            }
        } else {
            None
        };
        let router = {
            let mut state = session.lock().await;
            let active = state
                .active
                .as_mut()
                .filter(|active| active.id == turn_id && active.cancel.is_some())
                .ok_or("Turn is no longer active")?;
            active.remote_progress = remote_progress;
            active.router_lease = app
                .router_tools
                .get()
                .map(|router| router.issue(launched.router_turn))
                .transpose()
                .map_err(str::to_owned)?;
            active.router_lease.as_ref().map(|lease| lease.local_config())
        };
        let mut active_record = launched.record.clone();
        let writer_started_once = Arc::new(AtomicBool::new(false));
        let mut attempted_provider_ids: Vec<String> = Vec::new();
        let mut attempted_clis: Vec<String> = Vec::new();
        let mut attempt_no: u32 = 1;
        let mut retried_session_resume = false;
        let mut current_runner = launched.runner;
        let mut current_relay = launched.relay;
        let mut current_provider = launched.provider.take();
        let mut current_proxy = launched.provider_proxy.take();
        let mut current_contract = launched.claude_contract.clone();
        let mut current_cancelled = launched.cancelled;
        let mut initial_prompt_uuid = Some(launched.prompt_uuid.clone());

        loop {
            let attempt_prompt_uuid = next_attempt_prompt_uuid(&mut initial_prompt_uuid)?;
            let attempt_id = launched.attempt_id.clone();
            let is_claude_runner = matches!(&current_runner, TurnRunner::Claude(_));
            let was_claude_fresh =
                matches!(&current_runner, TurnRunner::Claude(opts) if !opts.launch.resume);
            let proxy_fault_flag = current_proxy
                .as_ref()
                .map(provider::Proxy::fault_recorded_flag);
            let resumed = session.lock().await.resident_claude.is_some();
            let started_flag = Arc::clone(&writer_started_once);
            let attempt_id_for_local = attempt_id.clone();
            let record_for_local = active_record.clone();
            let turn_id_ref = turn_id.as_str();
            let local_start = |pid| {
                let started_flag = Arc::clone(&started_flag);
                let attempt_id_for_local = attempt_id_for_local.clone();
                let record_for_local = record_for_local.clone();
                async move {
                    if started_flag.load(Ordering::Acquire) {
                        turn_runtime::local_restart(
                            app,
                            id,
                            &record_for_local,
                            turn_id_ref,
                            &attempt_id_for_local,
                            pid,
                        )
                        .await?;
                        if let Some((writer, delivery)) = scheduled {
                            writer
                                .restarted(Some(pid), turn_id_ref, &attempt_id_for_local, delivery)
                                .await?;
                        }
                    } else {
                        turn_runtime::local_start(app, id, &record_for_local, turn_id_ref, pid)
                            .await?;
                        if let Some((writer, delivery)) = scheduled {
                            writer
                                .started(
                                    Some(pid),
                                    turn_id_ref,
                                    &attempt_id_for_local,
                                    delivery,
                                    resumed,
                                )
                                .await?;
                        }
                        started_flag.store(true, Ordering::Release);
                    }
                    Ok(())
                }
            };

            let mut attempt_result = if let Some(relay) = current_relay.take() {
                let started_flag = Arc::clone(&writer_started_once);
                let attempt_id_for_remote = attempt_id.clone();
                let record_for_remote = active_record.clone();
                let remote_start = async move {
                    if started_flag.load(Ordering::Acquire) {
                        if let Some((writer, delivery)) = scheduled {
                            writer
                                .restarted(None, turn_id_ref, &attempt_id_for_remote, delivery)
                                .await?;
                        }
                        turn_runtime::remote_restart(
                            app,
                            id,
                            &record_for_remote,
                            turn_id_ref,
                            &attempt_id_for_remote,
                        )
                        .await
                    } else {
                        if let Some((writer, delivery)) = scheduled {
                            writer
                                .started(None, turn_id_ref, &attempt_id_for_remote, delivery, false)
                                .await?;
                        }
                        turn_runtime::transition(
                            app,
                            id,
                            &record_for_remote,
                            json!({"action":"startNativeWriter","turnId":turn_id_ref,"transport":"remote"}),
                        )
                        .await?;
                        started_flag.store(true, Ordering::Release);
                        Ok(())
                    }
                };
                use crate::cli_relay_client::{RelayCli, RelayTurn};
                let (cli, relay_base, token, start) = match (relay, current_runner) {
                    (provider::CliRelay::Claude(target), TurnRunner::Claude(options)) => {
                        let effective = launch::relay_options(&options, &provider_prompt);
                        (
                            RelayCli::Claude,
                            target.relay_base_url,
                            target.relay_auth_token,
                            json!({
                                "model": effective.model,
                                "effort": effective.effort,
                                "sessionId": effective.session_id,
                                "resume": effective.resume,
                                "systemPromptAppend": effective.system_prompt_append,
                            }),
                        )
                    }
                    (provider::CliRelay::Codex(target), TurnRunner::Codex(options)) => {
                        let effective = options.relay_options(&provider_prompt);
                        (
                            RelayCli::Codex,
                            target.relay_base_url,
                            target.relay_auth_token,
                            json!({
                                "model": effective.model,
                                "effort": effective.effort,
                                "threadId": effective.thread_id,
                            }),
                        )
                    }
                    _ => return Err("CLI relay does not match the selected runner".to_owned()),
                };
                turn_runtime::run_relay(
                    app,
                    id,
                    session,
                    turn_id_ref,
                    &attempt_id,
                    RelayTurn {
                        cli,
                        base_url: &relay_base,
                        token: &token,
                        cwd: &launched.cwd,
                        prompt: &provider_prompt,
                        start,
                    },
                    router.clone(),
                    current_cancelled,
                    remote_start,
                )
                .await
            } else {
                let guard = turn_runtime::local_guard(app, turn_id_ref).await?;
                let artifact_env = launch::artifact_env(app, id, router.as_ref());
                match current_runner {
                    TurnRunner::Claude(mut options) => {
                        options.writer = Some(guard);
                        if let Some(router) = &router {
                            launch::configure_router(&mut options, router)?;
                        }
                        options
                            .launch
                            .env
                            .extend(artifact_env.into_iter().map(|(key, value)| {
                                (key.to_owned(), json!(value.to_string_lossy()))
                            }));
                        if !resumed {
                            launch::prepare_history(app, &options).await;
                        }
                        let _tool =
                            question::open(&mut options.launch, app, session, id, turn_id_ref)
                                .await?;
                        let previous = session.lock().await.resident_claude.take();
                        if prior_guard.is_none() {
                            prior_guard =
                                previous.as_ref().map(|resident| resident.guard_turn.clone());
                        }
                        let (result, resident) = claude_resident::run(
                            *options,
                            previous,
                            current_proxy.take(),
                            scheduled.map(|(writer, _)| writer.clone()),
                            turn_id_ref,
                            current_contract.clone().unwrap_or_default(),
                            &provider_prompt,
                            &attempt_prompt_uuid,
                            current_cancelled,
                            router.as_ref(),
                            |event| observe(host, id, session, turn_id_ref, event),
                            local_start,
                        )
                        .await;
                        parked_resident = resident;
                        result
                    }
                    TurnRunner::Codex(mut options) => {
                        options.artifact_env = artifact_env;
                        let res = codex::run_owned(
                            *options,
                            &provider_prompt,
                            current_cancelled,
                            router.as_ref(),
                            Some(&guard),
                            |event| {
                                turn_runtime::codex_event(app, id, session, turn_id_ref, event)
                            },
                            local_start,
                        )
                        .await;
                        drop(current_proxy.take());
                        res
                    }
                    TurnRunner::Cli(mut options) => {
                        options.artifact_env = artifact_env;
                        let res = cli_runner::run_owned(
                            *options,
                            &provider_prompt,
                            current_cancelled,
                            router.as_ref(),
                            Some(&guard),
                            |event| {
                                turn_runtime::codex_event(app, id, session, turn_id_ref, event)
                            },
                            local_start,
                        )
                        .await;
                        drop(current_proxy.take());
                        res
                    }
                }
            };
            drop(current_proxy.take());

            // Inspect whether this failed attempt can safely recover in-turn.
            if parked_resident.is_some() || !attempt_result.writer_stopped {
                break Ok(attempt_result);
            }
            let Some(mut failure) = ({
                let state = session.lock().await;
                let observed_err = state
                    .active
                    .as_ref()
                    .filter(|a| a.id == turn_id)
                    .and_then(|a| a.error.clone());
                inspect_attempt_failure(&attempt_result.outcome, observed_err)
            }) else {
                break Ok(attempt_result);
            };

            let (
                fence,
                cancelled_by_user,
                active_cli,
                active_provider_id,
                active_provider_name,
                active_model,
                elapsed_ms,
                discarded_echo,
            ) = {
                let mut state = session.lock().await;
                let Some(active) = state.active.as_mut().filter(|a| a.id == turn_id) else {
                    break Ok(attempt_result);
                };
                let cli_val = property(&active.route.scope, "cli");
                let cli_canonical = multicc_core::cli_capability::name_of(
                    &js::js_to_string(&cli_val).to_string_lossy(),
                );
                // Any CLI that echoes a pre-output upstream error as regular
                // assistant text before failing must not lock the replay fence
                // or pollute the transcript with a fake partial bubble.
                let mut discarded_echo = None;
                if active.tools.is_empty()
                    && (!active.content.is_empty() || !active.delta.is_empty())
                {
                    let combined = format!("{}{}", active.content, active.delta);
                    if multicc_core::api_error_policy::is_pure_error_echo(
                        &cli_canonical,
                        &combined,
                        failure.explicit_errors.as_deref(),
                    ) {
                        active.content.clear();
                        active.delta.clear();
                        discarded_echo = Some(combined.trim().to_owned());
                    }
                }
                let fence = classify_replay_fence(
                    !active.tools.is_empty(),
                    !active.content.is_empty() || !active.delta.is_empty(),
                );
                (
                    fence,
                    active.cancel.is_none(),
                    cli_val,
                    store::text(&active.route.scope, "providerId"),
                    js::js_to_string(&active.route.provider_name).to_string_lossy(),
                    match &active.route.model {
                        V::String(s) => {
                            let t = s.to_string_lossy();
                            (!t.is_empty()).then_some(t)
                        }
                        _ => None,
                    },
                    active.start.elapsed().as_millis() as f64,
                    discarded_echo,
                )
            };
            if let Some(echo) = discarded_echo {
                // Drop the failed attempt's echoed error frame from the live
                // replay buffer so reconnecting clients never see a ghost bubble.
                host.hub.clear_replay(id);
                if failure.detail.trim().is_empty()
                    || failure.detail.contains("exited with code")
                    || failure.detail.contains("exited before completing the turn")
                {
                    failure.detail = echo.clone();
                    if let chat_turn_host::Outcome::Failed(err) = &mut attempt_result.outcome {
                        *err = echo;
                    }
                }
            }
            if cancelled_by_user {
                break Ok(attempt_result);
            }
            let active_cli_canonical = multicc_core::cli_capability::name_of(
                &js::js_to_string(&active_cli).to_string_lossy(),
            );
            let safe_msg = api_contract::sanitize(
                &V::from(failure.detail.as_str()),
                &JsString::from("chat_provider_error"),
            );
            let now = auth_runtime::now_ms();
            let decision = frames::classify_provider_error(
                &active_cli,
                &V::String(safe_msg),
                failure.code.as_deref(),
                fence,
                elapsed_ms,
                now,
            );
            let safety = multicc_core::auto_provider_policy::failover_safety_of(&json!({
                "decision": js::to_serde(&decision),
                "attempt": {
                    "replayFence": fence,
                    "visibleOutputObserved": fence == "visible_output",
                    "toolIntentObserved": fence == "tool_intent",
                    "sideEffectObserved": fence == "tool_intent",
                }
            }));
            if active_cli_canonical == "opencode" {
                if let Some(limit_info) =
                    cli_runner::opencode_log::rate_limit_info_from_error(&failure.detail, now)
                {
                    let info_js = js::from_serde(&limit_info);
                    let normalized =
                        multicc_core::quota_bar_view::normalize_window(&info_js, now);
                    let bar = multicc_core::quota_bar_view::window_bar(&normalized, now);
                    let limit_evt = V::object(vec![
                        ("type", V::from("rate_limit_event")),
                        ("sessionId", V::from(id)),
                        ("rate_limit_info", info_js),
                        ("bar", bar),
                    ]);
                    host.publish(id, limit_evt, true);
                }
            }
            let prev_provider_name = active_provider_name.clone();
            if !proxy_fault_flag
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::Acquire))
                && !active_provider_id.is_empty()
                && !multicc_core::api_error_policy::is_session_id_in_use(&failure.detail)
            {
                let cat = decision
                    .get("error")
                    .and_then(|e| optional_text(e, "category"));
                let http_status = decision
                    .get("error")
                    .and_then(|e| e.get("httpStatus"))
                    .and_then(|v| match v {
                        V::Number(n) if n.is_finite() && *n > 0.0 => Some(*n as u16),
                        _ => None,
                    });
                multicc_core::route_health::record_failure(
                    Some(&app.data_root),
                    &multicc_core::route_health::FaultReport {
                        cli: active_cli_canonical.clone(),
                        provider_id: active_provider_id.clone(),
                        provider_name: (!active_provider_name.is_empty())
                            .then_some(active_provider_name),
                        model: active_model,
                        http_status,
                        category: cat,
                        code: failure.code.clone(),
                        message: (!failure.detail.is_empty()).then_some(failure.detail.clone()),
                        ..Default::default()
                    },
                    now,
                );
            }
            if fence != "none" {
                break Ok(attempt_result);
            }

            // Recovery A: Claude launched with `--session-id` when the transcript
            // already exists on disk -> flip `native_started = true` and retry once
            // with `--resume` on the exact same provider without penalizing route health.
            if is_claude_runner
                && was_claude_fresh
                && !retried_session_resume
                && multicc_core::api_error_policy::is_session_id_in_use(&failure.detail)
            {
                retried_session_resume = true;
                let (mut next_options, next_relay, next_contract) = {
                    let mut state = session.lock().await;
                    state.native_started = true;
                    let mut options = launch::launch_options(&state);
                    if let Some(role) = launched.role_prompt.as_ref() {
                        options.launch.system_prompt_append = launch::compose_claude_system_prompt(
                            Some(role),
                            prompt_assembly::is_system_session(&state.stored.record),
                        );
                    }
                    let next_contract = Some(launch::resident_contract(
                        &options,
                        current_provider.as_ref(),
                    ));
                    let next_relay = current_provider
                        .as_ref()
                        .and_then(|p| p.cli_relay(app.public_port()));
                    let (tx, rx) = oneshot::channel();
                    if let Some(active) = state.active.as_mut().filter(|a| a.id == turn_id) {
                        active.error = None;
                        active.observed_roles = usage::ObservedRoles::default();
                        active.cancel = Some(tx);
                    }
                    current_cancelled = rx;
                    (options, next_relay, next_contract)
                };
                let next_proxy = match (current_provider.clone(), &next_relay) {
                    (Some(provider), Some(_)) => {
                        provider.apply_claude_model(&mut next_options.launch);
                        None
                    }
                    (Some(provider), None) => match provider.open(&mut next_options.launch, id).await
                    {
                        Ok(proxy) => Some(proxy),
                        Err(_) => break Ok(attempt_result),
                    },
                    (None, _) => {
                        let explicit_official =
                            optional_text(&active_record, "provider").as_deref()
                                == Some("claude-official");
                        launch::apply_claude_settings_override(
                            &app.data_root,
                            id,
                            &mut next_options.launch,
                            explicit_official,
                        );
                        None
                    }
                };
                current_runner = TurnRunner::Claude(Box::new(next_options));
                current_relay = next_relay;
                current_proxy = next_proxy;
                current_contract = next_contract;
                continue;
            }

            // Recovery B: In-turn provider failover (same-CLI first, then cross-CLI when
            // `providerSelection.cliSwitch` is enabled) when replay-safety gates allow.
            if attempt_no >= max_failover_attempts || safety["ok"] != true {
                break Ok(attempt_result);
            }
            if !active_provider_id.is_empty()
                && !attempted_provider_ids.iter().any(|p| p == &active_provider_id)
            {
                attempted_provider_ids.push(active_provider_id);
            }
            let Some(next_provider) = resolve_failover_provider(
                app,
                id,
                session,
                prompt,
                &base_provider_prompt,
                &mut provider_prompt,
                &mut active_record,
                &mut launched.record,
                &active_cli_canonical,
                &attempted_provider_ids,
                &mut attempted_clis,
            )
            .await
            else {
                break Ok(attempt_result);
            };

            let next_attempt_no = attempt_no + 1;
            let next_route = match host.route_attempt(
                turn_id_ref,
                next_attempt_no,
                &active_record,
                next_provider.as_ref(),
            ) {
                Ok(route) => route,
                Err(_) => break Ok(attempt_result),
            };
            let next_attempt_id = store::text(&next_route.scope, "routeAttemptId");
            let next_relay = next_provider
                .as_ref()
                .and_then(|p| p.cli_relay(app.public_port()));

            let Some((next_runner, next_proxy, next_contract)) = build_failover_runner(
                app,
                id,
                session,
                &active_record,
                launched.role_prompt.as_deref(),
                next_provider.as_ref(),
                next_relay.as_ref(),
            )
            .await
            else {
                break Ok(attempt_result);
            };
            current_runner = next_runner;
            current_proxy = next_proxy;
            current_contract = next_contract;

            let switch_reason_code = safety["reason"].as_str().unwrap_or("provider_failover");
            let mut switched = next_route.event(id, "switched", "none");
            quota_guard::set(&mut switched, "reasonCode", V::from(switch_reason_code));
            let switch_auto_route = if next_attempt_no >= 2 {
                next_provider.as_ref().and_then(|next_p| {
                    let next_meta_routing = next_p.smart_route.as_ref().map(|m| &m.routing);
                    let switch_routing = build_switch_routing_metadata(
                        next_meta_routing,
                        switch_reason_code,
                        &prev_provider_name,
                    );
                    next_p.auto_route_payload("switched", Some(switch_routing))
                })
            } else {
                None
            };
            {
                let mut state = session.lock().await;
                let (tx, rx) = oneshot::channel();
                let mut active_task_id = None;
                let mut is_active_turn = false;
                if let Some(active) = state.active.as_mut().filter(|a| a.id == turn_id) {
                    active.route = next_route;
                    active.error = None;
                    active.observed_roles = usage::ObservedRoles::default();
                    active.cancel = Some(tx);
                    active_task_id = active.task.clone();
                    is_active_turn = true;
                    host.publish(id, active.attribute(switched), false);
                }
                if is_active_turn {
                    if let Some((payload, content)) = switch_auto_route {
                        let note_client_msg_id =
                            format!("auto-route-{turn_id}-{next_attempt_no}");
                        let (note_row, auto_route_frame) = build_auto_route_artifacts(
                            &turn_id,
                            &note_client_msg_id,
                            active_task_id.as_deref(),
                            payload,
                            content,
                        );
                        if let Err(error) = save_row(&mut state.stored, note_row).await {
                            eprintln!(
                                "[multicc-gateway] unable to persist switched auto_route note ({id}): {error}"
                            );
                        } else {
                            let app_refresh = app.clone();
                            tokio::spawn(async move {
                                let _ = crate::app::air_routes::native::refresh_after_write(
                                    &app_refresh,
                                )
                                .await;
                            });
                        }
                        if let Some(active) = state.active.as_ref().filter(|a| a.id == turn_id) {
                            host.publish(id, active.attribute(auto_route_frame), false);
                        }
                    }
                }
                current_cancelled = rx;
            }
            attempt_no = next_attempt_no;
            launched.attempt_id = next_attempt_id;
            current_provider = next_provider;
            current_relay = next_relay;
            if let Some(provider) = current_provider.as_ref() {
                // Correlates a later `started`/transition timeout with the
                // provider that was about to be launched.
                eprintln!(
                    "[multicc-gateway] failover attempt {next_attempt_no} for {id}: starting provider {} ({})",
                    provider.id, provider.name
                );
            }
        }
    }
    .await;
    {
        let mut state = session.lock().await;
        if let Some(active) = state.active.as_mut().filter(|active| active.id == turn_id) {
            drop(active.router_lease.take());
        }
    }
    drop(launched.provider_proxy);
    let mut result = match execution {
        Ok(result) => result,
        Err(error) => chat_turn_host::RunResult {
            outcome: chat_turn_host::Outcome::Failed(error),
            // An existing resident cannot be assumed stopped when setup fails.
            writer_stopped: session.lock().await.resident_claude.is_none(),
        },
    };
    let parked = match park_or_verify_writer_stop(
        app,
        id,
        session,
        &launched.record,
        &turn_id,
        &launched.attempt_id,
        prior_guard.as_ref(),
        scheduled,
        &mut parked_resident,
        &mut result,
    )
    .await
    {
        Ok(parked) => parked,
        Err(unverified_end) => return *unverified_end,
    };

    let usage_durable = matches!(&result.outcome, chat_turn_host::Outcome::Result(event) if event["usage"].is_object());
    let (phase, awaiting, text, unattended, failure) =
        finish(app, id, session, &turn_id, result.outcome).await;
    let finalized = !session
        .lock()
        .await
        .active
        .as_ref()
        .is_some_and(|active| active.id == turn_id);
    if finalized && !parked {
        turn_runtime::remove_guard(app, &turn_id).await;
        if let Some(guard) = prior_guard.as_deref().filter(|guard| *guard != turn_id) {
            turn_runtime::remove_guard(app, guard).await;
        }
    }
    if finalized && phase == "succeeded" && awaiting.is_none() {
        app.session_merge.invalidate(id);
        crate::app::session_git::auto_commit::spawn_after_turn(Arc::clone(app), id.to_owned());
    }
    let end = TurnEnd {
        id: launched.turn_id,
        attempt: launched.attempt_id,
        phase,
        awaiting,
        text,
        stopped: finalized && !parked,
        parked: finalized && parked,
        usage_durable: usage_durable && phase == "succeeded",
        unattended,
        failure,
    };
    if end.parked {
        if let Some(resident) = session.lock().await.resident_claude.as_mut() {
            resident.last_end = Some(end.clone());
        }
    }
    end
}

#[allow(clippy::too_many_arguments)]
async fn resolve_failover_provider<'a>(
    app: &Arc<App>,
    id: &str,
    session: &Arc<Mutex<Session>>,
    prompt: &'a str,
    base_provider_prompt: &Cow<'a, str>,
    provider_prompt: &mut Cow<'a, str>,
    active_record: &mut V,
    launched_record: &mut V,
    active_cli_canonical: &str,
    attempted_provider_ids: &[String],
    attempted_clis: &mut Vec<String>,
) -> Option<Option<provider::Provider>> {
    if provider::Provider::uses_cross_cli_smart_routing(active_record)
        && provider::Provider::has_custom_routing_rules_for(app, active_record)
    {
        if let Ok(Some(plan)) = provider::Provider::plan_smart_cross_cli_route(
            app,
            active_record,
            prompt,
            attempted_provider_ids,
            attempted_clis,
        )
        .await
        {
            if plan.cli != active_cli_canonical {
                if let Ok(Some(updated_record)) = apply_auto_cross_cli_switch_record(
                    app,
                    id,
                    &plan.cli,
                    plan.model.as_deref(),
                    plan.effort.as_deref(),
                )
                .await
                {
                    {
                        let mut state = session.lock().await;
                        lifecycle::refresh_live(&mut state, updated_record.clone(), None).await;
                    }
                    if let Some(handoff) = history::pending_checkpoint(&updated_record) {
                        if let Ok(checkpoint) =
                            multicc_core::cli_switch::render_handoff_prompt(Some(handoff))
                        {
                            *provider_prompt = Cow::Owned(format!(
                                "{}{}",
                                checkpoint.as_str_lossy(),
                                base_provider_prompt
                            ));
                        }
                    }
                    *active_record = updated_record.clone();
                    *launched_record = updated_record;
                    if let Ok(provider) =
                        provider::Provider::load_planned(app, active_record, &plan).await
                    {
                        return Some(provider);
                    }
                }
            } else if let Ok(provider) =
                provider::Provider::load_planned(app, active_record, &plan).await
            {
                return Some(provider);
            }
        }
    }
    match provider::Provider::load_with_attempted(
        app,
        active_record,
        Some(prompt),
        attempted_provider_ids,
    )
    .await
    {
        Ok(provider) => Some(provider),
        Err(_) => {
            if !attempted_clis.iter().any(|c| c == active_cli_canonical) {
                attempted_clis.push(active_cli_canonical.to_owned());
            }
            while let Some((target_cli, _target_pid, target_model)) =
                provider::next_cross_cli_candidate(
                    &app.data_root,
                    &app.home_dir,
                    active_record,
                    attempted_provider_ids,
                    attempted_clis,
                )
            {
                let Ok(Some(updated_record)) = apply_auto_cross_cli_switch_record(
                    app,
                    id,
                    &target_cli,
                    target_model.as_deref(),
                    None,
                )
                .await
                else {
                    attempted_clis.push(target_cli);
                    continue;
                };
                {
                    let mut state = session.lock().await;
                    lifecycle::refresh_live(&mut state, updated_record.clone(), None).await;
                }
                if let Some(handoff) = history::pending_checkpoint(&updated_record) {
                    if let Ok(checkpoint) =
                        multicc_core::cli_switch::render_handoff_prompt(Some(handoff))
                    {
                        *provider_prompt = Cow::Owned(format!(
                            "{}{}",
                            checkpoint.as_str_lossy(),
                            base_provider_prompt
                        ));
                    }
                }
                *active_record = updated_record.clone();
                *launched_record = updated_record;
                match provider::Provider::load_with_attempted(
                    app,
                    active_record,
                    Some(prompt),
                    attempted_provider_ids,
                )
                .await
                {
                    Ok(provider) => return Some(provider),
                    Err(_) => {
                        attempted_clis.push(target_cli);
                    }
                }
            }
            None
        }
    }
}

async fn build_failover_runner(
    app: &App,
    id: &str,
    session: &Arc<Mutex<Session>>,
    active_record: &V,
    role_prompt: Option<&str>,
    next_provider: Option<&provider::Provider>,
    next_relay: Option<&provider::CliRelay>,
) -> Option<(TurnRunner, Option<provider::Proxy>, Option<String>)> {
    if store::is_claude(active_record) {
        // Probe disk transcript before launching the failover Claude process:
        // attempt 1 may have already created `<native_id>.jsonl` before the
        // upstream API failed, so attempt 2 must use `--resume` if present.
        let probe_needed = {
            let state = session.lock().await;
            !state.native_started && !state.stored.native_id.is_empty()
        };
        if probe_needed {
            let native_id = session.lock().await.stored.native_id.clone();
            let exists = tokio::task::spawn_blocking(move || {
                multicc_core::missing_resume_recovery::has_native_transcript(&native_id)
            })
            .await
            .unwrap_or(false);
            if exists {
                session.lock().await.native_started = true;
            }
        }
        let (mut next_options, next_contract) = {
            let state = session.lock().await;
            let mut options = launch::launch_options(&state);
            if let Some(role) = role_prompt {
                options.launch.system_prompt_append = launch::compose_claude_system_prompt(
                    Some(role),
                    prompt_assembly::is_system_session(&state.stored.record),
                );
            }
            let contract = Some(launch::resident_contract(&options, next_provider));
            (options, contract)
        };
        let next_proxy = match (next_provider.cloned(), next_relay) {
            (Some(provider), Some(_)) => {
                provider.apply_claude_model(&mut next_options.launch);
                None
            }
            (Some(provider), None) => match provider.open(&mut next_options.launch, id).await {
                Ok(proxy) => Some(proxy),
                Err(_) => return None,
            },
            (None, _) => {
                let explicit_official =
                    optional_text(active_record, "provider").as_deref() == Some("claude-official");
                launch::apply_claude_settings_override(
                    &app.data_root,
                    id,
                    &mut next_options.launch,
                    explicit_official,
                );
                None
            }
        };
        Some((
            TurnRunner::Claude(Box::new(next_options)),
            next_proxy,
            next_contract,
        ))
    } else if store::is_codex(active_record) {
        let mut next_options = {
            let state = session.lock().await;
            let thread = &state.stored.native_id;
            codex::Launch {
                cwd: state.stored.cwd.clone(),
                home: app.home_dir.clone(),
                thread: (!thread.is_empty()).then(|| thread.clone()),
                model: optional_text(&state.stored.record, "model"),
                effort: optional_text(&state.stored.record, "effort"),
                proxy: None,
                artifact_env: Vec::new(),
            }
        };
        let next_proxy = match (next_provider.cloned(), next_relay) {
            (Some(provider), Some(_)) => {
                next_options.model = provider.model.clone();
                None
            }
            (Some(provider), None) => {
                let home = codex::managed_home(&app.home_dir, id).await.ok()?;
                if let Some(thread) = next_options.thread.clone() {
                    let home_dir = app.home_dir.clone();
                    let session_id = id.to_owned();
                    shell::blocking(move || {
                        multicc_core::cli_switch_route::ensure_turn_rollout(
                            &home_dir,
                            &session_id,
                            &thread,
                            true,
                        )
                    })
                    .await
                    .ok()?;
                }
                next_options.model = provider.model.clone();
                let subagent_model = provider.subagent.as_deref().map(|sub| sub.model.clone());
                let (proxy, endpoint, token) = provider.start_proxy(id).await.ok()?;
                next_options.proxy = Some(codex::Managed {
                    home,
                    endpoint,
                    token,
                    subagent_model,
                });
                Some(proxy)
            }
            (None, None) => {
                if let Some(thread) = next_options.thread.clone() {
                    let home_dir = app.home_dir.clone();
                    let session_id = id.to_owned();
                    shell::blocking(move || {
                        multicc_core::cli_switch_route::ensure_turn_rollout(
                            &home_dir,
                            &session_id,
                            &thread,
                            false,
                        )
                    })
                    .await
                    .ok()?;
                }
                None
            }
            (None, Some(_)) => None,
        };
        let home = app.home_dir.clone();
        let effort = next_options.effort.clone();
        let model = next_options.model.clone();
        let cli = "codex";
        if let Ok(resolved_effort) = shell::blocking(move || {
            Ok(launch::codex_effort(
                cli,
                &home,
                effort.as_deref(),
                model.as_deref(),
            ))
        })
        .await
        {
            next_options.effort = resolved_effort;
        }
        Some((TurnRunner::Codex(Box::new(next_options)), next_proxy, None))
    } else {
        let mut next_options = {
            let state = session.lock().await;
            let cli = multicc_core::cli_capability::name_of(&store::cli(&state.stored.record));
            let native_id =
                (!state.stored.native_id.is_empty()).then(|| state.stored.native_id.clone());
            let is_first_turn = !state.native_started || native_id.is_none();
            let role = role_prompt
                .map(ToOwned::to_owned)
                .or_else(|| optional_text(&state.stored.record, "rolePrompt"));
            let resolved_role = if prompt_assembly::uses_native_append_system_prompt(&cli) {
                prompt_assembly::assemble_channel_prompts(
                    &cli,
                    is_first_turn,
                    role.as_deref(),
                    prompt_assembly::is_system_session(&state.stored.record),
                )
                .system_prompt_append
            } else {
                role
            };
            let cli_account_id = state
                .stored
                .record
                .get("cliAccounts")
                .and_then(|accounts| optional_text(accounts, &cli));
            cli_runner::Launch {
                cli,
                cwd: state.stored.cwd.clone(),
                home: app.home_dir.clone(),
                data_root: app.data_root.clone(),
                native_id,
                is_first_turn,
                model: optional_text(&state.stored.record, "model"),
                effort: optional_text(&state.stored.record, "effort"),
                agent: optional_text(&state.stored.record, "agent"),
                role_prompt: resolved_role,
                cli_account_id,
                vendor_env: Vec::new(),
                redactions: Vec::new(),
                artifact_env: Vec::new(),
            }
        };
        if let Some(provider) = next_provider {
            if let Some(model) = provider.model.clone() {
                next_options.model = Some(model);
            }
            next_options.vendor_env = provider.vendor_env.clone();
            next_options.redactions = provider.vendor_redactions.clone();
        }
        Some((TurnRunner::Cli(Box::new(next_options)), None, None))
    }
}

#[allow(clippy::too_many_arguments)]
async fn park_or_verify_writer_stop(
    app: &Arc<App>,
    id: &str,
    session: &Arc<Mutex<Session>>,
    record: &V,
    turn_id: &str,
    attempt_id: &str,
    prior_guard: Option<&String>,
    scheduled: Option<(&shell::Writer, &shell::Delivery)>,
    parked_resident: &mut Option<ClaudeResident>,
    result: &mut chat_turn_host::RunResult,
) -> Result<bool, Box<TurnEnd>> {
    let mut parked = false;
    if let Some(mut resident) = parked_resident.take() {
        match turn_runtime::transition(
            app,
            id,
            record,
            json!({"action": "parkNativeWriter", "turnId": turn_id}),
        )
        .await
        {
            Ok(()) => {
                session.lock().await.resident_claude = Some(resident);
                parked = true;
            }
            Err(error) => {
                result.writer_stopped = resident.lane.close(false).await;
                result.outcome = chat_turn_host::Outcome::Failed(error);
            }
        }
    }
    if !parked {
        if let Err(error) =
            turn_runtime::stop_proof(app, id, record, turn_id, result.writer_stopped).await
        {
            let spawned_for_direct = scheduled.is_none();
            {
                let mut state = session.lock().await;
                if let Some(active) = state.active.as_mut().filter(|active| active.id == turn_id) {
                    active.unverified_stop = true;
                    active.unverified_recovery = Some(UnverifiedRecovery {
                        outcome: result.outcome.clone(),
                        prior_guard: prior_guard.cloned(),
                        attempt_id: attempt_id.to_owned(),
                        shell: scheduled
                            .map(|(writer, delivery)| (writer.clone(), delivery.clone())),
                    });
                }
            }
            turn_runtime::publish_unverified(app, id, &error);
            if spawned_for_direct {
                spawn_unverified_reconciler(
                    Arc::clone(app),
                    id.to_owned(),
                    Arc::clone(session),
                    turn_id.to_owned(),
                );
            }
            return Err(Box::new(TurnEnd {
                id: turn_id.to_owned(),
                attempt: attempt_id.to_owned(),
                phase: "failed",
                awaiting: None,
                text: String::new(),
                stopped: false,
                parked: false,
                usage_durable: false,
                unattended: None,
                failure: None,
            }));
        }
    }
    Ok(parked)
}

pub(super) async fn remember_codex_thread(
    app: &App,
    id: &str,
    session: &Mutex<Session>,
    turn_id: &str,
    thread: String,
) -> Result<(), String> {
    let mut state = session.lock().await;
    if !state.active.as_ref().is_some_and(|turn| turn.id == turn_id) {
        return Err("Codex thread arrived after its turn closed".into());
    }
    if state.stored.native_id != thread {
        let _records = app.native_chat.records.lock().await;
        let owner = app.session_records()?;
        let id = id.to_owned();
        let record = shell::blocking(move || {
            store::update_record(&owner, &id, |record| {
                quota_guard::set(record, "cliSessionId", V::from(thread));
            })
        })
        .await?;
        lifecycle::refresh_live(&mut state, record, None).await;
    }
    state.native_started = true;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compose_provider_prompt_applies_seed_and_subtask_hint_in_order() {
        let plain = compose_provider_prompt("", "hello", false);
        assert!(matches!(plain, Cow::Borrowed("hello")));

        let seeded = compose_provider_prompt("[CTX]\n", "hello", false);
        assert_eq!(seeded.as_ref(), "[CTX]\nhello");

        let with_hint = compose_provider_prompt("[CTX]\n", "hello", true);
        assert!(with_hint.starts_with("[CTX]\nhello"));
        assert!(with_hint.ends_with(multicc_core::message_composer::SUBTASK_HINT));
    }

    #[test]
    fn inspect_attempt_failure_distinguishes_success_cancel_and_error_precedence() {
        let ok_event = json!({"type": "result", "subtype": "success", "is_error": false});
        assert_eq!(
            inspect_attempt_failure(&chat_turn_host::Outcome::Result(ok_event.clone()), None),
            None
        );
        // An observed API error overrides an otherwise completed result event.
        let api_err = inspect_attempt_failure(
            &chat_turn_host::Outcome::Result(ok_event),
            Some("429 rate limited".into()),
        )
        .unwrap();
        assert_eq!(api_err.detail, "429 rate limited");
        assert_eq!(api_err.code.as_deref(), Some("success"));

        assert_eq!(
            inspect_attempt_failure(&chat_turn_host::Outcome::WaitingForUser, None),
            None
        );
        assert_eq!(
            inspect_attempt_failure(&chat_turn_host::Outcome::Cancelled, None),
            None
        );

        let err_event = json!({
            "type": "result",
            "subtype": "error_during_execution",
            "is_error": true,
            "errors": ["first", "second"],
        });
        let joined =
            inspect_attempt_failure(&chat_turn_host::Outcome::Result(err_event), None).unwrap();
        assert_eq!(joined.detail, "first\nsecond");
        assert_eq!(joined.explicit_errors.as_deref(), Some("first\nsecond"));
        assert_eq!(joined.code.as_deref(), Some("error_during_execution"));

        let failed = inspect_attempt_failure(
            &chat_turn_host::Outcome::Failed("spawn failed".into()),
            None,
        )
        .unwrap();
        assert_eq!(failed.detail, "spawn failed");
        assert_eq!(failed.explicit_errors.as_deref(), Some("spawn failed"));
        assert_eq!(failed.code, None);
    }

    #[test]
    fn build_switch_routing_metadata_carries_failover_fields_and_null_prev_when_empty() {
        let meta = json!({
            "evaluatorModel": "haiku",
            "tier": "high",
            "tierLabel": "High",
            "evalReason": "complex",
            "fallbackReason": null,
            "latencyMs": 42,
            "reasonSummary": "AI 直选 · High",
            "trace": { "version": 1, "response": { "decisionMode": "ai_direct" } },
        });
        let built = build_switch_routing_metadata(Some(&meta), "rate_limit", "Primary");
        assert_eq!(built["source"], "smart_switch");
        assert_eq!(built["evaluatorSource"], "failover");
        assert_eq!(built["evaluatorModel"], "haiku");
        assert_eq!(built["tier"], "high");
        assert_eq!(built["reasonCode"], "rate_limit");
        assert_eq!(built["prevProviderName"], "Primary");
        assert_eq!(built["latencyMs"], 42);
        assert_eq!(built["cacheLocked"], false);
        assert_eq!(built["reasonSummary"], "AI 直选 · High");
        assert_eq!(built["trace"]["version"], 1);

        let empty_prev = build_switch_routing_metadata(None, "provider_failover", "");
        assert_eq!(empty_prev["prevProviderName"], Value::Null);
        assert_eq!(empty_prev["evaluatorModel"], Value::Null);
    }

    #[test]
    fn next_attempt_prompt_uuid_uses_initial_once_then_allocates_fresh_uuids() {
        let mut initial = Some("initial-attempt-uuid".to_owned());
        let first = next_attempt_prompt_uuid(&mut initial).unwrap();
        let second = next_attempt_prompt_uuid(&mut initial).unwrap();
        let third = next_attempt_prompt_uuid(&mut initial).unwrap();
        assert_eq!(first, "initial-attempt-uuid");
        assert!(initial.is_none());
        assert!(!second.is_empty());
        assert!(!third.is_empty());
        assert_ne!(second, first);
        assert_ne!(third, first);
        assert_ne!(third, second);
    }
}
