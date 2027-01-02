use super::*;

fn js(text: &str) -> JsValue {
    JsValue::String(JsString::from_rust_str(text))
}

fn no_date(_: &JsString) -> f64 {
    f64::NAN
}

#[test]
fn tables_match_the_javascript_contract() {
    assert_eq!(CONFIG_CODES.len(), 15);
    assert_eq!(SDK_STARTUP_FAILURE_LABELS.len(), 17);
    assert_eq!(HOST_STOP_LABELS.len(), 9);
    assert_eq!(CATEGORIES.len(), 12);
    assert_eq!(API_ERROR_SIGNATURES.len(), 6);
    assert_eq!(signatures_quoted(), "\u{201c}API Error\u{201d}\u{3001}\u{201c}503\u{201d}\u{3001}\u{201c}Connection closed\u{201d}\u{3001}\u{201c}Overloaded\u{201d}\u{3001}\u{201c}Internal server error\u{201d}\u{3001}\u{201c}The system is busy\u{201d}");
}

#[test]
fn normalize_code_matches_the_javascript_rules() {
    assert_eq!(normalize_code(&Some(js("-13"))), "exit_13");
    assert_eq!(
        normalize_code(&Some(js("  Too Many.Requests "))),
        "too_many_requests"
    );
    assert_eq!(normalize_code(&Some(JsValue::Number(-32603.0))), "_32603");
    assert_eq!(normalize_code(&None), "");
}

#[test]
fn source_message_prefers_direct_then_errors() {
    let raw = JsValue::object(vec![
        ("message", JsValue::Null),
        (
            "errors",
            JsValue::Array(vec![js("one"), js(" two "), js("")]),
        ),
    ]);
    assert_eq!(source_message(&raw), js("one | two"));
    let placeholder = JsValue::object(vec![("message", js("error_during_execution"))]);
    assert_eq!(source_message(&placeholder), js("error_during_execution"));
}

#[test]
fn envelope_scanning_finds_the_trailing_unit() {
    let text = js("这是正文。API Error: Request rejected (429) rate limited");
    let envelope = detect_error_envelope(&js("claude"), &text);
    assert_eq!(
        get(&envelope, "message").unwrap(),
        js("API Error: Request rejected (429) rate limited")
    );
    assert_eq!(
        get(&envelope, "httpStatus").unwrap(),
        JsValue::Number(429.0)
    );
    assert_eq!(get(&envelope, "body").unwrap(), js("这是正文"));
    assert_eq!(
        split_trailing_error_envelope(&text),
        JsValue::object(vec![
            ("body", js("这是正文")),
            (
                "envelope",
                js("API Error: Request rejected (429) rate limited")
            ),
        ])
    );
}

#[test]
fn pure_error_echo_distinguishes_echoed_upstream_errors_from_real_prose() {
    let cb_429 = "429 额度已用尽，请访问以下链接，购买加量包以获取更多额度：https://www.codebuddy.cn/profile/usage  (req/sess)";
    let cb_429_ascii = "429 额度已用尽，请访问以下链接，购买加量包以获取更多额度: https://www.codebuddy.cn/profile/usage (req/sess)";
    assert!(is_pure_error_echo("codebuddy", cb_429, Some(cb_429_ascii)));
    assert!(is_pure_error_echo("codebuddy", cb_429, None));

    let cb_502 = "502 安全连接建立失败：可能被防火墙或代理拦截了 HTTPS 流量（Client network socket disconnected before secure TLS connection was established）";
    assert!(is_pure_error_echo("codebuddy", cb_502, None));

    assert!(is_pure_error_echo(
        "claude",
        "API Error: 529 Overloaded",
        Some("code 1")
    ));

    // Real assistant prose — even when followed by a trailing API error — must never be treated as pure echo.
    assert!(!is_pure_error_echo(
        "codebuddy",
        "先检查一下定时任务配置。",
        Some(cb_429)
    ));
    assert!(!is_pure_error_echo(
        "codebuddy",
        &format!("先检查一下定时任务配置。{cb_429}"),
        Some(cb_429)
    ));
    assert!(!is_pure_error_echo(
        "codebuddy",
        &format!("先检查一下定时任务配置。\n{cb_429}"),
        Some(cb_429)
    ));
    assert!(!is_pure_error_echo(
        "claude",
        "404 items found in the folder",
        Some("stream ended unexpectedly")
    ));
}

