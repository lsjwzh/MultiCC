//! What the candidate table knows about a line beyond its models: how it is
//! charged, the money or windows a reading reports, and how old that reading
//! is. Kept apart from `tests.rs`, which is at the source line budget.
use super::tests::{base_req, mk_candidate};
use super::*;

// ── What the candidate table knows about a line: billing, money, how old the reading is ──

const READ_NOW: f64 = 1_700_000_000_000.0;

/// A DeepSeek-style balance entry: `available` is a flag and `total` is the money.
fn balance_entry(amount: f64, age_ms: f64) -> Value {
    json!({
        "fetchedAt": READ_NOW - age_ms,
        "status": "ok",
        "summary": { "kind": "balance", "provider": "deepseek", "available": true,
            "total": amount, "currency": "CNY" }
    })
}

fn table_of(candidates: Vec<SmartCandidateInput>) -> String {
    let specs =
        build_aux_candidate_specs(&candidates, &LinePolicy::open(), READ_NOW, 300_000.0, true);
    let (_, user) = build_aux_eval_prompt(&TaskEvalInput {
        text: "你好".to_string(),
        candidate_catalog: specs,
        ..Default::default()
    });
    user
}

#[test]
fn a_balance_reading_is_money_left_not_an_unknown_quota() {
    let mut deepseek = mk_candidate(0, "claude", "d7a3b5ec", "deepseek-flash", None, None);
    deepseek.is_official = false;
    deepseek.provider_name = "DeepSeek Flash".to_string();
    deepseek.limit_entry = Some(balance_entry(12.21, 60_000.0));
    let specs = build_aux_candidate_specs(
        &[deepseek.clone()],
        &LinePolicy::open(),
        READ_NOW,
        300_000.0,
        true,
    );
    let spec = &specs[0];
    assert_eq!(spec.billing, Billing::PayAsYouGo);
    assert_eq!(
        spec.balance.as_ref().map(|b| b.display()),
        Some("¥12.21".to_string())
    );
    // Money has no cap to take a percentage of.
    assert_eq!(spec.remaining_percent, None);
    assert!(!spec.quota_stale);
    assert_eq!(quota_label(spec), "余额¥12.21");
    assert!(table_of(vec![deepseek]).contains("计费=按量 余额¥12.21 models=["));

    // The same reading an hour later is still money, and says how old it is.
    let mut old = mk_candidate(0, "claude", "d7a3b5ec", "deepseek-flash", None, None);
    old.limit_entry = Some(balance_entry(12.21, 3_600_000.0));
    assert!(table_of(vec![old]).contains("余额¥12.21（1小时前读数）"));

    // A numeric `available` under a `total` cap still reads as a percentage.
    let mut relay = mk_candidate(0, "claude", "abf05fb5", "claude-sonnet-5-5", None, None);
    relay.limit_entry = Some(json!({
        "fetchedAt": READ_NOW - 60_000.0, "status": "ok",
        "summary": { "kind": "balance", "provider": "relay-token", "available": 5.0,
            "total": 20.0, "currency": "USD" }
    }));
    let specs = build_aux_candidate_specs(&[relay], &LinePolicy::open(), READ_NOW, 300_000.0, true);
    assert_eq!(specs[0].remaining_percent, Some(25.0));
    assert_eq!(quota_label(&specs[0]), "余额$5.00");
}

