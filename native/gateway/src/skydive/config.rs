use std::path::{Path, PathBuf};
use std::sync::Arc;

use multicc_core::js::{self, JsString};
use multicc_core::vault_store::{AuditContext, FileVault, Upsert};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::{mpsc, Mutex};

use super::backend_bridge::BackendBridge;

const CONFIG_FILE: &str = "skydive.json";
const DASH_KEY: &str = "SKYDIVE_DASHSCOPE_API_KEY";
const VOLC_APP: &str = "SKYDIVE_VOLC_APP_ID";
const VOLC_ACCESS: &str = "SKYDIVE_VOLC_ACCESS_KEY";
const GROUNDING_KEY: &str = "SKYDIVE_GROUNDING_API_KEY";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkydiveConfig {
    #[serde(default = "default_provider")]
    pub omni_provider: String,
    #[serde(default = "default_omni_model")]
    pub omni_model: String,
    #[serde(default = "default_voice")]
    pub voice: String,
    #[serde(default = "default_grounding_mode")]
    pub grounding_mode: String,
    #[serde(default = "default_grounding_model")]
    pub grounding_model: String,
    #[serde(default)]
    pub grounding_base_url: String,
    #[serde(default = "default_idle")]
    pub idle_disconnect_sec: u64,
    #[serde(default = "default_frame_policy")]
    pub frame_policy: String,
    #[serde(default = "default_continuous")]
    pub max_continuous_minutes: u64,
    #[serde(default = "default_confirm")]
    pub confirm_high_risk: bool,
    #[serde(default)]
    pub dashscope_key_configured: bool,
    #[serde(default)]
    pub volc_realtime_configured: bool,
    #[serde(default)]
    pub grounding_key_configured: bool,
    #[serde(default)]
    pub last_verified_at: Option<String>,
    #[serde(default = "default_dash_secret")]
    pub dashscope_secret_name: String,
    #[serde(default = "default_volc_app_secret")]
    pub volc_app_secret_name: String,
    #[serde(default = "default_volc_access_secret")]
    pub volc_access_secret_name: String,
    #[serde(default = "default_grounding_secret")]
    pub grounding_secret_name: String,
}

fn default_provider() -> String {
    "dashscope".into()
}
fn default_omni_model() -> String {
    "qwen3-omni-flash-realtime".into()
}
fn default_voice() -> String {
    "Cherry".into()
}
fn default_grounding_mode() -> String {
    "follow_omni".into()
}
fn default_grounding_model() -> String {
    "Doubao-1.5-UI-TARS".into()
}
fn default_idle() -> u64 {
    45
}
fn default_frame_policy() -> String {
    "dirty_1fps".into()
}
fn default_continuous() -> u64 {
    30
}
fn default_confirm() -> bool {
    true
}
fn default_dash_secret() -> String {
    DASH_KEY.into()
}
fn default_volc_app_secret() -> String {
    VOLC_APP.into()
}
fn default_volc_access_secret() -> String {
    VOLC_ACCESS.into()
}
fn default_grounding_secret() -> String {
    GROUNDING_KEY.into()
}

