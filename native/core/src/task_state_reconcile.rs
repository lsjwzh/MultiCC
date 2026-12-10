//! Pure, I/O-free reconciliation of a session's persisted `taskState` against
//! authoritative orchestration schedule truth, work-category facts, live active
//! execution state, and chat history assistant timestamps.

use crate::js::JsValue;
use crate::orchestration_store::SessionScheduleTruth;
use serde_json::{json, Map, Value};

fn valid_classify_letter_str(s: &str) -> Option<&'static str> {
    match s {
        "P" => Some("P"),
        "D" => Some("D"),
        "W" => Some("W"),
        "B" => Some("B"),
        "E" => Some("E"),
        _ => None,
    }
}

fn valid_classify_letter(v: Option<&Value>) -> Option<&'static str> {
    v.and_then(Value::as_str)
        .and_then(valid_classify_letter_str)
}

fn letter_to_run_state(letter: &str) -> &'static str {
    match letter {
        "P" => "running",
        "D" => "succeeded",
        "W" => "waiting",
        "B" => "background",
        "E" => "error",
        _ => "idle",
    }
}

fn normalize_run_state_str(s: &str) -> Option<&'static str> {
    match s {
        "running" => Some("running"),
        "queued" => Some("queued"),
        "succeeded" | "done" | "completed" => Some("succeeded"),
        "waiting" => Some("waiting"),
        "background" => Some("background"),
        "error" => Some("error"),
        "idle" => Some("idle"),
        _ => None,
    }
}

fn finite_positive_f64(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(n) => n.as_f64().filter(|x| x.is_finite() && *x > 0.0),
        Value::String(s) => s
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|x| x.is_finite() && *x > 0.0),
        _ => None,
    }
}

fn finite_positive_js_f64(value: Option<&JsValue>) -> Option<f64> {
    match value? {
        JsValue::Number(n) | JsValue::Date(n) if n.is_finite() && *n > 0.0 => Some(*n),
        JsValue::String(s) => {
            let n = crate::js::string_to_number(s);
            (n.is_finite() && n > 0.0).then_some(n)
        }
        _ => None,
    }
}

fn is_empty_or_null(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.is_empty(),
        _ => false,
    }
}

fn is_meaningful_work_category_field(key: &str, value: &Value) -> bool {
    if value.is_null() {
        return false;
    }
    if let Some(s) = value.as_str() {
        if s.is_empty() {
            return false;
        }
        if key == "phase" && s == "idle" {
            return false;
        }
    }
    true
}

/// Returns true only when `taskState` represents an explicit user-initiated
/// cancellation (`cancelledAt` set, no `apiError`, and `cancelReason` is either
/// `"user_cancelled"` or absent for legacy manual-cancel records).
/// Non-user interruptions (such as `"server_restart"` or `"provider_cancelled"`)
/// are faults and must resolve to `runState = "error"`, not `"idle"`.
fn is_user_cancelled_task_state(state: &Map<String, Value>) -> bool {
    let has_cancelled_at = state
        .get("cancelledAt")
        .is_some_and(|v| !v.is_null() && v != &Value::Bool(false));
    if !has_cancelled_at {
        return false;
    }
    if state.get("apiError").is_some_and(|v| !v.is_null()) {
        return false;
    }
    match state
        .get("cancelReason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None | Some("user_cancelled") => true,
        Some(_) => false,
    }
}

fn apply_classify_override(state: &mut Map<String, Value>, letter: &'static str, at: f64) {
    state.insert("classifyState".into(), Value::String(letter.into()));
    if at > 0.0 {
        state.insert("classifyUpdatedAt".into(), json!(at));
    }
    let cancelled_e = letter == "E" && is_user_cancelled_task_state(state);
    let next_run_state = if cancelled_e {
        "idle"
    } else {
        letter_to_run_state(letter)
    };
    state.insert("runState".into(), Value::String(next_run_state.into()));
    if letter != "E" {
        state.insert("apiError".into(), Value::Null);
        state.insert("cancelledAt".into(), Value::Null);
        state.insert("cancelReason".into(), Value::Null);
        if letter == "D" {
            state.insert("phase".into(), Value::String("idle".into()));
            if at > 0.0 {
                if finite_positive_f64(state.get("endedAt")).unwrap_or(0.0) < at {
                    state.insert("endedAt".into(), json!(at));
                }
                if finite_positive_f64(state.get("lastTurnEndedAt")).unwrap_or(0.0) < at {
                    state.insert("lastTurnEndedAt".into(), json!(at));
                }
            }
        }
    }
}

