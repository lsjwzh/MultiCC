//! 基于「模型智能水平表 + 任务难度评估 + 时间感知额度健康度」的智能路由内核。
//!
//! 统一服务于「预设自动切换」与「全局自动 Provider」，调度原子为
//! `(cli, providerId, model, effort)` 四元组：
//! 1. 零延迟本地任务评估（支持可选外部 L2 分类器融合，失败无缝回退）；
//! 2. 时间加权额度健康度（区分 5h 快重置窗口 vs 7d 紧缺窗口、Agy 模型组桶、中转站余额与并发预留）；
//! 3. 模型 + 推理强度联合打分（额度吃紧优先降强度/切宽裕账号，再降模型，带粘性防抖与跨 CLI 切换惩罚）。

#[allow(unused_imports)]
use crate::{
    auto_provider_policy, cli_capability, intelligence_catalog,
    route_health::RouteHealthSignal,
    task_eval_rules::{self, PhraseSet},
};
#[allow(unused_imports)]
use serde::{Deserialize, Serialize};
#[allow(unused_imports)]
use serde_json::{json, Value};
#[allow(unused_imports)]
use std::collections::{HashMap, HashSet};

mod aux_eval;
mod billing;
mod demand;
#[cfg(test)]
mod line_facts_tests;
mod quota_health;
mod selector;
#[cfg(test)]
pub(super) mod tests;
mod types;

pub use self::aux_eval::{
    aux_catalog_fingerprint, aux_fallback_verdict, aux_gate, build_aux_candidate_specs,
    build_aux_eval_prompt, failover_inherited_verdict, inherited_verdict, parse_aux_eval_response,
    should_break_cache_lock, AuxGate, LinePolicy,
};
pub use self::billing::{billing_of, provider_billing_hint, Balance, Billing};
pub use self::demand::evaluate_task;
pub use self::quota_health::{
    agy_all_buckets_exhausted, agy_bucket_for_model, evaluate_quota_health, QuotaHealth,
    QuotaWindow,
};
pub use self::selector::{
    build_routing_trace, select_best, select_best_json, SkippedCandidate, SmartCandidateInput,
    SmartPick, SmartSelectRequest, SmartSelectResult,
};
pub use self::types::{
    clean_custom_rules, clip_trace_text, jev_external_verdict, AuxCandidateSpec, AuxModelSpec,
    EvalTrace, ExternalVerdict, PreviousTurn, PreviousTurnError, SmartPreference, TaskDemand,
    TaskEvalInput, TaskTier, TierNudge, DEFAULT_AUX_EVAL_TIMEOUT_MS, DEFAULT_CROSS_CLI_PENALTY,
    DEFAULT_SMART_EVALUATOR, DEFAULT_STICKY_HYSTERESIS, MAX_CUSTOM_RULES_CHARS,
};

#[allow(unused_imports)]
use self::aux_eval::{
    aux_route_kind_label, capability_shortfall, default_complexity_for_tier, escalation_bar,
    extract_first_json_object, normalize_aux_effort, normalize_domain_str, parse_tier_str,
    previous_turn_score, quota_label, CapabilityShortfall, DirectVeto, ESCALATION_MIN_GAIN,
};
#[allow(unused_imports)]
use self::billing::{billing_without_id, summary_balance};
#[allow(unused_imports)]
use self::demand::{
    contains_any_owned, count_matches_owned, evaluate_task_from_aux, evaluate_task_inherited,
    evaluate_task_local, tier_score_bounds,
};
#[allow(unused_imports)]
use self::quota_health::{
    bucket_matches_group, estimate_window_duration_ms, line_quota_health, model_quota_health,
};
#[allow(unused_imports)]
use self::selector::{
    candidate_efforts, candidate_models, default_cross_cli_penalty, default_hysteresis,
    default_stale_ms, default_true, filter_superseded_models, model_is_hard_blocked,
    preference_weights, scoring_effort,
};
#[allow(unused_imports)]
use self::types::{
    non_empty, waste_cost_share, MAX_AUX_CANDIDATES_IN_PROMPT, MAX_AUX_PROMPT_CHARS,
    MAX_EXPANDED_MODELS_PER_PROVIDER, SUPERSEDED_TIER_PENALTY, WASTE_FULL_COST, WASTE_MIN_SHARE,
};
