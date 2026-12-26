use super::*;

// ---------------------------------------------------------------------------
// Normalization.
// ---------------------------------------------------------------------------

/// The host-side results the normalizer needs: everything the JS bridge
/// computed from the provider classifier, the upstream extractor and the
/// rejection contract, plus the `source`/`provider` plan.
pub struct NormalizeDeps {
    pub source: JsString,
    pub provider: JsString,
    pub upstream: JsValue,
    pub failure: JsValue,
    pub rejection: JsValue,
    pub now: f64,
    /// The JS bridge already saw `rawError.category` in `CATEGORY_SET`; the
    /// decision then spreads `rawError` instead of normalizing it.
    pub known: bool,
}

pub(super) fn nullish_kind(value: &JsValue) -> &'static str {
    if matches!(value, JsValue::Undefined) {
        "undefined"
    } else {
        "null"
    }
}

/// `context.source || raw.source || 'unknown'` and the provider chain, read
/// with the same short circuits (and the same TypeError) as the original.
pub fn source_and_provider(
    raw: &JsValue,
    context: &JsValue,
) -> Result<(JsString, JsString), String> {
    if context.is_nullish() {
        return Err(format!(
            "Cannot read properties of {} (reading 'source')",
            nullish_kind(context)
        ));
    }
    let mut source = get(context, "source");
    if !truthy_opt(&source) {
        if raw.is_nullish() {
            return Err(format!(
                "Cannot read properties of {} (reading 'source')",
                nullish_kind(raw)
            ));
        }
        source = get(raw, "source");
    }
    if !truthy_opt(&source) {
        source = Some(text_value("unknown"));
    }
    let mut provider = get(context, "provider");
    if !truthy_opt(&provider) {
        provider = get(context, "cli");
    }
    if !truthy_opt(&provider) {
        if raw.is_nullish() {
            return Err(format!(
                "Cannot read properties of {} (reading 'provider')",
                nullish_kind(raw)
            ));
        }
        provider = get(raw, "provider");
        if !truthy_opt(&provider) {
            provider = get(raw, "cli");
        }
    }
    if !truthy_opt(&provider) {
        provider = Some(text_value("unknown"));
    }
    Ok((
        js_to_string(&source.unwrap())
            .to_lowercase()
            .truncate_units(40),
        js_to_string(&provider.unwrap())
            .to_lowercase()
            .truncate_units(40),
    ))
}

/// `context.rejection ?? raw.rejection ?? nested.rejection`: the value the
/// host rejection contract is applied to.
pub fn rejection_input(raw: &JsValue, context: &JsValue) -> JsValue {
    if context.is_nullish() {
        return JsValue::Undefined;
    }
    let from_context = get(context, "rejection").unwrap_or(JsValue::Undefined);
    if !from_context.is_nullish() {
        return from_context;
    }
    let from_raw = if raw.is_nullish() {
        JsValue::Undefined
    } else {
        get(raw, "rejection").unwrap_or(JsValue::Undefined)
    };
    if !from_raw.is_nullish() {
        return from_raw;
    }
    get(&nested_error(raw), "rejection").unwrap_or(JsValue::Undefined)
}

/// Everything `normalizeApiError` reads before the host-owned inputs: the
/// normalized source/provider and the raw rejection candidate.
pub fn prepare(raw: &JsValue, context: &JsValue) -> Result<JsValue, String> {
    let (source, provider) = source_and_provider(raw, context)?;
    Ok(js_object(vec![
        ("source", string_value(source)),
        ("provider", string_value(provider)),
        ("rejection", rejection_input(raw, context)),
    ]))
}

pub fn is_trusted_source(source: &JsString) -> bool {
    TRUSTED_TEXT_SOURCES.iter().any(|name| source == *name)
}

pub fn sanitize_value(value: &Option<JsValue>, fallback: &str, max_length: usize) -> JsString {
    let mut message = redaction::sanitize_message(&string_or_empty(value));
    if message.is_empty() {
        message = JsString::from_rust_str(fallback);
    }
    message.truncate_units(max_length)
}

pub(super) fn presentation_field(failure: &JsValue, field: &str) -> Option<JsValue> {
    if failure.is_nullish() {
        return None;
    }
    let presentation = get(failure, "presentation")?;
    if presentation.is_nullish() {
        return None;
    }
    get(&presentation, field)
}

