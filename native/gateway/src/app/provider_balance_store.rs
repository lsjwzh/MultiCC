//! Provider quota facts and observations use the existing durable cache.
use std::{path::Path, sync::Arc};

use multicc_core::{
    js, limit_cache_recorder, provider_catalog, provider_catalog_snapshot, provider_limit_store,
    provider_routing, quota_bar_view, quota_guard, subscription_cache, virtual_provider,
};
use serde_json::{json, Value};

use super::super::{providers::records, App};

fn snapshot(mut entry: Value, now: i64) -> Value {
    if !entry.is_object() || entry["kind"] == "availability" {
        return Value::Null;
    }
    let stale = entry["fetchedAt"]
        .as_f64()
        .is_some_and(|at| now as f64 - at > 600_000.);
    entry["stale"] = json!(stale);
    let bar = js::to_serde(&quota_bar_view::provider_limit(
        &js::from_serde(&entry),
        now as f64,
    ));
    if bar.is_null() {
        return Value::Null;
    }
    json!({"type":"provider_limit_updated","ok":true,"appType":entry["appType"],
        "providerId":entry["providerId"],"kind":entry["kind"],"fetchedAt":entry["fetchedAt"],
        "updatedAt":entry["updatedAt"],"stale":stale,"bar":bar,
        "dto":{"kind":if entry["kind"] == "balance" {"balance"} else {"window"}}})
}

fn store(
    root: &Path,
    now: f64,
    write: bool,
) -> Result<Option<provider_limit_store::Store>, String> {
    let db = root.join("provider-limit-cache.db");
    let legacy = root.join("provider-limit-cache.json");
    if legacy
        .try_exists()
        .map_err(|_| "provider limit legacy file unavailable")?
    {
        return provider_limit_store::Store::open(&db, Some(&legacy), now)
            .map(|(store, _)| Some(store));
    }
    if db
        .try_exists()
        .map_err(|_| "provider limit database unavailable")?
    {
        return provider_limit_store::Store::open_existing(&db).map(Some);
    }
    if write {
        return provider_limit_store::Store::open(&db, None, now).map(|(store, _)| Some(store));
    }
    Ok(None)
}

