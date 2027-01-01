//! Text model listings use the vendor parsers and the same cache lifetimes as the addon.
use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    path::Path,
    process::Stdio,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

const NEG_TTL: Duration = Duration::from_secs(60);

fn neg_cache() -> &'static Mutex<HashMap<String, (Instant, &'static str)>> {
    static NEG_CACHE: OnceLock<Mutex<HashMap<String, (Instant, &'static str)>>> = OnceLock::new();
    NEG_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn neg_lookup(key: &str, now: Instant) -> Option<&'static str> {
    let mut map = neg_cache().lock().ok()?;
    match map.get(key) {
        Some((at, err)) if now.saturating_duration_since(*at) < NEG_TTL => Some(*err),
        Some(_) => {
            map.remove(key);
            None
        }
        None => None,
    }
}

fn neg_record(key: String, err: &'static str, now: Instant) {
    if let Ok(mut map) = neg_cache().lock() {
        map.insert(key, (now, err));
    }
}

fn neg_clear(key: &str) {
    if let Ok(mut map) = neg_cache().lock() {
        map.remove(key);
    }
}

use multicc_core::{cli_catalog_host as open_code, js, vendor_model_catalog::Vendor};
use serde_json::{json, Value};
use tokio::{io::AsyncReadExt, process::Command};

use super::provider_runtime::slot;
use super::Catalog;

async fn listing(
    bin: OsString,
    arg: &str,
    home: &Path,
    timeout: Duration,
    limit: u64,
) -> Result<String, &'static str> {
    let mut child = Command::new(bin)
        .arg(arg)
        .env("HOME", home)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| "spawn_failed")?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or("stdout_unavailable")?
        .take(limit + 1);
    tokio::time::timeout(timeout, async {
        let mut bytes = Vec::new();
        stdout
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| "stdout_unavailable")?;
        if bytes.len() as u64 > limit {
            return Err("stdout_too_large");
        }
        if !child.wait().await.map_err(|_| "wait_failed")?.success() {
            return Err("cli_failed");
        }
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    })
    .await
    .map_err(|_| "cli_timeout")?
}

