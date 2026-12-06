use crate::error::{MbError, MbResult};
use crate::gateway;
use futures_util::{SinkExt, StreamExt};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;

pub const DEFAULT_TIMEOUT_MS: u64 = 30_000;

type EventHandler = Arc<dyn Fn(Value, Option<String>) + Send + Sync>;
type CloseHandler = Box<dyn FnOnce(String) + Send>;
type PendingRequest = (String, oneshot::Sender<MbResult<Value>>);

struct Inner {
    tx: mpsc::UnboundedSender<Message>,
    next_id: AtomicU64,
    pending: Mutex<HashMap<u64, PendingRequest>>,
    listeners: Mutex<HashMap<String, Vec<(u64, EventHandler)>>>,
    next_listener_id: AtomicU64,
    closed: AtomicBool,
    close_reason: Mutex<Option<String>>,
    on_close: Mutex<Option<CloseHandler>>,
}

#[derive(Clone)]
pub struct CdpClient {
    inner: Arc<Inner>,
    pub url: String,
}

impl CdpClient {
    pub async fn connect(url: &str, timeout_ms: u64) -> MbResult<Self> {
        let connect_res = timeout(
            Duration::from_millis(timeout_ms),
            tokio_tungstenite::connect_async(url),
        )
        .await
        .map_err(|_| {
            MbError::new(
                "cdp_timeout",
                format!(
                    "timed out connecting to {} after {timeout_ms}ms",
                    gateway::redact(url)
                ),
            )
        })?
        .map_err(|e| {
            MbError::new(
                "cdp_connect",
                format!("failed to connect to {}: {e}", gateway::redact(url)),
            )
        })?;

        let (ws_stream, _resp) = connect_res;
        let (mut ws_write, mut ws_read) = ws_stream.split();
        let (tx, mut rx) = mpsc::unbounded_channel::<Message>();

        let inner = Arc::new(Inner {
            tx,
            next_id: AtomicU64::new(1),
            pending: Mutex::new(HashMap::new()),
            listeners: Mutex::new(HashMap::new()),
            next_listener_id: AtomicU64::new(1),
            closed: AtomicBool::new(false),
            close_reason: Mutex::new(None),
            on_close: Mutex::new(None),
        });

        let write_inner = inner.clone();
        tokio::spawn(async move {
            while let Some(msg) = rx.recv().await {
                if ws_write.send(msg).await.is_err() {
                    break;
                }
            }
            let _ = ws_write.close().await;
            drop(write_inner);
        });

        let read_inner = inner.clone();
        tokio::spawn(async move {
            let mut reason = String::from("connection closed");
            while let Some(frame) = ws_read.next().await {
                match frame {
                    Ok(Message::Text(text)) => {
                        if let Ok(msg) = serde_json::from_str::<Value>(&text) {
                            handle_incoming(&read_inner, msg);
                        }
                    }
                    Ok(Message::Binary(bin)) => {
                        if let Ok(msg) = serde_json::from_slice::<Value>(&bin) {
                            handle_incoming(&read_inner, msg);
                        }
                    }
                    Ok(Message::Ping(p)) => {
                        let _ = read_inner.tx.send(Message::Pong(p));
                    }
                    Ok(Message::Close(cf)) => {
                        if let Some(f) = cf {
                            if !f.reason.is_empty() {
                                reason = f.reason.to_string();
                            }
                        }
                        break;
                    }
                    Err(e) => {
                        reason = format!("websocket error: {e}");
                        break;
                    }
                    _ => {}
                }
            }
            finish_closed(&read_inner, reason);
        });

        Ok(Self {
            inner,
            url: url.to_string(),
        })
    }

