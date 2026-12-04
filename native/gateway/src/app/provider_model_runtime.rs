//! Provider and Codex catalog I/O shared by the picker and relay routes.
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

use multicc_core::{
    codex_models, egress_plugin, js::serde::truthy, official_accounts, provider_catalog,
    provider_catalog_snapshot, provider_routing, provider_store, relay_model_catalog as relay,
};
use serde_json::{json, Value};
use tokio::sync::Mutex as AsyncMutex;

use super::super::{providers::records, App};
use crate::outbound;

pub(super) type Slot = Arc<AsyncMutex<Option<(Instant, Value)>>>;
pub(super) fn slot(root: &Path, key: &str) -> Slot {
    type Slots = HashMap<(PathBuf, String), Slot>;
    static SLOTS: OnceLock<Mutex<Slots>> = OnceLock::new();
    let mut slots = SLOTS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if slots.len() >= 512 {
        slots.retain(|_, slot| {
            Arc::strong_count(slot) > 1
                || slot.try_lock().map_or(true, |value| {
                    value
                        .as_ref()
                        .is_some_and(|(at, _)| at.elapsed() < Duration::from_secs(86_400))
                })
        });
    }
    slots
        .entry((root.to_owned(), key.to_string()))
        .or_default()
        .clone()
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

fn rows(values: impl IntoIterator<Item = Value>) -> Vec<Value> {
    let mut seen = HashSet::new();
    values
        .into_iter()
        .filter_map(|value| {
            let model = value
                .as_str()
                .or_else(|| {
                    ["model", "id", "slug"]
                        .iter()
                        .find_map(|key| value[key].as_str().filter(|model| !model.is_empty()))
                })?
                .trim();
            if model.is_empty()
                || model.encode_utf16().count() > 200
                || model.chars().any(char::is_control)
                || !seen.insert(model.to_string())
            {
                return None;
            }
            let label = ["display_name", "displayName", "name", "label"]
                .iter()
                .find_map(|key| {
                    value[key]
                        .as_str()
                        .map(str::trim)
                        .filter(|label| !label.is_empty())
                })
                .unwrap_or(model);
            Some(json!({"model":model,"label":label}))
        })
        .take(multicc_core::cli_catalog_host::MAX_MODELS)
        .collect()
}

async fn lookup(
    app: &Arc<App>,
    kind: &str,
    id: &str,
) -> Result<(Option<Value>, Option<Value>), String> {
    let app = app.clone();
    let kind = kind.to_string();
    let id = id.to_string();
    tokio::task::spawn_blocking(move || {
        let row = records::lookup(&app, &kind, &id)?;
        let summary = row
            .as_ref()
            .map(|row| provider_catalog_snapshot::summarize(&app.home_dir, row))
            .transpose()?;
        Ok((row, summary))
    })
    .await
    .map_err(|_| "provider catalog read failed")?
}

async fn fetch(app: &App, request: outbound::Request) -> Result<Value, String> {
    let reply = app.outbound.send(request).await.map_err(|e| match e.kind {
        outbound::Kind::Timeout => "relay_models_timeout",
        outbound::Kind::TooLarge => "remote_response_too_large",
        _ => "relay_models_unavailable",
    })?;
    if !(200..300).contains(&reply.status) {
        return Err(format!("remote_http_{}", reply.status));
    }
    serde_json::from_slice(&reply.body).map_err(|_| "invalid_remote_catalog".into())
}

pub(in crate::app) async fn provider(
    app: &Arc<App>,
    id: &str,
    refresh: bool,
) -> Result<(u16, Value), String> {
    let (Some(record), Some(summary)) = lookup(app, "", id.trim()).await? else {
        return Ok((404, json!({"error":"provider not found"})));
    };
    let fallback = || {
        let models = std::iter::once(summary["model"].clone()).chain(
            summary["modelOptions"]
                .as_array()
                .into_iter()
                .flatten()
                .cloned(),
        );
        json!({"models":rows(models),"source":"fallback"})
    };
    let base = text(&summary, "baseUrl").trim().trim_end_matches('/');
    if base.is_empty() || summary["isOfficial"] == true || truthy(&record["virtual"]) {
        return Ok((200, fallback()));
    }
    let kind = text(&summary, "appType");
    let key =
        provider_routing::targets::import_token(kind, &record, &app.public_port().to_string());
    let identity = relay::target_identity(base, &key);
    let slot = slot(&app.data_root, &format!("provider:{kind}:{id}:{identity}"));
    let requested = Instant::now();
    let mut last = slot.lock().await;
    if let Some((at, prior)) = last.as_ref() {
        let live = prior["source"] == "live";
        let ttl = Duration::from_secs(if live { 3600 } else { 60 });
        if *at >= requested || (!refresh && at.elapsed() < ttl) {
            let mut value = if live { prior.clone() } else { fallback() };
            if live {
                value["cached"] = json!(true);
            }
            return Ok((200, value));
        }
    }
    let mut endpoint = if base.to_ascii_lowercase().ends_with("/models") {
        base.to_string()
    } else {
        format!("{base}/models")
    };
    let target = provider_routing::targets::balance(&record, id);
    let is_relay = refresh
        && kind == "codex"
        && target["strategy"] == "relay-quota"
        && text(&target, "relayUrl").trim_end_matches('/') == base;
    if is_relay {
        endpoint.push_str("?refresh=1");
    }
    let url = url::Url::parse(&endpoint).map_err(|_| "invalid provider model URL")?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("invalid provider model URL".into());
    }
    let request = |authenticated: bool| {
        let mut request = outbound::Request::get(
            url.clone(),
            Duration::from_secs(if is_relay { 18 } else { 3 }),
        );
        request.max_body = Some(2 * 1024 * 1024);
        request
            .headers
            .push(("Accept".into(), "application/json".into()));
        if authenticated {
            request
                .headers
                .push(("Authorization".into(), format!("Bearer {key}")));
        }
        if kind == "claude" {
            request
                .headers
                .push(("anthropic-version".into(), "2023-06-01".into()));
            if authenticated {
                request.headers.push(("x-api-key".into(), key.clone()));
            }
        }
        request
    };
    let response = match fetch(app, request(!key.is_empty())).await {
        Err(error)
            if !key.is_empty()
                && matches!(error.as_str(), "remote_http_401" | "remote_http_403") =>
        {
            fetch(app, request(false)).await
        }
        response => response,
    };
    let models = response
        .ok()
        .map(|response| {
            let data = response
                .as_array()
                .or_else(|| response["data"].as_array())
                .or_else(|| response["models"].as_array());
            rows(data.into_iter().flatten().cloned())
        })
        .unwrap_or_default();
    let value = if models.is_empty() {
        fallback()
    } else {
        json!({"models":models,"source":"live","cached":false})
    };
    *last = Some((Instant::now(), value.clone()));
    Ok((200, value))
}

