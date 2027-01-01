use super::*;

pub(super) fn base_req(text: &str, candidates: Vec<SmartCandidateInput>) -> SmartSelectRequest {
    SmartSelectRequest {
        home_cli: "claude".to_string(),
        now_ms: 1_700_000_000_000.0,
        stale_after_ms: 300_000.0,
        task: TaskEvalInput {
            text: text.to_string(),
            ..Default::default()
        },
        candidates,
        attempted_provider_ids: vec![],
        sticky_cli: None,
        sticky_provider_id: None,
        sticky: true,
        prefer_max_quota: true,
        allow_auto_effort: true,
        allow_cross_cli: true,
        background_active: false,
        preference: SmartPreference::Balanced,
        sticky_hysteresis: DEFAULT_STICKY_HYSTERESIS,
        cross_cli_penalty: DEFAULT_CROSS_CLI_PENALTY,
    }
}

pub(super) fn mk_candidate(
    index: usize,
    cli: &str,
    id: &str,
    model: &str,
    used_pct: Option<f64>,
    reset_offset_ms: Option<f64>,
) -> SmartCandidateInput {
    let now = 1_700_000_000_000.0;
    let limit_entry = used_pct.map(|u| {
        let reset = reset_offset_ms
            .map(|off| now + off)
            .unwrap_or(now + 3.0 * 3_600_000.0);
        json!({
            "fetchedAt": now - 10_000.0,
            "status": "ok",
            "summary": {
                "windows": [{ "window": "5h", "usedPercent": u, "resetMs": reset }]
            }
        })
    });
    SmartCandidateInput {
        index,
        cli: cli.to_string(),
        provider_id: id.to_string(),
        provider_name: id.to_string(),
        enabled: true,
        model: Some(model.to_string()),
        model_options: vec![],
        auto_model: false,
        effort: None,
        priority: (index as i64) + 1,
        is_official: true,
        cli_available: true,
        limit_entry,
        guard_blocked_reason: None,
        in_flight_turns: 0,
        claude_workflow: None,
        route_health: None,
        blocked_models: Vec::new(),
    }
}

/// A line offering several generations of one tier defaults to the newest;
/// the older one is only a fallback when the line does not have the new one.
#[test]
fn newest_generation_of_a_tier_wins_when_the_line_offers_it() {
    let mut both = mk_candidate(0, "claude", "p-both", "claude-opus-4-6", Some(10.0), None);
    both.auto_model = true;
    both.model = None;
    both.model_options = vec![
        "claude-opus-4-6".to_string(),
        "claude-opus-5-5".to_string(),
        "claude-sonnet-4-6".to_string(),
        "claude-sonnet-5-5".to_string(),
    ];
    let hard =
        "重构这个支付模块的架构：拆分幂等、对账与退款三条链路，排查偶发的双扣 bug 并给出迁移方案";
    // Easy tasks land on the mid tier, hard ones on the top tier — both
    // times on the newest generation of that tier.
    for (text, expected) in [
        ("帮我翻译一下 Hello World", "claude-sonnet-5-5"),
        (hard, "claude-opus-5-5"),
    ] {
        let out = select_best(&base_req(text, vec![both.clone()]))
            .chosen
            .expect("a pick");
        assert_eq!(out.model.as_deref(), Some(expected), "{text}");
    }
    // Mid-tier demand lands on the newest sonnet, not on the previous one.
    let out = select_best(&base_req(
        "给这个函数补三处单元测试并修一个类型报错",
        vec![both.clone()],
    ))
    .chosen
    .expect("a pick");
    assert_eq!(out.model.as_deref(), Some("claude-sonnet-5-5"));

    // Control: a line that only has the previous generation is picked as before.
    let old_only = mk_candidate(0, "claude", "p-old", "claude-opus-4-6", Some(10.0), None);
    let out = select_best(&base_req(hard, vec![old_only]))
        .chosen
        .expect("a pick");
    assert_eq!(out.model.as_deref(), Some("claude-opus-4-6"));

    // Same for codex: the previous codex generation yields to the newest.
    let mut codex = mk_candidate(0, "codex", "p-codex", "gpt-5.2-codex", Some(10.0), None);
    codex.auto_model = true;
    codex.model = None;
    codex.model_options = vec!["gpt-5.2-codex".to_string(), "gpt-5.3-codex".to_string()];
    let out = select_best(&base_req(hard, vec![codex]))
        .chosen
        .expect("a pick");
    assert_eq!(out.model.as_deref(), Some("gpt-5.3-codex"));
}

/// DeepSeek retired V4-Pro in favour of V4.1-Flash, which its own
/// announcement calls ahead on performance, cost and speed. A line that lists
/// both, spelled the way a relay spells them, must land on Flash for any
/// task; a line that only has V4-Pro still gets it.
#[test]
fn deepseek_flash_is_chosen_over_the_older_v4_pro() {
    let hard =
        "重构这个支付模块的架构：拆分幂等、对账与退款三条链路，排查偶发的双扣 bug 并给出迁移方案";
    let mut both = mk_candidate(
        0,
        "claude",
        "p-deepseek",
        "DeepSeek-V4-pro",
        Some(10.0),
        None,
    );
    both.auto_model = true;
    both.model = None;
    both.model_options = vec![
        "DeepSeek-V4-pro".to_string(),
        "DeepSeek-V4-Flash".to_string(),
    ];
    for text in [
        "帮我翻译一下 Hello World",
        "给这个函数补三处单元测试并修一个类型报错",
        hard,
    ] {
        let out = select_best(&base_req(text, vec![both.clone()]))
            .chosen
            .expect("a pick");
        assert_eq!(out.model.as_deref(), Some("DeepSeek-V4-Flash"), "{text}");
    }
    // The relay's own spelling of the same release is just as good.
    let mut relay = both.clone();
    relay.model_options = vec![
        "deepseek-v4-pro".to_string(),
        "deepseek-v4.1-flash".to_string(),
    ];
    let out = select_best(&base_req(hard, vec![relay]))
        .chosen
        .expect("a pick");
    assert_eq!(out.model.as_deref(), Some("deepseek-v4.1-flash"));
    // Control: nothing newer on the line, so V4-Pro stays selectable.
    let old_only = mk_candidate(0, "claude", "p-old", "DeepSeek-V4-pro", Some(10.0), None);
    let out = select_best(&base_req(hard, vec![old_only]))
        .chosen
        .expect("a pick");
    assert_eq!(out.model.as_deref(), Some("DeepSeek-V4-pro"));
}

#[test]
fn waste_share_grows_with_cost_and_is_bounded() {
    assert_eq!(waste_cost_share(WASTE_FULL_COST), 1.0);
    assert_eq!(
        waste_cost_share(6.0),
        1.0,
        "dear models keep today's penalty"
    );
    assert_eq!(waste_cost_share(0.0), WASTE_MIN_SHARE);
    assert_eq!(waste_cost_share(-1.0), WASTE_MIN_SHARE);
    let mut last = 0.0;
    for cost in [0.2, 0.4, 0.7, 0.9, 1.0] {
        let share = waste_cost_share(cost);
        assert!(share >= last, "{cost}: {share} < {last}");
        last = share;
    }
    assert!((waste_cost_share(0.5) - 0.5).abs() < 1e-9);
}

/// The user's two DeepSeek lines: one pinned to V4-Pro in every slot, one on
/// the Flash release. For any kind of task the pool has to pick the Flash
/// line. It used to pick V4-Pro for easy work because Flash was charged for
/// being too strong, although it costs a third as much.
#[test]
fn the_flash_deepseek_line_beats_the_line_pinned_to_v4_pro() {
    let pinned = mk_candidate(0, "claude", "ds-pro", "DeepSeek-V4-pro", Some(10.0), None);
    let flash = mk_candidate(1, "claude", "ds-flash", "deepseek-flash", Some(10.0), None);
    let hard =
        "重构这个支付模块的架构：拆分幂等、对账与退款三条链路，排查偶发的双扣 bug 并给出迁移方案";
    for text in [
        "帮我翻译一下 Hello World",
        "给这个函数补三处单元测试并修一个类型报错",
        hard,
    ] {
        let out = select_best(&base_req(text, vec![pinned.clone(), flash.clone()]))
            .chosen
            .expect("a pick");
        assert_eq!(out.provider_id, "ds-flash", "{text}");
    }
}

/// The other side of the change: a dear frontier model is still charged for
/// doing easy work, so the pool does not hand it a translation.
#[test]
fn a_dear_frontier_model_is_still_penalised_for_easy_work() {
    let mut line = mk_candidate(0, "claude", "p-claude", "claude-opus-5-5", Some(10.0), None);
    line.auto_model = true;
    line.model = None;
    line.model_options = vec![
        "claude-opus-5-5".to_string(),
        "claude-sonnet-5-5".to_string(),
        "claude-haiku-5-5".to_string(),
    ];
    let easy = select_best(&base_req("帮我翻译一下 Hello World", vec![line.clone()]))
        .chosen
        .expect("a pick");
    assert_ne!(easy.model.as_deref(), Some("claude-opus-5-5"));
    // And the hard task still earns the top model.
    let hard =
        "重构这个支付模块的架构：拆分幂等、对账与退款三条链路，排查偶发的双扣 bug 并给出迁移方案";
    let out = select_best(&base_req(hard, vec![line]))
        .chosen
        .expect("a pick");
    assert_eq!(out.model.as_deref(), Some("claude-opus-5-5"));
}

/// Being cheap is not a free pass: a weak cheap model still loses a hard task
/// to a stronger one, because the deficit penalty is not scaled by cost.
#[test]
fn a_cheap_weak_model_does_not_win_a_hard_task() {
    let hard =
        "重构这个支付模块的架构：拆分幂等、对账与退款三条链路，排查偶发的双扣 bug 并给出迁移方案";
    let cheap_weak = mk_candidate(0, "claude", "p-nano", "gpt-5-nano", Some(10.0), None);
    let dear_strong = mk_candidate(1, "claude", "p-opus", "claude-opus-5-5", Some(10.0), None);
    let out = select_best(&base_req(hard, vec![cheap_weak, dear_strong]))
        .chosen
        .expect("a pick");
    assert_eq!(out.provider_id, "p-opus");
}

