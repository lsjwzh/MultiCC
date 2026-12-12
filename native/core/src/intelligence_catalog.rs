//! 模型智能水平表（Model Intelligence Catalog）。
//!
//! 随包编译一份权威快照，运行期由网关从 GitHub（Raw + jsDelivr 兜底）定期同步到
//! `<data_root>/catalogs/model-intelligence.json`，并通过单调递增 `revision`、
//! 文件锁和原子写保证并发安全与离线可用。用户可在独立文件
//! `<data_root>/catalogs/model-intelligence-overrides.json` 中为私有/自定义模型微调分数，
//! 远程同步永远不会覆盖该文件。
use crate::provider_store;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::Path;
use std::sync::{Arc, LazyLock, RwLock};

pub const MAX_BYTES: usize = 512 * 1024;
pub const SCHEMA_VERSION: u32 = 1;
const TIER_SUFFIXES: [&str; 6] = ["-ultra", "-xhigh", "-max", "-high", "-medium", "-low"];
/// `TIER_SUFFIXES` without the dash, in the same order: the effort-level names
/// the effort tables are keyed by.
const TIER_LEVELS: [&str; 6] = ["ultra", "xhigh", "max", "high", "medium", "low"];

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CatalogDefaults {
    pub unknown_model_score: f64,
    #[serde(default)]
    pub effort_delta: BTreeMap<String, f64>,
    #[serde(default)]
    pub effort_cost_multiplier: BTreeMap<String, f64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelAlias {
    pub pattern: String,
    pub target: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelProfile {
    #[serde(default)]
    pub family: String,
    /// Models that are the *same tier* and differ only by generation, e.g.
    /// `claude-opus-5-5` and `claude-opus-4-6` both carry `claude-opus`.
    /// Within one group the newest generation (highest `baseScore`) is the
    /// default pick; older ones stay selectable as a fallback. Leave unset
    /// when members would be different tiers (`gpt-5.4-pro` vs `gpt-5.4`) —
    /// grouping those would wrongly retire a whole tier.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tier_group: String,
    pub base_score: f64,
    #[serde(default)]
    pub domains: BTreeMap<String, f64>,
    #[serde(default)]
    pub effort_delta: BTreeMap<String, f64>,
    #[serde(default)]
    pub effort_cost_multiplier: BTreeMap<String, f64>,
    #[serde(default)]
    pub context_window: Option<u64>,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub relative_cost: Option<f64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IntelligenceCatalog {
    pub schema_version: u32,
    pub revision: u64,
    pub updated_at: String,
    pub defaults: CatalogDefaults,
    #[serde(default)]
    pub aliases: Vec<ModelAlias>,
    pub models: BTreeMap<String, ModelProfile>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LocalOverrides {
    #[serde(default = "default_override_version")]
    pub version: u32,
    #[serde(default)]
    pub models: BTreeMap<String, ModelProfile>,
}

fn default_override_version() -> u32 {
    1
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedModel {
    pub matched_key: Option<String>,
    pub match_kind: &'static str,
    pub profile: ModelProfile,
}

struct CompiledCatalog {
    catalog: Arc<IntelligenceCatalog>,
    compiled_aliases: Vec<(Regex, String)>,
    source: &'static str,
}

fn score_valid(score: f64) -> bool {
    score.is_finite() && (0.0..=100.0).contains(&score)
}

fn delta_valid(delta: f64) -> bool {
    delta.is_finite() && (-50.0..=50.0).contains(&delta)
}

fn multiplier_valid(value: f64) -> bool {
    value.is_finite() && value > 0.0 && value <= 20.0
}

fn validate_profile(profile: &ModelProfile) -> Result<(), &'static str> {
    if !score_valid(profile.base_score) {
        return Err("模型基准智能分越界");
    }
    if profile.domains.values().any(|v| !score_valid(*v)) {
        return Err("模型分领域智能分越界");
    }
    if profile.effort_delta.values().any(|v| !delta_valid(*v)) {
        return Err("模型强度增益越界");
    }
    if profile
        .effort_cost_multiplier
        .values()
        .any(|v| !multiplier_valid(*v))
    {
        return Err("模型强度消耗倍率无效");
    }
    if profile
        .relative_cost
        .is_some_and(|cost| !cost.is_finite() || cost < 0.0)
    {
        return Err("模型相对成本无效");
    }
    Ok(())
}

fn compile(
    catalog: IntelligenceCatalog,
    source: &'static str,
) -> Result<CompiledCatalog, &'static str> {
    if catalog.schema_version != SCHEMA_VERSION
        || catalog.revision == 0
        || catalog.updated_at.trim().is_empty()
        || catalog.models.is_empty()
    {
        return Err("不支持的智能水平表版本或空目录");
    }
    if !score_valid(catalog.defaults.unknown_model_score)
        || catalog
            .defaults
            .effort_delta
            .values()
            .any(|v| !delta_valid(*v))
        || catalog
            .defaults
            .effort_cost_multiplier
            .values()
            .any(|v| !multiplier_valid(*v))
    {
        return Err("智能水平表默认参数无效");
    }
    for (id, profile) in &catalog.models {
        if id.trim().is_empty() || id.len() > 160 {
            return Err("智能水平表包含非法模型 ID");
        }
        validate_profile(profile)?;
    }
    let mut compiled_aliases = Vec::with_capacity(catalog.aliases.len());
    for alias in &catalog.aliases {
        if alias.pattern.trim().is_empty()
            || alias.pattern.len() > 160
            || !catalog.models.contains_key(&alias.target)
        {
            return Err("智能水平表别名规则无效或指向不存在的模型");
        }
        let regex =
            Regex::new(&format!("(?i){}", alias.pattern)).map_err(|_| "智能水平表别名正则无效")?;
        compiled_aliases.push((regex, alias.target.clone()));
    }
    Ok(CompiledCatalog {
        catalog: Arc::new(catalog),
        compiled_aliases,
        source,
    })
}

pub fn parse(bytes: &[u8]) -> Result<IntelligenceCatalog, &'static str> {
    if bytes.len() > MAX_BYTES {
        return Err("智能水平表体积超限");
    }
    let catalog: IntelligenceCatalog =
        serde_json::from_slice(bytes).map_err(|_| "智能水平表 JSON 格式无效")?;
    let compiled = compile(catalog, "parsed")?;
    Ok((*compiled.catalog).clone())
}

static BUNDLED: LazyLock<Arc<CompiledCatalog>> = LazyLock::new(|| {
    let raw: IntelligenceCatalog =
        serde_json::from_slice(include_bytes!("model_intelligence.json"))
            .expect("bundled model_intelligence.json must parse");
    Arc::new(compile(raw, "bundled").expect("bundled model_intelligence.json must be valid"))
});

static ACTIVE: LazyLock<RwLock<Arc<CompiledCatalog>>> =
    LazyLock::new(|| RwLock::new(BUNDLED.clone()));

static OVERRIDES: LazyLock<RwLock<Arc<LocalOverrides>>> =
    LazyLock::new(|| RwLock::new(Arc::new(LocalOverrides::default())));

pub fn snapshot() -> Arc<IntelligenceCatalog> {
    ACTIVE.read().unwrap().catalog.clone()
}

pub fn active_source() -> &'static str {
    ACTIVE.read().unwrap().source
}

pub fn overrides_snapshot() -> Arc<LocalOverrides> {
    OVERRIDES.read().unwrap().clone()
}

fn activate(compiled: CompiledCatalog) {
    let mut active = ACTIVE.write().unwrap();
    if compiled.catalog.revision > active.catalog.revision {
        *active = Arc::new(compiled);
    }
}

fn read_cache(file: &Path) -> Result<Option<IntelligenceCatalog>, &'static str> {
    let handle = match File::open(file) {
        Ok(handle) => handle,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("读取智能水平表缓存失败"),
    };
    let mut bytes = Vec::new();
    handle
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "读取智能水平表缓存失败")?;
    parse(&bytes).map(Some)
}

