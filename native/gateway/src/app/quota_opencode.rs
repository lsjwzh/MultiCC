//! Local OpenCode Zen/Go credentials and quota API. Managed browser usage
//! still belongs to the login and browser owner.
use std::{collections::HashSet, path::Path, sync::Arc, time::Duration};

use multicc_core::{
    cli_catalog_host, js::serde::js_to_number, provider_store, public_safety::sanitize_public_text,
    quota_routes::fixed,
};
use serde_json::{json, Value};
use url::Url;

use super::super::{provider_balance_adapters as adapters, App};

const DEFAULT_USAGE_URL: &str = "https://opencode.ai/zen/go/v1/usage";

struct Credential {
    api_key: String,
    endpoint: Option<Url>,
    source: String,
}

fn name_matches(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.contains("zen") || name.contains("opencode")
}

fn usage_url(base: &str, explicit: bool) -> Option<Url> {
    let mut url = Url::parse(base.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    let path = url.path().trim_end_matches('/');
    if !(explicit
        || (url.scheme() == "https"
            && url.host_str() == Some("opencode.ai")
            && url.port().is_none()
            && (path == "/zen" || path.starts_with("/zen/"))))
    {
        return None;
    }
    let path = format!("{path}/usage");
    url.set_path(&path);
    Some(url)
}

fn discover(home: &Path) -> Vec<Credential> {
    let mut output = Vec::new();
    let mut seen = HashSet::new();
    let mut add = |key: Option<&str>, endpoint, source| {
        let Some(key) = key.map(str::trim).filter(|key| !key.is_empty()) else {
            return false;
        };
        if seen.insert(key.to_owned()) {
            output.push(Credential {
                api_key: key.into(),
                endpoint,
                source,
            });
        }
        true
    };
    let key = std::env::var("OPENCODE_ZEN_API_KEY").ok();
    let base = std::env::var("OPENCODE_ZEN_BASE_URL")
        .ok()
        .and_then(|base| usage_url(&base, true));
    add(key.as_deref(), base, "env".into());
    for file in [
        Some(home.join(".local/share/opencode/auth.json")),
        Some(home.join(".cache/opencode/auth.json")),
        std::env::var_os("OPENCODE_AUTH_FILE").map(std::path::PathBuf::from),
    ]
    .into_iter()
    .flatten()
    {
        let Ok(Some(auth)) = provider_store::read(&file) else {
            continue;
        };
        let mut found = false;
        for (name, entry) in cli_catalog_host::entries(&auth) {
            if !name_matches(&name) {
                continue;
            }
            let key = if entry["type"] == "api" {
                entry["key"]
                    .as_str()
                    .or_else(|| entry["key"]["apiKey"].as_str())
                    .or_else(|| entry["key"]["key"].as_str())
            } else {
                entry["access"]
                    .as_str()
                    .or_else(|| entry["apiKey"].as_str())
            };
            found |= add(key, None, format!("auth.json:{name}"));
        }
        if found {
            break;
        }
    }
    for file in [
        std::env::var_os("OPENCODE_CONFIG_FILE").map(std::path::PathBuf::from),
        Some(home.join(".config/opencode/opencode.json")),
        Some(home.join(".config/opencode/opencode.jsonc")),
    ]
    .into_iter()
    .flatten()
    {
        let Some(providers) = cli_catalog_host::read_open_code_providers(&file) else {
            continue;
        };
        let mut found = false;
        for (name, entry) in cli_catalog_host::entries(&providers) {
            let options = &entry["options"];
            let base = options["baseURL"].as_str().unwrap_or("").trim();
            let endpoint = usage_url(base, false);
            if endpoint.is_none() && !(base.is_empty() && name_matches(&name)) {
                continue;
            }
            found |= add(
                options["apiKey"].as_str(),
                endpoint,
                format!("opencode.json:{name}"),
            );
        }
        if found {
            break;
        }
    }
    output
}

fn windows(body: &Value, now: i64) -> Option<Value> {
    let mut usage = json!({});
    let mut valid = false;
    for key in ["rolling", "weekly", "monthly"] {
        let row = &body["usage"][key];
        usage[key] = row
            .get("percent")
            .and_then(|value| {
                let percent = js_to_number(value);
                if !percent.is_finite() {
                    return None;
                }
                let reset = row["resetsAt"].as_str().and_then(|time| {
                    chrono::DateTime::parse_from_rfc3339(time)
                        .ok()
                        .map(|time| time.timestamp_millis())
                });
                let status = if row["status"] == "rate-limited" {
                    "rate-limited"
                } else {
                    "ok"
                };
                valid = true;
                Some(json!({"status":status,"usagePercent":percent,
                "resetInSec":reset.map(|time| ((time - now) as f64 / 1000.).round().max(0.)),
                "resetsAt":reset}))
            })
            .unwrap_or_default();
    }
    usage["useBalance"] = Value::Null;
    valid.then_some(usage)
}

async fn get(app: &App, credentials: Vec<Credential>) -> Value {
    if credentials.is_empty() {
        return fixed(
            "no_auth",
            "未找到 OpenCode Zen/Go 凭据，请配置 API key 或通过控制台登录",
        );
    }
    let timeout_ms = std::env::var("OPENCODE_QUOTA_TIMEOUT_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|ms| *ms > 0)
        .unwrap_or(10_000);
    let official = Url::parse(DEFAULT_USAGE_URL).expect("static OpenCode endpoint");
    let now = super::super::now_ms();
    let mut rejected = true;
    for credential in credentials {
        for url in credential
            .endpoint
            .iter()
            .filter(|url| **url != official)
            .chain([&official])
        {
            let mut headers = adapters::bearer(&credential.api_key);
            headers.push(("Accept".into(), "application/json".into()));
            match adapters::read_json(app, url.as_str(), reqwest::Method::GET, headers, timeout_ms)
                .await
            {
                Ok(body) => {
                    if let Some(usage) = windows(&body, now) {
                        let source = credential
                            .source
                            .replace(credential.api_key.as_str(), "[REDACTED]");
                        let source = sanitize_public_text(Some(&source), "local");
                        let address = url
                            .as_str()
                            .replace(credential.api_key.as_str(), "[REDACTED]");
                        return json!({"status":"ok","source":format!("zen-api:{source}"),
                            "url":address,"fetchedAt":now,"usage":usage});
                    }
                    rejected = false;
                }
                Err(error) => rejected &= matches!(error.status, Some(401 | 403)),
            }
        }
    }
    if rejected {
        fixed("no_auth", "OpenCode Zen/Go API 拒绝了凭据，请更新 API key")
    } else {
        fixed("unavailable", "OpenCode Zen/Go API 未返回可用用量")
    }
}

pub(super) async fn query(app: &Arc<App>) -> Value {
    let app = Arc::clone(app);
    app.account_subscription
        .clone()
        .run_with("opencode-quota".into(), move || async move {
            let home = app.home_dir.clone();
            let Ok(credentials) = tokio::task::spawn_blocking(move || discover(&home)).await else {
                return fixed("unavailable", "OpenCode credential scan failed");
            };
            tokio::time::timeout(Duration::from_secs(30), get(&app, credentials))
                .await
                .unwrap_or_else(|_| fixed("unavailable", "OpenCode quota request timed out"))
        })
        .await
}