/// The official Codex catalog, as listed on a real account: every tier must
/// resolve to its newest generation, whatever the task.
#[test]
fn official_codex_catalog_always_resolves_to_the_newest_generation() {
    const LISTED: [&str; 11] = [
        "gpt-6.3-astra",
        "gpt-6.2-sol",
        "gpt-6.2-astra",
        "gpt-6.1-terra",
        "gpt-6.1-sol",
        "gpt-6-astra",
        "gpt-6-sol",
        "gpt-6-luna",
        "gpt-5.6-luna",
        "gpt-5.6-sol",
        "gpt-5.6-terra",
    ];
    let mut line = mk_candidate(
        0,
        "codex",
        "codex-official",
        "gpt-6.3-astra",
        Some(10.0),
        None,
    );
    line.auto_model = true;
    line.model = None;
    line.model_options = LISTED.iter().map(|s| s.to_string()).collect();
    let superseded = [
        "gpt-6.2-astra",
        "gpt-6-astra",
        "gpt-6.1-sol",
        "gpt-6-sol",
        "gpt-5.6-luna",
        "gpt-5.6-sol",
        "gpt-5.6-terra",
    ];
    for text in [
        "重构这个支付模块的架构：拆分幂等、对账与退款三条链路，排查偶发的双扣 bug 并给出迁移方案",
        "给这个函数补三处单元测试并修一个类型报错",
        "帮我翻译一下 Hello World",
        "把这个 CSV 的第二列改成日期格式",
    ] {
        let out = select_best(&base_req(text, vec![line.clone()]))
            .chosen
            .expect("a pick");
        let model = out.model.as_deref().expect("a model");
        assert!(!superseded.contains(&model), "{text} -> {model}");
    }
    // Hard work goes to the newest of the top tier.
    let out = select_best(&base_req(
        "重构这个支付模块的架构：拆分幂等、对账与退款三条链路，排查偶发的双扣 bug 并给出迁移方案",
        vec![line.clone()],
    ))
    .chosen
    .expect("a pick");
    assert_eq!(out.model.as_deref(), Some("gpt-6.3-astra"));

    // Same for Claude: the 4.7 / 4.8 / 5 releases sit between two table entries.
    let mut claude = mk_candidate(
        0,
        "claude",
        "claude-official",
        "claude-opus-5-5",
        Some(10.0),
        None,
    );
    claude.auto_model = true;
    claude.model = None;
    claude.model_options = [
        "claude-opus-4-6",
        "claude-opus-4-7",
        "claude-opus-4-8",
        "claude-opus-5",
        "claude-opus-5-5",
        "claude-sonnet-4-6",
        "claude-sonnet-5",
        "claude-sonnet-5-5",
        "claude-haiku-5-5",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    for text in [
        "重构这个支付模块的架构：拆分幂等、对账与退款三条链路，排查偶发的双扣 bug 并给出迁移方案",
        "给这个函数补三处单元测试并修一个类型报错",
        "帮我翻译一下 Hello World",
    ] {
        let out = select_best(&base_req(text, vec![claude.clone()]))
            .chosen
            .expect("a pick");
        let model = out.model.as_deref().expect("a model");
        assert!(
            ["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5"].contains(&model),
            "{text} -> {model}"
        );
    }
}

/// What the agy catalog listed on 2026-12-12: Gemini 4 in three tiers, one
/// concrete model per rung. Google calls Carbon its "most capable reasoning
/// model", Neon the fast frontier tier and Hydrogen the efficient one.
const AGY_MODELS: [&str; 11] = [
    "gemini-4-neon-low",
    "gemini-4-neon-medium",
    "gemini-4-neon-high",
    "gemini-4-neon-xhigh",
    "gemini-4-carbon-low",
    "gemini-4-carbon-medium",
    "gemini-4-carbon-high",
    "gemini-4-hydrogen-low",
    "gemini-4-hydrogen-medium",
    "gemini-4-hydrogen-high",
    "gemini-4-hydrogen-xhigh",
];

fn agy_line_with(models: &[&str]) -> SmartCandidateInput {
    let mut agy = mk_candidate(0, "agy", "agy-native:agy", models[1], Some(10.0), None);
    agy.auto_model = true;
    agy.model = None;
    agy.model_options = models.iter().map(|s| s.to_string()).collect();
    agy
}

fn agy_line() -> SmartCandidateInput {
    agy_line_with(&AGY_MODELS)
}

/// agy folds the reasoning level into the model id, so the level has to be
/// read off the id when scoring. Without that every rung of a model scored
/// the same and a hard task landed on whichever one was listed first.
#[test]
fn agy_rungs_in_the_model_id_are_scored_as_effort_levels() {
    // One model, four rungs: every candidate stays visible in the result.
    const NEON: [&str; 4] = [
        "gemini-4-neon-low",
        "gemini-4-neon-medium",
        "gemini-4-neon-high",
        "gemini-4-neon-xhigh",
    ];
    const HARD: &str =
        "重构这个支付模块的架构：拆分幂等、对账与退款三条链路，排查偶发的双扣 bug 并给出迁移方案";
    let mut req = base_req(HARD, vec![agy_line_with(&NEON)]);
    req.home_cli = "agy".to_string();
    let out = select_best(&req);
    let scored = |model: &str| {
        out.alternatives
            .iter()
            .chain(out.chosen.iter())
            .find(|pick| pick.model.as_deref() == Some(model))
            .map(|pick| pick.effective_intelligence)
            .expect("scored")
    };
    // Rungs of one model now score differently, in rung order.
    let (low, medium, high, xhigh) = (
        scored(NEON[0]),
        scored(NEON[1]),
        scored(NEON[2]),
        scored(NEON[3]),
    );
    assert!(
        low < medium && medium < high && high < xhigh,
        "{low} {medium} {high} {xhigh}"
    );
    // Hard work no longer lands on the lowest rung…
    let chosen = out.chosen.expect("a pick");
    assert_ne!(chosen.model.as_deref(), Some(NEON[0]));
    // …and the pick still carries no separate effort: these models must be
    // invoked without `--effort`.
    assert_eq!(chosen.effort, None);

    // Easy work stays on the cheap end instead of paying for a top rung.
    let mut req = base_req("帮我翻译一下 Hello World", vec![agy_line_with(&NEON)]);
    req.home_cli = "agy".to_string();
    let chosen = select_best(&req).chosen.expect("a pick");
    assert_eq!(chosen.model.as_deref(), Some(NEON[0]));
}

/// On the real catalog easy work goes to the efficient tier's lowest rung.
/// The table used to score Argon as a budget model (79), below Hydrogen,
/// although Google sells it at Carbon's price as a frontier reasoning model.
#[test]
fn agy_easy_work_lands_on_the_efficient_tier() {
    let mut req = base_req("帮我翻译一下 Hello World", vec![agy_line()]);
    req.home_cli = "agy".to_string();
    let chosen = select_best(&req).chosen.expect("a pick");
    assert_eq!(chosen.model.as_deref(), Some("gemini-4-hydrogen-low"));
}

/// The Aux evaluator leads the decision when it is configured, so its
/// candidate table has to tell agy's rungs apart too.
#[test]
fn aux_candidate_table_scores_agy_rungs_apart() {
    let specs = build_aux_candidate_specs(
        &[agy_line()],
        &LinePolicy::open(),
        1_700_000_000_000.0,
        300_000.0,
        true,
    );
    let models = &specs[0].models;
    let score = |model: &str| {
        models
            .iter()
            .find(|spec| spec.model == model)
            .map(|spec| spec.base_score)
            .expect("listed")
    };
    for [low, medium, high, xhigh] in [
        [
            "gemini-4-neon-low",
            "gemini-4-neon-medium",
            "gemini-4-neon-high",
            "gemini-4-neon-xhigh",
        ],
        [
            "gemini-4-hydrogen-low",
            "gemini-4-hydrogen-medium",
            "gemini-4-hydrogen-high",
            "gemini-4-hydrogen-xhigh",
        ],
    ] {
        let (a, b, c, d) = (score(low), score(medium), score(high), score(xhigh));
        assert!(a < b && b < c && c < d, "{a} {b} {c} {d}");
    }
    // Carbon takes no xhigh rung; the three tiers score apart as well.
    assert!(score("gemini-4-carbon-low") < score("gemini-4-carbon-high"));
    // No separate effort to choose from for these models.
    assert!(models.iter().all(|spec| spec.efforts.is_empty()));
}

/// Only agy encodes the rung in the id. Elsewhere a name that merely ends in
/// a level word is a model of its own and must keep its plain score.
#[test]
fn a_level_word_in_a_model_name_is_not_an_effort_outside_agy() {
    assert_eq!(
        intelligence_catalog::embedded_effort("qwen3.7-max"),
        Some("max"),
        "the helper itself is vendor-agnostic; callers gate it to agy"
    );
    let line = mk_candidate(0, "codex", "relay-qwen", "qwen3.7-max", Some(10.0), None);
    // No separate effort either, so the only thing that could move the score
    // is the "max" in the name.
    let mut req = base_req("帮我翻译一下 Hello World", vec![line]);
    req.allow_auto_effort = false;
    let out = select_best(&req);
    let chosen = out.chosen.expect("a pick");
    // The pick's score is the task-domain score; compare like with like.
    let domain = out.demand.domain.clone();
    let plain = intelligence_catalog::effective_score("qwen3.7-max", None, Some(&domain));
    let as_max = intelligence_catalog::effective_score("qwen3.7-max", Some("max"), Some(&domain));
    assert!(
        plain != as_max,
        "the two readings must differ for this check to mean anything"
    );
    assert_eq!(
        chosen.effective_intelligence,
        (plain * 10.0).round() / 10.0,
        "must be the model's own score, with no effort delta applied"
    );
}

/// Different tiers are never folded into one group: the pro model keeps
/// winning hard tasks even though the standard model scores close to it.
#[test]
fn different_tiers_are_not_treated_as_generations() {
    // The pro model belongs to the top tier (astra), the standard one to sol.
    assert_eq!(
        intelligence_catalog::tier_standing("gpt-5.4-pro").map(|(group, _)| group),
        Some("gpt-astra".to_string())
    );
    assert_eq!(
        intelligence_catalog::tier_standing("gpt-5.4").map(|(group, _)| group),
        Some("gpt-sol".to_string())
    );
    let mut line = mk_candidate(0, "codex", "p-gpt", "gpt-5.4", Some(10.0), None);
    line.auto_model = true;
    line.model = None;
    line.model_options = vec!["gpt-5.4".to_string(), "gpt-5.4-pro".to_string()];
    let out = select_best(&base_req(
        "重构这个支付模块的架构：拆分幂等、对账与退款三条链路，排查偶发的双扣 bug 并给出迁移方案",
        vec![line],
    ))
    .chosen
    .expect("a pick");
    assert_eq!(out.model.as_deref(), Some("gpt-5.4-pro"));
}

#[test]
fn simple_task_picks_lightweight_model_or_low_effort_while_complex_picks_strong() {
    let c_haiku = mk_candidate(0, "claude", "p-haiku", "claude-haiku-4-5", Some(10.0), None);
    let c_opus = mk_candidate(1, "claude", "p-opus", "claude-opus-4-6", Some(10.0), None);

    let simple = select_best(&base_req(
        "帮我翻译一下 Hello World",
        vec![c_haiku.clone(), c_opus.clone()],
    ));
    assert_eq!(simple.demand.tier, TaskTier::Simple);
    assert_eq!(simple.chosen.as_ref().unwrap().provider_id, "p-haiku");

    let complex = select_best(&base_req(
        "请帮我设计整个分布式锁与状态机重构方案，需要分析并发死锁和全部边界 case",
        vec![c_haiku, c_opus],
    ));
    assert!(matches!(
        complex.demand.tier,
        TaskTier::Complex | TaskTier::Frontier
    ));
    let pick = complex.chosen.as_ref().unwrap();
    assert_eq!(pick.provider_id, "p-opus");
    assert!(matches!(
        pick.effort.as_deref(),
        Some("high" | "max" | "medium")
    ));
}

#[test]
fn tight_quota_lowers_effort_before_downgrading_model_or_switches_to_roomier_account() {
    // 两个同型号账号：A 额度吃紧（7d 窗口剩 10% 且还要 5 天重置），B 额度宽裕（剩 85%）
    let now = 1_700_000_000_000.0;
    let mut a = mk_candidate(0, "claude", "acct-a", "claude-opus-4-6", None, None);
    a.limit_entry = Some(json!({
        "fetchedAt": now - 10_000.0,
        "status": "ok",
        "summary": { "windows": [{ "window": "1wk", "usedPercent": 90.0, "resetMs": now + 5.0 * 86_400_000.0 }] }
    }));
    let b = mk_candidate(1, "claude", "acct-b", "claude-opus-4-6", Some(15.0), None);

    let res = select_best(&base_req(
        "重构核心路由模块并分析并发边界",
        vec![a.clone(), b],
    ));
    assert_eq!(res.chosen.as_ref().unwrap().provider_id, "acct-b");

    // 若只有吃紧的 A 账号：复杂任务应避免选耗额最高的 max，降档到 low/medium/high
    let solo = select_best(&base_req("重构核心路由模块并分析并发边界", vec![a]));
    let solo_pick = solo.chosen.as_ref().unwrap();
    assert_ne!(solo_pick.effort.as_deref(), Some("max"));
}

#[test]
fn expiring_window_gets_use_it_or_lose_it_bonus_over_long_window() {
    let now = 1_700_000_000_000.0;
    // A：5h 窗口还有 40% 余量且 20 分钟后就重置 → 鼓励用掉
    let mut a = mk_candidate(0, "claude", "expiring-5h", "claude-sonnet-4-6", None, None);
    a.limit_entry = Some(json!({
        "fetchedAt": now - 10_000.0,
        "status": "ok",
        "summary": { "windows": [{ "window": "5h", "usedPercent": 60.0, "resetMs": now + 20.0 * 60_000.0 }] }
    }));
    // B：7d 窗口剩 35% 但还要 5 天重置 → 应该省着用
    let mut b = mk_candidate(1, "claude", "tight-7d", "claude-sonnet-4-6", None, None);
    b.limit_entry = Some(json!({
        "fetchedAt": now - 10_000.0,
        "status": "ok",
        "summary": { "windows": [{ "window": "1wk", "usedPercent": 65.0, "resetMs": now + 5.0 * 86_400_000.0 }] }
    }));

    let res = select_best(&base_req(
        "帮我写一个 JSON 校验工具函数并补上单测",
        vec![b, a],
    ));
    assert_eq!(res.chosen.as_ref().unwrap().provider_id, "expiring-5h");
}

#[test]
fn retry_escalation_upgrades_short_followup_and_avoids_weak_model() {
    let c_haiku = mk_candidate(0, "claude", "p-haiku", "claude-haiku-4-5", Some(10.0), None);
    let c_sonnet = mk_candidate(
        1,
        "claude",
        "p-sonnet",
        "claude-sonnet-4-6",
        Some(10.0),
        None,
    );
    let mut req = base_req("还是不对，有 bug", vec![c_haiku, c_sonnet]);
    req.task.turn_count = 2;
    let res = select_best(&req);
    assert!(res.demand.escalated_by_retry);
    assert!(matches!(
        res.demand.tier,
        TaskTier::Complex | TaskTier::Frontier
    ));
    assert_eq!(res.chosen.as_ref().unwrap().provider_id, "p-sonnet");
}

#[test]
fn agy_per_bucket_quota_keeps_gemini_available_when_claude_bucket_exhausted() {
    let now = 1_700_000_000_000.0;
    let mut agy = mk_candidate(0, "agy", "agy-native:agy", "claude-opus-5-5", None, None);
    agy.auto_model = true;
    agy.model_options = vec!["claude-opus-5-5".to_string(), "gemini-4-neon".to_string()];
    agy.limit_entry = Some(json!({
        "fetchedAt": now - 5_000.0,
        "status": "ok",
        "summary": {
            "groups": [
                { "name": "Claude and GPT models", "buckets": [{ "window": "5h", "remaining_fraction": 0.0, "resetMs": now + 3_600_000.0 }] },
                { "name": "Gemini Models", "buckets": [{ "window": "5h", "remaining_fraction": 0.9, "resetMs": now + 3_600_000.0 }] }
            ]
        }
    }));
    let mut req = base_req("分析复杂架构问题并给出迁移方案", vec![agy]);
    req.home_cli = "agy".to_string();
    let res = select_best(&req);
    let pick = res.chosen.expect("gemini bucket should remain usable");
    assert_eq!(pick.model.as_deref(), Some("gemini-4-neon"));
}

#[test]
fn agy_all_buckets_exhausted_respects_per_bucket_availability_and_reset_recovery() {
    let now = 1_700_000_000_000.0;
    let stale_after = 5.0 * 60_000.0;

    let partial = json!({
        "fetchedAt": now - 5_000.0,
        "status": "ok",
        "summary": {
            "groups": [
                { "name": "Claude and GPT models", "buckets": [{ "window": "5h", "remaining_fraction": 0.0, "resetMs": now + 3_600_000.0 }] },
                { "name": "Gemini Models", "buckets": [{ "window": "5h", "remaining_fraction": 0.85, "resetMs": now + 3_600_000.0 }] }
            ]
        }
    });
    assert!(!agy_all_buckets_exhausted(&partial, now, stale_after));

    let both_exhausted = json!({
        "fetchedAt": now - 5_000.0,
        "status": "ok",
        "summary": {
            "groups": [
                { "name": "Claude and GPT models", "buckets": [{ "window": "5h", "remaining_fraction": 0.0, "resetMs": now + 3_600_000.0 }] },
                { "name": "Gemini Models", "buckets": [{ "window": "weekly", "remaining_fraction": 0.0, "resetMs": now + 3_600_000.0 }] }
            ]
        }
    });
    assert!(agy_all_buckets_exhausted(&both_exhausted, now, stale_after));

    let claude_recovered = json!({
        "fetchedAt": now - 5_000.0,
        "status": "ok",
        "summary": {
            "groups": [
                { "name": "Claude and GPT models", "buckets": [{ "window": "5h", "remaining_fraction": 0.0, "resetMs": now - 1_000.0 }] },
                { "name": "Gemini Models", "buckets": [{ "window": "5h", "remaining_fraction": 0.0, "resetMs": now + 3_600_000.0 }] }
            ]
        }
    });
    assert!(!agy_all_buckets_exhausted(
        &claude_recovered,
        now,
        stale_after
    ));

    let stale_without_reset = json!({
        "fetchedAt": now - 600_000.0,
        "status": "ok",
        "summary": {
            "groups": [
                { "name": "Claude and GPT models", "buckets": [{ "window": "5h", "remaining_fraction": 0.0 }] },
                { "name": "Gemini Models", "buckets": [{ "window": "5h", "remaining_fraction": 0.0 }] }
            ]
        }
    });
    assert!(!agy_all_buckets_exhausted(
        &stale_without_reset,
        now,
        stale_after
    ));
    let claude_health = evaluate_quota_health(
        Some(&stale_without_reset),
        now,
        stale_after,
        Some("claude-opus-5-5"),
        "agy",
        true,
        0,
        None,
    );
    assert!(
        claude_health.usable,
        "stale AGY snapshot without a future reset timestamp must not permanently block routing"
    );
}

#[test]
fn cross_trust_switching_is_allowed_while_background_lock_is_enforced() {
    let mut official = mk_candidate(0, "claude", "off-1", "claude-sonnet-4-6", Some(10.0), None);
    official.is_official = true;
    let mut relay = mk_candidate(1, "claude", "relay-1", "claude-opus-5-5", Some(5.0), None);
    relay.is_official = false;
    let mut codex = mk_candidate(2, "codex", "codex-1", "gpt-5.4-pro", Some(5.0), None);
    codex.is_official = true;

    let mut req = base_req("从零设计完整架构并排查死锁", vec![official, relay, codex]);
    req.sticky_provider_id = Some("off-1".to_string());
    req.background_active = true;
    let res = select_best(&req);
    assert_eq!(res.chosen.as_ref().unwrap().provider_id, "relay-1");
    assert!(!res
        .skipped
        .iter()
        .any(|s| s.provider_id == "relay-1" && s.reason == "cross_trust_blocked"));
    assert!(res
        .skipped
        .iter()
        .any(|s| s.provider_id == "codex-1" && s.reason == "background_task_lane_locked"));
}

#[test]
fn multilingual_rules_evaluate_ja_ko_es_fr_de_prompts() {
    let ja_complex = evaluate_task(&TaskEvalInput {
        text: "分散システムのアーキテクチャ移行計画とデッドロック原因調査をお願い".to_string(),
        ..Default::default()
    });
    assert!(ja_complex.detected_languages.contains(&"ja".to_string()));
    assert!(matches!(
        ja_complex.tier,
        TaskTier::Complex | TaskTier::Frontier
    ));

    let ja_simple = evaluate_task(&TaskEvalInput {
        text: "これを一言で翻訳して".to_string(),
        ..Default::default()
    });
    assert_eq!(ja_simple.tier, TaskTier::Simple);

    let ko_complex = evaluate_task(&TaskEvalInput {
        text: "분산 시스템 아키텍처 리팩토링 및 데드락 원인 분석".to_string(),
        ..Default::default()
    });
    assert!(ko_complex.detected_languages.contains(&"ko".to_string()));
    assert!(matches!(
        ko_complex.tier,
        TaskTier::Complex | TaskTier::Frontier
    ));

    let fr_debug = evaluate_task(&TaskEvalInput {
        text: "Veuillez déboguer cette fuite mémoire et concevoir l'architecture".to_string(),
        ..Default::default()
    });
    assert!(fr_debug.detected_languages.contains(&"fr".to_string()));
    assert!(matches!(
        fr_debug.tier,
        TaskTier::Complex | TaskTier::Frontier
    ));

    let de_simple = evaluate_task(&TaskEvalInput {
        text: "Bitte kurz übersetzen: Guten Morgen".to_string(),
        ..Default::default()
    });
    assert!(de_simple.detected_languages.contains(&"de".to_string()));
    assert_eq!(de_simple.tier, TaskTier::Simple);
}

#[test]
fn jev_verdict_refines_task_difficulty_and_reuses_local_rules_on_failure() {
    let mut input = TaskEvalInput {
        text: "帮我整理一下这些内容".to_string(),
        ..Default::default()
    };
    let local = evaluate_task(&input);
    input.external_verdict = Some(jev_external_verdict(
        &serde_json::json!({"ok": true, "tierIndex": 1, "confidence": 0.95}),
        Some(120.0),
    ));
    let hybrid = evaluate_task(&input);
    assert_eq!(hybrid.source, "hybrid");
    assert_eq!(hybrid.latency_ms, Some(120.0));
    assert!(hybrid.complexity > local.complexity);
    input.external_verdict = Some(jev_external_verdict(
        &serde_json::json!({"ok": false, "code": "jev_timeout"}),
        Some(2500.0),
    ));
    let fallback = evaluate_task(&input);
    assert_eq!(fallback.source, "local_fallback");
    assert_eq!(fallback.fallback_reason.as_deref(), Some("jev_timeout"));
    assert_eq!(fallback.tier, local.tier);
    assert_eq!(fallback.complexity, local.complexity);
}

#[test]
fn aux_semantic_verdict_leads_decision_and_falls_back_cleanly() {
    // 1. Markdown 包裹 JSON 的严格解析
    let raw = "```json\n{\"tier\":\"complex\",\"domain\":\"architecture\",\"complexity\":78,\"confidence\":0.92,\"effortHint\":\"high\",\"escalatedByRetry\":false,\"reason\":\"涉及跨服务状态一致性设计\"}\n```";
    let verdict = parse_aux_eval_response(raw, Some(420.0)).expect("should parse aux json");
    assert!(verdict.ok);
    assert_eq!(verdict.source.as_deref(), Some("aux"));
    assert_eq!(verdict.tier, Some(TaskTier::Complex));
    assert_eq!(verdict.domain.as_deref(), Some("architecture"));
    assert_eq!(verdict.effort_hint.as_deref(), Some("high"));

    // 2. Aux 语义判定主导（即使表面文本不带英文/中文规则关键词）
    let demand = evaluate_task(&TaskEvalInput {
        text: "把这两套业务流合并一下，别丢老数据".to_string(),
        external_verdict: Some(verdict),
        ..Default::default()
    });
    assert_eq!(demand.source, "aux");
    assert_eq!(demand.tier, TaskTier::Complex);
    assert_eq!(demand.domain, "architecture");
    assert_eq!(demand.effort_hint.as_deref(), Some("high"));
    assert_eq!(demand.reason.as_deref(), Some("涉及跨服务状态一致性设计"));
    assert_eq!(demand.latency_ms, Some(420.0));
    assert!(demand.fallback_reason.is_none());

    // 3. 安全护栏：明确重试/纠错时，即使 Aux 误判 Simple 也不允许低于 Standard
    let weak_aux = parse_aux_eval_response(
        r#"{"tier":"simple","domain":"quick","complexity":20,"confidence":0.8,"reason":"短句"}"#,
        Some(210.0),
    )
    .unwrap();
    let guarded = evaluate_task(&TaskEvalInput {
        text: "还是不行，刚才报错了".to_string(),
        turn_count: 2,
        previous_failed: true,
        external_verdict: Some(weak_aux),
        ..Default::default()
    });
    assert_eq!(guarded.source, "aux");
    assert!(guarded.escalated_by_retry);
    assert_ne!(guarded.tier, TaskTier::Simple);

    // 4. Aux 超时/失败时无缝回退本地多语言规则并保留降级原因
    let fallback = evaluate_task(&TaskEvalInput {
        text: "从零设计高并发分布式事务架构".to_string(),
        external_verdict: Some(aux_fallback_verdict("aux_timeout", Some(2500.0))),
        ..Default::default()
    });
    assert_eq!(fallback.source, "local_fallback");
    assert_eq!(fallback.fallback_reason.as_deref(), Some("aux_timeout"));
    assert!(matches!(
        fallback.tier,
        TaskTier::Complex | TaskTier::Frontier
    ));

    // 5. 非法 JSON 拒绝解析
    assert!(parse_aux_eval_response("I think this is hard", None).is_err());
    assert!(parse_aux_eval_response("{\"reason\":\"missing tier\"}", None).is_err());

    // 6. 门控：只有首轮新会话的纯寒暄才免评估，正常问题交给 Aux
    assert_eq!(
        aux_gate(
            &TaskEvalInput {
                text: "你好".to_string(),
                ..Default::default()
            },
            None
        ),
        AuxGate::Skip
    );
    assert_eq!(
        aux_gate(
            &TaskEvalInput {
                text: "帮我看看这段代码为什么慢".to_string(),
                ..Default::default()
            },
            None
        ),
        AuxGate::Eval
    );
}

/// 回归：延续会话里的「继续」不得被当成寒暄判成简单任务。
///
/// 旧实现把「继续」写进短路词表，只看当前这一条消息的文本：一个正在延续
/// 复杂调试任务的「继续」被判成 simple，路由掉到了最弱的 flash 型号上。
#[test]
fn a_short_continuation_inherits_the_sessions_tier_instead_of_reading_as_small_talk() {
    let cont = TaskEvalInput {
        text: "继续".to_string(),
        turn_count: 7,
        context_tokens: 48_000,
        ..Default::default()
    };

    // 有上次档位锚点：继承，免调 Aux。
    assert_eq!(aux_gate(&cont, Some(TaskTier::Complex)), AuxGate::Inherit);
    let inherited = evaluate_task(&TaskEvalInput {
        external_verdict: Some(inherited_verdict(TaskTier::Complex)),
        ..cont.clone()
    });
    assert_eq!(inherited.tier, TaskTier::Complex);
    assert_eq!(inherited.source, "inherited");
    assert!(inherited.fallback_reason.is_none());

    // 无锚点但会话已有深度：交给 Aux，而不是本地按两个字符秒判。
    assert_eq!(aux_gate(&cont, None), AuxGate::Eval);

    // 首轮新会话里的「继续」仍是寒暄，免评估。
    assert_eq!(
        aux_gate(
            &TaskEvalInput {
                text: "继续".to_string(),
                ..Default::default()
            },
            None
        ),
        AuxGate::Skip
    );

    // 带附件/图片/代码块或上一轮失败的短消息一律送 Aux，不受门控短路。
    for probe in [
        TaskEvalInput {
            text: "继续".to_string(),
            attachment_count: 1,
            ..Default::default()
        },
        TaskEvalInput {
            text: "继续".to_string(),
            previous_failed: true,
            ..Default::default()
        },
    ] {
        assert_eq!(aux_gate(&probe, None), AuxGate::Eval);
    }
}

// 胶囊上点出的升/降档：需求整体挪一格，两端夹住，并在判定理由里留下痕迹。
#[test]
fn tier_nudge_shifts_demand_one_rung_and_clamps_at_edges() {
    fn one_up(tier: TaskTier) -> TaskTier {
        match tier {
            TaskTier::Simple => TaskTier::Standard,
            TaskTier::Standard => TaskTier::Complex,
            TaskTier::Complex | TaskTier::Frontier => TaskTier::Frontier,
        }
    }
    fn one_down(tier: TaskTier) -> TaskTier {
        match tier {
            TaskTier::Frontier => TaskTier::Complex,
            TaskTier::Complex => TaskTier::Standard,
            TaskTier::Standard | TaskTier::Simple => TaskTier::Simple,
        }
    }
    let text = "帮我整理一下这段会议纪要".to_string();
    let base = evaluate_task(&TaskEvalInput {
        text: text.clone(),
        ..Default::default()
    });
    let up = evaluate_task(&TaskEvalInput {
        text: text.clone(),
        tier_nudge: Some(TierNudge::Up),
        ..Default::default()
    });
    let down = evaluate_task(&TaskEvalInput {
        text,
        tier_nudge: Some(TierNudge::Down),
        ..Default::default()
    });
    assert_eq!(up.tier, one_up(base.tier));
    assert_eq!(down.tier, one_down(base.tier));
    assert!(up.required_score >= base.required_score);
    assert!(down.required_score <= base.required_score);
    if up.tier != base.tier {
        assert!(up
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("升档")));
    }
    if down.tier != base.tier {
        assert!(down
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("降档")));
    }
    assert_eq!(TierNudge::parse(Some(" UP ")), Some(TierNudge::Up));
    assert_eq!(TierNudge::parse(Some("down")), Some(TierNudge::Down));
    assert_eq!(TierNudge::parse(None), None);
}

