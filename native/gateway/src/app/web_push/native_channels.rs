//! Pure-Rust persistent stores and RPC dispatch for plugin channel
//! subscriptions (`channel-subscriptions.json`) and FCM device tokens
//! (`fcm-tokens.json`) when running without Node.
use std::{collections::HashSet, fs, io, path::Path, time::Duration};

use axum::{body::Body, http::Response};
use futures_util::{stream, StreamExt};
use multicc_core::{
    js::JsString, provider_store, push_routes as dto, random_id::random_uuid_v4, state_file,
};
use serde_json::{json, Value};

use crate::app::{
    express::{self, RequestCtx},
    notification_reads, now_ms, App,
};

const MAX_CHANNEL_SUBSCRIPTIONS: usize = 50;
const MAX_FCM_DEVICES: usize = 100;
const FCM_MAX_AGE_MS: i64 = 45 * 86_400_000;
const CHANNEL_DELIVER_TIMEOUT: Duration = Duration::from_secs(5);
const CHANNEL_TARGETS_TIMEOUT: Duration = Duration::from_secs(3);

// ── FCM devices (`fcm-tokens.json`) ─────────────────────────────────────────

enum FcmStoreState {
    Loaded(Vec<Value>),
    Unreadable,
}

fn read_fcm_store(file: &Path) -> FcmStoreState {
    let bytes = match fs::read(file) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return FcmStoreState::Loaded(Vec::new());
        }
        Err(_) => return FcmStoreState::Unreadable,
    };
    let Ok(doc) = serde_json::from_slice::<Value>(&bytes) else {
        return FcmStoreState::Unreadable;
    };
    if doc["version"] != 1 {
        return FcmStoreState::Unreadable;
    }
    let Some(items) = doc["devices"].as_array() else {
        return FcmStoreState::Unreadable;
    };
    let devices = items
        .iter()
        .filter(|row| {
            dto::valid_fcm_id(&row["id"])
                && dto::valid_fcm_id(&row["binding"])
                && dto::valid_fcm_token(&row["token"])
                && row["updatedAt"].as_i64().is_some()
        })
        .cloned()
        .collect();
    FcmStoreState::Loaded(devices)
}

fn active_fcm_devices(devices: &[Value], now: i64) -> Vec<Value> {
    devices
        .iter()
        .filter(|row| {
            row["updatedAt"]
                .as_i64()
                .is_some_and(|updated| now.saturating_sub(updated) < FCM_MAX_AGE_MS)
        })
        .cloned()
        .collect()
}

pub(crate) fn fcm_active_count(root: &Path) -> usize {
    let file = root.join("fcm-tokens.json");
    match read_fcm_store(&file) {
        FcmStoreState::Loaded(devices) => active_fcm_devices(&devices, now_ms()).len(),
        FcmStoreState::Unreadable => 0,
    }
}

pub(super) fn load_active_fcm_devices(root: &Path) -> Result<Vec<Value>, ()> {
    let file = root.join("fcm-tokens.json");
    match read_fcm_store(&file) {
        FcmStoreState::Loaded(devices) => Ok(active_fcm_devices(&devices, now_ms())),
        FcmStoreState::Unreadable => Err(()),
    }
}

pub(super) fn prune_fcm_devices(root: &Path, stale: &[(String, String, String)]) -> io::Result<()> {
    if stale.is_empty() {
        return Ok(());
    }
    let file = root.join("fcm-tokens.json");
    let _lock = provider_store::lock(&file).map_err(io::Error::other)?;
    let FcmStoreState::Loaded(existing) = read_fcm_store(&file) else {
        return Err(io::Error::other("fcm store unreadable"));
    };
    let before = existing.len();
    // Only remove exact (id, binding, token) tuples so a concurrent token
    // refresh registered while sends were in flight is preserved.
    let next: Vec<Value> = existing
        .into_iter()
        .filter(|row| {
            let id = row["id"].as_str().unwrap_or_default();
            let binding = row["binding"].as_str().unwrap_or_default();
            let token = row["token"].as_str().unwrap_or_default();
            !stale.iter().any(|(s_id, s_binding, s_token)| {
                s_id == id && s_binding == binding && s_token == token
            })
        })
        .collect();
    if next.len() != before {
        state_file::write_json_atomic(&file, &json!({"version": 1, "devices": next}))?;
    }
    Ok(())
}

