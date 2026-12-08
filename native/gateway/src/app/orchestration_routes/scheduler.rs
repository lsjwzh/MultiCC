//! The standalone gateway holds one connection to the existing SQLite owner
//! and recovers it with bounded backoff if the child process disconnects.
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use multicc_core::{
    orchestration_owner::{OwnerClient, OWNER_PROTOCOL_VERSION},
    orchestration_retention::RetentionPolicy,
};
use serde_json::{json, Value};
use tokio::sync::Notify;

use crate::app::App;

/// Minimum interval between runtime respawn attempts after an owner crash so a
/// persistent spawn/disk failure cannot fork-loop under load.
const RESPAWN_BACKOFF: Duration = Duration::from_secs(1);

#[derive(Default)]
struct OwnerSlot {
    root: Option<PathBuf>,
    binary: Option<PathBuf>,
    client: Option<OwnerClient>,
    last_error: Option<String>,
    last_spawn_attempt: Option<Instant>,
    restarts: u64,
}

impl OwnerSlot {
    fn spawn_owner(binary: &Path, root: &Path) -> Result<OwnerClient, String> {
        let mut settings = serde_json::Map::new();
        for key in [
            "ENABLED",
            "TASK_DAYS",
            "OUTBOX_DAYS",
            "INTERVAL_MS",
            "BATCH_SIZE",
            "MAX_RECORDS",
        ] {
            let name = format!("MULTICC_ORCHESTRATION_RETENTION_{key}");
            if let Ok(value) = std::env::var(&name) {
                settings.insert(name, json!(value));
            }
        }
        let policy = RetentionPolicy::from_env_values(&Value::Object(settings))?;
        OwnerClient::spawn(
            binary,
            &json!({
                "version": OWNER_PROTOCOL_VERSION,
                "file": root.join("orchestration.sqlite"),
                "legacyFile": root.join("orchestration.json"),
                "policy": policy,
                "now": now(),
            }),
            u64::MAX,
        )
    }

    fn ensure_live(&mut self) -> Result<&mut OwnerClient, String> {
        let (Some(root), Some(binary)) = (self.root.as_deref(), self.binary.as_deref()) else {
            return Err("orchestration owner has not started".into());
        };
        let needs_respawn = !self.client.as_ref().is_some_and(|c| !c.is_failed());
        if needs_respawn {
            // Reap any poisoned child before attempting respawn.
            self.client = None;
            if let Some(prev) = self.last_spawn_attempt {
                if prev.elapsed() < RESPAWN_BACKOFF {
                    return Err(self
                        .last_error
                        .clone()
                        .unwrap_or_else(|| "orchestration owner disconnected".into()));
                }
            }
            self.last_spawn_attempt = Some(Instant::now());
            match Self::spawn_owner(binary, root) {
                Ok(client) => {
                    self.restarts = self.restarts.saturating_add(1);
                    self.last_error = None;
                    eprintln!(
                        "[multicc-gateway] orchestration owner recovered (restart #{})",
                        self.restarts
                    );
                    self.client = Some(client);
                }
                Err(error) => {
                    self.last_error = Some(error.clone());
                    return Err(error);
                }
            }
        }
        Ok(self.client.as_mut().expect("live orchestration owner"))
    }
}

#[derive(Clone, Default)]
pub(crate) struct Scheduler {
    slot: Arc<Mutex<OwnerSlot>>,
    wake: Arc<Notify>,
    pub(crate) dispatch_admission: Arc<tokio::sync::Mutex<()>>,
}

pub(super) fn now() -> i64 {
    multicc_core::auth_runtime::now_ms() as i64
}

impl Scheduler {
    fn open(&self, root: &Path) -> Result<(), String> {
        let binary = std::env::current_exe().map_err(|error| error.to_string())?;
        self.open_with_binary(root, &binary)
    }

    fn open_with_binary(&self, root: &Path, binary: &Path) -> Result<(), String> {
        let mut slot = self
            .slot
            .lock()
            .map_err(|_| "orchestration owner lock poisoned".to_owned())?;
        if slot.root.is_some() {
            return Err("orchestration owner already started".into());
        }
        let owner = OwnerSlot::spawn_owner(binary, root)?;
        slot.root = Some(root.to_path_buf());
        slot.binary = Some(binary.to_path_buf());
        slot.client = Some(owner);
        slot.last_error = None;
        slot.last_spawn_attempt = Some(Instant::now());
        Ok(())
    }

