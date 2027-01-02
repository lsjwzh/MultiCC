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
    codex, finish, frames, history, launch, lifecycle, move_session_to_agy_account, observe,
    optional_text, prompt_assembly, property, provider, question, save_row, shell,
    spawn_unverified_reconciler, store, turn_finalization::classify_replay_fence, turn_runtime,
    usage, value, ClaudeResident, RunningTurn, Session, TurnEnd, TurnRunner, UnverifiedRecovery,
};

const MAX_MID_TURN_CONTINUATION_HOPS: u32 = 3;

struct MidTurnContinuationContext<'a> {
    prev_provider_name: &'a str,
    fault_label: &'a str,
    original_prompt: &'a str,
    partial_content: String,
    executed_tools: Vec<Value>,
}

fn tail_excerpt(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    let count = trimmed.chars().count();
    if count <= max_chars {
        return trimmed.to_owned();
    }
    let skip = count.saturating_sub(max_chars);
    let tail: String = trimmed.chars().skip(skip).collect();
    format!("…{}", tail.trim_start())
}

fn head_excerpt(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    let count = trimmed.chars().count();
    if count <= max_chars {
        return trimmed.to_owned();
    }
    let head: String = trimmed.chars().take(max_chars).collect();
    format!("{}…", head.trim_end())
}

