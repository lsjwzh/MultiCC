use super::*;

/// 消息进入 Aux 评估前的门控结论。
///
/// 取代旧的「关键词黑名单短路」：旧实现只看当前这条消息的文本，把延续会话里的
/// 「继续/好的」与首轮寒暄同形误判——判定单元必须是「会话状态 × 当前消息」。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuxGate {
    /// 免评估：空文本，或首轮新会话里的极短寒暄——本地规则秒判即可，省下 Aux 调用。
    Skip,
    /// 极短延续指令且存在上次智能档位锚点：沿用上次档位（合成 inherited verdict），免调 Aux。
    Inherit,
    /// 送 Aux 语义评估（调用方负责把会话元信息填进 TaskEvalInput）。
    Eval,
}

/// 门控判定：一条消息该「本地秒判 / 继承上次档位 / 送 Aux」中的哪条路。
///
/// `last_tier` 是本会话上次智能判定留下的档位锚点（`autoProviderLastRoute.tier`），
/// 与缓存锁是否仍在 24h 窗口内无关——锁内由缓存复用整线，锁外靠它延续任务档位。
pub fn aux_gate(input: &TaskEvalInput, last_tier: Option<TaskTier>) -> AuxGate {
    let trimmed = input.text.trim();
    if trimmed.is_empty() {
        return AuxGate::Skip;
    }
    // 用户明确要求升/降档重判时，绝不跳过或仅继承旧档位，必须进入 Aux 重评。
    if input.tier_nudge.is_some()
        || input.has_images
        || input.attachment_count > 0
        || input.previous_failed
        || trimmed.contains("```")
    {
        return AuxGate::Eval;
    }
    let char_count = trimmed.chars().count();
    if char_count > 6 {
        return AuxGate::Eval;
    }
    // 极短消息：先查档位锚点——「继续」在延续一个复杂调试任务时继承 complex，
    // 而不是被词表当成寒暄判成 simple。
    if last_tier.is_some() {
        return AuxGate::Inherit;
    }
    // 无锚点但会话已有深度，或用户配置了自然语言自定义路由规则（本地规则引擎不解析
    // custom_rules，首轮短消息若被寒暄词表短路会导致 custom_rules 失效）：必须送 Aux。
    if input.context_tokens >= 4000
        || input.turn_count >= 2
        || input
            .custom_rules
            .as_deref()
            .and_then(clean_custom_rules)
            .is_some()
    {
        return AuxGate::Eval;
    }
    // 只有首轮新会话、无自定义规则的纯寒暄才值得省下这次 Aux 调用。
    let lower = trimmed.to_lowercase();
    let trivial = [
        "hi",
        "hey",
        "hello",
        "ok",
        "okay",
        "yes",
        "no",
        "thx",
        "thanks",
        "ping",
        "test",
        "你好",
        "您好",
        "在吗",
        "好的",
        "收到",
        "谢谢",
        "嗯",
        "哦",
        "好",
        "行",
        "继续",
        "はい",
        "ありがとう",
        "안녕",
        "감사",
        "merci",
        "danke",
        "hola",
    ];
    if trivial.contains(&lower.as_str()) {
        return AuxGate::Skip;
    }
    AuxGate::Eval
}

/// 24h Prompt Cache 保护锁的轻量破锁判定（独立于本地难度打分引擎）。
///
/// 仅检查客观破锁信号（用户显式升/降档、锁定线路进入冷却）与极轻量的显式纠错/深度思考
/// 触发词，不再为了决定要不要破锁而重复运行整套本地难度/领域打分 `evaluate_task`。
pub fn should_break_cache_lock(
    text: &str,
    turn_count: usize,
    tier_nudge: Option<TierNudge>,
    lock_cooling: bool,
) -> bool {
    if tier_nudge.is_some() || lock_cooling {
        return true;
    }
    let raw = text.trim();
    if raw.is_empty() {
        return false;
    }
    let rules = task_eval_rules::snapshot();
    let lower = raw.to_lowercase();
    let detected = task_eval_rules::detect_languages(raw);
    let mut active_sets: Vec<&PhraseSet> = Vec::with_capacity(detected.len() + 1);
    active_sets.push(&rules.common);
    for lang in &detected {
        if let Some(set) = rules.languages.get(*lang) {
            active_sets.push(set);
        }
    }
    let explicit_high = active_sets.iter().any(|set| {
        set.explicit_high
            .iter()
            .any(|needle| lower.contains(needle.as_str()))
    });
    if explicit_high {
        return true;
    }
    if turn_count > 0 {
        let retry_phrase = active_sets.iter().any(|set| {
            set.retry_phrases
                .iter()
                .any(|needle| lower.contains(needle.as_str()))
        });
        if retry_phrase {
            return true;
        }
    }
    false
}