pub(crate) async fn fcm_status(app: &App, ctx: &RequestCtx) -> Response<Body> {
    let file = app.data_root.join("fcm-tokens.json");
    let configured = app.push_delivery.fcm.is_configured();
    let result = tokio::task::spawn_blocking(move || match read_fcm_store(&file) {
        FcmStoreState::Loaded(devices) => {
            (true, active_fcm_devices(&devices, now_ms()).len() as i64)
        }
        FcmStoreState::Unreadable => (false, 0),
    })
    .await;
    match result {
        Ok((storage_available, devices)) => express::json(
            ctx,
            200,
            &dto::fcm_status_body(configured, devices, storage_available),
            &[],
        ),
        Err(_) => express::json(ctx, 500, &json!({"error": "push request failed"}), &[]),
    }
}

pub(crate) async fn fcm_register(app: &App, ctx: &RequestCtx, body: &Value) -> Response<Body> {
    if dto::invalid_fcm_register(body) {
        return express::json(ctx, 400, &dto::invalid_fcm_device_reply(), &[]);
    }
    let configured_project = app.push_delivery.fcm.project_id().map(str::to_owned);
    if let (Some(expected), Some(given)) = (
        configured_project.as_deref(),
        body.get("projectId").and_then(Value::as_str),
    ) {
        if given != expected {
            return express::json(
                ctx,
                409,
                &json!({"status": 409, "error": "FCM_PROJECT_MISMATCH"}),
                &[],
            );
        }
    }
    let file = app.data_root.join("fcm-tokens.json");
    let body = body.clone();
    let result = tokio::task::spawn_blocking(move || -> (u16, Value) {
        let Ok(_lock) = provider_store::lock(&file) else {
            return (
                503,
                json!({"status": 503, "error": "FCM_STORAGE_UNAVAILABLE"}),
            );
        };
        let FcmStoreState::Loaded(existing) = read_fcm_store(&file) else {
            return (
                503,
                json!({"status": 503, "error": "FCM_STORAGE_UNAVAILABLE"}),
            );
        };
        let now = now_ms();
        let id = body["id"].as_str().unwrap_or_default();
        let binding = body["binding"].as_str().unwrap_or_default();
        let token = body["token"].as_str().unwrap_or_default();
        let locale = if body["locale"] == "en" { "en" } else { "zh" };
        let mut next: Vec<Value> = active_fcm_devices(&existing, now)
            .into_iter()
            .filter(|row| row["id"] != id && row["token"] != token)
            .collect();
        if next.len() >= MAX_FCM_DEVICES {
            return (409, json!({"status": 409, "error": "FCM_DEVICE_LIMIT"}));
        }
        let mut entry = json!({
            "id": id,
            "binding": binding,
            "token": token,
            "locale": locale,
            "updatedAt": now,
        });
        if let Some(project_id) = body.get("projectId").and_then(Value::as_str) {
            entry["projectId"] = json!(project_id);
        }
        next.push(entry);
        let doc = json!({"version": 1, "devices": next});
        if state_file::write_json_atomic(&file, &doc).is_err() {
            return (
                503,
                json!({"status": 503, "error": "FCM_STORAGE_UNAVAILABLE"}),
            );
        }
        (200, json!({"status": 200, "ok": true}))
    })
    .await;
    match result {
        Ok((status, reply)) => express::json(ctx, status, &reply, &[]),
        Err(_) => express::json(ctx, 500, &json!({"error": "push request failed"}), &[]),
    }
}

