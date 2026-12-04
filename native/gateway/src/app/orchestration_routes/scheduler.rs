//! The standalone gateway holds one connection to the existing SQLite owner.
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use multicc_core::{
    orchestration_owner::{OwnerClient, OWNER_PROTOCOL_VERSION},
    orchestration_retention::RetentionPolicy,
};
use serde_json::{json, Value};
use tokio::sync::Notify;

use crate::app::App;

#[derive(Clone, Default)]
pub(crate) struct Scheduler {
    owner: Arc<OnceLock<Mutex<OwnerClient>>>,
    wake: Arc<Notify>,
    pub(crate) dispatch_admission: Arc<tokio::sync::Mutex<()>>,
}

pub(super) fn now() -> i64 {
    multicc_core::auth_runtime::now_ms() as i64
}

impl Scheduler {
    fn open(&self, root: &Path) -> Result<(), String> {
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
        let binary = std::env::current_exe().map_err(|error| error.to_string())?;
        let owner = OwnerClient::spawn(
            &binary,
            &json!({
                "version": OWNER_PROTOCOL_VERSION, "file": root.join("orchestration.sqlite"),
                "legacyFile": root.join("orchestration.json"), "policy": policy, "now": now(),
            }),
            u64::MAX,
        )?;
        self.owner
            .set(Mutex::new(owner))
            .map_err(|_| "orchestration owner already started".into())
    }

    pub(crate) fn with<T>(
        &self,
        f: impl FnOnce(&mut OwnerClient) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut owner = self
            .owner
            .get()
            .ok_or("orchestration owner has not started")?
            .lock()
            .map_err(|_| "orchestration owner lock poisoned")?;
        f(&mut owner)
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
