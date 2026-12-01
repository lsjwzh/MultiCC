//! Resident bridge route fingerprints, kept private to the process owner.
use serde_json::Value;
use sha2::{Digest, Sha256};
pub fn fingerprint(env: &Value, zcode: bool) -> String {
    let Some(env) = env.as_object() else {
        return String::new();
    };
    let mut keys: Vec<_> = env
        .keys()
        .filter(|k| {
            if zcode {
                k.as_str() == "HOME" || k.starts_with("ZCODE_")
            } else {
                k.as_str() == "CODEX_HOME" || k.starts_with("OPENAI_")
            }
        })
        .collect();
    keys.sort();
    let mut lines: Vec<_> = keys
        .into_iter()
        .map(|k| format!("{k}={}", crate::js::serde::js_string(&env[k])))
        .collect();
    if zcode {
        let digest = |p: &str| {
            std::fs::read(p)
                .map(|b| format!("{:x}", Sha256::digest(b))[..16].to_owned())
                .unwrap_or("-".into())
        };
        if let Some(settings) = env
            .get("ZCODE_SETTINGS")
            .filter(|v| crate::js::serde::truthy(v))
        {
            lines.push(format!(
                "settings#{}",
                digest(&crate::js::serde::js_string(settings))
            ));
        }
        if let Some(dir) = env
            .get("ZCODE_DATA_BASE_DIR")
            .filter(|v| crate::js::serde::truthy(v))
            .or_else(|| env.get("HOME").filter(|v| crate::js::serde::truthy(v)))
        {
            let path = std::path::Path::new(&crate::js::serde::js_string(dir))
                .join(".zcode/v2/provider_config.json");
            lines.push(format!("provider#{}", digest(&path.to_string_lossy())));
        }
    }
    lines.join("\n")
}
