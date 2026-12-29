use super::*;

// ---------------------------------------------------------------------------
// The retry decision.
// ---------------------------------------------------------------------------

pub(super) fn cli_retried_rate_limit(error: &JsValue) -> bool {
    strict_string(&get(error, "category"), "rate_limit")
        && !strict_string(&get(error, "source"), "aux_http")
}

pub(super) fn max_attempts_for(error: &JsValue) -> f64 {
    let category = get(error, "category");
    if strict_string(&category, "rate_limit") {
        return if cli_retried_rate_limit(error) {
            0.0
        } else {
            2.0
        };
    }
    if strict_string(&category, "provider_transient") || strict_string(&category, "network") {
        return 2.0;
    }
    if strict_string(&category, "timeout") || strict_string(&category, "unknown") {
        return 1.0;
    }
    0.0
}

pub(super) fn with_max_attempts(error: JsValue, max_attempts: f64) -> JsValue {
    let mut entries = match spread_clone(&error) {
        JsValue::Object(entries) => entries,
        _ => Vec::new(),
    };
    let key = JsString::from_rust_str("maxAttempts");
    let value = JsValue::Number(max_attempts);
    if let Some(entry) = entries.iter_mut().find(|(name, _)| *name == key) {
        entry.1 = value;
    } else {
        entries.push((key, value));
    }
    JsValue::Object(entries)
}

pub(super) fn fail_fast(
    reason: &str,
    budget: Option<&str>,
    error: &JsValue,
    attempt: JsValue,
) -> JsValue {
    let mut fields = vec![
        ("action", text_value("fail_fast")),
        ("reason", text_value(reason)),
    ];
    if let Some(budget) = budget {
        fields.push(("budgetExhaustedBy", text_value(budget)));
    }
    fields.push(("error", error.clone()));
    fields.push(("attempt", attempt));
    fields.push(("delayMs", JsValue::Number(0.0)));
    js_object(fields)
}

pub(super) fn wait_reset(
    reason: &str,
    error: &JsValue,
    attempt: JsValue,
    delay: JsValue,
    now: f64,
) -> JsValue {
    js_object(vec![
        ("action", text_value("wait_reset")),
        ("reason", text_value(reason)),
        ("error", error.clone()),
        ("attempt", attempt),
        ("delayMs", delay.clone()),
        ("retryAt", js_add(&JsValue::Number(now), &delay)),
    ])
}

pub fn decide(
    raw_error: &JsValue,
    context: &JsValue,
    deps: &NormalizeDeps,
    date_parse: &dyn Fn(&JsString) -> f64,
    random: &mut dyn FnMut() -> f64,
) -> JsValue {
    decide_outcome(raw_error, context, deps, date_parse, random).value
}

pub fn decide_outcome(
    raw_error: &JsValue,
    context: &JsValue,
    deps: &NormalizeDeps,
    date_parse: &dyn Fn(&JsString) -> f64,
    random: &mut dyn FnMut() -> f64,
) -> Outcome {
    let raw_category = get(raw_error, "category").unwrap_or(JsValue::Undefined);
    let (error, text_entitlement_rejection) =
        if deps.known || (truthy_value(raw_error) && is_category(&raw_category)) {
            (spread_clone(raw_error), false)
        } else {
            let normalized = normalize_outcome(raw_error, context, deps, date_parse);
            (normalized.value, normalized.text_entitlement_rejection)
        };
    Outcome {
        value: decide_rest(error, context, deps.now, random),
        text_entitlement_rejection,
    }
}

