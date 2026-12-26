use super::*;
use crate::js::utf16_len;

fn config(input: Value) -> Value {
    serde_json::from_str(&normalize_config(&input.to_string()).unwrap()).unwrap()
}
fn prompt(input: Value) -> String {
    let out: Value =
        serde_json::from_str(&build_verdict_prompt(&input.to_string()).unwrap()).unwrap();
    out["prompt"].as_str().unwrap().to_string()
}
fn parse(text: &str) -> Value {
    serde_json::from_str(&parse_verdict(text).unwrap()).unwrap()
}
fn decide_json(input: Value) -> Value {
    serde_json::from_str(&decide(&input.to_string()).unwrap()).unwrap()
}

fn active_state(rounds: i64) -> Value {
    json!({
        "status": "active",
        "goal": "ship the feature",
        "criteria": ["tests pass"],
        "maxDurationMinutes": 120,
        "rounds": rounds,
        "startedAt": 100,
        "deadlineAt": 100 + 120 * MS_PER_MINUTE,
        "updatedAt": 100,
        "lastVerdict": null,
        "history": [],
        "stall": { "sameInstruction": 0, "auxFailures": 0 },
    })
}

// ── normalizeConfig ────────────────────────────────────────────────────

#[test]
fn config_defaults_and_caps() {
    let out = config(json!({ "goal": "  do it  " }));
    assert_eq!(out["ok"], json!(true));
    assert_eq!(out["config"]["goal"], json!("do it"));
    assert_eq!(out["config"]["criteria"], json!([]));
    assert_eq!(out["config"]["maxDurationMinutes"], json!(120));
}

#[test]
fn config_requires_goal() {
    assert_eq!(
        config(json!({ "goal": "   " })),
        json!({ "ok": false, "error": "goal_required" })
    );
    assert_eq!(
        config(json!({})),
        json!({ "ok": false, "error": "goal_required" })
    );
}

