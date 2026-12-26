//! CLI 与 Provider 异常归因分析、自适应冷却/软降权与额度刷新自愈账本。
//!
//! 设计原则：
//! 1. **先分析再决策**：区分 409/429/529 负载并发冲突（如智谱高峰 409）、上游瞬时波动、
//!    额度/余额不足、凭据异常、CLI 运行时异常与请求侧错误（请求侧错误不惩罚线路）；
//! 2. **绝不永久判死刑**：所有异常均采用带上限的短/中冷却与线性衰减软降权，冷却过后自动进入
//!    半开探测态，全池波动时仍可择优回退，成功一次立即满血清零；
//! 3. **额度刷新同步更新上下文**：结合 `provider-limit-cache` 的 `fetchedAt`/`updatedAt`/`resetMs`
//!    与最新余额/窗口状态做时间因果对齐，用户充值、窗口重置或刷新健康后立刻解除旧异常降权；
//! 4. **反馈给下一次智能判定**：既向 Rust 打分器输出软降权信号，也向 Aux 语义评估器提供精简
//!    健康上下文摘要与状态指纹，确保异常或恢复后不会命中过期缓存。
use crate::{provider_catalog, provider_catalog_snapshot, provider_store};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{LazyLock, RwLock};

const HEALTH_FILE: &str = "route-health.json";
const MAX_RECORDS: usize = 128;
const RECORD_RETAIN_MS: f64 = 24.0 * 60.0 * 60.0 * 1000.0;
const REFRESH_NOTE_WINDOW_MS: f64 = 30.0 * 60.0 * 1000.0;
/// A quota or balance snapshot older than this proves nothing about the account
/// today, so it cannot release a payment, credential or model block.
const RELEASE_EVIDENCE_MAX_AGE_MS: f64 = 24.0 * 60.0 * 60.0 * 1000.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FaultKind {
    /// 上游 409 并发冲突、429 限流、529 过载或繁忙排队（如智谱高峰 409）
    LoadConflict,
    /// 上游 5xx、网关超时、网络连接波动
    TransientUpstream,
    /// 402、余额不足或订阅窗口耗尽（充值或窗口重置即可恢复）
    QuotaExhausted,
    /// 401/403 凭据失效或权限异常（重新登录、换 Key 或刷新健康可恢复）
    AuthError,
    /// CLI 本地进程启动失败、崩溃或环境不可用（按 CLI 维度隔离）
    CliRuntimeError,
    /// 404 或明确提示模型不支持（仅按具体模型隔离，不波及同线路其他模型）
    ModelUnsupported,
    /// 用户取消、上下文超长、工具协议错误等请求侧原因（不惩罚线路）
    RequestSide,
}