/// 极短延续指令命中档位锚点时合成的继承判定：免调 Aux，沿用上次智能档位。
pub fn inherited_verdict(tier: TaskTier) -> ExternalVerdict {
    ExternalVerdict {
        ok: true,
        source: Some("inherited".to_string()),
        tier: Some(tier),
        complexity_score: Some(default_complexity_for_tier(tier)),
        confidence: Some(0.7),
        code: Some("session_inherit".to_string()),
        latency_ms: Some(0.0),
        reason: Some("极短延续指令，沿用会话上次判定".to_string()),
        ..Default::default()
    }
}

/// 失败重试（无自定义规则）时合成的继承判定：免调二次 Aux，沿用本轮（或会话）难度档位并交给本地智能打分。
pub fn failover_inherited_verdict(tier: TaskTier) -> ExternalVerdict {
    ExternalVerdict {
        ok: true,
        source: Some("inherited".to_string()),
        tier: Some(tier),
        complexity_score: Some(default_complexity_for_tier(tier)),
        confidence: Some(0.85),
        code: Some("failover_inherit".to_string()),
        latency_ms: Some(0.0),
        reason: Some("失败重试，沿用本轮任务难度并由本地智能打分选备选线路".to_string()),
        ..Default::default()
    }
}

/// 根据当前候选池构建传给 Aux AI 的「线路 + 模型智能表 + 推理强度（effort）表 + 额度」清单。
/// Which lines a smart pick may land on, before any task is scored. `select_best`
/// and the Aux candidate table read this one rule set, so the evaluator is never
/// shown a line the pick would then refuse. Quota health is judged separately.
#[derive(Clone, Debug)]
pub struct LinePolicy {
    pub home_cli: String,
    pub allow_cross_cli: bool,
    pub background_active: bool,
    pub attempted_provider_ids: Vec<String>,
}

impl LinePolicy {
    /// No line-level restriction beyond line health, for callers with no session.
    pub fn open() -> Self {
        Self {
            home_cli: String::new(),
            allow_cross_cli: true,
            background_active: false,
            attempted_provider_ids: Vec::new(),
        }
    }

    pub fn of(req: &SmartSelectRequest) -> Self {
        Self {
            home_cli: req.home_cli.clone(),
            allow_cross_cli: req.allow_cross_cli,
            background_active: req.background_active,
            attempted_provider_ids: req.attempted_provider_ids.clone(),
        }
    }

    /// Why `c` can never be picked from the pool, or `None` when it may be.
    pub fn exclusion(&self, c: &SmartCandidateInput) -> Option<&'static str> {
        if !c.enabled {
            return Some("disabled");
        }
        if self.attempted_provider_ids.contains(&c.provider_id) {
            return Some("already_attempted");
        }
        // A hard-blocked route (payment/credential/model failures, plus anything
        // inside its short cooldown) is never a smart-pool pick.
        if c.route_health.as_ref().is_some_and(|h| h.hard_blocked) {
            return Some("route_blocked");
        }
        if !c.cli_available {
            return Some("cli_unavailable");
        }
        if c.cli != self.home_cli {
            if self.background_active {
                return Some("background_task_lane_locked");
            }
            if !self.allow_cross_cli {
                return Some("cross_cli_disabled");
            }
        }
        None
    }
}

/// Least effective-score gain that counts as "stronger" on an escalated turn.
pub(super) const ESCALATION_MIN_GAIN: f64 = 1.0;

/// The least effective score an escalated turn may land on: one step above what
/// the previous turn ran, capped at the best the pool offers, so a pool with
/// nothing stronger stays on its strongest slot. `None` when not escalating.
pub(super) fn escalation_bar(
    req: &SmartSelectRequest,
    domain: &str,
    pool_scores: impl Iterator<Item = f64>,
) -> Option<f64> {
    if req.task.tier_nudge != Some(TierNudge::Up) {
        return None;
    }
    let previous = req.task.previous_turn.as_ref()?;
    let model = previous.model()?;
    let best = pool_scores.fold(f64::NEG_INFINITY, f64::max);
    if !best.is_finite() {
        return None;
    }
    Some((previous_turn_score(previous, model, domain) + ESCALATION_MIN_GAIN).min(best))
}

/// How the pool scores the model the previous turn ran, at the effort it ran:
/// agy carries the effort in the id, other lanes record it. A turn recorded
/// before the lane was stored reads an effort embedded in the id (erring strict).
pub(super) fn previous_turn_score(previous: &PreviousTurn, model: &str, domain: &str) -> f64 {
    let effort = match non_empty(&previous.cli) {
        Some("agy") => intelligence_catalog::embedded_effort(model),
        Some(_) => previous.effort(),
        None => previous
            .effort()
            .or_else(|| intelligence_catalog::embedded_effort(model)),
    };
    intelligence_catalog::effective_score(model, effort, Some(domain))
}

/// What a model lacks for this task. Local scoring turns each gap into a penalty;
/// an AI direct pick, which is not scored, hands such a pick back to local scoring.
pub(super) struct CapabilityShortfall {
    pub(super) vision: bool,
    pub(super) context: bool,
}

impl CapabilityShortfall {
    pub(super) fn any(&self) -> bool {
        self.vision || self.context
    }
}

