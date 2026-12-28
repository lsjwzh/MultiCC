//! 直连本机 gemini-web2api 的管理/探活接口。
//!
//! 只连配置里的本机地址，不走 HTTP(S)_PROXY。token 每次从 envFile 读、用后即弃，
//! 日志与状态文件绝不写 token / cookie 值 / 带凭据的代理 URL（代理 URL 一律先脱敏再外露）。

use crate::config::Config;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::{Duration, Instant};

pub mod quota;

pub fn parse_env_file(text: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some(eq_idx) = line.find('=') else {
            continue;
        };
        if eq_idx == 0 {
            continue;
        }
        let key = line[..eq_idx].trim();
        let mut val = line[eq_idx + 1..].trim();
        if val.len() >= 2
            && ((val.starts_with('"') && val.ends_with('"'))
                || (val.starts_with('\'') && val.ends_with('\'')))
        {
            val = &val[1..val.len() - 1];
        }
        out.insert(key.to_string(), val.to_string());
    }
    out
}

fn env_values(cfg: &Config) -> HashMap<String, String> {
    std::fs::read_to_string(&cfg.env_file)
        .map(|text| parse_env_file(&text))
        .unwrap_or_default()
}

fn admin_token(cfg: &Config) -> Result<String, String> {
    env_values(cfg)
        .remove("ADMIN_TOKEN")
        .filter(|t| !t.trim().is_empty())
        .ok_or_else(|| format!("{} 里没有 ADMIN_TOKEN", cfg.env_file))
}

fn api_key(cfg: &Config) -> Result<String, String> {
    env_values(cfg)
        .remove("API_KEY")
        .filter(|t| !t.trim().is_empty())
        .ok_or_else(|| format!("{} 里没有 API_KEY", cfg.env_file))
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .try_proxy_from_env(false)
        .redirects(0)
        .timeout_connect(Duration::from_secs(5))
        .timeout(Duration::from_secs(15))
        .build()
}

