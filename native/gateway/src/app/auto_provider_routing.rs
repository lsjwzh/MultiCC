//! `POST /api/auto-provider/routing/test`, retired from
//! `src/routes/auto-provider-routing-test.js`.
//!
//! One real Jev call on the fixed `t1`/`t2` ladder, so the Auto Provider editor
//! can prove a pasted key works. The rules (target validation, the questions,
//! the escalation policy, the response codes) live in
//! `multicc_core::provider_misc`; the vault entry is read through the existing
//! secrets-vault host port with `source: 'routing_test'`, so the audit trail
//! names the feature rather than a generic HTTP read.
//!
//! Node's `outboundFetch` routes through the system proxy policy; the front
//! door's shared client ([`crate::outbound`]) makes the same decision, so a
//! machine that reaches the internet only through Clash (or a macOS system
//! proxy) reports the real routing verdict instead of a false network failure.
//! Loopback and `NO_PROXY` targets stay direct. `MULTICC_ROUTING_TEST_URL`
//! retargets the call (and may be plain HTTP), which is how the integration
//! and differential tests script the gateway answer.

use std::{
    path::Path,
    time::{Duration, Instant},
};

use axum::body::Body;
use axum::http::{Method, Response};
use multicc_core::{
    provider_misc, secret_audit,
    smart_routing::{self, ExternalVerdict},
    vault_metadata,
};
use serde_json::{json, Value};
use url::Url;

use crate::app::express::{self, RequestCtx};
use crate::app::App;
use crate::host_port;
use crate::outbound::{Outbound, Request};

const VAULT_PATH: &str = "/api/__host/secrets-vault";
const VAULT_SOURCE: &str = "routing_test";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Route {
    TestPost,
    TestOptions,
}

fn segments(path: &str) -> Option<Vec<&str>> {
    let rest = path.strip_prefix("/api/")?;
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    if rest.is_empty() {
        return None;
    }
    let parts: Vec<&str> = rest.split('/').collect();
    if parts.iter().any(|part| part.is_empty()) {
        return None;
    }
    Some(parts)
}

pub fn claim(method: &Method, path: &str) -> Option<Route> {
    let parts = segments(path)?;
    if parts.len() != 3
        || !parts[0].eq_ignore_ascii_case("auto-provider")
        || !parts[1].eq_ignore_ascii_case("routing")
        || !parts[2].eq_ignore_ascii_case("test")
    {
        return None;
    }
    match method.as_str() {
        "POST" => Some(Route::TestPost),
        "OPTIONS" => Some(Route::TestOptions),
        _ => None,
    }
}

fn now_ms(started: Instant) -> i64 {
    i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX)
}

/// `{ ok:false, code:'routing_test_failed' }` for any unexpected failure.
pub fn failed(ctx: &RequestCtx) -> Response<Body> {
    express::json(
        ctx,
        500,
        &json!({ "ok": false, "code": "routing_test_failed" }),
        &[],
    )
}

enum FetchError {
    Timeout,
    Network,
}

/// `fetch(endpoint, {method:'POST', ...})` + `response.text()` through the
/// shared outbound client, so redirects and proxy selection match the runtime.
async fn fetch_jev(
    outbound: &Outbound,
    endpoint: &str,
    key: &str,
    body: &Value,
    timeout: Duration,
) -> Result<(u16, bool, String), FetchError> {
    let url = Url::parse(endpoint).map_err(|_| FetchError::Network)?;
    let payload = serde_json::to_vec(body).map_err(|_| FetchError::Network)?;
    let mut request = Request::get(url, timeout);
    request.method = Method::POST;
    request.headers = vec![
        ("Authorization".to_string(), format!("Bearer {key}")),
        ("Content-Type".to_string(), "application/json".to_string()),
        ("Accept".to_string(), "application/json".to_string()),
    ];
    request.body = Some(payload);
    // Node's fetch follows redirects (and re-evaluates the exit per hop).
    request.follow_redirects = true;
    let reply = outbound.send(request).await.map_err(|error| {
        if error.is_timeout() {
            FetchError::Timeout
        } else {
            FetchError::Network
        }
    })?;
    Ok((
        reply.status,
        (200..300).contains(&reply.status),
        reply.text(),
    ))
}