pub(in crate::app) async fn sync_relay(
    app: &Arc<App>,
    kind: &str,
    id: &str,
    force: bool,
) -> Result<(u16, Value), String> {
    let Some(record) = lookup(app, kind, id).await?.0 else {
        return Ok((404, json!({"ok":false,"reason":"not_found"})));
    };
    let result = |ok, skipped, reason| json!({"ok":ok,"skipped":skipped,"reason":reason,"appType":kind,"providerId":id});
    let target = provider_routing::targets::balance(&record, id);
    if target["strategy"] != "relay-quota" {
        return Ok((400, result(false, true, "not_relay")));
    }
    let base = text(&target, "relayUrl");
    let key = text(&target, "apiKey");
    let identity = relay::target_identity(base, key);
    let slot = slot(&app.data_root, &format!("relay:{kind}:{id}:{identity}"));
    let requested = Instant::now();
    let mut last = slot.lock().await;
    if let Some((_, prior)) = last.as_ref().filter(|(at, _)| *at >= requested) {
        return Ok((if prior["ok"] == true { 200 } else { 502 }, prior.clone()));
    }
    if !force {
        if let Some((at, previous)) = last.as_ref() {
            let ttl = if previous["ok"] == true {
                relay::SYNC_INTERVAL
            } else {
                relay::RETRY_INTERVAL
            };
            if at.elapsed() < Duration::from_millis(ttl.into()) {
                return Ok((200, result(true, true, "fresh")));
            }
        }
    }
    let url = url::Url::parse(&format!("{}/models", base.trim_end_matches('/')))
        .map_err(|_| "invalid relay model URL")?;
    let mut request = outbound::Request::get(url, Duration::from_millis(relay::TIMEOUT.into()));
    request.headers = vec![
        ("Authorization".into(), format!("Bearer {key}")),
        ("Accept".into(), "application/json".into()),
    ];
    request.max_body = Some(relay::MAX_RESPONSE_BYTES);
    let remote = match fetch(app, request).await {
        Ok(remote) => remote,
        Err(error) => {
            let answer = result(false, false, relay::failure_reason(&error));
            *last = Some((Instant::now(), answer.clone()));
            return Ok((502, answer));
        }
    };
    let models = relay::normalize_models(
        remote["models"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_string),
    );
    let preferred = text(&remote, "preferredModel").trim();
    if remote["ok"] != true
        || remote["appType"] != kind
        || models.is_empty()
        || (!preferred.is_empty() && !models.iter().any(|model| model == preferred))
    {
        let answer = result(false, false, "invalid_remote_catalog");
        *last = Some((Instant::now(), answer.clone()));
        return Ok((502, answer));
    }
    let preferred = if preferred.is_empty() {
        &models[0]
    } else {
        preferred
    };
    let rev = text(&remote, "revision");
    let revision = if rev.is_empty() {
        relay::revision(
            json!({"preferredModel":preferred,"models":models})
                .to_string()
                .as_bytes(),
        )
    } else {
        rev.to_string()
    };
    let catalog = json!({"models":models,"preferredModel":preferred,"revision":revision,
        "sourceGeneratedAt":remote["generatedAt"],"sourceCatalogFetchedAt":remote["catalogFetchedAt"]});
    let file = app.data_root.join("providers.json");
    let kind = kind.to_string();
    let id = id.to_string();
    let answer = tokio::task::spawn_blocking(move || -> Result<Value, String> {
        let _lock = provider_store::lock(&file)?;
        let previous = provider_store::read(&file)?;
        let mut rows = provider_store::records(&previous)?;
        let Some(row) = rows.iter_mut().find(|row| row["appType"] == kind && row["id"] == id) else {
            return Ok(json!({"ok":true,"skipped":true,"reason":"relay_changed","appType":kind,"providerId":id}));
        };
        let target = provider_routing::targets::balance(row, &id);
        if target["strategy"] != "relay-quota"
            || relay::target_identity(text(&target, "relayUrl"), text(&target, "apiKey")) != identity
        {
            return Ok(json!({"ok":true,"skipped":true,"reason":"relay_changed","appType":kind,"providerId":id}));
        }
        let edit = provider_routing::import::catalog(row, &catalog, super::super::now_ms() as f64)?;
        row["settingsConfig"] = edit["settingsConfig"].clone();
        row["relayModelCatalog"] = edit["relayModelCatalog"].clone();
        provider_store::atomic_write(&file, &provider_store::with_records(previous, rows.into()))?;
        let mut answer = edit["result"].clone();
        answer["ok"] = json!(true);
        answer["skipped"] = json!(false);
        answer["appType"] = json!(kind);
        answer["providerId"] = json!(id);
        answer["revision"] = catalog["revision"].clone();
        Ok(answer)
    }).await.map_err(|_| "relay catalog persistence failed")??;
    *last = Some((Instant::now(), answer.clone()));
    Ok((200, answer))
}

