//! Persistent state used by the web push routes in a standalone gateway.
use std::{collections::HashMap, fs, io, path::Path};

use axum::{body::Body, http::Response};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use multicc_core::{dotenv, provider_store, push_routes as dto, state_file};
use p256::{elliptic_curve::sec1::ToEncodedPoint, SecretKey};
use rand_core::OsRng;
use serde_json::{json, Value};

use super::{express, host_read, notification_reads, push_routes::Route};
use express::RequestCtx;

mod business;
mod delivery;
pub(crate) mod fcm_transport;
pub(crate) mod native_channels;

const PUBLIC: &str = "VAPID_PUBLIC_KEY";
const PRIVATE: &str = "VAPID_PRIVATE_KEY";

struct Vapid {
    public: String,
    private: [u8; 32],
}

fn configured(public: &str, private: &str) -> io::Result<Vapid> {
    let invalid = || io::Error::other("invalid VAPID configuration");
    let bytes = URL_SAFE_NO_PAD.decode(private).map_err(|_| invalid())?;
    let key = SecretKey::from_slice(&bytes).map_err(|_| invalid())?;
    if bytes.len() != 32
        || URL_SAFE_NO_PAD.encode(key.public_key().to_encoded_point(false).as_bytes()) != public
    {
        return Err(invalid());
    }
    Ok(Vapid {
        public: public.to_owned(),
        private: key.to_bytes().into(),
    })
}

// The environment wins over the writable configuration. Serialize first use and
// replace both assignments in one atomic write so a restart reuses the same key.
fn key_pair() -> io::Result<Vapid> {
    let public = std::env::var(PUBLIC).unwrap_or_default();
    let private = std::env::var(PRIVATE).unwrap_or_default();
    if !public.is_empty() && !private.is_empty() {
        return configured(&public, &private);
    }
    let file = dotenv::config_path(&std::env::current_dir()?);
    let read = || match fs::read_to_string(&file) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        other => other,
    };
    let existing = |text: &str| -> Option<io::Result<Vapid>> {
        let value = |name: &str| {
            text.lines()
                .filter_map(dotenv::parse_line)
                .find(|(key, v)| *key == name && !v.is_empty())
                .map(|(_, v)| v)
        };
        Some(configured(value(PUBLIC)?, value(PRIVATE)?))
    };
    if let Some(key) = existing(&read()?) {
        return key;
    }
    let _guard = provider_store::lock(&file).map_err(io::Error::other)?;
    let text = read()?;
    if let Some(key) = existing(&text) {
        return key;
    }
    let key = SecretKey::random(&mut OsRng);
    let public = URL_SAFE_NO_PAD.encode(key.public_key().to_encoded_point(false).as_bytes());
    let private = URL_SAFE_NO_PAD.encode(key.to_bytes());
    let mut out = String::new();
    for line in text.lines() {
        if !matches!(dotenv::parse_line(line), Some((PUBLIC | PRIVATE, _))) {
            out.push_str(line);
            out.push('\n');
        }
    }
    out.push_str(&format!("{PUBLIC}={public}\n{PRIVATE}={private}\n"));
    state_file::write_text_atomic(&file, &out, state_file::FILE_MODE, state_file::DIR_MODE)?;
    Ok(Vapid {
        public,
        private: key.to_bytes().into(),
    })
}

pub async fn vapid(ctx: &RequestCtx, key: &tokio::sync::OnceCell<String>) -> Response<Body> {
    let value = key
        .get_or_try_init(|| async {
            tokio::task::spawn_blocking(|| key_pair().map(|key| key.public))
                .await
                .map_err(io::Error::other)?
        })
        .await;
    match value {
        Ok(value) => express::json(ctx, 200, &json!({"publicKey": value}), &[]),
        Err(_) => host_read::internal_from_answer(
            ctx,
            &json!({"detail":"VAPID configuration unavailable"}),
        ),
    }
}

// Map compares primitive JS keys by value and object keys by identity. Object
// endpoints accepted by the old API can never match a separately decoded request.
fn endpoint_key(row: &Value) -> Option<String> {
    match row.get("endpoint") {
        None => Some("undefined".into()),
        Some(Value::Object(_) | Value::Array(_)) => None,
        Some(Value::Number(n)) => Some(multicc_core::js::serde::number_to_js_string(n)),
        Some(v) => Some(v.to_string()),
    }
}

