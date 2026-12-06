//! RFC 8291 payload encryption and RFC 8292 VAPID for browser subscriptions.
use std::{collections::BTreeMap, io, path::Path, time::Duration};

use base64::{
    engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD},
    Engine,
};
use futures_util::{stream, StreamExt};
use ring::{
    aead, agreement, hmac,
    rand::{SecureRandom, SystemRandom},
    signature::{self, EcdsaKeyPair},
};
use serde_json::{json, Value};
use url::Url;

use super::{key_pair, subscriptions, Vapid};
use crate::{app::App, outbound::Request};

const RECORD_SIZE: usize = 4096;
const OVERHEAD: usize = 16 + 4 + 1 + 65 + 1 + 16;

#[derive(Clone, Copy, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Counts {
    pub subscriber_count: usize,
    pub delivery_count: usize,
    pub failure_count: usize,
    pub stale_count: usize,
    pub remaining_subscriber_count: usize,
}

impl Counts {
    pub fn public(self) -> Value {
        json!({"subscriber_count":self.subscriber_count, "delivery_count":self.delivery_count,
            "failure_count":self.failure_count, "stale_count":self.stale_count,
            "remaining_subscriber_count":self.remaining_subscriber_count})
    }
}

fn decode(value: &Value) -> Option<Vec<u8>> {
    let text = value.as_str()?;
    URL_SAFE_NO_PAD
        .decode(text)
        .or_else(|_| URL_SAFE.decode(text))
        .ok()
}

fn digest(key: &[u8], data: &[u8]) -> hmac::Tag {
    hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), data)
}

// Each output in RFC 8291 here fits into a single SHA-256 expansion block.
fn expand(prk: &[u8], info: &[u8]) -> hmac::Tag {
    let mut block = info.to_vec();
    block.push(1);
    digest(prk, &block)
}

fn encrypt(payload: &[u8], subscription: &Value, rng: &SystemRandom) -> Option<Vec<u8>> {
    let remote = decode(&subscription["keys"]["p256dh"])?;
    let auth = decode(&subscription["keys"]["auth"])?;
    if payload.len() + OVERHEAD > RECORD_SIZE || remote.len() != 65 || auth.len() != 16 {
        return None;
    }
    let ephemeral = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, rng).ok()?;
    let local = ephemeral.compute_public_key().ok()?;
    let peer = agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, &remote);
    let mut salt = [0; 16];
    rng.fill(&mut salt).ok()?;
    let prk = agreement::agree_ephemeral(ephemeral, &peer, |shared| {
        let secret = digest(&auth, shared);
        let mut info = b"WebPush: info\0".to_vec();
        info.extend_from_slice(&remote);
        info.extend_from_slice(local.as_ref());
        let ikm = expand(secret.as_ref(), &info);
        digest(&salt, ikm.as_ref())
    })
    .ok()?;
    let key = expand(prk.as_ref(), b"Content-Encoding: aes128gcm\0");
    let nonce = expand(prk.as_ref(), b"Content-Encoding: nonce\0");
    let key = aead::UnboundKey::new(&aead::AES_128_GCM, &key.as_ref()[..16]).ok()?;
    let nonce = aead::Nonce::try_assume_unique_for_key(&nonce.as_ref()[..12]).ok()?;
    let key = aead::LessSafeKey::new(key);
    let mut plaintext = payload.to_vec();
    plaintext.push(2);
    key.seal_in_place_append_tag(nonce, aead::Aad::empty(), &mut plaintext)
        .ok()?;

    let mut body = salt.to_vec();
    body.extend_from_slice(&(RECORD_SIZE as u32).to_be_bytes());
    body.push(local.as_ref().len() as u8);
    body.extend_from_slice(local.as_ref());
    body.extend_from_slice(&plaintext);
    Some(body)
}