impl FaultKind {
    pub fn as_str(self) -> &'static str {
        match self {
            FaultKind::LoadConflict => "load_conflict",
            FaultKind::TransientUpstream => "transient_upstream",
            FaultKind::QuotaExhausted => "quota_exhausted",
            FaultKind::AuthError => "auth_error",
            FaultKind::CliRuntimeError => "cli_runtime_error",
            FaultKind::ModelUnsupported => "model_unsupported",
            FaultKind::RequestSide => "request_side",
        }
    }

    pub fn zh_label(self) -> &'static str {
        match self {
            FaultKind::LoadConflict => "负载/并发冲突",
            FaultKind::TransientUpstream => "上游瞬时波动",
            FaultKind::QuotaExhausted => "额度/余额不足",
            FaultKind::AuthError => "凭据/权限异常",
            FaultKind::CliRuntimeError => "CLI 运行环境异常",
            FaultKind::ModelUnsupported => "模型暂不支持",
            FaultKind::RequestSide => "请求侧原因",
        }
    }

    /// 返回 `(基础冷却ms, 退避倍率, 冷却上限ms, 冷却期降权分, 半开探测时长ms, 半开初始降权分)`。
    pub fn recovery_curve(self) -> (f64, f64, f64, f64, f64, f64) {
        match self {
            FaultKind::LoadConflict => (90_000.0, 1.8, 10.0 * 60_000.0, 28.0, 5.0 * 60_000.0, 10.0),
            FaultKind::TransientUpstream => {
                (60_000.0, 1.8, 8.0 * 60_000.0, 24.0, 4.0 * 60_000.0, 8.0)
            }
            FaultKind::QuotaExhausted => (
                15.0 * 60_000.0,
                1.6,
                60.0 * 60_000.0,
                42.0,
                10.0 * 60_000.0,
                12.0,
            ),
            FaultKind::AuthError => (
                20.0 * 60_000.0,
                1.5,
                60.0 * 60_000.0,
                45.0,
                10.0 * 60_000.0,
                12.0,
            ),
            FaultKind::CliRuntimeError => (
                3.0 * 60_000.0,
                1.8,
                15.0 * 60_000.0,
                35.0,
                5.0 * 60_000.0,
                10.0,
            ),
            FaultKind::ModelUnsupported => (
                15.0 * 60_000.0,
                1.5,
                45.0 * 60_000.0,
                40.0,
                5.0 * 60_000.0,
                10.0,
            ),
            FaultKind::RequestSide => (0.0, 1.0, 0.0, 0.0, 0.0, 0.0),
        }
    }

    /// Failures about payment, credentials or the model itself. They do not heal
    /// with time: a line whose subscription ran out or whose key was revoked is
    /// just as broken a day later, so the cooldown clock never releases it. Only
    /// a healthy quota refresh newer than the failure, a successful call, or a
    /// manual clear does. (Load conflicts, 5xx, network and CLI failures are the
    /// opposite: they pass by themselves, so they only block while cooling and
    /// are then probed again.)
    pub fn needs_evidence_to_release(self) -> bool {
        matches!(
            self,
            FaultKind::QuotaExhausted | FaultKind::AuthError | FaultKind::ModelUnsupported
        )
    }

    pub fn recovers_on_quota_refresh(self) -> bool {
        matches!(
            self,
            FaultKind::QuotaExhausted
                | FaultKind::AuthError
                | FaultKind::LoadConflict
                | FaultKind::TransientUpstream
        )
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FaultReport {
    pub cli: String,
    pub provider_id: String,
    #[serde(default)]
    pub provider_name: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub http_status: Option<u16>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub retry_after_ms: Option<f64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FaultAnalysis {
    pub kind: FaultKind,
    pub scope: String, // "provider" | "cli" | "model" | "none"
    pub summary: String,
    pub penalize: bool,
}

/// 根据状态码、错误分类、错误码与文本精准归因异常，特别识别 409 负载冲突与可恢复异常。
pub fn analyze_fault(report: &FaultReport) -> FaultAnalysis {
    let cat = report
        .category
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let code = report
        .code
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let msg = report
        .message
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_lowercase();
    let status = report.http_status;

    // 1. 明确非 Provider/CLI 自身问题（取消/上下文超限/工具协议错）→ 不惩罚线路
    if matches!(
        cat.as_str(),
        "cancel_shutdown" | "context_token_limit" | "tool_protocol"
    ) || code.contains("cancel")
        || code.contains("abort")
        || msg.contains("context length exceeded")
        || msg.contains("maximum context length")
        || msg.contains("prompt is too long")
        || msg.contains("context window")
    {
        return FaultAnalysis {
            kind: FaultKind::RequestSide,
            scope: "none".to_string(),
            summary: "请求侧原因（取消/上下文超限/协议格式），不计入线路故障".to_string(),
            penalize: false,
        };
    }

    // 2. CLI 运行时 / 启动异常（仅隔离该 CLI 车道，不影响同 Provider 其它 CLI）
    if cat == "adapter_configuration"
        || code.contains("cli_")
        || code.contains("spawn")
        || code.contains("enoent")
        || msg.contains("cli unavailable")
        || msg.contains("failed to spawn")
        || msg.contains("command not found")
    {
        return FaultAnalysis {
            kind: FaultKind::CliRuntimeError,
            scope: "cli".to_string(),
            summary: format!("{} CLI 进程/环境异常，短暂避让后自动复测", report.cli),
            penalize: true,
        };
    }

    // 3. 额度/余额耗尽（402 / billing_quota / 余额不足 / 订阅失效过期），充值、续订或窗口重置即可恢复
    //
    // 订阅类 400（如火山 CodingPlan：`does not have a valid ... subscription, or your subscription
    // has expired`）是账号付费状态问题，不是上游瞬时波动。这里用「subscription/订阅/套餐 + 失效语义」
    // 组合匹配，避免把普通的 `token expired`（凭据问题）或正文里偶然出现 `expired` 的请求侧错误吞进来。
    let subscription_invalid = (msg.contains("subscription")
        && (msg.contains("expired")
            || msg.contains("expire")
            || msg.contains("invalid")
            || msg.contains("not valid")
            || msg.contains("no valid")
            || msg.contains("does not have")))
        || ((msg.contains("订阅") || msg.contains("套餐"))
            && (msg.contains("过期")
                || msg.contains("失效")
                || msg.contains("无效")
                || msg.contains("到期")));
    let quota_hint = status == Some(402)
        || cat == "billing_quota"
        || subscription_invalid
        || msg.contains("insufficient")
        || msg.contains("balance")
        || msg.contains("quota")
        || msg.contains("credit")
        || msg.contains("余额不足")
        || msg.contains("额度")
        || msg.contains("欠费")
        || msg.contains("1113"); // 智谱余额不足常见错误码 1113
    if quota_hint {
        return FaultAnalysis {
            kind: FaultKind::QuotaExhausted,
            scope: "provider".to_string(),
            summary: "额度或余额不足，已降权避让（充值、窗口重置或刷新额度后将自动恢复）"
                .to_string(),
            penalize: true,
        };
    }

    // 4. 负载/并发冲突（重点：智谱/中转站 409 冲突、429 限流、529 过载、高并发繁忙）
    let load_hint = matches!(status, Some(409 | 429 | 529))
        || cat == "rate_limit"
        || code.contains("409")
        || code.contains("429")
        || code.contains("overload")
        || code.contains("busy")
        || code.contains("conflict")
        || code.contains("1302") // 智谱并发超限
        || code.contains("1303")
        || code.contains("1305")
        || msg.contains("409")
        || msg.contains("conflict")
        || msg.contains("overloaded")
        || msg.contains("rate limit")
        || msg.contains("too many requests")
        || msg.contains("concurrency")
        || msg.contains("server is busy")
        || msg.contains("负载")
        || msg.contains("并发")
        || msg.contains("繁忙")
        || msg.contains("拥挤")
        || msg.contains("限流");
    if load_hint {
        let label = match status {
            Some(409) => "409 负载/并发冲突",
            Some(429) => "429 限流/并发高峰",
            Some(529) => "529 服务过载",
            _ => "上游负载拥挤/限流",
        };
        return FaultAnalysis {
            kind: FaultKind::LoadConflict,
            scope: "provider".to_string(),
            summary: format!("{label}（短暂拥挤，冷却片刻后会自动探测恢复）"),
            penalize: true,
        };
    }

    // 5. 凭据/权限异常（401 / 403）
    if matches!(status, Some(401 | 403))
        || cat == "authentication_permission"
        || msg.contains("unauthorized")
        || msg.contains("invalid api key")
        || msg.contains("invalid_api_key")
        || msg.contains("token expired")
    {
        return FaultAnalysis {
            kind: FaultKind::AuthError,
            scope: "provider".to_string(),
            summary: "凭据或权限校验失败，已暂避（重新登录/刷新额度成功后自动恢复）".to_string(),
            penalize: true,
        };
    }

    // 6. 模型不支持（404 / unsupported model / model not found）→ 仅隔离该模型
    let model_hint = status == Some(404)
        || (cat == "invalid_request_model" && status != Some(409))
        || code == "1211"
        || msg.contains("[1211]")
        || msg.contains("model not found")
        || msg.contains("unsupported model")
        || msg.contains("model not supported")
        || msg.contains("model is not supported")
        || msg.contains("does not support model")
        || msg.contains("unknown model")
        || msg.contains("invalid model")
        || msg.contains("selected model")
        || msg.contains("does not exist")
        || msg.contains("模型不存在")
        || msg.contains("模型不支持");
    if model_hint
        && report
            .model
            .as_deref()
            .is_some_and(|m| !m.trim().is_empty())
    {
        return FaultAnalysis {
            kind: FaultKind::ModelUnsupported,
            scope: "model".to_string(),
            summary: format!(
                "模型 {} 暂不可用/不被当前线路支持，不影响该线路其他模型",
                report.model.as_deref().unwrap_or("")
            ),
            penalize: true,
        };
    }

    // 7. 上游 5xx / 网络 / 超时 / 其余未知上游失败 → 按瞬时波动短冷却处理
    FaultAnalysis {
        kind: FaultKind::TransientUpstream,
        scope: "provider".to_string(),
        summary: match status {
            Some(s) if s >= 500 => format!("上游 HTTP {s} 瞬时错误，短暂冷却后自动恢复"),
            _ => "上游或网络瞬时波动，短暂冷却后自动恢复".to_string(),
        },
        penalize: true,
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteHealthRecord {
    pub key: String,
    pub scope: String,
    pub cli: String,
    pub provider_id: String,
    #[serde(default)]
    pub provider_name: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    /// 上游主机（归一化后的 host，不含 scheme/路径/凭据）。仅 model 级记录用于
    /// 跨兄弟 provider 共享「同一上游、同一模型」的坏模型信号。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream: Option<String>,
    pub kind: FaultKind,
    pub analysis: String,
    #[serde(default)]
    pub http_status: Option<u16>,
    pub consecutive_failures: u32,
    pub last_failure_at_ms: f64,
    pub cooldown_until_ms: f64,
    #[serde(default)]
    pub last_success_at_ms: Option<f64>,
    #[serde(default)]
    pub last_recovered_at_ms: Option<f64>,
    #[serde(default)]
    pub recovered_reason: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteHealthSignal {
    /// `"healthy"` | `"recovering"` | `"cooling_down"`
    pub state: String,
    /// 智能打分软降权扣分（0.0..=45.0），绝不永久封杀
    pub penalty: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fault_kind: Option<FaultKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub analysis: Option<String>,
    pub cooldown_remaining_ms: f64,
    pub consecutive_failures: u32,
    pub recovered_by_refresh: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_note: Option<String>,
    /// The route must not be picked by the smart pool at all while this is set:
    /// either it is inside a short cooldown, or the failure was about payment,
    /// credentials or the model and only a refresh, a success or a manual clear
    /// releases it (never the clock). `state` stays `"cooling_down"` so every
    /// existing `state == "cooling_down"` check keeps treating it as unusable.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hard_blocked: bool,
    /// Why `hard_blocked` is set, in plain words, for `skipped` reasons and UI notes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_reason: Option<String>,
}

impl RouteHealthSignal {
    pub fn healthy() -> Self {
        Self {
            state: "healthy".to_string(),
            penalty: 0.0,
            fault_kind: None,
            analysis: None,
            cooldown_remaining_ms: 0.0,
            consecutive_failures: 0,
            recovered_by_refresh: false,
            context_note: None,
            hard_blocked: false,
            block_reason: None,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedLedger {
    version: u32,
    records: BTreeMap<String, RouteHealthRecord>,
}

#[derive(Clone, Debug, Default)]
pub struct RouteHealthLedger {
    records: BTreeMap<String, RouteHealthRecord>,
}

fn provider_key(cli: &str, provider_id: &str) -> String {
    format!(
        "provider:{}:{}",
        cli.trim().to_ascii_lowercase(),
        provider_id.trim()
    )
}

fn cli_key(cli: &str) -> String {
    format!("cli:{}", cli.trim().to_ascii_lowercase())
}

fn model_key(cli: &str, provider_id: &str, model: &str) -> String {
    format!(
        "model:{}:{}:{}",
        cli.trim().to_ascii_lowercase(),
        provider_id.trim(),
        model.trim().to_ascii_lowercase()
    )
}

/// 从 base_url（或已是 host 的值）提取归一化上游主机：小写、去 scheme/路径/端口/用户信息。
/// 这样落盘的 route-health.json 不会带凭据，也能让同主机的兄弟线路互相识别。
fn upstream_host(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(parsed) = url::Url::parse(trimmed) {
        if let Some(host) = parsed.host_str() {
            return host.trim_end_matches('.').to_ascii_lowercase();
        }
    }
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    let authority = without_scheme.split('/').next().unwrap_or("");
    let host = authority.rsplit('@').next().unwrap_or(authority);
    let host = host.split(':').next().unwrap_or(host);
    host.trim().trim_end_matches('.').to_ascii_lowercase()
}

/// 从 provider 目录读取某个线路的配置 base_url 并归一化为 host（用于兄弟线路共享判定）。
fn resolve_provider_upstream(data_root: &Path, cli: &str, provider_id: &str) -> Option<String> {
    let empty_home = Path::new("");
    let row = provider_catalog::lookup(data_root, empty_home, "", provider_id)
        .ok()
        .flatten()
        .or_else(|| {
            provider_catalog::lookup(data_root, empty_home, cli, provider_id)
                .ok()
                .flatten()
        })?;
    let base = provider_catalog_snapshot::provider_base_url(&row);
    let host = upstream_host(&base);
    (!host.is_empty()).then_some(host)
}

/// 从 `provider-limit-cache` 条目判断该快照是否代表一次有效且健康的刷新（如充值或配额正常）。
fn limit_entry_refresh_health(entry: &Value, now_ms: f64) -> (Option<f64>, bool, Option<f64>) {
    if !entry.is_object() {
        return (None, false, None);
    }
    let fetched_at = entry
        .get("fetchedAt")
        .or_else(|| entry.get("updatedAt"))
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite() && *n > 0.0);
    let last_error_at = entry
        .get("lastErrorAt")
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite() && *n > 0.0);
    let status = entry
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();

    let bad_status = matches!(
        status.as_str(),
        "exhausted" | "quota_exhausted" | "blocked" | "error" | "auth_error" | "unauthorized"
    );
    let has_newer_error = match (fetched_at, last_error_at) {
        (Some(f), Some(e)) => e > f,
        (None, Some(_)) => true,
        _ => false,
    };

    let summary = entry.get("summary");
    let windows = summary
        .and_then(|s| s.get("windows"))
        .and_then(Value::as_array);
    let mut all_windows_full = false;
    let mut passed_reset_at: Option<f64> = None;
    if let Some(arr) = windows {
        if !arr.is_empty() {
            let mut full_count = 0usize;
            for w in arr {
                let used = w.get("usedPercent").and_then(Value::as_f64).unwrap_or(0.0);
                let reset = w
                    .get("resetMs")
                    .and_then(Value::as_f64)
                    .filter(|n| n.is_finite() && *n > 0.0);
                if let Some(r) = reset {
                    if r <= now_ms {
                        passed_reset_at = Some(passed_reset_at.map_or(r, |prev| prev.max(r)));
                    }
                }
                if used >= 99.5 && reset.is_none_or(|r| r > now_ms) {
                    full_count += 1;
                }
            }
            all_windows_full = full_count == arr.len();
        }
    }

    // 检查中转站余额字段：若显式 <= 0 则不算健康恢复
    let zero_balance = summary
        .and_then(|s| {
            s.get("balance")
                .or_else(|| s.get("remaining"))
                .or_else(|| s.get("remainingUsd"))
                .or_else(|| s.get("quotaRemaining"))
        })
        .and_then(Value::as_f64)
        .is_some_and(|b| b.is_finite() && b <= 0.0);

    let healthy_refresh = fetched_at.is_some()
        && !bad_status
        && !has_newer_error
        && !all_windows_full
        && !zero_balance;
    (fetched_at, healthy_refresh, passed_reset_at)
}

impl RouteHealthLedger {
    pub fn record_failure(&mut self, report: &FaultReport, now_ms: f64) -> FaultAnalysis {
        self.record_failure_with_upstream(report, None, now_ms)
    }

    /// 记录一次故障，并显式带上该线路的上游 host（或 base_url，内部会归一化）。
    /// `upstream` 仅落到 model 级记录上，用于「同一上游、同一模型」的兄弟线路共享；
    /// 同一次失败只计一次连败，不做额外的重复计数。
    pub fn record_failure_with_upstream(
        &mut self,
        report: &FaultReport,
        upstream: Option<&str>,
        now_ms: f64,
    ) -> FaultAnalysis {
        let analysis = analyze_fault(report);
        if !analysis.penalize {
            return analysis;
        }
        let key = match analysis.scope.as_str() {
            "cli" => cli_key(&report.cli),
            "model" => model_key(
                &report.cli,
                &report.provider_id,
                report.model.as_deref().unwrap_or(""),
            ),
            _ => provider_key(&report.cli, &report.provider_id),
        };
        let (base_cooldown, backoff, max_cooldown, _, _, _) = analysis.kind.recovery_curve();
        let prev_count = self
            .records
            .get(&key)
            .filter(|r| {
                r.consecutive_failures > 0 && now_ms - r.last_failure_at_ms < 2.0 * 3_600_000.0
            })
            .map(|r| r.consecutive_failures)
            .unwrap_or(0);
        let next_count = prev_count.saturating_add(1).min(8);
        let computed_cooldown =
            (base_cooldown * backoff.powi((next_count - 1) as i32)).min(max_cooldown);
        let cooldown_ms = report
            .retry_after_ms
            .filter(|ms| ms.is_finite() && *ms > 0.0)
            .map(|ms| ms.clamp(15_000.0, max_cooldown))
            .unwrap_or(computed_cooldown);

        self.records.insert(
            key.clone(),
            RouteHealthRecord {
                key,
                scope: analysis.scope.clone(),
                cli: report.cli.trim().to_ascii_lowercase(),
                provider_id: report.provider_id.trim().to_string(),
                provider_name: report.provider_name.clone(),
                model: report.model.clone(),
                upstream: (analysis.scope == "model")
                    .then(|| upstream.map(upstream_host).filter(|host| !host.is_empty()))
                    .flatten(),
                kind: analysis.kind,
                analysis: analysis.summary.clone(),
                http_status: report.http_status,
                consecutive_failures: next_count,
                last_failure_at_ms: now_ms,
                cooldown_until_ms: now_ms + cooldown_ms,
                last_success_at_ms: None,
                last_recovered_at_ms: None,
                recovered_reason: None,
            },
        );
        self.prune(now_ms);
        analysis
    }

    /// 一次成功调用即可立刻清零该线路与 CLI 的故障冷却（绝不永久判死刑）。
    pub fn record_success(
        &mut self,
        cli: &str,
        provider_id: &str,
        model: Option<&str>,
        now_ms: f64,
    ) -> bool {
        let mut changed = false;
        let keys: Vec<String> = [
            Some(provider_key(cli, provider_id)),
            Some(cli_key(cli)),
            model
                .filter(|m| !m.trim().is_empty())
                .map(|m| model_key(cli, provider_id, m)),
        ]
        .into_iter()
        .flatten()
        .collect();
        for key in keys {
            if let Some(rec) = self.records.get_mut(&key) {
                if rec.consecutive_failures > 0 || rec.cooldown_until_ms > now_ms {
                    rec.consecutive_failures = 0;
                    rec.cooldown_until_ms = 0.0;
                    rec.last_success_at_ms = Some(now_ms);
                    rec.last_recovered_at_ms = Some(now_ms);
                    rec.recovered_reason = Some("请求已恢复成功".to_string());
                    changed = true;
                }
            }
        }
        changed
    }

    /// 额度/余额刷新后同步更新健康上下文：若刷新时间晚于故障且额度正常，或窗口已重置，立即解冻恢复。
    pub fn reconcile_with_limit_entry(
        &mut self,
        cli: &str,
        provider_id: &str,
        limit_entry: &Value,
        now_ms: f64,
    ) -> bool {
        let (fetched_at, healthy_refresh, passed_reset_at) =
            limit_entry_refresh_health(limit_entry, now_ms);
        let pid = provider_id.trim();
        let cli_norm = cli.trim().to_ascii_lowercase();
        let mut changed = false;
        for rec in self.records.values_mut() {
            // 线路级和模型级记录都跟随该线路的额度刷新（模型级的 404 / 模型不支持
            // 同样要等到这个线路被证明可用才放行）。CLI 级记录与线路无关，不在此列。
            if !matches!(rec.scope.as_str(), "provider" | "model") || rec.provider_id != pid {
                continue;
            }
            if !cli_norm.is_empty() && rec.cli != cli_norm {
                // 允许相同 provider_id 在同族或跨 CLI（如 claude / claude-exp）共享额度刷新恢复
                let same_family = rec.cli.starts_with(cli_norm.as_str())
                    || cli_norm.starts_with(rec.cli.as_str());
                if !same_family {
                    continue;
                }
            }
            if rec.consecutive_failures == 0 && rec.cooldown_until_ms <= 0.0 {
                continue;
            }
            if !rec.kind.recovers_on_quota_refresh() && rec.kind != FaultKind::ModelUnsupported {
                continue;
            }
            // 这份快照要新鲜（一天内）且晚于失败，才算「最近的余额信息」。
            let fresh = fetched_at.is_some_and(|f| now_ms - f <= RELEASE_EVIDENCE_MAX_AGE_MS);
            if healthy_refresh && fresh && fetched_at.is_some_and(|f| f > rec.last_failure_at_ms) {
                rec.consecutive_failures = 0;
                rec.cooldown_until_ms = 0.0;
                rec.last_recovered_at_ms = fetched_at.or(Some(now_ms));
                rec.recovered_reason = Some(match rec.kind {
                    FaultKind::QuotaExhausted => "额度/余额刷新后已恢复可用".to_string(),
                    FaultKind::AuthError => "凭据/额度刷新正常，已解除异常降权".to_string(),
                    FaultKind::ModelUnsupported => "线路额度刷新正常，已重新放行该模型".to_string(),
                    _ => "最新状态刷新健康，已解除短暂避让".to_string(),
                });
                changed = true;
            } else if matches!(
                rec.kind,
                FaultKind::QuotaExhausted | FaultKind::LoadConflict
            ) && passed_reset_at
                .is_some_and(|r| r > rec.last_failure_at_ms && r <= now_ms)
            {
                rec.consecutive_failures = 0;
                rec.cooldown_until_ms = 0.0;
                rec.last_recovered_at_ms = Some(now_ms);
                rec.recovered_reason = Some("配额周期已重置，自动恢复可用".to_string());
                changed = true;
            }
        }
        changed
    }

    /// 是否存在同一 CLI、同一模型、但属于其他 provider 的 model 级记录。
    /// 仅在命中时才需要去读 provider 目录解析本线路 upstream，避免热路径上的无谓磁盘读取。
    pub fn has_foreign_model_record(&self, cli: &str, provider_id: &str, model: &str) -> bool {
        let cli_low = cli.trim().to_ascii_lowercase();
        let pid = provider_id.trim();
        let model_low = model.trim().to_ascii_lowercase();
        self.records.values().any(|rec| {
            rec.scope == "model"
                && rec.cli == cli_low
                && rec.provider_id != pid
                && rec
                    .model
                    .as_deref()
                    .map(|m| m.trim().to_ascii_lowercase())
                    .as_deref()
                    == Some(model_low.as_str())
        })
    }

    /// 评估单条候选线路（结合 provider / cli / model 三层记录）在 `now_ms` 时刻的动态健康信号。
    pub fn evaluate_route(
        &self,
        cli: &str,
        provider_id: &str,
        model: Option<&str>,
        now_ms: f64,
    ) -> RouteHealthSignal {
        self.evaluate_route_with_upstream(cli, provider_id, None, model, now_ms)
    }

    /// 与 [`Self::evaluate_route`] 相同，但额外带上候选线路的上游 host：
    /// 只把「同 CLI + 同上游 host + 同模型名」的 model 级记录共享给兄弟线路，
    /// provider 级冷却（账号/额度状态）绝不跨线路扩散。
    pub fn evaluate_route_with_upstream(
        &self,
        cli: &str,
        provider_id: &str,
        upstream: Option<&str>,
        model: Option<&str>,
        now_ms: f64,
    ) -> RouteHealthSignal {
        let mut keys = vec![cli_key(cli), provider_key(cli, provider_id)];
        let model_norm = model
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(|m| m.to_ascii_lowercase());
        if let Some(m) = model_norm.as_deref() {
            keys.push(model_key(cli, provider_id, m));
        }

        // 兄弟线路共享坏模型信号：仅 model 级 + 同 CLI + 同上游 host + 同模型名。
        let upstream_norm = upstream.map(upstream_host).filter(|host| !host.is_empty());
        if let (Some(model_low), Some(host)) = (model_norm.as_deref(), upstream_norm.as_deref()) {
            let cli_low = cli.trim().to_ascii_lowercase();
            for rec in self.records.values() {
                if rec.scope != "model" || rec.cli != cli_low || keys.contains(&rec.key) {
                    continue;
                }
                let same_model = rec
                    .model
                    .as_deref()
                    .map(|m| m.trim().to_ascii_lowercase())
                    .as_deref()
                    == Some(model_low);
                let same_upstream =
                    rec.upstream.as_deref().map(upstream_host).as_deref() == Some(host);
                if same_model && same_upstream {
                    keys.push(rec.key.clone());
                }
            }
        }

        let mut worst = RouteHealthSignal::healthy();
        let mut recent_refresh_note: Option<String> = None;

        for key in keys {
            let Some(rec) = self.records.get(&key) else {
                continue;
            };
            if rec.consecutive_failures == 0 {
                if let (Some(at), Some(reason)) = (rec.last_recovered_at_ms, &rec.recovered_reason)
                {
                    if now_ms - at >= 0.0 && now_ms - at <= REFRESH_NOTE_WINDOW_MS {
                        recent_refresh_note = Some(format!(
                            "{}({})：{}",
                            rec.provider_name.as_deref().unwrap_or(&rec.provider_id),
                            rec.cli,
                            reason
                        ));
                    }
                }
                continue;
            }

            let (_, _, _, cool_penalty, half_open_ms, half_open_penalty) =
                rec.kind.recovery_curve();
            let remaining = rec.cooldown_until_ms - now_ms;
            let label = rec.provider_name.as_deref().unwrap_or(&rec.provider_id);

            let signal = if remaining > 0.0 && !rec.kind.needs_evidence_to_release() {
                // 并发冲突 / 5xx / 网络 / CLI：冷却期内硬排除，冷却过后自动半开探测。
                let extra = ((rec.consecutive_failures.saturating_sub(1)) as f64 * 3.0).min(8.0);
                let penalty = (cool_penalty + extra).min(45.0);
                let secs = (remaining / 1000.0).ceil() as u64;
                let note = format!(
                    "{label}({}) {}（连续{}次，冷却剩余约{}s，冷却期内不参与选线，过后自动复测）",
                    rec.cli,
                    rec.kind.zh_label(),
                    rec.consecutive_failures,
                    secs
                );
                RouteHealthSignal {
                    state: "cooling_down".to_string(),
                    penalty,
                    fault_kind: Some(rec.kind),
                    analysis: Some(rec.analysis.clone()),
                    cooldown_remaining_ms: remaining,
                    consecutive_failures: rec.consecutive_failures,
                    recovered_by_refresh: false,
                    context_note: Some(note),
                    hard_blocked: true,
                    block_reason: Some(format!("冷却中（{}）", rec.kind.zh_label())),
                }
            } else if rec.kind.needs_evidence_to_release() {
                // 付费 / 凭据 / 模型：不因时间放行。要等额度刷新健康、一次成功调用或手动清除。
                let remaining = remaining.max(0.0);
                let note = format!(
                    "{label}({}) {}（连续{}次，已排除出选线，需额度刷新成功或手动刷新/清除后才会恢复）",
                    rec.cli,
                    rec.kind.zh_label(),
                    rec.consecutive_failures
                );
                RouteHealthSignal {
                    state: "cooling_down".to_string(),
                    penalty: 45.0,
                    fault_kind: Some(rec.kind),
                    analysis: Some(rec.analysis.clone()),
                    cooldown_remaining_ms: remaining,
                    consecutive_failures: rec.consecutive_failures,
                    recovered_by_refresh: false,
                    context_note: Some(note),
                    hard_blocked: true,
                    block_reason: Some(format!("{}，等待额度刷新或手动恢复", rec.kind.zh_label())),
                }
            } else {
                let elapsed_after = -remaining;
                if half_open_ms > 0.0 && elapsed_after < half_open_ms {
                    let ratio = 1.0 - (elapsed_after / half_open_ms);
                    let penalty = (half_open_penalty * ratio).clamp(0.0, half_open_penalty);
                    let note = format!(
                        "{label}({}) 曾报{}，冷却已过进入自动探测恢复期",
                        rec.cli,
                        rec.kind.zh_label()
                    );
                    RouteHealthSignal {
                        state: "recovering".to_string(),
                        penalty,
                        fault_kind: Some(rec.kind),
                        analysis: Some(rec.analysis.clone()),
                        cooldown_remaining_ms: 0.0,
                        consecutive_failures: rec.consecutive_failures,
                        recovered_by_refresh: false,
                        context_note: Some(note),
                        ..RouteHealthSignal::healthy()
                    }
                } else {
                    RouteHealthSignal::healthy()
                }
            };

            // 一旦任何一层（CLI / 线路 / 模型）把这条路由硬阻断，结果就是硬阻断，
            // 不能被另一层扣分更高但仍可用的信号盖掉。
            let blocked_before = worst.hard_blocked;
            let blocked_by = signal.hard_blocked;
            if signal.penalty > worst.penalty || (blocked_by && !blocked_before) {
                let keep_block = blocked_before && !blocked_by;
                let (reason, flag) = (worst.block_reason.clone(), worst.hard_blocked);
                worst = signal;
                if keep_block {
                    worst.hard_blocked = flag;
                    worst.block_reason = reason;
                    worst.state = "cooling_down".to_string();
                }
            }
        }

        if worst.state == "healthy" {
            if let Some(note) = recent_refresh_note {
                worst.recovered_by_refresh = true;
                worst.context_note = Some(note);
            }
        }
        worst
    }

    pub fn clear(&mut self, cli: Option<&str>, provider_id: Option<&str>) -> usize {
        let before = self.records.len();
        match (
            cli.map(str::trim).filter(|s| !s.is_empty()),
            provider_id.map(str::trim).filter(|s| !s.is_empty()),
        ) {
            (None, None) => self.records.clear(),
            (Some(c), None) => {
                let c_low = c.to_ascii_lowercase();
                self.records.retain(|_, r| r.cli != c_low);
            }
            (None, Some(p)) => {
                self.records.retain(|_, r| r.provider_id != p);
            }
            (Some(c), Some(p)) => {
                let c_low = c.to_ascii_lowercase();
                self.records
                    .retain(|_, r| !(r.cli == c_low && r.provider_id == p));
            }
        }
        before.saturating_sub(self.records.len())
    }

    pub fn status_snapshot(&self, now_ms: f64) -> Value {
        let mut active = Vec::new();
        let mut recovered = Vec::new();
        for rec in self.records.values() {
            let sig = self.evaluate_route(&rec.cli, &rec.provider_id, rec.model.as_deref(), now_ms);
            let item = json!({
                "key": rec.key,
                "scope": rec.scope,
                "cli": rec.cli,
                "providerId": rec.provider_id,
                "providerName": rec.provider_name,
                "model": rec.model,
                "faultKind": rec.kind.as_str(),
                "faultLabel": rec.kind.zh_label(),
                "analysis": rec.analysis,
                "httpStatus": rec.http_status,
                "state": sig.state,
                "penalty": sig.penalty,
                "consecutiveFailures": rec.consecutive_failures,
                "cooldownRemainingMs": sig.cooldown_remaining_ms,
                "lastFailureAt": rec.last_failure_at_ms,
                "lastRecoveredAt": rec.last_recovered_at_ms,
                "recoveredReason": rec.recovered_reason,
                "contextNote": sig.context_note,
            });
            if sig.state == "cooling_down" || sig.state == "recovering" {
                active.push(item);
            } else if sig.recovered_by_refresh {
                recovered.push(item);
            }
        }
        json!({
            "activeCount": active.len(),
            "active": active,
            "recentlyRecovered": recovered,
        })
    }

    /// 稳定的健康状态指纹（不含秒级倒计时，仅在新增异常、状态切换或额度刷新恢复时变化）。
    pub fn stable_fingerprint(&self, now_ms: f64) -> String {
        let mut parts = Vec::new();
        for rec in self.records.values() {
            let sig = self.evaluate_route(&rec.cli, &rec.provider_id, rec.model.as_deref(), now_ms);
            if sig.state != "healthy" || sig.recovered_by_refresh {
                parts.push(format!(
                    "{}:{}:{}:{}:{}",
                    rec.key,
                    sig.state,
                    rec.kind.as_str(),
                    rec.consecutive_failures,
                    rec.last_recovered_at_ms.unwrap_or(0.0) as i64
                ));
            }
        }
        if parts.is_empty() {
            "clean".to_string()
        } else {
            parts.join("|")
        }
    }

    fn prune(&mut self, now_ms: f64) {
        self.records.retain(|_, r| {
            // 仍在等证据才能放行的阻断记录不能被时间清掉，否则 24h 后会悄悄放行。
            if r.consecutive_failures > 0 && r.kind.needs_evidence_to_release() {
                return true;
            }
            let latest = r
                .last_failure_at_ms
                .max(r.last_recovered_at_ms.unwrap_or(0.0));
            now_ms - latest <= RECORD_RETAIN_MS
        });
        while self.records.len() > MAX_RECORDS {
            if let Some(oldest) = self
                .records
                .iter()
                // 先淘汰可以靠时间放行的记录；等证据放行的阻断记录最后才动。
                .min_by(|a, b| {
                    let pinned = |r: &RouteHealthRecord| {
                        r.consecutive_failures > 0 && r.kind.needs_evidence_to_release()
                    };
                    pinned(a.1).cmp(&pinned(b.1)).then_with(|| {
                        a.1.last_failure_at_ms
                            .partial_cmp(&b.1.last_failure_at_ms)
                            .unwrap_or(std::cmp::Ordering::Equal)
                    })
                })
                .map(|(k, _)| k.clone())
            {
                self.records.remove(&oldest);
            } else {
                break;
            }
        }
    }

    fn merge_from(&mut self, other: &RouteHealthLedger) {
        for (k, incoming) in &other.records {
            let incoming_ts = incoming
                .last_failure_at_ms
                .max(incoming.last_recovered_at_ms.unwrap_or(0.0));
            let replace = match self.records.get(k) {
                None => true,
                Some(cur) => {
                    let cur_ts = cur
                        .last_failure_at_ms
                        .max(cur.last_recovered_at_ms.unwrap_or(0.0));
                    incoming_ts > cur_ts
                }
            };
            if replace {
                self.records.insert(k.clone(), incoming.clone());
            }
        }
    }
}

#[derive(Default)]
struct BucketState {
    disk_stamp: Option<crate::chat_history_cache::FileStamp>,
    ledger: RouteHealthLedger,
}

static GLOBAL_LEDGERS: LazyLock<
    RwLock<std::collections::HashMap<String, std::sync::Arc<RwLock<BucketState>>>>,
> = LazyLock::new(|| RwLock::new(std::collections::HashMap::new()));

fn bucket_key(data_root: Option<&Path>) -> String {
    match data_root {
        Some(p) => p.to_string_lossy().into_owned(),
        None => "_memory_".to_string(),
    }
}

fn bucket_for(data_root: Option<&Path>) -> std::sync::Arc<RwLock<BucketState>> {
    let bkey = bucket_key(data_root);
    if let Some(found) = GLOBAL_LEDGERS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(&bkey)
        .cloned()
    {
        return found;
    }
    let mut map = GLOBAL_LEDGERS.write().unwrap_or_else(|e| e.into_inner());
    map.entry(bkey)
        .or_insert_with(|| std::sync::Arc::new(RwLock::new(BucketState::default())))
        .clone()
}

fn health_file(data_root: &Path) -> std::path::PathBuf {
    data_root.join(HEALTH_FILE)
}

fn load_file(data_root: &Path) -> Option<RouteHealthLedger> {
    let raw = provider_store::read(&health_file(data_root))
        .ok()
        .flatten()?;
    let persisted: PersistedLedger = serde_json::from_value(raw).ok()?;
    Some(RouteHealthLedger {
        records: persisted.records,
    })
}

fn save_file(data_root: &Path, ledger: &RouteHealthLedger) {
    let payload = PersistedLedger {
        version: 1,
        records: ledger.records.clone(),
    };
    if let Ok(val) = serde_json::to_value(payload) {
        let _ = provider_store::atomic_write(&health_file(data_root), &val);
    }
}

fn with_ledger_read<R>(data_root: Option<&Path>, f: impl FnOnce(&RouteHealthLedger) -> R) -> R {
    let bucket = bucket_for(data_root);
    let current_stamp =
        data_root.and_then(|root| crate::chat_history_cache::file_stamp(&health_file(root)).ok());
    {
        let guard = bucket.read().unwrap_or_else(|e| e.into_inner());
        if data_root.is_none() || guard.disk_stamp == current_stamp {
            return f(&guard.ledger);
        }
    }
    {
        let mut guard = bucket.write().unwrap_or_else(|e| e.into_inner());
        if let Some(root) = data_root {
            let refreshed = crate::chat_history_cache::file_stamp(&health_file(root)).ok();
            if guard.disk_stamp != refreshed {
                if let Some(disk) = load_file(root) {
                    guard.ledger.merge_from(&disk);
                }
                guard.disk_stamp = refreshed;
            }
        }
        f(&guard.ledger)
    }
}

fn with_ledger_mut<R>(
    data_root: Option<&Path>,
    persist: bool,
    f: impl FnOnce(&mut RouteHealthLedger) -> (R, bool),
) -> R {
    let bucket = bucket_for(data_root);
    let mut guard = bucket.write().unwrap_or_else(|e| e.into_inner());
    if let Some(root) = data_root {
        let current_stamp = crate::chat_history_cache::file_stamp(&health_file(root)).ok();
        if guard.disk_stamp != current_stamp {
            if let Some(disk) = load_file(root) {
                guard.ledger.merge_from(&disk);
            }
            guard.disk_stamp = current_stamp;
        }
    }
    let (res, dirty) = f(&mut guard.ledger);
    if persist && dirty {
        if let Some(root) = data_root {
            save_file(root, &guard.ledger);
            guard.disk_stamp = crate::chat_history_cache::file_stamp(&health_file(root)).ok();
        }
    }
    res
}

/// 进程级异常上报（按 `data_root` 隔离，若提供 `data_root` 自动原子落盘供跨进程共享）。
pub fn record_failure(
    data_root: Option<&Path>,
    report: &FaultReport,
    now_ms: f64,
) -> FaultAnalysis {
    with_ledger_mut(data_root, true, |ledger| {
        // 只有 model 级记录才需要上游 host 做兄弟共享，其它层级不读 provider 目录。
        let upstream = match data_root {
            Some(root) if analyze_fault(report).scope == "model" => {
                resolve_provider_upstream(root, &report.cli, &report.provider_id)
            }
            _ => None,
        };
        let analysis = ledger.record_failure_with_upstream(report, upstream.as_deref(), now_ms);
        let dirty = analysis.penalize;
        (analysis, dirty)
    })
}

/// 进程级成功自愈上报。
pub fn record_success(
    data_root: Option<&Path>,
    cli: &str,
    provider_id: &str,
    model: Option<&str>,
    now_ms: f64,
) -> bool {
    with_ledger_mut(data_root, true, |ledger| {
        let changed = ledger.record_success(cli, provider_id, model, now_ms);
        (changed, changed)
    })
}

/// 额度/余额刷新后同步更新健康上下文。
pub fn sync_limit_entry(
    data_root: Option<&Path>,
    cli: &str,
    provider_id: &str,
    limit_entry: &Value,
    now_ms: f64,
) -> bool {
    with_ledger_mut(data_root, true, |ledger| {
        let changed = ledger.reconcile_with_limit_entry(cli, provider_id, limit_entry, now_ms);
        (changed, changed)
    })
}

/// 查询某条候选线路当前健康信号（按 `data_root` 隔离，自动合入磁盘最新状态）。
///
/// 若账本里已存在「同 CLI + 同模型」的兄弟线路 model 级故障记录，会从 provider 目录
/// 解析本线路 upstream host 并交给账本做兄弟共享判定；没有这种记录时不做额外磁盘读取。
pub fn evaluate_route(
    data_root: Option<&Path>,
    cli: &str,
    provider_id: &str,
    model: Option<&str>,
    now_ms: f64,
) -> RouteHealthSignal {
    with_ledger_read(data_root, |ledger| {
        let model_trimmed = model.map(str::trim).filter(|m| !m.is_empty());
        let upstream = match (data_root, model_trimmed) {
            (Some(root), Some(m)) if ledger.has_foreign_model_record(cli, provider_id, m) => {
                resolve_provider_upstream(root, cli, provider_id)
            }
            _ => None,
        };
        ledger.evaluate_route_with_upstream(cli, provider_id, upstream.as_deref(), model, now_ms)
    })
}

/// The subset of `models` of one line that a model-level record blocks right now.
///
/// A line lists several models (`ANTHROPIC_MODEL`, the tier slots, `modelOptions`)
/// but `evaluate_route` is asked about one. A 404 on one of them must keep only
/// that model out of the pool, not the whole line, so the smart pool asks here
/// per model. One ledger read answers for all of them; `evaluate_route` per model
/// would read the file once for each.
///
/// A line-level block (payment, credentials, a cooling line) is not reported
/// here: it already excludes the line as a whole.
pub fn blocked_models(
    data_root: Option<&Path>,
    cli: &str,
    provider_id: &str,
    models: &[String],
    now_ms: f64,
) -> Vec<String> {
    if models.is_empty() {
        return Vec::new();
    }
    with_ledger_read(data_root, |ledger| {
        let line_blocked = ledger
            .evaluate_route(cli, provider_id, None, now_ms)
            .hard_blocked;
        let mut cached_upstream: Option<Option<String>> = None;
        let mut out = Vec::new();
        for model in models {
            let trimmed = model.trim();
            if trimmed.is_empty() {
                continue;
            }
            let upstream = match data_root {
                Some(root) if ledger.has_foreign_model_record(cli, provider_id, trimmed) => {
                    cached_upstream
                        .get_or_insert_with(|| resolve_provider_upstream(root, cli, provider_id))
                        .as_deref()
                }
                _ => None,
            };
            let signal = ledger.evaluate_route_with_upstream(
                cli,
                provider_id,
                upstream,
                Some(trimmed),
                now_ms,
            );
            // Blocked for this model only: the line itself is fine without it.
            if signal.hard_blocked && !line_blocked {
                out.push(model.clone());
            }
        }
        out
    })
}

/// 生成供 Aux 评估器使用的当前异常/恢复摘要列表。
pub fn active_context_notes(data_root: Option<&Path>, now_ms: f64) -> Vec<String> {
    with_ledger_read(data_root, |ledger| {
        let mut notes = Vec::new();
        for rec in ledger.records.values() {
            let sig =
                ledger.evaluate_route(&rec.cli, &rec.provider_id, rec.model.as_deref(), now_ms);
            if let Some(note) = sig.context_note {
                if !notes.contains(&note) {
                    notes.push(note);
                }
            }
            if notes.len() >= 6 {
                break;
            }
        }
        notes
    })
}

/// 返回用于 Aux 缓存隔离的稳定健康指纹（不含秒级倒计时，故障发生或额度刷新恢复时立刻变化）。
pub fn health_fingerprint(data_root: Option<&Path>, now_ms: f64) -> String {
    with_ledger_read(data_root, |ledger| ledger.stable_fingerprint(now_ms))
}

pub fn status_snapshot(data_root: Option<&Path>, now_ms: f64) -> Value {
    with_ledger_read(data_root, |ledger| ledger.status_snapshot(now_ms))
}

pub fn clear(data_root: Option<&Path>, cli: Option<&str>, provider_id: Option<&str>) -> usize {
    with_ledger_mut(data_root, true, |ledger| {
        let removed = ledger.clear(cli, provider_id);
        (removed, true)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zhipu_409_is_classified_as_load_conflict_and_recovers_automatically() {
        let mut ledger = RouteHealthLedger::default();
        let t0 = 1_760_000_000_000.0;

        let analysis = ledger.record_failure(
            &FaultReport {
                cli: "claude".to_string(),
                provider_id: "zhipu".to_string(),
                provider_name: Some("智谱 GLM".to_string()),
                model: Some("glm-5".to_string()),
                http_status: Some(409),
                category: Some("invalid_request_model".to_string()),
                message: Some("HTTP 409 Conflict: server busy".to_string()),
                ..Default::default()
            },
            t0,
        );
        assert_eq!(analysis.kind, FaultKind::LoadConflict);
        assert!(analysis.penalize);

        // 冷却期内短暂降权（绝非永久死刑）
        let during = ledger.evaluate_route("claude", "zhipu", Some("glm-5"), t0 + 30_000.0);
        assert_eq!(during.state, "cooling_down");
        assert!(during.penalty > 20.0);
        assert!(during.cooldown_remaining_ms > 0.0);

        // 冷却期（90s）结束后自动进入半开探测恢复期，惩罚显著下降
        let half_open = ledger.evaluate_route("claude", "zhipu", Some("glm-5"), t0 + 120_000.0);
        assert_eq!(half_open.state, "recovering");
        assert!(half_open.penalty < during.penalty);

        // 探测期过后完全恢复健康
        let healed = ledger.evaluate_route("claude", "zhipu", Some("glm-5"), t0 + 10.0 * 60_000.0);
        assert_eq!(healed.state, "healthy");
        assert_eq!(healed.penalty, 0.0);

        // 或者只要有一次成功响应，立刻满血清零
        ledger.record_failure(
            &FaultReport {
                cli: "claude".to_string(),
                provider_id: "zhipu".to_string(),
                http_status: Some(409),
                ..Default::default()
            },
            t0 + 11.0 * 60_000.0,
        );
        assert!(ledger.record_success(
            "claude",
            "zhipu",
            Some("glm-5"),
            t0 + 11.0 * 60_000.0 + 5_000.0
        ));
        let immediate = ledger.evaluate_route(
            "claude",
            "zhipu",
            Some("glm-5"),
            t0 + 11.0 * 60_000.0 + 6_000.0,
        );
        assert_eq!(immediate.state, "healthy");
        assert_eq!(immediate.penalty, 0.0);
    }

    #[test]
    fn quota_exhaustion_recovers_immediately_when_limit_refreshes_healthy() {
        let mut ledger = RouteHealthLedger::default();
        let t0 = 1_760_000_000_000.0;

        let analysis = ledger.record_failure(
            &FaultReport {
                cli: "claude".to_string(),
                provider_id: "relay-1".to_string(),
                provider_name: Some("中转站A".to_string()),
                http_status: Some(402),
                category: Some("billing_quota".to_string()),
                message: Some("余额不足，请充值".to_string()),
                ..Default::default()
            },
            t0,
        );
        assert_eq!(analysis.kind, FaultKind::QuotaExhausted);

        let cooling = ledger.evaluate_route("claude", "relay-1", None, t0 + 60_000.0);
        assert_eq!(cooling.state, "cooling_down");

        // 旧快照（fetchedAt 早于故障时间）不能误解除冷却
        let stale_limit = json!({
            "status": "ok",
            "fetchedAt": t0 - 10_000.0,
            "summary": { "balance": 20.0 }
        });
        assert!(!ledger.reconcile_with_limit_entry(
            "claude",
            "relay-1",
            &stale_limit,
            t0 + 60_000.0
        ));
        assert_eq!(
            ledger
                .evaluate_route("claude", "relay-1", None, t0 + 60_000.0)
                .state,
            "cooling_down"
        );

        // 用户充值并刷新余额后（fetchedAt > failure_at 且余额 > 0），立刻解除冷却并带上恢复上下文
        let refreshed_limit = json!({
            "status": "ok",
            "fetchedAt": t0 + 120_000.0,
            "summary": { "balance": 50.0 }
        });
        assert!(ledger.reconcile_with_limit_entry(
            "claude",
            "relay-1",
            &refreshed_limit,
            t0 + 125_000.0
        ));
        let after = ledger.evaluate_route("claude", "relay-1", None, t0 + 125_000.0);
        assert_eq!(after.state, "healthy");
        assert_eq!(after.penalty, 0.0);
        assert!(after.recovered_by_refresh);
        assert!(after
            .context_note
            .as_deref()
            .unwrap_or("")
            .contains("恢复可用"));
    }

    const DAY: f64 = 24.0 * 60.0 * 60.0 * 1000.0;

    fn fail(
        ledger: &mut RouteHealthLedger,
        status: u16,
        message: &str,
        model: Option<&str>,
        at: f64,
    ) {
        ledger.record_failure(
            &FaultReport {
                cli: "claude".to_string(),
                provider_id: "line".to_string(),
                model: model.map(str::to_string),
                http_status: Some(status),
                message: Some(message.to_string()),
                ..Default::default()
            },
            at,
        );
    }

    /// A refresh snapshot as the quota bar caches it.
    fn healthy_snapshot(fetched_at: f64) -> Value {
        json!({ "fetchedAt": fetched_at, "status": "ok", "summary": { "windows": [ { "usedPercent": 10.0 } ] } })
    }

    /// Short failures block only while cooling and then are probed again.
    #[test]
    fn short_failures_are_blocked_while_cooling_and_released_by_the_clock() {
        let mut ledger = RouteHealthLedger::default();
        let t0 = 1_760_000_000_000.0;
        fail(&mut ledger, 503, "upstream bad gateway", None, t0);
        let cooling = ledger.evaluate_route("claude", "line", None, t0 + 10_000.0);
        assert!(cooling.hard_blocked, "{cooling:?}");
        assert_eq!(cooling.state, "cooling_down");
        // 60s cooldown, then a 4 minute half-open probe, then healthy again.
        let probing = ledger.evaluate_route("claude", "line", None, t0 + 2.0 * 60_000.0);
        assert!(!probing.hard_blocked, "{probing:?}");
        assert_eq!(probing.state, "recovering");
        let healed = ledger.evaluate_route("claude", "line", None, t0 + 10.0 * 60_000.0);
        assert!(
            !healed.hard_blocked && healed.state == "healthy",
            "{healed:?}"
        );
    }

    /// Payment, credential and model failures do not heal with time.
    #[test]
    fn payment_credential_and_model_failures_stay_blocked_until_evidence() {
        let t0 = 1_760_000_000_000.0;
        for (status, message, model, kind) in [
            (402, "insufficient balance", None, FaultKind::QuotaExhausted),
            (
                400,
                "your subscription has expired",
                None,
                FaultKind::QuotaExhausted,
            ),
            (401, "invalid api key", None, FaultKind::AuthError),
            (
                404,
                "model not found",
                Some("m-1"),
                FaultKind::ModelUnsupported,
            ),
        ] {
            let mut ledger = RouteHealthLedger::default();
            fail(&mut ledger, status, message, model, t0);
            for later in [1_000.0, 20.0 * 60_000.0, DAY - 1.0, 3.0 * DAY] {
                let signal = ledger.evaluate_route("claude", "line", model, t0 + later);
                assert!(signal.hard_blocked, "{kind:?} after {later}ms: {signal:?}");
                assert_eq!(
                    signal.state, "cooling_down",
                    "existing checks must still see it"
                );
                assert_eq!(signal.fault_kind, Some(kind));
                assert!(signal.block_reason.is_some());
            }
            // The 24h record retention must not quietly release it either.
            ledger
                .records
                .values_mut()
                .for_each(|r| r.last_failure_at_ms = t0);
            ledger.prune(t0 + 3.0 * DAY);
            assert!(
                ledger
                    .evaluate_route("claude", "line", model, t0 + 3.0 * DAY)
                    .hard_blocked,
                "{kind:?} was pruned"
            );
        }
    }

    #[test]
    fn a_fresh_healthy_refresh_after_the_failure_releases_a_payment_block() {
        let mut ledger = RouteHealthLedger::default();
        let t0 = 1_760_000_000_000.0;
        fail(&mut ledger, 402, "insufficient balance", None, t0);
        let now = t0 + 2.0 * 60.0 * 60_000.0;

        // A snapshot from before the failure proves nothing.
        assert!(!ledger.reconcile_with_limit_entry(
            "claude",
            "line",
            &healthy_snapshot(t0 - 1_000.0),
            now
        ));
        assert!(
            ledger
                .evaluate_route("claude", "line", None, now)
                .hard_blocked
        );

        // A healthy snapshot after the failure but more than a day old is stale.
        let late = t0 + 3.0 * DAY;
        assert!(!ledger.reconcile_with_limit_entry(
            "claude",
            "line",
            &healthy_snapshot(t0 + 60_000.0),
            late
        ));
        assert!(
            ledger
                .evaluate_route("claude", "line", None, late)
                .hard_blocked
        );

        // An exhausted account is not evidence of recovery.
        let exhausted = json!({ "fetchedAt": now, "status": "exhausted" });
        assert!(!ledger.reconcile_with_limit_entry("claude", "line", &exhausted, now));
        assert!(
            ledger
                .evaluate_route("claude", "line", None, now)
                .hard_blocked
        );

        // Fresh, healthy and newer than the failure: released.
        assert!(ledger.reconcile_with_limit_entry(
            "claude",
            "line",
            &healthy_snapshot(now - 1_000.0),
            now
        ));
        let released = ledger.evaluate_route("claude", "line", None, now + 1_000.0);
        assert!(!released.hard_blocked, "{released:?}");
        assert_eq!(released.state, "healthy");
    }

    #[test]
    fn a_healthy_refresh_also_releases_a_blocked_model_but_a_success_or_clear_works_too() {
        let t0 = 1_760_000_000_000.0;
        let now = t0 + 60_000.0 * 30.0;

        let mut by_refresh = RouteHealthLedger::default();
        fail(&mut by_refresh, 404, "model not found", Some("m-1"), t0);
        assert!(
            by_refresh
                .evaluate_route("claude", "line", Some("m-1"), now)
                .hard_blocked
        );
        assert!(by_refresh.reconcile_with_limit_entry(
            "claude",
            "line",
            &healthy_snapshot(now - 5_000.0),
            now
        ));
        assert!(
            !by_refresh
                .evaluate_route("claude", "line", Some("m-1"), now)
                .hard_blocked
        );

        let mut by_success = RouteHealthLedger::default();
        fail(&mut by_success, 401, "invalid api key", None, t0);
        assert!(by_success.record_success("claude", "line", None, now));
        assert!(
            !by_success
                .evaluate_route("claude", "line", None, now)
                .hard_blocked
        );

        let mut by_clear = RouteHealthLedger::default();
        fail(&mut by_clear, 402, "insufficient balance", None, t0);
        assert_eq!(by_clear.clear(Some("claude"), Some("line")), 1);
        assert!(
            !by_clear
                .evaluate_route("claude", "line", None, now)
                .hard_blocked
        );
    }

    /// The model layer blocks one model only; the other models of the line stay usable.
    #[test]
    fn a_blocked_model_does_not_block_its_siblings_and_layers_combine_to_blocked() {
        let t0 = 1_760_000_000_000.0;
        let now = t0 + 10.0 * 60_000.0;
        let mut ledger = RouteHealthLedger::default();
        fail(&mut ledger, 404, "model not found", Some("m-bad"), t0);
        assert!(
            ledger
                .evaluate_route("claude", "line", Some("m-bad"), now)
                .hard_blocked
        );
        assert!(
            !ledger
                .evaluate_route("claude", "line", Some("m-good"), now)
                .hard_blocked
        );

        // The line is in a half-open probe, the model is blocked: blocked wins even
        // though the probe's penalty is the smaller one.
        let mut mixed = RouteHealthLedger::default();
        fail(&mut mixed, 503, "bad gateway", None, t0);
        fail(&mut mixed, 404, "model not found", Some("m-bad"), t0);
        let signal =
            mixed.evaluate_route("claude", "line", Some("m-bad"), t0 + 90_000.0 + 10_000.0);
        assert!(signal.hard_blocked, "{signal:?}");

        // The line is blocked and the model is merely cooling: still blocked.
        let mut other = RouteHealthLedger::default();
        fail(&mut other, 401, "invalid api key", None, t0);
        fail(&mut other, 503, "bad gateway", Some("m-1"), t0);
        let signal = other.evaluate_route("claude", "line", Some("m-1"), t0 + 5_000.0);
        assert!(signal.hard_blocked, "{signal:?}");
    }

    /// 128 records is a cap, and it must drop what time heals before a block that is
    /// waiting for evidence.
    #[test]
    fn blocked_models_lists_only_the_models_a_model_record_blocks() {
        let t0 = 1_760_000_000_000.0;
        let now = t0 + 60_000.0;
        let models: Vec<String> = ["ark-code-latest", "deepseek-v4-pro", "glm-5.2"]
            .iter()
            .map(|m| m.to_string())
            .collect();
        let dir =
            std::env::temp_dir().join(format!("multicc-blocked-models-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let report = |status, message: &str, model: Option<&str>| FaultReport {
            cli: "claude".to_string(),
            provider_id: "line".to_string(),
            model: model.map(str::to_string),
            http_status: Some(status),
            message: Some(message.to_string()),
            ..Default::default()
        };
        // Nothing recorded: nothing blocked.
        assert!(blocked_models(Some(&dir), "claude", "line", &models, now).is_empty());
        // A 404 on one model blocks that model and not its siblings.
        record_failure(
            Some(&dir),
            &report(404, "model not found", Some("ark-code-latest")),
            t0,
        );
        assert_eq!(
            blocked_models(Some(&dir), "claude", "line", &models, now),
            vec!["ark-code-latest".to_string()]
        );
        // A line-level block is the line's business: it is not repeated per model.
        record_failure(Some(&dir), &report(401, "invalid api key", None), t0);
        assert!(blocked_models(Some(&dir), "claude", "line", &models, now).is_empty());
        assert!(evaluate_route(Some(&dir), "claude", "line", None, now).hard_blocked);
        // Another line is untouched.
        assert!(blocked_models(Some(&dir), "claude", "other", &models, now).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_record_cap_never_evicts_a_block_waiting_for_evidence() {
        let t0 = 1_760_000_000_000.0;
        let mut ledger = RouteHealthLedger::default();
        fail(&mut ledger, 402, "insufficient balance", None, t0);
        for i in 0..(MAX_RECORDS + 20) {
            ledger.record_failure(
                &FaultReport {
                    cli: "claude".to_string(),
                    provider_id: format!("noise-{i}"),
                    http_status: Some(503),
                    ..Default::default()
                },
                t0 + 1_000.0 + i as f64,
            );
        }
        assert!(ledger.records.len() <= MAX_RECORDS);
        assert!(
            ledger
                .evaluate_route("claude", "line", None, t0 + 5_000.0)
                .hard_blocked
        );
    }

    #[test]
    fn subscription_expired_400_is_quota_not_transient() {
        // 火山 CodingPlan 的真实 400 正文：账号没有有效订阅/订阅过期。
        // 这属于账号付费状态问题，不能被归成 provider 级瞬时波动。
        let expired = analyze_fault(&FaultReport {
            cli: "claude".to_string(),
            provider_id: "84b04302000000000000000000000000".to_string(),
            model: Some("ark-code-latest".to_string()),
            http_status: Some(400),
            message: Some(
                "HTTP 400: Your account (2100000001) does not have a valid CodingPlan subscription, or your subscription has expired."
                    .to_string(),
            ),
            ..Default::default()
        });
        assert_ne!(expired.kind, FaultKind::TransientUpstream);
        assert_eq!(expired.kind, FaultKind::QuotaExhausted);
        assert_eq!(expired.scope, "provider");
        assert!(expired.penalize);

        // `token expired` 不能被订阅匹配吞掉，仍是凭据异常。
        let token_expired = analyze_fault(&FaultReport {
            cli: "claude".to_string(),
            provider_id: "p1".to_string(),
            http_status: Some(401),
            message: Some("token expired".to_string()),
            ..Default::default()
        });
        assert_eq!(token_expired.kind, FaultKind::AuthError);
    }

    #[test]
    fn sibling_provider_shares_model_cooldown_only_within_same_upstream_and_model() {
        let mut ledger = RouteHealthLedger::default();
        let t0 = 1_760_000_000_000.0;
        let upstream_a = "https://ark.cn-beijing.volces.com/api/coding";
        let upstream_b_same = "https://ark.cn-beijing.volces.com/api/agent";
        let upstream_other = "https://api.example.com/v1";

        // A 线路 404 model_unsupported，记录带上游 host。
        let analysis = ledger.record_failure_with_upstream(
            &FaultReport {
                cli: "claude".to_string(),
                provider_id: "provider-a".to_string(),
                provider_name: Some("火山 Codingplan".to_string()),
                model: Some("ark-code-latest".to_string()),
                http_status: Some(404),
                message: Some(
                    "HTTP 404: There's an issue with the selected model (ark-code-latest)"
                        .to_string(),
                ),
                ..Default::default()
            },
            Some(upstream_a),
            t0,
        );
        assert_eq!(analysis.kind, FaultKind::ModelUnsupported);
        assert_eq!(analysis.scope, "model");
        // 落盘/内存记录里只保留归一化 host，不含路径或凭据。
        assert_eq!(
            ledger
                .records
                .get(&model_key("claude", "provider-a", "ark-code-latest"))
                .and_then(|r| r.upstream.as_deref()),
            Some("ark.cn-beijing.volces.com")
        );

        // B 线路（同上游 host、同模型）共享 model 级冷却。
        let b_same = ledger.evaluate_route_with_upstream(
            "claude",
            "provider-b",
            Some(upstream_b_same),
            Some("ark-code-latest"),
            t0 + 1_000.0,
        );
        assert_eq!(b_same.state, "cooling_down");
        assert_eq!(b_same.fault_kind, Some(FaultKind::ModelUnsupported));

        // B 线路的其他模型不受影响。
        let b_other_model = ledger.evaluate_route_with_upstream(
            "claude",
            "provider-b",
            Some(upstream_b_same),
            Some("ark-code-flash"),
            t0 + 1_000.0,
        );
        assert_eq!(b_other_model.state, "healthy");

        // 另一个上游的同名模型不受影响。
        let b_other_upstream = ledger.evaluate_route_with_upstream(
            "claude",
            "provider-b",
            Some(upstream_other),
            Some("ark-code-latest"),
            t0 + 1_000.0,
        );
        assert_eq!(b_other_upstream.state, "healthy");

        // provider 级记录（额度/账号状态）不向兄弟线路扩散。
        let quota = ledger.record_failure(
            &FaultReport {
                cli: "claude".to_string(),
                provider_id: "provider-c".to_string(),
                model: Some("some-model".to_string()),
                http_status: Some(402),
                message: Some("余额不足".to_string()),
                ..Default::default()
            },
            t0,
        );
        assert_eq!(quota.kind, FaultKind::QuotaExhausted);
        assert_eq!(quota.scope, "provider");
        let b_provider_scope = ledger.evaluate_route_with_upstream(
            "claude",
            "provider-b",
            Some(upstream_b_same),
            Some("some-model"),
            t0 + 1_000.0,
        );
        assert_eq!(b_provider_scope.state, "healthy");
    }

    #[test]
    fn cli_fault_only_affects_that_cli_and_request_side_faults_never_penalize() {
        let mut ledger = RouteHealthLedger::default();
        let t0 = 1_760_000_000_000.0;

        // 用户主动取消或上下文超限不惩罚线路
        let req_side = ledger.record_failure(
            &FaultReport {
                cli: "claude".to_string(),
                provider_id: "p1".to_string(),
                category: Some("context_token_limit".to_string()),
                ..Default::default()
            },
            t0,
        );
        assert_eq!(req_side.kind, FaultKind::RequestSide);
        assert!(!req_side.penalize);
        assert_eq!(
            ledger
                .evaluate_route("claude", "p1", None, t0 + 1000.0)
                .state,
            "healthy"
        );

        // Codex CLI 启动异常只降权 codex 车道，不影响 claude 车道
        let cli_err = ledger.record_failure(
            &FaultReport {
                cli: "codex".to_string(),
                provider_id: "p-shared".to_string(),
                category: Some("adapter_configuration".to_string()),
                message: Some("failed to spawn codex binary".to_string()),
                ..Default::default()
            },
            t0,
        );
        assert_eq!(cli_err.kind, FaultKind::CliRuntimeError);
        assert_eq!(
            ledger
                .evaluate_route("codex", "p-shared", None, t0 + 10_000.0)
                .state,
            "cooling_down"
        );
        assert_eq!(
            ledger
                .evaluate_route("claude", "p-shared", None, t0 + 10_000.0)
                .state,
            "healthy"
        );
    }

    #[test]
    fn http_400_model_unsupported_1211_and_prompt_too_long_are_classified_accurately() {
        let by_code = analyze_fault(&FaultReport {
            cli: "claude".to_string(),
            provider_id: "zhipu".to_string(),
            model: Some("glm-missing".to_string()),
            http_status: Some(400),
            code: Some("1211".to_string()),
            message: Some("HTTP 400: bad request".to_string()),
            ..Default::default()
        });
        assert_eq!(by_code.kind, FaultKind::ModelUnsupported);
        assert_eq!(by_code.scope, "model");
        assert!(by_code.penalize);

        let by_msg = analyze_fault(&FaultReport {
            cli: "claude".to_string(),
            provider_id: "zhipu".to_string(),
            model: Some("glm-missing".to_string()),
            http_status: Some(400),
            message: Some("HTTP 400: [1211][模型不存在]".to_string()),
            ..Default::default()
        });
        assert_eq!(by_msg.kind, FaultKind::ModelUnsupported);
        assert_eq!(by_msg.scope, "model");
        assert!(by_msg.penalize);

        let unknown_model = analyze_fault(&FaultReport {
            cli: "claude".to_string(),
            provider_id: "relay".to_string(),
            model: Some("claude-unknown".to_string()),
            http_status: Some(400),
            message: Some("HTTP 400: Unknown model claude-unknown".to_string()),
            ..Default::default()
        });
        assert_eq!(unknown_model.kind, FaultKind::ModelUnsupported);
        assert_eq!(unknown_model.scope, "model");

        let prompt_too_long = analyze_fault(&FaultReport {
            cli: "claude".to_string(),
            provider_id: "p1".to_string(),
            model: Some("claude-sonnet-4".to_string()),
            http_status: Some(400),
            message: Some(
                "HTTP 400: prompt is too long: 210000 tokens > 200000 maximum".to_string(),
            ),
            ..Default::default()
        });
        assert_eq!(prompt_too_long.kind, FaultKind::RequestSide);
        assert_eq!(prompt_too_long.scope, "none");
        assert!(!prompt_too_long.penalize);

        let context_window = analyze_fault(&FaultReport {
            cli: "claude".to_string(),
            provider_id: "p1".to_string(),
            http_status: Some(400),
            message: Some("HTTP 400: exceeds context window".to_string()),
            ..Default::default()
        });
        assert_eq!(context_window.kind, FaultKind::RequestSide);
        assert!(!context_window.penalize);
    }
}