pub(crate) async fn fcm_remove(app: &App, ctx: &RequestCtx, body: &Value) -> Response<Body> {
    if dto::invalid_fcm_id(body) {
        return express::json(ctx, 400, &dto::invalid_fcm_device_reply(), &[]);
    }
    if let Some(binding) = body.get("binding").filter(|v| !v.is_null()) {
        if !dto::valid_fcm_id(binding) {
            return express::json(ctx, 400, &dto::invalid_fcm_device_reply(), &[]);
        }
    }
    let file = app.data_root.join("fcm-tokens.json");
    let body = body.clone();
    let result = tokio::task::spawn_blocking(move || -> (u16, Value) {
        let Ok(_lock) = provider_store::lock(&file) else {
            return (
                503,
                json!({"status": 503, "error": "FCM_STORAGE_UNAVAILABLE"}),
            );
        };
        let FcmStoreState::Loaded(existing) = read_fcm_store(&file) else {
            return (
                503,
                json!({"status": 503, "error": "FCM_STORAGE_UNAVAILABLE"}),
            );
        };
        let id = body["id"].as_str().unwrap_or_default();
        let binding = body.get("binding").and_then(Value::as_str);
        let next: Vec<Value> = existing
            .into_iter()
            .filter(|row| {
                if row["id"] != id {
                    return true;
                }
                match binding {
                    Some(b) => row["binding"] != b,
                    None => false,
                }
            })
            .collect();
        let doc = json!({"version": 1, "devices": next});
        if state_file::write_json_atomic(&file, &doc).is_err() {
            return (
                503,
                json!({"status": 503, "error": "FCM_STORAGE_UNAVAILABLE"}),
            );
        }
        (200, json!({"status": 200, "ok": true}))
    })
    .await;
    match result {
        Ok((status, reply)) => express::json(ctx, status, &reply, &[]),
        Err(_) => express::json(ctx, 500, &json!({"error": "push request failed"}), &[]),
    }
}

pub(crate) async fn fcm_test(app: &App, ctx: &RequestCtx, body: &Value) -> Response<Body> {
    if dto::invalid_fcm_id(body) {
        return express::json(ctx, 400, &dto::invalid_fcm_test_body(), &[]);
    }
    let root = app.data_root.clone();
    let target_id = body["id"].as_str().unwrap_or_default().to_owned();
    let loaded = tokio::task::spawn_blocking(move || {
        let active = load_active_fcm_devices(&root)?;
        Ok::<Option<Value>, ()>(active.into_iter().find(|row| row["id"] == target_id))
    })
    .await;
    let Ok(storage_result) = loaded else {
        return express::json(ctx, 500, &json!({"error": "push request failed"}), &[]);
    };
    let Ok(device) = storage_result else {
        return express::json(
            ctx,
            502,
            &json!({"ok": false, "accepted": 0, "failed": 0, "code": "unavailable"}),
            &[],
        );
    };
    if !app.push_delivery.fcm.is_configured() {
        return express::json(
            ctx,
            502,
            &json!({
                "ok": false,
                "accepted": 0,
                "failed": 0,
                "code": "fcm_not_configured",
                "error": "FCM credentials not configured",
            }),
            &[],
        );
    }
    let Some(device) = device else {
        return express::json(
            ctx,
            502,
            &json!({
                "ok": false,
                "accepted": 0,
                "failed": 0,
                "code": "device_not_found",
                "error": "FCM device not registered",
            }),
            &[],
        );
    };
    let event_id = random_uuid_v4().unwrap_or_else(|_| format!("{:x}", now_ms()));
    let test_payload = json!({
        "title": "MultiCC",
        "body": "FCM test",
        "sessionId": "",
    });
    let data = super::delivery::build_fcm_data(&device, &test_payload, None, &event_id);
    let token = device["token"].as_str().unwrap_or_default();
    let result = app.push_delivery.fcm.send(token, &data).await;
    match result.status {
        super::fcm_transport::FcmSendStatus::Accepted => express::json(
            ctx,
            200,
            &json!({
                "ok": true,
                "accepted": 1,
                "failed": 0,
            }),
            &[],
        ),
        super::fcm_transport::FcmSendStatus::Unregistered => {
            let stale = vec![(
                device["id"].as_str().unwrap_or_default().to_owned(),
                device["binding"].as_str().unwrap_or_default().to_owned(),
                token.to_owned(),
            )];
            let prune_root = app.data_root.clone();
            let _ =
                tokio::task::spawn_blocking(move || prune_fcm_devices(&prune_root, &stale)).await;
            express::json(
                ctx,
                502,
                &json!({
                    "ok": false,
                    "accepted": 0,
                    "failed": 1,
                    "code": result.status.code(),
                }),
                &[],
            )
        }
        super::fcm_transport::FcmSendStatus::NotConfigured => express::json(
            ctx,
            502,
            &json!({
                "ok": false,
                "accepted": 0,
                "failed": 0,
                "code": "fcm_transport_unavailable",
                "error": "Direct FCM transport is not configured",
            }),
            &[],
        ),
        super::fcm_transport::FcmSendStatus::Rejected
        | super::fcm_transport::FcmSendStatus::Unavailable => express::json(
            ctx,
            502,
            &json!({
                "ok": false,
                "accepted": 0,
                "failed": 1,
                "code": result.status.code(),
            }),
            &[],
        ),
    }
}

