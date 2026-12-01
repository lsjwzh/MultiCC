//! Read-only identity for the CLI login reminder. Only account ID and email
//! leave this parser. The CLI and the account store refresh independently.
use crate::js::{js_to_string, json_parse, node_base64_decode, truthy_opt, JsString, JsValue};
use sha2::{Digest, Sha256};

pub fn profile_cache_key(token: &JsString) -> String {
    let hash = Sha256::digest(token.utf8_lossy_bytes());
    format!("{hash:x}")[..16].to_owned()
}

fn trimmed(value: Option<&JsValue>) -> Option<JsString> {
    let JsValue::String(s) = value? else {
        return None;
    };
    let s = s.trim();
    (!s.is_empty()).then_some(s)
}

fn jwt_email(token: &JsString) -> JsValue {
    let parsed = token
        .as_units()
        .split(|unit| *unit == u16::from(b'.'))
        .nth(1)
        .and_then(|segment| {
            let bytes = node_base64_decode(&JsString::from_units(segment.to_vec()));
            json_parse(&String::from_utf8_lossy(&bytes)).ok()
        });
    match parsed.as_ref().and_then(|v| v.get("email")) {
        Some(JsValue::String(email)) => JsValue::String(email.clone()),
        _ => JsValue::from(""),
    }
}

pub fn codex_identity(contents: &str) -> Option<JsValue> {
    let auth = json_parse(contents).ok()?;
    let mode = auth.get("auth_mode");
    if truthy_opt(mode) && mode != Some(&JsValue::from("chatgpt")) {
        return None;
    }
    let tokens = auth.get("tokens")?;
    let access = trimmed(tokens.get("access_token"))?;
    let account = trimmed(tokens.get("account_id"))?;
    let token = tokens
        .get("id_token")
        .filter(|v| crate::js::truthy(v))
        .map(js_to_string)
        .unwrap_or(access);
    Some(JsValue::object(vec![
        ("accountId", JsValue::String(account)),
        ("email", jwt_email(&token)),
    ]))
}
