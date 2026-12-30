//! Pure-Rust voice configuration (.env + in-memory overlay), readiness facts,
//! and local word/example stores (`voice_examples.json`, `whisper_vocab.json`,
//! `voice_hotwords_rejected.json`).

use std::collections::{BTreeMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::SystemTime;

use multicc_core::dotenv;
use multicc_core::js::serde::js_string;
use multicc_core::js::string::{js_trim, JsString};
use multicc_core::provider_store;
use multicc_core::state_file;
use multicc_core::voice_routes::SETTINGS_FACT_KEYS;
use multicc_core::voice_words;
use serde_json::{json, Map, Value};

use super::asr_installer::AsrInstaller;
use super::codex_transcribe;
use super::local_asr::LocalAsrEngine;

const MAX_VOICE_EXAMPLES: usize = 100;

#[derive(Debug, Clone)]
pub struct QwenAudioConfig {
    pub api_key: String,
    pub model: String,
    pub voice: String,
    pub base_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum DotenvStamp {
    Missing,
    Present {
        modified: Option<SystemTime>,
        len: u64,
    },
}

#[derive(Debug, Clone)]
struct DotenvCache {
    stamp: DotenvStamp,
    map: Arc<BTreeMap<String, String>>,
}

fn dotenv_stamp(path: &Path) -> DotenvStamp {
    match std::fs::metadata(path) {
        Ok(meta) => DotenvStamp::Present {
            modified: meta.modified().ok(),
            len: meta.len(),
        },
        Err(_) => DotenvStamp::Missing,
    }
}

pub struct WhisperConfig {
    pub base_url: String,
    pub model: String,
    pub api_key: Option<String>,
}

pub struct VoiceSettingsStore {
    env_file: PathBuf,
    data_root: PathBuf,
    home_dir: PathBuf,
    /// Process-local runtime overrides applied by `POST /api/settings/voice`.
    /// `Some(v)` overrides with value `v`; `None` means explicitly cleared.
    overlay: RwLock<BTreeMap<String, Option<String>>>,
    /// Cached parsed `.env` keyed by `(modified, len)` / missing status to
    /// avoid repeated synchronous disk reads on every voice turn `start`.
    dotenv_cache: RwLock<Option<DotenvCache>>,
}

impl VoiceSettingsStore {
    pub fn new(package_root: &Path, data_root: &Path, home_dir: &Path) -> Self {
        Self {
            env_file: dotenv::config_path(package_root),
            data_root: data_root.to_path_buf(),
            home_dir: home_dir.to_path_buf(),
            overlay: RwLock::new(BTreeMap::new()),
            dotenv_cache: RwLock::new(None),
        }
    }

    pub fn invalidate_dotenv_cache(&self) {
        if let Ok(mut guard) = self.dotenv_cache.write() {
            *guard = None;
        }
    }

    fn read_dotenv_arc(&self) -> Arc<BTreeMap<String, String>> {
        let current_stamp = dotenv_stamp(&self.env_file);
        if let Ok(guard) = self.dotenv_cache.read() {
            if let Some(cached) = guard.as_ref() {
                if cached.stamp == current_stamp {
                    return Arc::clone(&cached.map);
                }
            }
        }
        let (stamp, map) = match current_stamp {
            DotenvStamp::Missing => (DotenvStamp::Missing, BTreeMap::new()),
            DotenvStamp::Present { .. } => match std::fs::read_to_string(&self.env_file) {
                Ok(text) => {
                    let mut out = BTreeMap::new();
                    for line in text.lines() {
                        if let Some((key, value)) = dotenv::parse_line(line) {
                            out.insert(key.to_string(), value.to_string());
                        }
                    }
                    (dotenv_stamp(&self.env_file), out)
                }
                Err(_) => (DotenvStamp::Missing, BTreeMap::new()),
            },
        };
        let arc = Arc::new(map);
        if let Ok(mut guard) = self.dotenv_cache.write() {
            *guard = Some(DotenvCache {
                stamp,
                map: Arc::clone(&arc),
            });
        }
        arc
    }

    pub fn read_dotenv_map(&self) -> BTreeMap<String, String> {
        (*self.read_dotenv_arc()).clone()
    }

    pub fn effective_env(&self, key: &str) -> Option<String> {
        if let Ok(overlay) = self.overlay.read() {
            if let Some(entry) = overlay.get(key) {
                return entry
                    .as_ref()
                    .map(|v| v.trim().to_string())
                    .filter(|v| !v.is_empty());
            }
        }
        let file_map = self.read_dotenv_arc();
        if let Some(value) = file_map.get(key) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        std::env::var(key)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    }

    /// Shared by settings, readiness, streaming and uploaded audio. Only the
    /// official OpenRouter endpoint can inherit its general-purpose credential.
    pub fn whisper_config(&self) -> WhisperConfig {
        const ROUTER: &str = "https://openrouter.ai/api/v1";
        let dedicated = self.effective_env("WHISPER_API_KEY");
        let base_url = self.effective_env("WHISPER_BASE_URL").unwrap_or_else(|| {
            if dedicated.is_some() {
                "https://api.openai.com/v1".to_owned()
            } else {
                ROUTER.to_owned()
            }
        });
        let router = base_url.trim_end_matches('/') == ROUTER;
        let api_key = dedicated.or_else(|| {
            if router {
                self.effective_env("OPENROUTER_API_KEY")
            } else {
                None
            }
        });
        let model = match self.effective_env("WHISPER_MODEL") {
            Some(value) if router && value == "whisper-large-v3-turbo" => format!("openai/{value}"),
            Some(value) => value,
            None if router => "openai/whisper-large-v3-turbo".to_owned(),
            None => "whisper-1".to_owned(),
        };
        WhisperConfig {
            base_url,
            model,
            api_key,
        }
    }

    pub fn qwen_config(&self) -> QwenAudioConfig {
        let api_key = self
            .effective_env("QWEN_AUDIO_DASHSCOPE_API_KEY")
            .or_else(|| self.effective_env("DASHSCOPE_API_KEY"))
            .unwrap_or_default();
        let model = self
            .effective_env("QWEN_AUDIO_REALTIME_MODEL")
            .unwrap_or_else(|| "qwen-audio-3.0-realtime-plus".to_string());
        let voice = self
            .effective_env("QWEN_AUDIO_REALTIME_VOICE")
            .unwrap_or_else(|| "longanqian".to_string());
        let base_url = self.effective_env("QWEN_AUDIO_REALTIME_BASE_URL");
        QwenAudioConfig {
            api_key,
            model,
            voice,
            base_url,
        }
    }

    fn streaming_status(&self, asr_installer: &AsrInstaller, local_asr: &LocalAsrEngine) -> Value {
        let local_status = local_asr.status_json(self, asr_installer);
        let local_ready = local_status
            .get("ready")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let openai_ready = self.effective_env("OPENAI_REALTIME_API_KEY").is_some();
        let volcano_ready = self.effective_env("VOLC_ASR_APP_ID").is_some()
            && self.effective_env("VOLC_ASR_ACCESS_TOKEN").is_some();
        let funasr_url = self.effective_env("FUNASR_WS_URL").unwrap_or_default();
        let funasr_ready = !funasr_url.is_empty();
        let whisper_ready = self.whisper_config().api_key.is_some();
        let codex_status = codex_transcribe::status(self, &self.data_root, &self.home_dir);
        let codex_ready = codex_status["ready"].as_bool().unwrap_or(false);
        let configured = self
            .effective_env("ASR_PROVIDER")
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_else(|| "auto".to_string());
        let resolved_default = if configured == "codex" {
            "codex"
        } else if configured != "auto" && !configured.is_empty() {
            configured.as_str()
        } else if codex_ready {
            "codex"
        } else if local_ready {
            "local"
        } else if openai_ready {
            "openai"
        } else if volcano_ready {
            "volcano"
        } else if funasr_ready {
            "funasr"
        } else if whisper_ready {
            "whisper"
        } else {
            "none"
        };
        json!({
            "default": resolved_default,
            "local": local_status,
            "codex": codex_status,
            "openai": {
                "ready": openai_ready,
            },
            "volcano": {
                "ready": volcano_ready,
            },
            "funasr": {
                "ready": funasr_ready,
            },
            "whisper": {
                "ready": whisper_ready,
            },
        })
    }

    fn tts_status(&self) -> Value {
        let edge_cmd = detect_edge_tts_command(self.effective_env("EDGE_TTS_CMD").as_deref());
        let edge = match edge_cmd {
            Some(command) => json!({ "ready": true, "command": command }),
            None => json!({
                "ready": false,
                "reason": "未检测到 edge-tts（请安装 pip install edge-tts 或在设置中切换云端 TTS）",
            }),
        };
        let openai_ready = self.effective_env("OPENAI_TTS_API_KEY").is_some()
            || self.effective_env("OPENAI_API_KEY").is_some();
        let volcano_ready = self.effective_env("VOLC_TTS_APP_ID").is_some()
            && self.effective_env("VOLC_TTS_ACCESS_TOKEN").is_some();
        json!({
            "edge": edge,
            "openai": { "ready": openai_ready },
            "volcano": { "ready": volcano_ready },
        })
    }

    pub fn readiness_facts(
        &self,
        asr_installer: &AsrInstaller,
        local_asr: &LocalAsrEngine,
    ) -> Value {
        let local_available = local_asr.is_available(self, asr_installer);
        let streaming = self.streaming_status(asr_installer, local_asr);
        let active_model = local_asr.active_model(self);
        let download = asr_installer.status_for(active_model);
        let whisper_key = self.effective_env("WHISPER_API_KEY").unwrap_or_default();
        let router_fallback = whisper_key.is_empty() && self.whisper_config().api_key.is_some();
        json!({
            "localAvailable": local_available,
            "cloudKeys": {
                "whisper": !whisper_key.is_empty(),
                "openrouter": router_fallback,
            },
            "streaming": streaming,
            "download": download,
        })
    }

    pub fn settings_facts(
        &self,
        asr_installer: &AsrInstaller,
        local_asr: &LocalAsrEngine,
        qwen_runtime: Value,
    ) -> Value {
        let file_map = self.read_dotenv_arc();
        let overlay = self
            .overlay
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default();

        let mut env_obj = Map::new();
        let mut runtime_obj = Map::new();

        for key in SETTINGS_FACT_KEYS {
            if let Some(entry) = overlay.get(*key) {
                if let Some(value) = entry {
                    if !value.is_empty() {
                        env_obj.insert((*key).to_string(), Value::String(value.clone()));
                        runtime_obj.insert((*key).to_string(), Value::String(value.clone()));
                    }
                }
                continue;
            }
            if let Some(value) = file_map.get(*key) {
                env_obj.insert((*key).to_string(), Value::String(value.clone()));
            }
            if let Ok(value) = std::env::var(key) {
                runtime_obj.insert((*key).to_string(), Value::String(value));
            }
        }

        let whisper = self.whisper_config();
        env_obj.insert("WHISPER_BASE_URL".into(), Value::String(whisper.base_url));
        env_obj.insert("WHISPER_MODEL".into(), Value::String(whisper.model));
        let asr_status = self.streaming_status(asr_installer, local_asr);
        let tts_status = self.tts_status();
        json!({
            "env": env_obj,
            "runtime": runtime_obj,
            "asrStatus": asr_status,
            "ttsStatus": tts_status,
            "qwenRuntime": qwen_runtime,
        })
    }

    /// Persist voice settings updates to `.env` and update the in-memory overlay.
    /// Returns `Ok(qwen_changed)` indicating whether Qwen Audio config changed.
    pub fn apply_settings(&self, updates: &Map<String, Value>) -> io::Result<bool> {
        let mut entries: Vec<(String, Option<String>)> = Vec::with_capacity(updates.len());
        let mut qwen_changed = false;
        for (key, value) in updates {
            if key.starts_with("QWEN_AUDIO_") || key == "DASHSCOPE_API_KEY" {
                qwen_changed = true;
            }
            let next = match value {
                Value::Null => None,
                Value::String(s) => {
                    let trimmed = js_trim(s);
                    if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed.to_string())
                    }
                }
                other => {
                    let text = js_string(other);
                    let trimmed = js_trim(&text);
                    if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed.to_string())
                    }
                }
            };
            entries.push((key.clone(), next));
        }

        persist_env_optional(&self.env_file, &entries)?;
        self.invalidate_dotenv_cache();

        if let Ok(mut overlay) = self.overlay.write() {
            for (key, value) in entries {
                overlay.insert(key, value);
            }
        }
        Ok(qwen_changed)
    }

    // ── voice words / feedback / vocab / hotwords ───────────────────────────

    fn examples_path(&self) -> PathBuf {
        self.data_root.join("voice_examples.json")
    }

    fn vocab_path(&self) -> PathBuf {
        self.data_root.join("whisper_vocab.json")
    }

    fn rejected_hotwords_path(&self) -> PathBuf {
        self.data_root.join("voice_hotwords_rejected.json")
    }

    fn read_string_array(path: &Path) -> Vec<String> {
        let Ok(bytes) = std::fs::read(path) else {
            return Vec::new();
        };
        serde_json::from_slice::<Vec<Value>>(&bytes)
            .ok()
            .map(|items| {
                items
                    .into_iter()
                    .filter_map(|v| match v {
                        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn record_feedback(&self, payload: &Value) -> io::Result<()> {
        let raw = payload
            .get("raw")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let refined = payload
            .get("refined")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let user_final = payload
            .get("userFinal")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if raw.is_empty() || user_final.is_empty() {
            return Ok(());
        }
        let path = self.examples_path();
        let mut examples: Vec<Value> = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let id = voice_words::example_id(&JsString::from_rust_str(&raw));
        examples.retain(|item| item.get("id").and_then(Value::as_str) != Some(id.as_str()));
        examples.push(json!({
            "id": id,
            "raw": raw,
            "refined": refined,
            "userFinal": user_final,
            "ts": crate::app::now_ms(),
        }));
        if examples.len() > MAX_VOICE_EXAMPLES {
            let drain = examples.len() - MAX_VOICE_EXAMPLES;
            examples.drain(0..drain);
        }
        state_file::write_json_atomic(&path, &Value::Array(examples))
    }

    pub fn vocab_get(&self) -> Value {
        let vocab = Self::read_string_array(&self.vocab_path());
        json!({ "vocab": vocab })
    }

    pub fn vocab_delete(&self, target_lower: &str) -> io::Result<Value> {
        let path = self.vocab_path();
        let mut vocab = Self::read_string_array(&path);
        vocab.retain(|item| {
            JsString::from_rust_str(item)
                .to_lowercase()
                .to_string_lossy()
                != target_lower
        });
        let remaining = vocab.len();
        state_file::write_json_atomic(
            &path,
            &Value::Array(vocab.into_iter().map(Value::String).collect()),
        )?;
        Ok(json!({ "remaining": remaining }))
    }

    pub fn hotwords_get(&self) -> Value {
        let rejected = Self::read_string_array(&self.rejected_hotwords_path());
        json!({
            "present": true,
            "enabled": true,
            "snapshot": {
                "terms": [],
                "aliases": {},
                "rejected": rejected,
            }
        })
    }

    pub fn hotwords_reject(&self, term: Option<&str>, alias: Option<&str>) -> io::Result<Value> {
        let target = term
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| alias.map(str::trim).filter(|s| !s.is_empty()));
        let Some(target) = target else {
            return Ok(json!({ "present": true, "accepted": false }));
        };
        let path = self.rejected_hotwords_path();
        let mut list = Self::read_string_array(&path);
        let lower = target.to_ascii_lowercase();
        if !list.iter().any(|item| item.to_ascii_lowercase() == lower) {
            list.push(target.to_string());
            state_file::write_json_atomic(
                &path,
                &Value::Array(list.into_iter().map(Value::String).collect()),
            )?;
        }
        Ok(json!({ "present": true, "accepted": true }))
    }
}

/// Persist `.env` updates atomically under the shared provider_store lock.
/// `Some(value)` updates or appends `KEY=value`; `None` removes the key line.
fn persist_env_optional(file: &Path, entries: &[(String, Option<String>)]) -> io::Result<()> {
    if entries.is_empty() {
        return Ok(());
    }
    let _guard = provider_store::lock(file).map_err(io::Error::other)?;
    let current = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let mut lines = Vec::new();
    let mut handled: HashSet<&str> = HashSet::new();
    for line in current.lines().filter(|l| !js_trim(l).is_empty()) {
        if let Some((key, value)) = dotenv::parse_line(line)
            .and_then(|(name, _)| entries.iter().find(|(k, _)| k.as_str() == name))
        {
            handled.insert(key.as_str());
            if let Some(val) = value {
                lines.push(format!("{key}={val}"));
            }
        } else {
            lines.push(line.to_owned());
        }
    }
    for (key, value) in entries {
        if !handled.contains(key.as_str()) {
            if let Some(val) = value {
                lines.push(format!("{key}={val}"));
            }
        }
    }
    let body = if lines.is_empty() {
        String::new()
    } else {
        format!("{}\n", lines.join("\n"))
    };
    state_file::write_text_atomic(file, &body, state_file::FILE_MODE, state_file::DIR_MODE)
}

fn find_on_path(name: &str) -> Option<PathBuf> {
    let candidate = Path::new(name);
    if candidate.components().count() > 1 {
        return candidate.is_file().then(|| candidate.to_path_buf());
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let full = dir.join(name);
        if full.is_file() {
            return Some(full);
        }
        #[cfg(windows)]
        {
            let with_exe = dir.join(format!("{name}.exe"));
            if with_exe.is_file() {
                return Some(with_exe);
            }
        }
    }
    None
}

fn detect_edge_tts_command(cmd_override: Option<&str>) -> Option<String> {
    if let Some(cmd) = cmd_override.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(found) = find_on_path(cmd) {
            return Some(found.to_string_lossy().into_owned());
        }
    }
    if let Some(found) = find_on_path("edge-tts") {
        return Some(found.to_string_lossy().into_owned());
    }
    let mut fallback_dirs = vec![
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
    ];
    if let Some(home) = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
    {
        fallback_dirs.push(home.join(".local/bin"));
        if let Ok(entries) = std::fs::read_dir(home.join("Library/Python")) {
            for entry in entries.flatten() {
                fallback_dirs.push(entry.path().join("bin"));
            }
        }
    }
    for dir in fallback_dirs {
        let bin = dir.join(if cfg!(windows) {
            "edge-tts.exe"
        } else {
            "edge-tts"
        });
        if bin.is_file() {
            return Some(bin.to_string_lossy().into_owned());
        }
    }
    let python_candidates: &[&str] = if cfg!(windows) {
        &["python", "python3"]
    } else {
        &["python3", "python"]
    };
    for py in python_candidates {
        let Some(py_path) = find_on_path(py) else {
            continue;
        };
        let ok = std::process::Command::new(&py_path)
            .args(["-c", "import edge_tts"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
        if ok {
            return Some(format!("{} -m edge_tts", py_path.display()));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "multicc-voice-settings-{label}-{}-{}",
            std::process::id(),
            crate::app::now_ms()
        ));
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn whisper_presets_scope_legacy_credentials_to_openrouter() {
        let dir = unique_temp_dir("whisper");
        let store = VoiceSettingsStore::new(&dir, &dir, &dir);
        let set = |key: &str, value: Option<&str>| {
            store
                .overlay
                .write()
                .unwrap()
                .insert(key.to_owned(), value.map(str::to_owned));
        };
        set("WHISPER_BASE_URL", None);
        set("WHISPER_MODEL", None);
        set("WHISPER_API_KEY", None);
        set("OPENROUTER_API_KEY", Some("router"));
        let cfg = store.whisper_config();
        assert_eq!(cfg.base_url, "https://openrouter.ai/api/v1");
        assert_eq!(cfg.model, "openai/whisper-large-v3-turbo");
        assert_eq!(cfg.api_key.as_deref(), Some("router"));
        set("WHISPER_BASE_URL", Some("https://example.org/v1"));
        assert!(store.whisper_config().api_key.is_none());
        set("WHISPER_API_KEY", Some("dedicated"));
        set("WHISPER_MODEL", Some("custom"));
        assert_eq!(store.whisper_config().model, "custom");
        assert_eq!(store.whisper_config().api_key.as_deref(), Some("dedicated"));
        set("WHISPER_BASE_URL", None);
        set("WHISPER_MODEL", None);
        assert_eq!(store.whisper_config().base_url, "https://api.openai.com/v1");
        assert_eq!(store.whisper_config().model, "whisper-1");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn dotenv_cache_hits_on_unchanged_missing_and_present_and_refreshes_on_change() {
        let dir = unique_temp_dir("cache");
        let store = VoiceSettingsStore::new(&dir, &dir, &dir);

        // Missing file is cached as empty map and reuses the same Arc.
        let m1 = store.read_dotenv_arc();
        let m2 = store.read_dotenv_arc();
        assert!(m1.is_empty());
        assert!(Arc::ptr_eq(&m1, &m2));

        // Creating .env refreshes the cache.
        std::fs::write(&store.env_file, "VOLC_ASR_APP_ID=app1\n").unwrap();
        let p1 = store.read_dotenv_arc();
        assert_eq!(p1.get("VOLC_ASR_APP_ID").map(String::as_str), Some("app1"));
        assert!(!Arc::ptr_eq(&m1, &p1));

        // Repeated reads reuse cached Arc without re-reading disk.
        let p2 = store.read_dotenv_arc();
        assert!(Arc::ptr_eq(&p1, &p2));
        assert_eq!(
            store.effective_env("VOLC_ASR_APP_ID").as_deref(),
            Some("app1")
        );

        // External modification changing file size refreshes cache.
        std::fs::write(
            &store.env_file,
            "VOLC_ASR_APP_ID=app2_longer\nVOLC_ASR_ACCESS_TOKEN=tok2\n",
        )
        .unwrap();
        let p3 = store.read_dotenv_arc();
        assert!(!Arc::ptr_eq(&p1, &p3));
        assert_eq!(
            p3.get("VOLC_ASR_APP_ID").map(String::as_str),
            Some("app2_longer")
        );
        assert_eq!(
            p3.get("VOLC_ASR_ACCESS_TOKEN").map(String::as_str),
            Some("tok2")
        );

        // apply_settings invalidates the cache immediately.
        let mut updates = Map::new();
        updates.insert(
            "VOLC_ASR_APP_ID".to_string(),
            Value::String("app3".to_string()),
        );
        store.apply_settings(&updates).unwrap();
        let p4 = store.read_dotenv_arc();
        assert!(!Arc::ptr_eq(&p3, &p4));
        assert_eq!(p4.get("VOLC_ASR_APP_ID").map(String::as_str), Some("app3"));
        assert_eq!(
            store
                .read_dotenv_map()
                .get("VOLC_ASR_APP_ID")
                .map(String::as_str),
            Some("app3")
        );

        // Removing .env falls back to Missing cleanly.
        std::fs::remove_file(&store.env_file).unwrap();
        let m3 = store.read_dotenv_arc();
        assert!(m3.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
