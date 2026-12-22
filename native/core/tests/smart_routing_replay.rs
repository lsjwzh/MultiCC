//! Replay real `auto_route` traces through `select_best` and check that an
//! `ai_direct` pick is the model/effort the Aux verdict named, and that an
//! escalated turn never lands below the model the previous turn ran.
//!
//! Point `MULTICC_ROUTING_TRACE_DIR` at a directory of chat-history JSONL
//! files. Without the variable the test is a no-op so CI stays green without
//! private data. A trace is an approximation: it carries no timestamps or full
//! limit entries, so quota health is rebuilt from `remainingPercent`.

use multicc_core::intelligence_catalog;
use multicc_core::route_health::RouteHealthSignal;
use multicc_core::smart_routing::{
    select_best, ExternalVerdict, PreviousTurn, SmartCandidateInput, SmartPick, SmartPreference,
    SmartSelectRequest, TaskEvalInput, TaskTier, TierNudge, DEFAULT_CROSS_CLI_PENALTY,
    DEFAULT_STICKY_HYSTERESIS,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

const NOW_MS: f64 = 1_700_000_000_000.0;
const STALE_AFTER_MS: f64 = 300_000.0;
const MAX_REPORTED: usize = 10;

#[derive(Default)]
struct Tally {
    pass: usize,
    fail: usize,
    not_applicable: usize,
}

impl Tally {
    fn record(&mut self, ok: bool) {
        if ok {
            self.pass += 1;
        } else {
            self.fail += 1;
        }
    }
}

#[derive(Default)]
struct ReportOnly {
    mode_same: usize,
    mode_diff: usize,
    mode_samples: Vec<String>,
    pick_same: usize,
    pick_diff: usize,
    pick_missing: usize,
    pick_samples: Vec<String>,
    nudge_up: usize,
    nudge_applicable: usize,
    nudge_ok: usize,
    nudge_violated: usize,
    nudge_unknown: usize,
    nudge_samples: Vec<String>,
}

fn push_sample(samples: &mut Vec<String>, text: String) {
    if samples.len() < MAX_REPORTED {
        samples.push(text);
    }
}

#[test]
fn replayed_aux_traces_honor_the_verdict_pick() {
    let Some(dir) = std::env::var_os("MULTICC_ROUTING_TRACE_DIR") else {
        println!("MULTICC_ROUTING_TRACE_DIR unset; skipping smart routing trace replay");
        return;
    };
    let dir = Path::new(&dir);
    let entries = fs::read_dir(dir).unwrap_or_else(|e| panic!("cannot read trace dir: {e}"));

    let mut skipped: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut files = 0usize;
    let mut replayed = 0usize;
    let mut i1 = Tally::default();
    let mut i2 = Tally::default();
    let mut i3 = Tally::default();
    let mut i1_failures: Vec<String> = Vec::new();
    let mut i2_failures: Vec<String> = Vec::new();
    let mut i3_failures: Vec<String> = Vec::new();
    // Verdicts naming one agy rung but a different effort (`-xhigh` + `medium`).
    // The literal rung wins (I1), so these are counted, not failed.
    let mut i3_contradictory = 0usize;
    let mut report = ReportOnly::default();

    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        files += 1;
        let Ok(text) = fs::read_to_string(&path) else {
            *skipped.entry("file_read_error").or_default() += 1;
            continue;
        };
        for line in text.lines() {
            let line = line.trim();
            // Most chat rows are not routing traces; skip them without parsing.
            if line.is_empty() || !line.contains("\"auto_route\"") {
                continue;
            }
            let Ok(row) = serde_json::from_str::<Value>(line) else {
                *skipped.entry("line_parse_error").or_default() += 1;
                continue;
            };
            if row.get("kind").and_then(Value::as_str) != Some("auto_route") {
                continue;
            }
            let Some(trace) = row
                .pointer("/autoRoute/routing/trace")
                .filter(|t| t.is_object())
            else {
                *skipped.entry("no_trace").or_default() += 1;
                continue;
            };
            let evaluator = trace
                .pointer("/evaluator/evaluator")
                .and_then(Value::as_str)
                .unwrap_or("none");
            let has_verdict = trace
                .pointer("/evaluator/parsedVerdict")
                .is_some_and(|v| v.is_object());
            if evaluator != "aux" || !has_verdict {
                let reason = match (evaluator, has_verdict) {
                    ("aux", false) => "aux_without_verdict",
                    ("cache", _) => "evaluator_cache",
                    ("local", _) => "evaluator_local",
                    ("inherited", _) => "evaluator_inherited",
                    _ => "evaluator_other",
                };
                *skipped.entry(reason).or_default() += 1;
                continue;
            }
            let req = match rebuild_request(trace) {
                Ok(req) => req,
                Err(reason) => {
                    *skipped.entry(reason).or_default() += 1;
                    continue;
                }
            };
            replayed += 1;
            let result = select_best(&req);
            let verdict = req
                .task
                .external_verdict
                .as_ref()
                .expect("rebuilt request always carries a verdict");

            record_report_only(trace, &req, &result, &mut report);

            let chosen = match result.chosen.as_ref().filter(|_| result.ai_direct_picked) {
                Some(chosen) => chosen,
                None => {
                    i1.not_applicable += 1;
                    i2.not_applicable += 1;
                    i3.not_applicable += 1;
                    continue;
                }
            };
            let chosen_cand = req
                .candidates
                .iter()
                .find(|c| c.index == chosen.candidate_index && c.provider_id == chosen.provider_id);

            // I1: a literally listed verdict model must be the literal chosen model.
            match literal_verdict_model(chosen_cand, verdict) {
                None => i1.not_applicable += 1,
                Some(wanted) => {
                    let ok = chosen
                        .model
                        .as_deref()
                        .is_some_and(|m| m.trim().eq_ignore_ascii_case(wanted));
                    i1.record(ok);
                    if !ok {
                        push_sample(
                            &mut i1_failures,
                            format!(
                                "I1 cli={} verdict_model={} chosen_model={} mode=ai_direct",
                                chosen.cli,
                                wanted,
                                chosen.model.as_deref().unwrap_or("-")
                            ),
                        );
                    }
                }
            }

            // I2: non-agy lanes take effort separately, so it must match too —
            // when the chosen model actually has an effort knob for that level.
            let wanted_effort = verdict
                .selected_effort
                .as_deref()
                .map(str::trim)
                .filter(|e| !e.is_empty());
            match wanted_effort {
                Some(wanted) if !is_agy(&chosen.cli) && has_separate_effort(chosen, wanted) => {
                    let ok = chosen
                        .effort
                        .as_deref()
                        .is_some_and(|e| e.trim().eq_ignore_ascii_case(wanted));
                    i2.record(ok);
                    if !ok {
                        push_sample(
                            &mut i2_failures,
                            format!(
                                "I2 cli={} verdict_effort={} chosen_effort={} chosen_model={} mode=ai_direct",
                                chosen.cli,
                                wanted,
                                chosen.effort.as_deref().unwrap_or("-"),
                                chosen.model.as_deref().unwrap_or("-")
                            ),
                        );
                    }
                }
                _ => i2.not_applicable += 1,
            }

            // I3: agy folds effort into the model id; the chosen rung must carry the
            // verdict's effort when the line lists such a rung.
            let named_rung_effort = literal_verdict_model(chosen_cand, verdict)
                .and_then(intelligence_catalog::embedded_effort);
            match wanted_effort {
                Some(wanted)
                    if is_agy(&chosen.cli)
                        && named_rung_effort.is_some_and(|e| !e.eq_ignore_ascii_case(wanted)) =>
                {
                    i3.not_applicable += 1;
                    i3_contradictory += 1;
                }
                Some(wanted)
                    if is_agy(&chosen.cli) && agy_rung_exists(chosen_cand, chosen, wanted) =>
                {
                    let ok = chosen
                        .model
                        .as_deref()
                        .and_then(intelligence_catalog::embedded_effort)
                        .is_some_and(|e| e.eq_ignore_ascii_case(wanted));
                    i3.record(ok);
                    if !ok {
                        push_sample(
                            &mut i3_failures,
                            format!(
                                "I3 cli={} verdict_effort={} chosen_model={} mode=ai_direct",
                                chosen.cli,
                                wanted,
                                chosen.model.as_deref().unwrap_or("-")
                            ),
                        );
                    }
                }
                _ => i3.not_applicable += 1,
            }
        }
    }

    println!("smart routing trace replay: files={files} replayed={replayed} skipped={skipped:?}");
    print_tally("I1 literal verdict model", &i1, &i1_failures);
    print_tally("I2 separate-lane verdict effort", &i2, &i2_failures);
    print_tally("I3 agy embedded-rung effort", &i3, &i3_failures);
    println!(
        "report-only I3 contradictory verdicts (rung and effort disagree): {i3_contradictory}"
    );
    print_report_only(&report);

    // I4: an escalated turn never lands below the model the previous turn ran.
    let failed = i1.fail + i2.fail + i3.fail + report.nudge_violated;
    assert!(
        failed == 0,
        "smart routing replay: {failed} invariant violation(s)"
    );
}

