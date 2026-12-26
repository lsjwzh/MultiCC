use axum::body::{to_bytes, Body};
use axum::http::{Method, Request, Response};
use base64::{engine::general_purpose::STANDARD, Engine};
use multicc_core::{
    auth_runtime::{Request as AuthRequest, Response as AuthResponse},
    auth_security, http_gate,
    machines::{self, PROXY_BODY_LIMIT},
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    convert::Infallible,
    net::SocketAddr,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, oneshot};

use super::{decoded, express, unavailable, App, RequestCtx, Route};

const NO_STORE: &[(&str, &str)] = &[("Cache-Control", "no-store")];

fn proxy_failures() -> &'static Mutex<HashMap<String, (u32, Instant)>> {
    static MAP: OnceLock<Mutex<HashMap<String, (u32, Instant)>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cooldown_for(consecutive_failures: u32) -> Duration {
    if consecutive_failures <= 1 {
        Duration::ZERO
    } else {
        Duration::from_secs(60.min(20 * u64::from(consecutive_failures - 1)))
    }
}

fn is_in_cooldown(id: &str, now: Instant) -> bool {
    let Ok(map) = proxy_failures().lock() else {
        return false;
    };
    map.get(id).is_some_and(|(_, until)| now < *until)
}

fn record_proxy_outcome(id: &str, status: u16, now: Instant) {
    let Ok(mut map) = proxy_failures().lock() else {
        return;
    };
    if matches!(status, 502 | 504) {
        let entry = map.entry(id.to_owned()).or_insert((0, now));
        entry.0 = entry.0.saturating_add(1);
        entry.1 = now + cooldown_for(entry.0);
    } else {
        map.remove(id);
    }
}

pub(super) fn operation(route: Route) -> Option<&'static str> {
    Some(match route {
        Route::MachinesList => "list",
        Route::MachinesSelf => "self",
        Route::MachinesGrants => "grants",
        Route::MachinesPair => "pair",
        Route::MachinesConnectionDelete => "disconnect",
        Route::MachinesGrantRevoke => "revoke",
        Route::MachinesAdd => "add",
        Route::MachinesRename => "rename",
        Route::MachinesDelete => "remove",
        Route::MachinesWsTicket => "websocket",
        _ => return None,
    })
}

pub(super) async fn handle(
    app: &App,
    ctx: &RequestCtx,
    mut operation: &str,
    params: &Value,
    mut body: Value,
) -> Response<Body> {
    let root = app.data_root.to_string_lossy();
    let id = params["machineId"].as_str().unwrap_or_default();
    match operation {
        "pair" => {
            let Ok(snapshot) = app.auth.snapshot().await else {
                return unavailable(ctx);
            };
            if snapshot.shutting_down
                || !auth_security::verify_access_token(
                    &snapshot.secret,
                    ctx.headers.get("x-access-token"),
                )
            {
                return express::json(
                    ctx,
                    403,
                    &json!({
                        "error": "目标电脑访问密码不正确，或尚未设置访问密码"
                    }),
                    &[],
                );
            }
        }
        "disconnect" => {
            let credential = ctx
                .headers
                .get("x-multicc-machine-grant")
                .unwrap_or("")
                .to_owned();
            if credential.is_empty() {
                return express::json(ctx, 403, &json!({"error":"缺少电脑授权"}), &[]);
            }
            let root = root.to_string();
            let path = ctx.original_url.clone();
            let grant_id = tokio::task::spawn_blocking(move || {
                machines::authorize(&root, &credential, "DELETE", &path)
            })
            .await
            .ok()
            .flatten();
            let Some(grant_id) = grant_id else {
                return express::json(ctx, 403, &http_gate::auth_required_dto(&ctx.ids), &[]);
            };
            body = json!({"id":grant_id});
            operation = "revoke";
        }
        "rename" => body = json!({"id":id,"name":body["name"]}),
        "remove" => body = json!({"id":id}),
        "revoke" => body = json!({"id":params["grantId"]}),
        "websocket" => body = json!({"id":id,"path":body["path"]}),
        _ => {}
    }

    let snapshot = if operation == "websocket" {
        match app.auth.snapshot().await {
            Ok(snapshot) if !snapshot.shutting_down => Some(snapshot),
            _ => return unavailable(ctx),
        }
    } else {
        None
    };
    let reply = machines::operation_value(&root, operation, body).await;
    if let Some(snapshot) = snapshot.filter(|_| reply["status"] == 200) {
        let upstream = &reply["data"];
        let proxy_path = format!("{}{id}", crate::ws_machines::PREFIX);
        let request = AuthRequest::IssueTicket {
            revision: snapshot.revision,
            path: proxy_path.clone(),
            metadata: json!({"machineId":id,"upstream":upstream}),
        };
        return match app.auth.request(request).await {
            Ok(AuthResponse::Ticket {
                ticket, expires_at, ..
            }) => express::json(
                ctx,
                200,
                &json!({
                    "ticket":ticket,"expiresAt":expires_at,"path":upstream["path"],"proxyPath":proxy_path,
                }),
                NO_STORE,
            ),
            _ => unavailable(ctx),
        };
    }
    json_reply(ctx, &reply)
}

