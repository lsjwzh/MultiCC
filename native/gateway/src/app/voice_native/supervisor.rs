//! Pure-Rust Qwen Audio child-process supervisor.
//!
//! Supervises the single machine-wide `qwen-audio-agent` child (and legacy
//! per-Fleet compatibility slots), spawns it with the managed Node runtime and
//! `multicc-gateway voice-acp-agent` as its ACP backend, polls `/api/health`,
//! handles backoff restarts, and terminates the child process group on stop or
//! gateway shutdown.

use std::collections::{HashMap, HashSet};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use multicc_core::session_records::{iso_timestamp_now, SessionRecords};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;

use super::gateway_service::{
    has_global_gateway, is_global_gateway_enabled, read_global_gateway, GLOBAL_VOICE_GATEWAY_ID,
};
use super::qwen_installer::QwenAudioInstaller;
use super::settings::VoiceSettingsStore;

pub const GLOBAL_KEY: &str = "__global__";
const RESTART_WINDOW_MS: i64 = 10 * 60 * 1000;
const MAX_RESTARTS_PER_WINDOW: usize = 5;
const RESTART_DELAYS_MS: [u64; 5] = [1000, 2000, 5000, 10000, 30000];
const START_TIMEOUT: Duration = Duration::from_secs(45);
const HEALTH_POLL_INTERVAL: Duration = Duration::from_millis(250);

fn public_error(code: &str) -> Value {
    let message = match code {
        "directory_not_found" => "工作区不存在",
        "voice_gateway_not_found" => "该工作区尚未配置 Qwen Audio Gateway",
        "voice_gateway_disabled" => "该工作区的 Qwen Audio Gateway 已停用",
        "commander_not_found" => "该工作区没有唯一 Commander",
        "commander_ambiguous" => "该工作区存在多个 Commander",
        "commander_binding_stale" => "Qwen Audio Gateway 的 Commander 绑定已过期",
        "voice_gateway_ambiguous" => "该工作区存在重复的 Qwen Audio Gateway",
        "qwen_runtime_not_installed" => "Qwen Audio Runtime 尚未安装",
        "qwen_api_key_missing" => "尚未配置 Qwen Audio 的 DashScope API Key",
        "directory_path_missing" => "工作区路径不可用",
        "port_unavailable" => "没有可用的 Qwen Audio 本地端口",
        "spawn_failed" => "Qwen Audio 进程启动失败",
        "restart_budget_exhausted" => "Qwen Audio 连续异常退出，已暂停自动重启",
        _ => "Qwen Audio Gateway 未能通过启动自检",
    };
    json!({ "code": code, "message": message })
}

fn preferred_port(key: &str) -> u16 {
    let digest = Sha256::digest(key.as_bytes());
    let n = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]);
    32100 + (n % 3000) as u16
}

fn fleet_runtime_key(key: &str) -> String {
    let digest = Sha256::digest(key.as_bytes());
    let hex = format!("{digest:x}");
    hex[..32].to_string()
}

fn is_port_free(port: u16) -> bool {
    TcpListener::bind(("127.0.0.1", port)).is_ok()
}

struct ChildSlot {
    directory_id: String,
    state: String,
    desired: bool,
    port: Option<u16>,
    url: Option<String>,
    pid: Option<u32>,
    generation: u64,
    intentional_stop: bool,
    restart_times: Vec<i64>,
    last_error: Option<Value>,
    last_exit_at: Option<String>,
    health: Option<Value>,
    logs: Vec<String>,
}

impl ChildSlot {
    fn new(directory_id: &str) -> Self {
        Self {
            directory_id: directory_id.to_string(),
            state: "stopped".to_string(),
            desired: false,
            port: None,
            url: None,
            pid: None,
            generation: 0,
            intentional_stop: false,
            restart_times: Vec::new(),
            last_error: None,
            last_exit_at: None,
            health: None,
            logs: Vec::new(),
        }
    }

    fn push_log(&mut self, line: String) {
        if line.is_empty() {
            return;
        }
        self.logs.push(line);
        if self.logs.len() > 40 {
            let drain = self.logs.len() - 40;
            self.logs.drain(0..drain);
        }
    }

