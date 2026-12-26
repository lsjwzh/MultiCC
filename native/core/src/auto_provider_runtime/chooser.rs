use super::*;

/// The CLI a lane runs: `claude-exp` is the Claude CLI behind another adapter,
/// `codex-exp` likewise for Codex.
pub(super) fn lane_family(lane: &str) -> &str {
    lane.strip_suffix("-exp").unwrap_or(lane)
}

pub(super) fn emit_effect(session_id: &str, event: Value) -> Value {
    record(vec![
        ("kind", text("emit")),
        ("sessionId", Value::String(session_id.to_string())),
        ("event", event),
    ])
}

pub(super) fn info_effect(name: &str, fields: Value) -> Value {
    record(vec![
        ("kind", text("info")),
        ("name", Value::String(name.to_string())),
        ("fields", fields),
    ])
}

pub(super) fn envelope(value: Value, effects: Vec<Value>) -> Value {
    record(vec![
        ("value", value),
        ("undefined", Value::Bool(false)),
        ("error", Value::Null),
        ("effects", Value::Array(effects)),
    ])
}

pub(super) fn envelope_undefined(effects: Vec<Value>) -> Value {
    record(vec![
        ("value", Value::Null),
        ("undefined", Value::Bool(true)),
        ("error", Value::Null),
        ("effects", Value::Array(effects)),
    ])
}

pub(super) fn envelope_error(message: &str, code: &str, effects: Vec<Value>) -> Value {
    record(vec![
        ("value", Value::Null),
        ("undefined", Value::Bool(false)),
        (
            "error",
            record(vec![
                ("message", Value::String(message.to_string())),
                ("code", Value::String(code.to_string())),
            ]),
        ),
        ("effects", Value::Array(effects)),
    ])
}

/// The policy chooser's input projection (`chooseCandidate` in
/// `src/chat/auto-provider-policy.js`).
pub(super) fn project_candidate(candidate: &Value) -> Value {
    let mut out = map();
    let Some(fields) = candidate.as_object() else {
        return object(out);
    };
    for key in CANDIDATE_FIELDS {
        if let Some(value) = fields.get(key) {
            out.insert(key.to_string(), value.clone());
        }
    }
    if let Some(price) = fields.get("price").filter(|price| truthy(price)) {
        out.insert("priced".to_string(), Value::Bool(true));
        if let Some(blended) = field(Some(price), "blended") {
            out.insert("blended".to_string(), blended.clone());
        }
    }
    object(out)
}

/// The knobs of one `chooseCandidate` call.
#[derive(Default)]
pub(super) struct Choose {
    pub(super) attempted: Vec<Value>,
    pub(super) preferred_tier: Value,
    pub(super) ladder: Value,
    pub(super) pinned: Option<Value>,
    pub(super) sticky_provider_id: Value,
    pub(super) prefer_cli: Value,
    pub(super) by_price: bool,
    pub(super) by_quota: bool,
}

/// `chooseCandidate` — the chosen candidate by identity, plus the skipped rows
/// as the wire shape `{ providerId, reason }`.
pub(super) fn choose(candidates: &[Value], knobs: &Choose) -> (Option<Value>, Value) {
    let mut request = map();
    put(
        &mut request,
        "candidates",
        Value::Array(candidates.iter().map(project_candidate).collect()),
    );
    put(
        &mut request,
        "attempted",
        Value::Array(knobs.attempted.clone()),
    );
    put(
        &mut request,
        "stickyProviderId",
        knobs.sticky_provider_id.clone(),
    );
    put(&mut request, "preferredTier", knobs.preferred_tier.clone());
    put(&mut request, "ladder", knobs.ladder.clone());
    put(
        &mut request,
        "pinned",
        knobs.pinned.clone().unwrap_or(Value::Null),
    );
    put(&mut request, "preferCli", knobs.prefer_cli.clone());
    put(&mut request, "byPrice", Value::Bool(knobs.by_price));
    put(&mut request, "byQuota", Value::Bool(knobs.by_quota));
    let payload = Value::Object(request).to_string();
    let answer: Value =
        serde_json::from_str(&choose_candidate(&payload).unwrap_or_else(|_| "null".to_string()))
            .unwrap_or(Value::Null);
    let index = answer.get("candidate").and_then(Value::as_u64);
    let candidate = index.and_then(|at| candidates.get(at as usize)).cloned();
    let mut skipped = Vec::new();
    if let Some(Value::Array(rows)) = answer.get("skipped") {
        for row in rows {
            let at = field(Some(row), "index")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize;
            let provider_id = candidates
                .get(at)
                .map(provider_id_of)
                .unwrap_or(Value::Null);
            let reason = match field(Some(row), "reason") {
                Some(Value::Null) | None => field(candidates.get(at), "limitReason")
                    .cloned()
                    .unwrap_or(Value::Null),
                Some(other) => other.clone(),
            };
            skipped.push(record(vec![
                ("providerId", provider_id),
                ("reason", reason),
            ]));
        }
    }
    (candidate, Value::Array(skipped))
}