// ── Channel subscriptions (`channel-subscriptions.json`) ────────────────────

struct ChannelError {
    status: u16,
    code: &'static str,
    message: String,
}

impl ChannelError {
    fn new(status: u16, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }

    fn into_response(self, ctx: &RequestCtx) -> Response<Body> {
        express::json(
            ctx,
            self.status,
            &dto::channel_error_body(&self.message, self.code),
            &[],
        )
    }
}

enum ChannelStoreState {
    Loaded(Vec<Value>),
    Unreadable,
}

fn read_channel_store(file: &Path) -> ChannelStoreState {
    let bytes = match fs::read(file) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return ChannelStoreState::Loaded(Vec::new());
        }
        Err(_) => return ChannelStoreState::Unreadable,
    };
    let Ok(raw) = serde_json::from_slice::<Value>(&bytes) else {
        return ChannelStoreState::Unreadable;
    };
    let Some(items) = raw.get("subscriptions").and_then(Value::as_array) else {
        return if raw.is_object() {
            ChannelStoreState::Loaded(Vec::new())
        } else {
            ChannelStoreState::Unreadable
        };
    };
    let list = items
        .iter()
        .filter_map(|item| {
            let id = item["id"].as_str()?;
            let plugin = item["plugin"].as_str()?;
            let target = item["target"].as_str()?;
            if !dto::valid_channel_plugin_id(plugin) || !dto::valid_channel_target_id(target) {
                return None;
            }
            let cats_raw = item["categories"].as_array();
            let categories: Vec<&str> = dto::CATEGORIES
                .iter()
                .copied()
                .filter(|cat| {
                    cats_raw.is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some(*cat)))
                })
                .collect();
            Some(json!({
                "id": id,
                "plugin": plugin,
                "target": target,
                "categories": categories,
                "enabled": item["enabled"] != false,
                "createdAt": item.get("createdAt").cloned().unwrap_or(Value::Null),
                "updatedAt": item.get("updatedAt").cloned().unwrap_or(Value::Null),
            }))
        })
        .collect();
    ChannelStoreState::Loaded(list)
}

fn normalize_categories(value: Option<&Value>) -> Result<Vec<&'static str>, ChannelError> {
    let Some(value) = value.filter(|v| !v.is_null()) else {
        return Ok(dto::CATEGORIES
            .iter()
            .copied()
            .filter(|cat| dto::DEFAULT_CATEGORIES.contains(cat))
            .collect());
    };
    let Some(items) = value.as_array() else {
        return Err(ChannelError::new(
            400,
            "invalid",
            "categories must be a list",
        ));
    };
    for item in items {
        let Some(cat) = item.as_str() else {
            return Err(ChannelError::new(
                400,
                "invalid",
                format!("categories must be among {}", dto::CATEGORIES.join(", ")),
            ));
        };
        if !dto::CATEGORIES.contains(&cat) {
            return Err(ChannelError::new(
                400,
                "invalid",
                format!("categories must be among {}", dto::CATEGORIES.join(", ")),
            ));
        }
    }
    Ok(dto::CATEGORIES
        .iter()
        .copied()
        .filter(|cat| items.iter().any(|v| v.as_str() == Some(*cat)))
        .collect())
}

