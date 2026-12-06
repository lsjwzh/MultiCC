//! Disk-backed quota bar projection and direct Codex usage observation.
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
};

use futures_util::{stream, StreamExt};
use multicc_core::{
    account_subscription as accounts, claude_quota, durable_state, js,
    official_accounts::{self, Vendor},
    provider_credentials, provider_limit_store, provider_routing, provider_store,
    quota_routes::{self, BarInput, BAR_KINDS},
    usage_limit_poll,
};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use super::super::{provider_balance_adapters as adapters, App};

fn selector(kind: &str, input: &BarInput) -> String {
    if kind == "claude" {
        return if input.session.is_empty() {
            "claude:global".into()
        } else {
            format!("claude:session:{}", input.session)
        };
    }
    if !matches!(kind, "ark" | "kimi") {
        return kind.to_string();
    }
    let host = quota_routes::text(Some(&json!(input.host)), 120).to_lowercase();
    if kind == "kimi" && !host.is_empty() {
        return format!("kimi:{host}");
    }
    let url = url::Url::parse(&input.base_url).ok();
    let part = url
        .as_ref()
        .and_then(|url| {
            let path = url.path().to_ascii_lowercase();
            if kind == "ark" && path.contains("/coding") {
                Some("coding-plan")
            } else if kind == "ark" && path.contains("/plan") {
                Some("agent-plan")
            } else {
                url.host_str()
            }
        })
        .or_else(|| (!host.is_empty()).then_some(host.as_str()))
        .unwrap_or("default");
    format!("{kind}:{part}")
}

fn normalize_bar(input: &Value) -> Value {
    if !input.is_object() {
        return Value::Null;
    }
    let mut bar = json!({
        "text":quota_routes::text(input.get("text"), 500),
        "color":quota_routes::text(input.get("color"), 40),
        "title":quota_routes::text(input.get("title"), 1200),
        "action":input.get("action").filter(|value| !value.is_null())
            .map(|value| quota_routes::text(Some(value), 80)),
    });
    if input["states"].is_object() {
        bar["states"] = input["states"].clone();
    }
    bar
}

fn state(file: &Path) -> Result<Value, String> {
    let state = durable_state::load_or_recover(file)?
        .map(|value| js::to_serde(&value))
        .unwrap_or_default();
    Ok(
        json!({"entries":state["entries"].as_object().cloned().unwrap_or_default(),
        "updatedAt":state["updatedAt"].as_u64().unwrap_or(0)}),
    )
}

fn entry(rows: &Value, key: &str) -> Value {
    let mut row = rows[key].clone();
    if row.is_object() {
        row["bar"] = normalize_bar(&row["bar"]);
    }
    row
}

pub(super) async fn read_bars(app: &App, input: &BarInput) -> Result<Value, String> {
    let file = app.data_root.join("quota-bar-cache.json");
    let input = input.clone();
    tokio::task::spawn_blocking(move || {
        let state = state(&file)?;
        let bars: Map<String, Value> = BAR_KINDS
            .iter()
            .map(|kind| {
                (
                    kind.to_string(),
                    entry(&state["entries"], &selector(kind, &input)),
                )
            })
            .collect();
        Ok(json!({"status":"ok","bars":bars,"updatedAt":state["updatedAt"]}))
    })
    .await
    .map_err(|_| "quota bar read failed")?
}

