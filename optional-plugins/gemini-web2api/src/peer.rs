//! 经 MultiCC 网关做运行时 peer 检查：keeper（gemini-session-keeper）与浏览器隔离（chrome-proxy-launcher）。
//!
//! 插件间没有声明式依赖（网关 requires 白名单里没有插件依赖字段），所以依赖在运行时验证：
//! 查插件列表 + 调用对方的 run 命令。peer 不在/没就绪时这里返回摘要值，由监督循环决定降级与告警，
//! 本插件自身不因此崩溃。所有请求直连网关本机地址，不走代理环境变量。
//! 网关 run 的回包有两种形状（常驻转发时是 data 对象本身，一次性插件是其 stdout JSON），统一 unwrap。

use crate::client::{self, container_proxy_url, redact_url};
use crate::config::Config;
use crate::proxy;
use serde_json::{json, Value};
use std::time::Duration;

fn agent(timeout_secs: u64) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .try_proxy_from_env(false)
        .timeout_connect(Duration::from_secs(5))
        .timeout(Duration::from_secs(timeout_secs))
        .build()
}

fn error_field(body: &Value) -> String {
    body.get("error")
        .or_else(|| body.get("message"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_default()
}

fn request_json(cfg: &Config, method: &str, path: &str, payload: Option<&Value>, timeout_secs: u64) -> Result<Value, String> {
    let url = format!("{}{path}", cfg.effective_base_url());
    let call = agent(timeout_secs).request(method, &url);
    let response = match payload {
        Some(value) => call.set("content-type", "application/json").send_string(&value.to_string()),
        None => call.call(),
    };
    let (status, text) = match response {
        Ok(resp) => (resp.status(), resp.into_string().unwrap_or_default()),
        Err(ureq::Error::Status(code, resp)) => (code, resp.into_string().unwrap_or_default()),
        Err(ureq::Error::Transport(t)) => {
            let msg = t.to_string();
            return Err(if msg.contains("Connection refused") {
                "连不上 MultiCC 网关".to_string()
            } else {
                msg
            });
        }
    };
    let body: Value = serde_json::from_str(&text).unwrap_or_else(|_| json!({}));
    if !(200..300).contains(&status) {
        return Err(format!("HTTP {status} {}", error_field(&body)).trim().to_string());
    }
    Ok(body)
}

fn unwrap_run(body: Value) -> Value {
    if let Some(data) = body.get("data").filter(|_| body.get("ok").is_some()) {
        return data.clone();
    }
    body
}

fn plugin_run(cfg: &Config, plugin_id: &str, command: &str, input: &Value) -> Result<Value, String> {
    let body = request_json(
        cfg,
        "POST",
        &format!("/api/plugins/{plugin_id}/run"),
        Some(&json!({ "command": command, "input": input })),
        12,
    )?;
    Ok(unwrap_run(body))
}

/// 插件列表里两个 peer 是否安装（GET /api/plugins 无 token 要求，本机环回直通）。
pub fn plugins_present(cfg: &Config) -> Value {
    match request_json(cfg, "GET", "/api/plugins", None, 6) {
        Ok(body) => {
            let list = body.get("plugins").and_then(Value::as_array).cloned().unwrap_or_default();
            let has = |id: &str| list.iter().any(|p| p.get("id").and_then(Value::as_str) == Some(id));
            json!({
                "ok": true,
                "keeperInstalled": has(&cfg.keeper_plugin_id),
                "isolationInstalled": has(&cfg.isolation_plugin_id),
                "count": list.len(),
            })
        }
        Err(e) => json!({ "ok": false, "error": e }),
    }
}

/// keeper 的 status 命令摘要：是否常驻、是否已登录、最近同步时间。失败返回 {ok:false} 摘要。
pub fn keeper_status(cfg: &Config) -> Value {
    match plugin_run(cfg, &cfg.keeper_plugin_id, "status", &json!({})) {
        Ok(data) => {
            let status = data.get("status").cloned().unwrap_or(Value::Null);
            let last_push = status.get("last_push").cloned().unwrap_or(Value::Null);
            json!({
                "ok": true,
                "resident": data.get("resident").and_then(Value::as_bool).unwrap_or(false),
                "running": status.get("running").and_then(Value::as_bool).unwrap_or(false),
                "loggedIn": status.get("logged_in").and_then(Value::as_bool).unwrap_or(false),
                "paused": status.get("paused").and_then(Value::as_bool).unwrap_or(false),
                "cookieCount": status.get("cookie_count").and_then(Value::as_i64),
                "lastPushAt": last_push.get("at").and_then(Value::as_str).unwrap_or(""),
                "lastPushAction": last_push.get("action").and_then(Value::as_str).unwrap_or(""),
                "lastError": status.get("last_error").and_then(Value::as_str).unwrap_or(""),
                "server": status.get("server").and_then(Value::as_str).unwrap_or(""),
                "updatedAt": status.get("updated_at").and_then(Value::as_str).unwrap_or(""),
                "alerts": data.get("alerts").and_then(Value::as_array).map(|a| a.len()).unwrap_or(0),
            })
        }
        Err(e) => json!({ "ok": false, "error": e }),
    }
}

/// 隔离插件的身份列表里找指定身份（只读摘要）。
pub fn isolation_profile(cfg: &Config, identity: &str) -> Value {
    match plugin_run(cfg, &cfg.isolation_plugin_id, "list", &json!({})) {
        Ok(data) => {
            let profiles = data.get("profiles").and_then(Value::as_array).cloned().unwrap_or_default();
            for profile in &profiles {
                if profile.get("id").and_then(Value::as_str) == Some(identity) {
                    return json!({
                        "ok": true,
                        "found": true,
                        "id": identity,
                        "name": profile.get("name").and_then(Value::as_str).unwrap_or(""),
                        "running": profile.get("running").and_then(Value::as_bool).unwrap_or(false),
                        "egressType": profile.get("egressType").and_then(Value::as_str).unwrap_or(""),
                        "egressText": profile.get("egressText").and_then(Value::as_str).unwrap_or(""),
                    });
                }
            }
            json!({ "ok": true, "found": false, "id": identity, "total": profiles.len() })
        }
        Err(e) => json!({ "ok": false, "error": e }),
    }
}

/// 给指定隔离身份分配出口（egress 命令，未启动浏览器时也会拉起 relay/core），
/// 返回宿主机代理 URL 与容器内应使用的写法（127.0.0.1 → host.docker.internal）。
pub fn isolation_egress(cfg: &Config, identity: &str) -> Result<Value, String> {
    let data = plugin_run(cfg, &cfg.isolation_plugin_id, "egress", &json!({ "id": identity }))?;
    let proxy_url = data
        .get("proxyUrl")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if proxy_url.is_empty() {
        return Err("egress 没有返回 proxyUrl".to_string());
    }
    Ok(json!({
        "proxyUrl": redact_url(&proxy_url),
        "containerProxyUrl": container_proxy_url(&proxy_url),
        "corePort": data.get("corePort").and_then(Value::as_i64),
        "kind": data.get("kind").and_then(Value::as_str).unwrap_or(""),
        "name": data.get("name").and_then(Value::as_str).unwrap_or(""),
        "node": data.get("node").and_then(Value::as_str).unwrap_or(""),
        "egressText": data.get("egressText").and_then(Value::as_str).unwrap_or(""),
    }))
}

/// 网关服务路由列表（GET /api/service-routes）。环回直通，无需 token。
pub fn service_routes(cfg: &Config) -> Result<Vec<Value>, String> {
    let body = request_json(cfg, "GET", "/api/service-routes", None, 6)?;
    Ok(body.get("routes").and_then(Value::as_array).cloned().unwrap_or_default())
}

fn route_summary(routes: &[Value], cfg: &Config) -> Value {
    let target = cfg.route_target();
    for route in routes {
        if route.get("name").and_then(Value::as_str) == Some(cfg.forward_route.as_str()) {
            let actual = route.get("target").and_then(Value::as_str).unwrap_or("");
            let matches = actual.trim_end_matches('/') == target.trim_end_matches('/')
                && route.get("enabled").and_then(Value::as_bool) != Some(false)
                && route.get("access").and_then(Value::as_str) == Some("private");
            return json!({
                "ok": true,
                "registered": true,
                "matches": matches,
                "name": cfg.forward_route,
                "target": actual,
                "expectedTarget": target,
                "access": route.get("access").and_then(Value::as_str).unwrap_or(""),
                "enabled": route.get("enabled").and_then(Value::as_bool).unwrap_or(false),
            });
        }
    }
    json!({
        "ok": true,
        "registered": false,
        "matches": false,
        "name": cfg.forward_route,
        "target": "",
        "expectedTarget": target,
    })
}

/// 确保网关服务路由存在且指向插件转发端口（幂等静默版，给监督循环每轮调用）。
/// 插件以本机进程身份直连网关环回地址即可写入（不带 Origin），无需任何 token。
pub fn ensure_route(cfg: &Config) -> Value {
    match service_routes(cfg) {
        Ok(routes) => {
            let summary = route_summary(&routes, cfg);
            if summary.get("matches").and_then(Value::as_bool) == Some(true) {
                return summary;
            }
            let payload = json!({
                "target": cfg.route_target(),
                "access": "private",
                "enabled": true,
            });
            match request_json(cfg, "PUT", &format!("/api/service-routes/{}", cfg.forward_route), Some(&payload), 8) {
                Ok(_) => {
                    let mut out = route_summary(&service_routes(cfg).unwrap_or_default(), cfg);
                    out["action"] = json!("registered");
                    out
                }
                Err(e) => json!({ "ok": false, "error": e, "name": cfg.forward_route, "expectedTarget": cfg.route_target() }),
            }
        }
        Err(e) => json!({ "ok": false, "error": e, "name": cfg.forward_route, "expectedTarget": cfg.route_target() }),
    }
}

/// 只读核对当前路由状态（不写）。
pub fn route_status(cfg: &Config) -> Value {
    match service_routes(cfg) {
        Ok(routes) => route_summary(&routes, cfg),
        Err(e) => json!({ "ok": false, "error": e, "name": cfg.forward_route, "expectedTarget": cfg.route_target() }),
    }
}

/// 注销本插件的服务路由（DELETE 幂等）。
pub fn remove_route(cfg: &Config) -> Value {
    match request_json(cfg, "DELETE", &format!("/api/service-routes/{}", cfg.forward_route), None, 8) {
        Ok(_) => json!({ "ok": true, "removed": true, "name": cfg.forward_route }),
        Err(e) => json!({ "ok": false, "error": e, "name": cfg.forward_route }),
    }
}

/// 转发通道体检摘要：监听探针 + 经转发端口的端到端 models 探活。
/// route 为网关服务路由核对结果（route_status 或 ensure_route 的返回）。
pub fn forward_health(cfg: &Config, route: &Value) -> Value {
    let listening = if cfg.forward_enabled { proxy::listening(cfg.forward_port) } else { false };
    let end_to_end = if cfg.forward_enabled && listening {
        client::models_health_at(cfg, &cfg.forward_url())
    } else {
        json!({ "ok": false, "error": if cfg.forward_enabled { "转发端口没有监听" } else { "转发未启用" } })
    };
    json!({
        "enabled": cfg.forward_enabled,
        "port": cfg.forward_port,
        "listening": listening,
        "directUrl": cfg.forward_url(),
        "gatewayUrl": cfg.route_url(),
        "upstream": cfg.service_base_url(),
        "endToEnd": end_to_end,
        "route": route,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unwrap_handles_both_envelopes() {
        assert_eq!(unwrap_run(json!({ "ok": true, "data": { "a": 1 } })), json!({ "a": 1 }));
        assert_eq!(unwrap_run(json!({ "profiles": [] })), json!({ "profiles": [] }));
    }
}
