//! Auto Provider turn runtime — the Rust half of
//! `src/chat/auto-provider-runtime.js`.
//!
//! The runtime owns per-session route state and turns a pool snapshot into
//! routing decisions. Assembling that snapshot (provider catalog, limit cache,
//! quota guard, price table) is host I/O and stays in JavaScript; this module
//! takes the snapshot as plain data and answers the questions that must not be
//! duplicated.
//!
//! [`retry_not_before`] is the read-only fact the unattended supervisor parks
//! on: the earliest epoch-ms at which this session's own lane could accept a
//! turn again. It never mutates anything, so it is safe to ask at any time.
//!
//! Behaviour is frozen by
//! `native/core/tests/fixtures/auto-provider-runtime.json`, recorded from the
//! Node oracle before the migration (see
//! `scripts/generate-auto-provider-fixtures.js`).

use std::collections::BTreeMap;

use serde_json::{json, Map, Value};

use crate::auto_provider_policy::{choose_candidate, failover_safety};
use crate::js::serde::{js_string, js_to_number, truthy, truthy_opt};
use crate::route_health::{FaultReport, RouteHealthLedger};
use crate::smart_routing::{
    self, AuxGate, ExternalVerdict, SmartCandidateInput, SmartPreference, SmartSelectRequest,
    TaskEvalInput, TaskTier,
};

/// Failure reasons that forbid switching the physical route inside the current
/// logical turn (the replay fence is already closed).
const UNSAFE_HANDOFF_REASONS: [&str; 3] = [
    "unsafe_failure_phase",
    "unsafe_replay_boundary",
    "provider_replay_fence_closed",
];

/// The fields the policy chooser reads, exactly as its JavaScript bridge sends
/// them (`CANDIDATE_FIELDS` in `src/chat/auto-provider-policy.js`).
const CANDIDATE_FIELDS: [&str; 11] = [
    "enabled",
    "providerId",
    "limitState",
    "limitReason",
    "tier",
    "cli",
    "model",
    "priority",
    "index",
    "usedPercent",
    "trustDomain",
];

/// Turns kept before the oldest is dropped. A session never has more than a
/// handful in flight (a turn plus the continuation it reserved); the cap only
/// bounds a long-lived process whose closures JavaScript has already released.
const MAX_TURNS: usize = 128;

fn map() -> Map<String, Value> {
    Map::new()
}

fn put(target: &mut Map<String, Value>, key: &str, value: Value) {
    target.insert(key.to_string(), value);
}

/// `value || null`.
fn or_null(value: Option<&Value>) -> Value {
    match value {
        Some(other) if truthy(other) => other.clone(),
        _ => Value::Null,
    }
}

fn object(value: Map<String, Value>) -> Value {
    Value::Object(value)
}

fn text(value: &str) -> Value {
    Value::String(value.to_string())
}

/// A JSON object from ordered pairs.
fn record(pairs: Vec<(&str, Value)>) -> Value {
    let mut out = map();
    for (key, value) in pairs {
        put(&mut out, key, value);
    }
    object(out)
}

fn field<'a>(value: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    value
        .and_then(Value::as_object)
        .and_then(|map| map.get(key))
}

fn field_text(value: Option<&Value>, key: &str) -> Option<String> {
    field(value, key).map(js_string)
}

/// The lane a candidate runs on (`candidate.cli || home`).
fn lane_of(candidate: &Value, home: &str) -> String {
    match field(Some(candidate), "cli") {
        Some(value) if truthy(value) => js_string(value),
        _ => home.to_string(),
    }
}

fn provider_id_of(candidate: &Value) -> Value {
    field(Some(candidate), "providerId")
        .cloned()
        .unwrap_or(Value::Null)
}

fn strict_eq(left: Option<&Value>, right: Option<&Value>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => left == right,
        _ => false,
    }
}

fn list_of(value: Option<&Value>) -> Vec<Value> {
    value.and_then(Value::as_array).cloned().unwrap_or_default()
}

fn contains_value(list: &[Value], needle: &Value) -> bool {
    list.iter().any(|item| item == needle)
}

/// `candidate.limitState === 'exhausted'`.
fn is_exhausted(candidate: &Value) -> bool {
    matches!(field(Some(candidate), "limitState"), Some(Value::String(state)) if state == "exhausted")
}

/// `selection.maxAttempts` (already normalized to the enabled pool size).
fn max_attempts(selection: &Value) -> f64 {
    field(Some(selection), "maxAttempts")
        .map(js_to_number)
        .unwrap_or(f64::NAN)
}

fn prefers_max_quota(selection: &Value) -> bool {
    field(Some(selection), "preferMaxQuota") != Some(&Value::Bool(false))
}

fn sticky_enabled(selection: &Value) -> bool {
    truthy_opt(field(Some(selection), "sticky"))
}

fn cli_switch(selection: &Value) -> Option<String> {
    let value = field(Some(selection), "cliSwitch")?;
    truthy(value).then(|| js_string(value))
}

fn routing_configured(selection: &Value) -> bool {
    truthy_opt(field(Some(selection), "routing"))
}

fn is_smart_routing(selection: &Value) -> bool {
    let Some(routing) = field(Some(selection), "routing").filter(|v| truthy(v)) else {
        return false;
    };
    let provider = field(Some(routing), "provider")
        .and_then(Value::as_str)
        .unwrap_or("");
    let tiering = field(Some(routing), "tiering")
        .and_then(Value::as_str)
        .unwrap_or("");
    provider == "smart" || tiering == "intelligence"
}

fn smart_preference_of(selection: &Value) -> SmartPreference {
    let pref = field(Some(selection), "routing")
        .and_then(|r| field(Some(r), "preference"))
        .and_then(Value::as_str);
    SmartPreference::parse(pref)
}

fn smart_allow_auto_effort(selection: &Value) -> bool {
    field(Some(selection), "routing").and_then(|r| field(Some(r), "allowAutoEffort"))
        != Some(&Value::Bool(false))
}

fn smart_reeval_interval_ms(selection: &Value) -> f64 {
    field(Some(selection), "routing")
        .and_then(|r| field(Some(r), "reevalIntervalMs"))
        .map(js_to_number)
        .filter(|n| n.is_finite() && *n >= 0.0)
        .unwrap_or(crate::auto_provider_config::DEFAULT_SMART_REEVAL_INTERVAL_MS as f64)
}

#[derive(Clone, Debug)]
struct SmartSessionLock {
    cli: String,
    provider_id: String,
    model: Option<String>,
    effort: Option<String>,
    /// 上次智能判定给出的任务档位。缓存锁过期后它仍然有效：极短延续指令
    /// （「继续」）靠它继承会话难度，而不是被当成寒暄重判成简单任务。
    tier: Option<TaskTier>,
    decided_at_ms: f64,
    last_active_at_ms: f64,
}

/// `"complex"` -> `TaskTier::Complex`. Used to read a tier back out of a
/// persisted routing decision or `autoProviderLastRoute` record.
fn parse_tier_text(raw: &str) -> Option<TaskTier> {
    match raw.trim() {
        "simple" => Some(TaskTier::Simple),
        "standard" => Some(TaskTier::Standard),
        "complex" => Some(TaskTier::Complex),
        "frontier" => Some(TaskTier::Frontier),
        _ => None,
    }
}

fn extract_model_options(candidate: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let sources = [
        field(Some(candidate), "modelOptions"),
        field(Some(candidate), "provider").and_then(|p| field(Some(p), "modelOptions")),
    ];
    for src in sources.into_iter().flatten() {
        if let Some(items) = src.as_array() {
            for item in items {
                if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    let owned = s.to_string();
                    if !out.contains(&owned) {
                        out.push(owned);
                    }
                }
            }
        }
    }
    out
}

