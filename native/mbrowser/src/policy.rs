use crate::error::{MbError, MbResult};
use crate::paths;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct Policy {
    pub allowed_domains: Vec<String>,
    pub blocked_domains: Vec<String>,
    pub read_only_domains: Vec<String>,
    pub blocked_commands: Vec<String>,
    pub allow_secret_fill_domains: Vec<String>,
}

impl Policy {
    pub fn path() -> PathBuf {
        if let Ok(p) = std::env::var("MBROWSER_POLICY_PATH") {
            let trimmed = p.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed);
            }
        }
        let base = std::env::var("MULTICC_DATA_DIR")
            .ok()
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| paths::home_dir().join(".multicc"));
        base.join("browser-policy.json")
    }

    pub fn load() -> MbResult<Self> {
        Self::load_from_path(&Self::path())
    }

    pub fn load_from_path(path: &Path) -> MbResult<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path).map_err(|e| {
            MbError::new(
                "policy_error",
                format!("failed to read browser policy {}: {e}", path.display()),
            )
        })?;
        serde_json::from_str::<Self>(&raw).map_err(|e| {
            MbError::new(
                "policy_error",
                format!("invalid browser policy JSON {}: {e}", path.display()),
            )
        })
    }

    pub fn is_unrestricted(&self) -> bool {
        self.allowed_domains.is_empty()
            && self.blocked_domains.is_empty()
            && self.read_only_domains.is_empty()
            && self.blocked_commands.is_empty()
            && self.allow_secret_fill_domains.is_empty()
    }

    pub fn check_command(&self, cmd: &str) -> MbResult<()> {
        if self
            .blocked_commands
            .iter()
            .any(|b| b.trim().eq_ignore_ascii_case(cmd))
        {
            return Err(MbError::with_details(
                "policy_blocked",
                format!("policy-blocked: command `{cmd}` is blocked by browser policy"),
                json!({
                    "reason": "policy-blocked",
                    "rule": "blockedCommands",
                    "command": cmd,
                }),
            ));
        }
        Ok(())
    }

    pub fn check_navigation_url(&self, url: &str, cmd: &str) -> MbResult<()> {
        self.check_command(cmd)?;
        if self.blocked_domains.is_empty() && self.allowed_domains.is_empty() {
            return Ok(());
        }
        let host = extract_host(url);
        match host {
            Some(h) => self.check_host_allowed(&h, cmd),
            None => {
                if !self.allowed_domains.is_empty() && !is_blank_url(url) {
                    return Err(MbError::with_details(
                        "policy_blocked",
                        format!(
                            "policy-blocked: `{cmd}` target `{url}` has no allowed domain host"
                        ),
                        json!({
                            "reason": "policy-blocked",
                            "rule": "allowedDomains",
                            "command": cmd,
                            "url": url,
                        }),
                    ));
                }
                Ok(())
            }
        }
    }

    pub fn check_page_action(
        &self,
        cmd: &str,
        current_url: &str,
        is_mutating: bool,
    ) -> MbResult<()> {
        self.check_command(cmd)?;
        if self.is_unrestricted() {
            return Ok(());
        }
        let host = extract_host(current_url);
        if let Some(ref h) = host {
            self.check_host_allowed(h, cmd)?;
            if is_mutating && matches_any(h, &self.read_only_domains) {
                return Err(MbError::with_details(
                    "policy_blocked",
                    format!(
                        "policy-blocked: domain `{h}` is read-only; mutating command `{cmd}` is denied"
                    ),
                    json!({
                        "reason": "policy-blocked",
                        "rule": "readOnlyDomains",
                        "command": cmd,
                        "domain": h,
                    }),
                ));
            }
        } else if !self.allowed_domains.is_empty() && !is_blank_url(current_url) {
            return Err(MbError::with_details(
                "policy_blocked",
                format!("policy-blocked: `{cmd}` denied on non-domain URL `{current_url}`"),
                json!({
                    "reason": "policy-blocked",
                    "rule": "allowedDomains",
                    "command": cmd,
                    "url": current_url,
                }),
            ));
        }

        if cmd == "fill-secret" && !self.allow_secret_fill_domains.is_empty() {
            match host {
                Some(ref h) if matches_any(h, &self.allow_secret_fill_domains) => {}
                Some(ref h) => {
                    return Err(MbError::with_details(
                        "policy_blocked",
                        format!(
                            "policy-blocked: `fill-secret` is not permitted on domain `{h}`"
                        ),
                        json!({
                            "reason": "policy-blocked",
                            "rule": "allowSecretFillDomains",
                            "command": cmd,
                            "domain": h,
                        }),
                    ));
                }
                None => {
                    return Err(MbError::with_details(
                        "policy_blocked",
                        format!(
                            "policy-blocked: `fill-secret` is not permitted on URL `{current_url}`"
                        ),
                        json!({
                            "reason": "policy-blocked",
                            "rule": "allowSecretFillDomains",
                            "command": cmd,
                            "url": current_url,
                        }),
                    ));
                }
            }
        }
        Ok(())
    }

    pub fn check_secret_fill(&self, current_url: &str) -> MbResult<()> {
        self.check_page_action("fill-secret", current_url, true)
    }

    fn check_host_allowed(&self, host: &str, cmd: &str) -> MbResult<()> {
        if matches_any(host, &self.blocked_domains) {
            return Err(MbError::with_details(
                "policy_blocked",
                format!("policy-blocked: domain `{host}` is blocked for `{cmd}`"),
                json!({
                    "reason": "policy-blocked",
                    "rule": "blockedDomains",
                    "command": cmd,
                    "domain": host,
                }),
            ));
        }
        if !self.allowed_domains.is_empty() && !matches_any(host, &self.allowed_domains) {
            return Err(MbError::with_details(
                "policy_blocked",
                format!("policy-blocked: domain `{host}` is not in allowedDomains for `{cmd}`"),
                json!({
                    "reason": "policy-blocked",
                    "rule": "allowedDomains",
                    "command": cmd,
                    "domain": host,
                }),
            ));
        }
        Ok(())
    }
}