pub fn reconcile_task_state(
    persisted: Option<&Value>,
    schedule: Option<&SessionScheduleTruth>,
    work_category: Option<&Value>,
    live_active: bool,
    latest_success_assistant_ts: Option<f64>,
) -> Value {
    let persisted_obj = persisted.and_then(Value::as_object);
    let work_category_obj = work_category.and_then(Value::as_object);
    let has_work_category_info = work_category_obj.is_some_and(|obj| {
        valid_classify_letter(obj.get("classifyState")).is_some()
            || obj
                .iter()
                .any(|(k, v)| k != "classifyState" && is_meaningful_work_category_field(k, v))
    });

    if persisted_obj.is_none() && schedule.is_none() && !has_work_category_info && !live_active {
        return Value::Null;
    }

    // 1. Start from persisted object (or empty object) and record persisted_at.
    let mut state = persisted_obj.cloned().unwrap_or_default();
    let persisted_classify = valid_classify_letter(state.get("classifyState"));
    let persisted_at = [
        finite_positive_f64(state.get("classifyUpdatedAt")),
        finite_positive_f64(state.get("apiError").and_then(|v| v.get("at"))),
        finite_positive_f64(state.get("endedAt")),
        finite_positive_f64(state.get("lastTurnEndedAt")),
    ]
    .into_iter()
    .flatten()
    .fold(0.0_f64, f64::max);

    // 2. Reference work_category only for missing fields or valid classifyState,
    //    never overwriting existing non-empty fields with empty/null/idle placeholders.
    if let Some(wc) = work_category_obj {
        for (key, value) in wc {
            if key == "classifyState" || key == "runState" {
                continue;
            }
            if !is_meaningful_work_category_field(key, value) {
                if key == "phase"
                    && value.as_str() == Some("idle")
                    && is_empty_or_null(state.get(key))
                {
                    state.insert(key.clone(), value.clone());
                }
                continue;
            }
            if is_empty_or_null(state.get(key)) {
                state.insert(key.clone(), value.clone());
            }
        }
        if let Some(wc_letter) = valid_classify_letter(wc.get("classifyState")) {
            let wc_at = [
                finite_positive_f64(wc.get("classifyUpdatedAt")),
                finite_positive_f64(wc.get("endedAt")),
                finite_positive_f64(wc.get("lastTurnEndedAt")),
            ]
            .into_iter()
            .flatten()
            .fold(0.0_f64, f64::max);
            let should_apply_wc = valid_classify_letter(state.get("classifyState")).is_none()
                || wc_at > persisted_at
                || (persisted_classify == Some("E")
                    && wc_letter != "E"
                    && wc_at > 0.0
                    && wc_at >= persisted_at);
            if should_apply_wc {
                apply_classify_override(&mut state, wc_letter, wc_at);
            }
        }
    }

    // 3. Derive authoritative (letter, at) from live_active and schedule.
    let schedule_active = live_active
        || schedule.is_some_and(|s| {
            s.has_active
                || matches!(
                    s.state.as_deref(),
                    Some("running" | "starting" | "assessing")
                )
        });
    let authoritative: Option<(&'static str, f64)> = if schedule_active {
        let max_at = schedule
            .into_iter()
            .flat_map(|s| {
                [s.active_started_at, s.updated_at, s.classify_state_at]
                    .into_iter()
                    .flatten()
            })
            .filter(|x| x.is_finite() && *x > 0.0)
            .fold(None::<f64>, |acc, x| Some(acc.map_or(x, |a| a.max(x))));
        let at = match max_at {
            Some(at) => at,
            None if live_active => persisted_at + 1.0,
            None => 0.0,
        };
        Some(("P", at))
    } else if let Some(s) = schedule {
        s.classify_state
            .as_deref()
            .and_then(valid_classify_letter_str)
            .map(|letter| {
                let at = s
                    .classify_state_at
                    .filter(|x| x.is_finite() && *x > 0.0)
                    .or_else(|| s.updated_at.filter(|x| x.is_finite() && *x > 0.0))
                    .unwrap_or(0.0);
                (letter, at)
            })
    } else {
        None
    };

    // 4. Decide whether schedule overrides persisted state.
    if let Some((letter, at)) = authoritative {
        let should_override = live_active
            || at > persisted_at
            || persisted_classify.is_none()
            || (persisted_classify == Some("E")
                && matches!(letter, "D" | "P" | "W" | "B")
                && at >= persisted_at);
        if should_override {
            apply_classify_override(&mut state, letter, at);
        }
    }

    // 5. Fallback self-healing: if still error (or lingering apiError) and a newer
    //    successful assistant reply exists, reconcile to succeeded/idle.
    let still_error = state.get("classifyState").and_then(Value::as_str) == Some("E")
        || state.get("apiError").is_some_and(|v| !v.is_null());
    if still_error {
        let error_at = persisted_at
            .max(finite_positive_f64(state.get("classifyUpdatedAt")).unwrap_or(0.0))
            .max(
                finite_positive_f64(state.get("apiError").and_then(|v| v.get("at"))).unwrap_or(0.0),
            );
        if let Some(ts) =
            latest_success_assistant_ts.filter(|ts| ts.is_finite() && *ts > 0.0 && *ts > error_at)
        {
            state.insert("classifyState".into(), Value::String("D".into()));
            state.insert("runState".into(), Value::String("succeeded".into()));
            state.insert("classifyUpdatedAt".into(), json!(ts));
            state.insert("phase".into(), Value::String("idle".into()));
            state.insert("apiError".into(), Value::Null);
            state.insert("cancelledAt".into(), Value::Null);
            state.insert("cancelReason".into(), Value::Null);
        }
    }

    // 6. Normalize non-user-cancelled E states that were historically persisted
    //    with `runState: "idle"` (e.g. `server_restart` / `provider_cancelled`)
    //    so task cards and read models surface them as `"error"`.
    if state.get("classifyState").and_then(Value::as_str) == Some("E")
        && state
            .get("runState")
            .and_then(Value::as_str)
            .and_then(normalize_run_state_str)
            == Some("idle")
        && !is_user_cancelled_task_state(&state)
    {
        state.insert("runState".into(), Value::String("error".into()));
    }

    Value::Object(state)
}

