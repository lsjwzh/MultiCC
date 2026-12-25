//! 运行配置预设（run-config presets）：纯 JSON 进、JSON 出。
//!
//! 一条预设描述「用哪几个候选线路、按什么顺序试、失败几次换一个」：
//! `{ id, name, protocol, pick, tiering, maxAttempts, sticky, recent, savedAt, candidates[] }`。
//! 这里只做校验、归一化与合并（服务端已存的 stored 与客户端本机的 incoming），
//! 不碰磁盘 —— 文件读写与会话注入留在宿主的 Node 路由里。
//!
//! 任何不完整或越界的条目按契约直接丢弃；预设里不允许夹带密钥类字段，
//! 输出永远只由下面这些键重新拼出来。
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};

const INVALID: &str = "RUN_CONFIG_PRESETS_INVALID";
const MAX_ID: usize = 128;
const MAX_NAME: usize = 60;
const MAX_PROVIDER_ID: usize = 256;
const MAX_CLI: usize = 40;
const MAX_MODEL: usize = 200;
const MIN_CANDIDATES: usize = 2;
const MAX_CANDIDATES: usize = 32;
const MAX_NAMED: usize = 20;
const MAX_RECENT: usize = 5;
const PROTOCOLS: [&str; 2] = ["anthropic", "openai_responses"];
const TIERS: [&str; 6] = ["t1", "t2", "t3", "t4", "t5", "t6"];
const BORROWED_ONLY_CLIS: [&str; 2] = ["zcode", "kimi"];
const ALLOWED_SMART_PREFERENCES: [&str; 3] = ["quality", "balanced", "quota_saver"];
const ALLOWED_SMART_EVALUATORS: [&str; 3] = ["aux", "jev", "local"];
const ALLOWED_JEV_GATEWAYS: [&str; 4] = ["vercel", "openrouter", "typesafe", "custom"];
const MAX_JEV_ENDPOINT: usize = 300;
const MAX_JEV_KEY_NAME: usize = 128;
pub const OFFICIAL_GLOBAL_SMART_ID: &str = "official:global-smart";

fn default_jev_api_key_name(gateway: &str) -> &'static str {
    match gateway {
        "openrouter" => "OPENROUTER_API_KEY",
        "typesafe" => "TYPESAFE_API_KEY",
        "custom" => "JEV_CUSTOM_API_KEY",
        _ => "VERCEL_API_KEY",
    }
}

fn normalized_jev_gateway(value: Option<&Value>) -> Option<String> {
    trimmed(value)
        .map(|s| s.to_ascii_lowercase())
        .filter(|s| ALLOWED_JEV_GATEWAYS.contains(&s.as_str()))
}
pub const OFFICIAL_GLOBAL_SMART_NAME: &str = "全局智能";
const DEFAULT_REEVAL_INTERVAL_MS: i64 = 24 * 60 * 60 * 1000;
const MAX_REEVAL_INTERVAL_MS: u64 = 30 * 24 * 60 * 60 * 1000;
const DEFAULT_AUX_TIMEOUT_MS: u64 = 2_500;

/// Built-in official preset: pre-selects smart routing + exclusion mode
/// (all primary original providers included by default; users can exclude any).
pub fn official_global_smart_preset() -> Value {
    json!({
        "id": OFFICIAL_GLOBAL_SMART_ID,
        "name": OFFICIAL_GLOBAL_SMART_NAME,
        "official": true,
        "protocol": "anthropic",
        "pick": "smart",
        "tiering": "intelligence",
        "smartPreference": "balanced",
        "evaluator": "aux",
        "poolMode": "exclude",
        "allowAutoEffort": true,
        "preferMaxQuota": true,
        "reevalIntervalMs": DEFAULT_REEVAL_INTERVAL_MS,
        "maxAttempts": MIN_CANDIDATES,
        "sticky": true,
        "recent": false,
        "savedAt": 0,
        "candidates": [],
    })
}

pub fn is_official_preset(value: &Value) -> bool {
    let Some(obj) = value.as_object() else {
        return false;
    };
    obj.get("official").and_then(Value::as_bool) == Some(true)
        || trimmed(obj.get("id")).as_deref() == Some(OFFICIAL_GLOBAL_SMART_ID)
}

/// The only keys a user may override on the built-in official preset. Its
/// identity and shape (`id`, `name`, `protocol`, `pick`, `tiering`,
/// `poolMode`, `candidates`, …) always come from
/// `official_global_smart_preset()`, so a later change to the built-in base
/// still reaches machines that already saved an override, and a stored entry
/// can never redefine what "全局智能" means.
const OFFICIAL_OVERRIDE_KEYS: [&str; 13] = [
    "customRules",
    "excludedProviders",
    "smartPreference",
    "evaluator",
    "jevGateway",
    "jevEndpoint",
    "jevModel",
    "jevApiKeyName",
    "allowAutoEffort",
    "preferMaxQuota",
    "reevalIntervalMs",
    "sticky",
    // Carried so a cross-device merge can tell which edit is newer.
    "savedAt",
];

/// Extracts the user-editable half of a stored official preset entry, dropping
/// anything that still equals the built-in base. `None` means "nothing
/// overridden", so an untouched official preset never takes space on disk.
pub fn official_override_of(entry: &Value) -> Option<Value> {
    let object = entry.as_object()?;
    let base = official_global_smart_preset();
    let base = base.as_object()?;
    // "never set" and "set to empty" mean the same thing: a blank value is not
    // an override, otherwise clearing the rules would leave behind an override
    // identical to the default.
    let blank = |value: Option<&Value>| match value {
        None | Some(Value::Null) => true,
        Some(Value::String(text)) => text.trim().is_empty(),
        Some(Value::Array(list)) => list.is_empty(),
        _ => false,
    };
    let mut out = Map::new();
    for key in OFFICIAL_OVERRIDE_KEYS {
        let Some(value) = object.get(key) else {
            continue;
        };
        if base.get(key) == Some(value) || (blank(Some(value)) && blank(base.get(key))) {
            continue;
        }
        out.insert(key.to_owned(), value.clone());
    }
    // savedAt alone is not an override: it only timestamps the other fields.
    if out.keys().all(|key| key == "savedAt") {
        return None;
    }
    Some(Value::Object(out))
}

/// The official preset every client sees: the built-in base with the stored
/// user override folded in.
pub fn official_preset_with_override(stored: Option<&Value>) -> Value {
    let mut preset = official_global_smart_preset();
    let (Some(fields), Some(object)) = (stored.and_then(Value::as_object), preset.as_object_mut())
    else {
        return preset;
    };
    for key in OFFICIAL_OVERRIDE_KEYS {
        if let Some(value) = fields.get(key) {
            object.insert(key.to_owned(), value.clone());
        }
    }
    preset
}

fn provider_cli(provider: &Value) -> String {
    match provider["appType"].as_str() {
        Some("codex") => "codex".to_string(),
        Some(other) if !other.is_empty() => other.to_string(),
        _ => "claude".to_string(),
    }
}

