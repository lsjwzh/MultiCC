//! Explicit provider probes exercise the same CPR plan and transport used by
//! live chat. Output passes through exact credential redaction before the DTO.
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use multicc_core::{
    account_subscription, claude_models, egress_plugin, exact_secret, js::JsString,
    provider_catalog, provider_catalog_snapshot, provider_credentials, provider_misc as rules,
    provider_registry, provider_routing, provider_store, provider_writes,
    public_safety::public_error,
};
use multicc_cpr::{plan, transport::Exchange};
use serde_json::{json, Value};

use super::super::{aux_transport, provider_balance_adapters};
use super::{records, App};

const DEADLINE: Duration = Duration::from_secs(15);
const MAX_BODY: usize = 64 * 1024;
const CLAUDE_CANDIDATES: &[&str] = &[
    "claude-opus-5",
    "claude-sonnet-5",
    "claude-sonnet-4-5",
    "claude-opus-4-8",
    "claude-haiku-4-5",
    "claude-sonnet-4.5",
];

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

async fn lookup(app: &Arc<App>, kind: &str, id: &str) -> Result<Option<(Value, Value)>, String> {
    let (app, kind, id) = (app.clone(), kind.to_string(), id.to_string());
    tokio::task::spawn_blocking(move || {
        let Some(record) = records::lookup(&app, &kind, &id)? else {
            return Ok(None);
        };
        let summary = provider_catalog_snapshot::summarize(&app.home_dir, &record)?;
        Ok(Some((record, summary)))
    })
    .await
    .map_err(|_| "provider lookup failed")?
}

fn elapsed(started: Instant) -> i64 {
    i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX)
}

async fn prepare(
    app: &App,
    record: &Value,
    kind: &str,
    model: &Value,
) -> Result<plan::Plan, String> {
    let mut provider = record.clone();
    if kind == "codex" {
        provider["settingsConfig"] =
            provider_routing::effective_codex(record, &app.public_port().to_string());
    }
    let codex = kind == "codex";
    let official_claude = kind == "claude" && record["builtinOfficial"] == true;
    let body = if codex {
        rules::codex_speedtest_body(model)
    } else {
        rules::claude_speedtest_body(model, official_claude)
    };
    let id = text(record, "id");
    let route = plan::Route {
        protocol: kind.into(),
        provider_id: id.into(),
        main_provider_id: id.into(),
        session_id: String::new(),
        role: "main".into(),
        agent_role: String::new(),
        route_name: "speedtest".into(),
        model: model.as_str().unwrap_or_default().into(),
        api_path: if codex { "/responses" } else { "/v1/messages" }.into(),
        query: if codex { "" } else { "?beta=true" }.into(),
        is_stream: codex,
    };
    let mut headers = json!({"content-type":"application/json"});
    if codex {
        headers["accept"] = json!("text/event-stream");
    } else {
        headers["anthropic-version"] = json!("2023-06-01");
        if official_claude {
            headers["x-app"] = json!("cli");
        }
    }
    let mut input = json!({"provider":provider,"route":route,"method":"POST","body":body.to_string(),
        "officialViaProxy":official_claude,"headers":headers,"headersTimeoutMs":15_000});
    let mut prepared = plan::prepare(input.clone())?;
    if let Some(request) = prepared.get("credentialRequest") {
        let id = text(request, "accountId");
        if !id.is_empty() && !account_subscription::valid_account(id) {
            return Err("invalid official account".into());
        }
        if codex {
            let path = account_subscription::codex_auth_file(&app.home_dir, id);
            let credential = tokio::task::spawn_blocking(move || {
                let auth = provider_store::read(&path)?.unwrap_or_default();
                Ok::<_, String>(provider_credentials::codex_credential(
                    &auth,
                    super::super::now_ms() as f64,
                ))
            })
            .await
            .map_err(|_| "Codex credential read failed")??;
            if credential["ok"] != true {
                return Err("Codex credential unavailable or expired".into());
            }
            input["codexCredential"] = credential;
        } else {
            let auth = provider_balance_adapters::credentials(
                app,
                &json!({
                    "strategy":"claude-oauth-usage","officialAccountId":id,
                }),
            )
            .await?;
            input["officialToken"] = auth["accessToken"].clone();
        }
        prepared = plan::prepare(input)?;
    }
    let mut plan: plan::Plan = serde_json::from_value(prepared["plan"].clone())
        .map_err(|_| "provider request plan unavailable")?;
    let url = url::Url::parse(&plan.url).map_err(|_| "invalid provider address")?;
    let proxy =
        if let Some(binding) = egress_plugin::parse_egress_binding(record.get("egressBinding"))? {
            crate::egress_runtime::resolve_egress_proxy_url(&binding)
                .await
                .map_err(|_| "provider egress unavailable")?
        } else {
            app.outbound
                .proxy_for_url(&url)
                .await
                .map_err(|_| "provider egress unavailable")?
        };
    let allowlist = provider_writes::normalize_egress_ip_allowlist(record.get("egressIpAllowlist"));
    if !allowlist.is_empty() {
        let mut builder = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(4));
        if !proxy.is_empty() {
            builder = builder
                .proxy(reqwest::Proxy::all(proxy.as_str()).map_err(|_| "invalid provider proxy")?);
        }
        let client = tokio::task::spawn_blocking(move || builder.build())
            .await
            .map_err(|_| "provider egress check failed")?
            .map_err(|_| "provider egress check failed")?;
        aux_transport::verify_exit(
            &client,
            &allowlist,
            &["https://checkip.amazonaws.com", "https://icanhazip.com"],
        )
        .await?;
    }
    plan.proxy_url = (!proxy.is_empty()).then_some(proxy);
    Ok(plan)
}

