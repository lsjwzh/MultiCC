use super::*;

pub(super) fn contains_any_owned(haystack: &str, sets: &[&[String]]) -> bool {
    sets.iter()
        .any(|list| list.iter().any(|needle| haystack.contains(needle.as_str())))
}

pub(super) fn count_matches_owned(haystack: &str, sets: &[&[String]]) -> usize {
    sets.iter()
        .map(|list| {
            list.iter()
                .filter(|needle| haystack.contains(needle.as_str()))
                .count()
        })
        .sum()
}

/// 根据 tier 查找标准需求分与下限分。
pub(super) fn tier_score_bounds(
    scoring: &task_eval_rules::ScoringParams,
    tier: TaskTier,
) -> (f64, f64) {
    match tier {
        TaskTier::Simple => (
            scoring.tier_required_scores.simple,
            scoring.tier_floor_scores.simple,
        ),
        TaskTier::Standard => (
            scoring.tier_required_scores.standard,
            scoring.tier_floor_scores.standard,
        ),
        TaskTier::Complex => (
            scoring.tier_required_scores.complex,
            scoring.tier_floor_scores.complex,
        ),
        TaskTier::Frontier => (
            scoring.tier_required_scores.frontier,
            scoring.tier_floor_scores.frontier,
        ),
    }
}

/// 纯 Aux 决策引擎任务需求构造：完全不运行本地多语言词表与本地打分，
/// 仅保留客观硬护栏（如真实上一轮执行失败 `previous_failed`）。
pub(super) fn evaluate_task_from_aux(input: &TaskEvalInput, ext: &ExternalVerdict) -> TaskDemand {
    let rules = task_eval_rules::snapshot();
    let scoring = &rules.scoring;
    let char_count = input.text.trim().chars().count();

    let mut tier = ext.tier.unwrap_or_else(|| {
        let c = ext
            .complexity_score
            .filter(|s| s.is_finite())
            .unwrap_or(scoring.base_score)
            .clamp(0.0, 100.0);
        if c >= scoring.tier_thresholds.frontier {
            TaskTier::Frontier
        } else if c >= scoring.tier_thresholds.complex {
            TaskTier::Complex
        } else if c >= scoring.tier_thresholds.standard {
            TaskTier::Standard
        } else {
            TaskTier::Simple
        }
    });
    let mut score = ext
        .complexity_score
        .filter(|s| s.is_finite())
        .map(|s| s.clamp(0.0, 100.0))
        .unwrap_or_else(|| default_complexity_for_tier(tier));

    // 仅采纳 Aux 自身判断或真实执行失败信号（不混入本地 retry_phrases 词表）
    let escalated_by_retry = input.previous_failed || ext.escalated_by_retry == Some(true);
    let mut effort_hint = ext.effort_hint.clone().filter(|s| !s.is_empty());
    if escalated_by_retry {
        score = score.max(scoring.retry_escalation_min_score);
        if tier == TaskTier::Simple {
            tier = TaskTier::Standard;
        }
        if effort_hint.as_deref() == Some("low") {
            effort_hint = None;
        }
    }

    // tier_nudge 已直接注入 Aux 提示词，由 Aux 自主给出调整后的 tier 与直选模型，
    // 不再用本地规则二次篡改 Aux 的档位；仅在 reason 未提及时补一句简短标注。
    let mut final_reason = ext.reason.clone();
    if let Some(nudge) = input.tier_nudge {
        let label = nudge.zh_label();
        let already_noted = final_reason
            .as_deref()
            .is_some_and(|r| r.contains(label) || r.contains("重判"));
        if !already_noted {
            let note = format!("已按用户要求{label}重判");
            final_reason = Some(match final_reason.take() {
                Some(reason) if !reason.trim().is_empty() => format!("{reason}；{note}"),
                _ => note,
            });
        }
    }

    let (required_score, floor_score) = tier_score_bounds(scoring, tier);
    let min_context_tokens = input.context_tokens.saturating_add((char_count as u64) / 2);

    TaskDemand {
        tier,
        complexity: score.clamp(0.0, 100.0),
        required_score,
        floor_score,
        domain: ext
            .domain
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "general".to_string()),
        needs_vision: input.has_images,
        min_context_tokens,
        escalated_by_retry,
        effort_hint,
        confidence: ext
            .confidence
            .filter(|c| c.is_finite())
            .map(|c| c.clamp(0.0, 1.0))
            .unwrap_or(0.85),
        source: "aux".to_string(),
        detected_languages: Vec::new(),
        rules_revision: rules.revision,
        reason: final_reason,
        fallback_reason: None,
        latency_ms: ext.latency_ms,
    }
}

