//! Background indexer for full-text message search (`search-index.sqlite`).
//!
//! Keeps the transcript FTS index warm without blocking HTTP search requests:
//! 1. Runs an initial `message_search::sync_all` on boot while exposing
//!    `is_warming(data_root) == true`, then marks `is_warmed(data_root) == true`.
//! 2. Accepts non-blocking per-session turn-end notifications via
//!    `notify_session_updated`, coalescing/deduplicating bursts before running
//!    incremental `message_search::sync_session` in `spawn_blocking`.
//! 3. Runs a safety-net `sync_all` sweep every 5 minutes (300s) to catch any
//!    external transcript edits or deletions.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex, OnceLock,
};
use std::time::Duration;

use multicc_core::{js, task_domain::message_search};
use tokio::sync::mpsc;

use super::{task_routes::native as task_native, App};

const PERIODIC_SYNC_SECS: u64 = 300;
const SESSION_DEBOUNCE_MS: u64 = 100;
const MAX_DEBOUNCE_BATCH: usize = 64;

struct WorkerState {
    warming: Arc<AtomicBool>,
    warmed: Arc<AtomicBool>,
    tx: Option<mpsc::UnboundedSender<String>>,
}

static REGISTRY: OnceLock<Mutex<HashMap<PathBuf, WorkerState>>> = OnceLock::new();

fn registry() -> &'static Mutex<HashMap<PathBuf, WorkerState>> {
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

struct WarmingGuard(Arc<AtomicBool>);

impl Drop for WarmingGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Returns `true` while the background worker's initial boot sync is running
/// for `data_root`.
pub fn is_warming(data_root: &Path) -> bool {
    registry()
        .lock()
        .ok()
        .and_then(|map| {
            map.get(data_root)
                .map(|s| s.warming.load(Ordering::Acquire))
        })
        .unwrap_or(false)
}

/// Returns `true` once the background worker has completed at least one full
/// `sync_all` pass for `data_root`.
pub fn is_warmed(data_root: &Path) -> bool {
    registry()
        .lock()
        .ok()
        .and_then(|map| map.get(data_root).map(|s| s.warmed.load(Ordering::Acquire)))
        .unwrap_or(false)
}

/// Non-blocking nudge telling the background worker to incrementally sync
/// `session_id` (debounced and deduplicated inside the worker).
pub fn notify_session_updated(app: &Arc<App>, session_id: impl Into<String>) {
    let sid = session_id.into();
    let trimmed = sid.trim();
    if trimmed.is_empty() {
        return;
    }
    let tx = registry()
        .lock()
        .ok()
        .and_then(|map| map.get(&app.data_root).and_then(|s| s.tx.clone()));
    if let Some(tx) = tx {
        let _ = tx.send(trimmed.to_owned());
    }
}

async fn run_sync_all(app: &Arc<App>) -> Result<usize, String> {
    let app = Arc::clone(app);
    tokio::task::spawn_blocking(move || {
        let sessions = task_native::records(&app)
            .map(|(sessions, _)| sessions)
            .unwrap_or_default();
        message_search::sync_all(&app.data_root, &sessions)
    })
    .await
    .map_err(|err| err.to_string())?
}

async fn sync_sessions_batch(app: &Arc<App>, session_ids: Vec<String>) {
    if session_ids.is_empty() {
        return;
    }
    let app = Arc::clone(app);
    let result = tokio::task::spawn_blocking(move || {
        let dirs: HashMap<String, String> = app
            .session_records()
            .ok()
            .and_then(|owner| {
                owner
                    .read(|tables| {
                        tables
                            .sessions
                            .values()
                            .filter_map(|rec| {
                                let id = match rec.get("id") {
                                    Some(js::JsValue::String(s)) => s.to_string_lossy(),
                                    _ => return None,
                                };
                                let dir = match rec.get("dirId") {
                                    Some(js::JsValue::String(s)) => s.to_string_lossy(),
                                    _ => String::new(),
                                };
                                Some((id, dir))
                            })
                            .collect::<HashMap<_, _>>()
                    })
                    .ok()
            })
            .unwrap_or_default();
        for sid in session_ids {
            let dir = dirs.get(&sid).map(String::as_str).unwrap_or("");
            if let Err(err) = message_search::sync_session(&app.data_root, &sid, dir) {
                eprintln!("[multicc/message-search] sync_session({sid}) failed: {err}");
            }
        }
    })
    .await;
    if let Err(err) = result {
        eprintln!("[multicc/message-search] sync_session batch join error: {err}");
    }
}

