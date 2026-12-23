//! 推给 gemini-web2api 的 `POST /admin/api/cookies/sync`。
//!
//! 直连配置里的地址，不走 HTTP(S)_PROXY：Web2API 在本机，走代理只会绕路或被拦。
//! 报错文本只含状态码和服务端的 error 字段，不含 token 和 cookie。

use crate::config::Config;
use crate::core::{build_sync_body, parse_env_file, SyncCookie};
use serde_json::Value;
use std::time::Duration;

pub const SYNC_PATH: &str = "/admin/api/cookies/sync";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncReply {
    pub action: String,
    pub id: Option<i64>,
    pub message: String,
}

/// 管理 token：面板里填过就用它，否则每次从 .env 读 ADMIN_TOKEN（Web2API 换了 token 不用重配）。
pub fn admin_token(cfg: &Config) -> Result<String, String> {
    let inline = cfg.admin_token.trim();
    if !inline.is_empty() {
        return Ok(inline.to_string());
    }
    let path = cfg.env_file.trim();
    if path.is_empty() {
        return Err("没有管理 token：在面板里填 token，或指定 Web2API 的 .env 路径".into());
    }
    let text = std::fs::read_to_string(path).map_err(|e| format!("读不了 {path}：{e}"))?;
    parse_env_file(&text)
        .remove("ADMIN_TOKEN")
        .filter(|t| !t.trim().is_empty())
        .ok_or_else(|| format!("{path} 里没有 ADMIN_TOKEN"))
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .try_proxy_from_env(false)
        .timeout_connect(Duration::from_secs(5))
        .timeout(Duration::from_secs(15))
        .build()
}

fn error_text(status: u16, body: &str) -> String {
    let detail = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| {
            v.get("error")
                .or_else(|| v.get("message"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default();
    format!("HTTP {status} {detail}").trim().to_string()
}

pub fn push(cfg: &Config, cookies: &[SyncCookie]) -> Result<SyncReply, String> {
    let token = admin_token(cfg)?;
    let url = format!("{}{SYNC_PATH}", cfg.normalized_server());
    let body = build_sync_body(&cfg.label, cfg.authuser, cookies);
    let response = agent()
        .post(&url)
        .set("authorization", &format!("Bearer {token}"))
        .set("content-type", "application/json")
        .send_string(&body.to_string());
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
    let json: Option<Value> = serde_json::from_str(&text).ok();
    let ok = status == 200
        && json
            .as_ref()
            .map(|v| v.get("success").and_then(Value::as_bool) != Some(false))
            .unwrap_or(false);
    if !ok {
        return Err(error_text(status, &text));
    }
    let json = json.unwrap_or(Value::Null);
    Ok(SyncReply {
        action: json.get("action").and_then(Value::as_str).unwrap_or("").to_string(),
        id: json.get("id").and_then(Value::as_i64),
        message: json.get("message").and_then(Value::as_str).unwrap_or("").to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_text_uses_server_field_only() {
        assert_eq!(error_text(401, r#"{"success":false,"error":"token 不对"}"#), "HTTP 401 token 不对");
        assert_eq!(error_text(502, "<html>bad gateway</html>"), "HTTP 502");
    }

    #[test]
    fn admin_token_prefers_inline_then_env_file() {
        let dir = std::env::temp_dir().join(format!("gsk-sync-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let env = dir.join(".env");
        std::fs::write(&env, "API_KEY=x\nADMIN_TOKEN=\"from-file\"\n").unwrap();
        let mut cfg = Config::default_for(&dir);
        cfg.env_file = env.to_string_lossy().to_string();
        assert_eq!(admin_token(&cfg).unwrap(), "from-file");
        cfg.admin_token = "inline".into();
        assert_eq!(admin_token(&cfg).unwrap(), "inline");
        cfg.admin_token.clear();
        std::fs::write(&env, "API_KEY=x\n").unwrap();
        assert!(admin_token(&cfg).unwrap_err().contains("没有 ADMIN_TOKEN"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
