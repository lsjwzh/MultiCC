//! Local OpenCode Zen/Go credentials and quota API. Managed browser usage
//! still belongs to the login and browser owner.
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicI64, Ordering},
        Arc,
    },
    time::Duration,
};

use multicc_core::{
    builtin_sources, cli_catalog_host, provider_store, public_safety::sanitize_public_text,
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
    matches!(name, "opencode" | "opencode-go" | "opencodego")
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
    let key = std::env::var("OPENCODE_ZEN_API_KEY").ok();
    let base = std::env::var("OPENCODE_ZEN_BASE_URL").ok();
    configured_credentials(
        home,
        key.as_deref(),
        base.as_deref(),
        std::env::var_os("OPENCODE_AUTH_FILE").map(PathBuf::from),
        std::env::var_os("OPENCODE_CONFIG_FILE").map(PathBuf::from),
    )
}

fn configured_credentials(
    home: &Path,
    key: Option<&str>,
    base: Option<&str>,
    auth_file: Option<PathBuf>,
    config_file: Option<PathBuf>,
) -> Vec<Credential> {
    if let Some(key) = key.map(str::trim).filter(|key| !key.is_empty()) {
        // A custom endpoint and its key are a pair. Never retry that key
        // against the official API, even when the configured URL is invalid.
        let endpoint = match base.map(str::trim).filter(|s| !s.is_empty()) {
            Some(base) => match usage_url(base, true) {
                Some(url) => Some(url),
                None => return Vec::new(),
            },
            None => None,
        };
        return vec![Credential {
            api_key: key.into(),
            endpoint,
            source: "env".into(),
        }];
    }

    // Match the local Go line only. The relay resolves active SQLite credentials
    // before legacy auth.json. Managed accounts and Zen can be different users.
    if let Some(source) = builtin_sources::discover(home)
        .into_iter()
        .find(|source| source.id == "builtin-opencode-go")
    {
        return vec![Credential {
            api_key: source.key,
            endpoint: None,
            source: source.id,
        }];
    }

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
    for file in [
        Some(home.join(".local/share/opencode/auth.json")),
        Some(home.join(".cache/opencode/auth.json")),
        auth_file,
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
            if !matches!(
                entry["type"].as_str().or(entry["kind"].as_str()),
                None | Some("api" | "key" | "api-key" | "api_key" | "apiKey")
            ) {
                continue;
            }
            let key = entry["key"]
                .as_str()
                .or_else(|| entry["key"]["apiKey"].as_str())
                .or_else(|| entry["key"]["key"].as_str())
                .or_else(|| entry["apiKey"].as_str());
            found |= add(key, None, format!("auth.json:{name}"));
        }
        if found {
            break;
        }
    }
    for file in [
        config_file,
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

// A blocked window has no usable quota even if the vendor rounds its
// percentage down or omits it. Missing counts on normal windows stay unknown.
fn window_percent(row: &Value, field: &str) -> Option<f64> {
    if row["status"] == "rate-limited" {
        return Some(100.0);
    }
    let number = &row[field];
    number
        .as_f64()
        .or_else(|| number.as_str()?.trim().parse().ok())
        .filter(|value| value.is_finite())
}

fn windows(body: &Value, now: i64) -> Option<Value> {
    let mut usage = json!({});
    let mut valid = false;
    for key in ["rolling", "weekly", "monthly"] {
        let row = &body["usage"][key];
        usage[key] = window_percent(row, "percent")
            .map(|percent| {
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
                json!({
                    "status": status, "usagePercent": percent,
                    "resetInSec": reset.map(|time| ((time - now) as f64 / 1000.).round().max(0.)),
                    "resetsAt": reset
                })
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
        let url = credential.endpoint.as_ref().unwrap_or(&official);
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
        let Some(percent) = window_percent(row, "usagePercent") else {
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

fn claim_refresh(last_try_ms: &AtomicI64, now: i64) -> bool {
    let last = last_try_ms.load(Ordering::Relaxed);
    now.saturating_sub(last) >= 60_000
        && last_try_ms
            .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
}

/// A routing decision only reads the store. Keep the Go plan's reading current
/// behind it when it is missing or old, one request at a time (and at most one
/// try a minute, so an unreachable vendor is not hammered).
pub(super) async fn ensure_for_routing(app: &Arc<App>) {
    static LAST_TRY_MS: AtomicI64 = AtomicI64::new(i64::MIN);
    let now = super::super::now_ms();
    if routing_reading_fresh(&app.data_root, now as f64) || !claim_refresh(&LAST_TRY_MS, now) {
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

    #[test]
    fn routing_refresh_claims_the_first_attempt_then_waits_a_minute() {
        let last = AtomicI64::new(i64::MIN);
        let now = 1_800_000_000_000_i64;
        assert!(claim_refresh(&last, now));
        assert!(!claim_refresh(&last, now));
        assert!(!claim_refresh(&last, now - 1));
        assert!(!claim_refresh(&last, now + 59_999));
        assert!(claim_refresh(&last, now + 60_000));
    }

    #[test]
    fn missing_percent_is_unknown_unless_the_window_is_rate_limited() {
        let body = json!({"usage":{
            "rolling":{"percent":null},
            "weekly":{"percent":" "},
            "monthly":{"percent":false}
        }});
        assert!(windows(&body, 1).is_none());
        let usage = windows(
            &json!({"usage":{
                "rolling":{"percent":null,"status":"rate-limited"},
                "weekly":{"percent":"0"},
                "monthly":{"percent":null}
            }}),
            1,
        )
        .unwrap();
        assert_eq!(usage["rolling"]["usagePercent"], 100.0);
        assert_eq!(usage["weekly"]["usagePercent"], 0.0);
        assert!(usage["monthly"].is_null());
        let rows = limit_windows(&json!({"rolling":{"status":"rate-limited","usagePercent":99.4}}));
        assert_eq!(rows[0]["usedPercent"], 100.0);
    }

    #[test]
    fn local_go_quota_uses_the_active_key_and_ignores_unrelated_providers() {
        let dir = std::env::temp_dir().join(format!(
            "multicc-oc-credentials-{}",
            multicc_core::random_id::random_uuid_v4().unwrap()
        ));
        let data = dir.join(".local/share/opencode");
        std::fs::create_dir_all(&data).unwrap();
        let auth = data.join("auth.json");
        std::fs::write(
            &auth,
            json!({
                "custom-opencode":{"type":"api","key":"private-api-key"},
                "opencode":{"type":"oauth","access":"private-access-token"}
            })
            .to_string(),
        )
        .unwrap();
        assert!(configured_credentials(&dir, None, None, None, None).is_empty());
        std::fs::write(
            auth,
            json!({
                "opencode-go":{"type":"api","key":"stale-key"},
                "opencode":{"type":"api","key":"zen-only-key"}
            })
            .to_string(),
        )
        .unwrap();
        let db = multicc_core::sqlite::Database::open(data.join("opencode.db"), false, false, 100)
            .unwrap();
        db.exec(r#"
            CREATE TABLE credential(integration_id TEXT, value TEXT, active INTEGER, time_updated INTEGER);
            INSERT INTO credential VALUES
            ('opencode-go','{"type":"key","key":"active-key"}',1,1),
            ('opencode-go','{"type":"key","key":"inactive-key"}',0,2);
        "#).unwrap();
        drop(db);
        let credentials = configured_credentials(&dir, None, None, None, None);
        assert_eq!(credentials.len(), 1);
        assert_eq!(credentials[0].api_key, "active-key");
        assert!(credentials[0].endpoint.is_none());

        let explicit =
            |base| configured_credentials(&dir, Some("explicit-key"), Some(base), None, None);
        let custom = explicit("https://example.org/v1");
        assert_eq!(custom.len(), 1);
        assert_eq!(custom[0].api_key, "explicit-key");
        assert_eq!(
            custom[0].endpoint.as_ref().unwrap().as_str(),
            "https://example.org/v1/usage"
        );
        assert!(explicit("invalid-url").is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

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
