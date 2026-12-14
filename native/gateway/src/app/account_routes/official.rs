use std::{path::Path, sync::Arc};

use multicc_core::{
    account_subscription as paths, cli_login_identity, js,
    official_accounts::{self as store, Vendor},
    provider_credentials, provider_limit_store,
};
use serde_json::{json, Value};

use super::{blocking, error, App, Reply, Route};

pub(super) fn vendor(route: Route) -> Option<Vendor> {
    use Route::*;
    match route {
        ClaudeAccountsGet
        | ClaudeAccountsPost
        | ClaudeAccountActivate
        | ClaudeAccountLoginStatus
        | ClaudeAccountLoginCallback
        | ClaudeAccountRelogin
        | ClaudeAccountDelete
        | ClaudeAccountQuota => Some(Vendor::Claude),
        CodexAccountsGet
        | CodexAccountsPost
        | CodexAccountActivate
        | CodexAccountLoginStatus
        | CodexAccountLoginCallback
        | CodexAccountRelogin
        | CodexAccountDelete => Some(Vendor::Codex),
        _ => None,
    }
}

/// Erase one official account: its credentials, the isolated Claude home, the
/// stored row, the active-selection fallback and the cached login/refresh
/// state. Shared by `DELETE /api/:vendor/accounts/:id` and the provider-lane
/// delete, which treats an official-account lane like any other route.
pub(in crate::app) async fn delete_account(
    app: &Arc<App>,
    vendor: Vendor,
    id: &str,
) -> Result<(), String> {
    let root = paths::official_root(&app.home_dir);
    let data = app.data_root.clone();
    let _credential = super::refresh::credential_write(app, vendor, id).await;
    if vendor == Vendor::Claude {
        super::refresh::clear_isolated_claude(&app.home_dir, id).await?;
    }
    let account = id.to_owned();
    let result = blocking(move || {
        if store::selected(&data, vendor)? == account {
            store::select(&data, vendor, "global")?;
        }
        store::delete(&root, &account, vendor == Vendor::Claude).map_err(|e| e.message)?;
        Ok(())
    })
    .await;
    if result.is_ok() {
        app.account_subscription.logins.cancel(vendor, id).await;
        super::refresh::forget(app, vendor, id);
    }
    result
}