fn iso_now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn new_subscription_id() -> String {
    let raw = random_uuid_v4().unwrap_or_else(|_| format!("{:x}", now_ms()));
    let hex: String = raw
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .take(10)
        .collect();
    format!("chs_{hex}")
}

/// If `plugin` is known to the resident channel registry, verify that it
/// declares a channel and (when ready) that `target` is recognized if the
/// plugin exposes a target list. When no resident plugin with that id is
/// registered (e.g. offline configuration / standalone CRUD), allow saving.
async fn verify_channel_target_if_registered(
    app: &App,
    plugin: &str,
    target: &str,
) -> Result<(), ChannelError> {
    let row = app.channels.row(plugin);
    if row.is_null() {
        return Ok(());
    }
    if row["channel"].is_null() {
        return Err(ChannelError::new(
            400,
            "unknownPlugin",
            "unknown channel plugin",
        ));
    }
    if row["ready"] != true {
        return Err(ChannelError::new(
            400,
            "pluginDown",
            "channel plugin not running",
        ));
    }
    if let Ok(reply) = app
        .channels
        .request(plugin, json!({}), "targets", CHANNEL_TARGETS_TIMEOUT)
        .await
    {
        if reply["ok"] == true {
            if let Some(targets) = reply["data"]["targets"].as_array() {
                if !targets.iter().any(|t| t["id"].as_str() == Some(target)) {
                    return Err(ChannelError::new(
                        400,
                        "unknownTarget",
                        "unknown channel target",
                    ));
                }
            }
        }
    }
    Ok(())
}

async fn other_channels(app: &App) -> Value {
    let root = app.data_root.clone();
    let cfg = app.notifications.snapshot();
    let bark_devices = notification_reads::devices(&app.data_root, &cfg.bark)
        .await
        .unwrap_or_default();
    let bark = bark_devices.iter().any(|row| row["enabled"] == true);
    let webhook = !cfg.webhook.is_empty();
    let (web_push, fcm) = tokio::task::spawn_blocking(move || {
        let wp = super::subscription_count(&root.join("push_subscriptions.json"));
        let fcm = fcm_active_count(&root);
        (wp, fcm)
    })
    .await
    .unwrap_or((0, 0));
    json!({
        "webPush": web_push,
        "fcm": fcm,
        "bark": bark,
        "webhook": webhook,
        "any": web_push > 0 || fcm > 0 || bark || webhook,
    })
}

fn validate_channel_row(raw: &Value, previous: Option<&Value>) -> Result<Value, ChannelError> {
    if !raw.is_object() {
        return Err(ChannelError::new(
            400,
            "invalid",
            "subscription must be an object",
        ));
    }
    let plugin = raw["plugin"].as_str().unwrap_or("");
    let target = raw["target"].as_str().unwrap_or("");
    if !dto::valid_channel_plugin_id(plugin) || !dto::valid_channel_target_id(target) {
        return Err(ChannelError::new(
            400,
            "invalid",
            "invalid plugin or target",
        ));
    }
    let categories = normalize_categories(raw.get("categories"))?;
    let enabled = raw["enabled"] != false;
    let at = iso_now();
    let id = previous
        .and_then(|p| p["id"].as_str())
        .map(str::to_owned)
        .unwrap_or_else(new_subscription_id);
    let created_at = previous
        .and_then(|p| p["createdAt"].as_str())
        .map(|s| json!(s))
        .unwrap_or_else(|| json!(at));
    Ok(json!({
        "id": id,
        "plugin": plugin,
        "target": target,
        "categories": categories,
        "enabled": enabled,
        "createdAt": created_at,
        "updatedAt": at,
    }))
}

pub(crate) async fn channel_get(app: &App, ctx: &RequestCtx) -> Response<Body> {
    let file = app.data_root.join("channel-subscriptions.json");
    let list = tokio::task::spawn_blocking(move || match read_channel_store(&file) {
        ChannelStoreState::Loaded(list) => list,
        ChannelStoreState::Unreadable => Vec::new(),
    })
    .await
    .unwrap_or_default();
    let other = other_channels(app).await;
    express::json(
        ctx,
        200,
        &dto::channel_payload(&Value::Array(list), &other),
        &[],
    )
}