fn print_tally(label: &str, tally: &Tally, failures: &[String]) {
    println!(
        "{label}: pass={} fail={} n/a={}",
        tally.pass, tally.fail, tally.not_applicable
    );
    for failure in failures {
        println!("  {failure}");
    }
    if tally.fail > failures.len() {
        println!("  ... and {} more", tally.fail - failures.len());
    }
}

fn print_report_only(report: &ReportOnly) {
    println!(
        "report-only replay decision mode: same={} different={}",
        report.mode_same, report.mode_diff
    );
    for sample in &report.mode_samples {
        println!("  {sample}");
    }
    println!(
        "report-only replay pick vs logged pick: same={} different={} missing={}",
        report.pick_same, report.pick_diff, report.pick_missing
    );
    for sample in &report.pick_samples {
        println!("  {sample}");
    }
    println!(
        "I4 tierNudge=up not weaker than previousModel: total={} applicable={} ok={} violated={} unknown={}",
        report.nudge_up,
        report.nudge_applicable,
        report.nudge_ok,
        report.nudge_violated,
        report.nudge_unknown
    );
    for sample in &report.nudge_samples {
        println!("  {sample}");
    }
}

fn record_report_only(
    trace: &Value,
    req: &SmartSelectRequest,
    result: &multicc_core::smart_routing::SmartSelectResult,
    report: &mut ReportOnly,
) {
    let logged_mode = trace
        .pointer("/response/decisionMode")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let replay_mode = if result.ai_direct_picked {
        "ai_direct"
    } else {
        "rule_scored"
    };
    if logged_mode == replay_mode {
        report.mode_same += 1;
    } else {
        report.mode_diff += 1;
        let model = result
            .chosen
            .as_ref()
            .and_then(|c| c.model.as_deref())
            .unwrap_or("-");
        push_sample(
            &mut report.mode_samples,
            format!("mode logged={logged_mode} replayed={replay_mode} chosen_model={model}"),
        );
    }

    let logged_chosen = trace.pointer("/response/chosen").filter(|v| v.is_object());
    match (result.chosen.as_ref(), logged_chosen) {
        (Some(pick), Some(logged)) => {
            if same_pick(pick, logged) {
                report.pick_same += 1;
            } else {
                report.pick_diff += 1;
                let logged_model = logged.get("model").and_then(Value::as_str).unwrap_or("-");
                push_sample(
                    &mut report.pick_samples,
                    format!(
                        "pick cli={} replayed_model={} logged_model={} mode={replay_mode}",
                        pick.cli,
                        pick.model.as_deref().unwrap_or("-"),
                        logged_model
                    ),
                );
            }
        }
        _ => report.pick_missing += 1,
    }

    if req.task.tier_nudge == Some(TierNudge::Up) {
        report.nudge_up += 1;
        let previous = req.task.previous_turn.as_ref();
        match (
            previous.and_then(PreviousTurn::model),
            result.chosen.as_ref(),
        ) {
            (Some(prev), Some(pick))
                if intelligence_catalog::resolve_model(prev).match_kind != "unknown" =>
            {
                report.nudge_applicable += 1;
                let chosen_model = pick.model.as_deref().unwrap_or("");
                let chosen_score =
                    intelligence_catalog::effective_score(chosen_model, scoring_effort(pick), None);
                let prev_score = intelligence_catalog::effective_score(
                    prev,
                    intelligence_catalog::embedded_effort(prev),
                    None,
                );
                if chosen_score + 1e-9 < prev_score {
                    report.nudge_violated += 1;
                    push_sample(
                        &mut report.nudge_samples,
                        format!(
                            "nudge_up cli={} previous_model={} chosen_model={} score={:.1}<{:.1}",
                            pick.cli, prev, chosen_model, chosen_score, prev_score
                        ),
                    );
                } else {
                    report.nudge_ok += 1;
                }
            }
            _ => report.nudge_unknown += 1,
        }
    }
}

