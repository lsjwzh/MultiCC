//! Secrets vault routes retired from `src/secrets-vault.js` `mount()`:
//!
//! * `GET/HEAD /api/secrets`
//! * `POST /api/secrets`
//! * `POST /api/secrets/:name/rename`
//! * `DELETE /api/secrets/:name`
//! * `GET/HEAD /api/secrets/:name/value`
//!
//! The standalone gateway uses the shared native vault owner. The host adapter
//! remains for compatibility mode, whose child still owns its live vault.

use axum::body::Body;
use axum::http::{Method, Response};
use multicc_core::{
    js::{
        self,
        string::{js_trim, utf16_len},
        JsString, JsValue as V,
    },
    vault_store::{AuditContext, FileVault, Upsert, VaultError},
};
use serde_json::{json, Value};

use crate::app::express::{self, RequestCtx};
use crate::app::{App, Route};

/// `NAME_RULE` in src/secrets-vault.js: the one 400 message a bad new name
/// gets, on create and on rename.
use multicc_core::vault_store::{valid_name as is_name, NAME_RULE};

/// `MAX_VALUE_LENGTH`: compared with JS `value.length`, i.e. UTF-16 code units.
pub const MAX_VALUE_LENGTH: usize = 64 * 1024;

/// The entry cap shared by the standalone and compatibility vaults.
pub const MAX_ENTRIES: usize = multicc_core::vault_store::MAX_ENTRIES;

/// The store trims and cuts a description to this many UTF-16 units.
pub const MAX_DESCRIPTION: usize = 500;

/// Express matched route literals case-insensitively and parameters exactly as
/// written; the two shapes after `/api/secrets`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    /// `/api/secrets`
    Collection,
    /// `/api/secrets/:name`
    Item,
    /// `/api/secrets/:name/rename`
    Rename,
    /// `/api/secrets/:name/value`
    Value,
}

/// `decodeURIComponent`, falling back to the literal text on a malformed
/// escape (the same convention as the other native routes).
fn decode(raw: &str) -> String {
    super::download::decode_uri_component(raw).unwrap_or_else(|| raw.to_string())
}

/// The shape Express matched for `path`: exact lowercase `/api/` prefix, one
/// optional trailing slash (strict routing off), case-insensitive literals and
/// a parameter that keeps its raw case.
fn shape(path: &str) -> Option<Shape> {
    let rest = path.strip_prefix("/api/")?;
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    let mut segments = rest.split('/');
    if !segments.next()?.eq_ignore_ascii_case("secrets") {
        return None;
    }
    let Some(name) = segments.next() else {
        return Some(Shape::Collection);
    };
    if name.is_empty() {
        return None;
    }
    let Some(suffix) = segments.next() else {
        return Some(Shape::Item);
    };
    if segments.next().is_some() {
        return None;
    }
    if suffix.eq_ignore_ascii_case("rename") {
        Some(Shape::Rename)
    } else if suffix.eq_ignore_ascii_case("value") {
        Some(Shape::Value)
    } else {
        None
    }
}

/// The `:name` of a `/:name…` path, percent-decoded and trimmed. `None` when
/// the path does not carry one (the caller only reaches here with a claimed
/// shape).
pub fn path_name(path: &str) -> Option<String> {
    let rest = path.strip_prefix("/api/")?;
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    let raw = rest.split('/').nth(1)?;
    if raw.is_empty() {
        return None;
    }
    Some(js_trim(&decode(raw)).to_string())
}

/// `LEGACY_NAME_RE = /^[A-Za-z0-9_.-]{1,64}$/`: lookup names may still be the
/// pre-tightening entries, which is what keeps them readable and deletable.
use multicc_core::vault_metadata::legacy_name as is_legacy_name;

pub fn claim(method: &Method, path: &str) -> Option<Route> {
    match (shape(path)?, method.as_str()) {
        (Shape::Collection, "GET" | "HEAD") => Some(Route::SecretsList),
        (Shape::Collection, "POST") => Some(Route::SecretsCreate),
        // Express collects every method registered on the path: GET,HEAD from
        // the list route, then POST.
        (Shape::Collection, "OPTIONS") => Some(Route::SecretsOptionsCollection),
        (Shape::Item, "DELETE") => Some(Route::SecretsDelete),
        (Shape::Item, "OPTIONS") => Some(Route::SecretsOptionsItem),
        (Shape::Rename, "POST") => Some(Route::SecretsRename),
        (Shape::Rename, "OPTIONS") => Some(Route::SecretsOptionsRename),
        (Shape::Value, "GET" | "HEAD") => Some(Route::SecretsReveal),
        (Shape::Value, "OPTIONS") => Some(Route::SecretsOptionsValue),
        _ => None,
    }
}

