use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use multicc_core::{
    account_subscription::official_root, codex_home_fs, durable_state, js, provider_store,
};
use serde_json::{json, Value};

use super::{blocking, error, App, Reply, Route};

fn account_file(lane: &Path, id: &str) -> PathBuf {
    lane.join(format!("{id}.json"))
}

fn data(file: &Path) -> Option<Value> {
    if !fs::symlink_metadata(file).ok()?.is_file() {
        return None;
    }
    provider_store::read(file)
        .ok()
        .flatten()
        .filter(Value::is_object)
}

fn describe(id: &str, row: &Value) -> Value {
    let hint = row["apiKey"]
        .as_str()
        .filter(|key| key.is_ascii() && key.len() >= 12)
        .map(|key| format!("…{}", &key[key.len() - 4..]))
        .unwrap_or_default();
    let timestamp = |key: &str| {
        row.get(key)
            .map(js::serde::js_to_number)
            .filter(|n| n.is_finite() && *n != 0.0)
    };
    json!({"id":id,"label":row["label"].as_str().unwrap_or(""),"keyHint":hint,
        "createdAt":timestamp("createdAt"),"updatedAt":timestamp("updatedAt")})
}

fn field(v: Option<&Value>) -> String {
    v.filter(|v| !v.is_null())
        .map(js::serde::js_string)
        .unwrap_or_default()
}

fn label(v: Option<&Value>) -> String {
    let clean = field(v)
        .chars()
        .filter(|c| !matches!(*c, '\x00'..='\x1f' | '\x7f'))
        .collect::<String>();
    js::JsString::from(clean.trim())
        .slice_units(0, 64)
        .to_string_lossy()
}

fn api_key(v: Option<&Value>) -> Result<String, Reply> {
    let key = field(v).trim().to_owned();
    if (8..=512).contains(&key.len()) && key.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        Ok(key)
    } else {
        Err(error(
            400,
            "API Key 格式无效（8–512 个可见字符，不能含空格）",
        ))
    }
}

/// Native CLI spawn callers may resolve the selected key from the same
/// credential file as the account-management API. Never use this in a DTO.
pub async fn read_cli_key(home: &Path, cli: &str, id: &str) -> Result<Option<String>, String> {
    if !matches!(cli, "commandcode" | "opencode") || !multicc_core::official_accounts::valid_id(id)
    {
        return Ok(None);
    }
    let lane = official_root(home).join("cli-keys").join(cli);
    let file = account_file(&lane, id);
    blocking(move || {
        let value = data(&file).unwrap_or_default();
        Ok(api_key(value.get("apiKey").filter(|v| v.is_string())).ok())
    })
    .await
}

pub(super) async fn handle(
    app: &Arc<App>,
    route: Route,
    cli: String,
    id: String,
    body: Value,
) -> Result<Reply, String> {
    use Route::*;
    if !matches!(cli.as_str(), "commandcode" | "opencode") {
        return Ok(error(404, "该 CLI 不支持 API Key 账户"));
    }
    let lane = official_root(&app.home_dir).join("cli-keys").join(&cli);
    match route {
        CliAccountsGet => {
            blocking(move || {
                let mut rows = Vec::new();
                if let Ok(entries) = fs::read_dir(&lane) {
                    for entry in entries.flatten() {
                        let name = entry.file_name();
                        let Some(id) = name
                            .to_str()
                            .and_then(|s| s.strip_suffix(".json"))
                            .filter(|id| multicc_core::official_accounts::valid_id(id))
                        else {
                            continue;
                        };
                        if let Some(row) = data(&entry.path()) {
                            rows.push(describe(id, &row));
                        }
                    }
                }
                rows.sort_by_key(|row| row["createdAt"].as_f64().unwrap_or_default() as i64);
                Ok((200, json!({"ok":true,"cli":cli,"accounts":rows})))
            })
            .await
        }
        CliAccountsPost => {
            let key = match api_key(body.get("apiKey")) {
                Ok(key) => key,
                Err(reply) => return Ok(reply),
            };
            blocking(move || {
                let id = codex_home_fs::random_hex(8).map_err(|e| e.message)?;
                let file = account_file(&lane, &id);
                let _guard = provider_store::lock(&file)?;
                let now = chrono::Utc::now().timestamp_millis();
                let row = json!({"apiKey":key,"label":label(body.get("label")),"createdAt":now,"updatedAt":now});
                provider_store::atomic_write(&file, &row)?;
                Ok((201, json!({"ok":true,"account":describe(&id,&row)})))
            }).await
        }
        CliAccountPatch => {
            if !multicc_core::official_accounts::valid_id(&id) {
                return Ok(error(404, "账户不存在"));
            }
            blocking(move || {
                let file = account_file(&lane, &id);
                let _guard = provider_store::lock(&file)?;
                let Some(mut row) = data(&file) else {
                    return Ok(error(404, "账户不存在"));
                };
                if let Some(key) = body.get("apiKey").filter(|v| *v != "") {
                    match api_key(Some(key)) {
                        Ok(key) => row["apiKey"] = json!(key),
                        Err(reply) => return Ok(reply),
                    }
                }
                if body.get("label").is_some() {
                    row["label"] = json!(label(body.get("label")));
                }
                row["updatedAt"] = json!(chrono::Utc::now().timestamp_millis());
                provider_store::atomic_write(&file, &row)?;
                Ok((200, json!({"ok":true,"account":describe(&id,&row)})))
            })
            .await
        }
        CliAccountDelete => {
            if !multicc_core::official_accounts::valid_id(&id) {
                return Ok(error(404, "账户不存在"));
            }
            let file = account_file(&lane, &id);
            let exists = blocking({
                let file = file.clone();
                move || Ok(data(&file).is_some())
            })
            .await?;
            if !exists {
                return Ok(error(404, "账户不存在"));
            }
            let released = release_references(app, &cli, &id).await?;
            blocking(move || {
                let _guard = provider_store::lock(&file)?;
                match fs::remove_file(file) {
                    Ok(()) => Ok(()),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                    Err(_) => Err("账户删除失败".into()),
                }
            })
            .await?;
            Ok((200, json!({"ok":true,"releasedSessions":released})))
        }
        _ => unreachable!("validated key account operation"),
    }
}

/// Serialize CLI account reference updates with standalone session writes.
async fn release_references(app: &App, cli: &str, id: &str) -> Result<usize, String> {
    let _writer = app.native_chat.records.lock().await;
    let root = app.data_root.clone();
    let cli = cli.to_owned();
    let id = id.to_owned();
    blocking(move || {
        let file = root.join("sessions.json");
        let Some(value) = durable_state::load_or_recover(&file)? else {
            return Ok(0);
        };
        let js::JsValue::Array(mut records) = value else {
            return Err("sessions.json payload is not an array".into());
        };
        let mut changed = 0;
        for row in &mut records {
            let js::JsValue::Object(properties) = row else {
                continue;
            };
            let Some((map_index, (_, js::JsValue::Object(accounts)))) = properties
                .iter_mut()
                .enumerate()
                .find(|(_, (name, _))| name == "cliAccounts")
            else {
                continue;
            };
            let before = accounts.len();
            accounts.retain(|(lane, account)| {
                !(lane == cli.as_str() && account == &js::JsValue::from(id.as_str()))
            });
            if accounts.len() == before {
                continue;
            }
            changed += 1;
            if accounts.is_empty() {
                properties.remove(map_index);
            }
        }
        if changed > 0 {
            durable_state::save(&file, "sessions", &js::JsValue::Array(records))?;
        }
        Ok(changed)
    })
    .await
}