fn error_field(text: &str) -> String {
    serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|v| {
            v.get("error")
                .or_else(|| v.get("message"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default()
}

/// 返回 (状态码, JSON（解析不了时为空对象）, 原文)。连接层失败返回 Err（只含描述，不含凭据）。
fn request(
    method: &str,
    url: &str,
    token: Option<&str>,
    body: Option<&Value>,
) -> Result<(u16, Value, String), String> {
    let mut call = agent().request(method, url);
    if let Some(token) = token {
        call = call.set("authorization", &format!("Bearer {token}"));
    }
    let response = match body {
        Some(value) => call.set("content-type", "application/json").send_string(&value.to_string()),
        None => call.call(),
    };
    let (status, text) = match response {
        Ok(resp) => (resp.status(), resp.into_string().unwrap_or_default()),
        Err(ureq::Error::Status(code, resp)) => (code, resp.into_string().unwrap_or_default()),
        Err(ureq::Error::Transport(t)) => {
            let msg = t.to_string();
            return Err(if msg.contains("Connection refused") {
                "连不上（Web2API 没在跑？）".to_string()
            } else {
                msg
            });
        }
    };
    let json: Value = serde_json::from_str(&text).unwrap_or_else(|_| json!({}));
    Ok((status, json, text))
}

fn url(cfg: &Config, path: &str) -> String {
    format!("{}{path}", cfg.service_base_url())
}

/// 探活：GET /v1/models（带 API_KEY）。结果是摘要值，失败也返回 Value 方便状态页直接展示。
pub fn models_health(cfg: &Config) -> Value {
    models_health_at(cfg, &cfg.service_base_url())
}

/// 同上，但打到指定的 base（插件转发端口的端到端体检用）。
pub fn models_health_at(cfg: &Config, base: &str) -> Value {
    let base = base.trim_end_matches('/');
    let started = Instant::now();
    let latency = || started.elapsed().as_millis() as u64;
    let key = match api_key(cfg) {
        Ok(key) => key,
        Err(e) => return json!({ "ok": false, "latencyMs": latency(), "error": e }),
    };
    match request("GET", &format!("{base}/v1/models"), Some(&key), None) {
        Ok((200, body, _)) => {
            let count = body
                .get("data")
                .and_then(Value::as_array)
                .map(|a| a.len())
                .unwrap_or(0);
            json!({ "ok": true, "count": count, "latencyMs": latency() })
        }
        Ok((code, _, text)) => json!({
            "ok": false,
            "latencyMs": latency(),
            "error": format!("HTTP {code} {}", error_field(&text)).trim().to_string(),
        }),
        Err(e) => json!({ "ok": false, "latencyMs": latency(), "error": e }),
    }
}

/// keeper 账号记录（按 label 认）。只回摘要字段，不回 cookie。
pub fn keeper_account(cfg: &Config) -> Result<Value, String> {
    let token = admin_token(cfg)?;
    let (code, body, text) = request("GET", &url(cfg, "/admin/api/cookies"), Some(&token), None)?;
    if code != 200 {
        return Err(format!("HTTP {code} {}", error_field(&text)).trim().to_string());
    }
    let items = body.get("items").and_then(Value::as_array).cloned().unwrap_or_default();
    for item in &items {
        if item.get("label").and_then(Value::as_str).unwrap_or("") == cfg.keeper_label {
            return Ok(json!({
                "found": true,
                "id": item.get("id").and_then(Value::as_i64),
                "label": item.get("label").and_then(Value::as_str).unwrap_or(""),
                "note": item.get("note").and_then(Value::as_str).unwrap_or(""),
                "authuser": item.get("authuser").and_then(Value::as_u64).unwrap_or(0),
                "health": item.get("health").and_then(Value::as_str).unwrap_or(""),
                "status": item.get("status").and_then(Value::as_str).unwrap_or(""),
                "proxyId": item.get("proxy_id").and_then(Value::as_i64).unwrap_or(0),
                "proxyName": item.get("proxy_name").and_then(Value::as_str).unwrap_or(""),
                "failCount": item.get("fail_count").and_then(Value::as_i64).unwrap_or(0),
                "lastOkAt": item.get("last_ok_at").and_then(Value::as_i64).unwrap_or(0),
                "lastUsedAt": item.get("last_used_at").and_then(Value::as_i64).unwrap_or(0),
                "lastError": item.get("last_error").and_then(Value::as_str).unwrap_or(""),
                "cookieCount": item.get("cookie_count").and_then(Value::as_i64).unwrap_or(0),
            }));
        }
    }
    Ok(json!({ "found": false, "label": cfg.keeper_label }))
}

/// 运行期设置摘要（只挑与会话、超时、重试和严格绑定相关的非密钥项）。
pub fn runtime_config(cfg: &Config) -> Result<Value, String> {
    let token = admin_token(cfg)?;
    let (code, body, text) = request("GET", &url(cfg, "/admin/api/config"), Some(&token), None)?;
    if code != 200 {
        return Err(format!("HTTP {code} {}", error_field(&text)).trim().to_string());
    }
    let config = body.get("config").cloned().unwrap_or(Value::Null);
    let pick = |key: &str| config.get(key).cloned().unwrap_or(Value::Null);
    Ok(json!({
        "multiTurn": config.get("multi_turn").and_then(Value::as_bool),
        "requestTimeoutSec": pick("request_timeout_sec"),
        "retryAttempts": pick("retry_attempts"),
        "retryOnTimeout": pick("retry_on_timeout"),
        "retryDelaySec": pick("retry_delay_sec"),
        "streamKeepaliveSec": pick("stream_keepalive_sec"),
        "streamIdleTimeoutSec": pick("stream_idle_timeout_sec"),
        "strictModel": pick("strict_model"),
        "strictProxyBinding": pick("strict_proxy_binding"),
        "fallbackDirect": pick("fallback_direct"),
    }))
}

/// 代理池（URL 脱敏后）。内部绑定判断需要条目 id/name，裸 URL 不外露。
pub fn proxies(cfg: &Config) -> Result<Vec<Value>, String> {
    let token = admin_token(cfg)?;
    let (code, body, text) = request("GET", &url(cfg, "/admin/api/proxies"), Some(&token), None)?;
    if code != 200 {
        return Err(format!("HTTP {code} {}", error_field(&text)).trim().to_string());
    }
    let items = body.get("items").and_then(Value::as_array).cloned().unwrap_or_default();
    Ok(items
        .iter()
        .map(|item| {
            json!({
                "id": item.get("id").and_then(Value::as_i64).unwrap_or(0),
                "name": item.get("name").and_then(Value::as_str).unwrap_or(""),
                "enabled": item.get("enabled").and_then(Value::as_bool).unwrap_or(true),
                "url": redact_url(item.get("url").and_then(Value::as_str).unwrap_or("")),
                "failCount": item.get("fail_count").and_then(Value::as_i64).unwrap_or(0),
            })
        })
        .collect())
}

/// 内部绑定对账专用：按名称查找代理条目的原始 URL 与状态（裸 URL 不外露到 status/日志）。
pub fn find_proxy_raw(cfg: &Config, target_name: &str) -> Result<Option<(i64, String, bool, i64)>, String> {
    let token = admin_token(cfg)?;
    let (code, body, text) = request("GET", &url(cfg, "/admin/api/proxies"), Some(&token), None)?;
    if code != 200 {
        return Err(format!("HTTP {code} {}", error_field(&text)).trim().to_string());
    }
    let items = body.get("items").and_then(Value::as_array).cloned().unwrap_or_default();
    for item in &items {
        if item.get("name").and_then(Value::as_str) == Some(target_name) {
            let id = item.get("id").and_then(Value::as_i64).unwrap_or(0);
            let raw_url = item.get("url").and_then(Value::as_str).unwrap_or("").to_string();
            let enabled = item.get("enabled").and_then(Value::as_bool).unwrap_or(true);
            let fail_count = item.get("fail_count").and_then(Value::as_i64).unwrap_or(0);
            return Ok(Some((id, raw_url, enabled, fail_count)));
        }
    }
    Ok(None)
}

pub fn create_proxy(cfg: &Config, name: &str, proxy_url: &str) -> Result<i64, String> {
    let token = admin_token(cfg)?;
    let body = json!({ "name": name, "url": proxy_url, "weight": 1 });
    let (code, resp, text) = request("POST", &url(cfg, "/admin/api/proxies"), Some(&token), Some(&body))?;
    if code != 200 && code != 201 {
        return Err(format!("HTTP {code} {}", error_field(&text)).trim().to_string());
    }
    resp.get("id")
        .and_then(Value::as_i64)
        .or_else(|| resp.get("item").and_then(|i| i.get("id")).and_then(Value::as_i64))
        .ok_or_else(|| "创建代理成功但没返回 id".to_string())
}

pub fn delete_proxy(cfg: &Config, id: i64) -> Result<(), String> {
    let token = admin_token(cfg)?;
    let path = format!("/admin/api/proxies/{id}");
    let (code, _, text) = request("DELETE", &url(cfg, &path), Some(&token), None)?;
    if code == 200 || code == 204 || code == 404 {
        return Ok(());
    }
    Err(format!("HTTP {code} {}", error_field(&text)).trim().to_string())
}

/// PATCH 账号的绑定出口（保留 label/note/authuser，只改 proxy_id）。
pub fn bind_account(
    cfg: &Config,
    account: &Value,
    proxy_id: i64,
) -> Result<(), String> {
    let token = admin_token(cfg)?;
    let Some(id) = account.get("id").and_then(Value::as_i64) else {
        return Err("账号记录没有 id".to_string());
    };
    let body = json!({
        "label": account.get("label").and_then(Value::as_str).unwrap_or(""),
        "note": account.get("note").and_then(Value::as_str).unwrap_or(""),
        "authuser": account.get("authuser").and_then(Value::as_u64).unwrap_or(0),
        "proxy_id": proxy_id,
    });
    let path = format!("/admin/api/cookies/{id}");
    let (code, _, text) = request("PATCH", &url(cfg, &path), Some(&token), Some(&body))?;
    if code == 200 {
        return Ok(());
    }
    Err(format!("HTTP {code} {}", error_field(&text)).trim().to_string())
}

/// 给状态页/日志看的 URL：抹掉 userinfo 凭据部分。
pub fn redact_url(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let mut out = raw.to_string();
    if let Some(scheme_end) = raw.find("://") {
        let after = &raw[scheme_end + 3..];
        if let Some(at) = after.find('@') {
            out = format!("{}***@{}", &raw[..scheme_end + 3], &after[at + 1..]);
        }
    }
    out.chars().take(160).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_parse_and_redaction() {
        let parsed = parse_env_file("A=1\nB=\"two\"\n# comment\nEMPTY=\nC='three'\n");
        assert_eq!(parsed["A"], "1");
        assert_eq!(parsed["B"], "two");
        assert_eq!(parsed["C"], "three");
        assert_eq!(redact_url("http://user:pass@1.2.3.4:8080"), "http://***@1.2.3.4:8080");
        assert_eq!(redact_url("http://127.0.0.1:56499"), "http://127.0.0.1:56499");
    }
}