#[test]
fn an_old_reading_is_an_upper_bound_and_a_running_total_retires() {
    // Kimi-style entry from six weeks ago: a lifetime total with no reset, and
    // two windows that have reset since. None of them is a reading any more.
    let mut kimi = mk_candidate(0, "codex", "915e13d0", "kimi-for-coding", None, None);
    kimi.is_official = false;
    kimi.limit_entry = Some(json!({
        "fetchedAt": READ_NOW - 42.0 * 24.0 * 3_600_000.0,
        "status": "ok",
        "summary": { "kind": "kimi", "status": "ok", "windows": [
            { "window": "1m", "label": "总使用量", "usedPercent": 18.16, "resetMs": null },
            { "window": "5h", "label": "5 小时用量", "usedPercent": 33.24, "resetMs": READ_NOW - 1000.0 },
            { "window": "1wk", "label": "7 天用量", "usedPercent": 90.78, "resetMs": READ_NOW - 1000.0 }
        ] }
    }));
    let health = line_quota_health(&kimi, READ_NOW, 300_000.0);
    assert!(health.usable);
    assert!(health.stale);
    assert!(!health.measured, "a running total is not quota left");
    assert!(table_of(vec![kimi]).contains("余量未知"));

    // A running total does count while its reading is fresh.
    let mut fresh = mk_candidate(0, "codex", "915e13d0", "kimi-for-coding", None, None);
    fresh.limit_entry = Some(json!({
        "fetchedAt": READ_NOW - 60_000.0, "status": "ok",
        "summary": { "kind": "kimi", "status": "ok", "windows": [
            { "window": "1m", "label": "总使用量", "usedPercent": 18.16, "resetMs": null }
        ] }
    }));
    let left = line_quota_health(&fresh, READ_NOW, 300_000.0)
        .effective_remaining_pct
        .map(|left| (left * 100.0).round());
    assert_eq!(left, Some(8184.0));

    // Ten hours old with a window still running: an upper bound, every window spelled out.
    let glm_windows = json!({
        "kind": "window", "provider": "glm", "status": "allowed", "windows": [
            { "window": "5h", "label": "5h", "usedPercent": 46.0, "resetMs": READ_NOW + 2.0 * 3_600_000.0 },
            { "window": "1wk", "label": "1wk", "usedPercent": 69.0, "resetMs": READ_NOW + 3.0 * 86_400_000.0 }
        ] });
    let mut glm = mk_candidate(0, "claude", "2e7e5d6b", "glm-5.4", None, None);
    glm.is_official = false;
    glm.limit_entry = Some(
        json!({ "fetchedAt": READ_NOW - 10.0 * 3_600_000.0, "status": "ok", "summary": glm_windows }),
    );
    let specs = build_aux_candidate_specs(
        &[glm.clone()],
        &LinePolicy::open(),
        READ_NOW,
        300_000.0,
        true,
    );
    let spec = &specs[0];
    assert!(spec.quota_stale);
    assert_eq!(spec.billing, Billing::Subscription);
    assert_eq!(spec.remaining_percent, Some(31.0));
    let labels: Vec<&str> = spec
        .quota_windows
        .iter()
        .map(|w| w.label.as_str())
        .collect();
    assert_eq!(labels, ["5h", "周"]);
    assert_eq!(
        quota_label(spec),
        "余量≤31%（5h ≤54%/周 ≤31%，10小时前读数）"
    );

    let mut fresh_glm = glm.clone();
    fresh_glm.limit_entry =
        Some(json!({ "fetchedAt": READ_NOW - 60_000.0, "status": "ok", "summary": glm_windows }));
    let specs =
        build_aux_candidate_specs(&[fresh_glm], &LinePolicy::open(), READ_NOW, 300_000.0, true);
    assert_eq!(quota_label(&specs[0]), "余量31%（5h 54%/周 31%）");
}

