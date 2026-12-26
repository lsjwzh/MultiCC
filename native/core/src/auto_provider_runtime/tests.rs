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
