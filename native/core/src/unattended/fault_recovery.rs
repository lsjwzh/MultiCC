use super::*;

/// Immediate fault (E) continuation, without an Aux call.
///
/// After the API-error policy has finished with an E — it either scheduled its
/// own retry (the caller must then do nothing) or gave up — the supervisor keeps
/// the goal moving with a fixed instruction. It increments the informational
/// `rounds` counter (there is no round budget; expiry is wall-clock) and never
/// replays side effects.
///
/// A fault streak is **never** capped: recoverable faults back off
/// (`FAULT_BACKOFF_MS`) and continue, bounded only by the wall-clock deadline.
/// Categories a human must fix (`NON_RECOVERABLE_FAULT_CATEGORIES`) stop
/// immediately with the cause in the message. A retry later than `deadlineAt`
/// also stops (`retry_past_deadline`), because it could never run in time.
///
/// Input: `{state, now, faultCategory?, retryNotBefore?}`. Returns
/// `{nextState, action, message, retryAt, retryCategory, faults, reason}` with
/// action `fault_continue` (delay 0, inject now) | `fault_wait` (delay > 0,
/// armed by the host timer) | `needs_human | none`.
pub fn decide_fault(input: &str) -> Result<String, String> {
    let value: Value = crate::json_lenient::from_str(input)
        .map_err(|error| format!("unattended_invalid_input: {error}"))?;
    let state = field(&value, "state").cloned().unwrap_or_else(|| json!({}));
    let now = int_value(field(&value, "now")).unwrap_or(0);
    let fault_category = state_text(&value, "faultCategory");
    let retry_not_before = int_value(field(&value, "retryNotBefore"));
    if state_text(&state, "status") != "active" {
        return Ok(json!({
            "nextState": state,
            "action": "none",
            "message": "",
        })
        .to_string());
    }
    Ok(fault_decision(&state, now, &fault_category, retry_not_before).to_string())
}

/// Whether a restarted supervisor must re-drive a session whose last settle it
/// already recorded but whose continuation never landed.
///
/// A graceful shutdown can cancel the running turn, let the settle write
/// `lastSettleAt`, and then close the delivery boundary before the continuation
/// is admitted. The restart watermark then treats that settle as handled, so
/// nothing owns the session: no turn runs, nothing is queued and no `retryAt`
/// is armed — the supervisor sits `active` until the deadline. This decision
/// names exactly that shape; the caller replays the fault turn end, so every
/// recovery rule (backoff, non-recoverable categories, deadline) stays in
/// [`decide_turn_end`].
///
/// Input: `{ state, classifyState, runActive, queued, now }`.
/// Answer: `{ recover, reason }`.
pub fn boot_recover(input: &str) -> Result<String, String> {
    let value: Value = crate::json_lenient::from_str(input)
        .map_err(|error| format!("unattended_invalid_input: {error}"))?;
    let state = field(&value, "state").cloned().unwrap_or_else(|| json!({}));
    let answer = |recover: bool, reason: &str| json!({ "recover": recover, "reason": reason });
    if state_text(&state, "status") != "active" {
        return Ok(answer(false, "not_active").to_string());
    }
    if field(&state, "retryAt").is_some_and(|at| !at.is_null()) {
        return Ok(answer(false, "retry_pending").to_string());
    }
    if field(&value, "runActive").and_then(Value::as_bool) == Some(true) {
        return Ok(answer(false, "run_active").to_string());
    }
    if field(&value, "queued").and_then(Value::as_bool) == Some(true) {
        return Ok(answer(false, "delivery_queued").to_string());
    }
    // Only an API-error turn end (E) is unambiguously unfinished: D is done,
    // C/P own a live turn, W/B wait for a human or a background job.
    if !state_text(&value, "classifyState").eq_ignore_ascii_case("E") {
        return Ok(answer(false, "not_faulted").to_string());
    }
    let now = int_value(field(&value, "now")).unwrap_or(0);
    let deadline_at = int_value(field(&state, "deadlineAt")).unwrap_or(0);
    if deadline_at > 0 && now >= deadline_at {
        return Ok(answer(false, "expired").to_string());
    }
    Ok(answer(true, "fault_after_restart").to_string())
}

/// The fixed recovery instruction. Exported so the host builds exactly the same
/// message and can recognise it when picking the next queued item.
pub fn fault_instruction() -> String {
    FAULT_INSTRUCTION.to_string()
}

/// `Number(value)` for the fields a probe carries (epoch milliseconds).
pub(super) fn number_value(value: Option<&Value>) -> f64 {
    match value {
        None => f64::NAN,
        Some(Value::Null) => 0.0,
        Some(Value::Bool(flag)) => f64::from(u8::from(*flag)),
        Some(Value::Number(number)) => number.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(text)) => crate::js::js_string_to_number(text),
        Some(_) => f64::NAN,
    }
}