pub(super) fn decide_rest(
    mut error: JsValue,
    context: &JsValue,
    now: f64,
    random: &mut dyn FnMut() -> f64,
) -> JsValue {
    let max_attempts = match get(context, "maxAttempts") {
        None | Some(JsValue::Null) | Some(JsValue::Undefined) => max_attempts_for(&error),
        Some(value) => {
            let number = js_to_number(&value);
            js_max_zero(if number.is_nan() || number == 0.0 {
                0.0
            } else {
                number
            })
        }
    };
    error = with_max_attempts(error, max_attempts);
    let attempt_value = get(&error, "attempt").unwrap_or(JsValue::Undefined);
    let next_attempt = js_add(&attempt_value, &JsValue::Number(1.0));
    let next_attempt_number = js_to_number(&next_attempt);
    let category = get(&error, "category").unwrap_or(JsValue::Undefined);
    let category_text = js_to_string(&category);
    let retry_after_value = get(&error, "retryAfterMs").unwrap_or(JsValue::Undefined);
    let retry_after_nullish = retry_after_value.is_nullish();
    let deadline = get(&error, "requestDeadlineAt").unwrap_or(JsValue::Undefined);

    if get(&error, "retryBudgetExhausted").is_some_and(|value| truthy_value(&value))
        || (truthy_value(&deadline) && now >= js_to_number(&deadline))
    {
        return fail_fast(
            "request_budget_exhausted",
            Some("request"),
            &error,
            attempt_value,
        );
    }
    if strict_string(&get(&error, "category"), "cancel_shutdown") {
        return fail_fast("cancelled_or_shutdown", None, &error, attempt_value);
    }
    if strict_string(&get(&error, "category"), "billing_quota") && !retry_after_nullish {
        return wait_reset(
            "quota_reset_required",
            &error,
            attempt_value,
            retry_after_value,
            now,
        );
    }
    let partial = get(&error, "partialOutput").is_some_and(|value| truthy_value(&value));
    let side_effects = get(&error, "sideEffects").is_some_and(|value| truthy_value(&value));
    let safe = get(&error, "safeToRetry").is_some_and(|value| truthy_value(&value));
    if partial || side_effects || !safe {
        let reason = if partial || side_effects {
            "unsafe_replay_boundary".to_string()
        } else {
            format!("{}_not_retryable", category_text)
        };
        return fail_fast(&reason, None, &error, attempt_value);
    }
    if strict_string(&get(&error, "category"), "rate_limit")
        && !retry_after_nullish
        && js_to_number(&retry_after_value) > 5.0 * 60_000.0
    {
        return wait_reset(
            "server_reset_outside_auto_window",
            &error,
            attempt_value,
            retry_after_value,
            now,
        );
    }
    if cli_retried_rate_limit(&error) {
        return fail_fast("rate_limit_retried_by_cli", None, &error, attempt_value);
    }
    if next_attempt_number > max_attempts {
        return fail_fast(
            "retry_budget_exhausted",
            Some("attempts"),
            &error,
            attempt_value,
        );
    }

    let base = match category_text.to_string_lossy().as_str() {
        "rate_limit" => 2_000.0,
        "provider_transient" | "network" | "unknown" => 1_000.0,
        "timeout" => 3_000.0,
        _ => 1_000.0,
    };
    let exponential = js_min(
        30_000.0,
        base * 2f64.powf(js_max_zero(next_attempt_number - 1.0)),
    );
    let jitter = if retry_after_nullish {
        let value = random();
        let value = if value.is_nan() || value == 0.0 {
            0.0
        } else {
            value
        };
        let bounded = js_max_zero(js_min(0.999999, value));
        (bounded * js_min(1_000.0, exponential / 2.0)).floor()
    } else {
        0.0
    };
    let delay = if retry_after_nullish {
        JsValue::Number(exponential + jitter)
    } else {
        retry_after_value
    };
    if truthy_value(&deadline) {
        let after_delay = js_add(&JsValue::Number(now), &delay);
        if js_to_number(&after_delay) >= js_to_number(&deadline) {
            return fail_fast(
                "request_budget_exhausted",
                Some("request"),
                &error,
                attempt_value,
            );
        }
    }
    js_object(vec![
        ("action", text_value("retry")),
        (
            "reason",
            text_value(if retry_after_nullish {
                "bounded_backoff"
            } else {
                "server_retry_after"
            }),
        ),
        ("error", error.clone()),
        ("attempt", next_attempt),
        ("maxAttempts", JsValue::Number(max_attempts)),
        ("delayMs", delay.clone()),
        ("retryAt", js_add(&JsValue::Number(now), &delay)),
    ])
}

// ---------------------------------------------------------------------------
// Notices.
// ---------------------------------------------------------------------------

pub fn metric_token(value: &JsValue) -> JsString {
    let text = string_or_empty(&Some(value.clone())).to_lowercase();
    let token = if text.is_empty() {
        JsString::from_rust_str("unknown")
    } else {
        text
    };
    static RE: OnceLock<Regex> = OnceLock::new();
    let regex = RE.get_or_init(|| Regex::new(r"[^a-z0-9_]+").expect("metric token regex"));
    let view = to_unit_view(&token);
    let replaced = regex.replace_all(&view, "_");
    let trimmed = from_unit_view(replaced.trim_matches('_'));
    if trimmed.is_empty() {
        JsString::from_rust_str("unknown")
    } else {
        trimmed
    }
}