/// Materializes the official 「全局智能」 preset (with saved user overrides)
/// or a named user preset into a concrete `providerSelection` payload for
/// dispatched/new tasks. Returns `None` when fewer than 2 usable candidates
/// remain, so the caller can fall back to the lane's default line.
pub fn build_selection_from_preset(
    preset: &Value,
    providers: &[Value],
    home_cli: &str,
) -> Option<Value> {
    let official = is_official_preset(preset);
    let excluded: HashSet<&str> = preset
        .get("excludedProviders")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let preference = preset
        .get("smartPreference")
        .and_then(Value::as_str)
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .filter(|value| ALLOWED_SMART_PREFERENCES.contains(&value.as_str()))
        .unwrap_or_else(|| "balanced".to_string());
    let evaluator = preset
        .get("evaluator")
        .and_then(Value::as_str)
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .filter(|value| ALLOWED_SMART_EVALUATORS.contains(&value.as_str()))
        .unwrap_or_else(|| "aux".to_string());
    let jev_gateway = normalized_jev_gateway(preset.get("jevGateway"));
    let jev_endpoint =
        trimmed(preset.get("jevEndpoint")).filter(|s| char_len(s) <= MAX_JEV_ENDPOINT);
    let jev_model = trimmed(preset.get("jevModel")).filter(|s| char_len(s) <= MAX_MODEL);
    let jev_api_key_name =
        trimmed(preset.get("jevApiKeyName")).filter(|s| char_len(s) <= MAX_JEV_KEY_NAME);
    let allow_auto_effort = preset
        .get("allowAutoEffort")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let prefer_max_quota = preset
        .get("preferMaxQuota")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let sticky = preset
        .get("sticky")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let reeval_interval_ms = preset
        .get("reevalIntervalMs")
        .and_then(Value::as_u64)
        .filter(|&ms| ms <= MAX_REEVAL_INTERVAL_MS)
        .unwrap_or(DEFAULT_REEVAL_INTERVAL_MS as u64);
    let custom_rules = preset
        .get("customRules")
        .and_then(Value::as_str)
        .and_then(crate::smart_routing::clean_custom_rules);

    let raw_candidates = preset.get("candidates").and_then(Value::as_array);
    let dynamic_exclude = official
        || (preset.get("poolMode").and_then(Value::as_str) == Some("exclude")
            && raw_candidates.is_none_or(Vec::is_empty));

    let mut candidates: Vec<Value> = Vec::new();
    if dynamic_exclude {
        let mut seen = HashSet::new();
        for p in providers {
            let Some(pid) = p["id"].as_str().filter(|s| !s.is_empty()) else {
                continue;
            };
            let cli = provider_cli(p);
            if BORROWED_ONLY_CLIS.contains(&cli.as_str()) {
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
            if !seen.insert(composite) {
                continue;
            }
            let mut item = json!({
                "providerId": pid,
                "cli": cli,
                "priority": (candidates.len() as i64) + 1,
                "enabled": true,
                "autoModel": true,
                "model": Value::Null,
            });
            if allow_auto_effort {
                item["effort"] = json!("auto");
            }
            candidates.push(item);
        }
    } else if let Some(list) = raw_candidates {
        let existing_ids: HashSet<&str> =
            providers.iter().filter_map(|p| p["id"].as_str()).collect();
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
            } else if allow_auto_effort {
                item["effort"] = json!("auto");
            }
            candidates.push(item);
        }
    }

    if candidates.len() < MIN_CANDIDATES {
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
        "sticky": sticky,
        "preferMaxQuota": prefer_max_quota,
        "allowCrossTrust": true,
        "cliSwitch": "routing",
        "routing": {
            "version": 1,
            "provider": "smart",
            "tiering": "intelligence",
            "evaluator": evaluator,
            "auxTimeoutMs": DEFAULT_AUX_TIMEOUT_MS,
            "preference": preference,
            "allowAutoEffort": allow_auto_effort,
            "reevalIntervalMs": reeval_interval_ms,
            "onUnknown": "strong",
            "tiers": [],
            "escalation": {},
        },
    });
    if let Some(rules) = custom_rules {
        selection["routing"]["customRules"] = json!(rules);
    }
    if evaluator == "jev" {
        let gw = jev_gateway.unwrap_or_else(|| "vercel".to_string());
        let key_name =
            jev_api_key_name.unwrap_or_else(|| default_jev_api_key_name(&gw).to_string());
        selection["routing"]["gateway"] = json!(gw);
        selection["routing"]["apiKeyName"] = json!(key_name);
        if gw == "custom" {
            if let Some(ep) = jev_endpoint {
                selection["routing"]["endpoint"] = json!(ep);
            }
        }
        if let Some(model) = jev_model {
            selection["routing"]["model"] = json!(model);
        }
    }
    if !official {
        if let Some(pid) = trimmed(preset.get("id")) {
            selection["presetId"] = json!(pid);
        }
    }
    Some(selection)
}

/// Whether `selection` is an auto selection originating from the built-in
/// official 「全局智能」 preset (`presetId == "official:global-smart"`).
pub fn is_official_global_smart_selection(selection: &Value) -> bool {
    selection.get("mode").and_then(Value::as_str) == Some("auto")
        && trimmed(selection.get("presetId")).as_deref() == Some(OFFICIAL_GLOBAL_SMART_ID)
}

/// Maximum number of candidates kept when expanding `official:global-smart` on
/// the server; matches `ws_chat_native::provider::selection`'s 64-entry ceiling.
const OFFICIAL_SMART_MAX_CANDIDATES: usize = 64;

fn is_excluded_candidate(excluded: &HashSet<&str>, cli: &str, pid: &str) -> bool {
    if excluded.contains(pid) {
        return true;
    }
    let canonical = crate::cli_capability::name_of(cli);
    let composite = format!("{canonical}:{pid}");
    if excluded.contains(composite.as_str()) {
        return true;
    }
    if canonical == "codex" {
        let alias = format!("codex-exp:{pid}");
        if excluded.contains(alias.as_str()) {
            return true;
        }
    } else if canonical == "claude" {
        let alias = format!("claude-exp:{pid}");
        if excluded.contains(alias.as_str()) {
            return true;
        }
    }
    false
}