pub(super) fn capability_shortfall(
    model: &str,
    context_window: Option<u64>,
    demand: &TaskDemand,
) -> CapabilityShortfall {
    CapabilityShortfall {
        vision: demand.needs_vision
            && intelligence_catalog::supports_capability(model, "vision") == Some(false),
        context: context_window.is_some_and(|window| demand.min_context_tokens > window),
    }
}

/// Why an AI direct pick is handed back to local scoring.
pub(super) enum DirectVeto {
    NotStronger,
    FailedLastTurn,
    Superseded,
    NoVision,
    ContextTooSmall,
}

impl DirectVeto {
    pub(super) fn label(&self, previous_model: Option<&str>) -> String {
        match self {
            Self::NotStronger => {
                format!("升档但不强于上一轮的 {}", previous_model.unwrap_or("模型"))
            }
            Self::FailedLastTurn => {
                "上一轮刚在这条线路的这个模型上失败，线路仍在恢复期".to_string()
            }
            Self::Superseded => "同档已有更新一代的模型".to_string(),
            Self::NoVision => "本轮需要识图，该模型不支持".to_string(),
            Self::ContextTooSmall => "上下文窗口装不下本轮内容".to_string(),
        }
    }
}

pub fn build_aux_candidate_specs(
    candidates: &[SmartCandidateInput],
    policy: &LinePolicy,
    now_ms: f64,
    stale_after_ms: f64,
    allow_auto_effort: bool,
) -> Vec<AuxCandidateSpec> {
    let mut specs = Vec::new();
    for c in candidates {
        if specs.len() >= MAX_AUX_CANDIDATES_IN_PROMPT {
            break;
        }
        // Never offer the Aux evaluator a line the smart pool would reject anyway.
        if policy.exclusion(c).is_some() {
            continue;
        }
        let base_health = line_quota_health(c, now_ms, stale_after_ms);
        if !base_health.usable {
            continue;
        }
        let mut model_specs = Vec::new();
        for model_opt in candidate_models(c) {
            // agy 的各模型分属不同配额桶：按模型自己的桶读余量与可用性
            let model_health = if c.cli == "agy" && model_opt.is_some() {
                let mh = model_quota_health(
                    c,
                    model_opt.as_deref().unwrap_or(""),
                    now_ms,
                    stale_after_ms,
                );
                if !mh.usable {
                    continue;
                }
                Some(mh)
            } else {
                None
            };
            let model_str = model_opt.as_deref().unwrap_or("");
            if model_is_hard_blocked(c, model_str) {
                continue;
            }
            let resolved = intelligence_catalog::resolve_model(model_str);
            let efforts: Vec<String> =
                candidate_efforts(c, model_opt.as_deref(), allow_auto_effort)
                    .into_iter()
                    .flatten()
                    .collect();
            // agy 的档位揉在型号名里、没有 efforts 列表：按该档的实际分数报给
            // 辅助模型，否则同一模型的各档在候选表里看起来完全一样。
            let base_score = match scoring_effort(&c.cli, model_str, None) {
                Some(level) => intelligence_catalog::effective_score(model_str, Some(level), None),
                None => resolved.profile.base_score,
            };
            model_specs.push(AuxModelSpec {
                model: model_str.to_string(),
                base_score: (base_score * 10.0).round() / 10.0,
                relative_cost: resolved.profile.relative_cost,
                efforts,
                remaining_percent: model_health
                    .as_ref()
                    .and_then(|h| h.effective_remaining_pct.map(|v| v.round())),
            });
        }
        if model_specs.is_empty() {
            continue;
        }
        specs.push(AuxCandidateSpec {
            index: c.index,
            cli: c.cli.clone(),
            provider_id: c.provider_id.clone(),
            provider_name: if c.provider_name.is_empty() {
                c.provider_id.clone()
            } else {
                c.provider_name.clone()
            },
            remaining_percent: base_health.effective_remaining_pct.map(|v| v.round()),
            quota_pressure: (base_health.pressure * 100.0).round() / 100.0,
            is_official: c.is_official,
            usable: true,
            health_note: c.route_health.as_ref().and_then(|h| h.context_note.clone()),
            models: model_specs,
            billing: base_health.billing,
            quota_windows: base_health.windows,
            balance: base_health.balance,
            quota_stale: base_health.stale,
            read_age_ms: base_health
                .fetched_at_ms
                .map(|fetched| (now_ms - fetched).max(0.0)),
        });
    }
    specs
}

/// How old a reading is, for the candidate table: `12分钟`, `5小时`, `3天`.
pub(super) fn read_age_label(age_ms: f64) -> String {
    let minutes = (age_ms / 60_000.0).round().max(1.0) as u64;
    if minutes < 60 {
        format!("{minutes}分钟")
    } else if minutes < 60 * 48 {
        format!("{}小时", minutes / 60)
    } else {
        format!("{}天", minutes / (60 * 24))
    }
}