fn unavailable(ctx: &RequestCtx) -> Response<Body> {
    express::json(
        ctx,
        503,
        &json!({
            "error": "secrets vault interface is not ready",
            "code": "rust_backend_unavailable",
        }),
        &[],
    )
}

fn not_found(ctx: &RequestCtx) -> Response<Body> {
    express::json(ctx, 404, &json!({ "error": "entry not found" }), &[])
}

/// `typeof value !== 'string' || !value || value.length > MAX_VALUE_LENGTH`.
fn value_error(ctx: &RequestCtx) -> Response<Body> {
    express::json(
        ctx,
        400,
        &json!({
            "error": format!(
                "value is required and cannot exceed {MAX_VALUE_LENGTH} characters"
            ),
        }),
        &[],
    )
}

const HTTP_AUDIT: AuditContext<'static> = AuditContext {
    source: "http",
    session_id: None,
    turn_id: None,
    task_id: None,
};

fn entry_answer(entry: V) -> V {
    V::object(vec![("ok", V::Bool(true)), ("entry", entry)])
}

async fn native(
    app: &App,
    ctx: &RequestCtx,
    call: impl FnOnce(&FileVault) -> Result<(u16, V), VaultError> + Send + 'static,
) -> Response<Body> {
    let Some(vault) = app.auth.local_vault() else {
        return unavailable(ctx);
    };
    let result = tokio::task::spawn_blocking(move || {
        let (status, reply) = call(&vault)?;
        let bytes = js::json_stringify(&reply)
            .ok_or(VaultError::Unavailable)?
            .into_bytes();
        Ok::<_, VaultError>((status, bytes))
    })
    .await;
    match result {
        Ok(Ok((status, bytes))) => {
            express::send(ctx, status, "application/json; charset=utf-8", bytes, &[])
        }
        Ok(Err(VaultError::Missing)) => not_found(ctx),
        Ok(Err(VaultError::Full)) => {
            express::json(ctx, 409, &json!({"error": "vault is full"}), &[])
        }
        Ok(Err(VaultError::Exists)) => express::json(
            ctx,
            409,
            &json!({"error": "target name already exists"}),
            &[],
        ),
        Ok(Err(VaultError::InvalidName)) => {
            express::json(ctx, 400, &json!({"error": NAME_RULE}), &[])
        }
        Ok(Err(VaultError::InvalidValue)) => value_error(ctx),
        _ => unavailable(ctx),
    }
}

/// Shared audited lookup for the provider routing test and live classifier.
pub(crate) async fn read_key(
    app: &App,
    name: &str,
    source: &'static str,
    session_id: Option<&str>,
) -> Option<String> {
    let vault = app.auth.local_vault()?;
    let name = name.to_owned();
    let session_id = session_id.map(str::to_owned);
    tokio::task::spawn_blocking(move || {
        let context = AuditContext {
            source,
            session_id: session_id.as_deref(),
            ..HTTP_AUDIT
        };
        let value = vault.reveal(context, &name).ok()?;
        let value = value.to_string_lossy();
        let value = value.trim();
        (!value.is_empty()).then(|| value.to_owned())
    })
    .await
    .ok()
    .flatten()
}

/// The trimmed, legacy-valid `:name` of a claimed `/:name…` path.
fn lookup_name(ctx: &RequestCtx) -> Option<String> {
    let name = path_name(&ctx.path)?;
    is_legacy_name(&name).then_some(name)
}

/// `GET|HEAD /api/secrets`: the metadata-only projection, sorted by the store.
pub async fn list(app: &App, ctx: &RequestCtx) -> Response<Body> {
    native(app, ctx, |vault| Ok((200, vault.list(HTTP_AUDIT)?))).await
}

