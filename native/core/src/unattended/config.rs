use super::*;

/// The one marker every supervisor-inserted message carries. Bilingual and
/// language-agnostic so history, classify and both UIs can recognise it; the
/// addon exports it (`unattendedTag`) and Web/Flutter hard-code the same literal.
pub const UNATTENDED_TAG: &str = "[无人值守 Unattended]";

pub const MAX_GOAL_CHARS: usize = 2000;
pub const MAX_CRITERIA: usize = 12;
pub const MAX_CRITERION_CHARS: usize = 300;
/// Wall-clock supervision budget. `maxDurationMinutes` replaces the old round
/// budget; out-of-range values are clamped, never rejected.
pub const MAX_DURATION_DEFAULT: i64 = 120;
pub const MAX_DURATION_MIN: i64 = 5;
pub const MAX_DURATION_LIMIT: i64 = 1440;
pub const MS_PER_MINUTE: i64 = 60_000;
/// An `update` whose recomputed deadline already passed is clamped this far ahead.
pub const EXPIRY_CLAMP_MS: i64 = 60_000;
pub const HISTORY_MAX: usize = 10;
pub const STALL_LIMIT: u32 = 3;
pub const AUX_FAILURE_LIMIT: u32 = 2;
/// Backoff before the next automatic continuation after `n` consecutive faults
/// (index `n - 1`; `n >= 6` uses the last entry). A fault streak never gives up
/// on its own: only the wall-clock deadline (`deadlineAt`) bounds recovery.
pub const FAULT_BACKOFF_MS: [i64; 6] = [0, 60_000, 120_000, 300_000, 600_000, 900_000];

/// How long an E fault keeps the FIFO staged waiting for the supervisor's
/// recovery injection before the supervisor adopts the FIFO head itself (the
/// injection can be lost to the shutdown race; without this floor the queue
/// wedges forever — user direction 2026-11-14).
pub const FAULT_FIFO_GRACE_MS: i64 = 15_000;
/// API-error categories a human must fix: retrying cannot help, so the
/// supervisor stops immediately and names the cause instead of burning the
/// deadline. Chosen conservatively from the categories in
/// `api_error_policy.rs` (auth/credential, permission, billing/balance,
/// invalid request/model, adapter/CLI configuration). Everything else —
/// including rate limits, transient upstream errors, timeouts, context limits,
/// tool protocol errors and `unknown` — is retried with backoff.
pub const NON_RECOVERABLE_FAULT_CATEGORIES: [&str; 4] = [
    "authentication_permission",
    "billing_quota",
    "invalid_request_model",
    "adapter_configuration",
];
/// Fault categories driven by capacity (rate limits, transient upstream,
/// network/timeouts, preparation failures). They set `retryCategory` to
/// `capacity` so the UI can word the wait as a provider/quota outage; every
/// other recoverable fault is `fault`.
pub const CAPACITY_FAULT_CATEGORIES: [&str; 6] = [
    "rate_limit",
    "provider_transient",
    "network",
    "timeout",
    "preparation_failed",
    "candidate_pool_exhausted",
];

pub(super) const MAX_REASON_CHARS: usize = 1000;
pub(super) const MAX_INSTRUCTION_CHARS: usize = 4000;
pub(super) const MAX_HUMAN_REASON_CHARS: usize = 1000;
pub(super) const MAX_ANSWER_CHARS: usize = 4000;
pub(super) const MAX_LAST_OUTPUT_CHARS: usize = 8000;
pub(super) const MAX_RECENT_MESSAGES: usize = 8;
pub(super) const MAX_RECENT_MESSAGE_CHARS: usize = 1500;
pub(super) const MAX_PENDING_OPTIONS: usize = 12;
pub(super) const MAX_PENDING_OPTION_CHARS: usize = 300;
pub(super) const MAX_PROMPT_HISTORY: usize = HISTORY_MAX;

/// 判定因 FIFO 积压让位后，宿主复查队列的间隔与最多次数。
/// 让位假设「积压里的消息会自己跑出一个 D 再触发判定」；当积压项其实是
/// 已执行过却没出队的残留项时，它被清掉后不会再有回合结束事件，会话就此停住。
/// 复查只在积压消失且没有回合在跑时补一次判定，次数用尽后交还给人工。
pub(super) const BACKLOG_RECHECK_MS: i64 = 15_000;
pub(super) const BACKLOG_RECHECK_MAX_ATTEMPTS: i64 = 120;

