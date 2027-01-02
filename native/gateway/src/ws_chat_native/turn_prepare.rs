//! Turn admission preparation for `ws_chat_native`.
//!
//! Extracted from `ws_chat_native.rs` to isolate pre-execution turn setup into
//! explicit, auditable stages and pure validation helpers:
//! 1. `validate_direct_input`: CLI support, host-requirement guards, and size limits.
//! 2. `validate_pending_question_answer`: pending question ownership and open check.
//! 3. `build_initial_runner`: Claude / Codex / generic CLI launch config and
//!    channel/reference prompt seeding.
//! 4. `open_provider_proxy_for_runner`: provider proxy/relay wiring and Codex
//!    effort normalization.
//! 5. `stamp_running_task_state`: cancel stale classifier, stamp `P`/`running`
//!    in `sessions.db`, emit state-change events, and sync `task_board`.
//! 6. `persist_initial_auto_route_note`: record and broadcast initial auto-route note.

use std::path::PathBuf;
use std::sync::{atomic::Ordering, Arc};
use std::time::Instant;

use multicc_core::{
    auth_runtime,
    js::{self, JsValue as V},
    quota_guard, random_id,
};
use serde_json::{json, Value};
use tokio::sync::oneshot;

use crate::app::App;

use super::{
    build_auto_route_artifacts, cli_handoff, cli_runner, codex, first_tasks, frames, history,
    is_role, launch, lifecycle, metadata, new_id, optional_text, prompt_assembly, property,
    provider, question, save_row, shell, store, turn_runtime, usage, value, Active, Host, Session,
    MAX_OUTPUT_BYTES,
};

pub(super) struct RunningTurn {
    pub(super) runner: TurnRunner,
    pub(super) reference_seed: String,
    pub(super) prefer_subtasks: bool,
    pub(super) turn_id: String,
    pub(super) attempt_id: String,
    pub(super) prompt_uuid: String,
    pub(super) cancelled: oneshot::Receiver<()>,
    pub(super) provider: Option<provider::Provider>,
    pub(super) provider_proxy: Option<provider::Proxy>,
    pub(super) router_turn: crate::router_tools::Turn,
    pub(super) approved_question_id: String,
    pub(super) relay: Option<provider::CliRelay>,
    pub(super) record: V,
    pub(super) cwd: PathBuf,
    pub(super) claude_contract: Option<String>,
    pub(super) role_prompt: Option<String>,
}

pub(super) enum TurnRunner {
    Claude(Box<multicc_core::claude_process::StartInput>),
    Codex(Box<codex::Launch>),
    Cli(Box<cli_runner::Launch>),
}

impl TurnRunner {
    pub(super) fn is_fresh_native_turn(&self) -> bool {
        match self {
            TurnRunner::Claude(options) => !options.launch.resume,
            TurnRunner::Codex(options) => options.thread.is_none(),
            TurnRunner::Cli(options) => options.is_first_turn,
        }
    }
}

pub(super) enum TurnInput<'a> {
    Direct {
        answer: Option<&'a str>,
        incoming: &'a Value,
        previous: Option<V>,
    },
    Shell(&'a shell::Delivery, &'a shell::Writer),
}

pub(super) fn codex_requires_provider_host(record: &V) -> bool {
    let provider = record.get("provider");
    let non_string_provider = js::truthy_opt(provider) && !matches!(provider, Some(V::String(_)));
    let unsupported_selection = record
        .get("providerSelection")
        .filter(|raw| js::truthy(raw))
        .is_some_and(|raw| js::to_serde(raw)["mode"] != "auto");
    non_string_provider || unsupported_selection
}

fn direct_route_requires_host(record: &V, incoming: &Value) -> bool {
    ["taskBoundTaskId", "experimentalMode"]
        .iter()
        .any(|field| js::truthy_opt(record.get(field)))
        || (js::truthy_opt(record.get("pendingCliHandoff"))
            && history::pending_checkpoint(record).is_none())
        || incoming["unattended"].is_object()
        || incoming["goal"] == true
        || incoming["taskShell"] == true
}

pub(super) async fn apply_auto_cross_cli_switch_record(
    app: &App,
    id: &str,
    target_cli: &str,
    target_model: Option<&str>,
    target_effort: Option<&str>,
    agy_account: Option<&str>,
) -> Result<Option<V>, String> {
    let (_, availability) = launch::init_facts(
        app,
        &V::object(vec![("cli", V::from(target_cli))]),
        target_model,
    )
    .await;
    if availability[target_cli]["available"] != true {
        return Ok(None);
    }
    let root = app.data_root.clone();
    let home = app.home_dir.clone();
    let session_id = id.to_owned();
    let target = target_cli.to_owned();
    let model = target_model.map(ToOwned::to_owned);
    let effort = target_effort.map(ToOwned::to_owned);
    let account = agy_account.map(ToOwned::to_owned);
    let _records = app.native_chat.records.lock().await;
    let owner = app.session_records()?;
    let updated = shell::blocking(move || {
        if let Some(id) = &account {
            if target != "agy" || !multicc_core::agy_accounts::has_account(&home, id) {
                return Err("所选 agy 账号不可用".into());
            }
        }
        store::update_record(&owner, &session_id, |record| {
            let mut row = js::to_serde(record);
            // Drop the other account's dormant thread before the handoff
            // decides whether the target has a conversation it can resume.
            if let Some(id) = &account {
                bind_agy_account(&home, &mut row, id);
            }
            if cli_handoff::apply_auto_switch(
                &root,
                &home,
                &session_id,
                &mut row,
                &target,
                model.as_deref(),
                effort.as_deref(),
            )
            .is_ok()
            {
                *record = js::from_serde(&row);
            }
        })
    })
    .await?;
    drop(_records);
    let updated_json = js::to_serde(&updated);
    if multicc_core::cli_capability::name_of(updated_json["cli"].as_str().unwrap_or(""))
        != target_cli
    {
        return Ok(None);
    }
    if let Ok(event) = cli_handoff::switch_event(&updated_json, false) {
        app.native_chat.publish(id, value(event), false);
    }
    Ok(Some(updated))
}

fn bind_agy_account(home: &std::path::Path, row: &mut Value, account: &str) {
    if provider::effective_agy_account_id(home, row).as_deref() != Some(account) {
        multicc_core::cli_switch_runtime::drop_lane_conversation(row, "agy");
    }
    row["cliAccounts"]["agy"] = json!(account);
}

/// A selected line must never launch under another account's conversation id,
/// even when persisting the binding fails.
pub(super) async fn move_session_to_agy_account(
    app: &App,
    id: &str,
    record: &V,
    account: &str,
) -> Result<Option<V>, String> {
    if !multicc_core::agy_accounts::has_account(&app.home_dir, account) {
        return Err("所选 agy 账号不可用".into());
    }
    if provider::effective_agy_account_id(&app.home_dir, &js::to_serde(record)).as_deref()
        == Some(account)
    {
        return Ok(None);
    }
    let session_id = id.to_owned();
    let account = account.to_owned();
    let home = app.home_dir.clone();
    let _records = app.native_chat.records.lock().await;
    let owner = app.session_records()?;
    shell::blocking(move || {
        store::update_record(&owner, &session_id, |record| {
            let mut row = js::to_serde(record);
            bind_agy_account(&home, &mut row, &account);
            *record = js::from_serde(&row);
        })
    })
    .await
    .map(Some)
}