/// The quota column of the candidate table. A plan reads as its tightest window
/// (`余量31%`), with every window spelled out when there are several; a
/// pay-as-you-go line reads as money (`余额¥12.21`). Usage has had time to grow
/// since an old reading, so what it says is an upper bound and it says so
/// (`余量≤22%（10小时前读数）`).
pub(super) fn quota_label(c: &AuxCandidateSpec) -> String {
    let age = || -> Option<String> {
        c.quota_stale.then(|| {
            c.read_age_ms
                .map(|age| format!("{}前读数", read_age_label(age)))
                .unwrap_or_else(|| "旧读数".to_string())
        })
    };
    if let Some(balance) = &c.balance {
        return match age() {
            Some(note) => format!("余额{}（{note}）", balance.display()),
            None => format!("余额{}", balance.display()),
        };
    }
    let Some(remaining) = c.remaining_percent else {
        return "余量未知".to_string();
    };
    let bound = if c.quota_stale { "≤" } else { "" };
    if c.quota_windows.len() > 1 {
        let each = c
            .quota_windows
            .iter()
            .map(|w| {
                format!(
                    "{} {bound}{}%",
                    w.label,
                    (100.0 - w.used_percent).max(0.0).round() as u64
                )
            })
            .collect::<Vec<_>>()
            .join("/");
        return match age() {
            Some(note) => format!("余量{bound}{remaining:.0}%（{each}，{note}）"),
            None => format!("余量{bound}{remaining:.0}%（{each}）"),
        };
    }
    match age() {
        Some(note) => format!("余量{bound}{remaining:.0}%（{note}）"),
        None => format!("余量{remaining:.0}%"),
    }
}

/// 生成候选线路与模型/强度表的稳定指纹，供 Aux 缓存隔离不同候选池与偏好。
pub fn aux_catalog_fingerprint(
    specs: &[AuxCandidateSpec],
    preference: Option<SmartPreference>,
    custom_rules: Option<&str>,
) -> String {
    let mut parts = Vec::with_capacity(specs.len() + 2);
    parts.push(format!("pref={}", preference.unwrap_or_default().as_str()));
    if let Some(rules) = custom_rules.map(str::trim).filter(|r| !r.is_empty()) {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        rules.hash(&mut hasher);
        parts.push(format!("rules={:x}", hasher.finish()));
    }
    for s in specs {
        let bucket = |v: f64| (v / 10.0).round() as i64 * 10;
        let models = s
            .models
            .iter()
            .map(|m| {
                // A model's own bucket (agy) is part of what the answer depends on.
                let own = m
                    .remaining_percent
                    .map(|v| format!("={}", bucket(v)))
                    .unwrap_or_default();
                format!("{}{}:{}", m.model, own, m.efforts.join("/"))
            })
            .collect::<Vec<_>>()
            .join(",");
        let rem = s
            .remaining_percent
            .map(|v| format!("{}", bucket(v)))
            .unwrap_or_else(|| "u".to_string());
        // Money moves with every call: whole units are change enough to re-judge.
        let money = s
            .balance
            .as_ref()
            .map(|b| format!("|{:?}", b.amount.round()))
            .unwrap_or_default();
        parts.push(format!(
            "{}|{}|{}|{}|{}{}|{}",
            s.index,
            s.cli,
            s.provider_id,
            s.billing.as_str(),
            rem,
            money,
            models
        ));
    }
    parts.join(";")
}

/// 为 Aux 候选表精准标注线路来源类型，避免把「借道共享账号」和「中转站」「国产直连」混为一谈。
pub(super) fn aux_route_kind_label(c: &AuxCandidateSpec) -> &'static str {
    let name_lower = c.provider_name.to_ascii_lowercase();
    let is_relay_station = c.provider_name.contains("中转")
        || name_lower.contains("relay")
        || name_lower.contains("proxy")
        || name_lower.contains("toapi")
        || name_lower.contains("oneapi")
        || name_lower.contains("newapi")
        || name_lower.contains("openrouter");
    if is_relay_station {
        return "中转站";
    }
    let is_borrowed = c.provider_name.contains("远程共享")
        || c.provider_name.contains("借道")
        || c.provider_name.contains("借用")
        || c.provider_name.contains("共享");
    if is_borrowed {
        return "借道共享账号";
    }
    if c.is_official {
        return "官方账号";
    }
    "第三方直连"
}

