//! Pure-Rust Voice subsystem for `--no-node` mode:
//! * Voice settings (.env + runtime overlay), readiness, words/vocab/hotwords
//! * Local ASR model resumable downloader (`~/.multicc/asr-models`)
//! * Qwen Audio managed runtime detector & installer (`~/.multicc/runtimes/voice`)
//! * Qwen Audio child supervisor (`qwen-audio-agent` + `multicc-gateway voice-acp-agent`)
//! * Global/Fleet voice gateway records & launch ticket registry
//! * `/voice-gateway/web` HTTP + WebSocket reverse proxy

pub mod asr_installer;
pub mod codex_transcribe;
pub mod gateway_service;
pub mod local_asr;
pub mod proxy;
pub mod qwen_installer;
pub mod settings;
pub mod supervisor;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use multicc_core::session_records::SessionRecords;
use serde_json::{json, Map, Value};

use self::asr_installer::AsrInstaller;
use self::gateway_service::LaunchRegistry;
use self::local_asr::LocalAsrEngine;
use self::qwen_installer::QwenAudioInstaller;
use self::settings::VoiceSettingsStore;
use self::supervisor::QwenAudioSupervisor;

pub struct VoiceNativeRuntime {
    pub settings: Arc<VoiceSettingsStore>,
    pub asr_installer: Arc<AsrInstaller>,
    pub local_asr: Arc<LocalAsrEngine>,
    pub qwen_installer: Arc<QwenAudioInstaller>,
    pub supervisor: Arc<QwenAudioSupervisor>,
    pub launches: Arc<LaunchRegistry>,
    router_cwd: PathBuf,
}

impl VoiceNativeRuntime {
    pub fn new(package_root: &Path, data_root: &Path, home_dir: &Path, public_port: u16) -> Self {
        let settings = Arc::new(VoiceSettingsStore::new(package_root, data_root, home_dir));
        let asr_installer = Arc::new(AsrInstaller::new(home_dir));
        let local_asr = Arc::new(LocalAsrEngine::new(package_root, home_dir));
        let qwen_installer = Arc::new(QwenAudioInstaller::new(home_dir));
        let router_cwd = qwen_installer.runtime_root().join("voice-router");
        let supervisor = Arc::new(QwenAudioSupervisor::new(
            package_root,
            public_port,
            Arc::clone(&settings),
            Arc::clone(&qwen_installer),
        ));
        Self {
            settings,
            asr_installer,
            local_asr,
            qwen_installer,
            supervisor,
            launches: Arc::new(LaunchRegistry::new()),
            router_cwd,
        }
    }

    pub fn base_url(&self) -> String {
        self.supervisor.base_url()
    }

    pub fn launch_descriptor(&self) -> Value {
        gateway_service::launch_descriptor(&self.supervisor.gateway_bin(), &self.base_url())
    }

    pub async fn active_global_port(&self) -> Option<u16> {
        self.supervisor.active_global_port().await
    }

    pub fn qwen_runtime_status(&self) -> Value {
        self.qwen_installer.status()
    }

    pub fn settings_facts(&self) -> Value {
        self.settings.settings_facts(
            &self.asr_installer,
            &self.local_asr,
            self.qwen_installer.status(),
        )
    }

    pub fn readiness_facts(&self) -> Value {
        self.settings
            .readiness_facts(&self.asr_installer, &self.local_asr)
    }

    pub async fn apply_settings(
        &self,
        updates: &Map<String, Value>,
        records: Option<&SessionRecords>,
    ) -> Result<(), String> {
        let qwen_changed = self
            .settings
            .apply_settings(updates)
            .map_err(|e| format!("保存语音配置失败: {e}"))?;
        self.local_asr.invalidate_library_cache();
        if qwen_changed {
            if let Some(records) = records {
                if gateway_service::is_global_gateway_enabled(records) {
                    let sup = Arc::clone(&self.supervisor);
                    // Restart in the background if already running or reconcile if API key just became ready.
                    sup.restart_global(records).await;
                }
            }
        }
        Ok(())
    }