pub(in crate::app) async fn refresh_picker(app: &Arc<App>, kind: &str, cli: &str, poll_only: bool) {
    use multicc_core::provider_registry as rules;
    let scan = app.clone();
    let cli = cli.to_string();
    let kind = kind.to_string();
    let rows =
        tokio::task::spawn_blocking(move || -> Result<Vec<(String, String, bool)>, String> {
            let catalog = provider_catalog_snapshot::read(&scan.data_root, &scan.home_dir)?;
            Ok(catalog
                .providers
                .into_iter()
                .filter_map(|row| {
                    let app_type = row["appType"].as_str()?;
                    let id = row["id"].as_str()?;
                    if matches!(kind.as_str(), "claude" | "codex") && kind != app_type {
                        return None;
                    }
                    let facts = rules::provider_cli_facts_from_json(Some(&row));
                    if !cli.is_empty() && !rules::provider_supports_cli(facts.as_ref(), Some(&cli))
                    {
                        return None;
                    }
                    if app_type == "codex" && row["isOfficial"] == true {
                        return (!poll_only).then(|| (app_type.into(), id.into(), false));
                    }
                    let relay = rules::relay_route_from_base_url(row.get("baseUrl")).is_some()
                        && row["hasToken"] == true;
                    relay.then(|| (app_type.into(), id.into(), true))
                })
                .collect())
        })
        .await;
    let Ok(Ok(rows)) = rows else {
        return;
    };
    let mut refreshes = tokio::task::JoinSet::new();
    for (kind, id, is_relay) in rows {
        let app = app.clone();
        if is_relay {
            refreshes.spawn(async move {
                let _ = sync_relay(&app, &kind, &id, false).await;
            });
        } else {
            tokio::spawn(async move {
                let _ = codex(&app, &id, false, false, false).await;
            });
        }
    }
    while refreshes.join_next().await.is_some() {}
}

