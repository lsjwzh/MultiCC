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
    /// `loose_key` of every model id, longest first, for `resolve_loose`.
    loose_index: Vec<(String, String)>,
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
    let mut loose_index: Vec<(String, String)> = catalog
        .models
        .keys()
        .map(|id| (loose_key(id), id.clone()))
        .filter(|(key, _)| !key.is_empty())
        .collect();
    loose_index.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.1.cmp(&b.1)));
    Ok(CompiledCatalog {
        catalog: Arc::new(catalog),
        compiled_aliases,
        loose_index,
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

/// Words relays and clouds put in front of or behind a model name without
/// changing which model it is: Bedrock's `anthropic.` / `us.anthropic.`, a
/// trailing `-v1:0`, `-official`, `-latest`, `:free`.
const RELAY_PREFIXES: [&str; 5] = [
    "us.anthropic.",
    "eu.anthropic.",
    "global.anthropic.",
    "anthropic.",
    "models/",
];
const RELAY_SUFFIXES: [&str; 6] = [
    "-v1:0",
    "-v2:0",
    "-official",
    "-latest",
    ":free",
    ":thinking",
];

/// A spelling-insensitive key: letters and digits only, so `claude-opus-4.6`,
/// `Claude_Opus_4-6` and `claude-opus-46` all read the same. Relays rewrite the
/// dots of a version number as dashes (`gpt-6-1-sol`, `kimi-k3-1-pro`) and vary
/// the case (`DeepSeek-V4-Flash`), and a handwritten alias list never ends.
fn loose_key(raw: &str) -> String {
    // Not `normalize_model_id`: it also strips a trailing `-max` / `-high` as an
    // agy reasoning rung, and `qwen3.8-max` is a model name, not a rung.
    let mut s = raw.trim().to_ascii_lowercase();
    if let Some(bracket) = s.rfind('[') {
        if s.ends_with(']') {
            s.truncate(bracket);
        }
    }
    if let Some((_, tail)) = s.rsplit_once('/') {
        if !tail.is_empty() {
            s = tail.to_string();
        }
    }
    for sep in ['-', '@'] {
        if let Some((head, tail)) = s.rsplit_once(sep) {
            if tail.len() == 8 && tail.bytes().all(|b| b.is_ascii_digit()) && !head.is_empty() {
                s = head.to_string();
                break;
            }
        }
    }
    loop {
        let before = s.len();
        for prefix in RELAY_PREFIXES {
            if let Some(rest) = s.strip_prefix(prefix) {
                s = rest.to_string();
            }
        }
        for suffix in RELAY_SUFFIXES {
            if let Some(rest) = s.strip_suffix(suffix) {
                s = rest.to_string();
            }
        }
        if s.len() == before {
            break;
        }
    }
    s.chars().filter(|c| c.is_ascii_alphanumeric()).collect()
}

/// The catalog model a relay's spelling points at, by `loose_key`.
///
/// `whole_only` asks for the whole key to match. Without it the longest model
/// key the name starts with also counts when what follows is a variant tail
/// (`-preview`, `-fast`, `-thinking`...). A digit right after the match means a
/// different version (`glm5` must not claim `glm51`), so that never matches.
fn resolve_loose<'a>(
    raw: &str,
    active: &'a CompiledCatalog,
    whole_only: bool,
) -> Option<(&'a String, &'a ModelProfile)> {
    let wanted = loose_key(raw);
    if wanted.is_empty() {
        return None;
    }
    // `loose_index` is longest first, so the first hit is the longest model key.
    for (candidate, id) in &active.loose_index {
        if !wanted.starts_with(candidate.as_str()) {
            continue;
        }
        let tail = &wanted.as_bytes()[candidate.len()..];
        if whole_only && !tail.is_empty() {
            continue;
        }
        if tail.first().is_some_and(u8::is_ascii_digit) {
            continue;
        }
        return active.catalog.models.get_key_value(id);
    }
    None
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
        // 3b. Same model, different spelling: case, dots vs dashes, a vendor or
        // cloud prefix, and a variant tail (`-fast`, `-preview`, `-1017`). It
        // starts from a whole model key and takes the longest one, so it is more
        // specific than the family patterns among the aliases (`^deepseek-v4`,
        // `^grok-4`), which would otherwise claim a newer model first.
        if let Some((key, profile)) = resolve_loose(&trimmed, &active, false) {
            return ResolvedModel {
                matched_key: Some(key.clone()),
                match_kind: "loose",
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

/// Models that are the *same tier* and differ only by generation, e.g.
/// `claude-opus-5-5` and `claude-opus-4-6` both belong to `claude-opus`.
///
/// This is code, not a field of `model_intelligence.json`, on purpose. That
/// file is also served from GitHub to every installed build, and those builds
/// parse it strictly: one unknown field and they refuse the whole update (a
/// `tierGroup` field published on 2026-12-12 did exactly that). A generation
/// added to the table has to be added here as well; until then it is ranked by
/// score alone, which never retires anything.
///
/// Within a group the member with the highest `baseScore` is the newest
/// generation and the others are its fallback. Only group models of one tier
/// (the vendor's own wording decides: "previous generation", "most capable
/// reasoning model", same list price): `gpt-5.4-pro` and `gpt-5.4` together
/// would retire a whole tier.
const TIER_GROUPS: [(&str, &[&str]); 19] = [
    (
        "claude-opus",
        &[
            "claude-opus-5-5",
            "claude-opus-5",
            "claude-opus-4-8",
            "claude-opus-4-7",
            "claude-opus-4-6",
            "claude-opus-4-5",
        ],
    ),
    (
        "claude-fable",
        &["claude-fable-5-2", "claude-fable-5-1", "claude-fable-5"],
    ),
    (
        "claude-mythos",
        &["claude-mythos-5-2", "claude-mythos-5-1", "claude-mythos-5"],
    ),
    (
        "claude-sonnet",
        &[
            "claude-sonnet-5-5",
            "claude-sonnet-5",
            "claude-sonnet-4-6",
            "claude-sonnet-4-5",
        ],
    ),
    ("claude-haiku", &["claude-haiku-5-5", "claude-haiku-4-5"]),
    (
        "gpt-astra",
        &[
            "gpt-6.3-astra",
            "gpt-6.2-astra",
            "gpt-6-astra",
            "gpt-5.5-pro",
            "gpt-5.4-pro",
            "gpt-5.2-pro",
        ],
    ),
    (
        "gpt-sol",
        &[
            "gpt-6.2-sol",
            "gpt-6.1-sol",
            "gpt-6-sol",
            "gpt-5.6-sol",
            "gpt-5.5",
            "gpt-5.4",
            "gpt-5.2",
            "gpt-5.1",
        ],
    ),
    ("gpt-terra", &["gpt-6.1-terra", "gpt-5.6-terra"]),
    ("gpt-luna", &["gpt-6-luna", "gpt-5.6-luna"]),
    ("gpt-codex", &["gpt-5.3-codex", "gpt-5.2-codex"]),
    ("gpt-nano", &["gpt-5.4-nano", "gpt-5-nano"]),
    (
        "glm",
        &["glm-5.4", "glm-5.3", "glm-5.2", "glm-5.1", "glm-5"],
    ),
    ("kimi", &["kimi-k3.1-pro", "kimi-k3"]),
    ("deepseek", &["deepseek-flash", "deepseek-v4-pro"]),
    ("qwen-max", &["qwen4-max", "qwen3.8-max", "qwen3.7-max"]),
    ("minimax", &["minimax-m4", "minimax-m3"]),
    ("grok", &["grok-4.7", "grok-4.6", "grok-4", "grok-4.5"]),
    ("gemini-4-carbon", &["gemini-4-carbon", "gemini-4-argon"]),
    ("gemini-flash", &["gemini-3.8-flash", "gemini-3.6-flash"]),
];

fn tier_group_of(model_key: &str) -> Option<(&'static str, &'static [&'static str])> {
    TIER_GROUPS
        .iter()
        .find(|(_, members)| members.contains(&model_key))
        .map(|(group, members)| (*group, *members))
}

/// `(tier group, is the newest generation in it)` for a model, or `None` when
/// the model belongs to no tier group (then nothing is superseded).
///
/// "Newest" is the highest `baseScore` in the group, so a table that scores a
/// new generation at or above the one it replaces needs no extra bookkeeping.
pub fn tier_standing(model_id: &str) -> Option<(String, bool)> {
    let active = ACTIVE.read().unwrap().clone();
    let resolved = resolve_model(model_id);
    let (group, members) = tier_group_of(resolved.matched_key.as_deref()?)?;
    let best = members
        .iter()
        .filter_map(|id| active.catalog.models.get(*id))
        .map(|profile| profile.base_score)
        .fold(f64::NEG_INFINITY, f64::max);
    // Ties count as newest: a group whose members score identically has no
    // older generation to retire.
    Some((group.to_string(), resolved.profile.base_score >= best))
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

        // Which layer finds it (spelling match or alias) is an implementation
        // detail; what the name resolves to is the contract.
        let alias = resolve_model("gpt-5.4-codex-preview");
        assert!(
            ["alias", "loose"].contains(&alias.match_kind),
            "{}",
            alias.match_kind
        );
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

        // Members are listed from the highest score down: the first one is the
        // newest generation and every other member is its fallback. A score
        // that does not decrease would leave two "newest" models in a group.
        for (tier, members) in TIER_GROUPS {
            let scores: Vec<f64> = members
                .iter()
                .map(|id| resolve_model(id).profile.base_score)
                .collect();
            for pair in scores.windows(2) {
                assert!(pair[0] > pair[1], "{tier}: {scores:?}");
            }
            assert_eq!(
                tier_standing(members[0]),
                Some((tier.to_string(), true)),
                "{}",
                members[0]
            );
            for id in &members[1..] {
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
            // Added from the vendors' sites on 2026-12-12. A narrower alias has
            // to win over the broader one next to it: `^gpt-5\.4` used to score
            // gpt-5.4-nano as the flagship, `^glm-5\.3` scored the Flash as 5.3.
            ("gpt-5.4-nano", "gpt-5.4-nano"),
            ("gpt-5.2", "gpt-5.2"),
            ("gpt-5.2-pro", "gpt-5.2-pro"),
            ("glm-5.3-flashx", "glm-5.3-flash"),
            ("deepseek-v4-flash-vision-exp", "deepseek-flash"),
            ("grok-4.20-0309-reasoning", "grok-4.20"),
            ("MiniMax-M3.1-Flash", "minimax-m3.1-flash"),
            ("qwen3.8-max-0902", "qwen3.8-max"),
            // Antigravity's orchestrators are built on these Gemini 4 models.
            ("gemini-pro-orchestrator", "gemini-4-carbon"),
            ("gemini-pro-orchestrator-neon", "gemini-4-neon"),
            ("gemini-pro-orchestrator-argon", "gemini-4-argon"),
        ] {
            assert_eq!(
                resolve_model(raw).matched_key.as_deref(),
                Some(expected),
                "{raw}"
            );
        }
        // The cheaper Grok line (4.3 and 4.20 cost a quarter of the flagship)
        // is a tier of its own: it must not be retired as an "older generation"
        // of the frontier one. 4.5 is "the previous generation" of it.
        assert!(tier_standing("grok-4.3").is_none());
        assert!(tier_standing("grok-4.20").is_none());
        assert_eq!(
            tier_standing("grok-4.5").map(|(group, _)| group),
            Some("grok".to_string())
        );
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

    /// Relays rename models: case, dots written as dashes, a vendor or cloud
    /// prefix, a variant tail. Each of these names used to score as another
    /// model (a broad `^deepseek-v4` / `^grok-4` alias claimed it first) or as
    /// unknown (66). Names are the ones seen in a real provider list, plus the
    /// spellings of the same models on Bedrock and OpenRouter.
    #[test]
    fn relay_spellings_resolve_to_the_model_they_name() {
        for (raw, expected) in [
            // The DeepSeek release that supersedes V4-Pro, however it is spelled.
            ("deepseek-v4.1-flash", "deepseek-flash"),
            ("DeepSeek-V4.1-Flash", "deepseek-flash"),
            ("deepseek-v4-1-flash", "deepseek-flash"),
            ("DeepSeek-V4.1-Flash-1017", "deepseek-flash"),
            ("deepseek-v4-flash", "deepseek-flash"),
            ("DeepSeek-V4-pro", "deepseek-v4-pro"),
            ("deepseek-ai/DeepSeek-V4-Pro", "deepseek-v4-pro"),
            // A variant of a new model must not be scored as its older sibling.
            ("grok-4.7-fast", "grok-4.7"),
            ("grok-4.7-reasoning", "grok-4.7"),
            ("grok-4-7", "grok-4.7"),
            ("kimi-k3-1-pro", "kimi-k3.1-pro"),
            ("kimi-k3.1-pro-highspeed", "kimi-k3.1-pro"),
            ("glm-5-2", "glm-5.2"),
            ("glm-5.4-air", "glm-5.4"),
            ("glm-5.3-flashx", "glm-5.3-flash"),
            ("Qwen/Qwen3.8-Max", "qwen3.8-max"),
            ("qwen3-8-max", "qwen3.8-max"),
            ("qwen3.8-max-preview", "qwen3.8-max"),
            ("alibaba/qwen4-max", "qwen4-max"),
            ("qwen4-max-latest", "qwen4-max"),
            ("MiniMaxAI/MiniMax-M4", "minimax-m4"),
            ("gpt-6.1-sol-official", "gpt-6.1-sol"),
            ("gpt-6.1-sol:free", "gpt-6.1-sol"),
            ("gpt-6.2-astra-ultrafast", "gpt-6.2-astra"),
            ("gpt-5.3-codex-official", "gpt-5.3-codex"),
            // Bedrock and OpenRouter spell the same Claude models differently.
            ("us.anthropic.claude-opus-5-5-v1:0", "claude-opus-5-5"),
            ("anthropic.claude-sonnet-5-5", "claude-sonnet-5-5"),
            ("anthropic/claude-opus-5.5", "claude-opus-5-5"),
            ("claude-opus-5-5-thinking", "claude-opus-5-5"),
            ("gemini-4-carbon-preview", "gemini-4-carbon"),
            ("models/gemini-4-hydrogen", "gemini-4-hydrogen"),
        ] {
            assert_eq!(
                resolve_model(raw).matched_key.as_deref(),
                Some(expected),
                "{raw}"
            );
        }
        // A digit right after a model key means another release, so the spelling
        // match never folds it onto the shorter model (`glm-5` / `glm-5.3`,
        // `grok-4` / `grok-4.7` all nest like this). The longest key wins, and
        // a relay that drops the dot (`glm-51`) still finds the real model.
        for (raw, expected) in [
            ("glm-5.3-air", "glm-5.3"),
            ("glm-51", "glm-5.1"),
            ("kimi-k31-pro", "kimi-k3.1-pro"),
            ("grok-420", "grok-4.20"),
            ("claude-opus-55", "claude-opus-5-5"),
        ] {
            assert_eq!(
                resolve_model(raw).matched_key.as_deref(),
                Some(expected),
                "{raw}"
            );
        }
        for raw in ["glm-5.9", "qwen4-max2", "minimax-m39"] {
            assert_ne!(resolve_model(raw).match_kind, "loose", "{raw}");
        }
        // Names a provider invents for itself stay unknown rather than guessed.
        for raw in ["ark-code-latest", "kimi-for-coding", "k3", "my-private-llm"] {
            assert_eq!(resolve_model(raw).match_kind, "unknown", "{raw}");
        }
    }

    /// DeepSeek's own announcement: V4.1-Flash is "ahead of V4-Pro on
    /// performance, cost, speed & total runtime", and V4-Pro is being phased
    /// out. It has to win in every domain, not tie on the headline number.
    #[test]
    fn deepseek_flash_outranks_the_older_v4_pro_everywhere() {
        let flash = resolve_model("DeepSeek-V4.1-Flash").profile;
        let pro = resolve_model("DeepSeek-V4-pro").profile;
        assert!(flash.base_score > pro.base_score);
        for (domain, flash_score) in &flash.domains {
            assert!(*flash_score > pro.domains[domain], "{domain}");
        }
        assert!(flash.relative_cost < pro.relative_cost);
        assert_eq!(
            tier_standing("deepseek-flash"),
            Some(("deepseek".to_string(), true))
        );
        assert_eq!(
            tier_standing("DeepSeek-V4-pro"),
            Some(("deepseek".to_string(), false))
        );
    }

    /// The models Antigravity offered on 2026-12-12, rungs included. An unknown
    /// one scores as a mid-tier generic and loses to whatever older model the
    /// line also lists.
    #[test]
    fn every_model_antigravity_lists_is_known_to_the_catalog() {
        for slug in [
            "claude-opus-5-5-high",
            "claude-sonnet-5-5-low",
            "gemini-4-carbon-medium",
            "gemini-4-hydrogen-xhigh",
            "gemini-4-neon-high",
            "gemini-pro-orchestrator",
            "gemini-pro-orchestrator-neon",
            "gemini-pro-orchestrator-argon",
        ] {
            assert_ne!(resolve_model(slug).match_kind, "unknown", "{slug}");
        }
    }

    /// Facts the vendor pages state and the router turns into hard penalties: a
    /// model without `vision` loses 40 points on a vision task, one whose
    /// `contextWindow` is too small 35 on a long prompt. The table used to say
    /// GLM-5.3 sees images (docs.z.ai: "text-only inputs") and that GPT-5.4,
    /// GLM-5.3 and Kimi K3 stop at 256K-400K tokens.
    #[test]
    fn official_input_limits_reach_the_router() {
        for (id, vision) in [
            ("glm-5.3", false),
            ("qwen3.7-max", false),
            ("deepseek-flash", true),
            ("glm-5.4", true),
        ] {
            assert_eq!(supports_capability(id, "vision"), Some(vision), "{id}");
        }
        for (id, window) in [
            ("gpt-5.4", 1_050_000),
            ("gpt-5.4-pro", 1_050_000),
            ("claude-haiku-5-5", 1_000_000),
            ("glm-5.3", 1_000_000),
            ("qwen3.7-max", 1_000_000),
            ("kimi-k3", 1_048_576),
            ("deepseek-flash", 1_000_000),
            ("gemini-4-carbon", 1_048_576),
        ] {
            assert_eq!(
                resolve_model(id).profile.context_window,
                Some(window),
                "{id}"
            );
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

    /// The bundled file is what GitHub serves to every installed build, and
    /// released builds parse it strictly. `ModelProfile` here is only as strict
    /// as the fields it declares, so a field added to both in one change
    /// compiles and tests green while every released build refuses the update.
    #[test]
    fn bundled_table_only_uses_the_fields_released_builds_can_parse() {
        const ROOT: &[&str] = &[
            "schemaVersion",
            "revision",
            "updatedAt",
            "defaults",
            "aliases",
            "models",
        ];
        const DEFAULTS: &[&str] = &["unknownModelScore", "effortDelta", "effortCostMultiplier"];
        const ALIAS: &[&str] = &["pattern", "target"];
        const PROFILE: &[&str] = &[
            "family",
            "baseScore",
            "domains",
            "effortDelta",
            "effortCostMultiplier",
            "contextWindow",
            "capabilities",
            "relativeCost",
        ];
        let raw: serde_json::Value =
            serde_json::from_slice(include_bytes!("model_intelligence.json")).unwrap();
        let unknown = |value: &serde_json::Value, allowed: &[&str]| -> Vec<String> {
            value
                .as_object()
                .into_iter()
                .flatten()
                .map(|(key, _)| key)
                .filter(|key| !allowed.contains(&key.as_str()))
                .cloned()
                .collect()
        };
        assert_eq!(unknown(&raw, ROOT), Vec::<String>::new(), "root");
        assert_eq!(unknown(&raw["defaults"], DEFAULTS), Vec::<String>::new());
        for alias in raw["aliases"].as_array().into_iter().flatten() {
            assert_eq!(unknown(alias, ALIAS), Vec::<String>::new(), "{alias}");
        }
        for (id, profile) in raw["models"].as_object().into_iter().flatten() {
            assert_eq!(unknown(profile, PROFILE), Vec::<String>::new(), "{id}");
        }
    }

    /// A misspelled member would silently take its whole group out of service.
    #[test]
    fn every_tier_group_member_is_a_model_in_the_bundled_table() {
        let snap = snapshot();
        for (group, members) in TIER_GROUPS {
            for id in members {
                assert!(snap.models.contains_key(*id), "{group}: {id}");
            }
        }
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