pub(super) async fn commit_bar(
    app: &App,
    input: &BarInput,
    result: &Value,
    bar: &Value,
    record: bool,
) -> Result<Value, String> {
    let file = app.data_root.join("quota-bar-cache.json");
    let input = input.clone();
    let result = result.clone();
    let bar = normalize_bar(bar);
    tokio::task::spawn_blocking(move || {
        let _lock = provider_store::lock(&file)?;
        let mut state = state(&file)?;
        let key = selector(&input.kind, &input);
        if record && bar.is_object() {
            let now = super::super::now_ms();
            let status = quota_routes::text(result.get("status"), 80);
            let status = if status.is_empty() { "ok" } else { &status };
            let mut row = entry(&state["entries"], &key);
            if status == "ok" || row["bar"].is_null() {
                row = json!({"key":key,"kind":input.kind,"status":status,"bar":bar,
                    "fetchedAt":result["fetchedAt"].as_i64().filter(|at| *at > 0).unwrap_or(now)});
            }
            row["updatedAt"] = json!(now);
            row["lastError"] = if status == "ok" {
                Value::Null
            } else {
                let value = result.get("error").filter(|value| js::serde::truthy(value))
                    .or_else(|| result.get("reason").filter(|value| js::serde::truthy(value)));
                json!(value.map_or_else(|| status.to_string(), |v| quota_routes::text(Some(v), 200)))
            };
            row["lastErrorAt"] = if status == "ok" { Value::Null } else { json!(now) };
            state["entries"][&key] = row;
            state["updatedAt"] = json!(now);
            let rows = state["entries"].as_object_mut().expect("validated quota bar state");
            if rows.len() > 80 {
                let mut order: Vec<_> = rows.iter().map(|(key, row)| {
                    (row["updatedAt"].as_i64().unwrap_or_default(), key.clone())
                }).collect();
                order.sort_by_key(|(at, _)| *at);
                for (_, key) in order.into_iter().take(rows.len() - 80) {
                    rows.shift_remove(&key);
                }
            }
            durable_state::save(&file, "quota-bar-cache", &js::from_serde(&state))?;
        }
        Ok(entry(&state["entries"], &key))
    }).await.map_err(|_| "quota bar write failed")?
}

pub(super) async fn codex(app: &Arc<App>, account: &str) -> Value {
    if !account.is_empty() {
        if !accounts::valid_account(account) {
            return json!({"mode":"missing"});
        }
        let file = accounts::codex_auth_file(&app.home_dir, account);
        let exists = tokio::task::spawn_blocking(move || {
            file.parent().is_some_and(|parent| parent.is_dir())
        })
        .await
        .unwrap_or(false);
        if !exists {
            return json!({"mode":"missing"});
        }
    }
    let key = format!("codex-quota\0{account}");
    let app_owned = app.clone();
    let account = account.to_string();
    app.account_subscription
        .run_with(key, move || async move {
            json!({"result": query_codex(&app_owned, &account).await})
        })
        .await
}

fn unavailable(error: &str) -> Value {
    json!({"status":"unavailable","error":error})
}

