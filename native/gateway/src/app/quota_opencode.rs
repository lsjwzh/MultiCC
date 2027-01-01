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
/// Where the Go plan's caps live in the limit store, as the routing pool looks
/// them up: `opencode:opencode-native:opencode-go`.
const GO_LINE_ID: &str = "opencode-native:opencode-go";
/// How long a stored reading counts as current for routing: the bar cache is
/// refreshed by the browser on its own schedule, and a session routing across
/// lanes must not be told a morning reading is now.
const ROUTING_FRESH_FOR_MS: f64 = 10.0 * 60_000.0;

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

/// The Go plan's caps in the `summary.windows` shape the routing reader takes.
fn limit_windows(usage: &Value) -> Vec<Value> {
    let mut rows = Vec::new();
    for (key, window, label) in [
        ("rolling", "5h", "5h"),
        ("weekly", "1wk", "周"),
        ("monthly", "1m", "月"),
    ] {
        let row = &usage[key];
        let Some(percent) = row
            .get("usagePercent")
            .and_then(Value::as_f64)
            .filter(|value| value.is_finite())
        else {
            continue;
        };
        rows.push(json!({
            "window": window,
            "label": label,
            "usedPercent": percent.clamp(0.0, 100.0),
            "resetMs": row.get("resetsAt").and_then(Value::as_f64),
        }));
    }
    rows
}

fn routing_reading_fresh(root: &Path, now: f64) -> bool {
    let db = root.join("provider-limit-cache.db");
    if !db.try_exists().unwrap_or(false) {
        return false;
    }
    multicc_core::provider_limit_store::Store::open_existing(&db)
        .ok()
        .and_then(|store| store.get("opencode", GO_LINE_ID).ok().flatten())
        .and_then(|entry| {
            let entry: Value = multicc_core::js::to_serde(&entry);
            entry.get("fetchedAt").and_then(Value::as_f64)
        })
        .is_some_and(|fetched| now - fetched <= ROUTING_FRESH_FOR_MS)
}

/// The DTO the limit store records: one snapshot of all three Go windows.
pub(super) fn limit_dto(result: &Value, now: i64) -> Option<Value> {
    if result["status"] != "ok" {
        return None;
    }
    let windows = limit_windows(&result["usage"]);
    if windows.is_empty() {
        return None;
    }
    let fetched_at = result["fetchedAt"]
        .as_i64()
        .filter(|at| *at > 0)
        .unwrap_or(now);
    Some(json!({
        "kind": "window",
        "provider": "opencode-go",
        "status": "allowed",
        "fetchedAt": fetched_at,
        "windows": windows,
    }))
}

/// Put the Go plan's caps into the limit store where smart routing looks for
/// them, and bring line health in step with the reading.
pub(super) async fn record_usage(app: &Arc<App>, result: &Value) {
    let now = super::super::now_ms();
    let Some(dto) = limit_dto(result, now) else {
        return;
    };
    let recorded = super::super::provider_balance::facts(
        app,
        json!({
            "op": "record",
            "appType": "opencode",
            "id": GO_LINE_ID,
            "now": now,
            "result": { "ok": true, "dto": dto },
        }),
    )
    .await;
    let Ok(recorded) = recorded else {
        return;
    };
    let entry = recorded["entry"].clone();
    if !entry.is_object() {
        return;
    }
    let root = app.data_root.clone();
    let _ = tokio::task::spawn_blocking(move || {
        multicc_core::route_health::sync_limit_entry(
            Some(&root),
            "opencode",
            GO_LINE_ID,
            &entry,
            now as f64,
        );
    })
    .await;
}