/// 构造给 Aux 辅助模型使用的紧凑语义评估与直选 `(system_prompt, user_prompt)`。
pub fn build_aux_eval_prompt(input: &TaskEvalInput) -> (String, String) {
    let has_catalog = !input.candidate_catalog.is_empty();
    let active_custom_rules = input
        .custom_rules
        .as_deref()
        .and_then(clean_custom_rules)
        .filter(|_| has_catalog);
    let effort_ref = {
        let defaults = &intelligence_catalog::snapshot().defaults;
        let ordered = [
            "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
        ];
        let mut items = Vec::new();
        for level in ordered {
            if let (Some(delta), Some(mult)) = (
                defaults.effort_delta.get(level),
                defaults.effort_cost_multiplier.get(level),
            ) {
                items.push(format!("{level}({delta:+.1}分/{mult:.2}x)"));
            }
        }
        items.join(", ")
    };

    let mut system_prompt = String::from(
        "你是 MultiCC 智能路由决策器。严格只返回一行合法 JSON（无 Markdown 代码块或多余文字），按字段顺序先用 check 简短核对规则与可用线路，再输出结论：\n",
    );
    if has_catalog {
        system_prompt.push_str(
            r#"{"check":"<=25字核对规则顺位与可用线路","tier":"simple|standard|complex|frontier","domain":"coding|architecture|debug|writing|quick|general","complexity":0-100,"confidence":0.0-1.0,"effortHint":"high|low|null","escalatedByRetry":false,"reason":"<=20字中文理由","selectedCandidateIndex":候选#编号整数,"selectedModel":"精确模型名或null","selectedEffort":"精确档位或null"}"#,
        );
    } else {
        system_prompt.push_str(
            r#"{"check":"<=20字核对任务难度","tier":"simple|standard|complex|frontier","domain":"coding|architecture|debug|writing|quick|general","complexity":0-100,"confidence":0.0-1.0,"effortHint":"high|low|null","escalatedByRetry":false,"reason":"<=20字中文理由"}"#,
        );
    }
    system_prompt.push_str(
        "\n难度档位：simple(0-39)简短问答/翻译/轻度文本；standard(40-64)常规编码/单文件改动/普通排错；complex(65-84)多模块重构/疑难调试/复杂设计；frontier(85-100)核心架构/并发分布式/极难根因。\n\
        延续会话：若 turn>1 或 contextTokens 较大，用户仅说「继续/接着做/好的」等短语时，按所延续任务的真实难度判定，不要按字面长度判 simple；若用户在纠错/要求重做则 escalatedByRetry=true。",
    );
    if has_catalog {
        system_prompt.push_str(
            "\n选型字段约束：selectedCandidateIndex 必须是下方表中的 #编号整数；selectedModel 必须精确来自该线路的 models（仅(默认)时填 null）；selectedEffort 必须精确来自该模型支持的 efforts（无 efforts 时填 null）。\n\
            表内记号：type 为线路来源；计费=套餐 指按周期订阅的定额（余量取最紧的窗口，括号内为各窗口余量），计费=按量 指按 token 扣减余额（余额为剩余金额），计费=未知 表示暂无依据；余量/余额后的「≤」与「N前读数」表示读数已旧、实际只会更少；模型名后的「余N%」是该模型自己那一份额度。",
        );
        if let Some(rules) = active_custom_rules.as_deref() {
            system_prompt.push_str(&format!(
                "\n【最高优先级约束 · 用户自定义路由规则】：\n\
                下方 <custom_rules> 为最高优先级，只要对应线路在下方可用表中存在且未耗尽/冷却，必须严格按其顺位、账号类型（官方账号/借道共享账号/中转站/第三方直连）、CLI 与模型选择，**强制覆盖**默认选型原则、preference 和默认难度映射。\n\
                - 从第1顺位开始逐项检查下方可用表；仅当靠前顺位不在表中或已耗尽时，才顺延下一顺位。\n\
                - 若用户本轮消息显式点名某个模型或线路：该模型在可用表中存在则优先用它；若该模型不在可用表中（如已异常排除），不要跳去更低顺位，应回到 <custom_rules> 第1顺位选最靠前的可用线路。\n\
                - 同顺位多条线路可用时，优先余量更充足（避开 <10% 告急线路）及最新代模型（避开标有「旧代」的模型）。\n\
                <custom_rules>\n{rules}\n</custom_rules>\n\
                默认选型原则（仅未与 <custom_rules> 冲突时生效）：simple 用低耗轻量模型与 low；standard 用中等模型与 medium；complex/frontier 用高智能最新代模型与 medium/high（不要给复杂任务选 low）；优先避开异常/冷却与低余量线路。"
            ));
        } else {
            system_prompt.push_str(
                "\n选型原则：simple 用低耗轻量模型与 low；standard 用中等模型与 medium；complex/frontier 用高智能最新代模型与 medium/high（不要给复杂任务选 low）；同档优先最新代模型（避开标有「旧代」的模型）与余量更充足的线路；避开异常/冷却提示线路。",
            );
        }
    }
    if !effort_ref.is_empty() {
        system_prompt.push_str(&format!(
            "\n推理强度参考（智能增益/额度消耗倍率）：{effort_ref}"
        ));
    }
    if let Some(nudge) = input.tier_nudge {
        let direction = match nudge {
            TierNudge::Up => "升一档（选用更高档位 tier 及更强模型/更高 effort，复杂/升档任务选 medium 或 high，不要停在 low）",
            TierNudge::Down => "降一档（选用更低档位 tier 及更轻量模型/更低 effort）",
        };
        let mut baseline_parts: Vec<String> = Vec::new();
        if let Some(previous) = input.previous_turn.as_ref() {
            if let Some(model) = previous.model() {
                baseline_parts.push(format!("model={model}"));
            }
            if let Some(effort) = previous.effort() {
                baseline_parts.push(format!("effort={effort}"));
            }
            if let Some(tier) = previous.tier {
                baseline_parts.push(format!("tier={}({})", tier.as_str(), tier.zh_label()));
            }
        }
        let baseline_note = if baseline_parts.is_empty() {
            String::new()
        } else {
            let joined = baseline_parts.join(", ");
            match nudge {
                TierNudge::Up => format!(
                    "；上一轮为「{joined}」，请以此为下限基线，务必选出严格更强的模型或更高 effort"
                ),
                TierNudge::Down => format!(
                    "；上一轮为「{joined}」，请以此为上限基线，选出更低档位或更轻量的模型/effort"
                ),
            }
        };
        system_prompt.push_str(&format!(
            "\n用户显式重判指令：本次明确要求「{direction}」{baseline_note}，并在 reason 中简短注明。"
        ));
    }

    let raw = input.text.trim();
    let chars: Vec<char> = raw.chars().collect();
    let clipped = if chars.len() > MAX_AUX_PROMPT_CHARS {
        let head: String = chars[..1600].iter().collect();
        let tail: String = chars[chars.len() - 600..].iter().collect();
        format!(
            "{head}\n...[已省略中间 {} 字符]...\n{tail}",
            chars.len() - 2200
        )
    } else {
        raw.to_string()
    };

    let mut meta_parts: Vec<String> = Vec::new();
    if let Some(pref) = input.preference {
        meta_parts.push(format!("preference={}({})", pref.as_str(), pref.zh_label()));
    }
    if input.context_tokens > 0 {
        meta_parts.push(format!("contextTokens={}", input.context_tokens));
    }
    if input.attachment_count > 0 {
        meta_parts.push(format!("attachments={}", input.attachment_count));
    }
    if input.has_images {
        meta_parts.push("hasImages=true".to_string());
    }
    if input.turn_count > 1 {
        meta_parts.push(format!("turn={}", input.turn_count));
    }
    if input.previous_failed {
        meta_parts.push("previousFailed=true".to_string());
    }
    if let Some(nudge) = input.tier_nudge {
        meta_parts.push(format!(
            "tierNudge={}({})",
            nudge.as_str(),
            nudge.zh_label()
        ));
    }

    let mut sections: Vec<String> = Vec::new();
    if !meta_parts.is_empty() {
        sections.push(format!("元信息：{}", meta_parts.join(", ")));
    }
    if has_catalog {
        // 跨整个可用池识别最新代档位，以便在表里明确标出同档「旧代」模型（如池中已有 opus-5-5 时的 opus-5）
        let pool_newest_tiers: HashSet<String> = input
            .candidate_catalog
            .iter()
            .take(MAX_AUX_CANDIDATES_IN_PROMPT)
            .flat_map(|c| c.models.iter())
            .filter(|m| !m.model.is_empty())
            .filter_map(|m| intelligence_catalog::tier_standing(&m.model))
            .filter_map(|(group, is_newest)| is_newest.then_some(group))
            .collect();

        // 按「有具体模型优先 → 账号类型（借道/官方/中转/第三方）→ 余量健康优先（非<10%告急优先）」排序，
        // 减少非思考模型的扫描负担并防止低余量/占位线路排在最前面干扰首顺位选择。
        let mut ordered: Vec<&AuxCandidateSpec> = input
            .candidate_catalog
            .iter()
            .take(MAX_AUX_CANDIDATES_IN_PROMPT)
            .collect();
        ordered.sort_by(|a, b| {
            let a_placeholder = a.models.iter().all(|m| m.model.is_empty());
            let b_placeholder = b.models.iter().all(|m| m.model.is_empty());
            let kind_rank = |c: &AuxCandidateSpec| match aux_route_kind_label(c) {
                "借道共享账号" => 0u8,
                "官方账号" => 1u8,
                "中转站" => 2u8,
                _ => 3u8,
            };
            let low_quota_rank = |c: &AuxCandidateSpec| match c.remaining_percent {
                Some(rem) if rem < 10.0 => 1u8,
                _ => 0u8,
            };
            a_placeholder
                .cmp(&b_placeholder)
                .then_with(|| kind_rank(a).cmp(&kind_rank(b)))
                .then_with(|| low_quota_rank(a).cmp(&low_quota_rank(b)))
                .then_with(|| {
                    let ra = a.remaining_percent.unwrap_or(50.0);
                    let rb = b.remaining_percent.unwrap_or(50.0);
                    rb.partial_cmp(&ra).unwrap_or(std::cmp::Ordering::Equal)
                })
                .then_with(|| a.index.cmp(&b.index))
        });

        let mut lines = Vec::with_capacity(ordered.len() + 1);
        lines.push("可用线路与模型/强度表：".to_string());
        for c in ordered {
            // A line whose models draw on different buckets states no quota of
            // its own; each model then carries its own.
            let quota_str = if c.remaining_percent.is_none()
                && c.models.iter().all(|m| m.remaining_percent.is_some())
            {
                String::new()
            } else {
                quota_label(c)
            };
            let health_str = c
                .health_note
                .as_deref()
                .map(|n| format!(" 状态:{n}"))
                .unwrap_or_default();
            // 若该线路下所有模型共用同一套 efforts 列表，合并写一次以大幅精简输入 token
            let shared_efforts: Option<&[String]> = c.models.first().and_then(|first| {
                if !first.efforts.is_empty() && c.models.iter().all(|m| m.efforts == first.efforts)
                {
                    Some(first.efforts.as_slice())
                } else {
                    None
                }
            });
            let models_str = c
                .models
                .iter()
                .map(|m| {
                    let name = if m.model.is_empty() {
                        "(默认)"
                    } else {
                        m.model.as_str()
                    };
                    let superseded_tag = if !m.model.is_empty()
                        && intelligence_catalog::tier_standing(&m.model).is_some_and(
                            |(group, is_newest)| !is_newest && pool_newest_tiers.contains(&group),
                        ) {
                        ",旧代"
                    } else {
                        ""
                    };
                    let cost = m
                        .relative_cost
                        .map(|v| format!(",费{v:.1}"))
                        .unwrap_or_default();
                    let eff = if shared_efforts.is_some() || m.efforts.is_empty() {
                        String::new()
                    } else {
                        format!(",efforts:[{}]", m.efforts.join("/"))
                    };
                    let own = m
                        .remaining_percent
                        .map(|rem| format!(",余{rem:.0}%"))
                        .unwrap_or_default();
                    format!(
                        "{name}(分{:.0}{cost}{superseded_tag}{eff}{own})",
                        m.base_score
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            let shared_eff_str = shared_efforts
                .map(|e| format!(" efforts:[{}]", e.join("/")))
                .unwrap_or_default();
            let kind = aux_route_kind_label(c);
            lines.push(format!(
                "[#{}] cli={} name={} type={} 计费={}{}{} models=[{}]{}",
                c.index,
                c.cli,
                c.provider_name,
                kind,
                c.billing.zh_label(),
                if quota_str.is_empty() {
                    String::new()
                } else {
                    format!(" {quota_str}")
                },
                health_str,
                models_str,
                shared_eff_str
            ));
        }
        sections.push(lines.join("\n"));
    }
    if let Some(section) = input
        .previous_turn
        .as_ref()
        .and_then(|p| p.aux_section(&input.candidate_catalog))
    {
        sections.push(section);
    }
    if !input.route_health_notes.is_empty() {
        let joined = input
            .route_health_notes
            .iter()
            .take(5)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("；");
        if !joined.is_empty() {
            sections.push(format!("当前线路运行/异常参考：{joined}"));
        }
    }
    sections.push(format!("用户消息：\n{clipped}"));
    let user_prompt = sections.join("\n");
    (system_prompt, user_prompt)
}

pub(super) fn extract_first_json_object(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    let start = bytes.iter().position(|&b| b == b'{')?;
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (offset, &b) in bytes[start..].iter().enumerate() {
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' => depth += 1,
            b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(&trimmed[start..=start + offset]);
                }
            }
            _ => {}
        }
    }
    None
}

