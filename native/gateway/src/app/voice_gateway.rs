//! Voice-gateway routes:
//!
//! * `GET/HEAD /api/voice-gateways`, `GET/HEAD /api/v1/voice-gateways`
//! * `GET/HEAD /api/directories/:id/voice-gateway` and `/api/v1/...`
//! * `PUT` and `DELETE` on the same two paths
//!
//! Path matching, status codes, bodies, header policy and error mapping live
//! here and in `multicc_core::voice_gateway_routes`. [`App::voice_gateway_write`]
//! serializes write operations across requests.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Response};
use multicc_core::provider_misc::api_meta;
use multicc_core::voice_gateway_routes as rules;
use serde_json::{json, Map, Value};

use crate::app::express::{self, RequestCtx};
use crate::app::App;

const NO_STORE: &[(&str, &str)] = &[("Cache-Control", "no-store")];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    List { versioned: bool },
    Inspect { versioned: bool },
    Ensure { versioned: bool },
    Remove { versioned: bool },
    Options(&'static str),
}

/// Segment view of `/api/<rest>`, one optional trailing slash removed. Express
/// matches literal segments case-insensitively and a parameter as `[^/]+?`, so
/// an empty segment never matches.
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
    let versioned = parts[0].eq_ignore_ascii_case("v1");
    let tail = if versioned { &parts[1..] } else { &parts[..] };
    match tail {
        [name] if name.eq_ignore_ascii_case("voice-gateways") => match method.as_str() {
            "GET" | "HEAD" => Some(Route::List { versioned }),
            "OPTIONS" => Some(Route::Options(rules::LIST_ALLOW)),
            _ => None,
        },
        [directory, id, name]
            if !id.is_empty()
                && directory.eq_ignore_ascii_case("directories")
                && name.eq_ignore_ascii_case("voice-gateway") =>
        {
            match method.as_str() {
                "GET" | "HEAD" => Some(Route::Inspect { versioned }),
                "PUT" => Some(Route::Ensure { versioned }),
                "DELETE" => Some(Route::Remove { versioned }),
                "OPTIONS" => Some(Route::Options(rules::DIRECTORY_ALLOW)),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The raw (still percent-encoded) `:id` of the claimed directory path.
fn raw_id(path: &str) -> Option<&str> {
    let parts = segments(path)?;
    let versioned = parts[0].eq_ignore_ascii_case("v1");
    let tail = if versioned { &parts[1..] } else { &parts[..] };
    match tail {
        [directory, id, name]
            if !id.is_empty()
                && directory.eq_ignore_ascii_case("directories")
                && name.eq_ignore_ascii_case("voice-gateway") =>
        {
            Some(id)
        }
        _ => None,
    }
}

fn unavailable(ctx: &RequestCtx) -> Response<Body> {
    express::json(
        ctx,
        503,
        &json!({
            "error": "语音网关接口尚未就绪，请更新原生模块",
            "code": "rust_backend_unavailable",
        }),
        &[],
    )
}

/// `sendFailure`: the legacy `{ ok:false, error, gatewayIds? }` body or the v1
/// `createErrorDto` one, at the status `resultStatus` gives the code.
fn send_failure(
    ctx: &RequestCtx,
    versioned: bool,
    code: &str,
    gateway_ids: Option<&Value>,
) -> Response<Body> {
    let status = rules::result_status(code);
    let body = if versioned {
        rules::versioned_failure(code, &ctx.ids)
    } else {
        rules::legacy_failure(code, gateway_ids)
    };
    express::json(ctx, status, &body, &[])
}

/// `sendSuccess`: the plain JSON body, or the v1 metadata envelope.
fn send_success(
    ctx: &RequestCtx,
    versioned: bool,
    status: u16,
    payload: Map<String, Value>,
    extra: &[(&str, &str)],
) -> Response<Body> {
    let body = if versioned {
        api_meta(payload, &ctx.ids.0, &ctx.ids.1)
    } else {
        Value::Object(payload)
    };
    express::json(ctx, status, &body, extra)
}

/// `GET|HEAD /api[/v1]/voice-gateways`.
async fn list(app: &Arc<App>, ctx: &RequestCtx, versioned: bool) -> Response<Body> {
    let Ok(records) = app.session_records() else {
        return unavailable(ctx);
    };
    let (gateways, launch) = app.voice_native.fleet_list(&records);
    let mut items = Vec::with_capacity(gateways.len());
    for gateway in gateways {
        if versioned {
            items.push(gateway);
        } else {
            match rules::with_launch(&gateway, &launch) {
                Some(value) => items.push(value),
                None => return unavailable(ctx),
            }
        }
    }
    let mut payload = Map::new();
    payload.insert("ok".into(), Value::Bool(true));
    payload.insert("gateways".into(), Value::Array(items));
    send_success(ctx, versioned, 200, payload, NO_STORE)
}

/// `GET|HEAD /api[/v1]/directories/:id/voice-gateway`.
async fn inspect(app: &Arc<App>, ctx: &RequestCtx, versioned: bool, id: &str) -> Response<Body> {
    let Ok(records) = app.session_records() else {
        return unavailable(ctx);
    };
    match app.voice_native.fleet_inspect(&records, id) {
        Ok((gateway, launch)) => {
            let gateway = if versioned {
                gateway
            } else {
                match rules::with_launch(&gateway, &launch) {
                    Some(value) => value,
                    None => return unavailable(ctx),
                }
            };
            let mut payload = Map::new();
            payload.insert("ok".into(), Value::Bool(true));
            payload.insert("gateway".into(), gateway);
            send_success(ctx, versioned, 200, payload, NO_STORE)
        }
        Err((code, gateway_ids)) => send_failure(ctx, versioned, &code, gateway_ids.as_ref()),
    }
}

/// `PUT /api[/v1]/directories/:id/voice-gateway`.
async fn ensure(
    app: &Arc<App>,
    ctx: &RequestCtx,
    versioned: bool,
    id: &str,
    body: &Value,
) -> Response<Body> {
    if rules::auto_install_invalid(body) {
        return send_failure(ctx, versioned, "voice_gateway_auto_install_invalid", None);
    }
    let options = rules::put_options(body);
    let _serialized = app.voice_gateway_write.lock().await;
    let Ok(records) = app.session_records() else {
        return unavailable(ctx);
    };
    match app.voice_native.fleet_ensure(&records, id, &options) {
        Ok((created, gateway, launch)) => {
            let gateway = if versioned {
                gateway
            } else {
                match rules::with_launch(&gateway, &launch) {
                    Some(value) => value,
                    None => return unavailable(ctx),
                }
            };
            let mut payload = Map::new();
            payload.insert("ok".into(), Value::Bool(true));
            payload.insert("created".into(), Value::Bool(created));
            payload.insert("gateway".into(), gateway);
            send_success(
                ctx,
                versioned,
                if created { 201 } else { 200 },
                payload,
                NO_STORE,
            )
        }
        Err((code, gateway_ids)) => send_failure(ctx, versioned, &code, gateway_ids.as_ref()),
    }
}

/// `DELETE /api[/v1]/directories/:id/voice-gateway`.
async fn remove(app: &Arc<App>, ctx: &RequestCtx, versioned: bool, id: &str) -> Response<Body> {
    let _serialized = app.voice_gateway_write.lock().await;
    let Ok(records) = app.session_records() else {
        return unavailable(ctx);
    };
    match app.voice_native.fleet_remove(&records, id) {
        Ok((gw_id, dir_id)) => {
            let mut payload = Map::new();
            payload.insert("ok".into(), Value::Bool(true));
            payload.insert("id".into(), Value::String(gw_id));
            payload.insert("directoryId".into(), Value::String(dir_id));
            send_success(ctx, versioned, 200, payload, &[])
        }
        Err((code, gateway_ids)) => send_failure(ctx, versioned, &code, gateway_ids.as_ref()),
    }
}

pub async fn handle(
    app: &Arc<App>,
    route: Route,
    ctx: &RequestCtx,
    body: &Value,
) -> Response<Body> {
    if let Route::Options(allow) = route {
        return super::options(ctx, allow);
    }
    if let Route::List { versioned } = route {
        return list(app, ctx, versioned).await;
    }
    let Some(raw) = raw_id(&ctx.path) else {
        return express::error(ctx, 400, "Failed to decode param");
    };
    let id = match super::download::decode_uri_component(raw) {
        Some(id) => id,
        None => return express::error(ctx, 400, "Failed to decode param"),
    };
    match route {
        Route::Inspect { versioned } => inspect(app, ctx, versioned, &id).await,
        Route::Ensure { versioned } => ensure(app, ctx, versioned, &id, body).await,
        Route::Remove { versioned } => remove(app, ctx, versioned, &id).await,
        Route::List { .. } | Route::Options(_) => unreachable!("answered above"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claims_follow_express_matching() {
        assert_eq!(
            claim(&Method::GET, "/api/voice-gateways"),
            Some(Route::List { versioned: false })
        );
        assert_eq!(
            claim(&Method::HEAD, "/api/Voice-Gateways/"),
            Some(Route::List { versioned: false })
        );
        assert_eq!(
            claim(&Method::GET, "/api/v1/voice-gateways"),
            Some(Route::List { versioned: true })
        );
        assert_eq!(
            claim(&Method::OPTIONS, "/api/v1/voice-gateways"),
            Some(Route::Options(rules::LIST_ALLOW))
        );
        assert_eq!(
            claim(&Method::GET, "/api/directories/dir-1/voice-gateway"),
            Some(Route::Inspect { versioned: false })
        );
        assert_eq!(
            claim(&Method::GET, "/api/V1/Directories/dir-1/Voice-Gateway/"),
            Some(Route::Inspect { versioned: true })
        );
        assert_eq!(
            claim(&Method::PUT, "/api/v1/directories/dir-1/voice-gateway"),
            Some(Route::Ensure { versioned: true })
        );
        assert_eq!(
            claim(&Method::DELETE, "/api/directories/dir-1/voice-gateway"),
            Some(Route::Remove { versioned: false })
        );
        assert_eq!(
            claim(&Method::OPTIONS, "/api/directories/dir-1/voice-gateway"),
            Some(Route::Options(rules::DIRECTORY_ALLOW))
        );
        // Deeper paths still belong to Node (runtime, restart).
        for path in [
            "/api/directories/dir-1/voice-gateway/runtime",
            "/api/directories/dir-1/voice-gateway/restart",
            "/api/directories/dir-1/voice-gateway/extra/",
        ] {
            assert_eq!(claim(&Method::GET, path), None, "{path}");
        }
        // Exact segment count, no empty segment, exact-case `/api/` prefix.
        assert_eq!(claim(&Method::GET, "/api/directories//voice-gateway"), None);
        assert_eq!(claim(&Method::GET, "/api/directories/dir-1"), None);
        assert_eq!(claim(&Method::GET, "/API/voice-gateways"), None);
        assert_eq!(claim(&Method::GET, "/api/voice-gateways//"), None);
        assert_eq!(claim(&Method::GET, "/api/v1"), None);
        // Wrong methods were not routes.
        assert_eq!(claim(&Method::POST, "/api/voice-gateways"), None);
        assert_eq!(
            claim(&Method::POST, "/api/directories/dir-1/voice-gateway"),
            None
        );
        assert_eq!(
            claim(&Method::PATCH, "/api/directories/dir-1/voice-gateway"),
            None
        );
        assert_eq!(
            raw_id("/api/v1/directories/My%20Dir/voice-gateway"),
            Some("My%20Dir")
        );
    }
}