/// `POST /api/secrets`: 201 when the name is new, 200 when it updated an
/// existing entry.
pub async fn create(app: &App, ctx: &RequestCtx, body: &Value) -> Response<Body> {
    // `req.body || {}`: a JSON array or scalar body has no fields either.
    let object = body.as_object();
    let name = match object.and_then(|object| object.get("name")) {
        Some(Value::String(text)) => js_trim(text).to_string(),
        _ => String::new(),
    };
    if !is_name(&name) {
        return express::json(ctx, 400, &json!({ "error": NAME_RULE }), &[]);
    }
    let value = match object.and_then(|object| object.get("value")) {
        Some(Value::String(text)) => text,
        _ => return value_error(ctx),
    };
    if value.is_empty() || utf16_len(value) > MAX_VALUE_LENGTH {
        return value_error(ctx);
    }
    // `body.source === 'agent' ? 'agent' : 'user'`: strict string equality.
    let source = match object.and_then(|object| object.get("source")) {
        Some(Value::String(text)) if text == "agent" => "agent",
        _ => "user",
    };
    let value = JsString::from(value.as_str());
    let description = body["description"].as_str().map(JsString::from);
    let session = body.get("sessionId").filter(|id| js::serde::truthy(id));
    let updated_by = session.map(|id| JsString::from(js::serde::js_string(id)));
    let session_id = session.and_then(Value::as_str).map(str::to_owned);
    native(app, ctx, move |vault| {
        let audit = AuditContext {
            session_id: session_id.as_deref(),
            ..HTTP_AUDIT
        };
        let (entry, created) = vault.upsert(
            audit,
            Upsert {
                name: &name,
                value: &value,
                description: description.as_ref(),
                source,
                updated_by: updated_by.as_ref(),
            },
        )?;
        Ok((if created { 201 } else { 200 }, entry_answer(entry)))
    })
    .await
}

/// `POST /api/secrets/:name/rename`: the old name only has to exist (legacy
/// names included), the new one has to be a legal env var identifier.
pub async fn rename(app: &App, ctx: &RequestCtx, body: &Value) -> Response<Body> {
    let Some(name) = lookup_name(ctx) else {
        return not_found(ctx);
    };
    let to = match body.as_object().and_then(|object| object.get("to")) {
        Some(Value::String(text)) => js_trim(text).to_string(),
        _ => String::new(),
    };
    if !is_name(&to) {
        return express::json(ctx, 400, &json!({ "error": NAME_RULE }), &[]);
    }
    native(app, ctx, move |vault| {
        let entry = vault.rename(HTTP_AUDIT, &name, &to)?;
        Ok((200, entry_answer(entry)))
    })
    .await
}

/// `DELETE /api/secrets/:name`.
pub async fn remove(app: &App, ctx: &RequestCtx) -> Response<Body> {
    let Some(name) = lookup_name(ctx) else {
        return not_found(ctx);
    };
    native(app, ctx, move |vault| {
        vault.remove(HTTP_AUDIT, &name)?;
        Ok((200, V::object(vec![("ok", V::Bool(true))])))
    })
    .await
}

/// `GET|HEAD /api/secrets/:name/value`: the panel's reveal action. The value
/// is never logged or placed in an error.
pub async fn reveal(app: &App, ctx: &RequestCtx) -> Response<Body> {
    let Some(name) = lookup_name(ctx) else {
        return not_found(ctx);
    };
    native(app, ctx, move |vault| {
        let value = vault.reveal(HTTP_AUDIT, &name)?;
        Ok((
            200,
            V::object(vec![
                ("ok", V::Bool(true)),
                ("name", V::from(name)),
                ("value", V::String(value)),
            ]),
        ))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_the_two_node_patterns() {
        assert!(is_name("A"));
        assert!(is_name("_x9"));
        assert!(!is_name(""));
        assert!(!is_name("9x"));
        assert!(!is_name("has-dash"));
        assert!(!is_name(&"a".repeat(65)));
        assert!(is_name(&"a".repeat(64)));
        assert!(!is_name("naïve"));

        assert!(is_legacy_name("a.b-c_d"));
        assert!(is_legacy_name(".hidden"));
        assert!(!is_legacy_name("has space"));
        assert!(!is_legacy_name(&"a".repeat(65)));
    }

    #[test]
    fn path_names_decode_and_trim() {
        assert_eq!(
            path_name("/api/secrets/%20API_KEY%20"),
            Some("API_KEY".to_string())
        );
        assert_eq!(
            path_name("/api/Secrets/MiXeD/value"),
            Some("MiXeD".to_string())
        );
        assert_eq!(path_name("/api/secrets"), None);
        assert_eq!(path_name("/api/secrets/"), None);
    }
}