pub(crate) async fn channel_replace(app: &App, ctx: &RequestCtx, body: &Value) -> Response<Body> {
    let Some(items) = body.get("subscriptions").and_then(Value::as_array) else {
        return ChannelError::new(
            400,
            "invalid",
            format!("subscriptions must be a list of at most {MAX_CHANNEL_SUBSCRIPTIONS}"),
        )
        .into_response(ctx);
    };
    if items.len() > MAX_CHANNEL_SUBSCRIPTIONS {
        return ChannelError::new(
            400,
            "invalid",
            format!("subscriptions must be a list of at most {MAX_CHANNEL_SUBSCRIPTIONS}"),
        )
        .into_response(ctx);
    }
    let file = app.data_root.join("channel-subscriptions.json");
    let read_file = file.clone();
    let existing = tokio::task::spawn_blocking(move || read_channel_store(&read_file))
        .await
        .unwrap_or(ChannelStoreState::Unreadable);
    let ChannelStoreState::Loaded(current) = existing else {
        return ChannelError::new(500, "unreadable", "插件渠道订阅文件读不了，先修好或删掉它")
            .into_response(ctx);
    };

    let mut seen = HashSet::new();
    let mut next = Vec::with_capacity(items.len());
    for raw in items {
        let previous = raw
            .get("id")
            .and_then(Value::as_str)
            .and_then(|id| current.iter().find(|item| item["id"] == id));
        let row = match validate_channel_row(raw, previous) {
            Ok(row) => row,
            Err(err) => return err.into_response(ctx),
        };
        let plugin = row["plugin"].as_str().unwrap_or("");
        let target = row["target"].as_str().unwrap_or("");
        let same = previous.is_some_and(|p| p["plugin"] == plugin && p["target"] == target);
        if !same {
            if let Err(err) = verify_channel_target_if_registered(app, plugin, target).await {
                return err.into_response(ctx);
            }
        }
        let key = format!("{plugin}\n{target}");
        if !seen.insert(key) {
            return ChannelError::new(400, "duplicate", "同一个接收人只能有一条订阅")
                .into_response(ctx);
        }
        next.push(row);
    }

    let to_write = next.clone();
    let saved = tokio::task::spawn_blocking(move || -> io::Result<()> {
        let _lock = provider_store::lock(&file).map_err(io::Error::other)?;
        state_file::write_json_atomic(&file, &json!({"version": 1, "subscriptions": to_write}))
    })
    .await;
    if !matches!(saved, Ok(Ok(()))) {
        return express::json(ctx, 500, &json!({"error": "push request failed"}), &[]);
    }
    let other = other_channels(app).await;
    express::json(
        ctx,
        200,
        &dto::channel_payload(&Value::Array(next), &other),
        &[],
    )
}

pub(crate) async fn channel_upsert(app: &App, ctx: &RequestCtx, body: &Value) -> Response<Body> {
    let file = app.data_root.join("channel-subscriptions.json");
    let read_file = file.clone();
    let existing = tokio::task::spawn_blocking(move || read_channel_store(&read_file))
        .await
        .unwrap_or(ChannelStoreState::Unreadable);
    let ChannelStoreState::Loaded(mut current) = existing else {
        return ChannelError::new(500, "unreadable", "插件渠道订阅文件读不了，先修好或删掉它")
            .into_response(ctx);
    };
    let prev_index = if body.is_object() {
        current
            .iter()
            .position(|item| item["plugin"] == body["plugin"] && item["target"] == body["target"])
    } else {
        None
    };
    if prev_index.is_none() && current.len() >= MAX_CHANNEL_SUBSCRIPTIONS {
        return ChannelError::new(
            400,
            "invalid",
            format!("at most {MAX_CHANNEL_SUBSCRIPTIONS} subscriptions"),
        )
        .into_response(ctx);
    }
    let merged = match (prev_index.and_then(|i| current.get(i)), body.as_object()) {
        (Some(prev), Some(incoming)) => {
            let mut obj = prev.as_object().cloned().unwrap_or_default();
            for (k, v) in incoming {
                obj.insert(k.clone(), v.clone());
            }
            Value::Object(obj)
        }
        _ => body.clone(),
    };
    let previous = prev_index.and_then(|i| current.get(i));
    let row = match validate_channel_row(&merged, previous) {
        Ok(row) => row,
        Err(err) => return err.into_response(ctx),
    };
    let plugin = row["plugin"].as_str().unwrap_or("");
    let target = row["target"].as_str().unwrap_or("");
    let same = previous.is_some_and(|p| p["plugin"] == plugin && p["target"] == target);
    if !same {
        if let Err(err) = verify_channel_target_if_registered(app, plugin, target).await {
            return err.into_response(ctx);
        }
    }
    match prev_index {
        Some(idx) => current[idx] = row,
        None => current.push(row),
    }
    let to_write = current.clone();
    let saved = tokio::task::spawn_blocking(move || -> io::Result<()> {
        let _lock = provider_store::lock(&file).map_err(io::Error::other)?;
        state_file::write_json_atomic(&file, &json!({"version": 1, "subscriptions": to_write}))
    })
    .await;
    if !matches!(saved, Ok(Ok(()))) {
        return express::json(ctx, 500, &json!({"error": "push request failed"}), &[]);
    }
    let other = other_channels(app).await;
    express::json(
        ctx,
        200,
        &dto::channel_payload(&Value::Array(current), &other),
        &[],
    )
}