fn scoring_effort(pick: &SmartPick) -> Option<&str> {
    let embedded = if is_agy(&pick.cli) {
        pick.model
            .as_deref()
            .and_then(intelligence_catalog::embedded_effort)
    } else {
        None
    };
    embedded.or(pick.effort.as_deref())
}

fn same_pick(pick: &SmartPick, logged: &Value) -> bool {
    let text = |key: &str| logged.get(key).and_then(Value::as_str).unwrap_or("");
    text("cli").eq_ignore_ascii_case(&pick.cli)
        && text("providerId") == pick.provider_id
        && text("model").eq_ignore_ascii_case(pick.model.as_deref().unwrap_or(""))
        && text("effort").eq_ignore_ascii_case(pick.effort.as_deref().unwrap_or(""))
}

fn is_agy(cli: &str) -> bool {
    cli.strip_suffix("-exp")
        .unwrap_or(cli)
        .eq_ignore_ascii_case("agy")
}

fn has_separate_effort(pick: &SmartPick, effort: &str) -> bool {
    let level = effort.to_ascii_lowercase();
    pick.model.as_deref().is_some_and(|model| {
        multicc_core::cli_capability::supports_effort(&pick.cli, model, &level)
    })
}

fn literal_verdict_model<'a>(
    cand: Option<&SmartCandidateInput>,
    verdict: &'a ExternalVerdict,
) -> Option<&'a str> {
    let wanted = verdict.selected_model.as_deref()?.trim();
    if wanted.is_empty() {
        return None;
    }
    let cand = cand?;
    let listed = cand
        .model
        .as_deref()
        .into_iter()
        .chain(cand.model_options.iter().map(String::as_str))
        .any(|m| m.trim().eq_ignore_ascii_case(wanted));
    listed.then_some(wanted)
}