#[test]
fn route_health_soft_penalizes_409_without_permanent_ban_and_injects_aux_context() {
    use crate::route_health::{FaultReport, RouteHealthLedger};

    let mut ledger = RouteHealthLedger::default();
    let t0 = 1_760_000_000_000.0;

    // 智谱返回 409 负载冲突
    ledger.record_failure(
        &FaultReport {
            cli: "claude".to_string(),
            provider_id: "zhipu".to_string(),
            provider_name: Some("智谱 GLM".to_string()),
            model: Some("glm-5".to_string()),
            http_status: Some(409),
            message: Some("409 Conflict: high concurrency".to_string()),
            ..Default::default()
        },
        t0,
    );

    let mut c_zhipu = mk_candidate(0, "claude", "zhipu", "claude-sonnet-4-6", Some(10.0), None);
    c_zhipu.provider_name = "智谱 GLM".to_string();
    c_zhipu.route_health =
        Some(ledger.evaluate_route("claude", "zhipu", Some("claude-sonnet-4-6"), t0 + 20_000.0));

    let mut c_backup = mk_candidate(1, "claude", "backup", "claude-sonnet-4-6", Some(15.0), None);
    c_backup.provider_name = "备用线路".to_string();
    c_backup.route_health =
        Some(ledger.evaluate_route("claude", "backup", Some("claude-sonnet-4-6"), t0 + 20_000.0));

    // 1. 冷却期内自动避让智谱，选健康备选线路，并在摘要中说明避让原因
    let mut req = base_req(
        "帮我写一个 Rust HTTP 客户端工具函数",
        vec![c_zhipu.clone(), c_backup.clone()],
    );
    req.sticky_provider_id = Some("zhipu".to_string());
    let picked = select_best(&req);
    assert_eq!(picked.chosen.as_ref().unwrap().provider_id, "backup");
    assert!(picked.reason_summary.contains("智谱 GLM"));

    // 2. Aux 上下文构建必须携带当前线路异常参考
    let (_, aux_user_prompt) = build_aux_eval_prompt(&TaskEvalInput {
        text: "帮我写一个 Rust HTTP 客户端工具函数".to_string(),
        route_health_notes: picked.health_notes.clone(),
        ..Default::default()
    });
    assert!(aux_user_prompt.contains("当前线路运行/异常参考"));
    assert!(aux_user_prompt.contains("智谱 GLM"));

    // 3. 冷却期内即使全池只剩智谱也不选它：硬排除优先于「有线路总比没有好」的兜底；
    //    冷却过后（半开探测期）恢复可选（绝不永久判死刑）。
    let only_zhipu = select_best(&base_req("帮我写一个工具函数", vec![c_zhipu.clone()]));
    assert!(only_zhipu.chosen.is_none());
    assert!(only_zhipu
        .skipped
        .iter()
        .any(|s| s.provider_id == "zhipu" && s.reason == "route_blocked"));

    c_zhipu.route_health = Some(ledger.evaluate_route(
        "claude",
        "zhipu",
        Some("claude-sonnet-4-6"),
        t0 + 10.0 * 60_000.0,
    ));
    let recovered = select_best(&base_req("帮我写一个工具函数", vec![c_zhipu, c_backup]));
    assert_eq!(recovered.chosen.as_ref().unwrap().provider_id, "zhipu");
}