fn subscriptions(file: &Path) -> io::Result<Vec<Value>> {
    let data = match fs::read(file) {
        Ok(data) => data,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e),
    };
    let rows: Vec<Value> = serde_json::from_slice(&data)?;
    let mut unique = Vec::new();
    let mut positions = HashMap::new();
    for row in rows {
        if let Some(key) = endpoint_key(&row) {
            let pos = *positions.entry(key).or_insert(unique.len());
            if pos < unique.len() {
                unique[pos] = row;
                continue;
            }
        }
        unique.push(row);
    }
    Ok(unique)
}

fn update(file: &Path, route: Route, body: Value) -> io::Result<Value> {
    let _lock = if route == Route::ValidatePost {
        None
    } else {
        Some(provider_store::lock(file).map_err(io::Error::other)?)
    };
    let mut rows = subscriptions(file)?;
    let index = endpoint_key(&body).and_then(|key| {
        rows.iter()
            .position(|row| endpoint_key(row).as_ref() == Some(&key))
    });
    match route {
        Route::ValidatePost => return Ok(dto::known_body(index.is_some())),
        Route::SubscribePost => match index {
            Some(i) => rows[i] = body,
            None => rows.push(body),
        },
        Route::SubscribeDelete => match index {
            Some(i) if !dto::missing_endpoint(&body) => {
                rows.remove(i);
            }
            _ => return Ok(dto::ok_body()),
        },
        _ => unreachable!("only subscription routes are dispatched here"),
    }
    state_file::write_json_atomic(file, &Value::Array(rows))?;
    Ok(dto::ok_body())
}

pub(super) fn subscription_count(file: &Path) -> usize {
    subscriptions(file).map(|rows| rows.len()).unwrap_or(0)
}

pub async fn subscription(
    root: &Path,
    ctx: &RequestCtx,
    route: Route,
    body: &Value,
) -> Response<Body> {
    if route == Route::SubscribePost && dto::invalid_subscription(body) {
        return express::json(ctx, 400, &dto::invalid_subscription_body(), &[]);
    }
    if route == Route::ValidatePost && dto::missing_endpoint(body) {
        return express::json(ctx, 400, &dto::missing_endpoint_body(), &[]);
    }
    let file = root.join("push_subscriptions.json");
    let body = body.clone();
    match tokio::task::spawn_blocking(move || update(&file, route, body)).await {
        Ok(Ok(reply)) => express::json(ctx, 200, &reply, &[]),
        _ => express::json(ctx, 500, &json!({"error":"push request failed"}), &[]),
    }
}

pub async fn health(app: &super::App, ctx: &RequestCtx) -> Response<Body> {
    let root = &app.data_root;
    let file = root.join("push_subscriptions.json");
    let rows = tokio::task::spawn_blocking(move || subscriptions(&file)).await;
    let cfg = app.notifications.snapshot();
    let devices = notification_reads::devices(root, &cfg.bark).await;
    let (Ok(Ok(rows)), Some(devices)) = (rows, devices) else {
        return host_read::internal_from_answer(ctx, &json!({"detail":"push storage unavailable"}));
    };
    let endpoints: Vec<_> = rows.iter().map(|row| &row["endpoint"]).collect();
    let health = app.push_delivery.health.lock().unwrap();
    host_read::push_health(
        ctx,
        Some(&json!({
            "endpoints": endpoints, "barkConfigured": devices.iter().any(|row| row["enabled"] == true),
            "webhookConfigured": !cfg.webhook.is_empty(),
            "globalStats":{"totalSent":health.sent,"totalSuccess":health.delivered,"totalFail":health.failed,
                "lastPushTime":health.last.as_ref().map(|(time, _)| *time),
                "lastPushType":health.last.as_ref().map(|(_, kind)| kind)},
            "barkHealth":channel_health(health.bark), "webhookHealth":channel_health(health.webhook),
        })),
    )
}

#[derive(Default)]
pub(super) struct PushDelivery {
    business: business::Business,
    health: std::sync::Mutex<DeliveryHealth>,
    pub(super) fcm: fcm_transport::FcmTransport,
}

