use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use url::Url;

pub const LOGIN_REQUIRED: &[&str] = &["__Secure-1PSID", "SAPISID"];
pub const WATCHED: &[&str] = &["__Secure-1PSIDTS", "__Secure-1PSID", "OSID", "SAPISID"];
pub const PSIDTS: &str = "__Secure-1PSIDTS";

const SESSION_PREFIXES: &[&str] = &["https://gemini.google.com/", "https://accounts.google.com/"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoginState {
    pub logged_in: bool,
    pub missing_osid: bool,
}

pub fn domain_matches(cookie_domain: &str, host: &str) -> bool {
    let domain = cookie_domain.to_ascii_lowercase();
    let host_lc = host.to_ascii_lowercase();
    if let Some(bare) = domain.strip_prefix('.') {
        host_lc == bare || host_lc.ends_with(&format!(".{bare}"))
    } else {
        host_lc == domain
    }
}

pub fn pick_sync_cookies(all: &[Value], cookie_host: &str) -> Vec<SyncCookie> {
    let mut out = Vec::new();
    for item in all {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let name = obj.get("name").and_then(Value::as_str).unwrap_or("");
        let value = obj.get("value").and_then(Value::as_str).unwrap_or("");
        if name.is_empty() || value.is_empty() {
            continue;
        }
        let has_partition = match obj.get("partitionKey") {
            None | Some(Value::Null) => false,
            Some(Value::String(s)) => !s.is_empty(),
            Some(Value::Object(m)) => !m.is_empty(),
            Some(_) => true,
        };
        if has_partition {
            continue;
        }
        let path = obj.get("path").and_then(Value::as_str).unwrap_or("/");
        if !path.is_empty() && path != "/" {
            continue;
        }
        let domain = obj.get("domain").and_then(Value::as_str).unwrap_or("");
        if !domain_matches(domain, cookie_host) {
            continue;
        }
        out.push(SyncCookie {
            name: name.to_string(),
            value: value.to_string(),
            domain: domain.to_string(),
            path: if path.is_empty() {
                "/".to_string()
            } else {
                path.to_string()
            },
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

pub fn login_state(cookies: &[SyncCookie]) -> LoginState {
    let names: HashSet<&str> = cookies.iter().map(|c| c.name.as_str()).collect();
    LoginState {
        logged_in: LOGIN_REQUIRED.iter().all(|req| names.contains(req)),
        missing_osid: !names.contains("OSID"),
    }
}

pub fn watched_fingerprint(cookies: &[SyncCookie]) -> String {
    let mut by_name: HashMap<&str, &str> = HashMap::new();
    for cookie in cookies {
        by_name.insert(cookie.name.as_str(), cookie.value.as_str());
    }
    let text = WATCHED
        .iter()
        .map(|name| format!("{name}={}", by_name.get(name).copied().unwrap_or("")))
        .collect::<Vec<_>>()
        .join("\n");
    let digest = Sha256::digest(text.as_bytes());
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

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

pub fn build_sync_body(label: &str, authuser: u32, cookies: &[SyncCookie]) -> Value {
    json!({
        "label": label,
        "authuser": authuser,
        "cookie": cookies,
    })
}

pub fn push_reason(
    logged_in: bool,
    changed: bool,
    last_push_at_ms: i64,
    now_ms: i64,
    min_push_ms: u64,
    heartbeat_ms: u64,
) -> Option<&'static str> {
    if !logged_in {
        return None;
    }
    if last_push_at_ms <= 0 {
        return Some("first");
    }
    let since = (now_ms - last_push_at_ms).max(0) as u64;
    if changed {
        if since >= min_push_ms {
            Some("changed")
        } else {
            None
        }
    } else if since >= heartbeat_ms {
        Some("heartbeat")
    } else {
        None
    }
}

pub fn is_session_url(url: &str, target_url: &str) -> bool {
    if url.is_empty() || url == "about:blank" {
        return false;
    }
    if SESSION_PREFIXES.iter().any(|prefix| url.starts_with(prefix)) {
        return true;
    }
    match (Url::parse(url), Url::parse(target_url)) {
        (Ok(left), Ok(right)) => left.origin() == right.origin(),
        _ => false,
    }
}

pub fn parse_singleton_lock(link_target: &str) -> u32 {
    let Some((_, tail)) = link_target.rsplit_once('-') else {
        return 0;
    };
    if tail.is_empty() || !tail.bytes().all(|b| b.is_ascii_digit()) {
        return 0;
    }
    tail.parse::<u32>().unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domain_match_rfc6265() {
        assert!(domain_matches(".google.com", "gemini.google.com"));
        assert!(domain_matches(".google.com", "google.com"));
        assert!(!domain_matches("google.com", "gemini.google.com"));
        assert!(domain_matches("gemini.google.com", "gemini.google.com"));
        assert!(!domain_matches(".youtube.com", "gemini.google.com"));
    }

    #[test]
    fn pick_cookies_filters_and_sorts() {
        let raw = vec![
            json!({"name": "SAPISID", "value": "s1", "domain": ".google.com", "path": "/"}),
            json!({"name": "__Secure-1PSID", "value": "p1", "domain": ".google.com", "path": "/"}),
            json!({"name": "OSID", "value": "o1", "domain": "gemini.google.com", "path": "/"}),
            json!({"name": "HOST_ONLY", "value": "h1", "domain": "google.com", "path": "/"}),
            json!({"name": "SUBPATH", "value": "sp1", "domain": ".google.com", "path": "/mail"}),
            json!({"name": "CHIPS", "value": "c1", "domain": ".google.com", "path": "/", "partitionKey": {"topLevelSite": "https://x.com"}}),
            json!({"name": "OTHER", "value": "x", "domain": ".youtube.com", "path": "/"}),
        ];
        let picked = pick_sync_cookies(&raw, "gemini.google.com");
        let names: Vec<&str> = picked.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["OSID", "SAPISID", "__Secure-1PSID"]);
        let state = login_state(&picked);
        assert!(state.logged_in);
        assert!(!state.missing_osid);
    }

    #[test]
    fn fingerprint_ignores_unwatched_changes() {
        let base = vec![
            SyncCookie { name: "__Secure-1PSID".into(), value: "a".into(), domain: ".google.com".into(), path: "/".into() },
            SyncCookie { name: "SAPISID".into(), value: "b".into(), domain: ".google.com".into(), path: "/".into() },
            SyncCookie { name: "SIDCC".into(), value: "1".into(), domain: ".google.com".into(), path: "/".into() },
        ];
        let mut noisy = base.clone();
        noisy[2].value = "2".into();
        assert_eq!(watched_fingerprint(&base), watched_fingerprint(&noisy));

        let mut rotated = base.clone();
        rotated.push(SyncCookie { name: "__Secure-1PSIDTS".into(), value: "new".into(), domain: ".google.com".into(), path: "/".into() });
        assert_ne!(watched_fingerprint(&base), watched_fingerprint(&rotated));
    }

    #[test]
    fn env_parsing_and_push_reason() {
        let env = parse_env_file("# comment\nADMIN_TOKEN=\"secret-123\"\nFOO='bar'\nPLAIN=ok\n");
        assert_eq!(env.get("ADMIN_TOKEN").map(String::as_str), Some("secret-123"));
        assert_eq!(env.get("FOO").map(String::as_str), Some("bar"));
        assert_eq!(env.get("PLAIN").map(String::as_str), Some("ok"));

        assert_eq!(push_reason(false, true, 0, 1000, 20_000, 600_000), None);
        assert_eq!(push_reason(true, false, 0, 1000, 20_000, 600_000), Some("first"));
        assert_eq!(push_reason(true, true, 1000, 10_000, 20_000, 600_000), None);
        assert_eq!(push_reason(true, true, 1000, 25_000, 20_000, 600_000), Some("changed"));
        assert_eq!(push_reason(true, false, 1000, 601_000, 20_000, 600_000), Some("heartbeat"));
    }

    #[test]
    fn session_url_and_singleton_lock() {
        assert!(is_session_url("https://gemini.google.com/app", "https://gemini.google.com/app"));
        assert!(is_session_url("https://accounts.google.com/v3/signin", "https://gemini.google.com/app"));
        assert!(is_session_url("http://127.0.0.1:9999/test", "http://127.0.0.1:9999/app"));
        assert!(!is_session_url("about:blank", "https://gemini.google.com/app"));
        assert_eq!(parse_singleton_lock("MacBook-Pro.local-58882"), 58882);
        assert_eq!(parse_singleton_lock("invalid"), 0);
    }
}