pub(crate) fn virtual_member(app: &App, provider: &Value, now: i64) -> Result<Value, String> {
    let kind = provider["appType"]
        .as_str()
        .ok_or("invalid provider type")?;
    let limits = store(&app.data_root, now as f64, false)?
        .map(|store| {
            store
                .snapshot()
                .map(|snapshot| js::to_serde(&snapshot)["entries"].clone())
        })
        .transpose()?
        .unwrap_or_default();
    let path = app.data_root.join("provider-limit-cache.db");
    let subscriptions = if path.is_file() {
        let raw = subscription_cache::access(&path.to_string_lossy(), r#"{"operation":"read"}"#)?;
        serde_json::from_str(&raw).map_err(|_| "invalid subscription cache")?
    } else {
        Value::Null
    };
    let env: serde_json::Map<String, Value> = std::env::vars()
        .filter(|(k, _)| k.starts_with("MULTICC_QUOTA_GUARD"))
        .map(|(k, v)| (k, v.into()))
        .collect();
    let config = quota_guard::Guard::new(Some(app.data_root.join("quota-guard.json")))
        .config(&js::from_serde(&env.into()), now as f64);
    let mut summaries = provider_catalog_snapshot::read(&app.data_root, &app.home_dir)?.providers;
    for row in &mut summaries {
        let key = format!("{kind}:{}", row["id"].as_str().unwrap_or_default());
        let (applies, effective) = quota_guard::effective_provider_config(
            &js::from_serde(&row["id"]),
            row.get("quotaGuard"),
            &config,
        );
        let verdict =
            quota_guard::guard_verdict(&js::from_serde(&limits[key]), &effective, now as f64);
        row["virtualGateAllowed"] = json!(
            row["egressIpAllowlist"]
                .as_array()
                .is_none_or(Vec::is_empty)
                && !(applies && js::to_serde(&verdict)["blocked"] == true)
        );
    }
    let input = json!({"providerId":provider["id"],"appType":kind,"virtual":provider["virtual"],
        "providers":summaries,"limits":limits,"subscriptions":subscriptions,"excluded":[],"now":now});
    let raw = virtual_provider::select(&input.to_string())?;
    let decision: Value =
        serde_json::from_str(&raw).map_err(|_| "invalid virtual provider decision")?;
    let member = decision["selectedId"]
        .as_str()
        .map(|id| json!({"id":id,"appType":kind}));
    Ok(json!({"ok":true,"member":member}))
}

fn operation(app: &App, input: Value) -> Result<Value, String> {
    let op = input["op"].as_str().unwrap_or_default();
    let kind = input["appType"].as_str().unwrap_or_default();
    let id = input["id"].as_str().unwrap_or_default();
    let now = input["now"].as_i64().unwrap_or_else(super::super::now_ms);
    if op == "list" {
        let rows = provider_catalog::list(&app.data_root, &app.home_dir, "")
            .map_err(|_| "provider catalog unavailable")?;
        let providers: Vec<_> = rows.into_iter().map(|row| {
            json!({"appType":row["appType"],"id":row["id"],"name":row["name"].as_str().unwrap_or_default()})
        }).collect();
        return Ok(json!({"ok":true,"providers":providers}));
    }
    let Some(provider) = records::lookup(app, kind, id)? else {
        return Ok(json!({"ok":true,"found":false}));
    };
    let kind = provider["appType"]
        .as_str()
        .ok_or("invalid provider type")?;
    match op {
        "facts" => {
            let mut target = provider_routing::targets::balance(&provider, id);
            if target.is_null()
                && super::super::web2api::Endpoint::of(&provider).is_some_and(|e| e.configured(app))
            {
                target =
                    json!({"providerId":id,"appType":kind,"strategy":super::super::web2api::ID});
            }
            if target.is_object() {
                target["egressIpAllowlist"] = provider["egressIpAllowlist"].clone();
            }
            Ok(json!({"ok":true,"found":true,"target":target,"provider":{
                "appType":kind,"id":id,"virtual":js::serde::truthy(&provider["virtual"]),
                "egressBinding":provider["egressBinding"],"egressIpAllowlist":provider["egressIpAllowlist"],
            }}))
        }
        "virtualMember" => virtual_member(app, &provider, now),
        "cached" => {
            let entry = store(&app.data_root, now as f64, false)?
                .map(|store| store.get(kind, id))
                .transpose()?
                .flatten()
                .map(|entry| js::to_serde(&entry))
                .unwrap_or_default();
            Ok(
                json!({"ok":true,"found":true,"snapshot":snapshot(entry.clone(), now),"entry":entry}),
            )
        }
        "record" => {
            let mut store =
                store(&app.data_root, now as f64, true)?.ok_or("quota cache unavailable")?;
            let result = &input["result"];
            let entry = if result["ok"] == true {
                let mut args = json!({"now":now,"dto":result["dto"],"bar":result["bar"]});
                let stage = limit_cache_recorder::request("dtoPrepare", &js::from_serde(&args));
                if !js::truthy(&stage) {
                    return Err("invalid provider quota observation".into());
                }
                args["stage"] = js::to_serde(&stage);
                let result = store.record_derived(
                    kind,
                    id,
                    "dtoFinish",
                    &js::from_serde(&args),
                    now as f64,
                )?;
                js::to_serde(&result)["entry"].clone()
            } else {
                let meta = json!({"reason":result["reason"],"detail":result["detail"],"strategy":result["strategy"]});
                js::to_serde(&store.record_failure(kind, id, &js::from_serde(&meta), now as f64)?)
            };
            Ok(json!({"ok":true,"snapshot":snapshot(entry, now)}))
        }
        _ => Err("unknown provider quota operation".into()),
    }
}

pub(in crate::app) async fn call(app: &Arc<App>, input: Value) -> Result<Value, String> {
    let app = app.clone();
    tokio::task::spawn_blocking(move || operation(&app, input))
        .await
        .map_err(|_| "provider quota operation failed")?
}