fn agy_rung_exists(cand: Option<&SmartCandidateInput>, chosen: &SmartPick, effort: &str) -> bool {
    let (Some(cand), Some(chosen_model)) = (cand, chosen.model.as_deref()) else {
        return false;
    };
    let base = intelligence_catalog::normalize_model_id(chosen_model);
    cand.model.iter().chain(cand.model_options.iter()).any(|m| {
        intelligence_catalog::normalize_model_id(m) == base
            && intelligence_catalog::embedded_effort(m)
                .is_some_and(|e| e.eq_ignore_ascii_case(effort))
    })
}

fn rebuild_request(trace: &Value) -> Result<SmartSelectRequest, &'static str> {
    let req = trace
        .get("request")
        .and_then(Value::as_object)
        .ok_or("missing_request")?;
    let raw_verdict = trace
        .pointer("/evaluator/parsedVerdict")
        .filter(|v| v.is_object())
        .ok_or("missing_verdict")?;
    let raw_candidates = req
        .get("candidates")
        .and_then(Value::as_array)
        .ok_or("missing_candidates")?;
    if raw_candidates.is_empty() {
        return Err("no_candidates");
    }
    let candidates = raw_candidates
        .iter()
        .enumerate()
        .map(|(pos, v)| candidate_from_trace(v, pos))
        .collect::<Result<Vec<_>, _>>()?;
    let home_cli = req
        .get("homeCli")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or("missing_home_cli")?
        .to_string();
    let task = TaskEvalInput {
        text: req
            .get("promptText")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        previous_failed: req
            .get("previousFailed")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        external_verdict: Some(verdict_from_trace(raw_verdict)?),
        tier_nudge: TierNudge::parse(req.get("tierNudge").and_then(Value::as_str)),
        previous_turn: previous_turn_from_trace(req),
        ..Default::default()
    };
    Ok(SmartSelectRequest {
        home_cli: home_cli.clone(),
        now_ms: NOW_MS,
        stale_after_ms: STALE_AFTER_MS,
        task,
        candidates,
        attempted_provider_ids: string_vec(req.get("attemptedProviderIds")),
        sticky_cli: Some(home_cli),
        sticky_provider_id: req
            .get("stickyProviderId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        sticky: req.get("sticky").and_then(Value::as_bool).unwrap_or(true),
        prefer_max_quota: req
            .get("preferMaxQuota")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        allow_auto_effort: req
            .get("allowAutoEffort")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        allow_cross_cli: req
            .get("allowCrossCli")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        allow_cross_trust: req
            .get("allowCrossTrust")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        background_active: false,
        preference: SmartPreference::parse(req.get("preference").and_then(Value::as_str)),
        sticky_hysteresis: DEFAULT_STICKY_HYSTERESIS,
        cross_cli_penalty: DEFAULT_CROSS_CLI_PENALTY,
    })
}