pub(super) async fn handle(
    app: &Arc<App>,
    route: Route,
    vendor: Vendor,
    id: String,
    body: &Value,
) -> Result<Reply, String> {
    use Route::*;
    let root = paths::official_root(&app.home_dir);
    let data = app.data_root.clone();
    let logins = &app.account_subscription.logins;
    match route {
        ClaudeAccountsGet | CodexAccountsGet => list(app, vendor).await,
        ClaudeAccountsPost | CodexAccountsPost => {
            let raw = body
                .get("label")
                .filter(|v| !v.is_null())
                .map(js::serde::js_string)
                .unwrap_or_default();
            let label = if vendor == Vendor::Codex {
                raw.chars()
                    .filter(|ch| !matches!(*ch, '\x00'..='\x1f' | '\x7f'))
                    .collect::<String>()
            } else {
                raw
            };
            let label = js::JsString::from(label.trim())
                .slice_units(0, 64)
                .to_string_lossy();
            let binding =
                match multicc_core::provider_registry::parse_egress_binding(body.as_object()) {
                    Ok(binding) => binding,
                    Err(message) => return Ok(error(400, &message)),
                };
            let id = blocking(move || {
                let id = vendor.create(&root, &label)?;
                if let Some(binding) = binding.filter(|v| !v.is_null()) {
                    if let Err(e) = store::save_egress_binding(&data, vendor, &id, binding) {
                        let _ = store::delete(&root, &id, vendor == Vendor::Claude);
                        return Err(format!("provider create failed: {e}"));
                    }
                }
                Ok(id)
            })
            .await?;
            let (status, response) = login_reply(app, vendor, &id, true).await;
            Ok((status, response))
        }
        ClaudeAccountActivate | CodexAccountActivate => {
            let home = app.home_dir.clone();
            blocking(move || {
                if id == "global"
                    && multicc_core::provider_catalog::LocalLogins::read(&data)?
                        .terminal_disabled(&vendor.provider_id("global"))
                {
                    return Ok(error(409, "本机登录已禁用，请先在 Provider 管理中启用"));
                }
                if id != "global" {
                    if !vendor.exists(&root, &id) {
                        return Ok(error(404, "账号不存在"));
                    }
                    if vendor.describe(&root, &id, now())["loggedIn"] != true {
                        return Ok(error(409, "请先完成该账号的登录"));
                    }
                }
                if store::select(&data, vendor, &id).is_err() {
                    return Ok(error(500, "账号切换保存失败"));
                }
                let provider_id = vendor.provider_id(&id);
                let provider = multicc_core::provider_catalog_snapshot::read(&data, &home)
                    .ok()
                    .and_then(|snapshot| {
                        snapshot
                            .providers
                            .into_iter()
                            .find(|p| p["id"] == provider_id)
                    });
                Ok((
                    200,
                    json!({"ok":true,"activeAccountId":id,"provider":provider}),
                ))
            })
            .await
        }
        ClaudeAccountDelete | CodexAccountDelete => {
            if id == "global" {
                return Ok(error(
                    409,
                    if vendor == Vendor::Codex {
                        "“同 Codex 终端”为内置线路，不能删除"
                    } else {
                        "“同 Claude 终端”为内置线路，不能删除"
                    },
                ));
            }
            if !store::valid_id(&id) {
                return Ok(error(400, "invalid official account id"));
            }
            delete_account(app, vendor, &id).await?;
            Ok((200, json!({"ok":true,"deletedProviderId":null})))
        }
        ClaudeAccountLoginStatus
        | CodexAccountLoginStatus
        | ClaudeAccountLoginCallback
        | CodexAccountLoginCallback
        | ClaudeAccountRelogin
        | CodexAccountRelogin
        | ClaudeAccountQuota => {
            let account = id.clone();
            let exists = blocking(move || Ok(vendor.exists(&root, &account))).await?;
            if !exists {
                return Ok(if route == ClaudeAccountQuota {
                    (404, json!({"status":"no_auth","error":"账号不存在"}))
                } else {
                    error(404, "account not found")
                });
            }
            match route {
                ClaudeAccountLoginStatus | CodexAccountLoginStatus => {
                    let mut status = logins.status(vendor, &id);
                    status["ok"] = json!(true);
                    status["accountId"] = json!(id);
                    Ok((200, status))
                }
                ClaudeAccountLoginCallback | CodexAccountLoginCallback => {
                    Ok(logins.paste(vendor, &id, body))
                }
                ClaudeAccountRelogin | CodexAccountRelogin => {
                    Ok(login_reply(app, vendor, &id, false).await)
                }
                ClaudeAccountQuota => quota(app, id).await,
                _ => unreachable!("validated account operation"),
            }
        }
        _ => unreachable!("validated vendor operation"),
    }
}

fn now() -> f64 {
    chrono::Utc::now().timestamp_millis() as f64
}

async fn login_reply(app: &Arc<App>, vendor: Vendor, id: &str, create: bool) -> Reply {
    let (result, reused) = match app.account_subscription.logins.begin(app, vendor, id).await {
        Ok((url, reused)) => (Ok(url), reused),
        Err(error) => (Err(error), false),
    };
    let mut response = json!({"ok":create || result.is_ok(),"accountId":id,"oauthUrl":result.as_ref().ok(),"reused":reused});
    if create {
        response["providerId"] = json!(vendor.provider_id(id));
    }
    let status = if create {
        201
    } else if result.is_ok() {
        200
    } else {
        502
    };
    if let Err(message) = result {
        response[if create { "loginError" } else { "error" }] = json!(message);
    }
    (status, response)
}