pub(crate) async fn channel_remove(app: &App, ctx: &RequestCtx, id: &str) -> Response<Body> {
    let file = app.data_root.join("channel-subscriptions.json");
    let read_file = file.clone();
    let existing = tokio::task::spawn_blocking(move || read_channel_store(&read_file))
        .await
        .unwrap_or(ChannelStoreState::Unreadable);
    let ChannelStoreState::Loaded(mut current) = existing else {
        return ChannelError::new(500, "unreadable", "插件渠道订阅文件读不了，先修好或删掉它")
            .into_response(ctx);
    };
    let before = current.len();
    current.retain(|item| item["id"] != id);
    if current.len() == before {
        return ChannelError::new(404, "notFound", "没有这条订阅").into_response(ctx);
    }
    let to_write = current.clone();
    let saved = tokio::task::spawn_blocking(move || -> io::Result<()> {
        let _lock = provider_store::lock(&file).map_err(io::Error::other)?;
        state_file::write_json_atomic(&file, &json!({"version": 1, "subscriptions": to_write}))
    })
    .await;
    if !matches!(saved, Ok(Ok(()))) {
        return express::json(ctx, 500, &json!({"error": "push request failed"}), &[]);
    }
    let other = other_channels(app).await;
    express::json(
        ctx,
        200,
        &dto::channel_payload(&Value::Array(current), &other),
        &[],
    )
}

struct DeliverySpec<'a> {
    target: &'a str,
    source: &'a str,
    session_id: &'a str,
    task_name: &'a str,
    project: &'a str,
    category: &'a str,
    summary: &'a str,
    occurred_at: i64,
}

fn build_delivery_payload(spec: &DeliverySpec<'_>) -> Value {
    let cleaned: String = spec
        .summary
        .trim_start_matches("[Chat]")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let summary_text = if !cleaned.is_empty() {
        cleaned
    } else if !spec.task_name.is_empty() {
        spec.task_name.to_owned()
    } else {
        spec.category.to_owned()
    };
    let summary_capped: String = summary_text.chars().take(300).collect();
    let source_capped: String = spec.source.chars().take(80).collect();
    let task_capped: String = spec.task_name.chars().take(80).collect();
    let project_capped: String = spec.project.chars().take(80).collect();
    let dedup_key = if !spec.session_id.is_empty() && !matches!(spec.category, "test" | "info") {
        json!(format!("{}:{}", spec.session_id, spec.category))
    } else {
        Value::Null
    };
    json!({
        "target": spec.target,
        "source": if source_capped.is_empty() { "unknown".to_owned() } else { source_capped },
        "sessionId": spec.session_id,
        "taskName": task_capped,
        "project": project_capped,
        "category": spec.category,
        "summary": summary_capped,
        "occurredAt": spec.occurred_at,
        "dedupKey": dedup_key,
    })
}