/// Merges the authoritative server-side `official:global-smart` preset
/// (`official_global_smart_preset()` + stored `officialOverride`) and current
/// primary providers (`claude` / `codex` catalog) into a `providerSelection`.
///
/// Older clients (such as an older mobile App build) can strip newer routing
/// fields (`customRules`, `preference`, `evaluator`, `poolMode`,
/// `allowAutoEffort`, `reevalIntervalMs`) or persist a candidate pool that
/// missed `codex` during a cold catalog timeout. Merging on the server at both
/// session creation and turn-time routing guarantees every `official:global-smart`
/// session honors the authoritative rules and complete primary line pool.
///
/// Returns `selection.clone()` untouched when `selection` is not an
/// `official:global-smart` auto selection.
pub fn merge_official_global_smart_selection(
    selection: &Value,
    official_override: Option<&Value>,
    primary_providers: &[Value],
) -> Value {
    if !is_official_global_smart_selection(selection) {
        return selection.clone();
    }
    let preset = official_preset_with_override(official_override);
    let excluded: HashSet<&str> = preset
        .get("excludedProviders")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let preference = preset
        .get("smartPreference")
        .and_then(Value::as_str)
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .filter(|value| ALLOWED_SMART_PREFERENCES.contains(&value.as_str()))
        .unwrap_or_else(|| "balanced".to_string());
    let raw_evaluator = preset
        .get("evaluator")
        .and_then(Value::as_str)
        .map(str::trim)
        .map(str::to_ascii_lowercase);
    let evaluator = match raw_evaluator.as_deref() {
        Some(v) if ALLOWED_SMART_EVALUATORS.contains(&v) => v.to_string(),
        _ => "aux".to_string(),
    };
    let preset_jev_gateway = normalized_jev_gateway(preset.get("jevGateway"));
    let preset_jev_endpoint =
        trimmed(preset.get("jevEndpoint")).filter(|s| char_len(s) <= MAX_JEV_ENDPOINT);
    let preset_jev_model = trimmed(preset.get("jevModel")).filter(|s| char_len(s) <= MAX_MODEL);
    let preset_jev_api_key_name =
        trimmed(preset.get("jevApiKeyName")).filter(|s| char_len(s) <= MAX_JEV_KEY_NAME);
    let allow_auto_effort = preset
        .get("allowAutoEffort")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let prefer_max_quota = preset
        .get("preferMaxQuota")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let sticky = preset
        .get("sticky")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let reeval_interval_ms = preset
        .get("reevalIntervalMs")
        .and_then(Value::as_u64)
        .filter(|&ms| ms <= MAX_REEVAL_INTERVAL_MS)
        .unwrap_or(DEFAULT_REEVAL_INTERVAL_MS as u64);
    let custom_rules = preset
        .get("customRules")
        .and_then(Value::as_str)
        .and_then(crate::smart_routing::clean_custom_rules);

    let mut out = selection.clone();
    let Some(obj) = out.as_object_mut() else {
        return selection.clone();
    };
    obj.insert("sticky".into(), Value::Bool(sticky));
    obj.insert("preferMaxQuota".into(), Value::Bool(prefer_max_quota));
    if obj
        .get("cliSwitch")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_none()
    {
        obj.insert("cliSwitch".into(), Value::String("routing".into()));
    }

    // Fold authoritative routing policy from officialOverride.
    let mut routing = obj
        .get("routing")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    routing.insert("version".into(), json!(1));
    routing.insert("provider".into(), json!("smart"));
    routing.insert("tiering".into(), json!("intelligence"));
    routing.insert("evaluator".into(), json!(evaluator));
    routing.insert("preference".into(), json!(preference));
    routing.insert("allowAutoEffort".into(), json!(allow_auto_effort));
    routing.insert("reevalIntervalMs".into(), json!(reeval_interval_ms));
    routing.insert("poolMode".into(), json!("exclude"));
    if routing
        .get("onUnknown")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .is_none()
    {
        routing.insert("onUnknown".into(), json!("strong"));
    }
    if routing.get("auxTimeoutMs").is_none() {
        routing.insert("auxTimeoutMs".into(), json!(DEFAULT_AUX_TIMEOUT_MS));
    }
    if evaluator == "jev" {
        let client_gw = normalized_jev_gateway(routing.get("gateway"));
        let gw = preset_jev_gateway
            .clone()
            .or_else(|| client_gw.clone())
            .unwrap_or_else(|| "vercel".to_string());
        let same_client_gw = client_gw.as_deref() == Some(gw.as_str());
        let key_name = preset_jev_api_key_name
            .or_else(|| {
                same_client_gw
                    .then(|| trimmed(routing.get("apiKeyName")))
                    .flatten()
                    .filter(|s| char_len(s) <= MAX_JEV_KEY_NAME)
            })
            .unwrap_or_else(|| default_jev_api_key_name(&gw).to_string());
        routing.insert("gateway".into(), json!(gw));
        routing.insert("apiKeyName".into(), json!(key_name));
        if gw == "custom" {
            if let Some(ep) = preset_jev_endpoint.or_else(|| {
                trimmed(routing.get("endpoint")).filter(|s| char_len(s) <= MAX_JEV_ENDPOINT)
            }) {
                routing.insert("endpoint".into(), json!(ep));
            }
        } else {
            routing.shift_remove("endpoint");
        }
        if let Some(model) = preset_jev_model.or_else(|| {
            same_client_gw
                .then(|| trimmed(routing.get("model")))
                .flatten()
                .filter(|s| char_len(s) <= MAX_MODEL)
        }) {
            routing.insert("model".into(), json!(model));
        } else {
            routing.shift_remove("model");
        }
    } else {
        // Drop JEV fields (and legacy default `apiKeyName: "vercel-api-key"` sent
        // by older App builds) whenever authoritative evaluator is not `jev`.
        routing.shift_remove("gateway");
        routing.shift_remove("endpoint");
        routing.shift_remove("model");
        routing.shift_remove("apiKeyName");
    }
    if let Some(rules) = custom_rules {
        routing.insert("customRules".into(), json!(rules));
    } else {
        routing.shift_remove("customRules");
    }
    if let Some(excl_arr) = preset
        .get("excludedProviders")
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
    {
        routing.insert("excludedProviders".into(), Value::Array(excl_arr.clone()));
    } else {
        routing.shift_remove("excludedProviders");
    }
    obj.insert("routing".into(), Value::Object(routing));

    // Reconcile candidates: apply authoritative excludedProviders and backfill
    // any missing primary lines (e.g. `codex` missed during a cold catalog fetch).
    let mut merged_candidates: Vec<Value> = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    if let Some(existing) = obj.get("candidates").and_then(Value::as_array) {
        for row in existing {
            let Some(pid) = row
                .get("providerId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let cli_raw = row
                .get("cli")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("claude");
            let canonical_cli = crate::cli_capability::name_of(cli_raw);
            if BORROWED_ONLY_CLIS.contains(&canonical_cli.as_str()) {
                continue;
            }
            if is_excluded_candidate(&excluded, &canonical_cli, pid) {
                continue;
            }
            if !seen.insert((canonical_cli.clone(), pid.to_string())) {
                continue;
            }
            if merged_candidates.len() >= OFFICIAL_SMART_MAX_CANDIDATES {
                break;
            }
            let mut item = row.clone();
            if let Some(item_obj) = item.as_object_mut() {
                item_obj.insert("cli".into(), Value::String(canonical_cli));
                item_obj.insert(
                    "priority".into(),
                    json!((merged_candidates.len() as i64) + 1),
                );
                if allow_auto_effort
                    && item_obj
                        .get("effort")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .is_none()
                {
                    item_obj.insert("effort".into(), json!("auto"));
                }
            }
            merged_candidates.push(item);
        }
    }

    for p in primary_providers {
        if merged_candidates.len() >= OFFICIAL_SMART_MAX_CANDIDATES {
            break;
        }
        let Some(pid) = p
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let canonical_cli = crate::cli_capability::name_of(&provider_cli(p));
        if BORROWED_ONLY_CLIS.contains(&canonical_cli.as_str()) {
            continue;
        }
        if is_excluded_candidate(&excluded, &canonical_cli, pid) {
            continue;
        }
        if !seen.insert((canonical_cli.clone(), pid.to_string())) {
            continue;
        }
        let mut item = json!({
            "providerId": pid,
            "cli": canonical_cli,
            "priority": (merged_candidates.len() as i64) + 1,
            "enabled": true,
            "autoModel": true,
            "model": Value::Null,
        });
        if allow_auto_effort {
            item["effort"] = json!("auto");
        }
        merged_candidates.push(item);
    }

    // Only replace candidates if merging leaves a usable pool; never wipe a
    // session down to 0 candidates if every line was excluded.
    if !merged_candidates.is_empty() {
        let len = merged_candidates.len();
        obj.insert("candidates".into(), Value::Array(merged_candidates));
        obj.insert("maxAttempts".into(), json!(len));
    }
    out
}

fn invalid(reason: &str) -> String {
    format!("{INVALID}: {reason}")
}

fn char_len(text: &str) -> usize {
    text.chars().count()
}

fn trimmed(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn float_int(raw: f64) -> Option<i64> {
    if !raw.is_finite() {
        return None;
    }
    let truncated = raw.trunc();
    if truncated >= i64::MAX as f64 {
        Some(i64::MAX)
    } else if truncated <= i64::MIN as f64 {
        Some(i64::MIN)
    } else {
        Some(truncated as i64)
    }
}

// Accepts numbers and numeric strings; floats truncate. Anything else is None.
fn int_like(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().and_then(float_int)),
        Value::String(text) => text.trim().parse::<f64>().ok().and_then(float_int),
        _ => None,
    }
}

// savedAt is millisecond epoch; negatives and garbage collapse to 0.
fn saved_at(value: Option<&Value>) -> i64 {
    match int_like(value) {
        Some(raw) if raw > 0 => raw,
        _ => 0,
    }
}

// A retired lane id folds into the lane that replaced it (`claude-exp` ->
// `claude`, see cli_switch_runtime::family). Stored presets written before the
// retirement still carry the old id; the availability table the server hands
// out no longer lists it, so a client that compared the raw id would reject
// the whole preset as "lane unavailable". Normalising here means every reader
// (web, Flutter, merge) sees the live id and the old one is never written back.
fn canonical_lane(cli: &str) -> String {
    match cli {
        "claude-exp" => "claude".to_owned(),
        "codex-exp" => "codex".to_owned(),
        _ => cli.to_owned(),
    }
}

struct Candidate {
    provider_id: String,
    cli: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    claude_workflow: Option<bool>,
    priority: i64,
    tier: Option<String>,
    auto_model: bool,
}

impl Candidate {
    fn from_value(value: &Value, index: usize) -> Option<Candidate> {
        let object = value.as_object()?;
        let provider_id = trimmed(object.get("providerId"))?;
        if char_len(&provider_id) > MAX_PROVIDER_ID {
            return None;
        }
        let cli = trimmed(object.get("cli"))
            .filter(|text| char_len(text) <= MAX_CLI)
            .map(|text| canonical_lane(&text));
        let model = match object.get("model") {
            None | Some(Value::Null) => None,
            Some(Value::String(text)) => {
                let text = text.trim();
                if text.is_empty() {
                    None
                } else if char_len(text) > MAX_MODEL {
                    return None;
                } else {
                    Some(text.to_owned())
                }
            }
            // The contract only knows string | null; any other shape is a bad preset.
            Some(_) => return None,
        };
        // Missing/garbage priorities fall back to the input position, then the
        // stable sort below keeps equal priorities in input order.
        let priority = int_like(object.get("priority"))
            .filter(|raw| *raw > 0)
            .unwrap_or(index as i64 + 1);
        let tier = trimmed(object.get("tier")).filter(|text| TIERS.contains(&text.as_str()));
        let auto_model = object.get("autoModel").and_then(Value::as_bool) == Some(true);
        let claude = matches!(cli.as_deref(), None | Some("claude" | "claude-exp"));
        let legacy = claude && value["effort"] == "ultracode";
        let claude_workflow = if claude {
            object
                .get("claudeWorkflow")
                .and_then(Value::as_bool)
                .or(legacy.then_some(true))
        } else {
            None
        };
        let effort = (if legacy {
            crate::cli_capability::legacy_claude_effort(model.as_deref().unwrap_or(""))
                .map(str::to_owned)
        } else {
            trimmed(object.get("effort"))
        })
        .filter(|level| {
            level == "auto"
                || match cli.as_deref() {
                    Some(lane) => crate::cli_capability::supports_effort(
                        lane,
                        model.as_deref().unwrap_or(""),
                        level,
                    ),
                    None => crate::cli_capability::effort_catalog()
                        .efforts
                        .values()
                        .any(|spec| spec.levels.contains(level)),
                }
        });
        Some(Candidate {
            effort,
            claude_workflow,
            provider_id,
            cli,
            model,
            priority,
            tier,
            auto_model,
        })
    }