async fn query_codex(app: &Arc<App>, account: &str) -> Value {
    let target = json!({"strategy":"codex-oauth-usage","officialAccountId":account});
    let auth = match adapters::credentials(app, &target).await {
        Ok(auth) => auth,
        Err(_) => return unavailable("codex quota credential read failed"),
    };
    let Some(token) = auth["accessToken"]
        .as_str()
        .filter(|token| !token.is_empty())
    else {
        return json!({"status":"no_auth","error":if account.is_empty() {
            "未找到 ~/.codex/auth.json，请先登录 codex"
        } else {
            "该账号尚未完成登录"
        }});
    };
    let mut reply = match request_codex(app, &auth).await {
        Ok(reply) => reply,
        Err(dto) => return dto,
    };
    if matches!(reply.status, 401 | 403) {
        match adapters::refresh_codex_after_rejection(app, &target, token).await {
            Ok(Some(updated)) => {
                reply = match request_codex(app, &updated).await {
                    Ok(reply) => reply,
                    Err(dto) => return dto,
                };
            }
            Ok(None) => {}
            Err(_) => return unavailable("codex quota credential read failed"),
        }
    }
    if matches!(reply.status, 401 | 403) {
        let code = serde_json::from_slice::<Value>(&reply.body)
            .ok()
            .and_then(|body| body["error"]["code"].as_str().map(str::to_owned))
            .filter(|code| {
                code.len() <= 80 && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            });
        return json!({"status":"no_auth","error":format!(
            "Codex 登录凭证已失效（HTTP {}{}），请重新登录 codex", reply.status,
            code.map_or_else(String::new, |code| format!(" {code}"))
        )});
    }
    if !(200..300).contains(&reply.status) {
        return unavailable(&format!("HTTP {}", reply.status));
    }
    let Ok(body) = serde_json::from_slice::<Value>(&reply.body) else {
        return unavailable("invalid Codex quota response");
    };
    let now = super::super::now_ms();
    let limit = &body["rate_limit"];
    if !limit.is_object() {
        return unavailable("rate_limit missing");
    }
    let parsed = usage_limit_poll::codex_rate_limit_windows(&js::from_serde(limit), now as f64);
    let parsed = js::to_serde(&parsed);
    let mut weekly = Value::Null;
    let mut windows = Vec::new();
    for row in parsed.as_array().into_iter().flatten() {
        let used = row["usedPercent"].as_f64().unwrap_or_default();
        let summary = json!({"usedPercent":used,"remainingPercent":(100. - used).max(0.),
            "windowSeconds":row["windowSeconds"],"resetsAt":row["resetsAt"]});
        if weekly.is_null() && row["window"] == "1wk" {
            weekly = summary.clone();
        }
        let mut window = json!({"window":row["window"]});
        window
            .as_object_mut()
            .expect("window object")
            .extend(summary.as_object().unwrap().clone());
        windows.push(window);
    }
    if windows.is_empty() {
        return unavailable("no rate-limit window exposed");
    }
    let additional: Vec<_> = body["additional_rate_limits"].as_array().into_iter().flatten()
        .filter_map(|limit| {
            let name = limit["limit_name"].as_str().filter(|name| !name.is_empty())?;
            let window = limit["rate_limit"]["primary_window"].as_object()?;
            let number = |key| window.get(key).map(js::serde::js_to_number).filter(|value| value.is_finite());
            let reset = number("reset_at").or_else(|| number("reset_after_seconds").map(|after| (now / 1000) as f64 + after));
            Some(json!({"name":name,"usedPercent":number("used_percent").unwrap_or_default(),"resetsAt":reset}))
        }).collect();
    let credits = body["credits"].as_object().map(|credits| {
        json!({"hasCredits":credits.get("has_credits").and_then(Value::as_bool).unwrap_or(false),
            "balance":credits.get("balance").filter(|v| !v.is_null()).cloned().unwrap_or_else(|| json!("0"))})
    });
    json!({"status":"ok","fetchedAt":now,"planType":body["plan_type"].as_str(),"email":body["email"].as_str(),
        "limitReached":limit["limit_reached"] == true,"windows":windows,"weekly":weekly,
        "additional":additional,"credits":credits})
}

async fn request_codex(app: &App, auth: &Value) -> Result<crate::outbound::Reply, Value> {
    let token = auth["accessToken"].as_str().unwrap_or_default();
    let mut request = crate::outbound::Request::get(
        url::Url::parse(accounts::CODEX_USAGE_URL).expect("static Codex usage endpoint"),
        std::time::Duration::from_secs(10),
    );
    request.max_body = Some(4 * 1024 * 1024);
    request.headers = vec![
        ("Accept".into(), "application/json".into()),
        ("Authorization".into(), format!("Bearer {token}")),
        (
            "ChatGPT-Account-Id".into(),
            auth["accountId"].as_str().unwrap_or_default().into(),
        ),
        ("originator".into(), accounts::CODEX_USAGE_ORIGINATOR.into()),
    ];
    app.outbound.send(request).await.map_err(|error| {
        if error.is_timeout() {
            unavailable("timeout after 10000ms")
        } else {
            unavailable("fetch failed")
        }
    })
}

pub(super) async fn qoder_cookies(app: &App) -> Result<Option<Value>, String> {
    let path = app.data_root.join("qoder-cookies.json");
    tokio::task::spawn_blocking(move || {
        let now = super::super::now_ms() as f64;
        let saved = provider_store::read(&path)?;
        Ok(saved.filter(|value| {
            value["cookies"].is_array()
                && js::serde::truthy(&value["savedAt"])
                && now - js::serde::js_to_number(&value["savedAt"]) < 604_800_000.
        }))
    })
    .await
    .map_err(|_| "qoder cookie store read failed")?
}

