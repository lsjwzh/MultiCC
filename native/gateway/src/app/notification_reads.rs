//! Notification settings and device summaries owned by the standalone gateway.
use std::collections::HashSet;
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};

use axum::{body::Body, http::Response};
use multicc_core::js::serde::truthy;
use multicc_core::js::string::{js_trim, utf16_len};
use serde_json::{json, Value};
use url::Url;

use super::{express, host_read, App};
use express::RequestCtx;
use multicc_core::{dotenv, notify_settings, provider_store, state_file};

#[derive(Clone)]
pub(super) struct Destinations {
    pub(super) bark: String,
    pub(super) webhook: String,
}

pub(super) struct Config {
    current: RwLock<Destinations>,
    writes: Mutex<()>,
}

impl Config {
    pub(super) fn from_env() -> Self {
        Self {
            writes: Mutex::new(()),
            current: RwLock::new(Destinations {
                bark: std::env::var("BARK_URL").unwrap_or_default(),
                webhook: std::env::var("WEBHOOK_URL").unwrap_or_default(),
            }),
        }
    }

    pub(super) fn snapshot(&self) -> Destinations {
        self.current.read().unwrap().clone()
    }
}

pub(super) fn normalize_bark_url(raw: &str) -> Option<Url> {
    let trimmed = js_trim(raw);
    let mut url = Url::parse(trimmed).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || utf16_len(raw) > 2048
        || trimmed
            .chars()
            .any(|c| c == '•' || c == '\u{feff}' || c.is_whitespace())
    {
        return None;
    }
    let mut parts = url.path_segments()?.filter(|part| !part.is_empty());
    let first = parts.next()?;
    if first.eq_ignore_ascii_case("YOUR_KEY") || first.eq_ignore_ascii_case("yourkey") {
        return None;
    }
    let path = if url.host_str() == Some("api.day.app") {
        first.to_owned()
    } else {
        std::iter::once(first)
            .chain(parts)
            .collect::<Vec<_>>()
            .join("/")
    };
    url.set_path(&path);
    url.set_query(None);
    url.set_fragment(None);
    Some(url)
}

fn canonical_bark_url(raw: &str) -> Option<Url> {
    normalize_bark_url(raw).filter(|url| url.as_str().trim_end_matches('/') == raw)
}

fn public_devices(state: &Value, legacy_url: &str) -> Option<Vec<Value>> {
    let devices = state.get("devices")?.as_array()?;
    let legacy = state.get("legacy")?;
    if state["version"].as_f64() != Some(1.0)
        || devices.len() > 20
        || !(legacy.is_object() || legacy.is_array())
    {
        return None;
    }
    let mut rows = Vec::new();
    if !legacy_url.is_empty() && !truthy(&legacy["removed"]) {
        let name = if truthy(&legacy["name"]) {
            legacy["name"].clone()
        } else {
            json!("原有手机")
        };
        let origin = Url::parse(legacy_url)
            .ok()
            .map(|u| u.origin().ascii_serialization())
            .unwrap_or_default();
        rows.push(
            json!({"id":"legacy", "name": name, "enabled": legacy["enabled"] != false,
            "legacy":true, "origin":origin}),
        );
    }
    let mut seen = HashSet::new();
    for device in devices {
        let id = device["id"].as_str()?;
        let name = device["name"].as_str()?;
        if id == "legacy"
            || !seen.insert(id)
            || name.is_empty()
            || js_trim(name) != name
            || utf16_len(name) > 60
        {
            return None;
        }
        let url = canonical_bark_url(device["url"].as_str()?)?;
        rows.push(
            json!({"id":id, "name":name, "enabled":device["enabled"].as_bool()?,
            "legacy":truthy(&device["legacy"]), "origin":url.origin().ascii_serialization()}),
        );
    }
    Some(rows)
}

async fn bark_state(root: &Path) -> Option<Value> {
    let state = match tokio::fs::read(root.join("bark-devices.json")).await {
        Ok(bytes) => serde_json::from_slice(&bytes).ok()?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            json!({"version":1,"devices":[],"legacy":{}})
        }
        Err(_) => return None,
    };
    Some(state)
}

pub(super) async fn devices(root: &Path, legacy_url: &str) -> Option<Vec<Value>> {
    public_devices(&bark_state(root).await?, legacy_url)
}