pub(super) fn parse_tier_str(raw: &str) -> Option<TaskTier> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "simple" | "easy" | "low" | "trivial" | "quick" => Some(TaskTier::Simple),
        "standard" | "normal" | "medium" | "moderate" => Some(TaskTier::Standard),
        "complex" | "hard" | "high" | "advanced" => Some(TaskTier::Complex),
        "frontier" | "expert" | "extreme" | "very_hard" | "max" => Some(TaskTier::Frontier),
        _ => None,
    }
}

pub(super) fn normalize_domain_str(raw: &str) -> Option<String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "coding" | "code" | "dev" | "programming" => Some("coding".to_string()),
        "architecture" | "arch" | "design" | "system" => Some("architecture".to_string()),
        "debug" | "debugging" | "bug" | "troubleshoot" => Some("debug".to_string()),
        "writing" | "write" | "docs" | "doc" | "translate" => Some("writing".to_string()),
        "quick" | "chat" | "qa" | "simple" => Some("quick".to_string()),
        "general" | "other" => Some("general".to_string()),
        _ => None,
    }
}

pub(super) fn default_complexity_for_tier(tier: TaskTier) -> f64 {
    match tier {
        TaskTier::Simple => 24.0,
        TaskTier::Standard => 52.0,
        TaskTier::Complex => 74.0,
        TaskTier::Frontier => 92.0,
    }
}