    fn to_value(&self) -> Value {
        let mut object = Map::new();
        object.insert("providerId".into(), Value::String(self.provider_id.clone()));
        if let Some(cli) = &self.cli {
            object.insert("cli".into(), Value::String(cli.clone()));
        }
        object.insert(
            "model".into(),
            match &self.model {
                Some(model) => Value::String(model.clone()),
                None => Value::Null,
            },
        );
        object.insert("priority".into(), json!(self.priority));
        if let Some(tier) = &self.tier {
            object.insert("tier".into(), Value::String(tier.clone()));
        }
        if let Some(flag) = self.claude_workflow {
            object.insert("claudeWorkflow".into(), json!(flag));
        }
        if let Some(effort) = &self.effort {
            object.insert("effort".into(), json!(effort));
        }
        if self.auto_model {
            object.insert("autoModel".into(), Value::Bool(true));
        }
        Value::Object(object)
    }
}

struct Preset {
    id: String,
    name: String,
    official: bool,
    protocol: String,
    pick: String,
    tiering: String,
    smart_preference: String,
    evaluator: String,
    jev_gateway: Option<String>,
    jev_endpoint: Option<String>,
    jev_model: Option<String>,
    jev_api_key_name: Option<String>,
    custom_rules: Option<String>,
    pool_mode: Option<String>,
    excluded_providers: Vec<String>,
    allow_auto_effort: bool,
    prefer_max_quota: bool,
    reeval_interval_ms: Option<i64>,
    max_attempts: i64,
    sticky: bool,
    recent: bool,
    saved_at: i64,
    candidates: Vec<Candidate>,
    subagent: Option<(String, String)>,
}

impl Preset {
    // `index` is the entry's position in its input array; it only feeds the
    // generated id when the entry has none.
    fn from_value(value: &Value, index: usize) -> Option<Preset> {
        let object = value.as_object()?;
        let name = trimmed(object.get("name")).filter(|text| char_len(text) <= MAX_NAME)?;
        let protocol =
            trimmed(object.get("protocol")).filter(|text| PROTOCOLS.contains(&text.as_str()))?;
        let pool_mode = match object
            .get("poolMode")
            .and_then(Value::as_str)
            .map(str::trim)
        {
            Some("exclude") => Some("exclude".to_owned()),
            Some("include") => Some("include".to_owned()),
            _ => None,
        };
        let saved_at = saved_at(object.get("savedAt"));
        let id = trimmed(object.get("id"))
            .filter(|text| char_len(text) <= MAX_ID)
            .unwrap_or_else(|| format!("p{:x}{index}", saved_at));
        let official = object.get("official").and_then(Value::as_bool) == Some(true)
            || id == OFFICIAL_GLOBAL_SMART_ID;
        let dynamic_exclude = official || pool_mode.as_deref() == Some("exclude");
        let raw_candidates = object.get("candidates").and_then(Value::as_array)?;
        let min_candidates = if dynamic_exclude { 0 } else { MIN_CANDIDATES };
        if raw_candidates.len() < min_candidates || raw_candidates.len() > MAX_CANDIDATES {
            return None;
        }
        let mut candidates = Vec::with_capacity(raw_candidates.len());
        for (candidate_index, raw) in raw_candidates.iter().enumerate() {
            candidates.push(Candidate::from_value(raw, candidate_index)?);
        }
        candidates.sort_by_key(|candidate| candidate.priority);
        for (position, candidate) in candidates.iter_mut().enumerate() {
            candidate.priority = position as i64 + 1;
        }

        let pick = match object.get("pick").and_then(Value::as_str).map(str::trim) {
            Some("order") => "order".to_owned(),
            Some("smart") => "smart".to_owned(),
            Some("difficulty") => "difficulty".to_owned(),
            _ => {
                let has_tier = candidates.iter().any(|candidate| candidate.tier.is_some());
                if has_tier {
                    "difficulty".to_owned()
                } else {
                    "order".to_owned()
                }
            }
        };
        let tiering = match object.get("tiering").and_then(Value::as_str).map(str::trim) {
            Some("manual") => "manual".to_owned(),
            Some("price") => "price".to_owned(),
            _ => "intelligence".to_owned(),
        };
        let smart_preference = match object
            .get("smartPreference")
            .and_then(Value::as_str)
            .map(str::trim)
        {
            Some("quality") => "quality".to_owned(),
            Some("quota_saver") => "quota_saver".to_owned(),
            _ => "balanced".to_owned(),
        };
        let evaluator = match object
            .get("evaluator")
            .and_then(Value::as_str)
            .map(str::trim)
        {
            Some("local") => "local".to_owned(),
            Some("jev") => "jev".to_owned(),
            _ => "aux".to_owned(),
        };
        let jev_gateway = if evaluator == "jev" {
            normalized_jev_gateway(object.get("jevGateway"))
        } else {
            None
        };
        let jev_endpoint = if evaluator == "jev" && jev_gateway.as_deref() == Some("custom") {
            trimmed(object.get("jevEndpoint")).filter(|s| char_len(s) <= MAX_JEV_ENDPOINT)
        } else {
            None
        };
        let jev_model = if evaluator == "jev" {
            trimmed(object.get("jevModel")).filter(|s| char_len(s) <= MAX_MODEL)
        } else {
            None
        };
        let jev_api_key_name = if evaluator == "jev" {
            trimmed(object.get("jevApiKeyName")).filter(|s| char_len(s) <= MAX_JEV_KEY_NAME)
        } else {
            None
        };
        let custom_rules = object
            .get("customRules")
            .and_then(Value::as_str)
            .and_then(crate::smart_routing::clean_custom_rules);
        let mut excluded_providers = Vec::new();
        if let Some(items) = object.get("excludedProviders").and_then(Value::as_array) {
            let mut seen = HashSet::new();
            for item in items.iter().take(64) {
                if let Some(s) = item
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && char_len(s) <= MAX_PROVIDER_ID)
                {
                    let owned = s.to_owned();
                    if seen.insert(owned.clone()) {
                        excluded_providers.push(owned);
                    }
                }
            }
        }
        let allow_auto_effort = object
            .get("allowAutoEffort")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let prefer_max_quota = object
            .get("preferMaxQuota")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let reeval_interval_ms = int_like(object.get("reevalIntervalMs"))
            .filter(|v| (0..=30 * 24 * 60 * 60 * 1000).contains(v));
        // A preset's attempt budget is its candidate count: the runtime keeps
        // switching until every enabled line has failed, so a stored 2..4 (or
        // any other legacy value) is ignored instead of being preserved.
        let max_attempts = (candidates.len() as i64).max(MIN_CANDIDATES as i64);
        let sticky = object
            .get("sticky")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let recent = object
            .get("recent")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let subagent = object
            .get("subagent")
            .and_then(Value::as_object)
            .and_then(|sub| {
                let provider_id = sub
                    .get("providerId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|text| !text.is_empty() && char_len(text) <= MAX_PROVIDER_ID)?;
                let model = sub
                    .get("model")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|text| !text.is_empty() && char_len(text) <= MAX_MODEL)?;
                Some((provider_id.to_owned(), model.to_owned()))
            });

