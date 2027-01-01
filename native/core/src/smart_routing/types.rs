use super::*;

pub const DEFAULT_STICKY_HYSTERESIS: f64 = 7.0;
pub const DEFAULT_CROSS_CLI_PENALTY: f64 = 14.0;
pub const DEFAULT_SMART_EVALUATOR: &str = "aux";
pub const DEFAULT_AUX_EVAL_TIMEOUT_MS: u64 = 5000;
pub(super) const MAX_EXPANDED_MODELS_PER_PROVIDER: usize = 12;
/// Soft penalty on an older generation of a tier when the same line also offers
/// the newest one. Sized to outrun the "over-provisioned" penalty a newer model
/// pays for scoring ~3 points higher (up to ~11 under typical quota pressure),
/// while staying below the hard signals (cross-CLI 14 is a different axis, and
/// an exhausted or unhealthy line is filtered out before scoring).
pub(super) const SUPERSEDED_TIER_PENALTY: f64 = 18.0;

/// Relative cost at and above which an over-qualified pick is penalised in full.
/// 1.0 is the table's "ordinary paid model"; most Opus / Sonnet / GPT sol-astra /
/// Gemini neon-carbon entries sit above it, so their behaviour is unchanged.
pub(super) const WASTE_FULL_COST: f64 = 1.0;
/// The smallest share of the over-qualification penalty a very cheap model pays.
/// Not zero: a cheap model that is far too strong still wastes a little, and the
/// cost figure is an estimate.
pub(super) const WASTE_MIN_SHARE: f64 = 0.15;

/// How much of the over-qualification penalty a model of this relative cost pays.
///
/// The penalty exists so that easy work does not burn expensive quota on a
/// frontier model. A model that is both strong and cheap wastes nothing by
/// doing easy work (DeepSeek V4.1-Flash scores above V4-Pro for a third of the
/// price); charging it for being "too good" made the pool pick the weaker and
/// dearer one. So the penalty scales with what the model costs, from
/// `WASTE_MIN_SHARE` at the cheapest up to 1.0 at `WASTE_FULL_COST`.
pub(super) fn waste_cost_share(relative_cost: f64) -> f64 {
    (relative_cost / WASTE_FULL_COST).clamp(WASTE_MIN_SHARE, 1.0)
}

pub(super) const MAX_AUX_PROMPT_CHARS: usize = 2400;
pub(super) const MAX_AUX_CANDIDATES_IN_PROMPT: usize = 48;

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

    pub(super) fn apply(self, tier: TaskTier) -> TaskTier {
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
    pub(super) fn apply_with_baseline(
        self,
        tier: TaskTier,
        previous_tier: Option<TaskTier>,
    ) -> TaskTier {
        let base = match (self, previous_tier) {
            (Self::Up, Some(prev)) => tier.max(prev),
            (Self::Down, Some(prev)) => tier.min(prev),
            (_, None) => tier,
        };
        self.apply(base)
    }

    pub(super) fn zh_label(self) -> &'static str {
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
    /// Quota left in this model's own bucket, when the line's models draw on
    /// different ones (agy: Gemini models apart from Claude and GPT models).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_percent: Option<f64>,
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
    /// How the line is charged: a plan's window quota, or a balance drawn down per token.
    #[serde(default)]
    pub billing: Billing,
    /// The windows behind `remaining_percent`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub quota_windows: Vec<QuotaWindow>,
    /// Money left, on a line charged per token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub balance: Option<Balance>,
    /// The reading is older than the freshness window, so usage may have grown since.
    #[serde(default)]
    pub quota_stale: bool,
    /// How old the reading is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_age_ms: Option<f64>,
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

pub(super) fn non_empty(value: &Option<String>) -> Option<&str> {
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
    pub(super) fn failed_on(&self, cli: &str, provider_id: &str, model: Option<&str>) -> bool {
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
    pub(super) fn aux_section(&self, catalog: &[AuxCandidateSpec]) -> Option<String> {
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