pub(super) async fn kimi(app: &Arc<App>, preferred: &str) -> Value {
    let preferred = quota_routes::text(Some(&json!(preferred)), 120).to_lowercase();
    let task = Arc::clone(app);
    app.account_subscription
        .run_with(format!("kimi-quota\0{preferred}"), move || async move {
            let root = task.data_root.clone();
            let targets = tokio::task::spawn_blocking(move || {
                let mut keys = HashSet::new();
                let mut targets: Vec<_> =
                    provider_store::records(&provider_store::read(&root.join("providers.json"))?)?
                        .iter()
                        .filter_map(|row| {
                            let mut target =
                                provider_routing::targets::balance(row, row["id"].as_str()?);
                            if target["strategy"] != "kimi-balance" {
                                return None;
                            }
                            let host = target["host"].as_str()?;
                            let key = target["apiKey"].as_str()?;
                            if !keys.insert((host.to_string(), Sha256::digest(key.as_bytes()))) {
                                return None;
                            }
                            target["egressIpAllowlist"] = row["egressIpAllowlist"].clone();
                            Some(target)
                        })
                        .collect();
                targets.sort_by_key(|target| target["host"] != preferred);
                Ok::<_, String>(targets)
            })
            .await;
            let Ok(Ok(targets)) = targets else {
                return unavailable("Kimi provider store read failed");
            };
            if targets.is_empty() {
                return quota_routes::fixed("not_configured", "no kimi provider configured");
            }
            let sites: Vec<_> = stream::iter(targets)
                .map(|target| {
                    let task = Arc::clone(&task);
                    async move { adapters::kimi_site(&task, &target).await }
                })
                .buffered(8)
                .collect()
                .await;
            let fetched_at = super::super::now_ms();
            if sites.iter().any(|site| site["ok"] == true) {
                return json!({"status":"ok","fetchedAt":fetched_at,"sites":sites});
            }
            let error = if sites.iter().all(|site| site["reason"] == "auth_rejected") {
                "余额 API 拒绝了所有凭据，订阅额度需要登录 Kimi 控制台查询"
            } else {
                "all kimi fetches failed"
            };
            json!({"status":"unavailable","error":error,"fetchedAt":fetched_at,"sites":sites})
        })
        .await
}

/// This path uses the existing saved-cookie file. The managed browser owns
/// login and capturing a new cookie jar.
pub(super) async fn qoder(app: &Arc<App>) -> Value {
    let task = app.clone();
    app.account_subscription.run_with("qoder-quota".into(), || async move {
        let saved = match qoder_cookies(&task).await {
            Ok(Some(saved)) => saved,
            Ok(None) => return quota_routes::fixed("needs_login", "未找到有效的已保存 Qoder 会话"),
            Err(_) => return unavailable("qoder cookie store read failed"),
        };
        let mut values = Vec::new();
        let pairs: Vec<_> = saved["cookies"].as_array().into_iter().flatten().filter_map(|cookie| {
            let name = cookie["name"].as_str().filter(|name| !name.is_empty())?;
            let value = cookie["value"].as_str()?;
            if cookie["domain"].as_str().is_some_and(|domain| {
                let domain = domain.trim_start_matches('.');
                domain != "qoder.com.cn" && !domain.ends_with(".qoder.com.cn")
            }) || name.bytes().any(|n| n.is_ascii_control() || n == b';' || n == b'=')
                || value.bytes().any(|n| n.is_ascii_control() || n == b';')
            {
                return None;
            }
            values.push(multicc_core::js::JsString::from_rust_str(value));
            Some(format!("{name}={value}"))
        }).collect();
        if pairs.is_empty() {
            return quota_routes::fixed("needs_login", "没有 qoder.com.cn 的会话 cookie");
        }
        let cookie = pairs.join("; ");
        let secrets = multicc_core::exact_secret::normalize_secrets(values);
        let timeout = std::env::var("QODER_QUOTA_HTTP_TIMEOUT_MS").ok()
            .and_then(|raw| raw.parse::<u64>().ok()).filter(|time| *time > 0).unwrap_or(8000);
        let request = |path: &str| {
            let url = url::Url::parse(&format!("https://qoder.com.cn{path}")).expect("static Qoder endpoint");
            let mut request = crate::outbound::Request::get(url, std::time::Duration::from_millis(timeout));
            request.headers = vec![
                ("Cookie".into(), cookie.clone()),
                ("Accept".into(), "application/json".into()),
                ("x-requested-with".into(), "XMLHttpRequest".into()),
            ];
            request.max_body = Some(2 * 1024 * 1024);
            request
        };
        let parse = |response: crate::outbound::Reply| {
            let text = multicc_core::js::JsString::from_rust_str(&response.text());
            let raw = multicc_core::exact_secret::redact_fragments(vec![text], &secrets)
                .into_iter().next().unwrap_or_default().to_string_lossy();
            serde_json::from_str::<Value>(&raw).unwrap_or_default()
        };
        let reply = match task.outbound.send(request("/api/v2/me/usages/big_model_credits")).await {
            Ok(reply) => reply,
            Err(error) if error.is_timeout() => return unavailable("qoder API timeout"),
            Err(_) => return unavailable("qoder API request failed"),
        };
        let status = reply.status;
        if matches!(status, 401 | 403) || (300..400).contains(&status) {
            return quota_routes::fixed("needs_login", "qoder.com.cn 会话已失效");
        }
        let quota = parse(reply);
        if status != 200 || !["total_quota","plan_quota","resource_package_quota"].into_iter()
            .any(|key| js::serde::truthy(&quota[key])) {
            return unavailable(&format!("用量 API 返回 HTTP {status}"));
        }
        let plan = task.outbound.send(request("/api/v1/me/userplan")).await
            .ok().filter(|reply| reply.status == 200).map(parse);
        json!({"status":"ok","fetchedAt":super::super::now_ms(),"quota":quota,"plan":plan,"source":"saved-cookies"})
    }).await
}