    fn status_json(&self, installed_version: Option<&str>) -> Value {
        let now_ms = crate::app::now_ms();
        let restart_count = self
            .restart_times
            .iter()
            .filter(|ts| now_ms - **ts < RESTART_WINDOW_MS)
            .count();
        let health = self.health.as_ref().map(|h| {
            json!({
                "voiceConfigured": h.get("voiceConfigured").and_then(Value::as_bool) == Some(true),
                "backendReady": h.pointer("/backend/ok").and_then(Value::as_bool) == Some(true),
                "model": h.get("realtimeModel").cloned().unwrap_or(Value::Null),
            })
        });
        if self.directory_id == GLOBAL_KEY {
            json!({
                "scope": "global",
                "id": GLOBAL_VOICE_GATEWAY_ID,
                "desired": self.desired,
                "state": self.state,
                "url": self.url,
                "installedVersion": installed_version,
                "restartCount": restart_count,
                "health": health,
                "lastError": self.last_error,
                "lastExitAt": self.last_exit_at,
            })
        } else {
            json!({
                "directoryId": self.directory_id,
                "desired": self.desired,
                "state": self.state,
                "url": self.url,
                "installedVersion": installed_version,
                "restartCount": restart_count,
                "health": health,
                "lastError": self.last_error,
                "lastExitAt": self.last_exit_at,
            })
        }
    }
}

pub struct QwenAudioSupervisor {
    package_root: PathBuf,
    public_port: u16,
    settings: Arc<VoiceSettingsStore>,
    installer: Arc<QwenAudioInstaller>,
    slots: Arc<Mutex<HashMap<String, ChildSlot>>>,
    children: Arc<Mutex<HashMap<String, Child>>>,
    start_lock: Arc<Mutex<()>>,
    shutting_down: Arc<AtomicBool>,
    http_client: reqwest::Client,
}

