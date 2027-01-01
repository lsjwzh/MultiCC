use super::*;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SmartCandidateInput {
    pub index: usize,
    pub cli: String,
    pub provider_id: String,
    #[serde(default)]
    pub provider_name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub model_options: Vec<String>,
    #[serde(default)]
    pub auto_model: bool,
    /// `None` 或 `Some("auto")` 表示允许智能动态选强度；其他合法字符串表示锁定该强度。
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub priority: i64,
    #[serde(default)]
    pub is_official: bool,
    /// Known upstream billing when there is no quota or balance reading yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub billing_hint: Option<Billing>,
    #[serde(default = "default_true")]
    pub cli_available: bool,
    #[serde(default)]
    pub limit_entry: Option<Value>,
    #[serde(default)]
    pub guard_blocked_reason: Option<String>,
    #[serde(default)]
    pub in_flight_turns: usize,
    #[serde(default)]
    pub claude_workflow: Option<bool>,
    /// 该候选线路的动态异常健康信号（由 `route_health` 结合最新额度刷新计算）。
    #[serde(default)]
    pub route_health: Option<RouteHealthSignal>,
    /// 线路内被「型号级」异常记录硬阻断的型号；只排除这些型号，线路本身仍可用。
    #[serde(default)]
    pub blocked_models: Vec<String>,
}

pub(super) fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SmartSelectRequest {
    pub home_cli: String,
    pub now_ms: f64,
    #[serde(default = "default_stale_ms")]
    pub stale_after_ms: f64,
    pub task: TaskEvalInput,
    pub candidates: Vec<SmartCandidateInput>,
    #[serde(default)]
    pub attempted_provider_ids: Vec<String>,
    #[serde(default)]
    pub sticky_cli: Option<String>,
    #[serde(default)]
    pub sticky_provider_id: Option<String>,
    #[serde(default = "default_true")]
    pub sticky: bool,
    #[serde(default = "default_true")]
    pub prefer_max_quota: bool,
    #[serde(default = "default_true")]
    pub allow_auto_effort: bool,
    #[serde(default = "default_true")]
    pub allow_cross_cli: bool,
    #[serde(default)]
    pub background_active: bool,
    #[serde(default)]
    pub preference: SmartPreference,
    #[serde(default = "default_hysteresis")]
    pub sticky_hysteresis: f64,
    #[serde(default = "default_cross_cli_penalty")]
    pub cross_cli_penalty: f64,
}