async fn opencode(home: &Path) -> Result<(Value, &'static str, bool), &'static str> {
    let settings_home = home.to_owned();
    let (mut configured, authorized) = tokio::task::spawn_blocking(move || {
        let xdg = std::env::var("XDG_DATA_HOME").ok();
        (
            open_code::open_code_fallback(&settings_home),
            open_code::authorized_providers(&settings_home, xdg.as_deref()),
        )
    })
    .await
    .map_err(|_| "opencode config read failed")?;
    let source = if configured.is_empty() {
        "cli"
    } else {
        "config"
    };
    let names: Vec<OsString> = std::env::var_os("OPENCODE_BIN")
        .filter(|v| !v.is_empty())
        .into_iter()
        .chain([
            "opencode".into(),
            home.join(".opencode/bin/opencode").into_os_string(),
            home.join(".local/bin/opencode").into_os_string(),
        ])
        .collect();
    let mut live = Vec::new();
    for name in names {
        match listing(name, "models", home, Duration::from_secs(2), 524_288).await {
            Ok(text) => {
                live = open_code::parse_open_code(&text);
                if !live.is_empty() {
                    break;
                }
            }
            Err("cli_timeout") => break,
            Err(_) => {}
        }
    }
    if live.is_empty() && configured.is_empty() {
        return Err("opencode models unavailable");
    }
    let existing: HashSet<String> = configured
        .iter()
        .filter_map(|row| row["provider"].as_str().map(str::to_string))
        .collect();
    for mut row in live {
        let provider = row["provider"].as_str().unwrap_or_default();
        if existing.contains(provider)
            || (provider != "opencode" && !authorized.iter().any(|id| id == provider))
        {
            continue;
        }
        if provider == "opencode" {
            row["label"] = json!(format!(
                "{} (OpenCode Zen)",
                row["label"].as_str().unwrap_or_default()
            ));
        }
        configured.push(row);
    }
    configured.truncate(open_code::MAX_MODELS);
    Ok((configured.into(), source, true))
}

pub(super) async fn query(
    home: &Path,
    root: &Path,
    catalog: Catalog,
    refresh: bool,
) -> Result<Value, &'static str> {
    let vendor = Vendor::named(catalog.slug());
    let slot = slot(home, &format!("cli:{}", catalog.slug()));
    let issued = Instant::now();
    let mut cached = slot.lock().await;
    let ttl = Duration::from_millis(vendor.map(|v| v.ttl_ms() as u64).unwrap_or(3_600_000));
    if let Some((at, models)) = cached.as_ref() {
        if *at >= issued || (!refresh && at.elapsed() < ttl) {
            return Ok(json!({"models":models,"source":"cache","cached":true}));
        }
    }
    let neg_key = format!("{}:{}", home.display(), catalog.slug());
    if !refresh && cached.is_none() {
        if let Some(err) = neg_lookup(&neg_key, issued) {
            return Err(err);
        }
    }
    let (models, source, valid) = if let Some(vendor) = vendor {
        let (bin, arg, timeout, limit) = match catalog {
            Catalog::Qoder => ("qoderclicn", "--list-models", 15_000, 262_144),
            Catalog::Grok => ("grok", "models", 10_000, 1_048_576),
            Catalog::Codebuddy => ("codebuddy", "--help", 10_000, 1_048_576),
            Catalog::Commandcode => ("commandcode", "--list-models", 20_000, 2_097_152),
            _ => return Err("unknown model catalog"),
        };
        let prefix = catalog.slug().to_ascii_uppercase();
        let bin = std::env::var_os(format!("{prefix}_BIN"))
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| bin.into());
        let timeout = std::env::var(format!("{prefix}_MODELS_TIMEOUT_MS"))
            .ok()
            .and_then(|raw| raw.parse::<u64>().ok())
            .filter(|time| *time > 0)
            .unwrap_or(timeout);
        let parsed = listing(bin, arg, home, Duration::from_millis(timeout), limit)
            .await
            .ok()
            .map(|raw| vendor.parse(&raw.as_str().into()))
            .filter(|value| !value.models.is_empty());
        match parsed {
            Some(list) => (
                js::to_serde(&js::JsValue::Array(list.models)),
                if list.authenticated {
                    "cli"
                } else {
                    "cli-unauthenticated"
                },
                list.authenticated,
            ),
            None => (
                cached
                    .as_ref()
                    .map(|(_, models)| models.clone())
                    .unwrap_or_else(|| js::to_serde(&vendor.defaults())),
                "fallback",
                false,
            ),
        }
    } else {
        match opencode(home).await {
            Ok(res) => {
                neg_clear(&neg_key);
                res
            }
            Err(err) => {
                neg_record(neg_key, err, Instant::now());
                return Err(err);
            }
        }
    };
    if valid {
        // Keep a copy on disk: smart routing picks on the request path and
        // cannot spawn a CLI to learn which models a lane still accepts.
        if vendor.is_some() {
            if let Some(rows) = models.as_array() {
                multicc_core::lane_models::save_listing(
                    root,
                    catalog.slug(),
                    rows,
                    crate::app::now_ms() as f64,
                );
            }
        }
        *cached = Some((Instant::now(), models.clone()));
    }
    Ok(json!({"models":models,"source":source,"cached":false}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negative_cache_short_circuits_until_ttl_or_clear() {
        let key = format!("test-neg-{}", std::process::id());
        let t0 = Instant::now();
        neg_clear(&key);
        assert_eq!(neg_lookup(&key, t0), None);
        neg_record(key.clone(), "opencode models unavailable", t0);
        assert_eq!(
            neg_lookup(&key, t0 + Duration::from_secs(5)),
            Some("opencode models unavailable")
        );
        assert_eq!(neg_lookup(&key, t0 + NEG_TTL), None);
        neg_record(key.clone(), "opencode models unavailable", t0);
        neg_clear(&key);
        assert_eq!(neg_lookup(&key, t0 + Duration::from_secs(1)), None);
    }
}