fn json_reply(ctx: &RequestCtx, reply: &Value) -> Response<Body> {
    express::json(ctx, status(reply), &reply["data"], NO_STORE)
}

fn status(reply: &Value) -> u16 {
    reply["status"]
        .as_u64()
        .and_then(|n| u16::try_from(n).ok())
        .unwrap_or(502)
}

fn proxy_parts(path: &str) -> Option<(&str, &str)> {
    let mut parts = path.strip_prefix('/')?.splitn(5, '/');
    for literal in ["api", "machines"] {
        if !parts.next()?.eq_ignore_ascii_case(literal) {
            return None;
        }
    }
    let id = parts.next().filter(|id| !id.is_empty())?;
    parts
        .next()?
        .eq_ignore_ascii_case("proxy")
        .then(|| (id, parts.next().unwrap_or("")))
}

pub(crate) fn claim_proxy(path: &str) -> bool {
    proxy_parts(path).is_some()
}

pub(crate) async fn handle_proxy(
    app: &Arc<App>,
    request: Request<Body>,
    physical_peer: SocketAddr,
) -> Response<Body> {
    let (parts, body) = request.into_parts();
    let ctx = RequestCtx::new(&parts);
    let Ok(snapshot) = app.auth.snapshot().await else {
        return unavailable(&ctx);
    };
    if snapshot.shutting_down {
        return express::json(
            &ctx,
            503,
            &http_gate::error_dto(
                "SERVER_SHUTTING_DOWN",
                "server is shutting down",
                &[],
                &ctx.ids,
            ),
            &[("Retry-After", "1")],
        );
    }
    if let Some(response) = app
        .gate(&ctx, &physical_peer.ip().to_string(), &snapshot)
        .await
    {
        return response;
    }
    if let Some(response) = super::cross_site_refusal(&ctx) {
        return response;
    }

    let (raw_id, tail) = proxy_parts(&ctx.path).expect("claimed machine proxy");
    let id = match decoded(&ctx, raw_id) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let mut path = format!("/{tail}");
    if let Some(query) = parts.uri.query() {
        path.push('?');
        path.push_str(query);
    }
    let root = app.data_root.to_string_lossy();
    let mut input = json!({"id":id,"path":path,"method":ctx.method.as_str()});
    if ctx.method == Method::GET
        && ctx
            .headers
            .get("accept")
            .is_some_and(|v| v.contains("text/event-stream"))
    {
        return event_response(&ctx, root.into_owned(), input).await;
    }
    let bytes = match to_bytes(body, PROXY_BODY_LIMIT).await {
        Ok(bytes) => bytes,
        Err(_) => return express::error(&ctx, 413, "request entity too large"),
    };
    let headers = [
        "content-type",
        "accept",
        "if-none-match",
        "if-modified-since",
        "range",
    ]
    .into_iter()
    .filter_map(|name| {
        ctx.headers
            .get(name)
            .map(|value| (name.into(), json!(value)))
    })
    .collect::<serde_json::Map<String, Value>>();
    input["headers"] = Value::Object(headers);
    if !bytes.is_empty() {
        input["body"] = json!(STANDARD.encode(bytes));
    }
    let get_like = matches!(ctx.method, Method::GET | Method::HEAD);
    if get_like && is_in_cooldown(&id, Instant::now()) {
        return express::json(
            &ctx,
            502,
            &json!({"error": "machine temporarily unreachable"}),
            NO_STORE,
        );
    }
    let reply = machines::operation_value(&root, "proxy", input).await;
    record_proxy_outcome(&id, status(&reply), Instant::now());
    match reply["body"]
        .as_str()
        .and_then(|encoded| STANDARD.decode(encoded).ok())
    {
        Some(bytes) => relay(
            &ctx,
            &reply,
            if ctx.method == Method::HEAD {
                Body::empty()
            } else {
                Body::from(bytes)
            },
        ),
        None => json_reply(&ctx, &reply),
    }
}