pub(super) fn default_stale_ms() -> f64 {
    5.0 * 60_000.0
}
pub(super) fn default_hysteresis() -> f64 {
    DEFAULT_STICKY_HYSTERESIS
}
pub(super) fn default_cross_cli_penalty() -> f64 {
    DEFAULT_CROSS_CLI_PENALTY
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SmartPick {
    pub candidate_index: usize,
    pub cli: String,
    pub provider_id: String,
    pub provider_name: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub claude_workflow: Option<bool>,
    pub effective_intelligence: f64,
    pub effort_cost_multiplier: f64,
    pub utility: f64,
    pub quota_pressure: f64,
    pub remaining_percent: Option<f64>,
    /// How the line is charged.
    #[serde(default)]
    pub billing: Billing,
    /// Money left, on a line charged per token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub balance: Option<Balance>,
    pub matched_model_key: Option<String>,
    pub match_kind: String,
    #[serde(default)]
    pub health_state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health_note: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkippedCandidate {
    pub candidate_index: usize,
    pub cli: String,
    pub provider_id: String,
    pub reason: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SmartSelectResult {
    pub demand: TaskDemand,
    pub chosen: Option<SmartPick>,
    pub alternatives: Vec<SmartPick>,
    pub skipped: Vec<SkippedCandidate>,
    pub reason_summary: String,
    #[serde(default)]
    pub health_notes: Vec<String>,
    #[serde(default)]
    pub ai_direct_picked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai_direct_rejected_reason: Option<String>,
}

pub(super) fn model_is_hard_blocked(c: &SmartCandidateInput, model: &str) -> bool {
    let model = model.trim();
    !model.is_empty()
        && c.blocked_models
            .iter()
            .any(|blocked| blocked.trim().eq_ignore_ascii_case(model))
}

/// 同档位只保留最新前沿代：若同一条线路同时提供某档位的新代（如 `claude-opus-5-5`）
/// 与旧代（如 `claude-opus-5[1m]`、`claude-opus-5`、`claude-opus-4-8`），且新代未被
/// 硬阻断，则在候选展开阶段直接淘汰旧代——这样 Aux 提示词、抽样名额与本地兜底池都
/// 只看到前沿模型；只有当新代不存在或全部被硬阻断时，次优旧代才会留作保底。
pub(super) fn filter_superseded_models(
    c: &SmartCandidateInput,
    unique: Vec<String>,
) -> Vec<String> {
    let mut best_unblocked_by_group: HashMap<String, f64> = HashMap::new();
    for m in &unique {
        if model_is_hard_blocked(c, m) {
            continue;
        }
        let Some((group, _)) = intelligence_catalog::tier_standing(m) else {
            continue;
        };
        let score = intelligence_catalog::resolve_model(m).profile.base_score;
        best_unblocked_by_group
            .entry(group)
            .and_modify(|best| {
                if score > *best {
                    *best = score;
                }
            })
            .or_insert(score);
    }
    if best_unblocked_by_group.is_empty() {
        return unique;
    }
    unique
        .into_iter()
        .filter(|m| {
            // 被硬阻断的型号先原样保留，由上游继续统计 `blocked_count == expanded_models`
            // 以准确上报 `route_blocked`（Aux 侧会在 `build_aux_candidate_specs` 中跳过）。
            if model_is_hard_blocked(c, m) {
                return true;
            }
            let Some((group, _)) = intelligence_catalog::tier_standing(m) else {
                return true;
            };
            let Some(&best) = best_unblocked_by_group.get(&group) else {
                return true;
            };
            let score = intelligence_catalog::resolve_model(m).profile.base_score;
            score + 1e-9 >= best
        })
        .collect()
}

pub(super) fn candidate_models(c: &SmartCandidateInput) -> Vec<Option<String>> {
    if !c.auto_model {
        return vec![c.model.clone().filter(|m| !m.trim().is_empty())];
    }
    let mut unique: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    for raw in c.model.iter().chain(c.model_options.iter()) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
            unique.push(trimmed.to_string());
        }
    }
    if unique.is_empty() {
        return vec![None];
    }
    // 在抽样前先淘汰同档位已被最新代替代的旧代模型，保证 Aux 与本地兜底只算前沿模型
    let mut unique = filter_superseded_models(c, unique);
    if unique.len() <= MAX_EXPANDED_MODELS_PER_PROVIDER {
        return unique.into_iter().map(Some).collect();
    }
    // Room goes to the models that can be judged, in this order: a known model
    // of the newest generation, a known older generation this line also offers,
    // then a model the intelligence table does not know. An unknown scores the
    // same as every other unknown, in the middle of the scale, so an even
    // sample across a long vendor list would spend most of its room on them and
    // drop the strong models the table does know.
    let rank = |m: &String| {
        if intelligence_catalog::resolve_model(m).match_kind == "unknown" {
            2
        } else if intelligence_catalog::tier_standing(m).is_some_and(|(_, newest)| !newest) {
            1
        } else {
            0
        }
    };
    let mut ranked: Vec<(u8, String)> = unique.iter().map(|m| (rank(m), m.clone())).collect();
    ranked.sort_by_key(|(rank, _)| *rank);
    let current = ranked.iter().take_while(|(rank, _)| *rank == 0).count();
    if current < MAX_EXPANDED_MODELS_PER_PROVIDER {
        return ranked
            .into_iter()
            .take(MAX_EXPANDED_MODELS_PER_PROVIDER)
            .map(|(_, model)| Some(model))
            .collect();
    }
    unique = ranked
        .into_iter()
        .take(current)
        .map(|(_, model)| model)
        .collect();
    // 按基准智能分排序后均匀抽样，保证弱/中/强全谱系都被覆盖
    unique.sort_by(|a, b| {
        let sa = intelligence_catalog::effective_score(a, None, None);
        let sb = intelligence_catalog::effective_score(b, None, None);
        sa.partial_cmp(&sb).unwrap_or(std::cmp::Ordering::Equal)
    });
    let population = unique.clone();
    let mut picked = Vec::with_capacity(MAX_EXPANDED_MODELS_PER_PROVIDER);
    let last = unique.len() - 1;
    for slot in 0..MAX_EXPANDED_MODELS_PER_PROVIDER {
        let at = (slot * last) / (MAX_EXPANDED_MODELS_PER_PROVIDER - 1);
        let model = unique[at].clone();
        if !picked.contains(&model) {
            picked.push(model);
        }
    }
    if c.cli == "agy" {
        keep_strongest_rungs(&mut picked, &population);
    }
    picked.into_iter().map(Some).collect()
}

/// agy lists one concrete id per rung (`gemini-4-neon-low` … `-xhigh`). An even
/// sample across rungs can drop a model's strongest rung and keep its weaker
/// ones, and a verdict that names that rung then lands a lower one. So every
/// model's strongest rung stays: it takes the place of that model's weakest
/// rung in the sample, or of the weakest model in it.
fn keep_strongest_rungs(picked: &mut [String], population: &[String]) {
    let base = |m: &str| intelligence_catalog::normalize_model_id(m);
    let strength = |m: &str| {
        intelligence_catalog::effective_score(m, intelligence_catalog::embedded_effort(m), None)
    };
    let mut bases: Vec<String> = Vec::new();
    for model in population {
        let name = base(model);
        if !bases.contains(&name) {
            bases.push(name);
        }
    }
    for name in bases {
        let of_base = |m: &&String| base(m) == name;
        let Some(top) = population
            .iter()
            .filter(of_base)
            .max_by(|a, b| strength(a).total_cmp(&strength(b)))
        else {
            continue;
        };
        if picked.iter().any(|m| m == top) {
            continue;
        }
        let weakest = |rows: Vec<usize>| {
            rows.into_iter()
                .min_by(|x, y| strength(&picked[*x]).total_cmp(&strength(&picked[*y])))
        };
        let victim = weakest(
            picked
                .iter()
                .enumerate()
                .filter(|(_, m)| base(m) == name)
                .map(|(i, _)| i)
                .collect(),
        )
        .or_else(|| weakest((0..picked.len()).collect()));
        if let Some(at) = victim {
            picked[at] = top.clone();
        }
    }
}

pub(super) fn candidate_efforts(
    c: &SmartCandidateInput,
    model: Option<&str>,
    allow_auto_effort: bool,
) -> Vec<Option<String>> {
    let locked = c
        .effort
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"));

    if let Some(level) = locked {
        // 如果用户锁定了某个合法强度，尊重锁定
        if cli_capability::supports_effort(&c.cli, model.unwrap_or(""), level) {
            return vec![Some(level.to_string())];
        }
        return vec![None];
    }

    if !allow_auto_effort {
        return vec![None];
    }

    let levels = cli_capability::effort_levels_for_model(&c.cli, model.unwrap_or(""));
    let non_empty: Vec<String> = levels
        .into_iter()
        .filter(|l| !l.trim().is_empty())
        .collect();
    if non_empty.is_empty() {
        return vec![None];
    }
    non_empty.into_iter().map(Some).collect()
}

/// The effort level a candidate is scored at. agy takes no separate effort: it
/// folds the level into the model id and lists one concrete model per rung
/// (`gemini-4-neon-low` / `-high` / `-xhigh`), so the level is read off the id.
/// Without that every rung of a model scored the same and a hard task landed on
/// whichever rung was listed first. Scoring only: such a model must still be
/// invoked without `--effort`, so the pick keeps the caller's own effort. Other
/// lanes are not inspected — they have models whose names merely end in a level
/// word (`qwen3.7-max`).
pub(super) fn scoring_effort<'a>(
    cli: &str,
    model: &str,
    effort: Option<&'a str>,
) -> Option<&'a str> {
    let embedded = if cli == "agy" {
        intelligence_catalog::embedded_effort(model)
    } else {
        None
    };
    embedded.or(effort)
}