fn claude_usage_endpoint() -> String {
    std::env::var("MULTICC_CLAUDE_USAGE_URL")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "https://api.anthropic.com/api/oauth/usage".to_owned())
}

fn parse_claude_oauth_summary(usage: &Value, fetched_at: i64) -> (Vec<Value>, Vec<Value>) {
    let mut summary = Vec::new();
    let mut record_rows = Vec::new();
    for (key, window, limit_window, label) in [
        ("five_hour", "5h", "5h", "Current session"),
        ("seven_day", "1wk", "7d", "All models"),
        ("seven_day_sonnet", "1wk", "7d", "Sonnet"),
        ("seven_day_opus", "1wk", "7d", "Opus"),
    ] {
        let Some(section) = usage.get(key).filter(|v| v.is_object()) else {
            continue;
        };
        let Some(used) = section
            .get("utilization")
            .filter(|v| !v.is_null())
            .map(js::serde::js_to_number)
            .filter(|n| n.is_finite())
        else {
            continue;
        };
        let used = used.clamp(0.0, 100.0);
        let reset_ms = section
            .get("resets_at")
            .and_then(Value::as_str)
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.timestamp_millis());
        summary.push(json!({
            "window": window,
            "label": label,
            "usedPercent": used,
            "resetMs": reset_ms,
            "observedAtMs": fetched_at,
        }));
        if matches!(key, "five_hour" | "seven_day") {
            record_rows.push(json!({
                "window": limit_window,
                "label": label,
                "usedPercent": used,
                "resetMs": reset_ms,
            }));
        }
    }
    (summary, record_rows)
}

fn read_passive_claude_live(data_root: &Path, now_ms: f64) -> Value {
    let Ok(store) = provider_limit_store::Store::open_without_legacy(
        &data_root.join("provider-limit-cache.db"),
        Some(&data_root.join("provider-limit-cache.json")),
        now_ms,
    ) else {
        return Value::Null;
    };
    let active =
        official_accounts::selected(data_root, Vendor::Claude).unwrap_or_else(|_| "global".into());
    let provider_id = Vendor::Claude.provider_id(&active);
    let Ok(snap) = store.snapshot() else {
        return Value::Null;
    };
    let snapshot = js::to_serde(&snap);
    let entry = snapshot
        .get("claude")
        .and_then(|table| {
            table
                .get(&provider_id)
                .or_else(|| table.get("claude-official"))
        })
        .cloned()
        .unwrap_or(Value::Null);
    if !entry.is_object() {
        return Value::Null;
    }
    let windows = entry["windows"].as_array().cloned().unwrap_or_default();
    if windows.is_empty() {
        return Value::Null;
    }
    json!({
        "observedAtMs": entry["observedAtMs"].as_f64().unwrap_or(now_ms),
        "windows": windows,
    })
}