fn relay(ctx: &RequestCtx, reply: &Value, body: Body) -> Response<Body> {
    let status = status(reply);
    express::log_request(ctx, status);
    let mut builder = express::with_base_headers(Response::builder().status(status), ctx)
        .header("Cache-Control", "no-store");
    if let Some(headers) = reply["headers"].as_object() {
        for (name, value) in headers {
            if let Some(value) = value.as_str() {
                builder = builder.header(name.as_str(), value);
            }
        }
    }
    builder.body(body).unwrap_or_else(|_| unavailable(ctx))
}

async fn event_response(ctx: &RequestCtx, root: String, input: Value) -> Response<Body> {
    let (header_tx, header_rx) = oneshot::channel();
    let header_tx = std::sync::Mutex::new(Some(header_tx));
    let (tx, rx) = mpsc::channel(8);
    tokio::spawn(async move {
        let raw = input.to_string();
        let events = machines::events(&root, &raw, |raw| {
            let value = serde_json::from_str::<Value>(&raw).unwrap_or_default();
            let chunk = value["body"]
                .as_str()
                .and_then(|body| STANDARD.decode(body).ok());
            if value["status"].is_number() {
                if let Some(sender) = header_tx.lock().unwrap().take() {
                    let _ = sender.send((true, value));
                }
            }
            let tx = tx.clone();
            async move {
                match chunk {
                    Some(chunk) => tx.send(chunk).await.is_ok(),
                    None => !tx.is_closed(),
                }
            }
        });
        tokio::select! {
            answer = events => {
                if let Some(sender) = header_tx.lock().unwrap().take() {
                    let _ = sender.send((false, serde_json::from_str(&answer).unwrap_or_default()));
                }
            }
            _ = tx.closed() => {}
        }
    });
    match header_rx.await {
        Ok((true, header)) => {
            let stream = futures_util::stream::unfold(rx, |mut rx| async move {
                rx.recv()
                    .await
                    .map(|chunk| (Ok::<_, Infallible>(chunk), rx))
            });
            relay(ctx, &header, Body::from_stream(stream))
        }
        Ok((false, error)) => json_reply(ctx, &error),
        Err(_) => unavailable(ctx),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_circuit_breaker_progresses_and_resets() {
        let id = format!("test-machine-cb-{}", std::process::id());
        let t0 = Instant::now();
        record_proxy_outcome(&id, 200, t0);
        assert!(!is_in_cooldown(&id, t0));

        record_proxy_outcome(&id, 502, t0);
        assert!(!is_in_cooldown(&id, t0));

        record_proxy_outcome(&id, 502, t0);
        assert!(is_in_cooldown(&id, t0 + Duration::from_secs(19)));
        assert!(!is_in_cooldown(&id, t0 + Duration::from_secs(20)));

        record_proxy_outcome(&id, 504, t0);
        assert!(is_in_cooldown(&id, t0 + Duration::from_secs(39)));
        assert!(!is_in_cooldown(&id, t0 + Duration::from_secs(40)));

        record_proxy_outcome(&id, 502, t0);
        record_proxy_outcome(&id, 502, t0);
        assert!(is_in_cooldown(&id, t0 + Duration::from_secs(59)));
        assert!(!is_in_cooldown(&id, t0 + Duration::from_secs(60)));

        record_proxy_outcome(&id, 200, t0);
        assert!(!is_in_cooldown(&id, t0));
    }
}