fn extract_fault_report(
    cli: &str,
    decision: &Value,
    attempt: &Value,
    current: Option<&Value>,
) -> Option<FaultReport> {
    let provider_id = field(Some(attempt), "providerId")
        .filter(|v| truthy(v))
        .map(js_string)
        .or_else(|| {
            field(current, "providerId")
                .filter(|v| truthy(v))
                .map(js_string)
        })?;
    if provider_id.trim().is_empty() {
        return None;
    }
    let provider_name = field(current, "providerName")
        .filter(|v| truthy(v))
        .map(js_string);
    let model = field(Some(attempt), "model")
        .filter(|v| truthy(v))
        .map(js_string)
        .or_else(|| field(current, "model").filter(|v| truthy(v)).map(js_string));
    let err = field(Some(decision), "error").unwrap_or(decision);
    let http_status = field(Some(err), "status")
        .or_else(|| field(Some(err), "httpStatus"))
        .or_else(|| field(Some(err), "statusCode"))
        .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|n| n as u64)))
        .and_then(|n| u16::try_from(n).ok());
    let category = field(Some(err), "category")
        .and_then(Value::as_str)
        .map(str::to_string);
    let code = field(Some(err), "code")
        .or_else(|| field(Some(decision), "reason"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let message = field(Some(err), "message")
        .or_else(|| field(Some(err), "detail"))
        .or_else(|| field(Some(decision), "message"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let retry_after_ms = field(Some(err), "retryAfterMs")
        .or_else(|| field(Some(decision), "delayMs"))
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite() && *n > 0.0);
    Some(FaultReport {
        cli: cli.to_string(),
        provider_id,
        provider_name,
        model,
        http_status,
        category,
        code,
        message,
        retry_after_ms,
    })
}

#[allow(clippy::too_many_arguments)]
fn choose_smart(
    health_ledger: &mut RouteHealthLedger,
    candidates: &[Value],
    home_cli: &str,
    selection: &Value,
    prompt_text: &str,
    now_ms: f64,
    routing_decision: &Value,
    attempted: &[Value],
    sticky_provider_id: Option<&str>,
    allow_cross_cli: bool,
    background_active: bool,
    previous_failed: bool,
    session_tier: Option<TaskTier>,
    previous_model: Option<String>,
    tier_nudge: Option<smart_routing::TierNudge>,
) -> (Option<Value>, Value, Value) {
    let attempted_ids: Vec<String> = attempted
        .iter()
        .filter(|v| truthy(v))
        .map(js_string)
        .collect();
    let dec_source = field(Some(routing_decision), "source").and_then(Value::as_str);
    let external = if dec_source == Some("aux") {
        let ok = field(Some(routing_decision), "ok") == Some(&Value::Bool(true));
        let tier = field(Some(routing_decision), "tier")
            .and_then(Value::as_str)
            .and_then(|s| match s {
                "simple" => Some(smart_routing::TaskTier::Simple),
                "standard" => Some(smart_routing::TaskTier::Standard),
                "complex" => Some(smart_routing::TaskTier::Complex),
                "frontier" => Some(smart_routing::TaskTier::Frontier),
                _ => None,
            });
        Some(ExternalVerdict {
            ok,
            source: Some("aux".to_string()),
            tier,
            domain: field(Some(routing_decision), "domain")
                .and_then(Value::as_str)
                .map(str::to_string),
            effort_hint: field(Some(routing_decision), "effortHint")
                .and_then(Value::as_str)
                .map(str::to_string),
            escalated_by_retry: field(Some(routing_decision), "escalatedByRetry")
                .and_then(Value::as_bool),
            reason: field(Some(routing_decision), "reason")
                .and_then(Value::as_str)
                .map(str::to_string),
            code: field(Some(routing_decision), "code")
                .and_then(Value::as_str)
                .map(str::to_string),
            latency_ms: field(Some(routing_decision), "latencyMs").and_then(Value::as_f64),
            tier_index: field(Some(routing_decision), "tierIndex")
                .and_then(Value::as_u64)
                .map(|n| n as usize),
            tier_count: field(Some(routing_decision), "tierCount")
                .and_then(Value::as_u64)
                .map(|n| n as usize),
            complexity_score: field(Some(routing_decision), "complexityScore")
                .and_then(Value::as_f64),
            confidence: field(Some(routing_decision), "confidence").and_then(Value::as_f64),
            selected_candidate_index: field(Some(routing_decision), "selectedCandidateIndex")
                .and_then(Value::as_u64)
                .map(|n| n as usize),
            selected_provider_id: field(Some(routing_decision), "selectedProviderId")
                .and_then(Value::as_str)
                .map(str::to_string),
            selected_cli: field(Some(routing_decision), "selectedCli")
                .and_then(Value::as_str)
                .map(str::to_string),
            selected_model: field(Some(routing_decision), "selectedModel")
                .and_then(Value::as_str)
                .map(str::to_string),
            selected_effort: field(Some(routing_decision), "selectedEffort")
                .and_then(Value::as_str)
                .map(str::to_string),
            evaluator_model: field(Some(routing_decision), "evaluatorModel")
                .and_then(Value::as_str)
                .map(str::to_string),
            trace: None,
        })
    } else if dec_source == Some("jev") {
        Some(smart_routing::jev_external_verdict(
            routing_decision,
            field(Some(routing_decision), "latencyMs").and_then(Value::as_f64),
        ))
    } else {
        None
    };

    // 没有外部语义判定时，先过门控：延续会话里的极短指令（「继续」）继承上次
    // 判定的档位，而不是让本地规则按字面长度把它判成简单任务。
    let external = external.or_else(|| {
        let probe = TaskEvalInput {
            text: prompt_text.to_string(),
            previous_failed,
            ..Default::default()
        };
        match smart_routing::aux_gate(&probe, session_tier) {
            AuxGate::Inherit => session_tier.map(smart_routing::inherited_verdict),
            _ => None,
        }
    });

    let inputs: Vec<SmartCandidateInput> = candidates
        .iter()
        .enumerate()
        .map(|(idx, c)| {
            let cli = lane_of(c, home_cli);
            let provider_id = field(Some(c), "providerId")
                .map(js_string)
                .unwrap_or_default();
            let provider_name = field(Some(c), "providerName")
                .filter(|v| truthy(v))
                .map(js_string)
                .unwrap_or_else(|| provider_id.clone());
            let enabled = field(Some(c), "enabled") != Some(&Value::Bool(false));
            let model = field(Some(c), "model").filter(|v| truthy(v)).map(js_string);
            let effort = field(Some(c), "effort")
                .filter(|v| truthy(v))
                .map(js_string);
            let auto_model = truthy_opt(field(Some(c), "autoModel"));
            let priority = field(Some(c), "priority")
                .and_then(Value::as_i64)
                .unwrap_or((idx as i64) + 1);
            let is_official = field(Some(c), "trustDomain")
                .and_then(Value::as_str)
                .is_some_and(|d| d == "official");
            let guard_blocked_reason = if is_exhausted(c) {
                Some(
                    field(Some(c), "limitReason")
                        .and_then(Value::as_str)
                        .unwrap_or("exhausted")
                        .to_string(),
                )
            } else {
                None
            };
            // 若调用方提供真实 limitEntry（含刷新时间戳），先与异常健康账本做因果对齐（充值/刷新后自动解冻）
            let real_limit_entry = field(Some(c), "limitEntry").filter(|v| truthy(v)).cloned();
            if let Some(ref entry) = real_limit_entry {
                health_ledger.reconcile_with_limit_entry(&cli, &provider_id, entry, now_ms);
            }
            let model_options = extract_model_options(c);
            // 线路级信号只看 provider/CLI 层；型号级硬阻断单独收集，避免默认型号
            // 坏掉时整条线路被排除。
            let route_health = health_ledger.evaluate_route(&cli, &provider_id, None, now_ms);
            let blocked_models: Vec<String> = if route_health.hard_blocked {
                Vec::new()
            } else {
                let mut pool_models: Vec<String> = model.iter().cloned().collect();
                pool_models.extend(model_options.iter().cloned());
                pool_models
                    .into_iter()
                    .filter(|m| {
                        let trimmed = m.trim();
                        !trimmed.is_empty()
                            && health_ledger
                                .evaluate_route(&cli, &provider_id, Some(trimmed), now_ms)
                                .hard_blocked
                    })
                    .collect()
            };
            let limit_entry = real_limit_entry.or_else(|| {
                field(Some(c), "usedPercent")
                    .and_then(Value::as_f64)
                    .map(|u| {
                        json!({
                            "fetchedAt": now_ms,
                            "status": "ok",
                            "summary": { "usedPercentage": u }
                        })
                    })
            });
            SmartCandidateInput {
                index: idx,
                cli,
                provider_id,
                provider_name,
                enabled,
                model,
                model_options,
                auto_model,
                effort,
                priority,
                is_official,
                cli_available: true,
                limit_entry,
                guard_blocked_reason,
                in_flight_turns: 0,
                claude_workflow: field(Some(c), "claudeWorkflow").and_then(Value::as_bool),
                route_health: Some(route_health),
                blocked_models,
            }
        })
        .collect();

    let health_notes: Vec<String> = inputs
        .iter()
        .filter_map(|c| c.route_health.as_ref().and_then(|h| h.context_note.clone()))
        .collect();

    let req = SmartSelectRequest {
        home_cli: home_cli.to_string(),
        now_ms,
        stale_after_ms: 5.0 * 60_000.0,
        task: TaskEvalInput {
            text: prompt_text.to_string(),
            previous_failed,
            external_verdict: external,
            route_health_notes: health_notes,
            tier_nudge,
            previous_turn: (previous_model.is_some() || session_tier.is_some()).then(|| {
                smart_routing::PreviousTurn {
                    model: previous_model,
                    tier: session_tier,
                    ..Default::default()
                }
            }),
            ..Default::default()
        },
        candidates: inputs,
        attempted_provider_ids: attempted_ids,
        sticky_cli: Some(home_cli.to_string()),
        sticky_provider_id: sticky_provider_id.map(str::to_string),
        sticky: sticky_enabled(selection),
        prefer_max_quota: prefers_max_quota(selection),
        allow_auto_effort: smart_allow_auto_effort(selection),
        allow_cross_cli,
        allow_cross_trust: truthy_opt(field(Some(selection), "allowCrossTrust")),
        background_active,
        preference: smart_preference_of(selection),
        sticky_hysteresis: smart_routing::DEFAULT_STICKY_HYSTERESIS,
        cross_cli_penalty: smart_routing::DEFAULT_CROSS_CLI_PENALTY,
    };

    let result = smart_routing::select_best(&req);
    let skipped = Value::Array(
        result
            .skipped
            .iter()
            .map(|row| {
                record(vec![
                    ("providerId", Value::String(row.provider_id.clone())),
                    ("reason", Value::String(row.reason.clone())),
                ])
            })
            .collect(),
    );

    let routing_summary = json!({
        "source": "smart",
        "evaluatorSource": result.demand.source,
        "tier": result.demand.tier.as_str(),
        "tierLabel": result.demand.tier.zh_label(),
        "complexity": result.demand.complexity,
        "requiredScore": result.demand.required_score,
        "domain": result.demand.domain,
        "escalated": result.demand.escalated_by_retry,
        "confidence": result.demand.confidence,
        "evalReason": result.demand.reason,
        "fallbackReason": result.demand.fallback_reason,
        "evalLatencyMs": result.demand.latency_ms,
        "reasonSummary": result.reason_summary,
        "effectiveIntelligence": result.chosen.as_ref().map(|p| p.effective_intelligence),
        "chosenEffort": result.chosen.as_ref().and_then(|p| p.effort.clone()),
        "quotaPressure": result.chosen.as_ref().map(|p| p.quota_pressure),
    });

    let picked = result.chosen.and_then(|pick| {
        let mut base = candidates.get(pick.candidate_index)?.clone();
        if let Some(obj) = base.as_object_mut() {
            if let Some(model) = pick.model {
                obj.insert("model".to_string(), Value::String(model));
            }
            if let Some(effort) = pick.effort {
                obj.insert("effort".to_string(), Value::String(effort));
            }
            obj.insert(
                "effectiveIntelligence".to_string(),
                json!(pick.effective_intelligence),
            );
            obj.insert(
                "smartReason".to_string(),
                Value::String(result.reason_summary.clone()),
            );
        }
        Some(base)
    });

    (picked, skipped, routing_summary)
}

/// The CLI a lane runs: `claude-exp` is the Claude CLI behind another adapter,
/// `codex-exp` likewise for Codex.
fn lane_family(lane: &str) -> &str {
    lane.strip_suffix("-exp").unwrap_or(lane)
}

fn emit_effect(session_id: &str, event: Value) -> Value {
    record(vec![
        ("kind", text("emit")),
        ("sessionId", Value::String(session_id.to_string())),
        ("event", event),
    ])
}

fn info_effect(name: &str, fields: Value) -> Value {
    record(vec![
        ("kind", text("info")),
        ("name", Value::String(name.to_string())),
        ("fields", fields),
    ])
}

fn envelope(value: Value, effects: Vec<Value>) -> Value {
    record(vec![
        ("value", value),
        ("undefined", Value::Bool(false)),
        ("error", Value::Null),
        ("effects", Value::Array(effects)),
    ])
}

fn envelope_undefined(effects: Vec<Value>) -> Value {
    record(vec![
        ("value", Value::Null),
        ("undefined", Value::Bool(true)),
        ("error", Value::Null),
        ("effects", Value::Array(effects)),
    ])
}

fn envelope_error(message: &str, code: &str, effects: Vec<Value>) -> Value {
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
fn project_candidate(candidate: &Value) -> Value {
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
struct Choose {
    attempted: Vec<Value>,
    preferred_tier: Value,
    ladder: Value,
    pinned: Option<Value>,
    sticky_provider_id: Value,
    prefer_cli: Value,
    by_price: bool,
    by_quota: bool,
}

/// `chooseCandidate` — the chosen candidate by identity, plus the skipped rows
/// as the wire shape `{ providerId, reason }`.
fn choose(candidates: &[Value], knobs: &Choose) -> (Option<Value>, Value) {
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
fn safety(decision: &Value, attempt: &Value) -> (bool, Option<String>) {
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

/// Per-session state of one turn closure.
struct Turn {
    session_id: String,
    turn_id: Value,
    cli: String,
    selection: Value,
    candidates: Vec<Value>,
    other_lanes: Vec<Value>,
    routing: Value,
    preferred_tier: Value,
    ladder: Value,
    by_price: bool,
    price_tiered: bool,
    smart_mode: bool,
    prompt_text: String,
    tier_nudge: Option<smart_routing::TierNudge>,
    now_ms: f64,
    attempted: Vec<Value>,
    pending: Option<Value>,
    current: Option<Value>,
    physical_attempt: i64,
    selection_failure_reason: Option<String>,
}

/// The per-session route state and the turns that read it. One instance per
/// `createAutoProviderRuntime` call, exactly like the JS closure it replaced.
#[derive(Default)]
pub struct Runtime {
    sticky: BTreeMap<String, String>,
    current: BTreeMap<String, Value>,
    selection_key: BTreeMap<String, Value>,
    pending: BTreeMap<String, Value>,
    seed_lane: BTreeMap<String, Value>,
    hops: BTreeMap<String, i64>,
    hop_request: BTreeMap<String, String>,
    smart_locks: BTreeMap<String, SmartSessionLock>,
    health: RouteHealthLedger,
    turns: BTreeMap<u64, Turn>,
    next_turn: u64,
}

impl Runtime {
    /// 尝试在缓存保留期（默认 24 小时）内复用会话当前已锁定的智能线路，避免任务进行中频繁切换破坏 Prompt Cache。
    #[allow(clippy::too_many_arguments)]
    fn try_reuse_smart_lock(
        &mut self,
        session_id: &str,
        home_cli: &str,
        selection: &Value,
        candidates: &[Value],
        prompt_text: &str,
        now_ms: f64,
        attempted: &[Value],
        tier_nudge: Option<smart_routing::TierNudge>,
    ) -> Option<(Value, Value)> {
        let interval = smart_reeval_interval_ms(selection);
        if interval <= 0.0 || tier_nudge.is_some() {
            return None;
        }
        let lock = self.smart_locks.get(session_id)?.clone();
        if lock.cli != home_cli {
            return None;
        }
        let anchor = if lock.last_active_at_ms.is_finite() && lock.last_active_at_ms > 0.0 {
            lock.last_active_at_ms
        } else {
            lock.decided_at_ms
        };
        let idle_ms = now_ms - anchor;
        // 超过缓存保留时间（或时钟回拨超过 10 分钟），触发重新智能判定
        if !idle_ms.is_finite() || idle_ms >= interval || idle_ms < -600_000.0 {
            return None;
        }
        // 本轮若包含显式升/降档、高强度提示或纠错/重试信号，允许提前破锁重评（轻量检测，不跑完整本地打分）
        if smart_routing::should_break_cache_lock(prompt_text, 1, tier_nudge, false) {
            return None;
        }
        let candidate = candidates.iter().find(|c| {
            lane_of(c, home_cli) == lock.cli
                && field(Some(c), "providerId").map(js_string).as_deref()
                    == Some(lock.provider_id.as_str())
                && field(Some(c), "enabled") != Some(&Value::Bool(false))
                && !is_exhausted(c)
                && !contains_value(attempted, &provider_id_of(c))
        })?;
        // 锁定线路若当前处于异常冷却期，提前破锁触发重新判定
        let lock_health =
            self.health
                .evaluate_route(&lock.cli, &lock.provider_id, lock.model.as_deref(), now_ms);
        if lock_health.state == "cooling_down" {
            return None;
        }
        // 锁定线路若已接近耗尽（>= 90%），提前破锁重评切换宽裕线路
        if field(Some(candidate), "usedPercent")
            .and_then(Value::as_f64)
            .is_some_and(|u| u >= crate::auto_provider_policy::NEAR_LIMIT_PERCENT)
        {
            return None;
        }
        let mut reused = candidate.clone();
        if let Some(obj) = reused.as_object_mut() {
            if let Some(m) = &lock.model {
                obj.insert("model".to_string(), Value::String(m.clone()));
            }
            if let Some(e) = &lock.effort {
                obj.insert("effort".to_string(), Value::String(e.clone()));
            }
        }
        if let Some(entry) = self.smart_locks.get_mut(session_id) {
            entry.last_active_at_ms = now_ms;
        }
        let remaining_hours = ((interval - idle_ms.max(0.0)) / 3_600_000.0).max(0.1);
        let provider_label = field(Some(&reused), "providerName")
            .filter(|v| truthy(v))
            .map(js_string)
            .unwrap_or_else(|| lock.provider_id.clone());
        let model_label = lock
            .model
            .as_deref()
            .or_else(|| field(Some(&reused), "model").and_then(Value::as_str))
            .unwrap_or("默认模型");
        let summary = format!(
            "缓存保护期内复用当前线路：{} / {}（约 {:.1} 小时后重新智能评估）",
            provider_label, model_label, remaining_hours
        );
        let decision = json!({
            "source": "smart_cached",
            "cacheLocked": true,
            "decidedAt": lock.decided_at_ms,
            "lastActiveAt": now_ms,
            "reevalIntervalMs": interval,
            "reasonSummary": summary,
            "chosenEffort": lock.effort,
        });
        Some((reused, decision))
    }

    /// 判断当前会话这一轮是否需要触发智能判定（如 Aux 语义评估）。
    /// 当会话处于 24h Prompt Cache 锁定窗口内且未触发显式高强度或纠错升级时返回 `false`，
    /// 避免任务进行中产生无谓的 Aux 延迟或破坏缓存。
    pub fn needs_smart_eval(&self, request: &Value) -> bool {
        let session_id = field_text(Some(request), "sessionId").unwrap_or_default();
        let selection = field(Some(request), "selection").unwrap_or(&Value::Null);
        if !is_smart_routing(selection) {
            return false;
        }
        let prompt_text = field(Some(request), "promptText")
            .or_else(|| field(Some(request), "text"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let eval_input = TaskEvalInput {
            text: prompt_text.to_string(),
            turn_count: 1,
            custom_rules: field(Some(selection), "routing")
                .and_then(|r| field(Some(r), "customRules"))
                .and_then(Value::as_str)
                .and_then(smart_routing::clean_custom_rules),
            tier_nudge: smart_routing::TierNudge::parse(
                field(Some(request), "tierNudge").and_then(Value::as_str),
            ),
            ..Default::default()
        };
        // Skip（免评估）和 Inherit（继承上次档位）都不需要一次 Aux 往返：
        // 前者本地规则秒判，后者由 `choose_smart` 合成继承判定。
        let session_tier = self
            .smart_locks
            .get(&session_id)
            .and_then(|lock| lock.tier)
            .or_else(|| {
                field(Some(request), "lastRoute")
                    .and_then(|last| field(Some(last), "tier"))
                    .and_then(Value::as_str)
                    .and_then(parse_tier_text)
            });
        if smart_routing::aux_gate(&eval_input, session_tier) != AuxGate::Eval {
            return false;
        }
        let interval = smart_reeval_interval_ms(selection);
        if interval <= 0.0 || session_id.is_empty() {
            return true;
        }
        let now_ms = field(Some(request), "now").map(js_to_number).unwrap_or(0.0);
        let lock_ts = self
            .smart_locks
            .get(&session_id)
            .map(|l| l.last_active_at_ms.max(l.decided_at_ms))
            .or_else(|| {
                let last = field(Some(request), "lastRoute")?;
                field(Some(last), "lastActiveAt")
                    .or_else(|| field(Some(last), "decidedAt"))
                    .and_then(Value::as_f64)
                    .filter(|n| n.is_finite() && *n > 0.0)
            });
        let Some(last_ts) = lock_ts else {
            return true;
        };
        let idle = now_ms - last_ts;
        if !(idle >= -600_000.0 && idle < interval) {
            return true;
        }
        // 若当前锁定线路正处于异常冷却期，立即破锁触发重新判定
        let lock_cooling = self.smart_locks.get(&session_id).is_some_and(|lock| {
            self.health
                .evaluate_route(&lock.cli, &lock.provider_id, lock.model.as_deref(), now_ms)
                .state
                == "cooling_down"
        });
        // 在 24h 锁内，仅当用户显式升/降档、线路冷却或显式要求深度思考/纠错重试时破锁重评
        smart_routing::should_break_cache_lock(prompt_text, 1, eval_input.tier_nudge, lock_cooling)
    }

    /// 返回当前活跃的线路异常/恢复摘要，供 Aux 评估上下文构建与缓存指纹使用。
    pub fn health_context_notes(&self, now_ms: f64) -> Vec<String> {
        let snap = self.health.status_snapshot(now_ms);
        let mut notes = Vec::new();
        for key in ["active", "recentlyRecovered"] {
            if let Some(arr) = snap.get(key).and_then(Value::as_array) {
                for item in arr {
                    if let Some(note) = item.get("contextNote").and_then(Value::as_str) {
                        if !note.is_empty() && !notes.iter().any(|n| n == note) {
                            notes.push(note.to_string());
                        }
                    }
                }
            }
        }
        notes
    }

    fn record_smart_lock(
        &mut self,
        session_id: &str,
        cli: &str,
        picked: &Value,
        decision: &Value,
        now_ms: f64,
    ) {
        let Some(pid) = field(Some(picked), "providerId")
            .filter(|v| truthy(v))
            .map(js_string)
        else {
            return;
        };
        let model = field(Some(picked), "model")
            .filter(|v| truthy(v))
            .map(js_string);
        let effort = field(Some(picked), "effort")
            .filter(|v| truthy(v))
            .map(js_string);
        self.smart_locks.insert(
            session_id.to_string(),
            SmartSessionLock {
                cli: cli.to_string(),
                provider_id: pid,
                model,
                effort,
                tier: field(Some(decision), "tier")
                    .and_then(Value::as_str)
                    .and_then(parse_tier_text),
                decided_at_ms: now_ms,
                last_active_at_ms: now_ms,
            },
        );
    }
    /// `syncSelection` first half: reset this session's route state when its
    /// policy key changed, then say what host fact (if any) the second half
    /// needs.
    pub fn sync_prepare(&mut self, request: &Value) -> Value {
        let session_id = field_text(Some(request), "sessionId").unwrap_or_default();
        let key = field(Some(request), "key").cloned().unwrap_or(Value::Null);
        let cli = field(Some(request), "cli")
            .map(js_string)
            .unwrap_or_else(|| "claude".to_string());
        let selection = field(Some(request), "selection")
            .cloned()
            .unwrap_or(Value::Null);
        let last = field(Some(request), "lastRoute")
            .cloned()
            .unwrap_or(Value::Null);
        let has_key_field = field(Some(request), "lastRouteHasSelectionKey")
            .map(truthy)
            .unwrap_or(false);
        if self.selection_key.get(&session_id) == Some(&key) {
            return record(vec![("action", text("same"))]);
        }
        let first_seen = !self.selection_key.contains_key(&session_id);
        self.sticky.remove(&session_id);
        self.current.remove(&session_id);
        self.pending.remove(&session_id);
        self.seed_lane.remove(&session_id);
        self.hops.remove(&session_id);
        self.hop_request.remove(&session_id);
        self.smart_locks.remove(&session_id);
        self.selection_key.insert(session_id.clone(), key.clone());
        if !truthy(&last) {
            // seedFromPool also needs a `lastGoodRoute` lookup; JavaScript owns
            // that call and reports back through `sync_finish_seed`.
            let want = truthy(&key) && sticky_enabled(&selection);
            return record(vec![("action", text("seed")), ("want", Value::Bool(want))]);
        }
        if !first_seen || !truthy(&key) || !sticky_enabled(&selection) {
            return record(vec![("action", text("none"))]);
        }
        if let Some(last_cli) = field(Some(&last), "cli") {
            if truthy(last_cli) && js_string(last_cli) != cli {
                return record(vec![("action", text("none"))]);
            }
        }
        let candidates = list_of(field(Some(&selection), "candidates"));
        let last_provider = field(Some(&last), "providerId");
        let found = candidates.iter().find(|item| {
            if field(Some(item), "enabled") == Some(&Value::Bool(false)) {
                return false;
            }
            if !strict_eq(field(Some(item), "providerId"), last_provider) {
                return false;
            }
            match field(Some(item), "cli") {
                Some(item_cli) if truthy(item_cli) => js_string(item_cli) == cli,
                _ => true,
            }
        });
        let Some(candidate) = found else {
            return record(vec![("action", text("none"))]);
        };
        if has_key_field {
            let matches = strict_eq(field(Some(&last), "selectionKey"), Some(&key));
            if matches {
                if let Some(provider) = field(Some(candidate), "providerId") {
                    let pid = js_string(provider);
                    self.sticky.insert(session_id.clone(), pid.clone());
                    if is_smart_routing(&selection) {
                        let decided_at = field(Some(&last), "decidedAt")
                            .or_else(|| field(Some(&last), "lastActiveAt"))
                            .map(js_to_number)
                            .filter(|n| n.is_finite() && *n > 0.0);
                        if let Some(ts) = decided_at {
                            let active_ts = field(Some(&last), "lastActiveAt")
                                .map(js_to_number)
                                .filter(|n| n.is_finite() && *n > 0.0)
                                .unwrap_or(ts);
                            self.smart_locks.insert(
                                session_id,
                                SmartSessionLock {
                                    cli: cli.clone(),
                                    provider_id: pid,
                                    model: field(Some(&last), "model")
                                        .filter(|v| truthy(v))
                                        .map(js_string),
                                    effort: field(Some(&last), "effort")
                                        .filter(|v| truthy(v))
                                        .map(js_string),
                                    tier: field(Some(&last), "tier")
                                        .and_then(Value::as_str)
                                        .and_then(parse_tier_text),
                                    decided_at_ms: ts,
                                    last_active_at_ms: active_ts,
                                },
                            );
                        }
                    }
                }
            }
            return record(vec![("action", text("none"))]);
        }
        record(vec![
            ("action", text("legacy")),
            (
                "candidate",
                record(vec![
                    (
                        "providerId",
                        field(Some(candidate), "providerId")
                            .cloned()
                            .unwrap_or(Value::Null),
                    ),
                    (
                        "model",
                        field(Some(candidate), "model")
                            .cloned()
                            .unwrap_or(Value::Null),
                    ),
                    (
                        "autoModel",
                        Value::Bool(truthy_opt(field(Some(candidate), "autoModel"))),
                    ),
                    ("cli", Value::String(cli)),
                ]),
            ),
        ])
    }

    /// `seedFromPool` second half, once JavaScript has the pool-memory record.
    pub fn sync_finish_seed(&mut self, request: &Value) -> Value {
        let session_id = field_text(Some(request), "sessionId").unwrap_or_default();
        let cli = field(Some(request), "cli")
            .map(js_string)
            .unwrap_or_else(|| "claude".to_string());
        let selection = field(Some(request), "selection")
            .cloned()
            .unwrap_or(Value::Null);
        let Some(seed) = field(Some(request), "seed").filter(|seed| truthy(seed)) else {
            return envelope(Value::Null, Vec::new());
        };
        let Some(provider) = field(Some(seed), "providerId").filter(|value| truthy(value)) else {
            return envelope(Value::Null, Vec::new());
        };
        let seed_cli = match field(Some(seed), "cli") {
            Some(value) if truthy(value) => js_string(value),
            _ => cli.clone(),
        };
        let candidates = list_of(field(Some(&selection), "candidates"));
        let known = candidates.iter().any(|item| {
            field(Some(item), "enabled") != Some(&Value::Bool(false))
                && strict_eq(field(Some(item), "providerId"), Some(provider))
                && {
                    let lane = match field(Some(item), "cli") {
                        Some(value) if truthy(value) => js_string(value),
                        _ => cli.clone(),
                    };
                    lane == seed_cli
                }
        });
        if !known {
            return envelope(Value::Null, Vec::new());
        }
        if seed_cli == cli {
            self.sticky.insert(session_id.clone(), js_string(provider));
        } else if cli_switch(&selection).is_some() && !routing_configured(&selection) {
            self.seed_lane.insert(
                session_id.clone(),
                record(vec![
                    ("cli", Value::String(seed_cli.clone())),
                    ("providerId", provider.clone()),
                ]),
            );
        } else {
            return envelope(Value::Null, Vec::new());
        }
        let fields = record(vec![
            ("sessionId", Value::String(session_id.clone())),
            ("cli", Value::String(seed_cli)),
            ("providerId", provider.clone()),
            ("succeededAt", or_null(field(Some(seed), "succeededAt"))),
        ]);
        envelope(
            Value::Null,
            vec![info_effect("auto_provider_pool_memory_seed", fields)],
        )
    }

    /// The legacy (unsigned) route match: the persisted model must still be one
    /// the line runs.
    pub fn sync_finish_legacy(&mut self, request: &Value) -> Value {
        let session_id = field_text(Some(request), "sessionId").unwrap_or_default();
        if !field(Some(request), "found").map(truthy).unwrap_or(false) {
            return envelope(Value::Null, Vec::new());
        }
        let choices = list_of(field(Some(request), "choices"));
        let model = field(Some(request), "model")
            .cloned()
            .unwrap_or(Value::Null);
        let last_model = field(Some(request), "lastModel")
            .cloned()
            .unwrap_or(Value::Null);
        let matches = if choices.is_empty() {
            or_null(Some(&last_model)) == model
        } else {
            contains_value(&choices, &last_model)
        };
        if matches {
            if let Some(provider) = field(Some(request), "providerId") {
                self.sticky.insert(session_id, js_string(provider));
            }
        }
        envelope(Value::Null, Vec::new())
    }

    /// `planTurn`: may this turn run on another lane?
    pub fn plan_turn(&mut self, request: &Value) -> Value {
        let session_id = field_text(Some(request), "sessionId").unwrap_or_default();
        let cli = field(Some(request), "cli")
            .map(js_string)
            .unwrap_or_else(|| "claude".to_string());
        let selection = field(Some(request), "selection")
            .cloned()
            .unwrap_or(Value::Null);
        let candidates = list_of(field(Some(request), "candidates"));
        let ladder = field(Some(request), "ladder")
            .cloned()
            .unwrap_or(Value::Null);
        let decision = field(Some(request), "routingDecision")
            .cloned()
            .unwrap_or(Value::Null);
        let by_price = field(Some(request), "byPrice").map(truthy).unwrap_or(false);
        let price_tiered = field(Some(request), "priceTiered")
            .map(truthy)
            .unwrap_or(false);
        let origin_continue = field(Some(request), "originContinue")
            .map(truthy)
            .unwrap_or(false);
        let direct_input = field(Some(request), "directUserInput")
            .map(truthy)
            .unwrap_or(false);
        let background = field(Some(request), "backgroundNotification")
            .map(truthy)
            .unwrap_or(false);
        let available = |lane: &str| -> bool {
            field(Some(request), "availability")
                .and_then(|map| field(Some(map), lane))
                .map(|value| value == &Value::Bool(true))
                .unwrap_or(true)
        };

        // Independent user/scheduler deliveries get their own switch budget.
        // A redelivery or an automatic continuation stays on the same budget.
        if !background && (!origin_continue || direct_input) {
            if let Some(id) = request
                .get("requestId")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
            {
                if self.hop_request.get(&session_id).map(String::as_str) != Some(id) {
                    self.hop_request.insert(session_id.clone(), id.to_owned());
                    self.hops.remove(&session_id);
                }
            }
        }
        let pending = self.pending.get(&session_id).cloned();
        if let Some(pending) = &pending {
            // Re-admission is completing an already reserved switch, not
            // choosing another lane. It must neither spend another hop nor
            // discard the destination while the host temporarily cannot use it.
            if background {
                return envelope(Value::Null, Vec::new());
            }
            if let Some(pending_cli) = field(Some(pending), "cli").filter(|value| truthy(value)) {
                if js_string(pending_cli) != cli {
                    if !available(&js_string(pending_cli)) {
                        return envelope(Value::Null, Vec::new());
                    }
                    let mut effects = Vec::new();
                    let value = self.plan(
                        &session_id,
                        &cli,
                        pending,
                        None,
                        &Value::Null,
                        false,
                        &mut effects,
                    );
                    return envelope(value, effects);
                }
            }
            return envelope(Value::Null, Vec::new());
        }
        let hops = self.hops.get(&session_id).copied().unwrap_or(0);
        if (hops as f64) >= max_attempts(&selection) {
            return envelope(Value::Null, Vec::new());
        }
        let reachable: Vec<Value> = candidates
            .iter()
            .filter(|candidate| {
                lane_of(candidate, &cli) == cli || available(&lane_of(candidate, &cli))
            })
            .cloned()
            .collect();
        let preferred_tier = or_null(field(Some(&decision), "tier"));
        let sticky = if sticky_enabled(&selection) {
            self.sticky
                .get(&session_id)
                .map(|id| Value::String(id.clone()))
                .unwrap_or(Value::Null)
        } else {
            Value::Null
        };
        let choose_list = |list: Vec<Value>| -> Option<Value> {
            let knobs = Choose {
                attempted: Vec::new(),
                preferred_tier: preferred_tier.clone(),
                ladder: ladder.clone(),
                pinned: None,
                sticky_provider_id: sticky.clone(),
                prefer_cli: Value::String(cli.clone()),
                by_price,
                by_quota: prefers_max_quota(&selection),
            };
            choose(&list, &knobs).0
        };
        let lane_list = |keep: &dyn Fn(&str) -> bool| -> Vec<Value> {
            reachable
                .iter()
                .filter(|candidate| keep(&lane_of(candidate, &cli)))
                .cloned()
                .collect()
        };
        if background {
            // A background notification reports on tools of this lane's
            // session, so it stays while the lane still has a usable line.
            // Once the lane is out of lines nothing else would wake an
            // unattended run, so it may move to a sibling adapter of the same
            // CLI (claude <-> claude-exp, codex <-> codex-exp), never to an
            // unrelated CLI. A reservation or a remembered lane belongs to the
            // next ordinary turn and is left untouched.
            if pending.is_some() || choose_list(lane_list(&|lane| lane == cli)).is_some() {
                return envelope(Value::Null, Vec::new());
            }
            let family = lane_family(&cli).to_string();
            let siblings = lane_list(&|lane| lane != cli && lane_family(lane) == family);
            let Some(picked) = choose_list(siblings) else {
                return envelope(Value::Null, Vec::new());
            };
            let mut effects = Vec::new();
            let value = self.reserve(
                &session_id,
                &cli,
                &picked,
                "auto_cli_background_fallback",
                &Value::Null,
                false,
                &mut effects,
            );
            return envelope(value, effects);
        }
        // A continuation stays on its lane unless a handoff reserved another
        // one, or that lane is already out of usable lines.
        if origin_continue && !direct_input {
            if routing_configured(&selection) {
                return envelope(Value::Null, Vec::new());
            }
            let home_usable = candidates.iter().any(|candidate| {
                lane_of(candidate, &cli) == cli
                    && field(Some(candidate), "enabled") != Some(&Value::Bool(false))
                    && !is_exhausted(candidate)
            });
            if home_usable {
                return envelope(Value::Null, Vec::new());
            }
        }
        if let Some(seed) = self.seed_lane.remove(&session_id) {
            let seed_cli = field_text(Some(&seed), "cli").unwrap_or_default();
            let remembered = candidates.iter().find(|candidate| {
                field_text(Some(candidate), "cli").as_deref() == Some(seed_cli.as_str())
                    && strict_eq(
                        field(Some(candidate), "providerId"),
                        field(Some(&seed), "providerId"),
                    )
                    && field(Some(candidate), "enabled") != Some(&Value::Bool(false))
                    && !is_exhausted(candidate)
            });
            if let Some(remembered) = remembered {
                if available(&lane_of(remembered, &cli)) {
                    let reservation = record(vec![
                        ("sessionId", Value::String(session_id.clone())),
                        ("originTurnId", Value::Null),
                        ("fromCli", Value::String(cli.clone())),
                        ("cli", Value::String(seed_cli)),
                        ("fromProviderId", Value::Null),
                        ("fromProviderName", Value::Null),
                        ("providerId", provider_id_of(remembered)),
                        (
                            "providerName",
                            or_null(field(Some(remembered), "providerName")),
                        ),
                        ("model", or_null(field(Some(remembered), "model"))),
                        ("reasonCode", text("auto_pool_memory")),
                        ("planned", Value::Bool(true)),
                    ]);
                    self.pending.insert(session_id.clone(), reservation.clone());
                    self.hops.insert(session_id.clone(), hops + 1);
                    let mut effects = Vec::new();
                    let value = self.plan(
                        &session_id,
                        &cli,
                        &reservation,
                        Some(remembered),
                        &Value::Null,
                        false,
                        &mut effects,
                    );
                    return envelope(value, effects);
                }
            }
        }
        let smart_mode = is_smart_routing(&selection);
        let prompt_text = field(Some(request), "promptText")
            .or_else(|| field(Some(request), "text"))
            .filter(|v| truthy(v))
            .map(js_string)
            .unwrap_or_default();
        let now_ms = field(Some(request), "now")
            .map(js_to_number)
            .filter(|n| n.is_finite() && *n > 0.0)
            .unwrap_or_else(crate::auth_runtime::now_ms);
        let tier_nudge = smart_routing::TierNudge::parse(
            field(Some(request), "tierNudge").and_then(Value::as_str),
        );
        let mut decision_for_plan = decision.clone();
        let picked = if smart_mode {
            // 缓存保护期内当前 CLI 线路健康，直接留在原 CLI 保护 Prompt Cache，不触发跨 CLI 切换
            if self
                .try_reuse_smart_lock(
                    &session_id,
                    &cli,
                    &selection,
                    &reachable,
                    &prompt_text,
                    now_ms,
                    &[],
                    tier_nudge,
                )
                .is_some()
            {
                return envelope(Value::Null, Vec::new());
            }
            let session_tier = self.smart_locks.get(&session_id).and_then(|l| l.tier);
            let previous_model = self
                .smart_locks
                .get(&session_id)
                .and_then(|l| l.model.clone());
            let allow_cross = cli_switch(&selection).as_deref() == Some("routing");
            if allow_cross {
                let (picked, _, smart_decision) = choose_smart(
                    &mut self.health,
                    &reachable,
                    &cli,
                    &selection,
                    &prompt_text,
                    now_ms,
                    &decision,
                    &[],
                    sticky.as_str(),
                    true,
                    false,
                    false,
                    session_tier,
                    previous_model,
                    tier_nudge,
                );
                decision_for_plan = smart_decision;
                picked
            } else {
                let home_list = lane_list(&|lane| lane == cli);
                let (home_pick, _, _) = choose_smart(
                    &mut self.health,
                    &home_list,
                    &cli,
                    &selection,
                    &prompt_text,
                    now_ms,
                    &decision,
                    &[],
                    sticky.as_str(),
                    false,
                    false,
                    false,
                    session_tier,
                    previous_model.clone(),
                    tier_nudge,
                );
                if home_pick.is_some() {
                    return envelope(Value::Null, Vec::new());
                }
                let other_list = lane_list(&|lane| lane != cli);
                let (other_pick, _, smart_decision) = choose_smart(
                    &mut self.health,
                    &other_list,
                    &cli,
                    &selection,
                    &prompt_text,
                    now_ms,
                    &decision,
                    &[],
                    None,
                    true,
                    false,
                    false,
                    session_tier,
                    previous_model,
                    tier_nudge,
                );
                decision_for_plan = smart_decision;
                other_pick
            }
        } else {
            match cli_switch(&selection).as_deref() {
                Some("routing") => choose_list(reachable.clone()),
                _ => {
                    if choose_list(lane_list(&|lane| lane == cli)).is_some() {
                        return envelope(Value::Null, Vec::new());
                    }
                    choose_list(lane_list(&|lane| lane != cli))
                }
            }
        };
        let Some(picked) = picked else {
            return envelope(Value::Null, Vec::new());
        };
        if lane_of(&picked, &cli) == cli {
            return envelope(Value::Null, Vec::new());
        }
        let reason_code = if cli_switch(&selection).as_deref() == Some("routing") {
            if smart_mode {
                "auto_cli_smart_routing"
            } else {
                "auto_cli_routing"
            }
        } else {
            "auto_cli_failover"
        };
        let mut effects = Vec::new();
        let value = self.reserve(
            &session_id,
            &cli,
            &picked,
            reason_code,
            &decision_for_plan,
            price_tiered,
            &mut effects,
        );
        envelope(value, effects)
    }

    /// Reserve `picked`'s lane for the next turn, then narrate the switch.
    #[allow(clippy::too_many_arguments)]
    fn reserve(
        &mut self,
        session_id: &str,
        cli: &str,
        picked: &Value,
        reason_code: &str,
        decision: &Value,
        price_tiered: bool,
        effects: &mut Vec<Value>,
    ) -> Value {
        let reservation = record(vec![
            ("sessionId", Value::String(session_id.to_string())),
            ("originTurnId", Value::Null),
            ("fromCli", Value::String(cli.to_string())),
            ("cli", Value::String(lane_of(picked, cli))),
            ("fromProviderId", Value::Null),
            ("fromProviderName", Value::Null),
            ("providerId", provider_id_of(picked)),
            ("providerName", or_null(field(Some(picked), "providerName"))),
            ("model", or_null(field(Some(picked), "model"))),
            ("effort", or_null(field(Some(picked), "effort"))),
            ("reasonCode", text(reason_code)),
            ("planned", Value::Bool(true)),
        ]);
        self.pending
            .insert(session_id.to_string(), reservation.clone());
        let hops = self.hops.get(session_id).copied().unwrap_or(0);
        self.hops.insert(session_id.to_string(), hops + 1);
        self.plan(
            session_id,
            cli,
            &reservation,
            Some(picked),
            decision,
            price_tiered,
            effects,
        )
    }

    /// `plan(...)`: narrate an existing reservation and hand back the switch.
    #[allow(clippy::too_many_arguments)]
    fn plan(
        &mut self,
        session_id: &str,
        from_cli: &str,
        reservation: &Value,
        candidate: Option<&Value>,
        decision: &Value,
        price_tiered: bool,
        effects: &mut Vec<Value>,
    ) -> Value {
        let mut event = map();
        put(&mut event, "type", text("provider_auto_route"));
        put(&mut event, "version", Value::from(1));
        put(&mut event, "mode", text("auto"));
        put(
            &mut event,
            "sessionId",
            Value::String(session_id.to_string()),
        );
        put(&mut event, "turnId", Value::Null);
        put(&mut event, "routePhase", text("cli_switch_planned"));
        put(
            &mut event,
            "cli",
            field(Some(reservation), "cli")
                .cloned()
                .unwrap_or(Value::Null),
        );
        put(&mut event, "fromCli", Value::String(from_cli.to_string()));
        put(
            &mut event,
            "providerId",
            field(Some(reservation), "providerId")
                .cloned()
                .unwrap_or(Value::Null),
        );
        put(
            &mut event,
            "providerName",
            or_null(field(Some(reservation), "providerName")),
        );
        put(
            &mut event,
            "model",
            or_null(field(Some(reservation), "model")),
        );
        put(&mut event, "tier", or_null(field(candidate, "tier")));
        put(
            &mut event,
            "reasonCode",
            or_null(field(Some(reservation), "reasonCode")),
        );
        put(&mut event, "routing", decision.clone());
        if price_tiered {
            if let Some(price) = field(candidate, "price").filter(|price| truthy(price)) {
                put(
                    &mut event,
                    "price",
                    field(Some(price), "blended")
                        .cloned()
                        .unwrap_or(Value::Null),
                );
                put(
                    &mut event,
                    "priceSource",
                    or_null(field(Some(price), "source")),
                );
            }
        }
        let event = object(event);
        effects.push(emit_effect(session_id, event));
        let fields = record(vec![
            ("sessionId", Value::String(session_id.to_string())),
            ("fromCli", Value::String(from_cli.to_string())),
            (
                "cli",
                field(Some(reservation), "cli")
                    .cloned()
                    .unwrap_or(Value::Null),
            ),
            (
                "providerId",
                field(Some(reservation), "providerId")
                    .cloned()
                    .unwrap_or(Value::Null),
            ),
            (
                "reasonCode",
                or_null(field(Some(reservation), "reasonCode")),
            ),
        ]);
        effects.push(info_effect("auto_provider_cli_switch_planned", fields));
        record(vec![
            (
                "cli",
                field(Some(reservation), "cli")
                    .cloned()
                    .unwrap_or(Value::Null),
            ),
            ("fromCli", Value::String(from_cli.to_string())),
            (
                "providerId",
                field(Some(reservation), "providerId")
                    .cloned()
                    .unwrap_or(Value::Null),
            ),
            (
                "providerName",
                or_null(field(Some(reservation), "providerName")),
            ),
            ("model", or_null(field(Some(reservation), "model"))),
            (
                "reasonCode",
                or_null(field(Some(reservation), "reasonCode")),
            ),
        ])
    }

    /// `beginTurn`: pin this turn's pool and return a handle to it.
    pub fn begin_turn(&mut self, request: &Value) -> Value {
        let session_id = field_text(Some(request), "sessionId").unwrap_or_default();
        let turn_id = field(Some(request), "turnId")
            .cloned()
            .unwrap_or(Value::Null);
        let cli = field(Some(request), "cli")
            .map(js_string)
            .unwrap_or_else(|| "claude".to_string());
        let selection = field(Some(request), "selection")
            .cloned()
            .unwrap_or(Value::Null);
        let pool = list_of(field(Some(request), "candidates"));
        let routing = field(Some(request), "routingDecision")
            .cloned()
            .unwrap_or(Value::Null);
        let ladder = field(Some(request), "ladder")
            .cloned()
            .unwrap_or(Value::Null);
        let by_price = field(Some(request), "byPrice").map(truthy).unwrap_or(false);
        let price_tiered = field(Some(request), "priceTiered")
            .map(truthy)
            .unwrap_or(false);
        let smart_mode = is_smart_routing(&selection);
        let prompt_text = field(Some(request), "promptText")
            .or_else(|| field(Some(request), "text"))
            .filter(|v| truthy(v))
            .map(js_string)
            .unwrap_or_default();
        let tier_nudge = smart_routing::TierNudge::parse(
            field(Some(request), "tierNudge").and_then(Value::as_str),
        );
        let now_ms = field(Some(request), "now")
            .map(js_to_number)
            .filter(|n| n.is_finite() && *n > 0.0)
            .unwrap_or_else(crate::auth_runtime::now_ms);
        let (candidates, other_lanes): (Vec<Value>, Vec<Value>) = pool
            .into_iter()
            .partition(|candidate| lane_of(candidate, &cli) == cli);
        let preferred_tier = or_null(field(Some(&routing), "tier"));
        if !self.pending_cli_switch(&session_id, &cli).is_null() {
            // Configuration admission must apply the reserved lane before a
            // turn can select a provider. Keeping the reservation lets a busy
            // or interrupted switch resume without falling back to the spent
            // lane and misreporting an exhausted provider pool.
            return envelope_error(
                "Auto Provider must apply the pending CLI switch before starting the turn",
                "AUTO_PROVIDER_CLI_SWITCH_REQUIRED",
                Vec::new(),
            );
        }
        let pending = self.pending.get(&session_id).cloned();
        let mut attempted = Vec::new();
        if let Some(reservation) = &pending {
            if let Some(from) =
                field(Some(reservation), "fromProviderId").filter(|value| truthy(value))
            {
                let from_cli_ok = match field(Some(reservation), "fromCli") {
                    Some(value) if truthy(value) => js_string(value) == cli,
                    _ => true,
                };
                if from_cli_ok {
                    attempted.push(from.clone());
                }
            }
        }
        self.next_turn += 1;
        let handle = self.next_turn;
        let turn = Turn {
            session_id,
            turn_id,
            cli,
            selection,
            candidates,
            other_lanes,
            routing,
            preferred_tier,
            ladder,
            by_price,
            price_tiered,
            smart_mode,
            prompt_text,
            tier_nudge,
            now_ms,
            attempted,
            pending,
            current: None,
            physical_attempt: 0,
            selection_failure_reason: None,
        };
        self.turns.insert(handle, turn);
        while self.turns.len() > MAX_TURNS {
            let oldest = *self.turns.keys().next().expect("non-empty");
            self.turns.remove(&oldest);
        }
        envelope(record(vec![("handle", Value::from(handle))]), Vec::new())
    }

    fn with_turn<R>(
        &mut self,
        handle: u64,
        f: impl FnOnce(&mut Self, &mut Turn) -> R,
    ) -> Option<R> {
        let mut turn = self.turns.remove(&handle)?;
        let result = f(self, &mut turn);
        self.turns.insert(handle, turn);
        Some(result)
    }

    /// `initial()`.
    pub fn turn_initial(&mut self, handle: u64) -> Value {
        self.with_turn(handle, |runtime, turn| {
            let mut effects = Vec::new();
            match runtime.select(turn, &mut effects, "auto_initial_selection") {
                Some(value) => envelope(value, effects),
                None => envelope_error(
                    "Auto Provider has no eligible candidate",
                    "AUTO_PROVIDER_POOL_EXHAUSTED",
                    effects,
                ),
            }
        })
        .unwrap_or_else(|| {
            envelope_error(
                "unknown auto provider turn",
                "AUTO_PROVIDER_TURN_UNKNOWN",
                Vec::new(),
            )
        })
    }

    /// `failover(decision, attempt)`.
    pub fn turn_failover(&mut self, request: &Value) -> Value {
        let handle = field(Some(request), "handle")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let decision = field(Some(request), "decision")
            .cloned()
            .unwrap_or(Value::Null);
        let attempt = field(Some(request), "attempt")
            .cloned()
            .unwrap_or(Value::Null);
        let now = field(Some(request), "now")
            .map(js_to_number)
            .unwrap_or(f64::NAN);
        let background = field(Some(request), "backgroundActive")
            .map(truthy)
            .unwrap_or(false);
        self.with_turn(handle, |runtime, turn| {
            let mut effects = Vec::new();
            // 对本次失败归因并记录到自适应健康账本（409 负载冲突短冷却、请求侧错误不惩罚）
            let fail_ts = if now.is_finite() && now > 0.0 {
                now
            } else {
                turn.now_ms
            };
            if let Some(report) =
                extract_fault_report(&turn.cli, &decision, &attempt, turn.current.as_ref())
            {
                let analysis = runtime.health.record_failure(&report, fail_ts);
                if analysis.penalize {
                    runtime.smart_locks.remove(&turn.session_id);
                }
            }
            let (ok, reason) = safety(&decision, &attempt);
            if !ok {
                let current = turn.current.clone();
                let reason = reason.unwrap_or_else(|| "unknown".to_string());
                runtime.publish(
                    turn,
                    &mut effects,
                    "blocked",
                    current.as_ref(),
                    &[("reasonCode", Value::String(reason))],
                );
                return envelope(Value::Null, effects);
            }
            if background {
                let current = turn.current.clone();
                runtime.publish(
                    turn,
                    &mut effects,
                    "blocked",
                    current.as_ref(),
                    &[("reasonCode", text("background_tasks_active"))],
                );
                let value = runtime.terminal_failure(
                    turn,
                    &decision,
                    "auto_background_tasks_active",
                    &attempt,
                );
                return envelope(value, effects);
            }
            let safety_reason = reason.unwrap_or_default();
            let Some(result) = runtime.select(turn, &mut effects, &safety_reason) else {
                let terminal = turn
                    .selection_failure_reason
                    .clone()
                    .unwrap_or_else(|| "provider_exhausted".to_string());
                let value = runtime.terminal_failure(
                    turn,
                    &decision,
                    &format!("auto_{terminal}"),
                    &attempt,
                );
                return envelope(value, effects);
            };
            let from_candidate = turn
                .candidates
                .iter()
                .find(|candidate| {
                    strict_eq(
                        field(Some(candidate), "providerId"),
                        field(Some(&attempt), "providerId"),
                    )
                })
                .cloned();
            let from_id = field(Some(&attempt), "providerId")
                .cloned()
                .unwrap_or(Value::Null);
            let category = field(Some(&decision), "error")
                .and_then(|error| field(Some(error), "category"))
                .cloned()
                .unwrap_or_else(|| text("unknown"));
            let provider_failover = record(vec![
                ("fromProviderId", from_id.clone()),
                (
                    "toProviderId",
                    field(Some(&result), "providerId")
                        .cloned()
                        .unwrap_or(Value::Null),
                ),
                (
                    "fromTrustDomain",
                    or_null(field(from_candidate.as_ref(), "trustDomain")),
                ),
                (
                    "toTrustDomain",
                    or_null(field(turn.current.as_ref(), "trustDomain")),
                ),
                ("category", category),
            ]);
            // `{ ...decision, action, reason, delayMs, retryAt, attempt, providerFailover }`.
            let mut retry = match decision.clone() {
                Value::Object(map) => map,
                _ => map(),
            };
            retry.insert("action".to_string(), text("retry"));
            retry.insert("reason".to_string(), text("provider_failover"));
            retry.insert("delayMs".to_string(), Value::from(0));
            retry.insert("retryAt".to_string(), Value::from(now));
            retry.insert(
                "attempt".to_string(),
                Value::from(turn.physical_attempt - 1),
            );
            retry.insert("providerFailover".to_string(), provider_failover);
            let from_name = or_null(field(from_candidate.as_ref(), "providerName"));
            let from_name = if truthy(&from_name) {
                from_name
            } else if truthy(&from_id) {
                from_id
            } else {
                Value::Null
            };
            let value = record(vec![
                ("invocationOptions", result),
                ("decision", object(retry)),
                ("fromProviderName", from_name),
                (
                    "toProviderName",
                    or_null(field(turn.current.as_ref(), "providerName")),
                ),
            ]);
            envelope(value, effects)
        })
        .unwrap_or_else(|| {
            envelope_error(
                "unknown auto provider turn",
                "AUTO_PROVIDER_TURN_UNKNOWN",
                Vec::new(),
            )
        })
    }

    /// `prepareHandoff(decision, attempt)`.
    pub fn turn_prepare_handoff(&mut self, request: &Value) -> Value {
        let handle = field(Some(request), "handle")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let decision = field(Some(request), "decision")
            .cloned()
            .unwrap_or(Value::Null);
        let attempt = field(Some(request), "attempt")
            .cloned()
            .unwrap_or(Value::Null);
        let background = field(Some(request), "backgroundActive")
            .map(truthy)
            .unwrap_or(false);
        let available = |lane: &str| -> bool {
            field(Some(request), "availability")
                .and_then(|map| field(Some(map), lane))
                .map(|value| value == &Value::Bool(true))
                .unwrap_or(true)
        };
        self.with_turn(handle, |runtime, turn| {
            let mut effects = Vec::new();
            if let Some(report) =
                extract_fault_report(&turn.cli, &decision, &attempt, turn.current.as_ref())
            {
                let analysis = runtime.health.record_failure(&report, turn.now_ms);
                if analysis.penalize {
                    runtime.smart_locks.remove(&turn.session_id);
                }
            }
            let (ok, reason) = safety(&decision, &attempt);
            let reason = reason.unwrap_or_default();
            let unsafe_handoff = !ok && UNSAFE_HANDOFF_REASONS.contains(&reason.as_str());
            let switching = cli_switch(&turn.selection).is_some();
            if !unsafe_handoff && !(ok && switching) {
                return envelope(Value::Null, effects);
            }
            if background {
                return envelope(Value::Null, effects);
            }
            let mut excluded = turn.attempted.clone();
            if let Some(provider) =
                field(Some(&attempt), "providerId").filter(|value| truthy(value))
            {
                if !contains_value(&excluded, provider) {
                    excluded.push(provider.clone());
                }
            }
            let by_quota = prefers_max_quota(&turn.selection);
            let build = |list: &[Value]| -> (Option<Value>, Value) {
                let knobs = Choose {
                    attempted: excluded.clone(),
                    preferred_tier: turn.preferred_tier.clone(),
                    ladder: turn.ladder.clone(),
                    pinned: None,
                    sticky_provider_id: Value::Null,
                    prefer_cli: Value::Null,
                    by_price: turn.by_price,
                    by_quota,
                };
                choose(list, &knobs)
            };
            let (mut picked, mut skipped) = if unsafe_handoff {
                build(&turn.candidates)
            } else {
                (None, Value::Array(Vec::new()))
            };
            if picked.is_none() && switching {
                let hops = runtime.hops.get(&turn.session_id).copied().unwrap_or(0);
                if (hops as f64) < max_attempts(&turn.selection) {
                    let other: Vec<Value> = turn
                        .other_lanes
                        .iter()
                        .filter(|candidate| available(&lane_of(candidate, &turn.cli)))
                        .cloned()
                        .collect();
                    let (next, next_skipped) = build(&other);
                    picked = next;
                    skipped = next_skipped;
                }
            }
            let Some(picked) = picked else {
                return envelope(Value::Null, effects);
            };
            let reason_code = if unsafe_handoff {
                reason.clone()
            } else {
                "lane_pool_exhausted".to_string()
            };
            let from_provider = field(Some(&attempt), "providerId")
                .filter(|value| truthy(value))
                .cloned()
                .or_else(|| {
                    field(turn.current.as_ref(), "providerId")
                        .filter(|value| truthy(value))
                        .cloned()
                })
                .unwrap_or(Value::Null);
            let from_name = turn
                .candidates
                .iter()
                .find(|candidate| {
                    strict_eq(
                        field(Some(candidate), "providerId"),
                        field(Some(&attempt), "providerId"),
                    )
                })
                .and_then(|candidate| {
                    field(Some(candidate), "providerName")
                        .filter(|value| truthy(value))
                        .cloned()
                })
                .or_else(|| {
                    field(Some(&attempt), "providerId")
                        .filter(|value| truthy(value))
                        .cloned()
                })
                .or_else(|| {
                    field(turn.current.as_ref(), "providerName")
                        .filter(|value| truthy(value))
                        .cloned()
                })
                .unwrap_or(Value::Null);
            let mut reservation = map();
            put(
                &mut reservation,
                "sessionId",
                Value::String(turn.session_id.clone()),
            );
            put(&mut reservation, "originTurnId", turn.turn_id.clone());
            put(&mut reservation, "fromProviderId", from_provider.clone());
            put(&mut reservation, "fromProviderName", from_name.clone());
            put(&mut reservation, "providerId", provider_id_of(&picked));
            put(
                &mut reservation,
                "providerName",
                or_null(field(Some(&picked), "providerName")),
            );
            put(
                &mut reservation,
                "model",
                or_null(field(Some(&picked), "model")),
            );
            put(
                &mut reservation,
                "reasonCode",
                Value::String(reason_code.clone()),
            );
            if lane_of(&picked, &turn.cli) != turn.cli {
                put(
                    &mut reservation,
                    "cli",
                    Value::String(lane_of(&picked, &turn.cli)),
                );
                put(&mut reservation, "fromCli", Value::String(turn.cli.clone()));
                let hops = runtime.hops.get(&turn.session_id).copied().unwrap_or(0);
                runtime.hops.insert(turn.session_id.clone(), hops + 1);
            }
            let reservation = object(reservation);
            runtime
                .pending
                .insert(turn.session_id.clone(), reservation.clone());
            let from_trust = turn
                .candidates
                .iter()
                .find(|candidate| {
                    strict_eq(field(Some(candidate), "providerId"), Some(&from_provider))
                })
                .and_then(|candidate| field(Some(candidate), "trustDomain").cloned())
                .unwrap_or(Value::Null);
            let details = [
                ("fromProviderId", from_provider),
                ("fromProviderName", from_name),
                ("fromTrustDomain", from_trust),
                (
                    "toTrustDomain",
                    or_null(field(Some(&picked), "trustDomain")),
                ),
                ("reasonCode", Value::String(reason_code)),
                ("skipped", skipped),
            ];
            runtime.publish(
                turn,
                &mut effects,
                "handoff_pending",
                Some(&picked),
                &details,
            );
            envelope(reservation, effects)
        })
        .unwrap_or_else(|| {
            envelope_error(
                "unknown auto provider turn",
                "AUTO_PROVIDER_TURN_UNKNOWN",
                Vec::new(),
            )
        })
    }

    /// `recordSuccess(attempt)` — returns `undefined`.
    pub fn turn_record_success(&mut self, request: &Value) -> Value {
        let handle = field(Some(request), "handle")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let attempt = field(Some(request), "attempt")
            .cloned()
            .unwrap_or(Value::Null);
        self.with_turn(handle, |runtime, turn| {
            let mut effects = Vec::new();
            let provider = field(Some(&attempt), "providerId")
                .filter(|value| truthy(value))
                .cloned()
                .or_else(|| {
                    field(turn.current.as_ref(), "providerId")
                        .filter(|value| truthy(value))
                        .cloned()
                });
            let Some(provider) = provider else {
                return envelope_undefined(effects);
            };
            if sticky_enabled(&turn.selection) {
                runtime
                    .sticky
                    .insert(turn.session_id.clone(), js_string(&provider));
            }
            // 成功响应立即清零该线路与 CLI 的异常冷却计数
            let model_opt = field(Some(&attempt), "model")
                .filter(|v| truthy(v))
                .map(js_string)
                .or_else(|| {
                    field(turn.current.as_ref(), "model")
                        .filter(|v| truthy(v))
                        .map(js_string)
                });
            runtime.health.record_success(
                &turn.cli,
                &js_string(&provider),
                model_opt.as_deref(),
                turn.now_ms,
            );
            runtime.hops.remove(&turn.session_id);
            let current = turn.current.clone();
            runtime.publish(
                turn,
                &mut effects,
                "succeeded",
                current.as_ref(),
                &[("reasonCode", text("turn_succeeded"))],
            );
            envelope_undefined(effects)
        })
        .unwrap_or_else(|| {
            envelope_error(
                "unknown auto provider turn",
                "AUTO_PROVIDER_TURN_UNKNOWN",
                Vec::new(),
            )
        })
    }

    /// `pendingCliSwitch(sessionId, cli)` — a reservation which still needs
    /// its lane applied. This query never consumes a hop or narrates a plan.
    pub fn pending_cli_switch(&self, session_id: &str, cli: &str) -> Value {
        self.pending
            .get(session_id)
            .filter(|reservation| {
                field(Some(reservation), "cli")
                    .filter(|value| truthy(value))
                    .map(|pending_cli| js_string(pending_cli) != cli)
                    .unwrap_or(false)
            })
            .cloned()
            .unwrap_or(Value::Null)
    }

    /// `snapshot(sessionId)` — the last route event of that session.
    pub fn snapshot(&self, session_id: &str) -> Value {
        self.current.get(session_id).cloned().unwrap_or(Value::Null)
    }

    /// `clearSession(sessionId)`.
    pub fn clear_session(&mut self, session_id: &str) {
        self.sticky.remove(session_id);
        self.current.remove(session_id);
        self.selection_key.remove(session_id);
        self.pending.remove(session_id);
        self.seed_lane.remove(session_id);
        self.hops.remove(session_id);
        self.hop_request.remove(session_id);
        self.smart_locks.remove(session_id);
        let stale: Vec<u64> = self
            .turns
            .iter()
            .filter(|(_, turn)| turn.session_id == session_id)
            .map(|(handle, _)| *handle)
            .collect();
        for handle in stale {
            self.turns.remove(&handle);
        }
    }

    /// `select(reasonCode)`: the next line of this turn's pool, or `None`.
    fn select(
        &mut self,
        turn: &mut Turn,
        effects: &mut Vec<Value>,
        reason_code: &str,
    ) -> Option<Value> {
        turn.selection_failure_reason = None;
        if (turn.physical_attempt as f64) >= max_attempts(&turn.selection) {
            let all = turn.candidates.iter().all(|candidate| {
                field(Some(candidate), "enabled") == Some(&Value::Bool(false))
                    || contains_value(&turn.attempted, &provider_id_of(candidate))
            });
            let reason = if all {
                "candidate_pool_exhausted"
            } else {
                "attempt_budget_exhausted"
            };
            turn.selection_failure_reason = Some(reason.to_string());
            let current = turn.current.clone();
            self.publish(
                turn,
                effects,
                "exhausted",
                current.as_ref(),
                &[("reasonCode", text(reason))],
            );
            return None;
        }
        let sticky = if sticky_enabled(&turn.selection) {
            self.sticky
                .get(&turn.session_id)
                .map(|id| Value::String(id.clone()))
                .unwrap_or(Value::Null)
        } else {
            Value::Null
        };
        let pinned = turn.pending.as_ref().map(|pending| {
            record(vec![
                (
                    "providerId",
                    field(Some(pending), "providerId")
                        .cloned()
                        .unwrap_or(Value::Null),
                ),
                ("model", or_null(field(Some(pending), "model"))),
            ])
        });
        let session_tier = self.smart_locks.get(&turn.session_id).and_then(|l| l.tier);
        let previous_model = self
            .smart_locks
            .get(&turn.session_id)
            .and_then(|l| l.model.clone());
        let (picked, skipped) = if turn.smart_mode && turn.pending.is_none() {
            if turn.physical_attempt == 0 {
                if let Some((reused, cached_decision)) = self.try_reuse_smart_lock(
                    &turn.session_id,
                    &turn.cli,
                    &turn.selection,
                    &turn.candidates,
                    &turn.prompt_text,
                    turn.now_ms,
                    &turn.attempted,
                    turn.tier_nudge,
                ) {
                    turn.routing = cached_decision;
                    (Some(reused), Value::Array(Vec::new()))
                } else {
                    let (picked, skipped, smart_decision) = choose_smart(
                        &mut self.health,
                        &turn.candidates,
                        &turn.cli,
                        &turn.selection,
                        &turn.prompt_text,
                        turn.now_ms,
                        &turn.routing,
                        &turn.attempted,
                        sticky.as_str(),
                        false,
                        false,
                        false,
                        session_tier,
                        previous_model,
                        turn.tier_nudge,
                    );
                    if let Some(ref chosen) = picked {
                        self.record_smart_lock(
                            &turn.session_id,
                            &turn.cli,
                            chosen,
                            &smart_decision,
                            turn.now_ms,
                        );
                    }
                    turn.routing = smart_decision;
                    (picked, skipped)
                }
            } else {
                let (picked, skipped, smart_decision) = choose_smart(
                    &mut self.health,
                    &turn.candidates,
                    &turn.cli,
                    &turn.selection,
                    &turn.prompt_text,
                    turn.now_ms,
                    &turn.routing,
                    &turn.attempted,
                    sticky.as_str(),
                    false,
                    false,
                    true,
                    session_tier,
                    previous_model,
                    None,
                );
                if let Some(ref chosen) = picked {
                    self.record_smart_lock(
                        &turn.session_id,
                        &turn.cli,
                        chosen,
                        &smart_decision,
                        turn.now_ms,
                    );
                }
                turn.routing = smart_decision;
                (picked, skipped)
            }
        } else {
            let knobs = Choose {
                attempted: turn.attempted.clone(),
                preferred_tier: turn.preferred_tier.clone(),
                ladder: turn.ladder.clone(),
                pinned,
                sticky_provider_id: sticky,
                prefer_cli: Value::Null,
                by_price: turn.by_price,
                by_quota: prefers_max_quota(&turn.selection),
            };
            choose(&turn.candidates, &knobs)
        };
        let Some(picked) = picked else {
            turn.selection_failure_reason = Some("candidate_pool_exhausted".to_string());
            let current = turn.current.clone();
            self.publish(
                turn,
                effects,
                "exhausted",
                current.as_ref(),
                &[
                    ("reasonCode", text("candidate_pool_exhausted")),
                    ("skipped", skipped),
                ],
            );
            return None;
        };
        let previous = turn.current.clone();
        turn.current = Some(picked.clone());
        if sticky_enabled(&turn.selection) {
            self.sticky
                .insert(turn.session_id.clone(), js_string(&provider_id_of(&picked)));
        }
        if turn.pending.is_some() {
            self.pending.remove(&turn.session_id);
        }
        turn.attempted.push(provider_id_of(&picked));
        turn.physical_attempt += 1;
        let details = [
            (
                "fromProviderId",
                previous
                    .as_ref()
                    .and_then(|candidate| field(Some(candidate), "providerId"))
                    .cloned()
                    .unwrap_or(Value::Null),
            ),
            (
                "fromProviderName",
                previous
                    .as_ref()
                    .and_then(|candidate| field(Some(candidate), "providerName"))
                    .cloned()
                    .unwrap_or(Value::Null),
            ),
            (
                "fromTrustDomain",
                previous
                    .as_ref()
                    .and_then(|candidate| field(Some(candidate), "trustDomain"))
                    .cloned()
                    .unwrap_or(Value::Null),
            ),
            (
                "toTrustDomain",
                or_null(field(Some(&picked), "trustDomain")),
            ),
            ("reasonCode", Value::String(reason_code.to_string())),
            ("skipped", skipped),
        ];
        let phase = if previous.is_some() {
            "switched"
        } else {
            "selected"
        };
        self.publish(turn, effects, phase, Some(&picked), &details);
        let mut options = record(vec![
            ("providerId", provider_id_of(&picked)),
            ("model", or_null(field(Some(&picked), "model"))),
            ("reasonCode", Value::String(reason_code.to_string())),
        ]);
        if let Some(flag) = picked.get("claudeWorkflow") {
            options["claudeWorkflow"] = flag.clone();
        }
        if let Some(level) = picked.get("effort") {
            options["effort"] = level.clone();
        }
        Some(options)
    }

    /// `terminalFailure(...)`.
    fn terminal_failure(
        &self,
        turn: &Turn,
        decision: &Value,
        reason_code: &str,
        attempt: &Value,
    ) -> Value {
        let mut terminal = match decision.clone() {
            Value::Object(map) => map,
            _ => map(),
        };
        let was_retryable = matches!(
            terminal.get("action"),
            Some(Value::String(action)) if action.as_str() == "retry"
        );
        terminal.insert("action".to_string(), text("fail_fast"));
        terminal.insert("reason".to_string(), Value::String(reason_code.to_string()));
        terminal.insert("delayMs".to_string(), Value::from(0));
        terminal.insert("retryAt".to_string(), Value::Null);
        if was_retryable {
            terminal.insert("poolExhausted".to_string(), Value::Bool(true));
        }
        let from_name = turn
            .candidates
            .iter()
            .find(|candidate| {
                strict_eq(
                    field(Some(candidate), "providerId"),
                    field(Some(attempt), "providerId"),
                )
            })
            .and_then(|candidate| {
                field(Some(candidate), "providerName")
                    .filter(|value| truthy(value))
                    .cloned()
            })
            .or_else(|| {
                field(Some(attempt), "providerId")
                    .filter(|value| truthy(value))
                    .cloned()
            })
            .or_else(|| {
                field(turn.current.as_ref(), "providerName")
                    .filter(|value| truthy(value))
                    .cloned()
            })
            .unwrap_or(Value::Null);
        record(vec![
            ("invocationOptions", Value::Null),
            ("decision", object(terminal)),
            ("terminal", Value::Bool(true)),
            ("reasonCode", Value::String(reason_code.to_string())),
            ("fromProviderName", from_name),
            ("toProviderName", Value::Null),
        ])
    }

    /// `publish(phase, candidate, details)`: store the event, then emit it, then
    /// log it.
    fn publish(
        &mut self,
        turn: &mut Turn,
        effects: &mut Vec<Value>,
        phase: &str,
        candidate: Option<&Value>,
        details: &[(&str, Value)],
    ) {
        let mut event = map();
        put(&mut event, "type", text("provider_auto_route"));
        put(&mut event, "version", Value::from(1));
        put(&mut event, "mode", text("auto"));
        put(
            &mut event,
            "sessionId",
            Value::String(turn.session_id.clone()),
        );
        put(&mut event, "turnId", turn.turn_id.clone());
        put(
            &mut event,
            "protocol",
            match field(candidate, "protocol") {
                Some(value) if truthy(value) => value.clone(),
                _ => field(Some(&turn.selection), "protocol")
                    .cloned()
                    .unwrap_or(Value::Null),
            },
        );
        put(&mut event, "routePhase", Value::String(phase.to_string()));
        put(
            &mut event,
            "providerId",
            or_null(field(candidate, "providerId")),
        );
        put(
            &mut event,
            "providerName",
            or_null(field(candidate, "providerName")),
        );
        put(&mut event, "model", or_null(field(candidate, "model")));
        put(&mut event, "tier", or_null(field(candidate, "tier")));
        put(
            &mut event,
            "trustDomain",
            or_null(field(candidate, "trustDomain")),
        );
        put(&mut event, "fromTrustDomain", Value::Null);
        put(
            &mut event,
            "toTrustDomain",
            or_null(field(candidate, "trustDomain")),
        );
        put(&mut event, "attemptNo", Value::from(turn.physical_attempt));
        put(
            &mut event,
            "maxAttempts",
            field(Some(&turn.selection), "maxAttempts")
                .cloned()
                .unwrap_or(Value::Null),
        );
        put(&mut event, "preferredTier", turn.preferred_tier.clone());
        put(&mut event, "routing", turn.routing.clone());
        if truthy_opt(field(Some(&turn.selection), "cliSwitch")) {
            put(
                &mut event,
                "cli",
                match field(candidate, "cli") {
                    Some(value) if truthy(value) => value.clone(),
                    _ => Value::String(turn.cli.clone()),
                },
            );
        }
        if turn.price_tiered {
            if let Some(price) = field(candidate, "price").filter(|price| truthy(price)) {
                put(
                    &mut event,
                    "price",
                    field(Some(price), "blended")
                        .cloned()
                        .unwrap_or(Value::Null),
                );
                put(
                    &mut event,
                    "priceSource",
                    or_null(field(Some(price), "source")),
                );
            }
        }
        for (key, value) in details {
            event.insert((*key).to_string(), value.clone());
        }
        let event = object(event);
        self.current.insert(turn.session_id.clone(), event.clone());
        effects.push(emit_effect(&turn.session_id, event.clone()));
        let fields = record(vec![
            ("sessionId", Value::String(turn.session_id.clone())),
            ("turnId", turn.turn_id.clone()),
            ("phase", Value::String(phase.to_string())),
            (
                "providerId",
                field(Some(&event), "providerId")
                    .cloned()
                    .unwrap_or(Value::Null),
            ),
            (
                "fromProviderId",
                or_null(field(Some(&event), "fromProviderId")),
            ),
            (
                "trustDomain",
                field(Some(&event), "trustDomain")
                    .cloned()
                    .unwrap_or(Value::Null),
            ),
            (
                "fromTrustDomain",
                field(Some(&event), "fromTrustDomain")
                    .cloned()
                    .unwrap_or(Value::Null),
            ),
            (
                "toTrustDomain",
                field(Some(&event), "toTrustDomain")
                    .cloned()
                    .unwrap_or(Value::Null),
            ),
            ("reasonCode", or_null(field(Some(&event), "reasonCode"))),
            ("attemptNo", Value::from(turn.physical_attempt)),
        ]);
        let mut fields = fields;
        if phase == "exhausted" {
            // An empty pool is only diagnosable with the per-line verdicts and
            // the shape of every lane, including the ones this turn could not
            // use; the UI event already carries `skipped`, the log did not.
            if let Some(object) = fields.as_object_mut() {
                object.insert(
                    "skipped".into(),
                    field(Some(&event), "skipped")
                        .cloned()
                        .unwrap_or_else(|| Value::Array(Vec::new())),
                );
                object.insert("attempted".into(), Value::Array(turn.attempted.clone()));
                object.insert("lanes".into(), lane_counts(turn));
            }
        }
        effects.push(info_effect("auto_provider_route", fields));
    }
}

/// `{ <lane>: { total, enabled, usable } }` over the whole pool: the turn's
/// own lane and every other lane it set aside. `usable` = enabled and not
/// exhausted by its limit state.
fn lane_counts(turn: &Turn) -> Value {
    let mut lanes: Map<String, Value> = Map::new();
    for candidate in turn.candidates.iter().chain(turn.other_lanes.iter()) {
        let lane = lane_of(candidate, &turn.cli);
        let enabled = field(Some(candidate), "enabled") != Some(&Value::Bool(false));
        let usable = enabled && !is_exhausted(candidate);
        if !lanes.contains_key(&lane) {
            lanes.insert(
                lane.clone(),
                json!({ "total": 0, "enabled": 0, "usable": 0 }),
            );
        }
        let entry = lanes.get_mut(&lane).expect("inserted above");
        for (key, counts) in [("total", true), ("enabled", enabled), ("usable", usable)] {
            if counts {
                let next = entry[key].as_u64().unwrap_or(0) + 1;
                entry[key] = Value::from(next);
            }
        }
    }
    Value::Object(lanes)
}

/// `value[key]` where `value` is an object; a non-object has no properties.
fn member<'a>(value: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    value
        .and_then(Value::as_object)
        .and_then(|map| map.get(key))
}

fn is_text(value: Option<&Value>, expected: &str) -> bool {
    matches!(value, Some(Value::String(text)) if text == expected)
}

fn number_or_nan(value: Option<&Value>) -> f64 {
    value.map(js_to_number).unwrap_or(f64::NAN)
}

/// `later(at)`: only a finite time in the future can unblock the pool, and the
/// earliest one wins.
fn later(earliest: &mut Option<f64>, at: Option<&Value>, now: f64) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(cli: &str, limit_state: &str, summary: Value) -> Value {
        json!({ "cli": cli, "limitState": limit_state, "summary": summary })
    }

    #[test]
    fn an_usable_local_line_means_no_wait() {
        let rows = vec![
            row(
                "claude",
                "exhausted",
                json!({ "usedPercentage": 100, "resetsAtMs": 9_000 }),
            ),
            row("claude", "ok", Value::Null),
            row(
                "codex",
                "exhausted",
                json!({ "usedPercentage": 100, "resetsAtMs": 4_000 }),
            ),
        ];
        assert_eq!(retry_not_before(&rows, "claude", 1_000.0), None);
    }

    #[test]
    fn only_the_sessions_own_lane_counts() {
        let rows = vec![
            row(
                "codex",
                "exhausted",
                json!({ "usedPercentage": 100, "resetsAtMs": 4_000 }),
            ),
            row("claude", "ok", Value::Null),
        ];
        // The local lane is usable, so the codex reset is irrelevant.
        assert_eq!(retry_not_before(&rows, "claude", 1_000.0), None);
        // With no local line at all there is nothing to wait for either.
        assert_eq!(retry_not_before(&rows, "zcode", 1_000.0), None);
        assert_eq!(retry_not_before(&[], "claude", 1_000.0), None);
    }

    #[test]
    fn disabled_lines_are_not_part_of_the_pool() {
        let rows = vec![json!({
            "cli": "claude", "enabled": false, "limitState": "exhausted",
            "summary": { "usedPercentage": 100, "resetsAtMs": 4_000 },
        })];
        assert_eq!(retry_not_before(&rows, "claude", 1_000.0), None);
    }

    #[test]
    fn every_exhausted_local_line_contributes_its_earliest_recovery() {
        let rows = vec![
            row(
                "claude",
                "exhausted",
                json!({
                    "kind": "availability", "status": "rejected", "blockedUntilMs": 3_000,
                }),
            ),
            row(
                "claude",
                "exhausted",
                json!({
                    "windows": [
                        { "usedPercent": 100, "resetMs": 2_000 },
                        { "usedPercent": 40, "resetMs": 500 },
                    ],
                    "usedPercentage": 100,
                    "resetsAtMs": 5_000,
                }),
            ),
        ];
        assert_eq!(retry_not_before(&rows, "claude", 1_000.0), Some(2_000.0));
    }

    #[test]
    fn revoked_and_past_and_unknown_resets_contribute_nothing() {
        let revoked = vec![row(
            "claude",
            "exhausted",
            json!({ "revoked": true, "windows": [{ "usedPercent": 100, "resetMs": 9_000 }] }),
        )];
        assert_eq!(retry_not_before(&revoked, "claude", 1_000.0), None);

        let past = vec![row(
            "claude",
            "exhausted",
            json!({ "windows": [{ "usedPercent": 100, "resetMs": 900 }] }),
        )];
        assert_eq!(retry_not_before(&past, "claude", 1_000.0), None);

        let unknown = vec![
            row("claude", "exhausted", Value::Null),
            row("claude", "exhausted", json!({})),
        ];
        assert_eq!(retry_not_before(&unknown, "claude", 1_000.0), None);
    }

    #[test]
    fn a_partial_window_is_judged_by_used_percent_alone() {
        let rows = vec![row(
            "claude",
            "exhausted",
            json!({
                "kind": "availability", "status": "ok", "blockedUntilMs": 3_000,
                "windows": [{ "usedPercent": 99.9, "resetMs": 2_000 }],
                "usedPercentage": 99,
                "resetsAtMs": 4_000,
            }),
        )];
        // Under 100 is not a full window, and no other field unblocks the pool.
        assert_eq!(retry_not_before(&rows, "claude", 1_000.0), None);

        // A missing `usedPercent` is NaN, and `NaN < 100` is false, so the old
        // code fell through to the reset time and the reset counted. Recorded
        // as-is: the port must not "fix" this.
        let rows = vec![row(
            "claude",
            "exhausted",
            json!({ "windows": [{ "resetMs": 2_500 }] }),
        )];
        assert_eq!(retry_not_before(&rows, "claude", 1_000.0), Some(2_500.0));
    }

    #[test]
    fn a_truthy_non_object_window_is_skipped_but_does_not_stop_the_scan() {
        let rows = vec![row(
            "claude",
            "exhausted",
            json!({ "windows": [null, 5, { "usedPercent": 100, "resetMs": 2_000 }] }),
        )];
        assert_eq!(retry_not_before(&rows, "claude", 1_000.0), Some(2_000.0));
    }

    // ── the route state machine ────────────────────────────────────────────

    /// A normalized candidate as `catalogCandidates` would hand it over.
    fn line(id: &str, cli: &str, priority: i64, limit_state: &str) -> Value {
        json!({
            "providerId": id,
            "providerName": id,
            "cli": cli,
            "model": format!("{id}-model"),
            "protocol": "anthropic",
            "trustDomain": "official",
            "priority": priority,
            "index": 0,
            "enabled": true,
            "limitState": limit_state,
            "limitReason": null,
            "usedPercent": null,
            "tier": null,
        })
    }

    fn selection(candidates: Value, sticky: bool, cli_switch: Option<&str>) -> Value {
        let mut value = json!({
            "version": 1,
            "mode": "auto",
            "protocol": "anthropic",
            "candidates": candidates,
            "maxAttempts": 2,
            "sticky": sticky,
            "preferMaxQuota": true,
            "allowCrossTrust": false,
        });
        if let Some(kind) = cli_switch {
            value["cliSwitch"] = json!(kind);
        }
        value
    }

    fn quota_decision() -> Value {
        json!({
            "action": "wait_reset",
            "reason": "quota_reset_required",
            "delayMs": 60_000,
            "error": {
                "category": "billing_quota",
                "phase": "before_first_token",
                "partialOutput": false,
                "sideEffects": false,
            },
        })
    }

    fn open_attempt(provider_id: &str) -> Value {
        json!({
            "providerId": provider_id,
            "replayFence": "none",
            "visibleOutputObserved": false,
            "toolIntentObserved": false,
            "sideEffectObserved": false,
        })
    }

    #[test]
    fn sync_prepare_seeds_once_then_resets_on_a_changed_key() {
        let mut runtime = Runtime::default();
        let selection = selection(json!([line("a", "claude", 1, "ok")]), true, None);
        let request = json!({
            "sessionId": "s", "key": "k1", "cli": "claude",
            "selection": selection, "lastRoute": null, "lastRouteHasSelectionKey": false,
        });
        let step = runtime.sync_prepare(&request);
        assert_eq!(step["action"], json!("seed"));
        assert_eq!(step["want"], json!(true));
        // A cloned policy is the same pool.
        assert_eq!(runtime.sync_prepare(&request)["action"], json!("same"));

        runtime.sticky.insert("s".to_string(), "a".to_string());
        let mut changed = request.clone();
        changed["key"] = json!("k2");
        assert_eq!(runtime.sync_prepare(&changed)["action"], json!("seed"));
        assert!(
            !runtime.sticky.contains_key("s"),
            "a changed policy resets the route"
        );
    }

    #[test]
    fn sync_finish_seed_sticks_the_remembered_line_and_narrates_it() {
        let mut runtime = Runtime::default();
        let selection = selection(json!([line("a", "claude", 1, "ok")]), true, None);
        let envelope = runtime.sync_finish_seed(&json!({
            "sessionId": "s", "cli": "claude", "selection": selection,
            "seed": { "cli": "claude", "providerId": "a", "succeededAt": 5 },
        }));
        assert_eq!(envelope["effects"][0]["kind"], json!("info"));
        assert_eq!(
            envelope["effects"][0]["name"],
            json!("auto_provider_pool_memory_seed")
        );
        assert_eq!(envelope["effects"][0]["fields"]["providerId"], json!("a"));
        assert_eq!(runtime.sticky.get("s"), Some(&"a".to_string()));

        // A line the pool cannot reach contributes nothing.
        let mut other = Runtime::default();
        let envelope = other.sync_finish_seed(&json!({
            "sessionId": "s", "cli": "claude", "selection": selection,
            "seed": { "cli": "codex", "providerId": "a" },
        }));
        assert_eq!(envelope["effects"], json!([]));
        assert!(!other.sticky.contains_key("s"));
    }

    #[test]
    fn sync_finish_legacy_requires_the_persisted_model_to_still_be_served() {
        let mut matched = Runtime::default();
        matched.sync_finish_legacy(&json!({
            "sessionId": "s", "found": true, "providerId": "a",
            "model": "a-model", "choices": [], "lastModel": "a-model",
        }));
        assert_eq!(matched.sticky.get("s"), Some(&"a".to_string()));

        let mut mismatched = Runtime::default();
        mismatched.sync_finish_legacy(&json!({
            "sessionId": "s", "found": true, "providerId": "a",
            "model": "a-model", "choices": [], "lastModel": "other-model",
        }));
        assert!(!mismatched.sticky.contains_key("s"));
    }

    #[test]
    fn plan_turn_reserves_another_lane_then_replays_the_same_plan() {
        let candidates = json!([
            line("a", "claude", 1, "exhausted"),
            line("b", "codex", 1, "ok"),
        ]);
        let selection = selection(candidates.clone(), true, Some("failover"));
        let request = json!({
            "sessionId": "s", "cli": "claude", "selection": selection,
            "candidates": candidates, "ladder": null, "byPrice": false,
            "priceTiered": false, "routingDecision": null,
            "originContinue": false, "directUserInput": false,
            "availability": { "codex": true },
        });
        let mut runtime = Runtime::default();
        let envelope = runtime.plan_turn(&request);
        assert_eq!(envelope["value"]["cli"], json!("codex"));
        assert_eq!(envelope["value"]["reasonCode"], json!("auto_cli_failover"));
        assert_eq!(envelope["effects"][0]["kind"], json!("emit"));
        assert_eq!(
            envelope["effects"][0]["event"]["routePhase"],
            json!("cli_switch_planned")
        );
        assert_eq!(
            envelope["effects"][1]["name"],
            json!("auto_provider_cli_switch_planned")
        );
        assert_eq!(runtime.hops.get("s"), Some(&1));
        assert!(runtime.pending.contains_key("s"));

        // Repeated configuration admission completes the same reservation;
        // retries never spend the budget for future actual lane changes.
        for _ in 0..8 {
            let again = runtime.plan_turn(&request);
            assert_eq!(again["value"]["cli"], json!("codex"));
            assert_eq!(runtime.hops.get("s"), Some(&1));
        }

        let reserved = runtime.pending_cli_switch("s", "claude");
        let mut unavailable = request.clone();
        unavailable["availability"]["codex"] = json!(false);
        assert_eq!(runtime.plan_turn(&unavailable)["value"], Value::Null);
        assert_eq!(runtime.pending_cli_switch("s", "claude"), reserved);
        // Even the last allowed reservation must still be applicable.
        runtime.hops.insert("s".into(), 2);
        assert_eq!(runtime.plan_turn(&request)["value"]["cli"], json!("codex"));
        assert_eq!(runtime.hops.get("s"), Some(&2));
    }

    #[test]
    fn pending_cli_switch_is_read_only_and_only_reports_an_unapplied_lane() {
        let mut runtime = Runtime::default();
        assert_eq!(runtime.pending_cli_switch("missing", "claude"), Value::Null);
        let reserved = json!({ "cli": "codex", "providerId": "b", "fromCli": "claude" });
        runtime.pending.insert("s".into(), reserved.clone());
        runtime.hops.insert("s".into(), 2);
        assert_eq!(runtime.pending_cli_switch("s", "codex"), Value::Null);
        assert_eq!(runtime.pending_cli_switch("s", "claude"), reserved);
        assert_eq!(runtime.pending_cli_switch("s", "claude"), reserved);
        assert_eq!(runtime.pending.get("s"), Some(&reserved));
        assert_eq!(runtime.hops.get("s"), Some(&2));
        assert!(runtime.current.is_empty());

        runtime
            .pending
            .insert("legacy".into(), json!({ "providerId": "a" }));
        assert_eq!(runtime.pending_cli_switch("legacy", "claude"), Value::Null);
        runtime.clear_session("s");
        assert_eq!(runtime.pending_cli_switch("s", "claude"), Value::Null);
    }

    #[test]
    fn begin_turn_preserves_an_unapplied_switch_instead_of_exhausting_the_old_lane() {
        let candidates = json!([
            line("a", "claude", 1, "exhausted"),
            line("b", "codex", 1, "ok"),
        ]);
        let mut request = json!({
            "sessionId": "s", "turnId": "next", "cli": "claude",
            "selection": selection(candidates.clone(), true, Some("failover")),
            "candidates": candidates, "availability": { "codex": true },
        });
        let mut runtime = Runtime::default();
        assert_eq!(runtime.plan_turn(&request)["value"]["cli"], json!("codex"));
        let reserved = runtime.pending_cli_switch("s", "claude");
        let current = runtime.snapshot("s");
        for _ in 0..2 {
            let rejected = runtime.begin_turn(&request);
            assert_eq!(
                rejected["error"]["code"],
                json!("AUTO_PROVIDER_CLI_SWITCH_REQUIRED")
            );
            assert_eq!(rejected["effects"], json!([]));
            assert_eq!(runtime.pending_cli_switch("s", "claude"), reserved);
            assert_eq!(runtime.snapshot("s"), current);
            assert_eq!(runtime.hops.get("s"), Some(&1));
            assert!(runtime.turns.is_empty());
            assert_eq!(runtime.next_turn, 0);
        }

        request["cli"] = json!("codex");
        let started = runtime.begin_turn(&request);
        let handle = started["value"]["handle"].as_u64().unwrap();
        assert_eq!(
            runtime.turn_initial(handle)["value"]["providerId"],
            json!("b")
        );
        assert_eq!(runtime.pending_cli_switch("s", "claude"), Value::Null);
    }

    #[test]
    fn a_handoff_reservation_spends_one_hop_and_its_replay_spends_none() {
        let candidates = json!([line("a", "claude", 1, "ok"), line("b", "codex", 1, "ok")]);
        let mut request = json!({
            "sessionId": "s", "turnId": "source", "cli": "claude",
            "selection": selection(candidates.clone(), true, Some("failover")),
            "candidates": candidates, "availability": { "codex": true },
        });
        let mut runtime = Runtime::default();
        let begun = runtime.begin_turn(&request);
        let handle = begun["value"]["handle"].as_u64().unwrap();
        assert_eq!(
            runtime.turn_initial(handle)["value"]["providerId"],
            json!("a")
        );
        let reserved = runtime.turn_prepare_handoff(&json!({
            "handle": handle, "decision": quota_decision(), "attempt": open_attempt("a"),
            "backgroundActive": false, "availability": { "codex": true },
        }));
        assert_eq!(reserved["value"]["cli"], json!("codex"));
        assert_eq!(runtime.hops.get("s"), Some(&1));
        for _ in 0..8 {
            assert_eq!(runtime.plan_turn(&request)["value"]["cli"], json!("codex"));
            assert_eq!(runtime.hops.get("s"), Some(&1));
        }
        request["cli"] = json!("codex");
        request["turnId"] = json!("target");
        let begun = runtime.begin_turn(&request);
        let handle = begun["value"]["handle"].as_u64().unwrap();
        assert_eq!(
            runtime.turn_initial(handle)["value"]["providerId"],
            json!("b")
        );
        assert_eq!(runtime.hops.get("s"), Some(&1));
        assert_eq!(runtime.pending_cli_switch("s", "claude"), Value::Null);
    }

    fn background_request(candidates: &Value) -> Value {
        json!({
            "sessionId": "bg", "cli": "claude",
            "selection": selection(candidates.clone(), true, Some("failover")),
            "candidates": candidates, "ladder": null, "byPrice": false,
            "priceTiered": false, "routingDecision": null,
            "originContinue": false, "directUserInput": false,
            "backgroundNotification": true,
            "availability": { "claude-exp": true, "codex": true },
        })
    }

    #[test]
    fn background_notification_stays_while_its_lane_has_a_usable_line() {
        let candidates = json!([
            line("kimi", "claude", 2, "ok"),
            line("account", "claude-exp", 1, "ok"),
        ]);
        let mut runtime = Runtime::default();
        let envelope = runtime.plan_turn(&background_request(&candidates));
        assert_eq!(envelope["value"], Value::Null);
        assert!(runtime.pending.is_empty());
        assert!(runtime.hops.is_empty());
    }

    #[test]
    fn background_notification_falls_back_to_a_sibling_adapter_only() {
        // The incident: Kimi (the only claude-lane line) is out of quota; the
        // Claude accounts sit on claude-exp; an unrelated codex line ranks first.
        let candidates = json!([
            line("codex-official", "codex", 1, "ok"),
            line("kimi", "claude", 2, "exhausted"),
            line("account", "claude-exp", 3, "ok"),
        ]);
        let mut runtime = Runtime::default();
        let envelope = runtime.plan_turn(&background_request(&candidates));
        assert_eq!(envelope["value"]["cli"], json!("claude-exp"));
        assert_eq!(envelope["value"]["providerId"], json!("account"));
        assert_eq!(
            envelope["value"]["reasonCode"],
            json!("auto_cli_background_fallback")
        );
        assert_eq!(
            envelope["effects"][1]["name"],
            json!("auto_provider_cli_switch_planned")
        );
        assert!(runtime.pending.contains_key("bg"));

        // codex <-> codex-exp is the same family; claude -> codex is not.
        let unrelated = json!([
            line("kimi", "claude", 1, "exhausted"),
            line("codex-official", "codex", 2, "ok"),
        ]);
        let mut runtime = Runtime::default();
        assert_eq!(
            runtime.plan_turn(&background_request(&unrelated))["value"],
            Value::Null
        );
        assert!(runtime.pending.is_empty());
        let mut request = background_request(&json!([
            line("relay", "codex-exp", 1, "exhausted"),
            line("official", "codex", 2, "ok"),
        ]));
        request["cli"] = json!("codex-exp");
        request["availability"] = json!({ "codex": true });
        let mut runtime = Runtime::default();
        assert_eq!(runtime.plan_turn(&request)["value"]["cli"], json!("codex"));
    }

    #[test]
    fn background_notification_respects_lane_availability_and_reservations() {
        let candidates = json!([
            line("kimi", "claude", 1, "exhausted"),
            line("account", "claude-exp", 2, "ok"),
        ]);
        // A sibling whose CLI is not installed is not a fallback.
        let mut request = background_request(&candidates);
        request["availability"] = json!({ "claude-exp": false });
        let mut runtime = Runtime::default();
        assert_eq!(runtime.plan_turn(&request)["value"], Value::Null);
        // An existing reservation belongs to the next ordinary turn.
        let mut runtime = Runtime::default();
        let reserved = json!({ "cli": "codex", "providerId": "x" });
        runtime.pending.insert("bg".into(), reserved.clone());
        assert_eq!(
            runtime.plan_turn(&background_request(&candidates))["value"],
            Value::Null
        );
        assert_eq!(runtime.pending.get("bg"), Some(&reserved));
        // Without the flag the same pool keeps the ordinary failover rule.
        let mut request = background_request(&candidates);
        request["backgroundNotification"] = json!(false);
        let mut runtime = Runtime::default();
        assert_eq!(
            runtime.plan_turn(&request)["value"]["reasonCode"],
            json!("auto_cli_failover")
        );
    }

    #[test]
    fn an_empty_pool_logs_every_verdict_and_every_lane() {
        let mut kimi = line("kimi", "claude", 1, "exhausted");
        kimi["limitReason"] = json!("quota_7d");
        let mut off = line("off", "claude", 2, "ok");
        off["enabled"] = json!(false);
        let candidates = json!([
            kimi,
            off,
            line("account-a", "claude-exp", 3, "ok"),
            line("account-b", "claude-exp", 4, "exhausted"),
            line("codex-official", "codex", 5, "ok"),
        ]);
        let mut runtime = Runtime::default();
        let begun = runtime.begin_turn(&json!({
            "sessionId": "s", "turnId": "t1", "cli": "claude",
            "selection": selection(candidates.clone(), true, Some("failover")),
            "candidates": candidates, "ladder": null, "byPrice": false,
            "priceTiered": false, "routingDecision": null,
        }));
        let handle = begun["value"]["handle"].as_u64().expect("handle");
        let initial = runtime.turn_initial(handle);
        let log = initial["effects"]
            .as_array()
            .unwrap()
            .iter()
            .find(|effect| effect["kind"] == json!("info"))
            .expect("log effect")
            .clone();
        assert_eq!(log["name"], json!("auto_provider_route"));
        let fields = &log["fields"];
        assert_eq!(fields["phase"], json!("exhausted"));
        assert_eq!(fields["reasonCode"], json!("candidate_pool_exhausted"));
        let skipped = fields["skipped"].as_array().expect("skipped");
        assert!(
            skipped
                .iter()
                .any(|row| row["providerId"] == json!("kimi") && !row["reason"].is_null()),
            "{fields}"
        );
        assert_eq!(fields["attempted"], json!([]));
        assert_eq!(
            fields["lanes"],
            json!({
                "claude": { "total": 2, "enabled": 1, "usable": 0 },
                "claude-exp": { "total": 2, "enabled": 2, "usable": 1 },
                "codex": { "total": 1, "enabled": 1, "usable": 1 },
            })
        );
        // A successful pick keeps the log line as small as before.
        let ok = json!([line("a", "claude", 1, "ok")]);
        let mut runtime = Runtime::default();
        let begun = runtime.begin_turn(&json!({
            "sessionId": "s2", "turnId": "t2", "cli": "claude",
            "selection": selection(ok.clone(), true, None), "candidates": ok,
            "ladder": null, "byPrice": false, "priceTiered": false, "routingDecision": null,
        }));
        let initial = runtime.turn_initial(begun["value"]["handle"].as_u64().unwrap());
        let fields = &initial["effects"][1]["fields"];
        assert_eq!(fields["phase"], json!("selected"));
        assert!(fields.get("lanes").is_none() && fields.get("skipped").is_none());
    }

    #[test]
    fn begin_turn_selects_fails_over_and_records_success() {
        let mut candidates = json!([line("a", "claude", 1, "ok"), line("b", "claude", 2, "ok"),]);
        candidates[0]["effort"] = json!("low");
        candidates[1]["effort"] = json!("medium");
        candidates[1]["claudeWorkflow"] = json!(true);
        let selection = selection(candidates.clone(), true, None);
        let mut runtime = Runtime::default();
        let begun = runtime.begin_turn(&json!({
            "sessionId": "s", "turnId": "t1", "cli": "claude", "selection": selection,
            "candidates": candidates, "ladder": null, "byPrice": false,
            "priceTiered": false, "routingDecision": null,
        }));
        let handle = begun["value"]["handle"].as_u64().expect("handle");

        let initial = runtime.turn_initial(handle);
        assert_eq!(initial["value"]["effort"], "low");
        assert_eq!(initial["value"]["providerId"], json!("a"));
        assert_eq!(
            initial["effects"][0]["event"]["routePhase"],
            json!("selected")
        );

        let failed = runtime.turn_failover(&json!({
            "handle": handle, "decision": quota_decision(), "attempt": open_attempt("a"),
            "now": 1_000.0, "backgroundActive": false,
        }));
        assert_eq!(
            failed["value"]["invocationOptions"]["providerId"],
            json!("b")
        );
        assert_eq!(failed["value"]["invocationOptions"]["effort"], "medium");
        assert_eq!(failed["value"]["invocationOptions"]["claudeWorkflow"], true);
        assert_eq!(failed["value"]["decision"]["action"], json!("retry"));
        assert_eq!(
            failed["value"]["decision"]["providerFailover"]["fromProviderId"],
            json!("a")
        );

        let succeeded = runtime.turn_record_success(&json!({
            "handle": handle, "attempt": { "providerId": "b" },
        }));
        assert_eq!(succeeded["undefined"], json!(true));
        assert_eq!(runtime.sticky.get("s"), Some(&"b".to_string()));
        assert_eq!(runtime.snapshot("s")["routePhase"], json!("succeeded"));

        runtime.clear_session("s");
        assert_eq!(runtime.snapshot("s"), Value::Null);
        assert!(!runtime.turn_initial(handle)["error"].is_null());
    }

    #[test]
    fn smart_mode_locks_route_during_24h_cache_window_and_reevaluates_after_expiry_or_escalation() {
        let mut runtime = Runtime::default();
        let selection = json!({
            "version": 1,
            "mode": "auto",
            "protocol": "anthropic",
            "maxAttempts": 2,
            "sticky": true,
            "preferMaxQuota": true,
            "allowCrossTrust": true,
            "routing": {
                "version": 1,
                "provider": "smart",
                "tiering": "intelligence",
                "preference": "balanced",
                "allowAutoEffort": true,
                "reevalIntervalMs": 86_400_000
            }
        });
        let candidates = vec![
            json!({ "providerId": "p-haiku", "providerName": "Haiku", "cli": "claude", "model": "claude-haiku-4-5", "priority": 1, "enabled": true, "usedPercent": 10.0, "trustDomain": "official" }),
            json!({ "providerId": "p-opus", "providerName": "Opus", "cli": "claude", "model": "claude-opus-4-6", "priority": 2, "enabled": true, "usedPercent": 10.0, "trustDomain": "official" }),
        ];

        let t0 = 1_700_000_000_000.0;
        // 1) 新任务首轮：简单翻译 → 智能判定选 p-haiku
        let h1 = runtime.begin_turn(&json!({
            "sessionId": "s-cache", "turnId": "t1", "cli": "claude",
            "selection": selection, "candidates": candidates,
            "promptText": "帮我翻译一下 Good morning", "now": t0
        }))["value"]["handle"]
            .as_u64()
            .unwrap();
        let init1 = runtime.turn_initial(h1);
        assert_eq!(init1["value"]["providerId"], json!("p-haiku"));
        assert_eq!(
            runtime.snapshot("s-cache")["routing"]["source"],
            json!("smart")
        );

        // 2) 1 小时后（24h 缓存保护期内）普通续聊 → 锁定复用 p-haiku，不破坏 Prompt Cache
        let t1 = t0 + 3_600_000.0;
        let h2 = runtime.begin_turn(&json!({
            "sessionId": "s-cache", "turnId": "t2", "cli": "claude",
            "selection": selection, "candidates": candidates,
            "promptText": "请帮我写一个 JSON 校验工具函数并补齐单元测试", "now": t1
        }))["value"]["handle"]
            .as_u64()
            .unwrap();
        let init2 = runtime.turn_initial(h2);
        assert_eq!(init2["value"]["providerId"], json!("p-haiku"));
        assert_eq!(
            runtime.snapshot("s-cache")["routing"]["source"],
            json!("smart_cached")
        );
        assert_eq!(
            runtime.snapshot("s-cache")["routing"]["cacheLocked"],
            json!(true)
        );

        // 3) 距上次活跃 25 小时后（超过 24h 缓存保留期）→ 自动触发重新智能判定，升级到 p-opus
        let t2 = t1 + 25.0 * 3_600_000.0;
        let h3 = runtime.begin_turn(&json!({
            "sessionId": "s-cache", "turnId": "t3", "cli": "claude",
            "selection": selection, "candidates": candidates,
            "promptText": "请从零设计分布式锁与状态机重构方案，排查并发死锁和边界 case", "now": t2
        }))["value"]["handle"]
            .as_u64()
            .unwrap();
        let init3 = runtime.turn_initial(h3);
        assert_eq!(init3["value"]["providerId"], json!("p-opus"));
        assert_eq!(
            runtime.snapshot("s-cache")["routing"]["source"],
            json!("smart")
        );

        // 4) 缓存期内如果用户发纠错词且要求升级（例如先切回 p-haiku 再在 1 小时后纠错）→ 提前破锁重评
        let t3 = t2 + 25.0 * 3_600_000.0;
        let h4 = runtime.begin_turn(&json!({
            "sessionId": "s-cache", "turnId": "t4", "cli": "claude",
            "selection": selection, "candidates": candidates,
            "promptText": "帮我翻译一下 hello", "now": t3
        }))["value"]["handle"]
            .as_u64()
            .unwrap();
        assert_eq!(
            runtime.turn_initial(h4)["value"]["providerId"],
            json!("p-haiku")
        );

        let h5 = runtime.begin_turn(&json!({
            "sessionId": "s-cache", "turnId": "t5", "cli": "claude",
            "selection": selection, "candidates": candidates,
            "promptText": "还是不对，有 bug，请排查根因", "now": t3 + 60_000.0
        }))["value"]["handle"]
            .as_u64()
            .unwrap();
        assert_eq!(
            runtime.turn_initial(h5)["value"]["providerId"],
            json!("p-opus")
        );
        assert_eq!(
            runtime.snapshot("s-cache")["routing"]["source"],
            json!("smart")
        );

        // 5) 缓存期内用户显式点「↑ 升档」→ 即使是一句极短普通追问，也必须破锁重评且切到更高档位
        let t4 = t3 + 25.0 * 3_600_000.0;
        let h6 = runtime.begin_turn(&json!({
            "sessionId": "s-cache", "turnId": "t6", "cli": "claude",
            "selection": selection, "candidates": candidates,
            "promptText": "帮我翻译一下 hello", "now": t4
        }))["value"]["handle"]
            .as_u64()
            .unwrap();
        assert_eq!(
            runtime.turn_initial(h6)["value"]["providerId"],
            json!("p-haiku")
        );

        let h7 = runtime.begin_turn(&json!({
            "sessionId": "s-cache", "turnId": "t7", "cli": "claude",
            "selection": selection, "candidates": candidates,
            "promptText": "可以，试试吧", "tierNudge": "up", "now": t4 + 30_000.0
        }))["value"]["handle"]
            .as_u64()
            .unwrap();
        assert_ne!(
            runtime.turn_initial(h7)["value"]["providerId"],
            json!("p-haiku"),
            "explicit tierNudge=up must break 24h cache lock and escalate beyond haiku"
        );
        assert_eq!(
            runtime.snapshot("s-cache")["routing"]["source"],
            json!("smart")
        );
    }
}
