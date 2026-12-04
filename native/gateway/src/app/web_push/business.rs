//! Business notification validation and receipts compatible with the existing
//! push_notification_receipts.json store.
use std::{collections::BTreeMap, fs, io, path::Path, sync::Arc};

use multicc_core::{js::js_trim, state_file};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use tokio::sync::{watch, Mutex};

use super::{deliver, delivery::Counts};
use crate::app::{now_ms, App};

const FIELDS: [(&str, usize); 6] = [
    ("title", 80),
    ("body", 2000),
    ("type", 64),
    ("tag", 128),
    ("url", 64),
    ("dedupeKey", 256),
];
const TTL_MS: i64 = 30 * 24 * 60 * 60 * 1000;
const CAPACITY: usize = 4096;

type Reply = (u16, Value);
type Receipts = BTreeMap<String, Receipt>;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Receipt {
    payload_hash: String,
    delivered_at: i64,
    stats: Counts,
}

#[derive(Serialize, Deserialize)]
struct Document {
    version: u32,
    receipts: Receipts,
}

type PendingReply = watch::Receiver<Option<Reply>>;

struct Pending {
    hash: String,
    reply: PendingReply,
}

#[derive(Default)]
pub(super) struct Business {
    receipts: Mutex<Option<(Receipts, bool)>>,
    pending: Mutex<BTreeMap<String, Pending>>,
}

fn reject(status: u16, code: &str, field: Option<&str>) -> Reply {
    let mut body = json!({"ok":false,"delivered":false,"deduped":false,"error":code});
    if let Some(field) = field {
        body["field"] = json!(field);
    }
    (status, body)
}

fn validate(input: &Value) -> Result<Value, Reply> {
    let data = input
        .as_object()
        .ok_or_else(|| reject(400, "INVALID_REQUEST_BODY", None))?;
    for name in data.keys() {
        if !FIELDS.iter().any(|(field, _)| name == field) {
            return Err(reject(400, "UNKNOWN_FIELD", Some(name)));
        }
    }
    for (name, _) in FIELDS {
        if !data.contains_key(name) {
            return Err(reject(400, "MISSING_FIELD", Some(name)));
        }
    }
    for (name, limit) in FIELDS {
        let value = data[name]
            .as_str()
            .ok_or_else(|| reject(400, "INVALID_FIELD_TYPE", Some(name)))?;
        if value.is_empty() || js_trim(value) != value {
            return Err(reject(400, "INVALID_FIELD_VALUE", Some(name)));
        }
        if value.chars().count() > limit {
            return Err(reject(400, "FIELD_TOO_LONG", Some(name)));
        }
        if value
            .chars()
            .any(|c| c.is_control() && !(name == "body" && matches!(c, '\n' | '\t')))
        {
            return Err(reject(400, "INVALID_CONTROL_CHARACTER", Some(name)));
        }
    }
    if !matches!(
        data["type"].as_str(),
        Some("strategy-actionable" | "strategy-test")
    ) {
        return Err(reject(400, "UNSUPPORTED_NOTIFICATION_TYPE", Some("type")));
    }
    let safe = |name: &str, extra: &str| {
        data[name]
            .as_str()
            .unwrap()
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
    };
    if !safe("tag", "._:-") {
        return Err(reject(400, "INVALID_FIELD_VALUE", Some("tag")));
    }
    if data["url"] != "/manage" {
        return Err(reject(400, "UNSAFE_NOTIFICATION_URL", Some("url")));
    }
    if !safe("dedupeKey", "._:+|-") {
        return Err(reject(400, "INVALID_FIELD_VALUE", Some("dedupeKey")));
    }
    Ok(Value::Object(
        FIELDS[..5]
            .iter()
            .map(|(key, _)| ((*key).into(), data[*key].clone()))
            .collect(),
    ))
}

fn load(path: &Path) -> Receipts {
    let Ok(bytes) = fs::read(path) else {
        return Receipts::new();
    };
    let Ok(document) = serde_json::from_slice::<Value>(&bytes) else {
        return Receipts::new();
    };
    if document["version"] != 1 {
        return Receipts::new();
    }
    document["receipts"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(key, row)| {
            let receipt: Receipt = serde_json::from_value(row.clone()).ok()?;
            let valid_hash = |hash: &str| {
                hash.len() == 64
                    && hash
                        .bytes()
                        .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
            };
            let stats = receipt.stats;
            (valid_hash(key)
                && valid_hash(&receipt.payload_hash)
                && stats.subscriber_count > 0
                && stats.failure_count == 0
                && stats.delivery_count == stats.subscriber_count
                && stats.stale_count == 0
                && stats.remaining_subscriber_count <= stats.subscriber_count)
                .then(|| (key.clone(), receipt))
        })
        .collect()
}

fn prune(receipts: &mut Receipts) {
    let time = now_ms();
    receipts
        .retain(|_, receipt| ((time - TTL_MS)..=(time + 300000)).contains(&receipt.delivered_at));
    let extra = receipts.len().saturating_sub(CAPACITY);
    if extra == 0 {
        return;
    }
    let mut order: Vec<_> = receipts
        .iter()
        .map(|(key, row)| (row.delivered_at, key.clone()))
        .collect();
    order.sort_unstable();
    for (_, key) in order.into_iter().take(extra) {
        receipts.remove(&key);
    }
}