    pub fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::SeqCst)
    }

    pub fn set_on_close<F>(&self, cb: Option<F>)
    where
        F: FnOnce(String) + Send + 'static,
    {
        if let Ok(mut guard) = self.inner.on_close.lock() {
            *guard = cb.map(|f| Box::new(f) as Box<dyn FnOnce(String) + Send>);
        }
    }

    pub fn clear_on_close(&self) {
        if let Ok(mut guard) = self.inner.on_close.lock() {
            *guard = None;
        }
    }

    pub fn on<F>(&self, method: &str, handler: F) -> (String, u64)
    where
        F: Fn(Value, Option<String>) + Send + Sync + 'static,
    {
        let id = self.inner.next_listener_id.fetch_add(1, Ordering::SeqCst);
        let arc: EventHandler = Arc::new(handler);
        if let Ok(mut guard) = self.inner.listeners.lock() {
            guard.entry(method.to_string()).or_default().push((id, arc));
        }
        (method.to_string(), id)
    }

    pub fn off(&self, method: &str, listener_id: u64) {
        if let Ok(mut guard) = self.inner.listeners.lock() {
            if let Some(list) = guard.get_mut(method) {
                list.retain(|(id, _)| *id != listener_id);
            }
        }
    }

    pub async fn send(
        &self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
        timeout_ms: u64,
    ) -> MbResult<Value> {
        if self.is_closed() {
            let reason = self
                .inner
                .close_reason
                .lock()
                .ok()
                .and_then(|g| g.clone())
                .unwrap_or_else(|| "connection closed".to_string());
            if let Some(refusal) = gateway::refusal_from_close(&reason) {
                return Err(refusal);
            }
            return Err(MbError::new(
                "cdp_closed",
                format!("{method} abandoned: {reason}"),
            ));
        }

        let id = self.inner.next_id.fetch_add(1, Ordering::SeqCst);
        let mut req = Map::new();
        req.insert("id".into(), json!(id));
        req.insert("method".into(), json!(method));
        req.insert("params".into(), params);
        if let Some(sid) = session_id {
            req.insert("sessionId".into(), json!(sid));
        }
        let body = serde_json::to_string(&Value::Object(req))
            .map_err(|e| MbError::new("cdp_error", format!("serialize {method}: {e}")))?;

        let (otx, orx) = oneshot::channel();
        {
            let mut guard = self.inner.pending.lock().unwrap();
            if self.is_closed() {
                let reason = self
                    .inner
                    .close_reason
                    .lock()
                    .ok()
                    .and_then(|g| g.clone())
                    .unwrap_or_else(|| "connection closed".to_string());
                if let Some(refusal) = gateway::refusal_from_close(&reason) {
                    return Err(refusal);
                }
                return Err(MbError::new(
                    "cdp_closed",
                    format!("{method} abandoned: {reason}"),
                ));
            }
            guard.insert(id, (method.to_string(), otx));
        }

        if self.inner.tx.send(Message::Text(body.into())).is_err() {
            if let Ok(mut guard) = self.inner.pending.lock() {
                guard.remove(&id);
            }
            return Err(MbError::new(
                "cdp_closed",
                format!("{method} abandoned: websocket channel closed"),
            ));
        }

        match timeout(Duration::from_millis(timeout_ms), orx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(MbError::new(
                "cdp_closed",
                format!("{method} abandoned: connection closed"),
            )),
            Err(_) => {
                if let Ok(mut guard) = self.inner.pending.lock() {
                    guard.remove(&id);
                }
                Err(MbError::new(
                    "cdp_timeout",
                    format!("{method} timed out after {timeout_ms}ms"),
                ))
            }
        }
    }

    pub fn close(&self) {
        self.clear_on_close();
        let _ = self.inner.tx.send(Message::Close(None));
        finish_closed(&self.inner, "closed by client".to_string());
    }
}