#[test]
fn agy_models_carry_their_own_bucket_quota_in_the_table() {
    let mut agy = mk_candidate(0, "agy", "agy-native:agy", "gemini-4-neon-high", None, None);
    agy.auto_model = true;
    agy.model = None;
    agy.provider_name = "Antigravity · demo".to_string();
    agy.model_options = vec![
        "claude-sonnet-5-5-high".to_string(),
        "gemini-4-neon-high".to_string(),
        "gemini-4-carbon-low".to_string(),
    ];
    agy.limit_entry = Some(json!({
        "fetchedAt": READ_NOW - 5_000.0, "status": "ok",
        "summary": { "groups": [
            { "name": "Gemini Models", "buckets": [
                { "window": "weekly", "remaining_fraction": 0.59, "resetMs": READ_NOW + 2.0 * 86_400_000.0 },
                { "window": "5h", "remaining_fraction": 1.0, "resetMs": READ_NOW + 3_600_000.0 }
            ] },
            { "name": "Claude and GPT models", "buckets": [
                { "window": "weekly", "remaining_fraction": 1.0 },
                { "window": "5h", "remaining_fraction": 1.0 }
            ] }
        ] }
    }));
    let specs = build_aux_candidate_specs(
        &[agy.clone()],
        &LinePolicy::open(),
        READ_NOW,
        300_000.0,
        true,
    );
    let spec = &specs[0];
    assert_eq!(spec.billing, Billing::Subscription);
    assert_eq!(
        spec.remaining_percent, None,
        "the line as a whole has no single quota"
    );
    let remaining = |model: &str| {
        spec.models
            .iter()
            .find(|m| m.model == model)
            .unwrap_or_else(|| panic!("{model} offered"))
            .remaining_percent
    };
    assert_eq!(remaining("gemini-4-neon-high"), Some(59.0));
    assert_eq!(remaining("gemini-4-carbon-low"), Some(59.0));
    assert_eq!(remaining("claude-sonnet-5-5-high"), Some(100.0));
    let table = table_of(vec![agy.clone()]);
    assert!(
        table.contains("计费=套餐 models=[claude-sonnet-5-5-high(分"),
        "{table}"
    );
    assert!(table.contains("gemini-4-neon-high(分"), "{table}");
    assert!(table.contains(",余59%)"), "{table}");
    assert!(table.contains(",余100%)"), "{table}");
    assert!(!table.contains("余量未知"), "{table}");

    // A Gemini bucket that is used up takes only the Gemini models off the table.
    let mut exhausted = agy.clone();
    exhausted.limit_entry = Some(json!({
        "fetchedAt": READ_NOW - 5_000.0, "status": "ok",
        "summary": { "groups": [
            { "name": "Gemini Models", "buckets": [
                { "window": "weekly", "remaining_fraction": 0.0, "resetMs": READ_NOW + 2.0 * 86_400_000.0 }
            ] },
            { "name": "Claude and GPT models", "buckets": [{ "window": "weekly", "remaining_fraction": 0.8 }] }
        ] }
    }));
    let specs =
        build_aux_candidate_specs(&[exhausted], &LinePolicy::open(), READ_NOW, 300_000.0, true);
    let offered: Vec<&str> = specs[0].models.iter().map(|m| m.model.as_str()).collect();
    assert_eq!(offered, ["claude-sonnet-5-5-high"]);
    assert_eq!(specs[0].models[0].remaining_percent, Some(80.0));
}

#[test]
fn a_pay_as_you_go_line_with_a_read_balance_still_yields_to_a_plan() {
    let plan = mk_candidate(0, "claude", "plan", "claude-sonnet-5-5", Some(10.0), None);
    let mut plan_unmeasured = plan.clone();
    plan_unmeasured.limit_entry = None;
    let mut payg = mk_candidate(1, "claude", "payg", "deepseek-flash", None, None);
    payg.is_official = false;
    payg.limit_entry = Some(balance_entry(12.21, 60_000.0));
    let payg_utility = |other: SmartCandidateInput| -> (f64, f64) {
        let mut req = base_req("实现一个模块", vec![other, payg.clone()]);
        req.allow_auto_effort = false;
        req.task.external_verdict = Some(ExternalVerdict {
            ok: true,
            source: Some("inherited".to_string()),
            tier: Some(TaskTier::Standard),
            ..Default::default()
        });
        let result = select_best(&req);
        let pick = result
            .chosen
            .iter()
            .chain(result.alternatives.iter())
            .find(|p| p.provider_id == "payg")
            .expect("the pay-as-you-go line is scored");
        (
            pick.utility,
            pick.balance.as_ref().map_or(0.0, |b| b.amount),
        )
    };
    let (beside_plan, money) = payg_utility(plan);
    let (beside_unmeasured, _) = payg_utility(plan_unmeasured);
    assert_eq!(
        money, 12.21,
        "the pick carries the balance it was judged on"
    );
    // Reading the balance must not read as "nothing held against this line":
    // it gives up exactly the subscription bonus beside a healthy plan.
    assert_eq!(beside_unmeasured - beside_plan, 3.5);
}