#[derive(Default)]
struct DeliveryHealth {
    sent: usize,
    delivered: usize,
    failed: usize,
    last: Option<(i64, String)>,
    cooldown: HashMap<String, i64>,
    notified_turns: HashMap<String, i64>,
    webhook: Option<(i64, bool)>,
    bark: Option<(i64, bool)>,
}

async fn deliver(app: &super::App, payload: &Value) -> io::Result<delivery::Counts> {
    let stats = delivery::broadcast(app, payload).await?;
    if stats.subscriber_count > 0 {
        let mut health = app.push_delivery.health.lock().unwrap();
        health.sent += stats.subscriber_count;
        health.delivered += stats.delivery_count;
        health.failed += stats.failure_count;
        health.last = Some((
            super::now_ms(),
            payload["type"].as_str().unwrap_or("").into(),
        ));
    }
    Ok(stats)
}

fn channel_health(last: Option<(i64, bool)>) -> Value {
    let (time, success) = last.unwrap_or((0, true));
    json!({"lastSendTime":time,"lastSuccess":success,
        "lastError":if success { "" } else { "delivery_error" }})
}

async fn webhook(app: &super::App, url: &str, payload: &Value) -> bool {
    let Ok(url) = url::Url::parse(url) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    let mut request = crate::outbound::Request::get(url, std::time::Duration::from_secs(8));
    request.method = reqwest::Method::POST;
    request
        .headers
        .push(("Content-Type".into(), "application/json".into()));
    request.body = Some(payload.to_string().into_bytes());
    request.max_body = Some(64 * 1024);
    let time = super::now_ms();
    let success = app
        .outbound
        .send(request)
        .await
        .is_ok_and(|reply| (200..300).contains(&reply.status));
    app.push_delivery.health.lock().unwrap().webhook = Some((time, success));
    success
}

pub(super) async fn bark_single(
    app: &super::App,
    mut url: url::Url,
    title: &str,
    body: &str,
    link: &str,
) -> Result<(), &'static str> {
    {
        let Ok(mut path) = url.path_segments_mut() else {
            return Err("invalid_bark_address");
        };
        path.pop_if_empty().push(title).push(body);
    }
    url.query_pairs_mut()
        .append_pair("group", "multicc")
        .append_pair("url", link);
    let mut request = crate::outbound::Request::get(url, std::time::Duration::from_secs(8));
    request.max_body = Some(64 * 1024);
    let time = super::now_ms();
    let result = match app.outbound.send(request).await {
        Ok(reply)
            if (200..300).contains(&reply.status)
                && serde_json::from_slice::<Value>(&reply.body)
                    .is_ok_and(|body| body["code"] == 200) =>
        {
            Ok(())
        }
        Ok(_) => Err("bark_rejected"),
        Err(_) => Err("network_error"),
    };
    app.push_delivery.health.lock().unwrap().bark = Some((time, result.is_ok()));
    result
}

async fn bark(
    app: &super::App,
    addresses: Vec<url::Url>,
    title: &str,
    body: &str,
    link: &str,
) -> bool {
    use futures_util::{stream, StreamExt};
    let time = super::now_ms();
    let success = stream::iter(addresses.into_iter().map(|mut url| async move {
        let Ok(mut path) = url.path_segments_mut() else {
            return false;
        };
        path.pop_if_empty().push(title).push(body);
        drop(path);
        url.query_pairs_mut()
            .append_pair("group", "multicc")
            .append_pair("url", link);
        let mut request = crate::outbound::Request::get(url, std::time::Duration::from_secs(8));
        request.max_body = Some(64 * 1024);
        app.outbound.send(request).await.is_ok_and(|reply| {
            (200..300).contains(&reply.status)
                && serde_json::from_slice::<Value>(&reply.body)
                    .is_ok_and(|body| body["code"] == 200)
        })
    }))
    .buffer_unordered(8)
    .fold(true, |all, item| async move { all && item })
    .await;
    app.push_delivery.health.lock().unwrap().bark = Some((time, success));
    success
}

