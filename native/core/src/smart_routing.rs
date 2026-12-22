//! 基于「模型智能水平表 + 任务难度评估 + 时间感知额度健康度」的智能路由内核。
//!
//! 统一服务于「预设自动切换」与「全局自动 Provider」，调度原子为
//! `(cli, providerId, model, effort)` 四元组：
//! 1. 零延迟本地任务评估（支持可选外部 L2 分类器融合，失败无缝回退）；
//! 2. 时间加权额度健康度（区分 5h 快重置窗口 vs 7d 紧缺窗口、Agy 模型组桶、中转站余额与并发预留）；
//! 3. 模型 + 推理强度联合打分（额度吃紧优先降强度/切宽裕账号，再降模型，带粘性防抖与跨 CLI 切换惩罚）。
use crate::{
    auto_provider_policy, cli_capability, intelligence_catalog,
    route_health::RouteHealthSignal,
    task_eval_rules::{self, PhraseSet},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

pub const DEFAULT_STICKY_HYSTERESIS: f64 = 7.0;
pub const DEFAULT_CROSS_CLI_PENALTY: f64 = 14.0;
pub const DEFAULT_SMART_EVALUATOR: &str = "aux";
pub const DEFAULT_AUX_EVAL_TIMEOUT_MS: u64 = 5000;
const MAX_EXPANDED_MODELS_PER_PROVIDER: usize = 12;
/// Soft penalty on an older generation of a tier when the same line also offers
/// the newest one. Sized to outrun the "over-provisioned" penalty a newer model
/// pays for scoring ~3 points higher (up to ~11 under typical quota pressure),
/// while staying below the hard signals (cross-CLI 14 is a different axis, and
/// an exhausted or unhealthy line is filtered out before scoring).
const SUPERSEDED_TIER_PENALTY: f64 = 18.0;

/// Relative cost at and above which an over-qualified pick is penalised in full.
/// 1.0 is the table's "ordinary paid model"; most Opus / Sonnet / GPT sol-astra /
/// Gemini neon-carbon entries sit above it, so their behaviour is unchanged.
const WASTE_FULL_COST: f64 = 1.0;
/// The smallest share of the over-qualification penalty a very cheap model pays.
/// Not zero: a cheap model that is far too strong still wastes a little, and the
/// cost figure is an estimate.
const WASTE_MIN_SHARE: f64 = 0.15;

/// How much of the over-qualification penalty a model of this relative cost pays.
///
/// The penalty exists so that easy work does not burn expensive quota on a
/// frontier model. A model that is both strong and cheap wastes nothing by
/// doing easy work (DeepSeek V4.1-Flash scores above V4-Pro for a third of the
/// price); charging it for being "too good" made the pool pick the weaker and
/// dearer one. So the penalty scales with what the model costs, from
/// `WASTE_MIN_SHARE` at the cheapest up to 1.0 at `WASTE_FULL_COST`.
fn waste_cost_share(relative_cost: f64) -> f64 {
    (relative_cost / WASTE_FULL_COST).clamp(WASTE_MIN_SHARE, 1.0)
}

const MAX_AUX_PROMPT_CHARS: usize = 2400;
const MAX_AUX_CANDIDATES_IN_PROMPT: usize = 48;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskTier {
    Simple,
    Standard,
    Complex,
    Frontier,
}

impl TaskTier {
    pub fn as_str(self) -> &'static str {
        match self {
            TaskTier::Simple => "simple",
            TaskTier::Standard => "standard",
            TaskTier::Complex => "complex",
            TaskTier::Frontier => "frontier",
        }
    }

    pub fn zh_label(self) -> &'static str {
        match self {
            TaskTier::Simple => "简单",
            TaskTier::Standard => "标准",
            TaskTier::Complex => "复杂",
            TaskTier::Frontier => "高难前沿",
        }
    }

    pub fn required_score(self) -> f64 {
        match self {
            TaskTier::Simple => 62.0,
            TaskTier::Standard => 78.0,
            TaskTier::Complex => 88.0,
            TaskTier::Frontier => 94.0,
        }
    }

    pub fn floor_score(self) -> f64 {
        match self {
            TaskTier::Simple => 50.0,
            TaskTier::Standard => 68.0,
            TaskTier::Complex => 78.0,
            TaskTier::Frontier => 85.0,
        }
    }
}

/// 用户在智能线路胶囊上点出的「下一次重判升一档 / 降一档」。一次性提示：
/// 只在下一轮判定时把任务难度整体挪一格，用掉就清。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TierNudge {
    Up,
    Down,
}