fn hard_blocked_candidate(index: usize, cli: &str, id: &str, model: &str) -> SmartCandidateInput {
    let mut c = mk_candidate(index, cli, id, model, Some(10.0), None);
    c.route_health = Some(RouteHealthSignal {
        state: "cooling_down".to_string(),
        hard_blocked: true,
        block_reason: Some("model unsupported".to_string()),
        penalty: 20.0,
        ..Default::default()
    });
    c
}

/// A hard-blocked line is skipped outright, never merely down-weighted.
#[test]
fn hard_blocked_route_is_excluded_and_the_healthy_line_is_chosen() {
    let blocked = hard_blocked_candidate(0, "claude", "blocked", "claude-sonnet-4-6");
    let healthy = mk_candidate(
        1,
        "claude",
        "healthy",
        "claude-sonnet-4-6",
        Some(10.0),
        None,
    );
    let picked = select_best(&base_req(
        "帮我写一个 Rust HTTP 客户端工具函数",
        vec![blocked, healthy],
    ));
    assert_eq!(
        picked.chosen.as_ref().expect("a pick").provider_id,
        "healthy"
    );
    assert!(picked
        .skipped
        .iter()
        .any(|s| s.provider_id == "blocked" && s.reason == "route_blocked"));
}

/// No healthy alternative means no pick: the pool must surface exhaustion
/// instead of quietly falling back to the blocked line.
#[test]
fn a_sole_hard_blocked_route_yields_no_choice() {
    let blocked = hard_blocked_candidate(0, "claude", "only", "claude-sonnet-4-6");
    let picked = select_best(&base_req(
        "帮我写一个 Rust HTTP 客户端工具函数",
        vec![blocked],
    ));
    assert!(picked.chosen.is_none());
    assert!(picked
        .skipped
        .iter()
        .any(|s| s.provider_id == "only" && s.reason == "route_blocked"));
}

/// A short cooldown that is not a hard block keeps the old soft-penalty
/// behaviour: still selectable when it is all the pool has.
#[test]
fn soft_cooling_route_is_still_selectable() {
    let mut cooling = mk_candidate(
        0,
        "claude",
        "cooling",
        "claude-sonnet-4-6",
        Some(10.0),
        None,
    );
    cooling.route_health = Some(RouteHealthSignal {
        state: "cooling_down".to_string(),
        penalty: 20.0,
        ..Default::default()
    });
    let picked = select_best(&base_req("帮我写一个工具函数", vec![cooling]));
    assert_eq!(
        picked.chosen.as_ref().expect("a pick").provider_id,
        "cooling"
    );
    assert!(picked.skipped.is_empty());
}

/// The Aux candidate table must not advertise a line the pool rejects.
#[test]
fn aux_candidate_specs_omit_hard_blocked_routes() {
    let blocked = hard_blocked_candidate(0, "claude", "blocked", "claude-sonnet-4-6");
    let healthy = mk_candidate(
        1,
        "claude",
        "healthy",
        "claude-sonnet-4-6",
        Some(10.0),
        None,
    );
    let specs = build_aux_candidate_specs(
        &[blocked, healthy],
        &LinePolicy::open(),
        1_700_000_000_000.0,
        300_000.0,
        true,
    );
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0].provider_id, "healthy");
}

/// An Aux verdict naming an excluded line cannot match any scored entry, so
/// selection falls back to the local best instead of the blocked route.
#[test]
fn aux_verdict_on_hard_blocked_route_falls_back_to_rule_pick() {
    let blocked = hard_blocked_candidate(0, "claude", "blocked", "claude-sonnet-4-6");
    let healthy = mk_candidate(
        1,
        "claude",
        "healthy",
        "claude-sonnet-4-6",
        Some(10.0),
        None,
    );
    let mut req = base_req(
        "帮我写一个 Rust HTTP 客户端工具函数",
        vec![blocked, healthy],
    );
    req.task.external_verdict = Some(ExternalVerdict {
        ok: true,
        source: Some("aux".to_string()),
        selected_candidate_index: Some(0),
        selected_provider_id: Some("blocked".to_string()),
        selected_cli: Some("claude".to_string()),
        ..Default::default()
    });
    let picked = select_best(&req);
    assert_eq!(
        picked.chosen.as_ref().expect("a pick").provider_id,
        "healthy"
    );
}

fn auto_line_with(index: usize, id: &str, models: &[&str]) -> SmartCandidateInput {
    let mut c = mk_candidate(index, "claude", id, models[0], Some(10.0), None);
    c.auto_model = true;
    c.model = None;
    c.model_options = models.iter().map(|s| s.to_string()).collect();
    c
}

/// A model-level block removes only that model; the line's other models stay
/// pickable. Matching is trimmed and case-insensitive.
#[test]
fn blocked_model_is_skipped_but_the_rest_of_the_line_stays_usable() {
    let mut line = auto_line_with(0, "volcano", &["claude-opus-5-5", "claude-sonnet-5-5"]);
    line.blocked_models = vec![" CLAUDE-OPUS-5-5 ".to_string()];
    let hard =
        "重构这个支付模块的架构：拆分幂等、对账与退款三条链路，排查偶发的双扣 bug 并给出迁移方案";
    let picked = select_best(&base_req(hard, vec![line]));
    let chosen = picked.chosen.expect("a pick");
    assert_eq!(chosen.model.as_deref(), Some("claude-sonnet-5-5"));
    assert!(!picked
        .skipped
        .iter()
        .any(|s| s.provider_id == "volcano" && s.reason == "route_blocked"));
}

/// When every model of a line is blocked, the line is excluded as a whole —
/// for auto-expanded lines and for a fixed single-model line alike.
#[test]
fn a_line_with_every_model_blocked_is_skipped_as_route_blocked() {
    let mut auto = auto_line_with(0, "volcano", &["claude-opus-5-5", "claude-sonnet-5-5"]);
    auto.blocked_models = vec![
        "claude-opus-5-5".to_string(),
        "claude-sonnet-5-5".to_string(),
    ];
    let picked = select_best(&base_req("帮我写一个工具函数", vec![auto]));
    assert!(picked.chosen.is_none());
    assert!(picked
        .skipped
        .iter()
        .any(|s| s.provider_id == "volcano" && s.reason == "route_blocked"));

    let mut fixed = mk_candidate(1, "claude", "fixed", "claude-sonnet-4-6", Some(10.0), None);
    fixed.blocked_models = vec!["claude-sonnet-4-6".to_string()];
    let picked = select_best(&base_req("帮我写一个工具函数", vec![fixed]));
    assert!(picked.chosen.is_none());
    assert!(picked
        .skipped
        .iter()
        .any(|s| s.provider_id == "fixed" && s.reason == "route_blocked"));
}