pub(in crate::app) async fn codex(
    app: &Arc<App>,
    id: &str,
    refresh: bool,
    poll_only: bool,
    wait: bool,
) -> Result<(u16, Value), String> {
    let (Some(record), _) = lookup(app, "", id).await? else {
        return Ok((404, json!({"error":"账号线路不存在"})));
    };
    if record["appType"] != "codex" {
        return Ok((400, json!({"error":"该线路不是 Codex 官方账号"})));
    }
    if !provider_catalog::official_codex(&record) {
        let (_, dto) = provider(app, id, refresh).await?;
        let available = dto["models"]
            .as_array()
            .is_some_and(|models| !models.is_empty());
        return Ok((
            200,
            json!({
                "models":dto["models"],"source":dto["source"],"cached":false,
                "available":available,"refreshing":false,"fallback":"custom",
                "diagnostic":{"code":if available {"ok"} else {"none"},"message":""},
            }),
        ));
    }
    let cfg = provider_routing::config(&record);
    let account = cfg["officialAccount"]["id"].as_str().or_else(|| {
        record["activeAccountId"]
            .as_str()
            .filter(|id| *id != "global")
    });
    let home = if let Some(id) = account {
        let root = multicc_core::account_subscription::official_root(&app.home_dir);
        official_accounts::account_path(&root, id, "codexDir")
            .map_err(|_| "invalid Codex account")?
    } else {
        app.home_dir.join(".codex")
    };
    let home_key = home.to_string_lossy().into_owned();
    let entry = slot(&app.data_root, &format!("codex:{home_key}"));
    if let Ok(guard) = entry.clone().try_lock_owned() {
        let key = home_key.clone();
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            codex_models::load(&key)
        })
        .await
        .map_err(|_| "codex catalog read failed")??;
    }
    if !poll_only {
        if let Ok(guard) = entry.clone().try_lock_owned() {
            let binding = egress_plugin::parse_egress_binding(record.get("egressBinding"))?;
            let home = home.clone();
            let task = tokio::spawn(async move {
                let mut guard = guard;
                let result = refresh_codex(home, binding, refresh).await;
                let value = result.unwrap_or_else(|error| json!({"error":error}));
                *guard = Some((Instant::now(), value));
            });
            if wait {
                task.await.map_err(|_| "codex catalog refresh failed")?;
            }
        } else if wait {
            drop(entry.lock().await);
        }
    }
    let mut answer: Value = serde_json::from_str(&codex_models::peek(&home_key))
        .map_err(|_| "invalid Codex catalog")?;
    let slot = entry.try_lock();
    if let Ok(state) = &slot {
        if let Some((_, last)) = state.as_ref() {
            if let Some(error) = last["error"].as_str() {
                if wait {
                    return Err(error.to_string());
                }
                answer["diagnostic"] = json!({"code":"refresh_failed","message":error});
            }
        }
    }
    answer["available"] = json!(answer["models"]
        .as_array()
        .is_some_and(|models| !models.is_empty()));
    answer["refreshing"] = json!(slot.is_err());
    Ok((200, answer))
}

async fn refresh_codex(
    home: PathBuf,
    binding: Option<egress_plugin::EgressBinding>,
    refresh: bool,
) -> Result<Value, String> {
    let mut env: HashMap<String, String> = std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .filter(|(name, _)| {
            !name.starts_with("MULTICC_")
                && name != "CODEX_API_KEY"
                && name != "OPENAI_API_KEY"
                && name != "ACCESS_TOKEN"
        })
        .collect();
    env.insert("CODEX_HOME".into(), home.to_string_lossy().into_owned());
    if let Some(binding) = binding {
        let proxy = crate::egress_runtime::resolve_egress_proxy_url(&binding)
            .await
            .map_err(|_| "Codex catalog egress unavailable")?;
        for key in [
            "HTTP_PROXY",
            "http_proxy",
            "HTTPS_PROXY",
            "https_proxy",
            "ALL_PROXY",
            "all_proxy",
        ] {
            env.insert(key.into(), proxy.clone());
        }
        for key in ["NO_PROXY", "no_proxy"] {
            env.insert(key.into(), "localhost,127.0.0.1,::1".into());
        }
    }
    let cli = crate::cli_bin::resolve_codex_bin();
    let input = json!({"home":home,"cliBin":cli.to_string_lossy(),"env":env,"refresh":refresh});
    tokio::task::spawn_blocking(move || {
        codex_models::refresh(&input.to_string())
            .and_then(|raw| serde_json::from_str(&raw).map_err(|_| "invalid Codex catalog".into()))
    })
    .await
    .map_err(|_| "codex catalog refresh failed")?
}