pub(super) async fn bark_addresses(root: &Path, legacy_url: &str) -> Option<Vec<Url>> {
    let state = bark_state(root).await?;
    let devices = public_devices(&state, legacy_url)?;
    let mut urls = Vec::new();
    for row in devices.iter().filter(|row| row["enabled"] == true) {
        let raw = if row["id"] == "legacy" {
            Some(legacy_url)
        } else {
            state["devices"]
                .as_array()?
                .iter()
                .find(|device| device["id"] == row["id"])
                .and_then(|device| device["url"].as_str())
        };
        if let Some(url) = raw.and_then(|raw| Url::parse(raw).ok()).filter(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.username().is_empty()
                && url.password().is_none()
        }) {
            urls.push(url);
        }
    }
    Some(urls)
}

pub async fn bark_list(app: &App, ctx: &RequestCtx) -> Response<Body> {
    match devices(&app.data_root, &app.notifications.snapshot().bark).await {
        Some(rows) => express::json(
            ctx,
            200,
            &multicc_core::push_routes::bark_devices_body(&Value::Array(rows)),
            &[],
        ),
        None => express::json(ctx, 503, &json!({"error":"bark_storage_unavailable"}), &[]),
    }
}

fn read_bark_state_sync(file: &Path) -> Option<Value> {
    match std::fs::read(file) {
        Ok(bytes) => serde_json::from_slice(&bytes).ok(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            Some(json!({"version":1,"devices":[],"legacy":{}}))
        }
        Err(_) => None,
    }
}

fn validate_device_name(value: Option<&Value>) -> Result<String, (u16, &'static str)> {
    let Some(raw) = value.and_then(Value::as_str) else {
        return Err((400, "invalid_device_name"));
    };
    let trimmed = js_trim(raw);
    if trimmed.is_empty() || utf16_len(trimmed) > 60 {
        return Err((400, "invalid_device_name"));
    }
    Ok(trimmed.to_owned())
}