#[test]
fn harmless_stderr_lines_match_the_measured_noise() {
    assert!(is_known_harmless_stderr_line(&js("  ")));
    assert!(is_known_harmless_stderr_line(&js(
        "failed to refresh available models: timeout"
    )));
    assert!(!is_known_harmless_stderr_line(&js("MCP transport error")));
}

#[test]
fn retry_notice_names_the_host_stop() {
    let error = JsValue::object(vec![
        ("category", js("cancel_shutdown")),
        ("code", js("sigterm")),
        ("userAction", js("无需操作；如有需要可重新发起")),
    ]);
    let decision = JsValue::object(vec![
        ("action", js("fail_fast")),
        ("reason", js("cancelled_or_shutdown")),
        ("error", error),
        ("attempt", JsValue::Number(0.0)),
        ("delayMs", JsValue::Number(0.0)),
    ]);
    assert_eq!(
        retry_notice(&decision),
        "本轮因服务重启或关闭被中断，不是上游 API 故障；未自动重放。无需操作；如有需要可重新发起"
    );
}

#[test]
fn reset_wait_labels_match_the_javascript_rounding() {
    assert_eq!(reset_wait_label(&JsValue::Number(0.0)), "");
    assert_eq!(
        reset_wait_label(&JsValue::Number(15.0 * 60_000.0)),
        "（约 15 分钟后重置）"
    );
    assert_eq!(
        reset_wait_label(&JsValue::Number(3.0 * 3_600_000.0)),
        "（约 3 小时后重置）"
    );
    assert_eq!(
        reset_wait_label(&JsValue::Number(10.0 * 86_400_000.0)),
        "（约 10 天后重置）"
    );
}

#[test]
fn parse_helpers_agree_with_the_javascript_examples() {
    assert_eq!(
        parse_retry_after(&Some(js("7")), 0.0, &no_date),
        Some(7_000.0)
    );
    assert_eq!(parse_reset(&Some(js("120")), 1_000.0), Some(120_000.0));
    assert_eq!(
        reset_after_from_text(&Some(js("It will reset in 12 minutes.")), 0.0, &no_date),
        Some(720_000.0)
    );
    assert_eq!(
        reset_after_from_text(&Some(js("It will reset in 2 days.")), 0.0, &no_date),
        Some(172_800_000.0)
    );
}