#[test]
fn config_clamps_duration_and_ignores_legacy_rounds() {
    assert_eq!(
        config(json!({ "goal": "g", "maxDurationMinutes": 0 }))["config"]["maxDurationMinutes"],
        json!(5)
    );
    assert_eq!(
        config(json!({ "goal": "g", "maxDurationMinutes": 5000 }))["config"]["maxDurationMinutes"],
        json!(1440)
    );
    assert_eq!(
        config(json!({ "goal": "g", "maxDurationMinutes": "12" }))["config"]["maxDurationMinutes"],
        json!(12)
    );
    assert_eq!(
        config(json!({ "goal": "g", "maxDurationMinutes": "oops" }))["config"]
            ["maxDurationMinutes"],
        json!(120)
    );
    // The old round budget is accepted but never read or persisted.
    let legacy = config(json!({ "goal": "g", "maxRounds": 7 }));
    assert_eq!(legacy["config"]["maxDurationMinutes"], json!(120));
    assert_eq!(legacy["config"].get("maxRounds"), None);
    let long_goal = "x".repeat(3000);
    let goal = config(json!({ "goal": long_goal }))["config"]["goal"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(utf16_len(&goal), MAX_GOAL_CHARS);
    let criteria: Vec<Value> = (0..20)
        .map(|index| json!(format!("{index}-{}", "y".repeat(400))))
        .collect();
    let out = config(json!({ "goal": "g", "criteria": criteria }));
    let items = out["config"]["criteria"].as_array().unwrap();
    assert_eq!(items.len(), MAX_CRITERIA);
    assert_eq!(utf16_len(items[0].as_str().unwrap()), MAX_CRITERION_CHARS);
}

#[test]
fn config_accepts_a_json_array_of_lone_surrogate_free_strings() {
    let out = config(json!({ "goal": "g", "criteria": ["a", "", "a", null, "b"] }));
    assert_eq!(out["config"]["criteria"], json!(["a", "b"]));
}

// ── wall-clock deadline math ───────────────────────────────────────────

fn clamp_json(input: Value) -> Value {
    serde_json::from_str(&clamp_duration(&input.to_string()).unwrap()).unwrap()
}
fn arm_json(input: Value) -> Value {
    serde_json::from_str(&arm_deadline(&input.to_string()).unwrap()).unwrap()
}
fn expired_json(input: Value) -> Value {
    serde_json::from_str(&deadline_expired(&input.to_string()).unwrap()).unwrap()
}

#[test]
fn duration_defaults_and_clamps() {
    assert_eq!(clamp_json(json!({}))["maxDurationMinutes"], json!(120));
    assert_eq!(
        clamp_json(json!({ "maxDurationMinutes": 4 }))["maxDurationMinutes"],
        json!(5)
    );
    assert_eq!(
        clamp_json(json!({ "maxDurationMinutes": 1441 }))["maxDurationMinutes"],
        json!(1440)
    );
    assert_eq!(
        clamp_json(json!({ "maxDurationMinutes": "30" }))["maxDurationMinutes"],
        json!(30)
    );
    assert_eq!(
        clamp_json(json!({ "maxRounds": 9 }))["maxDurationMinutes"],
        json!(120)
    );
}

#[test]
fn arm_defaults_started_at_to_now_and_computes_deadline() {
    let out = arm_json(json!({ "maxDurationMinutes": 30, "now": 5000 }));
    assert_eq!(out["startedAt"], json!(5000));
    assert_eq!(out["deadlineAt"], json!(5000 + 30 * MS_PER_MINUTE));
    assert_eq!(out["clamped"], json!(false));
    // An update reuses the original startedAt.
    let updated = arm_json(json!({ "startedAt": 1000, "maxDurationMinutes": 30, "now": 5000 }));
    assert_eq!(updated["startedAt"], json!(1000));
    assert_eq!(updated["deadlineAt"], json!(1000 + 30 * MS_PER_MINUTE));
}

#[test]
fn arm_clamps_a_past_deadline_to_one_minute_from_now() {
    let out = arm_json(json!({ "startedAt": 1000, "maxDurationMinutes": 5, "now": 10_000_000 }));
    assert_eq!(out["startedAt"], json!(1000));
    assert_eq!(out["deadlineAt"], json!(10_000_000 + EXPIRY_CLAMP_MS));
    assert_eq!(out["clamped"], json!(true));
}

#[test]
fn expired_only_when_a_real_deadline_has_passed() {
    assert_eq!(
        expired_json(json!({ "deadlineAt": 1000, "now": 999 }))["expired"],
        json!(false)
    );
    assert_eq!(
        expired_json(json!({ "deadlineAt": 1000, "now": 1000 }))["expired"],
        json!(true)
    );
    assert_eq!(
        expired_json(json!({ "deadlineAt": 1000, "now": 5000 }))["expired"],
        json!(true)
    );
    assert_eq!(
        expired_json(json!({ "now": 5000 }))["expired"],
        json!(false)
    );
    assert_eq!(
        expired_json(json!({ "deadlineAt": null, "now": 5000 }))["expired"],
        json!(false)
    );
    assert_eq!(
        expired_json(json!({ "deadlineAt": 0, "now": 5000 }))["expired"],
        json!(false)
    );
}

// ── buildVerdictPrompt ─────────────────────────────────────────────────

#[test]
fn prompt_encodes_goal_criteria_and_human_only_rules() {
    let text = prompt(json!({
        "goal": "add dark mode to settings",
        "criteria": ["toggle persists", "tests pass"],
        "lastOutput": "done, added the toggle",
        "recent": [
            {"role": "user", "content": "please add dark mode"},
            {"role": "assistant", "content": "added the toggle"},
            {"role": "system", "content": "ignored"},
        ],
        "history": [{"verdict": "continue", "reason": "toggle missing"}],
        "pendingQuestion": {
            "requestId": "usrq-1",
            "question": "Light or dark default?",
            "options": ["light", "dark"],
        },
        "rounds": 2,
    }));
    assert!(text.contains("add dark mode to settings"));
    assert!(text.contains("toggle persists"));
    assert!(text.contains("AUTO FOLLOW-UPS SENT SO FAR: 2"));
    assert!(!text.contains("at most"));
    assert!(text.contains("no round limit"));
    assert!(text.contains("done, added the toggle"));
    assert!(text.contains("continue — toggle missing"));
    assert!(!text.contains("system: ignored"));
    for word in [
        "credentials",
        "CAPTCHA",
        "two-factor",
        "payment",
        "physical-world",
        "irreversible",
        "facts only the user knows",
        "demonstrably cannot overcome",
    ] {
        assert!(text.contains(word), "prompt must name {word}");
    }
    assert!(text.contains("answer this question yourself"));
    assert!(text.contains("\"answer\""));
    assert!(text.contains("pick the option"));
}

#[test]
fn prompt_truncates_last_output() {
    let text = prompt(json!({ "goal": "g", "lastOutput": "z".repeat(20000) }));
    assert!(text.len() < 20000);
    assert!(text.contains(&"z".repeat(100)));
}

// ── parseVerdict ───────────────────────────────────────────────────────

#[test]
fn parses_plain_and_fenced_json() {
    let plain = parse(
        r#"{"verdict":"achieved","reason":"tests pass","nextInstruction":"","humanReason":""}"#,
    );
    assert_eq!(plain["ok"], json!(true));
    assert_eq!(plain["verdict"]["verdict"], json!("achieved"));
    assert_eq!(plain["verdict"]["reason"], json!("tests pass"));
    let fenced = parse(
        "Sure, here is my answer:\n```json\n{\"verdict\":\"continue\",\"reason\":\"wip\",\"nextInstruction\":\"run the tests\"}\n```\nDone.",
    );
    assert_eq!(fenced["ok"], json!(true));
    assert_eq!(fenced["verdict"]["verdict"], json!("continue"));
    assert_eq!(fenced["verdict"]["nextInstruction"], json!("run the tests"));
}

#[test]
fn rejects_unknown_verdict_and_empty_instruction() {
    assert_eq!(
        parse(r#"{"verdict":"maybe","reason":"x"}"#)["ok"],
        json!(false)
    );
    assert_eq!(
        parse(r#"{"verdict":"continue","nextInstruction":"  "}"#)["ok"],
        json!(false)
    );
    assert_eq!(parse("not json at all")["ok"], json!(false));
    assert_eq!(parse("")["ok"], json!(false));
    assert_eq!(parse("{")["ok"], json!(false));
}

#[test]
fn parse_never_throws_and_caps_strings() {
    let out = parse(&format!(
        "{{\"verdict\":\"needs_human\",\"humanReason\":\"{}\"}}",
        "h".repeat(5000)
    ));
    assert_eq!(out["ok"], json!(true));
    assert_eq!(
        utf16_len(out["verdict"]["humanReason"].as_str().unwrap()),
        MAX_HUMAN_REASON_CHARS
    );
}

// ── decide ─────────────────────────────────────────────────────────────

#[test]
fn achieved_updates_state_and_history() {
    let out = decide_json(json!({
        "state": active_state(2),
        "verdict": {"ok": true, "verdict": {"verdict": "achieved", "reason": "all green"}},
        "now": 200,
    }));
    assert_eq!(out["action"], json!("achieved"));
    assert_eq!(out["nextState"]["status"], json!("achieved"));
    assert_eq!(out["nextState"]["rounds"], json!(2));
    assert_eq!(out["nextState"]["updatedAt"], json!(200));
    assert_eq!(
        out["nextState"]["lastVerdict"]["verdict"],
        json!("achieved")
    );
    assert_eq!(out["nextState"]["lastVerdict"]["at"], json!(200));
    assert_eq!(out["nextState"]["history"].as_array().unwrap().len(), 1);
    assert!(out["message"].as_str().unwrap().contains("all green"));
}

#[test]
fn continue_injects_and_counts_a_round() {
    let out = decide_json(json!({
        "state": active_state(2),
        "verdict": {"ok": true, "verdict": {"verdict": "continue", "reason": "wip", "nextInstruction": "run the tests"}},
        "now": 200,
    }));
    assert_eq!(out["action"], json!("inject"));
    assert_eq!(out["nextState"]["status"], json!("active"));
    assert_eq!(out["nextState"]["rounds"], json!(3));
    assert_eq!(out["nextState"]["stall"]["sameInstruction"], json!(1));
    assert_eq!(out["nextState"]["stall"]["auxFailures"], json!(0));
    assert_eq!(out["nextState"]["stall"]["consecutiveFaults"], json!(0));
    assert_eq!(
        out["message"],
        json!(format!("{UNATTENDED_TAG} run the tests"))
    );
}

#[test]
fn no_round_cap_keeps_injecting_after_thirty_rounds() {
    let out = decide_json(json!({
        "state": active_state(500),
        "verdict": {"ok": true, "verdict": {"verdict": "continue", "nextInstruction": "one more"}},
        "now": 200,
    }));
    assert_eq!(out["action"], json!("inject"));
    assert_eq!(out["nextState"]["status"], json!("active"));
    assert_eq!(out["nextState"]["rounds"], json!(501));
    assert!(out["message"].as_str().unwrap().contains("one more"));
}

#[test]
fn stall_after_three_identical_normalized_instructions() {
    let mut state = active_state(1);
    state["lastVerdict"] = json!({
        "verdict": "continue",
        "reason": "wip",
        "nextInstruction": "Run   the TESTS",
        "humanReason": "",
        "at": 100,
    });
    state["stall"] = json!({ "sameInstruction": 2, "auxFailures": 0 });
    let out = decide_json(json!({
        "state": state,
        "verdict": {"ok": true, "verdict": {"verdict": "continue", "nextInstruction": " run the tests "}},
        "now": 200,
    }));
    assert_eq!(out["action"], json!("stalled"));
    assert_eq!(out["nextState"]["status"], json!("needs_human"));
    assert_eq!(out["nextState"]["stall"]["sameInstruction"], json!(3));
    assert_eq!(out["nextState"]["rounds"], json!(1));
    assert!(out["message"].as_str().unwrap().contains("同一条指令"));
}

#[test]
fn a_different_instruction_resets_the_stall_counter() {
    let mut state = active_state(1);
    state["lastVerdict"] = json!({
        "verdict": "continue", "nextInstruction": "run the tests", "at": 100,
    });
    state["stall"] = json!({ "sameInstruction": 2, "auxFailures": 0 });
    let out = decide_json(json!({
        "state": state,
        "verdict": {"ok": true, "verdict": {"verdict": "continue", "nextInstruction": "fix the lint error"}},
        "now": 200,
    }));
    assert_eq!(out["action"], json!("inject"));
    assert_eq!(out["nextState"]["stall"]["sameInstruction"], json!(1));
}

#[test]
fn needs_human_carries_the_reason() {
    let out = decide_json(json!({
        "state": active_state(1),
        "verdict": {"ok": true, "verdict": {"verdict": "needs_human", "humanReason": "need the API key"}},
        "now": 200,
    }));
    assert_eq!(out["action"], json!("needs_human"));
    assert_eq!(out["nextState"]["status"], json!("needs_human"));
    assert!(out["message"]
        .as_str()
        .unwrap()
        .contains("need the API key"));
}

#[test]
fn one_aux_failure_keeps_active_and_two_error() {
    let first = decide_json(json!({
        "state": active_state(1),
        "parseError": "unparseable_verdict",
        "now": 200,
    }));
    assert_eq!(first["action"], json!("none"));
    assert_eq!(first["nextState"]["status"], json!("active"));
    assert_eq!(first["nextState"]["stall"]["auxFailures"], json!(1));
    let second = decide_json(json!({
        "state": first["nextState"].clone(),
        "parseError": "aux failed",
        "now": 300,
    }));
    assert_eq!(second["action"], json!("error"));
    assert_eq!(second["nextState"]["status"], json!("error"));
    assert_eq!(second["nextState"]["stall"]["auxFailures"], json!(2));
    assert!(second["message"].as_str().unwrap().contains("连续 2 次"));
}

#[test]
fn a_valid_verdict_resets_aux_failures() {
    let mut state = active_state(1);
    state["stall"] = json!({ "sameInstruction": 0, "auxFailures": 1 });
    let out = decide_json(json!({
        "state": state,
        "verdict": {"ok": true, "verdict": {"verdict": "continue", "nextInstruction": "go on"}},
        "now": 200,
    }));
    assert_eq!(out["nextState"]["stall"]["auxFailures"], json!(0));
}

#[test]
fn history_is_capped_at_ten() {
    let history: Vec<Value> = (0..10)
        .map(|index| json!({"at": index, "verdict": "continue", "reason": format!("r{index}")}))
        .collect();
    let mut state = active_state(1);
    state["history"] = Value::Array(history);
    let out = decide_json(json!({
        "state": state,
        "verdict": {"ok": true, "verdict": {"verdict": "achieved", "reason": "done"}},
        "now": 200,
    }));
    let items = out["nextState"]["history"].as_array().unwrap();
    assert_eq!(items.len(), 10);
    assert_eq!(items[0]["reason"], json!("r1"));
    assert_eq!(items[9]["verdict"], json!("achieved"));
}

#[test]
fn pending_question_answer_is_returned_for_delivery() {
    let out = decide_json(json!({
        "state": active_state(0),
        "verdict": {"ok": true, "verdict": {
            "verdict": "continue",
            "nextInstruction": "apply the choice",
            "answer": "dark",
        }},
        "evaluation": {"pendingQuestion": {"requestId": "usrq-9", "question": "which?"}},
        "now": 200,
    }));
    assert_eq!(out["action"], json!("inject"));
    assert_eq!(out["answer"], json!("dark"));
    assert_eq!(out["pendingQuestionId"], json!("usrq-9"));
}

#[test]
fn non_active_state_is_a_no_op() {
    for status in ["achieved", "needs_human", "exhausted", "stopped", "error"] {
        let mut state = active_state(1);
        state["status"] = json!(status);
        let out = decide_json(json!({
            "state": state,
            "verdict": {"ok": true, "verdict": {"verdict": "continue", "nextInstruction": "x"}},
            "now": 200,
        }));
        assert_eq!(out["action"], json!("none"));
        assert_eq!(out["nextState"]["status"], json!(status));
    }
}

#[test]
fn state_key_order_is_canonical() {
    let out = decide_json(json!({
        "state": active_state(0),
        "verdict": {"ok": true, "verdict": {"verdict": "continue", "nextInstruction": "go"}},
        "now": 200,
    }));
    let keys: Vec<&str> = out["nextState"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        [
            "status",
            "goal",
            "criteria",
            "maxDurationMinutes",
            "rounds",
            "startedAt",
            "deadlineAt",
            "updatedAt",
            "lastVerdict",
            "history",
            "stall",
            "retryAt",
            "retryCategory",
            "evaluating",
            "pausedBy",
        ]
    );
    assert_eq!(out["nextState"]["evaluating"], json!(false));
    assert_eq!(out["nextState"]["pausedBy"], Value::Null);
}

#[test]
fn decide_tolerates_a_minimal_state() {
    let out = decide_json(json!({
        "state": {"status": "active"},
        "verdict": {"ok": true, "verdict": {"verdict": "continue", "nextInstruction": "go"}},
        "now": 1,
    }));
    assert_eq!(out["action"], json!("inject"));
    assert_eq!(out["nextState"]["maxDurationMinutes"], json!(120));
    assert_eq!(out["nextState"]["startedAt"], json!(1));
    assert_eq!(
        out["nextState"]["deadlineAt"],
        json!(1 + 120 * MS_PER_MINUTE)
    );
}

// ── v2: optimistic tag stripping ───────────────────────────────────────

#[test]
fn an_aux_emitted_tag_is_stripped_before_injection() {
    let out = decide_json(json!({
        "state": active_state(0),
        "verdict": {"ok": true, "verdict": {
            "verdict": "continue",
            "nextInstruction": format!("{UNATTENDED_TAG} {UNATTENDED_TAG} run the tests"),
        }},
        "now": 200,
    }));
    assert_eq!(out["action"], json!("inject"));
    assert_eq!(
        out["message"],
        json!(format!("{UNATTENDED_TAG} run the tests"))
    );
}

#[test]
fn a_valid_verdict_resets_consecutive_faults() {
    let mut state = active_state(1);
    state["stall"] = json!({ "sameInstruction": 0, "auxFailures": 0, "consecutiveFaults": 2 });
    let out = decide_json(json!({
        "state": state,
        "verdict": {"ok": true, "verdict": {"verdict": "continue", "nextInstruction": "go on"}},
        "now": 200,
    }));
    assert_eq!(out["nextState"]["stall"]["consecutiveFaults"], json!(0));
}

// ── v2: immediate fault continuation ───────────────────────────────────

fn fault_json(input: Value) -> Value {
    serde_json::from_str(&decide_fault(&input.to_string()).unwrap()).unwrap()
}

#[test]
fn fault_continue_counts_a_round_and_only_asks_to_verify() {
    let out = fault_json(json!({ "state": active_state(2), "now": 200 }));
    assert_eq!(out["action"], json!("fault_continue"));
    assert_eq!(out["nextState"]["status"], json!("active"));
    assert_eq!(out["nextState"]["rounds"], json!(3));
    assert_eq!(out["nextState"]["stall"]["consecutiveFaults"], json!(1));
    assert_eq!(out["nextState"]["evaluating"], json!(false));
    let message = out["message"].as_str().unwrap();
    assert!(message.starts_with(UNATTENDED_TAG));
    assert!(message.contains("verify the current state"));
    assert!(message.contains("Never redo writes"));
}

#[test]
fn recoverable_faults_back_off_and_never_give_up() {
    // Streak after increment → delay. Fault recovery is bounded only by the
    // wall-clock deadline (active_state's is 120 minutes out).
    for (streak, delay) in [
        (0u32, 0i64),
        (1, 60_000),
        (2, 120_000),
        (3, 300_000),
        (4, 600_000),
        (5, 900_000),
        (9, 900_000),
    ] {
        let mut state = active_state(1);
        state["stall"] = json!({
            "sameInstruction": 0, "auxFailures": 0, "consecutiveFaults": streak,
        });
        let out = fault_json(json!({ "state": state, "now": 1000 }));
        let faults = streak + 1;
        assert_eq!(out["faults"], json!(faults), "streak {streak}");
        assert_eq!(
            out["nextState"]["status"],
            json!("active"),
            "streak {streak}"
        );
        assert_eq!(
            out["nextState"]["stall"]["consecutiveFaults"],
            json!(faults),
            "streak {streak}"
        );
        if delay == 0 {
            assert_eq!(out["action"], json!("fault_continue"));
            assert!(out["message"].as_str().unwrap().starts_with(UNATTENDED_TAG));
            assert_eq!(out["nextState"]["retryAt"], Value::Null);
            assert_eq!(out["nextState"]["retryCategory"], Value::Null);
        } else {
            assert_eq!(out["action"], json!("fault_wait"), "streak {streak}");
            assert_eq!(out["message"], json!(""), "streak {streak}");
            assert_eq!(out["retryAt"], json!(1000 + delay), "streak {streak}");
            assert_eq!(out["nextState"]["retryAt"], json!(1000 + delay));
            assert_eq!(out["nextState"]["retryCategory"], json!("fault"));
            assert_eq!(out["nextState"]["rounds"], json!(2));
        }
    }
}

#[test]
fn capacity_faults_are_labelled_for_the_ui() {
    let mut state = active_state(1);
    state["stall"] = json!({
        "sameInstruction": 0, "auxFailures": 0, "consecutiveFaults": 1,
    });
    let out = fault_json(json!({
        "state": state, "now": 1000, "faultCategory": "rate_limit",
    }));
    assert_eq!(out["action"], json!("fault_wait"));
    assert_eq!(out["nextState"]["retryCategory"], json!("capacity"));
    assert_eq!(out["nextState"]["retryAt"], json!(61_000));

    let mut state = active_state(1);
    state["stall"] = json!({
        "sameInstruction": 0, "auxFailures": 0, "consecutiveFaults": 1,
    });
    let out = fault_json(json!({
        "state": state, "now": 1000, "faultCategory": "preparation_failed",
    }));
    assert_eq!(out["action"], json!("fault_wait"));
    assert_eq!(out["nextState"]["retryCategory"], json!("capacity"));
}

#[test]
fn retry_not_before_pushes_the_next_attempt_out() {
    // A known provider unblock time is honoured even when the backoff is 0.
    let out = fault_json(json!({
        "state": active_state(1), "now": 1000, "retryNotBefore": 9000,
    }));
    assert_eq!(out["action"], json!("fault_wait"));
    assert_eq!(out["nextState"]["retryAt"], json!(9000));
    // A stale hint in the past never delays an immediate retry.
    let out = fault_json(json!({
        "state": active_state(1), "now": 1000, "retryNotBefore": 500,
    }));
    assert_eq!(out["action"], json!("fault_continue"));
    // The later of backoff and unblock wins.
    let mut state = active_state(1);
    state["stall"] = json!({
        "sameInstruction": 0, "auxFailures": 0, "consecutiveFaults": 1,
    });
    let out = fault_json(json!({
        "state": state, "now": 1000, "retryNotBefore": 30_000,
    }));
    assert_eq!(out["nextState"]["retryAt"], json!(61_000));
}

#[test]
fn a_retry_past_the_deadline_needs_a_human() {
    let mut state = active_state(1);
    state["deadlineAt"] = json!(120_000);
    state["stall"] = json!({
        "sameInstruction": 0, "auxFailures": 0, "consecutiveFaults": 2,
    });
    let out = fault_json(json!({ "state": state, "now": 1000 }));
    // Faults=3 → 120s → retryAt 121000, at/after the deadline.
    assert_eq!(out["action"], json!("needs_human"));
    assert_eq!(out["reason"], json!("retry_past_deadline"));
    assert_eq!(out["retryAt"], json!(121_000));
    assert_eq!(out["nextState"]["status"], json!("needs_human"));
    assert_eq!(out["nextState"]["retryAt"], Value::Null);
    assert!(out["message"].as_str().unwrap().contains("截止时间"));
}

#[test]
fn non_recoverable_fault_categories_stop_immediately() {
    for category in NON_RECOVERABLE_FAULT_CATEGORIES {
        let out = fault_json(json!({
            "state": active_state(1), "now": 200, "faultCategory": category,
        }));
        assert_eq!(out["action"], json!("needs_human"), "{category}");
        assert_eq!(out["reason"], json!("non_recoverable_fault"), "{category}");
        assert_eq!(
            out["nextState"]["status"],
            json!("needs_human"),
            "{category}"
        );
        assert_eq!(out["nextState"]["retryAt"], Value::Null, "{category}");
        let message = out["message"].as_str().unwrap();
        assert!(message.contains("无人值守已停止自动续接"), "{category}");
    }
    let billing = fault_json(json!({
        "state": active_state(1), "now": 200, "faultCategory": "billing_quota",
    }));
    assert!(billing["message"].as_str().unwrap().contains("额度"));
}

#[test]
fn a_fault_continues_even_after_many_rounds() {
    let out = fault_json(json!({ "state": active_state(900), "now": 200 }));
    assert_eq!(out["action"], json!("fault_continue"));
    assert_eq!(out["nextState"]["status"], json!("active"));
    assert_eq!(out["nextState"]["rounds"], json!(901));
}

#[test]
fn fault_on_a_non_active_state_is_a_no_op() {
    let mut state = active_state(1);
    state["status"] = json!("stopped");
    let out = fault_json(json!({ "state": state, "now": 200 }));
    assert_eq!(out["action"], json!("none"));
    assert_eq!(out["nextState"]["status"], json!("stopped"));
}

// ── one decision for every turn end ────────────────────────────────────

fn turn_end_json(input: Value) -> Value {
    serde_json::from_str(&decide_turn_end(&input.to_string()).unwrap()).unwrap()
}

fn cancel_input(source: &str, kill_reason: &str) -> Value {
    json!({
        "state": active_state(1),
        "now": 200,
        "kind": "cancel",
        "cancelSource": source,
        "killReason": kill_reason,
    })
}

#[test]
fn a_clean_settle_evaluates_and_clears_the_fault_streak() {
    let mut state = active_state(2);
    state["stall"] = json!({ "sameInstruction": 0, "auxFailures": 0, "consecutiveFaults": 2 });
    let out = turn_end_json(json!({ "state": state, "now": 200, "kind": "settle", "settle": "D" }));
    assert_eq!(out["action"], json!("evaluate"));
    assert_eq!(out["resetFaults"], json!(true));
    assert_eq!(out["nextState"]["stall"]["consecutiveFaults"], json!(0));

    let w = turn_end_json(json!({
        "state": active_state(1), "now": 200, "kind": "settle", "settle": "W", "backlogPending": true,
    }));
    assert_eq!(w["action"], json!("evaluate"), "W 必须先解决等待");
}

#[test]
fn a_clean_settle_clears_a_pending_retry() {
    let mut state = active_state(2);
    state["retryAt"] = json!(90_000);
    state["retryCategory"] = json!("capacity");
    let out = turn_end_json(json!({ "state": state, "now": 200, "kind": "settle", "settle": "D" }));
    assert_eq!(out["action"], json!("evaluate"));
    assert_eq!(out["resetFaults"], json!(true));
    assert_eq!(out["nextState"]["retryAt"], Value::Null);
    assert_eq!(out["nextState"]["retryCategory"], Value::Null);
}

#[test]
fn a_d_settle_defers_while_the_scheduler_has_backlog() {
    let out = turn_end_json(json!({
        "state": active_state(1), "now": 200, "kind": "settle", "settle": "D", "backlogPending": true,
    }));
    assert_eq!(out["action"], json!("none"));
    assert_eq!(out["reason"], json!("backlog_pending"));
    assert_eq!(out["recheckAfterMs"], json!(BACKLOG_RECHECK_MS));
    assert_eq!(
        out["recheckMaxAttempts"],
        json!(BACKLOG_RECHECK_MAX_ATTEMPTS)
    );
}

#[test]
fn a_verdict_dropped_for_backlog_asks_the_host_to_recheck() {
    // 回归：判定返回时队列里还有一条已执行过的残留项，判定被丢弃；残留项被清掉后
    // 不会再有回合结束事件，宿主必须得到复查参数才能补一次判定。
    let out = decide_json(json!({
        "state": active_state(3), "now": 500, "workPending": true,
        "verdict": { "verdict": "continue", "reason": "r", "nextInstruction": "next" },
    }));
    assert_eq!(out["action"], json!("none"));
    assert_eq!(out["reason"], json!("backlog_pending"));
    assert_eq!(out["recheckAfterMs"], json!(BACKLOG_RECHECK_MS));
    assert_eq!(
        out["recheckMaxAttempts"],
        json!(BACKLOG_RECHECK_MAX_ATTEMPTS)
    );
    assert_eq!(
        out["nextState"]["rounds"],
        json!(3),
        "a dropped verdict burns no round"
    );
    assert_eq!(out["nextState"]["evaluating"], json!(false));

    // 没有积压时不要求复查。
    let normal = decide_json(json!({
        "state": active_state(3), "now": 500, "workPending": false,
        "verdict": { "verdict": "continue", "reason": "r", "nextInstruction": "next" },
    }));
    assert_eq!(normal["action"], json!("inject"));
    assert!(normal.get("recheckAfterMs").is_none());
}

#[test]
fn recovery_then_fifo_then_ordinary_continuation() {
    let mut input = json!({
        "state": active_state(1), "now": 200, "classifyState": "D",
        "items": [
            { "id": "auto", "unattendedSystem": true },
            { "id": "legacy-auto", "message": format!("🔇{UNATTENDED_TAG} 继续") },
            { "id": "fifo" }, { "id": "second" }
        ]
    });
    let select = |input: &Value| -> Value {
        serde_json::from_str(&select_queued(&input.to_string()).unwrap()).unwrap()
    };
    assert_eq!(select(&input)["entryId"], json!("fifo"));
    for letter in ["W", "E"] {
        input["classifyState"] = json!(letter);
        assert_eq!(select(&input), json!({"handled": true, "entryId": null}));
    }
    input["items"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"recovery", "unattendedSystem":true, "unattendedRecovery":true}));
    for letter in ["D", "W", "E"] {
        input["classifyState"] = json!(letter);
        assert_eq!(select(&input)["entryId"], json!("recovery"));
    }
    for letter in ["P", "B"] {
        input["classifyState"] = json!(letter);
        assert_eq!(select(&input)["handled"], json!(false));
    }
    input["classifyState"] = json!("D");
    input["hasActive"] = json!(true);
    assert_eq!(select(&input)["handled"], json!(false));
    input["hasActive"] = json!(false);
    for status in ["stopped", "needs_human", "achieved", "exhausted", "error"] {
        input["state"]["status"] = json!(status);
        assert_eq!(select(&input)["handled"], json!(false));
    }
    input["state"] = active_state(1);
    input["state"]["deadlineAt"] = json!(200);
    assert_eq!(select(&input)["handled"], json!(false));
}

#[test]
fn stale_fault_settles_into_the_fifo_head_after_the_grace_window() {
    let select = |input: &Value| -> Value {
        serde_json::from_str(&select_queued(&input.to_string()).unwrap()).unwrap()
    };
    let mut state = active_state(1);
    state["lastSettleAt"] = json!(100_000);
    let mut input = json!({
        "state": state, "now": 100_000 + FAULT_FIFO_GRACE_MS, "classifyState": "E",
        "items": [
            { "id": "auto", "unattendedSystem": true },
            { "id": "fifo" }, { "id": "second" }
        ]
    });
    // The grace window is still open: the recovery injection may still land.
    input["now"] = json!(100_000 + FAULT_FIFO_GRACE_MS - 1);
    assert_eq!(select(&input), json!({ "handled": true, "entryId": null }));
    // The settle outlived the grace window: adopt the FIFO head itself.
    input["now"] = json!(100_000 + FAULT_FIFO_GRACE_MS);
    assert_eq!(select(&input)["entryId"], json!("fifo"));
    // A legacy state settled before `lastSettleAt` existed ages from its
    // `updatedAt` — the fault's birth time stamped by every state rebuild.
    input["state"]["lastSettleAt"] = Value::Null;
    input["state"]["updatedAt"] = json!(100_000 + FAULT_FIFO_GRACE_MS - 1);
    assert_eq!(select(&input), json!({ "handled": true, "entryId": null }));
    input["state"]["updatedAt"] = json!(100_000);
    assert_eq!(select(&input)["entryId"], json!("fifo"));
    // A state with no usable timestamp at all stays fail-closed.
    input["state"]["updatedAt"] = Value::Null;
    assert_eq!(select(&input), json!({ "handled": true, "entryId": null }));
    input["state"]["updatedAt"] = json!(100);
    // An outstanding question keeps waiting even past the grace window…
    input["state"]["lastSettleAt"] = json!(100_000);
    input["pendingRequestId"] = json!("q1");
    assert_eq!(select(&input), json!({ "handled": true, "entryId": null }));
    // …unless its answer is queued.
    input["items"].as_array_mut().unwrap().push(json!({
        "id": "answer", "workKind": "answer", "requestId": "q1"
    }));
    assert_eq!(select(&input)["entryId"], json!("answer"));
    // A recovery entry that did land still outranks the FIFO head.
    input["pendingRequestId"] = Value::Null;
    input["items"].as_array_mut().unwrap().push(json!({
        "id": "recovery", "unattendedSystem": true, "unattendedRecovery": true
    }));
    assert_eq!(select(&input)["entryId"], json!("recovery"));
    // An admitted provider handoff is this fault's recovery.
    input["items"].as_array_mut().unwrap().push(json!({
        "id": "handoff", "taskSource": "auto_provider_handoff"
    }));
    assert_eq!(select(&input)["entryId"], json!("handoff"));
}

#[test]
fn a_dead_processing_letter_pushes_the_fifo_only_with_run_proof() {
    let select = |input: &Value| -> Value {
        serde_json::from_str(&select_queued(&input.to_string()).unwrap()).unwrap()
    };
    let base = json!({
        "state": active_state(1), "now": 200,
        "items": [ { "id": "fifo" }, { "id": "second" } ]
    });
    for letter in ["P", "C"] {
        let mut input = base.clone();
        input["classifyState"] = json!(letter);
        // Without a run-liveness proof the letter may still own a live run.
        assert_eq!(select(&input)["handled"], json!(false));
        input["runActive"] = json!(true);
        assert_eq!(select(&input)["handled"], json!(false));
        // Proven idle: the letter is a dead leftover, push the FIFO head.
        input["runActive"] = json!(false);
        assert_eq!(select(&input)["entryId"], json!("fifo"));
        // A staged delivery still owns the letter.
        input["hasActive"] = json!(true);
        assert_eq!(select(&input)["handled"], json!(false));
        // An outstanding question outranks the dead letter…
        input["hasActive"] = json!(false);
        input["pendingRequestId"] = json!("q1");
        assert_eq!(select(&input), json!({ "handled": true, "entryId": null }));
        // …unless its answer is queued.
        input["items"].as_array_mut().unwrap().push(json!({
            "id": "answer", "workKind": "answer", "requestId": "q1"
        }));
        assert_eq!(select(&input)["entryId"], json!("answer"));
    }
}

#[test]
fn backlog_does_not_block_recovery_but_user_cancel_still_pauses() {
    for kind in ["fault", "cancel"] {
        let mut input = json!({ "state": active_state(1), "now": 200,
            "kind": kind, "cancelSource": "process_watchdog",
            "backlogPending": true, "turnId": "fifo-turn" });
        let out = turn_end_json(input.clone());
        assert_eq!(out["action"], json!("fault_continue"));
        input["cancelSource"] = json!("manual_cancel");
        assert_eq!(turn_end_json(input)["action"], json!("pause"));
    }
    for letter in ["D", "W", "E"] {
        let input = json!({"classifyState":letter,"backlogPending":true});
        assert_eq!(
            defer_evaluation(&input.to_string()).unwrap(),
            if letter == "D" { "true" } else { "false" }
        );
    }
    assert_eq!(
        defer_evaluation(&json!({"classifyState":"W","busy":true}).to_string()).unwrap(),
        "true"
    );
}

#[test]
fn a_policy_scheduled_retry_is_a_no_op_for_the_supervisor() {
    let out = turn_end_json(json!({
        "state": active_state(1), "now": 200, "kind": "fault", "retryScheduled": true,
        "turnId": "turn-retry",
    }));
    assert_eq!(out["action"], json!("none"));
    assert_eq!(out["reason"], json!("policy_retry"));
    // The retry reuses the same turn object: claiming it as handled here
    // would make the retry's real settle a duplicate and lock the session.
    assert!(
        out.get("nextState").is_none(),
        "policy retry must not claim the turn"
    );

    let settled = turn_end_json(json!({
        "state": active_state(1), "now": 300, "kind": "settle", "settle": "D",
        "turnId": "turn-retry",
    }));
    assert_eq!(
        settled["action"],
        json!("evaluate"),
        "the same turn id must still be evaluable after a policy retry"
    );

    let fail_fast = turn_end_json(json!({
        "state": active_state(1), "now": 200, "kind": "fault", "retryScheduled": false,
    }));
    assert_eq!(fail_fast["action"], json!("fault_continue"));
}

#[test]
fn a_user_cancel_pauses_instead_of_continuing() {
    for source in [
        "manual_cancel",
        "task-shell",
        "user_cancel",
        "cancel_repeat",
        "dispatch_cancel",
        "force_insert",
        "insert_queued",
        "new_user_message",
    ] {
        let out = turn_end_json(cancel_input(source, source));
        assert_eq!(out["action"], json!("pause"), "{source}");
        assert_eq!(out["nextState"]["status"], json!("stopped"), "{source}");
        assert_eq!(out["nextState"]["evaluating"], json!(false));
        let expected = if ["force_insert", "insert_queued", "new_user_message"].contains(&source) {
            "input"
        } else {
            "cancel"
        };
        assert_eq!(out["pausedBy"], json!(expected), "{source}");
    }
    // The kill reason alone is enough: an insert supersedes the turn.
    let out = turn_end_json(cancel_input("manual_cancel", "new_user_message"));
    assert_eq!(out["action"], json!("pause"));
    assert_eq!(out["pausedBy"], json!("input"));
}

#[test]
fn a_host_side_cancel_is_a_fault_continuation() {
    for (source, kill_reason) in [
        ("process_watchdog", "process_watchdog"),
        ("stalled_recovery", "stalled_recovery"),
        ("shutdown", "shutdown"),
        ("cli_switch", "cli_switch"),
        ("relocate", "relocate"),
        ("restart_spawn", "restart_spawn"),
        ("preparation_failed", "preparation_failed"),
        ("codex_log_watchdog", "provider_log_error"),
    ] {
        let out = turn_end_json(cancel_input(source, kill_reason));
        assert_eq!(out["action"], json!("fault_continue"), "{source}");
        assert_eq!(out["nextState"]["status"], json!("active"), "{source}");
        assert_eq!(
            out["nextState"]["stall"]["consecutiveFaults"],
            json!(1),
            "{source}"
        );
        let message = out["message"].as_str().unwrap();
        assert!(message.starts_with(UNATTENDED_TAG));
        assert!(message.contains("verify the current state"));
    }
}

#[test]
fn a_third_host_cancel_backs_off_instead_of_needing_a_human() {
    let mut state = active_state(1);
    state["stall"] = json!({ "sameInstruction": 0, "auxFailures": 0, "consecutiveFaults": 2 });
    let out = turn_end_json(json!({
        "state": state, "now": 200, "kind": "cancel", "cancelSource": "process_watchdog",
    }));
    assert_eq!(out["action"], json!("fault_wait"));
    assert_eq!(out["reason"], json!("fault_wait"));
    assert_eq!(out["nextState"]["status"], json!("active"));
    assert_eq!(out["nextState"]["stall"]["consecutiveFaults"], json!(3));
    assert_eq!(out["retryAt"], json!(200 + 120_000));
    assert_eq!(out["nextState"]["retryAt"], json!(200 + 120_000));
}

#[test]
fn turn_end_uses_the_api_error_category() {
    // A human-only category stops on the very first fault.
    let out = turn_end_json(json!({
        "state": active_state(1), "now": 200, "kind": "fault",
        "faultCategory": "authentication_permission",
    }));
    assert_eq!(out["action"], json!("needs_human"));
    assert_eq!(out["reason"], json!("non_recoverable_fault"));

    // A preparation failure is capacity-shaped and backs off.
    let mut state = active_state(1);
    state["stall"] = json!({
        "sameInstruction": 0, "auxFailures": 0, "consecutiveFaults": 1,
    });
    let out = turn_end_json(json!({
        "state": state, "now": 200, "kind": "cancel",
        "cancelSource": "preparation_failed", "faultCategory": "preparation_failed",
    }));
    assert_eq!(out["action"], json!("fault_wait"));
    assert_eq!(out["nextState"]["retryCategory"], json!("capacity"));
}

#[test]
fn retry_not_before_is_a_turn_end_fact() {
    let out = turn_end_json(json!({
        "state": active_state(1), "now": 200, "kind": "cancel",
        "cancelSource": "process_watchdog", "retryNotBefore": 9000,
    }));
    assert_eq!(out["action"], json!("fault_wait"));
    assert_eq!(out["nextState"]["retryAt"], json!(9000));
}

#[test]
fn fault_instruction_is_exported() {
    let text = fault_instruction();
    assert!(text.contains("verify the current state"));
    assert!(text.contains("Never redo writes"));
}

#[test]
fn an_unrecognized_cancel_pauses_instead_of_injecting() {
    let out = turn_end_json(cancel_input("mystery_stop", "mystery_stop"));
    assert_eq!(out["action"], json!("pause"));
    assert_eq!(out["reason"], json!("unrecognized_cancel_source"));
    assert_eq!(out["pausedBy"], json!("cancel"));
}

#[test]
fn a_real_user_message_keeps_the_supervisor_armed_for_fifo() {
    let out = turn_end_json(json!({ "state": active_state(1), "now": 200, "kind": "user_input" }));
    assert_eq!(out["action"], json!("none"));
    assert_eq!(out["reason"], json!("user_input_queued"));
    assert_eq!(out["queueInput"], json!(true));
    assert!(out.get("nextState").is_none());
}

#[test]
fn queued_shell_input_is_work_while_system_recovery_keeps_control_priority() {
    for (source, options, queued) in [
        ("direct", json!({}), true),
        ("task-shell", json!({"originContinue": true}), true),
        (
            "task-shell",
            json!({"taskShellControl": {"intent":"answer"}}),
            true,
        ),
        (
            "task-shell",
            json!({"taskShellControl": {"intent":"steer"}}),
            false,
        ),
        ("direct", json!({"unattendedSystem": true}), false),
        ("task-shell", json!({"system": true}), false),
        ("direct", json!({"originContinue": true}), false),
        ("trigger", json!({}), false),
    ] {
        let out = turn_end_json(json!({ "state": active_state(1), "kind": "user_input",
            "source": source, "options": options }));
        assert_eq!(out["queueInput"].as_bool().unwrap_or(false), queued);
        assert_eq!(out["action"], json!("none"));
    }
}

#[test]
fn a_turn_end_on_a_non_active_session_is_a_no_op() {
    let mut state = active_state(1);
    state["status"] = json!("needs_human");
    for kind in ["settle", "fault", "cancel", "user_input"] {
        let out = turn_end_json(json!({
            "state": state, "now": 200, "kind": kind, "settle": "D",
            "cancelSource": "process_watchdog",
        }));
        assert_eq!(out["action"], json!("none"), "{kind}");
    }
    let unknown = turn_end_json(json!({ "state": active_state(1), "now": 200, "kind": "nope" }));
    assert_eq!(unknown["action"], json!("none"));
    assert_eq!(unknown["reason"], json!("unknown_kind"));
}

#[test]
fn a_user_caused_fault_pauses_instead_of_continuing() {
    // The turn-finalize observer reports E before the cancel writer runs.
    // The kill reason is already assigned at that point, so attribution —
    // not `kind` — decides: a user source pauses and never injects.
    for source in USER_CANCEL_SOURCES {
        for retry_scheduled in [false, true] {
            let out = turn_end_json(json!({
                "state": active_state(1), "now": 200, "kind": "fault",
                "killReason": source, "retryScheduled": retry_scheduled,
            }));
            assert_eq!(out["action"], json!("pause"), "{source}");
            assert_eq!(out["nextState"]["status"], json!("stopped"), "{source}");
            assert_eq!(out["nextState"]["evaluating"], json!(false), "{source}");
            let expected = if USER_INPUT_SOURCES.contains(&source) {
                "input"
            } else {
                "cancel"
            };
            assert_eq!(out["pausedBy"], json!(expected), "{source}");
        }
    }
    // The cancel-source field is equally authoritative.
    let out = turn_end_json(json!({
        "state": active_state(1), "now": 200, "kind": "fault",
        "cancelSource": "manual_cancel", "retryScheduled": false,
    }));
    assert_eq!(out["action"], json!("pause"));
}

#[test]
fn a_second_report_for_the_same_turn_is_a_no_op() {
    let mut state = active_state(1);
    state["lastTurnEndId"] = json!("turn-1");
    let out = turn_end_json(json!({
        "state": state, "now": 200, "kind": "cancel", "turnId": "turn-1",
        "cancelSource": "process_watchdog", "killReason": "process_watchdog",
    }));
    assert_eq!(out["action"], json!("none"));
    assert_eq!(out["reason"], json!("duplicate_turn"));
    assert!(out.get("nextState").is_none() || out["nextState"].is_null());
}

#[test]
fn a_later_user_cancel_for_a_handled_turn_pauses_without_another_injection() {
    let mut state = active_state(1);
    state["lastTurnEndId"] = json!("turn-1");
    let out = turn_end_json(json!({
        "state": state, "now": 200, "kind": "cancel", "turnId": "turn-1",
        "cancelSource": "manual_cancel",
    }));
    assert_eq!(out["action"], json!("pause"));
    assert_eq!(out["reason"], json!("duplicate_user_takeover"));
    assert_eq!(out["pausedBy"], json!("cancel"));
    assert_eq!(out["nextState"]["lastTurnEndId"], json!("turn-1"));
}

#[test]
fn every_acting_turn_end_records_the_turn_identity() {
    let out = turn_end_json(json!({
        "state": active_state(1), "now": 200, "kind": "cancel", "turnId": "turn-7",
        "cancelSource": "process_watchdog", "killReason": "process_watchdog",
    }));
    assert_eq!(out["action"], json!("fault_continue"));
    assert_eq!(out["nextState"]["lastTurnEndId"], json!("turn-7"));

    let pause = turn_end_json(json!({
        "state": active_state(1), "now": 200, "kind": "cancel", "turnId": "turn-8",
        "cancelSource": "manual_cancel",
    }));
    assert_eq!(pause["nextState"]["lastTurnEndId"], json!("turn-8"));
}

#[test]
fn a_verdict_rebuild_preserves_host_bookkeeping() {
    let mut state = active_state(1);
    state["lastSettleAt"] = json!(6000);
    state["lastTurnEndId"] = json!("turn-9");
    let out = decide_json(json!({
        "state": state,
        "verdict": { "verdict": "continue", "reason": "more", "nextInstruction": "go" },
        "now": 7000,
    }));
    assert_eq!(out["nextState"]["lastSettleAt"], json!(6000));
    assert_eq!(out["nextState"]["lastTurnEndId"], json!("turn-9"));
}

#[test]
fn retry_scheduled_must_be_a_boolean_fact() {
    let error = decide_turn_end(
        &json!({
            "state": active_state(1), "now": 200, "kind": "fault",
            "retryScheduled": "true",
        })
        .to_string(),
    )
    .unwrap_err();
    assert!(error.contains("retryScheduled"), "{error}");
}

// ── rejected-delivery retry decision ───────────────────────────────────

fn delivery_json(input: Value) -> Value {
    serde_json::from_str(&delivery_retry_decision(&input.to_string()).unwrap()).unwrap()
}

#[test]
fn a_fresh_pre_handoff_rejection_belongs_to_the_supervisor() {
    // Persisted, then aborted in preparation on THIS attempt: re-running the
    // outbox item would race the supervisor's fault retry.
    assert_eq!(
        delivery_json(json!({
            "unattendedStatus": "active",
            "probe": { "known": true, "handedOff": false, "at": 1000 },
            "startedAt": 1000,
        })),
        json!({ "retryable": false, "reason": "preparation_failed_before_handoff" })
    );
}

#[test]
fn an_attempt_owned_at_start_is_not_retried_after_unattended_stops() {
    for status in ["needs_human", "paused", "stopped"] {
        assert_eq!(
            delivery_json(json!({
                "unattendedStatus": status,
                "unattendedStatusAtStart": "active",
                "probe": { "known": true, "handedOff": false, "at": 1000 },
                "startedAt": 1000,
            })),
            json!({ "retryable": false, "reason": "preparation_failed_before_handoff" })
        );
    }
    assert_eq!(
        delivery_json(json!({
            "unattendedStatus": "paused", "unattendedStatusAtStart": "paused",
            "probe": { "known": true, "handedOff": false, "at": 1000 }, "startedAt": 1000,
        })),
        json!({ "retryable": true, "reason": "unattended_inactive" })
    );
    assert_eq!(
        delivery_json(json!({
            "unattendedStatus": "needs_human", "unattendedStatusAtStart": "active",
            "probe": { "known": true, "handedOff": false, "at": 999 }, "startedAt": 1000,
        })),
        json!({ "retryable": true, "reason": "probe_stale" })
    );
}

#[test]
fn a_rejected_delivery_stays_retryable_when_the_probe_cannot_prove_it() {
    let call = |probe: Value, status: &str, started: Value| {
        delivery_json(json!({
            "unattendedStatus": status, "probe": probe, "startedAt": started,
        }))
    };
    let live = json!({ "known": true, "handedOff": false, "at": 1000 });
    // The probe is from the previous attempt: an older failure (background
    // work, admission reject) must keep its retry budget.
    assert_eq!(
        call(
            json!({ "known": true, "handedOff": false, "at": 999 }),
            "active",
            json!(1000)
        ),
        json!({ "retryable": true, "reason": "probe_stale" })
    );
    // The runner did take this turn over.
    assert_eq!(
        call(
            json!({ "known": true, "handedOff": true, "at": 1000 }),
            "active",
            json!(1000)
        ),
        json!({ "retryable": true, "reason": "runner_handed_off" })
    );
    // No unattended supervisor owns the next attempt.
    assert_eq!(
        call(live.clone(), "idle", json!(1000)),
        json!({ "retryable": true, "reason": "unattended_inactive" })
    );
    assert_eq!(
        call(live, "", json!(1000)),
        json!({ "retryable": true, "reason": "unattended_inactive" })
    );
    // No probe was recorded at all.
    assert_eq!(
        call(Value::Null, "active", json!(1000)),
        json!({ "retryable": true, "reason": "probe_unavailable" })
    );
    // The probe exists but does not know the outcome.
    assert_eq!(
        call(
            json!({ "known": false, "handedOff": false, "at": 1000 }),
            "active",
            json!(1000)
        ),
        json!({ "retryable": true, "reason": "probe_unknown" })
    );
    // A probe with no timestamp cannot prove freshness.
    assert_eq!(
        call(
            json!({ "known": true, "handedOff": false }),
            "active",
            json!(1000)
        ),
        json!({ "retryable": true, "reason": "probe_stale" })
    );
}

// ── clear decision ──────────────────────────────────────────────────────

fn clear_json(input: Value) -> Value {
    serde_json::from_str(&decide_clear(&input.to_string()).unwrap()).unwrap()
}

#[test]
fn an_active_state_must_be_paused_before_it_can_be_cleared() {
    assert_eq!(
        clear_json(json!({ "status": "active" })),
        json!({ "allowed": false, "noop": false, "code": "invalid_state" })
    );
}

#[test]
fn every_terminal_status_can_be_cleared() {
    // The five reachable terminal states plus a corrupt legacy status: an
    // unreadable terminal record must never become undeletable.
    for status in [
        "stopped",
        "needs_human",
        "exhausted",
        "error",
        "achieved",
        "legacy_unknown",
    ] {
        assert_eq!(
            clear_json(json!({ "status": status })),
            json!({ "allowed": true, "noop": false }),
            "{status}"
        );
    }
}

#[test]
fn clearing_without_a_state_is_an_idempotent_noop() {
    for input in [
        json!({}),
        json!({ "status": null }),
        json!({ "status": "" }),
    ] {
        assert_eq!(
            clear_json(input.clone()),
            json!({ "allowed": true, "noop": true }),
            "{input}"
        );
    }
}

// ── bootRecover ────────────────────────────────────────────────────────

fn boot_json(input: Value) -> Value {
    serde_json::from_str(&boot_recover(&input.to_string()).unwrap()).unwrap()
}

fn boot_state(retry_at: Value) -> Value {
    json!({
        "status": "active",
        "goal": "ship the feature",
        "maxDurationMinutes": 600,
        "rounds": 2,
        "startedAt": 1_000,
        "deadlineAt": 3_601_000,
        "updatedAt": 2_000,
        "retryAt": retry_at,
        "retryCategory": Value::Null,
        "lastSettleAt": 2_000,
    })
}

#[test]
fn boot_recover_names_the_orphaned_after_shutdown_shape() {
    // The recorded settle, the killed delivery: active + E, nothing owns it.
    assert_eq!(
        boot_json(json!({
            "state": boot_state(Value::Null),
            "classifyState": "E",
            "runActive": false,
            "queued": false,
            "now": 5_000,
        })),
        json!({ "recover": true, "reason": "fault_after_restart" })
    );
}

#[test]
fn boot_recover_never_runs_alongside_another_owner() {
    fn case(extra: Value, reason: &'static str) -> (Value, &'static str) {
        let mut input = json!({ "state": boot_state(Value::Null), "now": 5_000 });
        for (key, value) in extra.as_object().unwrap() {
            input[key] = value.clone();
        }
        (input, reason)
    }
    let cases = [
        (
            json!({ "state": boot_state(json!(9_000)), "classifyState": "E", "now": 5_000 }),
            "retry_pending",
        ),
        case(
            json!({ "classifyState": "E", "runActive": true }),
            "run_active",
        ),
        case(
            json!({ "classifyState": "E", "queued": true }),
            "delivery_queued",
        ),
        case(json!({ "classifyState": "C" }), "not_faulted"),
        case(json!({ "classifyState": "W" }), "not_faulted"),
        case(json!({ "classifyState": "P" }), "not_faulted"),
        case(json!({ "classifyState": "D" }), "not_faulted"),
        case(json!({}), "not_faulted"),
        case(json!({ "classifyState": "E", "now": 3_601_000 }), "expired"),
    ];
    for (input, reason) in cases {
        assert_eq!(
            boot_json(input.clone()),
            json!({ "recover": false, "reason": reason }),
            "{input}"
        );
    }
}

#[test]
fn boot_recover_ignores_a_paused_supervisor() {
    let mut state = boot_state(Value::Null);
    state["status"] = json!("stopped");
    assert_eq!(
        boot_json(json!({ "state": state, "classifyState": "E", "now": 5_000 })),
        json!({ "recover": false, "reason": "not_active" })
    );
}

#[test]
fn boot_recover_tolerates_a_missing_state() {
    assert_eq!(
        boot_json(json!({ "classifyState": "E", "now": 5_000 })),
        json!({ "recover": false, "reason": "not_active" })
    );
}

#[test]
fn select_queued_prioritizes_user_inserted_entry_over_fault_backoff_and_pending_question() {
    let bare_fault_msg = format!("{UNATTENDED_TAG} {FAULT_INSTRUCTION}");
    let on_fault_backoff = json!({
        "state": {
            "status": "active",
            "deadlineAt": 9_999_999,
            "retryAt": 500_000,
            "lastSettleAt": 100_000
        },
        "now": 105_000,
        "hasActive": false,
        "classifyState": "E",
        "pendingRequestId": Value::Null,
        "items": [
            {
                "id": "user_inserted",
                "workKind": "task",
                "priority": true,
                "taskSource": "task-shell",
                "message": "jixu"
            }
        ]
    });
    let picked: Value =
        serde_json::from_str(&select_queued(&on_fault_backoff.to_string()).unwrap()).unwrap();
    assert_eq!(
        picked,
        json!({ "handled": true, "entryId": "user_inserted" })
    );

    let on_open_question = json!({
        "state": {
            "status": "active",
            "deadlineAt": 9_999_999
        },
        "now": 105_000,
        "hasActive": false,
        "classifyState": "W",
        "pendingRequestId": "q_open",
        "items": [
            {
                "id": "user_override",
                "workKind": "task",
                "priority": true,
                "userInputOverrideId": "q_open",
                "taskSource": "task-shell",
                "message": "skip question and continue"
            }
        ]
    });
    let picked_q: Value =
        serde_json::from_str(&select_queued(&on_open_question.to_string()).unwrap()).unwrap();
    assert_eq!(
        picked_q,
        json!({ "handled": true, "entryId": "user_override" })
    );

    let bare_recovery = json!({
        "state": {
            "status": "active",
            "deadlineAt": 9_999_999,
            "retryAt": 500_000,
            "lastSettleAt": 100_000
        },
        "now": 101_000,
        "hasActive": false,
        "classifyState": "E",
        "pendingRequestId": Value::Null,
        "items": [
            {
                "id": "ordinary_user",
                "workKind": "task",
                "taskSource": "task-shell",
                "message": "jixu"
            },
            {
                "id": "recovery_without_mute",
                "workKind": "continuation",
                "unattendedSystem": true,
                "taskSource": "unattended",
                "message": bare_fault_msg
            }
        ]
    });
    let picked_rec: Value =
        serde_json::from_str(&select_queued(&bare_recovery.to_string()).unwrap()).unwrap();
    assert_eq!(
        picked_rec,
        json!({ "handled": true, "entryId": "recovery_without_mute" })
    );
}