pub(super) fn preference_weights(pref: SmartPreference) -> (f64, f64, f64) {
    // (过配浪费权重, 额度压力权重, 订阅优先加成)
    match pref {
        SmartPreference::Quality => (0.18, 12.0, 2.0),
        SmartPreference::Balanced => (0.55, 22.0, 3.5),
        SmartPreference::QuotaSaver => (1.05, 34.0, 5.0),
    }
}

/// 智能联合选型主入口：基于智能水平表 + 任务难度 + 额度健康度，选出最优 `(cli, provider, model, effort)`。
pub fn select_best(req: &SmartSelectRequest) -> SmartSelectResult {
    let demand = evaluate_task(&req.task);
    let mut skipped: Vec<SkippedCandidate> = Vec::new();

    // 先做线路级硬过滤（与 Aux 候选表共用同一套规则），并统计池中是否存在健康的订阅线路
    let line_policy = LinePolicy::of(req);
    let mut eligible: Vec<(&SmartCandidateInput, QuotaHealth)> = Vec::new();
    for c in &req.candidates {
        if let Some(reason) = line_policy.exclusion(c) {
            skipped.push(SkippedCandidate {
                candidate_index: c.index,
                cli: c.cli.clone(),
                provider_id: c.provider_id.clone(),
                reason: reason.to_string(),
            });
            continue;
        }

        // An agy line on automatic model selection draws on several quota
        // buckets: none of them is held against the line here, each model is
        // judged by its own bucket when the slots are expanded.
        let health = line_quota_health(c, req.now_ms, req.stale_after_ms);
        if !health.usable {
            skipped.push(SkippedCandidate {
                candidate_index: c.index,
                cli: c.cli.clone(),
                provider_id: c.provider_id.clone(),
                reason: health.reason,
            });
            continue;
        }
        eligible.push((c, health));
    }

    // =========================================================================
    // Layer 1: 硬护栏与合法候选槽位展开（Aux 直选与本地打分严格共用，零打分公式）
    // =========================================================================
    struct AuthorizedSlot<'a> {
        candidate: &'a SmartCandidateInput,
        model: Option<String>,
        effort: Option<String>,
        health: QuotaHealth,
        resolved: intelligence_catalog::ResolvedModel,
        superseded: bool,
        eff_score: f64,
        general_score: f64,
        cost_mult: f64,
        rhealth: RouteHealthSignal,
    }

    let mut authorized_slots: Vec<AuthorizedSlot<'_>> = Vec::new();
    // 跨整个可用池收集各档位是否存在最新代模型：只要池里任一可用线路提供某档最新代
    // （如其他可用线路有 claude-opus-5-5），只提供旧代（如 ToAPIs 仅 claude-opus-5）的
    // 线路也会被正确标记为 superseded，避免旧代在中转站上反超排第一；若全池都没有最新代，
    // 旧代模型不扣分，仍可正常兜底。
    let mut pool_tiers_with_newest: HashSet<String> = HashSet::new();
    for (c, _) in &eligible {
        for model_opt in candidate_models(c) {
            let Some(model_str) = model_opt.as_deref() else {
                continue;
            };
            if model_is_hard_blocked(c, model_str) {
                continue;
            }
            if c.cli == "agy"
                && !model_quota_health(c, model_str, req.now_ms, req.stale_after_ms).usable
            {
                continue;
            }
            if let Some((group, true)) = intelligence_catalog::tier_standing(model_str) {
                pool_tiers_with_newest.insert(group);
            }
        }
    }
    for (c, base_health) in &eligible {
        let models = candidate_models(c);
        let mut expanded_models = 0usize;
        let mut blocked_count = 0usize;
        let rhealth = c
            .route_health
            .clone()
            .unwrap_or_else(RouteHealthSignal::healthy);

        for model_opt in models {
            expanded_models += 1;
            let model_str = model_opt.as_deref().unwrap_or("");
            if model_is_hard_blocked(c, model_str) {
                // 型号级硬阻断只排除这个型号；线路的其他型号仍进入合法池。
                blocked_count += 1;
                continue;
            }
            let resolved = intelligence_catalog::resolve_model(model_str);
            let superseded =
                intelligence_catalog::tier_standing(model_str).is_some_and(|(group, is_newest)| {
                    !is_newest && pool_tiers_with_newest.contains(&group)
                });

            // Agy 不同模型可能属于不同配额桶（Gemini vs Claude/GPT），按模型重算额度健康度
            let health = if c.cli == "agy" && model_opt.is_some() {
                let h = model_quota_health(
                    c,
                    model_opt.as_deref().unwrap_or(""),
                    req.now_ms,
                    req.stale_after_ms,
                );
                if !h.usable {
                    continue;
                }
                h
            } else {
                base_health.clone()
            };

            let efforts = candidate_efforts(c, model_opt.as_deref(), req.allow_auto_effort);
            for effort_opt in efforts {
                let sc_effort = scoring_effort(&c.cli, model_str, effort_opt.as_deref());
                let eff_score = intelligence_catalog::effective_score(
                    model_str,
                    sc_effort,
                    Some(&demand.domain),
                );
                let general_score =
                    intelligence_catalog::effective_score(model_str, sc_effort, None);
                let cost_mult = intelligence_catalog::effort_cost_multiplier(model_str, sc_effort);
                authorized_slots.push(AuthorizedSlot {
                    candidate: c,
                    model: model_opt.clone(),
                    effort: effort_opt,
                    health: health.clone(),
                    resolved: resolved.clone(),
                    superseded,
                    eff_score,
                    general_score,
                    cost_mult,
                    rhealth: rhealth.clone(),
                });
            }
        }
        if expanded_models > 0 && blocked_count == expanded_models {
            // 被展开的型号全部硬阻断：整条线路无可选型号，按线路级排除上报。
            skipped.push(SkippedCandidate {
                candidate_index: c.index,
                cli: c.cli.clone(),
                provider_id: c.provider_id.clone(),
                reason: "route_blocked".to_string(),
            });
        }
    }

    // 升档硬下限（写在代码里，不靠提示词）：用户点了升档，这一轮必须严格强于上一轮实际跑的
    // 型号；池里没有更强的，就停在池里最强的那档，绝不退回更弱的。AI 直选与本地打分都受它约束。
    let slot_shortfall = |s: &AuthorizedSlot<'_>| {
        capability_shortfall(
            s.model.as_deref().unwrap_or(""),
            s.resolved.profile.context_window,
            &demand,
        )
    };
    // The cap is the best slot that can actually serve this turn, so an image turn
    // is never forced onto the one strong model that cannot read the image.
    let capable_scores: Vec<f64> = authorized_slots
        .iter()
        .filter(|s| !slot_shortfall(s).any())
        .map(|s| s.eff_score)
        .collect();
    let escalation_bar = if capable_scores.is_empty() {
        escalation_bar(
            req,
            &demand.domain,
            authorized_slots.iter().map(|s| s.eff_score),
        )
    } else {
        escalation_bar(req, &demand.domain, capable_scores.into_iter())
    };
    let meets_escalation =
        |s: &AuthorizedSlot<'_>| escalation_bar.is_none_or(|bar| s.eff_score >= bar);
    // AI 直选不打分。本地打分里靠扣分表达的几条（旧代、缺识图、上下文不够、上一轮刚失败
    // 且线路仍在恢复期）和升档下限，直选没法掂量轻重：命中任一条，就把这一轮交还本地打分，
    // 由它把这类槽位排到后面。上一轮失败本身不另扣分：失败已记进线路健康，本地打分按它扣。
    // 用户写了自定义规则时不拦旧代：规则可能就是点名要它，而本地打分读不到规则。
    let rules_in_play = req
        .task
        .custom_rules
        .as_deref()
        .is_some_and(|r| !r.trim().is_empty());
    let direct_veto = |s: &AuthorizedSlot<'_>| -> Option<DirectVeto> {
        let gap = slot_shortfall(s);
        let failed_last_turn = s.rhealth.state != "healthy"
            && req.task.previous_turn.as_ref().is_some_and(|p| {
                p.failed_on(
                    &s.candidate.cli,
                    &s.candidate.provider_id,
                    s.model.as_deref(),
                )
            });
        if !meets_escalation(s) {
            Some(DirectVeto::NotStronger)
        } else if failed_last_turn {
            Some(DirectVeto::FailedLastTurn)
        } else if s.superseded && !rules_in_play {
            Some(DirectVeto::Superseded)
        } else if gap.vision {
            Some(DirectVeto::NoVision)
        } else if gap.context {
            Some(DirectVeto::ContextTooSmall)
        } else {
            None
        }
    };

    let slot_to_pick = |slot: &AuthorizedSlot<'_>, utility: f64| -> SmartPick {
        let c = slot.candidate;
        SmartPick {
            candidate_index: c.index,
            cli: c.cli.clone(),
            provider_id: c.provider_id.clone(),
            provider_name: if c.provider_name.is_empty() {
                c.provider_id.clone()
            } else {
                c.provider_name.clone()
            },
            model: slot.model.clone(),
            effort: slot.effort.clone(),
            claude_workflow: c.claude_workflow,
            effective_intelligence: (slot.eff_score * 10.0).round() / 10.0,
            effort_cost_multiplier: (slot.cost_mult * 100.0).round() / 100.0,
            utility: (utility * 100.0).round() / 100.0,
            quota_pressure: (slot.health.pressure * 100.0).round() / 100.0,
            remaining_percent: slot.health.effective_remaining_pct.map(|v| v.round()),
            billing: slot.health.billing,
            balance: slot.health.balance.clone(),
            matched_model_key: slot.resolved.matched_key.clone(),
            match_kind: slot.resolved.match_kind.to_string(),
            health_state: slot.rhealth.state.clone(),
            health_note: slot.rhealth.context_note.clone(),
        }
    };

    // =========================================================================
    // Layer 2A: Aux AI 直选决策引擎（纯合法槽位校验，完全不跑本地效用打分公式）
    // =========================================================================
    let mut ai_direct_picked = false;
    let mut ai_direct_rejected_reason: Option<String> = None;
    let aux_proposed_pick = req
        .task
        .external_verdict
        .as_ref()
        .filter(|ext| ext.ok && ext.source.as_deref() == Some("aux"))
        .filter(|ext| {
            ext.selected_candidate_index.is_some()
                || ext.selected_provider_id.is_some()
                || ext.selected_model.is_some()
                || ext.selected_effort.is_some()
        });

    let aux_matched_slot: Option<&AuthorizedSlot<'_>> = aux_proposed_pick.and_then(|ext| {
        let wants_cand =
            ext.selected_candidate_index.is_some() || ext.selected_provider_id.is_some();
        let wants_model = ext.selected_model.is_some();
        let wants_effort = ext.selected_effort.is_some();
        if !wants_cand && !wants_model && !wants_effort {
            return None;
        }
        let same_cli = |pick_cli: &str, wanted_cli: &str| -> bool {
            let a = pick_cli.strip_suffix("-exp").unwrap_or(pick_cli);
            let b = wanted_cli.strip_suffix("-exp").unwrap_or(wanted_cli);
            a.eq_ignore_ascii_case(b)
        };
        let matches_cand = |slot: &AuthorizedSlot<'_>| -> bool {
            if let Some(pid) = ext.selected_provider_id.as_deref() {
                if !slot.candidate.provider_id.eq_ignore_ascii_case(pid) {
                    return false;
                }
                if let Some(cli) = ext.selected_cli.as_deref() {
                    if !same_cli(&slot.candidate.cli, cli) {
                        return false;
                    }
                }
                return true;
            }
            if let Some(idx) = ext.selected_candidate_index {
                return slot.candidate.index == idx;
            }
            true
        };
        // The literal id wins over a normalized one: agy folds the effort into the id
        // (`gemini-4-neon-xhigh`), and normalizing strips it, so every rung of a model
        // looked identical and the pick fell to whichever rung was listed first (`-low`).
        let matches_model_exact = |slot: &AuthorizedSlot<'_>| -> bool {
            let Some(wanted) = ext.selected_model.as_deref() else {
                return true;
            };
            slot.model
                .as_deref()
                .is_some_and(|actual| actual.trim().eq_ignore_ascii_case(wanted.trim()))
        };
        let matches_model = |slot: &AuthorizedSlot<'_>| -> bool {
            let Some(wanted) = ext.selected_model.as_deref() else {
                return true;
            };
            let Some(actual) = slot.model.as_deref() else {
                return false;
            };
            actual.eq_ignore_ascii_case(wanted)
                || intelligence_catalog::normalize_model_id(actual)
                    == intelligence_catalog::normalize_model_id(wanted)
        };
        // agy slots carry no separate effort; read the level off the model id.
        let slot_effort = |slot: &AuthorizedSlot<'_>| -> Option<String> {
            scoring_effort(
                &slot.candidate.cli,
                slot.model.as_deref().unwrap_or(""),
                slot.effort.as_deref(),
            )
            .map(str::to_string)
        };
        let effort_is = |slot: &AuthorizedSlot<'_>, wanted: &str| -> bool {
            slot_effort(slot).is_some_and(|e| e.eq_ignore_ascii_case(wanted))
        };
        // With no effort named, only a slot that carries no separate effort (an agy
        // rung, or a model without effort levels) is an exact hit. Any other slot is
        // just the first-listed level (`low` on claude), so step 2 picks the level.
        let matches_effort = |slot: &AuthorizedSlot<'_>| -> bool {
            match ext.selected_effort.as_deref() {
                Some(wanted) => effort_is(slot, wanted),
                None => slot.effort.is_none(),
            }
        };

        // 1. 精确命中 (线路 + 模型 + effort)：字面型号优先；归一型号会把同一模型的
        //    各档位（agy 的 -low/-xhigh）并成一个，只有 AI 明确给了 effort 才能据此定档，
        //    否则交给第 2 步按 effort_hint → medium 选档，不能默认落到排在第一的档位。
        if let Some(slot) = authorized_slots
            .iter()
            .find(|s| matches_cand(s) && matches_model_exact(s) && matches_effort(s))
            .or_else(|| {
                authorized_slots.iter().find(|s| {
                    wants_effort && matches_cand(s) && matches_model(s) && matches_effort(s)
                })
            })
        {
            return Some(slot);
        }
        // 2. 命中 (线路 + 模型)，若 AI 漏填或给的 effort 不在该模型支持列表里，
        //    按确定性优先级选 effort（demand.effort_hint → medium → 首个支持档位），不走本地打分
        if wants_model {
            let exact_slots: Vec<&AuthorizedSlot<'_>> = authorized_slots
                .iter()
                .filter(|s| matches_cand(s) && matches_model_exact(s))
                .collect();
            let model_slots: Vec<&AuthorizedSlot<'_>> = if exact_slots.is_empty() {
                authorized_slots
                    .iter()
                    .filter(|s| matches_cand(s) && matches_model(s))
                    .collect()
            } else {
                exact_slots
            };
            if !model_slots.is_empty() {
                if let Some(hint) = demand.effort_hint.as_deref() {
                    if let Some(slot) = model_slots.iter().copied().find(|s| effort_is(s, hint)) {
                        return Some(slot);
                    }
                }
                if let Some(slot) = model_slots.iter().copied().find(|s| effort_is(s, "medium")) {
                    return Some(slot);
                }
                return model_slots.first().copied();
            }
        }
        // 3. 仅指定线路（未指定模型）时，选该线路上最贴合任务需求分的前沿槽位
        if wants_cand && !wants_model {
            let mut cand_slots: Vec<&AuthorizedSlot<'_>> = authorized_slots
                .iter()
                .filter(|s| matches_cand(s))
                .collect();
            cand_slots.sort_by(|a, b| {
                let a_ok = direct_veto(a).is_none();
                let b_ok = direct_veto(b).is_none();
                let a_meets = a.eff_score >= demand.required_score;
                let b_meets = b.eff_score >= demand.required_score;
                b_ok.cmp(&a_ok).then(b_meets.cmp(&a_meets)).then_with(|| {
                    (a.eff_score - demand.required_score)
                        .abs()
                        .partial_cmp(&(b.eff_score - demand.required_score).abs())
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
            });
            return cand_slots.first().copied();
        }
        None
    });

    let direct_pick = aux_matched_slot.map(|slot| (slot, direct_veto(slot)));
    let (chosen, alternatives) = if let Some((slot, None)) = direct_pick {
        // Aux 直选命中合法池且未被护栏拦下：直接落地，跳过本地效用打分，也不生成本地公式 Top4
        ai_direct_picked = true;
        (Some(slot_to_pick(slot, 0.0)), Vec::new())
    } else {
        if let Some(ext) = aux_proposed_pick {
            ai_direct_rejected_reason = Some(if let Some((slot, Some(veto))) = &direct_pick {
                format!(
                    "AI 直选的 {} / {} 被护栏拦下（{}），回退到本地打分选线",
                    slot.candidate.provider_name,
                    slot.model.as_deref().unwrap_or("默认模型"),
                    veto.label(
                        req.task
                            .previous_turn
                            .as_ref()
                            .and_then(PreviousTurn::model)
                    )
                )
            } else {
                let skipped_hit =
                    skipped
                        .iter()
                        .find(|s| match ext.selected_provider_id.as_deref() {
                            Some(pid) => s.provider_id.eq_ignore_ascii_case(pid),
                            None => ext.selected_candidate_index == Some(s.candidate_index),
                        });
                match skipped_hit {
                    Some(s) => format!(
                        "AI 直选的线路 {} 已被护栏排除（{}），回退到本地打分选线",
                        s.provider_id, s.reason
                    ),
                    None => format!(
                        "AI 直选的组合（providerId={}, model={}）不在当前可用前沿候选/模型范围内，回退到本地打分选线",
                        ext.selected_provider_id.as_deref().unwrap_or("-"),
                        ext.selected_model.as_deref().unwrap_or("-")
                    ),
                }
            });
        }

        // =====================================================================
        // Layer 2B: 本地规则效用打分引擎（仅本地模式 / 继承 / Jev / Aux 失败或被拒兜底执行）
        // =====================================================================
        let any_healthy_subscription = eligible
            .iter()
            .any(|(_, h)| h.is_subscription && h.measured && h.pressure < 0.60);
        let pool_avg_pressure = if eligible.is_empty() {
            0.0
        } else {
            eligible.iter().map(|(_, h)| h.pressure).sum::<f64>() / (eligible.len() as f64)
        };

        let (waste_weight, base_quota_weight, sub_bonus) = preference_weights(req.preference);
        let quota_weight = if req.prefer_max_quota {
            base_quota_weight
        } else {
            base_quota_weight * 0.35
        };

        let mut scored: Vec<(SmartPick, i64)> = Vec::with_capacity(authorized_slots.len());
        for slot in authorized_slots.iter().filter(|s| meets_escalation(s)) {
            let c = slot.candidate;
            let model_str = slot.model.as_deref().unwrap_or("");
            let sc_effort = scoring_effort(&c.cli, model_str, slot.effort.as_deref());

            // 能力软惩罚（vision 与上下文窗口）
            let gap =
                capability_shortfall(model_str, slot.resolved.profile.context_window, &demand);
            let mut capability_penalty = 0.0;
            if gap.vision {
                capability_penalty += 40.0;
            }
            if gap.context {
                capability_penalty += 35.0;
            }

            let rel_cost = slot.resolved.profile.relative_cost.unwrap_or(1.5);
            let total_cost_factor =
                (slot.cost_mult * (0.65 + rel_cost.ln_1p() * 0.45)).clamp(0.4, 6.0);

            // 1) 智能匹配分
            let mut utility = 100.0 - capability_penalty;
            if slot.eff_score < demand.required_score {
                let deficit = demand.required_score - slot.eff_score;
                utility -= deficit * 2.2;
                if slot.eff_score < demand.floor_score {
                    utility -= 24.0 + (demand.floor_score - slot.eff_score) * 3.0;
                }
            } else {
                // 质量优先或复杂/前沿任务：对过线后的有效智能增益给予边际加分，
                // 避免 100 分平顶导致所有旗舰模型因低倍率压力扣分更小而全部锁死在 effort=low。
                let excess = (slot.eff_score - demand.required_score).max(0.0);
                let quality_headroom_bonus = match (req.preference, demand.tier) {
                    (SmartPreference::Quality, TaskTier::Simple) => 0.0,
                    (SmartPreference::Quality, TaskTier::Standard) => excess.min(8.0) * 0.25,
                    (SmartPreference::Quality, TaskTier::Complex | TaskTier::Frontier) => {
                        excess.min(12.0) * 0.45
                    }
                    (SmartPreference::Balanced, TaskTier::Complex) => excess.min(8.0) * 0.25,
                    (SmartPreference::Balanced, TaskTier::Frontier) => excess.min(10.0) * 0.45,
                    _ => 0.0,
                };
                utility += quality_headroom_bonus;

                // 高于需求 6 分以上的通用过配部分，随额度紧张程度、模型成本与强度倍率扣分
                // （质量优先处理复杂/前沿任务，或均衡模式处理前沿任务时不做“过配浪费”倒扣，避免反过来惩罚强模型）
                let suppress_overshoot = (req.preference == SmartPreference::Quality
                    && matches!(demand.tier, TaskTier::Complex | TaskTier::Frontier))
                    || (req.preference == SmartPreference::Balanced
                        && demand.tier == TaskTier::Frontier);
                if !suppress_overshoot {
                    let overshoot = (slot.general_score - demand.required_score - 6.0).max(0.0);
                    let pressure_amp = 1.0 + pool_avg_pressure * 0.9 + slot.health.pressure * 0.8;
                    utility -= overshoot
                        * waste_weight
                        * pressure_amp
                        * (0.5 + total_cost_factor * 0.4)
                        * waste_cost_share(rel_cost);
                }
            }

            // 难度与推理强度自然对齐（额度健康时生效；额度吃紧 pressure>=0.65 自动退让给省额度逻辑）
            if let Some(level) = sc_effort {
                if slot.health.pressure < 0.65 {
                    let health_scale = ((0.65 - slot.health.pressure) / 0.45).clamp(0.0, 1.0);
                    let fit = match (demand.tier, req.preference, level) {
                        (TaskTier::Simple, _, "low" | "minimal" | "none") => 0.8,
                        (TaskTier::Standard, SmartPreference::Quality, "medium") => 2.0,
                        (TaskTier::Standard, SmartPreference::Quality, "high") => 1.5,
                        (
                            TaskTier::Standard,
                            SmartPreference::Quality,
                            "low" | "minimal" | "none",
                        ) => -1.5,
                        (TaskTier::Standard, SmartPreference::Balanced, "medium") => 1.2,
                        (TaskTier::Complex, SmartPreference::Quality, "high") => 3.5,
                        (TaskTier::Complex, SmartPreference::Quality, "medium" | "xhigh") => 2.0,
                        (TaskTier::Complex, SmartPreference::Quality, "max") => 1.0,
                        (
                            TaskTier::Complex,
                            SmartPreference::Quality,
                            "low" | "minimal" | "none",
                        ) => -4.0,
                        (TaskTier::Complex, SmartPreference::Balanced, "medium") => 2.5,
                        (TaskTier::Complex, SmartPreference::Balanced, "high") => 1.8,
                        (
                            TaskTier::Complex,
                            SmartPreference::Balanced,
                            "low" | "minimal" | "none",
                        ) => -2.5,
                        (TaskTier::Complex, SmartPreference::QuotaSaver, "medium") => 1.0,
                        (TaskTier::Frontier, SmartPreference::Quality, "xhigh") => 4.5,
                        (TaskTier::Frontier, SmartPreference::Quality, "high") => 4.0,
                        (TaskTier::Frontier, SmartPreference::Quality, "max") => 3.5,
                        (TaskTier::Frontier, SmartPreference::Quality, "medium") => 1.5,
                        (
                            TaskTier::Frontier,
                            SmartPreference::Quality,
                            "low" | "minimal" | "none",
                        ) => -6.0,
                        (TaskTier::Frontier, SmartPreference::Balanced, "high") => 2.8,
                        (TaskTier::Frontier, SmartPreference::Balanced, "medium") => 2.5,
                        (TaskTier::Frontier, SmartPreference::Balanced, "xhigh") => 2.0,
                        (
                            TaskTier::Frontier,
                            SmartPreference::Balanced,
                            "low" | "minimal" | "none",
                        ) => -4.5,
                        (TaskTier::Frontier, SmartPreference::QuotaSaver, "medium") => 2.0,
                        (TaskTier::Frontier, SmartPreference::QuotaSaver, "high") => 1.0,
                        (
                            TaskTier::Frontier,
                            SmartPreference::QuotaSaver,
                            "low" | "minimal" | "none",
                        ) => -2.0,
                        _ => 0.0,
                    };
                    utility += fit * health_scale;
                }
            }

            // 显式强度提示微调（agy 的提示对应型号名里的那一档）
            if let Some(hint) = demand.effort_hint.as_deref() {
                if sc_effort == Some(hint) {
                    utility += 3.0;
                }
            }

            // 2) 额度健康度分：高压线路 + 高强度倍率产生最大惩罚，自然引导“先降强度再换线路再降模型”
            utility -= slot.health.pressure * quota_weight * (0.55 + slot.cost_mult * 0.45);
            // 不是套餐的线路（按量、计费未知或无读数）在有健康订阅线路时轻微让位，避免订阅额度闲置。
            // 读出余额的按量线路同样让位：读到了余额不等于该先花它。
            if slot.health.billing != Billing::Subscription && any_healthy_subscription {
                utility -= sub_bonus;
            }
            // 快过期订阅窗口鼓励消耗
            if slot.health.use_it_or_lose_it_bonus > 0.0 && slot.eff_score >= demand.floor_score {
                utility += slot.health.use_it_or_lose_it_bonus;
            }
            // 成本微偏置（省额度模式下更明显）
            if req.preference == SmartPreference::QuotaSaver {
                utility -= total_cost_factor * 2.2;
            } else if req.preference == SmartPreference::Balanced {
                utility -= total_cost_factor * 0.8;
            }

            // 3) 粘性防抖、线路动态异常软降权 & 跨 CLI 切换成本
            let is_sticky_provider = req.sticky
                && req.sticky_provider_id.as_deref() == Some(c.provider_id.as_str())
                && req
                    .sticky_cli
                    .as_deref()
                    .is_none_or(|sc| sc == c.cli.as_str());
            if is_sticky_provider
                && slot.health.pressure < 0.72
                && slot.rhealth.state != "cooling_down"
            {
                utility += req.sticky_hysteresis;
            }
            if slot.rhealth.penalty > 0.0 {
                utility -= slot.rhealth.penalty;
            } else if slot.rhealth.recovered_by_refresh {
                utility += 1.0;
            }
            if c.cli != req.home_cli {
                utility -= req.cross_cli_penalty;
            }

            // 4) 同档位旧代让位（双保险：auto_model 已在候选层淘汰旧代，此处保底非 auto_model 场景）
            if slot.superseded {
                utility -= SUPERSEDED_TIER_PENALTY;
            }

            // 5) 用户原始优先级微弱平局打破
            utility -= (c.priority.clamp(0, 100) as f64) * 0.05;

            scored.push((slot_to_pick(slot, utility), c.priority));
        }

        scored.sort_by(|(a, pa), (b, pb)| {
            b.utility
                .partial_cmp(&a.utility)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| pa.cmp(pb))
                .then_with(|| a.candidate_index.cmp(&b.candidate_index))
        });

        let pick = scored.first().map(|(p, _)| p.clone());
        let alts: Vec<SmartPick> = scored.into_iter().skip(1).take(4).map(|(p, _)| p).collect();
        (pick, alts)
    };

    let mut health_notes: Vec<String> = Vec::new();
    for c in &req.candidates {
        if let Some(note) = c
            .route_health
            .as_ref()
            .and_then(|h| h.context_note.as_ref())
        {
            if !health_notes.contains(note) {
                health_notes.push(note.clone());
            }
        }
    }

    let reason_summary = match &chosen {
        Some(pick) => {
            let model_label = pick.model.as_deref().unwrap_or("默认模型");
            let effort_part = pick
                .effort
                .as_deref()
                .map(|e| format!("（强度 {e}）"))
                .unwrap_or_default();
            let quota_part = match (&pick.remaining_percent, &pick.balance) {
                (Some(rem), _) => format!(" · 额度余量 {rem:.0}%"),
                (None, Some(balance)) => format!(" · 余额{}", balance.display()),
                (None, None) => String::new(),
            };
            let health_part = if !health_notes.is_empty() {
                format!(
                    "；状态参考：{}",
                    health_notes
                        .iter()
                        .take(2)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join("；")
                )
            } else {
                String::new()
            };
            let previous_model = req
                .task
                .previous_turn
                .as_ref()
                .and_then(PreviousTurn::model);
            let escalation_part = match (escalation_bar, previous_model) {
                (Some(_), Some(prev)) => format!(" · 升档须强于上一轮 {prev}"),
                _ => String::new(),
            };
            if ai_direct_picked {
                let why = demand
                    .reason
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(|r| format!("（{r}）"))
                    .unwrap_or_default();
                format!(
                    "AI 直选 · {}任务{} → {} / {}{}（智能 {:.0} 分 · 需≥{:.0} 分{}{}）{}",
                    demand.tier.zh_label(),
                    why,
                    pick.provider_name,
                    model_label,
                    effort_part,
                    pick.effective_intelligence,
                    demand.required_score,
                    escalation_part,
                    quota_part,
                    health_part,
                )
            } else {
                format!(
                    "{}任务（需≥{:.0}分）→ {} / {}{}（智能 {:.0} 分{}{}）{}",
                    demand.tier.zh_label(),
                    demand.required_score,
                    pick.provider_name,
                    model_label,
                    effort_part,
                    pick.effective_intelligence,
                    escalation_part,
                    quota_part,
                    health_part,
                )
            }
        }
        None => "当前候选池中没有可用的线路（全部已耗尽、冷却或受限）".to_string(),
    };

    SmartSelectResult {
        demand,
        chosen,
        alternatives,
        skipped,
        reason_summary,
        health_notes,
        ai_direct_picked,
        ai_direct_rejected_reason,
    }
}