pub fn reload(file: &Path) -> Result<(), &'static str> {
    if let Some(catalog) = read_cache(file)? {
        let compiled = compile(catalog, "cache")?;
        activate(compiled);
    }
    Ok(())
}

pub fn install(file: &Path, bytes: &[u8]) -> Result<bool, String> {
    let candidate = parse(bytes)?;
    if candidate.revision <= snapshot().revision {
        return Ok(false);
    }
    let _lock = provider_store::lock(file)?;
    if let Ok(Some(cached)) = read_cache(file) {
        if cached.revision >= candidate.revision {
            activate(compile(cached, "cache")?);
            return Ok(false);
        }
    }
    if candidate.revision > snapshot().revision {
        let value = serde_json::to_value(&candidate).map_err(|err| err.to_string())?;
        if serde_json::to_vec_pretty(&value)
            .map_err(|e| e.to_string())?
            .len()
            + 1
            > MAX_BYTES
        {
            return Err("智能水平表缓存过大".into());
        }
        provider_store::atomic_write(file, &value)?;
        activate(compile(candidate, "github")?);
        return Ok(true);
    }
    Ok(false)
}

pub fn parse_overrides(bytes: &[u8]) -> Result<LocalOverrides, &'static str> {
    if bytes.len() > MAX_BYTES {
        return Err("本地智能覆盖表体积超限");
    }
    let raw: LocalOverrides =
        serde_json::from_slice(bytes).map_err(|_| "本地智能覆盖表 JSON 格式无效")?;
    let mut normalized = BTreeMap::new();
    for (id, profile) in raw.models {
        let key = id.trim().to_ascii_lowercase();
        if key.is_empty() || key.len() > 160 {
            return Err("本地智能覆盖表包含非法模型 ID");
        }
        validate_profile(&profile)?;
        normalized.insert(key, profile);
    }
    Ok(LocalOverrides {
        version: 1,
        models: normalized,
    })
}

