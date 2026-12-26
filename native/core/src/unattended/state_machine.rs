use super::*;

// ── decide ──────────────────────────────────────────────────────────────────

pub(super) fn state_text(state: &Value, key: &str) -> String {
    value_text(field(state, key))
}

pub(super) fn capped_history(mut history: Vec<Value>, entry: Value) -> Vec<Value> {
    history.push(entry);
    if history.len() > HISTORY_MAX {
        history.drain(0..history.len() - HISTORY_MAX);
    }
    history
}

pub(super) fn copy_history(state: &Value) -> Vec<Value> {
    field(state, "history")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let verdict = state_text(item, "verdict");
                    if verdict.is_empty() {
                        return None;
                    }
                    let mut out = Map::new();
                    out.insert(
                        "at".to_string(),
                        json!(int_value(field(item, "at")).unwrap_or(0)),
                    );
                    out.insert("verdict".to_string(), Value::String(verdict));
                    out.insert(
                        "reason".to_string(),
                        Value::String(clamp_text(&state_text(item, "reason"), MAX_REASON_CHARS)),
                    );
                    Some(Value::Object(out))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The persisted stall counters folded into one value so `build_state` keeps a
/// readable signature.
pub(super) struct StallCounts {
    pub(super) same_instruction: u32,
    pub(super) aux_failures: u32,
    pub(super) consecutive_faults: u32,
}

pub(super) fn build_state(
    state: &Value,
    status: &str,
    rounds: i64,
    now: i64,
    verdict: Option<&Value>,
    history: Vec<Value>,
    stall: StallCounts,
) -> Value {
    let goal = clamp_text(&state_text(state, "goal"), MAX_GOAL_CHARS);
    let criteria: Vec<Value> = field(state, "criteria")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .take(MAX_CRITERIA)
                .filter_map(|item| {
                    let text = clamp_text(&value_text(Some(item)), MAX_CRITERION_CHARS);
                    if text.is_empty() {
                        None
                    } else {
                        Some(Value::String(text))
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    let max_duration = clamp_duration_minutes(field(state, "maxDurationMinutes"));
    let started_at = int_value(field(state, "startedAt")).unwrap_or(now);
    let deadline_at = int_value(field(state, "deadlineAt"))
        .filter(|value| *value > 0)
        .unwrap_or_else(|| started_at.saturating_add(max_duration.saturating_mul(MS_PER_MINUTE)));
    let mut last_verdict = Value::Null;
    if let Some(verdict) = verdict {
        let mut out = Map::new();
        out.insert("verdict".to_string(), json!(state_text(verdict, "verdict")));
        out.insert("reason".to_string(), json!(state_text(verdict, "reason")));
        out.insert(
            "nextInstruction".to_string(),
            json!(state_text(verdict, "nextInstruction")),
        );
        out.insert(
            "humanReason".to_string(),
            json!(state_text(verdict, "humanReason")),
        );
        out.insert("at".to_string(), json!(now));
        last_verdict = Value::Object(out);
    }
    let mut stall_state = Map::new();
    stall_state.insert("sameInstruction".to_string(), json!(stall.same_instruction));
    stall_state.insert("auxFailures".to_string(), json!(stall.aux_failures));
    stall_state.insert(
        "consecutiveFaults".to_string(),
        json!(stall.consecutive_faults),
    );
    let mut out = Map::new();
    out.insert("status".to_string(), json!(status));
    out.insert("goal".to_string(), json!(goal));
    out.insert("criteria".to_string(), Value::Array(criteria));
    out.insert("maxDurationMinutes".to_string(), json!(max_duration));
    out.insert("rounds".to_string(), json!(rounds));
    out.insert("startedAt".to_string(), json!(started_at));
    out.insert("deadlineAt".to_string(), json!(deadline_at));
    out.insert("updatedAt".to_string(), json!(now));
    out.insert("lastVerdict".to_string(), last_verdict);
    out.insert("history".to_string(), Value::Array(history));
    out.insert("stall".to_string(), Value::Object(stall_state));
    // Durable fault-retry bookkeeping. A rebuilt state (verdict, fault) starts
    // with no pending retry; `fault_decision` fills these in for `fault_wait`.
    out.insert("retryAt".to_string(), Value::Null);
    out.insert("retryCategory".to_string(), Value::Null);
    // A decide() result is always applied — the evaluation spinner is over and
    // the state is either active (no pause) or terminal (pausedBy has no point).
    out.insert("evaluating".to_string(), json!(false));
    out.insert("pausedBy".to_string(), Value::Null);
    // Verdicts rebuild the state from scratch. Host bookkeeping must survive:
    // `lastSettleAt` keeps boot reconciliation from replaying a handled settle,
    // and `lastTurnEndId` keeps the second turn-end observer a no-op.
    for key in ["lastSettleAt", "lastTurnEndId"] {
        if let Some(value) = field(state, key) {
            out.insert(key.to_string(), value.clone());
        }
    }
    Value::Object(out)
}

pub(super) fn priority_verdict(state: &Value) -> Option<Value> {
    field(state, "lastVerdict")
        .filter(|value| value.is_object())
        .cloned()
}

/// Accept either the bare verdict object or a `parseVerdict` envelope
/// (`{ok:true, verdict:{...}}`); an explicit `ok:false` means "not usable".
pub(super) fn unwrap_verdict(raw: Option<&Value>) -> Option<Value> {
    let raw = raw.filter(|item| item.is_object())?;
    match field(raw, "ok") {
        Some(Value::Bool(false)) => None,
        Some(_) => field(raw, "verdict")
            .filter(|item| item.is_object())
            .cloned(),
        None => Some(raw.clone()),
    }
}

/// `decide({state, verdict|parseError, now, evaluation})` →
/// `{nextState, action, message}`. Actions: `inject | achieved | needs_human |
/// stalled | error | none`. (`exhausted` is produced by the host when the
/// wall-clock deadline passes, not by a verdict.)
///
/// For `inject` the result also carries `answer` and `pendingQuestionId` when
/// the Aux answered a pending question — the JS supervisor then resolves the
/// request the same way a human answer does instead of injecting a message.
pub fn decide(input: &str) -> Result<String, String> {
    let value: Value = crate::json_lenient::from_str(input)
        .map_err(|error| format!("unattended_invalid_input: {error}"))?;
    let mut result: Value =
        serde_json::from_str(&decide_inner(input)?).map_err(|error| error.to_string())?;
    if state_text(&result, "action") == "inject" {
        result["recovery"] = json!(recovery_required(
            field(&value, "evaluation").unwrap_or(&Value::Null)
        ));
    }
    Ok(result.to_string())
}

pub(super) fn recovery_required(value: &Value) -> bool {
    matches!(state_text(value, "classifyState").as_str(), "W" | "E")
        || field(value, "pendingQuestion")
            .filter(|v| {
                v.is_object()
                    && field(v, "resolved").and_then(Value::as_bool) != Some(true)
                    && !state_text(v, "requestId").is_empty()
            })
            .is_some()
}

/// 等待/异常先处理；只有正常推进才因 FIFO 积压推迟判定。
pub fn defer_evaluation(input: &str) -> Result<String, String> {
    let value: Value = crate::json_lenient::from_str(input)
        .map_err(|error| format!("unattended_invalid_input: {error}"))?;
    let busy = field(&value, "busy").and_then(Value::as_bool) == Some(true);
    let backlog = field(&value, "backlogPending").and_then(Value::as_bool) == Some(true);
    Ok(json!(busy || (backlog && !recovery_required(&value))).to_string())
}

pub(super) fn decide_inner(input: &str) -> Result<String, String> {
    let value: Value = crate::json_lenient::from_str(input)
        .map_err(|error| format!("unattended_invalid_input: {error}"))?;
    let state = field(&value, "state").cloned().unwrap_or_else(|| json!({}));
    let now = int_value(field(&value, "now")).unwrap_or(0);
    let parse_error = field(&value, "parseError")
        .filter(|item| !item.is_null())
        .map(|item| value_text(Some(item)));
    let verdict = unwrap_verdict(field(&value, "verdict"));
    let pending = field(&value, "evaluation")
        .and_then(|evaluation| field(evaluation, "pendingQuestion"))
        .filter(|item| item.is_object());
    let pending_id = pending
        .map(|item| state_text(item, "requestId"))
        .filter(|text| !text.is_empty());

    let status = state_text(&state, "status");
    if status != "active" {
        return Ok(json!({
            "nextState": state,
            "action": "none",
            "message": "",
        })
        .to_string());
    }
    // 判定期间进入的 FIFO 或新回合优先；旧输出不能结束或继续新的工作。
    if field(&value, "workPending").and_then(Value::as_bool) == Some(true) {
        let mut next = state.clone();
        next["evaluating"] = json!(false);
        return Ok(json!({ "nextState": next, "action": "none", "message": "",
            "reason": "backlog_pending",
            "recheckAfterMs": BACKLOG_RECHECK_MS,
            "recheckMaxAttempts": BACKLOG_RECHECK_MAX_ATTEMPTS })
        .to_string());
    }
    let rounds = int_value(field(&state, "rounds")).unwrap_or(0).max(0);
    let stall = field(&state, "stall").cloned().unwrap_or_else(|| json!({}));
    let same_instruction = u32_value(field(&stall, "sameInstruction"));
    let aux_failures = u32_value(field(&stall, "auxFailures"));
    let history = copy_history(&state);
    let previous = priority_verdict(&state);

    // ── Aux failure / unparseable reply ────────────────────────────────────
    let Some(verdict) = verdict else {
        let failures = aux_failures.saturating_add(1);
        let reason = parse_error.unwrap_or_else(|| "unparseable_verdict".to_string());
        let capped = clamp_text(&reason, MAX_REASON_CHARS);
        let next_history = capped_history(
            history,
            json!({ "at": now, "verdict": "error", "reason": capped }),
        );
        if failures >= AUX_FAILURE_LIMIT {
            let next_state = build_state(
                &state,
                "error",
                rounds,
                now,
                previous.as_ref(),
                next_history,
                StallCounts {
                    same_instruction,
                    aux_failures: failures,
                    consecutive_faults: 0,
                },
            );
            return Ok(json!({
                "nextState": next_state,
                "action": "error",
                "message": format!(
                    "无人值守已停止：辅助模型连续 {AUX_FAILURE_LIMIT} 次未能给出可解析的判定（{capped}）。可以重新开始或继续手动推进。"
                ),
            })
            .to_string());
        }
        let next_state = build_state(
            &state,
            "active",
            rounds,
            now,
            previous.as_ref(),
            next_history,
            StallCounts {
                same_instruction,
                aux_failures: failures,
                consecutive_faults: 0,
            },
        );
        return Ok(json!({
            "nextState": next_state,
            "action": "none",
            "message": "",
        })
        .to_string());
    };

    let kind = state_text(&verdict, "verdict");
    let reason = strip_tag(&state_text(&verdict, "reason"));
    let next_instruction = strip_tag(&state_text(&verdict, "nextInstruction"));
    let human_reason = strip_tag(&state_text(&verdict, "humanReason"));
    let answer = clamp_text(
        &strip_tag(&state_text(&verdict, "answer")),
        MAX_ANSWER_CHARS,
    );

    let history_entry = json!({ "at": now, "verdict": kind, "reason": reason });

    let (action, message, next_status, next_rounds, same_next) = match kind.as_str() {
        "achieved" => (
            "achieved",
            if reason.is_empty() {
                "无人值守：目标已达成。".to_string()
            } else {
                format!("无人值守：目标已达成。{reason}")
            },
            "achieved",
            rounds,
            0,
        ),
        "needs_human" => (
            "needs_human",
            if human_reason.is_empty() {
                "无人值守需要你介入：辅助模型判断有只有人才能解决的问题。".to_string()
            } else {
                format!("无人值守需要你介入：{human_reason}")
            },
            "needs_human",
            rounds,
            0,
        ),
        _ => {
            // continue — the stall guard only. `rounds` has no cap; the
            // wall-clock deadline is enforced by the host/timer, not here.
            let previous_instruction = previous
                .as_ref()
                .map(|item| state_text(item, "nextInstruction"))
                .unwrap_or_default();
            let same_seen = !previous_instruction.is_empty()
                && normalized_instruction(&previous_instruction)
                    == normalized_instruction(&next_instruction);
            let same_next = if same_seen {
                same_instruction.saturating_add(1)
            } else {
                1
            };
            if same_next >= STALL_LIMIT {
                (
                    "stalled",
                    format!(
                        "无人值守已暂停：连续 {STALL_LIMIT} 次给出同一条指令却没有进展（{}）。请人工检查卡点。",
                        clamp_text(&next_instruction, 200)
                    ),
                    "needs_human",
                    rounds,
                    same_next,
                )
            } else {
                let prefixed = format!("{UNATTENDED_TAG} {next_instruction}");
                ("inject", prefixed, "active", rounds + 1, same_next)
            }
        }
    };

    let next_state = build_state(
        &state,
        next_status,
        next_rounds,
        now,
        Some(&verdict),
        capped_history(history, history_entry),
        StallCounts {
            same_instruction: same_next,
            aux_failures: 0,
            // Any D/W settle that reaches decide() is not a fault anymore.
            consecutive_faults: 0,
        },
    );
    let mut out = Map::new();
    out.insert("nextState".to_string(), next_state);
    out.insert("action".to_string(), json!(action));
    out.insert("message".to_string(), json!(message));
    if action == "inject" && !answer.is_empty() {
        out.insert("answer".to_string(), json!(answer));
        if let Some(pending_id) = pending_id {
            out.insert("pendingQuestionId".to_string(), json!(pending_id));
        }
    }
    Ok(Value::Object(out).to_string())
}

/// Cancel sources a human deliberately initiated. A user Cancel is not a fault:
/// the supervisor pauses and never resurrects work against the user's intent.
pub(super) const USER_CANCEL_SOURCES: [&str; 8] = [
    "manual_cancel",
    "task-shell",
    "user_cancel",
    "insert_queued",
    "force_insert",
    "new_user_message",
    "cancel_repeat",
    "dispatch_cancel",
];
/// User cancels that also carry a new message: the pause reason is "user input".
pub(super) const USER_INPUT_SOURCES: [&str; 3] =
    ["insert_queued", "force_insert", "new_user_message"];
/// Host-side interruptions. They are faults (the goal survives an unhealthy
/// host/upstream), not a human decision to stop, so the supervisor continues.
pub(super) const HOST_CANCEL_SOURCES: [&str; 9] = [
    "process_watchdog",
    "stalled_recovery",
    "provider_log_error",
    "restart_spawn",
    "restart_recovery",
    "shutdown",
    "cli_switch",
    "relocate",
    // The turn died between its P write and the provider spawn: no runner, no
    // finalizer, and nothing the user asked to stop. The host settles it through
    // the same entry so an armed supervisor continues under its fault backoff.
    "preparation_failed",
];

pub(super) fn is_user_cancel(source: &str, kill_reason: &str) -> bool {
    USER_CANCEL_SOURCES.contains(&source) || USER_CANCEL_SOURCES.contains(&kill_reason)
}

pub(super) fn is_host_cancel(source: &str, kill_reason: &str) -> bool {
    let known =
        |value: &str| HOST_CANCEL_SOURCES.contains(&value) || value.ends_with("_log_watchdog");
    known(source) || known(kill_reason)
}

/// Pause while preserving the persisted state verbatim (field order included).
pub(super) fn pause_state(state: &Value, by: &str, now: i64) -> Value {
    let mut out = state.as_object().cloned().unwrap_or_default();
    out.insert("status".to_string(), json!("stopped"));
    out.insert("pausedBy".to_string(), json!(by));
    out.insert("evaluating".to_string(), json!(false));
    // A paused session has no pending automatic retry; boot must not re-arm one.
    out.insert("retryAt".to_string(), Value::Null);
    out.insert("retryCategory".to_string(), Value::Null);
    out.insert("updatedAt".to_string(), json!(now));
    Value::Object(out)
}

/// A clean D/W settle proves upstream recovered: clear `consecutiveFaults` and
/// any pending durable retry (`retryAt` / `retryCategory`). Returns the
/// (possibly unchanged) state and whether a write is required.
pub(super) fn settle_state(state: &Value) -> (Value, bool) {
    let mut out = state.as_object().cloned().unwrap_or_default();
    let streak = field(state, "stall")
        .and_then(|stall| field(stall, "consecutiveFaults"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let had_retry = field(state, "retryAt").is_some_and(|value| !value.is_null())
        || field(state, "retryCategory").is_some_and(|value| !value.is_null());
    if streak != 0 {
        let mut stall = field(state, "stall")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        stall.insert("consecutiveFaults".to_string(), json!(0));
        out.insert("stall".to_string(), Value::Object(stall));
    }
    out.insert("retryAt".to_string(), Value::Null);
    out.insert("retryCategory".to_string(), Value::Null);
    (Value::Object(out), streak != 0 || had_retry)
}

pub(super) fn none_envelope(reason: &str) -> String {
    json!({ "action": "none", "message": "", "reason": reason }).to_string()
}

/// Stamp the handled turn's identity and settle time on the next state.
///
/// The identity is the per-turn dedupe key: two observers (turn finalize and
/// the cancel writer) may report the same turn, but only the first report may
/// act. It is persisted so boot reconciliation uses exactly the same key.
///
/// `lastSettleAt` is the wall clock of that handled turn end. [`select_queued`]
/// reads it to age an orphaned fault into the ordinary FIFO after
/// [`FAULT_FIFO_GRACE_MS`]; a missing value falls back to the state's
/// `updatedAt` (the fault's birth time), and only a state with neither
/// timestamp fails closed (keeps waiting).
/// It is therefore stamped on *every* handled turn end, including one whose
/// `turnId` is empty and so cannot carry a dedupe key: without the stamp an E
/// that never arms `retryAt` would wait forever and wedge its queue.
pub(super) fn with_turn_end_id(mut state: Value, turn_id: &str, now: i64) -> Value {
    if let Some(object) = state.as_object_mut() {
        if !turn_id.is_empty() {
            object.insert(
                "lastTurnEndId".to_string(),
                Value::String(turn_id.to_string()),
            );
        }
        object.insert("lastSettleAt".to_string(), json!(now));
    }
    state
}

/// Same stamp for a decision envelope that already carries `nextState`.
pub(super) fn with_turn_end_decision(mut decision: Value, turn_id: &str, now: i64) -> Value {
    if let Some(next_state) = decision.get_mut("nextState") {
        let stamped = with_turn_end_id(next_state.take(), turn_id, now);
        *next_state = stamped;
    }
    decision
}

pub(super) fn pause_decision(
    state: &Value,
    by: &str,
    reason: &str,
    now: i64,
    turn_id: &str,
) -> String {
    json!({
        "action": "pause",
        "message": "",
        "pausedBy": by,
        "reason": reason,
        "nextState": with_turn_end_id(pause_state(state, by, now), turn_id, now),
    })
    .to_string()
}

pub(super) fn user_pause_by(source: &str, kill_reason: &str) -> &'static str {
    if USER_INPUT_SOURCES.contains(&source) || USER_INPUT_SOURCES.contains(&kill_reason) {
        "input"
    } else {
        "cancel"
    }
}

/// The one decision for *every* way a turn can end.
///
/// The host passes facts only (`kind`, classify letter, cancel attribution, the
/// API policy's retry verdict, whether the scheduler has staged backlog); this
/// function owns the policy and returns one action:
/// `evaluate | fault_continue | fault_wait | needs_human | pause | none`.
///
/// Source attribution is independent of `kind`: an E turn whose `killReason` is
/// a user cancel is still a user cancel (`pause`, never inject). This is the
/// race the turn-finalize observer hits when it reports before the cancel
/// observer: assigning the kill reason happens before the runner is stopped, so
/// a user-caused E always carries its attribution.
///
/// `turnId` makes each turn produce exactly one result: a second report for an
/// already-handled turn is `none`, except that a later user-cancel attribution
/// still pauses (the user wins; nothing new is injected).
///
/// End types:
///   * `settle` D/W → `evaluate` (D defers to FIFO; W resolves the wait first);
///   * `fault` (E from the rules path) with a user source → `pause`;
///   * `fault` → `none` when the API policy scheduled its own retry, else the
///     fault continuation policy;
///   * `cancel` with a user source → `pause` (`cancel`, or `input` for inserts);
///   * `cancel` with a host source (watchdog / stalled recovery / restart /
///     shutdown / provider log watchdog) → the same fault continuation policy;
///   * `cancel` with unknown attribution → `pause` (fail safe: unlock input and
///     stop rather than inject work the user may just have stopped);
///   * `user_input` → `none`: ordinary input joins FIFO without taking over.
///
/// Input: `{state, now, kind, turnId?, settle?, cancelSource?, killReason?,
/// retryScheduled?, backlogPending?, faultCategory?, retryNotBefore?, source?, options?}`.
/// `faultCategory` is the API-error policy category (or `preparation_failed`);
/// `retryNotBefore` is an epoch-ms earliest-unblock hint from the provider / Auto
/// candidate pool. Non-active states are a no-op; `retryScheduled` must be a
/// boolean when present.
pub fn decide_turn_end(input: &str) -> Result<String, String> {
    let value: Value = crate::json_lenient::from_str(input)
        .map_err(|error| format!("unattended_invalid_input: {error}"))?;
    let state = field(&value, "state").cloned().unwrap_or_else(|| json!({}));
    let now = int_value(field(&value, "now")).unwrap_or(0);
    // The fact contract is strict: a string "true" must not be silently treated
    // as false and inject a continuation the API policy already owns.
    let retry_scheduled = match field(&value, "retryScheduled") {
        None => false,
        Some(Value::Bool(flag)) => *flag,
        Some(_) => {
            return Err("unattended_invalid_input: retryScheduled must be a boolean".to_string())
        }
    };
    let handoff_pending = field(&value, "handoffPending").and_then(Value::as_bool) == Some(true);
    if state_text(&state, "status") != "active" {
        return Ok(none_envelope("not_active"));
    }
    let kind = state_text(&value, "kind");
    let turn_id = state_text(&value, "turnId");
    let source = state_text(&value, "cancelSource");
    let kill_reason = state_text(&value, "killReason");
    let fault_category = state_text(&value, "faultCategory");
    let retry_not_before = int_value(field(&value, "retryNotBefore"));
    if kind != "handoff_accepted"
        && !turn_id.is_empty()
        && state_text(&state, "lastTurnEndId") == turn_id
    {
        // The user wins over an earlier host interruption, but only as a pause:
        // the first report already produced its (at most one) action.
        if is_user_cancel(&source, &kill_reason) {
            let by = user_pause_by(&source, &kill_reason);
            return Ok(pause_decision(
                &state,
                by,
                "duplicate_user_takeover",
                now,
                &turn_id,
            ));
        }
        return Ok(none_envelope("duplicate_turn"));
    }
    match kind.as_str() {
        "user_input" => {
            let input_source = state_text(&value, "source");
            let options = field(&value, "options").unwrap_or(&Value::Null);
            let flag = |key| field(options, key).and_then(Value::as_bool) == Some(true);
            if !matches!(input_source.as_str(), "" | "direct" | "task-shell")
                || flag("system")
                || flag("unattendedSystem")
                || flag("originTrigger")
                || (flag("originContinue") && input_source != "task-shell")
                || field(options, "taskShellControl")
                    .is_some_and(|control| state_text(control, "intent") == "steer")
            {
                return Ok(none_envelope("not_ordinary_input"));
            }
            Ok(json!({
                "action": "none", "reason": "user_input_queued", "queueInput": true
            })
            .to_string())
        }
        "handoff_accepted" => {
            let mut next = state.clone();
            if let Some(object) = next.as_object_mut() {
                object.insert("retryAt".into(), Value::Null);
                object.insert("retryCategory".into(), Value::Null);
                object.insert("updatedAt".into(), json!(now));
            }
            Ok(json!({"action": "none", "reason": "handoff_accepted",
                "nextState": with_turn_end_id(next, &turn_id, now)})
            .to_string())
        }
        "settle" => {
            let settle = state_text(&value, "settle").to_uppercase();
            if settle != "D" && settle != "W" {
                return Ok(none_envelope("not_a_settle_letter"));
            }
            let backlog = field(&value, "backlogPending")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let (next_state, reset_faults) = settle_state(&state);
            let next_state = with_turn_end_id(next_state, &turn_id, now);
            // W 必须先解决等待；D 才让 FIFO 先执行。
            if settle == "D" && backlog {
                return Ok(json!({
                    "action": "none",
                    "message": "",
                    "reason": "backlog_pending",
                    "recheckAfterMs": BACKLOG_RECHECK_MS,
                    "recheckMaxAttempts": BACKLOG_RECHECK_MAX_ATTEMPTS,
                    "nextState": next_state,
                    "resetFaults": reset_faults,
                })
                .to_string());
            }
            Ok(json!({
                "action": "evaluate",
                "message": "",
                "nextState": next_state,
                "resetFaults": reset_faults,
            })
            .to_string())
        }
        // `fault` and `cancel` differ only in whether the API policy may already
        // own the retry; attribution comes first for both.
        "fault" | "cancel" => {
            if is_user_cancel(&source, &kill_reason) {
                let by = user_pause_by(&source, &kill_reason);
                return Ok(pause_decision(&state, by, "user_cancel", now, &turn_id));
            }
            if kind == "fault" {
                if handoff_pending {
                    // The reserved provider handoff owns this fault. If its
                    // durable admission fails, the host reports the fault
                    // again without this flag and the normal retry resumes.
                    return Ok(none_envelope("handoff_pending"));
                }
                if retry_scheduled {
                    // The API policy owns the retry and reuses the SAME turn:
                    // the turn has not ended, so it must not be claimed as
                    // handled. Stamping lastTurnEndId here would make the
                    // retry's real D/W/E settle look like a duplicate and strand
                    // the session with its input locked.
                    return Ok(none_envelope("policy_retry"));
                }
                return Ok(with_turn_end_decision(
                    fault_decision(&state, now, &fault_category, retry_not_before),
                    &turn_id,
                    now,
                )
                .to_string());
            }
            if is_host_cancel(&source, &kill_reason) {
                return Ok(with_turn_end_decision(
                    fault_decision(&state, now, &fault_category, retry_not_before),
                    &turn_id,
                    now,
                )
                .to_string());
            }
            Ok(pause_decision(
                &state,
                "cancel",
                "unrecognized_cancel_source",
                now,
                &turn_id,
            ))
        }
        _ => Ok(none_envelope("unknown_kind")),
    }
}

/// 调度优先级：解决等待/异常 > FIFO > 普通自动接续。
/// 等待/异常未解决时保持 FIFO 暂存，不抢占活动回合或后台等待。
///
/// FIFO 兜底（用户 2026-11-14 指示：有 FIFO 时无人值守要帮着把消息发出去）：
/// 暂存不是无限的。两种形态下值守直接采纳 FIFO 头，否则队列会永久楔死——
/// (1) E 态故障 settle 已过 `FAULT_FIFO_GRACE_MS` 仍无恢复指令（恢复注入在
///     关机竞态中丢失；宽限窗保住「先验证副作用再续跑」的正常次序）；
/// (2) 处理中字母（P/C）是死字母：既无在途 delivery（`hasActive`）也无活
///     run（调用方证明 `runActive:false`）——分类转换已随进程一起死掉，永远
///     不会再产出 D。两处都只在值守 `active` 且队列非空时发生；驱动 FIFO 头
///     本身就是恢复：下一回合的 settle 会重建干净的分类字母。
fn is_fault_recovery_message(message: &str) -> bool {
    let trimmed = message.trim_start().trim_start_matches('🔇').trim_start();
    let prefix = format!(
        "{UNATTENDED_TAG} {}",
        FAULT_INSTRUCTION
            .split('.')
            .next()
            .unwrap_or(FAULT_INSTRUCTION)
    );
    trimmed.starts_with(&prefix)
}

pub fn select_queued(input: &str) -> Result<String, String> {
    let value: Value = crate::json_lenient::from_str(input)
        .map_err(|error| format!("unattended_invalid_input: {error}"))?;
    if field(&value, "handoffProbe").and_then(Value::as_bool) == Some(true) {
        let items = field(&value, "items").and_then(Value::as_array);
        let pending = items.is_some_and(|rows| {
            rows.iter()
                .any(|item| state_text(item, "taskSource") == "auto_provider_handoff")
        });
        let fault_ids: Vec<Value> = items
            .into_iter()
            .flatten()
            .filter(|item| {
                state_text(item, "taskSource") == "continuation"
                    && is_fault_recovery_message(&state_text(item, "message"))
            })
            .filter_map(|item| field(item, "id").cloned())
            .collect();
        return Ok(json!({"handoffPending": pending, "faultEntryIds": fault_ids}).to_string());
    }
    let state = field(&value, "state").cloned().unwrap_or(Value::Null);
    let now = int_value(field(&value, "now")).unwrap_or(0);
    let deadline = int_value(field(&state, "deadlineAt")).unwrap_or(0);
    let cls = state_text(&value, "classifyState");
    let has_active = field(&value, "hasActive").and_then(Value::as_bool) == Some(true);
    // A processing letter with neither a staged delivery nor a live run is a
    // dead leftover (its classify transition died with the process). Absent or
    // `true` `runActive` fails closed: a resident run may own the letter.
    let dead_letter = matches!(cls.as_str(), "P" | "C")
        && !has_active
        && field(&value, "runActive").and_then(Value::as_bool) == Some(false);
    if state_text(&state, "status") != "active"
        || (deadline > 0 && now >= deadline)
        || has_active
        || (!matches!(cls.as_str(), "D" | "W" | "E") && !dead_letter)
    {
        return Ok(json!({ "handled": false }).to_string());
    }
    let items = field(&value, "items").and_then(Value::as_array);
    let automatic = |item: &&Value| {
        field(item, "unattendedSystem").and_then(Value::as_bool) == Some(true)
            || state_text(item, "message")
                .trim_start()
                .trim_start_matches('🔇')
                .trim_start()
                .starts_with(UNATTENDED_TAG)
    };
    let pending_id = state_text(&value, "pendingRequestId");
    // D pushes the FIFO head. E pushes it too once the fault settle is older
    // than FAULT_FIFO_GRACE_MS and no recovery entry arrived: the turn that
    // would produce D is gone, so staging the FIFO would wedge it forever.
    // W keeps waiting on its human question; a dead P/C letter (admitted by the
    // gate above) has no live turn to wait for and pushes immediately.
    // Legacy E states settled before `lastSettleAt` existed still carry the
    // fault's birth time in `updatedAt` (every state rebuild stamps it), so a
    // queue wedged by the old build unwedges on the first boot of this build
    // instead of failing closed forever. Only a state with neither timestamp
    // keeps waiting.
    let settled_at = int_value(field(&state, "lastSettleAt"))
        .or_else(|| int_value(field(&state, "updatedAt")))
        .unwrap_or(0);
    // A durable retry owns recovery through backoff and asynchronous admission.
    // Only a fault without that owner can age into the ordinary FIFO.
    let pending_retry = int_value(field(&state, "retryAt")).unwrap_or(0) > 0;
    let fault_orphan = cls == "E"
        && !pending_retry
        && settled_at > 0
        && now.saturating_sub(settled_at) >= FAULT_FIFO_GRACE_MS;
    let waiting = match cls.as_str() {
        "D" => false,
        "E" => !fault_orphan,
        _ => !dead_letter,
    } || !pending_id.is_empty();
    let selected = items.and_then(|items| {
        // Explicit user "insert_queued" (`priority: true`) always takes over
        // immediately, including overriding an open question stamped in
        // `userInputOverrideId` or breaking out of an E fault-backoff window.
        let user_priority = items.iter().find(|item| {
            field(item, "priority").and_then(Value::as_bool) == Some(true)
                && (pending_id.is_empty()
                    || state_text(item, "userInputOverrideId") == pending_id
                    || (state_text(item, "workKind") == "answer"
                        && state_text(item, "requestId") == pending_id))
        });
        if user_priority.is_some() {
            return user_priority;
        }
        // An already admitted provider handoff is this fault's recovery, not
        // ordinary FIFO work. Never use it to answer an outstanding question.
        let handoff = if pending_id.is_empty() && state_text(&value, "classifyState") == "E" {
            items
                .iter()
                .find(|item| state_text(item, "taskSource") == "auto_provider_handoff")
        } else {
            None
        };
        if handoff.is_some() {
            return handoff;
        }
        items
            .iter()
            .find(|item| {
                // 关联问题的回答和明确的恢复消息优先，不能被普通自动接续冒充。
                (!pending_id.is_empty()
                    && state_text(item, "workKind") == "answer"
                    && state_text(item, "requestId") == pending_id)
                    || field(item, "unattendedRecovery").and_then(Value::as_bool) == Some(true)
                    || (automatic(item) && state_text(item, "workKind") == "answer")
                    || is_fault_recovery_message(&state_text(item, "message"))
            })
            .or_else(|| {
                if waiting {
                    None
                } else {
                    items
                        .iter()
                        .find(|item| !automatic(item))
                        .or_else(|| items.first())
                }
            })
    });
    Ok(json!({ "handled": true,
        "entryId": selected.and_then(|item| field(item, "id")).cloned().unwrap_or(Value::Null)
    })
    .to_string())
}