impl Default for SkydiveConfig {
    fn default() -> Self {
        Self {
            omni_provider: default_provider(),
            omni_model: default_omni_model(),
            voice: default_voice(),
            grounding_mode: default_grounding_mode(),
            grounding_model: default_grounding_model(),
            grounding_base_url: String::new(),
            idle_disconnect_sec: default_idle(),
            frame_policy: default_frame_policy(),
            max_continuous_minutes: default_continuous(),
            confirm_high_risk: true,
            dashscope_key_configured: false,
            volc_realtime_configured: false,
            grounding_key_configured: false,
            last_verified_at: None,
            dashscope_secret_name: DASH_KEY.into(),
            volc_app_secret_name: VOLC_APP.into(),
            volc_access_secret_name: VOLC_ACCESS.into(),
            grounding_secret_name: GROUNDING_KEY.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialView {
    pub id: String,
    pub provider: String,
    pub label: String,
    pub source_kind: String,
    pub secret_name: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentView {
    pub installed: bool,
    pub running: bool,
    pub accessibility: bool,
    pub screen_recording: bool,
    pub ocr: bool,
    pub frame_tap: bool,
    pub lid_guard: bool,
    pub unlock_password: bool,
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct UsageView {
    pub today_seconds: u64,
    pub month_seconds: u64,
    pub today_frames: u64,
    pub month_frames: u64,
    pub estimated_month_cny: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigView {
    #[serde(flatten)]
    pub config: SkydiveConfig,
}

pub struct ActiveMicLease {
    pub device_id: String,
    pub revoke_tx: mpsc::UnboundedSender<String>,
}

pub struct State {
    pub data_root: PathBuf,
    pub config: Mutex<SkydiveConfig>,
    pub usage: Mutex<UsageView>,
    pub active_device: Mutex<Option<String>>,
    pub active_mic: Mutex<Option<ActiveMicLease>>,
    pub backend: BackendBridge,
}

impl State {
    pub fn new(data_root: &Path) -> Arc<Self> {
        let config = read_config(data_root).unwrap_or_default();
        Arc::new(Self {
            data_root: data_root.to_path_buf(),
            config: Mutex::new(config),
            usage: Mutex::new(UsageView::default()),
            active_device: Mutex::new(None),
            active_mic: Mutex::new(None),
            backend: BackendBridge::default(),
        })
    }

    pub fn config_path(&self) -> PathBuf {
        self.data_root.join(CONFIG_FILE)
    }

    pub async fn config_view(&self) -> ConfigView {
        ConfigView {
            config: self.config.lock().await.clone(),
        }
    }

    pub async fn save_config(&self, config: SkydiveConfig) -> Result<ConfigView, String> {
        write_config(&self.data_root, &config)?;
        *self.config.lock().await = config.clone();
        Ok(ConfigView { config })
    }

    pub async fn acquire_mic(
        &self,
        device_id: String,
        revoke_tx: mpsc::UnboundedSender<String>,
    ) -> Option<String> {
        let mut slot = self.active_mic.lock().await;
        let previous = slot.take().and_then(|old| {
            if old.device_id != device_id {
                let _ = old.revoke_tx.send(device_id.clone());
                Some(old.device_id)
            } else {
                None
            }
        });
        *slot = Some(ActiveMicLease {
            device_id: device_id.clone(),
            revoke_tx,
        });
        *self.active_device.lock().await = Some(device_id);
        previous
    }

    pub async fn release_mic(&self, device_id: &str) {
        let mut slot = self.active_mic.lock().await;
        if slot
            .as_ref()
            .map(|lease| lease.device_id == device_id)
            .unwrap_or(false)
        {
            *slot = None;
            let mut active = self.active_device.lock().await;
            if active.as_deref() == Some(device_id) {
                *active = None;
            }
        }
    }

    pub async fn record_audio_bytes(&self, pcm_bytes: usize) {
        // 16 kHz mono 16-bit PCM = 32,000 bytes/sec
        let add_sec = (pcm_bytes as u64).div_ceil(32_000).max(1);
        let mut usage = self.usage.lock().await;
        usage.today_seconds = usage.today_seconds.saturating_add(add_sec);
        usage.month_seconds = usage.month_seconds.saturating_add(add_sec);
        recompute_estimated_cost(&mut usage);
    }

    pub async fn record_visual_frame(&self) {
        let mut usage = self.usage.lock().await;
        usage.today_frames = usage.today_frames.saturating_add(1);
        usage.month_frames = usage.month_frames.saturating_add(1);
        recompute_estimated_cost(&mut usage);
    }

    pub async fn credentials(&self, vault: Option<Arc<FileVault>>) -> Vec<CredentialView> {
        let mut list = if let Some(vault) = vault {
            tokio::task::spawn_blocking(move || {
                let Ok(rows) = vault.list(AuditContext {
                    source: "skydive",
                    session_id: None,
                    turn_id: None,
                    task_id: None,
                }) else {
                    return Vec::new();
                };
                let value = js::to_serde(&rows);
                let Some(items) = value.as_array() else {
                    return Vec::new();
                };
                items
                    .iter()
                    .filter_map(|item| {
                        let name = item.get("name")?.as_str()?.to_string();
                        if secret_names().contains(&name.as_str()) {
                            return None;
                        }
                        let lower = name.to_ascii_lowercase();
                        let provider = if lower.contains("volc")
                            || lower.contains("doubao")
                            || lower.contains("ark")
                        {
                            "volcengine"
                        } else if lower.contains("dash")
                            || lower.contains("aliyun")
                            || lower.contains("qwen")
                            || lower.contains("bailian")
                        {
                            "dashscope"
                        } else {
                            return None;
                        };
                        Some(CredentialView {
                            id: format!("vault:{name}"),
                            provider: provider.into(),
                            label: format!("保险箱 · {name}"),
                            source_kind: "vault".into(),
                            secret_name: name,
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .await
            .unwrap_or_default()
        } else {
            Vec::new()
        };

        for (env_key, provider, label) in [
            (
                "DASHSCOPE_API_KEY",
                "dashscope",
                "环境变量 · DASHSCOPE_API_KEY",
            ),
            (
                "QWEN_AUDIO_API_KEY",
                "dashscope",
                "已有语音配置 · QWEN_AUDIO_API_KEY",
            ),
            ("ARK_API_KEY", "volcengine", "环境变量 · ARK_API_KEY"),
            (
                "VOLC_ACCESS_KEY",
                "volcengine",
                "环境变量 · VOLC_ACCESS_KEY",
            ),
        ] {
            if std::env::var(env_key)
                .ok()
                .map(|v| !v.trim().is_empty())
                .unwrap_or(false)
            {
                list.push(CredentialView {
                    id: format!("env:{env_key}"),
                    provider: provider.into(),
                    label: label.into(),
                    source_kind: "env".into(),
                    secret_name: env_key.into(),
                });
            }
        }
        list
    }

    pub async fn store_secret(
        &self,
        vault: Arc<FileVault>,
        name: &str,
        value: &str,
    ) -> Result<(), String> {
        let name = name.to_owned();
        let value = JsString::from(value);
        tokio::task::spawn_blocking(move || {
            vault
                .upsert(
                    AuditContext {
                        source: "skydive",
                        session_id: None,
                        turn_id: None,
                        task_id: None,
                    },
                    Upsert {
                        name: &name,
                        value: &value,
                        description: None,
                        source: "user",
                        updated_by: None,
                    },
                )
                .map(|_| ())
                .map_err(|e| format!("vault write failed: {e:?}"))
        })
        .await
        .map_err(|e| e.to_string())?
    }
}

fn recompute_estimated_cost(usage: &mut UsageView) {
    let audio_cny = (usage.month_seconds as f64 / 60.0) * 0.06;
    let frame_cny = (usage.month_frames as f64) * 0.0008;
    usage.estimated_month_cny = ((audio_cny + frame_cny) * 100.0).round() / 100.0;
}

fn read_config(root: &Path) -> Result<SkydiveConfig, String> {
    let bytes = std::fs::read(root.join(CONFIG_FILE)).map_err(|e| e.to_string())?;
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

fn write_config(root: &Path, config: &SkydiveConfig) -> Result<(), String> {
    std::fs::create_dir_all(root).map_err(|e| e.to_string())?;
    let bytes = serde_json::to_vec_pretty(config).map_err(|e| e.to_string())?;
    let temp = root.join(format!(".{CONFIG_FILE}.{}.tmp", std::process::id()));
    std::fs::write(&temp, bytes).map_err(|e| e.to_string())?;
    std::fs::rename(temp, root.join(CONFIG_FILE)).map_err(|e| e.to_string())
}

pub fn secret_names() -> [&'static str; 4] {
    [DASH_KEY, VOLC_APP, VOLC_ACCESS, GROUNDING_KEY]
}

pub fn secret_for_provider(provider: &str) -> &'static str {
    if provider == "volcengine" {
        VOLC_ACCESS
    } else {
        DASH_KEY
    }
}

pub fn masked(value: Option<String>) -> Value {
    value
        .map(|v| {
            json!({
                "configured": true,
                "suffix": v.chars().rev().take(4).collect::<String>().chars().rev().collect::<String>()
            })
        })
        .unwrap_or_else(|| json!({"configured": false}))
}