pub(super) async fn prepare_turn(
    app: &Arc<App>,
    id: &str,
    state: &mut Session,
    prompt: &str,
    client_id: Option<&str>,
    input: TurnInput<'_>,
) -> Result<RunningTurn, (&'static str, String)> {
    if app.native_chat.draining.load(Ordering::Acquire) {
        return Err(("session_busy", "The chat gateway is shutting down".into()));
    }
    history::consume_rotation(app, id, state)
        .await
        .map_err(|error| ("session_state_unavailable", error))?;
    let (delivery, writer, answer, previous) =
        resolve_input_context(app, id, state, prompt, input).await?;

    let root = app.data_root.clone();
    let session_id = id.to_owned();
    let record = state.stored.record.clone();
    let snapshot = shell::blocking(move || question::read(&root, &session_id, &record))
        .await
        .map_err(|error| ("session_work_owner_unavailable", error))?;
    if turn_runtime::pending_writer(&snapshot.category).is_some() {
        return Err((
            "session_busy",
            "The prior turn still owns its writer".into(),
        ));
    }
    if store::is_codex(&state.stored.record) && codex_requires_provider_host(&state.stored.record) {
        return Err((
            "chat_route_unavailable",
            "This Codex session requires the configured provider host".into(),
        ));
    }
    if let Some(answer) = answer {
        validate_pending_question_answer(answer, &snapshot.pending, &snapshot.category)?;
    }
    let (turn_id, message_id, prompt_uuid) = (
        previous
            .as_ref()
            .and_then(|row| optional_text(row, "turnId"))
            .map_or_else(|| new_id("turn"), Ok)?,
        new_id("m")?,
        random_id::random_uuid_v4().map_err(|error| ("internal_error", error.to_string()))?,
    );
    let mut switched_agy_account = false;
    let mut preplanned_smart: Option<provider::SmartCrossCliPlan> = None;
    let mut smart_waiting_emitted = false;
    if provider::Provider::uses_cross_cli_smart_routing(&state.stored.record) {
        smart_waiting_emitted = true;
        app.native_chat.publish(
            id,
            value(json!({
                "type": "message_admission_progress",
                "stage": "auto_provider_routing",
                "state": "waiting",
                "turnId": turn_id,
            })),
            false,
        );
        match provider::Provider::plan_smart_cross_cli_route(
            app,
            &state.stored.record,
            prompt,
            &[],
            &[],
            None,
        )
        .await
        {
            Ok(
                provider::SmartCrossCliDecision::Reuse(plan)
                | provider::SmartCrossCliDecision::Selected(plan),
            ) => {
                let current_cli =
                    multicc_core::cli_capability::name_of(&store::cli(&state.stored.record));
                let account = multicc_core::agy_accounts::line_account(&plan.provider_id);
                let mut ready = plan.cli == current_cli;
                if !ready {
                    if let Ok(Some(updated)) = apply_auto_cross_cli_switch_record(
                        app,
                        id,
                        &plan.cli,
                        plan.model.as_deref(),
                        plan.effort.as_deref(),
                        account,
                    )
                    .await
                    {
                        lifecycle::refresh_live(state, updated, None).await;
                        ready = true;
                    }
                } else if let Some(account) = account {
                    if let Some(updated) =
                        move_session_to_agy_account(app, id, &state.stored.record, account)
                            .await
                            .map_err(|err| ("chat_route_unavailable", err))?
                    {
                        lifecycle::refresh_live(state, updated, None).await;
                        switched_agy_account = true;
                    }
                }
                if ready {
                    preplanned_smart = Some(plan);
                }
            }
            Ok(
                provider::SmartCrossCliDecision::NotApplicable
                | provider::SmartCrossCliDecision::Exhausted,
            )
            | Err(_) => {}
        }
    }
    if preplanned_smart.is_none() {
        if let Some(target_cli) =
            provider::should_preempt_cross_cli(&app.data_root, &app.home_dir, &state.stored.record)
        {
            if let Ok(Some(updated)) =
                apply_auto_cross_cli_switch_record(app, id, &target_cli, None, None, None).await
            {
                lifecycle::refresh_live(state, updated, None).await;
            }
        }
    }
    if let Err(error) = history::auto_rotate_idle_if_needed(app, id, state, answer.is_some()).await
    {
        eprintln!("[multicc-gateway] auto idle context rollover skipped ({id}): {error}");
    }
    prune_claude_transcript_before_turn(app, id, state).await?;
    let is_system_session = prompt_assembly::is_system_session(&state.stored.record);
    let has_pending_checkpoint = history::pending_checkpoint(&state.stored.record).is_some();

    let (mut runner, mut reference_seed) = build_initial_runner(
        app,
        state,
        delivery,
        is_system_session,
        has_pending_checkpoint,
    )
    .await?;

    // Only human input may request a new employee dispatch. Routed messages and
    // receipts can contain quoted @ mentions and must never recursively dispatch.
    if super::mention::should_resolve(delivery.map(|delivery| delivery.source.as_str()), prompt) {
        let root = app.data_root.clone();
        let text = prompt.to_owned();
        let guidance = shell::blocking(move || super::mention::guidance(&root, &text)).await;
        match guidance {
            Ok(Some(guidance)) => reference_seed.push_str(&guidance),
            Ok(None) => {}
            Err(error) => {
                eprintln!("[multicc/mention] employee lookup failed: {error}");
                reference_seed.push_str("\n[虚拟员工提及] 无法读取员工名单，请告知用户暂时无法验证 @ 员工，不要猜测或派发。\n\n");
            }
        }
    }

    let fresh_native_turn = runner.is_fresh_native_turn();
    if let Some(handoff) = history::pending_checkpoint(&state.stored.record) {
        if fresh_native_turn || history::pending_rotation(&state.stored.record).is_none() {
            let checkpoint = multicc_core::cli_switch::render_handoff_prompt(Some(handoff))
                .map_err(|error| ("NATIVE_CONTEXT_ROTATION_FAILED", error))?;
            reference_seed.insert_str(0, &checkpoint.as_str_lossy());
        }
    } else if switched_agy_account {
        let checkpoint = super::turn_execute::build_native_recovery_checkpoint_prefix(
            "agy".to_owned(),
            state.stored.history_path.clone(),
            state.stored.record.clone(),
            turn_id.clone(),
        )
        .await;
        reference_seed.insert_str(0, &checkpoint);
    }
    let curated_lines = load_curated_memory_lines(app, state, prompt, is_system_session).await;
    let active_cli = store::cli(&state.stored.record);
    let stored_ledger = prompt_assembly::load_ledger(&state.stored.record);
    let effective_ledger = multicc_core::prompt_ledger::effective_ledger(
        stored_ledger.as_ref(),
        &active_cli,
        &state.stored.native_id,
        !fresh_native_turn,
    );
    let auto_commit_on = state.stored.record.get("autoCommit") == Some(&V::Bool(true));
    let pending_ledger = prompt_assembly::apply_turn_dedup_overlays(
        &mut reference_seed,
        effective_ledger,
        is_system_session,
        auto_commit_on,
        &curated_lines,
    );

    let provider = load_provider_for_runner(
        app,
        id,
        &state.stored.record,
        &runner,
        &turn_id,
        prompt,
        preplanned_smart,
        smart_waiting_emitted,
    )
    .await?;
    let claude_contract = match &runner {
        TurnRunner::Claude(options) => Some(launch::resident_contract(
            &app.data_root,
            options,
            provider.as_ref(),
        )),
        _ => None,
    };
    let route = app
        .native_chat
        .route(&turn_id, &state.stored.record, provider.as_ref())?;
    let relay = provider
        .as_ref()
        .and_then(|provider| provider.cli_relay(app.public_port()));
    if let Some(resident) = &state.resident_claude {
        if relay.is_some() || claude_contract.as_deref() != Some(resident.contract.as_str()) {
            return Err((
                "resident_recycle_required",
                "Claude session configuration changed".into(),
            ));
        }
    }
    let initial_provider = provider.clone();
    let provider_proxy = open_provider_proxy_for_runner(
        app,
        id,
        &state.stored.record,
        provider,
        relay.as_ref(),
        &mut runner,
    )
    .await?;

    let attempt_id = store::text(&route.scope, "routeAttemptId");
    let router_turn = crate::router_tools::Turn {
        session_id: id.to_owned(),
        turn_id: turn_id.clone(),
        origin_dispatch_id: delivery
            .and_then(|delivery| delivery.origin_dispatch.clone())
            .unwrap_or_default(),
        request_id: delivery
            .and_then(shell::Delivery::shell_receipt)
            .unwrap_or(&attempt_id)
            .to_owned(),
        task_id: delivery
            .map(|delivery| delivery.task.clone())
            .unwrap_or_default(),
        user_text: prompt.to_owned(),
        task_start: delivery.is_some_and(|delivery| delivery.task_start),
        image_bridge: false,
        // `turn_prepare` always executes on the session owner's local Client
        // Gateway (never on a borrowed relay donor host); `router_tool_req` from
        // borrowed/remote Agy/Claude/Codex relays back here to control the
        // Client user's own desktop via local MultiCC Agent (`agent.sock`).
        desktop_access: cfg!(unix),
    };
    let user = persist_user_message(
        app, state, prompt, client_id, delivery, answer, previous, &turn_id, message_id,
    )
    .await?;
    let handoff_schedule = if let Some(delivery) = delivery {
        Some(
            delivery
                .handoff()
                .await
                .map_err(|message| ("chat_handoff_failed", message))?,
        )
    } else {
        None
    };

    let session_id = id.to_owned();
    let record = state.stored.record.clone();
    let admission_record = record.clone();
    let scheduler = app.orchestration.clone();
    let command = value(json!({
        "action": "beginTurn",
        "expectedVersion": snapshot.version,
        "turnId": turn_id,
        "originContinue": delivery.is_some_and(|delivery| delivery.answer) || answer.is_some(),
        "answerRequestId": answer,
        "nativeWriter": turn_runtime::reservation(&turn_id, &attempt_id, writer.map(shell::Writer::facts)),
        "activeTurn": {
            "_activeTurn": {"turnId": turn_id},
            "isStreaming": true,
            "_currentTaskId": delivery.map(|delivery| &delivery.task),
        },
    }));
    let question =
        shell::blocking(move || question::transition(&scheduler, &session_id, &record, command))
            .await
            .map_err(|error| ("session_work_owner_unavailable", error))?;
    if question.result["ok"] != true {
        return Err(("stale_control", question.result.to_string()));
    }
    let approved_question_id = host_exec_approval(
        &snapshot.pending,
        prompt,
        answer,
        delivery.and_then(|item| {
            item.user_answer_id
                .as_deref()
                .map(|request| (request, item.source.as_str()))
        }),
    );

    let host = &app.native_chat;
    let root = app.data_root.clone();
    let workspace = app.workspace_stream.clone();
    let record = js::to_serde(&state.stored.record);
    match shell::blocking(move || {
        crate::app::docs_memory_routes::notes::take_pending_notes(&workspace, &root, &record)
    })
    .await
    {
        Ok(Some((notes, remaining))) => {
            reference_seed.push_str(&notes);
            host.publish(
                id,
                value(json!({"type":"note_pending","sessionId":id,"count":remaining})),
                false,
            );
        }
        Ok(None) => {}
        Err(error) => eprintln!("[multicc/notes] deliver: {error}"),
    }
    if !is_system_session {
        if let Some(notice) = crate::app::session_git::auto_sync::sync_before_turn(app, id).await {
            reference_seed.push_str(&notice);
        }
    }
    if question.notification != V::Null {
        host.publish(id, question.notification, false);
    }

    let codex = store::is_codex(&state.stored.record);
    let claude = store::is_claude(&state.stored.record);
    if let (Some(delivery), Some(started)) = (delivery, handoff_schedule.as_ref()) {
        // Emit an authoritative CLI-agnostic `session_queue` `started` transition
        // whenever a queued FIFO continuation begins (including Claude). Idle
        // immediate Claude sends skip the extra queue frame and proceed straight
        // to `chat_msg_meta` / `stream_start`, while non-Claude lanes still emit
        // their `queued: false` ACK with `entryId`.
        if delivery.was_queued {
            host.publish(
                id,
                delivery.queue_event_frame("started", started, None),
                false,
            );
        } else if !claude {
            host.publish(
                id,
                delivery.queue_event_frame("queued", started, Some(false)),
                false,
            );
        }
    } else if !claude {
        if let Some(ack) = codex_input_ack(app, id, &user).await {
            host.publish(id, ack, false);
        }
    }
    host.publish(id, metadata(&user), false);

    let (cancel, cancelled) = oneshot::channel();
    let mut selected = route.event(id, "selected", "none");
    quota_guard::set(&mut selected, "reasonCode", V::from("route_resolved"));
    state.last_activity = Some(auth_runtime::now_ms() as u64);
    host.role_snapshots.lock().await.remove(id);
    state.active = Some(Active {
        id: turn_id.clone(),
        task: delivery.map(|delivery| delivery.task.clone()),
        delivery: delivery.map(|delivery| delivery.entry.clone()),
        route,
        start: Instant::now(),
        cancel: Some(cancel),
        cancel_source: None,
        router_lease: None,
        remote_progress: None,
        content: String::new(),
        delta: String::new(),
        tools: Vec::new(),
        tools_bytes: 0,
        observed_roles: usage::ObservedRoles::default(),
        pending_ledger: (!is_system_session).then_some(pending_ledger),
        error: None,
        timeline: (!claude)
            .then(|| multicc_core::turn_progress::timeline::Timeline::new(auth_runtime::now_ms())),
        live_trace: multicc_core::turn_progress::live_trace::LiveTrace::new(turn_id.clone()),
        unverified_stop: false,
        unverified_recovery: None,
    });
    let role_prompt = delivery.and_then(|d| d.role_prompt.clone());
    let (had_stale_error_state, had_prior_goal_state) =
        stamp_running_task_state(app, host, id, state, delivery, &turn_id, is_system_session).await;

    host.hub.clear_replay(id);
    let turn = state.active.as_ref().expect("installed turn");
    if turn.task.is_some() || codex || !claude {
        let goal = if turn.task.is_some() { prompt } else { "" };
        host.publish(id, turn.attribute(frames::notify("running", goal)), false);
    }
    host.publish(
        id,
        turn.attribute(value(json!({"type":"stream_start","turnId":turn_id}))),
        false,
    );
    if had_stale_error_state || had_prior_goal_state || frames::task_state(&state.stored).is_some()
    {
        host.publish(
            id,
            turn.attribute(frames::task_state_payload(&state.stored)),
            false,
        );
    }
    host.publish(id, turn.attribute(selected), false);
    persist_initial_auto_route_note(
        app,
        host,
        id,
        state,
        &turn_id,
        delivery.map(|d| d.task.as_str()),
        initial_provider.as_ref(),
    )
    .await;
    // 一次性升/降档提示只有在本轮通过 resident_recycle_required 校验、代理开启与
    // 入队提交并真正进入执行后才落盘消费；若此前因换模型触发常驻 Claude 进程回收
    // 重试，必须保留在磁盘上，避免二次 prepare_turn 时丢失提示重新命中 24h 缓存锁。
    let nudged = state
        .stored
        .record
        .get("smartTierNudge")
        .is_some_and(|value| !value.is_nullish());
    if nudged
        && initial_provider.is_some()
        && provider::Provider::uses_smart_routing(&state.stored.record)
    {
        consume_smart_tier_nudge(app, id).await;
    }

    Ok(RunningTurn {
        runner,
        reference_seed,
        prefer_subtasks: state.stored.record.get("preferSubtasks") == Some(&V::Bool(true))
            && store::text(&state.stored.record, "type") != "aux",
        turn_id,
        attempt_id,
        prompt_uuid,
        cancelled,
        provider: initial_provider,
        provider_proxy,
        router_turn,
        approved_question_id,
        relay,
        record: admission_record,
        cwd: state.stored.cwd.clone(),
        claude_contract,
        role_prompt,
    })
}