/// The fault-E instruction. It deliberately only asks to resume and verify;
/// redoing side effects is exactly what a retry must not do blindly.
pub(super) const FAULT_INSTRUCTION: &str = "The previous turn was interrupted by an upstream fault. Resume from \
where it stopped: first verify the current state (files, running commands, partial results) and which \
side effects already happened, then continue. Never redo writes, commits or external calls that may \
already have completed.";

pub const STATUSES: [&str; 6] = [
    "active",
    "achieved",
    "needs_human",
    "exhausted",
    "stopped",
    "error",
];
pub const VERDICTS: [&str; 3] = ["achieved", "continue", "needs_human"];

// ── small helpers ───────────────────────────────────────────────────────────

pub(super) fn clamp_text(value: &str, max: usize) -> String {
    utf16_truncate(js_trim(value), max)
}

pub(super) fn value_text(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Bool(true)) => "true".to_string(),
        Some(Value::Bool(false)) => String::new(),
        Some(Value::Number(number)) => number.to_string(),
        Some(_) => String::new(),
    }
}

pub(super) fn field<'a>(container: &'a Value, key: &str) -> Option<&'a Value> {
    container.as_object().and_then(|object| object.get(key))
}

pub(super) fn int_value(value: Option<&Value>) -> Option<i64> {
    match value {
        Some(Value::Number(number)) => number.as_i64().or_else(|| {
            let float = number.as_f64()?;
            if float.is_finite() && float.fract() == 0.0 {
                Some(float as i64)
            } else {
                None
            }
        }),
        Some(Value::String(text)) => {
            let trimmed = js_trim(text);
            if trimmed.is_empty() {
                return None;
            }
            trimmed.parse::<i64>().ok().or_else(|| {
                // `parseInt('12abc')` used to accept the prefix.
                let digits: String = trimmed
                    .chars()
                    .take_while(|c| c.is_ascii_digit() || *c == '-' || *c == '+')
                    .collect();
                digits.parse::<i64>().ok()
            })
        }
        Some(Value::Bool(true)) => Some(1),
        Some(Value::Bool(false)) => Some(0),
        _ => None,
    }
}

pub(super) fn u32_value(value: Option<&Value>) -> u32 {
    int_value(value).unwrap_or(0).max(0) as u32
}

/// Default 120 minutes, clamped to `[5, 1440]`. Legacy `maxRounds` is never read.
pub(super) fn clamp_duration_minutes(value: Option<&Value>) -> i64 {
    int_value(value)
        .unwrap_or(MAX_DURATION_DEFAULT)
        .clamp(MAX_DURATION_MIN, MAX_DURATION_LIMIT)
}