pub(super) async fn action(
    app: &std::sync::Arc<super::App>,
    ctx: &RequestCtx,
    route: Route,
    body: &Value,
) -> Response<Body> {
    let (status, value) = match route {
        Route::NotifyPost => {
            let essence = express::media_type(ctx.headers.get("content-type").unwrap_or("")).0;
            if essence != "application/json" {
                (415, dto::unsupported_media_body())
            } else {
                business::notify(app, body).await
            }
        }
        Route::TestPost => {
            let payload = json!({"title":"MultiCC Test","body":"Push test","type":"test",
                "tag":"multicc-test","url":"/manage"});
            match deliver(app, &payload).await {
                Ok(stats) => (200, dto::test_ok_body(stats.subscriber_count as i64)),
                Err(_) => (500, json!({"error":"push request failed"})),
            }
        }
        Route::TestWebhookPost => {
            let url = app.notifications.snapshot().webhook;
            if url.is_empty() {
                (400, dto::webhook_not_configured_body())
            } else {
                let payload = json!({"title":"MultiCC Test","body":"Webhook test","type":"test"});
                webhook(app, &url, &payload).await;
                (200, dto::ok_body())
            }
        }
        Route::TestBarkPost => {
            let cfg = app.notifications.snapshot();
            match notification_reads::bark_addresses(&app.data_root, &cfg.bark).await {
                None => (503, json!({"error":"bark_storage_unavailable"})),
                Some(urls) if urls.is_empty() => (400, dto::bark_not_configured_body()),
                Some(urls) => {
                    if bark(app, urls, "MultiCC Test", "Bark test", "/manage").await {
                        (200, dto::ok_body())
                    } else {
                        (502, dto::bark_test_failed_body())
                    }
                }
            }
        }
        _ => unreachable!("only standalone notification actions are dispatched here"),
    };
    express::json(ctx, status, &value, &[])
}

#[derive(Debug, Clone)]
pub(crate) struct TurnNotificationSpec<'a> {
    pub session_id: &'a str,
    pub label: &'a str,
    pub classify_state: &'a str,
    pub goal_state: Option<&'a str>,
    pub body: Option<&'a str>,
    pub turn_id: Option<&'a str>,
    pub error_category: Option<&'a str>,
    pub bypass_cooldown: bool,
}

fn push_type_for_classify(classify_state: &str) -> &'static str {
    match classify_state.trim().to_ascii_uppercase().as_str() {
        "E" => "error",
        "W" | "B" | "C" => "waiting",
        _ => "succeeded",
    }
}

/// Build the canonical turn notification payload for Web Push, Webhook, and Bark.
pub(crate) fn build_turn_payload(spec: &TurnNotificationSpec<'_>) -> Value {
    let classify = match spec.classify_state.trim().to_ascii_uppercase().as_str() {
        "E" => "E",
        "W" | "C" => "W",
        "B" => "B",
        _ => "D",
    };
    let kind = push_type_for_classify(classify);
    let goal_state = if classify == "D" {
        spec.goal_state
            .map(str::trim)
            .filter(|s| matches!(*s, "achieved" | "interact"))
    } else {
        None
    };
    let title_phrase = dto::notification_title_phrase(classify, "zh", goal_state);
    let raw_body = spec
        .body
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let l = spec.label.trim();
            (!l.is_empty()).then_some(l)
        })
        .unwrap_or(spec.session_id);
    let summary: String = raw_body.chars().take(160).collect();
    let mut payload = json!({
        "title": format!("MultiCC #{}: {title_phrase}", spec.session_id),
        "body": summary,
        "sessionId": spec.session_id,
        "type": kind,
        "classifyState": classify,
        "goalState": goal_state,
        "locale": "zh",
        "tag": format!("multicc-{}", spec.session_id),
        "url": "/manage",
    });
    if let Some(cat) = spec.error_category.map(str::trim).filter(|s| !s.is_empty()) {
        payload["errorCategory"] = json!(cat);
    }
    payload
}

/// Check whether `turn_id` for `session_id` has already fired a push.
pub(crate) fn has_notified_turn(app: &super::App, session_id: &str, turn_id: &str) -> bool {
    let key = format!("{session_id}:{turn_id}");
    app.push_delivery
        .health
        .lock()
        .unwrap()
        .notified_turns
        .contains_key(&key)
}

