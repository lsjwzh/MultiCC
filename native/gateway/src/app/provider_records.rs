//! Disk operations used by provider management and relay source routes.
use std::{path::Path, sync::Arc};

use multicc_core::{
    cc_switch, js, provider_catalog, provider_catalog_snapshot, provider_defaults_store,
    provider_routing, provider_store, provider_writes as writes, random_id, virtual_provider,
};
use serde_json::{json, Value};

use super::App;

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

pub(in crate::app) fn lookup(app: &App, kind: &str, id: &str) -> Result<Option<Value>, String> {
    if id.is_empty() {
        return Ok(None);
    }
    provider_catalog::lookup(&app.data_root, &app.home_dir, kind, id)
        .map_err(|_| "provider lookup failed".to_string())
}

pub(in crate::app) fn summary(app: &App, kind: &str, id: &str) -> Result<Option<Value>, String> {
    lookup(app, kind, id)?
        .map(|row| {
            provider_catalog_snapshot::summarize(&app.home_dir, &row).map_err(str::to_string)
        })
        .transpose()
}

fn defaults(path: &Path) -> Result<provider_defaults_store::ProviderDefaultsStore, String> {
    let store = provider_defaults_store::ProviderDefaultsStore::open(path.to_owned());
    store.assert_readable()?;
    Ok(store)
}

fn write_provider(app: &App, op: &str, request: &Value) -> Result<Value, String> {
    let file = app.data_root.join("providers.json");
    let _lock = provider_store::lock(&file)?;
    let previous = provider_store::read(&file)?;
    let records = Value::Array(provider_store::records(&previous)?);
    let kind = text(request, "appType");
    let id = text(request, "id");
    let empty = serde_json::Map::new();
    let input = request["body"].as_object().unwrap_or(&empty);
    let normalized = if writes::APP_TYPES.contains(&kind) {
        provider_catalog::normalize_id(&app.data_root, &app.home_dir, kind, &json!(id))?
    } else {
        json!(id)
    };
    let existing = records
        .as_array()
        .into_iter()
        .flatten()
        .find(|row| row["appType"] == kind && row["id"] == id);
    let mut facts = writes::WriteFacts {
        official_catalog_mounted: true,
        id_is_official: provider_catalog::is_official_provider_id(kind, Some(&json!(id))),
        normalized_id_is_official: provider_catalog::is_official_provider_id(
            kind,
            Some(&normalized),
        ),
        normalized_id: normalized.as_str().map(str::to_string),
        port: app.public_port().to_string(),
        ..Default::default()
    };
    if op == "create" {
        facts.new_id = random_id::random_uuid_v4().map_err(|error| error.to_string())?;
        facts.now_ms = crate::app::now_ms() as f64;
        if let Some(row) = writes::assemble_create_record(input, &facts)? {
            facts.assembled_is_official =
                provider_catalog::is_official(&row).map_err(|_| "invalid provider settings")?;
        }
    }
    loop {
        let decision = match op {
            "create" => writes::create_provider(&records, input, &facts),
            "update" => writes::update_provider(&records, kind, id, input, existing, &facts),
            "delete" => writes::delete_provider(&records, kind, id, &facts),
            _ => return Err("unknown provider write".into()),
        }?;
        match decision {
            writes::Commit::Save { records, result } => {
                provider_store::atomic_write(
                    &file,
                    &provider_store::with_records(previous, records),
                )?;
                return Ok(result);
            }
            writes::Commit::OfficialCatalogEntry { app_type } => {
                return summary(app, &app_type, &format!("{app_type}-official"))?
                    .ok_or_else(|| "official provider not found".to_string());
            }
            writes::Commit::Answer { result } => return Ok(result),
            writes::Commit::NeedsVirtualPlan if facts.virtual_plan.is_none() => {
                let catalog = provider_catalog_snapshot::read(&app.data_root, &app.home_dir)?;
                let (kind, id) = if op == "create" {
                    (text(&request["body"], "appType"), facts.new_id.as_str())
                } else {
                    (kind, id)
                };
                let spec = input
                    .get("virtual")
                    .or_else(|| existing.and_then(|row| row.get("virtual")));
                facts.virtual_plan = Some(virtual_provider::validate_record(&json!({
                    "appType": kind, "id": id, "virtual": spec, "providers": catalog.providers,
                }))?);
            }
            _ => return Err("invalid provider write decision".into()),
        }
    }
}

fn import(app: &App) -> Result<Value, String> {
    let path = app.home_dir.join(".cc-switch/cc-switch.db");
    let rows = match cc_switch::read(&path) {
        Ok(rows) => rows,
        Err(cc_switch::ReadError::Missing) => {
            return Ok(json!({"ok":false,"error":{
                "message":format!("CC-Switch database was not found at {}.", path.display()),
                "code":"CC_SWITCH_DB_NOT_FOUND","reason":"database-not-found",
            }}))
        }
        Err(cc_switch::ReadError::Open(_)) => {
            return Ok(json!({"ok":false,"error":{
                "message":"Could not open the CC-Switch database. Check that the file is readable, then retry.",
                "code":"CC_SWITCH_DB_OPEN_FAILED","reason":"database-open-failed",
            }}))
        }
        Err(cc_switch::ReadError::Query(error)) => return Err(error.to_string()),
    };
    let file = app.data_root.join("providers.json");
    let _lock = provider_store::lock(&file)?;
    let previous = provider_store::read(&file)?;
    let records = provider_store::records(&previous)?;
    let now = crate::app::now_ms();
    let (records, result) =
        provider_routing::import::refresh(records, &rows, &app.public_port().to_string(), || now)?;
    provider_store::atomic_write(
        &file,
        &provider_store::with_records(previous, records.into()),
    )?;
    Ok(json!({"ok":true,"result":result}))
}