/// Whether a rejected delivery keeps its outbox retry budget.
///
/// Request: `{ unattendedStatus, unattendedStatusAtStart, probe, startedAt }`. Answer:
/// `{ retryable, reason }`.
///
/// A rejected delivery is normally retried. When an unattended supervisor is
/// `active` and this very attempt was persisted and then aborted before the
/// runner took over — probe `known`, not `handedOff`, stamped at or after
/// `startedAt` — the supervisor's fault retry is the one driver: a durable
/// outbox retry would race it and re-execute the same persisted turn.
///
/// The freshness window matters: the probe is written by the PREVIOUS attempt
/// too, so only a probe stamped after this attempt started proves that THIS
/// call is the one that failed before handoff. An old probe plus a failure from
/// an earlier gate (background work, admission reject) stays retryable.
pub fn delivery_retry_decision(input: &str) -> Result<String, String> {
    let value: Value = crate::json_lenient::from_str(input)
        .map_err(|error| format!("unattended_invalid_input: {error}"))?;
    let retry = |reason: &str| json!({ "retryable": true, "reason": reason });
    // Ownership is fixed at admission, not only at the later rejection: the
    // failed turn can itself change the supervisor to needs_human or paused.
    if value_text(field(&value, "unattendedStatus")) != "active"
        && value_text(field(&value, "unattendedStatusAtStart")) != "active"
    {
        return Ok(retry("unattended_inactive").to_string());
    }
    // `!!probe`
    let Some(probe) = field(&value, "probe").and_then(Value::as_object) else {
        let reason = if field(&value, "probe").is_none_or(Value::is_null) {
            "probe_unavailable"
        } else {
            // A truthy non-object has no readable facts.
            "probe_unknown"
        };
        return Ok(retry(reason).to_string());
    };
    // `probe.known === true`
    if probe.get("known") != Some(&Value::Bool(true)) {
        return Ok(retry("probe_unknown").to_string());
    }
    // `probe.handedOff === false`
    if probe.get("handedOff") != Some(&Value::Bool(false)) {
        return Ok(retry("runner_handed_off").to_string());
    }
    // `Number(probe.at) >= startedAt`
    let started_at = number_value(field(&value, "startedAt"));
    if number_value(probe.get("at")) >= started_at {
        Ok(
            json!({ "retryable": false, "reason": "preparation_failed_before_handoff" })
                .to_string(),
        )
    } else {
        Ok(retry("probe_stale").to_string())
    }
}

/// Whether the persisted unattended state may be cleared, and whether there is
/// nothing to do.
///
/// Request: `{ status }` (absent or null when the session has no record).
/// Answer: `{ allowed, noop }`; while the supervisor is `active`:
/// `{ allowed: false, noop: false, code: "invalid_state" }` — pause first.
///
/// Clearing a terminal state is idempotent: the host deletes
/// `record.unattended`, so a second call sees no state and answers `noop`.
/// Any non-`active` status is clearable, including a corrupt status on a legacy
/// record — an unreadable terminal state must never become undeletable.
pub fn decide_clear(input: &str) -> Result<String, String> {
    let value: Value = crate::json_lenient::from_str(input)
        .map_err(|error| format!("unattended_invalid_input: {error}"))?;
    let status = value_text(field(&value, "status"));
    if status.is_empty() {
        return Ok(json!({ "allowed": true, "noop": true }).to_string());
    }
    if status == "active" {
        return Ok(json!({
            "allowed": false,
            "noop": false,
            "code": "invalid_state",
        })
        .to_string());
    }
    Ok(json!({ "allowed": true, "noop": false }).to_string())
}

/// Delay before the next continuation after `faults` consecutive faults:
/// `1 → 0`, `2 → 60s`, `3 → 120s`, `4 → 300s`, `5 → 600s`, `n >= 6 → 900s`.
pub(super) fn fault_backoff_ms(faults: u32) -> i64 {
    if faults <= 1 {
        return 0;
    }
    let index = (faults as usize - 1).min(FAULT_BACKOFF_MS.len() - 1);
    FAULT_BACKOFF_MS[index]
}

pub(super) fn fault_category_is(category: &str, table: &[&str]) -> bool {
    table.contains(&category)
}

