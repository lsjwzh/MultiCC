//! 供应商余额与借道余量入口，复用供应商记录、额度缓存和展示内核。
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};

use axum::body::Body;
use axum::http::{Method, Response};
use multicc_core::http_gate::{query_param, QueryParam};
use serde_json::{json, Value};
use tokio::sync::watch;

use super::express::{self, RequestCtx};
use super::{provider_balance_adapters as adapters, App};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Route {
    All,
    One,
    ResetCards,
    ClaudeRelay,
    CodexRelay,
    AllOptions,
    OneOptions,
    ResetCardsOptions,
    ClaudeRelayOptions,
    CodexRelayOptions,
}

pub fn is_relay(route: Route) -> bool {
    matches!(
        route,
        Route::ClaudeRelay
            | Route::CodexRelay
            | Route::ClaudeRelayOptions
            | Route::CodexRelayOptions
    )
}

fn parts(path: &str) -> Vec<&str> {
    path.strip_suffix('/')
        .unwrap_or(path)
        .split('/')
        .skip(1)
        .collect()
}

pub fn claim(method: &Method, path: &str) -> Option<Route> {
    let p = parts(path);
    if p.iter().any(|s| s.is_empty()) {
        return None;
    }
    let candidate = match p.as_slice() {
        ["api", providers, balances]
            if providers.eq_ignore_ascii_case("providers")
                && balances.eq_ignore_ascii_case("balances") =>
        {
            (Route::All, Route::AllOptions)
        }
        ["api", providers, _, _, balance]
            if providers.eq_ignore_ascii_case("providers")
                && balance.eq_ignore_ascii_case("balance") =>
        {
            (Route::One, Route::OneOptions)
        }
        ["api", providers, _, _, reset]
            if providers.eq_ignore_ascii_case("providers")
                && reset.eq_ignore_ascii_case("reset-cards") =>
        {
            (Route::ResetCards, Route::ResetCardsOptions)
        }
        [proxy, _, remote, quota]
            if proxy.eq_ignore_ascii_case("claude-proxy")
                && remote.eq_ignore_ascii_case("remote")
                && quota.eq_ignore_ascii_case("quota") =>
        {
            (Route::ClaudeRelay, Route::ClaudeRelayOptions)
        }
        [proxy, _, quota]
            if proxy.eq_ignore_ascii_case("codex-proxy") && quota.eq_ignore_ascii_case("quota") =>
        {
            (Route::CodexRelay, Route::CodexRelayOptions)
        }
        _ => return None,
    };
    match method.as_str() {
        "GET" | "HEAD" if candidate.0 != Route::ResetCards => Some(candidate.0),
        "POST" if candidate.0 == Route::ResetCards => Some(candidate.0),
        "POST" if is_relay(candidate.0) => Some(candidate.0),
        "OPTIONS" => Some(candidate.1),
        _ => None,
    }
}