async fn resolve_claude_oauth_token(app: &App) -> (String, Option<String>) {
    let data = app.data_root.clone();
    let home = app.home_dir.clone();
    let active_token = tokio::task::spawn_blocking(move || {
        let active =
            official_accounts::selected(&data, Vendor::Claude).unwrap_or_else(|_| "global".into());
        if active == "global" || !official_accounts::valid_id(&active) {
            return (active, None);
        }
        let file = accounts::claude_account_file(&home, &active);
        let Ok(raw) = official_accounts::credential(&file, "readJson", None, false, None) else {
            return (active, None);
        };
        let now = super::super::now_ms() as f64;
        let usable = provider_credentials::run(&json!({
            "operation": "usable",
            "stored": provider_credentials::stored(&raw),
            "now": now,
            "margin": 0,
        }));
        let token = usable.ok().and_then(|v| {
            v["token"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        });
        (active, token)
    })
    .await
    .unwrap_or_else(|_| ("global".into(), None));

    if let (account_id, Some(token)) = active_token {
        return (account_id, Some(token));
    }

    let global = super::super::account_routes::read_global_claude(&app.home_dir).await;
    let token = global["accessToken"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    ("global".into(), token)
}

/// Native Claude official OAuth quota fetch + passive header composition + cache write.
/// Returns `(result, composed_usage, composed_live, now_ms)`.
pub(super) async fn claude(
    app: &Arc<App>,
    session: &str,
    _force: bool,
) -> (Value, Value, Value, f64) {
    let key = format!("claude-quota\0{session}");
    let task = Arc::clone(app);
    let result = app
        .account_subscription
        .run_with(key, move || async move {
            let (account_id, token) = resolve_claude_oauth_token(&task).await;
            let Some(token) = token else {
                return json!({
                    "status": "needs_login",
                    "error": "未找到 Claude OAuth 凭证，请先登录 claude",
                });
            };
            let endpoint = claude_usage_endpoint();
            let usage = match super::super::account_routes::claude_get(
                &task, &endpoint, &token, true,
            )
            .await
            {
                Ok(usage) => usage,
                Err(Some(401 | 403)) => {
                    return json!({
                        "status": "needs_login",
                        "error": "Claude 登录凭证已失效，请重新登录 claude",
                    });
                }
                Err(Some(status)) => {
                    return unavailable(&format!("Claude usage API returned HTTP {status}"));
                }
                Err(None) => {
                    return unavailable("Claude usage request failed");
                }
            };
            let fetched_at = super::super::now_ms();
            let (summary, record_rows) = parse_claude_oauth_summary(&usage, fetched_at);
            if !record_rows.is_empty() {
                let data = task.data_root.clone();
                let acct = account_id.clone();
                let at = fetched_at as f64;
                let _ = tokio::task::spawn_blocking(move || {
                    super::super::account_routes::record_windows(
                        &data,
                        Vendor::Claude,
                        &acct,
                        record_rows,
                        at,
                    )
                })
                .await;
            }
            json!({
                "status": "ok",
                "fetchedAt": fetched_at,
                "source": "oauth",
                "summary": summary,
            })
        })
        .await;
    let now_ms = super::super::now_ms() as f64;
    let root = app.data_root.clone();
    let live = tokio::task::spawn_blocking(move || read_passive_claude_live(&root, now_ms))
        .await
        .unwrap_or(Value::Null);
    let composed = claude_quota::run(&json!({
        "op": "compose",
        "usage": result,
        "live": live,
        "nowMs": now_ms,
    }));
    let composed_usage = composed
        .get("usage")
        .filter(|v| !v.is_null())
        .cloned()
        .unwrap_or_else(|| result.clone());
    let composed_live = composed.get("live").cloned().unwrap_or(Value::Null);
    (result, composed_usage, composed_live, now_ms)
}

const ALIYUN_CONSOLE_URL: &str = "https://bailian.console.aliyun.com/";
const ALIYUN_CACHE_TTL_MS: f64 = 86_400_000.0;

fn login_url_for_kind(kind: &str) -> String {
    match kind {
        "opencode" => std::env::var("OPENCODE_QUOTA_URL")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| "https://opencode.ai/auth".to_owned()),
        "qoder" => "https://qoder.com.cn/account/usage".to_owned(),
        "kimi" => "https://www.kimi.com/membership/subscription?tab=quota".to_owned(),
        "claude" => std::env::var("CLAUDE_QUOTA_URL")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| "https://claude.ai/settings/usage".to_owned()),
        _ => ALIYUN_CONSOLE_URL.to_owned(),
    }
}