pub(super) fn normalize_aux_effort(raw: &str) -> Option<String> {
    let lower = raw.trim().to_ascii_lowercase();
    match lower.as_str() {
        "none" | "off" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max" | "ultra" => {
            Some(lower)
        }
        _ => None,
    }
}

/// 严格解析 Aux 辅助模型返回的语义评估与选型 JSON，失败时返回错误码以便回退本地规则。
pub fn parse_aux_eval_response(
    raw: &str,
    latency_ms: Option<f64>,
) -> Result<ExternalVerdict, &'static str> {
    let slice = extract_first_json_object(raw).ok_or("aux_parse_no_json")?;
    let val: Value = serde_json::from_str(slice).map_err(|_| "aux_parse_invalid_json")?;
    let obj = val.as_object().ok_or("aux_parse_not_object")?;

    let selected_candidate_index = obj
        .get("selectedCandidateIndex")
        .or_else(|| obj.get("candidateIndex"))
        .or_else(|| obj.get("idx"))
        .and_then(|v| {
            v.as_u64().or_else(|| {
                v.as_str()
                    .and_then(|s| s.trim().trim_start_matches('#').parse::<u64>().ok())
            })
        })
        .map(|n| n as usize);
    let selected_provider_id = obj
        .get("selectedProviderId")
        .or_else(|| obj.get("providerId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 180)
        .map(str::to_string);
    let selected_cli = obj
        .get("selectedCli")
        .or_else(|| obj.get("cli"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty() && s.len() <= 40);
    let selected_model = obj
        .get("selectedModel")
        .or_else(|| obj.get("model"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "(默认)" && s.len() <= 160)
        .map(str::to_string);
    let selected_effort = obj
        .get("selectedEffort")
        .or_else(|| obj.get("effort"))
        .and_then(Value::as_str)
        .and_then(normalize_aux_effort);

    let tier = obj
        .get("tier")
        .and_then(Value::as_str)
        .and_then(parse_tier_str);
    let complexity_opt = obj
        .get("complexity")
        .or_else(|| obj.get("complexityScore"))
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite())
        .map(|n| {
            if n <= 1.0 && n > 0.0 && obj.get("complexityScore").is_some() {
                (n * 100.0).clamp(0.0, 100.0)
            } else {
                n.clamp(0.0, 100.0)
            }
        });
    let has_direct_pick = selected_candidate_index.is_some()
        || selected_provider_id.is_some()
        || selected_model.is_some();
    let resolved_tier = match (tier, complexity_opt) {
        (Some(t), _) => t,
        (None, Some(c)) => {
            let th = &task_eval_rules::snapshot().scoring.tier_thresholds;
            if c >= th.frontier {
                TaskTier::Frontier
            } else if c >= th.complex {
                TaskTier::Complex
            } else if c >= th.standard {
                TaskTier::Standard
            } else {
                TaskTier::Simple
            }
        }
        (None, None) if has_direct_pick => TaskTier::Standard,
        (None, None) => return Err("aux_parse_missing_tier"),
    };
    let complexity = complexity_opt.unwrap_or_else(|| default_complexity_for_tier(resolved_tier));
    let domain = obj
        .get("domain")
        .and_then(Value::as_str)
        .and_then(normalize_domain_str);
    let confidence = obj
        .get("confidence")
        .and_then(Value::as_f64)
        .filter(|c| c.is_finite())
        .map(|c| c.clamp(0.0, 1.0))
        .unwrap_or(0.85);
    let effort_hint = obj
        .get("effortHint")
        .or_else(|| obj.get("effort"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| matches!(s.as_str(), "low" | "medium" | "high"));
    let escalated_by_retry = obj.get("escalatedByRetry").and_then(Value::as_bool);
    let reason = obj
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(120).collect::<String>());
    let tier_index = match resolved_tier {
        TaskTier::Simple => 0,
        TaskTier::Standard => 1,
        TaskTier::Complex => 2,
        TaskTier::Frontier => 3,
    };

    Ok(ExternalVerdict {
        ok: true,
        source: Some("aux".to_string()),
        tier: Some(resolved_tier),
        domain,
        effort_hint,
        escalated_by_retry,
        reason,
        code: Some("aux_semantic".to_string()),
        latency_ms,
        tier_index: Some(tier_index),
        tier_count: Some(4),
        complexity_score: Some(complexity),
        confidence: Some(confidence),
        selected_candidate_index,
        selected_provider_id,
        selected_cli,
        selected_model,
        selected_effort,
        evaluator_model: None,
        trace: Some(EvalTrace {
            evaluator: Some("aux".to_string()),
            raw_response: Some(clip_trace_text(raw, 6_000)),
            parsed_verdict: Some(val),
            ..Default::default()
        }),
    })
}

/// 构造一条 Aux 降级标记，供 `evaluate_task` 无缝回退到本地多语言规则并保留降级原因。
pub fn aux_fallback_verdict(code: impl Into<String>, latency_ms: Option<f64>) -> ExternalVerdict {
    ExternalVerdict {
        ok: false,
        source: Some("aux".to_string()),
        code: Some(code.into()),
        latency_ms,
        ..Default::default()
    }
}
