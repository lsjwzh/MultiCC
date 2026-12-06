use crate::error::{MbError, MbResult};
use crate::paths as P;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use url::Url;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SiteEntry {
    pub profile: String,
    pub label: Option<String>,
    #[serde(rename = "lastUsedAt")]
    pub last_used_at: u64,
}

type RegistryMap = BTreeMap<String, Vec<SiteEntry>>;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn domain_from_url(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lowered = trimmed.to_lowercase();
    for bad in [
        "about:",
        "file:",
        "data:",
        "javascript:",
        "chrome:",
        "chrome-extension:",
    ] {
        if lowered.starts_with(bad) {
            return None;
        }
    }
    let candidate = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };
    let parsed = Url::parse(&candidate).ok()?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return None;
    }
    let host = parsed.host_str()?.trim_end_matches('.').to_lowercase();
    if host.is_empty() {
        return None;
    }
    Some(host)
}

pub fn profile_available(name: &str) -> bool {
    if !P::validate_name(name) {
        return false;
    }
    if let Ok(cfg_path) = P::config_path(name) {
        if let Some(cfg) = P::read_json(&cfg_path) {
            if cfg.get("attachOnly").and_then(Value::as_bool) == Some(true)
                && cfg
                    .get("cdpUrl")
                    .and_then(Value::as_str)
                    .map(|s| !s.is_empty())
                    .unwrap_or(false)
            {
                return true;
            }
            if let Some(dir) = cfg.get("userDataDir").and_then(Value::as_str) {
                if Path::new(dir).is_dir() {
                    return true;
                }
            }
        }
    }
    if let Ok(dir) = P::profile_dir(name) {
        if dir.is_dir() {
            return true;
        }
    }
    false
}

fn read_registry_strict(path: &Path) -> MbResult<RegistryMap> {
    match fs::read_to_string(path) {
        Ok(raw) => serde_json::from_str::<RegistryMap>(&raw).map_err(|e| {
            MbError::new(
                "registry_unreadable",
                format!(
                    "{} is not valid JSON ({e}); leaving it untouched",
                    path.display()
                ),
            )
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(MbError::new(
            "registry_unreadable",
            format!("cannot read {}: {e}", path.display()),
        )),
    }
}

fn read_registry_lenient(path: &Path) -> RegistryMap {
    match fs::read_to_string(path) {
        Ok(raw) => serde_json::from_str::<RegistryMap>(&raw).unwrap_or_default(),
        Err(_) => BTreeMap::new(),
    }
}

struct LockGuard(PathBuf);

impl Drop for LockGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn acquire_lock(path: &Path) -> MbResult<LockGuard> {
    if let Some(parent) = path.parent() {
        P::ensure_dir(parent, 0o700)?;
    }
    let lock = PathBuf::from(format!("{}.lock", path.display()));
    let deadline = Instant::now() + Duration::from_millis(5000);
    loop {
        #[cfg(unix)]
        let opened = {
            use std::os::unix::fs::OpenOptionsExt;
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&lock)
        };
        #[cfg(not(unix))]
        let opened = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock);
        match opened {
            Ok(_) => return Ok(LockGuard(lock)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if Instant::now() >= deadline {
                    return Err(MbError::new(
                        "registry_busy",
                        format!("could not lock {} within 5000ms", path.display()),
                    ));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => {
                return Err(MbError::new(
                    "io",
                    format!("failed to create lock {}: {e}", lock.display()),
                ))
            }
        }
    }
}

fn filter_candidates(entries: &[SiteEntry]) -> Vec<SiteEntry> {
    let mut out: Vec<SiteEntry> = entries
        .iter()
        .filter(|e| profile_available(&e.profile))
        .cloned()
        .collect();
    out.sort_by_key(|entry| std::cmp::Reverse(entry.last_used_at));
    out
}

pub fn record_use(domain: Option<&str>, profile: &str) {
    let Some(domain) = domain else {
        return;
    };
    if !P::validate_name(profile) {
        return;
    }
    let _ = upsert(domain, profile, None, false);
}

pub fn tag_site(profile: &str, domain_input: &str, label: Option<&str>) -> MbResult<Value> {
    P::require_name(profile)?;
    let domain = domain_from_url(domain_input)
        .ok_or_else(|| MbError::usage(format!("invalid domain or URL: {domain_input}")))?;
    let candidates = upsert(&domain, profile, label, true)?;
    Ok(json!({
        "text": format!("已登记 {profile} → {domain}"),
        "domain": domain,
        "candidates": candidates,
    }))
}

fn upsert(
    domain: &str,
    profile: &str,
    label: Option<&str>,
    replace_label: bool,
) -> MbResult<Vec<SiteEntry>> {
    let path = P::registry_path();
    let _guard = acquire_lock(&path)?;
    let mut map = read_registry_strict(&path)?;
    let list = map.entry(domain.to_string()).or_default();
    let now = now_ms();
    if let Some(existing) = list.iter_mut().find(|e| e.profile == profile) {
        existing.last_used_at = now;
        if replace_label {
            if let Some(l) = label {
                existing.label = Some(l.to_string());
            }
        }
    } else {
        list.push(SiteEntry {
            profile: profile.to_string(),
            label: label.map(str::to_string),
            last_used_at: now,
        });
    }
    list.sort_by_key(|entry| std::cmp::Reverse(entry.last_used_at));
    let out = filter_candidates(list);
    let val = serde_json::to_value(&map)
        .map_err(|e| MbError::new("io", format!("serialize registry: {e}")))?;
    P::write_json(&path, &val)?;
    Ok(out)
}

pub fn sites_command(domain_input: Option<&str>) -> MbResult<Value> {
    let path = P::registry_path();
    let map = read_registry_lenient(&path);
    if let Some(raw) = domain_input {
        let domain = domain_from_url(raw)
            .ok_or_else(|| MbError::usage(format!("invalid domain or URL: {raw}")))?;
        let candidates = map
            .get(&domain)
            .map(|list| filter_candidates(list))
            .unwrap_or_default();
        let text = if candidates.is_empty() {
            format!("no recorded profiles for {domain}")
        } else {
            let lines: Vec<String> = candidates
                .iter()
                .map(|c| match &c.label {
                    Some(l) if !l.is_empty() => format!("  {} ({})", c.profile, l),
                    _ => format!("  {}", c.profile),
                })
                .collect();
            format!("{domain}:\n{}", lines.join("\n"))
        };
        return Ok(json!({
            "text": text,
            "domain": domain,
            "candidates": candidates,
        }));
    }

    let mut filtered: RegistryMap = BTreeMap::new();
    for (dom, entries) in &map {
        let kept = filter_candidates(entries);
        if !kept.is_empty() {
            filtered.insert(dom.clone(), kept);
        }
    }
    let text = if filtered.is_empty() {
        "(no recorded sites)".to_string()
    } else {
        filtered
            .iter()
            .map(|(dom, list)| {
                let names: Vec<String> = list
                    .iter()
                    .map(|c| match &c.label {
                        Some(l) if !l.is_empty() => format!("{} ({})", c.profile, l),
                        _ => c.profile.clone(),
                    })
                    .collect();
                format!("{dom}: {}", names.join(", "))
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    Ok(json!({
        "text": text,
        "sites": filtered,
    }))
}