    /// Reports whether the orchestration owner is healthy for readiness probes.
    /// Returns `(true, None)` when orchestration has not been initialized (e.g.
    /// `--node` mode or minimal harnesses) or when the active client is live.
    pub(crate) fn health(&self) -> (bool, Option<String>) {
        let Ok(slot) = self.slot.lock() else {
            return (false, Some("orchestration owner lock poisoned".into()));
        };
        if slot.root.is_none() {
            return (true, None);
        }
        if slot.client.as_ref().is_some_and(|c| !c.is_failed()) {
            (true, None)
        } else {
            (
                false,
                slot.last_error
                    .clone()
                    .or_else(|| Some("orchestration owner disconnected".into())),
            )
        }
    }

    pub(crate) fn with<T>(
        &self,
        f: impl FnOnce(&mut OwnerClient) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut slot = self
            .slot
            .lock()
            .map_err(|_| "orchestration owner lock poisoned".to_owned())?;
        let owner = slot.ensure_live()?;
        let result = f(owner);
        // Never implicitly replay a failed command (it might have committed
        // before the reply was lost), but drop a poisoned client immediately so
        // readiness reflects the fault and the next call/tick can respawn.
        let poisoned = slot.client.as_ref().is_some_and(OwnerClient::is_failed);
        if poisoned {
            slot.client = None;
            if let Err(ref error) = result {
                slot.last_error = Some(error.clone());
            }
        }
        result
    }

    pub(crate) fn request_blocking(&self, op: &str, input: &Value) -> Result<Value, String> {
        self.with(|owner| owner.request(op, input))
    }

    pub(crate) async fn request(&self, op: &'static str, input: Value) -> Result<Value, String> {
        let scheduler = self.clone();
        blocking(move || scheduler.request_blocking(op, &input)).await
    }

    pub(crate) fn wake(&self) {
        self.wake.notify_one();
    }
}

pub(super) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|error| error.to_string())?
}

pub(crate) async fn initialize(app: &App) -> Result<Vec<(String, Value)>, String> {
    let root = app.data_root.clone();
    let scheduler = app.orchestration.clone();
    blocking(move || scheduler.open(&root)).await?;
    Ok(crate::ws_chat_native::recover_native_writers(app).await)
}

pub(crate) async fn start(
    app: &Arc<App>,
    recovered_turns: Vec<(String, Value)>,
) -> Result<tokio::task::JoinHandle<()>, String> {
    crate::ws_chat_native::recover_shell_queue(app, recovered_turns).await?;
    let app = Arc::downgrade(app);
    Ok(tokio::spawn(async move {
        loop {
            let Some(app) = app.upgrade() else { break };
            if let Err(error) = super::native::drain(&app).await {
                eprintln!("[multicc-gateway] orchestration wake failed: {error}");
            }
            let wake = Arc::clone(&app.orchestration.wake);
            drop(app);
            tokio::select! {
                _ = wake.notified() => {},
                _ = tokio::time::sleep(Duration::from_secs(1)) => {},
            }
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn health_tracks_owner_failure_and_backoff_guards_respawn() {
        let scheduler = Scheduler::default();
        // Before `open`, health stays ready (e.g. non-orchestration harness).
        assert_eq!(scheduler.health(), (true, None));

        // Simulate an initialized scheduler whose owner disconnected.
        {
            let mut slot = scheduler.slot.lock().unwrap();
            slot.root = Some(PathBuf::from("/nonexistent-root"));
            slot.binary = Some(PathBuf::from("/nonexistent-binary"));
            slot.client = None;
            slot.last_error = Some("ORCHESTRATION_SQLITE_ERROR:owner transport failed".into());
            slot.last_spawn_attempt = Some(Instant::now());
        }
        let (ok, reason) = scheduler.health();
        assert!(!ok);
        assert!(reason
            .as_deref()
            .is_some_and(|r| r.contains("owner transport failed")));

        // Within backoff window, `with` returns the recorded error immediately.
        let err = scheduler
            .with(|_| Ok(()))
            .expect_err("disconnected owner must fail while in backoff");
        assert!(err.contains("owner transport failed"), "{err}");
    }
}
