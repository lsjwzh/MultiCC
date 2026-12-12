//! `/api/global-auto-provider` 与 `/api/global-auto-provider/preview`。
//!
//! 持久化在 `<data_root>/provider-defaults.json` 的 `globalAuto` 键下，保留原有
//! `claude` / `codex` / `subagent` 字段不变；试算接口直接复用 Rust
//! `global_auto_provider::build_selection` 与 `smart_routing::select_best`，
//! 让用户在设置页即可实时验证智能选型结果。
use std::path::Path;

use multicc_core::{
    auth_runtime,
    global_auto_provider::{self, GlobalAutoConfig},
    js,
    provider_defaults_store::ProviderDefaultsStore,
    provider_limit_store, provider_store, route_health,
    smart_routing::{
        self, ExternalVerdict, SmartCandidateInput, SmartPreference, SmartSelectRequest,
        TaskEvalInput,
    },
};
use serde_json::{json, Value};

use crate::intelligence_catalog_update;

const DEFAULTS_FILE: &str = "provider-defaults.json";
const PROVIDERS_FILE: &str = "providers.json";
const PRESETS_FILE: &str = "run-config-presets.json";
const LIMITS_FILE: &str = "provider-limit-cache.db";

/// The effective global smart policy: `provider-defaults.json` → `globalAuto`
/// folded with the saved edits on the 「全局智能」 preset. `None` when there is
/// no usable policy at all (absent or malformed).
pub fn load_config(data_root: &Path) -> Option<GlobalAutoConfig> {
    let store = ProviderDefaultsStore::open(data_root.join(DEFAULTS_FILE));
    let snap = js::to_serde(&store.snapshot());
    global_auto_provider::normalize_with_official_preset(
        snap.get("globalAuto").unwrap_or(&Value::Null),
        &super::run_config_presets::load_official_preset(data_root),
    )
    .ok()
}

fn read_config(data_root: &Path) -> GlobalAutoConfig {
    load_config(data_root).unwrap_or_default()
}

/// Keys of `globalAuto` that the 「全局智能」 preset now owns. A PUT carries
/// them into the preset's saved override (the single source of truth) and they
/// are not kept in `globalAuto` any more, so no stale copy can resurface.
fn owns(key: &str) -> bool {
    matches!(
        key,
        "excludedProviders"
            | "customRules"
            | "smartPreference"
            | "evaluator"
            | "allowAutoEffort"
            | "preferMaxQuota"
            | "reevalIntervalMs"
            | "sticky"
            | "allowCrossTrust"
    )
}