fn mutate_bark_devices(
    root: &Path,
    legacy_url: &str,
    body: &Value,
) -> Result<(u16, Value), (u16, &'static str)> {
    let file = root.join("bark-devices.json");
    let _lock = provider_store::lock(&file).map_err(|_| (503, "bark_storage_unavailable"))?;
    let mut state = read_bark_state_sync(&file).ok_or((503, "bark_storage_unavailable"))?;
    let current_rows =
        public_devices(&state, legacy_url).ok_or((503, "bark_storage_unavailable"))?;
    let action = body["action"].as_str().unwrap_or_default();
    match action {
        "add" => {
            let raw_url = body["url"].as_str().ok_or((400, "invalid_bark_address"))?;
            let normalized = normalize_bark_url(raw_url).ok_or((400, "invalid_bark_address"))?;
            let canonical = normalized.as_str().trim_end_matches('/').to_owned();
            let name = validate_device_name(body.get("name"))?;
            let duplicate_legacy = !legacy_url.is_empty()
                && !truthy(&state["legacy"]["removed"])
                && normalize_bark_url(legacy_url)
                    .is_some_and(|u| u.as_str().trim_end_matches('/') == canonical);
            let duplicate_device = state["devices"].as_array().is_some_and(|items| {
                items.iter().any(|d| {
                    d["url"]
                        .as_str()
                        .and_then(normalize_bark_url)
                        .is_some_and(|u| u.as_str().trim_end_matches('/') == canonical)
                })
            });
            if duplicate_legacy || duplicate_device {
                return Err((409, "device_already_added"));
            }
            if current_rows.len() >= 20 {
                return Err((400, "device_limit_reached"));
            }
            let id = multicc_core::random_id::random_uuid_v4()
                .map_err(|_| (503, "bark_storage_unavailable"))?;
            state["devices"]
                .as_array_mut()
                .ok_or((503, "bark_storage_unavailable"))?
                .push(json!({"id": id, "name": name, "url": canonical, "enabled": true}));
            state_file::write_json_atomic(&file, &state)
                .map_err(|_| (503, "bark_storage_unavailable"))?;
            let updated =
                public_devices(&state, legacy_url).ok_or((503, "bark_storage_unavailable"))?;
            Ok((200, json!({"ok": true, "id": id, "devices": updated})))
        }
        "update" => {
            let id = body["id"].as_str().ok_or((404, "device_not_found"))?;
            if !current_rows.iter().any(|row| row["id"] == id) {
                return Err((404, "device_not_found"));
            }
            let obj = body.as_object();
            let next_name = if obj.is_some_and(|m| m.contains_key("name")) {
                Some(validate_device_name(body.get("name"))?)
            } else {
                None
            };
            let next_enabled = if obj.is_some_and(|m| m.contains_key("enabled")) {
                Some(body["enabled"].as_bool().ok_or((400, "invalid_enabled"))?)
            } else {
                None
            };
            if id == "legacy" {
                if !state["legacy"].is_object() {
                    state["legacy"] = json!({});
                }
                if let Some(name) = next_name {
                    state["legacy"]["name"] = json!(name);
                }
                if let Some(enabled) = next_enabled {
                    state["legacy"]["enabled"] = json!(enabled);
                }
            } else if let Some(device) = state["devices"]
                .as_array_mut()
                .and_then(|items| items.iter_mut().find(|d| d["id"] == id))
            {
                if let Some(name) = next_name {
                    device["name"] = json!(name);
                }
                if let Some(enabled) = next_enabled {
                    device["enabled"] = json!(enabled);
                }
            }
            state_file::write_json_atomic(&file, &state)
                .map_err(|_| (503, "bark_storage_unavailable"))?;
            let updated =
                public_devices(&state, legacy_url).ok_or((503, "bark_storage_unavailable"))?;
            Ok((200, json!({"ok": true, "devices": updated})))
        }
        "remove" => {
            let id = body["id"].as_str().ok_or((404, "device_not_found"))?;
            if !current_rows.iter().any(|row| row["id"] == id) {
                return Err((404, "device_not_found"));
            }
            if id == "legacy" {
                if !state["legacy"].is_object() {
                    state["legacy"] = json!({});
                }
                state["legacy"]["removed"] = json!(true);
            } else if let Some(items) = state["devices"].as_array_mut() {
                items.retain(|d| d["id"] != id);
            }
            state_file::write_json_atomic(&file, &state)
                .map_err(|_| (503, "bark_storage_unavailable"))?;
            let updated =
                public_devices(&state, legacy_url).ok_or((503, "bark_storage_unavailable"))?;
            Ok((200, json!({"ok": true, "devices": updated})))
        }
        _ => Err((400, "invalid_action")),
    }
}

pub async fn bark_action(app: &App, ctx: &RequestCtx, body: &Value) -> Response<Body> {
    if multicc_core::push_routes::invalid_bark_action(body) {
        return express::json(
            ctx,
            400,
            &multicc_core::push_routes::invalid_action_body(),
            &[],
        );
    }
    let legacy_url = app.notifications.snapshot().bark;
    if body["action"] == "test" {
        let Some(id) = body["id"].as_str().filter(|s| !s.is_empty()) else {
            return express::json(ctx, 404, &json!({"error":"device_not_found"}), &[]);
        };
        let Some(state) = bark_state(&app.data_root).await else {
            return express::json(ctx, 503, &json!({"error":"bark_storage_unavailable"}), &[]);
        };
        let Some(rows) = public_devices(&state, &legacy_url) else {
            return express::json(ctx, 503, &json!({"error":"bark_storage_unavailable"}), &[]);
        };
        if !rows.iter().any(|row| row["id"] == id) {
            return express::json(ctx, 404, &json!({"error":"device_not_found"}), &[]);
        }
        let raw_url = if id == "legacy" {
            Some(legacy_url.as_str())
        } else {
            state["devices"]
                .as_array()
                .and_then(|items| items.iter().find(|d| d["id"] == id))
                .and_then(|d| d["url"].as_str())
        };
        let Some(url) = raw_url.and_then(normalize_bark_url) else {
            return express::json(
                ctx,
                502,
                &json!({
                    "ok": false,
                    "accepted": 0,
                    "results": [{"id": id, "ok": false, "error": "invalid_bark_address"}],
                    "error": "bark_test_failed",
                }),
                &[],
            );
        };
        let result = super::web_push::bark_single(
            app,
            url,
            "MultiCC 测试提醒",
            "收到这条通知，说明这台手机可以接收 MultiCC 提醒。",
            "",
        )
        .await;
        return match result {
            Ok(()) => express::json(
                ctx,
                200,
                &json!({"ok": true, "accepted": 1, "results": [{"id": id, "ok": true}]}),
                &[],
            ),
            Err(err) => express::json(
                ctx,
                502,
                &json!({
                    "ok": false,
                    "accepted": 0,
                    "results": [{"id": id, "ok": false, "error": err}],
                    "error": "bark_test_failed",
                }),
                &[],
            ),
        };
    }
    let root = app.data_root.clone();
    let payload = body.clone();
    match tokio::task::spawn_blocking(move || mutate_bark_devices(&root, &legacy_url, &payload))
        .await
    {
        Ok(Ok((status, value))) => express::json(ctx, status, &value, &[]),
        Ok(Err((status, code))) => express::json(ctx, status, &json!({"error": code}), &[]),
        Err(_) => express::json(ctx, 500, &json!({"error":"push request failed"}), &[]),
    }
}