async fn list(app: &Arc<App>, vendor: Vendor) -> Result<Reply, String> {
    let data = app.data_root.clone();
    let home = app.home_dir.clone();
    let (active, disabled, mut rows) = blocking(move || {
        let root = paths::official_root(&home);
        let active = store::selected(&data, vendor)?;
        let provider_names = multicc_core::provider_catalog_snapshot::read(&data, &home)
            .ok()
            .map(|snapshot| snapshot.providers)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|row| {
                Some((
                    row["id"].as_str()?.to_owned(),
                    row["name"].as_str()?.to_owned(),
                ))
            })
            .collect::<std::collections::HashMap<_, _>>();
        let mut rows = vendor
            .ids(&root)
            .into_iter()
            .map(|id| {
                let mut row = vendor.describe(&root, &id, now());
                let provider_id = vendor.provider_id(&id);
                let name = provider_names.get(&provider_id);
                row["active"] = json!(active == id);
                row["providerId"] = json!(provider_id);
                row["providerName"] = json!(name);
                row
            })
            .collect::<Vec<_>>();
        rows.sort_by(|a, b| {
            a["createdAt"]
                .as_f64()
                .unwrap_or(0.0)
                .total_cmp(&b["createdAt"].as_f64().unwrap_or(0.0))
        });
        let disabled = multicc_core::provider_catalog::LocalLogins::read(&data)?
            .terminal_disabled(&vendor.provider_id("global"));
        Ok((active, disabled, rows))
    })
    .await?;
    let cli = cli_identity(app, vendor, &rows).await;
    for row in &mut rows {
        let id = row["id"].as_str().unwrap_or_default().to_owned();
        row["login"] = app.account_subscription.logins.status(vendor, &id);
        if vendor == Vendor::Claude {
            row["credential"] = super::refresh::status(app, vendor, &id);
        } else {
            row["refresh"] = super::refresh::status(app, vendor, &id);
        }
    }
    let mut global = json!({"id":"global","label":"本机 CLI 登录账号","global":true,"active":active=="global" && !disabled});
    if disabled {
        global["disabled"] = json!(true);
    }
    rows.insert(0, global);
    Ok((
        200,
        json!({"ok":true,"activeAccountId":active,"cliLogin":cli,"accounts":rows}),
    ))
}

fn same(a: &Value, b: &Value) -> bool {
    a.as_str()
        .zip(b.as_str())
        .is_some_and(|(a, b)| !a.trim().is_empty() && a.trim().eq_ignore_ascii_case(b.trim()))
}

async fn cli_identity(app: &App, vendor: Vendor, rows: &[Value]) -> Value {
    let own = || {
        rows.iter()
            .filter(|r| r["loggedIn"] == true && r["cliCopy"] != true)
    };
    if vendor == Vendor::Codex {
        let path = paths::codex_auth_file(&app.home_dir, "");
        let identity = tokio::fs::read_to_string(path)
            .await
            .ok()
            .and_then(|s| cli_login_identity::codex_identity(&s));
        let Some(identity) = identity.map(|v| js::to_serde(&v)) else {
            return json!({"loggedIn":false});
        };
        let in_store = own().any(|row| {
            same(&row["accountExternalId"], &identity["accountId"])
                && (identity["email"] == ""
                    || row["email"] == ""
                    || same(&row["email"], &identity["email"]))
        });
        return json!({"loggedIn":true,"email":identity["email"],"inStore":in_store});
    }
    let cli = super::refresh::read_global_claude(&app.home_dir).await;
    if cli["ok"] != true {
        return json!({"loggedIn":false});
    }
    let profile = super::refresh::claude_profile(app, &cli).await;
    let email = &profile["account"]["email"];
    let uuid = &profile["account"]["uuid"];
    let mut in_store = own().any(|row| same(&row["email"], email));
    if !in_store && uuid.as_str().is_some_and(|s| !s.is_empty()) {
        let candidates = own()
            .filter_map(|r| r["id"].as_str().map(str::to_owned))
            .collect::<Vec<_>>();
        let home = app.home_dir.clone();
        let uuid = uuid.clone();
        in_store = blocking(move || {
            Ok(candidates.iter().any(|id| {
                let file = paths::claude_account_file(&home, id);
                store::credential(&file, "readJson", None, false, None)
                    .ok()
                    .is_some_and(|data| same(&data["account_uuid"], &uuid))
            }))
        })
        .await
        .unwrap_or(false);
    }
    if email.as_str().unwrap_or("").is_empty() && uuid.as_str().unwrap_or("").is_empty() {
        in_store = own().next().is_some();
    }
    json!({"loggedIn":true,"email":email.as_str().unwrap_or(""),"inStore":in_store})
}