/// A routing decision only reads the store. Keep the Go plan's reading current
/// behind it when it is missing or old, one request at a time (and at most one
/// try a minute, so an unreachable vendor is not hammered).
pub(super) async fn ensure_for_routing(app: &Arc<App>) {
    static LAST_TRY_MS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(i64::MIN);
    let now = super::super::now_ms();
    if routing_reading_fresh(&app.data_root, now as f64) {
        return;
    }
    let last = LAST_TRY_MS.load(std::sync::atomic::Ordering::Relaxed);
    if now - last < 60_000
        || LAST_TRY_MS
            .compare_exchange(
                last,
                now,
                std::sync::atomic::Ordering::Relaxed,
                std::sync::atomic::Ordering::Relaxed,
            )
            .is_err()
    {
        return;
    }
    let app = app.clone();
    tokio::spawn(async move {
        let result = query(&app).await;
        record_usage(&app, &result).await;
    });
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The usage answer lands in the limit store under the line id the pool
    /// reads, and reads back there as a plan's windows.
    #[test]
    fn go_usage_is_written_where_routing_reads_it() {
        let dir = std::env::temp_dir().join(format!(
            "multicc-oc-quota-{}",
            multicc_core::random_id::random_uuid_v4().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("provider-limit-cache.db");
        let now = 1_800_000_000_000_i64;
        let usage = json!({
            "status": "ok", "fetchedAt": now,
            "usage": {
                "rolling": { "status": "rate-limited", "usagePercent": 100, "resetInSec": 1800, "resetsAt": now + 1_800_000 },
                "weekly": { "status": "ok", "usagePercent": 40, "resetInSec": 600000, "resetsAt": now + 604_800_000 },
                "monthly": { "status": "ok", "usagePercent": 24, "resetsAt": null }
            }
        });
        let dto = limit_dto(&usage, now).expect("a reading");
        assert_eq!(dto["windows"].as_array().map(Vec::len), Some(3));
        assert!(limit_dto(&json!({ "status": "unavailable", "usage": {} }), now).is_none());
        assert!(limit_dto(&json!({ "status": "ok", "usage": { "rolling": {} } }), now).is_none());

        let args_in = json!({ "now": now, "dto": dto });
        let stage = multicc_core::limit_cache_recorder::request(
            "dtoPrepare",
            &multicc_core::js::from_serde(&args_in),
        );
        assert!(multicc_core::js::truthy(&stage), "stage: {stage:?}");
        let mut args = args_in;
        args["stage"] = multicc_core::js::to_serde(&stage);
        let mut store = multicc_core::provider_limit_store::Store::open(&db, None, now as f64)
            .map(|(s, _)| s)
            .unwrap();
        store
            .record_derived(
                "opencode",
                GO_LINE_ID,
                "dtoFinish",
                &multicc_core::js::from_serde(&args),
                now as f64,
            )
            .unwrap();
        let snap = multicc_core::js::to_serde(&store.snapshot().unwrap());
        let key = format!("opencode:{GO_LINE_ID}");
        let entry = snap["entries"][&key].clone();
        assert!(entry.is_object(), "entry {key} in {snap}");
        assert!(routing_reading_fresh(&dir, now as f64 + 60_000.0));
        assert!(!routing_reading_fresh(&dir, now as f64 + 11.0 * 60_000.0));

        let health = multicc_core::smart_routing::evaluate_quota_health(
            Some(&entry),
            now as f64,
            300_000.0,
            None,
            "opencode",
            true,
            0,
            None,
        );
        assert!(!health.usable, "5h at 100% is used up: {health:?}");
        assert_eq!(
            health.billing,
            multicc_core::smart_routing::Billing::Subscription
        );

        // A reading taken after the 5h window reset: the weekly cap is what is left.
        let later = now as f64 + 1_800_000.0 + 5_000.0;
        let mut fresh_entry = entry;
        fresh_entry["fetchedAt"] = json!(later);
        let health = multicc_core::smart_routing::evaluate_quota_health(
            Some(&fresh_entry),
            later,
            300_000.0,
            None,
            "opencode",
            true,
            0,
            None,
        );
        assert!(health.usable, "{health:?}");
        assert_eq!(health.effective_remaining_pct, Some(60.0));
        assert_eq!(
            health
                .windows
                .iter()
                .map(|w| w.label.as_str())
                .collect::<Vec<_>>(),
            ["周", "月"]
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