pub fn is_mutating_command(cmd: &str) -> bool {
    matches!(
        cmd,
        "click"
            | "type"
            | "press"
            | "select"
            | "upload"
            | "eval"
            | "call-tool"
            | "fill-secret"
            | "dialog"
    )
}

pub fn normalize_host(raw: &str) -> String {
    raw.trim()
        .trim_end_matches('.')
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase()
}

pub fn extract_host(raw_url: &str) -> Option<String> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(parsed) = url::Url::parse(trimmed) {
        if let Some(host) = parsed.host_str() {
            let norm = normalize_host(host);
            if !norm.is_empty() {
                return Some(norm);
            }
        }
        return None;
    }
    // Fallback for bare domain or host:port
    if !trimmed.contains("://") && !trimmed.contains(' ') {
        if let Ok(parsed) = url::Url::parse(&format!("https://{trimmed}")) {
            if let Some(host) = parsed.host_str() {
                let norm = normalize_host(host);
                if !norm.is_empty() {
                    return Some(norm);
                }
            }
        }
    }
    None
}

fn is_blank_url(url: &str) -> bool {
    let trimmed = url.trim();
    trimmed.is_empty() || trimmed.eq_ignore_ascii_case("about:blank")
}

pub fn domain_matches(host: &str, pattern: &str) -> bool {
    let norm_host = normalize_host(host);
    let norm_pat = normalize_host(pattern);
    if norm_host.is_empty() || norm_pat.is_empty() {
        return false;
    }
    if norm_pat == "*" {
        return true;
    }
    if let Some(suffix) = norm_pat.strip_prefix("*.") {
        if suffix.is_empty() {
            return false;
        }
        return norm_host == suffix
            || (norm_host.len() > suffix.len()
                && norm_host.ends_with(suffix)
                && norm_host.as_bytes()[norm_host.len() - suffix.len() - 1] == b'.');
    }
    norm_host == norm_pat
}

fn matches_any(host: &str, patterns: &[String]) -> bool {
    patterns.iter().any(|p| domain_matches(host, p))
}
