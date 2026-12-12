//! 全局自动 Provider 配置归一化与候选池构建内核。
//!
//! 持久化在 `provider-defaults.json` 的 `globalAuto` 字段下，与原有的
//! `claude` / `codex` / `subagent` 键完全正交兼容：
//! * `strategy: "smart"` —— 基于智能水平表 + 任务难度 + 额度健康度自动选模型与强度（本期主线）；
//! * `strategy: "sequential"` —— 按顺序失败切换（预留接口与数据结构，便于后续无缝扩展）。
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;

use crate::smart_routing;

/// 仅借用别家 provider 协议的 CLI（无独立托管池），智能切换中只保留主 CLI 配原始 provider。
const BORROWED_ONLY_CLIS: [&str; 2] = ["zcode", "kimi"];
pub const DEFAULT_REEVAL_INTERVAL_MS: u64 = 24 * 60 * 60 * 1000;
const MAX_REEVAL_INTERVAL_MS: u64 = 30 * 24 * 60 * 60 * 1000;
pub const DEFAULT_AUX_TIMEOUT_MS: u64 = 2_500;
const MIN_AUX_TIMEOUT_MS: u64 = 500;
const MAX_AUX_TIMEOUT_MS: u64 = 10_000;
const ALLOWED_STRATEGIES: [&str; 2] = ["smart", "sequential"];
const ALLOWED_SCOPES: [&str; 3] = ["all_available", "preset", "selected"];
const ALLOWED_PREFERENCES: [&str; 3] = ["quality", "balanced", "quota_saver"];
const ALLOWED_EVALUATORS: [&str; 2] = ["aux", "local"];

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GlobalSmartOptions {
    #[serde(default = "default_preference")]
    pub preference: String,
    /// 智能任务评估来源：`aux`（默认，Aux 辅助模型优先、本地规则兜底）或 `local`（仅本地多语言规则）。
    #[serde(default = "default_evaluator")]
    pub evaluator: String,
    /// Aux 语义判定超时上限（毫秒），默认 2500ms，超时立即回退本地规则。
    #[serde(default = "default_aux_timeout_ms")]
    pub aux_timeout_ms: u64,
    #[serde(default = "default_true")]
    pub allow_auto_effort: bool,
    #[serde(default = "default_true")]
    pub prefer_max_quota: bool,
    #[serde(default = "default_true")]
    pub sticky: bool,
    /// 任务中重新触发智能判定的缓存保留间隔（毫秒），默认 24 小时；0 表示每轮重评。
    #[serde(default = "default_reeval_interval_ms")]
    pub reeval_interval_ms: u64,
    /// 用户自定义路由规则（自然语言，如「优先用完中转站额度」），仅在 Aux 判定时并入提示词。
    #[serde(default)]
    pub custom_rules: String,
}