async fn quota(app: &App, id: String) -> Result<Reply, String> {
    let account = id.clone();
    let home = app.home_dir.clone();
    let stored = blocking(move || {
        let file = paths::claude_account_file(&home, &account);
        let data = store::credential(&file, "readJson", None, false, None)?;
        provider_credentials::run(&json!({"operation":"usable","stored":provider_credentials::stored(&data),"now":now(),"margin":0}))
    }).await?;
    let Some(token) = stored["token"].as_str() else {
        let reason = stored["reason"].as_str().unwrap_or("credential_unreadable");
        let status = if matches!(reason, "credential_unreadable" | "access_token_missing") {
            401
        } else {
            503
        };
        return Ok((
            status,
            json!({"status":"no_auth","error":format!("账号凭证不可用：{reason}")}),
        ));
    };
    let usage = match super::refresh::claude_get(
        app,
        "https://api.anthropic.com/api/oauth/usage",
        token,
        true,
    )
    .await
    {
        Ok(usage) => usage,
        Err(Some(401)) => {
            return Ok((
                401,
                json!({"status":"no_auth","error":"账号凭证已失效，请重新登录：usage HTTP 401"}),
            ))
        }
        Err(status) => {
            let message = status
                .map(|status| format!("usage HTTP {status}"))
                .unwrap_or_else(|| "usage request failed".into());
            return Ok((502, json!({"status":"unavailable","error":message})));
        }
    };
    let fetched_at = now();
    let data = app.data_root.clone();
    let snapshot = usage.clone();
    let _ = blocking(move || record_usage(&data, &id, &snapshot, fetched_at)).await;
    Ok((
        200,
        json!({"status":"ok","fetchedAt":fetched_at,"usage":usage}),
    ))
}

fn record_usage(data: &Path, id: &str, usage: &Value, at: f64) -> Result<(), String> {
    let windows = [("five_hour","5h","Current session"), ("seven_day","7d","Weekly")].into_iter()
        .filter_map(|(key, window, label)| {
            let used = usage[key].get("utilization").filter(|v| !v.is_null()).map(js::serde::js_to_number)?;
            let reset = usage[key]["resets_at"].as_str().and_then(|s|chrono::DateTime::parse_from_rfc3339(s).ok()).map(|d|d.timestamp_millis());
            used.is_finite().then(|| json!({"window":window,"label":label,"usedPercent":used.clamp(0.0,100.0),"resetMs":reset}))
        }).collect::<Vec<_>>();
    record_windows(data, Vendor::Claude, id, windows, at)
}

pub(crate) fn record_windows(
    data: &Path,
    vendor: Vendor,
    id: &str,
    windows: Vec<Value>,
    at: f64,
) -> Result<(), String> {
    if windows.is_empty() {
        return Ok(());
    }
    let mut db = provider_limit_store::Store::open_without_legacy(
        &data.join("provider-limit-cache.db"),
        Some(&data.join("provider-limit-cache.json")),
        at,
    )?;
    db.record_derived(
        vendor.name(),
        &vendor.provider_id(id),
        "officialRecord",
        &js::from_serde(&json!({"appType":vendor.name(),"windows":windows,"at":at})),
        at,
    )?;
    Ok(())
}