/// Collapse whitespace and casefold — the equality used by the stall guard.
pub(super) fn normalized_instruction(text: &str) -> String {
    js_trim(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Remove any marker the Aux model produced itself. The tag is added by code,
/// never by the model, so an emitted one must not be duplicated.
pub fn strip_tag(text: &str) -> String {
    js_trim(&text.replace(UNATTENDED_TAG, " ")).to_string()
}

pub(super) fn clean_text(value: Option<&Value>, max: usize) -> String {
    clamp_text(&strip_tag(&value_text(value)), max)
}

pub(super) fn parse_verdict_from_value(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let verdict = object
        .get("verdict")
        .and_then(Value::as_str)
        .map(|text| js_trim(text).to_lowercase())?;
    if !VERDICTS.contains(&verdict.as_str()) {
        return None;
    }
    let reason = clean_text(object.get("reason"), MAX_REASON_CHARS);
    let next_instruction = clean_text(object.get("nextInstruction"), MAX_INSTRUCTION_CHARS);
    let human_reason = clean_text(object.get("humanReason"), MAX_HUMAN_REASON_CHARS);
    let answer = clean_text(object.get("answer"), MAX_ANSWER_CHARS);
    if verdict == "continue" && next_instruction.is_empty() {
        // A "continue" with no instruction cannot drive the session; treating
        // it as a valid verdict would burn a round and inject nothing.
        return None;
    }
    let mut out = Map::new();
    out.insert("verdict".to_string(), Value::String(verdict));
    out.insert("reason".to_string(), Value::String(reason));
    out.insert(
        "nextInstruction".to_string(),
        Value::String(next_instruction),
    );
    out.insert("humanReason".to_string(), Value::String(human_reason));
    out.insert("answer".to_string(), Value::String(answer));
    Some(Value::Object(out))
}

// ── normalizeConfig ─────────────────────────────────────────────────────────

/// Clamp a start/update config. Returns `{ ok:true, config }` or
/// `{ ok:false, error:'goal_required' }`.
pub fn normalize_config(input: &str) -> Result<String, String> {
    let value: Value = crate::json_lenient::from_str(input)
        .map_err(|error| format!("unattended_invalid_input: {error}"))?;
    let goal = clamp_text(&value_text(field(&value, "goal")), MAX_GOAL_CHARS);
    let mut criteria = Vec::new();
    if let Some(items) = field(&value, "criteria").and_then(Value::as_array) {
        for item in items {
            let text = clamp_text(&value_text(Some(item)), MAX_CRITERION_CHARS);
            if !text.is_empty() && !criteria.contains(&Value::String(text.clone())) {
                criteria.push(Value::String(text));
                if criteria.len() >= MAX_CRITERIA {
                    break;
                }
            }
        }
    }
    let max_duration = clamp_duration_minutes(field(&value, "maxDurationMinutes"));
    if goal.is_empty() {
        return Ok(json!({ "ok": false, "error": "goal_required" }).to_string());
    }
    Ok(json!({
        "ok": true,
        "config": { "goal": goal, "criteria": criteria, "maxDurationMinutes": max_duration },
    })
    .to_string())
}

// ── wall-clock deadline math ────────────────────────────────────────────────

/// Clamp `{maxDurationMinutes}` → `{maxDurationMinutes}` (default 120, 5..1440).
pub fn clamp_duration(input: &str) -> Result<String, String> {
    let value: Value = crate::json_lenient::from_str(input)
        .map_err(|error| format!("unattended_invalid_input: {error}"))?;
    Ok(json!({ "maxDurationMinutes": clamp_duration_minutes(field(&value, "maxDurationMinutes")) }).to_string())
}

/// Arm a supervision deadline.
///
/// Input `{startedAt?, maxDurationMinutes?, now}`. `startedAt` defaults to
/// `now` (a fresh `start`/`resume`); an `update` passes the ORIGINAL
/// `startedAt` so only the duration moves the deadline. When the computed
/// deadline is already past it is clamped to `now + 1 minute` and `clamped` is
/// true so the host can note it in the trace.
///
/// Output `{startedAt, deadlineAt, maxDurationMinutes, clamped}`.
pub fn arm_deadline(input: &str) -> Result<String, String> {
    let value: Value = crate::json_lenient::from_str(input)
        .map_err(|error| format!("unattended_invalid_input: {error}"))?;
    let now = int_value(field(&value, "now")).unwrap_or(0).max(0);
    let started_at = int_value(field(&value, "startedAt"))
        .map(|value| value.max(0))
        .unwrap_or(now);
    let minutes = clamp_duration_minutes(field(&value, "maxDurationMinutes"));
    let mut deadline_at = started_at.saturating_add(minutes.saturating_mul(MS_PER_MINUTE));
    let mut clamped = false;
    if deadline_at <= now {
        deadline_at = now.saturating_add(EXPIRY_CLAMP_MS);
        clamped = true;
    }
    Ok(json!({
        "startedAt": started_at,
        "deadlineAt": deadline_at,
        "maxDurationMinutes": minutes,
        "clamped": clamped,
    })
    .to_string())
}

/// `{deadlineAt?, now}` → `{expired}`. A missing/null/zero deadline is never
/// expired (legacy or non-active records).
pub fn deadline_expired(input: &str) -> Result<String, String> {
    let value: Value = crate::json_lenient::from_str(input)
        .map_err(|error| format!("unattended_invalid_input: {error}"))?;
    let now = int_value(field(&value, "now")).unwrap_or(0);
    let deadline_at = int_value(field(&value, "deadlineAt")).unwrap_or(0);
    Ok(json!({ "expired": deadline_at > 0 && now >= deadline_at }).to_string())
}