async fn persist(path: std::path::PathBuf, receipts: Receipts) -> bool {
    matches!(
        tokio::task::spawn_blocking(move || -> io::Result<()> {
            let document = serde_json::to_value(Document {
                version: 1,
                receipts,
            })?;
            state_file::write_json_atomic(&path, &document)
        })
        .await,
        Ok(Ok(()))
    )
}

fn stats_reply(status: u16, counts: Counts, fields: Value) -> Reply {
    let mut body = counts.public();
    body.as_object_mut().unwrap().extend(
        fields
            .as_object()
            .into_iter()
            .flatten()
            .map(|(key, value)| (key.clone(), value.clone())),
    );
    (status, body)
}

fn success(receipt: &Receipt, duplicate: bool, persisted: bool) -> Reply {
    stats_reply(
        200,
        receipt.stats,
        json!({
            "ok":true, "delivered":true, "deduped":duplicate,"dedupe_persisted":persisted,
        }),
    )
}

fn failed(status: u16, counts: Counts, code: &str) -> Reply {
    let mut fields = json!({"ok":false,"delivered":false,"deduped":false,"error":code});
    if code == "PUSH_DELIVERY_INCOMPLETE" {
        fields["partial"] = json!(counts.delivery_count > 0);
    }
    stats_reply(status, counts, fields)
}

fn conflict() -> Reply {
    reject(409, "IDEMPOTENCY_KEY_REUSE", Some("dedupeKey"))
}

async fn send(app: &App, key: &str, hash: &str, payload: &Value) -> Reply {
    let path = app.data_root.join("push_notification_receipts.json");
    let store = &app.push_delivery.business.receipts;
    {
        let mut store = store.lock().await;
        if store.is_none() {
            let read_path = path.clone();
            let receipts = tokio::task::spawn_blocking(move || load(&read_path))
                .await
                .unwrap_or_default();
            *store = Some((receipts, true));
        }
        let (receipts, persisted) = store.as_mut().unwrap();
        prune(receipts);
        if let Some(row) = receipts.get(key) {
            if row.payload_hash != hash {
                return conflict();
            }
            if !*persisted {
                *persisted = persist(path, receipts.clone()).await;
            }
            return success(row, true, *persisted);
        }
    }
    let stats = match deliver(app, payload).await {
        Ok(stats) => stats,
        Err(_) => return failed(502, Counts::default(), "PUSH_DELIVERY_ERROR"),
    };
    if stats.subscriber_count == 0 {
        return failed(503, stats, "NO_PUSH_SUBSCRIBERS");
    }
    if stats.failure_count > 0 {
        return failed(502, stats, "PUSH_DELIVERY_INCOMPLETE");
    }
    let receipt = Receipt {
        payload_hash: hash.into(),
        delivered_at: now_ms(),
        stats,
    };
    let mut store = store.lock().await;
    let (receipts, persisted) = store.as_mut().unwrap();
    receipts.insert(key.into(), receipt.clone());
    prune(receipts);
    *persisted = persist(path, receipts.clone()).await;
    success(&receipt, false, *persisted)
}

pub(super) async fn notify(app: &Arc<App>, input: &Value) -> Reply {
    let payload = match validate(input) {
        Ok(payload) => payload,
        Err(reply) => return reply,
    };
    let key = format!(
        "{:x}",
        Sha256::digest(input["dedupeKey"].as_str().unwrap().as_bytes())
    );
    // Use the legacy JSON field order for hashes of already delivered requests.
    let encoded: Map<String, Value> = FIELDS[..5]
        .iter()
        .map(|(name, _)| ((*name).into(), payload[*name].clone()))
        .collect();
    let hash = format!(
        "{:x}",
        Sha256::digest(Value::Object(encoded).to_string().as_bytes())
    );
    let mut pending = app.push_delivery.business.pending.lock().await;
    let (mut rx, duplicate) = if let Some(old) = pending.get(&key) {
        if old.hash != hash {
            return conflict();
        }
        (old.reply.clone(), true)
    } else {
        let (tx, rx) = watch::channel(None);
        pending.insert(
            key.clone(),
            Pending {
                hash: hash.clone(),
                reply: rx.clone(),
            },
        );
        let app = app.clone();
        tokio::spawn(async move {
            let reply = send(&app, &key, &hash, &payload).await;
            let mut pending = app.push_delivery.business.pending.lock().await;
            tx.send_replace(Some(reply));
            pending.remove(&key);
        });
        (rx, false)
    };
    drop(pending);
    let Ok(reply) = rx.wait_for(Option::is_some).await else {
        return failed(502, Counts::default(), "PUSH_DELIVERY_ERROR");
    };
    let mut reply = reply.as_ref().unwrap().clone();
    if duplicate {
        reply.1["deduped"] = json!(true);
    }
    reply
}