fn has_aliyun_provider_or_env(data_root: &Path) -> bool {
    if std::env::var("DASHSCOPE_API_KEY")
        .ok()
        .is_some_and(|v| !v.trim().is_empty())
    {
        return true;
    }
    let Ok(Some(raw)) = provider_store::read(&data_root.join("providers.json")) else {
        return false;
    };
    let Ok(records) = provider_store::records(&Some(raw)) else {
        return false;
    };
    records.iter().any(|row| {
        let base = row["baseUrl"]
            .as_str()
            .or_else(|| row["url"].as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let name = row["name"].as_str().unwrap_or("").to_ascii_lowercase();
        base.contains("aliyuncs.com")
            || base.contains("aliyun.com")
            || name.contains("aliyun")
            || name.contains("bailian")
            || name.contains("dashscope")
            || name.contains("阿里")
            || name.contains("百炼")
    })
}

fn read_aliyun_cached(data_root: &Path, now_ms: f64) -> Option<Value> {
    let saved = provider_store::read(&data_root.join("aliyun-quota-cache.json"))
        .ok()
        .flatten()?;
    if !saved.is_object() || saved["status"] != "ok" {
        return None;
    }
    let fetched_at = js::serde::js_to_number(&saved["fetchedAt"]);
    if !fetched_at.is_finite() || fetched_at <= 0.0 || now_ms - fetched_at > ALIYUN_CACHE_TTL_MS {
        return None;
    }
    let mut out = saved;
    if let Some(obj) = out.as_object_mut() {
        obj.insert("ok".into(), Value::Bool(true));
        obj.insert("cached".into(), Value::Bool(true));
    }
    Some(out)
}

fn has_aliyun_cookies(data_root: &Path, now_ms: f64) -> bool {
    let Ok(Some(saved)) = provider_store::read(&data_root.join("aliyun-cookies.json")) else {
        return false;
    };
    if !saved["cookies"].is_array() || !js::serde::truthy(&saved["savedAt"]) {
        return false;
    }
    if now_ms - js::serde::js_to_number(&saved["savedAt"]) >= 604_800_000.0 {
        return false;
    }
    saved["cookies"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|cookie| {
            let domain = cookie["domain"]
                .as_str()
                .unwrap_or("")
                .trim_start_matches('.');
            domain == "aliyun.com" || domain.ends_with(".aliyun.com")
        })
}

/// Native Aliyun DashScope / Coding Plan quota lookup for `--no-node` mode.
/// Reads fresh local cache if present; otherwise inspects local credentials/cookies
/// and returns a graceful `needs_login` payload rather than 503.
pub(super) async fn aliyun(app: &Arc<App>) -> Value {
    let task = Arc::clone(app);
    app.account_subscription
        .run_with("aliyun-quota".into(), move || async move {
            let root = task.data_root.clone();
            let now = super::super::now_ms();
            let now_f64 = now as f64;
            let (cached, configured, cookies_present) = tokio::task::spawn_blocking(move || {
                (
                    read_aliyun_cached(&root, now_f64),
                    has_aliyun_provider_or_env(&root),
                    has_aliyun_cookies(&root, now_f64),
                )
            })
            .await
            .unwrap_or((None, false, false));

            if let Some(cached_value) = cached {
                return cached_value;
            }

            json!({
                "ok": true,
                "status": "needs_login",
                "needsLogin": true,
                "configured": configured,
                "hasCookies": cookies_present,
                "fetchedAt": now,
                "loginUrl": ALIYUN_CONSOLE_URL,
                "error": "需要登录阿里云百炼控制台后查询余量，点余量徽标可打开登录窗口",
            })
        })
        .await
}

fn find_chrome_binary() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("MULTICC_CHROME_BIN") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            let path = PathBuf::from(trimmed);
            if crate::cli_bin::is_runnable_file(&path) {
                return Some(path);
            }
            return None;
        }
    }
    let candidates: Vec<PathBuf> = if cfg!(target_os = "macos") {
        [
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
            "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect()
    } else if cfg!(windows) {
        let mut out = Vec::new();
        for base in [
            std::env::var("PROGRAMFILES").unwrap_or_else(|_| r"C:\Program Files".to_owned()),
            std::env::var("PROGRAMFILES(X86)")
                .unwrap_or_else(|_| r"C:\Program Files (x86)".to_owned()),
            std::env::var("LOCALAPPDATA").unwrap_or_default(),
        ] {
            if !base.is_empty() {
                out.push(
                    PathBuf::from(base)
                        .join("Google")
                        .join("Chrome")
                        .join("Application")
                        .join("chrome.exe"),
                );
            }
        }
        out
    } else {
        [
            "/usr/bin/google-chrome",
            "/usr/bin/google-chrome-stable",
            "/usr/bin/chromium",
            "/usr/bin/chromium-browser",
            "/snap/bin/chromium",
            "/usr/bin/microsoft-edge",
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect()
    };
    candidates
        .into_iter()
        .find(|candidate| crate::cli_bin::is_runnable_file(candidate))
}

fn spawn_system_browser(url: &str) -> Result<Option<u32>, std::io::Error> {
    let mut cmd = if cfg!(target_os = "macos") {
        let mut c = tokio::process::Command::new("/usr/bin/open");
        c.arg(url);
        c
    } else if cfg!(windows) {
        let mut c = tokio::process::Command::new("cmd");
        c.args(["/C", "start", "", url]);
        c
    } else {
        let mut c = tokio::process::Command::new("xdg-open");
        c.arg(url);
        c
    };
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let pid = child.id();
    tokio::spawn(async move {
        let _ = child.wait().await;
    });
    Ok(pid)
}

/// Native quota login launcher for `opencode` / `qoder` / `kimi` / `claude` / `aliyun`.
/// Opens a visible Chrome window on the managed quota profile (falling back to the
/// system browser or an actionable manual login URL payload when headless).
pub(super) async fn open_login(app: &Arc<App>, kind: &str) -> (u16, Value) {
    let url = login_url_for_kind(kind);
    let profile_dir = app.data_root.join("quota-browser-profile");
    let profile_for_create = profile_dir.clone();
    let chrome = tokio::task::spawn_blocking(move || {
        let _ = std::fs::create_dir_all(&profile_for_create);
        find_chrome_binary()
    })
    .await
    .ok()
    .flatten();

    if let Some(binary) = chrome {
        let mut cmd = tokio::process::Command::new(binary);
        cmd.arg(format!("--user-data-dir={}", profile_dir.display()))
            .arg("--remote-debugging-port=0")
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg(&url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Ok(mut child) = cmd.spawn() {
            let pid = child.id();
            tokio::spawn(async move {
                let _ = child.wait().await;
            });
            return (
                200,
                json!({
                    "ok": true,
                    "message": quota_routes::login_message(kind),
                    "loginUrl": url,
                    "mode": "managed_chrome",
                    "pid": pid,
                }),
            );
        }
    }

    if let Ok(pid) = spawn_system_browser(&url) {
        return (
            200,
            json!({
                "ok": true,
                "message": quota_routes::login_message(kind),
                "loginUrl": url,
                "mode": "system_browser",
                "pid": pid,
            }),
        );
    }

    (
        200,
        json!({
            "ok": true,
            "opened": false,
            "manual": true,
            "loginUrl": url,
            "message": format!("未检测到本地浏览器，请手动在浏览器打开 {url} 完成登录后再查询余量"),
        }),
    )
}