        Some(Preset {
            id,
            name,
            official,
            protocol,
            pick,
            tiering,
            smart_preference,
            evaluator,
            jev_gateway,
            jev_endpoint,
            jev_model,
            jev_api_key_name,
            custom_rules,
            pool_mode,
            excluded_providers,
            allow_auto_effort,
            prefer_max_quota,
            reeval_interval_ms,
            max_attempts,
            sticky,
            recent,
            saved_at,
            candidates,
            subagent,
        })
    }

    fn to_value(&self) -> Value {
        let mut object = Map::new();
        object.insert("id".into(), Value::String(self.id.clone()));
        object.insert("name".into(), Value::String(self.name.clone()));
        if self.official {
            object.insert("official".into(), Value::Bool(true));
        }
        object.insert("protocol".into(), Value::String(self.protocol.clone()));
        object.insert("pick".into(), Value::String(self.pick.clone()));
        object.insert("tiering".into(), Value::String(self.tiering.clone()));
        if self.smart_preference != "balanced" {
            object.insert(
                "smartPreference".into(),
                Value::String(self.smart_preference.clone()),
            );
        }
        if self.evaluator != "aux" {
            object.insert("evaluator".into(), Value::String(self.evaluator.clone()));
        }
        if self.evaluator == "jev" {
            if let Some(gw) = &self.jev_gateway {
                object.insert("jevGateway".into(), Value::String(gw.clone()));
            }
            if let Some(ep) = &self.jev_endpoint {
                object.insert("jevEndpoint".into(), Value::String(ep.clone()));
            }
            if let Some(model) = &self.jev_model {
                object.insert("jevModel".into(), Value::String(model.clone()));
            }
            if let Some(key_name) = &self.jev_api_key_name {
                object.insert("jevApiKeyName".into(), Value::String(key_name.clone()));
            }
        }
        if let Some(rules) = &self.custom_rules {
            object.insert("customRules".into(), Value::String(rules.clone()));
        }
        if let Some(pm) = &self.pool_mode {
            object.insert("poolMode".into(), Value::String(pm.clone()));
        }
        if !self.excluded_providers.is_empty() {
            object.insert(
                "excludedProviders".into(),
                Value::Array(
                    self.excluded_providers
                        .iter()
                        .cloned()
                        .map(Value::String)
                        .collect(),
                ),
            );
        }
        if !self.allow_auto_effort {
            object.insert("allowAutoEffort".into(), Value::Bool(false));
        }
        if !self.prefer_max_quota {
            object.insert("preferMaxQuota".into(), Value::Bool(false));
        }
        if let Some(ms) = self.reeval_interval_ms {
            object.insert("reevalIntervalMs".into(), json!(ms));
        }
        object.insert("maxAttempts".into(), json!(self.max_attempts));
        object.insert("sticky".into(), Value::Bool(self.sticky));
        object.insert("recent".into(), Value::Bool(self.recent));
        object.insert("savedAt".into(), json!(self.saved_at));
        object.insert(
            "candidates".into(),
            Value::Array(self.candidates.iter().map(Candidate::to_value).collect()),
        );
        if let Some((provider_id, model)) = &self.subagent {
            object.insert(
                "subagent".into(),
                json!({ "providerId": provider_id, "model": model }),
            );
        }
        Value::Object(object)
    }
}

fn collect_presets(value: Option<&Value>) -> Vec<Preset> {
    value
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .enumerate()
                .filter_map(|(index, entry)| Preset::from_value(entry, index))
                .collect()
        })
        .unwrap_or_default()
}

fn name_key(preset: &Preset) -> String {
    preset.name.trim().to_lowercase()
}

// id first (first occurrence wins), then names among the non-recent entries
// (case/whitespace-insensitive). Recent entries may share names.
fn dedupe(entries: Vec<Preset>) -> Vec<Preset> {
    let mut ids = HashSet::new();
    let mut by_id = Vec::with_capacity(entries.len());
    for preset in entries {
        if !ids.insert(preset.id.clone()) {
            continue;
        }
        by_id.push(preset);
    }
    let mut names = HashSet::new();
    let mut out = Vec::with_capacity(by_id.len());
    for preset in by_id {
        if !preset.recent && !names.insert(name_key(&preset)) {
            continue;
        }
        out.push(preset);
    }
    out
}

// Dedupe, keep official presets first (outside the 20 user-named cap), cap user
// named at 20 and recent at 5 (input order), then official -> named -> recent.
fn finalize(entries: Vec<Preset>) -> Vec<Preset> {
    let entries = dedupe(entries);
    let mut official = Vec::new();
    let mut named = Vec::new();
    let mut recent = Vec::new();
    for preset in entries {
        if preset.official {
            official.push(preset);
        } else if preset.recent {
            if recent.len() < MAX_RECENT {
                recent.push(preset);
            }
        } else if named.len() < MAX_NAMED {
            named.push(preset);
        }
    }
    official.extend(named);
    official.extend(recent);
    official
}

fn output(entries: &[Preset]) -> String {
    json!({ "presets": entries.iter().map(Preset::to_value).collect::<Vec<_>>() }).to_string()
}

fn parse_root(input: &str) -> Result<Value, String> {
    let parsed: Value = crate::json_lenient::from_str(input)
        .map_err(|error| invalid(&format!("invalid JSON: {error}")))?;
    if !parsed.is_object() {
        return Err(invalid("root must be a JSON object"));
    }
    Ok(parsed)
}

/// Normalize `{ "presets": <any> }` into `{"presets":[Preset,...]}`.
pub fn normalize(input: &str) -> Result<String, String> {
    let parsed = parse_root(input)?;
    let presets = finalize(collect_presets(parsed.get("presets")));
    Ok(output(&presets))
}

struct Sourced {
    preset: Preset,
    stored: bool,
    seq: usize,
}

// stored wins ties so the server copy is authoritative.
fn newer(incoming: &Sourced, existing: &Sourced) -> bool {
    incoming.preset.saved_at > existing.preset.saved_at
        || (incoming.preset.saved_at == existing.preset.saved_at
            && !existing.stored
            && incoming.stored)
}