pub fn reload_overrides(file: &Path) -> Result<(), &'static str> {
    let handle = match File::open(file) {
        Ok(handle) => handle,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err("读取本地智能覆盖表失败"),
    };
    let mut bytes = Vec::new();
    handle
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "读取本地智能覆盖表失败")?;
    let overrides = parse_overrides(&bytes)?;
    *OVERRIDES.write().unwrap() = Arc::new(overrides);
    Ok(())
}

pub fn save_overrides(file: &Path, overrides: LocalOverrides) -> Result<LocalOverrides, String> {
    let raw_bytes = serde_json::to_vec(&overrides).map_err(|e| e.to_string())?;
    let validated = parse_overrides(&raw_bytes)?;
    let _lock = provider_store::lock(file)?;
    let value = serde_json::to_value(&validated).map_err(|e| e.to_string())?;
    provider_store::atomic_write(file, &value)?;
    *OVERRIDES.write().unwrap() = Arc::new(validated.clone());
    Ok(validated)
}

/// 剥离 vendor 前缀（如 `anthropic/`）、上下文窗口后缀（如 `[1m]`）、
/// 日期版本后缀（如 `-20251001`）以及 Agy 强度尾缀（如 `-high`）。
pub fn normalize_model_id(raw: &str) -> String {
    let mut s = raw.trim().to_ascii_lowercase();
    if let Some(bracket) = s.rfind('[') {
        if s.ends_with(']') {
            s = s[..bracket].trim_end().to_string();
        }
    }
    if let Some((_, tail)) = s.rsplit_once('/') {
        if !tail.is_empty() {
            s = tail.to_string();
        }
    }
    // 剥离尾部 8 位日期 `-20251001` 或 `@20251001`
    for sep in ['-', '@'] {
        if let Some((head, tail)) = s.rsplit_once(sep) {
            if tail.len() == 8 && tail.bytes().all(|b| b.is_ascii_digit()) && !head.is_empty() {
                s = head.to_string();
                break;
            }
        }
    }
    for suffix in TIER_SUFFIXES {
        if let Some(head) = s.strip_suffix(suffix) {
            if !head.is_empty() {
                s = head.to_string();
                break;
            }
        }
    }
    s
}