pub async fn settings(app: &App, ctx: &RequestCtx) -> Response<Body> {
    let Destinations { bark, webhook } = app.notifications.snapshot();
    match devices(&app.data_root, &bark).await {
        Some(rows) => {
            let enabled = rows.iter().any(|v| v["enabled"] == true);
            host_read::notify(
                ctx,
                Some(
                    &json!({"barkUrl":bark,"hasBark":enabled,"barkDevices":rows,"webhookUrl":webhook}),
                ),
            )
        }
        None => host_read::internal_from_answer(
            ctx,
            &json!({"status":503, "code":"bark_storage_unavailable"}),
        ),
    }
}

fn valid_url(value: &str) -> bool {
    value.is_empty()
        || (utf16_len(value) <= 2048
            && !value.contains(['\r', '\n', '\0'])
            && Url::parse(value)
                .is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.has_host()))
}

pub(super) fn persist_env(file: &Path, entries: &[(&str, &str)]) -> io::Result<()> {
    // VAPID provisioning writes this file under the same cross-process lock.
    let _guard = provider_store::lock(file).map_err(io::Error::other)?;
    let current = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let mut lines = Vec::new();
    let mut written = HashSet::new();
    for line in current.lines().filter(|l| !js_trim(l).is_empty()) {
        if let Some((key, value)) = dotenv::parse_line(line)
            .and_then(|(name, _)| entries.iter().find(|(key, _)| *key == name))
        {
            lines.push(format!("{key}={value}"));
            written.insert(*key);
        } else {
            lines.push(line.to_owned());
        }
    }
    for (key, value) in entries {
        if !written.contains(key) {
            lines.push(format!("{key}={value}"));
        }
    }
    state_file::write_text_atomic(
        file,
        &(lines.join("\n") + "\n"),
        state_file::FILE_MODE,
        state_file::DIR_MODE,
    )
}

pub(super) async fn save(app: &Arc<App>, ctx: &RequestCtx, body: Value) -> Response<Body> {
    let app = Arc::clone(app);
    let result = tokio::task::spawn_blocking(move || -> io::Result<bool> {
        // The write and in-memory publication complete even if the client disconnects.
        let _write = app.notifications.writes.lock().unwrap();
        let mut next = app.notifications.snapshot();
        let mut entries = Vec::new();
        for (name, key, target) in [
            ("barkUrl", "BARK_URL", &mut next.bark),
            ("webhookUrl", "WEBHOOK_URL", &mut next.webhook),
        ] {
            let Some(value) = body[name].as_str() else {
                continue;
            };
            if notify_settings::is_current_placeholder(value, Some(target), !target.is_empty()) {
                continue;
            }
            if !valid_url(value) {
                return Ok(false);
            }
            entries.push((key, value));
            *target = value.to_owned();
        }
        if !entries.is_empty() {
            persist_env(&dotenv::config_path(&app.package_root), &entries)?;
            *app.notifications.current.write().unwrap() = next;
        }
        Ok(true)
    })
    .await;
    match result {
        Ok(Ok(true)) => express::json(ctx, 200, &json!({"ok":true}), &[]),
        Ok(Ok(false)) => express::json(
            ctx,
            400,
            &json!({"error":"notification URL must be http(s) and at most 2048 characters"}),
            &[],
        ),
        _ => express::error(ctx, 500, "notification settings persistence failed"),
    }
}