/// 会话极短延续指令继承上次档位锚点（无需调用 Aux，也无需跑本地词表打分）。
pub(super) fn evaluate_task_inherited(input: &TaskEvalInput, ext: &ExternalVerdict) -> TaskDemand {
    let rules = task_eval_rules::snapshot();
    let scoring = &rules.scoring;
    let char_count = input.text.trim().chars().count();
    let mut tier = ext.tier.unwrap_or(TaskTier::Standard);
    let mut score = ext
        .complexity_score
        .filter(|s| s.is_finite())
        .map(|s| s.clamp(0.0, 100.0))
        .unwrap_or_else(|| default_complexity_for_tier(tier));
    let escalated_by_retry = input.previous_failed || ext.escalated_by_retry == Some(true);
    if escalated_by_retry {
        score = score.max(scoring.retry_escalation_min_score);
        if tier == TaskTier::Simple {
            tier = TaskTier::Standard;
        }
    }
    let mut final_reason = ext.reason.clone();
    if let Some(nudge) = input.tier_nudge {
        let shifted =
            nudge.apply_with_baseline(tier, input.previous_turn.as_ref().and_then(|p| p.tier));
        if shifted != tier {
            tier = shifted;
            let note = format!("已按用户要求{}重判", nudge.zh_label());
            final_reason = Some(match final_reason.take() {
                Some(reason) if !reason.trim().is_empty() => format!("{reason}；{note}"),
                _ => note,
            });
        }
    }
    let (required_score, floor_score) = tier_score_bounds(scoring, tier);
    TaskDemand {
        tier,
        complexity: score.clamp(0.0, 100.0),
        required_score,
        floor_score,
        domain: ext
            .domain
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "general".to_string()),
        needs_vision: input.has_images,
        min_context_tokens: input.context_tokens.saturating_add((char_count as u64) / 2),
        escalated_by_retry,
        effort_hint: ext.effort_hint.clone().filter(|s| !s.is_empty()),
        confidence: ext
            .confidence
            .filter(|c| c.is_finite())
            .map(|c| c.clamp(0.0, 1.0))
            .unwrap_or(0.7),
        source: "inherited".to_string(),
        detected_languages: Vec::new(),
        rules_revision: rules.revision,
        reason: final_reason,
        fallback_reason: None,
        latency_ms: ext.latency_ms,
    }
}

/// 任务难度与领域评估总入口：严格按策略引擎分支，Aux 成功时完全跳过本地词表规则；
/// 仅在本地模式、Jev 融合或 Aux 降级兜底时才运行本地多语言规则引擎。
#[allow(clippy::unnecessary_lazy_evaluations)]
pub fn evaluate_task(input: &TaskEvalInput) -> TaskDemand {
    if let Some(ext) = input.external_verdict.as_ref() {
        if ext.ok {
            match ext.source.as_deref() {
                Some("aux") => return evaluate_task_from_aux(input, ext),
                Some("inherited") => return evaluate_task_inherited(input, ext),
                _ => {}
            }
        }
    }
    evaluate_task_local(input)
}