fn relay_facts(app: &App, kind: &str, id: &str, import: bool) -> Result<Value, String> {
    let row = lookup(app, kind, id)?;
    let provider = row.as_ref().map(|row| json!({"name":row["name"]}));
    let summary = row
        .as_ref()
        .map(|row| provider_catalog_snapshot::summarize(&app.home_dir, row))
        .transpose()?;
    let mut answer = json!({
        "ok": true, "provider": provider, "summary": summary,
    });
    if import {
        let token = row
            .as_ref()
            .filter(|row| row["builtinOfficial"] != true)
            .map(|row| {
                provider_routing::targets::import_token(kind, row, &app.public_port().to_string())
            });
        answer["token"] = json!(token);
    }
    Ok(answer)
}

// Keep the saved default for re-enabling, but never offer a disabled terminal
// as the effective default (including when the other CLI's default is edited).
fn visible_defaults(app: &App, mut values: Value) -> Result<Value, String> {
    let logins = provider_catalog::LocalLogins::read(&app.data_root)?;
    for kind in writes::APP_TYPES {
        if logins.terminal_disabled(text(&values, kind)) {
            values[kind] = Value::Null;
        }
    }
    Ok(json!({"ok":true, "defaults":values}))
}

fn operation(app: &App, request: Value) -> Result<Value, String> {
    let op = text(&request, "op");
    let kind = text(&request, "appType");
    let id = text(&request, "id");
    let file = app.data_root.join("provider-defaults.json");
    match op {
        "create" | "update" | "delete" => {
            Ok(json!({"ok":true,"result":write_provider(app, op, &request)?}))
        }
        "localLogin" => {
            let disabled = request["disabled"]
                .as_bool()
                .ok_or("invalid disabled flag")?;
            provider_catalog::LocalLogins::set_disabled(&app.data_root, kind, id, disabled)?;
            Ok(json!({"ok":true}))
        }
        "import" => import(app),
        "usageStats" | "v1Providers" => {
            let catalog = provider_catalog_snapshot::read(&app.data_root, &app.home_dir)?;
            if op == "usageStats" {
                Ok(json!({
                    "ok": true,
                    "stats": super::super::provider_catalog_stats::read_with_records(
                        &app.data_root,
                        &catalog.providers,
                        app.session_records().ok().as_deref(),
                    ),
                }))
            } else {
                let rows: Vec<_> = catalog
                    .providers
                    .into_iter()
                    .filter(|row| kind.is_empty() || row["appType"] == kind)
                    .collect();
                Ok(json!({"ok":true,"providers":rows}))
            }
        }
        "defaultsGet" => visible_defaults(app, js::to_serde(&defaults(&file)?.snapshot())),
        "defaultsPersist" => {
            let _lock = provider_store::lock(&file)?;
            let mut store = defaults(&file)?;
            store.patch(js::from_serde(&request["next"]));
            let next = store.snapshot();
            store.commit(next.clone())?;
            visible_defaults(app, js::to_serde(&next))
        }
        "normalizeId" => {
            let cli = text(&request, "cli");
            let id = &request["id"];
            let normalized = if writes::APP_TYPES.contains(&cli) {
                provider_catalog::normalize_default(&app.data_root, &app.home_dir, cli, id)?
            } else {
                id.clone()
            };
            let disabled = normalized.is_null() && writes::APP_TYPES.contains(&cli);
            Ok(json!({"ok":true,"id":normalized,"disabled":disabled}))
        }
        "providerSummary" => Ok(json!({"ok":true,"summary":summary(app, kind, id)?})),
        "relayShareFacts" | "relayImportFacts" => {
            relay_facts(app, kind, id, op == "relayImportFacts")
        }
        _ => Err("unknown provider operation".into()),
    }
}

fn failed(message: String) -> Value {
    if message.starts_with("RELAY_TOKEN_INVALID:") {
        return json!({"ok":false,"code":"RELAY_TOKEN_INVALID","error":{
            "message":"共享凭据必须为 8–128 位无空格 ASCII 字符"
        }});
    }
    json!({"ok":false,"error":{"message":message}})
}

pub(super) async fn call(app: &Arc<App>, request: Value) -> Value {
    let app = app.clone();
    match tokio::task::spawn_blocking(move || operation(&app, request)).await {
        Ok(Ok(answer)) => answer,
        Ok(Err(message)) => failed(message),
        Err(_) => failed("provider operation failed".into()),
    }
}

pub(super) async fn share_call(app: &Arc<App>, mut request: Value) -> Value {
    use super::super::agy_accounts::relay_share_operation;

    let id = request["id"].clone();
    let result = match text(&request, "op") {
        "relayShareCreate" => {
            request["providerId"] = id;
            relay_share_operation(app, "create", request)
                .await
                .map(|mut value| {
                    value["ok"] = json!(true);
                    value
                })
        }
        "relaySharesList" => relay_share_operation(app, "list", request)
            .await
            .map(|shares| json!({"ok":true,"shares":shares})),
        "relayShareRevoke" => relay_share_operation(app, "revoke", id)
            .await
            .map(|share| json!({"ok":true,"share":share})),
        "relayShareCodeFacts" => match relay_share_operation(app, "getCredential", id).await {
            Ok(found) if found["ok"] == true && found["share"]["appType"] != "agy" => {
                let mut answer = call(
                    app,
                    json!({
                        "op":"relayShareFacts", "appType":found["share"]["appType"],
                        "id":found["share"]["providerId"]
                    }),
                )
                .await;
                answer["found"] = found;
                Ok(answer)
            }
            Ok(found) => Ok(json!({"ok":true,"found":found})),
            Err(error) => Err(error),
        },
        _ => return call(app, request).await,
    };
    result.unwrap_or_else(failed)
}