fn authorization(key: &Vapid, url: &Url, rng: &SystemRandom) -> Option<String> {
    let public = URL_SAFE_NO_PAD.decode(&key.public).ok()?;
    let signer = EcdsaKeyPair::from_private_key_and_public_key(
        &signature::ECDSA_P256_SHA256_FIXED_SIGNING,
        &key.private,
        &public,
        rng,
    )
    .ok()?;
    let subject =
        std::env::var("VAPID_SUBJECT").unwrap_or_else(|_| "mailto:admin@multicc.local".into());
    let head = URL_SAFE_NO_PAD.encode(br#"{"typ":"JWT","alg":"ES256"}"#);
    let claims = URL_SAFE_NO_PAD.encode(
        json!({
            "aud":url.origin().ascii_serialization(),
            "exp":crate::app::now_ms() / 1000 + 12 * 60 * 60,
            "sub":subject,
        })
        .to_string(),
    );
    let data = format!("{head}.{claims}");
    let signature = signer.sign(rng, data.as_bytes()).ok()?;
    let signature = URL_SAFE_NO_PAD.encode(signature.as_ref());
    Some(format!("vapid t={data}.{signature}, k={}", key.public))
}

enum ResultKind {
    Delivered,
    Stale,
    Failed,
}

async fn send(app: &App, key: &Vapid, row: &Value, payload: &[u8]) -> ResultKind {
    let Some(url) = row["endpoint"].as_str().and_then(|s| Url::parse(s).ok()) else {
        return ResultKind::Failed;
    };
    let local_http = url.scheme() == "http"
        && url
            .host_str()
            .is_some_and(multicc_core::outbound_proxy::is_loopback);
    if (url.scheme() != "https" && !local_http)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return ResultKind::Failed;
    }
    let rng = SystemRandom::new();
    let (Some(body), Some(auth)) = (encrypt(payload, row, &rng), authorization(key, &url, &rng))
    else {
        return ResultKind::Failed;
    };
    let request = Request {
        method: reqwest::Method::POST,
        url,
        headers: vec![
            ("Content-Encoding".into(), "aes128gcm".into()),
            ("Content-Type".into(), "application/octet-stream".into()),
            ("TTL".into(), "2419200".into()),
            ("Authorization".into(), auth),
        ],
        body: Some(body),
        timeout: Duration::from_secs(8),
        follow_redirects: false,
        max_body: Some(64 * 1024),
    };
    match app.outbound.send(request).await.map(|reply| reply.status) {
        Ok(200..=299) => ResultKind::Delivered,
        Ok(404 | 410) => ResultKind::Stale,
        _ => ResultKind::Failed,
    }
}

fn prune(file: &Path, stale: &[Value]) -> io::Result<()> {
    let _lock = multicc_core::provider_store::lock(file).map_err(io::Error::other)?;
    let mut live = subscriptions(file)?;
    let before = live.len();
    // A replacement registered during the send belongs to a later generation.
    live.retain(|row| !stale.contains(row));
    if live.len() != before {
        multicc_core::state_file::write_json_atomic(file, &Value::Array(live))?;
    }
    Ok(())
}

fn translated_english_payload(payload: &Value) -> Option<Value> {
    match payload["type"]
        .as_str()
        .filter(|_| payload["locale"] == "zh")
    {
        Some("waiting" | "succeeded" | "error") => {
            let mut translated = payload.clone();
            let spec = payload["classifyState"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| payload["type"].as_str().unwrap_or("succeeded"));
            let goal_state = payload["goalState"].as_str();
            let label =
                multicc_core::push_routes::notification_title_phrase(spec, "en", goal_state);
            translated["locale"] = json!("en");
            translated["title"] = json!(format!(
                "MultiCC #{}: {label}",
                payload["sessionId"].as_str().unwrap_or_default()
            ));
            Some(translated)
        }
        _ => None,
    }
}