pub(super) fn reset_wait_label(delay_ms: &JsValue) -> String {
    let ms = js_to_number(delay_ms);
    if !ms.is_finite() || ms <= 0.0 {
        return String::new();
    }
    let minutes = js_max(1.0, js_round(ms / 60_000.0));
    if minutes < 60.0 {
        return format!(
            "\u{ff08}\u{7ea6} {} \u{5206}\u{949f}\u{540e}\u{91cd}\u{7f6e}\u{ff09}",
            number_to_string(minutes)
        );
    }
    let hours = js_max(1.0, js_round(minutes / 60.0));
    if hours < 48.0 {
        return format!(
            "\u{ff08}\u{7ea6} {} \u{5c0f}\u{65f6}\u{540e}\u{91cd}\u{7f6e}\u{ff09}",
            number_to_string(hours)
        );
    }
    format!(
        "\u{ff08}\u{7ea6} {} \u{5929}\u{540e}\u{91cd}\u{7f6e}\u{ff09}",
        number_to_string(js_max(2.0, js_round(hours / 24.0)))
    )
}

pub(super) fn label_for(
    table: &[(&'static str, &'static str)],
    code: &Option<JsValue>,
) -> Option<&'static str> {
    let code = string_or_empty(code).to_lowercase();
    table
        .iter()
        .find(|(name, _)| code == *name)
        .map(|(_, label)| *label)
}

pub(super) fn jstr(text: &str) -> JsString {
    JsString::from_rust_str(text)
}

pub(super) fn cat(parts: &[JsString]) -> JsString {
    let mut out = JsString::new();
    for part in parts {
        out.push(part);
    }
    out
}

pub(super) fn ends_with_sentence_punct(text: &JsString) -> bool {
    text.as_units()
        .last()
        .is_some_and(|unit| matches!(*unit, 0x3002 | 0x002E | 0x0021 | 0x003F | 0xFF01 | 0xFF1F))
}

/// 宿主自己给「CLI 进程没有交付本轮结果」加的包装文案，由 `claude_process.rs`、
/// `chat_turn_host.rs` 和 codex 桥产生，上游 API 不可能产出这些串。分类层给不出
/// 类别时（`unknown`），下面的通用文案会把本地启动/进程故障说成上游 API 故障，
/// 并声称发生过重试——而车道的 `maxAttempts` 恒为 1，一次重试都没跑过。
pub(super) const LANE_PROCESS_FAILURE_MARKERS: [&str; 11] = [
    "claude code process exited",
    "claude process exited before the result",
    "claude process exited while idle",
    "claude code did not answer initialize",
    "claude code rejected initialize",
    "claude code stdout read failed",
    "claude code output did not close after process exit",
    "claude lane is not running",
    "claude lane stdin is closed",
    "claude lane protocol failed",
    "bridge exited before completing the turn",
];

/// 只做展示层判定：不参与 `category` 归类，因此不影响换线、线路健康与无人值守。
pub(super) fn is_lane_process_failure(cause: &JsString) -> bool {
    let text = cause.to_string_lossy().to_lowercase();
    LANE_PROCESS_FAILURE_MARKERS
        .iter()
        .any(|marker| text.contains(marker))
}