fn redaction(plan: &plan::Plan) -> exact_secret::Secrets {
    exact_secret::normalize_secrets(
        plan.headers
            .iter()
            .filter(|(name, _)| {
                matches!(
                    name.as_str(),
                    "authorization" | "x-api-key" | "chatgpt-account-id"
                )
            })
            .map(|(_, value)| {
                JsString::from_rust_str(value.strip_prefix("Bearer ").unwrap_or(value))
            }),
    )
}

async fn measure(app: &App, record: &Value, kind: &str, model: &Value) -> Value {
    let started = Instant::now();
    let result = tokio::time::timeout(DEADLINE, async {
        let plan = prepare(app, record, kind, model).await?;
        let secrets = redaction(&plan);
        let input = serde_json::to_string(&plan).map_err(|_| "invalid provider request plan")?;
        let exchange = tokio::task::spawn_blocking(move || Exchange::new(input))
            .await
            .map_err(|_| "provider transport setup failed")??;
        let opened = exchange.open().await?;
        let streamed = opened["isStream"] == true;
        let mut status = opened["status"]
            .as_u64()
            .and_then(|n| u16::try_from(n).ok())
            .ok_or("invalid provider HTTP status")?;
        let mut bytes = Vec::new();
        let mut failed = false;
        let mut progressed = false;
        loop {
            let chunk = exchange.read().await?;
            if bytes.len() + chunk.data.len() > MAX_BODY {
                exchange.close().await;
                return Ok(rules::speedtest_too_large(status, model, elapsed(started)));
            }
            bytes.extend_from_slice(&chunk.data);
            if let Some(code) = chunk.meta["statusCode"]
                .as_u64()
                .and_then(|n| u16::try_from(n).ok())
            {
                status = code;
            }
            failed |= chunk.meta["failed"] == true;
            progressed |= chunk.meta["modelProgress"] == true;
            if chunk.meta["done"] == true {
                break;
            }
        }
        let raw = JsString::from_rust_str(&String::from_utf8_lossy(&bytes));
        let clean = exact_secret::redact_fragments(vec![raw], &secrets)
            .into_iter()
            .next()
            .unwrap_or_default()
            .to_string_lossy();
        let verdict = rules::speedtest_result(status, &clean, model, elapsed(started));
        let usable = if streamed {
            progressed || clean.contains("response.completed")
        } else {
            serde_json::from_slice::<Value>(&bytes).is_ok_and(|body| {
                let output = if kind == "codex" { "output" } else { "content" };
                body[output]
                    .as_array()
                    .is_some_and(|items| !items.is_empty())
            })
        };
        if verdict["ok"] == true && (failed || !usable) {
            return Ok(rules::speedtest_failure(
                elapsed(started),
                "provider returned no usable result",
            ));
        }
        Ok::<_, String>(verdict)
    })
    .await;
    match result {
        Ok(Ok(value)) => value,
        Ok(Err(error)) => rules::speedtest_error(Some(&error), elapsed(started)),
        Err(_) => rules::speedtest_failure(elapsed(started), "timeout"),
    }
}