impl TierNudge {
    pub fn parse(raw: Option<&str>) -> Option<Self> {
        match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("up") => Some(Self::Up),
            Some("down") => Some(Self::Down),
            _ => None,
        }
    }

    fn apply(self, tier: TaskTier) -> TaskTier {
        match self {
            Self::Up => match tier {
                TaskTier::Simple => TaskTier::Standard,
                TaskTier::Standard => TaskTier::Complex,
                TaskTier::Complex | TaskTier::Frontier => TaskTier::Frontier,
            },
            Self::Down => match tier {
                TaskTier::Frontier => TaskTier::Complex,
                TaskTier::Complex => TaskTier::Standard,
                TaskTier::Standard | TaskTier::Simple => TaskTier::Simple,
            },
        }
    }

    /// 结合会话上一轮的档位锚点做相对升/降档：
    /// 升档时取 `max(当前评估档位, 上一轮档位)` 再升一格，避免短追问下原地踏步；
    /// 降档时取 `min(当前评估档位, 上一轮档位)` 再降一格。
    fn apply_with_baseline(self, tier: TaskTier, previous_tier: Option<TaskTier>) -> TaskTier {
        let base = match (self, previous_tier) {
            (Self::Up, Some(prev)) => tier.max(prev),
            (Self::Down, Some(prev)) => tier.min(prev),
            (_, None) => tier,
        };
        self.apply(base)
    }

    fn zh_label(self) -> &'static str {
        match self {
            Self::Up => "升档",
            Self::Down => "降档",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Up => "up",
            Self::Down => "down",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SmartPreference {
    Quality,
    #[default]
    Balanced,
    QuotaSaver,
}

impl SmartPreference {
    pub fn parse(raw: Option<&str>) -> Self {
        match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("quality") => Self::Quality,
            Some("quota_saver" | "quota-saver" | "saver" | "economy") => Self::QuotaSaver,
            _ => Self::Balanced,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Quality => "quality",
            Self::Balanced => "balanced",
            Self::QuotaSaver => "quota_saver",
        }
    }

    pub fn zh_label(self) -> &'static str {
        match self {
            Self::Quality => "质量优先",
            Self::Balanced => "均衡",
            Self::QuotaSaver => "省额度",
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuxModelSpec {
    pub model: String,
    pub base_score: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relative_cost: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub efforts: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuxCandidateSpec {
    pub index: usize,
    pub cli: String,
    pub provider_id: String,
    #[serde(default)]
    pub provider_name: String,
    /// 官方账号线路为 true；第三方/中转线路为 false，供自定义规则区分「官方」与「中转站」。
    #[serde(default)]
    pub is_official: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_percent: Option<f64>,
    #[serde(default)]
    pub quota_pressure: f64,
    #[serde(default)]
    pub usable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health_note: Option<String>,
    #[serde(default)]
    pub models: Vec<AuxModelSpec>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvalTrace {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evaluator: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_response: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parsed_verdict: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub cache_hit: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
}

/// 按字符边界截断追踪文本，防止历史记录因超长提示词或响应无限膨胀。
pub fn clip_trace_text(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    let count = trimmed.chars().count();
    if count <= max_chars {
        return trimmed.to_string();
    }
    let head: String = trimmed.chars().take(max_chars).collect();
    format!("{head}\n...[已截断，原长 {count} 字符]")
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalVerdict {
    pub ok: bool,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub tier: Option<TaskTier>,
    #[serde(default)]
    pub domain: Option<String>,
    #[serde(default)]
    pub effort_hint: Option<String>,
    #[serde(default)]
    pub escalated_by_retry: Option<bool>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub latency_ms: Option<f64>,
    #[serde(default)]
    pub tier_index: Option<usize>,
    #[serde(default)]
    pub tier_count: Option<usize>,
    #[serde(default)]
    pub complexity_score: Option<f64>,
    #[serde(default)]
    pub confidence: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_candidate_index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_provider_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_cli: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evaluator_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace: Option<EvalTrace>,
}

pub fn jev_external_verdict(raw: &serde_json::Value, latency_ms: Option<f64>) -> ExternalVerdict {
    ExternalVerdict {
        ok: raw["ok"].as_bool().unwrap_or(true),
        source: Some("jev".to_string()),
        code: raw["code"].as_str().map(str::to_owned),
        latency_ms,
        tier_index: raw["tierIndex"].as_u64().map(|value| value as usize),
        tier_count: raw["tierCount"]
            .as_u64()
            .map(|value| value as usize)
            .or(Some(crate::provider_misc::JEV_ASSESSMENT_TIERS.len())),
        complexity_score: raw["complexityScore"].as_f64(),
        confidence: raw["confidence"].as_f64(),
        ..Default::default()
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskEvalInput {
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub context_tokens: u64,
    #[serde(default)]
    pub has_images: bool,
    #[serde(default)]
    pub attachment_count: usize,
    #[serde(default)]
    pub previous_failed: bool,
    #[serde(default)]
    pub turn_count: usize,
    #[serde(default)]
    pub external_verdict: Option<ExternalVerdict>,
    /// 近期 CLI/Provider 异常分析与额度刷新恢复摘要，供 Aux 判定构建上下文使用。
    #[serde(default)]
    pub route_health_notes: Vec<String>,
    /// 当前可用候选线路、模型智能表与各模型支持的推理强度（effort）表，供 Aux AI 直接选型。
    #[serde(default)]
    pub candidate_catalog: Vec<AuxCandidateSpec>,
    /// 策略偏好（quality / balanced / quota_saver），供 Aux AI 权衡质量与额度。
    #[serde(default)]
    pub preference: Option<SmartPreference>,
    /// 用户自定义的路由规则（自然语言），仅作为 Aux 选型提示词的附加段落；硬性护栏不受其影响。
    #[serde(default)]
    pub custom_rules: Option<String>,
    /// 胶囊按钮落下的一次性档位提示：下一次判定把需求整体升/降一档。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier_nudge: Option<TierNudge>,
    /// 会话上一轮实际跑了什么、结果如何。Aux 提示词、升降档基线、升档下限都只读它。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_turn: Option<PreviousTurn>,
}

/// What the session's previous turn ran and how it ended. The gateway writes it
/// once when a turn finishes (`autoProviderLastRoute.lastTurn`) and reads it back
/// into this one struct; nothing else carries previous-turn facts. The line's
/// current quota and health are not copied here: the Aux table already shows them
/// for the same line, fresher than a snapshot from the end of the last turn.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviousTurn {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// 推理强度。agy 的强度在型号名里，这里为空。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// 会话档位锚点。失败轮也保留，供升降档和「继续」类短消息继承。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<TaskTier>,
    #[serde(default)]
    pub failed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<PreviousTurnError>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviousTurnError {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    /// 一句话原因（已脱敏的 rootCause / reason）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

fn non_empty(value: &Option<String>) -> Option<&str> {
    value.as_deref().map(str::trim).filter(|v| !v.is_empty())
}

impl PreviousTurn {
    pub fn model(&self) -> Option<&str> {
        non_empty(&self.model)
    }

    pub fn effort(&self) -> Option<&str> {
        non_empty(&self.effort)
    }

    /// The previous turn failed on exactly this line and model. Whether that
    /// still counts is route health's call: the caller pairs it with the line
    /// not being back to healthy, so request-side failures (never recorded
    /// against the line) and fully recovered lines do not count.
    fn failed_on(&self, cli: &str, provider_id: &str, model: Option<&str>) -> bool {
        self.failed
            && non_empty(&self.provider_id) == Some(provider_id)
            && non_empty(&self.cli).is_none_or(|c| c.eq_ignore_ascii_case(cli))
            && self
                .model()
                .is_none_or(|m| model.is_some_and(|x| x.trim().eq_ignore_ascii_case(m)))
    }

    /// Everything the Aux prompt shows about the previous turn, so a cached Aux
    /// verdict is never reused after the previous turn changed.
    pub fn fingerprint(&self) -> String {
        let error = self.error.as_ref();
        format!(
            "{}|{}|{}|{}|{}|{}|{}|{}",
            non_empty(&self.cli).unwrap_or(""),
            non_empty(&self.provider_id).unwrap_or(""),
            self.model().unwrap_or(""),
            self.effort().unwrap_or(""),
            self.tier.map(|t| t.as_str()).unwrap_or(""),
            self.failed,
            error.and_then(|e| non_empty(&e.category)).unwrap_or(""),
            error.and_then(|e| e.http_status).unwrap_or(0),
        )
    }

    /// The Aux prompt section. The line is named by its index in the Aux table
    /// when it is still offered, so its current quota and health are read there.
    fn aux_section(&self, catalog: &[AuxCandidateSpec]) -> Option<String> {
        let provider_id = non_empty(&self.provider_id);
        if provider_id.is_none() && self.model().is_none() {
            return None;
        }
        let mut parts: Vec<String> = Vec::new();
        let offered = provider_id.and_then(|id| catalog.iter().find(|c| c.provider_id == id));
        match (offered, provider_id) {
            (Some(spec), _) => parts.push(format!(
                "线路 [#{}] cli={} name={}（当前额度与状态见上表）",
                spec.index, spec.cli, spec.provider_name
            )),
            (None, Some(_)) => parts.push(format!(
                "线路 cli={} name={}（本轮已不在可用表中）",
                non_empty(&self.cli).unwrap_or("?"),
                non_empty(&self.provider_name)
                    .or(provider_id)
                    .unwrap_or("?")
            )),
            (None, None) => {}
        }
        if let Some(model) = self.model() {
            parts.push(format!("model={model}"));
        }
        if let Some(effort) = self.effort() {
            parts.push(format!("effort={effort}"));
        }
        if let Some(tier) = self.tier {
            parts.push(format!("tier={}({})", tier.as_str(), tier.zh_label()));
        }
        let outcome = if self.failed {
            let error = self.error.as_ref();
            let detail = [
                error
                    .and_then(|e| non_empty(&e.category))
                    .map(str::to_string),
                error
                    .and_then(|e| e.http_status)
                    .map(|s| format!("HTTP {s}")),
                error
                    .and_then(|e| non_empty(&e.summary))
                    .map(str::to_string),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ");
            let detail = if detail.is_empty() {
                String::new()
            } else {
                format!("（{detail}）")
            };
            format!(
                "结果=失败{detail}。除非失败属于请求侧原因（上下文超长、用户取消等），本轮不要再选同一线路的同一模型"
            )
        } else {
            "结果=成功".to_string()
        };
        parts.push(outcome);
        Some(format!("上一轮：{}", parts.join("，")))
    }
}

/// 自定义路由规则的最大字符数。
pub const MAX_CUSTOM_RULES_CHARS: usize = 1000;

/// 清理自定义规则：去首尾空白，空串视为未设置，超长按字符数截断。
pub fn clean_custom_rules(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.chars().take(MAX_CUSTOM_RULES_CHARS).collect())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskDemand {
    pub tier: TaskTier,
    pub complexity: f64,
    pub required_score: f64,
    pub floor_score: f64,
    pub domain: String,
    pub needs_vision: bool,
    pub min_context_tokens: u64,
    pub escalated_by_retry: bool,
    pub effort_hint: Option<String>,
    pub confidence: f64,
    pub source: String,
    #[serde(default)]
    pub detected_languages: Vec<String>,
    #[serde(default)]
    pub rules_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<f64>,
}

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

/// 根据当前候选池构建传给 Aux AI 的「线路 + 模型智能表 + 推理强度（effort）表 + 额度」清单。
/// Which lines a smart pick may land on, before any task is scored. `select_best`
/// and the Aux candidate table read this one rule set, so the evaluator is never
/// shown a line the pick would then refuse. Quota health is judged separately.
#[derive(Clone, Debug)]
pub struct LinePolicy {
    pub home_cli: String,
    pub allow_cross_cli: bool,
    pub allow_cross_trust: bool,
    pub background_active: bool,
    pub sticky_provider_id: Option<String>,
    pub attempted_provider_ids: Vec<String>,
}

impl LinePolicy {
    /// No line-level restriction beyond line health, for callers with no session.
    pub fn open() -> Self {
        Self {
            home_cli: String::new(),
            allow_cross_cli: true,
            allow_cross_trust: true,
            background_active: false,
            sticky_provider_id: None,
            attempted_provider_ids: Vec::new(),
        }
    }

    pub fn of(req: &SmartSelectRequest) -> Self {
        Self {
            home_cli: req.home_cli.clone(),
            allow_cross_cli: req.allow_cross_cli,
            allow_cross_trust: req.allow_cross_trust,
            background_active: req.background_active,
            sticky_provider_id: req.sticky_provider_id.clone(),
            attempted_provider_ids: req.attempted_provider_ids.clone(),
        }
    }

    /// The trust domain (official or not) a pick must stay in: the sticky line's,
    /// when cross-trust switching is off. With no sticky line there is no domain to
    /// cross from yet, so none is pinned.
    fn pinned_trust(&self, pool: &[SmartCandidateInput]) -> Option<bool> {
        if self.allow_cross_trust {
            return None;
        }
        let sticky = self.sticky_provider_id.as_deref()?;
        pool.iter()
            .find(|c| c.provider_id == sticky && c.enabled)
            .map(|c| c.is_official)
    }

    /// Why `c` can never be picked from `pool`, or `None` when it may be.
    pub fn exclusion(
        &self,
        c: &SmartCandidateInput,
        pool: &[SmartCandidateInput],
    ) -> Option<&'static str> {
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
        if self
            .pinned_trust(pool)
            .is_some_and(|official| c.is_official != official)
        {
            return Some("cross_trust_blocked");
        }
        None
    }
}

/// Least effective-score gain that counts as "stronger" on an escalated turn.
const ESCALATION_MIN_GAIN: f64 = 1.0;

/// The least effective score an escalated turn may land on: one step above what
/// the previous turn ran, capped at the best the pool offers, so a pool with
/// nothing stronger stays on its strongest slot. `None` when not escalating.
fn escalation_bar(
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
fn previous_turn_score(previous: &PreviousTurn, model: &str, domain: &str) -> f64 {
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
struct CapabilityShortfall {
    vision: bool,
    context: bool,
}

impl CapabilityShortfall {
    fn any(&self) -> bool {
        self.vision || self.context
    }
}

fn capability_shortfall(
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
enum DirectVeto {
    NotStronger,
    FailedLastTurn,
    Superseded,
    NoVision,
    ContextTooSmall,
}

impl DirectVeto {
    fn label(&self, previous_model: Option<&str>) -> String {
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
        if policy.exclusion(c, candidates).is_some() {
            continue;
        }
        let base_health = if c.cli == "agy" && c.auto_model {
            evaluate_quota_health(
                c.limit_entry.as_ref(),
                now_ms,
                stale_after_ms,
                None,
                "agy_account_only",
                c.is_official,
                c.in_flight_turns,
                c.guard_blocked_reason.as_deref(),
            )
        } else {
            evaluate_quota_health(
                c.limit_entry.as_ref(),
                now_ms,
                stale_after_ms,
                c.model.as_deref(),
                &c.cli,
                c.is_official,
                c.in_flight_turns,
                c.guard_blocked_reason.as_deref(),
            )
        };
        if !base_health.usable {
            continue;
        }
        let mut model_specs = Vec::new();
        for model_opt in candidate_models(c) {
            if c.cli == "agy" && model_opt.is_some() {
                let mh = evaluate_quota_health(
                    c.limit_entry.as_ref(),
                    now_ms,
                    stale_after_ms,
                    model_opt.as_deref(),
                    &c.cli,
                    c.is_official,
                    c.in_flight_turns,
                    c.guard_blocked_reason.as_deref(),
                );
                if !mh.usable {
                    continue;
                }
            }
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
        });
    }
    specs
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
        let models = s
            .models
            .iter()
            .map(|m| format!("{}:{}", m.model, m.efforts.join("/")))
            .collect::<Vec<_>>()
            .join(",");
        let rem = s
            .remaining_percent
            .map(|v| format!("{}", (v / 10.0).round() as i64 * 10))
            .unwrap_or_else(|| "u".to_string());
        parts.push(format!(
            "{}|{}|{}|{}|{}",
            s.index, s.cli, s.provider_id, rem, models
        ));
    }
    parts.join(";")
}

/// 为 Aux 候选表精准标注线路来源类型，避免把「借道共享账号」和「中转站」「国产直连」混为一谈。
fn aux_route_kind_label(c: &AuxCandidateSpec) -> &'static str {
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
            "\n选型字段约束：selectedCandidateIndex 必须是下方表中的 #编号整数；selectedModel 必须精确来自该线路的 models（仅(默认)时填 null）；selectedEffort 必须精确来自该模型支持的 efforts（无 efforts 时填 null）。",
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
            let quota_str = match c.remaining_percent {
                Some(rem) => format!("余量{rem:.0}%"),
                None => "余量未知".to_string(),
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
                    format!("{name}(分{:.0}{cost}{superseded_tag}{eff})", m.base_score)
                })
                .collect::<Vec<_>>()
                .join(", ");
            let shared_eff_str = shared_efforts
                .map(|e| format!(" efforts:[{}]", e.join("/")))
                .unwrap_or_default();
            let kind = aux_route_kind_label(c);
            lines.push(format!(
                "[#{}] cli={} name={} type={} {}{} models=[{}]{}",
                c.index,
                c.cli,
                c.provider_name,
                kind,
                quota_str,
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

fn extract_first_json_object(raw: &str) -> Option<&str> {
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

fn parse_tier_str(raw: &str) -> Option<TaskTier> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "simple" | "easy" | "low" | "trivial" | "quick" => Some(TaskTier::Simple),
        "standard" | "normal" | "medium" | "moderate" => Some(TaskTier::Standard),
        "complex" | "hard" | "high" | "advanced" => Some(TaskTier::Complex),
        "frontier" | "expert" | "extreme" | "very_hard" | "max" => Some(TaskTier::Frontier),
        _ => None,
    }
}

fn normalize_domain_str(raw: &str) -> Option<String> {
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

fn default_complexity_for_tier(tier: TaskTier) -> f64 {
    match tier {
        TaskTier::Simple => 24.0,
        TaskTier::Standard => 52.0,
        TaskTier::Complex => 74.0,
        TaskTier::Frontier => 92.0,
    }
}

fn normalize_aux_effort(raw: &str) -> Option<String> {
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

fn contains_any_owned(haystack: &str, sets: &[&[String]]) -> bool {
    sets.iter()
        .any(|list| list.iter().any(|needle| haystack.contains(needle.as_str())))
}

fn count_matches_owned(haystack: &str, sets: &[&[String]]) -> usize {
    sets.iter()
        .map(|list| {
            list.iter()
                .filter(|needle| haystack.contains(needle.as_str()))
                .count()
        })
        .sum()
}

/// 根据 tier 查找标准需求分与下限分。
fn tier_score_bounds(scoring: &task_eval_rules::ScoringParams, tier: TaskTier) -> (f64, f64) {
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
fn evaluate_task_from_aux(input: &TaskEvalInput, ext: &ExternalVerdict) -> TaskDemand {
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
fn evaluate_task_inherited(input: &TaskEvalInput, ext: &ExternalVerdict) -> TaskDemand {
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
fn evaluate_task_local(input: &TaskEvalInput) -> TaskDemand {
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

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaHealth {
    pub usable: bool,
    pub state: String,
    pub reason: String,
    pub measured: bool,
    pub used_percent: Option<f64>,
    pub effective_remaining_pct: Option<f64>,
    /// 0.0（非常宽裕）..= 1.0（极度紧缺）
    pub pressure: f64,
    /// 快过期且余量充裕的订阅窗口鼓励消耗加分（0.0..=7.0）
    pub use_it_or_lose_it_bonus: f64,
    pub is_subscription: bool,
}

fn estimate_window_duration_ms(window: &Value, remaining_ms: f64) -> f64 {
    let label = window
        .get("window")
        .or_else(|| window.get("period"))
        .or_else(|| window.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    if label.contains("5h") || label.contains("5小时") || label.contains("session") {
        return 5.0 * 3_600_000.0;
    }
    if label.contains("1wk")
        || label.contains("week")
        || label.contains("7d")
        || label.contains("周")
    {
        return 7.0 * 24.0 * 3_600_000.0;
    }
    if label.contains("1m")
        || label.contains("month")
        || label.contains("30d")
        || label.contains("月")
    {
        return 30.0 * 24.0 * 3_600_000.0;
    }
    if let Some(dur) = window
        .get("durationMs")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0)
    {
        return dur;
    }
    // 未声明周期时按剩余重置时间推断合理量级
    if remaining_ms <= 5.5 * 3_600_000.0 {
        5.0 * 3_600_000.0
    } else if remaining_ms <= 7.5 * 24.0 * 3_600_000.0 {
        7.0 * 24.0 * 3_600_000.0
    } else {
        30.0 * 24.0 * 3_600_000.0
    }
}

/// 将模型映射到 Agy 额度分组（`Gemini Models` vs `Claude and GPT models`）。
pub fn agy_bucket_for_model(model: &str) -> &'static str {
    let lower = model.trim().to_ascii_lowercase();
    if lower.contains("gemini") {
        "gemini"
    } else {
        "claude_gpt"
    }
}

fn bucket_matches_group(bucket: &str, group_name: &str) -> bool {
    let g = group_name.to_ascii_lowercase();
    match bucket {
        "gemini" => g.contains("gemini"),
        "claude_gpt" => g.contains("claude") || g.contains("gpt"),
        _ => true,
    }
}

/// 统一评估单条线路（可带 Agy 分组桶与并发在途数）的时间感知额度健康度。
#[allow(clippy::too_many_arguments)]
pub fn evaluate_quota_health(
    limit_entry: Option<&Value>,
    now_ms: f64,
    stale_after_ms: f64,
    model: Option<&str>,
    cli: &str,
    is_official: bool,
    in_flight_turns: usize,
    guard_blocked_reason: Option<&str>,
) -> QuotaHealth {
    if let Some(reason) = guard_blocked_reason {
        return QuotaHealth {
            usable: false,
            state: "exhausted".to_string(),
            reason: reason.to_string(),
            measured: true,
            used_percent: Some(100.0),
            effective_remaining_pct: Some(0.0),
            pressure: 1.0,
            use_it_or_lose_it_bonus: 0.0,
            is_subscription: is_official,
        };
    }

    // 复用既有权威 limit_state 判断冷却/吊销/过期/耗尽
    let probe = json!({
        "entry": limit_entry.cloned().unwrap_or(Value::Null),
        "now": now_ms,
        "staleAfterMs": stale_after_ms,
        "model": model,
    });
    let verdict: Value = auto_provider_policy::limit_state(&probe.to_string())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(
            || json!({ "state": "unknown", "reason": "limit_unknown", "usedPercent": null }),
        );

    let state = verdict["state"].as_str().unwrap_or("unknown").to_string();
    let reason = verdict["reason"]
        .as_str()
        .unwrap_or("limit_unknown")
        .to_string();

    if state == "exhausted" {
        return QuotaHealth {
            usable: false,
            state,
            reason,
            measured: true,
            used_percent: verdict["usedPercent"].as_f64().or(Some(100.0)),
            effective_remaining_pct: Some(0.0),
            pressure: 1.0,
            use_it_or_lose_it_bonus: 0.0,
            is_subscription: is_official,
        };
    }

    let summary = limit_entry
        .and_then(|e| e.get("summary"))
        .and_then(Value::as_object);
    let inflight_virtual_used = (in_flight_turns.min(8) as f64) * 4.0;

    // 收集所有有效窗口（含 Agy 按模型分组桶）
    let mut windows: Vec<(f64, Option<f64>, f64)> = Vec::new(); // (used_pct, reset_ms, duration_ms)
    let mut has_subscription_window = is_official;

    if let Some(summary) = summary {
        // 1) Agy 分组配额（`summary.groups: [{ name, buckets: [{ remaining_fraction, reset_time, window }] }]`）
        if cli == "agy" {
            if let Some(groups) = summary.get("groups").and_then(Value::as_array) {
                let target_bucket = model.map(agy_bucket_for_model).unwrap_or("gemini");
                for group in groups {
                    let gname = group.get("name").and_then(Value::as_str).unwrap_or("");
                    if !bucket_matches_group(target_bucket, gname) {
                        continue;
                    }
                    if let Some(buckets) = group.get("buckets").and_then(Value::as_array) {
                        for b in buckets {
                            if let Some(rem) = b.get("remaining_fraction").and_then(Value::as_f64) {
                                if !(0.0..=1.0).contains(&rem) {
                                    continue;
                                }
                                let reset_ms =
                                    b.get("resetMs").and_then(Value::as_f64).or_else(|| {
                                        b.get("reset_time")
                                            .and_then(Value::as_str)
                                            .and_then(|s| {
                                                chrono::DateTime::parse_from_rfc3339(s).ok()
                                            })
                                            .map(|dt| dt.timestamp_millis() as f64)
                                    });
                                if let Some(reset) = reset_ms {
                                    if reset > 0.0 && reset <= now_ms {
                                        continue;
                                    }
                                }
                                let used_pct = ((1.0 - rem) * 100.0).clamp(0.0, 100.0);
                                let rem_ms = reset_ms
                                    .map(|r| (r - now_ms).max(60_000.0))
                                    .unwrap_or(5.0 * 3_600_000.0);
                                let dur = estimate_window_duration_ms(b, rem_ms);
                                windows.push((used_pct, reset_ms, dur));
                                has_subscription_window = true;
                            }
                        }
                    }
                }
            }
        }

        // 2) 通用多窗口结构 `summary.windows`
        if let Some(list) = summary.get("windows").and_then(Value::as_array) {
            for win in list {
                let Some(used) = win
                    .get("usedPercent")
                    .and_then(Value::as_f64)
                    .filter(|v| v.is_finite())
                else {
                    continue;
                };
                let reset_ms = win
                    .get("resetMs")
                    .and_then(Value::as_f64)
                    .filter(|v| v.is_finite() && *v > 0.0);
                if let Some(reset) = reset_ms {
                    if reset <= now_ms {
                        continue;
                    }
                }
                let rem_ms = reset_ms
                    .map(|r| (r - now_ms).max(60_000.0))
                    .unwrap_or(5.0 * 3_600_000.0);
                let dur = estimate_window_duration_ms(win, rem_ms);
                windows.push((used.clamp(0.0, 100.0), reset_ms, dur));
                has_subscription_window = true;
            }
        }

        // 3) 单窗口汇总 `summary.usedPercentage`
        if windows.is_empty() {
            if let Some(used) = summary
                .get("usedPercentage")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite())
            {
                let reset_ms = summary
                    .get("resetsAtMs")
                    .and_then(Value::as_f64)
                    .filter(|v| v.is_finite() && *v > 0.0);
                if reset_ms.is_none_or(|r| r > now_ms) {
                    let rem_ms = reset_ms
                        .map(|r| (r - now_ms).max(60_000.0))
                        .unwrap_or(5.0 * 3_600_000.0);
                    let dur = estimate_window_duration_ms(&Value::Object(summary.clone()), rem_ms);
                    windows.push((used.clamp(0.0, 100.0), reset_ms, dur));
                    has_subscription_window = true;
                }
            }
        }
    }

    // 检查 Agy 分组桶是否独立耗尽（即便其他桶还有余量）
    if windows
        .iter()
        .any(|(used, reset, _)| *used >= 100.0 && reset.is_none_or(|r| r > now_ms))
    {
        return QuotaHealth {
            usable: false,
            state: "exhausted".to_string(),
            reason: "bucket_window_exhausted".to_string(),
            measured: true,
            used_percent: Some(100.0),
            effective_remaining_pct: Some(0.0),
            pressure: 1.0,
            use_it_or_lose_it_bonus: 0.0,
            is_subscription: has_subscription_window,
        };
    }

    if !windows.is_empty() {
        let mut max_pressure: f64 = 0.0;
        let mut worst_used: f64 = 0.0;
        let mut best_expiring_bonus: f64 = 0.0;

        for (raw_used, reset_ms, dur_ms) in &windows {
            let eff_used = (raw_used + inflight_virtual_used).clamp(0.0, 99.5);
            worst_used = worst_used.max(eff_used);
            let rem_ratio = (100.0 - eff_used) / 100.0;
            let time_left_ratio = reset_ms
                .map(|r| ((r - now_ms).max(0.0) / *dur_ms).clamp(0.01, 1.0))
                .unwrap_or(0.5);

            // 时间感知压力：同样剩余 25%，距重置仅 10% 时间（快重置）不紧；距重置还有 70% 时间（如 7d 才过 2 天）很紧
            let base_pressure = if eff_used >= 95.0 {
                0.95
            } else if eff_used >= 85.0 {
                0.65 + (eff_used - 85.0) * 0.025
            } else if eff_used >= 70.0 {
                0.35 + (eff_used - 70.0) * 0.02
            } else {
                eff_used / 220.0
            };

            let time_factor = if time_left_ratio <= 0.12 && rem_ratio >= 0.15 {
                0.45 // 马上重置，压力大幅缓解
            } else if time_left_ratio >= 0.55 && rem_ratio < 0.35 {
                1.30 // 窗口还剩大半时间但余量告急，加重保护
            } else {
                1.0
            };

            let win_pressure = (base_pressure * time_factor).clamp(0.0, 0.98);
            max_pressure = max_pressure.max(win_pressure);

            // 快过期且余量明显高于剩余时间比例的订阅窗口，给予主动消耗加分
            if time_left_ratio <= 0.25 && rem_ratio >= 0.20 && (rem_ratio / time_left_ratio) >= 1.6
            {
                let bonus = ((rem_ratio / time_left_ratio - 1.4) * 3.0).clamp(0.0, 6.5);
                best_expiring_bonus = best_expiring_bonus.max(bonus);
            }
        }

        // 若多窗口中有任一长窗口处于高压（>=0.65），压制快过期加分以免把周限额烧干
        if max_pressure >= 0.65 {
            best_expiring_bonus = 0.0;
        }

        return QuotaHealth {
            usable: true,
            state,
            reason,
            measured: true,
            used_percent: Some(worst_used),
            effective_remaining_pct: Some((100.0 - worst_used).max(0.0)),
            pressure: max_pressure,
            use_it_or_lose_it_bonus: best_expiring_bonus,
            is_subscription: has_subscription_window,
        };
    }

    // 4) 余额型中转站（summary.available / summary.total）
    if let Some(summary) = summary {
        let available = summary
            .get("available")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite());
        let total = summary
            .get("total")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v > 0.0);
        if let Some(avail) = available {
            let pressure = if avail <= 0.5 {
                0.90
            } else if avail <= 2.0 {
                0.65
            } else if avail <= 8.0 {
                0.35
            } else {
                0.15
            };
            let used_pct = total.map(|t| ((1.0 - avail / t) * 100.0).clamp(0.0, 100.0));
            return QuotaHealth {
                usable: avail > 0.0,
                state,
                reason,
                measured: true,
                used_percent: used_pct,
                effective_remaining_pct: used_pct.map(|u| (100.0 - u).max(0.0)),
                pressure,
                use_it_or_lose_it_bonus: 0.0,
                is_subscription: false,
            };
        }
    }

    // 5) 无额度读数（按量或未接入查询的线路）：中性压力，不误杀
    let fallback_used = verdict["usedPercent"].as_f64().filter(|v| v.is_finite());
    if let Some(used) = fallback_used {
        let eff = (used + inflight_virtual_used).clamp(0.0, 99.5);
        let pressure = (eff / 100.0).powf(1.6).clamp(0.0, 0.95);
        return QuotaHealth {
            usable: true,
            state,
            reason,
            measured: true,
            used_percent: Some(eff),
            effective_remaining_pct: Some((100.0 - eff).max(0.0)),
            pressure,
            use_it_or_lose_it_bonus: 0.0,
            is_subscription: is_official,
        };
    }

    QuotaHealth {
        usable: true,
        state,
        reason,
        measured: false,
        used_percent: None,
        effective_remaining_pct: None,
        pressure: 0.22 + (in_flight_turns.min(6) as f64) * 0.03,
        use_it_or_lose_it_bonus: 0.0,
        is_subscription: is_official,
    }
}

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

fn default_true() -> bool {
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
    pub allow_cross_trust: bool,
    #[serde(default)]
    pub background_active: bool,
    #[serde(default)]
    pub preference: SmartPreference,
    #[serde(default = "default_hysteresis")]
    pub sticky_hysteresis: f64,
    #[serde(default = "default_cross_cli_penalty")]
    pub cross_cli_penalty: f64,
}

fn default_stale_ms() -> f64 {
    5.0 * 60_000.0
}
fn default_hysteresis() -> f64 {
    DEFAULT_STICKY_HYSTERESIS
}
fn default_cross_cli_penalty() -> f64 {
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

fn model_is_hard_blocked(c: &SmartCandidateInput, model: &str) -> bool {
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
fn filter_superseded_models(c: &SmartCandidateInput, unique: Vec<String>) -> Vec<String> {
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

fn candidate_models(c: &SmartCandidateInput) -> Vec<Option<String>> {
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
    // 按基准智能分排序后均匀抽样，保证弱/中/强全谱系都被覆盖
    unique.sort_by(|a, b| {
        let sa = intelligence_catalog::effective_score(a, None, None);
        let sb = intelligence_catalog::effective_score(b, None, None);
        sa.partial_cmp(&sb).unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut picked = Vec::with_capacity(MAX_EXPANDED_MODELS_PER_PROVIDER);
    let last = unique.len() - 1;
    for slot in 0..MAX_EXPANDED_MODELS_PER_PROVIDER {
        let at = (slot * last) / (MAX_EXPANDED_MODELS_PER_PROVIDER - 1);
        let model = unique[at].clone();
        if !picked.contains(&model) {
            picked.push(model);
        }
    }
    picked.into_iter().map(Some).collect()
}

fn candidate_efforts(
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
fn scoring_effort<'a>(cli: &str, model: &str, effort: Option<&'a str>) -> Option<&'a str> {
    let embedded = if cli == "agy" {
        intelligence_catalog::embedded_effort(model)
    } else {
        None
    };
    embedded.or(effort)
}

fn preference_weights(pref: SmartPreference) -> (f64, f64, f64) {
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
        if let Some(reason) = line_policy.exclusion(c, &req.candidates) {
            skipped.push(SkippedCandidate {
                candidate_index: c.index,
                cli: c.cli.clone(),
                provider_id: c.provider_id.clone(),
                reason: reason.to_string(),
            });
            continue;
        }

        let health = if c.cli == "agy" && c.auto_model {
            // Agy 多模型自动展开时，不同模型分属 Gemini / Claude-GPT 不同配额桶，
            // 线路级先跳过单桶耗尽判定，留到按模型展开时逐桶精确过滤。
            evaluate_quota_health(
                c.limit_entry.as_ref(),
                req.now_ms,
                req.stale_after_ms,
                None,
                "agy_account_only",
                c.is_official,
                c.in_flight_turns,
                c.guard_blocked_reason.as_deref(),
            )
        } else {
            evaluate_quota_health(
                c.limit_entry.as_ref(),
                req.now_ms,
                req.stale_after_ms,
                c.model.as_deref(),
                &c.cli,
                c.is_official,
                c.in_flight_turns,
                c.guard_blocked_reason.as_deref(),
            )
        };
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
            if c.cli == "agy" {
                let h = evaluate_quota_health(
                    c.limit_entry.as_ref(),
                    req.now_ms,
                    req.stale_after_ms,
                    Some(model_str),
                    &c.cli,
                    c.is_official,
                    c.in_flight_turns,
                    c.guard_blocked_reason.as_deref(),
                );
                if !h.usable {
                    continue;
                }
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
                let h = evaluate_quota_health(
                    c.limit_entry.as_ref(),
                    req.now_ms,
                    req.stale_after_ms,
                    model_opt.as_deref(),
                    &c.cli,
                    c.is_official,
                    c.in_flight_turns,
                    c.guard_blocked_reason.as_deref(),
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
            // 按量/无读数线路在有健康订阅线路时轻微让位，避免订阅额度闲置
            if !slot.health.is_subscription && !slot.health.measured && any_healthy_subscription {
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
            let quota_part = match pick.remaining_percent {
                Some(rem) => format!(" · 额度余量 {rem:.0}%"),
                None => String::new(),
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
            let health = evaluate_quota_health(
                c.limit_entry.as_ref(),
                req.now_ms,
                req.stale_after_ms,
                c.model.as_deref(),
                &c.cli,
                c.is_official,
                c.in_flight_turns,
                c.guard_blocked_reason.as_deref(),
            );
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
            "allowCrossTrust": req.allow_cross_trust,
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

#[cfg(test)]
mod tests {
    use super::*;

    fn base_req(text: &str, candidates: Vec<SmartCandidateInput>) -> SmartSelectRequest {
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
            allow_cross_trust: true,
            background_active: false,
            preference: SmartPreference::Balanced,
            sticky_hysteresis: DEFAULT_STICKY_HYSTERESIS,
            cross_cli_penalty: DEFAULT_CROSS_CLI_PENALTY,
        }
    }

    fn mk_candidate(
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
        let hard = "重构这个支付模块的架构：拆分幂等、对账与退款三条链路，排查偶发的双扣 bug 并给出迁移方案";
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
        let hard = "重构这个支付模块的架构：拆分幂等、对账与退款三条链路，排查偶发的双扣 bug 并给出迁移方案";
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
        let hard = "重构这个支付模块的架构：拆分幂等、对账与退款三条链路，排查偶发的双扣 bug 并给出迁移方案";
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
        let hard = "重构这个支付模块的架构：拆分幂等、对账与退款三条链路，排查偶发的双扣 bug 并给出迁移方案";
        let out = select_best(&base_req(hard, vec![line]))
            .chosen
            .expect("a pick");
        assert_eq!(out.model.as_deref(), Some("claude-opus-5-5"));
    }

    /// Being cheap is not a free pass: a weak cheap model still loses a hard task
    /// to a stronger one, because the deficit penalty is not scaled by cost.
    #[test]
    fn a_cheap_weak_model_does_not_win_a_hard_task() {
        let hard = "重构这个支付模块的架构：拆分幂等、对账与退款三条链路，排查偶发的双扣 bug 并给出迁移方案";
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
        const HARD: &str = "重构这个支付模块的架构：拆分幂等、对账与退款三条链路，排查偶发的双扣 bug 并给出迁移方案";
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
        let as_max =
            intelligence_catalog::effective_score("qwen3.7-max", Some("max"), Some(&domain));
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
        .chosen.expect("a pick");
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
    fn cross_trust_and_background_lock_are_strictly_enforced() {
        let mut official =
            mk_candidate(0, "claude", "off-1", "claude-sonnet-4-6", Some(10.0), None);
        official.is_official = true;
        let mut relay = mk_candidate(1, "claude", "relay-1", "claude-opus-5-5", Some(5.0), None);
        relay.is_official = false;
        let mut codex = mk_candidate(2, "codex", "codex-1", "gpt-5.4-pro", Some(5.0), None);
        codex.is_official = true;

        let mut req = base_req("从零设计完整架构并排查死锁", vec![official, relay, codex]);
        req.allow_cross_trust = false;
        req.sticky_provider_id = Some("off-1".to_string());
        req.background_active = true;
        let res = select_best(&req);
        assert_eq!(res.chosen.as_ref().unwrap().provider_id, "off-1");
        assert!(res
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
        c_zhipu.route_health = Some(ledger.evaluate_route(
            "claude",
            "zhipu",
            Some("claude-sonnet-4-6"),
            t0 + 20_000.0,
        ));

        let mut c_backup =
            mk_candidate(1, "claude", "backup", "claude-sonnet-4-6", Some(15.0), None);
        c_backup.provider_name = "备用线路".to_string();
        c_backup.route_health = Some(ledger.evaluate_route(
            "claude",
            "backup",
            Some("claude-sonnet-4-6"),
            t0 + 20_000.0,
        ));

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

    fn hard_blocked_candidate(
        index: usize,
        cli: &str,
        id: &str,
        model: &str,
    ) -> SmartCandidateInput {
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
        let hard = "重构这个支付模块的架构：拆分幂等、对账与退款三条链路，排查偶发的双扣 bug 并给出迁移方案";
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
        let mut official =
            mk_candidate(2, "claude", "off-1", "claude-sonnet-4-6", Some(60.0), None);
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
            allow_cross_trust: true,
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
        let mut c_blocked =
            mk_candidate(1, "claude", "p-blocked", "deepseek-flash", Some(10.0), None);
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

        let mut low_borrowed =
            mk_candidate(1, "claude", "p-low", "claude-opus-5-5", Some(97.0), None);
        low_borrowed.provider_name = "Claude 账号 · low@example.com · 远程共享".to_string();
        low_borrowed.is_official = false;
        low_borrowed.auto_model = true;
        low_borrowed.model_options = vec![
            "claude-opus-5-5".to_string(),
            "claude-sonnet-5-5".to_string(),
        ];
        low_borrowed.effort = Some("auto".to_string());

        let mut healthy_borrowed =
            mk_candidate(2, "claude", "p-zeus", "claude-opus-5-5", None, None);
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
                allow_cross_trust: false,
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
        let policies: [(&str, Tweak); 6] = [
            ("open", |_| {}),
            ("trust pinned to the sticky line", |r| {
                r.allow_cross_trust = false;
                r.sticky_provider_id = Some("p-borrowed".to_string());
            }),
            // The sticky line just failed: it stays in the pool as already
            // attempted, so the trust pin still resolves on both sides.
            ("retry after the sticky line failed", |r| {
                r.allow_cross_trust = false;
                r.sticky_provider_id = Some("p-borrowed".to_string());
                r.attempted_provider_ids = vec!["p-borrowed".to_string()];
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
        let high = intelligence_catalog::effective_score(
            "claude-sonnet-5-5",
            Some("high"),
            Some("coding"),
        );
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
}
