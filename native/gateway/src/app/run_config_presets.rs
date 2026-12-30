//! `/api/run-config/presets` (was src/routes/run-config-presets.js): the
//! cross-device library of saved Auto candidate pools. Web localStorage and
//! the App's SharedPreferences are caches; `<data>/run-config-presets.json`
//! is the source of truth. Validation and merge are the
//! `multicc_core::run_config_presets` kernel; this file is the request shape,
//! the atomic write and the status codes the Node route had.

use std::path::Path;

use multicc_core::js::serde::js_json_stringify;
use multicc_core::{run_config_presets, state_file};
use serde_json::{json, Value};

use super::express::js_json_value;

/// Normalized there are at most 20 named + 5 recent presets; anything longer
/// is refused instead of truncated.
pub const MAX_BODY_ENTRIES: usize = 100;
pub const FILE_NAME: &str = "run-config-presets.json";
const SMART_RULES_FILE: &str = "run-config-smart-rules.json";
/// Where the user's edits to the built-in 「全局智能」 preset live. Kept out of
/// `presets` so the override can never take one of the 20 user-named slots,
/// be reordered by the merge, or be mistaken for a user preset by a reader
/// that does not know about it.
pub const OFFICIAL_OVERRIDE_KEY: &str = "officialOverride";

pub(super) fn get_smart_rules(data_root: &Path) -> (u16, Value) {
    let rules = match std::fs::read(data_root.join(SMART_RULES_FILE)) {
        Ok(bytes) => serde_json::from_slice::<String>(&bytes).map(Some).ok(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(None),
        Err(_) => None,
    };
    match rules {
        Some(rules) => (200, json!({ "ok": true, "customRules": rules })),
        None => (
            500,
            json!({ "error": "读取上次的自定义选线规则失败", "code": "smart_rules_read_failed" }),
        ),
    }
}

pub(super) fn put_smart_rules(data_root: &Path, body: &Value) -> (u16, Value) {
    let Some(rules) = body.get("customRules").and_then(Value::as_str) else {
        return (
            400,
            json!({ "error": "customRules 必须是字符串", "code": "invalid_smart_rules" }),
        );
    };
    let rules = json!(multicc_core::smart_routing::clean_custom_rules(rules).unwrap_or_default());
    if state_file::write_json_atomic(&data_root.join(SMART_RULES_FILE), &rules).is_err() {
        return (
            500,
            json!({ "error": "保存自定义选线规则失败", "code": "smart_rules_write_failed" }),
        );
    }
    (200, json!({ "ok": true, "customRules": rules }))
}

fn unavailable() -> (u16, Value) {
    (
        503,
        json!({
            "error": "运行配置预设接口尚未就绪，请更新原生模块",
            "code": "rust_backend_unavailable",
        }),
    )
}

/// A missing or corrupt file reads as no presets (they are rebuildable).
/// `(user presets, official override)`. Either half reads as absent when the
/// file is missing, corrupt or predates the key.
fn read_file(file: &Path) -> (Value, Option<Value>) {
    let Ok(bytes) = std::fs::read(file) else {
        return (json!([]), None);
    };
    let Some(Value::Object(object)) = js_json_value(&String::from_utf8_lossy(&bytes)) else {
        return (json!([]), None);
    };
    let presets = match object.get("presets") {
        Some(Value::Array(list)) => Value::Array(list.clone()),
        _ => json!([]),
    };
    let override_value = object
        .get(OFFICIAL_OVERRIDE_KEY)
        .filter(|value| value.is_object())
        .cloned();
    (presets, override_value)
}

/// Runs a client-sent official entry through the preset kernel and keeps only
/// the whitelisted, validated half of it. Folding the entry over the built-in
/// base first means the kernel always sees a complete, well-formed preset, so
/// a partial entry validates the same as a full one. `Err(())` means the
/// kernel refused it outright — the caller keeps whatever was already stored
/// rather than silently wiping the user's rules.
#[allow(clippy::result_unit_err)]
fn validated_override(entry: &Value) -> Result<Option<Value>, ()> {
    let requested = run_config_presets::official_override_of(entry);
    let folded = run_config_presets::official_preset_with_override(requested.as_ref());
    let input = js_json_stringify(&json!({ "presets": [folded] }));
    let output = run_config_presets::normalize(&input).map_err(|_| ())?;
    let accepted = presets_of(&output);
    let first = accepted
        .as_array()
        .and_then(|list| list.first())
        .ok_or(())?;
    Ok(run_config_presets::official_override_of(first))
}

/// Picks the official override to persist. An incoming list that carries no
/// official entry leaves the stored one alone: older clients (and the App
/// before it learns the key) drop the official preset from their payloads, and
/// a plain `PUT` from one of them must not wipe a rule the user set elsewhere.
/// Clearing is therefore explicit — send the official entry back at its
/// built-in values.
fn resolve_override(incoming: &[Value], stored: Option<Value>) -> Option<Value> {
    let Some(entry) = incoming
        .iter()
        .find(|item| run_config_presets::is_official_preset(item))
    else {
        return stored;
    };
    match validated_override(entry) {
        Ok(value) => value,
        Err(()) => stored,
    }
}

/// Cross-device merge for the override itself: newer `savedAt` wins, ties go
/// to the stored copy, matching how the kernel merges user presets.
fn merge_override(stored: Option<Value>, incoming: Option<Value>) -> Option<Value> {
    let saved_at = |value: &Option<Value>| -> i64 {
        value
            .as_ref()
            .and_then(|v| v.get("savedAt"))
            .and_then(Value::as_i64)
            .unwrap_or(0)
    };
    match (&stored, &incoming) {
        (Some(_), Some(_)) => {
            if saved_at(&incoming) > saved_at(&stored) {
                incoming
            } else {
                stored
            }
        }
        (None, Some(_)) => incoming,
        _ => stored,
    }
}

fn preset_list(body: &Value) -> Result<&Vec<Value>, String> {
    let list = match body {
        Value::Object(object) => object.get("presets"),
        _ => None,
    };
    let Some(Value::Array(list)) = list else {
        return Err("presets 必须是数组".into());
    };
    if list.len() > MAX_BODY_ENTRIES {
        return Err(format!("presets 最多 {MAX_BODY_ENTRIES} 条"));
    }
    Ok(list)
}

fn presets_of(output: &str) -> Value {
    match js_json_value(output) {
        Some(Value::Object(object)) => match object.get("presets") {
            Some(Value::Array(list)) => Value::Array(list.clone()),
            _ => json!([]),
        },
        _ => json!([]),
    }
}

fn invalid(error: String) -> (u16, Value) {
    let message = if error.is_empty() {
        "预设格式不正确".to_string()
    } else {
        error
    };
    (400, json!({ "error": message, "code": "invalid_presets" }))
}

fn strip_official(presets: Value) -> Value {
    let Value::Array(list) = presets else {
        return json!([]);
    };
    Value::Array(
        list.into_iter()
            .filter(|item| !run_config_presets::is_official_preset(item))
            .collect(),
    )
}

fn with_official(user_presets: Value, override_value: Option<&Value>) -> Value {
    let mut out = vec![run_config_presets::official_preset_with_override(
        override_value,
    )];
    if let Value::Array(list) = user_presets {
        for item in list {
            if !run_config_presets::is_official_preset(&item) {
                out.push(item);
            }
        }
    }
    Value::Array(out)
}

fn persist_and_answer(file: &Path, presets: Value, override_value: Option<Value>) -> (u16, Value) {
    let user_only = strip_official(presets);
    let mut document = json!({ "version": 1, "presets": user_only.clone() });
    if let (Some(object), Some(value)) = (document.as_object_mut(), override_value.clone()) {
        object.insert(OFFICIAL_OVERRIDE_KEY.to_owned(), value);
    }
    if state_file::write_json_atomic(file, &document).is_err() {
        return (
            500,
            json!({ "error": "预设保存失败", "code": "preset_store_write_failed" }),
        );
    }
    (
        200,
        json!({ "ok": true, "presets": with_official(user_only, override_value.as_ref()) }),
    )
}

/// Reads the stored `officialOverride` object from `<data_root>/run-config-presets.json`.
pub(crate) fn read_official_override(data_root: &Path) -> Option<Value> {
    let (_, override_value) = read_file(&data_root.join(FILE_NAME));
    override_value
}

/// Server-authoritative enrichment for `official:global-smart` selections:
/// merges stored `officialOverride` (`customRules`, `smartPreference`,
/// `excludedProviders`, `evaluator`, etc.) and backfills any missing current
/// primary providers (`claude` / `codex`) so stale mobile clients or transient
/// frontend catalog timeouts never drop rules or primary lines.
pub(crate) fn enrich_official_global_smart_selection(
    data_root: &Path,
    home_dir: &Path,
    selection: &Value,
) -> Value {
    if !run_config_presets::is_official_global_smart_selection(selection) {
        return selection.clone();
    }
    let official_override = read_official_override(data_root);
    let primary_providers =
        multicc_core::provider_catalog::list(data_root, home_dir, "").unwrap_or_default();
    run_config_presets::merge_official_global_smart_selection(
        selection,
        official_override.as_ref(),
        &primary_providers,
    )
}

/// Builds the default `official:global-smart` selection for brand-new tasks
/// when no prior `lastRuntime` or explicit provider choice exists. Returns
/// `None` when fewer than two usable primary providers are available so the
/// caller can fall back to the single available route.
pub(crate) fn build_default_smart_selection(
    data_root: &Path,
    home_dir: &Path,
    home_cli: &str,
) -> Option<Value> {
    let official_override = read_official_override(data_root);
    let preset = run_config_presets::official_preset_with_override(official_override.as_ref());
    let primary_providers =
        multicc_core::provider_catalog::list(data_root, home_dir, "").unwrap_or_default();
    let mut selection =
        run_config_presets::build_selection_from_preset(&preset, &primary_providers, home_cli)?;
    selection["presetId"] = json!(run_config_presets::OFFICIAL_GLOBAL_SMART_ID);
    Some(run_config_presets::merge_official_global_smart_selection(
        &selection,
        official_override.as_ref(),
        &primary_providers,
    ))
}

/// `GET /api/run-config/presets`.
pub fn get(data_root: &Path) -> (u16, Value) {
    let (stored, override_value) = read_file(&data_root.join(FILE_NAME));
    let input = js_json_stringify(&json!({ "presets": stored }));
    match run_config_presets::normalize(&input) {
        Ok(output) => (
            200,
            json!({
                "ok": true,
                "presets": with_official(presets_of(&output), override_value.as_ref()),
            }),
        ),
        Err(_) => unavailable(),
    }
}

/// `PUT /api/run-config/presets`: replace the whole list.
pub fn put(data_root: &Path, body: &Value) -> (u16, Value) {
    let list = match preset_list(body) {
        Ok(list) => list,
        Err(error) => return (400, json!({ "error": error, "code": "invalid_presets" })),
    };
    let user_only: Vec<Value> = list
        .iter()
        .filter(|item| !run_config_presets::is_official_preset(item))
        .cloned()
        .collect();
    let file = data_root.join(FILE_NAME);
    let override_value = resolve_override(list, read_file(&file).1);
    let input = js_json_stringify(&json!({ "presets": user_only }));
    match run_config_presets::normalize(&input) {
        Ok(output) => persist_and_answer(&file, presets_of(&output), override_value),
        Err(error) => invalid(error),
    }
}

/// `POST /api/run-config/presets/merge`: fold this device's entries in.
pub fn merge(data_root: &Path, body: &Value) -> (u16, Value) {
    let list = match preset_list(body) {
        Ok(list) => list,
        Err(error) => return (400, json!({ "error": error, "code": "invalid_presets" })),
    };
    let user_only: Vec<Value> = list
        .iter()
        .filter(|item| !run_config_presets::is_official_preset(item))
        .cloned()
        .collect();
    let file = data_root.join(FILE_NAME);
    let (stored, stored_override) = read_file(&file);
    // A merge is the cross-device fold, so an incoming override competes with
    // the stored one on savedAt instead of simply replacing it.
    let incoming_override = list
        .iter()
        .find(|item| run_config_presets::is_official_preset(item))
        .and_then(|entry| validated_override(entry).ok())
        .flatten();
    let override_value = merge_override(stored_override, incoming_override);
    let input = js_json_stringify(&json!({ "stored": stored, "incoming": user_only }));
    match run_config_presets::merge(&input) {
        Ok(output) => persist_and_answer(&file, presets_of(&output), override_value),
        Err(error) => invalid(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "multicc-presets-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn preset(id: &str, saved_at: i64) -> Value {
        json!({
            "id": id, "name": id, "protocol": "anthropic", "savedAt": saved_at,
            "candidates": [{"providerId": "a", "model": "m"}, {"providerId": "b", "model": "m"}],
        })
    }

    #[test]
    fn last_smart_rules_are_shared_and_an_explicit_clear_survives() {
        let dir = temp("smart-rules");
        assert!(get_smart_rules(&dir).1["customRules"].is_null());
        assert_eq!(
            put_smart_rules(&dir, &json!({"customRules": "  优先用包月订阅  "})).0,
            200
        );
        assert_eq!(get_smart_rules(&dir).1["customRules"], "优先用包月订阅");
        assert_eq!(put(&dir, &json!({"presets": [preset("one", 1)]})).0, 200);
        assert_eq!(put_smart_rules(&dir, &json!({"customRules": null})).0, 400);
        assert_eq!(get_smart_rules(&dir).1["customRules"], "优先用包月订阅");
        assert_eq!(put_smart_rules(&dir, &json!({"customRules": " "})).0, 200);
        assert_eq!(get_smart_rules(&dir).1["customRules"], "");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn missing_and_corrupt_files_return_only_official_presets() {
        let dir = temp("empty");
        let official = run_config_presets::official_global_smart_preset();
        assert_eq!(get(&dir), (200, json!({"ok": true, "presets": [official]})));
        std::fs::write(dir.join(FILE_NAME), "\u{feff}{\"presets\":[1]}").unwrap();
        assert_eq!(get(&dir).1["presets"], json!([official]));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The built-in official preset with the user's edits folded in.
    fn edited_official(rules: &str, excluded: &[&str], saved_at: i64) -> Value {
        let mut entry = run_config_presets::official_global_smart_preset();
        let object = entry.as_object_mut().unwrap();
        object.insert("customRules".into(), json!(rules));
        object.insert("excludedProviders".into(), json!(excluded));
        object.insert("savedAt".into(), json!(saved_at));
        entry
    }

    /// The whole point of 「全局智能」: edits to it are machine-wide, so a later
    /// read must hand back the saved rules instead of the built-in template.
    #[test]
    fn official_preset_edits_survive_a_round_trip() {
        let dir = temp("official");
        let (status, body) = put(
            &dir,
            &json!({ "presets": [edited_official("优先用完中转站额度", &["claude:relay-1"], 7)] }),
        );
        assert_eq!(status, 200, "{body}");
        let official = &body["presets"][0];
        assert_eq!(official["id"], run_config_presets::OFFICIAL_GLOBAL_SMART_ID);
        assert_eq!(official["customRules"], "优先用完中转站额度");
        assert_eq!(official["excludedProviders"], json!(["claude:relay-1"]));
        // Identity and shape still come from the built-in base.
        assert_eq!(official["pick"], "smart");
        assert_eq!(official["poolMode"], "exclude");
        assert_eq!(get(&dir).1["presets"][0], *official);

        // A client that knows nothing about the official entry (the App PUTs
        // its table without it) must not wipe the rules.
        let (status, body) = put(&dir, &json!({ "presets": [preset("one", 1)] }));
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["presets"][0]["customRules"], "优先用完中转站额度");

        // Clearing is explicit: send the official entry back at its defaults.
        let (status, body) = put(
            &dir,
            &json!({ "presets": [edited_official("", &[], 9), preset("one", 1)] }),
        );
        assert_eq!(status, 200, "{body}");
        assert!(body["presets"][0].get("customRules").is_none());
        assert_eq!(
            body["presets"][0],
            run_config_presets::official_global_smart_preset()
        );
        let written = std::fs::read_to_string(dir.join(FILE_NAME)).unwrap();
        assert!(!written.contains(OFFICIAL_OVERRIDE_KEY), "{written}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Cross-device fold: the newer edit wins, and a device that sends no
    /// official entry still inherits the stored one.
    #[test]
    fn official_override_merges_on_saved_at() {
        let dir = temp("official-merge");
        put(
            &dir,
            &json!({ "presets": [edited_official("老规则", &[], 10)] }),
        );
        let (_, body) = merge(
            &dir,
            &json!({ "presets": [edited_official("新规则", &[], 20)] }),
        );
        assert_eq!(body["presets"][0]["customRules"], "新规则");
        // Older incoming edit loses; stored wins ties.
        let (_, body) = merge(
            &dir,
            &json!({ "presets": [edited_official("更老", &[], 5)] }),
        );
        assert_eq!(body["presets"][0]["customRules"], "新规则");
        let (_, body) = merge(&dir, &json!({ "presets": [preset("two", 2)] }));
        assert_eq!(body["presets"][0]["customRules"], "新规则");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A stored entry may only change the whitelisted half; it can never
    /// redefine what 「全局智能」 is.
    #[test]
    fn official_override_cannot_redefine_the_preset() {
        let dir = temp("official-guard");
        let mut hostile = edited_official("规则", &[], 3);
        let object = hostile.as_object_mut().unwrap();
        object.insert("name".into(), json!("冒名"));
        object.insert("pick".into(), json!("order"));
        object.insert("poolMode".into(), json!("include"));
        object.insert("protocol".into(), json!("openai_responses"));
        let (status, body) = put(&dir, &json!({ "presets": [hostile] }));
        assert_eq!(status, 200, "{body}");
        let official = &body["presets"][0];
        assert_eq!(
            official["name"],
            run_config_presets::OFFICIAL_GLOBAL_SMART_NAME
        );
        assert_eq!(official["pick"], "smart");
        assert_eq!(official["poolMode"], "exclude");
        assert_eq!(official["protocol"], "anthropic");
        assert_eq!(official["customRules"], "规则");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn put_then_merge_persist_the_kernel_output() {
        let dir = temp("put");
        let (status, body) = put(
            &dir,
            &json!({ "presets": [run_config_presets::official_global_smart_preset(), preset("one", 1)] }),
        );
        assert_eq!(status, 200, "{body}");
        let written = std::fs::read_to_string(dir.join(FILE_NAME)).unwrap();
        assert!(written.starts_with("{\n  \"version\": 1,\n  \"presets\": [\n"));
        // Disk stores only user presets; API always prepends the official preset.
        assert!(!written.contains(run_config_presets::OFFICIAL_GLOBAL_SMART_ID));
        assert_eq!(get(&dir).1["presets"], body["presets"]);
        let (status, merged) = merge(&dir, &json!({ "presets": [preset("two", 2)] }));
        assert_eq!(status, 200);
        let ids: Vec<_> = merged["presets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["id"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(
            ids,
            [run_config_presets::OFFICIAL_GLOBAL_SMART_ID, "two", "one"]
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn bad_bodies_are_refused_without_writing() {
        let dir = temp("bad");
        assert_eq!(
            put(&dir, &json!({})),
            (
                400,
                json!({"error": "presets 必须是数组", "code": "invalid_presets"})
            )
        );
        assert_eq!(put(&dir, &json!([])).0, 400);
        let many: Vec<Value> = (0..101).map(|i| preset(&format!("p{i}"), i)).collect();
        assert_eq!(
            merge(&dir, &json!({ "presets": many })),
            (
                400,
                json!({"error": "presets 最多 100 条", "code": "invalid_presets"})
            )
        );
        assert!(!dir.join(FILE_NAME).exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_unwritable_store_is_a_500() {
        let dir = temp("ro");
        std::fs::create_dir_all(dir.join(FILE_NAME)).unwrap();
        assert_eq!(
            put(&dir, &json!({ "presets": [] })),
            (
                500,
                json!({"error": "预设保存失败", "code": "preset_store_write_failed"})
            )
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn build_default_smart_selection_uses_official_global_smart_and_honors_override() {
        let dir = temp("default-smart");
        let home = temp("default-smart-home");
        // Default catalog has both claude-official and codex-official (>= 2 usable providers).
        let selection = build_default_smart_selection(&dir, &home, "claude")
            .expect("smart selection with two official providers");
        assert_eq!(selection["mode"], "auto");
        assert_eq!(
            selection["presetId"],
            run_config_presets::OFFICIAL_GLOBAL_SMART_ID
        );
        assert_eq!(selection["routing"]["provider"], "smart");
        let ids: Vec<&str> = selection["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|c| c["providerId"].as_str())
            .collect();
        assert!(ids.contains(&"claude-official"));
        assert!(ids.contains(&"codex-official"));

        // Official override rules and excludedProviders are respected; excluding down to 1 line returns None.
        let mut override_entry = edited_official("simple -> fast", &["codex-official"], 100);
        override_entry["smartPreference"] = json!("quality");
        let (status, _) = put(&dir, &json!({ "presets": [override_entry] }));
        assert_eq!(status, 200);
        assert!(
            build_default_smart_selection(&dir, &home, "claude").is_none(),
            "fewer than 2 usable providers should return None so callers fall back"
        );

        // Adding a custom provider brings usable lines back to 2 and carries the override rules.
        std::fs::write(
            dir.join("providers.json"),
            json!([{
                "id": "custom-claude",
                "name": "Custom Claude",
                "appType": "claude",
                "apiFormat": "anthropic",
                "settingsConfig": { "env": { "ANTHROPIC_AUTH_TOKEN": "sk-test", "ANTHROPIC_BASE_URL": "https://example.test" } }
            }])
            .to_string(),
        )
        .unwrap();
        let with_custom = build_default_smart_selection(&dir, &home, "claude")
            .expect("smart selection with custom provider + claude-official");
        assert_eq!(with_custom["routing"]["customRules"], "simple -> fast");
        assert_eq!(with_custom["routing"]["preference"], "quality");
        let ids: Vec<&str> = with_custom["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|c| c["providerId"].as_str())
            .collect();
        assert!(ids.contains(&"claude-official"));
        assert!(ids.contains(&"custom-claude"));
        assert!(!ids.contains(&"codex-official"));

        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(home);
    }
}
