//! Picker usage is attributed by provider at event time in the daily ledger.
use multicc_core::{js::JsValue, provider_store, provider_usage, session_records::SessionRecords};
use serde_json::{json, Value};
use std::{collections::HashMap, path::Path};

#[allow(dead_code)]
pub(super) fn read(root: &Path, providers: &[Value]) -> Value {
    read_with_records(root, providers, None)
}

pub(super) fn read_with_records(
    root: &Path,
    providers: &[Value],
    records: Option<&SessionRecords>,
) -> Value {
    let Ok(Some(daily)) = provider_store::read(&root.join("token_daily.json")) else {
        return json!([]);
    };
    let windows = provider_usage::windows(&daily);
    let counts: HashMap<String, usize> = records
        .and_then(|owner| {
            owner
                .read(|tables| {
                    let mut map = HashMap::new();
                    for row in tables.sessions.values() {
                        let key = match row.get("provider") {
                            Some(JsValue::String(s)) if !s.is_empty() => s.to_string_lossy(),
                            _ => "_default_".to_owned(),
                        };
                        *map.entry(key).or_insert(0) += 1;
                    }
                    map
                })
                .ok()
        })
        .unwrap_or_else(|| {
            let mut map = HashMap::new();
            for s in super::directory_list::records(&root.join("sessions.json")).unwrap_or_default()
            {
                let key = s["provider"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("_default_")
                    .to_owned();
                *map.entry(key).or_insert(0) += 1;
            }
            map
        });
    let mut out = Vec::new();
    for (id, w) in windows.as_object().into_iter().flatten() {
        let mut stat = w["all"].clone();
        let p = providers
            .iter()
            .find(|p| p["id"] == *id && p["builtinOfficial"] != true);
        stat["providerId"] = json!(id);
        stat["providerName"] = json!(if id == "_default_" {
            "默认登录"
        } else {
            p.and_then(|p| p["name"].as_str()).unwrap_or(id)
        });
        stat["appType"] = json!(p.map(|p| &p["appType"]));
        stat["sessionCount"] = json!(counts.get(id).copied().unwrap_or(0));
        stat["totalTokens"] = provider_usage::number(
            provider_usage::value(&stat, "inputTokens")
                + provider_usage::value(&stat, "outputTokens"),
        );
        for k in ["today", "week", "month"] {
            stat[k] = w[k].clone();
        }
        out.push(stat);
    }
    out.sort_by(|a, b| {
        provider_usage::value(b, "totalTokens").total_cmp(&provider_usage::value(a, "totalTokens"))
    });
    out.into()
}