/// 组装供前端「详情弹窗」和历史落盘使用的结构化智能路由判定追踪数据。
/// 仅包含脱敏后的路由上下文、评估器原始请求/返回与候选打分明细，不含任何密钥。
pub fn build_routing_trace(
    req: &SmartSelectRequest,
    result: &SmartSelectResult,
    custom_rules: Option<&str>,
) -> Value {
    let candidates: Vec<Value> = req
        .candidates
        .iter()
        .map(|c| {
            let health = line_quota_health(c, req.now_ms, req.stale_after_ms);
            let rh = c.route_health.as_ref();
            json!({
                "index": c.index,
                "cli": c.cli,
                "providerId": c.provider_id,
                "providerName": c.provider_name,
                "enabled": c.enabled,
                "model": c.model,
                "modelOptions": c.model_options,
                "autoModel": c.auto_model,
                "effort": c.effort,
                "priority": c.priority,
                "isOfficial": c.is_official,
                "remainingPercent": health.effective_remaining_pct.map(|v| v.round()),
                "billing": health.billing,
                "billingHint": c.billing_hint,
                "fetchedAt": health.fetched_at_ms,
                "quotaState": health.state,
                "quotaStale": health.stale,
                "quotaWindows": health.windows,
                "balance": health.balance,
                "guardBlockedReason": c.guard_blocked_reason,
                "healthState": rh.map(|h| h.state.as_str()).unwrap_or("healthy"),
                "hardBlocked": rh.map(|h| h.hard_blocked).unwrap_or(false),
                "healthNote": rh.and_then(|h| h.context_note.as_deref()),
                "blockedModels": c.blocked_models,
            })
        })
        .collect();

    let evaluator_val = req
        .task
        .external_verdict
        .as_ref()
        .map(|ext| {
            let tr = ext.trace.as_ref();
            json!({
                "ok": ext.ok,
                "evaluator": tr.and_then(|t| t.evaluator.as_deref()).or(ext.source.as_deref()),
                "model": tr.and_then(|t| t.model.as_deref()).or(ext.evaluator_model.as_deref()),
                "code": ext.code,
                "latencyMs": ext.latency_ms,
                "cacheHit": tr.map(|t| t.cache_hit).unwrap_or(false),
                "timeoutMs": tr.and_then(|t| t.timeout_ms),
                "maxTokens": tr.and_then(|t| t.max_tokens),
                "systemPrompt": tr.and_then(|t| t.system_prompt.as_deref()),
                "userPrompt": tr.and_then(|t| t.user_prompt.as_deref()),
                "rawResponse": tr.and_then(|t| t.raw_response.as_deref()),
                "parsedVerdict": tr.and_then(|t| t.parsed_verdict.as_ref()),
                "error": tr.and_then(|t| t.error.as_deref()),
            })
        })
        .unwrap_or_else(|| {
            json!({
                "ok": true,
                "evaluator": "local",
                "model": Value::Null,
                "code": Value::Null,
                "latencyMs": result.demand.latency_ms,
                "cacheHit": false,
                "systemPrompt": Value::Null,
                "userPrompt": Value::Null,
                "rawResponse": Value::Null,
                "parsedVerdict": Value::Null,
                "error": Value::Null,
            })
        });

    let skipped_enriched: Vec<Value> = result
        .skipped
        .iter()
        .map(|s| {
            let name = req
                .candidates
                .iter()
                .find(|c| c.index == s.candidate_index && c.provider_id == s.provider_id)
                .map(|c| c.provider_name.as_str())
                .unwrap_or(s.provider_id.as_str());
            json!({
                "candidateIndex": s.candidate_index,
                "cli": s.cli,
                "providerId": s.provider_id,
                "providerName": name,
                "reason": s.reason,
            })
        })
        .collect();

    json!({
        "version": 1,
        "request": {
            "homeCli": req.home_cli,
            "preference": req.preference.as_str(),
            "preferenceLabel": req.preference.zh_label(),
            "allowCrossCli": req.allow_cross_cli,
            "allowAutoEffort": req.allow_auto_effort,
            "preferMaxQuota": req.prefer_max_quota,
            "sticky": req.sticky,
            "stickyProviderId": req.sticky_provider_id,
            "previousFailed": req.task.previous_failed,
            "attemptedProviderIds": req.attempted_provider_ids,
            "tierNudge": req.task.tier_nudge.map(|n| n.as_str()),
            "previousTurn": req.task.previous_turn,
            "previousModel": req.task.previous_turn.as_ref().and_then(PreviousTurn::model),
            "previousTier": req.task.previous_turn.as_ref().and_then(|p| p.tier).map(|t| t.as_str()),
            "customRules": custom_rules.and_then(clean_custom_rules),
            "promptText": clip_trace_text(&req.task.text, 2400),
            "candidateCount": req.candidates.len(),
            "candidates": candidates,
        },
        "evaluator": evaluator_val,
        "response": {
            "decisionMode": if result.ai_direct_picked { "ai_direct" } else { "rule_scored" },
            "aiDirectPicked": result.ai_direct_picked,
            "aiDirectRejectedReason": result.ai_direct_rejected_reason,
            "demand": {
                "tier": result.demand.tier.as_str(),
                "tierLabel": result.demand.tier.zh_label(),
                "domain": result.demand.domain,
                "complexity": result.demand.complexity,
                "requiredScore": result.demand.required_score,
                "confidence": result.demand.confidence,
                "source": result.demand.source,
                "reason": result.demand.reason,
                "fallbackReason": result.demand.fallback_reason,
                "effortHint": result.demand.effort_hint,
                "escalatedByRetry": result.demand.escalated_by_retry,
                "tierNudge": req.task.tier_nudge.map(|n| n.as_str()),
            },
            "chosen": result.chosen,
            "alternatives": result.alternatives,
            "skipped": skipped_enriched,
            "healthNotes": result.health_notes,
            "reasonSummary": result.reason_summary,
        },
    })
}

/// JSON 入口，供 gateway / addon 跨边界调用。
pub fn select_best_json(input: &str) -> Result<String, String> {
    let request: SmartSelectRequest = crate::json_lenient::from_str(input)
        .map_err(|e| format!("invalid_smart_select_request: {e}"))?;
    let result = select_best(&request);
    serde_json::to_string(&result).map_err(|e| e.to_string())
}