/// 解析模型智能画像（本地覆盖 → 精确匹配 → 归一化匹配 → 别名正则 → 家族前缀 → 默认兜底）。
pub fn resolve_model(model_id: &str) -> ResolvedModel {
    let trimmed = model_id.trim().to_ascii_lowercase();
    let normalized = normalize_model_id(&trimmed);

    // 1. 用户本地覆盖最高优先级
    let overrides = OVERRIDES.read().unwrap().clone();
    if !trimmed.is_empty() {
        if let Some(profile) = overrides.models.get(&trimmed) {
            return ResolvedModel {
                matched_key: Some(trimmed),
                match_kind: "override",
                profile: profile.clone(),
            };
        }
        if let Some(profile) = overrides.models.get(&normalized) {
            return ResolvedModel {
                matched_key: Some(normalized),
                match_kind: "override",
                profile: profile.clone(),
            };
        }
    }

    let active = ACTIVE.read().unwrap().clone();
    let models = &active.catalog.models;

    if !trimmed.is_empty() {
        // 2. 精确匹配
        if let Some(profile) = models.get(&trimmed) {
            return ResolvedModel {
                matched_key: Some(trimmed),
                match_kind: "exact",
                profile: profile.clone(),
            };
        }
        // 3. 归一化精确匹配
        if let Some(profile) = models.get(&normalized) {
            return ResolvedModel {
                matched_key: Some(normalized),
                match_kind: "normalized",
                profile: profile.clone(),
            };
        }
        // 4. 别名正则匹配（同时试原始串与去 vendor 前缀后的归一化串）
        for (regex, target) in &active.compiled_aliases {
            if regex.is_match(&trimmed) || regex.is_match(&normalized) {
                if let Some(profile) = models.get(target) {
                    return ResolvedModel {
                        matched_key: Some(target.clone()),
                        match_kind: "alias",
                        profile: profile.clone(),
                    };
                }
            }
        }
        // 5. 最长前缀家族匹配
        let mut best: Option<(&String, &ModelProfile)> = None;
        for (key, profile) in models {
            if normalized.starts_with(key)
                && normalized
                    .as_bytes()
                    .get(key.len())
                    .is_some_and(|b| matches!(b, b'-' | b'_' | b'.' | b':'))
                && best.is_none_or(|(prev, _)| key.len() > prev.len())
            {
                best = Some((key, profile));
            }
        }
        if let Some((key, profile)) = best {
            return ResolvedModel {
                matched_key: Some(key.clone()),
                match_kind: "prefix",
                profile: profile.clone(),
            };
        }
    }

    // 6. 未知模型兜底
    ResolvedModel {
        matched_key: None,
        match_kind: "unknown",
        profile: ModelProfile {
            family: String::new(),
            tier_group: String::new(),
            base_score: active.catalog.defaults.unknown_model_score,
            domains: BTreeMap::new(),
            effort_delta: BTreeMap::new(),
            effort_cost_multiplier: BTreeMap::new(),
            context_window: None,
            capabilities: Vec::new(),
            relative_cost: None,
        },
    }
}

/// 计算 `(model, effort, domain)` 的有效智能分（0..=100）。
pub fn effective_score(model_id: &str, effort: Option<&str>, domain: Option<&str>) -> f64 {
    let active = ACTIVE.read().unwrap().clone();
    let resolved = resolve_model(model_id);
    let base = domain
        .and_then(|d| resolved.profile.domains.get(d).copied())
        .unwrap_or(resolved.profile.base_score);
    let level = effort.unwrap_or("").trim().to_ascii_lowercase();
    let delta = if level.is_empty() {
        0.0
    } else {
        resolved
            .profile
            .effort_delta
            .get(&level)
            .or_else(|| active.catalog.defaults.effort_delta.get(&level))
            .copied()
            .unwrap_or(0.0)
    };
    (base + delta).clamp(0.0, 100.0)
}

/// 计算 `(model, effort)` 的相对额度消耗倍率（默认 medium=1.0）。
pub fn effort_cost_multiplier(model_id: &str, effort: Option<&str>) -> f64 {
    let active = ACTIVE.read().unwrap().clone();
    let resolved = resolve_model(model_id);
    let level = effort.unwrap_or("").trim().to_ascii_lowercase();
    if level.is_empty() {
        return 1.0;
    }
    resolved
        .profile
        .effort_cost_multiplier
        .get(&level)
        .or_else(|| active.catalog.defaults.effort_cost_multiplier.get(&level))
        .copied()
        .unwrap_or(1.0)
}