/// `failoverSafety` on the raw decision/attempt.
pub(super) fn safety(decision: &Value, attempt: &Value) -> (bool, Option<String>) {
    let request = record(vec![
        ("decision", decision.clone()),
        ("attempt", attempt.clone()),
    ]);
    let answer: Value = serde_json::from_str(
        &failover_safety(&request.to_string()).unwrap_or_else(|_| "null".to_string()),
    )
    .unwrap_or(Value::Null);
    let ok = matches!(answer.get("ok"), Some(Value::Bool(true)));
    let reason = answer
        .get("reason")
        .filter(|value| truthy(value))
        .map(js_string);
    (ok, reason)
}

/// `value[key]` where `value` is an object; a non-object has no properties.
pub(super) fn member<'a>(value: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    value
        .and_then(Value::as_object)
        .and_then(|map| map.get(key))
}

pub(super) fn is_text(value: Option<&Value>, expected: &str) -> bool {
    matches!(value, Some(Value::String(text)) if text == expected)
}

pub(super) fn number_or_nan(value: Option<&Value>) -> f64 {
    value.map(js_to_number).unwrap_or(f64::NAN)
}

/// `later(at)`: only a finite time in the future can unblock the pool, and the
/// earliest one wins.
pub(super) fn later(earliest: &mut Option<f64>, at: Option<&Value>, now: f64) {
    let value = number_or_nan(at);
    if !value.is_finite() || value <= now {
        return;
    }
    if earliest.is_none_or(|current| value < current) {
        *earliest = Some(value);
    }
}

/// `retryNotBefore`: the earliest epoch-ms at which the pool could accept a
/// turn again, or `None` when some local line is usable now / no reset is known.
///
/// Only the session's own lane counts. Two limits are read from each line's
/// limit summary, mirroring the `limit_state` unblock fields: a rejected park
/// (`blockedUntilMs`) and a full window (`usedPercent >= 100` with `resetMs`,
/// or `usedPercentage >= 100` with `resetsAtMs`). A revoked credential has no
/// self-recovery time and contributes nothing.
///
/// `candidates` rows are `{ cli, enabled, limitState, summary }`; `summary` is
/// the limit-cache entry's own summary, or `null` when none is known.
pub fn retry_not_before(candidates: &[Value], cli: &str, now: f64) -> Option<f64> {
    let local: Vec<&Value> = candidates
        .iter()
        .filter(|candidate| {
            is_text(member(Some(candidate), "cli"), cli)
                && member(Some(candidate), "enabled") != Some(&Value::Bool(false))
        })
        .collect();
    if local.is_empty() {
        return None;
    }
    // An exhausted candidate is not a whole-pool outage: another line can run.
    if local
        .iter()
        .any(|candidate| !is_text(member(Some(candidate), "limitState"), "exhausted"))
    {
        return None;
    }
    let mut earliest: Option<f64> = None;
    for candidate in local {
        let Some(summary) = member(Some(candidate), "summary").filter(|value| value.is_object())
        else {
            continue;
        };
        if member(Some(summary), "revoked") == Some(&Value::Bool(true)) {
            continue;
        }
        if is_text(member(Some(summary), "kind"), "availability")
            && is_text(member(Some(summary), "status"), "rejected")
        {
            later(&mut earliest, member(Some(summary), "blockedUntilMs"), now);
        }
        if let Some(Value::Array(windows)) = member(Some(summary), "windows") {
            for window in windows {
                if !truthy(window) {
                    continue;
                }
                if number_or_nan(member(Some(window), "usedPercent")) < 100.0 {
                    continue;
                }
                later(&mut earliest, member(Some(window), "resetMs"), now);
            }
        }
        if number_or_nan(member(Some(summary), "usedPercentage")) >= 100.0 {
            later(&mut earliest, member(Some(summary), "resetsAtMs"), now);
        }
    }
    earliest
}