/// Build the string-valued FCM v1 `data` map matching legacy `src/push/fcm-devices.js`.
pub(super) fn build_fcm_data(
    device: &Value,
    payload: &Value,
    english_payload: Option<&Value>,
    event_id: &str,
) -> BTreeMap<String, String> {
    let resolved = if device["locale"] == "en" {
        english_payload.unwrap_or(payload)
    } else {
        payload
    };
    let binding = device["binding"].as_str().unwrap_or_default().to_owned();
    let session_id: String = resolved["sessionId"]
        .as_str()
        .unwrap_or_default()
        .chars()
        .take(160)
        .collect();
    let title_raw = resolved["title"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("MultiCC");
    let title: String = title_raw.chars().take(120).collect();
    let body: String = resolved["body"]
        .as_str()
        .unwrap_or_default()
        .chars()
        .take(600)
        .collect();
    let mut data = BTreeMap::new();
    data.insert("binding".into(), binding);
    data.insert("eventId".into(), event_id.to_owned());
    data.insert("sessionId".into(), session_id);
    data.insert("title".into(), title);
    data.insert("body".into(), body);
    data
}

/// Dispatch `payload` to all active registered FCM devices when
/// `MULTICC_FCM_CREDENTIALS` is configured, pruning any `UNREGISTERED` tokens.
pub(super) async fn dispatch_fcm(app: &App, payload: &Value) {
    if !app.push_delivery.fcm.is_configured() {
        return;
    }
    let root = app.data_root.clone();
    let devices = match tokio::task::spawn_blocking(move || {
        super::native_channels::load_active_fcm_devices(&root)
    })
    .await
    {
        Ok(Ok(devices)) if !devices.is_empty() => devices,
        _ => return,
    };
    let english = translated_english_payload(payload);
    let event_id = multicc_core::random_id::random_uuid_v4()
        .unwrap_or_else(|_| format!("{:x}", crate::app::now_ms()));
    let english_ref = english.as_ref();
    let event_id_ref = event_id.as_str();
    let sends = stream::iter(devices.into_iter().map(|device| async move {
        let data = build_fcm_data(&device, payload, english_ref, event_id_ref);
        let token = device["token"].as_str().unwrap_or_default().to_owned();
        let res = app.push_delivery.fcm.send(&token, &data).await;
        (device, token, res)
    }))
    .buffer_unordered(5);
    tokio::pin!(sends);
    let mut stale: Vec<(String, String, String)> = Vec::new();
    while let Some((device, token, res)) = sends.next().await {
        if res.status == super::fcm_transport::FcmSendStatus::Unregistered {
            stale.push((
                device["id"].as_str().unwrap_or_default().to_owned(),
                device["binding"].as_str().unwrap_or_default().to_owned(),
                token,
            ));
        }
    }
    if !stale.is_empty() {
        let prune_root = app.data_root.clone();
        let _ = tokio::task::spawn_blocking(move || {
            super::native_channels::prune_fcm_devices(&prune_root, &stale)
        })
        .await;
    }
}

async fn broadcast_web_push(app: &App, payload: &Value) -> io::Result<Counts> {
    let file = app.data_root.join("push_subscriptions.json");
    let read_path = file.clone();
    let rows = tokio::task::spawn_blocking(move || subscriptions(&read_path))
        .await
        .map_err(io::Error::other)??;
    if rows.is_empty() {
        return Ok(Counts::default());
    }
    let key = tokio::task::spawn_blocking(key_pair)
        .await
        .map_err(io::Error::other)??;
    let bytes = serde_json::to_vec(payload)?;
    let english = match translated_english_payload(payload) {
        Some(translated) => Some(serde_json::to_vec(&translated)?),
        None => None,
    };
    let mut counts = Counts {
        subscriber_count: rows.len(),
        ..Counts::default()
    };
    let key = &key;
    let deliveries = stream::iter(rows.into_iter().map(|row| {
        let payload = if row["locale"] == "en" {
            english.as_deref().unwrap_or(&bytes)
        } else {
            &bytes
        };
        async move {
            let result = send(app, key, &row, payload).await;
            (row, result)
        }
    }))
    .buffer_unordered(8);
    tokio::pin!(deliveries);
    let mut stale = Vec::new();
    while let Some((row, result)) = deliveries.next().await {
        match result {
            ResultKind::Delivered => counts.delivery_count += 1,
            ResultKind::Stale => stale.push(row),
            ResultKind::Failed => {}
        }
    }
    counts.failure_count = counts.subscriber_count - counts.delivery_count;
    counts.stale_count = stale.len();
    counts.remaining_subscriber_count = counts.subscriber_count - counts.stale_count;
    if !stale.is_empty()
        && !matches!(
            tokio::task::spawn_blocking(move || prune(&file, &stale)).await,
            Ok(Ok(()))
        )
    {
        counts.remaining_subscriber_count = counts.subscriber_count;
    }
    Ok(counts)
}

pub(super) async fn broadcast(app: &App, payload: &Value) -> io::Result<Counts> {
    let (web_result, ()) =
        tokio::join!(broadcast_web_push(app, payload), dispatch_fcm(app, payload));
    web_result
}