pub(crate) async fn test_channel(app: &App, ctx: &RequestCtx, body: &Value) -> Response<Body> {
    let plugin = body["plugin"].as_str().unwrap_or("");
    let target = body["target"].as_str().unwrap_or("");
    if !dto::valid_channel_plugin_id(plugin) || !dto::valid_channel_target_id(target) {
        return ChannelError::new(400, "invalid", "invalid plugin or target").into_response(ctx);
    }
    let payload = build_delivery_payload(&DeliverySpec {
        target,
        source: "push:test",
        session_id: "",
        task_name: "",
        project: "",
        category: "test",
        summary: "MultiCC 推送设置里的测试消息",
        occurred_at: now_ms(),
    });
    match app
        .channels
        .request(plugin, payload, "deliver", CHANNEL_DELIVER_TIMEOUT)
        .await
    {
        Ok(reply) if reply["ok"] == true => {
            let receipt = reply.get("data").cloned().unwrap_or(Value::Null);
            express::json(ctx, 200, &json!({"ok": true, "receipt": receipt}), &[])
        }
        Ok(reply) => {
            let msg = reply["error"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("delivery failed");
            ChannelError::new(400, "refused", msg).into_response(ctx)
        }
        Err((status, msg)) => {
            let code = if status == 503 {
                "pluginDown"
            } else {
                "refused"
            };
            ChannelError::new(status, code, msg).into_response(ctx)
        }
    }
}

fn lookup_session_meta(app: &App, session_id: &str) -> (String, String) {
    let Ok(records) = app.session_records() else {
        return (String::new(), String::new());
    };
    let key = JsString::from(session_id);
    records
        .read(|tables| {
            let Some(row) = tables.sessions.get(&key) else {
                return (String::new(), String::new());
            };
            let v = multicc_core::js::to_serde(row);
            let label = v["label"].as_str().unwrap_or("").to_owned();
            let cwd = v["cwd"].as_str().unwrap_or("");
            let project = dto::project_name_from_cwd(cwd);
            (label, project)
        })
        .unwrap_or_default()
}

/// Fan out a push notification to matching enabled plugin channel subscriptions
/// via `app.channels.request(..., "deliver", ...)`.
pub(crate) async fn dispatch_channels(
    app: &App,
    session_id: &str,
    push_type: &str,
    classify_state: Option<&str>,
    summary: &str,
) {
    let Some(category) = dto::category_of_push(push_type, classify_state) else {
        return;
    };
    let file = app.data_root.join("channel-subscriptions.json");
    let matching = tokio::task::spawn_blocking(move || match read_channel_store(&file) {
        ChannelStoreState::Loaded(list) => list
            .into_iter()
            .filter(|item| {
                item["enabled"] != false
                    && item["categories"]
                        .as_array()
                        .is_some_and(|cats| cats.iter().any(|c| c.as_str() == Some(category)))
            })
            .collect::<Vec<_>>(),
        ChannelStoreState::Unreadable => Vec::new(),
    })
    .await
    .unwrap_or_default();
    if matching.is_empty() {
        return;
    }
    let (task_name, project) = lookup_session_meta(app, session_id);
    let occurred_at = now_ms();
    stream::iter(matching.into_iter().map(|item| {
        let task_name = task_name.clone();
        let project = project.clone();
        async move {
            let Some(plugin) = item["plugin"].as_str() else {
                return;
            };
            let Some(target) = item["target"].as_str() else {
                return;
            };
            let sub_id = item["id"].as_str().unwrap_or("unknown");
            let source = format!("push:{sub_id}");
            let payload = build_delivery_payload(&DeliverySpec {
                target,
                source: &source,
                session_id,
                task_name: &task_name,
                project: &project,
                category,
                summary,
                occurred_at,
            });
            if let Err((_, err)) = app
                .channels
                .request(plugin, payload, "deliver", CHANNEL_DELIVER_TIMEOUT)
                .await
            {
                eprintln!("[multicc/push] plugin channel {plugin} refused delivery: {err}");
            }
        }
    }))
    .buffer_unordered(8)
    .collect::<Vec<_>>()
    .await;
}