#[test]
fn agy_missing_conversation_classifies_as_adapter_configuration() {
    assert_eq!(
        text_fallback_category(&js(
            r#"conversation "09042d89-c49b-4f06-a1c7-ae62b5a4fe1f" not found"#
        )),
        "adapter_configuration"
    );
    assert_eq!(
        text_fallback_category(&js(r#"Antigravity 出错：conversation "[ID]" not found"#)),
        "adapter_configuration"
    );
}

#[test]
fn agy_workspace_sync_failure_identifies_the_bridge_in_the_retry_notice() {
    let raw = js_object(vec![
        ("message", js("Mutagen 同步根目录不存在")),
        ("code", js(crate::mutagen_runtime::AGY_WORKSPACE_SYNC_ERROR)),
    ]);
    let deps = NormalizeDeps {
        source: "agy_event".into(),
        provider: "agy".into(),
        upstream: JsValue::Null,
        failure: JsValue::Null,
        rejection: JsValue::Null,
        now: 0.0,
        known: false,
    };
    let context = js_object(vec![("phase", js("before_first_token"))]);
    let decision = decide(&raw, &context, &deps, &no_date, &mut || 0.0);
    let notice = retry_notice(&decision).to_string_lossy();
    assert!(notice.starts_with("反重力借道工作区同步失败。"));
    assert!(notice.contains("Mutagen 同步根目录不存在"));
    let error = get(&decision, "error").unwrap();
    assert_eq!(get(&error, "safeToRetry"), Some(JsValue::Bool(false)));
}

#[test]
fn agy_unspecified_404_preserves_the_error_without_retrying() {
    let context = js_object(vec![("phase", js("before_first_token"))]);
    let mut deps = NormalizeDeps {
        source: "agy_event".into(),
        provider: "agy".into(),
        upstream: JsValue::Null,
        failure: JsValue::Null,
        rejection: JsValue::Null,
        now: 0.0,
        known: false,
    };
    let message = "NOT_FOUND (code 404): Requested entity was not found.";
    let raw = js_object(vec![("message", js(message))]);
    let decision = decide(&raw, &context, &deps, &no_date, &mut || 0.0);
    let error = get(&decision, "error").unwrap();
    assert_eq!(get(&decision, "action"), Some(js("fail_fast")));
    assert_eq!(get(&error, "category"), Some(js("unknown")));
    assert_eq!(get(&error, "retryable"), Some(JsValue::Bool(false)));
    assert_eq!(get(&error, "rootCause"), Some(js(message)));

    let model_error = js_object(vec![(
        "message",
        js("NOT_FOUND (code 404): model not found"),
    )]);
    let error = normalize(&model_error, &context, &deps, &no_date);
    assert_eq!(get(&error, "category"), Some(js("invalid_request_model")));

    deps.provider = "codex".into();
    deps.source = "codex_event".into();
    let error = normalize(&raw, &context, &deps, &no_date);
    assert_eq!(get(&error, "category"), Some(js("invalid_request_model")));
}

#[test]
fn is_session_id_in_use_matches_case_insensitively() {
    assert!(is_session_id_in_use(
        "Claude Code process exited\nError: Session ID 14416f6b-517b-462a-9014-de7a117be276 is already in use."
    ));
    assert!(is_session_id_in_use("session id abc-123 is already in use"));
    assert!(is_session_id_in_use(
        "SESSION ID 14416F6B-517B-462A-9014-DE7A117BE276 IS ALREADY IN USE"
    ));
    assert!(!is_session_id_in_use(""));
    assert!(!is_session_id_in_use(
        "No conversation found with session ID 14416f6b-517b-462a-9014-de7a117be276"
    ));
    assert!(!is_session_id_in_use("mysession id abc is already in use"));
}

#[test]
fn is_missing_native_session_covers_all_cli_families_without_false_positives() {
    for (cli, msg) in [
        (
            "claude",
            "Claude Code process exited\nNo conversation found with session ID: 14416f6b-517b-462a-9014-de7a117be276",
        ),
        ("claude", "Invalid session ID. Must be a valid UUID."),
        (
            "codex",
            "[codex-exp] no rollout found for thread id 019c1234-5678",
        ),
        (
            "codex",
            "Cannot change this thread's model provider from `openai` to `multicc_native` on resume.",
        ),
        (
            "codex",
            "thread uses model provider `legacy` which is no longer configured",
        ),
        (
            "agy",
            r#"error: conversation "09042d89-c49b-4f06-a1c7-ae62b5a4fe1f" not found"#,
        ),
        ("zcode", "RPC error: session sess_123 not found"),
        ("zcode", "zcode_invalid_session_id: bad session"),
        ("kimi", "Error: Session does not exist"),
        ("qoder", "No conversation found with session ID q-123"),
        ("codebuddy", "Failed to resume session cb-99"),
        ("pi", "Session file pi-1 not found"),
        ("dsh", "Unknown session ID d-1"),
        ("commandcode", "Could not load conversation cc-1"),
        ("opencode", "ACP session oc-1 not found"),
    ] {
        assert!(
            is_missing_native_session(cli, msg),
            "expected missing native session for {cli}: {msg}"
        );
    }

    for (cli, msg) in [
        ("claude", ""),
        (
            "claude",
            "Error: Session ID 14416f6b-517b-462a-9014-de7a117be276 is already in use.",
        ),
        ("agy", "NOT_FOUND (code 404): model not found"),
        ("codex", "authentication required"),
        ("opencode", "404 Not Found"),
        ("kimi", "file not found: /tmp/foo.txt"),
        ("zcode", "tool not found: bash"),
    ] {
        assert!(
            !is_missing_native_session(cli, msg),
            "unexpected missing native session for {cli}: {msg}"
        );
    }
}

#[test]
fn codex_missing_rollout_and_provider_mismatch_are_adapter_configuration() {
    let context = js_object(vec![
        ("phase", js("before_first_token")),
        ("attempt", JsValue::Number(1.0)),
        ("maxAttempts", JsValue::Number(1.0)),
    ]);
    let deps = NormalizeDeps {
        source: "codex_event".into(),
        provider: "codex".into(),
        upstream: JsValue::Null,
        failure: JsValue::Null,
        rejection: JsValue::Null,
        now: 0.0,
        known: false,
    };
    let raw = js_object(vec![(
        "message",
        js("Codex bridge exited before completing the turn\n[codex-exp] no rollout found for thread id [ID]"),
    )]);
    let decision = decide(&raw, &context, &deps, &no_date, &mut || 0.0);
    let error = get(&decision, "error").unwrap();
    assert_eq!(get(&decision, "action"), Some(js("fail_fast")));
    assert_eq!(get(&error, "category"), Some(js("adapter_configuration")));
    assert_eq!(get(&error, "safeToRetry"), Some(JsValue::Bool(false)));
    let notice = retry_notice(&decision).to_string_lossy();
    assert!(notice.starts_with("CLI 或适配器配置错误，未自动重试。"));
    assert!(!notice.contains("自动重试次数已用尽"));

    assert_eq!(
        text_fallback_category(&js(
            "failed to load configuration: Cannot change this thread's model provider from `openai` to `multicc_native` on resume."
        )),
        "adapter_configuration"
    );
}

/// 车道把启动失败包成「Claude Code process exited + stderr」，分类层对文字里
/// 没有已知关键词的那些给不出类别。此前这些会被播报成上游 API 故障且声称重试
/// 已用尽；两句都不成立（故障在本地，且车道 maxAttempts 恒为 1）。
///
/// 这里同时钉住安全前提：只有文案变，`category` 仍是 `unknown`，所以换线闸门、
/// 线路健康分档和无人值守的判定都不受影响。
#[test]
fn lane_process_failures_are_not_reported_as_upstream_api_faults() {
    let context = js_object(vec![
        ("phase", js("before_first_token")),
        ("attempt", JsValue::Number(1.0)),
        ("maxAttempts", JsValue::Number(1.0)),
    ]);
    let deps = NormalizeDeps {
        source: "claude_result".into(),
        provider: "claude".into(),
        upstream: JsValue::Null,
        failure: JsValue::Null,
        rejection: JsValue::Null,
        now: 0.0,
        known: false,
    };
    // 真机 2.1.346 抓到的两种启动失败，文字里没有任何兜底正则的关键词。
    for message in [
        "Claude Code process exited\nThe current directory no longer exists (it was deleted or moved). Start Claude Code from an existing directory.",
        "Claude Code process exited\nInvalid proxy URL in HTTPS_PROXY: [REDACTED] cannot be parsed as a URL.",
    ] {
        let raw = js_object(vec![("message", js(message))]);
        let decision = decide(&raw, &context, &deps, &no_date, &mut || 0.0);
        let error = get(&decision, "error").unwrap();
        // 安全前提：归类没变，下游读的就是这个字段。
        assert_eq!(get(&error, "category"), Some(js("unknown")), "{message}");
        let notice = retry_notice(&decision).to_string_lossy();
        assert!(
            notice.starts_with("CLI 未返回本轮结果（进程退出或握手失败），未自动重试。"),
            "{notice}"
        );
        assert!(!notice.contains("上游 API"), "{notice}");
        assert!(!notice.contains("重试次数已用尽"), "{notice}");
        // 根因仍要带出来，排障信息不能被吞掉。
        assert!(notice.contains("根因："), "{notice}");
    }

    // 握手失败（进程还活着但不应答）同样适用。
    let raw = js_object(vec![(
        "message",
        js("Claude Code did not answer initialize"),
    )]);
    let decision = decide(&raw, &context, &deps, &no_date, &mut || 0.0);
    let notice = retry_notice(&decision).to_string_lossy();
    assert!(notice.starts_with("CLI 未返回本轮结果"), "{notice}");

    // 真正的上游故障不受影响：仍按原文案播报。
    let upstream = js_object(vec![(
        "message",
        js("API Error: Connection refused - a firewall or proxy may be blocking it (ECONNREFUSED)"),
    )]);
    let decision = decide(&upstream, &context, &deps, &no_date, &mut || 0.0);
    let error = get(&decision, "error").unwrap();
    assert_eq!(get(&error, "category"), Some(js("network")));
    let notice = retry_notice(&decision).to_string_lossy();
    assert!(notice.contains("上游 API"), "{notice}");
    assert!(!notice.contains("CLI 未返回本轮结果"), "{notice}");

    // 已能归类的启动失败（文字命中兜底正则）保持原有的配置错误文案。
    let known = js_object(vec![(
        "message",
        js("Claude Code process exited\nNo conversation found with session ID: abc"),
    )]);
    let decision = decide(&known, &context, &deps, &no_date, &mut || 0.0);
    let error = get(&decision, "error").unwrap();
    assert_eq!(get(&error, "category"), Some(js("adapter_configuration")));
    let notice = retry_notice(&decision).to_string_lossy();
    assert!(
        notice.starts_with("CLI 或适配器配置错误，未自动重试。"),
        "{notice}"
    );
}

#[test]
fn clean_stderr_tail_strips_ansi_and_codex_skill_load_noise() {
    let noisy = "\x1b[2m2026-12-29T05:05:35.080722Z\x1b[0m \x1b[31mERROR\x1b[0m \x1b[2mcodex_core::session::session\x1b[0m\x1b[2m:\x1b[0m failed to load skill [/tmp/SKILL.md]: missing field `description`";
    assert!(is_known_harmless_stderr_line(&js(noisy)));
    assert_eq!(clean_stderr_tail(noisy), "");

    let mixed = format!("{noisy}\n\x1b[31mreal fatal stderr\x1b[0m\n");
    assert_eq!(clean_stderr_tail(&mixed), "real fatal stderr");
}

#[test]
fn chinese_quota_reset_notice_enters_wait_reset_without_date_parser() {
    let msg = "Gemini Web2API 5 小时额度已用尽（100%，约 2 小时 17 分钟后重置；周额度已用 33.4%）";
    let no_date = |_: &JsString| f64::NAN;
    let parsed = reset_after_from_text(&Some(js(msg)), 1_000_000.0, &no_date);
    assert_eq!(parsed, Some(137.0 * 60_000.0));

    let raw = js_object(vec![("message", js(msg))]);
    let context = js_object(vec![
        ("source", js("codex_event")),
        ("provider", js("codex")),
        ("attempt", JsValue::Number(1.0)),
        ("maxAttempts", JsValue::Number(1.0)),
    ]);
    let deps = NormalizeDeps {
        source: JsString::from_rust_str("codex_event"),
        provider: JsString::from_rust_str("codex"),
        upstream: JsValue::Null,
        failure: JsValue::Null,
        rejection: JsValue::Null,
        now: 1_000_000.0,
        known: false,
    };
    let decision = decide(&raw, &context, &deps, &no_date, &mut || 0.0);
    let error = get(&decision, "error").unwrap();
    assert_eq!(get(&error, "category"), Some(js("billing_quota")));
    assert_eq!(get(&decision, "action"), Some(js("wait_reset")));
    assert_eq!(get(&decision, "reason"), Some(js("quota_reset_required")));
    assert_eq!(
        get(&decision, "delayMs"),
        Some(JsValue::Number(137.0 * 60_000.0))
    );
    let notice = retry_notice(&decision).to_string_lossy();
    assert!(notice.contains("额度或限流窗口尚未恢复"), "{notice}");
    assert!(
        notice.contains("Gemini Web2API 5 小时额度已用尽"),
        "{notice}"
    );
    assert!(!notice.contains("自动重试次数已用尽"), "{notice}");
}

#[test]
fn proxy_unavailable_classifies_as_network_with_clear_cooldown_notice() {
    let msg = "Gemini Web2API 出口代理处于熔断冷却中（proxy_unavailable），请稍候等待自动恢复或在 Web2API 插件面板检查代理池";
    let no_date = |_: &JsString| f64::NAN;
    let raw = js_object(vec![("message", js(msg))]);
    let context = js_object(vec![
        ("source", js("codex_event")),
        ("provider", js("codex")),
        ("attempt", JsValue::Number(1.0)),
        ("maxAttempts", JsValue::Number(1.0)),
    ]);
    let deps = NormalizeDeps {
        source: JsString::from_rust_str("codex_event"),
        provider: JsString::from_rust_str("codex"),
        upstream: JsValue::Null,
        failure: JsValue::Null,
        rejection: JsValue::Null,
        now: 1_000_000.0,
        known: false,
    };
    let decision = decide(&raw, &context, &deps, &no_date, &mut || 0.0);
    let error = get(&decision, "error").unwrap();
    assert_eq!(get(&error, "category"), Some(js("network")));
    let notice = retry_notice(&decision).to_string_lossy();
    assert!(
        notice.starts_with("代理出口暂不可用（已进入熔断冷却），未继续重试。"),
        "{notice}"
    );
    assert!(!notice.contains("自动重试次数已用尽"), "{notice}");
}