impl QwenAudioSupervisor {
    pub fn new(
        package_root: &Path,
        public_port: u16,
        settings: Arc<VoiceSettingsStore>,
        installer: Arc<QwenAudioInstaller>,
    ) -> Self {
        let http_client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_millis(2500))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            package_root: package_root.to_path_buf(),
            public_port,
            settings,
            installer,
            slots: Arc::new(Mutex::new(HashMap::new())),
            children: Arc::new(Mutex::new(HashMap::new())),
            start_lock: Arc::new(Mutex::new(())),
            shutting_down: Arc::new(AtomicBool::new(false)),
            http_client,
        }
    }

    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.public_port)
    }

    pub fn gateway_bin(&self) -> String {
        std::env::var("MULTICC_GATEWAY_BIN")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                std::env::current_exe()
                    .ok()
                    .map(|p| p.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| "multicc-gateway".to_string())
    }

    pub async fn active_global_port(&self) -> Option<u16> {
        let guard = self.slots.lock().await;
        let slot = guard.get(GLOBAL_KEY)?;
        if slot.state == "running" {
            slot.port
        } else {
            None
        }
    }

    pub async fn status_global(&self, records: Option<&SessionRecords>) -> Value {
        let installed_ver = self
            .installer
            .resolve_installed()
            .map(|_| super::qwen_installer::QWEN_AUDIO_PACKAGE_VERSION.to_string());
        let desired = records.map(is_global_gateway_enabled).unwrap_or(false);
        let mut guard = self.slots.lock().await;
        let slot = guard
            .entry(GLOBAL_KEY.to_string())
            .or_insert_with(|| ChildSlot::new(GLOBAL_KEY));
        slot.desired = desired;
        slot.status_json(installed_ver.as_deref())
    }

    async fn allocate_port(&self, key: &str) -> Option<u16> {
        let reserved: HashSet<u16> = {
            let guard = self.slots.lock().await;
            guard.values().filter_map(|s| s.port).collect()
        };
        let first = preferred_port(key);
        for offset in 0..128u16 {
            let candidate = 32100 + ((first - 32100 + offset) % 3000);
            if reserved.contains(&candidate) {
                continue;
            }
            if is_port_free(candidate) {
                return Some(candidate);
            }
        }
        None
    }

    async fn read_health(&self, url: &str) -> Option<Value> {
        let resp = self
            .http_client
            .get(format!("{url}/api/health"))
            .header("Accept", "application/json")
            .send()
            .await
            .ok()?;
        resp.json::<Value>().await.ok()
    }

    pub async fn start_global(self: &Arc<Self>, records: &SessionRecords) -> Value {
        let _guard = self.start_lock.lock().await;
        self.start_global_locked(records).await
    }

    async fn start_global_locked(self: &Arc<Self>, records: &SessionRecords) -> Value {
        let gateway = read_global_gateway(records);
        let installed = self.installer.resolve_installed();
        let config = self.settings.qwen_config();

        // Already running?
        {
            let guard = self.slots.lock().await;
            if let Some(slot) = guard.get(GLOBAL_KEY) {
                if slot.state == "running" && slot.pid.is_some() {
                    if let Some(url) = slot.url.clone() {
                        drop(guard);
                        if let Some(health) = self.read_health(&url).await {
                            if health.get("voiceConfigured").and_then(Value::as_bool) == Some(true)
                                && health.pointer("/backend/ok").and_then(Value::as_bool)
                                    == Some(true)
                            {
                                return self.status_global(Some(records)).await;
                            }
                        }
                    }
                }
            }
        }

        let validation_err = if gateway.is_none() {
            Some("voice_gateway_not_found")
        } else if gateway
            .as_ref()
            .and_then(|g| g.get("enabled").and_then(Value::as_bool))
            != Some(true)
        {
            Some("voice_gateway_disabled")
        } else if installed.is_none() {
            Some("qwen_runtime_not_installed")
        } else if config.api_key.is_empty() {
            Some("qwen_api_key_missing")
        } else {
            None
        };

        if let Some(code) = validation_err {
            let mut guard = self.slots.lock().await;
            let slot = guard
                .entry(GLOBAL_KEY.to_string())
                .or_insert_with(|| ChildSlot::new(GLOBAL_KEY));
            slot.desired = is_global_gateway_enabled(records);
            slot.state = if code == "voice_gateway_disabled" {
                "stopped".to_string()
            } else {
                code.to_string()
            };
            slot.last_error = Some(public_error(code));
            let installed_ver =
                installed.map(|_| super::qwen_installer::QWEN_AUDIO_PACKAGE_VERSION);
            return slot.status_json(installed_ver);
        }

        let runtime = installed.unwrap();
        let Some(port) = self.allocate_port(GLOBAL_KEY).await else {
            let mut guard = self.slots.lock().await;
            let slot = guard
                .entry(GLOBAL_KEY.to_string())
                .or_insert_with(|| ChildSlot::new(GLOBAL_KEY));
            slot.state = "failed".to_string();
            slot.last_error = Some(public_error("port_unavailable"));
            return slot.status_json(Some(super::qwen_installer::QWEN_AUDIO_PACKAGE_VERSION));
        };

        let url = format!("http://127.0.0.1:{port}");
        let config_dir = runtime
            .fleet_config_root
            .join(fleet_runtime_key(GLOBAL_KEY));
        let _ = std::fs::create_dir_all(&config_dir);
        let prompt_dir = self
            .package_root
            .join("src")
            .join("voice")
            .join("frontend-prompt");

        let generation = {
            let mut guard = self.slots.lock().await;
            let slot = guard
                .entry(GLOBAL_KEY.to_string())
                .or_insert_with(|| ChildSlot::new(GLOBAL_KEY));
            slot.desired = true;
            slot.state = "starting".to_string();
            slot.port = Some(port);
            slot.url = Some(url.clone());
            slot.last_error = None;
            slot.intentional_stop = false;
            slot.generation = slot.generation.wrapping_add(1);
            slot.generation
        };

        let mut cmd = Command::new(&runtime.node_path);
        cmd.arg(&runtime.server_entry)
            .current_dir(&runtime.package_root)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .env_clear();

        #[cfg(unix)]
        unsafe {
            cmd.pre_exec(|| {
                libc::setpgid(0, 0);
                Ok(())
            });
        }

        let node_bin_dir = runtime
            .node_path
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let path_env = if node_bin_dir.is_empty() {
            std::env::var("PATH").unwrap_or_default()
        } else {
            format!(
                "{node_bin_dir}:{}",
                std::env::var("PATH").unwrap_or_default()
            )
        };

        let acp_command = self.gateway_bin();
        let acp_args = serde_json::to_string(&["voice-acp-agent"]).unwrap_or_else(|_| "[]".into());

        cmd.env("PATH", path_env)
            .env("PORT", port.to_string())
            .env("HOST", "127.0.0.1")
            .env("QWAUDIO_CONFIG_DIR", &config_dir)
            .env("QWEN_AUDIO_AGENT_RUNTIME_ROOT", &runtime.package_root)
            .env("QWEN_AUDIO_AGENT_FRONTEND_PROMPT_DIR", &prompt_dir)
            .env("QWEN_AUDIO_REALTIME_API_KEY", &config.api_key)
            .env("QWEN_AUDIO_REALTIME_MODEL", &config.model)
            .env("QWEN_AUDIO_REALTIME_VOICE", &config.voice)
            .env("AGENT_PROTOCOL", "acp")
            .env("ACP_COMMAND", &acp_command)
            .env("ACP_ARGS", &acp_args)
            .env("ACP_LABEL", "MultiCC 实时语音")
            .env("ACP_WORKSPACE", &config_dir)
            .env("QWEN_AUDIO_AGENT_BACKEND_MODEL", "")
            .env("QWEN_AUDIO_AGENT_BACKEND_PERMISSION_MODE", "native")
            .env("MULTICC_BASE_URL", self.base_url());

        if let Some(ref base_url) = config.base_url {
            cmd.env("QWEN_AUDIO_REALTIME_BASE_URL", base_url);
        }
        if let Some(token) = self.settings.effective_env("ACCESS_TOKEN") {
            cmd.env("MULTICC_ACCESS_TOKEN", token);
        }
        for name in [
            "HOME",
            "TMPDIR",
            "TMP",
            "TEMP",
            "LANG",
            "LC_ALL",
            "HTTPS_PROXY",
            "HTTP_PROXY",
            "NO_PROXY",
            "https_proxy",
            "http_proxy",
            "no_proxy",
            "ALL_PROXY",
            "all_proxy",
            "NODE_EXTRA_CA_CERTS",
            "SSL_CERT_FILE",
        ] {
            if let Ok(val) = std::env::var(name) {
                if !val.is_empty() {
                    cmd.env(name, val);
                }
            }
        }

        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(error) => {
                eprintln!("[multicc-gateway][voice] spawn qwen-audio-agent failed: {error}");
                let mut guard = self.slots.lock().await;
                if let Some(slot) = guard.get_mut(GLOBAL_KEY) {
                    slot.state = "failed".to_string();
                    slot.port = None;
                    slot.url = None;
                    slot.last_error = Some(public_error("spawn_failed"));
                }
                return self.status_global(Some(records)).await;
            }
        };

        let pid = child.id();
        if let Some(stdout) = child.stdout.take() {
            let slots = Arc::clone(&self.slots);
            let secret = config.api_key.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stdout).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let clean = redact(&line, &secret);
                    let mut guard = slots.lock().await;
                    if let Some(slot) = guard.get_mut(GLOBAL_KEY) {
                        slot.push_log(clean);
                    }
                }
            });
        }
        if let Some(stderr) = child.stderr.take() {
            let slots = Arc::clone(&self.slots);
            let secret = config.api_key.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let clean = redact(&line, &secret);
                    let mut guard = slots.lock().await;
                    if let Some(slot) = guard.get_mut(GLOBAL_KEY) {
                        slot.push_log(clean);
                    }
                }
            });
        }

        {
            let mut guard = self.slots.lock().await;
            if let Some(slot) = guard.get_mut(GLOBAL_KEY) {
                slot.pid = pid;
            }
        }
        {
            let mut children = self.children.lock().await;
            children.insert(GLOBAL_KEY.to_string(), child);
        }

        // Wait until `/api/health` reports `voiceConfigured && backend.ok`.
        let deadline = tokio::time::Instant::now() + START_TIMEOUT;
        let mut ready_health: Option<Value> = None;
        while tokio::time::Instant::now() < deadline {
            if self.shutting_down.load(Ordering::SeqCst) {
                break;
            }
            let exited = {
                let mut children = self.children.lock().await;
                if let Some(child) = children.get_mut(GLOBAL_KEY) {
                    child.try_wait().ok().flatten().is_some()
                } else {
                    true
                }
            };
            if exited {
                break;
            }
            if let Some(health) = self.read_health(&url).await {
                if health.get("voiceConfigured").and_then(Value::as_bool) == Some(true)
                    && health.pointer("/backend/ok").and_then(Value::as_bool) == Some(true)
                {
                    ready_health = Some(health);
                    break;
                }
            }
            tokio::time::sleep(HEALTH_POLL_INTERVAL).await;
        }

        if let Some(health) = ready_health {
            {
                let mut guard = self.slots.lock().await;
                if let Some(slot) = guard.get_mut(GLOBAL_KEY) {
                    if slot.generation == generation {
                        slot.state = "running".to_string();
                        slot.health = Some(health);
                        slot.last_error = None;
                    }
                }
            }
            self.spawn_monitor(generation);
            return self.status_global(Some(records)).await;
        }

        // Startup failed: terminate child and mark failed.
        self.terminate_key(GLOBAL_KEY, false).await;
        {
            let mut guard = self.slots.lock().await;
            if let Some(slot) = guard.get_mut(GLOBAL_KEY) {
                if slot.generation == generation {
                    slot.state = "failed".to_string();
                    slot.port = None;
                    slot.url = None;
                    slot.pid = None;
                    slot.health = None;
                    slot.last_error = Some(public_error("startup_failed"));
                    slot.last_exit_at = Some(iso_timestamp_now());
                }
            }
        }
        self.status_global(Some(records)).await
    }

    fn spawn_monitor(self: &Arc<Self>, generation: u64) {
        let sup = Arc::clone(self);
        tokio::spawn(async move {
            let mut health_failures = 0u32;
            loop {
                tokio::time::sleep(Duration::from_secs(5)).await;
                if sup.shutting_down.load(Ordering::SeqCst) {
                    return;
                }
                let (current_gen, url, intentional) = {
                    let guard = sup.slots.lock().await;
                    let Some(slot) = guard.get(GLOBAL_KEY) else {
                        return;
                    };
                    (slot.generation, slot.url.clone(), slot.intentional_stop)
                };
                if current_gen != generation || intentional {
                    return;
                }
                let exited = {
                    let mut children = sup.children.lock().await;
                    if let Some(child) = children.get_mut(GLOBAL_KEY) {
                        match child.try_wait() {
                            Ok(Some(_)) => {
                                children.remove(GLOBAL_KEY);
                                true
                            }
                            Ok(None) => false,
                            Err(_) => true,
                        }
                    } else {
                        true
                    }
                };
                if exited {
                    let mut guard = sup.slots.lock().await;
                    if let Some(slot) = guard.get_mut(GLOBAL_KEY) {
                        if slot.generation == generation && !slot.intentional_stop {
                            let now_ms = crate::app::now_ms();
                            slot.restart_times
                                .retain(|ts| now_ms - *ts < RESTART_WINDOW_MS);
                            slot.port = None;
                            slot.url = None;
                            slot.pid = None;
                            slot.health = None;
                            slot.last_exit_at = Some(iso_timestamp_now());
                            if slot.restart_times.len() >= MAX_RESTARTS_PER_WINDOW {
                                slot.state = "failed".to_string();
                                slot.last_error = Some(public_error("restart_budget_exhausted"));
                            } else {
                                let delay_idx =
                                    slot.restart_times.len().min(RESTART_DELAYS_MS.len() - 1);
                                let _delay = RESTART_DELAYS_MS[delay_idx];
                                slot.restart_times.push(now_ms);
                                slot.state = "stopped".to_string();
                                slot.last_error = Some(public_error("startup_failed"));
                            }
                        }
                    }
                    return;
                }
                if let Some(ref url) = url {
                    match sup.read_health(url).await {
                        Some(health)
                            if health.get("voiceConfigured").and_then(Value::as_bool)
                                == Some(true)
                                && health.pointer("/backend/ok").and_then(Value::as_bool)
                                    == Some(true) =>
                        {
                            health_failures = 0;
                            let mut guard = sup.slots.lock().await;
                            if let Some(slot) = guard.get_mut(GLOBAL_KEY) {
                                if slot.generation == generation {
                                    slot.health = Some(health);
                                }
                            }
                        }
                        _ => {
                            health_failures += 1;
                            if health_failures >= 3 {
                                sup.terminate_key(GLOBAL_KEY, false).await;
                            }
                        }
                    }
                }
            }
        });
    }

    async fn terminate_key(&self, key: &str, intentional: bool) {
        // The pid is only signalled on unix.
        #[cfg_attr(not(unix), allow(unused_variables))]
        let pid = {
            let mut guard = self.slots.lock().await;
            if let Some(slot) = guard.get_mut(key) {
                slot.intentional_stop = intentional;
                slot.pid.take()
            } else {
                None
            }
        };
        #[cfg(unix)]
        if let Some(pid) = pid {
            if pid > 0 {
                unsafe {
                    libc::kill(-(pid as libc::pid_t), libc::SIGTERM);
                }
            }
        }
        let child = {
            let mut children = self.children.lock().await;
            children.remove(key)
        };
        if let Some(mut child) = child {
            let _ = tokio::time::timeout(Duration::from_secs(3), child.wait()).await;
            #[cfg(unix)]
            if let Some(pid) = pid {
                if pid > 0 {
                    unsafe {
                        libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
                    }
                }
            }
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
        let mut guard = self.slots.lock().await;
        if let Some(slot) = guard.get_mut(key) {
            slot.port = None;
            slot.url = None;
            slot.pid = None;
            slot.health = None;
            if intentional {
                slot.state = "stopped".to_string();
                slot.last_error = None;
            }
        }
    }

    pub async fn stop_global(&self, records: Option<&SessionRecords>) -> Value {
        let _guard = self.start_lock.lock().await;
        self.terminate_key(GLOBAL_KEY, true).await;
        self.status_global(records).await
    }

    pub async fn restart_global(self: &Arc<Self>, records: &SessionRecords) -> Value {
        let _guard = self.start_lock.lock().await;
        self.terminate_key(GLOBAL_KEY, true).await;
        self.start_global_locked(records).await
    }

    pub async fn reconcile_global(self: &Arc<Self>, records: &SessionRecords) -> Value {
        if is_global_gateway_enabled(records) {
            self.start_global(records).await
        } else {
            self.stop_global(Some(records)).await
        }
    }

    pub async fn fleet_status(&self, records: &SessionRecords, dir_id: &str) -> (bool, Value) {
        if has_global_gateway(records) {
            return (true, self.status_global(Some(records)).await);
        }
        let installed_ver = self
            .installer
            .resolve_installed()
            .map(|_| super::qwen_installer::QWEN_AUDIO_PACKAGE_VERSION.to_string());
        let dir_exists = records
            .directory(&multicc_core::js::JsString::from_rust_str(dir_id))
            .ok()
            .flatten()
            .is_some();
        if !dir_exists {
            return (
                false,
                json!({
                    "directoryId": dir_id,
                    "desired": false,
                    "state": "directory_not_found",
                    "url": Value::Null,
                    "installedVersion": installed_ver,
                    "restartCount": 0,
                    "health": Value::Null,
                    "lastError": public_error("directory_not_found"),
                    "lastExitAt": Value::Null,
                }),
            );
        }
        let guard = self.slots.lock().await;
        let status = guard
            .get(dir_id)
            .map(|s| s.status_json(installed_ver.as_deref()))
            .unwrap_or_else(|| ChildSlot::new(dir_id).status_json(installed_ver.as_deref()));
        (false, status)
    }

    pub async fn fleet_restart(
        self: &Arc<Self>,
        records: &SessionRecords,
        dir_id: &str,
    ) -> (bool, Value) {
        if has_global_gateway(records) {
            return (true, self.restart_global(records).await);
        }
        self.fleet_status(records, dir_id).await
    }

    pub async fn shutdown(&self) {
        self.shutting_down.store(true, Ordering::SeqCst);
        let keys: Vec<String> = {
            let children = self.children.lock().await;
            children.keys().cloned().collect()
        };
        for key in keys {
            self.terminate_key(&key, true).await;
        }
    }
}

fn redact(line: &str, secret: &str) -> String {
    let mut out: String = line.replace(['\r', '\n'], " ").chars().take(1000).collect();
    if !secret.is_empty() {
        out = out.replace(secret, "[REDACTED]");
    }
    out
}
