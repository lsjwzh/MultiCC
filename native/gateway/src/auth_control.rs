//! Local pure-Rust authentication runtime & vault owner.
//!
//! Owns the access token, shutdown flag, revision, one-use WebSocket tickets,
//! file-backed vault, and loopback capability verification. Uninstalled/invalid
//! tokens fail closed so auth-gated routes never silently degrade.

use multicc_core::{
    auth_runtime::{AuthRuntime, Request, Response, Snapshot},
    auth_security,
    vault_store::FileVault,
};
use std::{
    io,
    path::Path,
    sync::{Arc, Mutex, OnceLock},
};

struct LocalOwner {
    runtime: Mutex<Option<Arc<Mutex<AuthRuntime>>>>,
    vault: Option<Arc<FileVault>>,
}

#[derive(Default)]
pub struct Bridge {
    active_capability: Mutex<Option<String>>,
    local: OnceLock<LocalOwner>,
}

impl Bridge {
    /// Takes ownership of the authentication runtime with a non-empty secret.
    ///
    /// Fails closed: an empty or oversized token installs nothing.
    pub fn install_local(&self, secret: String) -> Result<(), &'static str> {
        if secret.is_empty() {
            return Err("ACCESS_TOKEN is empty");
        }
        AuthRuntime::validate_secret(&secret)?;
        self.local
            .set(LocalOwner {
                runtime: Mutex::new(Some(Arc::new(Mutex::new(AuthRuntime::new(secret))))),
                vault: None,
            })
            .map_err(|_| "local authentication runtime is already installed")
    }

    /// Initialize the standalone owners before accepting requests.
    ///
    /// When `ACCESS_TOKEN` is absent or empty, installs a local [`AuthRuntime`]
    /// with an empty secret so loopback clients (`127.0.0.1`/`::1`) work in
    /// tokenless mode while non-local requests are rejected by `http_gate`
    /// (`403 AUTH_REQUIRED` / `302 /login`). When `ACCESS_TOKEN` is present but
    /// invalid (e.g. exceeds the frame limit), leaves the runtime uninstalled so
    /// auth-gated routes fail closed with 503 `auth_runtime_unavailable`.
    ///
    /// Returns `Ok(true)` when a non-empty token is configured, `Ok(false)` for
    /// tokenless loopback-only mode, and `Err(...)` when a supplied token
    /// failed validation.
    pub fn initialize_native(
        &self,
        data_root: &Path,
        secret: Option<String>,
    ) -> Result<bool, &'static str> {
        let secret = secret.filter(|value| !value.is_empty());
        let valid = secret
            .as_deref()
            .map_or(Ok(()), AuthRuntime::validate_secret);
        let has_token = secret.is_some() && valid.is_ok();
        let runtime = valid
            .is_ok()
            .then(|| Arc::new(Mutex::new(AuthRuntime::new(secret.unwrap_or_default()))));
        self.local
            .set(LocalOwner {
                runtime: Mutex::new(runtime),
                vault: Some(Arc::new(FileVault::new(data_root))),
            })
            .map_err(|_| "local authentication and vault owners are already installed")?;
        valid.map(|()| has_token)
    }

    pub fn local_runtime(&self) -> Option<Arc<Mutex<AuthRuntime>>> {
        self.local
            .get()?
            .runtime
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn with_local_runtime<T>(&self, call: impl FnOnce(&mut AuthRuntime) -> T) -> Option<T> {
        let runtime = self.local_runtime()?;
        let mut runtime = runtime.lock().ok()?;
        Some(call(&mut runtime))
    }

    /// Update or clear the standalone gateway's access token in place.
    /// Increments the runtime revision so existing WS tickets cannot cross
    /// a rotation boundary.
    pub fn set_local_secret(&self, secret: String) -> Result<(), &'static str> {
        AuthRuntime::validate_secret(&secret)?;
        let Some(owner) = self.local.get() else {
            return Err("local authentication runtime is not installed");
        };
        let mut slot = owner.runtime.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(runtime) = slot.as_ref() {
            runtime
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .set_secret(secret)?;
        } else if !secret.is_empty() {
            *slot = Some(Arc::new(Mutex::new(AuthRuntime::new(secret))));
        }
        Ok(())
    }

    pub fn local_vault(&self) -> Option<Arc<FileVault>> {
        self.local.get()?.vault.clone()
    }

    /// Whether this process holds a valid authentication runtime.
    pub fn has_local(&self) -> bool {
        self.local.get().is_some_and(|owner| {
            owner
                .runtime
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some()
        })
    }

    /// Constant-time verification of the internal loopback capability.
    pub fn verify_capability(&self, candidate: &str) -> bool {
        if candidate.is_empty() {
            return false;
        }
        let guard = self
            .active_capability
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard
            .as_deref()
            .is_some_and(|expected| auth_security::timing_safe_equal_text(expected, candidate))
    }

    /// Installs a deterministic loopback capability for gateway integration tests.
    pub fn set_internal_capability(&self, capability: Option<String>) {
        *self
            .active_capability
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = capability;
    }

    /// Publish `shutting_down` so in-flight requests that need a snapshot
    /// answer 503 `SERVER_SHUTTING_DOWN` before the process exits.
    pub fn begin_shutdown(&self) -> bool {
        let Some(state) = self.local_runtime() else {
            return false;
        };
        state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .shutting_down = true;
        true
    }

    pub async fn request(&self, request: Request) -> io::Result<Response> {
        let Some(state) = self.local_runtime() else {
            return Err(io::ErrorKind::NotConnected.into());
        };
        let response = state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .respond(request);
        Ok(response)
    }

    pub async fn snapshot(&self) -> io::Result<Snapshot> {
        match self.request(Request::Snapshot).await? {
            Response::Snapshot(value) => Ok(value),
            _ => Err(io::ErrorKind::InvalidData.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use multicc_core::auth_control as wire;

    #[tokio::test]
    async fn a_local_runtime_answers_snapshots() {
        let bridge = Arc::new(Bridge::default());
        assert!(!bridge.has_local());
        bridge.install_local("local-token".into()).unwrap();
        assert!(bridge.has_local());
        let snapshot = bridge.snapshot().await.unwrap();
        assert_eq!(snapshot.secret, "local-token");
        assert_eq!(snapshot.revision, 0);
        assert!(!snapshot.shutting_down);
        let (first, second, third) =
            tokio::join!(bridge.snapshot(), bridge.snapshot(), bridge.snapshot());
        for snapshot in [first, second, third] {
            assert_eq!(snapshot.unwrap().secret, "local-token");
        }
    }

    #[tokio::test]
    async fn a_local_runtime_fails_closed_on_a_missing_or_oversized_token() {
        let bridge = Bridge::default();
        assert!(bridge.install_local(String::new()).is_err());
        assert!(!bridge.has_local());
        assert!(bridge.install_local("x".repeat(wire::MAX_FRAME)).is_err());
        assert!(!bridge.has_local());
        assert!(bridge.snapshot().await.is_err());
    }

    #[tokio::test]
    async fn initialize_native_installs_loopback_mode_without_token_and_fails_closed_on_oversized()
    {
        let temp = std::env::temp_dir().join(format!(
            "multicc-auth-control-native-{}",
            std::process::id()
        ));
        let tokenless = Bridge::default();
        assert_eq!(tokenless.initialize_native(&temp, None), Ok(false));
        assert!(tokenless.has_local());
        let snap = tokenless.snapshot().await.unwrap();
        assert!(snap.secret.is_empty());
        assert!(!snap.shutting_down);

        let oversized = Bridge::default();
        assert!(oversized
            .initialize_native(&temp, Some("x".repeat(wire::MAX_FRAME)))
            .is_err());
        assert!(!oversized.has_local());
        assert!(oversized.snapshot().await.is_err());
    }

    #[tokio::test]
    async fn local_tickets_follow_revision_path_and_metadata_rules() {
        let bridge = Bridge::default();
        bridge.install_local("token".into()).unwrap();
        let issue = |revision: u64, path: &str, metadata: serde_json::Value| Request::IssueTicket {
            revision,
            path: path.into(),
            metadata,
        };
        let Response::Ticket {
            ticket,
            path,
            expires_at,
        } = bridge
            .request(issue(0, "/ws/test", serde_json::json!({"requestId": "r"})))
            .await
            .unwrap()
        else {
            panic!("a fresh revision must mint a ticket")
        };
        assert_eq!(ticket.len(), 32);
        assert_eq!(path, "/ws/test");
        assert!(expires_at > 0.0);
        assert!(matches!(
            bridge
                .request(issue(1, "/ws/test", serde_json::json!({})))
                .await
                .unwrap(),
            Response::Stale
        ));
        assert!(matches!(
            bridge
                .request(issue(0, "http://elsewhere.test/ws", serde_json::json!({})))
                .await
                .unwrap(),
            Response::Invalid
        ));
        assert!(matches!(
            bridge
                .request(issue(
                    0,
                    "/ws/test",
                    serde_json::json!(["not", "an", "object"])
                ))
                .await
                .unwrap(),
            Response::Invalid
        ));
    }

    #[tokio::test]
    async fn local_shutdown_marks_the_snapshot_and_refuses_new_tickets() {
        let bridge = Bridge::default();
        bridge.install_local("token".into()).unwrap();
        assert!(!bridge.snapshot().await.unwrap().shutting_down);
        assert!(bridge.begin_shutdown());
        assert!(bridge.snapshot().await.unwrap().shutting_down);
        assert!(matches!(
            bridge
                .request(Request::IssueTicket {
                    revision: 0,
                    path: "/ws/test".into(),
                    metadata: serde_json::json!({}),
                })
                .await
                .unwrap(),
            Response::Stale
        ));
        assert!(!Bridge::default().begin_shutdown());
    }
}