impl Default for GlobalSmartOptions {
    fn default() -> Self {
        Self {
            preference: default_preference(),
            evaluator: default_evaluator(),
            aux_timeout_ms: DEFAULT_AUX_TIMEOUT_MS,
            allow_auto_effort: true,
            prefer_max_quota: true,
            sticky: true,
            reeval_interval_ms: DEFAULT_REEVAL_INTERVAL_MS,
            custom_rules: String::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GlobalSequentialOptions {
    #[serde(default)]
    pub order: Vec<String>,
    #[serde(default = "default_true")]
    pub sticky: bool,
    #[serde(default = "default_true")]
    pub prefer_max_quota: bool,
}

impl Default for GlobalSequentialOptions {
    fn default() -> Self {
        Self {
            order: Vec::new(),
            sticky: true,
            prefer_max_quota: true,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GlobalAutoConfig {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_strategy")]
    pub strategy: String,
    #[serde(default = "default_scope")]
    pub scope: String,
    #[serde(default)]
    pub preset_id: Option<String>,
    #[serde(default)]
    pub allowed_clis: Vec<String>,
    #[serde(default)]
    pub excluded_providers: Vec<String>,
    #[serde(default)]
    pub selected_providers: Vec<String>,
    #[serde(default = "default_true")]
    pub allow_cross_cli: bool,
    /// Lines are lines: official and third-party providers take part in the
    /// same pool by default. `false` opts back into keeping only one trust
    /// domain. The session-level pool has the same switch and the web dialog
    /// already turns it on for a mixed pool.
    #[serde(default = "default_true")]
    pub allow_cross_trust: bool,
    #[serde(default)]
    pub smart: GlobalSmartOptions,
    #[serde(default)]
    pub sequential: GlobalSequentialOptions,
}

impl Default for GlobalAutoConfig {
    fn default() -> Self {
        Self {
            version: 1,
            enabled: false,
            strategy: default_strategy(),
            scope: default_scope(),
            preset_id: None,
            allowed_clis: Vec::new(),
            excluded_providers: Vec::new(),
            selected_providers: Vec::new(),
            allow_cross_cli: true,
            allow_cross_trust: true,
            smart: GlobalSmartOptions::default(),
            sequential: GlobalSequentialOptions::default(),
        }
    }
}

fn default_version() -> u32 {
    1
}
fn default_true() -> bool {
    true
}
fn default_strategy() -> String {
    "smart".to_string()
}
fn default_scope() -> String {
    "all_available".to_string()
}
fn default_preference() -> String {
    "balanced".to_string()
}
fn default_evaluator() -> String {
    "aux".to_string()
}
fn default_aux_timeout_ms() -> u64 {
    DEFAULT_AUX_TIMEOUT_MS
}
fn default_reeval_interval_ms() -> u64 {
    DEFAULT_REEVAL_INTERVAL_MS
}

fn clean_list(raw: Option<&Value>, lowercase: bool) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    if let Some(items) = raw.and_then(Value::as_array) {
        // 不设条数上限（2026-12-08 起，与会话级归一化一致）；trim/去重/长度过滤保留。
        for item in items.iter() {
            if let Some(text) = item
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.len() <= 180)
            {
                let normalized = if lowercase {
                    text.to_ascii_lowercase()
                } else {
                    text.to_string()
                };
                if seen.insert(normalized.clone()) {
                    out.push(normalized);
                }
            }
        }
    }
    out
}

/// 严格校验并归一化全局自动 Provider 配置（拒绝未知策略/越界字段，永不保存密钥）。
pub fn normalize(raw: &Value) -> Result<GlobalAutoConfig, String> {
    if raw.is_null() {
        return Ok(GlobalAutoConfig::default());
    }
    let Some(obj) = raw.as_object() else {
        return Err("globalAuto 配置必须是 JSON 对象".to_string());
    };
    let enabled = obj.get("enabled").and_then(Value::as_bool).unwrap_or(false);
    let strategy = obj
        .get("strategy")
        .and_then(Value::as_str)
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(default_strategy);
    if !ALLOWED_STRATEGIES.contains(&strategy.as_str()) {
        return Err(format!(
            "不支持的全局自动策略：{strategy}（仅支持 smart / sequential）"
        ));
    }
    let scope = obj
        .get("scope")
        .and_then(Value::as_str)
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(default_scope);
    if !ALLOWED_SCOPES.contains(&scope.as_str()) {
        return Err(format!("不支持的全局候选范围：{scope}"));
    }
    let preset_id = obj
        .get("presetId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .map(str::to_string);
    if enabled && scope == "preset" && preset_id.is_none() {
        return Err("选择「引用预设」时必须指定 presetId".to_string());
    }
    let allowed_clis = clean_list(obj.get("allowedClis"), true);
    let excluded_providers = clean_list(obj.get("excludedProviders"), false);
    let selected_providers = clean_list(obj.get("selectedProviders"), false);
    let allow_cross_cli = obj
        .get("allowCrossCli")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let allow_cross_trust = obj
        .get("allowCrossTrust")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    let smart_obj = obj.get("smart").and_then(Value::as_object);
    let preference = smart_obj
        .and_then(|s| s.get("preference"))
        .and_then(Value::as_str)
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(default_preference);
    if !ALLOWED_PREFERENCES.contains(&preference.as_str()) {
        return Err(format!("不支持的智能偏好：{preference}"));
    }
    let reeval_interval_ms = match smart_obj.and_then(|s| s.get("reevalIntervalMs")) {
        None | Some(Value::Null) => DEFAULT_REEVAL_INTERVAL_MS,
        Some(v) => {
            let Some(ms) = v.as_u64() else {
                return Err("smart.reevalIntervalMs 必须是非负整数（毫秒）".to_string());
            };
            if ms > MAX_REEVAL_INTERVAL_MS {
                return Err("smart.reevalIntervalMs 不能超过 30 天".to_string());
            }
            ms
        }
    };
    let evaluator = smart_obj
        .and_then(|s| s.get("evaluator"))
        .and_then(Value::as_str)
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(default_evaluator);
    if !ALLOWED_EVALUATORS.contains(&evaluator.as_str()) {
        return Err(format!(
            "不支持的智能判定来源：{evaluator}（仅支持 aux / local）"
        ));
    }
    let aux_timeout_ms = match smart_obj.and_then(|s| s.get("auxTimeoutMs")) {
        None | Some(Value::Null) => DEFAULT_AUX_TIMEOUT_MS,
        Some(v) => {
            let Some(ms) = v.as_u64() else {
                return Err("smart.auxTimeoutMs 必须是正整数（毫秒）".to_string());
            };
            if !(MIN_AUX_TIMEOUT_MS..=MAX_AUX_TIMEOUT_MS).contains(&ms) {
                return Err("smart.auxTimeoutMs 必须在 500 到 10000 毫秒之间".to_string());
            }
            ms
        }
    };
    let custom_rules = match smart_obj.and_then(|s| s.get("customRules")) {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => {
            let text = text.trim();
            if text.chars().count() > smart_routing::MAX_CUSTOM_RULES_CHARS {
                return Err(format!(
                    "smart.customRules 不能超过 {} 个字符",
                    smart_routing::MAX_CUSTOM_RULES_CHARS
                ));
            }
            text.to_string()
        }
        Some(_) => return Err("smart.customRules 必须是字符串".to_string()),
    };
    let smart = GlobalSmartOptions {
        custom_rules,
        preference,
        evaluator,
        aux_timeout_ms,
        allow_auto_effort: smart_obj
            .and_then(|s| s.get("allowAutoEffort"))
            .and_then(Value::as_bool)
            .unwrap_or(true),
        prefer_max_quota: smart_obj
            .and_then(|s| s.get("preferMaxQuota"))
            .and_then(Value::as_bool)
            .unwrap_or(true),
        sticky: smart_obj
            .and_then(|s| s.get("sticky"))
            .and_then(Value::as_bool)
            .unwrap_or(true),
        reeval_interval_ms,
    };

    let seq_obj = obj.get("sequential").and_then(Value::as_object);
    let sequential = GlobalSequentialOptions {
        order: clean_list(seq_obj.and_then(|s| s.get("order")), false),
        sticky: seq_obj
            .and_then(|s| s.get("sticky"))
            .and_then(Value::as_bool)
            .unwrap_or(true),
        prefer_max_quota: seq_obj
            .and_then(|s| s.get("preferMaxQuota"))
            .and_then(Value::as_bool)
            .unwrap_or(true),
    };

    Ok(GlobalAutoConfig {
        version: 1,
        enabled,
        strategy,
        scope,
        preset_id,
        allowed_clis,
        excluded_providers,
        selected_providers,
        allow_cross_cli,
        allow_cross_trust,
        smart,
        sequential,
    })
}

/// The smart policy the built-in 「全局智能」 preset stands for, including
/// whatever the user saved on it (exclusions, custom routing rules, preference,
/// re-evaluation interval…). Callers pass the merged preset from
/// `run_config_presets::official_preset_with_override`.
///
/// Without this, every path that resolves the official preset by name would
/// fall back to `GlobalAutoConfig::default()` and silently drop the user's
/// exclusions and custom rules — the preset's whole point.
pub fn config_for_official_preset(preset: &Value) -> GlobalAutoConfig {
    let mut smart = serde_json::Map::new();
    for (target, source) in [
        ("preference", "smartPreference"),
        ("allowAutoEffort", "allowAutoEffort"),
        ("preferMaxQuota", "preferMaxQuota"),
        ("reevalIntervalMs", "reevalIntervalMs"),
        ("sticky", "sticky"),
        ("customRules", "customRules"),
    ] {
        if let Some(value) = preset.get(source) {
            smart.insert(target.to_owned(), value.clone());
        }
    }
    // Presets also offer `jev`, which the global policy has no equivalent for:
    // leave it unset so the default (`aux`) applies instead of failing.
    if let Some(evaluator) = preset
        .get("evaluator")
        .and_then(Value::as_str)
        .filter(|name| ALLOWED_EVALUATORS.contains(name))
    {
        smart.insert("evaluator".to_owned(), json!(evaluator));
    }
    let raw = json!({
        "enabled": true,
        "strategy": "smart",
        "scope": "all_available",
        "excludedProviders": preset.get("excludedProviders").cloned().unwrap_or_else(|| json!([])),
        "smart": Value::Object(smart),
    });
    normalize(&raw).unwrap_or(GlobalAutoConfig {
        enabled: true,
        strategy: "smart".to_owned(),
        ..GlobalAutoConfig::default()
    })
}

fn provider_cli(provider: &Value) -> String {
    match provider["appType"].as_str() {
        Some("codex") => "codex".to_string(),
        Some(other) if !other.is_empty() => other.to_string(),
        _ => "claude".to_string(),
    }
}

/// The `globalAuto` policy with the 「全局智能」 preset's saved edits folded in.
///
/// There is exactly one 「全局智能」: whatever the user saved on the preset
/// (excluded lines, custom routing rules, preference, evaluator, re-evaluation
/// interval, auto effort, quota preference, stickiness) wins over the same keys
/// in `globalAuto`, and the pool is not split by trust domain. What only
/// `globalAuto` can express stays its own — whether unpinned sessions follow it
/// at all, the sequential strategy, scope / hand-picked lines, allowed CLIs,
/// cross-CLI switching and the Aux timeout.
pub fn normalize_with_official_preset(
    raw: &Value,
    preset: &Value,
) -> Result<GlobalAutoConfig, String> {
    let mut config = normalize(raw)?;
    let Some(preset) = preset.as_object() else {
        return Ok(config);
    };
    let take = |key: &str| preset.get(key).filter(|value| !value.is_null()).cloned();
    if let Some(Value::Array(excluded)) = take("excludedProviders") {
        config.excluded_providers = excluded
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
    }
    if let Some(Value::String(rules)) = take("customRules") {
        config.smart.custom_rules = rules.trim().to_owned();
    }
    // A preset may name `jev`, which the global policy has no slot for: an
    // unknown value is ignored rather than failing the whole config.
    let named = |key: &str, allowed: &[&str]| -> Option<String> {
        match take(key) {
            Some(Value::String(value)) => {
                let value = value.trim().to_ascii_lowercase();
                allowed.contains(&value.as_str()).then_some(value)
            }
            _ => None,
        }
    };
    if let Some(value) = named("smartPreference", &ALLOWED_PREFERENCES) {
        config.smart.preference = value;
    }
    if let Some(value) = named("evaluator", &ALLOWED_EVALUATORS) {
        config.smart.evaluator = value;
    }
    match take("reevalIntervalMs").and_then(|value| value.as_u64()) {
        Some(ms) if ms <= MAX_REEVAL_INTERVAL_MS => config.smart.reeval_interval_ms = ms,
        _ => {}
    }
    if let Some(value) = take("allowAutoEffort").and_then(|value| value.as_bool()) {
        config.smart.allow_auto_effort = value;
    }
    if let Some(value) = take("preferMaxQuota").and_then(|value| value.as_bool()) {
        config.smart.prefer_max_quota = value;
    }
    if let Some(value) = take("sticky").and_then(|value| value.as_bool()) {
        config.smart.sticky = value;
    }
    config.allow_cross_trust = true;
    Ok(config)
}

/// 根据全局自动策略和当前可用线路/预设，生成标准 `providerSelection`（供新会话或试算使用）。
///
/// * 若全局自动未开启，返回 `None`；
/// * 若可用候选少于 2 条（例如用户只配了 1 条线路），返回 `None`（由调用方平滑降级到静态默认，避免报错卡死）。
pub fn build_selection(
    config: &GlobalAutoConfig,
    providers: &[Value],
    presets: &[Value],
    home_cli: &str,
) -> Option<Value> {
    if !config.enabled {
        return None;
    }

    let excluded: HashSet<&str> = config
        .excluded_providers
        .iter()
        .map(String::as_str)
        .collect();
    let allowed_clis: HashSet<&str> = config.allowed_clis.iter().map(String::as_str).collect();
    let selected: HashSet<&str> = config
        .selected_providers
        .iter()
        .map(String::as_str)
        .collect();

    let mut candidates: Vec<Value> = Vec::new();

    if config.scope == "preset" {
        let preset_id = config.preset_id.as_deref()?;
        let preset = presets
            .iter()
            .find(|p| p["id"].as_str() == Some(preset_id))?;
        let existing_ids: HashSet<String> = providers
            .iter()
            .filter_map(|p| p["id"].as_str().map(str::to_string))
            .collect();
        if let Some(list) = preset["candidates"].as_array() {
            for row in list {
                let Some(pid) = row["providerId"].as_str().filter(|s| !s.is_empty()) else {
                    continue;
                };
                // 跳过已被删除的托管线路（原生线路如 `agy-native:agy` 保留）
                let is_native = pid.contains("-native:");
                if !is_native && !existing_ids.contains(pid) {
                    continue;
                }
                let cli = row["cli"].as_str().unwrap_or(home_cli).to_string();
                if !config.allow_cross_cli && cli != home_cli {
                    continue;
                }
                if !allowed_clis.is_empty() && !allowed_clis.contains(cli.as_str()) {
                    continue;
                }
                let composite = format!("{cli}:{pid}");
                if excluded.contains(pid) || excluded.contains(composite.as_str()) {
                    continue;
                }
                let mut item = json!({
                    "providerId": pid,
                    "cli": cli,
                    "model": row["model"].clone(),
                    "priority": (candidates.len() as i64) + 1,
                    "enabled": true,
                });
                if row["autoModel"] == true {
                    item["autoModel"] = json!(true);
                    item["model"] = Value::Null;
                }
                if let Some(eff) = row["effort"].as_str().filter(|s| !s.is_empty()) {
                    item["effort"] = json!(eff);
                } else if config.strategy == "smart" && config.smart.allow_auto_effort {
                    item["effort"] = json!("auto");
                }
                candidates.push(item);
            }
        }
    } else {
        let mut seen = HashSet::new();
        for p in providers {
            let Some(pid) = p["id"].as_str().filter(|s| !s.is_empty()) else {
                continue;
            };
            let cli = provider_cli(p);
            if config.strategy == "smart" && BORROWED_ONLY_CLIS.contains(&cli.as_str()) {
                continue;
            }
            if !config.allow_cross_cli && cli != home_cli {
                continue;
            }
            if !allowed_clis.is_empty() && !allowed_clis.contains(cli.as_str()) {
                continue;
            }
            let composite = format!("{cli}:{pid}");
            let chat_composite = if cli == "codex" {
                format!("codex-exp:{pid}")
            } else {
                composite.clone()
            };
            if excluded.contains(pid)
                || excluded.contains(composite.as_str())
                || excluded.contains(chat_composite.as_str())
            {
                continue;
            }
            if config.scope == "selected"
                && !selected.contains(pid)
                && !selected.contains(composite.as_str())
                && !selected.contains(chat_composite.as_str())
            {
                continue;
            }
            if !seen.insert(composite) {
                continue;
            }
            let mut item = json!({
                "providerId": pid,
                "cli": cli,
                "priority": (candidates.len() as i64) + 1,
                "enabled": true,
            });
            if config.strategy == "smart" {
                // 智能切换由 AI 根据模型与 effort 表统一决定模型与推理强度，不锁定具体模型
                item["autoModel"] = json!(true);
                item["model"] = Value::Null;
                if config.smart.allow_auto_effort {
                    item["effort"] = json!("auto");
                }
            } else {
                item["model"] = p["model"].clone();
            }
            candidates.push(item);
            // 智能池不设条数上限（2026-12-08 起，与会话级归一化一致）；非智能维持 12。
            if config.strategy != "smart" && candidates.len() >= 12 {
                break;
            }
        }
    }

    // 信任域过滤：仅当显式 allowCrossTrust=false 时才按第一条候选的信任域剔除
    // 混进来的另一类；默认官方与第三方同池。
    if !config.allow_cross_trust && candidates.len() >= 2 {
        let official_of = |pid: &str| -> Option<bool> {
            providers
                .iter()
                .find(|p| p["id"].as_str() == Some(pid))
                .map(|p| p["isOfficial"] == true)
        };
        if let Some(first_official) = candidates[0]["providerId"].as_str().and_then(official_of) {
            candidates.retain(|c| {
                c["providerId"]
                    .as_str()
                    .and_then(official_of)
                    .is_none_or(|is_off| is_off == first_official)
            });
            for (idx, c) in candidates.iter_mut().enumerate() {
                c["priority"] = json!((idx as i64) + 1);
            }
        }
    }

    if candidates.len() < 2 {
        return None;
    }

    let protocol = candidates
        .first()
        .and_then(|c| c["cli"].as_str())
        .map(|cli| {
            if cli.starts_with("codex") {
                "openai_responses"
            } else {
                "anthropic"
            }
        })
        .unwrap_or("anthropic");

    let mut selection = json!({
        "version": 1,
        "mode": "auto",
        "protocol": protocol,
        "candidates": candidates,
        "maxAttempts": candidates.len(),
        "sticky": if config.strategy == "smart" { config.smart.sticky } else { config.sequential.sticky },
        "preferMaxQuota": if config.strategy == "smart" { config.smart.prefer_max_quota } else { config.sequential.prefer_max_quota },
        "allowCrossTrust": config.allow_cross_trust,
        "cliSwitch": if config.strategy == "smart" && config.allow_cross_cli { "routing" } else { "failover" },
    });

    if config.strategy == "smart" {
        selection["routing"] = json!({
            "version": 1,
            "provider": "smart",
            "tiering": "intelligence",
            "evaluator": config.smart.evaluator,
            "auxTimeoutMs": config.smart.aux_timeout_ms,
            "preference": config.smart.preference,
            "allowAutoEffort": config.smart.allow_auto_effort,
            "reevalIntervalMs": config.smart.reeval_interval_ms,
            "onUnknown": "strong",
            "tiers": [],
            "escalation": {}
        });
        if !config.smart.custom_rules.is_empty() {
            selection["routing"]["customRules"] = json!(config.smart.custom_rules);
        }
    }
    if let Some(pid) = &config.preset_id {
        if config.scope == "preset" {
            selection["presetId"] = json!(pid);
        }
    }
    Some(selection)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_smart_and_reserved_sequential_modes() {
        let cfg = normalize(&json!({
            "enabled": true,
            "strategy": "smart",
            "scope": "all_available",
            "allowedClis": ["Claude", "codex", "claude"],
            "smart": { "preference": "quota_saver", "allowAutoEffort": true }
        }))
        .unwrap();
        assert!(cfg.enabled);
        assert_eq!(cfg.strategy, "smart");
        assert_eq!(cfg.allowed_clis, vec!["claude", "codex"]);
        assert_eq!(cfg.smart.preference, "quota_saver");

        let seq = normalize(&json!({
            "enabled": true,
            "strategy": "sequential",
            "sequential": { "order": ["p1", "p2"], "sticky": false }
        }))
        .unwrap();
        assert_eq!(seq.strategy, "sequential");
        assert_eq!(seq.sequential.order, vec!["p1", "p2"]);
        assert!(!seq.sequential.sticky);

        assert!(normalize(&json!({ "enabled": true, "strategy": "magic" })).is_err());
        assert!(normalize(&json!({ "enabled": true, "scope": "preset" })).is_err());
    }

    #[test]
    fn smart_custom_rules_roundtrip_and_validation() {
        let cfg = normalize(&json!({
            "enabled": true,
            "strategy": "smart",
            "smart": { "customRules": "  优先用完中转站额度  " }
        }))
        .unwrap();
        assert_eq!(cfg.smart.custom_rules, "优先用完中转站额度");
        let providers = vec![
            json!({ "id": "a", "appType": "claude", "isOfficial": true, "model": "claude-sonnet-4-6" }),
            json!({ "id": "b", "appType": "claude", "isOfficial": true, "model": "claude-opus-4-6" }),
        ];
        let sel = build_selection(&cfg, &providers, &[], "claude").unwrap();
        assert_eq!(sel["routing"]["customRules"], "优先用完中转站额度");

        let plain = normalize(&json!({ "enabled": true, "strategy": "smart" })).unwrap();
        assert_eq!(plain.smart.custom_rules, "");
        let sel = build_selection(&plain, &providers, &[], "claude").unwrap();
        assert!(sel["routing"].get("customRules").is_none());

        let too_long = "字".repeat(smart_routing::MAX_CUSTOM_RULES_CHARS + 1);
        assert!(
            normalize(&json!({ "enabled": true, "smart": { "customRules": too_long } })).is_err()
        );
        assert!(normalize(&json!({ "enabled": true, "smart": { "customRules": 5 } })).is_err());
    }

    /// One 「全局智能」: the preset's saved edits win over the same keys in
    /// `globalAuto`, which keeps only what the preset cannot express.
    #[test]
    fn official_preset_edits_override_the_legacy_global_auto_keys() {
        let merged = normalize_with_official_preset(
            &json!({
                "enabled": true,
                "strategy": "smart",
                "scope": "selected",
                "selectedProviders": ["keep-1"],
                "excludedProviders": ["legacy-excluded"],
                "smart": { "customRules": "旧规则", "preference": "quality" },
            }),
            &json!({
                "excludedProviders": ["claude:relay-1"],
                "customRules": "优先用完中转站额度",
                "smartPreference": "quota_saver",
                "evaluator": "local",
                "reevalIntervalMs": 0,
                "preferMaxQuota": false,
            }),
        )
        .unwrap();
        assert_eq!(
            merged.excluded_providers,
            vec!["claude:relay-1".to_string()]
        );
        assert_eq!(merged.smart.custom_rules, "优先用完中转站额度");
        assert_eq!(merged.smart.preference, "quota_saver");
        assert_eq!(merged.smart.evaluator, "local");
        assert_eq!(merged.smart.reeval_interval_ms, 0);
        assert!(!merged.smart.prefer_max_quota);
        assert!(merged.allow_cross_trust);
        // Untouched by the preset.
        assert_eq!(merged.scope, "selected");
        assert_eq!(merged.selected_providers, vec!["keep-1".to_string()]);
        assert!(merged.enabled);
        // An absent policy reads as the defaults.
        assert!(
            !normalize_with_official_preset(&Value::Null, &Value::Null)
                .unwrap()
                .enabled
        );
    }

    /// Lines are lines: official and third-party providers share one pool
    /// unless the user explicitly opts out.
    #[test]
    fn official_and_third_party_lines_share_the_pool_by_default() {
        let providers = vec![
            json!({ "id": "off", "appType": "claude", "isOfficial": true }),
            json!({ "id": "off-2", "appType": "claude", "isOfficial": true }),
            json!({ "id": "relay", "appType": "claude", "isOfficial": false }),
        ];
        let cfg = normalize(&json!({ "enabled": true, "strategy": "smart" })).unwrap();
        assert!(cfg.allow_cross_trust);
        let ids = |config: &GlobalAutoConfig| -> Vec<String> {
            build_selection(config, &providers, &[], "claude").unwrap()["candidates"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| c["providerId"].as_str().unwrap().to_string())
                .collect()
        };
        assert_eq!(ids(&cfg), ["off", "off-2", "relay"]);
        assert_eq!(
            build_selection(&cfg, &providers, &[], "claude").unwrap()["allowCrossTrust"],
            true
        );

        // Explicit opt-out keeps only the first candidate's trust domain.
        let strict = normalize(&json!({ "enabled": true, "allowCrossTrust": false })).unwrap();
        assert_eq!(ids(&strict), ["off", "off-2"]);
    }

    /// Resolving 「全局智能」 by name must route by the user's saved edits, not
    /// by bare defaults — otherwise their exclusions and custom rules are
    /// silently dropped on every dispatched task.
    #[test]
    fn official_preset_config_carries_the_users_edits() {
        let preset = crate::run_config_presets::official_preset_with_override(Some(&json!({
            "customRules": "优先用完中转站额度",
            "excludedProviders": ["claude:relay-1"],
            "smartPreference": "quota_saver",
            "reevalIntervalMs": 0,
            "preferMaxQuota": false,
        })));
        let cfg = config_for_official_preset(&preset);
        assert!(cfg.enabled && cfg.strategy == "smart" && cfg.scope == "all_available");
        assert_eq!(cfg.smart.custom_rules, "优先用完中转站额度");
        assert_eq!(cfg.smart.preference, "quota_saver");
        assert_eq!(cfg.smart.reeval_interval_ms, 0);
        assert!(!cfg.smart.prefer_max_quota);
        assert_eq!(cfg.excluded_providers, vec!["claude:relay-1".to_string()]);

        let providers = vec![
            json!({ "id": "relay-1", "appType": "claude", "isOfficial": false }),
            json!({ "id": "relay-2", "appType": "claude", "isOfficial": false }),
            json!({ "id": "relay-3", "appType": "claude", "isOfficial": false }),
        ];
        let sel = build_selection(&cfg, &providers, &[], "claude").unwrap();
        assert_eq!(sel["routing"]["customRules"], "优先用完中转站额度");
        let ids: Vec<&str> = sel["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["providerId"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["relay-2", "relay-3"], "excluded line must be gone");

        // Untouched preset = the previous bare-default behaviour.
        let plain =
            config_for_official_preset(&crate::run_config_presets::official_global_smart_preset());
        assert!(plain.smart.custom_rules.is_empty());
        assert!(plain.excluded_providers.is_empty());
        assert_eq!(plain.smart.preference, "balanced");

        // Presets also offer `evaluator: "jev"`, which the global policy has no
        // equivalent for: it must fall back to the default rather than fail.
        let jev = config_for_official_preset(&json!({ "evaluator": "jev" }));
        assert_eq!(jev.smart.evaluator, "aux");
        assert!(jev.enabled);
    }

    #[test]
    fn builds_smart_selection_respecting_trust_and_deleted_preset_lines() {
        let providers = vec![
            json!({ "id": "off-claude", "appType": "claude", "isOfficial": true, "model": "claude-opus-4-6", "modelOptions": ["claude-opus-4-6", "claude-sonnet-4-6"] }),
            json!({ "id": "off-codex", "appType": "codex", "isOfficial": true, "model": "gpt-5.4", "modelOptions": ["gpt-5.4", "gpt-5.4-mini"] }),
            json!({ "id": "relay-1", "appType": "claude", "isOfficial": false, "model": "claude-sonnet-4-6" }),
        ];
        let cfg = normalize(&json!({
            "enabled": true,
            "strategy": "smart",
            "allowCrossCli": true,
            "allowCrossTrust": false
        }))
        .unwrap();
        let sel = build_selection(&cfg, &providers, &[], "claude").unwrap();
        assert_eq!(sel["routing"]["provider"], "smart");
        assert_eq!(sel["routing"]["tiering"], "intelligence");
        assert_eq!(sel["candidates"].as_array().unwrap().len(), 2);
        assert!(sel["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["providerId"] != "relay-1"));

        // 引用预设时自动剔除已删除的线路
        let presets = vec![json!({
            "id": "p1",
            "candidates": [
                { "providerId": "gone-id", "cli": "claude" },
                { "providerId": "off-claude", "cli": "claude", "model": "claude-opus-4-6" },
                { "providerId": "off-codex", "cli": "codex", "model": "gpt-5.4" },
            ]
        })];
        let preset_cfg = normalize(&json!({
            "enabled": true,
            "strategy": "smart",
            "scope": "preset",
            "presetId": "p1",
            "allowCrossCli": true
        }))
        .unwrap();
        let psel = build_selection(&preset_cfg, &providers, &presets, "claude").unwrap();
        assert_eq!(psel["candidates"].as_array().unwrap().len(), 2);
        assert_eq!(psel["presetId"], "p1");
    }

    #[test]
    fn smart_mode_forces_auto_model_and_effort_excludes_lines_and_skips_borrowed_clis() {
        let providers = vec![
            json!({ "id": "p-claude", "appType": "claude", "isOfficial": true, "model": "claude-sonnet-4-6" }),
            json!({ "id": "p-codex", "appType": "codex", "isOfficial": true, "model": "gpt-5.4" }),
            json!({ "id": "p-excluded", "appType": "claude", "isOfficial": true, "model": "claude-haiku-4-5" }),
            json!({ "id": "p-zcode", "appType": "zcode", "isOfficial": true, "model": "gpt-5.4" }),
        ];
        let cfg = normalize(&json!({
            "enabled": true,
            "strategy": "smart",
            "scope": "all_available",
            "excludedProviders": ["claude:p-excluded"],
            "allowCrossCli": true,
            "allowCrossTrust": true,
        }))
        .unwrap();
        let sel = build_selection(&cfg, &providers, &[], "claude").unwrap();
        let cands = sel["candidates"].as_array().unwrap();
        assert_eq!(cands.len(), 2);
        assert_eq!(cands[0]["providerId"], "p-claude");
        assert_eq!(cands[0]["autoModel"], true);
        assert!(cands[0]["model"].is_null());
        assert_eq!(cands[0]["effort"], "auto");
        assert_eq!(cands[1]["providerId"], "p-codex");
        assert_eq!(cands[1]["autoModel"], true);
        assert_eq!(cands[1]["effort"], "auto");
    }
}
