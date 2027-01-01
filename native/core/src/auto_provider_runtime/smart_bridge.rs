use super::*;

#[derive(Clone, Debug)]
pub(super) struct SmartSessionLock {
    pub(super) cli: String,
    pub(super) provider_id: String,
    pub(super) model: Option<String>,
    pub(super) effort: Option<String>,
    /// 上次智能判定给出的任务档位。缓存锁过期后它仍然有效：极短延续指令
    /// （「继续」）靠它继承会话难度，而不是被当成寒暄重判成简单任务。
    pub(super) tier: Option<TaskTier>,
    pub(super) decided_at_ms: f64,
    pub(super) last_active_at_ms: f64,
}

/// `"complex"` -> `TaskTier::Complex`. Used to read a tier back out of a
/// persisted routing decision or `autoProviderLastRoute` record.
pub(super) fn parse_tier_text(raw: &str) -> Option<TaskTier> {
    match raw.trim() {
        "simple" => Some(TaskTier::Simple),
        "standard" => Some(TaskTier::Standard),
        "complex" => Some(TaskTier::Complex),
        "frontier" => Some(TaskTier::Frontier),
        _ => None,
    }
}

pub(super) fn extract_model_options(candidate: &Value) -> Vec<String> {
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

pub(super) fn extract_fault_report(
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
    let egress_key = field(Some(err), "egressKey")
        .or_else(|| field(Some(attempt), "egressKey"))
        .or_else(|| current.and_then(|c| field(Some(c), "egressKey")))
        .and_then(Value::as_str)
        .map(str::to_string);
    let network_scope = field(Some(err), "networkScope")
        .or_else(|| field(Some(decision), "networkScope"))
        .and_then(Value::as_str)
        .map(str::to_string);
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
        egress_key,
        network_scope,
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn choose_smart(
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
                billing_hint: field(Some(c), "provider")
                    .and_then(smart_routing::provider_billing_hint),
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
