//! /admin/api/quota 每次都实时查询 Google。只缓存筛选后的单账号余量，不写盘。
use super::{admin_token, request, url, Config};
use serde_json::{json, Value};
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Default)]
pub struct Cache(Mutex<Option<Cached>>);

struct Cached {
    key: (String, String, String),
    expires: Instant,
    result: Result<Value, String>,
}

impl Cache {
    pub fn get(&self, cfg: &Config) -> Result<Value, String> {
        let key = (
            cfg.service_base_url(),
            cfg.env_file.clone(),
            cfg.keeper_label.clone(),
        );
        let mut cache = self.0.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(hit) = cache
            .as_ref()
            .filter(|v| v.key == key && v.expires > Instant::now())
        {
            return hit.result.clone();
        }
        let result = fetch(cfg);
        let ttl = if result.is_ok() { 30 } else { 5 };
        *cache = Some(Cached {
            key,
            expires: Instant::now() + Duration::from_secs(ttl),
            result: result.clone(),
        });
        result
    }
}

pub fn fetch(cfg: &Config) -> Result<Value, String> {
    let host = cfg
        .host
        .strip_prefix('[')
        .and_then(|v| v.strip_suffix(']'))
        .unwrap_or(&cfg.host);
    if host != "localhost" && !host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback()) {
        return Err("Web2API 余量仅支持本机环回地址".into());
    }
    let token = admin_token(cfg).map_err(|_| "Web2API 缺少 ADMIN_TOKEN")?;
    let (code, body, _) = request("GET", &url(cfg, "/admin/api/quota"), Some(&token), None)
        .map_err(|_| "无法连接本机 Web2API 余量接口")?;
    if code != 200 {
        return Err(format!("Web2API 余量接口返回 HTTP {code}"));
    }
    let buckets = select_buckets(&body, &cfg.keeper_label)?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    Ok(json!({"buckets": buckets, "fetchedAt": now.as_millis() as u64}))
}

fn select_buckets(body: &Value, keeper: &str) -> Result<Vec<Value>, String> {
    let accounts = body["accounts"]
        .as_array()
        .ok_or("Web2API 余量响应格式异常")?;
    let account = match accounts.as_slice() {
        [] => return Err("Web2API 没有已启用的账号".into()),
        [only] => only,
        many => {
            let mut matches = many.iter().filter(|a| a["label"] == keeper);
            match (matches.next(), matches.next()) {
                (Some(a), None) => a,
                _ => return Err("请检查 Web2API 账号标签是否唯一匹配 Keeper".into()),
            }
        }
    };
    if account["error"].as_str().is_some_and(|v| !v.is_empty()) {
        return Err("Gemini 未返回账号余量，请检查登录状态和账号类型".into());
    }
    let buckets = account["buckets"]
        .as_array()
        .ok_or("Web2API 余量响应格式异常")?;
    let mut out = Vec::new();
    for window in ["5h", "weekly", "overage_credits"] {
        if let Some(bucket) = buckets
            .iter()
            .filter(|b| b["window"] == window)
            .find_map(clean_bucket)
        {
            out.push(bucket);
        }
    }
    if out.is_empty() {
        return Err("Gemini 未提供可用的余量窗口".into());
    }
    Ok(out)
}

