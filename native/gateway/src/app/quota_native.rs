//! Disk-backed quota bar projection and direct Codex usage observation.
use std::{path::Path, sync::Arc};

use multicc_core::{
    account_subscription as accounts, durable_state, js, provider_store,
    quota_routes::{self, BarInput, BAR_KINDS},
    usage_limit_poll,
};
use serde_json::{json, Map, Value};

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
    let Some(token) = auth["accessToken"].as_str() else {
        return json!({"status":"no_auth","error":if account.is_empty() {
            "未找到 ~/.codex/auth.json，请先登录 codex"
        } else {
            "该账号尚未完成登录"
        }});
    };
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
    let reply = match app.outbound.send(request).await {
        Ok(reply) => reply,
        Err(error) if error.is_timeout() => return unavailable("timeout after 10000ms"),
        Err(_) => return unavailable("fetch failed"),
    };
    if matches!(reply.status, 401 | 403) {
        return json!({"status":"no_auth","error":format!(
            "Codex 登录凭证已失效（HTTP {}），请重新登录 codex", reply.status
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
