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
}

#[derive(Default)]
struct DeliveryHealth {
    sent: usize,
    delivered: usize,
    failed: usize,
    last: Option<(i64, String)>,
    cooldown: HashMap<String, i64>,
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

/// Only called for a durable native outcome. The runner owns execution
/// deferrals and hands us the final user-visible outcome after release.
pub(crate) fn turn_notification(app: &std::sync::Arc<super::App>, record: &Value, waiting: bool) {
    let Some(session) = record["id"].as_str() else {
        return;
    };
    let kind = if waiting { "waiting" } else { "succeeded" };
    let time = super::now_ms();
    {
        let mut state = app.push_delivery.health.lock().unwrap();
        state
            .cooldown
            .retain(|_, sent| time.saturating_sub(*sent) < 8000);
        if state.cooldown.contains_key(session) {
            return;
        }
        state.cooldown.insert(session.into(), time);
    }
    let label = record["label"]
        .as_str()
        .filter(|value| !value.is_empty())
        .unwrap_or(session);
    let summary: String = label.chars().take(160).collect();
    let vocab = multicc_core::classify_vocab::catalog_value();
    let letter = if waiting { "W" } else { "D" };
    let title = vocab["classifyDisplay"][letter]["pushTitle"]
        .as_str()
        .unwrap_or(kind);
    let payload = json!({
        "title":format!("MultiCC #{session}: {title}"), "body":summary,
        "sessionId":session,"type":kind,"locale":"zh","tag":format!("multicc-{session}"),
        "url":"/manage"
    });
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
        tokio::join!(web, webhook, bark);
    });
}