/// `(tier group, is the newest generation in it)` for a model, or `None` when
/// the model carries no tier group (then nothing is superseded).
///
/// "Newest" is the highest `baseScore` in the group, so a table that scores a
/// new generation at or above the one it replaces needs no extra bookkeeping.
pub fn tier_standing(model_id: &str) -> Option<(String, bool)> {
    let resolved = resolve_model(model_id);
    let group = resolved.profile.tier_group.trim().to_ascii_lowercase();
    if group.is_empty() {
        return None;
    }
    let active = ACTIVE.read().unwrap().clone();
    let best = active
        .catalog
        .models
        .values()
        .filter(|profile| profile.tier_group.trim().eq_ignore_ascii_case(&group))
        .map(|profile| profile.base_score)
        .fold(f64::NEG_INFINITY, f64::max);
    // Ties count as newest: a group whose members score identically has no
    // older generation to retire.
    Some((group, resolved.profile.base_score >= best))
}

/// The reasoning level a model id carries in its own name, when the id is just
/// `<base model>-<level>`: agy lists one concrete model per rung
/// ("gemini-4-neon-high") and takes no separate effort. `None` for ids without a
/// rung — and for anything else the normalizer may have stripped (vendor prefix,
/// date suffix), so `qwen3.7-max`-style names of other vendors are untouched
/// because callers only ask for the agy lane.
pub fn embedded_effort(model_id: &str) -> Option<&'static str> {
    let raw = model_id.trim().to_ascii_lowercase();
    let base = normalize_model_id(&raw);
    if raw == base {
        return None;
    }
    TIER_SUFFIXES
        .iter()
        .position(|suffix| raw.strip_suffix(suffix) == Some(base.as_str()))
        .map(|at| TIER_LEVELS[at])
}