pub fn reconciled_run_state_fact(
    task_state: &Value,
    record_run_state: Option<&str>,
) -> (Option<String>, Option<f64>) {
    let classify_letter = valid_classify_letter(task_state.get("classifyState"));
    let user_cancelled = task_state
        .as_object()
        .is_some_and(is_user_cancelled_task_state);
    let explicit_run_state = task_state
        .get("runState")
        .and_then(Value::as_str)
        .and_then(normalize_run_state_str);
    let run_state = match (explicit_run_state, classify_letter) {
        (Some("idle"), Some("E")) if !user_cancelled => Some("error"),
        (Some(state), _) => Some(state),
        (None, Some("E")) if user_cancelled => Some("idle"),
        (None, Some(letter)) => Some(letter_to_run_state(letter)),
        (None, None) => record_run_state.and_then(normalize_run_state_str),
    }
    .map(str::to_string);

    let run_state_at = [
        finite_positive_f64(task_state.get("classifyUpdatedAt")),
        finite_positive_f64(task_state.get("endedAt")),
        finite_positive_f64(task_state.get("lastTurnEndedAt")),
        finite_positive_f64(task_state.get("startedAt")),
    ]
    .into_iter()
    .flatten()
    .fold(None::<f64>, |acc, x| Some(acc.map_or(x, |a| a.max(x))));

    (run_state, run_state_at)
}

fn content_block_nonempty_value(block: &Value) -> bool {
    match block {
        Value::String(s) => !s.trim().is_empty(),
        Value::Object(map) => match map.get("text") {
            Some(Value::String(text)) => !text.trim().is_empty(),
            _ => !map.is_empty(),
        },
        _ => false,
    }
}

fn has_nonempty_content_value(content: Option<&Value>) -> bool {
    match content {
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Array(items)) => items.iter().any(content_block_nonempty_value),
        Some(Value::Object(map)) => !map.is_empty(),
        _ => false,
    }
}