async fn drain_debounced(rx: &mut mpsc::UnboundedReceiver<String>, first: String) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut batch = Vec::new();
    if seen.insert(first.clone()) {
        batch.push(first);
    }
    let deadline = tokio::time::Instant::now() + Duration::from_millis(SESSION_DEBOUNCE_MS);
    while batch.len() < MAX_DEBOUNCE_BATCH {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, rx.recv()).await {
            Ok(Some(sid)) => {
                if seen.insert(sid.clone()) {
                    batch.push(sid);
                }
            }
            Ok(None) | Err(_) => break,
        }
    }
    while batch.len() < MAX_DEBOUNCE_BATCH {
        match rx.try_recv() {
            Ok(sid) => {
                if seen.insert(sid.clone()) {
                    batch.push(sid);
                }
            }
            Err(_) => break,
        }
    }
    batch
}

/// Start the background message-search indexing worker for `app`.
pub fn start(app: Arc<App>) -> tokio::task::JoinHandle<()> {
    let warming = Arc::new(AtomicBool::new(true));
    let warmed = Arc::new(AtomicBool::new(false));
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    if let Ok(mut map) = registry().lock() {
        map.insert(
            app.data_root.clone(),
            WorkerState {
                warming: Arc::clone(&warming),
                warmed: Arc::clone(&warmed),
                tx: Some(tx),
            },
        );
    }

    tokio::spawn(async move {
        {
            let _guard = WarmingGuard(Arc::clone(&warming));
            match run_sync_all(&app).await {
                Ok(_) => {
                    warmed.store(true, Ordering::Release);
                }
                Err(err) => {
                    eprintln!("[multicc/message-search] initial sync_all failed: {err}");
                }
            }
        }

        let mut interval = tokio::time::interval(Duration::from_secs(PERIODIC_SYNC_SECS));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // Consume the immediate first tick since the initial boot sync just ran.
        interval.tick().await;

        loop {
            tokio::select! {
                maybe_sid = rx.recv() => {
                    let Some(first) = maybe_sid else {
                        break;
                    };
                    let batch = drain_debounced(&mut rx, first).await;
                    sync_sessions_batch(&app, batch).await;
                }
                _ = interval.tick() => {
                    match run_sync_all(&app).await {
                        Ok(_) => {
                            warmed.store(true, Ordering::Release);
                        }
                        Err(err) => {
                            eprintln!("[multicc/message-search] periodic sync_all failed: {err}");
                        }
                    }
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_root_reports_not_warming_and_not_warmed() {
        let missing = PathBuf::from("/tmp/multicc-message-search-worker-never-started");
        assert!(!is_warming(&missing));
        assert!(!is_warmed(&missing));
    }

    #[tokio::test]
    async fn drain_debounced_coalesces_duplicates_preserving_order() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        tx.send("s1".into()).unwrap();
        tx.send("s2".into()).unwrap();
        tx.send("s1".into()).unwrap();
        tx.send("s3".into()).unwrap();
        tx.send("s2".into()).unwrap();
        drop(tx);

        let first = rx.recv().await.unwrap();
        let batch = drain_debounced(&mut rx, first).await;
        assert_eq!(batch, vec!["s1", "s2", "s3"]);
    }
}