pub(super) async fn speedtest(app: &Arc<App>, kind: &str, id: &str) -> (u16, Value) {
    let started = Instant::now();
    let (record, summary) = match lookup(app, kind, id).await {
        Ok(Some(pair)) => pair,
        Ok(None) => {
            return (
                404,
                rules::speedtest_failure(elapsed(started), "provider not found"),
            )
        }
        Err(error) => return (200, rules::speedtest_error(Some(&error), elapsed(started))),
    };
    let force = std::env::var("MULTICC_CLI_RELAY_FORCE").is_ok_and(|v| v == "1");
    let relay =
        provider_routing::targets::relay(kind, &record, force, &app.public_port().to_string());
    if relay.is_object() {
        let base = text(&relay, "relayBaseUrl").to_string();
        let key = text(&relay, "relayAuthToken").to_string();
        let probe = if kind == "codex" {
            crate::codex_relay_client::probe_codex_cli_relay(
                &crate::codex_relay_client::CodexCliRelayTarget {
                    relay_base_url: base,
                    relay_auth_token: key,
                },
            )
            .await
        } else {
            crate::claude_relay_client::probe_claude_cli_relay(
                &crate::claude_relay_client::ClaudeCliRelayTarget {
                    relay_base_url: base,
                    relay_auth_token: key,
                },
            )
            .await
        };
        return (
            200,
            super::cli_relay_speedtest_result(&probe, elapsed(started), kind),
        );
    }
    if summary["virtual"].is_object() {
        return (
            200,
            rules::speedtest_failure(elapsed(started), "请对组合中的实际线路测速"),
        );
    }
    let model = if kind == "codex" {
        if provider_catalog::official_codex(&record) {
            let Some(model) = rules::official_codex_model(&summary) else {
                return (
                    200,
                    rules::speedtest_failure(
                        elapsed(started),
                        "官方模型目录为空，请先登录 Codex 并刷新模型列表",
                    ),
                );
            };
            model
        } else {
            rules::codex_speedtest_model(&summary)
        }
    } else {
        let env = &provider_routing::config(&record)["env"];
        if record["builtinOfficial"] != true
            && (text(env, "ANTHROPIC_BASE_URL").is_empty() || summary["hasToken"] != true)
        {
            return (
                200,
                rules::speedtest_failure(elapsed(started), "缺少 API Key 或 Base URL"),
            );
        }
        let model = rules::claude_speedtest_model(
            env,
            &summary,
            Some(&json!(claude_models::fallback_ids())),
        );
        json!(if model.is_empty() {
            "claude-sonnet-4-5".into()
        } else {
            model
        })
    };
    (200, measure(app, &record, kind, &model).await)
}

pub(super) async fn probe(
    app: &Arc<App>,
    kind: &str,
    id: &str,
    candidates: Option<&Value>,
) -> (u16, Value) {
    let (record, summary) = match lookup(app, kind, id).await {
        Ok(Some(pair)) => pair,
        Ok(None) => return (404, json!({"error":"provider not found"})),
        Err(error) => {
            return (
                500,
                json!({"error":public_error(Some(&error), "provider lookup failed")}),
            )
        }
    };
    let candidates = match provider_registry::normalize_probe_candidates(candidates) {
        Ok(candidates) => candidates,
        Err((status, error)) => return (status, json!({"error":error})),
    };
    let candidates = candidates
        .filter(|models| !models.is_empty())
        .unwrap_or_else(|| {
            if kind == "claude" {
                CLAUDE_CANDIDATES
                    .iter()
                    .map(|model| model.to_string())
                    .collect()
            } else if provider_catalog::official_codex(&record) {
                rules::official_codex_model(&summary)
                    .and_then(|model| model.as_str().map(str::to_string))
                    .into_iter()
                    .collect()
            } else {
                vec![rules::codex_speedtest_model(&summary)
                    .as_str()
                    .unwrap_or("gpt-4o-mini")
                    .to_string()]
            }
        });
    if summary["virtual"].is_object() {
        return (
            200,
            json!({"tested":[],"accepted":[],"error":"请对组合中的实际线路探测"}),
        );
    }
    if text(&summary, "baseUrl").is_empty() && record["builtinOfficial"] != true {
        return (
            200,
            json!({"tested":[],"accepted":[],"error":"no base url"}),
        );
    }
    let force = std::env::var("MULTICC_CLI_RELAY_FORCE").is_ok_and(|v| v == "1");
    if !provider_routing::targets::relay(kind, &record, force, &app.public_port().to_string())
        .is_null()
    {
        return (
            200,
            json!({"tested":[],"accepted":[],"error":"CLI 借道线路请使用远程模型同步"}),
        );
    }
    let mut tested = Vec::new();
    let mut accepted = Vec::new();
    for candidate in candidates {
        let result = measure(app, &record, kind, &json!(candidate)).await;
        if result["ok"] == true {
            tested.push(json!({"model":candidate,"ok":true}));
            accepted.push(candidate);
        } else {
            tested.push(json!({"model":candidate,"ok":false,"reason":result["error"]}));
        }
    }
    (
        200,
        provider_registry::sanitize_probe_result(&json!({"tested":tested,"accepted":accepted})),
    )
}