fn handle_incoming(inner: &Inner, msg: Value) {
    if let Some(id) = msg.get("id").and_then(Value::as_u64) {
        let entry = inner.pending.lock().ok().and_then(|mut g| g.remove(&id));
        if let Some((method, tx)) = entry {
            if let Some(err) = msg.get("error") {
                let message = err
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("CDP error")
                    .to_string();
                let data = err.get("data").cloned().unwrap_or(Value::Null);
                let sid = msg.get("sessionId").cloned().unwrap_or(Value::Null);
                let _ = tx.send(Err(MbError::with_details(
                    "cdp_error",
                    message,
                    json!({ "method": method, "data": data, "sessionId": sid }),
                )));
            } else {
                let result = msg.get("result").cloned().unwrap_or_else(|| json!({}));
                let _ = tx.send(Ok(result));
            }
        }
        return;
    }

    if let Some(method) = msg.get("method").and_then(Value::as_str) {
        let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));
        let sid = msg
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::to_string);
        let handlers: Vec<EventHandler> = inner
            .listeners
            .lock()
            .ok()
            .and_then(|g| {
                g.get(method)
                    .map(|v| v.iter().map(|(_, h)| h.clone()).collect())
            })
            .unwrap_or_default();
        for h in handlers {
            h(params.clone(), sid.clone());
        }
    }
}

fn finish_closed(inner: &Inner, reason: String) {
    if inner.closed.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Ok(mut g) = inner.close_reason.lock() {
        *g = Some(reason.clone());
    }
    let refusal = gateway::refusal_from_close(&reason);
    let pending: Vec<PendingRequest> = inner
        .pending
        .lock()
        .map(|mut g| g.drain().map(|(_, request)| request).collect())
        .unwrap_or_default();
    for (method, tx) in pending {
        let err = refusal
            .clone()
            .unwrap_or_else(|| MbError::new("cdp_closed", format!("{method} abandoned: {reason}")));
        let _ = tx.send(Err(err));
    }
    let cb = inner.on_close.lock().ok().and_then(|mut g| g.take());
    if let Some(f) = cb {
        f(reason);
    }
}

pub fn is_session_gone(message: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"(?i)Session with given id not found|No target with given id|Target closed|Cannot find context").unwrap()
    });
    re.is_match(message)
}

pub async fn fetch_version(host: &str, port: u16, timeout_ms: u64) -> MbResult<Value> {
    let url = format!("http://{host}:{port}/json/version");
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(timeout_ms))
        .build()
        .map_err(|e| MbError::new("cdp_http", format!("http client: {e}")))?;
    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| MbError::new("cdp_http", format!("GET {url}: {e}")))?;
    if !resp.status().is_success() {
        return Err(MbError::new(
            "cdp_http",
            format!("GET {url} returned HTTP {}", resp.status().as_u16()),
        ));
    }
    let data: Value = resp
        .json()
        .await
        .map_err(|e| MbError::new("cdp_http", format!("invalid JSON from {url}: {e}")))?;
    if data
        .get("webSocketDebuggerUrl")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .is_none()
    {
        return Err(MbError::new(
            "cdp_http",
            format!("GET {url} did not include webSocketDebuggerUrl"),
        ));
    }
    Ok(data)
}

pub async fn fetch_version_url(base_url: &str, timeout_ms: u64) -> MbResult<Value> {
    let trimmed = base_url.trim_end_matches('/');
    let url = if trimmed.ends_with("/json/version") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/json/version")
    };
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(timeout_ms))
        .build()
        .map_err(|e| MbError::new("cdp_http", format!("http client: {e}")))?;
    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| MbError::new("cdp_http", format!("GET {url}: {e}")))?;
    if !resp.status().is_success() {
        return Err(MbError::new(
            "cdp_http",
            format!("GET {url} returned HTTP {}", resp.status().as_u16()),
        ));
    }
    let data: Value = resp
        .json()
        .await
        .map_err(|e| MbError::new("cdp_http", format!("invalid JSON from {url}: {e}")))?;
    if data
        .get("webSocketDebuggerUrl")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .is_none()
    {
        return Err(MbError::new(
            "cdp_http",
            format!("GET {url} did not include webSocketDebuggerUrl"),
        ));
    }
    Ok(data)
}