/// Merge `{ "stored": <any>, "incoming": <any> }` into `{"presets":[Preset,...]}`.
/// Same id keeps the newer savedAt (tie: stored); same name (non-recent) keeps
/// the newer savedAt (tie: stored); then newest first, named before recent.
pub fn merge(input: &str) -> Result<String, String> {
    let parsed = parse_root(input)?;
    let mut entries = Vec::new();
    let mut seq = 0;
    for stored in [true, false] {
        let key = if stored { "stored" } else { "incoming" };
        for preset in collect_presets(parsed.get(key)) {
            entries.push(Sourced {
                preset,
                stored,
                seq,
            });
            seq += 1;
        }
    }

    // Same id: keep the newer savedAt. Positions stay put; the sort below
    // decides the final order.
    let mut by_id: Vec<Sourced> = Vec::with_capacity(entries.len());
    let mut id_positions: HashMap<String, usize> = HashMap::new();
    for entry in entries {
        if let Some(&position) = id_positions.get(&entry.preset.id) {
            let existing = &mut by_id[position];
            if newer(&entry, existing) {
                let seq = existing.seq;
                *existing = entry;
                existing.seq = seq;
            }
        } else {
            id_positions.insert(entry.preset.id.clone(), by_id.len());
            by_id.push(entry);
        }
    }

    // Same name across different ids: keep the newer savedAt within the named set.
    let mut kept: Vec<Sourced> = Vec::with_capacity(by_id.len());
    let mut name_positions: HashMap<String, usize> = HashMap::new();
    for entry in by_id {
        if entry.preset.recent {
            kept.push(entry);
            continue;
        }
        let key = name_key(&entry.preset);
        if let Some(&position) = name_positions.get(&key) {
            let existing = &mut kept[position];
            if newer(&entry, existing) {
                let seq = existing.seq;
                *existing = entry;
                existing.seq = seq;
            }
            continue;
        }
        name_positions.insert(key, kept.len());
        kept.push(entry);
    }

    kept.sort_by(|left, right| {
        right
            .preset
            .saved_at
            .cmp(&left.preset.saved_at)
            .then(right.stored.cmp(&left.stored))
            .then(left.seq.cmp(&right.seq))
    });
    let presets: Vec<Preset> = kept.into_iter().map(|entry| entry.preset).collect();
    Ok(output(&finalize(presets)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn norm(input: Value) -> Value {
        serde_json::from_str(&normalize(&input.to_string()).unwrap()).unwrap()
    }

    fn merged(input: Value) -> Value {
        serde_json::from_str(&merge(&input.to_string()).unwrap()).unwrap()
    }

    fn candidates(prefix: &str, count: usize) -> Value {
        Value::Array(
            (0..count)
                .map(|index| json!({ "providerId": format!("{prefix}{index}"), "model": "m" }))
                .collect(),
        )
    }

    fn entry(id: &str, name: &str, saved_at: i64) -> Value {
        json!({
            "id": id,
            "name": name,
            "protocol": "anthropic",
            "savedAt": saved_at,
            "candidates": candidates("p", 2),
        })
    }

    fn recent_entry(id: &str, name: &str, saved_at: i64) -> Value {
        json!({
            "id": id,
            "name": name,
            "protocol": "anthropic",
            "recent": true,
            "savedAt": saved_at,
            "candidates": candidates("p", 2),
        })
    }

    fn ids(out: &Value) -> Vec<String> {
        out["presets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|preset| preset["id"].as_str().unwrap().to_owned())
            .collect()
    }

    // a) 非法条目被丢弃：候选数不足、协议不在枚举、名字为空。
    #[test]
    fn drops_invalid_entries() {
        let out = norm(json!({ "presets": [
            { "id": "few", "name": "Few", "protocol": "anthropic",
                "candidates": [{ "providerId": "p" }] },
            { "id": "proto", "name": "Proto", "protocol": "gemini",
                "candidates": candidates("p", 2) },
            { "id": "blank", "name": "   ", "protocol": "anthropic",
                "candidates": candidates("p", 2) },
            { "id": "ok", "name": "Ok", "protocol": "anthropic",
                "candidates": candidates("p", 2) },
            { "id": "good", "name": "Good", "protocol": "openai_responses",
                "candidates": candidates("p", 2) },
        ]}));
        let presets = out["presets"].as_array().unwrap();
        assert_eq!(ids(&out), vec!["ok", "good"]);
        // A model over 200 chars kills the whole preset.
        let oversized = json!({ "presets": [{
            "id": "model",
            "name": "Model",
            "protocol": "anthropic",
            "candidates": [
                { "providerId": "p", "model": "m".repeat(201) },
                { "providerId": "q" },
            ],
        }]});
        assert_eq!(norm(oversized)["presets"].as_array().unwrap().len(), 0);
        assert_eq!(presets.len(), 2);
    }

    // b') 退役车道 id 折叠到接替它的车道：claude-exp 只读不写。
    #[test]
    fn folds_retired_lane_alias_into_live_lane() {
        let out = norm(json!({ "presets": [{
            "id": "cn",
            "name": "cnmodel",
            "protocol": "anthropic",
            "candidates": [
                { "providerId": "p-1", "cli": "claude-exp", "priority": 1, "effort": "ultracode" },
                { "providerId": "p-2", "cli": " CLAUDE-EXP ", "priority": 2 },
                { "providerId": "p-3", "cli": "codex-exp", "priority": 3, "effort": "ultra" },
            ],
        }]}));
        let list = out["presets"][0]["candidates"].as_array().unwrap();
        assert_eq!(list[0]["effort"], "xhigh");
        assert_eq!(list[0]["claudeWorkflow"], true);
        assert_eq!(list[2]["effort"], "ultra");
        assert_eq!(list[0]["cli"], "claude");
        // Lane ids are case-sensitive everywhere else; only the exact retired id folds.
        assert_eq!(list[1]["cli"], "CLAUDE-EXP");
        assert_eq!(list[2]["cli"], "codex");
    }

    // b) priority 重排 + cli/model/tier/flag 归一化。
    #[test]
    fn normalizes_candidates_and_flags() {
        let out = norm(json!({ "presets": [{
            "id": " b ",
            "name": " B ",
            "protocol": "anthropic",
            "maxAttempts": 99,
            "savedAt": "1720000000000",
            "apiKey": "leak",
            "candidates": [
                { "providerId": " p-b ", "cli": " codex ", "model": "", "priority": 9,
                    "tier": "t2", "autoModel": true, "secret": "leak" },
                { "providerId": "p-a", "model": " m1 ", "cli": "", "priority": 2 },
                { "providerId": "p-c", "model": "m2", "priority": "bogus",
                    "tier": "t9", "autoModel": false },
            ],
        }]}));
        let preset = &out["presets"][0];
        assert_eq!(preset["id"], "b");
        assert_eq!(preset["name"], "B");
        assert_eq!(preset["savedAt"], 1720000000000i64);
        assert_eq!(preset["sticky"], true);
        assert_eq!(preset["recent"], false);
        assert_eq!(preset["tiering"], "intelligence");
        // p-b carries a valid tier, so the missing pick becomes difficulty.
        assert_eq!(preset["pick"], "difficulty");
        // The candidate count is the attempt budget, so the stored 99 is ignored.
        assert_eq!(preset["maxAttempts"], 3);
        assert!(preset.get("apiKey").is_none());
        let list = preset["candidates"].as_array().unwrap();
        assert_eq!(list[0]["providerId"], "p-a");
        assert_eq!(list[0]["priority"], 1);
        assert_eq!(list[0]["model"], "m1");
        assert!(list[0].get("cli").is_none());
        assert_eq!(list[1]["providerId"], "p-c");
        assert_eq!(list[1]["priority"], 2);
        assert_eq!(list[1]["model"], "m2");
        assert!(list[1].get("tier").is_none());
        assert!(list[1].get("autoModel").is_none());
        assert_eq!(list[2]["providerId"], "p-b");
        assert_eq!(list[2]["priority"], 3);
        assert_eq!(list[2]["cli"], "codex");
        assert_eq!(list[2]["model"], Value::Null);
        assert_eq!(list[2]["tier"], "t2");
        assert_eq!(list[2]["autoModel"], true);
        assert!(list
            .iter()
            .all(|candidate| candidate.get("secret").is_none()));

        // No tier anywhere: pick defaults to order; maxAttempts follows the count.
        let plain = norm(json!({ "presets": [{
            "id": "plain", "name": "Plain", "protocol": "anthropic", "maxAttempts": 9,
            "candidates": candidates("p", 2),
        }]}));
        assert_eq!(plain["presets"][0]["pick"], "order");
        assert_eq!(plain["presets"][0]["maxAttempts"], 2);
        assert_eq!(plain["presets"][0]["tiering"], "intelligence");
        assert_eq!(plain["presets"][0]["savedAt"], 0);

        let smart = norm(json!({ "presets": [{
            "id": "smart-1", "name": "Smart", "protocol": "anthropic",
            "pick": "smart", "smartPreference": "quota_saver", "allowAutoEffort": true,
            "candidates": [
                { "providerId": "p1", "cli": "claude", "model": "claude-opus-4-6", "effort": "auto" },
                { "providerId": "p2", "cli": "codex", "model": "gpt-5.4", "effort": "auto" },
            ],
        }]}));
        assert_eq!(smart["presets"][0]["pick"], "smart");
        assert_eq!(smart["presets"][0]["tiering"], "intelligence");
        assert_eq!(smart["presets"][0]["smartPreference"], "quota_saver");
        assert_eq!(smart["presets"][0]["candidates"][0]["effort"], "auto");
    }

    // c) 先按 id 去重，再对具名条目按 name 去重；recent 不参与名字去重。
    #[test]
    fn dedupes_by_id_then_name() {
        let out = norm(json!({ "presets": [
            entry("dup", "First", 100),
            entry("dup", "Second", 200),
            entry("n1", " Same Name ", 5),
            entry("n2", "same name", 9),
            recent_entry("r1", "Same Name", 1),
            recent_entry("r2", "same name", 2),
        ]}));
        assert_eq!(ids(&out), vec!["dup", "n1", "r1", "r2"]);
        assert_eq!(out["presets"][0]["name"], "First");
        assert_eq!(out["presets"][1]["name"], "Same Name");
        assert_eq!(out["presets"][2]["recent"], true);
    }

    // d) 具名 20 条、recent 5 条的按输入顺序截断。
    #[test]
    fn caps_named_at_20_and_recent_at_5() {
        let mut presets = Vec::new();
        for index in 0..25 {
            let id = format!("n{index}");
            let name = format!("N{index}");
            presets.push(entry(&id, &name, index as i64));
        }
        for index in 0..8 {
            let id = format!("r{index}");
            let name = format!("R{index}");
            presets.push(recent_entry(&id, &name, index as i64));
        }
        let out = norm(json!({ "presets": presets }));
        let expected: Vec<String> = (0..20)
            .map(|index| format!("n{index}"))
            .chain((0..5).map(|index| format!("r{index}")))
            .collect();
        assert_eq!(ids(&out), expected);
        let presets = out["presets"].as_array().unwrap();
        assert_eq!(presets.iter().filter(|p| p["recent"] != true).count(), 20);
        assert_eq!(presets.iter().filter(|p| p["recent"] == true).count(), 5);
    }

    // e) merge：同 id 取 savedAt 新者、同 name 合并、按 savedAt 降序且具名在前。
    #[test]
    fn merge_prefers_newer_and_sorts() {
        let out = merged(json!({
            "stored": [entry("a", "A", 100), entry("b", "B", 300)],
            "incoming": [
                entry("a", "A", 200),
                entry("b", "Bee", 50),
                entry("c", "A", 400),
                recent_entry("r", "R", 999),
            ],
        }));
        // id a: incoming 200 > stored 100 → keep incoming; id b: stored 300 wins.
        // name "a": c (400) beats a (200). Newest first, named before recent.
        assert_eq!(ids(&out), vec!["c", "b", "r"]);
        assert_eq!(out["presets"][0]["name"], "A");
        assert_eq!(out["presets"][0]["savedAt"], 400);
        assert_eq!(out["presets"][1]["name"], "B");
        assert_eq!(out["presets"][1]["savedAt"], 300);
        assert_eq!(out["presets"][2]["recent"], true);

        // Equal savedAt on the same id or name keeps the server (stored) copy.
        let tie = merged(json!({
            "stored": [entry("t", "T", 10), entry("u", "U", 50)],
            "incoming": [entry("t", "T2", 10), entry("v", "U", 50)],
        }));
        assert_eq!(ids(&tie), vec!["u", "t"]);
        assert_eq!(tie["presets"][0]["name"], "U");
        assert_eq!(tie["presets"][1]["name"], "T");
    }

    // f) 缺失 id 时用 savedAt 十六进制 + 输入下标生成。
    #[test]
    fn generates_ids_from_saved_at_and_index() {
        let out = norm(json!({ "presets": [
            { "name": "Zero", "protocol": "anthropic", "savedAt": 0,
                "candidates": candidates("p", 2) },
            { "name": "Hex", "protocol": "anthropic", "savedAt": 255,
                "candidates": candidates("q", 2) },
        ]}));
        assert_eq!(ids(&out), vec!["p00", "pff1"]);
    }

    #[test]
    fn rejects_bad_roots_and_tolerates_missing_arrays() {
        for input in ["[]", "\"nope\"", "not json", "null"] {
            let error = normalize(input).unwrap_err();
            assert!(
                error.starts_with("RUN_CONFIG_PRESETS_INVALID: "),
                "unexpected error: {error}"
            );
            assert!(merge(input)
                .unwrap_err()
                .starts_with("RUN_CONFIG_PRESETS_INVALID: "));
        }
        assert_eq!(norm(json!({ "presets": "oops" })), json!({ "presets": [] }));
        assert_eq!(norm(json!({})), json!({ "presets": [] }));
        assert_eq!(
            merged(json!({ "stored": 7, "incoming": {} })),
            json!({ "presets": [] })
        );
        assert_eq!(merged(json!({})), json!({ "presets": [] }));
    }

    #[test]
    fn subagent_kept_only_when_complete() {
        let out = norm(json!({ "presets": [
            {
                "id": "s1", "name": "S1", "protocol": "anthropic",
                "candidates": candidates("p", 2),
                "subagent": { "providerId": " sp ", "model": " sm " },
            },
            {
                "id": "s2", "name": "S2", "protocol": "anthropic",
                "candidates": candidates("q", 2),
                "subagent": { "providerId": "sp", "model": "  " },
            },
        ]}));
        assert_eq!(
            out["presets"][0]["subagent"],
            json!({ "providerId": "sp", "model": "sm" })
        );
        assert!(out["presets"][1].get("subagent").is_none());
    }

    #[test]
    fn official_override_keeps_only_the_user_editable_half() {
        // Untouched, and blank-equals-default, are both "no override".
        assert!(official_override_of(&official_global_smart_preset()).is_none());
        let mut blanked = official_global_smart_preset();
        let object = blanked.as_object_mut().unwrap();
        object.insert("customRules".into(), json!("   "));
        object.insert("excludedProviders".into(), json!([]));
        object.insert("savedAt".into(), json!(42));
        assert!(official_override_of(&blanked).is_none());

        let mut edited = official_global_smart_preset();
        let object = edited.as_object_mut().unwrap();
        object.insert("customRules".into(), json!("优先用完中转站额度"));
        object.insert("excludedProviders".into(), json!(["claude:relay-1"]));
        object.insert("savedAt".into(), json!(7));
        // Identity and shape are not overridable, so they never reach the diff.
        object.insert("name".into(), json!("冒名"));
        object.insert("pick".into(), json!("order"));
        let override_value = official_override_of(&edited).expect("override");
        assert_eq!(
            override_value,
            json!({
                "customRules": "优先用完中转站额度",
                "excludedProviders": ["claude:relay-1"],
                "savedAt": 7,
            })
        );

        let merged = official_preset_with_override(Some(&override_value));
        assert_eq!(merged["customRules"], "优先用完中转站额度");
        assert_eq!(merged["excludedProviders"], json!(["claude:relay-1"]));
        assert_eq!(merged["name"], OFFICIAL_GLOBAL_SMART_NAME);
        assert_eq!(merged["pick"], "smart");
        assert_eq!(merged["poolMode"], "exclude");
        assert_eq!(
            official_preset_with_override(None),
            official_global_smart_preset()
        );
    }

    #[test]
    fn official_and_exclude_mode_presets_allow_empty_candidates_and_sit_outside_user_cap() {
        let mut list = vec![official_global_smart_preset()];
        for index in 0..20 {
            list.push(entry(&format!("u{index}"), &format!("U{index}"), index));
        }
        let out = norm(json!({ "presets": list }));
        let presets = out["presets"].as_array().unwrap();
        // Official preset + 20 user named presets = 21 total; official is first.
        assert_eq!(presets.len(), 21);
        assert_eq!(presets[0]["id"], OFFICIAL_GLOBAL_SMART_ID);
        assert_eq!(presets[0]["official"], true);
        assert_eq!(presets[0]["pick"], "smart");
        assert_eq!(presets[0]["poolMode"], "exclude");
        assert_eq!(presets[0]["candidates"], json!([]));
        assert_eq!(presets[0]["maxAttempts"], 2);

        // User exclude-mode preset with empty candidates + excludedProviders is valid.
        let excl = norm(json!({ "presets": [{
            "id": "my-smart",
            "name": "我的智能",
            "protocol": "anthropic",
            "pick": "smart",
            "poolMode": "exclude",
            "excludedProviders": ["claude:slow-1"],
            "candidates": [],
        }]}));
        assert_eq!(excl["presets"].as_array().unwrap().len(), 1);
        assert_eq!(
            excl["presets"][0]["excludedProviders"],
            json!(["claude:slow-1"])
        );
    }

    #[test]
    fn build_selection_from_official_preset_honors_overrides_and_skips_borrowed_clis() {
        let preset = official_preset_with_override(Some(&json!({
            "customRules": "优先用完中转站额度",
            "excludedProviders": ["claude:relay-1"],
            "smartPreference": "quota_saver",
            "reevalIntervalMs": 0,
            "preferMaxQuota": false,
            "evaluator": "jev",
            "jevGateway": "openrouter",
            "jevApiKeyName": "OPENROUTER_API_KEY",
        })));
        let providers = vec![
            json!({ "id": "off-claude", "appType": "claude", "isOfficial": true }),
            json!({ "id": "relay-1", "appType": "claude", "isOfficial": false }),
            json!({ "id": "relay-2", "appType": "codex", "isOfficial": false }),
            json!({ "id": "borrowed-zcode", "appType": "zcode", "isOfficial": true }),
            json!({ "id": "borrowed-kimi", "appType": "kimi", "isOfficial": true }),
        ];
        let sel = build_selection_from_preset(&preset, &providers, "claude").unwrap();
        assert!(sel.get("presetId").is_none());
        assert_eq!(sel["allowCrossTrust"], true);
        assert_eq!(sel["preferMaxQuota"], false);
        assert_eq!(sel["routing"]["customRules"], "优先用完中转站额度");
        assert_eq!(sel["routing"]["preference"], "quota_saver");
        assert_eq!(sel["routing"]["reevalIntervalMs"], 0);
        assert_eq!(sel["routing"]["evaluator"], "jev");
        assert_eq!(sel["routing"]["gateway"], "openrouter");
        assert_eq!(sel["routing"]["apiKeyName"], "OPENROUTER_API_KEY");
        let cands = sel["candidates"].as_array().unwrap();
        let ids: Vec<&str> = cands
            .iter()
            .map(|c| c["providerId"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["off-claude", "relay-2"]);
        assert_eq!(cands[0]["autoModel"], true);
        assert!(cands[0]["model"].is_null());
        assert_eq!(cands[0]["effort"], "auto");
    }

    #[test]
    fn build_selection_from_named_preset_drops_deleted_lines_and_keeps_native_lines() {
        let providers = vec![
            json!({ "id": "off-claude", "appType": "claude", "isOfficial": true }),
            json!({ "id": "off-codex", "appType": "codex", "isOfficial": true }),
        ];
        let preset = json!({
            "id": "p1",
            "candidates": [
                { "providerId": "gone-id", "cli": "claude" },
                { "providerId": "off-claude", "cli": "claude", "model": "claude-opus-4-6" },
                { "providerId": "agy-native:agy", "cli": "agy", "autoModel": true },
            ]
        });
        let sel = build_selection_from_preset(&preset, &providers, "claude").unwrap();
        assert_eq!(sel["presetId"], "p1");
        let cands = sel["candidates"].as_array().unwrap();
        assert_eq!(cands.len(), 2);
        assert_eq!(cands[0]["providerId"], "off-claude");
        assert_eq!(cands[0]["model"], "claude-opus-4-6");
        assert_eq!(cands[1]["providerId"], "agy-native:agy");
        assert_eq!(cands[1]["autoModel"], true);
        assert!(cands[1]["model"].is_null());

        // Fewer than 2 surviving lines returns None for default fallback.
        let too_small = json!({
            "id": "p2",
            "candidates": [
                { "providerId": "gone-id", "cli": "claude" },
                { "providerId": "off-claude", "cli": "claude" },
            ]
        });
        assert!(build_selection_from_preset(&too_small, &providers, "claude").is_none());
    }

    #[test]
    fn merge_official_global_smart_restores_stripped_fields_and_backfills_codex() {
        // Simulate a selection sent by an older mobile App build:
        // - `customRules`, `preference`, `evaluator`, `poolMode`, `cliSwitch` were stripped
        // - stale `apiKeyName: "vercel-api-key"` was injected
        // - `codex` providers were missing due to a cold catalog timeout
        let mobile_sel = json!({
            "version": 1,
            "mode": "auto",
            "presetId": OFFICIAL_GLOBAL_SMART_ID,
            "candidates": [
                { "providerId": "p-claude-1", "cli": "claude", "priority": 1, "enabled": true, "autoModel": true, "model": null },
                { "providerId": "p-excluded", "cli": "claude", "priority": 2, "enabled": true, "autoModel": true, "model": null },
                { "providerId": "agy-native:agy", "cli": "agy", "priority": 3, "enabled": true, "autoModel": true, "model": null }
            ],
            "routing": {
                "version": 1,
                "provider": "smart",
                "apiKeyName": "vercel-api-key",
                "onUnknown": "strong",
                "tiering": "intelligence",
                "tiers": [],
                "escalation": {}
            }
        });
        let official_override = json!({
            "customRules": "优先使用claude借道账号的opus5.5，其次agy neon，最后codex 6.3astra",
            "smartPreference": "quota_saver",
            "excludedProviders": ["claude:p-excluded", "codex-exp:p-codex-excl"]
        });
        let primary_providers = vec![
            json!({ "id": "p-claude-1", "appType": "claude" }),
            json!({ "id": "p-excluded", "appType": "claude" }),
            json!({ "id": "p-codex-1", "appType": "codex" }),
            json!({ "id": "p-codex-excl", "appType": "codex" }),
            json!({ "id": "p-kimi", "appType": "kimi" }),
        ];

        let merged = merge_official_global_smart_selection(
            &mobile_sel,
            Some(&official_override),
            &primary_providers,
        );
        assert_eq!(merged["cliSwitch"], "routing");
        assert_eq!(
            merged["routing"]["customRules"],
            "优先使用claude借道账号的opus5.5，其次agy neon，最后codex 6.3astra"
        );
        assert_eq!(merged["routing"]["preference"], "quota_saver");
        assert_eq!(merged["routing"]["evaluator"], "aux");
        assert_eq!(merged["routing"]["poolMode"], "exclude");
        assert!(merged["routing"].get("apiKeyName").is_none());

        let cands = merged["candidates"].as_array().unwrap();
        let keys: Vec<(&str, &str)> = cands
            .iter()
            .map(|c| {
                (
                    c["cli"].as_str().unwrap(),
                    c["providerId"].as_str().unwrap(),
                )
            })
            .collect();
        // Kept existing non-excluded claude + native agy, dropped excluded claude/codex,
        // skipped borrowed-only kimi, and backfilled missing primary codex line without duplicates.
        assert_eq!(
            keys,
            vec![
                ("claude", "p-claude-1"),
                ("agy", "agy-native:agy"),
                ("codex", "p-codex-1"),
            ]
        );
        assert_eq!(merged["maxAttempts"], 3);

        // Non-official selections are returned untouched.
        let custom_sel = json!({
            "version": 1,
            "mode": "auto",
            "presetId": "user-preset-1",
            "candidates": [
                { "providerId": "p-claude-1", "cli": "claude", "priority": 1, "enabled": true }
            ],
            "routing": { "provider": "smart", "tiering": "intelligence" }
        });
        assert_eq!(
            merge_official_global_smart_selection(
                &custom_sel,
                Some(&official_override),
                &primary_providers
            ),
            custom_sel
        );
    }

    #[test]
    fn official_global_smart_preserves_jev_gateway_through_normalize_and_merge() {
        let input = json!({
            "presets": [{
                "id": OFFICIAL_GLOBAL_SMART_ID,
                "name": OFFICIAL_GLOBAL_SMART_NAME,
                "official": true,
                "protocol": "anthropic",
                "pick": "smart",
                "poolMode": "exclude",
                "evaluator": "jev",
                "jevGateway": "custom",
                "jevEndpoint": "https://jev.example.com/v1/eval",
                "jevModel": "jev-pro",
                "jevApiKeyName": "JEV_CUSTOM_API_KEY",
                "savedAt": 99,
                "candidates": []
            }]
        });
        let out = norm(input);
        let first = &out["presets"][0];
        assert_eq!(first["evaluator"], "jev");
        assert_eq!(first["jevGateway"], "custom");
        assert_eq!(first["jevEndpoint"], "https://jev.example.com/v1/eval");
        assert_eq!(first["jevModel"], "jev-pro");
        assert_eq!(first["jevApiKeyName"], "JEV_CUSTOM_API_KEY");

        let ov = official_override_of(first).expect("jev override");
        let base_sel = json!({
            "version": 1,
            "mode": "auto",
            "presetId": OFFICIAL_GLOBAL_SMART_ID,
            "candidates": [
                { "providerId": "p1", "cli": "claude", "priority": 1, "enabled": true },
                { "providerId": "p2", "cli": "codex", "priority": 2, "enabled": true }
            ],
            "routing": { "version": 1, "provider": "smart", "tiering": "intelligence" }
        });
        let merged = merge_official_global_smart_selection(&base_sel, Some(&ov), &[]);
        assert_eq!(merged["routing"]["evaluator"], "jev");
        assert_eq!(merged["routing"]["gateway"], "custom");
        assert_eq!(
            merged["routing"]["endpoint"],
            "https://jev.example.com/v1/eval"
        );
        assert_eq!(merged["routing"]["model"], "jev-pro");
        assert_eq!(merged["routing"]["apiKeyName"], "JEV_CUSTOM_API_KEY");

        // Switching officialOverride back to `aux` strips JEV target fields.
        let aux_ov = json!({ "evaluator": "aux", "smartPreference": "quality" });
        let reverted = merge_official_global_smart_selection(&merged, Some(&aux_ov), &[]);
        assert_eq!(reverted["routing"]["evaluator"], "aux");
        assert!(reverted["routing"].get("gateway").is_none());
        assert!(reverted["routing"].get("endpoint").is_none());
        assert!(reverted["routing"].get("model").is_none());
        assert!(reverted["routing"].get("apiKeyName").is_none());
    }
}