pub fn latest_success_assistant_ts_from_values(messages: &[Value]) -> Option<f64> {
    for msg in messages.iter().rev() {
        if !msg.is_object() {
            continue;
        }
        if msg.get("role").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        if msg.get("error") == Some(&Value::Bool(true))
            || msg.get("partial") == Some(&Value::Bool(true))
            || msg.get("_interim") == Some(&Value::Bool(true))
            || msg.get("inherited") == Some(&Value::Bool(true))
        {
            continue;
        }
        if !has_nonempty_content_value(msg.get("content")) {
            continue;
        }
        if let Some(ts) =
            finite_positive_f64(msg.get("ts")).or_else(|| finite_positive_f64(msg.get("timestamp")))
        {
            return Some(ts);
        }
    }
    None
}

fn content_block_nonempty_js(block: &JsValue) -> bool {
    match block {
        JsValue::String(s) => !s.trim().is_empty(),
        JsValue::Object(entries) => match block.get("text") {
            Some(JsValue::String(text)) => !text.trim().is_empty(),
            _ => !entries.is_empty(),
        },
        _ => false,
    }
}

fn has_nonempty_content_js(content: Option<&JsValue>) -> bool {
    match content {
        Some(JsValue::String(s)) => !s.trim().is_empty(),
        Some(JsValue::Array(items)) => items.iter().any(content_block_nonempty_js),
        Some(JsValue::Object(entries)) => !entries.is_empty(),
        _ => false,
    }
}