/// 纯本地零延迟（多语言、GitHub 托管规则表）任务评估，兼支持 Jev L2 融合与 Aux 失败降级兜底。
#[allow(clippy::unnecessary_lazy_evaluations)]
pub(super) fn evaluate_task_local(input: &TaskEvalInput) -> TaskDemand {
    let rules = task_eval_rules::snapshot();
    let scoring = &rules.scoring;
    let raw = input.text.trim();
    // 使用 Unicode lowercase 以正确匹配西/法/德等带变音符号语言
    let lower = raw.to_lowercase();
    let char_count = raw.chars().count();
    let line_count = raw.lines().count();
    let code_blocks = raw.matches("```").count() / 2;

    let detected = task_eval_rules::detect_languages(raw);
    let mut active_sets: Vec<&PhraseSet> = Vec::with_capacity(detected.len() + 1);
    active_sets.push(&rules.common);
    for lang in &detected {
        if let Some(set) = rules.languages.get(*lang) {
            active_sets.push(set);
        }
    }

    let collect = |pick: fn(&PhraseSet) -> &[String]| -> Vec<&[String]> {
        active_sets.iter().map(|set| pick(set)).collect()
    };

    let arch_hits = count_matches_owned(&lower, &collect(|s| &s.architecture));
    let debug_hits = count_matches_owned(&lower, &collect(|s| &s.debug));
    let coding_hits = count_matches_owned(&lower, &collect(|s| &s.coding));
    let quick_hits = count_matches_owned(&lower, &collect(|s| &s.quick));
    let writing_hits = count_matches_owned(&lower, &collect(|s| &s.writing));

    let domain = if arch_hits > 0 {
        "architecture"
    } else if debug_hits > 0 {
        "debug"
    } else if coding_hits > 0 || code_blocks > 0 {
        "coding"
    } else if quick_hits > 0 && char_count < 160 {
        "quick"
    } else if writing_hits > 0 {
        "writing"
    } else {
        "general"
    };

    // 复杂度打分（0..=100）
    let mut score: f64 = scoring.base_score;

    // 长度与结构
    if char_count <= 24 && code_blocks == 0 && input.attachment_count == 0 {
        score -= 14.0;
    } else if char_count <= 80 && code_blocks == 0 {
        score -= 6.0;
    } else if char_count >= 2500 {
        score += 22.0;
    } else if char_count >= 1000 {
        score += 15.0;
    } else if char_count >= 350 {
        score += 8.0;
    }

    if line_count >= 20 {
        score += 8.0;
    } else if line_count >= 8 {
        score += 4.0;
    }
    if code_blocks >= 2 {
        score += 12.0;
    } else if code_blocks == 1 {
        score += 6.0;
    }
    if input.attachment_count > 0 {
        score += (input.attachment_count.min(4) as f64) * 4.0;
    }
    if input.context_tokens >= 120_000 {
        score += 12.0;
    } else if input.context_tokens >= 40_000 {
        score += 6.0;
    }

    // 意图强信号
    score += (arch_hits.min(3) as f64) * 14.0;
    score += (debug_hits.min(3) as f64) * 9.0;
    score += (coding_hits.min(3) as f64) * 5.0;

    // 高难度短句底线保护（避免短句承载高难任务被误判）
    let frontier_signal = contains_any_owned(&lower, &collect(|s| &s.frontier_signals));
    let complex_signal =
        arch_hits > 0 || contains_any_owned(&lower, &collect(|s| &s.complex_signals));

    if frontier_signal {
        score = score.max(scoring.frontier_min_score);
    } else if complex_signal {
        score = score.max(scoring.complex_min_score);
    } else if quick_hits > 0
        && coding_hits == 0
        && debug_hits == 0
        && code_blocks == 0
        && char_count < 160
    {
        score = score.min(scoring.quick_max_score);
    }

    // 显式用户意图提示
    let mut effort_hint: Option<String> = None;
    if contains_any_owned(&lower, &collect(|s| &s.explicit_high)) {
        score += scoring.explicit_high_bonus;
        effort_hint = Some("high".to_string());
    } else if contains_any_owned(&lower, &collect(|s| &s.explicit_low))
        && !complex_signal
        && !frontier_signal
    {
        score -= scoring.explicit_low_penalty;
        effort_hint = Some("low".to_string());
    }

    // 纠错 / 重试只升不降保护
    let retry_phrase = contains_any_owned(&lower, &collect(|s| &s.retry_phrases));
    let escalated_by_retry = input.previous_failed || (input.turn_count > 0 && retry_phrase);
    if escalated_by_retry {
        score = (score + scoring.retry_escalation_bonus).max(scoring.retry_escalation_min_score);
        if effort_hint.as_deref() == Some("low") {
            effort_hint = None;
        }
    }

    let mut confidence: f64 =
        if frontier_signal || complex_signal || (quick_hits > 0 && char_count < 120) {
            0.82
        } else if char_count == 0 {
            0.4
        } else {
            0.68
        };
    let mut source = "local".to_string();
    let final_domain = domain.to_string();
    let final_escalated = escalated_by_retry;
    let mut final_reason: Option<String> = None;
    let mut fallback_reason: Option<String> = None;
    let mut latency_ms: Option<f64> = None;

    // 仅处理 Aux 降级标记与 Jev L2 融合（Aux 成功与 Inherited 已在入口直接分流）
    if let Some(ext) = input.external_verdict.as_ref() {
        latency_ms = ext.latency_ms;
        match ext.source.as_deref() {
            Some("aux") if !ext.ok => {
                source = "local_fallback".to_string();
                fallback_reason = ext
                    .code
                    .clone()
                    .or_else(|| Some("aux_unavailable".to_string()));
            }
            Some("jev") if !ext.ok => {
                source = "local_fallback".to_string();
                fallback_reason = ext
                    .code
                    .clone()
                    .or_else(|| Some("jev_unavailable".to_string()));
            }
            _ if ext.ok => {
                let ext_score =
                    if let Some(raw_score) = ext.complexity_score.filter(|s| s.is_finite()) {
                        if raw_score <= 1.0 {
                            raw_score * 100.0
                        } else if raw_score <= 5.0 {
                            (raw_score / 5.0) * 100.0
                        } else {
                            raw_score.clamp(0.0, 100.0)
                        }
                    } else if let (Some(idx), Some(count)) = (ext.tier_index, ext.tier_count) {
                        if count > 1 {
                            ((idx as f64) / ((count - 1) as f64)) * 90.0 + 5.0
                        } else {
                            50.0
                        }
                    } else {
                        score
                    };
                let ext_conf = ext
                    .confidence
                    .filter(|c| c.is_finite())
                    .unwrap_or(0.5)
                    .clamp(0.0, 1.0);
                if ext_conf < 0.5 {
                    score = score.max(ext_score) + 6.0;
                } else {
                    let blended = score * 0.4 + ext_score * 0.6;
                    score = if frontier_signal || complex_signal || escalated_by_retry {
                        score.max(blended)
                    } else {
                        blended
                    };
                    confidence = confidence.max(ext_conf);
                }
                source = "hybrid".to_string();
            }
            _ => {}
        }
    }

    let complexity = score.clamp(0.0, 100.0);
    let mut tier = if complexity >= scoring.tier_thresholds.frontier {
        TaskTier::Frontier
    } else if complexity >= scoring.tier_thresholds.complex {
        TaskTier::Complex
    } else if complexity >= scoring.tier_thresholds.standard {
        TaskTier::Standard
    } else {
        TaskTier::Simple
    };
    // 用户手动升/降一档：本地/Jev 模式下结合上次档位基准挪一格并换算需求分
    if let Some(nudge) = input.tier_nudge {
        let shifted =
            nudge.apply_with_baseline(tier, input.previous_turn.as_ref().and_then(|p| p.tier));
        if shifted != tier {
            tier = shifted;
            let note = format!("已按用户要求{}重判", nudge.zh_label());
            final_reason = Some(match final_reason.take() {
                Some(reason) if !reason.trim().is_empty() => format!("{reason}；{note}"),
                _ => note,
            });
        }
    }
    let (required_score, floor_score) = tier_score_bounds(scoring, tier);

    let min_context_tokens = input.context_tokens.saturating_add((char_count as u64) / 2);

    TaskDemand {
        tier,
        complexity,
        required_score,
        floor_score,
        domain: final_domain,
        needs_vision: input.has_images,
        min_context_tokens,
        escalated_by_retry: final_escalated,
        effort_hint,
        confidence,
        source,
        detected_languages: detected.into_iter().map(str::to_string).collect(),
        rules_revision: rules.revision,
        reason: final_reason,
        fallback_reason,
        latency_ms,
    }
}