pub fn supports_capability(model_id: &str, capability: &str) -> Option<bool> {
    let resolved = resolve_model(model_id);
    if resolved.match_kind == "unknown" || resolved.profile.capabilities.is_empty() {
        return None;
    }
    Some(
        resolved
            .profile
            .capabilities
            .iter()
            .any(|cap| cap.eq_ignore_ascii_case(capability)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_catalog_loads_and_matches_common_variants() {
        let snap = snapshot();
        assert_eq!(snap.schema_version, SCHEMA_VERSION);
        assert!(snap.revision >= 1);
        assert!(snap.models.len() >= 20);

        let exact = resolve_model("claude-opus-4-6");
        assert_eq!(exact.match_kind, "exact");
        assert!(exact.profile.base_score >= 90.0);

        let normalized = resolve_model("anthropic/claude-opus-4-6[1m]");
        assert_eq!(normalized.match_kind, "normalized");
        assert_eq!(normalized.matched_key.as_deref(), Some("claude-opus-4-6"));

        let dated = resolve_model("claude-haiku-4-5-20251001");
        assert_eq!(dated.match_kind, "normalized");
        assert_eq!(dated.matched_key.as_deref(), Some("claude-haiku-4-5"));

        let agy_tier = resolve_model("gemini-4-neon-high");
        assert_eq!(agy_tier.match_kind, "normalized");
        assert_eq!(agy_tier.matched_key.as_deref(), Some("gemini-4-neon"));

        let alias = resolve_model("gpt-5.4-codex-preview");
        assert_eq!(alias.match_kind, "alias");
        assert_eq!(alias.matched_key.as_deref(), Some("gpt-5.4"));

        let unknown = resolve_model("custom-private-llm-v9");
        assert_eq!(unknown.match_kind, "unknown");
        assert_eq!(
            unknown.profile.base_score,
            snap.defaults.unknown_model_score
        );
    }

    #[test]
    fn tier_groups_mark_generations_and_the_bare_tier_aliases_point_at_the_newest() {
        for (old_id, new_id) in [
            ("claude-opus-4-6", "claude-opus-5-5"),
            ("claude-sonnet-4-6", "claude-sonnet-5-5"),
            ("claude-haiku-4-5", "claude-haiku-5-5"),
            ("gpt-5.2-codex", "gpt-5.3-codex"),
        ] {
            let (old_group, old_is_newest) = tier_standing(old_id).expect("grouped");
            let (new_group, new_is_newest) = tier_standing(new_id).expect("grouped");
            assert_eq!(old_group, new_group);
            assert!(!old_is_newest, "{old_id}");
            assert!(new_is_newest, "{new_id}");
        }
        // The bare tier names a user types resolve to the newest generation.
        for (bare, newest) in [
            ("opus", "claude-opus-5-5"),
            ("sonnet", "claude-sonnet-5-5"),
            ("haiku", "claude-haiku-5-5"),
        ] {
            assert_eq!(
                resolve_model(bare).matched_key.as_deref(),
                Some(newest),
                "{bare}"
            );
        }
        // Unknown models and tiers that are not generations carry no group.
        assert!(tier_standing("some-unknown-model").is_none());

        // OpenAI names its tiers astra / sol / terra / luna; each has several
        // generations and only the newest one is "current".
        for (tier, newest, older) in [
            (
                "gpt-astra",
                "gpt-6.3-astra",
                vec!["gpt-6.2-astra", "gpt-6-astra", "gpt-5.5-pro", "gpt-5.4-pro"],
            ),
            (
                "gpt-sol",
                "gpt-6.2-sol",
                vec![
                    "gpt-6.1-sol",
                    "gpt-6-sol",
                    "gpt-5.6-sol",
                    "gpt-5.5",
                    "gpt-5.4",
                ],
            ),
            ("gpt-terra", "gpt-6.1-terra", vec!["gpt-5.6-terra"]),
            ("gpt-luna", "gpt-6-luna", vec!["gpt-5.6-luna"]),
            (
                "claude-opus",
                "claude-opus-5-5",
                vec![
                    "claude-opus-5",
                    "claude-opus-4-8",
                    "claude-opus-4-7",
                    "claude-opus-4-6",
                ],
            ),
            (
                "claude-sonnet",
                "claude-sonnet-5-5",
                vec!["claude-sonnet-5", "claude-sonnet-4-6"],
            ),
            (
                "claude-fable",
                "claude-fable-5-2",
                vec!["claude-fable-5-1", "claude-fable-5"],
            ),
            (
                "claude-mythos",
                "claude-mythos-5-2",
                vec!["claude-mythos-5-1", "claude-mythos-5"],
            ),
            ("grok", "grok-4.7", vec!["grok-4.6", "grok-4"]),
            ("minimax", "minimax-m4", vec!["minimax-m3"]),
        ] {
            assert_eq!(
                tier_standing(newest),
                Some((tier.to_string(), true)),
                "{newest}"
            );
            for id in older {
                assert_eq!(tier_standing(id), Some((tier.to_string(), false)), "{id}");
            }
        }

        // `claude-opus-5` and `claude-sonnet-5` are their own, older models: the
        // generic tier pattern must no longer fold them onto the .5 release.
        for (raw, expected) in [
            ("claude-opus-5", "claude-opus-5"),
            ("claude-opus-5-fast", "claude-opus-5"),
            ("claude-opus-5.5", "claude-opus-5-5"),
            ("claude-opus-5-5-fast", "claude-opus-5-5"),
            ("claude-opus-4.7", "claude-opus-4-7"),
            ("claude-opus-4-8-fast", "claude-opus-4-8"),
            ("claude-sonnet-5", "claude-sonnet-5"),
            ("claude-sonnet-5.5", "claude-sonnet-5-5"),
            ("claude-fable-5.2", "claude-fable-5-2"),
            ("claude-fable-latest", "claude-fable-5-2"),
        ] {
            assert_eq!(
                resolve_model(raw).matched_key.as_deref(),
                Some(expected),
                "{raw}"
            );
        }
        // Vendor prefixes, relay spellings and the -fast / -pro variants.
        for (raw, expected) in [
            ("openai/gpt-6.1-sol", "gpt-6.1-sol"),
            ("gpt-6-1-sol", "gpt-6.1-sol"),
            ("gpt-6.1-sol-pro", "gpt-6.1-sol"),
            ("gpt-6.2-sol-fast", "gpt-6.2-sol"),
            ("gpt-6-2-astra", "gpt-6.2-astra"),
            ("gpt-5-6-luna", "gpt-5.6-luna"),
            ("gpt-6-1-terra", "gpt-6.1-terra"),
            ("MiniMax-M4", "minimax-m4"),
            ("minimax/MiniMax-M4", "minimax-m4"),
            ("x-ai/grok-4.7", "grok-4.7"),
        ] {
            assert_eq!(
                resolve_model(raw).matched_key.as_deref(),
                Some(expected),
                "{raw}"
            );
        }
        // The cheaper Grok line is a tier of its own: it must not be retired as an
        // "older generation" of the frontier one.
        assert!(tier_standing("grok-4.5").is_none());
        assert!(tier_standing("grok-4.3").is_none());
    }

    #[test]
    fn embedded_effort_reads_the_rung_off_a_model_id() {
        for (raw, expected) in [
            ("gemini-4-neon-high", Some("high")),
            ("GEMINI-4-NEON-XHIGH", Some("xhigh")),
            ("claude-opus-5-5-low", Some("low")),
            ("gemini-4-neon-max", Some("max")),
            ("gemini-4-neon", None),
            ("", None),
            // A vendor prefix was stripped too: the id is not `<base>-<level>`.
            ("openai/gemini-4-neon-high", None),
        ] {
            assert_eq!(embedded_effort(raw), expected, "{raw}");
        }
    }

    /// Every model the official Codex catalog lists (cli 0.177, 2026-12) must be
    /// a known model: an unknown one scores as a mid-tier generic and loses to
    /// whichever older model happens to be in the table.
    #[test]
    fn every_listed_codex_model_is_known_to_the_catalog() {
        for slug in [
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
        ] {
            let resolved = resolve_model(slug);
            assert_eq!(resolved.match_kind, "exact", "{slug}");
            assert_eq!(resolved.matched_key.as_deref(), Some(slug));
        }
    }

    #[test]
    fn effort_adjusts_effective_score_and_cost_multiplier() {
        let low = effective_score("claude-opus-4-6", Some("low"), Some("coding"));
        let med = effective_score("claude-opus-4-6", Some("medium"), Some("coding"));
        let high = effective_score("claude-opus-4-6", Some("high"), Some("coding"));
        assert!(low < med && med < high);
        assert!(
            effort_cost_multiplier("claude-opus-4-6", Some("low"))
                < effort_cost_multiplier("claude-opus-4-6", Some("high"))
        );
    }

    #[test]
    fn parse_rejects_invalid_schema_bounds_and_oversized_payloads() {
        assert!(parse(&vec![b' '; MAX_BYTES + 1]).is_err());
        assert!(parse(br#"{"schemaVersion":99,"revision":2,"updatedAt":"2026-12-02","defaults":{"unknownModelScore":60},"models":{"a":{"baseScore":80}}}"#).is_err());
        assert!(parse(br#"{"schemaVersion":1,"revision":2,"updatedAt":"2026-12-02","defaults":{"unknownModelScore":120},"models":{"a":{"baseScore":80}}}"#).is_err());
        assert!(parse(br#"{"schemaVersion":1,"revision":2,"updatedAt":"2026-12-02","defaults":{"unknownModelScore":60},"aliases":[{"pattern":"^x","target":"missing"}],"models":{"a":{"baseScore":80}}}"#).is_err());
    }

    #[test]
    fn overrides_take_precedence_without_touching_active_catalog() {
        let dir =
            std::env::temp_dir().join(format!("multicc-intel-override-{}", std::process::id()));
        let file = dir.join("model-intelligence-overrides.json");
        let mut models = BTreeMap::new();
        models.insert(
            "my-private-coder".to_string(),
            ModelProfile {
                family: "custom".to_string(),
                tier_group: String::new(),
                base_score: 91.5,
                domains: BTreeMap::new(),
                effort_delta: BTreeMap::new(),
                effort_cost_multiplier: BTreeMap::new(),
                context_window: Some(200_000),
                capabilities: vec!["tools".to_string()],
                relative_cost: Some(1.0),
            },
        );
        save_overrides(&file, LocalOverrides { version: 1, models }).unwrap();
        let resolved = resolve_model("my-private-coder");
        assert_eq!(resolved.match_kind, "override");
        assert_eq!(resolved.profile.base_score, 91.5);
        // 清理全局覆盖，避免影响其他单测
        save_overrides(&file, LocalOverrides::default()).unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }
}