/// Older payloads without `blockedModels` still parse (absent = empty).
#[test]
fn legacy_json_without_blocked_models_parses() {
    let parsed: SmartSelectRequest = crate::json_lenient::from_str(
        r#"{
            "homeCli": "claude",
            "nowMs": 1700000000000.0,
            "task": {},
            "candidates": [{
                "index": 0,
                "cli": "claude",
                "providerId": "legacy",
                "model": "claude-sonnet-4-6"
            }]
        }"#,
    )
    .expect("legacy json parses");
    assert!(parsed.candidates[0].blocked_models.is_empty());
    let picked = select_best(&parsed);
    assert_eq!(picked.chosen.expect("a pick").provider_id, "legacy");
}

/// The Aux table drops a blocked model but keeps the line's other models.
#[test]
fn aux_candidate_specs_omit_blocked_models_but_keep_the_line() {
    let mut line = auto_line_with(0, "volcano", &["claude-opus-5-5", "claude-sonnet-5-5"]);
    line.blocked_models = vec!["claude-opus-5-5".to_string()];
    let specs = build_aux_candidate_specs(
        &[line],
        &LinePolicy::open(),
        1_700_000_000_000.0,
        300_000.0,
        true,
    );
    assert_eq!(specs.len(), 1);
    let models: Vec<&str> = specs[0].models.iter().map(|m| m.model.as_str()).collect();
    assert!(models.contains(&"claude-sonnet-5-5"));
    assert!(!models.contains(&"claude-opus-5-5"));
}

#[test]
fn aux_prompt_embeds_custom_rules_and_marks_relay_lines() {
    let mut relay = mk_candidate(
        0,
        "claude",
        "relay-1",
        "claude-sonnet-4-6",
        Some(60.0),
        None,
    );
    relay.is_official = false;
    relay.provider_name = "EronMind 中转 · 远程共享".to_string();
    let mut borrowed = mk_candidate(
        1,
        "claude",
        "borrowed-1",
        "claude-opus-5-5",
        Some(80.0),
        None,
    );
    borrowed.is_official = false;
    borrowed.provider_name = "Claude 账号 · demo@example.com · 远程共享".to_string();
    let mut official = mk_candidate(2, "claude", "off-1", "claude-sonnet-4-6", Some(60.0), None);
    official.is_official = true;
    let mut domestic = mk_candidate(3, "claude", "glm-1", "glm-5.4", Some(90.0), None);
    domestic.is_official = false;
    domestic.provider_name = "Zhipu GLM".to_string();
    let specs = build_aux_candidate_specs(
        &[relay, borrowed, official, domestic],
        &LinePolicy::open(),
        1_700_000_000_000.0,
        300_000.0,
        true,
    );
    let mk_input = |rules: Option<&str>| TaskEvalInput {
        text: "帮我写一个函数".to_string(),
        candidate_catalog: specs.clone(),
        custom_rules: rules.map(str::to_string),
        ..Default::default()
    };
    let (sys, user) = build_aux_eval_prompt(&mk_input(Some("  优先用完中转站额度  ")));
    assert!(sys.contains("最高优先级约束"));
    assert!(sys.contains("强制覆盖"));
    assert!(sys.contains("<custom_rules>\n优先用完中转站额度\n</custom_rules>"));
    assert!(user.contains("type=中转站"));
    assert!(user.contains("type=借道共享账号"));
    assert!(user.contains("type=官方账号"));
    assert!(user.contains("type=第三方直连"));
    let (sys_none, _) = build_aux_eval_prompt(&mk_input(None));
    assert!(!sys_none.contains("custom_rules"));
    let (sys_blank, _) = build_aux_eval_prompt(&mk_input(Some("   ")));
    assert!(!sys_blank.contains("custom_rules"));

    // 候选超过 24 条时不应截断排在后面的跨 CLI 候选（如 agy / codex）
    let mut many: Vec<SmartCandidateInput> = (0..26)
        .map(|i| {
            mk_candidate(
                i,
                "claude",
                &format!("c-{i}"),
                "claude-sonnet-5-5",
                Some(70.0),
                None,
            )
        })
        .collect();
    let mut agy = mk_candidate(
        26,
        "agy",
        "agy-native:agy",
        "gemini-4-neon-high",
        Some(85.0),
        None,
    );
    agy.provider_name = "Antigravity · panwenye007 · SSH 借用".to_string();
    agy.is_official = false;
    many.push(agy);
    let many_specs = build_aux_candidate_specs(
        &many,
        &LinePolicy::open(),
        1_700_000_000_000.0,
        300_000.0,
        true,
    );
    assert!(
        many_specs
            .iter()
            .any(|s| s.cli == "agy" && s.provider_id == "agy-native:agy"),
        "agy candidate beyond index 24 must still appear in Aux candidate catalog"
    );

    // allow_cross_cli=true 时，Aux 直选 agy / codex 必须原样生效
    let cross_req = SmartSelectRequest {
        home_cli: "claude".to_string(),
        now_ms: 1_700_000_000_000.0,
        stale_after_ms: 300_000.0,
        task: TaskEvalInput {
            text: "实现新模块".to_string(),
            external_verdict: Some(ExternalVerdict {
                ok: true,
                source: Some("aux".to_string()),
                tier: Some(TaskTier::Complex),
                selected_candidate_index: Some(26),
                selected_provider_id: Some("agy-native:agy".to_string()),
                selected_cli: Some("agy".to_string()),
                selected_model: Some("gemini-4-neon-high".to_string()),
                reason: Some("按自定义规则次选 agy 借道 neon".to_string()),
                ..Default::default()
            }),
            ..Default::default()
        },
        candidates: many,
        attempted_provider_ids: vec![],
        sticky_cli: Some("claude".to_string()),
        sticky_provider_id: None,
        sticky: true,
        prefer_max_quota: true,
        allow_auto_effort: true,
        allow_cross_cli: true,
        background_active: false,
        preference: SmartPreference::Quality,
        sticky_hysteresis: DEFAULT_STICKY_HYSTERESIS,
        cross_cli_penalty: DEFAULT_CROSS_CLI_PENALTY,
    };
    let cross_res = select_best(&cross_req);
    assert!(cross_res.ai_direct_picked);
    let picked = cross_res.chosen.expect("should pick agy");
    assert_eq!(picked.cli, "agy");
    assert_eq!(picked.provider_id, "agy-native:agy");
    assert_eq!(picked.model.as_deref(), Some("gemini-4-neon-high"));

    // 缓存指纹必须随规则变化
    let fp_a = aux_catalog_fingerprint(&specs, None, Some("规则A"));
    let fp_b = aux_catalog_fingerprint(&specs, None, Some("规则B"));
    let fp_none = aux_catalog_fingerprint(&specs, None, None);
    assert_ne!(fp_a, fp_b);
    assert_ne!(fp_a, fp_none);
    assert_eq!(fp_none, aux_catalog_fingerprint(&specs, None, Some("  ")));

    assert_eq!(clean_custom_rules("  "), None);
    assert_eq!(
        clean_custom_rules(&"字".repeat(MAX_CUSTOM_RULES_CHARS + 50))
            .unwrap()
            .chars()
            .count(),
        MAX_CUSTOM_RULES_CHARS
    );
}

#[test]
fn aux_prompt_carries_model_and_effort_tables_and_select_best_honors_ai_direct_pick() {
    let mut c_claude = mk_candidate(
        0,
        "claude",
        "p-claude",
        "claude-sonnet-4-6",
        Some(20.0),
        None,
    );
    c_claude.auto_model = true;
    c_claude.model_options = vec![
        "claude-haiku-4-5".to_string(),
        "claude-sonnet-4-6".to_string(),
        "claude-opus-4-6".to_string(),
    ];
    c_claude.effort = Some("auto".to_string());

    let mut c_codex = mk_candidate(1, "codex", "p-codex", "gpt-5.4", Some(15.0), None);
    c_codex.auto_model = true;
    c_codex.model_options = vec!["gpt-5.4".to_string(), "gpt-5.4-mini".to_string()];
    c_codex.effort = Some("auto".to_string());

    let cands = vec![c_claude.clone(), c_codex.clone()];
    let specs = build_aux_candidate_specs(
        &cands,
        &LinePolicy::open(),
        1_700_000_000_000.0,
        300_000.0,
        true,
    );
    assert_eq!(specs.len(), 2);
    let (sys_prompt, user_prompt) = build_aux_eval_prompt(&TaskEvalInput {
        text: "帮我做一个中等难度的协议重构".to_string(),
        candidate_catalog: specs,
        preference: Some(SmartPreference::Balanced),
        ..Default::default()
    });
    assert!(sys_prompt.contains("selectedModel"));
    assert!(sys_prompt.contains("selectedEffort"));
    assert!(sys_prompt.contains("推理强度参考"));
    assert!(user_prompt.contains("可用线路与模型/强度表"));
    assert!(user_prompt.contains("claude-opus-4-6"));
    assert!(user_prompt.contains("gpt-5.4"));
    assert!(user_prompt.contains("efforts:["));

    // AI 直接决定线路、模型与 effort，select_best 必须直接尊重合法的 AI 选型
    let verdict = parse_aux_eval_response(
        r#"{"tier":"complex","domain":"coding","complexity":72,"confidence":0.93,"selectedCandidateIndex":1,"selectedProviderId":"p-codex","selectedCli":"codex","selectedModel":"gpt-5.4","selectedEffort":"high","reason":"Codex 额度更宽裕且适合代码重构"}"#,
        Some(310.0),
    )
    .expect("should parse direct AI selection");
    assert_eq!(verdict.selected_provider_id.as_deref(), Some("p-codex"));
    assert_eq!(verdict.selected_model.as_deref(), Some("gpt-5.4"));
    assert_eq!(verdict.selected_effort.as_deref(), Some("high"));

    let mut req = base_req("帮我做一个中等难度的协议重构", cands.clone());
    req.task.external_verdict = Some(verdict);
    let res = select_best(&req);
    let pick = res.chosen.expect("should pick AI direct choice");
    assert_eq!(pick.provider_id, "p-codex");
    assert_eq!(pick.model.as_deref(), Some("gpt-5.4"));
    assert_eq!(pick.effort.as_deref(), Some("high"));
    assert!(res.reason_summary.contains("AI 直选"));

    // 硬护栏：若 AI 选中的线路已耗尽，必须拒绝并回退到可用候选
    let mut c_exhausted = c_codex;
    c_exhausted.guard_blocked_reason = Some("quota_exhausted".to_string());
    let mut guarded_req = base_req("帮我做一个中等难度的协议重构", vec![c_claude, c_exhausted]);
    guarded_req.task.external_verdict = req.task.external_verdict;
    let guarded_res = select_best(&guarded_req);
    assert_eq!(guarded_res.chosen.as_ref().unwrap().provider_id, "p-claude");
    assert!(!guarded_res.ai_direct_picked);
    assert!(guarded_res
        .ai_direct_rejected_reason
        .as_deref()
        .is_some_and(|r| r.contains("p-codex")));
}

#[test]
fn build_routing_trace_captures_request_evaluator_and_scoring_details() {
    let mut c_claude = mk_candidate(
        0,
        "claude",
        "p-claude",
        "claude-sonnet-4-6",
        Some(30.0),
        None,
    );
    c_claude.auto_model = true;
    c_claude.model_options = vec![
        "claude-sonnet-4-6".to_string(),
        "claude-opus-4-6".to_string(),
    ];
    let mut c_blocked = mk_candidate(1, "claude", "p-blocked", "deepseek-flash", Some(10.0), None);
    c_blocked.guard_blocked_reason = Some("quota_exhausted".to_string());

    let mut verdict = parse_aux_eval_response(
        r#"{"tier":"complex","domain":"coding","complexity":76,"confidence":0.9,"selectedCandidateIndex":0,"selectedProviderId":"p-claude","selectedCli":"claude","selectedModel":"claude-opus-4-6","selectedEffort":"high","reason":"复杂重构需高智能模型"}"#,
        Some(420.0),
    )
    .expect("should parse aux verdict");
    verdict.evaluator_model = Some("deepseek-v4-flash".to_string());
    if let Some(tr) = verdict.trace.as_mut() {
        tr.model = Some("deepseek-v4-flash".to_string());
        tr.system_prompt = Some("SYS_PROMPT".to_string());
        tr.user_prompt = Some("USER_PROMPT".to_string());
        tr.timeout_ms = Some(2500);
        tr.max_tokens = Some(2048);
    }

    let mut req = base_req("重构多模块状态机", vec![c_claude, c_blocked]);
    req.task.external_verdict = Some(verdict);
    let res = select_best(&req);
    let trace = build_routing_trace(&req, &res, Some("优先用官方 Claude"));

    assert_eq!(trace["version"], 1);
    assert_eq!(trace["request"]["promptText"], "重构多模块状态机");
    assert_eq!(trace["request"]["customRules"], "优先用官方 Claude");
    assert_eq!(trace["request"]["candidateCount"], 2);
    assert_eq!(trace["evaluator"]["evaluator"], "aux");
    assert_eq!(trace["evaluator"]["model"], "deepseek-v4-flash");
    assert_eq!(trace["evaluator"]["systemPrompt"], "SYS_PROMPT");
    assert_eq!(trace["evaluator"]["userPrompt"], "USER_PROMPT");
    assert!(trace["evaluator"]["rawResponse"]
        .as_str()
        .is_some_and(|s| s.contains("claude-opus-4-6")));
    assert_eq!(trace["evaluator"]["parsedVerdict"]["tier"], "complex");
    assert_eq!(trace["response"]["decisionMode"], "ai_direct");
    assert_eq!(trace["response"]["aiDirectPicked"], true);
    assert_eq!(trace["response"]["chosen"]["providerId"], "p-claude");
    assert_eq!(trace["response"]["chosen"]["model"], "claude-opus-4-6");
    assert_eq!(
        trace["response"]["skipped"].as_array().map(|a| a.len()),
        Some(1)
    );
    assert_eq!(trace["response"]["skipped"][0]["providerId"], "p-blocked");
}