/// Dispatch a turn / unattended notification across Web Push, Webhook, Bark, and
/// matching plugin channel subscriptions. Enforces turn-level deduplication
/// (`session_id:turn_id`) and optional per-session 8s cooldown. Returns `true`
/// if notification delivery was scheduled.
pub(crate) fn turn_notification_with(
    app: &std::sync::Arc<super::App>,
    spec: &TurnNotificationSpec<'_>,
) -> bool {
    let session = spec.session_id.trim();
    if session.is_empty() {
        return false;
    }
    let time = super::now_ms();
    {
        let mut state = app.push_delivery.health.lock().unwrap();
        state
            .notified_turns
            .retain(|_, sent| time.saturating_sub(*sent) < 600_000);
        if let Some(turn_id) = spec.turn_id.map(str::trim).filter(|s| !s.is_empty()) {
            let key = format!("{session}:{turn_id}");
            if state.notified_turns.contains_key(&key) {
                return false;
            }
            state.notified_turns.insert(key, time);
        }
        state
            .cooldown
            .retain(|_, sent| time.saturating_sub(*sent) < 8000);
        if !spec.bypass_cooldown && state.cooldown.contains_key(session) {
            return false;
        }
        state.cooldown.insert(session.into(), time);
    }
    let payload = build_turn_payload(spec);
    let session_owned = session.to_owned();
    let kind_owned = payload["type"].as_str().unwrap_or("succeeded").to_owned();
    let classify_owned = payload["classifyState"].as_str().map(str::to_owned);
    let summary_owned = payload["body"].as_str().unwrap_or_default().to_owned();
    let app = app.clone();
    tokio::spawn(async move {
        let cfg = app.notifications.snapshot();
        let web = async {
            if deliver(&app, &payload).await.is_err() {
                eprintln!("[multicc/push] native browser delivery unavailable");
            }
        };
        let webhook = async {
            if !cfg.webhook.is_empty() {
                webhook(&app, &cfg.webhook, &payload).await;
            }
        };
        let bark = async {
            if let Some(urls) = notification_reads::bark_addresses(&app.data_root, &cfg.bark).await
            {
                if !urls.is_empty() {
                    bark(
                        &app,
                        urls,
                        payload["title"].as_str().unwrap_or_default(),
                        payload["body"].as_str().unwrap_or_default(),
                        "/manage",
                    )
                    .await;
                }
            }
        };
        let channels = native_channels::dispatch_channels(
            &app,
            &session_owned,
            &kind_owned,
            classify_owned.as_deref(),
            &summary_owned,
        );
        tokio::join!(web, webhook, bark, channels);
    });
    true
}

/// Only called for a durable native outcome. The runner owns execution
/// deferrals and hands us the final user-visible outcome after release.
#[allow(dead_code)]
pub(crate) fn turn_notification(app: &std::sync::Arc<super::App>, record: &Value, waiting: bool) {
    let Some(session) = record["id"].as_str() else {
        return;
    };
    let label = record["label"].as_str().unwrap_or("");
    let goal = record["taskState"]["goal"].as_str();
    let goal_state = record["taskState"]["goalState"].as_str();
    let classify_state = if waiting { "W" } else { "D" };
    turn_notification_with(
        app,
        &TurnNotificationSpec {
            session_id: session,
            label,
            classify_state,
            goal_state,
            body: goal.filter(|g| !g.trim().is_empty()),
            turn_id: None,
            error_category: None,
            bypass_cooldown: false,
        },
    );
}