async fn resolve_input_context<'a>(
    app: &Arc<App>,
    id: &str,
    state: &mut Session,
    prompt: &str,
    input: TurnInput<'a>,
) -> Result<
    (
        Option<&'a shell::Delivery>,
        Option<&'a shell::Writer>,
        Option<&'a str>,
        Option<V>,
    ),
    (&'static str, String),
> {
    match input {
        TurnInput::Direct {
            answer,
            incoming,
            previous,
        } => {
            lifecycle::apply_pending(app, id, state)
                .await
                .map_err(|error| ("session_state_unavailable", error))?;
            let record = &state.stored.record;
            if !store::is_supported_chat_cli(record) {
                return Err((
                    "chat_provider_unavailable",
                    format!("Unsupported chat CLI: {}", store::cli(record)),
                ));
            }
            if direct_route_requires_host(record, incoming) {
                return Err((
                    "chat_route_unavailable",
                    "This session or message requires the configured task or provider host".into(),
                ));
            }
            if prompt.len() > MAX_OUTPUT_BYTES {
                return Err((
                    "message_too_large",
                    "Chat message exceeds the input limit".into(),
                ));
            }
            Ok((None, None, answer, previous))
        }
        TurnInput::Shell(delivery, writer) => {
            let previous = state
                .stored
                .messages
                .iter()
                .rev()
                .find(|row| {
                    is_role(row, "user")
                        && store::text(row, "deliveryId") == delivery.entry
                        && store::text(row, "content") == prompt
                })
                .cloned();
            Ok((Some(delivery), Some(writer), None, previous))
        }
    }
}

fn host_exec_approval(
    pending: &V,
    prompt: &str,
    direct: Option<&str>,
    shell: Option<(&str, &str)>,
) -> String {
    // JS-semantics trim: the task-shell normalizer strips U+FEFF while Rust
    // `str::trim` keeps it, so matching must agree with the normalizer or a
    // padded answer would slip past one side of the guard.
    if !multicc_relay_transport::host_exec::is_allow_once_answer(prompt) {
        return String::new();
    }
    let request = match (direct, shell) {
        (Some(request), None) => request,
        (None, Some((request, "task-shell")))
            if pending.get("resolved") == Some(&V::Bool(true))
                && pending
                    .get("resolvedNotification")
                    .and_then(|notice| notice.get("requestId"))
                    == Some(&V::from(request)) =>
        {
            request
        }
        _ => return String::new(),
    };
    optional_text(pending, "requestId")
        .filter(|id| id == request)
        .unwrap_or_default()
}

fn validate_pending_question_answer(
    answer: &str,
    pending: &V,
    category: &V,
) -> Result<(), (&'static str, String)> {
    let current = category.get("userInputSignalTurnId");
    if optional_text(pending, "requestId").as_deref() != Some(answer)
        || (js::truthy_opt(current) && current != pending.get("turnId"))
    {
        return Err((
            "stale_control",
            "The question belongs to another turn".into(),
        ));
    }
    if !multicc_core::session_question::is_open(pending) {
        return Err((
            "answer_already_resolved",
            "The question has already been settled".into(),
        ));
    }
    Ok(())
}

async fn build_initial_runner(
    app: &App,
    state: &Session,
    delivery: Option<&shell::Delivery>,
    is_system_session: bool,
    has_pending_checkpoint: bool,
) -> Result<(TurnRunner, String), (&'static str, String)> {
    if store::is_codex(&state.stored.record) {
        let thread = &state.stored.native_id;
        if !thread.is_empty() && !codex::valid_thread(thread) {
            return Err((
                "chat_provider_unavailable",
                "Invalid saved Codex thread ID".into(),
            ));
        }
        let options = codex::Launch {
            cwd: state.stored.cwd.clone(),
            home: app.home_dir.clone(),
            data_root: app.data_root.clone(),
            thread: (!thread.is_empty()).then(|| thread.clone()),
            model: optional_text(&state.stored.record, "model"),
            effort: optional_text(&state.stored.record, "effort"),
            proxy: None,
            artifact_env: Vec::new(),
        };
        let role = delivery
            .and_then(|delivery| delivery.role_prompt.clone())
            .or_else(|| optional_text(&state.stored.record, "rolePrompt"));
        let channel = prompt_assembly::assemble_channel_prompts(
            "codex",
            thread.is_empty(),
            role.as_deref(),
            is_system_session,
        );
        let mut context = channel.first_turn_prefix;
        if let Some(delivery) = delivery {
            context.push_str(
                &delivery
                    .reference_seed(thread.is_empty(), has_pending_checkpoint)
                    .await
                    .map_err(|error| ("task_shell_context_unavailable", error))?,
            );
        }
        Ok((TurnRunner::Codex(Box::new(options)), context))
    } else if store::is_claude(&state.stored.record) {
        let mut options = launch::launch_options(state);
        let reference = match delivery {
            Some(delivery) => {
                if let Some(role) = delivery.role_prompt.as_ref() {
                    options.launch.system_prompt_append =
                        launch::compose_claude_system_prompt(Some(role), is_system_session);
                }
                delivery
                    .reference_seed(!options.launch.resume, has_pending_checkpoint)
                    .await
                    .map_err(|error| ("task_shell_context_unavailable", error))?
            }
            None => String::new(),
        };
        Ok((TurnRunner::Claude(Box::new(options)), reference))
    } else {
        let cli = multicc_core::cli_capability::name_of(&store::cli(&state.stored.record));
        let native_id =
            (!state.stored.native_id.is_empty()).then(|| state.stored.native_id.clone());
        let is_first_turn = !state.native_started || native_id.is_none();
        let role = delivery
            .and_then(|delivery| delivery.role_prompt.clone())
            .or_else(|| optional_text(&state.stored.record, "rolePrompt"));
        let channel = prompt_assembly::assemble_channel_prompts(
            &cli,
            is_first_turn,
            role.as_deref(),
            is_system_session,
        );
        let cli_account_id = state
            .stored
            .record
            .get("cliAccounts")
            .and_then(|accounts| optional_text(accounts, &cli));
        let options = cli_runner::Launch {
            role_prompt: if prompt_assembly::uses_native_append_system_prompt(&cli) {
                channel.system_prompt_append
            } else {
                role.clone()
            },
            cli,
            cwd: state.stored.cwd.clone(),
            home: app.home_dir.clone(),
            data_root: app.data_root.clone(),
            native_id,
            is_first_turn,
            model: optional_text(&state.stored.record, "model"),
            effort: optional_text(&state.stored.record, "effort"),
            agent: optional_text(&state.stored.record, "agent"),
            cli_account_id,
            vendor_env: Vec::new(),
            redactions: Vec::new(),
            artifact_env: Vec::new(),
        };
        let mut context = channel.first_turn_prefix;
        if let Some(delivery) = delivery {
            context.push_str(
                &delivery
                    .reference_seed(is_first_turn, has_pending_checkpoint)
                    .await
                    .map_err(|error| ("task_shell_context_unavailable", error))?,
            );
        }
        Ok((TurnRunner::Cli(Box::new(options)), context))
    }
}

async fn load_curated_memory_lines(
    app: &App,
    state: &Session,
    prompt: &str,
    is_system_session: bool,
) -> Vec<String> {
    if is_system_session {
        return Vec::new();
    }
    let Some(dir_id) = optional_text(&state.stored.record, "dirId") else {
        return Vec::new();
    };
    let mem_root = crate::app::memory_auto::resolve_memory_root(app);
    let prompt_owned = prompt.to_owned();
    tokio::task::spawn_blocking(move || {
        crate::app::memory_auto::retrieve_curated_memory_lines(&mem_root, &dir_id, &prompt_owned)
    })
    .await
    .unwrap_or_default()
}

#[allow(clippy::too_many_arguments)]
async fn load_provider_for_runner(
    app: &Arc<App>,
    id: &str,
    record: &V,
    runner: &TurnRunner,
    turn_id: &str,
    prompt: &str,
    preplanned: Option<provider::SmartCrossCliPlan>,
    waiting_emitted: bool,
) -> Result<Option<provider::Provider>, (&'static str, String)> {
    let smart_waiting = waiting_emitted
        || (matches!(runner, TurnRunner::Claude(_))
            && provider::Provider::uses_smart_routing(record));
    if smart_waiting && !waiting_emitted {
        app.native_chat.publish(
            id,
            value(json!({
                "type": "message_admission_progress",
                "stage": "auto_provider_routing",
                "state": "waiting",
                "turnId": turn_id,
            })),
            false,
        );
    }
    let active_cli = multicc_core::cli_capability::name_of(&store::cli(record));
    let provider_res = if let Some(plan) = preplanned.filter(|p| p.cli == active_cli) {
        match provider::Provider::load_planned(app, record, &plan).await {
            Ok(loaded) => Ok(loaded),
            Err(_) => match runner {
                TurnRunner::Claude(_) => provider::Provider::load(app, record, Some(prompt)).await,
                TurnRunner::Codex(_) => provider::Provider::load(app, record, None).await,
                TurnRunner::Cli(_) => {
                    provider::Provider::load_vendor(&app.data_root, &app.home_dir, record).await
                }
            },
        }
    } else {
        match runner {
            TurnRunner::Claude(_) => provider::Provider::load(app, record, Some(prompt)).await,
            TurnRunner::Codex(_) => provider::Provider::load(app, record, None).await,
            TurnRunner::Cli(_) => {
                provider::Provider::load_vendor(&app.data_root, &app.home_dir, record).await
            }
        }
    };
    match provider_res {
        Ok(provider) => Ok(provider),
        Err(error) => {
            if smart_waiting {
                app.native_chat.publish(
                    id,
                    value(json!({
                        "type": "message_admission_progress",
                        "stage": "auto_provider_routing",
                        "state": "failed",
                        "turnId": turn_id,
                        "code": "chat_provider_unavailable",
                        "rootCause": error,
                    })),
                    false,
                );
            }
            Err(("chat_provider_unavailable", error))
        }
    }
}

/// 清掉会话记录上的一次性升/降档提示。调用方已确认本轮智能判定用过了它。
async fn consume_smart_tier_nudge(app: &Arc<App>, id: &str) {
    let _records = app.native_chat.records.lock().await;
    let Ok(owner) = app.session_records() else {
        return;
    };
    let session_id = id.to_owned();
    let _ = shell::blocking(move || {
        store::update_record(&owner, &session_id, |record| {
            if let V::Object(entries) = record {
                entries.retain(|(key, _)| *key != "smartTierNudge");
            }
        })
    })
    .await;
}

fn format_mb(bytes: f64) -> String {
    format!("{:.2}MB", bytes / (1024.0 * 1024.0))
}

fn claude_session_ref(record: &V) -> multicc_core::transcript_prune::ClaudeSessionRef {
    let cli_states = record.get("cliStates");
    let claude_state = cli_states.and_then(|states| states.get("claude"));
    let claude_exp_state = cli_states.and_then(|states| states.get("claude-exp"));
    multicc_core::transcript_prune::ClaudeSessionRef {
        cli: optional_text(record, "cli"),
        stream_session_id: optional_text(record, "_streamSessionId"),
        cli_session_id: optional_text(record, "cliSessionId"),
        claude_stream_session_id: claude_state
            .and_then(|state| optional_text(state, "streamSessionId")),
        claude_cli_session_id: claude_state.and_then(|state| optional_text(state, "cliSessionId")),
        claude_exp_stream_session_id: claude_exp_state
            .and_then(|state| optional_text(state, "streamSessionId")),
        claude_exp_cli_session_id: claude_exp_state
            .and_then(|state| optional_text(state, "cliSessionId")),
    }
}

/// Prune oversized Claude transcripts (active or dormant in `cliStates`) before
/// resuming. If an active Claude transcript was trimmed while a resident Claude
/// process is still alive, request a resident recycle so the process restarts
/// against the pruned file instead of its untrimmed in-memory state.
async fn prune_claude_transcript_before_turn(
    app: &App,
    id: &str,
    state: &Session,
) -> Result<(), (&'static str, String)> {
    let session_ref = claude_session_ref(&state.stored.record);
    let cwd = state.stored.cwd.to_string_lossy().into_owned();
    let home = app.home_dir.to_string_lossy().into_owned();
    let outcome = match shell::blocking(move || {
        Ok(multicc_core::transcript_prune::prune_session_claude(
            &cwd,
            &session_ref,
            &home,
            &multicc_core::transcript_prune::Options::default(),
        ))
    })
    .await
    {
        Ok(outcome) => outcome,
        Err(error) => {
            eprintln!("[multicc-gateway] claude transcript prune failed ({id}): {error}");
            return Ok(());
        }
    };

    for item in &outcome.errors {
        eprintln!(
            "[multicc-gateway] claude transcript prune error ({id}, {:?}): {}",
            item.cli_session_id, item.error
        );
    }

    for item in &outcome.pruned {
        let report = &item.report;
        eprintln!(
            "[multicc-gateway] claude transcript pruned ({id}, {:?}): {} -> {} ({}, elided={}, dropped={})",
            item.cli_session_id,
            format_mb(report.before_bytes),
            format_mb(report.after_bytes),
            report.strategy,
            report.elided_entries,
            report.dropped_lines,
        );
        if report.context_affected {
            let detail = if report.lost_turns > 0 {
                format!("已丢弃 {} 轮最早的对话", report.lost_turns)
            } else {
                format!("已压缩 {} 条过大的工具输出", report.elided_entries)
            };
            let prefix = if outcome.active_claude {
                "上下文已自动整理"
            } else {
                "Claude 历史上下文已自动整理"
            };
            app.native_chat.publish(
                id,
                value(json!({
                    "type": "system",
                    "subtype": "context_pruned",
                    "message": format!(
                        "{prefix}：{} → {}，{detail}。",
                        format_mb(report.before_bytes),
                        format_mb(report.after_bytes),
                    ),
                })),
                false,
            );
        }
    }

    if outcome.active_claude && outcome.any_context_affected && state.resident_claude.is_some() {
        return Err((
            "resident_recycle_required",
            "Claude transcript pruned on disk".into(),
        ));
    }
    Ok(())
}

/// Prune oversized historical tool-output images from a Codex rollout JSONL
/// right before resuming so disk history does not snowball across turns.
async fn prune_codex_rollout_before_turn(app: &App, id: &str, thread: &str, managed: bool) {
    let home_dir = app.home_dir.clone();
    let session_id = id.to_owned();
    let native_id = thread.to_owned();
    let report = match shell::blocking(move || {
        let Some(path) = multicc_core::cli_switch_route::find_turn_rollout(
            &home_dir,
            &session_id,
            &native_id,
            managed,
        )?
        else {
            return Ok(None);
        };
        multicc_core::transcript_prune::prune_codex_rollout_file(
            &path,
            &multicc_core::transcript_prune::CodexPruneOptions::default(),
        )
    })
    .await
    {
        Ok(report) => report,
        Err(error) => {
            eprintln!("[multicc-gateway] codex rollout prune skipped ({id}): {error}");
            return;
        }
    };
    let Some(report) = report else {
        return;
    };
    eprintln!(
        "[multicc-gateway] codex rollout pruned ({id}): {} -> {} (omitted {} image(s) across {} entry/entries, kept {})",
        format_mb(report.before_bytes as f64),
        format_mb(report.after_bytes as f64),
        report.pruned_images,
        report.pruned_entries,
        report.kept_images,
    );
    app.native_chat.publish(
        id,
        value(json!({
            "type": "system",
            "subtype": "context_pruned",
            "message": format!(
                "上下文已自动整理：{} → {}，已省略 {} 张较早的工具图片（保留 {} 张）。",
                format_mb(report.before_bytes as f64),
                format_mb(report.after_bytes as f64),
                report.pruned_images,
                report.kept_images,
            ),
        })),
        false,
    );
}

async fn open_provider_proxy_for_runner(
    app: &App,
    id: &str,
    record: &V,
    provider: Option<provider::Provider>,
    relay: Option<&provider::CliRelay>,
    runner: &mut TurnRunner,
) -> Result<Option<provider::Proxy>, (&'static str, String)> {
    let provider_proxy = match (provider, &mut *runner) {
        (Some(provider), TurnRunner::Claude(options)) if relay.is_some() => {
            provider.apply_claude_model(&mut options.launch);
            None
        }
        (Some(provider), TurnRunner::Codex(options)) if relay.is_some() => {
            options.model = provider.model.clone();
            if let Some(effort) = provider.effort() {
                options.effort = Some(effort.to_owned());
            }
            None
        }
        (Some(provider), TurnRunner::Claude(options)) if provider.is_native_claude_official() => {
            provider.apply_claude_model(&mut options.launch);
            launch::apply_claude_settings_override(&app.data_root, id, &mut options.launch, true);
            None
        }
        (Some(provider), TurnRunner::Claude(options)) => Some(
            provider
                .open(&mut options.launch, id)
                .await
                .map_err(|error| ("chat_provider_unavailable", error.to_string()))?,
        ),
        (None, TurnRunner::Claude(options)) => {
            let explicit_official = optional_text(record, "provider")
                .as_deref()
                .is_some_and(|pid| provider::is_legacy_claude_official(&app.data_root, pid));
            launch::apply_claude_settings_override(
                &app.data_root,
                id,
                &mut options.launch,
                explicit_official,
            );
            None
        }
        (Some(provider), TurnRunner::Codex(options)) if provider.is_native_codex_official() => {
            options.model = provider.model.clone();
            if let Some(effort) = provider.effort() {
                options.effort = Some(effort.to_owned());
            }
            if relay.is_none() {
                if let Some(thread) = options.thread.clone() {
                    let home_dir = app.home_dir.clone();
                    let session_id = id.to_owned();
                    let ensure_thread = thread.clone();
                    shell::blocking(move || {
                        multicc_core::cli_switch_route::ensure_turn_rollout(
                            &home_dir,
                            &session_id,
                            &ensure_thread,
                            false,
                        )
                    })
                    .await
                    .map_err(|error| ("chat_provider_unavailable", error))?;
                    prune_codex_rollout_before_turn(app, id, &thread, false).await;
                }
            }
            None
        }
        (Some(provider), TurnRunner::Codex(options)) => {
            let home = codex::managed_home(&app.home_dir, id)
                .await
                .map_err(|error| ("chat_provider_unavailable", error))?;
            if let Some(thread) = options.thread.clone() {
                let home_dir = app.home_dir.clone();
                let session_id = id.to_owned();
                let ensure_thread = thread.clone();
                shell::blocking(move || {
                    multicc_core::cli_switch_route::ensure_turn_rollout(
                        &home_dir,
                        &session_id,
                        &ensure_thread,
                        true,
                    )
                })
                .await
                .map_err(|error| ("chat_provider_unavailable", error))?;
                prune_codex_rollout_before_turn(app, id, &thread, true).await;
            }
            options.model = provider.model.clone();
            if let Some(effort) = provider.effort() {
                options.effort = Some(effort.to_owned());
            }
            let subagent_model = provider.subagent.as_deref().map(|sub| sub.model.clone());
            // start_proxy 会消耗 provider，超时值要先取出来。
            let stream_idle_timeout_ms = provider.stream_idle_timeout_ms();
            let subagent_stream_idle_timeout_ms = provider
                .subagent
                .as_deref()
                .map(|sub| sub.stream_idle_timeout_ms());
            let (proxy, endpoint, token) = provider
                .start_proxy(id)
                .await
                .map_err(|error| ("chat_provider_unavailable", error.to_string()))?;
            options.proxy = Some(codex::Managed {
                home,
                endpoint,
                token,
                subagent_model,
                stream_idle_timeout_ms,
                subagent_stream_idle_timeout_ms,
            });
            Some(proxy)
        }
        (None, TurnRunner::Codex(options)) if relay.is_none() => {
            if let Some(thread) = options.thread.clone() {
                let home_dir = app.home_dir.clone();
                let session_id = id.to_owned();
                let ensure_thread = thread.clone();
                shell::blocking(move || {
                    multicc_core::cli_switch_route::ensure_turn_rollout(
                        &home_dir,
                        &session_id,
                        &ensure_thread,
                        false,
                    )
                })
                .await
                .map_err(|error| ("chat_provider_unavailable", error))?;
                prune_codex_rollout_before_turn(app, id, &thread, false).await;
            }
            None
        }
        (Some(provider), TurnRunner::Cli(options)) => {
            if let Some(effort) = provider.effort() {
                options.effort = Some(effort.to_owned());
            }
            if let Some(model) = provider.model {
                options.model = Some(model);
            }
            options.vendor_env = provider.vendor_env;
            options.redactions = provider.vendor_redactions;
            // An agy line that names an account launches on that account.
            if let Some(account) = multicc_core::agy_accounts::line_account(&provider.id) {
                options.cli_account_id = Some(account.to_owned());
            }
            None
        }
        _ => None,
    };
    if let TurnRunner::Codex(options) = runner {
        let home = app.home_dir.clone();
        let effort = options.effort.clone();
        let model = options.model.clone();
        let cli = "codex";
        options.effort = shell::blocking(move || {
            Ok(launch::codex_effort(
                cli,
                &home,
                effort.as_deref(),
                model.as_deref(),
            ))
        })
        .await
        .map_err(|error| ("chat_provider_unavailable", error))?;
    }
    Ok(provider_proxy)
}

#[allow(clippy::too_many_arguments)]
async fn persist_user_message(
    app: &Arc<App>,
    state: &mut Session,
    prompt: &str,
    client_id: Option<&str>,
    delivery: Option<&shell::Delivery>,
    answer: Option<&str>,
    previous: Option<V>,
    turn_id: &str,
    message_id: String,
) -> Result<V, (&'static str, String)> {
    let mut user = value(
        json!({"role":"user", "content":prompt, "ts":auth_runtime::now_ms(), "turnId":turn_id}),
    );
    if let Some(client_id) = client_id {
        quota_guard::set(&mut user, "clientMsgId", V::from(client_id));
    }
    if let Some(delivery) = delivery {
        quota_guard::set(&mut user, "taskId", V::from(delivery.task.as_str()));
        quota_guard::set(&mut user, "deliveryId", V::from(delivery.entry.as_str()));
        quota_guard::set(&mut user, "taskStart", V::Bool(delivery.task_start));
        quota_guard::set(&mut user, "taskSource", V::from(delivery.source.as_str()));
        if let Some(origin) = delivery.origin_dispatch.as_deref() {
            quota_guard::set(&mut user, "originDispatchId", V::from(origin));
        }
        quota_guard::set(&mut user, "taskText", V::from(prompt));
    }
    quota_guard::set(&mut user, "id", V::from(message_id));
    if let Some(answer) = answer {
        quota_guard::set(&mut user, "userInputRequestId", V::from(answer));
    }
    if let Some(previous) = previous {
        return Ok(previous);
    }
    save_row(&mut state.stored, user.clone())
        .await
        .map_err(|message| ("message_not_durable", message))?;
    let app_refresh = app.clone();
    tokio::spawn(async move {
        let _ = crate::app::air_routes::native::refresh_after_write(&app_refresh).await;
    });
    Ok(user)
}

async fn stamp_running_task_state(
    app: &Arc<App>,
    host: &Host,
    id: &str,
    state: &mut Session,
    delivery: Option<&shell::Delivery>,
    turn_id: &str,
    is_system_session: bool,
) -> (bool, bool) {
    // Cancel any in-flight Aux turn classifier from the previous turn so a stale
    // verdict can never race with or overwrite the new running turn.
    crate::app::turn_classify::cancel_for_session(app, id).await;
    // Clear any stale `apiError` / `E` classify state or previous turn's `goalState`
    // on disk at turn start so page refreshes, chat bars, and Air task headers
    // reflect the active running turn.
    let had_stale_error_state = state.stored.record.get("taskState").is_some_and(|t| {
        js::truthy_opt(t.get("apiError"))
            || store::text(t, "classifyState") == "E"
            || store::text(t, "runState") == "error"
    });
    let had_prior_goal_state = state
        .stored
        .record
        .get("taskState")
        .is_some_and(|t| js::truthy_opt(t.get("goalState")));
    if !is_system_session || delivery.is_some() || had_stale_error_state || had_prior_goal_state {
        let session_id = id.to_owned();
        let start_turn_id = turn_id.to_owned();
        let task_opt = delivery.map(|d| d.task.clone());
        let now_start = auth_runtime::now_ms();
        let prev_task_state = state
            .stored
            .record
            .get("taskState")
            .map(js::to_serde)
            .unwrap_or(Value::Null);
        let dir_id = optional_text(&state.stored.record, "dirId");
        let _records = host.records.lock().await;
        let updated = match app.session_records() {
            Ok(owner) => {
                let task_for_record = task_opt.clone();
                shell::blocking(move || {
                    store::update_record(&owner, &session_id, |record| {
                        let mut ts = record
                            .get("taskState")
                            .filter(|s| matches!(s, V::Object(_)))
                            .cloned()
                            .unwrap_or_else(|| V::Object(Vec::new()));
                        let prev_classify = store::text(&ts, "classifyState");
                        if let Some(task) = task_for_record {
                            quota_guard::set(&mut ts, "taskId", V::from(task));
                        }
                        quota_guard::set(&mut ts, "userInputSignalTurnId", V::from(start_turn_id));
                        quota_guard::set(&mut ts, "apiError", V::Null);
                        quota_guard::set(&mut ts, "cancelledAt", V::Null);
                        quota_guard::set(&mut ts, "cancelReason", V::Null);
                        quota_guard::set(&mut ts, "goalState", V::Null);
                        quota_guard::set(&mut ts, "goalStateManualAt", V::Null);
                        quota_guard::set(&mut ts, "classifyState", V::from("P"));
                        if prev_classify != "P" {
                            quota_guard::set(&mut ts, "classifyUpdatedAt", V::Number(now_start));
                        }
                        quota_guard::set(&mut ts, "runState", V::from("running"));
                        quota_guard::set(&mut ts, "startedAt", V::Number(now_start));
                        quota_guard::set(record, "taskState", ts);
                    })
                })
                .await
            }
            Err(error) => Err(error),
        };
        drop(_records);
        match updated {
            Ok(record) => {
                let next_task_state = record
                    .get("taskState")
                    .map(js::to_serde)
                    .unwrap_or(Value::Null);
                lifecycle::refresh_live(state, record, None).await;
                let _ = crate::app::standalone_events::emit_task_state_changes(
                    app,
                    id,
                    dir_id.as_deref(),
                    Some(&prev_task_state),
                    Some(&next_task_state),
                )
                .await;
            }
            Err(error) => {
                eprintln!("[multicc-gateway] unable to stamp running taskState ({id}): {error}");
            }
        }
        if let Some(task) = task_opt {
            let root = app.data_root.clone();
            if let Err(error) = shell::blocking(move || {
                let _ = first_tasks::sync_task_board_run_state(&root, &task, "running", now_start)?;
                Ok(())
            })
            .await
            {
                eprintln!(
                    "[multicc-gateway] unable to sync task_board running state ({id}): {error}"
                );
            }
        }
    }
    (had_stale_error_state, had_prior_goal_state)
}

async fn persist_initial_auto_route_note(
    app: &Arc<App>,
    host: &Host,
    id: &str,
    state: &mut Session,
    turn_id: &str,
    task_id: Option<&str>,
    initial_provider: Option<&provider::Provider>,
) {
    let Some((payload, content)) =
        initial_provider.and_then(|provider| provider.auto_route_payload("selected", None))
    else {
        return;
    };
    let note_client_msg_id = format!("auto-route-{turn_id}-1");
    let (note_row, auto_route_frame) =
        build_auto_route_artifacts(turn_id, &note_client_msg_id, task_id, payload, content);
    let already_saved = state.stored.messages.iter().rev().any(|row| {
        optional_text(row, "clientMsgId").as_deref() == Some(note_client_msg_id.as_str())
    });
    if !already_saved {
        if let Err(error) = save_row(&mut state.stored, note_row).await {
            eprintln!("[multicc-gateway] unable to persist auto_route note ({id}): {error}");
        } else {
            let app_refresh = app.clone();
            tokio::spawn(async move {
                let _ = crate::app::air_routes::native::refresh_after_write(&app_refresh).await;
            });
        }
    }
    if let Some(turn) = state.active.as_ref() {
        host.publish(id, turn.attribute(auto_route_frame), false);
    }
}

pub(super) async fn codex_input_ack(app: &App, id: &str, row: &V) -> Option<V> {
    let client = optional_text(row, "clientMsgId")?;
    let root = app.data_root.clone();
    let id = id.to_owned();
    let snapshot = shell::blocking(move || {
        multicc_core::orchestration_store::chat_queue_snapshot(
            &root.join("orchestration.sqlite"),
            &id,
        )
    })
    .await;
    let mut frame = snapshot
        .unwrap_or_else(|_| value(json!({"type":"session_queue","state":"idle","items":[]})));
    quota_guard::set(&mut frame, "event", V::from("queued"));
    quota_guard::set(&mut frame, "queued", V::Bool(false));
    quota_guard::set(&mut frame, "clientMsgId", V::from(client));
    quota_guard::set(&mut frame, "message", property(row, "content"));
    Some(frame)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agy_account_change_prevents_cross_cli_handoff_from_resuming_the_old_thread() {
        let root = std::env::temp_dir().join(random_id::prefixed_id("agy-handoff").unwrap());
        std::fs::create_dir_all(root.join("chat_history")).unwrap();
        let mut row = json!({
            "cli":"codex", "cliSessionId":"codex-thread",
            "cliAccounts":{"agy":"008c8b7ced2cdeb9"},
            "cliStates":{"agy":{"cliSessionId":"old-agy","streamSessionId":"old-stream"}}
        });
        let target = "119d9c8dfe3defa0";
        bind_agy_account(&root, &mut row, target);
        assert_eq!(row["cliSessionId"], "codex-thread");
        cli_handoff::apply_auto_switch(&root, &root, "agy-retry", &mut row, "agy", None, None)
            .unwrap();
        assert_eq!(row["cliAccounts"]["agy"], target);
        assert_eq!(row["cliStates"]["codex"]["cliSessionId"], "codex-thread");
        assert_eq!(row["pendingCliHandoff"]["reusedTarget"], false);
        assert!(row["cliSessionId"].is_null());
        assert!(row["_streamSessionId"].is_null());
        row["cliSessionId"] = json!("new-agy");
        bind_agy_account(&root, &mut row, target);
        assert_eq!(row["cliSessionId"], "new-agy");
        bind_agy_account(&root, &mut row, "008c8b7ced2cdeb9");
        assert!(row["cliSessionId"].is_null());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn codex_provider_host_guard_accepts_string_provider_and_auto_selection() {
        assert!(!codex_requires_provider_host(&value(json!({}))));
        assert!(!codex_requires_provider_host(&value(json!({
            "provider": "openai-official",
            "providerSelection": { "mode": "auto" }
        }))));
        assert!(codex_requires_provider_host(&value(json!({
            "provider": { "id": "inline" }
        }))));
        assert!(codex_requires_provider_host(&value(json!({
            "providerSelection": { "mode": "fixed" }
        }))));
    }

    #[test]
    fn direct_route_guard_blocks_task_bound_unattended_or_unready_handoff() {
        let plain_record = value(json!({ "cli": "claude" }));
        assert!(!direct_route_requires_host(&plain_record, &json!({})));
        assert!(direct_route_requires_host(
            &plain_record,
            &json!({ "goal": true })
        ));
        assert!(direct_route_requires_host(
            &plain_record,
            &json!({ "taskShell": true })
        ));
        assert!(direct_route_requires_host(
            &plain_record,
            &json!({ "unattended": { "enabled": true } })
        ));
        assert!(direct_route_requires_host(
            &value(json!({ "taskBoundTaskId": "tsk_1" })),
            &json!({})
        ));
        assert!(direct_route_requires_host(
            &value(json!({ "pendingCliHandoff": true })),
            &json!({})
        ));
    }

    #[test]
    fn host_exec_approval_requires_explicit_matching_user_answer() {
        let pending = value(
            json!({"requestId":"q1","resolved":true,"resolvedNotification":{"requestId":"q1"}}),
        );
        let allow = multicc_relay_transport::host_exec::ALLOW_ONCE;
        assert_eq!(host_exec_approval(&pending, allow, Some("q1"), None), "q1");
        assert_eq!(
            host_exec_approval(&pending, allow, None, Some(("q1", "task-shell"))),
            "q1"
        );
        assert!(host_exec_approval(&pending, "拒绝", Some("q1"), None).is_empty());
        assert!(host_exec_approval(&pending, allow, Some("q2"), None).is_empty());
        assert!(host_exec_approval(&pending, allow, None, Some(("q1", "unattended"))).is_empty());
        assert!(host_exec_approval(&pending, allow, None, None).is_empty());
    }

    #[test]
    fn host_exec_approval_matches_js_trim_semantics() {
        use multicc_relay_transport::host_exec::{is_allow_once_answer, ALLOW_ONCE};
        // Rust `str::trim` keeps U+FEFF; the task-shell normalizer (and JS
        // `trim`) strips it. Both gateway guards must agree with the
        // normalizer so a padded answer cannot bypass one side.
        assert!(is_allow_once_answer(&format!("\u{FEFF}{ALLOW_ONCE}")));
        assert!(is_allow_once_answer(&format!("{ALLOW_ONCE}\u{FEFF}\n")));
        assert!(is_allow_once_answer(&format!("  {ALLOW_ONCE}\u{00A0}")));
        assert!(!is_allow_once_answer(&format!("{ALLOW_ONCE}extra")));
        assert!(!is_allow_once_answer(&format!("不{ALLOW_ONCE}")));
        let pending = value(
            json!({"requestId":"q1","resolved":true,"resolvedNotification":{"requestId":"q1"}}),
        );
        assert_eq!(
            host_exec_approval(&pending, &format!("\u{FEFF}{ALLOW_ONCE}"), Some("q1"), None),
            "q1"
        );
    }

    #[test]
    fn validate_pending_question_answer_enforces_owner_and_open_state() {
        let pending = value(json!({
            "requestId": "req_1",
            "turnId": "turn_1",
            "status": "pending",
        }));
        let matching_cat = value(json!({ "userInputSignalTurnId": "turn_1" }));
        assert!(validate_pending_question_answer("req_1", &pending, &matching_cat).is_ok());

        let wrong_req = validate_pending_question_answer("req_2", &pending, &matching_cat);
        assert_eq!(wrong_req.unwrap_err().0, "stale_control");

        let wrong_turn = value(json!({ "userInputSignalTurnId": "turn_other" }));
        let stale = validate_pending_question_answer("req_1", &pending, &wrong_turn);
        assert_eq!(stale.unwrap_err().0, "stale_control");

        let settled = value(json!({
            "requestId": "req_1",
            "turnId": "turn_1",
            "resolved": true,
        }));
        let resolved = validate_pending_question_answer("req_1", &settled, &matching_cat);
        assert_eq!(resolved.unwrap_err().0, "answer_already_resolved");
    }
}
