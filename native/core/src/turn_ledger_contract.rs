//! Canonical terminal hook vocabulary and its projection onto session liveness.
use crate::js::serde::truthy;
use serde_json::{json, Value};

const RUNNING: &str = "running";
const YIELDING: &str = "yielding";
const ENDED: &str = "ended";

pub const HOOK_EVENTS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PermissionRequest",
    "Notification",
    "Stop",
    "StopFailure",
    "Interrupt",
    "SessionEnd",
];

pub fn vocabulary() -> Value {
    json!({
        "hookEvents": HOOK_EVENTS,
        "ownership": { "RUNNING": RUNNING, "YIELDING": YIELDING, "ENDED": ENDED },
        "errorReasons": [
            "api-error", "interrupted", "unknown-interruption", "result-not-durable", "handoff-resume-failed"
        ],
        "silentErrorReasons": ["interrupted"]
    })
}

pub fn valid_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-'))
}

pub fn liveness(ownership: Option<&str>) -> (&'static str, &'static str) {
    match ownership {
        Some(RUNNING) => ("active", "turn_ledger_running"),
        Some(YIELDING) => ("inactive", "turn_ledger_yielding"),
        Some(ENDED) => ("inactive", "turn_ledger_ended"),
        _ => ("unknown", "turn_ledger_no_evidence"),
    }
}

/// `TurnLedger#snapshot`, in `JSON.stringify` key order, rebuilt from the raw
/// record the host port answers with.
pub fn snapshot(record: Option<&Value>) -> Value {
    let Some(record) = record.filter(|value| value.is_object()) else {
        return Value::Null;
    };
    let field = |name: &str| record.get(name).cloned().unwrap_or(Value::Null);
    let ownership = field("ownership");
    let (live_state, live_reason) = liveness(ownership.as_str());
    let state = field("state");
    let boundary = field("boundary");
    let reason = match (state.as_str(), truthy(&boundary)) {
        (Some("E"), true) => boundary.clone(),
        (Some("E"), false) => json!("unknown-interruption"),
        _ => Value::Null,
    };
    let last_event_at = field("lastEventAt");
    json!({
        "sessionId": field("sessionId"),
        "epoch": field("epoch"),
        "cli": field("cli"),
        "cliSessionId": field("cliSessionId"),
        "cliPid": field("cliPid"),
        "ownership": ownership.clone(),
        "liveness": json!({"state":live_state,"reason":live_reason}),
        "turnId": field("turnId"),
        "state": state.clone(),
        "evidence": field("evidence"),
        "reason": reason,
        "boundary": boundary,
        "pendingUserInput": field("pendingUserInput"),
        "backgroundPending": field("backgroundPending"),
        "stopPending": field("stopPending"),
        "promptHead": field("promptHead"),
        "needsReview": field("needsReview"),
        // `rec.lastEventAt || null`
        "lastEventAt": if truthy(&last_event_at) { last_event_at } else { Value::Null },
        "lastTransitionId": field("lastTransitionId"),
    })
}
