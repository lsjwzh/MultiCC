//! Legacy session-share cryptography. Salts and HMAC keys are UTF-8 text, not hex-decoded.
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
pub fn random(size: usize, token: bool) -> Result<String, String> {
    let mut bytes = vec![0; size];
    getrandom::fill(&mut bytes).map_err(|e| e.to_string())?;
    Ok(if token {
        URL_SAFE_NO_PAD.encode(bytes)
    } else {
        hex(&bytes)
    })
}
pub use crate::auth_security::{session_share_cookie as cookie, timing_safe_equal_text as equal};

pub fn hash(password: &str, salt: &str) -> Result<String, String> {
    crate::workspace_sharing::hash(password, salt).map_err(|error| error.message.to_string_lossy())
}

use crate::{
    auth_security,
    js::serde::{js_to_number, truthy},
    provider_store, state_file,
};
use serde_json::{json, Map, Value};
use std::{fs, io, path::Path};

fn load(root: &Path) -> io::Result<Map<String, Value>> {
    match fs::read(root.join("shares.json")) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(Into::into),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Map::new()),
        Err(error) => Err(error),
    }
}

fn expired(record: &Value, now_ms: f64) -> bool {
    let expires = &record["expiresAt"];
    truthy(expires) && now_ms > js_to_number(expires)
}

pub fn read(root: &Path, token: &str, now_ms: f64) -> io::Result<Option<Value>> {
    Ok(load(root)?
        .remove(token)
        .filter(|record| !expired(record, now_ms)))
}

pub fn list(root: &Path, session_id: &str, now_ms: f64) -> io::Result<Vec<Value>> {
    Ok(load(root)?
        .into_values()
        .filter(|record| record["sessionId"] == session_id && !expired(record, now_ms))
        .collect())
}

pub fn access(record: &Value, token: &str, cookie: Option<&str>) -> Option<String> {
    let access = record["access"].as_str()?;
    if record["token"] != token || !matches!(access, "view" | "operate") {
        return None;
    }
    let protected = truthy(&record["pwHash"]);
    if !protected {
        return (access == "view").then(|| access.to_owned());
    }
    let secret = record["secret"].as_str()?;
    auth_security::verify_session_share_cookie(secret, token, cookie?).then(|| access.to_owned())
}

fn mutate<T>(
    root: &Path,
    apply: impl FnOnce(&mut Map<String, Value>) -> io::Result<(T, bool)>,
) -> io::Result<T> {
    let file = root.join("shares.json");
    let _guard = provider_store::lock(&file).map_err(io::Error::other)?;
    let mut shares = load(root)?;
    let (value, changed) = apply(&mut shares)?;
    if changed {
        state_file::write_json_atomic(&file, &Value::Object(shares))?;
    }
    Ok(value)
}

pub fn insert(root: &Path, record: Value) -> io::Result<()> {
    let token = record["token"]
        .as_str()
        .ok_or(io::ErrorKind::InvalidData)?
        .to_owned();
    mutate(root, |shares| {
        if shares.contains_key(&token) {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        shares.insert(token, record);
        Ok(((), true))
    })
}

/// `None` means the live token belongs to a different session.
pub fn revoke(root: &Path, session_id: &str, token: &str, now_ms: f64) -> io::Result<Option<bool>> {
    mutate(root, |shares| {
        let Some(record) = shares.get(token) else {
            return Ok((Some(false), false));
        };
        let live = !expired(record, now_ms);
        if live && record["sessionId"] != session_id {
            return Ok((None, false));
        }
        shares.remove(token);
        Ok((Some(live), true))
    })
}

pub fn public_record(record: &Value) -> Value {
    let kind = record["type"].as_str().unwrap_or("session");
    let mut result = json!({
        "token": record["token"], "sessionId": record["sessionId"],
        "access": record["access"], "type": kind,
    });
    if kind == "messages" {
        let messages = record["messages"].as_array().map_or(0, Vec::len);
        result["messageCount"] = json!(messages);
    }
    result["hasPassword"] = json!(truthy(&record["pwHash"]));
    for key in ["expiresAt", "createdAt", "label", "publicBaseUrl"] {
        result[key] = record[key].clone();
    }
    result
}