#[test]
fn aux_candidate_specs_only_expose_frontier_models_and_fall_back_when_blocked() {
    let mut relay = mk_candidate(
        0,
        "claude",
        "relay-claude",
        "claude-opus-5[1m]",
        Some(20.0),
        None,
    );
    relay.auto_model = true;
    relay.model_options = vec![
        "claude-opus-5[1m]",
        "claude-opus-5-5",
        "claude-opus-5",
        "claude-opus-4-8[1m]",
        "claude-opus-4-8",
        "claude-sonnet-5-5",
        "claude-sonnet-5",
        "claude-sonnet-4-6[1m]",
        "claude-sonnet-4-6",
        "claude-fable-5-2",
        "claude-fable-5-1",
        "claude-fable-5",
        "claude-haiku-5-5",
        "claude-haiku-4-5",
    ]
    .into_iter()
    .map(String::from)
    .collect();

    let specs = build_aux_candidate_specs(
        &[relay.clone()],
        &LinePolicy::open(),
        1_700_000_000_000.0,
        300_000.0,
        true,
    );
    assert_eq!(specs.len(), 1);
    let exposed: Vec<&str> = specs[0].models.iter().map(|m| m.model.as_str()).collect();
    assert_eq!(
        exposed,
        vec![
            "claude-opus-5-5",
            "claude-sonnet-5-5",
            "claude-fable-5-2",
            "claude-haiku-5-5"
        ],
        "only frontier generation per tier should reach Aux: {exposed:?}"
    );

    // 若 Aux 仍误报已淘汰的 claude-opus-5[1m]，硬护栏候选池不包含它，应拒绝直选并改落前沿模型
    let stale_verdict = parse_aux_eval_response(
        r#"{"tier":"complex","domain":"coding","complexity":75,"confidence":0.9,"selectedCandidateIndex":0,"selectedProviderId":"relay-claude","selectedCli":"claude","selectedModel":"claude-opus-5[1m]","selectedEffort":"medium","reason":"旧代测试"}"#,
        Some(120.0),
    )
    .unwrap();
    let mut req = base_req("重构前端路由状态机", vec![relay.clone()]);
    req.task.external_verdict = Some(stale_verdict);
    let res = select_best(&req);
    assert!(!res.ai_direct_picked);
    assert!(res.ai_direct_rejected_reason.is_some());
    let chosen_model = res
        .chosen
        .as_ref()
        .and_then(|p| p.model.as_deref())
        .unwrap();
    assert!(
        [
            "claude-opus-5-5",
            "claude-sonnet-5-5",
            "claude-fable-5-2",
            "claude-haiku-5-5"
        ]
        .contains(&chosen_model),
        "fallback pick must also be a frontier model, got {chosen_model}"
    );

    // 当 claude-opus-5-5 被硬阻断时，claude-opus-5[1m] / claude-opus-5 自动补位为该档兜底
    let mut blocked_relay = relay;
    blocked_relay.blocked_models = vec!["claude-opus-5-5".to_string()];
    let fallback_specs = build_aux_candidate_specs(
        &[blocked_relay],
        &LinePolicy::open(),
        1_700_000_000_000.0,
        300_000.0,
        true,
    );
    let fallback_exposed: Vec<&str> = fallback_specs[0]
        .models
        .iter()
        .map(|m| m.model.as_str())
        .collect();
    assert!(!fallback_exposed.contains(&"claude-opus-5-5"));
    assert!(
        fallback_exposed.contains(&"claude-opus-5[1m]")
            || fallback_exposed.contains(&"claude-opus-5")
    );
    assert!(fallback_exposed.contains(&"claude-sonnet-5-5"));
    assert!(fallback_exposed.contains(&"claude-haiku-5-5"));
}

#[test]
fn aux_engine_is_decoupled_from_local_keywords_and_local_utility_scoring() {
    // 1. Aux 成功时完全跳过本地词表检测，不被本地 retry_phrases 暗改 tier/effortHint
    let aux_simple = parse_aux_eval_response(
        r#"{"tier":"simple","domain":"quick","complexity":25,"confidence":0.91,"effortHint":"low","escalatedByRetry":false,"selectedCandidateIndex":0,"selectedProviderId":"p-cn","selectedCli":"claude","selectedModel":"deepseek-flash","selectedEffort":null,"reason":"简单问答按规则走国产模型"}"#,
        Some(180.0),
    )
    .unwrap();
    let demand = evaluate_task(&TaskEvalInput {
        text: "刚才不对，帮我翻译一下这句话".to_string(),
        turn_count: 2,
        previous_failed: false,
        external_verdict: Some(aux_simple.clone()),
        ..Default::default()
    });
    assert_eq!(demand.source, "aux");
    assert_eq!(demand.tier, TaskTier::Simple);
    assert_eq!(demand.effort_hint.as_deref(), Some("low"));
    assert!(!demand.escalated_by_retry);
    assert!(
        demand.detected_languages.is_empty(),
        "Aux branch must not run local language/keyword detection"
    );

    // 2. Aux 直选命中合法池时，不运行本地效用公式（不生成本地 alternatives，不造假 utility 分）
    let c_cn = mk_candidate(0, "claude", "p-cn", "deepseek-flash", Some(10.0), None);
    let c_opus = mk_candidate(1, "claude", "p-opus", "claude-opus-5-5", Some(10.0), None);
    let mut req = base_req("翻译 Hello", vec![c_cn, c_opus]);
    req.task.external_verdict = Some(aux_simple);
    let res = select_best(&req);
    assert!(res.ai_direct_picked);
    assert!(
        res.alternatives.is_empty(),
        "ai_direct pick must not attach local-formula alternatives"
    );
    assert_eq!(res.chosen.as_ref().unwrap().provider_id, "p-cn");
    assert_eq!(res.chosen.as_ref().unwrap().utility, 0.0);

    // 3. 配了 custom_rules 的首轮短消息（你好/继续）以及带 tier_nudge 的消息都必须走 Aux
    assert_eq!(
        aux_gate(
            &TaskEvalInput {
                text: "你好".to_string(),
                custom_rules: Some("最简单任务优先用国产模型".to_string()),
                ..Default::default()
            },
            None
        ),
        AuxGate::Eval
    );
    assert_eq!(
        aux_gate(
            &TaskEvalInput {
                text: "继续".to_string(),
                tier_nudge: Some(TierNudge::Up),
                ..Default::default()
            },
            Some(TaskTier::Standard)
        ),
        AuxGate::Eval
    );

    // 4. tier_nudge 注入 Aux prompt 且强制破 24h 锁，并透传上一轮模型/档位基线防止原地踏步
    let (sys, usr) = build_aux_eval_prompt(&TaskEvalInput {
        text: "改个按钮样式".to_string(),
        tier_nudge: Some(TierNudge::Up),
        previous_turn: Some(PreviousTurn {
            model: Some("claude-sonnet-5-5".to_string()),
            tier: Some(TaskTier::Standard),
            ..Default::default()
        }),
        ..Default::default()
    });
    assert!(sys.contains("升一档"));
    assert!(sys.contains("claude-sonnet-5-5"));
    assert!(sys.contains("下限基线"));
    assert!(usr.contains("tierNudge=up"));
    assert!(usr.contains("上一轮："));
    assert!(usr.contains("model=claude-sonnet-5-5"));
    assert!(usr.contains("tier=standard"));
    assert!(should_break_cache_lock(
        "改个按钮样式",
        1,
        Some(TierNudge::Up),
        false
    ));
    assert!(should_break_cache_lock("改个按钮样式", 1, None, true));
    assert!(!should_break_cache_lock("改个按钮样式", 1, None, false));

    // 5. 本地回退升档时以 max(当前评估档位, previous_tier) 为基线升一格
    let baseline_up = evaluate_task(&TaskEvalInput {
        text: "可以，你先拿一个以前上过的品试试".to_string(),
        tier_nudge: Some(TierNudge::Up),
        previous_turn: Some(PreviousTurn {
            tier: Some(TaskTier::Standard),
            ..Default::default()
        }),
        ..Default::default()
    });
    assert!(
        baseline_up.tier >= TaskTier::Complex,
        "expected at least Complex when nudging up from Standard, got {:?}",
        baseline_up.tier
    );
}

#[test]
fn non_claude_models_under_claude_cli_get_no_fake_effort_and_do_not_steal_complex_tasks() {
    let mut ds = mk_candidate(0, "claude", "p-ds", "deepseek-flash", Some(10.0), None);
    ds.effort = Some("auto".to_string());
    let mut claude = mk_candidate(1, "claude", "p-claude", "claude-opus-5-5", Some(65.0), None);
    claude.auto_model = true;
    claude.model = None;
    claude.model_options = vec![
        "claude-opus-5-5".to_string(),
        "claude-sonnet-5-5".to_string(),
    ];
    claude.effort = Some("auto".to_string());

    // 1. Aux catalog must NOT advertise Claude effort levels on deepseek-flash.
    let specs = build_aux_candidate_specs(
        &[ds.clone(), claude.clone()],
        &LinePolicy::open(),
        1_700_000_000_000.0,
        300_000.0,
        true,
    );
    let ds_spec = specs
        .iter()
        .find(|s| s.provider_id == "p-ds")
        .expect("ds spec");
    assert_eq!(ds_spec.models.len(), 1);
    assert!(
        ds_spec.models[0].efforts.is_empty(),
        "deepseek-flash must not get Claude effort levels: {:?}",
        ds_spec.models[0].efforts
    );
    assert!(
        ds_spec.models[0].base_score < 85.0,
        "calibrated deepseek-flash baseScore should stay below Sonnet 5.5 (87): {}",
        ds_spec.models[0].base_score
    );
    let claude_spec = specs
        .iter()
        .find(|s| s.provider_id == "p-claude")
        .expect("claude spec");
    assert!(
        claude_spec.models.iter().all(|m| !m.efforts.is_empty()),
        "Claude 5.5 models should still expose effort levels"
    );

    // 2. For a complex task without customRules, balanced mode must pick Claude instead of DeepSeek Flash.
    let mut req = base_req(
        "重构多服务分布式状态机并定位偶发的并发竞态死锁，给出完整的迁移与回滚架构设计",
        vec![ds, claude],
    );
    req.allow_auto_effort = true;
    req.preference = SmartPreference::Balanced;
    let out = select_best(&req);
    let chosen = out.chosen.expect("chosen");
    assert_eq!(
        chosen.provider_id, "p-claude",
        "complex task must not be stolen by deepseek-flash, got {:?}",
        chosen
    );
}

#[test]
fn quality_complex_flagship_does_not_collapse_to_low_effort() {
    let mut opus55 = mk_candidate(0, "claude", "p-opus55", "claude-opus-5-5", None, None);
    opus55.auto_model = true;
    opus55.model_options = vec![
        "claude-opus-5-5".to_string(),
        "claude-sonnet-5-5".to_string(),
        "claude-haiku-5-5".to_string(),
    ];
    opus55.effort = Some("auto".to_string());

    let mut req = base_req(
        "请帮我设计整个分布式锁与状态机重构方案，需要分析并发死锁和全部边界 case",
        vec![opus55],
    );
    req.preference = SmartPreference::Quality;
    req.allow_auto_effort = true;
    let out = select_best(&req);
    let chosen = out.chosen.expect("chosen");
    assert_eq!(chosen.model.as_deref(), Some("claude-opus-5-5"));
    assert!(
        matches!(chosen.effort.as_deref(), Some("high" | "xhigh" | "medium")),
        "Quality+Complex on opus-5-5 must not collapse to low effort, got {:?}",
        chosen.effort
    );
}