#[test]
fn the_aux_cache_key_follows_billing_money_and_a_models_own_bucket() {
    let mut payg = mk_candidate(0, "claude", "payg", "deepseek-flash", None, None);
    payg.is_official = false;
    payg.limit_entry = Some(balance_entry(12.21, 60_000.0));
    let base = build_aux_candidate_specs(
        &[payg.clone()],
        &LinePolicy::open(),
        READ_NOW,
        300_000.0,
        true,
    );
    let key = |specs: &Vec<AuxCandidateSpec>| aux_catalog_fingerprint(specs, None, None);

    let mut richer = payg.clone();
    richer.limit_entry = Some(balance_entry(48.0, 60_000.0));
    let refilled =
        build_aux_candidate_specs(&[richer], &LinePolicy::open(), READ_NOW, 300_000.0, true);
    assert_eq!(refilled[0].billing, Billing::PayAsYouGo);
    assert_ne!(key(&base), key(&refilled), "a top-up is a new decision");
    // Small change is not.
    let mut trickle = payg.clone();
    trickle.limit_entry = Some(balance_entry(12.4, 60_000.0));
    let trickled =
        build_aux_candidate_specs(&[trickle], &LinePolicy::open(), READ_NOW, 300_000.0, true);
    assert_eq!(key(&base), key(&trickled));

    let mut unknown = payg.clone();
    unknown.limit_entry = None;
    let unmeasured =
        build_aux_candidate_specs(&[unknown], &LinePolicy::open(), READ_NOW, 300_000.0, true);
    assert_eq!(unmeasured[0].billing, Billing::Unknown);
    assert_ne!(key(&base), key(&unmeasured));

    let mut zen = mk_candidate(1, "opencode", "opencode-native:opencode", "", None, None);
    zen.auto_model = true;
    zen.model = None;
    let mut go = mk_candidate(2, "opencode", "opencode-native:opencode-go", "", None, None);
    go.auto_model = true;
    go.model = None;
    let specs =
        build_aux_candidate_specs(&[zen, go], &LinePolicy::open(), READ_NOW, 300_000.0, true);
    assert_eq!(specs[0].billing, Billing::PayAsYouGo);
    assert_eq!(specs[1].billing, Billing::Subscription);
    assert_ne!(key(&specs[..1].to_vec()), key(&specs[1..].to_vec()));
}

#[test]
fn the_trace_records_billing_next_to_each_candidate() {
    let mut payg = mk_candidate(0, "claude", "payg", "deepseek-flash", None, None);
    payg.is_official = false;
    payg.limit_entry = Some(balance_entry(12.21, 60_000.0));
    let req = base_req("帮我写个函数", vec![payg]);
    let result = select_best(&req);
    let trace = build_routing_trace(&req, &result, None);
    let rows = trace["request"]["candidates"].as_array().unwrap();
    let payg_row = &rows[0];
    assert_eq!(payg_row["billing"], json!("pay_as_you_go"));
    assert_eq!(payg_row["balance"]["amount"], json!(12.21));
    assert_eq!(payg_row["fetchedAt"], json!(READ_NOW - 60_000.0));
    assert_eq!(payg_row["quotaState"], json!("available"));
    assert!(
        result.reason_summary.contains("余额¥12.21"),
        "{}",
        result.reason_summary
    );
}

#[test]
fn a_direct_api_without_a_reading_has_billing_but_no_invented_balance() {
    let upstream = |base: &str| {
        json!({
            "appType": "claude", "name": "DeepSeek",
            "settingsConfig": { "env": { "ANTHROPIC_BASE_URL": base, "ANTHROPIC_MODEL": "deepseek-flash" } }
        })
    };
    let mut candidate = mk_candidate(0, "claude", "api", "deepseek-flash", None, None);
    candidate.is_official = false;
    assert_eq!(
        provider_billing_hint(&upstream("https://relay.example.com")),
        None
    );
    candidate.billing_hint = provider_billing_hint(&upstream("https://api.deepseek.com/anthropic"));
    let health = line_quota_health(&candidate, READ_NOW, 300_000.0);
    assert_eq!(health.billing, Billing::PayAsYouGo);
    assert!(!health.measured && health.balance.is_none() && health.fetched_at_ms.is_none());
    candidate.limit_entry = Some(json!({
        "fetchedAt": READ_NOW, "summary": {"billing": "subscription"}
    }));
    let measured = line_quota_health(&candidate, READ_NOW, 300_000.0);
    assert_eq!(measured.billing, Billing::Subscription);
}