/// Deliver an event-rule `notify` action through the native web push, webhook
/// and Bark channels. Returns `true` unless every configured channel failed.
pub(crate) async fn send_event_notification(
    app: &std::sync::Arc<super::App>,
    session_id: &str,
    kind: &str,
    message: &str,
    classify_state: Option<&str>,
    goal_state: Option<&str>,
) -> bool {
    let title = format!("MultiCC #{session_id}");
    let body: String = message.chars().take(400).collect();
    let mut payload = json!({
        "title": title,
        "body": body,
        "sessionId": session_id,
        "type": kind,
        "locale": "zh",
        "tag": format!("multicc-{session_id}"),
        "url": "/manage"
    });
    if let Some(letter) = classify_state.filter(|s| !s.is_empty()) {
        payload["classifyState"] = json!(letter);
    }
    if let Some(goal) = goal_state.filter(|s| !s.is_empty()) {
        payload["goalState"] = json!(goal);
    }
    let cfg = app.notifications.snapshot();
    let web = async {
        match deliver(app, &payload).await {
            Ok(_) => true,
            Err(_) => {
                eprintln!("[multicc/push] native browser delivery unavailable");
                false
            }
        }
    };
    let hook = async {
        if cfg.webhook.is_empty() {
            true
        } else {
            webhook(app, &cfg.webhook, &payload).await
        }
    };
    let bark_fut = async {
        match notification_reads::bark_addresses(&app.data_root, &cfg.bark).await {
            Some(urls) if !urls.is_empty() => {
                bark(
                    app,
                    urls,
                    payload["title"].as_str().unwrap_or_default(),
                    payload["body"].as_str().unwrap_or_default(),
                    "/manage",
                )
                .await
            }
            _ => true,
        }
    };
    let (web_ok, hook_ok, bark_ok) = tokio::join!(web, hook, bark_fut);
    web_ok || hook_ok || bark_ok
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_turn_payload_handles_d_goal_states_w_b_and_e() {
        let achieved = build_turn_payload(&TurnNotificationSpec {
            session_id: "s1",
            label: "Fix login",
            classify_state: "D",
            goal_state: Some("achieved"),
            body: Some("修复登录页"),
            turn_id: Some("t1"),
            error_category: None,
            bypass_cooldown: false,
        });
        assert_eq!(achieved["type"], "succeeded");
        assert_eq!(achieved["classifyState"], "D");
        assert_eq!(achieved["goalState"], "achieved");
        assert_eq!(achieved["title"], "MultiCC #s1: 达成目标");
        assert_eq!(achieved["body"], "修复登录页");

        let interact = build_turn_payload(&TurnNotificationSpec {
            session_id: "s1",
            label: "Fix login",
            classify_state: "D",
            goal_state: Some("interact"),
            body: None,
            turn_id: Some("t2"),
            error_category: None,
            bypass_cooldown: false,
        });
        assert_eq!(interact["type"], "succeeded");
        assert_eq!(interact["classifyState"], "D");
        assert_eq!(interact["goalState"], "interact");
        assert_eq!(interact["title"], "MultiCC #s1: 需要交互");
        assert_eq!(interact["body"], "Fix login");

        let plain_d = build_turn_payload(&TurnNotificationSpec {
            session_id: "s1",
            label: "Fix login",
            classify_state: "D",
            goal_state: None,
            body: None,
            turn_id: None,
            error_category: None,
            bypass_cooldown: false,
        });
        assert_eq!(plain_d["type"], "succeeded");
        assert_eq!(plain_d["classifyState"], "D");
        assert_eq!(plain_d["goalState"], Value::Null);
        assert_eq!(plain_d["title"], "MultiCC #s1: 执行成功");

        let waiting = build_turn_payload(&TurnNotificationSpec {
            session_id: "s2",
            label: "Need choice",
            classify_state: "W",
            goal_state: Some("achieved"),
            body: Some("请选择方案"),
            turn_id: None,
            error_category: None,
            bypass_cooldown: false,
        });
        assert_eq!(waiting["type"], "waiting");
        assert_eq!(waiting["classifyState"], "W");
        assert_eq!(waiting["goalState"], Value::Null);
        assert_eq!(waiting["title"], "MultiCC #s2: 等待操作");

        let failed = build_turn_payload(&TurnNotificationSpec {
            session_id: "s3",
            label: "Build",
            classify_state: "E",
            goal_state: None,
            body: Some("API 异常"),
            turn_id: None,
            error_category: Some("upstream_5xx"),
            bypass_cooldown: false,
        });
        assert_eq!(failed["type"], "error");
        assert_eq!(failed["classifyState"], "E");
        assert_eq!(failed["goalState"], Value::Null);
        assert_eq!(failed["title"], "MultiCC #s3: 出现异常");
        assert_eq!(failed["errorCategory"], "upstream_5xx");
    }
}