pub(super) fn non_recoverable_message(category: &str) -> String {
    match category {
        "authentication_permission" => {
            "无人值守已停止自动续接：上游鉴权或权限错误，重试无法恢复。请更新账户/凭据后手动继续。"
        }
        "billing_quota" => {
            "无人值守已停止自动续接：账户余额或额度不足。请充值或更换线路后手动继续。"
        }
        "invalid_request_model" => {
            "无人值守已停止自动续接：请求或模型配置无效。请修正模型/参数后手动继续。"
        }
        "adapter_configuration" => {
            "无人值守已停止自动续接：适配器或 CLI 配置有误。请修正配置后手动继续。"
        }
        _ => "无人值守已停止自动续接：遇到需要人工处理的上游错误。请检查后手动继续。",
    }
    .to_string()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn fault_state(
    state: &Value,
    status: &str,
    rounds: i64,
    now: i64,
    verdict: Option<&Value>,
    history: Vec<Value>,
    entry: Value,
    stall: StallCounts,
    retry: Option<(i64, &str)>,
) -> Value {
    let mut next = build_state(
        state,
        status,
        rounds,
        now,
        verdict,
        capped_history(history, entry),
        stall,
    );
    if let (Some(object), Some((at, category))) = (next.as_object_mut(), retry) {
        // Replacing an existing key keeps its canonical position in the map.
        object.insert("retryAt".to_string(), json!(at));
        object.insert("retryCategory".to_string(), json!(category));
    }
    next
}

/// The shared fault policy (callers have already checked `status == "active"`).
pub(super) fn fault_decision(
    state: &Value,
    now: i64,
    fault_category: &str,
    retry_not_before: Option<i64>,
) -> Value {
    let rounds = int_value(field(state, "rounds")).unwrap_or(0).max(0);
    let stall = field(state, "stall").cloned().unwrap_or_else(|| json!({}));
    let same_instruction = u32_value(field(&stall, "sameInstruction"));
    let aux_failures = u32_value(field(&stall, "auxFailures"));
    let faults = u32_value(field(&stall, "consecutiveFaults")).saturating_add(1);
    let history = copy_history(state);
    let previous = priority_verdict(state);
    let counts = || StallCounts {
        same_instruction,
        aux_failures,
        consecutive_faults: faults,
    };
    let deadline = int_value(field(state, "deadlineAt")).unwrap_or(0);
    let category = js_trim(fault_category).to_lowercase();
    let retry_category = if fault_category_is(&category, &CAPACITY_FAULT_CATEGORIES) {
        "capacity"
    } else {
        "fault"
    };
    let entry =
        |verdict: &str, reason: &str| json!({ "at": now, "verdict": verdict, "reason": reason });

    // A human-only cause: stop now and say what must be fixed.
    if fault_category_is(&category, &NON_RECOVERABLE_FAULT_CATEGORIES) {
        let next_state = fault_state(
            state,
            "needs_human",
            rounds,
            now,
            previous.as_ref(),
            history,
            entry("needs_human", "non_recoverable_fault"),
            counts(),
            None,
        );
        return json!({
            "nextState": next_state,
            "action": "needs_human",
            "message": non_recoverable_message(&category),
            "reason": "non_recoverable_fault",
            "faults": faults,
            "faultCategory": category,
            "retryAt": Value::Null,
            "retryCategory": Value::Null,
        });
    }

    // Backoff on the streak, pushed out further by a known provider unblock time
    // (rate-limit reset / parked Auto candidate). Never earlier than `now`.
    let delay = fault_backoff_ms(faults);
    let mut retry_at = now.saturating_add(delay);
    if let Some(not_before) = retry_not_before {
        if not_before > retry_at {
            retry_at = not_before;
        }
    }
    let delayed = retry_at > now;

    // A retry at/after the deadline can never run inside the budget.
    if delayed && deadline > 0 && retry_at >= deadline {
        let next_state = fault_state(
            state,
            "needs_human",
            rounds,
            now,
            previous.as_ref(),
            history,
            entry("needs_human", "retry_past_deadline"),
            counts(),
            None,
        );
        return json!({
            "nextState": next_state,
            "action": "needs_human",
            "message": "无人值守已停止自动续接：上游预计恢复时间已晚于无人值守截止时间，重试已无法在期限内执行。请检查提供方/网络后手动继续。",
            "reason": "retry_past_deadline",
            "faults": faults,
            "faultCategory": category,
            "retryAt": retry_at,
            "retryCategory": Value::Null,
            "deadlineAt": deadline,
        });
    }

    if delayed {
        let next_state = fault_state(
            state,
            "active",
            rounds + 1,
            now,
            previous.as_ref(),
            history,
            entry("continue", "fault_wait"),
            counts(),
            Some((retry_at, retry_category)),
        );
        return json!({
            "nextState": next_state,
            "action": "fault_wait",
            "message": "",
            "reason": "fault_wait",
            "faults": faults,
            "faultCategory": category,
            "retryAt": retry_at,
            "retryCategory": retry_category,
        });
    }

    let next_state = fault_state(
        state,
        "active",
        rounds + 1,
        now,
        previous.as_ref(),
        history,
        entry("continue", "fault_continue"),
        counts(),
        None,
    );
    json!({
        "nextState": next_state,
        "action": "fault_continue",
        "message": format!("{UNATTENDED_TAG} {FAULT_INSTRUCTION}"),
        "reason": "fault_continue",
        "faults": faults,
        "faultCategory": category,
        "retryAt": Value::Null,
        "retryCategory": Value::Null,
    })
}