#[test]
fn native_fixed_models_report_the_same_billing_in_the_table_and_trace() {
    let cases = [
        (
            "opencode",
            "opencode-native:opencode",
            "opencode/deepseek-flash",
            Billing::PayAsYouGo,
        ),
        (
            "opencode",
            "opencode-native:opencode-go",
            "opencode-go/deepseek-flash",
            Billing::Subscription,
        ),
        (
            "commandcode",
            "commandcode-native:commandcode",
            "deepseek/deepseek-flash",
            Billing::PayAsYouGo,
        ),
        (
            "commandcode",
            "commandcode-native:commandcode",
            "deepseek/deepseek-v4.1-flash",
            Billing::Subscription,
        ),
        (
            "codebuddy",
            "codebuddy-native:codebuddy",
            "hy4.1-flash-paid",
            Billing::PayAsYouGo,
        ),
    ];
    for (cli, id, model, expected) in cases {
        let candidate = mk_candidate(0, cli, id, model, None, None);
        let req = base_req("写个函数", vec![candidate]);
        let specs = build_aux_candidate_specs(
            &req.candidates,
            &LinePolicy::open(),
            READ_NOW,
            300_000.0,
            true,
        );
        let trace = build_routing_trace(&req, &select_best(&req), None);
        let row = &trace["request"]["candidates"][0];
        assert_eq!(specs[0].billing, expected, "{model}");
        assert_eq!(row["billing"], expected.as_str(), "{model}");
        assert!(row["fetchedAt"].is_null());
    }
}

#[test]
fn a_long_vendor_list_keeps_the_models_that_can_be_scored() {
    let mut line = mk_candidate(
        0,
        "codebuddy",
        "codebuddy-native:codebuddy",
        "glm-5.3",
        None,
        None,
    );
    line.auto_model = true;
    line.model = None;
    line.model_options = (0..40)
        .map(|i| format!("mystery-model-{i}"))
        .chain([
            "glm-5.3-flash".to_string(),
            "deepseek-v4.1-flash".to_string(),
            "glm-5.3".to_string(),
            "glm-5.4".to_string(),
            "qwen4-max".to_string(),
            "minimax-m4".to_string(),
            "kimi-k3.1-pro".to_string(),
            "kimi-k2.7-code".to_string(),
            "grok-4.7".to_string(),
            "gpt-5.4-nano".to_string(),
            "claude-haiku-5-5".to_string(),
            "claude-sonnet-5-5".to_string(),
            "gemini-3.8-flash".to_string(),
            "qwen3.8-max".to_string(),
        ])
        .collect();
    let offered = candidate_models(&line);
    assert_eq!(offered.len(), MAX_EXPANDED_MODELS_PER_PROVIDER);
    assert!(
        offered.iter().all(|m| m.is_some()),
        "the table leaves no nameless slot when it has names"
    );
    // Fourteen known models compete for twelve slots; no unknown takes one.
    assert!(offered.iter().all(|m| intelligence_catalog::resolve_model(
        m.as_deref().unwrap_or("")
    )
    .match_kind
        != "unknown"));

    // With fewer known models than slots, unknowns take only the leftover room.
    line.model_options.truncate(42);
    let offered = candidate_models(&line);
    assert_eq!(offered.len(), MAX_EXPANDED_MODELS_PER_PROVIDER);
    let known = offered
        .iter()
        .filter(|m| {
            intelligence_catalog::resolve_model(m.as_deref().unwrap_or("")).match_kind != "unknown"
        })
        .count();
    assert_eq!(known, 2);
    // The known ones lead; ten unknowns follow in the vendor's own order.
    assert_eq!(offered[0].as_deref(), Some("glm-5.3-flash"));
    assert_eq!(offered[1].as_deref(), Some("deepseek-v4.1-flash"));
    assert_eq!(offered[2].as_deref(), Some("mystery-model-0"));
    assert_eq!(offered[11].as_deref(), Some("mystery-model-9"));
}