async fn vault_key(host_port_num: u16, name: &str) -> Option<String> {
    let answer = host_port::call(
        host_port_num,
        VAULT_PATH,
        &json!({ "op": "reveal", "name": name, "source": VAULT_SOURCE }),
    )
    .await
    .ok()?;
    if answer.get("ok") != Some(&Value::Bool(true)) {
        return None;
    }
    let value = answer.get("value")?.as_str()?;
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn read_local_key(
    root: &Path,
    name: &str,
    source: &str,
    session_id: Option<&str>,
) -> Option<String> {
    if !vault_metadata::legacy_name(name) {
        return None;
    }
    let audit_path = root.join("logs/secret-audit.jsonl");
    let audit_path = audit_path.to_str()?;
    let started = Instant::now();
    let receipt = secret_audit::record(audit_path, &json!({
        "operation": "reveal", "phase": "started", "source": source, "sessionId": session_id, "names": [name],
    }).to_string()).ok()?;
    let receipt: Value = serde_json::from_str(&receipt).ok()?;
    let key = std::fs::read(root.join("secrets.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Vec<Value>>(&bytes).ok())
        .and_then(|rows| {
            rows.into_iter().rev().find_map(|row| {
                (row["name"].as_str() == Some(name))
                    .then(|| {
                        row["value"]
                            .as_str()
                            .map(str::trim)
                            .filter(|value| !value.is_empty())
                            .map(str::to_owned)
                    })
                    .flatten()
            })
        });
    secret_audit::record(audit_path, &json!({
        "operation": "reveal", "phase": "completed", "source": source, "sessionId": session_id,
        "callId": receipt["callId"], "names": [name], "durationMs": now_ms(started), "failed": key.is_none(),
    }).to_string()).ok()?;
    key
}

async fn classify(
    outbound: &Outbound,
    plan: &provider_misc::RoutingPlan,
    endpoint: &str,
    key: Option<String>,
    timeout_ms: u64,
) -> Value {
    let Some(key) = key else {
        return json!({ "ok": false, "code": "jev_key_missing" });
    };
    let payload = provider_misc::routing_request_body(&plan.text, &plan.model);
    match fetch_jev(
        outbound,
        endpoint,
        &key,
        &payload,
        Duration::from_millis(timeout_ms),
    )
    .await
    {
        Ok((status, ok, raw)) => provider_misc::routing_verdict(status, ok, &raw),
        Err(FetchError::Timeout) => json!({ "ok": false, "code": "jev_timeout" }),
        Err(FetchError::Network) => json!({ "ok": false, "code": "jev_network" }),
    }
}

pub(crate) async fn evaluate(
    app: &App,
    routing: &Value,
    prompt: &str,
    session_id: Option<&str>,
) -> ExternalVerdict {
    let started = Instant::now();
    let mut request = routing.clone();
    request["text"] = json!(prompt);
    let verdict = match provider_misc::routing_plan(&request) {
        Ok(plan) => {
            let root = app.data_root.clone();
            let name = plan.api_key_name.clone();
            let session_id = session_id.map(str::to_owned);
            let key = tokio::task::spawn_blocking(move || {
                read_local_key(&root, &name, "auto_provider_routing", session_id.as_deref())
            })
            .await
            .ok()
            .flatten();
            classify(&app.outbound, &plan, &plan.endpoint, key, 2500).await
        }
        Err(verdict) => verdict,
    };
    smart_routing::jev_external_verdict(&verdict, Some(started.elapsed().as_secs_f64() * 1000.0))
}

pub async fn handle(
    app: &App,
    route: Route,
    ctx: &RequestCtx,
    body: &Value,
    host_port_num: u16,
) -> Response<Body> {
    if route == Route::TestOptions {
        return super::options(ctx, "POST");
    }
    let started = Instant::now();
    let plan = match provider_misc::routing_plan(body) {
        Ok(plan) => plan,
        Err(dto) => return express::json(ctx, 400, &dto, &[]),
    };
    let key = if host_port_num == 0 {
        let root = app.data_root.clone();
        let name = plan.api_key_name.clone();
        tokio::task::spawn_blocking(move || read_local_key(&root, &name, VAULT_SOURCE, None))
            .await
            .ok()
            .flatten()
    } else {
        vault_key(host_port_num, &plan.api_key_name).await
    };
    let endpoint = std::env::var("MULTICC_ROUTING_TEST_URL")
        .ok()
        .filter(|value| !value.is_empty());
    let verdict = classify(
        &app.outbound,
        &plan,
        endpoint.as_deref().unwrap_or(&plan.endpoint),
        key,
        provider_misc::TEST_TIMEOUT_MS,
    )
    .await;
    let (status, body) = provider_misc::routing_response(&verdict, now_ms(started));
    express::json(ctx, status, &body, &[])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claims_the_retired_literal_route() {
        assert_eq!(
            claim(&Method::POST, "/api/auto-provider/routing/test"),
            Some(Route::TestPost)
        );
        assert_eq!(
            claim(&Method::POST, "/api/Auto-Provider/Routing/Test/"),
            Some(Route::TestPost)
        );
        assert_eq!(
            claim(&Method::OPTIONS, "/api/auto-provider/routing/test"),
            Some(Route::TestOptions)
        );
        assert_eq!(claim(&Method::GET, "/api/auto-provider/routing/test"), None);
        assert_eq!(claim(&Method::POST, "/api/auto-provider/routing"), None);
        assert_eq!(
            claim(&Method::POST, "/api/auto-provider/routing/test/extra"),
            None
        );
    }
}