#[test]
fn superseded_older_generation_loses_across_eligible_providers() {
    let mut toapis = mk_candidate(0, "claude", "p-toapis", "claude-opus-5", None, None);
    toapis.provider_name = "ToAPIs".to_string();
    toapis.is_official = false;
    toapis.auto_model = true;
    toapis.model_options = vec!["claude-opus-5".to_string(), "claude-sonnet-5".to_string()];
    toapis.effort = Some("auto".to_string());

    let mut zeus = mk_candidate(1, "claude", "p-zeus", "claude-opus-5-5", None, None);
    zeus.provider_name = "ZeusNoRun · 远程共享".to_string();
    zeus.is_official = false;
    zeus.auto_model = true;
    zeus.model_options = vec![
        "claude-opus-5-5".to_string(),
        "claude-sonnet-5-5".to_string(),
    ];
    zeus.effort = Some("auto".to_string());

    // When both lines are eligible, older claude-opus-5 on ToAPIs must lose to newer claude-opus-5-5 on ZeusNoRun
    let mut req = base_req(
        "重构多服务分布式状态机并排查并发竞态死锁",
        vec![toapis.clone(), zeus],
    );
    req.preference = SmartPreference::Quality;
    req.allow_auto_effort = true;
    let out = select_best(&req);
    let chosen = out.chosen.expect("chosen");
    assert_eq!(
        chosen.provider_id, "p-zeus",
        "newer opus-5-5 must beat cross-pool superseded opus-5 on ToAPIs, got {:?}",
        chosen
    );
    assert_eq!(chosen.model.as_deref(), Some("claude-opus-5-5"));

    // When ToAPIs is the ONLY eligible line, claude-opus-5 is NOT superseded and remains usable
    let mut solo_req = base_req("重构多服务分布式状态机并排查并发竞态死锁", vec![toapis]);
    solo_req.preference = SmartPreference::Quality;
    solo_req.allow_auto_effort = true;
    let solo_out = select_best(&solo_req);
    let solo_chosen = solo_out.chosen.expect("solo chosen");
    assert_eq!(solo_chosen.provider_id, "p-toapis");
    assert_eq!(solo_chosen.model.as_deref(), Some("claude-opus-5"));
}