fn summarize_executed_tools(tools: &[Value]) -> String {
    if tools.is_empty() {
        return String::new();
    }
    let mut order: Vec<String> = Vec::new();
    let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for tool in tools {
        let name = tool["name"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("tool");
        if let Some(entry) = counts.get_mut(name) {
            *entry += 1;
        } else {
            order.push(name.to_owned());
            counts.insert(name.to_owned(), 1);
        }
    }
    order
        .into_iter()
        .take(16)
        .map(|name| match counts.get(&name).copied().unwrap_or(1) {
            1 => name,
            n => format!("{name}×{n}"),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn build_mid_turn_continuation_prompt(
    same_cli: bool,
    ctx: &MidTurnContinuationContext<'_>,
) -> String {
    let tools_summary = summarize_executed_tools(&ctx.executed_tools);
    if same_cli {
        let mut out = format!(
            "[系统自动切线续接] 上一条线路（{}）在执行本轮中途因上游故障（{}）中断，已自动切换至新线路继续执行。\n\
             当前会话上下文已包含本轮此前完成的输出与工具执行结果，请勿重复已完成的副作用操作，直接核对进度并从中断处继续完成用户的原始任务。",
            if ctx.prev_provider_name.is_empty() {
                "原线路"
            } else {
                ctx.prev_provider_name
            },
            ctx.fault_label,
        );
        if !tools_summary.is_empty() {
            out.push_str(&format!("\n中断前已调用工具：{tools_summary}"));
        }
        let tail = tail_excerpt(&ctx.partial_content, 400);
        if !tail.is_empty() {
            out.push_str(&format!("\n中断前最后输出摘录：\n{tail}"));
        }
        return out;
    }

    let mut out = format!(
        "[系统自动跨线路切线续接] 上一条线路（{}）在执行本轮中途因上游故障（{}）中断，已自动切换至当前线路接力完成。\n\
         用户本轮原始需求：{}\n",
        if ctx.prev_provider_name.is_empty() {
            "原线路"
        } else {
            ctx.prev_provider_name
        },
        ctx.fault_label,
        head_excerpt(ctx.original_prompt, 800),
    );
    if !tools_summary.is_empty() {
        out.push_str(&format!("中断前已执行的工具调用：{tools_summary}\n"));
    }
    let tail = tail_excerpt(&ctx.partial_content, 1500);
    if !tail.is_empty() {
        out.push_str(&format!("中断前已输出进展摘录：\n{tail}\n"));
    }
    out.push_str(
        "请勿重复已完成的副作用操作（如已下载文件、已写入改动、已启动的后台任务等），先快速核对当前工作区状态，然后直接从中断处继续完成剩余任务。",
    );
    out
}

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
            active.router_lease.as_ref().map(|lease| {
                let mut context = lease.local_config();
                context.approved_question_id = launched.approved_question_id;
                context
            })
        };
        let mut active_record = launched.record.clone();
        let writer_started_once = Arc::new(AtomicBool::new(false));
        let mut attempted_provider_ids: Vec<String> = Vec::new();
        let mut attempted_clis: Vec<String> = Vec::new();
        let mut attempt_no: u32 = 1;
        let mut mid_turn_continuation_hops: u32 = 0;
        let mut retried_session_resume = false;
        let mut retried_missing_native_session = false;
        let mut retried_same_provider_network = false;
        let mut current_runner = launched.runner;
        let mut current_relay = launched.relay;
        let mut current_provider = launched.provider.take();
        let mut current_proxy = launched.provider_proxy.take();
        let mut current_contract = launched.claude_contract.clone();
        let mut current_cancelled = launched.cancelled;
        let mut initial_prompt_uuid = Some(launched.prompt_uuid.clone());
        let proxy_switch_seq = Arc::new(std::sync::atomic::AtomicU32::new(0));

        loop {
            let attempt_prompt_uuid = next_attempt_prompt_uuid(&mut initial_prompt_uuid)?;
            let attempt_id = launched.attempt_id.clone();
            let is_claude_runner = matches!(&current_runner, TurnRunner::Claude(_));
            let was_claude_fresh =
                matches!(&current_runner, TurnRunner::Claude(opts) if !opts.launch.resume);
            let resumed_native_cli = match &current_runner {
                TurnRunner::Claude(opts)
                    if opts.launch.resume && !opts.launch.session_id.trim().is_empty() =>
                {
                    Some("claude".to_owned())
                }
                TurnRunner::Codex(opts)
                    if opts.thread.as_deref().is_some_and(|s| !s.trim().is_empty()) =>
                {
                    Some("codex".to_owned())
                }
                TurnRunner::Cli(opts)
                    if !opts.is_first_turn
                        && opts
                            .native_id
                            .as_deref()
                            .is_some_and(|s| !s.trim().is_empty()) =>
                {
                    Some(multicc_core::cli_capability::name_of(&opts.cli))
                }
                _ => None,
            };
            let proxy_fault_flag = current_proxy
                .as_ref()
                .map(provider::Proxy::fault_recorded_flag);
            let proxy_switch_outcome: Arc<tokio::sync::Mutex<Option<provider::ProxySwitchOutcome>>> =
                Arc::new(tokio::sync::Mutex::new(None));
            if max_failover_attempts > 1 {
                if let Some(proxy) = current_proxy.as_ref() {
                    proxy
                        .set_failover_context(Some(provider::ProxyFailoverContext {
                            app: Arc::clone(app),
                            session_id: id.to_owned(),
                            turn_id: turn_id.clone(),
                            record: active_record.clone(),
                            prompt: prompt.to_owned(),
                            session: Arc::clone(session),
                            switch_outcome: Arc::clone(&proxy_switch_outcome),
                            switch_seq: Arc::clone(&proxy_switch_seq),
                        }))
                        .await;
                }
            }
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

            // If the loopback proxy hot-switched mid-turn onto a healthy line,
            // sync every failed hop and the new active provider back into the
            // outer turn state so health accounting, egress checks, and any
            // subsequent failover operate on the real post-switch line rather
            // than the stale initial provider. Also recycle the parked resident
            // Claude process so the next turn spawns with the new contract.
            if let Some(switched) = proxy_switch_outcome.lock().await.take() {
                for failed_id in switched.attempted_provider_ids {
                    if !failed_id.is_empty()
                        && !attempted_provider_ids.iter().any(|p| p == &failed_id)
                    {
                        attempted_provider_ids.push(failed_id);
                    }
                }
                current_provider = Some(switched.active_provider);
                if let Some(mut resident) = parked_resident.take() {
                    attempt_result.writer_stopped = resident.lane.close(false).await;
                }
            }

            // Inspect whether this failed attempt can safely recover in-turn.
            if parked_resident.is_some() || !attempt_result.writer_stopped {
                if matches!(attempt_result.outcome, chat_turn_host::Outcome::Result(_)) {
                    if let Some(provider) = current_provider.as_ref() {
                        let ok_egress = provider.egress_target(Some(app)).await.egress_key;
                        multicc_core::route_health::record_success_with_egress(
                            Some(&app.data_root),
                            &multicc_core::cli_capability::name_of(&store::text(&active_record, "cli")),
                            &provider.id,
                            provider.model.as_deref(),
                            Some(ok_egress.as_str()),
                            auth_runtime::now_ms(),
                        );
                    }
                }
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
                if matches!(attempt_result.outcome, chat_turn_host::Outcome::Result(_)) {
                    if let Some(provider) = current_provider.as_ref() {
                        let ok_egress = provider.egress_target(Some(app)).await.egress_key;
                        multicc_core::route_health::record_success_with_egress(
                            Some(&app.data_root),
                            &multicc_core::cli_capability::name_of(&store::text(&active_record, "cli")),
                            &provider.id,
                            provider.model.as_deref(),
                            Some(ok_egress.as_str()),
                            auth_runtime::now_ms(),
                        );
                    }
                }
                break Ok(attempt_result);
            };

            let (
                fence,
                cancelled_by_user,
                active_cli,
                active_provider_id,
                active_provider_name,
                active_model,
                prev_smart_tier,
                elapsed_ms,
                discarded_echo,
                partial_snapshot,
                tools_snapshot,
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
                let partial_snapshot = if fence != "none" {
                    format!("{}{}", active.content, active.delta)
                } else {
                    String::new()
                };
                let tools_snapshot = if fence != "none" {
                    active.tools.clone()
                } else {
                    Vec::new()
                };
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
                    active.route.smart_tier.clone(),
                    active.start.elapsed().as_millis() as f64,
                    discarded_echo,
                    partial_snapshot,
                    tools_snapshot,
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
            let now = auth_runtime::now_ms();
            if let Some(endpoint) = current_provider
                .as_ref()
                .and_then(|provider| provider.local_endpoint())
            {
                if let Some(diag) = endpoint
                    .diagnose_failure(app, &active_provider_id, &failure.detail, now)
                    .await
                {
                    failure.detail = diag.detail.clone();
                    if diag.code.is_some() {
                        failure.code = diag.code.clone();
                    }
                    match &mut attempt_result.outcome {
                        chat_turn_host::Outcome::Failed(err) => {
                            *err = diag.detail.clone();
                        }
                        chat_turn_host::Outcome::Result(event) => {
                            event["errors"] = json!([diag.detail]);
                            if let Some(code) = diag.code.as_deref() {
                                event["subtype"] = json!(code);
                            }
                        }
                        _ => {}
                    }
                    {
                        let mut state = session.lock().await;
                        if let Some(active) = state.active.as_mut().filter(|a| a.id == turn_id) {
                            active.error = Some(diag.detail.clone());
                        }
                    }
                    if let Some(dto) = diag.quota_dto {
                        if !active_provider_id.is_empty() {
                            if let Some(bar) = crate::app::provider_balance::record_web2api_quota(
                                app,
                                &active_provider_id,
                                dto.clone(),
                            )
                            .await
                            {
                                let limit_evt = V::object(vec![
                                    ("type", V::from("rate_limit_event")),
                                    ("sessionId", V::from(id)),
                                    ("rate_limit_info", js::from_serde(&dto)),
                                    ("bar", js::from_serde(&bar)),
                                ]);
                                host.publish(id, limit_evt, true);
                            }
                        }
                    }
                }
            }
            let safe_msg = api_contract::sanitize(
                &V::from(failure.detail.as_str()),
                &JsString::from("chat_provider_error"),
            );
            let decision = frames::classify_provider_error(
                &active_cli,
                &V::String(safe_msg),
                failure.code.as_deref(),
                fence,
                elapsed_ms,
                now,
            );
            let decision_cat = decision
                .get("error")
                .and_then(|e| optional_text(e, "category"));
            let decision_http_status = decision
                .get("error")
                .and_then(|e| e.get("httpStatus"))
                .and_then(|v| match v {
                    V::Number(n) if n.is_finite() && *n > 0.0 => Some(*n as u16),
                    _ => None,
                });
            let current_egress_target = match current_provider.as_ref() {
                Some(provider) => provider.egress_target(Some(app)).await,
                None => super::network_guard::EgressTarget {
                    upstream_url: None,
                    proxy_url: None,
                    egress_key: "direct".to_string(),
                },
            };
            let mut fault_report = multicc_core::route_health::FaultReport {
                cli: active_cli_canonical.clone(),
                provider_id: active_provider_id.clone(),
                provider_name: (!active_provider_name.is_empty())
                    .then_some(active_provider_name.clone()),
                model: active_model.clone(),
                http_status: decision_http_status,
                category: decision_cat,
                code: failure.code.clone(),
                message: (!failure.detail.is_empty()).then_some(failure.detail.clone()),
                egress_key: Some(current_egress_target.egress_key.clone()),
                ..Default::default()
            };
            let mut network_diag = super::network_guard::diagnose_network_failure(
                Some(&app.data_root),
                &fault_report,
                &current_egress_target,
                now,
            )
            .await;
            if network_diag.is_network_fault {
                fault_report.network_scope = Some(network_diag.scope.as_str().to_string());
            }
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
            let is_missing_native_session = resumed_native_cli.as_deref().is_some_and(|cli| {
                multicc_core::api_error_policy::is_missing_native_session(cli, &failure.detail)
            });
            let prev_provider_name = active_provider_name.clone();
            if !proxy_fault_flag
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::Acquire))
                && !active_provider_id.is_empty()
                && !multicc_core::api_error_policy::is_session_id_in_use(&failure.detail)
                && !is_missing_native_session
            {
                let analysis = multicc_core::route_health::record_failure(
                    Some(&app.data_root),
                    &fault_report,
                    now,
                );
                if analysis.correlated_egress_fault && network_diag.is_network_fault {
                    network_diag.require_different_egress = true;
                    if network_diag.scope != multicc_core::route_health::NetworkFaultScope::LocalOffline
                        && network_diag.scope != multicc_core::route_health::NetworkFaultScope::ProxyDown
                    {
                        network_diag.scope =
                            multicc_core::route_health::NetworkFaultScope::EgressDegraded;
                    }
                    if network_diag.user_hint.is_none() {
                        network_diag.user_hint = Some(format!(
                            "检测到同一出站网络（{}）下多条线路连续网络失败，已暂停同出口切换并回滚误罚。",
                            current_egress_target.egress_key
                        ));
                    }
                }
            }
            let safety = multicc_core::auto_provider_policy::failover_safety_of(&json!({
                "decision": js::to_serde(&decision),
                "networkScope": network_diag.policy_scope_hint(),
                "attempt": {
                    "replayFence": fence,
                    "visibleOutputObserved": fence == "visible_output",
                    "toolIntentObserved": fence == "tool_intent",
                    "sideEffectObserved": fence == "tool_intent",
                }
            }));
            let is_mid_turn_continuation = fence != "none";
            if !is_mid_turn_continuation {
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
                            options.launch.system_prompt_append =
                                launch::compose_claude_system_prompt(
                                    Some(role),
                                    prompt_assembly::is_system_session(&state.stored.record),
                                );
                        }
                        let next_contract = Some(launch::resident_contract(
                            &app.data_root,
                            &options,
                            current_provider.as_ref(),
                        ));
                        let next_relay = current_provider
                            .as_ref()
                            .and_then(|p| p.cli_relay(app.public_port()));
                        let (tx, rx) = oneshot::channel();
                        if let Some(active) = state.active.as_mut().filter(|a| a.id == turn_id) {
                            if active.cancel_source.is_some() || active.cancel.is_none() {
                                break Ok(chat_turn_host::RunResult {
                                    outcome: chat_turn_host::Outcome::Cancelled,
                                    writer_stopped: true,
                                });
                            }
                            active.error = None;
                            active.observed_roles = usage::ObservedRoles::default();
                            active.cancel = Some(tx);
                        } else {
                            break Ok(chat_turn_host::RunResult {
                                outcome: chat_turn_host::Outcome::Cancelled,
                                writer_stopped: true,
                            });
                        }
                        current_cancelled = rx;
                        (options, next_relay, next_contract)
                    };
                    let next_proxy = match (current_provider.clone(), &next_relay) {
                        (Some(provider), Some(_)) => {
                            provider.apply_claude_model(&mut next_options.launch);
                            None
                        }
                        (Some(provider), None) => {
                            match provider.open(&mut next_options.launch, id).await {
                                Ok(proxy) => Some(proxy),
                                Err(_) => break Ok(attempt_result),
                            }
                        }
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

                // Recovery A2: Any CLI resumed a native session/conversation/thread ID
                // that no longer exists on disk, on the active account, or on the remote
                // host (e.g. Claude `No conversation found with session ID`, Codex
                // `no rollout found for thread id`, Antigravity `conversation ... not found`,
                // or other vendor CLIs). Rotate/clear the stale native ID, build a bounded
                // checkpoint from MultiCC's chat history, and retry once as a fresh native
                // session without penalizing route health.
                if is_missing_native_session && !retried_missing_native_session {
                    if let Some(missing_cli) = resumed_native_cli.clone() {
                        retried_missing_native_session = true;
                        if let Ok(updated_record) =
                            clear_stale_native_session_record(app, id, &missing_cli).await
                        {
                            let (history_path, role, is_system_session, next_rx) = {
                                let mut state = session.lock().await;
                                if let Some(mut resident) = state.resident_claude.take() {
                                    let _ = resident.lane.close(false).await;
                                }
                                lifecycle::refresh_live(&mut state, updated_record.clone(), None)
                                    .await;
                                state.native_started = false;
                                let role = launched
                                    .role_prompt
                                    .clone()
                                    .or_else(|| optional_text(&state.stored.record, "rolePrompt"));
                                let is_system_session =
                                    prompt_assembly::is_system_session(&state.stored.record);
                                let (tx, rx) = oneshot::channel();
                                if let Some(active) =
                                    state.active.as_mut().filter(|a| a.id == turn_id)
                                {
                                    if active.cancel_source.is_some() || active.cancel.is_none() {
                                        break Ok(chat_turn_host::RunResult {
                                            outcome: chat_turn_host::Outcome::Cancelled,
                                            writer_stopped: true,
                                        });
                                    }
                                    active.error = None;
                                    active.observed_roles = usage::ObservedRoles::default();
                                    active.cancel = Some(tx);
                                } else {
                                    break Ok(chat_turn_host::RunResult {
                                        outcome: chat_turn_host::Outcome::Cancelled,
                                        writer_stopped: true,
                                    });
                                }
                                (state.stored.history_path.clone(), role, is_system_session, rx)
                            };
                            active_record = updated_record.clone();
                            launched.record = updated_record.clone();
                            let retry_relay = current_provider
                                .as_ref()
                                .and_then(|p| p.cli_relay(app.public_port()));
                            if let Some((next_runner, next_proxy, next_contract)) =
                                build_failover_runner(
                                    app,
                                    id,
                                    session,
                                    &active_record,
                                    launched.role_prompt.as_deref(),
                                    current_provider.as_ref(),
                                    retry_relay.as_ref(),
                                )
                                .await
                            {
                                let channel = prompt_assembly::assemble_channel_prompts(
                                    &missing_cli,
                                    true,
                                    role.as_deref(),
                                    is_system_session,
                                );
                                let checkpoint_prefix =
                                    if has_multicc_handoff_prefix(&provider_prompt) {
                                        String::new()
                                    } else {
                                        build_native_recovery_checkpoint_prefix(
                                            missing_cli.clone(),
                                            history_path,
                                            updated_record,
                                            turn_id.clone(),
                                        )
                                        .await
                                    };
                                provider_prompt = Cow::Owned(compose_native_recovery_prompt(
                                    &channel.first_turn_prefix,
                                    &checkpoint_prefix,
                                    &provider_prompt,
                                ));
                                eprintln!(
                                    "[multicc-gateway] native_session_missing_recovered (cli={missing_cli} session={id} turn={turn_id})"
                                );
                                let warning_msg = if missing_cli == "agy" {
                                    "Antigravity 原生会话记录在当前账号或远端主机上不存在，已自动新建上下文并重试本条消息。".to_owned()
                                } else {
                                    format!(
                                        "{} 原生会话记录不存在或已失效，已自动新建上下文并重试本条消息。",
                                        store::display_name(&missing_cli)
                                    )
                                };
                                host.publish(
                                    id,
                                    value(json!({
                                        "type": "system",
                                        "subtype": "warning",
                                        "message": warning_msg,
                                    })),
                                    false,
                                );
                                current_cancelled = next_rx;
                                current_runner = next_runner;
                                current_relay = retry_relay;
                                current_proxy = next_proxy;
                                current_contract = next_contract;
                                continue;
                            }
                        }
                    }
                }
            } else if is_missing_native_session {
                // Even if partial output prevented safe in-turn replay, clear/rotate
                // the dead native session ID so the next user message starts cleanly
                // instead of hitting the missing-session error forever.
                if let Some(missing_cli) = resumed_native_cli.as_deref() {
                    if let Ok(updated_record) =
                        clear_stale_native_session_record(app, id, missing_cli).await
                    {
                        let mut state = session.lock().await;
                        if let Some(mut resident) = state.resident_claude.take() {
                            let _ = resident.lane.close(false).await;
                        }
                        lifecycle::refresh_live(&mut state, updated_record.clone(), None).await;
                        state.native_started = false;
                        active_record = updated_record.clone();
                        launched.record = updated_record;
                    }
                }
            }

            // Recovery A3: 首字前网络/超时瞬断且预检确认当前出口已恢复连通 ->
            // 先在原线路做 1 次短退避重试（1.5s），尽量保住 Prompt Cache 与会话连贯性，
            // 避免因短暂 Wi-Fi 漫游/代理规则重载就盲目切换 Provider。
            if !is_mid_turn_continuation
                && network_diag.is_network_fault
                && network_diag.should_retry_same_provider
                && !network_diag.block_failover
                && !network_diag.require_different_egress
                && !retried_same_provider_network
                && attempt_no == 1
                && safety["ok"] == true
            {
                retried_same_provider_network = true;
                let (tx, mut rx) = oneshot::channel();
                let still_active = {
                    let mut state = session.lock().await;
                    if let Some(active) = state.active.as_mut().filter(|a| a.id == turn_id) {
                        if active.cancel_source.is_some() || active.cancel.is_none() {
                            false
                        } else {
                            active.error = None;
                            active.observed_roles = usage::ObservedRoles::default();
                            active.cancel = Some(tx);
                            true
                        }
                    } else {
                        false
                    }
                };
                if !still_active {
                    break Ok(chat_turn_host::RunResult {
                        outcome: chat_turn_host::Outcome::Cancelled,
                        writer_stopped: true,
                    });
                }
                tokio::select! {
                    _ = &mut rx => {
                        break Ok(chat_turn_host::RunResult {
                            outcome: chat_turn_host::Outcome::Cancelled,
                            writer_stopped: true,
                        });
                    }
                    _ = tokio::time::sleep(std::time::Duration::from_millis(1_500)) => {}
                }
                let retry_relay = current_provider
                    .as_ref()
                    .and_then(|p| p.cli_relay(app.public_port()));
                if let Some((retry_runner, retry_proxy, retry_contract)) = build_failover_runner(
                    app,
                    id,
                    session,
                    &active_record,
                    launched.role_prompt.as_deref(),
                    current_provider.as_ref(),
                    retry_relay.as_ref(),
                )
                .await
                {
                    current_cancelled = rx;
                    current_runner = retry_runner;
                    current_relay = retry_relay;
                    current_proxy = retry_proxy;
                    current_contract = retry_contract;
                    continue;
                }
                // 若重建 runner 失败，退出循环避免悬挂未使用的 receiver。
                break Ok(attempt_result);
            }

            // Recovery B: In-turn provider failover.
            // - When `fence == "none"`, replay the original prompt on the next line.
            // - When `fence != "none"` (partial output or tool side effects already
            //   occurred), never replay the original prompt; instead perform a bounded
            //   mid-turn continuation handoff on clear provider/upstream faults (429,
            //   quota, auth, transient upstream, model unsupported) so the turn
            //   finishes seamlessly on another healthy line (same-CLI or cross-CLI).
            let effective_safety = if is_mid_turn_continuation {
                if max_failover_attempts <= 1
                    || attempt_no >= max_failover_attempts
                    || mid_turn_continuation_hops >= MAX_MID_TURN_CONTINUATION_HOPS
                {
                    break Ok(attempt_result);
                }
                // 中途断流时，若原出口本身正常且无法证明是单上游故障（transport_transient），
                // 不应盲目跨线路做上下文续写，交由用户确认或重试。
                let cont_net_scope = if network_diag.is_network_fault
                    && !network_diag.block_failover
                    && !network_diag.require_different_egress
                    && network_diag.scope
                        == multicc_core::route_health::NetworkFaultScope::TransportTransient
                {
                    Some("unverified_network")
                } else {
                    network_diag.policy_scope_hint()
                };
                let cont_safety =
                    multicc_core::auto_provider_policy::mid_turn_continuation_safety_of(&json!({
                        "decision": js::to_serde(&decision),
                        "networkScope": cont_net_scope,
                    }));
                if cont_safety["ok"] != true {
                    if let Some(hint) = network_diag.user_hint.as_deref() {
                        host.publish(
                            id,
                            value(json!({
                                "type": "system",
                                "subtype": "warning",
                                "message": hint,
                            })),
                            false,
                        );
                    }
                    break Ok(attempt_result);
                }
                cont_safety
            } else {
                if attempt_no >= max_failover_attempts || safety["ok"] != true {
                    if safety["ok"] != true {
                        if let Some(hint) = network_diag.user_hint.as_deref() {
                            host.publish(
                                id,
                                value(json!({
                                    "type": "system",
                                    "subtype": "warning",
                                    "message": hint,
                                })),
                                false,
                            );
                        }
                    }
                    break Ok(attempt_result);
                }
                safety
            };
            let switch_reason_code = effective_safety["reason"]
                .as_str()
                .unwrap_or("provider_failover");
            let fault_label = decision
                .get("error")
                .and_then(|e| optional_text(e, "category"))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| switch_reason_code.to_owned());
            let mid_turn_ctx = is_mid_turn_continuation.then(|| MidTurnContinuationContext {
                prev_provider_name: &prev_provider_name,
                fault_label: &fault_label,
                original_prompt: prompt,
                partial_content: partial_snapshot,
                executed_tools: tools_snapshot,
            });
            if !active_provider_id.is_empty()
                && !attempted_provider_ids.iter().any(|p| p == &active_provider_id)
            {
                attempted_provider_ids.push(active_provider_id);
            }
            let require_different_egress = network_diag.require_different_egress
                || effective_safety["requireDifferentEgress"] == true;
            let mut prepared_next: Option<Option<provider::Provider>> = None;
            let mut skipped_by_network_guard = false;
            for _ in 0..6 {
                // Phase 1 (read-only): resolve and load the next candidate
                // without mutating session CLI, disk state, or prompt.
                let Some(prepared) = prepare_failover_candidate(
                    app,
                    &active_record,
                    prompt,
                    &active_cli_canonical,
                    &attempted_provider_ids,
                    &mut attempted_clis,
                    prev_smart_tier.as_deref(),
                )
                .await
                else {
                    break;
                };
                if network_diag.is_network_fault {
                    if let Some(cand) = prepared.provider.as_ref() {
                        let cand_target = cand.egress_target(Some(app)).await;
                        let viable = super::network_guard::candidate_viable_for_network_failover(
                            Some(&app.data_root),
                            &current_egress_target.egress_key,
                            &cand_target,
                            true,
                            require_different_egress,
                            auth_runtime::now_ms(),
                        )
                        .await;
                        if !viable {
                            skipped_by_network_guard = true;
                            if !cand.id.is_empty()
                                && !attempted_provider_ids.iter().any(|p| p == &cand.id)
                            {
                                attempted_provider_ids.push(cand.id.clone());
                            }
                            continue;
                        }
                    }
                }
                // Phase 2 (commit): only after the candidate passed validation,
                // persist any cross-CLI switch and update prompt/live session
                // state. A failed commit leaves state untouched; exclude that
                // lane and keep probing the remaining pool.
                let switch_target = prepared
                    .cross_cli_switch
                    .as_ref()
                    .map(|sw| sw.target_cli.clone());
                match commit_prepared_failover(
                    app,
                    id,
                    session,
                    prepared,
                    &base_provider_prompt,
                    &mut provider_prompt,
                    &mut active_record,
                    &mut launched.record,
                    turn_id_ref,
                    mid_turn_ctx.as_ref(),
                )
                .await
                {
                    Some(committed) => {
                        prepared_next = Some(committed);
                        break;
                    }
                    None => {
                        if let Some(cli) = switch_target {
                            if !attempted_clis.iter().any(|c| c == &cli) {
                                attempted_clis.push(cli);
                            }
                        }
                        continue;
                    }
                }
            }
            let Some(next_provider) = prepared_next else {
                if skipped_by_network_guard || network_diag.require_different_egress {
                    let msg = network_diag.user_hint.unwrap_or_else(|| {
                        "检测到当前出站网络或备选线路均不可达，已停止自动切线以避免无效切换。"
                            .to_string()
                    });
                    host.publish(
                        id,
                        value(json!({
                            "type": "system",
                            "subtype": "warning",
                            "message": msg,
                        })),
                        false,
                    );
                }
                break Ok(attempt_result);
            };
            retried_same_provider_network = false;

            let next_attempt_no = attempt_no + 1;
            let mut next_route = match host.route_attempt(
                turn_id_ref,
                next_attempt_no,
                &active_record,
                next_provider.as_ref(),
            ) {
                Ok(route) => route,
                Err(_) => break Ok(attempt_result),
            };
            if next_route.smart_tier.is_none() {
                next_route.smart_tier = prev_smart_tier;
            }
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
            if is_mid_turn_continuation {
                mid_turn_continuation_hops += 1;
            }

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
                let active_task_id =
                    if let Some(active) = state.active.as_mut().filter(|a| a.id == turn_id) {
                        if active.cancel_source.is_some() || active.cancel.is_none() {
                            break Ok(chat_turn_host::RunResult {
                                outcome: chat_turn_host::Outcome::Cancelled,
                                writer_stopped: true,
                            });
                        }
                        if is_mid_turn_continuation {
                            if !active.delta.is_empty() {
                                let delta = std::mem::take(&mut active.delta);
                                super::turn_finalization::append_text(&mut active.content, &delta);
                            }
                            if !active.content.is_empty() && !active.content.ends_with('\n') {
                                super::turn_finalization::append_text(&mut active.content, "\n\n");
                            }
                        }
                        active.route = next_route;
                        active.error = None;
                        active.observed_roles = usage::ObservedRoles::default();
                        active.cancel = Some(tx);
                        let task_id = active.task.clone();
                        host.publish(id, active.attribute(switched), false);
                        task_id
                    } else {
                        break Ok(chat_turn_host::RunResult {
                            outcome: chat_turn_host::Outcome::Cancelled,
                            writer_stopped: true,
                        });
                    };
                if let Some((payload, content)) = switch_auto_route {
                    let note_client_msg_id = format!("auto-route-{turn_id}-{next_attempt_no}");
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
                            let _ =
                                crate::app::air_routes::native::refresh_after_write(&app_refresh)
                                    .await;
                        });
                    }
                    if let Some(active) = state.active.as_ref().filter(|a| a.id == turn_id) {
                        host.publish(id, active.attribute(auto_route_frame), false);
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
    let recovery_outcome = result.outcome.clone();
    let (phase, awaiting, text, unattended, failure) =
        finish(app, id, session, &turn_id, result.outcome).await;
    let finalized = !session
        .lock()
        .await
        .active
        .as_ref()
        .is_some_and(|active| active.id == turn_id);
    if !finalized {
        let needs_direct_reconciler = {
            let mut state = session.lock().await;
            if let Some(active) = state.active.as_mut().filter(|active| active.id == turn_id) {
                active.unverified_stop = true;
                if active.unverified_recovery.is_none() {
                    active.unverified_recovery = Some(UnverifiedRecovery {
                        outcome: recovery_outcome,
                        prior_guard: prior_guard.clone(),
                        attempt_id: launched.attempt_id.clone(),
                        shell: scheduled
                            .map(|(writer, delivery)| (writer.clone(), delivery.clone())),
                    });
                }
                scheduled.is_none()
            } else {
                false
            }
        };
        if needs_direct_reconciler {
            spawn_unverified_reconciler(
                Arc::clone(app),
                id.to_owned(),
                Arc::clone(session),
                turn_id.clone(),
            );
        }
    }
    if finalized && !parked {
        turn_runtime::remove_guard(app, &turn_id).await;
        if let Some(guard) = prior_guard.as_deref().filter(|guard| *guard != turn_id) {
            turn_runtime::remove_guard(app, guard).await;
        }
    }
    if finalized {
        app.session_merge.invalidate(id);
        if phase == "succeeded" && awaiting.is_none() {
            crate::app::session_git::auto_commit::spawn_after_turn(Arc::clone(app), id.to_owned());
        }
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

fn clear_native_session_fields_for_cli(
    record: &mut V,
    cli: &str,
    replacement_session_id: Option<&str>,
) {
    let next_id = replacement_session_id
        .filter(|id| !id.trim().is_empty())
        .map(V::from)
        .unwrap_or(V::Null);
    quota_guard::set(record, "cliSessionId", next_id);
    quota_guard::set(record, "_streamSessionId", V::Null);
    quota_guard::set(record, "nativePromptLedger", V::Null);
    let canonical = multicc_core::cli_capability::name_of(cli);
    let mut states = property(record, "cliStates");
    if matches!(states, V::Object(_)) {
        let mut updated_any = false;
        let keys: Vec<String> = match &states {
            V::Object(entries) => entries
                .iter()
                .map(|(k, _)| k.to_string_lossy())
                .filter(|k| multicc_core::cli_capability::name_of(k) == canonical)
                .collect(),
            _ => Vec::new(),
        };
        for key in keys {
            let mut cli_state = property(&states, &key);
            if matches!(cli_state, V::Object(_)) {
                quota_guard::set(&mut cli_state, "cliSessionId", V::Null);
                quota_guard::set(&mut cli_state, "streamSessionId", V::Null);
                quota_guard::set(&mut states, &key, cli_state);
                updated_any = true;
            }
        }
        if updated_any {
            quota_guard::set(record, "cliStates", states);
        }
    }
}

async fn clear_stale_native_session_record(app: &App, id: &str, cli: &str) -> Result<V, String> {
    let _records = app.native_chat.records.lock().await;
    let owner = app.session_records()?;
    let session_id = id.to_owned();
    let cli_owned = multicc_core::cli_capability::name_of(cli);
    let replacement = if cli_owned == "claude" {
        Some(random_id::random_uuid_v4().map_err(|err| err.to_string())?)
    } else {
        None
    };
    shell::blocking(move || {
        store::update_record(&owner, &session_id, |record| {
            clear_native_session_fields_for_cli(record, &cli_owned, replacement.as_deref());
        })
    })
    .await
}

fn has_multicc_handoff_prefix(prompt: &str) -> bool {
    let trimmed = prompt.trim_start();
    trimmed.starts_with("[MultiCC context checkpoint")
        || trimmed.starts_with("[MultiCC CLI handoff")
}

fn compose_native_recovery_prompt(
    first_turn_prefix: &str,
    checkpoint_prefix: &str,
    base_prompt: &str,
) -> String {
    let mut out = String::new();
    if !first_turn_prefix.is_empty() && !base_prompt.starts_with(first_turn_prefix) {
        out.push_str(first_turn_prefix);
    }
    if !checkpoint_prefix.is_empty() {
        out.push_str(checkpoint_prefix);
    }
    out.push_str(base_prompt);
    out
}

fn render_native_recovery_checkpoint_from_path(
    cli: &str,
    history_path: &std::path::Path,
    record: &V,
    turn_id: &str,
) -> Result<String, String> {
    use multicc_core::cli_switch;
    let canonical = multicc_core::cli_capability::name_of(cli);
    let exclude = (!turn_id.is_empty()).then(|| V::from(turn_id));
    let mut checkpoint = cli_switch::checkpoint_from_transcript(
        history_path,
        Some(record),
        exclude.as_ref(),
        cli_switch::DEFAULT_CHECKPOINT_MAX_MESSAGES,
        cli_switch::DEFAULT_CHECKPOINT_MAX_CHARS,
    )?;
    let has_transcript = matches!(
        checkpoint.get("transcript"),
        Some(V::Array(items)) if !items.is_empty()
    );
    let has_task = checkpoint.get("task").is_some_and(|task| {
        ["goal", "phase", "lastSummary"]
            .iter()
            .any(|field| task.get(field).is_some_and(js::truthy))
    });
    if !has_transcript && !has_task {
        return Ok(String::new());
    }
    let now_iso = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    for (field, val) in [
        ("version", V::Number(1.0)),
        ("createdAt", V::from(now_iso)),
        ("fromCli", V::from(canonical.as_str())),
        ("toCli", V::from(canonical.as_str())),
        ("reason", V::from("auto_native_resume_recovery")),
    ] {
        quota_guard::set(&mut checkpoint, field, val);
    }
    let mut handoff = value(json!({
        "id": format!("{canonical}-resume-recovery"),
        "fromCli": canonical,
        "toCli": canonical,
        "reason": "auto_native_resume_recovery",
    }));
    quota_guard::set(&mut handoff, "checkpoint", checkpoint);
    let rendered = cli_switch::render_handoff_prompt(Some(&handoff))?;
    Ok(rendered.as_str_lossy().into_owned())
}

pub(super) async fn build_native_recovery_checkpoint_prefix(
    cli: String,
    history_path: std::path::PathBuf,
    record: V,
    turn_id: String,
) -> String {
    let turn_id_for_log = turn_id.clone();
    let cli_for_log = cli.clone();
    match shell::blocking(move || {
        render_native_recovery_checkpoint_from_path(&cli, &history_path, &record, &turn_id)
    })
    .await
    {
        Ok(prefix) => prefix,
        Err(error) => {
            eprintln!(
                "[multicc-gateway] {cli_for_log} missing-session checkpoint fallback (turn={turn_id_for_log}): {error}"
            );
            String::new()
        }
    }
}

struct PreparedCrossCliSwitch {
    target_cli: String,
    model: Option<String>,
    effort: Option<String>,
}

struct PreparedFailover {
    provider: Option<provider::Provider>,
    cross_cli_switch: Option<PreparedCrossCliSwitch>,
}

/// In-memory preview of what `cli_handoff::apply_auto_switch` would persist
/// (`cli` changed, `provider` cleared so the target lane routes from the shared
/// pool, plus the planned model/effort). Used only to load the candidate
/// Provider before committing; never written anywhere.
fn clone_record_for_target_cli(
    record: &V,
    target_cli: &str,
    model: Option<&str>,
    effort: Option<&str>,
) -> V {
    let mut cloned = record.clone();
    multicc_core::quota_guard::set(&mut cloned, "cli", V::from(target_cli));
    multicc_core::quota_guard::set(&mut cloned, "provider", V::Null);
    if let Some(model) = model.map(str::trim).filter(|m| !m.is_empty()) {
        multicc_core::quota_guard::set(&mut cloned, "model", V::from(model));
    }
    if let Some(effort) = effort.map(str::trim).filter(|e| !e.is_empty()) {
        multicc_core::quota_guard::set(&mut cloned, "effort", V::from(effort));
    }
    cloned
}

/// Phase 1 of failover resolution: purely read-only candidate selection and
/// Provider loading. Never mutates persisted session state, live session state,
/// or prompts so rejected candidates (e.g. egress guard) leave zero side effects.
#[allow(clippy::too_many_arguments)]
async fn prepare_failover_candidate(
    app: &Arc<App>,
    active_record: &V,
    prompt: &str,
    active_cli_canonical: &str,
    attempted_provider_ids: &[String],
    attempted_clis: &mut Vec<String>,
    active_turn_tier: Option<&str>,
) -> Option<PreparedFailover> {
    if provider::Provider::uses_cross_cli_smart_routing(active_record) {
        if let Ok(decision) = provider::Provider::plan_smart_cross_cli_route(
            app,
            active_record,
            prompt,
            attempted_provider_ids,
            attempted_clis,
            active_turn_tier,
        )
        .await
        {
            if let Some(plan) = decision.into_plan() {
                if plan.cli != active_cli_canonical {
                    let preview_record = clone_record_for_target_cli(
                        active_record,
                        &plan.cli,
                        plan.model.as_deref(),
                        plan.effort.as_deref(),
                    );
                    if let Ok(provider) =
                        provider::Provider::load_planned(app, &preview_record, &plan).await
                    {
                        return Some(PreparedFailover {
                            provider,
                            cross_cli_switch: Some(PreparedCrossCliSwitch {
                                target_cli: plan.cli,
                                model: plan.model,
                                effort: plan.effort,
                            }),
                        });
                    }
                } else if let Ok(provider) =
                    provider::Provider::load_planned(app, active_record, &plan).await
                {
                    return Some(PreparedFailover {
                        provider,
                        cross_cli_switch: None,
                    });
                }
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
        Ok(provider) => Some(PreparedFailover {
            provider,
            cross_cli_switch: None,
        }),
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
                let preview_record = clone_record_for_target_cli(
                    active_record,
                    &target_cli,
                    target_model.as_deref(),
                    None,
                );
                match provider::Provider::load_with_attempted(
                    app,
                    &preview_record,
                    Some(prompt),
                    attempted_provider_ids,
                )
                .await
                {
                    Ok(provider) => {
                        return Some(PreparedFailover {
                            provider,
                            cross_cli_switch: Some(PreparedCrossCliSwitch {
                                target_cli,
                                model: target_model,
                                effort: None,
                            }),
                        });
                    }
                    Err(_) => {
                        attempted_clis.push(target_cli);
                    }
                }
            }
            None
        }
    }
}

/// Phase 2 of failover resolution: commit the validated candidate, persisting
/// any cross-CLI switch and updating `active_record`, `launched_record`, and
/// `provider_prompt` atomically once validation succeeds.
#[allow(clippy::too_many_arguments)]
async fn commit_prepared_failover<'a>(
    app: &Arc<App>,
    id: &str,
    session: &Arc<Mutex<Session>>,
    prepared: PreparedFailover,
    base_provider_prompt: &Cow<'a, str>,
    provider_prompt: &mut Cow<'a, str>,
    active_record: &mut V,
    launched_record: &mut V,
    turn_id: &str,
    mid_turn: Option<&MidTurnContinuationContext<'_>>,
) -> Option<Option<provider::Provider>> {
    let account = prepared
        .provider
        .as_ref()
        .and_then(|provider| multicc_core::agy_accounts::line_account(&provider.id));
    if let Some(sw) = prepared.cross_cli_switch {
        let updated_record = apply_auto_cross_cli_switch_record(
            app,
            id,
            &sw.target_cli,
            sw.model.as_deref(),
            sw.effort.as_deref(),
            account,
        )
        .await
        .ok()??;
        {
            let mut state = session.lock().await;
            lifecycle::refresh_live(&mut state, updated_record.clone(), None).await;
        }
        let checkpoint_prefix = history::pending_checkpoint(&updated_record)
            .and_then(|handoff| multicc_core::cli_switch::render_handoff_prompt(Some(handoff)).ok())
            .map(|cp| cp.as_str_lossy().into_owned())
            .unwrap_or_default();
        if let Some(ctx) = mid_turn {
            *provider_prompt = Cow::Owned(format!(
                "{checkpoint_prefix}{}",
                build_mid_turn_continuation_prompt(false, ctx)
            ));
        } else if !checkpoint_prefix.is_empty() {
            *provider_prompt = Cow::Owned(format!("{checkpoint_prefix}{base_provider_prompt}"));
        }
        *active_record = updated_record.clone();
        *launched_record = updated_record;
    } else {
        let mut switched_account = false;
        let mut prefix = String::new();
        if let Some(account) = account {
            if let Some(updated_record) =
                move_session_to_agy_account(app, id, active_record, account)
                    .await
                    .ok()?
            {
                let history_path = {
                    let mut state = session.lock().await;
                    lifecycle::refresh_live(&mut state, updated_record.clone(), None).await;
                    state.stored.history_path.clone()
                };
                // A new account has no native transcript of this turn. Carry
                // earlier turns and the partial output across as for a new CLI.
                switched_account = true;
                if !has_multicc_handoff_prefix(base_provider_prompt) || mid_turn.is_some() {
                    prefix = build_native_recovery_checkpoint_prefix(
                        "agy".to_owned(),
                        history_path,
                        updated_record.clone(),
                        turn_id.to_owned(),
                    )
                    .await;
                }
                *active_record = updated_record.clone();
                *launched_record = updated_record;
            }
        }
        if let Some(ctx) = mid_turn {
            *provider_prompt = Cow::Owned(format!(
                "{prefix}{}",
                build_mid_turn_continuation_prompt(!switched_account, ctx)
            ));
        } else if !prefix.is_empty() {
            *provider_prompt = Cow::Owned(format!("{prefix}{base_provider_prompt}"));
        }
    }
    Some(prepared.provider)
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
            let contract = Some(launch::resident_contract(
                &app.data_root,
                &options,
                next_provider,
            ));
            (options, contract)
        };
        let next_proxy = match (next_provider.cloned(), next_relay) {
            (Some(provider), _) if provider.is_native_claude_official() => {
                provider.apply_claude_model(&mut next_options.launch);
                launch::apply_claude_settings_override(
                    &app.data_root,
                    id,
                    &mut next_options.launch,
                    true,
                );
                None
            }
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
                data_root: app.data_root.clone(),
                thread: (!thread.is_empty()).then(|| thread.clone()),
                model: optional_text(&state.stored.record, "model"),
                effort: optional_text(&state.stored.record, "effort"),
                proxy: None,
                artifact_env: Vec::new(),
            }
        };
        let next_proxy = match (next_provider.cloned(), next_relay) {
            (Some(provider), relay_opt) if provider.is_native_codex_official() => {
                next_options.model = provider.model.clone();
                if let Some(effort) = provider.effort() {
                    next_options.effort = Some(effort.to_owned());
                }
                if relay_opt.is_none() {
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
                }
                None
            }
            (Some(provider), Some(_)) => {
                next_options.model = provider.model.clone();
                if let Some(effort) = provider.effort() {
                    next_options.effort = Some(effort.to_owned());
                }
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
                if let Some(effort) = provider.effort() {
                    next_options.effort = Some(effort.to_owned());
                }
                let subagent_model = provider.subagent.as_deref().map(|sub| sub.model.clone());
                // start_proxy 会消耗 provider，超时值要先取出来。
                let stream_idle_timeout_ms = provider.stream_idle_timeout_ms();
                let subagent_stream_idle_timeout_ms = provider
                    .subagent
                    .as_deref()
                    .map(|sub| sub.stream_idle_timeout_ms());
                let (proxy, endpoint, token) = provider.start_proxy(id).await.ok()?;
                next_options.proxy = Some(codex::Managed {
                    home,
                    endpoint,
                    token,
                    subagent_model,
                    stream_idle_timeout_ms,
                    subagent_stream_idle_timeout_ms,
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
            if let Some(effort) = provider.effort() {
                next_options.effort = Some(effort.to_owned());
            }
            if let Some(model) = provider.model.clone() {
                next_options.model = Some(model);
            }
            next_options.vendor_env = provider.vendor_env.clone();
            next_options.redactions = provider.vendor_redactions.clone();
            // An agy line that names an account launches on that account, also
            // when a retry moves the turn to another one.
            if let Some(account) = multicc_core::agy_accounts::line_account(&provider.id) {
                next_options.cli_account_id = Some(account.to_owned());
            }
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

    #[test]
    fn mid_turn_continuation_prompt_preserves_progress_without_duplicating_side_effects() {
        let tools = vec![
            json!({"name": "Bash"}),
            json!({"name": "Bash"}),
            json!({"name": "Read"}),
            json!({"name": "Write"}),
        ];
        assert_eq!(summarize_executed_tools(&tools), "Bash×2, Read, Write");

        let ctx = MidTurnContinuationContext {
            prev_provider_name: "Claude 远程共享",
            fault_label: "rate_limit",
            original_prompt: "换个更强的模型，重新再做一遍相同的分析",
            partial_content: "已下载 196 个视频并完成抽帧，准备进入逐条盲标阶段。".to_owned(),
            executed_tools: tools,
        };
        let same = build_mid_turn_continuation_prompt(true, &ctx);
        assert!(same.contains("Claude 远程共享"));
        assert!(same.contains("rate_limit"));
        assert!(same.contains("Bash×2, Read, Write"));
        assert!(same.contains("已下载 196 个视频"));
        assert!(!same.contains("用户本轮原始需求"));

        let cross = build_mid_turn_continuation_prompt(false, &ctx);
        assert!(cross.contains("跨线路切线续接"));
        assert!(cross.contains("换个更强的模型，重新再做一遍相同的分析"));
        assert!(cross.contains("Bash×2, Read, Write"));
        assert!(cross.contains("已下载 196 个视频"));
    }

    #[test]
    fn clear_agy_native_session_fields_clears_active_and_dormant_agy_only() {
        let mut record = value(json!({
            "id": "s1",
            "cli": "agy",
            "cliSessionId": "conv-stale",
            "_streamSessionId": "conv-stale",
            "nativePromptLedger": {"threadId": "conv-stale"},
            "cliStates": {
                "agy": {
                    "cliSessionId": "conv-stale",
                    "streamSessionId": "conv-stale",
                    "model": "gemini-4-neon"
                },
                "claude": {
                    "cliSessionId": "claude-keep",
                    "streamSessionId": "claude-keep"
                }
            }
        }));
        clear_native_session_fields_for_cli(&mut record, "agy", None);
        assert_eq!(record.get("cliSessionId"), Some(&V::Null));
        assert_eq!(record.get("_streamSessionId"), Some(&V::Null));
        assert_eq!(record.get("nativePromptLedger"), Some(&V::Null));
        assert_eq!(
            record
                .get("cliStates")
                .and_then(|s| s.get("agy"))
                .and_then(|s| s.get("cliSessionId")),
            Some(&V::Null)
        );
        assert_eq!(
            record
                .get("cliStates")
                .and_then(|s| s.get("agy"))
                .and_then(|s| s.get("streamSessionId")),
            Some(&V::Null)
        );
        assert_eq!(
            record
                .get("cliStates")
                .and_then(|s| s.get("claude"))
                .and_then(|s| s.get("cliSessionId")),
            Some(&V::from("claude-keep"))
        );
    }

    #[test]
    fn clear_native_session_fields_rotates_claude_uuid_and_preserves_other_clis() {
        let mut record = value(json!({
            "id": "s2",
            "cli": "claude",
            "cliSessionId": "11111111-1111-4111-8111-111111111111",
            "_streamSessionId": "11111111-1111-4111-8111-111111111111",
            "nativePromptLedger": {"threadId": "11111111-1111-4111-8111-111111111111"},
            "cliStates": {
                "claude": {
                    "cliSessionId": "11111111-1111-4111-8111-111111111111",
                    "streamSessionId": "11111111-1111-4111-8111-111111111111"
                },
                "codex": {
                    "cliSessionId": "codex-keep",
                    "streamSessionId": "codex-keep"
                }
            }
        }));
        clear_native_session_fields_for_cli(
            &mut record,
            "claude",
            Some("22222222-2222-4222-8222-222222222222"),
        );
        assert_eq!(
            record.get("cliSessionId"),
            Some(&V::from("22222222-2222-4222-8222-222222222222"))
        );
        assert_eq!(record.get("_streamSessionId"), Some(&V::Null));
        assert_eq!(record.get("nativePromptLedger"), Some(&V::Null));
        assert_eq!(
            record
                .get("cliStates")
                .and_then(|s| s.get("claude"))
                .and_then(|s| s.get("cliSessionId")),
            Some(&V::Null)
        );
        assert_eq!(
            record
                .get("cliStates")
                .and_then(|s| s.get("codex"))
                .and_then(|s| s.get("cliSessionId")),
            Some(&V::from("codex-keep"))
        );
    }

    #[test]
    fn agy_recovery_checkpoint_renders_prior_history_and_excludes_active_turn() {
        let dir = std::env::temp_dir().join(format!(
            "multicc-agy-recovery-ckpt-{}",
            random_id::random_uuid_v4().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let history = dir.join("s1.jsonl");
        std::fs::write(
            &history,
            concat!(
                r#"{"role":"user","content":"earlier question","ts":1,"turnId":"t1"}"#,
                "\n",
                r#"{"role":"assistant","content":"earlier answer","ts":2,"turnId":"t1"}"#,
                "\n",
                r#"{"role":"user","content":"current question","ts":3,"turnId":"t2"}"#,
                "\n"
            ),
        )
        .unwrap();
        let record = value(json!({"id": "s1", "cli": "agy"}));
        let rendered =
            render_native_recovery_checkpoint_from_path("agy", &history, &record, "t2").unwrap();
        assert!(rendered.contains("[MultiCC context checkpoint v1]"));
        assert!(rendered.contains("The native CLI transcript required for resume was unavailable"));
        assert!(rendered.contains("earlier question"));
        assert!(rendered.contains("earlier answer"));
        assert!(!rendered.contains("current question"));

        let combined =
            compose_native_recovery_prompt("[EFFICIENCY]\n", &rendered, "current question");
        assert!(combined.starts_with("[EFFICIENCY]\n[MultiCC context checkpoint v1]"));
        assert!(combined.ends_with("current question"));
        assert!(has_multicc_handoff_prefix(&rendered));

        // Empty history produces no checkpoint wrapper.
        let empty = dir.join("empty.jsonl");
        std::fs::write(&empty, "").unwrap();
        assert_eq!(
            render_native_recovery_checkpoint_from_path("agy", &empty, &record, "t1").unwrap(),
            ""
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