pub(super) fn diagnosis_of(failure: &JsValue) -> JsValue {
    if failure.is_nullish() {
        return JsValue::Undefined;
    }
    get(failure, "diagnosis").unwrap_or(JsValue::Undefined)
}

pub(super) fn request_digest(value: &JsValue) -> String {
    let text = js_to_string(value);
    let digest = Sha256::digest(text.utf8_lossy_bytes());
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    hex[..10].to_string()
}

/// A normalized error (or a decision) plus the one fact a caller cannot read
/// back off it: whether `rejection` is the synthesized text entitlement
/// constant. The Node implementation shared one frozen object for that case, so
/// the host bridge has to freeze (and share) it; a structured rejection that
/// merely looks the same stays an ordinary value.
pub struct Outcome {
    pub value: JsValue,
    pub text_entitlement_rejection: bool,
}

pub fn normalize(
    raw: &JsValue,
    context: &JsValue,
    deps: &NormalizeDeps,
    date_parse: &dyn Fn(&JsString) -> f64,
) -> JsValue {
    normalize_outcome(raw, context, deps, date_parse).value
}

pub fn normalize_outcome(
    raw: &JsValue,
    context: &JsValue,
    deps: &NormalizeDeps,
    date_parse: &dyn Fn(&JsString) -> f64,
) -> Outcome {
    let now = deps.now;
    let source = deps.source.clone();
    let provider = deps.provider.clone();
    let nested = nested_error(raw);
    let failure = deps.failure.clone();
    let diagnosis = diagnosis_of(&failure);
    let diag_category = get(&diagnosis, "category");
    let diagnosis_signals = !strict_string(&diag_category, "unknown");
    let trusted = is_trusted_source(&source);

    let provider_id = route_identity_text(
        &pick_nullish(&[
            get(context, "providerId"),
            get(raw, "providerId"),
            get(&nested, "providerId"),
        ]),
        Some(JsString::from_rust_str("_default_")),
        256,
    );
    let provider_id_text = provider_id
        .clone()
        .unwrap_or_else(|| JsString::from_rust_str("_default_"));
    let provider_name_default = if provider_id_text == "_default_" {
        provider.clone()
    } else {
        provider_id_text
    };
    let provider_name = route_identity_text(
        &pick_nullish(&[
            get(context, "providerName"),
            get(raw, "providerName"),
            get(&nested, "providerName"),
        ]),
        Some(provider_name_default),
        256,
    );
    let turn_id = route_identity_text(
        &pick_nullish(&[
            get(context, "turnId"),
            get(raw, "turnId"),
            get(&nested, "turnId"),
        ]),
        None,
        256,
    );
    let decision_id = route_identity_text(
        &pick_nullish(&[
            get(context, "decisionId"),
            get(raw, "decisionId"),
            get(&nested, "decisionId"),
        ]),
        None,
        256,
    );
    let runtime_epoch = route_identity_text(
        &pick_nullish(&[
            get(context, "runtimeEpoch"),
            get(raw, "runtimeEpoch"),
            get(&nested, "runtimeEpoch"),
        ]),
        None,
        256,
    );
    let route_attempt_id = route_identity_text(
        &pick_nullish(&[
            get(context, "routeAttemptId"),
            get(raw, "routeAttemptId"),
            get(&nested, "routeAttemptId"),
        ]),
        None,
        256,
    );
    let route_generation = route_identity_number(&pick_nullish(&[
        get(context, "routeGeneration"),
        get(raw, "routeGeneration"),
        get(&nested, "routeGeneration"),
    ]));
    let attempt_no = route_identity_number(&pick_nullish(&[
        get(context, "attemptNo"),
        get(raw, "attemptNo"),
        get(&nested, "attemptNo"),
    ]));
    let provider_revision = route_identity_text(
        &pick_nullish(&[
            get(context, "providerRevision"),
            get(raw, "providerRevision"),
            get(&nested, "providerRevision"),
        ]),
        None,
        256,
    );
    let provider_route_scope = strict_string(&get(context, "providerRouteScope"), "attempt")
        && runtime_epoch
            .as_ref()
            .is_some_and(|value| !value.is_empty())
        && turn_id.as_ref().is_some_and(|value| !value.is_empty())
        && decision_id.as_ref().is_some_and(|value| !value.is_empty())
        && route_attempt_id
            .as_ref()
            .is_some_and(|value| !value.is_empty())
        && route_generation.is_some()
        && attempt_no.is_some()
        && provider_revision
            .as_ref()
            .is_some_and(|value| !value.is_empty());

    let upstream = deps.upstream.clone();
    let code = normalize_code(&pick_truthy(&[
        get(context, "code"),
        get(&upstream, "code"),
        get(raw, "code"),
        get(&nested, "code"),
        get(&upstream, "type"),
        get(raw, "type"),
        get(&nested, "type"),
    ]));
    let http_status = http_status_of(raw)
        .or_else(|| get(&upstream, "httpStatus").filter(|value| !value.is_nullish()));
    let upstream_message = match get(&upstream, "message") {
        Some(value) => {
            let text = string_or_empty(&Some(value.clone())).trim().to_lowercase();
            if text == "error_during_execution" {
                Some(text_value(""))
            } else {
                Some(value)
            }
        }
        None => None,
    };
    let message = or_value(&[
        presentation_field(&failure, "message"),
        upstream_message,
        Some(source_message(raw)),
    ]);
    let raw_category = match diag_category.as_ref() {
        Some(category) if truthy_value(category) && !strict_string(&diag_category, "unknown") => {
            category.clone()
        }
        _ => JsValue::String(normalize_code(&pick_truthy(&[
            get(context, "category"),
            get(raw, "category"),
            get(&nested, "category"),
        ]))),
    };
    let explicit = structured_category(&http_status, &code, &raw_category);
    let trusted_text_category = if diagnosis_signals && trusted {
        Some(text_fallback_category(&message))
    } else {
        None
    };
    let mut category = explicit
        .or(trusted_text_category)
        .unwrap_or("unknown")
        .to_string();
    let raw_category_allowed = is_category(&raw_category);
    if !raw_category_allowed {
        let code_derived = code_family(&code).is_some();
        if status_eq(&http_status, 403.0)
            && explicit == Some("authentication_permission")
            && !code_in(&AUTH_CODES, &code)
            && trusted_text_category == Some("billing_quota")
        {
            category = "billing_quota".to_string();
        }
        if status_eq(&http_status, 400.0)
            && explicit == Some("invalid_request_model")
            && trusted_text_category == Some("context_token_limit")
        {
            category = "context_token_limit".to_string();
        }
        if status_eq(&http_status, 429.0)
            && explicit == Some("rate_limit")
            && !code_in(&RATE_CODES, &code)
            && trusted_text_category == Some("billing_quota")
        {
            category = "billing_quota".to_string();
        }
        if !code_derived
            && status_in(&http_status, &[500.0, 502.0, 503.0, 504.0, 529.0])
            && matches!(trusted_text_category, Some("network" | "timeout"))
        {
            category = trusted_text_category.unwrap().to_string();
        }
    }
    // A trusted CLI error line such as Codex's "exceeded retry limit, last
    // status: 429 Too Many Requests" must not fall through to `unknown` just
    // because the diagnosis carried no category signal: rate limits are the
    // common cause and heal over time. Only the `unknown` bucket is refined;
    // explicit categories and the replay-safety rules are untouched.
    if category == "unknown" && trusted {
        let fallback = text_fallback_category(&message);
        if fallback != "unknown" {
            category = fallback.to_string();
        }
    }
    // The agy CLI can return a gRPC NOT_FOUND without identifying the resource.
    // Resend and conversation recovery both need more than this status alone.
    let agy_resource_not_found = provider == "agy"
        && (source == "agy_event" || source == "process_stderr")
        && !raw_category_allowed
        && matches!(category.as_str(), "invalid_request_model" | "unknown")
        && agy_unspecified_not_found(&source_message(raw));
    if agy_resource_not_found {
        category = "unknown".to_string();
    }

    let structured_rejection = deps.rejection.clone();
    let http_status_is_429 =
        matches!(&http_status, Some(JsValue::Number(number)) if *number == 429.0);
    let rejection_applies = truthy_value(&structured_rejection)
        && (http_status_is_429
            || (http_status.as_ref().is_none_or(|value| value.is_nullish())
                && source == "proxy_response"));
    let mut rejection = if rejection_applies {
        structured_rejection
    } else {
        JsValue::Null
    };
    if rejection_applies {
        category = if strict_string(&get(&rejection, "kind"), "transient") {
            "rate_limit".to_string()
        } else {
            "billing_quota".to_string()
        };
    }
    let mut synthesized_entitlement = false;
    if !truthy_value(&rejection)
        && category == "billing_quota"
        && trusted_text_category == Some("billing_quota")
        && model_entitlement_text(&message)
    {
        rejection = text_entitlement_rejection();
        synthesized_entitlement = true;
    }

    let partial_output = matches!(get(context, "partialOutput"), Some(JsValue::Bool(true)))
        || matches!(get(raw, "partialOutput"), Some(JsValue::Bool(true)));
    let side_effects = matches!(get(context, "sideEffects"), Some(JsValue::Bool(true)))
        || matches!(get(raw, "sideEffects"), Some(JsValue::Bool(true)));
    let phase = js_to_string(&or_value(&[
        get(context, "phase"),
        get(raw, "phase"),
        Some(text_value(if partial_output {
            "stream"
        } else {
            "before_first_token"
        })),
    ]));

    let mut retry_after_ms = retry_after_of(raw, now, date_parse);
    if retry_after_ms.is_none() && category == "billing_quota" && trusted {
        retry_after_ms = reset_after_from_text(&Some(message.clone()), now, date_parse);
    }
    if !rejection.is_nullish() && strict_string(&get(&rejection, "kind"), "window") {
        if let Some(reset) = get(&rejection, "resetMs").filter(|value| !value.is_nullish()) {
            let reset = js_to_number(&reset);
            if reset > now {
                retry_after_ms = Some(reset - now);
            }
        }
    }
    let retryable = if agy_resource_not_found {
        JsValue::Bool(false)
    } else if !diagnosis.is_nullish() && strict_string(&diag_category, &category) {
        get(&diagnosis, "recovery")
            .and_then(|recovery| get(&recovery, "retrySameRequest"))
            .unwrap_or(JsValue::Undefined)
    } else {
        JsValue::Bool(RETRYABLE.iter().any(|entry| *entry == category))
    };
    let replay_safe_phase = matches!(
        phase.to_string_lossy().as_str(),
        "connect" | "before_first_token" | "request"
    );
    let safe_to_retry =
        truthy_value(&retryable) && replay_safe_phase && !partial_output && !side_effects;

    let request_id_raw = pick_truthy(&[
        get(raw, "requestId"),
        get(&nested, "requestId"),
        get(&upstream, "requestId"),
        header_value(&get(raw, "headers"), "x-request-id"),
    ]);
    let request_id = request_id_raw
        .map(|value| JsString::from_rust_str(&format!("req_{}", request_digest(&value))));

    let sanitized_message =
        sanitize_value(&Some(message.clone()), "Upstream API request failed", 240);
    // A CLI may replace an admitted upstream network error with its own 502
    // or stream-disconnected wrapper. Preserve the same-attempt transport
    // cause without changing classification or retry policy.
    let proxy_failure = get(context, "proxyFailure").unwrap_or(JsValue::Undefined);
    let proxy_code = get(&proxy_failure, "code");
    let termination = get(
        &get(&proxy_failure, "proxyOutcome").unwrap_or(JsValue::Undefined),
        "termination",
    );
    let transport_failure = strict_string(&get(&proxy_failure, "source"), "proxy_response")
        && !get(&proxy_failure, "recovered").is_some_and(|v| truthy_value(&v))
        && ((strict_string(&termination, "upstream_failure")
            && [
                "UPSTREAM_CONNECT_FAILED",
                "UPSTREAM_STREAM_FAILED",
                "UPSTREAM_HEADERS_TIMEOUT",
                "UPSTREAM_ERROR_TIMEOUT",
                "RUST_CPR_REQUEST_FAILED",
                "RUST_CPR_EGRESS_UNSUPPORTED",
                "model_connect_timeout",
                "response_stalled_before_response",
                "stream_idle_timeout",
                "model_request_deadline",
            ]
            .iter()
            .any(|code| strict_string(&proxy_code, code)))
            || (strict_string(&termination, "upstream_http_error")
                && strict_string(&proxy_code, "UPSTREAM_HTTP_ERROR")
                && get(&proxy_failure, "hasRootCause").is_some_and(|value| truthy_value(&value))));
    let root_value = if transport_failure {
        get(&proxy_failure, "message")
            .filter(truthy_value)
            .unwrap_or_else(|| message.clone())
    } else {
        message.clone()
    };
    let root_cause = sanitize_value(&Some(root_value), "Upstream API request failed", 2048);
    let param = {
        let sanitized = sanitize_value(
            &pick_truthy(&[
                get(&upstream, "param"),
                get(raw, "param"),
                get(&nested, "param"),
            ]),
            "",
            200,
        );
        if sanitized.is_empty() {
            None
        } else {
            Some(sanitized)
        }
    };
    let request_deadline = {
        let number = js_to_number(&get(raw, "requestDeadlineAt").unwrap_or(JsValue::Undefined));
        if number.is_nan() || number == 0.0 {
            None
        } else {
            Some(number)
        }
    };
    let attempt_input = js_to_number(&or_value(&[
        get(context, "attempt"),
        get(raw, "attempt"),
        Some(JsValue::Number(0.0)),
    ]));
    let attempt = js_max_zero(if attempt_input.is_nan() || attempt_input == 0.0 {
        0.0
    } else {
        attempt_input
    });
    let user_action_value = presentation_field(&failure, "userAction")
        .filter(truthy_value)
        .unwrap_or_else(|| {
            if agy_resource_not_found {
                return text_value("Antigravity 未说明哪个资源不存在。请用当前账号和模型开启新会话验证，再根据结果检查原会话或模型可用性。");
            }
            JsValue::String(JsString::from_rust_str(&user_action(
                &category,
                &code.to_string(),
                retry_after_ms,
                &rejection,
            )))
        });
    let diagnosis_value = if strict_string(&diag_category, &category) {
        diagnosis.clone()
    } else {
        JsValue::Null
    };
    let cause = if !code.is_empty() {
        string_value(code.clone())
    } else if http_status.as_ref().is_some_and(truthy_value) {
        JsValue::String(JsString::from_rust_str(&format!(
            "http_{}",
            js_to_string(http_status.as_ref().unwrap())
        )))
    } else {
        text_value(&category)
    };

    Outcome {
        value: js_object(vec![
            ("category", text_value(&category)),
            ("provider", string_value(provider)),
            ("providerId", optional_text(provider_id)),
            ("providerName", optional_text(provider_name)),
            (
                "providerRouteScope",
                if provider_route_scope {
                    text_value("attempt")
                } else {
                    JsValue::Null
                },
            ),
            ("runtimeEpoch", optional_text(runtime_epoch)),
            ("turnId", optional_text(turn_id)),
            ("decisionId", optional_text(decision_id)),
            ("routeAttemptId", optional_text(route_attempt_id)),
            ("routeGeneration", optional_number(route_generation)),
            ("attemptNo", optional_number(attempt_no)),
            ("providerRevision", optional_text(provider_revision)),
            (
                "code",
                if code.is_empty() {
                    JsValue::Null
                } else {
                    string_value(code.clone())
                },
            ),
            ("httpStatus", http_status.unwrap_or(JsValue::Null)),
            ("retryable", retryable),
            ("requestDeadlineAt", optional_number(request_deadline)),
            (
                "retryBudgetExhausted",
                JsValue::Bool(
                    matches!(get(raw, "retryBudgetExhausted"), Some(JsValue::Bool(true)))
                        || code == "model_request_deadline",
                ),
            ),
            ("retryAfterMs", optional_number(retry_after_ms)),
            ("safeToRetry", JsValue::Bool(safe_to_retry)),
            ("phase", string_value(phase)),
            ("partialOutput", JsValue::Bool(partial_output)),
            ("sideEffects", JsValue::Bool(side_effects)),
            ("attempt", JsValue::Number(attempt)),
            ("maxAttempts", JsValue::Null),
            ("userAction", user_action_value),
            ("diagnosis", diagnosis_value),
            ("rejection", rejection),
            ("sanitizedMessage", string_value(sanitized_message)),
            ("rootCause", string_value(root_cause)),
            ("param", optional_text(param)),
            ("cause", cause),
            ("source", string_value(source)),
            ("requestId", optional_text(request_id)),
        ]),
        text_entitlement_rejection: synthesized_entitlement,
    }
}

pub(super) fn text_entitlement_rejection() -> JsValue {
    js_object(vec![
        ("kind", text_value("entitlement")),
        ("scope", text_value("model")),
        ("window", JsValue::Null),
        ("resetMs", JsValue::Null),
        ("code", JsValue::Null),
        ("model", JsValue::Null),
        ("source", text_value("text")),
    ])
}