pub fn retry_notice(decision: &JsValue) -> JsString {
    if !truthy_value(decision) || !get(decision, "error").is_some_and(|value| truthy_value(&value))
    {
        return jstr("\u{4e0a}\u{6e38} API \u{8bf7}\u{6c42}\u{5931}\u{8d25}\u{ff0c}\u{672a}\u{81ea}\u{52a8}\u{91cd}\u{8bd5}\u{3002}");
    }
    let error = get(decision, "error").unwrap();
    let code = get(&error, "code");
    if let Some(label) = label_for(&SDK_STARTUP_FAILURE_LABELS, &code) {
        return cat(&[
            jstr("Claude \u{542f}\u{52a8}\u{88ab}\u{7b56}\u{7565}\u{6216}\u{73af}\u{5883}\u{62d2}\u{7edd}\u{ff0c}\u{672a}\u{81ea}\u{52a8}\u{91cd}\u{8bd5}\u{3002}"),
            jstr(label),
        ]);
    }
    let cause = js_to_string(&or_value(&[
        get(&error, "rootCause"),
        get(&error, "sanitizedMessage"),
        Some(text_value("")),
    ]))
    .trim();
    let parameter = match get(&error, "param").filter(truthy_value) {
        Some(value) => {
            let text = js_to_string(&value);
            // `cause.includes('')` is always true.
            let found = text.is_empty()
                || cause
                    .as_units()
                    .windows(text.len())
                    .any(|window| window == text.as_units());
            if found {
                JsString::new()
            } else {
                cat(&[
                    jstr("\u{ff08}\u{53c2}\u{6570}\u{ff1a}"),
                    text,
                    jstr("\u{ff09}"),
                ])
            }
        }
        None => JsString::new(),
    };
    let cause_notice = if cause.is_empty() {
        JsString::new()
    } else {
        let full_stop = if ends_with_sentence_punct(&cause) && parameter.is_empty() {
            JsString::new()
        } else {
            jstr("\u{3002}")
        };
        cat(&[
            jstr("\u{6839}\u{56e0}\u{ff1a}"),
            cause.clone(),
            parameter.clone(),
            full_stop,
        ])
    };
    let user_action = js_to_string(&get(&error, "userAction").unwrap_or(JsValue::Undefined));
    if strict_string(&code, crate::mutagen_runtime::AGY_WORKSPACE_SYNC_ERROR) {
        return cat(&[
            jstr("反重力借道工作区同步失败。"),
            cause_notice,
            user_action,
        ]);
    }
    let category = get(&error, "category").unwrap_or(JsValue::Undefined);
    if strict_string(&Some(category.clone()), "adapter_configuration") {
        return cat(&[
            jstr("CLI \u{6216}\u{9002}\u{914d}\u{5668}\u{914d}\u{7f6e}\u{9519}\u{8bef}\u{ff0c}\u{672a}\u{81ea}\u{52a8}\u{91cd}\u{8bd5}\u{3002}"),
            cause_notice,
            user_action,
        ]);
    }
    let diagnosis_reason = get(&error, "diagnosis").and_then(|diagnosis| get(&diagnosis, "reason"));
    if strict_string(&diagnosis_reason, "context_overflow") {
        return cat(&[
            jstr("\u{4e0a}\u{4e0b}\u{6587}\u{8d85}\u{9650}\u{ff0c}\u{672a}\u{81ea}\u{52a8}\u{91cd}\u{8bd5}\u{3002}"),
            cause_notice,
            user_action,
        ]);
    }
    // 进程没交付结果，而分类层没能给出类别：说明根因在本地 CLI 侧。继续往下走会
    // 拼出「上游 API 请求仍然失败，自动重试次数已用尽」，两句都不成立。这里只改
    // 文案，`category` 保持 `unknown`，下游行为不变。
    if strict_string(&Some(category.clone()), "unknown") && is_lane_process_failure(&cause) {
        return cat(&[
            jstr("CLI 未返回本轮结果（进程退出或握手失败），未自动重试。"),
            cause_notice,
            user_action,
        ]);
    }
    if strict_string(&Some(category), "cancel_shutdown") {
        if let Some(label) = label_for(&HOST_STOP_LABELS, &code) {
            return cat(&[
                jstr(label),
                jstr("\u{ff0c}\u{4e0d}\u{662f}\u{4e0a}\u{6e38} API \u{6545}\u{969c}\u{ff1b}\u{672a}\u{81ea}\u{52a8}\u{91cd}\u{653e}\u{3002}"),
                user_action,
            ]);
        }
    }
    let action = get(decision, "action").unwrap_or(JsValue::Undefined);
    let reason = get(decision, "reason").unwrap_or(JsValue::Undefined);
    if strict_string(&Some(action.clone()), "retry") {
        let delay = js_to_number(&get(decision, "delayMs").unwrap_or(JsValue::Undefined));
        let delay = if delay.is_nan() || delay == 0.0 {
            0.0
        } else {
            delay
        };
        let seconds = js_max(1.0, (delay / 1000.0).ceil());
        let attempt = js_to_string(&get(decision, "attempt").unwrap_or(JsValue::Undefined));
        let max_attempts = js_to_string(&get(&error, "maxAttempts").unwrap_or(JsValue::Undefined));
        return cat(&[
            jstr("\u{4e0a}\u{6e38} API \u{6682}\u{65f6}\u{4e0d}\u{53ef}\u{7528}\u{ff0c}\u{5c06}\u{5728} "),
            jstr(&number_to_string(seconds)),
            jstr(" \u{79d2}\u{540e}\u{8fdb}\u{884c}\u{53d7}\u{63a7}\u{91cd}\u{8bd5}\u{ff08}"),
            attempt,
            jstr("/"),
            max_attempts,
            jstr("\u{ff09}\u{3002}"),
            cause_notice,
        ]);
    }
    if strict_string(&Some(action), "wait_reset") {
        let window = jstr(&reset_wait_label(
            &get(decision, "delayMs").unwrap_or(JsValue::Undefined),
        ));
        return cat(&[
            jstr("\u{989d}\u{5ea6}\u{6216}\u{9650}\u{6d41}\u{7a97}\u{53e3}\u{5c1a}\u{672a}\u{6062}\u{590d}"),
            window,
            jstr("\u{ff0c}\u{7cfb}\u{7edf}\u{4e0d}\u{4f1a}\u{77ed}\u{5468}\u{671f}\u{91cd}\u{8bd5}\u{3002}"),
            cause_notice,
            user_action,
        ]);
    }
    if strict_string(&Some(reason.clone()), "unsafe_replay_boundary") {
        let has_code = get(&error, "code").is_some_and(|value| truthy_value(&value));
        let status = js_to_number(&get(&error, "httpStatus").unwrap_or(JsValue::Undefined));
        let source = get(&error, "source").unwrap_or(JsValue::Undefined);
        let from_provider = (has_code || status > 0.0)
            && !NON_PROVIDER_SOURCES
                .iter()
                .any(|name| strict_string(&Some(source.clone()), name));
        let lead = if from_provider {
            "\u{4e0a}\u{6e38} API \u{4e2d}\u{65ad}\u{ff0c}\u{4f46}\u{672c}\u{8f6e}"
        } else {
            "\u{672c}\u{8f6e}\u{672a}\u{6b63}\u{5e38}\u{7ed3}\u{675f}\u{ff08}\u{975e}\u{4e0a}\u{6e38} API \u{6545}\u{969c}\u{ff09}\u{3002}"
        };
        return cat(&[
            jstr(lead),
            jstr("\u{5df2}\u{6709}\u{90e8}\u{5206}\u{8f93}\u{51fa}\u{6216}\u{5de5}\u{5177}\u{6267}\u{884c}\u{ff1b}\u{4e3a}\u{907f}\u{514d}\u{91cd}\u{590d}\u{526f}\u{4f5c}\u{7528}\u{ff0c}\u{672a}\u{81ea}\u{52a8}\u{91cd}\u{653e}\u{3002}"),
            cause_notice,
            user_action,
        ]);
    }
    if strict_string(&Some(reason.clone()), "rate_limit_retried_by_cli") {
        return cat(&[
            jstr("\u{4e0a}\u{6e38}\u{9650}\u{6d41}\u{ff08}HTTP 429\u{ff09}\u{ff1a}CLI \u{8fdb}\u{7a0b}\u{5185}\u{5df2}\u{6309}\u{9000}\u{907f}\u{91cd}\u{8bd5}\u{4ecd}\u{88ab}\u{62d2}\u{7edd}\u{ff0c}\u{7cfb}\u{7edf}\u{4e0d}\u{518d}\u{6574}\u{8f6e}\u{91cd}\u{653e}\u{3002}"),
            cause_notice,
            user_action,
        ]);
    }
    if strict_string(&Some(reason.clone()), "retry_budget_exhausted") {
        let lower_cause = cause.to_string_lossy().to_ascii_lowercase();
        if strict_string(&code, "proxy_unavailable")
            || lower_cause.contains("proxy_unavailable")
            || lower_cause.contains("circuit-breaker cooldown")
            || lower_cause.contains("代理处于熔断冷却")
        {
            return cat(&[
                jstr("代理出口暂不可用（已进入熔断冷却），未继续重试。"),
                cause_notice,
                user_action,
            ]);
        }
        let budget = if strict_string(&get(decision, "budgetExhaustedBy"), "attempts") {
            "\u{81ea}\u{52a8}\u{91cd}\u{8bd5}\u{6b21}\u{6570}\u{5df2}\u{7528}\u{5c3d}\u{3002}"
        } else {
            "\u{81ea}\u{52a8}\u{91cd}\u{8bd5}\u{9884}\u{7b97}\u{5df2}\u{7528}\u{5c3d}\u{3002}"
        };
        return cat(&[
            jstr("\u{4e0a}\u{6e38} API \u{8bf7}\u{6c42}\u{4ecd}\u{7136}\u{5931}\u{8d25}\u{ff0c}"),
            jstr(budget),
            cause_notice,
            user_action,
        ]);
    }
    if strict_string(&Some(reason), "request_budget_exhausted") {
        return cat(&[
            jstr("\u{4e0a}\u{6e38}\u{8bf7}\u{6c42}\u{5df2}\u{8d85}\u{51fa}\u{672c}\u{8f6e}\u{7684}\u{7b49}\u{5f85}\u{9884}\u{7b97}\u{ff0c}\u{672a}\u{518d}\u{81ea}\u{52a8}\u{91cd}\u{8bd5}\u{3002}"),
            cause_notice,
            user_action,
        ]);
    }
    cat(&[
        jstr("\u{4e0a}\u{6e38} API \u{8bf7}\u{6c42}\u{5931}\u{8d25}\u{ff0c}\u{672a}\u{81ea}\u{52a8}\u{91cd}\u{8bd5}\u{3002}"),
        cause_notice,
        user_action,
    ])
}