    pub fn start_asr_download(
        &self,
        model_id: Option<&str>,
        client: reqwest::Client,
    ) -> Result<Value, String> {
        let selected = self.local_asr.active_model(&self.settings);
        let target = match model_id {
            Some(id) => multicc_core::asr_model_installer::find_model(id)
                .ok_or_else(|| format!("未知离线模型: {id}"))?,
            None => selected,
        };
        self.local_asr.invalidate_library_cache();
        let local_asr = Arc::clone(&self.local_asr);
        let on_done: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            local_asr.invalidate_library_cache();
        });
        let status =
            self.asr_installer
                .start_download_for_model(target, selected, client, Some(on_done));
        Ok(json!({ "status": status }))
    }

    pub fn select_asr_model(&self, model_id: &str) -> Result<Value, String> {
        let model = multicc_core::asr_model_installer::find_model(model_id)
            .ok_or_else(|| format!("未知离线模型: {model_id}"))?;
        let mut updates = Map::new();
        updates.insert(
            "ASR_LOCAL_MODEL".to_string(),
            Value::String(model.id.to_string()),
        );
        self.settings
            .apply_settings(&updates)
            .map_err(|e| format!("保存本地离线模型选择失败: {e}"))?;
        self.local_asr.invalidate_library_cache();
        let status = self.asr_installer.status_for(model);
        Ok(json!({ "status": status }))
    }

    pub fn cancel_asr_download(&self) -> Value {
        let selected = self.local_asr.active_model(&self.settings);
        let (cancelled, status) = self.asr_installer.cancel_download_for(selected);
        json!({ "cancelled": cancelled, "status": status })
    }

    pub fn start_qwen_install(
        &self,
        client: reqwest::Client,
        records: Option<Arc<SessionRecords>>,
    ) -> (bool, Value) {
        let on_done: Option<Arc<dyn Fn() + Send + Sync>> = records.map(|records| {
            let sup = Arc::clone(&self.supervisor);
            Arc::new(move || {
                let sup = Arc::clone(&sup);
                let records = Arc::clone(&records);
                tokio::spawn(async move {
                    sup.reconcile_global(&records).await;
                });
            }) as Arc<dyn Fn() + Send + Sync>
        });
        self.qwen_installer.start_install(client, on_done)
    }

    pub fn global_get(&self, records: &SessionRecords) -> Value {
        gateway_service::global_get(records, &self.base_url())
    }

    pub async fn global_put(
        &self,
        records: Arc<SessionRecords>,
        options: &Value,
        auto_install: bool,
        client: reqwest::Client,
    ) -> Result<(bool, Value), String> {
        let (created, gateway) = gateway_service::global_put(&records, options, &self.router_cwd)?;
        let enabled = gateway.get("enabled").and_then(Value::as_bool) == Some(true);
        if enabled {
            if self.qwen_installer.resolve_installed().is_none() && auto_install {
                self.start_qwen_install(client, Some(Arc::clone(&records)));
            } else {
                let sup = Arc::clone(&self.supervisor);
                let rec = Arc::clone(&records);
                tokio::spawn(async move {
                    sup.reconcile_global(&rec).await;
                });
            }
        } else {
            self.supervisor.stop_global(Some(&records)).await;
        }
        Ok((created, gateway))
    }

    pub async fn global_remove(&self, records: &SessionRecords) -> Result<(), String> {
        gateway_service::global_remove(records)?;
        self.supervisor.stop_global(Some(records)).await;
        Ok(())
    }

    pub async fn global_runtime(&self, records: &SessionRecords) -> Value {
        self.supervisor.status_global(Some(records)).await
    }

    pub async fn global_restart(&self, records: &SessionRecords) -> Value {
        self.supervisor.restart_global(records).await
    }

    pub async fn launch_begin(
        &self,
        records: &SessionRecords,
        source_session_id: Option<&str>,
    ) -> Result<(Value, String, Value), String> {
        if !gateway_service::has_global_gateway(records) {
            return Err("voice_gateway_not_found".to_string());
        }
        if !gateway_service::is_global_gateway_enabled(records) {
            return Err("voice_gateway_disabled".to_string());
        }
        // Make sure __voice_router__ exists for global launches.
        if source_session_id.map(str::trim).unwrap_or("").is_empty() {
            gateway_service::ensure_voice_router(records, &self.router_cwd)?;
        }
        let (launch, target_session_id) = self.launches.issue(records, source_session_id)?;
        let status = self.supervisor.start_global(records).await;
        Ok((launch, target_session_id, status))
    }

    pub fn launch_resolve(
        &self,
        records: &SessionRecords,
        launch_id: &str,
    ) -> Result<Value, String> {
        self.launches.resolve(records, launch_id)
    }

    pub fn launch_revoke(&self, launch_id: &str) {
        self.launches.revoke(launch_id);
    }

    pub fn fleet_list(&self, records: &SessionRecords) -> (Vec<Value>, Value) {
        (
            gateway_service::fleet_list(records),
            self.launch_descriptor(),
        )
    }

    pub fn fleet_inspect(
        &self,
        records: &SessionRecords,
        id: &str,
    ) -> Result<(Value, Value), (String, Option<Value>)> {
        let gw = gateway_service::fleet_inspect(records, id)?;
        Ok((gw, self.launch_descriptor()))
    }

    pub fn fleet_ensure(
        &self,
        records: &SessionRecords,
        id: &str,
        options: &Value,
    ) -> Result<(bool, Value, Value), (String, Option<Value>)> {
        let (created, gw) = gateway_service::fleet_ensure(records, id, options)?;
        Ok((created, gw, self.launch_descriptor()))
    }

    pub fn fleet_remove(
        &self,
        records: &SessionRecords,
        id: &str,
    ) -> Result<(String, String), (String, Option<Value>)> {
        gateway_service::fleet_remove(records, id)
    }

    pub async fn fleet_runtime(&self, records: &SessionRecords, id: &str) -> (bool, Value) {
        self.supervisor.fleet_status(records, id).await
    }

    pub async fn fleet_restart(&self, records: &SessionRecords, id: &str) -> (bool, Value) {
        self.supervisor.fleet_restart(records, id).await
    }

    pub async fn reconcile_on_boot(&self, records: &SessionRecords) {
        crate::ws_tls::warmup();
        let local_asr = Arc::clone(&self.local_asr);
        let settings = Arc::clone(&self.settings);
        let asr_installer = Arc::clone(&self.asr_installer);
        tokio::task::spawn_blocking(move || {
            local_asr.warmup_blocking(&settings, &asr_installer);
        });
        // Keep the Qwen Audio Node runtime lazy. Ordinary web dictation uses
        // the browser microphone plus Rust `/ws/voice` and must not start the
        // full-duplex gateway merely because it is enabled in settings. The
        // realtime voice launch path starts it on demand.
        if gateway_service::is_global_gateway_enabled(records) {
            let _ = gateway_service::ensure_voice_router(records, &self.router_cwd);
        }
    }

    pub async fn shutdown(&self) {
        self.supervisor.shutdown().await;
    }
}