fn clean_bucket(b: &Value) -> Option<Value> {
    let remaining = b["remaining"].as_f64().filter(|v| *v >= 0.0);
    if b["window"] == "overage_credits" {
        return Some(json!({"window": "overage_credits", "remaining": remaining?}));
    }
    let capacity = b["capacity"].as_f64().filter(|v| *v > 0.0);
    let ratio = b["used_ratio"].as_f64().filter(|v| (0.0..=1.0).contains(v));
    let used = b["used_percent"]
        .as_f64()
        .filter(|v| (0.0..=100.0).contains(v))
        .or_else(|| ratio.map(|v| v * 100.0))
        .or_else(|| {
            let (left, total) = (remaining?, capacity?);
            (left <= total).then(|| (1.0 - left / total) * 100.0)
        })?;
    let mut out = json!({"window": b["window"], "used_percent": used});
    for (key, value) in [
        ("remaining", remaining),
        ("capacity", capacity),
        ("used_ratio", ratio),
    ] {
        if let Some(n) = value {
            out[key] = json!(n);
        }
    }
    if let Some(reset) = b["resets_at"].as_i64().filter(|v| *v > 0) {
        out["resets_at"] = json!(reset);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    #[test]
    fn selects_keeper_and_only_returns_known_numeric_fields() {
        let body = json!({"accounts":[
            {"label":"other","buckets":[{"window":"5h","used_percent":99}]},
            {"id":42,"label":"keeper","buckets":[
                {"window":"overage_credits","remaining":0,"raw":["private"],"resets_at":12},
                {"window":"unknown","remaining":7},
                {"window":"weekly","used_ratio":0.277,"resets_at":1798802702,"note":"private"},
                {"window":"5h","used_percent":7,"capacity":12000,"remaining":11119,"raw":"private"}
            ]}
        ]});
        let out = select_buckets(&body, "keeper").unwrap();
        assert_eq!(
            out[0],
            json!({"window":"5h","used_percent":7.0,"capacity":12000.0,"remaining":11119.0})
        );
        assert_eq!(out[1]["window"], "weekly");
        assert!((out[1]["used_percent"].as_f64().unwrap() - 27.7).abs() < 1e-8);
        assert_eq!(out[1]["resets_at"], 1798802702);
        assert_eq!(out[2], json!({"window":"overage_credits","remaining":0.0}));
        assert_eq!(out.len(), 3);
        assert!(!json!(out).to_string().contains("private"));
        assert!(select_buckets(&body, "missing").is_err());
        let mut duplicate = body.clone();
        duplicate["accounts"][0]["label"] = json!("keeper");
        assert!(select_buckets(&duplicate, "keeper").is_err());
    }

    #[test]
    fn unique_fallback_does_not_invent_usage_or_leak_errors() {
        let mut body = json!({"accounts":[{"label":"single","buckets":[
            {"window":"5h","remaining":0,"capacity":100,"used_percent":null},
            {"window":"weekly","used_percent":"private","used_ratio":2},
            {"window":"overage_credits","remaining":null}
        ]}]});
        let out = select_buckets(&body, "missing").unwrap();
        assert_eq!(
            out,
            [json!({"window":"5h","used_percent":100.0,"capacity":100.0,"remaining":0.0})]
        );
        body["accounts"][0]["error"] = json!("private upstream diagnostic");
        assert!(!select_buckets(&body, "missing")
            .unwrap_err()
            .contains("private"));
        assert!(select_buckets(&json!({"accounts":[{"buckets":[]}]}), "missing").is_err());
        assert!(select_buckets(&json!({"accounts":[]}), "missing").is_err());
    }

    #[test]
    fn resident_command_caches_locally_and_never_follows_redirects() {
        use crate::{commands, supervisor};
        use std::sync::Arc;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let dir = std::env::temp_dir().join(format!("gwa-quota-{}-{port}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut cfg = Config::default_for(&dir);
        cfg.port = port.into();
        cfg.env_file = dir.join(".env").to_string_lossy().into_owned();
        std::fs::write(&cfg.env_file, "ADMIN_TOKEN=test-token").unwrap();
        let shared = Arc::new(supervisor::Shared::new(dir.clone(), cfg, None));
        let ctx = commands::Ctx {
            data_dir: dir.clone(),
            shared: Some(shared.clone()),
        };
        let server = std::thread::spawn(move || {
            for reply in ["200 OK", "302 Found\r\nLocation: /redirect"] {
                let (mut socket, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(&socket);
                let mut header = String::new();
                while reader.read_line(&mut header).unwrap() > 0 && !header.ends_with("\r\n\r\n") {}
                assert!(header.starts_with("GET /admin/api/quota HTTP/"));
                assert!(header
                    .to_lowercase()
                    .contains("authorization: bearer test-token\r\n"));
                let body = r#"{"accounts":[{"label":"private","buckets":[{"window":"5h","used_percent":0}]}]}"#;
                write!(
                    socket,
                    "HTTP/1.1 {reply}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        let run = || commands::run(&ctx, "quota", &json!({"host":"untrusted.example"}));
        let data = run().unwrap();
        assert!(data["fetchedAt"].as_u64().unwrap() > 1_000_000_000_000);
        assert_eq!(data["buckets"], json!([{"window":"5h","used_percent":0.0}]));
        assert_eq!(run().unwrap(), data);
        shared.config.lock().unwrap().keeper_label = "different".into();
        assert!(run().unwrap_err().contains("302"));
        server.join().unwrap();
        shared.config.lock().unwrap().host = "example.org".into();
        assert!(run().unwrap_err().contains("环回"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