pub fn latest_success_assistant_ts_from_js(messages: &[JsValue]) -> Option<f64> {
    for msg in messages.iter().rev() {
        if !matches!(msg, JsValue::Object(_)) {
            continue;
        }
        let is_assistant = matches!(msg.get("role"), Some(JsValue::String(s)) if s == "assistant");
        if !is_assistant {
            continue;
        }
        if msg.get("error") == Some(&JsValue::Bool(true))
            || msg.get("partial") == Some(&JsValue::Bool(true))
            || msg.get("_interim") == Some(&JsValue::Bool(true))
            || msg.get("inherited") == Some(&JsValue::Bool(true))
        {
            continue;
        }
        if !has_nonempty_content_js(msg.get("content")) {
            continue;
        }
        if let Some(ts) = finite_positive_js_f64(msg.get("ts"))
            .or_else(|| finite_positive_js_f64(msg.get("timestamp")))
        {
            return Some(ts);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schedule(
        state: Option<&str>,
        classify_state: Option<&str>,
        classify_state_at: Option<f64>,
        active_started_at: Option<f64>,
        updated_at: Option<f64>,
        has_active: bool,
    ) -> SessionScheduleTruth {
        SessionScheduleTruth {
            state: state.map(str::to_string),
            classify_state: classify_state.map(str::to_string),
            classify_state_at,
            active_started_at,
            updated_at,
            has_active,
        }
    }

    #[test]
    fn empty_session_returns_null_without_fabricating_task_state() {
        assert_eq!(
            reconcile_task_state(None, None, None, false, None),
            Value::Null
        );
        assert_eq!(
            reconcile_task_state(Some(&Value::Null), None, None, false, Some(1000.0)),
            Value::Null
        );
        let placeholder_wc =
            json!({"goal": "", "taskId": null, "phase": "idle", "classifyState": null});
        assert_eq!(
            reconcile_task_state(None, None, Some(&placeholder_wc), false, None),
            Value::Null
        );
    }

    #[test]
    fn work_category_never_overwrites_nonempty_persisted_fields_with_placeholders() {
        let persisted = json!({
            "goal": "Ship feature X",
            "taskId": "task-42",
            "lastSummary": "Finished step 1",
            "phase": "working",
            "classifyState": "P",
            "classifyUpdatedAt": 1000
        });
        let wc = json!({
            "goal": "",
            "taskId": null,
            "lastSummary": "",
            "phase": "idle",
            "goalState": "interact"
        });
        let out = reconcile_task_state(Some(&persisted), None, Some(&wc), false, None);
        assert_eq!(out["goal"], "Ship feature X");
        assert_eq!(out["taskId"], "task-42");
        assert_eq!(out["lastSummary"], "Finished step 1");
        assert_eq!(out["phase"], "working");
        assert_eq!(out["goalState"], "interact");
        assert_eq!(out["classifyState"], "P");
    }

    #[test]
    fn newer_schedule_done_heals_stale_persisted_error_and_clears_error_fields() {
        let persisted = json!({
            "goal": "Fix tests",
            "taskId": "t-1",
            "phase": "error",
            "classifyState": "E",
            "classifyUpdatedAt": 1000,
            "apiError": {"code": "rate_limit", "at": 1050},
            "cancelledAt": 1040,
            "cancelReason": "timeout",
            "endedAt": 1050,
            "lastTurnEndedAt": 1050
        });
        let sched = schedule(
            Some("idle"),
            Some("D"),
            Some(2000.0),
            None,
            Some(2000.0),
            false,
        );
        let out = reconcile_task_state(Some(&persisted), Some(&sched), None, false, None);
        assert_eq!(out["goal"], "Fix tests");
        assert_eq!(out["taskId"], "t-1");
        assert_eq!(out["classifyState"], "D");
        assert_eq!(out["runState"], "succeeded");
        assert_eq!(out["classifyUpdatedAt"], 2000.0);
        assert_eq!(out["phase"], "idle");
        assert_eq!(out["apiError"], Value::Null);
        assert_eq!(out["cancelledAt"], Value::Null);
        assert_eq!(out["cancelReason"], Value::Null);
        assert_eq!(out["endedAt"], 2000.0);
        assert_eq!(out["lastTurnEndedAt"], 2000.0);
    }

    #[test]
    fn equal_timestamp_non_error_schedule_still_heals_persisted_error() {
        let persisted = json!({
            "classifyState": "E",
            "classifyUpdatedAt": 1000,
            "apiError": {"code": "upstream", "at": 1000}
        });
        let sched = schedule(
            Some("frozen"),
            Some("W"),
            Some(1000.0),
            None,
            Some(1000.0),
            false,
        );
        let out = reconcile_task_state(Some(&persisted), Some(&sched), None, false, None);
        assert_eq!(out["classifyState"], "W");
        assert_eq!(out["runState"], "waiting");
        assert_eq!(out["apiError"], Value::Null);
        assert_eq!(out["cancelledAt"], Value::Null);
        assert_eq!(out["cancelReason"], Value::Null);
    }

    #[test]
    fn older_schedule_does_not_override_newer_persisted_state() {
        let persisted = json!({
            "classifyState": "W",
            "runState": "waiting",
            "classifyUpdatedAt": 3000
        });
        let sched = schedule(
            Some("idle"),
            Some("D"),
            Some(2000.0),
            None,
            Some(2000.0),
            false,
        );
        let out = reconcile_task_state(Some(&persisted), Some(&sched), None, false, None);
        assert_eq!(out["classifyState"], "W");
        assert_eq!(out["runState"], "waiting");
        assert_eq!(out["classifyUpdatedAt"], 3000);
    }

    #[test]
    fn live_active_always_overrides_to_running_and_bumps_timestamp_when_schedule_absent() {
        let persisted = json!({
            "classifyState": "E",
            "classifyUpdatedAt": 5000,
            "apiError": {"code": "oops", "at": 5000},
            "endedAt": 5000
        });
        let out = reconcile_task_state(Some(&persisted), None, None, true, None);
        assert_eq!(out["classifyState"], "P");
        assert_eq!(out["runState"], "running");
        assert_eq!(out["classifyUpdatedAt"], 5001.0);
        assert_eq!(out["apiError"], Value::Null);
        assert_eq!(out["endedAt"], 5000);
    }

    #[test]
    fn active_schedule_state_derives_p_with_max_timestamp() {
        let persisted = json!({
            "classifyState": "D",
            "classifyUpdatedAt": 1000,
            "endedAt": 1000
        });
        let sched = schedule(
            Some("assessing"),
            Some("D"),
            Some(1200.0),
            Some(1500.0),
            Some(1400.0),
            false,
        );
        let out = reconcile_task_state(Some(&persisted), Some(&sched), None, false, None);
        assert_eq!(out["classifyState"], "P");
        assert_eq!(out["runState"], "running");
        assert_eq!(out["classifyUpdatedAt"], 1500.0);
        assert_eq!(out["endedAt"], 1000);
    }

    #[test]
    fn fallback_assistant_ts_heals_stale_error_when_schedule_missing_or_older() {
        let persisted = json!({
            "classifyState": "E",
            "classifyUpdatedAt": 1000,
            "apiError": {"code": "err", "at": 1000},
            "cancelledAt": 999,
            "cancelReason": "abort"
        });
        let out = reconcile_task_state(Some(&persisted), None, None, false, Some(2500.0));
        assert_eq!(out["classifyState"], "D");
        assert_eq!(out["runState"], "succeeded");
        assert_eq!(out["classifyUpdatedAt"], 2500.0);
        assert_eq!(out["phase"], "idle");
        assert_eq!(out["apiError"], Value::Null);
        assert_eq!(out["cancelledAt"], Value::Null);
        assert_eq!(out["cancelReason"], Value::Null);

        // Older assistant reply must not heal newer error.
        let not_healed = reconcile_task_state(Some(&persisted), None, None, false, Some(900.0));
        assert_eq!(not_healed["classifyState"], "E");
        assert!(!not_healed["apiError"].is_null());
    }

    #[test]
    fn fallback_assistant_ts_does_not_overwrite_newer_schedule_error() {
        let persisted = json!({
            "classifyState": "D",
            "classifyUpdatedAt": 1000
        });
        let sched = schedule(
            Some("frozen"),
            Some("E"),
            Some(3000.0),
            None,
            Some(3000.0),
            false,
        );
        let out = reconcile_task_state(Some(&persisted), Some(&sched), None, false, Some(2000.0));
        assert_eq!(out["classifyState"], "E");
        assert_eq!(out["runState"], "error");
        assert_eq!(out["classifyUpdatedAt"], 3000.0);
    }

    #[test]
    fn reconciled_run_state_fact_resolves_priority_and_max_timestamp() {
        assert_eq!(
            reconciled_run_state_fact(
                &json!({"runState": "done", "classifyState": "E", "classifyUpdatedAt": 100, "endedAt": 250, "startedAt": 50}),
                Some("error")
            ),
            (Some("succeeded".into()), Some(250.0))
        );
        assert_eq!(
            reconciled_run_state_fact(
                &json!({"classifyState": "B", "lastTurnEndedAt": 400}),
                Some("idle")
            ),
            (Some("background".into()), Some(400.0))
        );
        assert_eq!(
            reconciled_run_state_fact(&Value::Null, Some("running")),
            (Some("running".into()), None)
        );
        assert_eq!(
            reconciled_run_state_fact(&json!({}), Some("")),
            (None, None)
        );
        // Uncancelled classifyState "E" with stale/watchdog runState "idle" must report "error".
        assert_eq!(
            reconciled_run_state_fact(
                &json!({"runState": "idle", "classifyState": "E", "cancelledAt": null, "endedAt": 500}),
                Some("idle")
            ),
            (Some("error".into()), Some(500.0))
        );
        // Cancelled classifyState "E" keeps "idle".
        assert_eq!(
            reconciled_run_state_fact(
                &json!({"runState": "idle", "classifyState": "E", "cancelledAt": 450, "endedAt": 500}),
                Some("idle")
            ),
            (Some("idle".into()), Some(500.0))
        );
    }

    #[test]
    fn latest_success_assistant_ts_filters_invalid_messages_for_value_and_js() {
        let values = vec![
            json!({"role": "user", "content": "hi", "ts": 100}),
            json!({"role": "assistant", "content": "first ok", "ts": 200}),
            json!({"role": "assistant", "content": "second ok", "timestamp": 300}),
            json!({"role": "assistant", "content": "err", "error": true, "ts": 400}),
            json!({"role": "assistant", "content": "part", "partial": true, "ts": 500}),
            json!({"role": "assistant", "content": "draft", "_interim": true, "ts": 600}),
            json!({"role": "assistant", "content": "inh", "inherited": true, "ts": 700}),
            json!({"role": "assistant", "content": "   ", "ts": 800}),
            json!({"role": "assistant", "content": [{"type": "text", "text": "   "}], "ts": 900}),
            json!({"role": "user", "content": "next", "ts": 1000}),
        ];
        assert_eq!(
            latest_success_assistant_ts_from_values(&values),
            Some(300.0)
        );

        let js_values: Vec<JsValue> = values.iter().map(crate::js::from_serde).collect();
        assert_eq!(latest_success_assistant_ts_from_js(&js_values), Some(300.0));

        let structured = vec![json!({
            "role": "assistant",
            "content": [{"type": "text", "text": "done!"}],
            "ts": 1234
        })];
        assert_eq!(
            latest_success_assistant_ts_from_values(&structured),
            Some(1234.0)
        );
        let js_structured: Vec<JsValue> = structured.iter().map(crate::js::from_serde).collect();
        assert_eq!(
            latest_success_assistant_ts_from_js(&js_structured),
            Some(1234.0)
        );
    }

    #[test]
    fn missing_persisted_classify_state_is_filled_by_schedule_or_work_category() {
        let persisted = json!({"goal": "Investigate", "classifyState": null, "endedAt": 2000});
        let sched = schedule(
            Some("frozen"),
            Some("B"),
            Some(1500.0),
            None,
            Some(1500.0),
            false,
        );
        let out = reconcile_task_state(Some(&persisted), Some(&sched), None, false, None);
        assert_eq!(out["goal"], "Investigate");
        assert_eq!(out["classifyState"], "B");
        assert_eq!(out["runState"], "background");
        assert_eq!(out["classifyUpdatedAt"], 1500.0);

        let wc = json!({"classifyState": "W", "goalState": "interact"});
        let from_wc = reconcile_task_state(None, None, Some(&wc), false, None);
        assert_eq!(from_wc["classifyState"], "W");
        assert_eq!(from_wc["runState"], "waiting");
        assert_eq!(from_wc["goalState"], "interact");
    }

    #[test]
    fn newer_schedule_classify_e_preserves_user_cancelled_idle_state() {
        let persisted = json!({
            "goal": "对比阿里云与腾讯云ECS/EIP方案并选定购买方案",
            "classifyState": "E",
            "runState": "idle",
            "classifyUpdatedAt": 1000,
            "endedAt": 1000,
            "cancelledAt": 1000,
            "cancelReason": "user_cancelled",
            "apiError": null,
        });
        let sched = schedule(
            Some("idle"),
            Some("E"),
            Some(1500.0),
            None,
            Some(1500.0),
            false,
        );
        let out = reconcile_task_state(Some(&persisted), Some(&sched), None, false, None);
        assert_eq!(out["classifyState"], "E");
        assert_eq!(out["runState"], "idle");
        assert_eq!(out["cancelledAt"], 1000);
        assert_eq!(out["cancelReason"], "user_cancelled");
        assert_eq!(
            reconciled_run_state_fact(&out, Some("idle")),
            (Some("idle".into()), Some(1500.0))
        );
    }

    #[test]
    fn non_user_cancelled_e_resolves_to_error_not_idle() {
        for reason in ["server_restart", "provider_cancelled", "interrupted"] {
            let persisted = json!({
                "goal": "修复 limitbar 首开消失问题",
                "classifyState": "E",
                "runState": "idle",
                "classifyUpdatedAt": 1000,
                "endedAt": 1000,
                "cancelledAt": 1000,
                "cancelReason": reason,
                "apiError": null,
            });
            // Without schedule override (historical persisted idle record) -> self-heals to error.
            let direct = reconcile_task_state(Some(&persisted), None, None, false, None);
            assert_eq!(direct["classifyState"], "E", "reason={reason}");
            assert_eq!(direct["runState"], "error", "reason={reason}");
            assert_eq!(
                reconciled_run_state_fact(&persisted, Some("idle")),
                (Some("error".into()), Some(1000.0)),
                "reason={reason}"
            );

            // With newer schedule E -> stays error (never folded back to idle).
            let sched = schedule(
                Some("idle"),
                Some("E"),
                Some(1500.0),
                None,
                Some(1500.0),
                false,
            );
            let with_sched =
                reconcile_task_state(Some(&persisted), Some(&sched), None, false, None);
            assert_eq!(with_sched["classifyState"], "E", "reason={reason}");
            assert_eq!(with_sched["runState"], "error", "reason={reason}");
            assert_eq!(with_sched["cancelReason"], reason);
            assert_eq!(
                reconciled_run_state_fact(&with_sched, Some("idle")),
                (Some("error".into()), Some(1500.0)),
                "reason={reason}"
            );
        }
    }
}
