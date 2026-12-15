//! External desktop policy loader (`desktop-policy.json`) for P1-5.
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopPolicy {
    pub allowed_apps: Vec<String>,
    pub blocked_apps: Vec<String>,
    pub blocked_ops: Vec<String>,
    pub yield_on_mouse_move: bool,
    pub auto_overlay: bool,
}

impl Default for DesktopPolicy {
    fn default() -> Self {
        Self {
            allowed_apps: Vec::new(),
            blocked_apps: Vec::new(),
            blocked_ops: Vec::new(),
            yield_on_mouse_move: true,
            auto_overlay: false,
        }
    }
}

fn home_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn policy_path() -> PathBuf {
    if let Ok(explicit) = std::env::var("MULTICC_DESKTOP_POLICY_PATH") {
        if !explicit.trim().is_empty() {
            return PathBuf::from(explicit);
        }
    }
    home_dir().join(".multicc").join("desktop-policy.json")
}

fn string_list(val: &Value, key: &str) -> Vec<String> {
    val.get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

pub fn load_policy_from(path: &Path) -> DesktopPolicy {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return DesktopPolicy::default();
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return DesktopPolicy::default();
    };
    DesktopPolicy {
        allowed_apps: string_list(&val, "allowedApps"),
        blocked_apps: string_list(&val, "blockedApps"),
        blocked_ops: string_list(&val, "blockedOps"),
        yield_on_mouse_move: val
            .get("yieldOnMouseMove")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        auto_overlay: val
            .get("autoOverlay")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    }
}

pub fn load_policy() -> DesktopPolicy {
    load_policy_from(&policy_path())
}

fn normalize_app_token(s: &str) -> String {
    let lower = s.trim().to_ascii_lowercase();
    lower.strip_suffix(".exe").unwrap_or(&lower).to_string()
}

fn matches_app_list(list: &[String], app_name: Option<&str>) -> bool {
    let Some(raw) = app_name else {
        return false;
    };
    let actual_full = raw.trim().to_ascii_lowercase();
    let actual_norm = normalize_app_token(raw);
    if actual_norm.is_empty() {
        return false;
    }
    list.iter().any(|entry| {
        let e_full = entry.trim().to_ascii_lowercase();
        let e_norm = normalize_app_token(entry);
        !e_norm.is_empty() && (actual_full == e_full || actual_norm == e_norm)
    })
}

pub fn check_policy(
    policy: &DesktopPolicy,
    op: &str,
    app_name: Option<&str>,
) -> Result<(), String> {
    let op_lower = op.trim().to_ascii_lowercase();
    if policy
        .blocked_ops
        .iter()
        .any(|b| b.trim().eq_ignore_ascii_case(&op_lower))
    {
        return Err(format!(
            "operation '{op}' is blocked by desktop-policy.json"
        ));
    }
    if !policy.blocked_apps.is_empty() && matches_app_list(&policy.blocked_apps, app_name) {
        return Err(format!(
            "target app '{}' is blocked by desktop-policy.json",
            app_name.unwrap_or("unknown")
        ));
    }
    if !policy.allowed_apps.is_empty() && !matches_app_list(&policy.allowed_apps, app_name) {
        return Err(format!(
            "target app '{}' is not in desktop-policy.json allowedApps",
            app_name.unwrap_or("unknown")
        ));
    }
    Ok(())
}