fn verdict_from_trace(raw: &Value) -> Result<ExternalVerdict, &'static str> {
    let mut obj = raw.as_object().ok_or("bad_verdict")?.clone();
    obj.insert("ok".to_string(), Value::Bool(true));
    obj.insert("source".to_string(), Value::String("aux".to_string()));
    serde_json::from_value(Value::Object(obj)).map_err(|_| "bad_verdict")
}

fn candidate_from_trace(v: &Value, pos: usize) -> Result<SmartCandidateInput, &'static str> {
    let cli = v
        .get("cli")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or("bad_candidate")?;
    let provider_id = v
        .get("providerId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or("bad_candidate")?;
    let index = v
        .get("index")
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or(pos);
    let model = v
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_string);
    let effort = v
        .get("effort")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .map(str::to_string);
    let provider_name = v
        .get("providerName")
        .and_then(Value::as_str)
        .unwrap_or(provider_id)
        .to_string();
    let guard_blocked_reason = v
        .get("guardBlockedReason")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    // The trace stores only the rounded effective remaining percent; rebuild the
    // single-window shape the quota-health scorer reads (`summary.usedPercentage`).
    let limit_entry = v
        .get("remainingPercent")
        .and_then(Value::as_f64)
        .map(|remaining| {
            let used = (100.0 - remaining).clamp(0.0, 100.0);
            json!({
                "fetchedAt": NOW_MS,
                "status": "ok",
                "summary": { "usedPercentage": used }
            })
        });
    let route_health = v
        .get("hardBlocked")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        .then(|| RouteHealthSignal {
            state: "cooling_down".to_string(),
            hard_blocked: true,
            ..RouteHealthSignal::healthy()
        });
    Ok(SmartCandidateInput {
        index,
        cli: cli.to_string(),
        provider_id: provider_id.to_string(),
        provider_name,
        enabled: v.get("enabled").and_then(Value::as_bool).unwrap_or(true),
        model,
        model_options: string_vec(v.get("modelOptions")),
        auto_model: v.get("autoModel").and_then(Value::as_bool).unwrap_or(false),
        effort,
        priority: v
            .get("priority")
            .and_then(Value::as_i64)
            .unwrap_or(index as i64 + 1),
        is_official: v
            .get("isOfficial")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        cli_available: true,
        limit_entry,
        guard_blocked_reason,
        in_flight_turns: 0,
        claude_workflow: None,
        route_health,
        blocked_models: string_vec(v.get("blockedModels")),
    })
}

/// Newer traces carry the whole previous turn; older ones only its model and tier.
fn previous_turn_from_trace(req: &serde_json::Map<String, Value>) -> Option<PreviousTurn> {
    if let Some(turn) = req
        .get("previousTurn")
        .filter(|v| v.is_object())
        .and_then(|v| serde_json::from_value::<PreviousTurn>(v.clone()).ok())
    {
        return Some(turn);
    }
    let model = req
        .get("previousModel")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let tier = req
        .get("previousTier")
        .and_then(Value::as_str)
        .and_then(parse_tier);
    (model.is_some() || tier.is_some()).then(|| PreviousTurn {
        model,
        tier,
        ..Default::default()
    })
}

fn parse_tier(raw: &str) -> Option<TaskTier> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "simple" => Some(TaskTier::Simple),
        "standard" => Some(TaskTier::Standard),
        "complex" => Some(TaskTier::Complex),
        "frontier" => Some(TaskTier::Frontier),
        _ => None,
    }
}

fn string_vec(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}