fn read_providers(data_root: &Path) -> Vec<Value> {
    match provider_store::read(&data_root.join(PROVIDERS_FILE)) {
        Ok(Some(v)) => v
            .as_array()
            .or_else(|| v.get("providers").and_then(Value::as_array))
            .cloned()
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

fn read_presets(data_root: &Path) -> Vec<Value> {
    let Ok(bytes) = std::fs::read(data_root.join(PRESETS_FILE)) else {
        return Vec::new();
    };
    serde_json::from_slice::<Value>(&bytes)
        .ok()
        .and_then(|v| v.get("presets").and_then(Value::as_array).cloned())
        .unwrap_or_default()
}

fn read_limit_entries(data_root: &Path) -> Value {
    let file = data_root.join(LIMITS_FILE);
    if !file.exists() {
        return Value::Null;
    }
    provider_limit_store::Store::open_existing(&file)
        .ok()
        .and_then(|s| s.snapshot().ok())
        .map(|v| js::to_serde(&v))
        .unwrap_or(Value::Null)
}

/// `GET /api/global-auto-provider`
pub fn get(data_root: &Path) -> (u16, Value) {
    let config = read_config(data_root);
    let providers = read_providers(data_root);
    let presets = read_presets(data_root);
    let active_selection =
        global_auto_provider::build_selection(&config, &providers, &presets, "claude");
    let effective_candidates = active_selection
        .as_ref()
        .and_then(|s| s["candidates"].as_array())
        .map(Vec::len)
        .unwrap_or(0);
    let now = auth_runtime::now_ms() as f64;
    let limit_snapshot = read_limit_entries(data_root);
    if let Some(entries_map) = limit_snapshot.get("entries").and_then(Value::as_object) {
        for (k, entry) in entries_map {
            if let Some((cli, pid)) = k.split_once(':') {
                route_health::sync_limit_entry(Some(data_root), cli, pid, entry, now);
            }
        }
    }
    (
        200,
        json!({
            "ok": true,
            "config": config,
            "effectiveCandidates": effective_candidates,
            "intelligenceCatalog": intelligence_catalog_update::status_payload(false),
            "taskEvalRules": crate::task_eval_rules_update::status_payload(),
            "auxStatus": super::aux_transport::status_summary(data_root),
            "routeHealth": route_health::status_snapshot(Some(data_root), now),
        }),
    )
}

/// `PUT /api/global-auto-provider`
pub fn put(data_root: &Path, body: &Value) -> (u16, Value) {
    let source = body.get("config").unwrap_or(body);
    let normalized = match global_auto_provider::normalize(source) {
        Ok(cfg) => cfg,
        Err(error) => {
            return (
                400,
                json!({
                    "ok": false,
                    "error": error,
                    "code": "invalid_global_auto_provider"
                }),
            );
        }
    };
    // Exactly one 「全局智能」: the smart fields written here land on the preset's
    // saved override, the same store the run-config dialog writes to. A body
    // that names none of them leaves that override alone.
    let source_obj = source.as_object();
    let carries_smart_fields = source_obj.is_some_and(|object| {
        object.keys().any(|key| owns(key))
            || object
                .get("smart")
                .and_then(Value::as_object)
                .is_some_and(|smart| smart.keys().any(|key| owns(key)))
    });
    if carries_smart_fields {
        // Preset-shaped copy of the validated smart fields (the preset keeps
        // them flat; `globalAuto` nests some under `smart`).
        let fields = json!({
            "excludedProviders": normalized.excluded_providers,
            "customRules": normalized.smart.custom_rules,
            "smartPreference": normalized.smart.preference,
            "evaluator": normalized.smart.evaluator,
            "allowAutoEffort": normalized.smart.allow_auto_effort,
            "preferMaxQuota": normalized.smart.prefer_max_quota,
            "reevalIntervalMs": normalized.smart.reeval_interval_ms,
            "sticky": normalized.smart.sticky,
            "savedAt": auth_runtime::now_ms(),
        });
        if super::run_config_presets::store_official_override(data_root, &fields).is_err() {
            return (
                500,
                json!({
                    "ok": false,
                    "error": "全局智能预设保存失败",
                    "code": "preset_store_write_failed"
                }),
            );
        }
    }
    let defaults_file = data_root.join(DEFAULTS_FILE);
    let _guard = match multicc_core::provider_store::lock(&defaults_file) {
        Ok(guard) => guard,
        Err(code) => {
            return (
                500,
                json!({"ok":false,"error":"全局自动 Provider 配置保存失败","code":code}),
            )
        }
    };
    let mut store = ProviderDefaultsStore::open(defaults_file);
    let mut next = js::to_serde(&store.snapshot());
    if !next.is_object() {
        next = json!({ "claude": null, "codex": null });
    }
    let mut serialized = serde_json::to_value(&normalized).unwrap_or(Value::Null);
    if let Some(object) = serialized.as_object_mut() {
        for key in ["excludedProviders", "allowCrossTrust"] {
            object.remove(key);
        }
        if let Some(smart) = object.get_mut("smart").and_then(Value::as_object_mut) {
            for key in [
                "customRules",
                "preference",
                "evaluator",
                "allowAutoEffort",
                "preferMaxQuota",
                "reevalIntervalMs",
                "sticky",
            ] {
                smart.remove(key);
            }
        }
    }
    if let Some(obj) = next.as_object_mut() {
        obj.insert("globalAuto".to_string(), serialized);
    }
    if let Err(code) = store.commit(js::from_serde(&next)) {
        return (
            500,
            json!({
                "ok": false,
                "error": "全局自动 Provider 配置保存失败",
                "code": code
            }),
        );
    }
    get(data_root)
}

/// `POST /api/global-auto-provider/preview`（同步入口，纯本地评估，保留给单元测试与离线调用）
pub fn preview(data_root: &Path, body: &Value) -> (u16, Value) {
    preview_with_verdict(data_root, body, None)
}

fn build_preview_candidates(
    data_root: &Path,
    selection: &Value,
    providers: &[Value],
    home_cli: &str,
    now: f64,
) -> Vec<SmartCandidateInput> {
    let limit_snapshot = read_limit_entries(data_root);
    let entries_map = limit_snapshot.get("entries").and_then(Value::as_object);
    selection["candidates"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(idx, row)| {
            let pid = row["providerId"].as_str().unwrap_or("").to_string();
            let cli = row["cli"].as_str().unwrap_or(home_cli).to_string();
            let meta = providers
                .iter()
                .find(|p| p["id"].as_str() == Some(pid.as_str()));
            let app_type =
                meta.and_then(|p| p["appType"].as_str())
                    .unwrap_or(if cli.starts_with("codex") {
                        "codex"
                    } else {
                        "claude"
                    });
            let limit_entry = entries_map
                .and_then(|m| m.get(&format!("{app_type}:{pid}")))
                .cloned();
            if let Some(ref entry) = limit_entry {
                route_health::sync_limit_entry(Some(data_root), &cli, &pid, entry, now);
            }
            let model = row["model"]
                .as_str()
                .or_else(|| meta.and_then(|p| p["model"].as_str()))
                .map(str::to_string);
            // 线路级信号只看 provider/CLI 层（model=None），型号级阻断走 blocked_models。
            let route_health_sig =
                route_health::evaluate_route(Some(data_root), &cli, &pid, None, now);
            let model_options: Vec<String> = meta
                .and_then(|p| p["modelOptions"].as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let mut pool_models: Vec<String> = model.iter().cloned().collect();
            pool_models.extend(model_options.iter().cloned());
            let blocked_models =
                route_health::blocked_models(Some(data_root), &cli, &pid, &pool_models, now);
            SmartCandidateInput {
                index: idx,
                cli,
                provider_id: pid.clone(),
                provider_name: meta
                    .and_then(|p| p["name"].as_str())
                    .map(str::to_string)
                    .unwrap_or(pid),
                enabled: true,
                model,
                model_options,
                auto_model: row["autoModel"] == true,
                effort: row["effort"].as_str().map(str::to_string),
                priority: row["priority"].as_i64().unwrap_or(idx as i64 + 1),
                is_official: meta.is_some_and(|p| p["isOfficial"] == true),
                cli_available: true,
                limit_entry,
                guard_blocked_reason: None,
                in_flight_turns: 0,
                claude_workflow: None,
                route_health: Some(route_health_sig),
                blocked_models,
            }
        })
        .collect()
}

/// `POST /api/global-auto-provider/preview`（异步入口：默认优先 Aux 辅助模型语义判定，超时或未配置自动回退本地规则）
pub async fn preview_async(data_root: &Path, home_dir: &Path, body: &Value) -> (u16, Value) {
    let text = body
        .get("text")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("帮我重构核心路由状态机并分析全部并发边界 case")
        .to_string();
    let home_cli = body
        .get("cli")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("claude")
        .to_string();
    let config = match body.get("config") {
        Some(raw) if raw.is_object() => match global_auto_provider::normalize(raw) {
            Ok(cfg) => cfg,
            Err(error) => {
                return (
                    400,
                    json!({
                        "ok": false,
                        "error": error,
                        "code": "invalid_global_auto_provider"
                    }),
                )
            }
        },
        _ => {
            let root = data_root.to_path_buf();
            tokio::task::spawn_blocking(move || read_config(&root))
                .await
                .unwrap_or_default()
        }
    };
    let evaluator = body
        .get("evaluator")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(config.smart.evaluator.as_str())
        .to_string();
    let timeout_ms = config.smart.aux_timeout_ms;
    let preference = SmartPreference::parse(Some(&config.smart.preference));
    // 在调用 Aux 之前，同步额度/异常健康账本并构建「候选线路 + 模型智能表 + effort 表」传给 AI
    let root_for_notes = data_root.to_path_buf();
    let mut preview_cfg_for_aux = config.clone();
    preview_cfg_for_aux.enabled = true;
    let home_cli_for_aux = home_cli.clone();
    let (health_notes, candidate_catalog) = tokio::task::spawn_blocking(move || {
        let now = auth_runtime::now_ms() as f64;
        let limit_snapshot = read_limit_entries(&root_for_notes);
        if let Some(entries_map) = limit_snapshot.get("entries").and_then(Value::as_object) {
            for (k, entry) in entries_map {
                if let Some((cli, pid)) = k.split_once(':') {
                    route_health::sync_limit_entry(Some(&root_for_notes), cli, pid, entry, now);
                }
            }
        }
        let notes = route_health::active_context_notes(Some(&root_for_notes), now);
        let providers = read_providers(&root_for_notes);
        let presets = read_presets(&root_for_notes);
        let specs = global_auto_provider::build_selection(
            &preview_cfg_for_aux,
            &providers,
            &presets,
            &home_cli_for_aux,
        )
        .map(|sel| {
            let cands =
                build_preview_candidates(&root_for_notes, &sel, &providers, &home_cli_for_aux, now);
            smart_routing::build_aux_candidate_specs(
                &cands,
                now,
                5.0 * 60_000.0,
                preview_cfg_for_aux.smart.allow_auto_effort,
            )
        })
        .unwrap_or_default();
        (notes, specs)
    })
    .await
    .unwrap_or_default();
    let eval_input = TaskEvalInput {
        text,
        route_health_notes: health_notes,
        candidate_catalog,
        preference: Some(preference),
        custom_rules: smart_routing::clean_custom_rules(&config.smart.custom_rules),
        ..Default::default()
    };
    let external = super::smart_eval::evaluate_for_smart(
        data_root,
        home_dir,
        None,
        &eval_input,
        &evaluator,
        timeout_ms,
    )
    .await;
    let root = data_root.to_path_buf();
    let body_owned = body.clone();
    tokio::task::spawn_blocking(move || preview_with_verdict(&root, &body_owned, external))
        .await
        .unwrap_or_else(|_| {
            (
                500,
                json!({"ok": false, "error": "试算任务执行失败", "code": "preview_failed"}),
            )
        })
}

fn preview_with_verdict(
    data_root: &Path,
    body: &Value,
    external_verdict: Option<ExternalVerdict>,
) -> (u16, Value) {
    let text = body
        .get("text")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("帮我重构核心路由状态机并分析全部并发边界 case");
    let home_cli = body
        .get("cli")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("claude");
    let config = match body.get("config") {
        Some(raw) if raw.is_object() => match global_auto_provider::normalize(raw) {
            Ok(cfg) => cfg,
            Err(error) => {
                return (
                    400,
                    json!({
                        "ok": false,
                        "error": error,
                        "code": "invalid_global_auto_provider"
                    }),
                )
            }
        },
        _ => read_config(data_root),
    };
    let mut preview_cfg = config.clone();
    preview_cfg.enabled = true;
    let providers = read_providers(data_root);
    let presets = read_presets(data_root);
    let Some(selection) =
        global_auto_provider::build_selection(&preview_cfg, &providers, &presets, home_cli)
    else {
        return (
            200,
            json!({
                "ok": true,
                "demand": smart_routing::evaluate_task(&TaskEvalInput {
                    text: text.to_string(),
                    external_verdict,
                    ..Default::default()
                }),
                "auxStatus": super::aux_transport::status_summary(data_root),
                "chosen": null,
                "alternatives": [],
                "reasonSummary": "当前范围内可用线路不足 2 条，无法组成自动切换池（请先配置至少 2 条线路或放宽信任域/CLI 限制）",
            }),
        );
    };

    let now = auth_runtime::now_ms() as f64;
    let candidates = build_preview_candidates(data_root, &selection, &providers, home_cli, now);

    let health_notes: Vec<String> = candidates
        .iter()
        .filter_map(|c| c.route_health.as_ref().and_then(|h| h.context_note.clone()))
        .collect();

    let result = smart_routing::select_best(&SmartSelectRequest {
        home_cli: home_cli.to_string(),
        now_ms: now,
        stale_after_ms: 5.0 * 60_000.0,
        task: TaskEvalInput {
            text: text.to_string(),
            external_verdict,
            route_health_notes: health_notes,
            ..Default::default()
        },
        candidates,
        attempted_provider_ids: vec![],
        sticky_cli: None,
        sticky_provider_id: None,
        sticky: preview_cfg.smart.sticky,
        prefer_max_quota: preview_cfg.smart.prefer_max_quota,
        allow_auto_effort: preview_cfg.smart.allow_auto_effort,
        allow_cross_cli: preview_cfg.allow_cross_cli,
        allow_cross_trust: preview_cfg.allow_cross_trust,
        background_active: false,
        preference: SmartPreference::parse(Some(&preview_cfg.smart.preference)),
        sticky_hysteresis: smart_routing::DEFAULT_STICKY_HYSTERESIS,
        cross_cli_penalty: smart_routing::DEFAULT_CROSS_CLI_PENALTY,
    });

    (
        200,
        json!({
            "ok": true,
            "demand": result.demand,
            "chosen": result.chosen,
            "alternatives": result.alternatives,
            "skipped": result.skipped,
            "reasonSummary": result.reason_summary,
            "healthNotes": result.health_notes,
            "routeHealth": route_health::status_snapshot(Some(data_root), now),
            "auxStatus": super::aux_transport::status_summary(data_root),
        }),
    )
}
