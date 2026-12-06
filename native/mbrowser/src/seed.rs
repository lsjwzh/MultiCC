use crate::cdp::CdpClient;
use crate::error::MbResult;
use crate::gateway;
use crate::main_chrome;
use crate::paths as P;
use serde_json::{json, Map, Value};

pub const CHUNK_SIZE: usize = 200;

pub fn to_cookie_param(cookie: &Value) -> Option<Value> {
    let obj = cookie.as_object()?;
    let name = obj.get("name")?.as_str()?;
    let domain = obj.get("domain")?.as_str()?;
    if domain.is_empty() {
        return None;
    }
    let value = obj.get("value").and_then(Value::as_str).unwrap_or("");
    let path = obj.get("path").and_then(Value::as_str).unwrap_or("/");
    let secure = obj.get("secure").and_then(Value::as_bool).unwrap_or(false);
    let http_only = obj
        .get("httpOnly")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let mut out = Map::new();
    out.insert("name".into(), json!(name));
    out.insert("value".into(), json!(value));
    out.insert("domain".into(), json!(domain));
    out.insert("path".into(), json!(path));
    out.insert("secure".into(), json!(secure));
    out.insert("httpOnly".into(), json!(http_only));

    let is_session = obj.get("session").and_then(Value::as_bool).unwrap_or(false);
    if !is_session {
        if let Some(exp) = obj.get("expires").and_then(Value::as_f64) {
            if exp > 0.0 {
                out.insert("expires".into(), json!(exp));
            }
        }
    }

    for key in [
        "sameSite",
        "priority",
        "sourceScheme",
        "sourcePort",
        "partitionKey",
    ] {
        if let Some(v) = obj.get(key) {
            if !v.is_null() {
                out.insert(key.into(), v.clone());
            }
        }
    }
    Some(Value::Object(out))
}

pub async fn export_main_cookies() -> MbResult<Vec<Value>> {
    main_chrome::ensure_main(None, true, main_chrome::LAUNCH_TIMEOUT_MS).await?;
    let env = P::env_map();
    let endpoint = gateway::main_endpoint(&env, None, None).await?;
    let client = CdpClient::connect(&endpoint, gateway::APPROVAL_TIMEOUT_MS).await?;
    let res = client
        .send(
            "Storage.getCookies",
            json!({}),
            None,
            gateway::APPROVAL_TIMEOUT_MS,
        )
        .await;
    client.close();
    let val = res?;
    let cookies = val
        .get("cookies")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    Ok(cookies)
}

pub async fn import_cookies(client: &CdpClient, raw_cookies: &[Value]) -> Value {
    let params: Vec<Value> = raw_cookies.iter().filter_map(to_cookie_param).collect();
    let total = params.len();
    let mut imported = 0usize;
    let mut failed = 0usize;

    for chunk in params.chunks(CHUNK_SIZE) {
        let res = client
            .send(
                "Storage.setCookies",
                json!({ "cookies": chunk }),
                None,
                30_000,
            )
            .await;
        if res.is_ok() {
            imported += chunk.len();
        } else {
            for single in chunk {
                let single_res = client
                    .send(
                        "Storage.setCookies",
                        json!({ "cookies": [single] }),
                        None,
                        10_000,
                    )
                    .await;
                if single_res.is_ok() {
                    imported += 1;
                } else {
                    failed += 1;
                }
            }
        }
    }

    json!({
        "imported": imported,
        "failed": failed,
        "total": total,
    })
}