#[path = "provider_balance_store.rs"]
mod store;
pub(super) use store::call as facts;
pub(super) use store::virtual_member;

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or("")
}
fn has_ago(text: &str) -> bool {
    text.split("{ago:").skip(1).any(|part| {
        part.split_once('}')
            .is_some_and(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    })
}

fn stale_fallback(
    entry: &Value,
    app_type: &str,
    id: &str,
    strategy: &str,
    detail: Option<&str>,
) -> Option<Value> {
    if !matches!(text(&entry["summary"]["kind"]), "balance" | "window") {
        return None;
    }
    let bar_text = entry["barText"].as_str()?.trim();
    if bar_text.is_empty() {
        return None;
    }
    // Number(null) === 0 in the old cache path; missing/non-numeric stays null.
    let fetched_at = match entry.get("fetchedAt") {
        Some(Value::Null) => Some(0.0),
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => {
            if s.trim().is_empty() {
                Some(0.0)
            } else {
                s.parse().ok()
            }
        }
        Some(Value::Bool(b)) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
    .filter(|n| n.is_finite());
    let stamp = match fetched_at {
        Some(at) if !has_ago(bar_text) => format!(" · 上次同步 {{ago:{at}}}"),
        _ => String::new(),
    };
    let suffix = detail
        .filter(|s| !s.is_empty())
        .map(|s| format!("（{s}）"))
        .unwrap_or_default();
    let mut result = json!({ "ok": true, "dto": entry["summary"],
        "bar": { "text": format!("{bar_text}{stamp}"), "color": "#8b949e", "title": format!("实时查询失败，这是最近一次成功同步的余量，点击重试{suffix}"), "action": null },
        "fetchedAt": fetched_at, "cached": true, "stale": true, "providerId": id, "appType": app_type, "strategy": strategy });
    if let Some(detail) = detail.filter(|s| !s.is_empty()) {
        result["detail"] = json!(detail);
    }
    Some(result)
}

async fn cached(app: &Arc<App>, app_type: &str, id: &str) -> Result<Value, String> {
    facts(
        app,
        json!({ "op":"cached", "appType":app_type, "id":id, "now":super::now_ms() }),
    )
    .await
}

type Pending = watch::Receiver<Option<Value>>;
type Flights = Mutex<HashMap<String, Pending>>;
struct FlightGuard(String);
impl Drop for FlightGuard {
    fn drop(&mut self) {
        flights()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
    }
}

fn flights() -> &'static Flights {
    static FLIGHTS: OnceLock<Flights> = OnceLock::new();
    FLIGHTS.get_or_init(|| Mutex::new(HashMap::new()))
}

// 每个实际查询独立任务持有生命周期；HTTP 客户端断开不会留下永不完成的去重项。
fn query_one(
    app: Arc<App>,
    app_type: String,
    id: String,
    allow_cached: bool,
) -> Pin<Box<dyn Future<Output = Value> + Send>> {
    Box::pin(async move {
        let key = format!("{}:{allow_cached}:{app_type}:{id}", app.data_root.display());
        let mut receiver = {
            let mut pending = flights().lock().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = pending.get(&key) {
                existing.clone()
            } else {
                let (sender, receiver) = watch::channel(None);
                pending.insert(key.clone(), receiver.clone());
                tokio::spawn(async move {
                    let _guard = FlightGuard(key);
                    let result = fetch_one(app, app_type, id, allow_cached)
                        .await
                        .unwrap_or(Value::Null);
                    sender.send_replace(Some(result));
                });
                receiver
            }
        };
        loop {
            if let Some(value) = receiver.borrow().clone() {
                return value;
            }
            if receiver.changed().await.is_err() {
                return Value::Null;
            }
        }
    })
}

/// Reuse the balance endpoint's single-flight query and cache writer. A failed
/// poll must not turn every routing decision into another network request.
pub(crate) fn refresh_for_routing(app: &Arc<App>, cli: &str, id: &str) {
    use std::time::{Duration, Instant};
    static TRIES: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    let Ok(mut tries) = TRIES.get_or_init(Default::default).lock() else {
        return;
    };
    tries.retain(|_, at| at.elapsed() < Duration::from_secs(60));
    let key = format!("{}:{cli}:{id}", app.data_root.display());
    if tries.contains_key(&key) {
        return;
    }
    tries.insert(key, Instant::now());
    drop(tries);
    tokio::spawn(query_one(
        Arc::clone(app),
        cli.to_owned(),
        id.to_owned(),
        true,
    ));
}

async fn fetch_one(
    app: Arc<App>,
    app_type: String,
    id: String,
    allow_cached: bool,
) -> Result<Value, String> {
    let facts = facts(&app, json!({ "op":"facts", "appType":app_type, "id":id })).await?;
    if facts["found"] != true {
        return Ok(json!({ "ok":false, "reason":"not_found" }));
    }
    let actual_type = text(&facts["provider"]["appType"]);
    if facts["provider"]["virtual"] == true {
        let selected = store::call(
            &app,
            json!({ "op":"virtualMember", "appType":app_type, "id":id }),
        )
        .await?;
        if selected["member"].is_null() {
            return Ok(
                json!({ "ok":false, "reason":"no_available_member", "providerId":id, "appType":actual_type, "virtual":true }),
            );
        }
        let result = query_one(
            app,
            text(&selected["member"]["appType"]).to_string(),
            text(&selected["member"]["id"]).to_string(),
            allow_cached,
        )
        .await;
        let mut result = result.as_object().cloned().unwrap_or_default();
        result.insert("providerId".into(), json!(id));
        result.insert("virtual".into(), json!(true));
        result.insert("quotaScope".into(), json!("current_member"));
        return Ok(Value::Object(result));
    }
    let target = &facts["target"];
    let strategy = text(&target["strategy"]);
    if !adapters::supported(strategy) {
        return Ok(
            json!({ "ok":false, "reason":"unsupported", "providerId":id, "appType":actual_type }),
        );
    }
    let (dto, detail) = match adapters::poll(&app, target, super::now_ms()).await {
        Ok(dto) => (dto, None),
        Err(detail) => (None, Some(detail.chars().take(300).collect::<String>())),
    };
    let Some(mut dto) = dto else {
        let mut failure = json!({ "ok":false, "reason":"fetch_failed", "providerId":id, "appType":actual_type, "strategy":strategy });
        if let Some(detail) = detail.as_deref().filter(|s| !s.is_empty()) {
            failure["detail"] = json!(detail);
        }
        let _ = store::call(&app, json!({ "op":"record", "appType":actual_type, "id":id, "result":failure, "now":super::now_ms() })).await;
        if allow_cached {
            if let Ok(answer) = cached(&app, actual_type, &id).await {
                if let Some(fallback) = stale_fallback(
                    &answer["entry"],
                    actual_type,
                    &id,
                    strategy,
                    detail.as_deref(),
                ) {
                    return Ok(fallback);
                }
            }
        }
        return Ok(failure);
    };
    let now = super::now_ms();
    // 插件会短时复用同一次 Google 读数，保留真实采样时间。
    let fetched_at = if strategy == super::web2api::ID {
        dto["fetchedAt"]
            .as_i64()
            .filter(|at| (1..=now).contains(at))
            .unwrap_or(now)
    } else {
        now
    };
    dto["fetchedAt"] = json!(fetched_at);
    let bar = multicc_core::js::to_serde(&multicc_core::quota_bar_view::provider_balance(
        &multicc_core::js::JsValue::string(strategy),
        &multicc_core::js::from_serde(&dto),
        &multicc_core::js::JsValue::Number(fetched_at as f64),
        super::now_ms() as f64,
    ));
    let mut success = json!({ "ok":true, "providerId":id, "appType":actual_type, "strategy":strategy, "dto":dto, "bar":bar, "fetchedAt":fetched_at });
    if let Ok(recorded) = store::call(
        &app,
        json!({ "op":"record", "appType":actual_type, "id":id, "result":success, "now":now }),
    )
    .await
    {
        if !recorded["snapshot"].is_null() {
            success["snapshot"] = recorded["snapshot"].clone();
        }
    }
    // 余额刷新完成后立即同步线路健康上下文（充值恢复后即时解除旧的额度/故障冷却）
    let refresh_entry = json!({
        "status": "ok",
        "fetchedAt": fetched_at as f64,
        "summary": success["dto"],
    });
    let root_owned = app.data_root.clone();
    let cli_owned = actual_type.to_string();
    let id_owned = id.clone();
    let _ = tokio::task::spawn_blocking(move || {
        multicc_core::route_health::sync_limit_entry(
            Some(&root_owned),
            &cli_owned,
            &id_owned,
            &refresh_entry,
            fetched_at as f64,
        );
    })
    .await;
    Ok(success)
}

/// 聊天回合失败时若实时查到 Web2API 额度状态（例如 5h/周额度已耗尽），同步写入
/// provider 额度缓存与路由健康表，并返回可供前端 `rate_limit_event` 渲染的进度条。
pub(crate) async fn record_web2api_quota(
    app: &Arc<App>,
    provider_id: &str,
    mut dto: Value,
) -> Option<Value> {
    if provider_id.trim().is_empty() {
        return None;
    }
    let now = super::now_ms();
    let fetched_at = dto["fetchedAt"]
        .as_i64()
        .filter(|at| (1..=now).contains(at))
        .unwrap_or(now);
    dto["fetchedAt"] = json!(fetched_at);
    let bar = multicc_core::js::to_serde(&multicc_core::quota_bar_view::provider_balance(
        &multicc_core::js::JsValue::string(super::web2api::ID),
        &multicc_core::js::from_serde(&dto),
        &multicc_core::js::JsValue::Number(fetched_at as f64),
        super::now_ms() as f64,
    ));
    let success = json!({
        "ok": true,
        "providerId": provider_id,
        "appType": "codex",
        "strategy": super::web2api::ID,
        "dto": dto,
        "bar": bar,
        "fetchedAt": fetched_at,
    });
    let _ = store::call(
        app,
        json!({ "op": "record", "appType": "codex", "id": provider_id, "result": success, "now": now }),
    )
    .await;
    let refresh_entry = json!({
        "status": "ok",
        "fetchedAt": fetched_at as f64,
        "summary": success["dto"],
    });
    let root_owned = app.data_root.clone();
    let id_owned = provider_id.to_owned();
    let _ = tokio::task::spawn_blocking(move || {
        multicc_core::route_health::sync_limit_entry(
            Some(&root_owned),
            "codex",
            &id_owned,
            &refresh_entry,
            fetched_at as f64,
        );
    })
    .await;
    Some(bar)
}

/// 当 Web2API 代理处于熔断冷却导致实时 `/admin/api/quota` 查询也失败时，
/// 回退读取最近一次落盘的额度快照，以便仍能识别尚未重置的 5h/周额度耗尽。
pub(crate) async fn cached_web2api_quota(app: &Arc<App>, provider_id: &str) -> Option<Value> {
    if provider_id.trim().is_empty() {
        return None;
    }
    let res = store::call(
        app,
        json!({ "op": "cached", "appType": "codex", "id": provider_id, "now": super::now_ms() }),
    )
    .await
    .ok()?;
    let summary = res["entry"]["summary"].clone();
    summary.is_object().then_some(summary)
}

async fn query_all(app: &Arc<App>) -> Result<Value, String> {
    let answer = facts(app, json!({ "op":"list" })).await?;
    let providers = answer["providers"]
        .as_array()
        .ok_or("provider list unavailable")?;
    let mut tasks = tokio::task::JoinSet::new();
    for (index, provider) in providers.iter().enumerate() {
        let app = app.clone();
        let provider = provider.clone();
        tasks.spawn(async move {
            let result = query_one(
                app,
                text(&provider["appType"]).into(),
                text(&provider["id"]).into(),
                true,
            )
            .await;
            let mut row = serde_json::Map::new();
            row.insert("name".into(), provider["name"].clone());
            if let Some(result) = result.as_object() {
                row.extend(result.clone());
            }
            (index, Value::Object(row))
        });
    }
    let mut rows = vec![Value::Null; providers.len()];
    while let Some(result) = tasks.join_next().await {
        let (index, value) = result.map_err(|_| "provider balance task failed")?;
        rows[index] = value;
    }
    Ok(json!({ "ok":true, "results":rows }))
}

pub async fn handle(app: &Arc<App>, route: Route, ctx: &RequestCtx) -> Response<Body> {
    match route {
        Route::ResetCardsOptions => return super::options(ctx, "POST"),
        Route::AllOptions | Route::OneOptions => return super::options(ctx, "GET,HEAD"),
        Route::ClaudeRelayOptions | Route::CodexRelayOptions => {
            return super::options(ctx, "GET,HEAD,POST")
        }
        _ => {}
    }
    if route == Route::ResetCards {
        return super::provider_reset_cards::handle(app, ctx).await;
    }
    let relay = is_relay(route);
    let headers: &[(&str, &str)] = if relay {
        &[("Cache-Control", "no-store")]
    } else {
        &[]
    };
    let result = if route == Route::All {
        query_all(app).await
    } else {
        let p = parts(&ctx.path);
        let (app_type, id) = match route {
            Route::ClaudeRelay => (
                Some("claude".into()),
                super::download::decode_uri_component(p[1]),
            ),
            Route::CodexRelay => (
                Some("codex".into()),
                super::download::decode_uri_component(p[1]),
            ),
            _ => (
                super::download::decode_uri_component(p[2]),
                super::download::decode_uri_component(p[3]),
            ),
        };
        let (Some(app_type), Some(id)) = (app_type, id) else {
            return express::error(ctx, 400, "Failed to decode param");
        };
        if !relay
            && matches!(query_param(&ctx.original_url, "cached"), QueryParam::Text(value) if value == "1")
        {
            cached(app, &app_type, &id).await.map(|answer| {
                if answer["found"] != true {
                    json!({ "ok":false, "reason":"not_found" })
                } else if let Some(mut snapshot) = answer["snapshot"].as_object().cloned() {
                    snapshot.insert("cached".into(), json!(true));
                    Value::Object(snapshot)
                } else {
                    json!({ "ok":false, "reason":"no_cached_limit" })
                }
            })
        } else {
            Ok(query_one(app.clone(), app_type, id, !relay).await)
        }
    };
    match result {
        Ok(result) if !result.is_null() || relay => {
            let status = if result["reason"] == "not_found" {
                404
            } else {
                200
            };
            express::json(ctx, status, &result, headers)
        }
        _ => {
            let body = if relay {
                json!({ "ok":false, "reason":"fetch_failed" })
            } else {
                json!({ "ok":false, "error":if route == Route::All { "provider balances failed" } else { "provider balance failed" } })
            };
            express::json(ctx, 500, &body, headers)
        }
    }
}