#[test]
fn aux_prompt_orders_borrowed_before_relay_dedupes_efforts_and_parses_short_idx() {
    let mut relay = mk_candidate(0, "claude", "p-toapis", "claude-opus-5", None, None);
    relay.provider_name = "ToAPIs".to_string();
    relay.is_official = false;
    relay.auto_model = true;
    relay.model_options = vec!["claude-opus-5".to_string(), "claude-sonnet-5".to_string()];
    relay.effort = Some("auto".to_string());

    let mut low_borrowed = mk_candidate(1, "claude", "p-low", "claude-opus-5-5", Some(97.0), None);
    low_borrowed.provider_name = "Claude 账号 · low@example.com · 远程共享".to_string();
    low_borrowed.is_official = false;
    low_borrowed.auto_model = true;
    low_borrowed.model_options = vec![
        "claude-opus-5-5".to_string(),
        "claude-sonnet-5-5".to_string(),
    ];
    low_borrowed.effort = Some("auto".to_string());

    let mut healthy_borrowed = mk_candidate(2, "claude", "p-zeus", "claude-opus-5-5", None, None);
    healthy_borrowed.provider_name = "ZeusNoRun · 远程共享".to_string();
    healthy_borrowed.is_official = false;
    healthy_borrowed.auto_model = true;
    healthy_borrowed.model_options = vec![
        "claude-opus-5-5".to_string(),
        "claude-sonnet-5-5".to_string(),
    ];
    healthy_borrowed.effort = Some("auto".to_string());

    let specs = build_aux_candidate_specs(
        &[relay, low_borrowed, healthy_borrowed],
        &LinePolicy::open(),
        1_700_000_000_000.0,
        300_000.0,
        true,
    );
    let (sys, usr) = build_aux_eval_prompt(&TaskEvalInput {
        text: "换6.3atsra继续".to_string(),
        candidate_catalog: specs,
        custom_rules: Some("优先使用claude借道账号的opus5.5，再最后用中转站".to_string()),
        ..Default::default()
    });
    assert!(sys.contains("\"check\""));
    assert!(
        !usr.contains("providerId="),
        "UUID noise should be omitted from Aux prompt"
    );
    assert!(
        usr.contains(",旧代"),
        "cross-pool older opus-5 should be tagged 旧代"
    );
    let pos_zeus = usr.find("[#2]").expect("zeus line");
    let pos_low = usr.find("[#1]").expect("low-quota borrowed line");
    let pos_relay = usr.find("[#0]").expect("relay line");
    assert!(
        pos_zeus < pos_low && pos_low < pos_relay,
        "expected healthy borrowed < low-quota borrowed < relay, got:\n{usr}"
    );
    // Short alias `idx` + `model` + `effort` should parse cleanly
    let parsed = parse_aux_eval_response(
        r#"{"check":"规则首顺位借道opus5.5","tier":"complex","domain":"coding","complexity":72,"confidence":0.88,"effortHint":"high","escalatedByRetry":false,"reason":"借道opus5.5","idx":2,"model":"claude-opus-5-5","effort":"high"}"#,
        Some(610.0),
    )
    .expect("should parse compact aux json");
    assert_eq!(parsed.selected_candidate_index, Some(2));
    assert_eq!(parsed.selected_model.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(parsed.selected_effort.as_deref(), Some("high"));
}

/// agy folds the effort into the model id. When Aux names `gemini-4-neon-xhigh` on a
/// line that lists `-low` first, the pick must land on `-xhigh`, not on whichever rung
/// shares the normalized id and happens to come first.
#[test]
fn ai_direct_pick_keeps_the_agy_rung_aux_named() {
    let mut agy = mk_candidate(0, "agy", "agy-native:agy", "gemini-4-neon-low", None, None);
    agy.auto_model = true;
    agy.model_options = vec![
        "gemini-4-neon-low".to_string(),
        "gemini-4-neon-high".to_string(),
        "gemini-4-neon-xhigh".to_string(),
    ];
    let pick = |model: Option<&str>, effort: Option<&str>, hint: Option<&str>| {
        let req = SmartSelectRequest {
            home_cli: "agy".to_string(),
            now_ms: 1_700_000_000_000.0,
            stale_after_ms: 300_000.0,
            task: TaskEvalInput {
                text: "在两台机器上安装 app".to_string(),
                external_verdict: Some(ExternalVerdict {
                    ok: true,
                    source: Some("aux".to_string()),
                    tier: Some(TaskTier::Frontier),
                    effort_hint: hint.map(str::to_string),
                    selected_candidate_index: Some(0),
                    selected_model: model.map(str::to_string),
                    selected_effort: effort.map(str::to_string),
                    ..Default::default()
                }),
                ..Default::default()
            },
            candidates: vec![agy.clone()],
            attempted_provider_ids: vec![],
            sticky_cli: Some("agy".to_string()),
            sticky_provider_id: Some("agy-native:agy".to_string()),
            sticky: true,
            prefer_max_quota: true,
            allow_auto_effort: true,
            allow_cross_cli: true,
            background_active: false,
            preference: SmartPreference::Balanced,
            sticky_hysteresis: DEFAULT_STICKY_HYSTERESIS,
            cross_cli_penalty: DEFAULT_CROSS_CLI_PENALTY,
        };
        let res = select_best(&req);
        assert!(res.ai_direct_picked, "{:?}", res.ai_direct_rejected_reason);
        res.chosen.expect("a pick").model
    };
    // The production verdict: literal rung plus a separate effort agy cannot take.
    assert_eq!(
        pick(Some("gemini-4-neon-xhigh"), Some("xhigh"), Some("high")).as_deref(),
        Some("gemini-4-neon-xhigh")
    );
    assert_eq!(
        pick(Some("gemini-4-neon-xhigh"), None, None).as_deref(),
        Some("gemini-4-neon-xhigh")
    );
    // A bare base id still resolves, and the effort is read off the rung names.
    assert_eq!(
        pick(Some("gemini-4-neon"), Some("high"), None).as_deref(),
        Some("gemini-4-neon-high")
    );
    assert_eq!(
        pick(Some("gemini-4-neon"), None, Some("high")).as_deref(),
        Some("gemini-4-neon-high")
    );
}

/// A lane with a separate effort: when Aux names the model but no effort, the
/// level comes from effortHint (then medium), never from the first-listed level.
#[test]
fn ai_direct_pick_without_effort_follows_the_hint_not_the_first_level() {
    let mut claude = mk_candidate(0, "claude", "p-claude", "claude-opus-5-5", None, None);
    claude.auto_model = true;
    claude.model_options = vec!["claude-opus-5-5".to_string()];
    claude.effort = Some("auto".to_string());
    let pick = |hint: Option<&str>| {
        let mut req = base_req("重构路由状态机", vec![claude.clone()]);
        req.task.external_verdict = Some(ExternalVerdict {
            ok: true,
            source: Some("aux".to_string()),
            tier: Some(TaskTier::Frontier),
            effort_hint: hint.map(str::to_string),
            selected_candidate_index: Some(0),
            selected_model: Some("claude-opus-5-5".to_string()),
            ..Default::default()
        });
        let res = select_best(&req);
        assert!(res.ai_direct_picked, "{:?}", res.ai_direct_rejected_reason);
        res.chosen.expect("a pick").effort
    };
    assert_eq!(pick(Some("high")).as_deref(), Some("high"));
    assert_eq!(pick(None).as_deref(), Some("medium"));
}

/// A previous turn known only by its model, as recorded before lanes were stored.
fn ran(model: &str) -> PreviousTurn {
    PreviousTurn {
        model: Some(model.to_string()),
        ..Default::default()
    }
}

/// An agy line listing three rungs of one model, low first.
fn neon_rungs(index: usize) -> SmartCandidateInput {
    let mut agy = mk_candidate(
        index,
        "agy",
        "agy-native:agy",
        "gemini-4-neon-low",
        None,
        None,
    );
    agy.auto_model = true;
    agy.model_options = vec![
        "gemini-4-neon-low".to_string(),
        "gemini-4-neon-high".to_string(),
        "gemini-4-neon-xhigh".to_string(),
    ];
    agy
}

fn aux_pick(index: usize, model: &str) -> ExternalVerdict {
    ExternalVerdict {
        ok: true,
        source: Some("aux".to_string()),
        tier: Some(TaskTier::Complex),
        selected_candidate_index: Some(index),
        selected_model: Some(model.to_string()),
        ..Default::default()
    }
}

fn escalated_req(previous: &str, verdict: Option<ExternalVerdict>) -> SmartSelectRequest {
    let mut req = base_req("在两台机器上装好这个 app", vec![neon_rungs(0)]);
    req.home_cli = "agy".to_string();
    req.task.tier_nudge = Some(TierNudge::Up);
    req.task.previous_turn = Some(ran(previous));
    req.task.external_verdict = verdict;
    req
}

#[test]
fn escalation_hands_back_a_direct_pick_no_stronger_than_the_previous_turn() {
    // The production trace: escalate from neon-low, Aux names neon-low again.
    let res = select_best(&escalated_req(
        "gemini-4-neon-low",
        Some(aux_pick(0, "gemini-4-neon-low")),
    ));
    assert!(!res.ai_direct_picked);
    let reason = res.ai_direct_rejected_reason.as_deref().unwrap_or("");
    assert!(reason.contains("升档"), "{reason}");
    let pick = res.chosen.expect("a pick");
    assert_ne!(pick.model.as_deref(), Some("gemini-4-neon-low"));
    assert!(res.reason_summary.contains("升档须强于上一轮"));
}

#[test]
fn escalation_binds_local_scoring_too() {
    // No verdict at all: a short task would normally score down to neon-low.
    let res = select_best(&escalated_req("gemini-4-neon-low", None));
    let pick = res.chosen.expect("a pick");
    assert_ne!(pick.model.as_deref(), Some("gemini-4-neon-low"));
    assert!(res
        .alternatives
        .iter()
        .all(|alt| alt.model.as_deref() != Some("gemini-4-neon-low")));
}

#[test]
fn escalation_stays_on_the_strongest_slot_when_nothing_is_stronger() {
    let direct = select_best(&escalated_req(
        "gemini-4-neon-xhigh",
        Some(aux_pick(0, "gemini-4-neon-xhigh")),
    ));
    assert!(
        direct.ai_direct_picked,
        "{:?}",
        direct.ai_direct_rejected_reason
    );
    assert_eq!(
        direct.chosen.and_then(|p| p.model).as_deref(),
        Some("gemini-4-neon-xhigh")
    );
    let local = select_best(&escalated_req("gemini-4-neon-xhigh", None));
    assert_eq!(
        local.chosen.and_then(|p| p.model).as_deref(),
        Some("gemini-4-neon-xhigh")
    );
}

#[test]
fn direct_pick_of_a_superseded_model_goes_back_to_local_scoring() {
    let mut old = mk_candidate(0, "claude", "p-old", "claude-opus-5", None, None);
    old.effort = Some("auto".to_string());
    let mut new = mk_candidate(1, "claude", "p-new", "claude-opus-5-5", None, None);
    new.effort = Some("auto".to_string());
    let mut req = base_req("重构路由状态机", vec![old, new]);
    req.task.external_verdict = Some(aux_pick(0, "claude-opus-5"));
    let res = select_best(&req);
    assert!(!res.ai_direct_picked);
    assert!(res
        .ai_direct_rejected_reason
        .as_deref()
        .is_some_and(|r| r.contains("更新一代")));
    assert_eq!(res.chosen.expect("a pick").provider_id, "p-new");
}

#[test]
fn direct_pick_without_vision_goes_back_to_local_scoring_on_an_image_turn() {
    let kimi = mk_candidate(0, "claude", "p-kimi", "kimi-k2.7-code", None, None);
    let sonnet = mk_candidate(1, "claude", "p-sonnet", "claude-sonnet-5-5", None, None);
    let mut req = base_req("看看这张截图哪里不对", vec![kimi, sonnet]);
    req.task.has_images = true;
    req.task.external_verdict = Some(aux_pick(0, "kimi-k2.7-code"));
    let res = select_best(&req);
    assert!(!res.ai_direct_picked);
    assert!(res
        .ai_direct_rejected_reason
        .as_deref()
        .is_some_and(|r| r.contains("识图")));
    assert_eq!(res.chosen.expect("a pick").provider_id, "p-sonnet");

    // Without images the same pick stands.
    req.task.has_images = false;
    assert!(select_best(&req).ai_direct_picked);
}

/// The Aux table and the pick read one rule set: every line the table offers
/// is one the pick may land on, and every line the pick refuses is absent.
#[test]
fn aux_table_offers_exactly_the_lines_the_pick_accepts() {
    let mut official = mk_candidate(0, "claude", "p-official", "claude-opus-5-5", None, None);
    official.is_official = true;
    let mut borrowed = mk_candidate(1, "claude", "p-borrowed", "claude-opus-5-5", None, None);
    borrowed.is_official = false;
    let mut codex = mk_candidate(2, "codex", "p-codex", "gpt-6.3-astra", None, None);
    codex.is_official = false;
    let tried = mk_candidate(3, "claude", "p-tried", "claude-sonnet-5-5", None, None);
    let mut blocked = mk_candidate(4, "claude", "p-blocked", "claude-sonnet-5-5", None, None);
    blocked.route_health = Some(RouteHealthSignal {
        hard_blocked: true,
        ..RouteHealthSignal::healthy()
    });
    let pool = vec![official, borrowed, codex, tried, blocked];

    type Tweak = fn(&mut SmartSelectRequest);
    let policies: [(&str, Tweak); 5] = [
        ("open", |_| {}),
        ("mixed trust pool with sticky borrowed line", |r| {
            r.sticky_provider_id = Some("p-borrowed".to_string());
        }),
        ("no cross-CLI", |r| r.allow_cross_cli = false),
        ("background lane lock", |r| r.background_active = true),
        ("retry after a failed line", |r| {
            r.attempted_provider_ids = vec!["p-tried".to_string()]
        }),
    ];
    for (label, tweak) in policies {
        let mut req = base_req("重构路由状态机", pool.clone());
        tweak(&mut req);
        let offered: HashSet<String> = build_aux_candidate_specs(
            &req.candidates,
            &LinePolicy::of(&req),
            req.now_ms,
            req.stale_after_ms,
            true,
        )
        .into_iter()
        .map(|spec| spec.provider_id)
        .collect();
        let refused: HashSet<String> = select_best(&req)
            .skipped
            .into_iter()
            .map(|s| s.provider_id)
            .collect();
        let accepted: HashSet<String> = req
            .candidates
            .iter()
            .map(|c| c.provider_id.clone())
            .filter(|id| !refused.contains(id))
            .collect();
        assert_eq!(offered, accepted, "{label}");
    }
}

#[test]
fn escalation_uses_the_recorded_effort_of_the_previous_turn() {
    let mut sonnet = mk_candidate(0, "claude", "p-claude", "claude-sonnet-5-5", None, None);
    sonnet.auto_model = true;
    sonnet.model_options = vec![
        "claude-sonnet-5-5".to_string(),
        "claude-opus-5-5".to_string(),
    ];
    sonnet.effort = Some("auto".to_string());
    let pick = |recorded: Option<&str>| {
        let mut req = base_req("重构路由状态机", vec![sonnet.clone()]);
        req.task.tier_nudge = Some(TierNudge::Up);
        req.task.previous_turn = Some(PreviousTurn {
            cli: Some("claude".to_string()),
            effort: recorded.map(str::to_string),
            ..ran("claude-sonnet-5-5")
        });
        req.task.external_verdict = Some(ExternalVerdict {
            selected_effort: Some("high".to_string()),
            ..aux_pick(0, "claude-sonnet-5-5")
        });
        select_best(&req)
    };
    // Last turn already ran sonnet at high: the same pick is no escalation.
    let same = pick(Some("high"));
    assert!(!same.ai_direct_picked);
    let stronger = same.chosen.expect("a pick");
    assert!(
        stronger.model.as_deref() != Some("claude-sonnet-5-5")
            || stronger.effort.as_deref() != Some("high"),
        "{stronger:?}"
    );
    // Last turn ran sonnet at the default level: high is a real step up.
    assert!(pick(None).ai_direct_picked);
}

#[test]
fn escalation_cap_ignores_a_strong_model_that_cannot_serve_the_turn() {
    // qwen3.7-max is the strongest slot but cannot read images.
    let qwen = mk_candidate(0, "claude", "p-qwen", "qwen3.7-max", None, None);
    let flash = mk_candidate(1, "claude", "p-flash", "deepseek-flash", None, None);
    let mut req = base_req("看看这张截图哪里不对", vec![qwen, flash]);
    req.task.has_images = true;
    req.task.tier_nudge = Some(TierNudge::Up);
    req.task.previous_turn = Some(ran("qwen3.7-max"));
    let res = select_best(&req);
    assert_eq!(res.chosen.expect("a pick").provider_id, "p-flash");
}

#[test]
fn custom_rules_let_a_direct_pick_name_an_older_model() {
    let mut old = mk_candidate(0, "claude", "p-old", "claude-opus-5", None, None);
    old.effort = Some("auto".to_string());
    let mut new = mk_candidate(1, "claude", "p-new", "claude-opus-5-5", None, None);
    new.effort = Some("auto".to_string());
    let mut req = base_req("重构路由状态机", vec![old, new]);
    req.task.custom_rules = Some("优先用 p-old 线路的 claude-opus-5".to_string());
    req.task.external_verdict = Some(aux_pick(0, "claude-opus-5"));
    let res = select_best(&req);
    assert!(res.ai_direct_picked, "{:?}", res.ai_direct_rejected_reason);
    assert_eq!(res.chosen.expect("a pick").provider_id, "p-old");
}

#[test]
fn aux_prompt_names_the_previous_line_and_how_it_ended() {
    let mut glm = mk_candidate(0, "claude", "p-glm", "glm-5.4", Some(12.0), None);
    glm.provider_name = "Zhipu".to_string();
    let opus = mk_candidate(1, "claude", "p-opus", "claude-opus-5-5", None, None);
    let catalog = build_aux_candidate_specs(
        &[glm, opus],
        &LinePolicy::open(),
        1_700_000_000_000.0,
        300_000.0,
        true,
    );
    let failed = PreviousTurn {
        cli: Some("claude".to_string()),
        provider_id: Some("p-glm".to_string()),
        provider_name: Some("Zhipu".to_string()),
        model: Some("glm-5.4".to_string()),
        tier: Some(TaskTier::Standard),
        failed: true,
        error: Some(PreviousTurnError {
            category: Some("quota_exhausted".to_string()),
            http_status: Some(402),
            summary: Some("余额不足".to_string()),
        }),
        ..Default::default()
    };
    let (_, usr) = build_aux_eval_prompt(&TaskEvalInput {
        text: "继续改".to_string(),
        candidate_catalog: catalog.clone(),
        previous_turn: Some(failed.clone()),
        ..Default::default()
    });
    assert!(
        usr.contains("上一轮：线路 [#0] cli=claude name=Zhipu"),
        "{usr}"
    );
    assert!(usr.contains("model=glm-5.4"));
    assert!(
        usr.contains("结果=失败（quota_exhausted · HTTP 402 · 余额不足）"),
        "{usr}"
    );

    // The line dropped out of the table: say so instead of pointing at a row.
    let (_, gone) = build_aux_eval_prompt(&TaskEvalInput {
        text: "继续改".to_string(),
        candidate_catalog: catalog[1..].to_vec(),
        previous_turn: Some(failed.clone()),
        ..Default::default()
    });
    assert!(gone.contains("本轮已不在可用表中"), "{gone}");

    // A different outcome must not reuse a cached verdict.
    let ok = PreviousTurn {
        failed: false,
        error: None,
        ..failed.clone()
    };
    assert_ne!(ok.fingerprint(), failed.fingerprint());
    let (_, fine) = build_aux_eval_prompt(&TaskEvalInput {
        text: "继续改".to_string(),
        candidate_catalog: catalog,
        previous_turn: Some(ok),
        ..Default::default()
    });
    assert!(fine.contains("结果=成功"));
}

#[test]
fn escalation_reads_the_previous_lane_not_the_pool() {
    // The previous turn ran claude at high; the pool now lists the same model
    // on agy only. The lane on record decides how the effort is read.
    let previous = PreviousTurn {
        cli: Some("claude".to_string()),
        effort: Some("high".to_string()),
        ..ran("claude-sonnet-5-5")
    };
    let high =
        intelligence_catalog::effective_score("claude-sonnet-5-5", Some("high"), Some("coding"));
    assert_eq!(
        previous_turn_score(&previous, "claude-sonnet-5-5", "coding"),
        high
    );
}

#[test]
fn direct_pick_of_the_line_that_just_failed_goes_back_while_it_recovers() {
    let mut glm = mk_candidate(0, "claude", "p-glm", "glm-5.4", None, None);
    glm.route_health = Some(RouteHealthSignal {
        state: "recovering".to_string(),
        penalty: 6.0,
        ..RouteHealthSignal::healthy()
    });
    let opus = mk_candidate(1, "claude", "p-opus", "claude-opus-5-5", None, None);
    let previous = |failed: bool| PreviousTurn {
        cli: Some("claude".to_string()),
        provider_id: Some("p-glm".to_string()),
        failed,
        ..ran("glm-5.4")
    };
    let pick = |pool: Vec<SmartCandidateInput>, prev: PreviousTurn| {
        let mut req = base_req("继续改这个页面", pool);
        req.task.previous_turn = Some(prev);
        req.task.external_verdict = Some(aux_pick(0, "glm-5.4"));
        select_best(&req)
    };

    let back = pick(vec![glm.clone(), opus.clone()], previous(true));
    assert!(!back.ai_direct_picked);
    assert!(back
        .ai_direct_rejected_reason
        .as_deref()
        .is_some_and(|r| r.contains("上一轮刚在这条线路")));

    // The same pick stands once the line is healthy again, after a
    // successful previous turn, or for another model on the line.
    let mut healed = glm.clone();
    healed.route_health = None;
    assert!(pick(vec![healed, opus.clone()], previous(true)).ai_direct_picked);
    assert!(pick(vec![glm.clone(), opus.clone()], previous(false)).ai_direct_picked);
    let other_model = PreviousTurn {
        model: Some("glm-5.3-flash".to_string()),
        ..previous(true)
    };
    assert!(pick(vec![glm, opus], other_model).ai_direct_picked);
}

#[test]
fn unmeasured_remote_shared_agy_is_treated_as_subscription() {
    let health = evaluate_quota_health(
        None,
        1_700_000_000_000.0,
        300_000.0,
        Some("gemini-4-neon-high"),
        "agy",
        false,
        0,
        None,
    );
    assert!(health.usable);
    assert!(health.is_subscription);
}

#[test]
fn failover_inherited_verdict_preserves_current_turn_tier_with_dedicated_code() {
    let verdict = failover_inherited_verdict(TaskTier::Frontier);
    assert!(verdict.ok);
    assert_eq!(verdict.tier, Some(TaskTier::Frontier));
    assert_eq!(verdict.code.as_deref(), Some("failover_inherit"));
    assert_eq!(verdict.source.as_deref(), Some("inherited"));
}