#[test]
fn a_reading_from_a_few_minutes_ago_is_not_called_old() {
    let now = READ_NOW;
    let entry = |age_ms: f64| {
        Some(json!({
            "fetchedAt": now - age_ms, "status": "ok",
            "summary": { "kind": "window", "provider": "codex", "status": "allowed", "windows": [
                { "window": "1wk", "label": "1wk", "usedPercent": 78.0, "resetMs": now + 3.0 * 86_400_000.0 }
            ] }
        }))
    };
    for age in [60_000.0, 7.0 * 60_000.0, 29.0 * 60_000.0] {
        let mut line = mk_candidate(0, "codex", "codex-shared", "gpt-6.3-astra", None, None);
        line.limit_entry = entry(age);
        let health = line_quota_health(&line, now, 300_000.0);
        assert!(!health.stale, "{age}ms: {health:?}");
        let specs = build_aux_candidate_specs(&[line], &LinePolicy::open(), now, 300_000.0, true);
        assert_eq!(
            quota_label(&specs[0]),
            "余量22%",
            "{} minutes",
            age / 60_000.0
        );
    }
    let mut line = mk_candidate(0, "codex", "codex-shared", "gpt-6.3-astra", None, None);
    line.limit_entry = entry(31.0 * 60_000.0);
    assert!(line_quota_health(&line, now, 300_000.0).stale);
}

/// agy lists every rung of a model as its own id. A sample of a long list must
/// keep each model's strongest rung: a verdict naming `gemini-4-neon-xhigh`
/// that is offered only `-medium` lands on the weaker rung.
#[test]
fn a_sampled_agy_list_keeps_every_models_strongest_rung() {
    let mut agy = mk_candidate(0, "agy", "agy-native:agy", "gemini-4-neon-high", None, None);
    agy.auto_model = true;
    agy.model = None;
    agy.model_options = [
        "claude-opus-5-5-high",
        "claude-opus-5-5-low",
        "claude-opus-5-5-medium",
        "claude-sonnet-5-5-high",
        "claude-sonnet-5-5-low",
        "claude-sonnet-5-5-medium",
        "gemini-4-carbon-high",
        "gemini-4-carbon-low",
        "gemini-4-carbon-medium",
        "gemini-4-hydrogen-high",
        "gemini-4-hydrogen-low",
        "gemini-4-hydrogen-medium",
        "gemini-4-hydrogen-xhigh",
        "gemini-4-neon-high",
        "gemini-4-neon-low",
        "gemini-4-neon-medium",
        "gemini-4-neon-xhigh",
        "gemini-pro-orchestrator",
        "gemini-pro-orchestrator-neon",
    ]
    .iter()
    .map(|m| m.to_string())
    .collect();
    let offered = candidate_models(&agy);
    assert_eq!(offered.len(), MAX_EXPANDED_MODELS_PER_PROVIDER);
    let names: Vec<&str> = offered.iter().filter_map(|m| m.as_deref()).collect();
    for strongest in [
        "claude-opus-5-5-high",
        "claude-sonnet-5-5-high",
        "gemini-4-carbon-high",
        "gemini-4-hydrogen-xhigh",
        "gemini-4-neon-xhigh",
        "gemini-pro-orchestrator",
        "gemini-pro-orchestrator-neon",
    ] {
        assert!(
            names.contains(&strongest),
            "{strongest} missing from {names:?}"
        );
    }
    // Every base model keeps a slot of its own.
    let bases: HashSet<String> = names
        .iter()
        .map(|m| intelligence_catalog::normalize_model_id(m))
        .collect();
    assert_eq!(bases.len(), 7);

    // The verdict's rung is honoured end to end.
    let mut req = base_req("重构这个模块", vec![agy]);
    req.home_cli = "agy".to_string();
    req.task.external_verdict = Some(ExternalVerdict {
        ok: true,
        source: Some("aux".to_string()),
        tier: Some(TaskTier::Complex),
        selected_candidate_index: Some(0),
        selected_model: Some("gemini-4-neon-xhigh".to_string()),
        selected_effort: Some("xhigh".to_string()),
        ..Default::default()
    });
    let result = select_best(&req);
    assert!(result.ai_direct_picked);
    assert_eq!(
        result.chosen.unwrap().model.as_deref(),
        Some("gemini-4-neon-xhigh")
    );
}
