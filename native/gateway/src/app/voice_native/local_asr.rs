//! Pure-Rust in-process local offline ASR engine (SenseVoice via `sherpa-onnx` C API).
//!
//! Dynamically loads `libsherpa-onnx-c-api.{dylib,so}` at runtime via `dlopen`
//! (no compile-time linking dependency, no Node.js runtime) and maintains a single
//! process-wide `SherpaOnnxOfflineRecognizer` instance behind a `Mutex` to avoid
//! duplicating ONNX Runtime's ~450 MB memory arena.
//!
//! Supported audio inputs:
//! - Raw 16-bit little-endian mono PCM (`WS /ws/voice`)
//! - Uncompressed PCM16 WAV parsed directly in Rust (`POST /api/voice/stt`)
//! - Compressed audio (`webm`/`m4a`/`ogg`/`mp3`/`aac`) decoded via `ffmpeg` (`POST /api/voice/stt`)

use std::ffi::{CStr, CString};
use std::io::Write;
use std::os::raw::{c_char, c_void};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock, RwLock};
use std::time::Instant;

use multicc_core::asr_model_installer::{
    default_model, find_model, LocalAsrModelKind, LocalAsrModelSpec, SV_DIR,
};
use serde_json::{json, Value};

use super::asr_installer::AsrInstaller;
use super::settings::VoiceSettingsStore;

pub const SENSE_VOICE_DIR_NAME: &str = SV_DIR;
pub const SENSE_VOICE_MODEL_FILE: &str = "model.int8.onnx";
pub const SENSE_VOICE_TOKENS_FILE: &str = "tokens.txt";
pub const LOCAL_ASR_SAMPLE_RATE: u32 = 16_000;
const TRIM_FRAME_MS: usize = 20;
const TRIM_PAD_MS: usize = 100;
const TRIM_MIN_VOICED_MS: usize = 160;

// ── sherpa-onnx C API v1.13.4 exact ABI structs ─────────────────────────────
//
// Matched verbatim against `sherpa-onnx/c-api/c-api.h` (git 14280725 / v1.13.4).
// All structs are zero-initialized via `std::mem::zeroed()` before setting the
// SenseVoice fields so unused model configs remain null/zero.

#[repr(C)]
struct SherpaOnnxFeatureConfig {
    sample_rate: i32,
    feature_dim: i32,
}

#[repr(C)]
struct SherpaOnnxOfflineTransducerModelConfig {
    encoder: *const c_char,
    decoder: *const c_char,
    joiner: *const c_char,
}

#[repr(C)]
struct SherpaOnnxOfflineParaformerModelConfig {
    model: *const c_char,
}

#[repr(C)]
struct SherpaOnnxOfflineNemoEncDecCtcModelConfig {
    model: *const c_char,
}

#[repr(C)]
struct SherpaOnnxOfflineWhisperModelConfig {
    encoder: *const c_char,
    decoder: *const c_char,
    language: *const c_char,
    task: *const c_char,
    tail_paddings: i32,
    enable_token_timestamps: i32,
    enable_segment_timestamps: i32,
}

#[repr(C)]
struct SherpaOnnxOfflineTdnnModelConfig {
    model: *const c_char,
}

#[repr(C)]
struct SherpaOnnxOfflineSenseVoiceModelConfig {
    model: *const c_char,
    language: *const c_char,
    use_itn: i32,
}

#[repr(C)]
struct SherpaOnnxOfflineMoonshineModelConfig {
    preprocessor: *const c_char,
    encoder: *const c_char,
    uncached_decoder: *const c_char,
    cached_decoder: *const c_char,
    merged_decoder: *const c_char,
}

#[repr(C)]
struct SherpaOnnxOfflineFireRedAsrModelConfig {
    encoder: *const c_char,
    decoder: *const c_char,
}

#[repr(C)]
struct SherpaOnnxOfflineDolphinModelConfig {
    model: *const c_char,
}

#[repr(C)]
struct SherpaOnnxOfflineZipformerCtcModelConfig {
    model: *const c_char,
}

#[repr(C)]
struct SherpaOnnxOfflineCanaryModelConfig {
    encoder: *const c_char,
    decoder: *const c_char,
    src_lang: *const c_char,
    tgt_lang: *const c_char,
    use_pnc: i32,
}

#[repr(C)]
struct SherpaOnnxOfflineWenetCtcModelConfig {
    model: *const c_char,
}

#[repr(C)]
struct SherpaOnnxOfflineOmnilingualAsrCtcModelConfig {
    model: *const c_char,
}

#[repr(C)]
struct SherpaOnnxOfflineMedAsrCtcModelConfig {
    model: *const c_char,
}

#[repr(C)]
struct SherpaOnnxOfflineFunASRNanoModelConfig {
    encoder_adaptor: *const c_char,
    llm: *const c_char,
    embedding: *const c_char,
    tokenizer: *const c_char,
    system_prompt: *const c_char,
    user_prompt: *const c_char,
    max_new_tokens: i32,
    temperature: f32,
    top_p: f32,
    seed: i32,
    language: *const c_char,
    itn: i32,
    hotwords: *const c_char,
}

#[repr(C)]
struct SherpaOnnxOfflineFireRedAsrCtcModelConfig {
    model: *const c_char,
}

#[repr(C)]
struct SherpaOnnxOfflineQwen3ASRModelConfig {
    conv_frontend: *const c_char,
    encoder: *const c_char,
    decoder: *const c_char,
    tokenizer: *const c_char,
    max_total_len: i32,
    max_new_tokens: i32,
    temperature: f32,
    top_p: f32,
    seed: i32,
    hotwords: *const c_char,
}

#[repr(C)]
struct SherpaOnnxOfflineCohereTranscribeModelConfig {
    encoder: *const c_char,
    decoder: *const c_char,
    language: *const c_char,
    use_punct: i32,
    use_itn: i32,
}

#[repr(C)]
struct SherpaOnnxOfflineModelConfig {
    transducer: SherpaOnnxOfflineTransducerModelConfig,
    paraformer: SherpaOnnxOfflineParaformerModelConfig,
    nemo_ctc: SherpaOnnxOfflineNemoEncDecCtcModelConfig,
    whisper: SherpaOnnxOfflineWhisperModelConfig,
    tdnn: SherpaOnnxOfflineTdnnModelConfig,
    tokens: *const c_char,
    num_threads: i32,
    debug: i32,
    provider: *const c_char,
    model_type: *const c_char,
    modeling_unit: *const c_char,
    bpe_vocab: *const c_char,
    telespeech_ctc: *const c_char,
    sense_voice: SherpaOnnxOfflineSenseVoiceModelConfig,
    moonshine: SherpaOnnxOfflineMoonshineModelConfig,
    fire_red_asr: SherpaOnnxOfflineFireRedAsrModelConfig,
    dolphin: SherpaOnnxOfflineDolphinModelConfig,
    zipformer_ctc: SherpaOnnxOfflineZipformerCtcModelConfig,
    canary: SherpaOnnxOfflineCanaryModelConfig,
    wenet_ctc: SherpaOnnxOfflineWenetCtcModelConfig,
    omnilingual: SherpaOnnxOfflineOmnilingualAsrCtcModelConfig,
    medasr: SherpaOnnxOfflineMedAsrCtcModelConfig,
    funasr_nano: SherpaOnnxOfflineFunASRNanoModelConfig,
    fire_red_asr_ctc: SherpaOnnxOfflineFireRedAsrCtcModelConfig,
    qwen3_asr: SherpaOnnxOfflineQwen3ASRModelConfig,
    cohere_transcribe: SherpaOnnxOfflineCohereTranscribeModelConfig,
}

#[repr(C)]
struct SherpaOnnxOfflineLMConfig {
    model: *const c_char,
    scale: f32,
}

#[repr(C)]
struct SherpaOnnxHomophoneReplacerConfig {
    dict_dir: *const c_char,
    lexicon: *const c_char,
    rule_fsts: *const c_char,
}

#[repr(C)]
struct SherpaOnnxOfflineRecognizerConfig {
    feat_config: SherpaOnnxFeatureConfig,
    model_config: SherpaOnnxOfflineModelConfig,
    lm_config: SherpaOnnxOfflineLMConfig,
    decoding_method: *const c_char,
    max_active_paths: i32,
    hotwords_file: *const c_char,
    hotwords_score: f32,
    rule_fsts: *const c_char,
    rule_fars: *const c_char,
    blank_penalty: f32,
    hr: SherpaOnnxHomophoneReplacerConfig,
}

type FnCreateOfflineRecognizer =
    unsafe extern "C" fn(*const SherpaOnnxOfflineRecognizerConfig) -> *const c_void;
type FnDestroyOfflineRecognizer = unsafe extern "C" fn(*const c_void);
type FnCreateOfflineStream = unsafe extern "C" fn(*const c_void) -> *const c_void;
type FnDestroyOfflineStream = unsafe extern "C" fn(*const c_void);
type FnAcceptWaveformOffline = unsafe extern "C" fn(*const c_void, i32, *const f32, i32);
type FnDecodeOfflineStream = unsafe extern "C" fn(*const c_void, *const c_void);
type FnGetOfflineStreamResultAsJson = unsafe extern "C" fn(*const c_void) -> *const c_char;
type FnDestroyOfflineStreamResultJson = unsafe extern "C" fn(*const c_char);
// Only the unix loader reads the library version string.
#[cfg_attr(not(unix), allow(dead_code))]
type FnGetVersionStr = unsafe extern "C" fn() -> *const c_char;

struct SherpaApi {
    _ort_handle: *mut c_void,
    _sherpa_handle: *mut c_void,
    lib_path: PathBuf,
    version: Option<String>,
    create_offline_recognizer: FnCreateOfflineRecognizer,
    destroy_offline_recognizer: FnDestroyOfflineRecognizer,
    create_offline_stream: FnCreateOfflineStream,
    destroy_offline_stream: FnDestroyOfflineStream,
    accept_waveform_offline: FnAcceptWaveformOffline,
    decode_offline_stream: FnDecodeOfflineStream,
    get_offline_stream_result_as_json: FnGetOfflineStreamResultAsJson,
    destroy_offline_stream_result_json: FnDestroyOfflineStreamResultJson,
}

// Handles and C function pointers remain valid for the lifetime of the process
// and all mutable recognizer calls are serialized by `LocalAsrEngine::recognizer`.
unsafe impl Send for SherpaApi {}
unsafe impl Sync for SherpaApi {}

struct LoadedRecognizer {
    ptr: *const c_void,
    destroy: FnDestroyOfflineRecognizer,
    model_id: &'static str,
    model_dir: PathBuf,
    language: String,
    num_threads: i32,
    load_ms: u64,
}

unsafe impl Send for LoadedRecognizer {}

impl Drop for LoadedRecognizer {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe { (self.destroy)(self.ptr) };
        }
    }
}

struct StreamGuard {
    ptr: *const c_void,
    destroy: FnDestroyOfflineStream,
}

impl Drop for StreamGuard {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe { (self.destroy)(self.ptr) };
        }
    }
}

struct ResultJsonGuard {
    ptr: *const c_char,
    destroy: FnDestroyOfflineStreamResultJson,
}

impl Drop for ResultJsonGuard {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe { (self.destroy)(self.ptr) };
        }
    }
}

#[derive(Debug, Clone)]
pub struct LocalTranscribeResult {
    pub text: String,
    pub infer_ms: u64,
    pub decode_ms: u64,
    pub total_ms: u64,
    pub audio_sec: f64,
}

pub struct LocalAsrEngine {
    package_root: PathBuf,
    home_dir: PathBuf,
    api: OnceLock<Result<SherpaApi, String>>,
    recognizer: Mutex<Option<LoadedRecognizer>>,
    last_error: Mutex<Option<String>>,
    /// Cached `find_library_path()` lookup result to avoid walking candidate
    /// directories and running `fs::canonicalize` on every voice turn `start`.
    lib_path_cache: RwLock<Option<Option<PathBuf>>>,
}

impl LocalAsrEngine {
    pub fn new(package_root: &Path, home_dir: &Path) -> Self {
        Self {
            package_root: package_root.to_path_buf(),
            home_dir: home_dir.to_path_buf(),
            api: OnceLock::new(),
            recognizer: Mutex::new(None),
            last_error: Mutex::new(None),
            lib_path_cache: RwLock::new(None),
        }
    }

    /// Clear cached native library path discovery (called after model/runtime
    /// install or settings changes so newly installed libraries are picked up).
    pub fn invalidate_library_cache(&self) {
        if let Ok(mut guard) = self.lib_path_cache.write() {
            *guard = None;
        }
    }

    /// Resolve the effective ASR model directory (honoring `ASR_LOCAL_MODEL_DIR`
    /// and `MULTICC_ASR_MODEL_DIR`, defaulting to `asr_installer.root()`).
    pub fn model_dir(
        &self,
        settings: &VoiceSettingsStore,
        asr_installer: &AsrInstaller,
    ) -> PathBuf {
        settings
            .effective_env("ASR_LOCAL_MODEL_DIR")
            .or_else(|| settings.effective_env("MULTICC_ASR_MODEL_DIR"))
            .map(PathBuf::from)
            .unwrap_or_else(|| asr_installer.root().to_path_buf())
    }

    pub fn active_model(&self, settings: &VoiceSettingsStore) -> &'static LocalAsrModelSpec {
        settings
            .effective_env("ASR_LOCAL_MODEL")
            .and_then(|v| find_model(&v))
            .unwrap_or_else(default_model)
    }

    pub fn sense_voice_paths(&self, model_dir: &Path) -> (PathBuf, PathBuf) {
        let dir = model_dir.join(SENSE_VOICE_DIR_NAME);
        (
            dir.join(SENSE_VOICE_MODEL_FILE),
            dir.join(SENSE_VOICE_TOKENS_FILE),
        )
    }

    pub fn models_present(&self, model_dir: &Path) -> bool {
        self.models_present_for(model_dir, default_model())
    }

    pub fn models_present_for(&self, model_dir: &Path, model: &LocalAsrModelSpec) -> bool {
        let dir = model_dir.join(model.dir);
        match model.kind {
            LocalAsrModelKind::SenseVoice => {
                is_nonempty_file(&dir.join("model.int8.onnx"))
                    && is_nonempty_file(&dir.join("tokens.txt"))
            }
            LocalAsrModelKind::FunAsrNano => {
                let tok = dir.join("Qwen3-0.6B");
                is_nonempty_file(&dir.join("encoder_adaptor.int8.onnx"))
                    && is_nonempty_file(&dir.join("embedding.int8.onnx"))
                    && is_nonempty_file(&dir.join("llm.int8.onnx"))
                    && is_nonempty_file(&tok.join("tokenizer.json"))
                    && is_nonempty_file(&tok.join("vocab.json"))
                    && is_nonempty_file(&tok.join("merges.txt"))
            }
            LocalAsrModelKind::FireRedAsr => {
                is_nonempty_file(&dir.join("encoder.int8.onnx"))
                    && is_nonempty_file(&dir.join("decoder.int8.onnx"))
                    && is_nonempty_file(&dir.join("tokens.txt"))
            }
        }
    }

    fn is_disabled(&self, settings: &VoiceSettingsStore) -> bool {
        settings
            .effective_env("ASR_LOCAL")
            .map(|v| {
                let low = v.trim().to_ascii_lowercase();
                matches!(low.as_str(), "off" | "0" | "false" | "no" | "disabled")
            })
            .unwrap_or(false)
    }

    pub fn find_library_path(&self) -> Option<PathBuf> {
        if let Ok(guard) = self.lib_path_cache.read() {
            if let Some(cached) = guard.as_ref() {
                return cached.clone();
            }
        }
        let found = self.scan_library_path();
        if let Ok(mut guard) = self.lib_path_cache.write() {
            *guard = Some(found.clone());
        }
        found
    }

    fn scan_library_path(&self) -> Option<PathBuf> {
        let lib_name = sherpa_lib_filename()?;
        for dir in self.candidate_lib_dirs() {
            let candidate = dir.join(lib_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        None
    }

    fn candidate_lib_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        if let Ok(explicit) = std::env::var("MULTICC_SHERPA_LIB_DIR") {
            let trimmed = explicit.trim();
            if !trimmed.is_empty() {
                dirs.push(PathBuf::from(trimmed));
            }
        }
        let pkg_subdir = platform_sherpa_package_name();
        let mut roots: Vec<PathBuf> = Vec::new();
        let pkg_canon =
            std::fs::canonicalize(&self.package_root).unwrap_or_else(|_| self.package_root.clone());
        let mut cur: Option<&Path> = Some(&pkg_canon);
        for _ in 0..6 {
            if let Some(path) = cur {
                roots.push(path.to_path_buf());
                cur = path.parent();
            } else {
                break;
            }
        }
        if let Ok(exe) = std::env::current_exe() {
            let exe_canon = std::fs::canonicalize(&exe).unwrap_or(exe);
            if let Some(exe_dir) = exe_canon.parent() {
                dirs.push(exe_dir.to_path_buf());
                dirs.push(exe_dir.join("lib"));
                dirs.push(exe_dir.join("../lib"));
                dirs.push(exe_dir.join("../Resources/lib"));
                let mut ecur: Option<&Path> = Some(exe_dir);
                for _ in 0..8 {
                    if let Some(path) = ecur {
                        roots.push(path.to_path_buf());
                        ecur = path.parent();
                    } else {
                        break;
                    }
                }
            }
        }
        if let Some(pkg_name) = pkg_subdir {
            for root in roots {
                let candidate = root.join("node_modules").join(pkg_name);
                if !dirs.contains(&candidate) {
                    dirs.push(candidate);
                }
            }
        }
        dirs.push(
            self.home_dir
                .join(".multicc")
                .join("asr-models")
                .join("lib"),
        );
        dirs.push(self.home_dir.join(".multicc").join("asr-models"));
        dirs.push(PathBuf::from("/opt/homebrew/lib"));
        dirs.push(PathBuf::from("/usr/local/lib"));
        dirs
    }

    pub fn is_available(
        &self,
        settings: &VoiceSettingsStore,
        asr_installer: &AsrInstaller,
    ) -> bool {
        if self.is_disabled(settings) {
            return false;
        }
        let model_dir = self.model_dir(settings, asr_installer);
        let active = self.active_model(settings);
        if !self.models_present_for(&model_dir, active) {
            return false;
        }
        if let Some(loaded) = self.api.get() {
            return loaded.is_ok();
        }
        self.find_library_path().is_some()
    }

    pub fn status_json(
        &self,
        settings: &VoiceSettingsStore,
        asr_installer: &AsrInstaller,
    ) -> Value {
        let model_dir = self.model_dir(settings, asr_installer);
        let active = self.active_model(settings);
        let models_present = self.models_present_for(&model_dir, active);
        let disabled = self.is_disabled(settings);
        let lib_path = self.find_library_path();
        let download = asr_installer.status_for(active);

        let (loaded, load_ms) = self
            .recognizer
            .lock()
            .ok()
            .and_then(|guard| {
                guard
                    .as_ref()
                    .filter(|r| r.model_id == active.id)
                    .map(|r| (true, Some(r.load_ms)))
            })
            .unwrap_or((false, None));

        let api_error = self
            .api
            .get()
            .and_then(|res| res.as_ref().err().cloned())
            .or_else(|| self.last_error.lock().ok().and_then(|guard| guard.clone()));

        let api_version = self
            .api
            .get()
            .and_then(|res| res.as_ref().ok())
            .and_then(|api| api.version.clone());

        let ready = !disabled && models_present && lib_path.is_some() && api_error.is_none();

        let reason: Option<String> = if disabled {
            Some("本地离线 ASR 已通过 ASR_LOCAL=off 禁用".to_string())
        } else if !models_present {
            Some("离线识别模型未下载（点击一键下载即可启用本地离线识别）".to_string())
        } else if lib_path.is_none() {
            Some("未找到 sherpa-onnx 原生动态库（libsherpa-onnx-c-api）".to_string())
        } else {
            api_error
        };

        let mut obj = json!({
            "ready": ready,
            "loaded": loaded,
            "model": active.id,
            "activeModel": active.id,
            "modelKind": active.kind.as_str(),
            "sampleRate": LOCAL_ASR_SAMPLE_RATE,
            "modelsPresent": models_present,
            "modelDir": model_dir.to_string_lossy(),
            "libraryFound": lib_path.is_some(),
            "download": download,
        });
        if let Some(ms) = load_ms {
            obj["loadMs"] = json!(ms);
        }
        if let Some(ver) = api_version {
            obj["sherpaVersion"] = json!(ver);
        }
        if let Some(msg) = reason {
            obj["reason"] = json!(msg);
        }
        obj
    }

    fn get_or_load_api(&self) -> Result<&SherpaApi, String> {
        let res = self
            .api
            .get_or_init(|| load_sherpa_api(&self.candidate_lib_dirs()));
        match res {
            Ok(api) => Ok(api),
            Err(err) => Err(err.clone()),
        }
    }

    fn record_error(&self, err: Option<String>) {
        if let Ok(mut guard) = self.last_error.lock() {
            *guard = err;
        }
    }

    fn effective_language(&self, settings: &VoiceSettingsStore) -> String {
        settings
            .effective_env("ASR_LOCAL_LANGUAGE")
            .unwrap_or_else(|| "auto".to_string())
    }

    fn effective_num_threads(&self, settings: &VoiceSettingsStore) -> i32 {
        settings
            .effective_env("ASR_LOCAL_THREADS")
            .and_then(|v| v.parse::<i32>().ok())
            .filter(|n| (1..=16).contains(n))
            .unwrap_or(2)
    }

    fn ensure_recognizer_loaded(
        &self,
        api: &SherpaApi,
        guard: &mut Option<LoadedRecognizer>,
        model: &'static LocalAsrModelSpec,
        model_root: &Path,
        language: &str,
        num_threads: i32,
    ) -> Result<(), String> {
        let model_dir = model_root.join(model.dir);
        let needs_create = match guard.as_ref() {
            Some(rec) => {
                rec.model_id != model.id
                    || rec.model_dir != model_dir
                    || rec.language != language
                    || rec.num_threads != num_threads
            }
            None => true,
        };

        if needs_create {
            *guard = None;
            let load_start = Instant::now();
            let ptr = create_offline_recognizer(api, model, &model_dir, language, num_threads)?;
            let load_ms = load_start.elapsed().as_millis() as u64;
            eprintln!(
                "[multicc/local-asr] {} loaded in {load_ms}ms (lib={}, lang={language}, threads={num_threads})",
                model.id,
                api.lib_path.display()
            );
            *guard = Some(LoadedRecognizer {
                ptr,
                destroy: api.destroy_offline_recognizer,
                model_id: model.id,
                model_dir,
                language: language.to_string(),
                num_threads,
                load_ms,
            });
            self.record_error(None);
        }
        Ok(())
    }

    pub fn warmup_blocking(
        &self,
        settings: &VoiceSettingsStore,
        asr_installer: &AsrInstaller,
    ) -> bool {
        if !self.is_available(settings, asr_installer) {
            return false;
        }
        let model_dir = self.model_dir(settings, asr_installer);
        let active = self.active_model(settings);
        if !self.models_present_for(&model_dir, active) {
            return false;
        }
        let language = self.effective_language(settings);
        let num_threads = self.effective_num_threads(settings);

        let api = match self.get_or_load_api() {
            Ok(api) => api,
            Err(err) => {
                eprintln!("[multicc/local-asr] Warmup skipped (library load failed): {err}");
                self.record_error(Some(err));
                return false;
            }
        };

        let mut guard = match self.recognizer.lock() {
            Ok(g) => g,
            Err(_) => {
                eprintln!("[multicc/local-asr] Warmup skipped: recognizer mutex poisoned");
                return false;
            }
        };

        if let Err(err) = self.ensure_recognizer_loaded(
            api,
            &mut guard,
            active,
            &model_dir,
            &language,
            num_threads,
        ) {
            eprintln!("[multicc/local-asr] Warmup skipped (recognizer init failed): {err}");
            self.record_error(Some(err));
            return false;
        }
        true
    }

    /// Transcribe raw 16-bit signed little-endian mono PCM audio synchronously.
    /// Call from `tokio::task::spawn_blocking` on async runtimes.
    pub fn transcribe_pcm16_blocking(
        &self,
        pcm16: &[u8],
        sample_rate: u32,
        settings: &VoiceSettingsStore,
        asr_installer: &AsrInstaller,
    ) -> Result<LocalTranscribeResult, String> {
        self.transcribe_pcm16_blocking_inner(pcm16, sample_rate, settings, asr_installer, false)
    }

    /// Transcribe PCM16 audio that has already passed `trim_pcm16_silence_with_stats`,
    /// avoiding a redundant second energy scan on the hot WebSocket partial path.
    pub fn transcribe_pcm16_trimmed_blocking(
        &self,
        pcm16: &[u8],
        sample_rate: u32,
        settings: &VoiceSettingsStore,
        asr_installer: &AsrInstaller,
    ) -> Result<LocalTranscribeResult, String> {
        self.transcribe_pcm16_blocking_inner(pcm16, sample_rate, settings, asr_installer, true)
    }

    fn transcribe_pcm16_blocking_inner(
        &self,
        pcm16: &[u8],
        sample_rate: u32,
        settings: &VoiceSettingsStore,
        asr_installer: &AsrInstaller,
        skip_trim: bool,
    ) -> Result<LocalTranscribeResult, String> {
        let t0 = Instant::now();
        if self.is_disabled(settings) {
            return Err("本地离线 ASR 已禁用（ASR_LOCAL=off）".to_string());
        }
        let model_dir = self.model_dir(settings, asr_installer);
        let active = self.active_model(settings);
        if !self.models_present_for(&model_dir, active) {
            return Err(format!(
                "本地离线识别模型 {} 文件不完整（目录: {}）",
                active.id,
                model_dir.display()
            ));
        }

        let language = self.effective_language(settings);
        let num_threads = self.effective_num_threads(settings);

        self.transcribe_pcm16_for_model_inner(
            pcm16,
            sample_rate,
            active,
            &model_dir,
            &language,
            num_threads,
            t0,
            skip_trim,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn transcribe_pcm16_with_paths(
        &self,
        pcm16: &[u8],
        sample_rate: u32,
        model_path: &Path,
        _tokens_path: &Path,
        language: &str,
        num_threads: i32,
        t0: Instant,
    ) -> Result<LocalTranscribeResult, String> {
        let model_root = model_path
            .parent()
            .and_then(Path::parent)
            .unwrap_or_else(|| Path::new("."));
        self.transcribe_pcm16_for_model_inner(
            pcm16,
            sample_rate,
            default_model(),
            model_root,
            language,
            num_threads,
            t0,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn transcribe_pcm16_for_model_inner(
        &self,
        pcm16: &[u8],
        sample_rate: u32,
        model: &'static LocalAsrModelSpec,
        model_root: &Path,
        language: &str,
        num_threads: i32,
        t0: Instant,
        skip_trim: bool,
    ) -> Result<LocalTranscribeResult, String> {
        let rate = if sample_rate == 0 {
            LOCAL_ASR_SAMPLE_RATE
        } else {
            sample_rate
        };
        let trimmed = if skip_trim {
            pcm16
        } else {
            trim_pcm16_silence(pcm16, rate)
        };
        let samples = pcm16_le_to_f32(trimmed);
        let audio_sec = samples.len() as f64 / rate as f64;
        if samples.is_empty() {
            return Ok(LocalTranscribeResult {
                text: String::new(),
                infer_ms: 0,
                decode_ms: 0,
                total_ms: t0.elapsed().as_millis() as u64,
                audio_sec: 0.0,
            });
        }

        let api = match self.get_or_load_api() {
            Ok(api) => api,
            Err(err) => {
                self.record_error(Some(err.clone()));
                return Err(err);
            }
        };

        let mut guard = self
            .recognizer
            .lock()
            .map_err(|_| "本地 ASR 锁状态异常".to_string())?;

        self.ensure_recognizer_loaded(api, &mut guard, model, model_root, language, num_threads)?;

        let rec = guard
            .as_ref()
            .ok_or_else(|| "本地 ASR 实例未初始化".to_string())?;

        let infer_start = Instant::now();
        let stream_ptr = unsafe { (api.create_offline_stream)(rec.ptr) };
        if stream_ptr.is_null() {
            return Err("SherpaOnnxCreateOfflineStream 返回空指针".to_string());
        }
        let stream = StreamGuard {
            ptr: stream_ptr,
            destroy: api.destroy_offline_stream,
        };

        unsafe {
            (api.accept_waveform_offline)(
                stream.ptr,
                rate as i32,
                samples.as_ptr(),
                samples.len() as i32,
            );
            (api.decode_offline_stream)(rec.ptr, stream.ptr);
        }

        let json_ptr = unsafe { (api.get_offline_stream_result_as_json)(stream.ptr) };
        if json_ptr.is_null() {
            return Err("SherpaOnnxGetOfflineStreamResultAsJson 返回空指针".to_string());
        }
        let json_guard = ResultJsonGuard {
            ptr: json_ptr,
            destroy: api.destroy_offline_stream_result_json,
        };

        let raw_json = unsafe { CStr::from_ptr(json_guard.ptr) }
            .to_string_lossy()
            .into_owned();
        drop(json_guard);
        drop(stream);

        let infer_ms = infer_start.elapsed().as_millis() as u64;
        let text = serde_json::from_str::<Value>(&raw_json)
            .ok()
            .and_then(|v| v.get("text").and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_default()
            .trim()
            .to_owned();

        Ok(LocalTranscribeResult {
            text,
            infer_ms,
            decode_ms: 0,
            total_ms: t0.elapsed().as_millis() as u64,
            audio_sec,
        })
    }

    /// Transcribe an uploaded audio file (WAV directly in Rust, or compressed
    /// webm/m4a/ogg/mp3 via `ffmpeg`) synchronously.
    pub fn transcribe_audio_bytes_blocking(
        &self,
        audio_bytes: &[u8],
        settings: &VoiceSettingsStore,
        asr_installer: &AsrInstaller,
    ) -> Result<LocalTranscribeResult, String> {
        let t0 = Instant::now();
        let decode_start = Instant::now();
        let (pcm16, sample_rate) = if audio_bytes.len() >= 12
            && &audio_bytes[0..4] == b"RIFF"
            && &audio_bytes[8..12] == b"WAVE"
        {
            match parse_wav_pcm16(audio_bytes) {
                Ok(parsed) => parsed,
                Err(_) => (decode_via_ffmpeg(audio_bytes)?, LOCAL_ASR_SAMPLE_RATE),
            }
        } else {
            (decode_via_ffmpeg(audio_bytes)?, LOCAL_ASR_SAMPLE_RATE)
        };
        let decode_ms = decode_start.elapsed().as_millis() as u64;

        let mut res =
            self.transcribe_pcm16_blocking(&pcm16, sample_rate, settings, asr_installer)?;
        res.decode_ms = decode_ms;
        res.total_ms = t0.elapsed().as_millis() as u64;
        Ok(res)
    }
}

fn create_offline_recognizer(
    api: &SherpaApi,
    model: &'static LocalAsrModelSpec,
    model_dir: &Path,
    language: &str,
    num_threads: i32,
) -> Result<*const c_void, String> {
    let c_provider = CString::new("cpu").unwrap();
    let c_decoding = CString::new("greedy_search").unwrap();
    let c_empty = CString::new("").unwrap();

    let mut cfg: SherpaOnnxOfflineRecognizerConfig = unsafe { std::mem::zeroed() };
    cfg.feat_config.sample_rate = LOCAL_ASR_SAMPLE_RATE as i32;
    cfg.feat_config.feature_dim = 80;

    cfg.model_config.num_threads = num_threads;
    cfg.model_config.debug = 0;
    cfg.model_config.provider = c_provider.as_ptr();
    cfg.model_config.model_type = c_empty.as_ptr();
    cfg.model_config.modeling_unit = c_empty.as_ptr();
    cfg.model_config.bpe_vocab = c_empty.as_ptr();
    cfg.model_config.telespeech_ctc = c_empty.as_ptr();

    cfg.decoding_method = c_decoding.as_ptr();
    cfg.max_active_paths = 4;

    // Keep owned CStrings alive across the C FFI call.
    let mut owned: Vec<CString> = Vec::new();
    let mut push = |c: CString| -> *const c_char {
        let ptr = c.as_ptr();
        owned.push(c);
        ptr
    };

    match model.kind {
        LocalAsrModelKind::SenseVoice => {
            let c_model = path_to_cstring(&model_dir.join(SENSE_VOICE_MODEL_FILE))?;
            let c_tokens = path_to_cstring(&model_dir.join(SENSE_VOICE_TOKENS_FILE))?;
            let c_lang = CString::new(language).map_err(|e| format!("无效语言参数: {e}"))?;
            cfg.model_config.tokens = push(c_tokens);
            cfg.model_config.sense_voice.model = push(c_model);
            cfg.model_config.sense_voice.language = push(c_lang);
            cfg.model_config.sense_voice.use_itn = 1;
        }
        LocalAsrModelKind::FunAsrNano => {
            let c_enc = path_to_cstring(&model_dir.join("encoder_adaptor.int8.onnx"))?;
            let c_emb = path_to_cstring(&model_dir.join("embedding.int8.onnx"))?;
            let c_llm = path_to_cstring(&model_dir.join("llm.int8.onnx"))?;
            let c_tok = path_to_cstring(&model_dir.join("Qwen3-0.6B"))?;
            cfg.model_config.funasr_nano.encoder_adaptor = push(c_enc);
            cfg.model_config.funasr_nano.embedding = push(c_emb);
            cfg.model_config.funasr_nano.llm = push(c_llm);
            cfg.model_config.funasr_nano.tokenizer = push(c_tok);
            cfg.model_config.funasr_nano.itn = 1;
            let trimmed_lang = language.trim();
            if !trimmed_lang.is_empty() && !trimmed_lang.eq_ignore_ascii_case("auto") {
                let c_lang =
                    CString::new(trimmed_lang).map_err(|e| format!("无效语言参数: {e}"))?;
                cfg.model_config.funasr_nano.language = push(c_lang);
            }
        }
        LocalAsrModelKind::FireRedAsr => {
            let c_enc = path_to_cstring(&model_dir.join("encoder.int8.onnx"))?;
            let c_dec = path_to_cstring(&model_dir.join("decoder.int8.onnx"))?;
            let c_tokens = path_to_cstring(&model_dir.join("tokens.txt"))?;
            cfg.model_config.tokens = push(c_tokens);
            cfg.model_config.fire_red_asr.encoder = push(c_enc);
            cfg.model_config.fire_red_asr.decoder = push(c_dec);
        }
    }

    let ptr = unsafe { (api.create_offline_recognizer)(&cfg) };
    drop(owned);
    if ptr.is_null() {
        return Err(format!(
            "SherpaOnnxCreateOfflineRecognizer 初始化失败（model={}, dir={}）",
            model.id,
            model_dir.display()
        ));
    }
    Ok(ptr)
}

fn path_to_cstring(path: &Path) -> Result<CString, String> {
    let text = path
        .to_str()
        .ok_or_else(|| format!("路径包含非 UTF-8 字符: {}", path.display()))?;
    CString::new(text).map_err(|e| format!("路径包含 NUL 字节: {e}"))
}

fn is_nonempty_file(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|m| m.is_file() && m.len() > 0)
        .unwrap_or(false)
}

fn pcm16_frame_is_voiced(frame: &[u8]) -> bool {
    let (pairs, _) = frame.as_chunks::<2>();
    if pairs.is_empty() {
        return false;
    }
    let mut sum_sq: u64 = 0;
    let mut peak: i32 = 0;
    for pair in pairs {
        let abs = (i16::from_le_bytes([pair[0], pair[1]]) as i32).abs();
        if abs > peak {
            peak = abs;
        }
        sum_sq = sum_sq.saturating_add((abs as u64) * (abs as u64));
    }
    let rms = ((sum_sq / pairs.len() as u64) as f64).sqrt();
    rms >= 140.0 || (peak >= 450 && rms >= 75.0)
}

/// Scan 16-bit signed little-endian mono PCM in 20ms windows, trimming excess
/// leading/trailing silence (preserving ~100ms padding on both edges) and
/// rejecting segments with fewer than 160ms of total voiced audio so transient
/// breath/click noises cannot trigger SenseVoice phantom hallucinations.
///
/// Returns `(trimmed_slice, voiced_ms)`. When rejected or silent, `trimmed_slice`
/// is empty.
pub fn trim_pcm16_silence_with_stats(pcm: &[u8], sample_rate: u32) -> (&[u8], u64) {
    let rate = if sample_rate == 0 {
        LOCAL_ASR_SAMPLE_RATE
    } else {
        sample_rate
    };
    let aligned_len = pcm.len() & !1;
    if aligned_len < 2 {
        return (&[], 0);
    }
    let aligned = &pcm[..aligned_len];
    let frame_samples = ((rate as usize) * TRIM_FRAME_MS / 1000).max(1);
    let frame_bytes = frame_samples * 2;
    let pad_frames = TRIM_PAD_MS / TRIM_FRAME_MS;
    let min_voiced_samples = ((rate as usize) * TRIM_MIN_VOICED_MS / 1000).max(1);

    let mut first_voiced: Option<usize> = None;
    let mut last_voiced: usize = 0;
    let mut voiced_samples: usize = 0;
    let mut total_frames: usize = 0;

    for (idx, frame) in aligned.chunks(frame_bytes).enumerate() {
        total_frames = idx + 1;
        if pcm16_frame_is_voiced(frame) {
            if first_voiced.is_none() {
                first_voiced = Some(idx);
            }
            last_voiced = idx;
            voiced_samples += frame.len() / 2;
        }
    }

    let voiced_ms = (voiced_samples as u64) * 1000 / (rate as u64);
    let Some(first) = first_voiced else {
        return (&[], 0);
    };
    if voiced_samples < min_voiced_samples {
        return (&[], voiced_ms);
    }

    let start_frame = first.saturating_sub(pad_frames);
    let end_frame_exclusive = (last_voiced + 1 + pad_frames).min(total_frames);
    let start_byte = (start_frame * frame_bytes).min(aligned.len());
    let end_byte = (end_frame_exclusive * frame_bytes).min(aligned.len());
    (&aligned[start_byte..end_byte], voiced_ms)
}

/// Pure-Rust PCM16 speech-edge trimmer. Scans 20ms windows using RMS/peak
/// energy, trims excess leading and trailing silence (~100ms padding kept on
/// each side), and returns an empty slice when total voiced duration is <160ms.
pub fn trim_pcm16_silence(pcm: &[u8], sample_rate: u32) -> &[u8] {
    trim_pcm16_silence_with_stats(pcm, sample_rate).0
}

fn pcm16_le_to_f32(pcm16: &[u8]) -> Vec<f32> {
    let (chunks, _) = pcm16.as_chunks::<2>();
    let mut out = Vec::with_capacity(chunks.len());
    for pair in chunks {
        let sample = i16::from_le_bytes([pair[0], pair[1]]);
        out.push(f32::from(sample) / 32768.0);
    }
    out
}

/// Parse an uncompressed 16-bit PCM WAV file into mono 16-bit little-endian PCM
/// bytes plus its sample rate (sherpa-onnx resamples any sample rate internally).
pub fn parse_wav_pcm16(bytes: &[u8]) -> Result<(Vec<u8>, u32), String> {
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("不是有效的 WAV 文件".to_string());
    }
    let mut offset = 12usize;
    let mut audio_format: Option<u16> = None;
    let mut channels: Option<u16> = None;
    let mut sample_rate: Option<u32> = None;
    let mut bits_per_sample: Option<u16> = None;
    let mut data_slice: Option<&[u8]> = None;

    while offset + 8 <= bytes.len() {
        let chunk_id = &bytes[offset..offset + 4];
        let chunk_size = u32::from_le_bytes([
            bytes[offset + 4],
            bytes[offset + 5],
            bytes[offset + 6],
            bytes[offset + 7],
        ]) as usize;
        let payload_start = offset + 8;
        let payload_end = payload_start.saturating_add(chunk_size).min(bytes.len());
        if chunk_id == b"fmt " && payload_end >= payload_start + 16 {
            let fmt = &bytes[payload_start..payload_end];
            audio_format = Some(u16::from_le_bytes([fmt[0], fmt[1]]));
            channels = Some(u16::from_le_bytes([fmt[2], fmt[3]]));
            sample_rate = Some(u32::from_le_bytes([fmt[4], fmt[5], fmt[6], fmt[7]]));
            bits_per_sample = Some(u16::from_le_bytes([fmt[14], fmt[15]]));
        } else if chunk_id == b"data" {
            data_slice = Some(&bytes[payload_start..payload_end]);
            break;
        }
        // Chunks are word-aligned (padded to even byte boundary).
        let padded = chunk_size + (chunk_size & 1);
        offset = payload_start.saturating_add(padded);
    }

    let fmt = audio_format.ok_or_else(|| "WAV 缺少 fmt 块".to_string())?;
    let ch = channels.unwrap_or(1);
    let rate = sample_rate.unwrap_or(LOCAL_ASR_SAMPLE_RATE);
    let bits = bits_per_sample.unwrap_or(16);
    if fmt != 1 || bits != 16 || ch == 0 {
        return Err(format!(
            "不支持的 WAV 编码（format={fmt}, channels={ch}, bits={bits}）"
        ));
    }
    let raw = data_slice.ok_or_else(|| "WAV 缺少 data 块".to_string())?;
    if ch == 1 {
        let aligned_len = raw.len() & !1;
        return Ok((raw[..aligned_len].to_vec(), rate));
    }

    let frame_bytes = (ch as usize) * 2;
    let frames = raw.len() / frame_bytes;
    let mut mono = Vec::with_capacity(frames * 2);
    for frame in raw.chunks_exact(frame_bytes) {
        let mut acc: i32 = 0;
        for sample_pair in frame.as_chunks::<2>().0 {
            acc += i16::from_le_bytes([sample_pair[0], sample_pair[1]]) as i32;
        }
        let avg = (acc / (ch as i32)).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
        mono.extend_from_slice(&avg.to_le_bytes());
    }
    Ok((mono, rate))
}

fn find_ffmpeg() -> Option<PathBuf> {
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let bin = dir.join(if cfg!(windows) {
                "ffmpeg.exe"
            } else {
                "ffmpeg"
            });
            if bin.is_file() {
                return Some(bin);
            }
        }
    }
    for dir in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"] {
        let bin = Path::new(dir).join("ffmpeg");
        if bin.is_file() {
            return Some(bin);
        }
    }
    None
}

fn decode_via_ffmpeg(audio_bytes: &[u8]) -> Result<Vec<u8>, String> {
    let ffmpeg = find_ffmpeg()
        .ok_or_else(|| "未找到 ffmpeg，无法将压缩音频解码为本地离线识别所需的 PCM16".to_string())?;
    let mut child = Command::new(ffmpeg)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-i",
            "pipe:0",
            "-f",
            "s16le",
            "-acodec",
            "pcm_s16le",
            "-ac",
            "1",
            "-ar",
            "16000",
            "pipe:1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("启动 ffmpeg 失败: {e}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        // Ignore broken-pipe if ffmpeg finishes early on malformed input.
        let _ = stdin.write_all(audio_bytes);
    }

    let output = child
        .wait_with_output()
        .map_err(|e| format!("等待 ffmpeg 解码失败: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(format!("ffmpeg 解码音频失败: {stderr}"));
    }
    Ok(output.stdout)
}

fn sherpa_lib_filename() -> Option<&'static str> {
    #[cfg(target_os = "macos")]
    {
        Some("libsherpa-onnx-c-api.dylib")
    }
    #[cfg(target_os = "linux")]
    {
        Some("libsherpa-onnx-c-api.so")
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

#[cfg(unix)]
fn ort_lib_filename() -> Option<&'static str> {
    #[cfg(target_os = "macos")]
    {
        Some("libonnxruntime.dylib")
    }
    #[cfg(target_os = "linux")]
    {
        Some("libonnxruntime.so")
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

fn platform_sherpa_package_name() -> Option<&'static str> {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        Some("sherpa-onnx-darwin-arm64")
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        Some("sherpa-onnx-darwin-x64")
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        Some("sherpa-onnx-linux-x64")
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        Some("sherpa-onnx-linux-arm64")
    }
    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64"),
    )))]
    {
        None
    }
}

#[cfg(unix)]
fn last_dlerror() -> String {
    let ptr = unsafe { libc::dlerror() };
    if ptr.is_null() {
        "unknown dlopen error".to_string()
    } else {
        unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned()
    }
}

#[cfg(unix)]
unsafe fn load_sym<T>(handle: *mut c_void, name: &str) -> Result<T, String> {
    let cname = CString::new(name).map_err(|e| format!("符号名无效 ({name}): {e}"))?;
    let sym = libc::dlsym(handle, cname.as_ptr());
    if sym.is_null() {
        return Err(format!("缺少符号 {name}: {}", last_dlerror()));
    }
    Ok(std::mem::transmute_copy(&sym))
}

#[cfg(unix)]
fn load_sherpa_api(candidate_dirs: &[PathBuf]) -> Result<SherpaApi, String> {
    let lib_name =
        sherpa_lib_filename().ok_or_else(|| "当前平台暂不支持动态加载 sherpa-onnx".to_string())?;
    let mut last_err = String::new();

    // Try concrete files in candidate directories first, then bare library name via system loader.
    let mut candidates: Vec<(Option<PathBuf>, PathBuf)> = Vec::new();
    for dir in candidate_dirs {
        let lib_path = dir.join(lib_name);
        if lib_path.is_file() {
            let ort_path = ort_lib_filename()
                .map(|n| dir.join(n))
                .filter(|p| p.is_file());
            candidates.push((ort_path, lib_path));
        }
    }
    candidates.push((None, PathBuf::from(lib_name)));

    for (ort_path, lib_path) in candidates {
        let mut ort_handle = std::ptr::null_mut();
        if let Some(ort) = ort_path {
            if let Ok(c_ort) = path_to_cstring(&ort) {
                ort_handle =
                    unsafe { libc::dlopen(c_ort.as_ptr(), libc::RTLD_LAZY | libc::RTLD_GLOBAL) };
            }
        }
        let c_lib = match path_to_cstring(&lib_path) {
            Ok(c) => c,
            Err(e) => {
                last_err = e;
                continue;
            }
        };
        let handle = unsafe { libc::dlopen(c_lib.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if handle.is_null() {
            last_err = format!("dlopen({}) 失败: {}", lib_path.display(), last_dlerror());
            continue;
        }

        let loaded = unsafe {
            (|| -> Result<SherpaApi, String> {
                let create_offline_recognizer: FnCreateOfflineRecognizer =
                    load_sym(handle, "SherpaOnnxCreateOfflineRecognizer")?;
                let destroy_offline_recognizer: FnDestroyOfflineRecognizer =
                    load_sym(handle, "SherpaOnnxDestroyOfflineRecognizer")?;
                let create_offline_stream: FnCreateOfflineStream =
                    load_sym(handle, "SherpaOnnxCreateOfflineStream")?;
                let destroy_offline_stream: FnDestroyOfflineStream =
                    load_sym(handle, "SherpaOnnxDestroyOfflineStream")?;
                let accept_waveform_offline: FnAcceptWaveformOffline =
                    load_sym(handle, "SherpaOnnxAcceptWaveformOffline")?;
                let decode_offline_stream: FnDecodeOfflineStream =
                    load_sym(handle, "SherpaOnnxDecodeOfflineStream")?;
                let get_offline_stream_result_as_json: FnGetOfflineStreamResultAsJson =
                    load_sym(handle, "SherpaOnnxGetOfflineStreamResultAsJson")?;
                let destroy_offline_stream_result_json: FnDestroyOfflineStreamResultJson =
                    load_sym(handle, "SherpaOnnxDestroyOfflineStreamResultJson")?;

                let version = load_sym::<FnGetVersionStr>(handle, "SherpaOnnxGetVersionStr")
                    .ok()
                    .and_then(|f| {
                        let ptr = f();
                        (!ptr.is_null()).then(|| CStr::from_ptr(ptr).to_string_lossy().into_owned())
                    });

                Ok(SherpaApi {
                    _ort_handle: ort_handle,
                    _sherpa_handle: handle,
                    lib_path: lib_path.clone(),
                    version,
                    create_offline_recognizer,
                    destroy_offline_recognizer,
                    create_offline_stream,
                    destroy_offline_stream,
                    accept_waveform_offline,
                    decode_offline_stream,
                    get_offline_stream_result_as_json,
                    destroy_offline_stream_result_json,
                })
            })()
        };

        match loaded {
            Ok(api) => return Ok(api),
            Err(err) => {
                unsafe {
                    libc::dlclose(handle);
                }
                last_err = format!("加载 {} 符号失败: {err}", lib_path.display());
            }
        }
    }

    Err(if last_err.is_empty() {
        "未找到 sherpa-onnx 原生动态库".to_string()
    } else {
        last_err
    })
}

#[cfg(not(unix))]
fn load_sherpa_api(_candidate_dirs: &[PathBuf]) -> Result<SherpaApi, String> {
    Err("当前平台暂不支持纯 Rust 本地离线 sherpa-onnx 加载".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_wav(sample_rate: u32, channels: u16, samples: &[i16]) -> Vec<u8> {
        let mut data = Vec::with_capacity(samples.len() * 2);
        for &s in samples {
            data.extend_from_slice(&s.to_le_bytes());
        }
        let data_len = data.len() as u32;
        let byte_rate = sample_rate * (channels as u32) * 2;
        let block_align = channels * 2;
        let mut wav = Vec::with_capacity(44 + data.len());
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36u32 + data_len).to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&channels.to_le_bytes());
        wav.extend_from_slice(&sample_rate.to_le_bytes());
        wav.extend_from_slice(&byte_rate.to_le_bytes());
        wav.extend_from_slice(&block_align.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_len.to_le_bytes());
        wav.extend_from_slice(&data);
        wav
    }

    #[test]
    fn wav_parser_decodes_mono_and_stereo_pcm16() {
        let mono_wav = make_wav(16_000, 1, &[100, -200, 300, -400]);
        let (pcm, rate) = parse_wav_pcm16(&mono_wav).expect("mono wav parses");
        assert_eq!(rate, 16_000);
        assert_eq!(pcm.len(), 8);

        let stereo_wav = make_wav(48_000, 2, &[1000, 3000, -1000, -3000]);
        let (pcm, rate) = parse_wav_pcm16(&stereo_wav).expect("stereo wav parses");
        assert_eq!(rate, 48_000);
        assert_eq!(pcm.len(), 4);
        assert_eq!(i16::from_le_bytes([pcm[0], pcm[1]]), 2000);
        assert_eq!(i16::from_le_bytes([pcm[2], pcm[3]]), -2000);
    }

    fn make_pcm16_tone(sample_rate: u32, duration_ms: usize, amplitude: i16) -> Vec<u8> {
        let count = (sample_rate as usize) * duration_ms / 1000;
        let mut out = Vec::with_capacity(count * 2);
        let freq = 440.0_f64;
        for i in 0..count {
            let t = i as f64 / sample_rate as f64;
            let val = ((2.0 * std::f64::consts::PI * freq * t).sin() * (amplitude as f64))
                .round()
                .clamp(i16::MIN as f64, i16::MAX as f64) as i16;
            out.extend_from_slice(&val.to_le_bytes());
        }
        out
    }

    fn make_pcm16_silence(sample_rate: u32, duration_ms: usize) -> Vec<u8> {
        vec![0u8; ((sample_rate as usize) * duration_ms / 1000) * 2]
    }

    #[test]
    fn trim_pcm16_silence_handles_silence_clicks_and_speech() {
        let rate = 16_000;
        let bytes_per_ms = (rate as usize / 1000) * 2; // 32 bytes/ms

        // Empty and pure silence return empty.
        assert!(trim_pcm16_silence(&[], rate).is_empty());
        let pure_silence = make_pcm16_silence(rate, 1000);
        assert!(trim_pcm16_silence(&pure_silence, rate).is_empty());

        // Short click/breath (< 160ms voiced) is rejected cleanly.
        let mut short_click = make_pcm16_silence(rate, 300);
        short_click.extend_from_slice(&make_pcm16_tone(rate, 100, 2000));
        short_click.extend_from_slice(&make_pcm16_silence(rate, 300));
        let (trimmed_click, voiced_ms) = trim_pcm16_silence_with_stats(&short_click, rate);
        assert!(trimmed_click.is_empty());
        assert_eq!(voiced_ms, 100);

        // Isolated single-sample electrical spike inside silence is ignored.
        let mut spike = make_pcm16_silence(rate, 500);
        let mid = (spike.len() / 2) & !1;
        spike[mid..mid + 2].copy_from_slice(&2000i16.to_le_bytes());
        assert!(trim_pcm16_silence(&spike, rate).is_empty());

        // Speech surrounded by 500ms leading + 500ms trailing silence trims to
        // ~100ms leading pad + 400ms speech + ~100ms trailing pad = 600ms.
        let mut speech = make_pcm16_silence(rate, 500);
        speech.extend_from_slice(&make_pcm16_tone(rate, 400, 2000));
        speech.extend_from_slice(&make_pcm16_silence(rate, 500));
        let (trimmed, voiced_ms) = trim_pcm16_silence_with_stats(&speech, rate);
        assert_eq!(voiced_ms, 400);
        assert_eq!(trimmed.len(), 600 * bytes_per_ms);
        // Trimming is idempotent on already-trimmed slices.
        assert_eq!(trim_pcm16_silence(trimmed, rate).len(), trimmed.len());

        // Speech with no surrounding silence keeps full voiced audio (even with odd trailing byte).
        let mut bare = make_pcm16_tone(rate, 200, 1500);
        bare.push(0x7f); // odd byte
        let trimmed_bare = trim_pcm16_silence(&bare, rate);
        assert_eq!(trimmed_bare.len(), 200 * bytes_per_ms);
    }

    #[test]
    fn warmup_blocking_returns_false_gracefully_when_unavailable() {
        let tmp = std::env::temp_dir().join(format!(
            "multicc-local-asr-warmup-test-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&tmp);
        let engine = LocalAsrEngine::new(&tmp, &tmp);
        let settings = VoiceSettingsStore::new(&tmp, &tmp, &tmp);
        let installer = AsrInstaller::new(&tmp);
        // When model files are absent, warmup returns false without error or panic.
        assert!(!engine.warmup_blocking(&settings, &installer));
        let status = engine.status_json(&settings, &installer);
        assert_eq!(status["loaded"], json!(false));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn sense_voice_loads_and_decodes_when_installed() {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/tmp"));
        let pkg = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let engine = LocalAsrEngine::new(&pkg, &home);
        let model_dir = home.join(".multicc").join("asr-models");
        if !engine.models_present(&model_dir) || engine.find_library_path().is_none() {
            // Skip cleanly on CI machines without local SenseVoice models / dylib.
            return;
        }
        let settings = VoiceSettingsStore::new(&pkg, &home, &home);
        let installer = AsrInstaller::new(&home);
        if engine.is_available(&settings, &installer) {
            assert!(engine.warmup_blocking(&settings, &installer));
            // Second warmup call should be an immediate idempotent no-op.
            assert!(engine.warmup_blocking(&settings, &installer));
            assert_eq!(
                engine.status_json(&settings, &installer)["loaded"],
                json!(true)
            );
        }

        let (model_path, tokens_path) = engine.sense_voice_paths(&model_dir);
        // Pure silence is trimmed to empty and short-circuited without hallucination.
        let silence = make_pcm16_silence(16_000, 500);
        let silent_res = engine
            .transcribe_pcm16_with_paths(
                &silence,
                16_000,
                &model_path,
                &tokens_path,
                "auto",
                2,
                Instant::now(),
            )
            .expect("SenseVoice short-circuits silence cleanly");
        assert!(silent_res.text.is_empty());
        assert_eq!(silent_res.audio_sec, 0.0);

        // 0.5s of voiced synthetic PCM16 audio @ 16kHz exercises ONNX decoding.
        let tone = make_pcm16_tone(16_000, 500, 2000);
        let res = engine
            .transcribe_pcm16_with_paths(
                &tone,
                16_000,
                &model_path,
                &tokens_path,
                "auto",
                2,
                Instant::now(),
            )
            .expect("SenseVoice decodes voiced audio cleanly");
        assert!(res.audio_sec > 0.49 && res.audio_sec < 0.51);
    }

    #[test]
    fn find_library_path_caches_and_invalidates_after_install() {
        let Some(lib_name) = sherpa_lib_filename() else {
            return;
        };
        let tmp = std::env::temp_dir().join(format!(
            "multicc-local-asr-libcache-test-{}-{}",
            std::process::id(),
            crate::app::now_ms()
        ));
        let lib_dir = tmp.join(".multicc").join("asr-models").join("lib");
        let _ = std::fs::create_dir_all(&lib_dir);

        let engine = LocalAsrEngine::new(&tmp, &tmp);
        // Prime cache (may be None or a system path if installed on the host).
        let first = engine.find_library_path();
        assert_eq!(engine.find_library_path(), first);

        // Place a dummy library in the highest-priority home candidate only if
        // `first` was None (otherwise verify cache returns cached value until invalidated).
        let candidate = lib_dir.join(lib_name);
        if first.is_none() {
            std::fs::write(&candidate, b"dummy").unwrap();
            // Cached None is still returned before invalidation.
            assert_eq!(engine.find_library_path(), None);
            // After invalidation, the newly placed library is discovered and cached.
            engine.invalidate_library_cache();
            assert_eq!(engine.find_library_path(), Some(candidate.clone()));
            std::fs::remove_file(&candidate).unwrap();
            assert_eq!(engine.find_library_path(), Some(candidate));
            engine.invalidate_library_cache();
            assert_eq!(engine.find_library_path(), None);
        } else {
            // Even when a host library exists, invalidation re-populates cleanly.
            engine.invalidate_library_cache();
            assert_eq!(engine.find_library_path(), first);
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn transcribe_pcm16_trimmed_short_circuits_empty_input() {
        let tmp = std::env::temp_dir().join(format!(
            "multicc-local-asr-trimmed-test-{}-{}",
            std::process::id(),
            crate::app::now_ms()
        ));
        let model_dir = tmp.join(".multicc").join("asr-models");
        let sv_dir = model_dir.join(SENSE_VOICE_DIR_NAME);
        std::fs::create_dir_all(&sv_dir).unwrap();
        std::fs::write(sv_dir.join(SENSE_VOICE_MODEL_FILE), b"dummy").unwrap();
        std::fs::write(sv_dir.join(SENSE_VOICE_TOKENS_FILE), b"dummy").unwrap();

        let engine = LocalAsrEngine::new(&tmp, &tmp);
        let settings = VoiceSettingsStore::new(&tmp, &tmp, &tmp);
        let installer = AsrInstaller::new(&tmp);
        // Empty and 1-byte (sub-sample) inputs short-circuit before dlopen.
        let res = engine
            .transcribe_pcm16_trimmed_blocking(&[], 16_000, &settings, &installer)
            .expect("empty trimmed slice succeeds");
        assert!(res.text.is_empty());
        assert_eq!(res.audio_sec, 0.0);

        let res_odd = engine
            .transcribe_pcm16_trimmed_blocking(&[0x42], 16_000, &settings, &installer)
            .expect("single-byte trimmed slice succeeds");
        assert!(res_odd.text.is_empty());
        assert_eq!(res_odd.audio_sec, 0.0);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn multi_model_selection_and_presence_checks() {
        let tmp = std::env::temp_dir().join(format!(
            "multicc-local-asr-multimodel-test-{}-{}",
            std::process::id(),
            crate::app::now_ms()
        ));
        let model_dir = tmp.join(".multicc").join("asr-models");
        std::fs::create_dir_all(&model_dir).unwrap();

        let engine = LocalAsrEngine::new(&tmp, &tmp);
        let settings = VoiceSettingsStore::new(&tmp, &tmp, &tmp);
        let installer = AsrInstaller::new(&tmp);

        // Default baseline is sense-voice-funasr-nano.
        assert_eq!(engine.active_model(&settings).id, "sense-voice-funasr-nano");
        let status = installer.status_for(engine.active_model(&settings));
        assert_eq!(status["activeModel"], "sense-voice-funasr-nano");
        assert_eq!(status["models"].as_array().unwrap().len(), 3);

        // Install fake funasr-nano files and select it.
        let funasr_dir = model_dir.join("sherpa-onnx-funasr-nano-int8-2025-12-30");
        let tok_dir = funasr_dir.join("Qwen3-0.6B");
        std::fs::create_dir_all(&tok_dir).unwrap();
        std::fs::write(model_dir.join("silero_vad.onnx"), b"vad").unwrap();
        std::fs::write(funasr_dir.join("encoder_adaptor.int8.onnx"), b"enc").unwrap();
        std::fs::write(funasr_dir.join("embedding.int8.onnx"), b"emb").unwrap();
        std::fs::write(funasr_dir.join("llm.int8.onnx"), b"llm").unwrap();
        std::fs::write(tok_dir.join("tokenizer.json"), b"tok").unwrap();
        std::fs::write(tok_dir.join("vocab.json"), b"voc").unwrap();
        std::fs::write(tok_dir.join("merges.txt"), b"mrg").unwrap();

        let mut updates = serde_json::Map::new();
        updates.insert(
            "ASR_LOCAL_MODEL".to_string(),
            Value::String("funasr-nano".to_string()),
        );
        settings.apply_settings(&updates).unwrap();
        let active = engine.active_model(&settings);
        assert_eq!(active.id, "funasr-nano");
        assert!(engine.models_present_for(&model_dir, active));
        assert!(installer.models_present_for(active));

        // Install fake fire-red-asr2 files and select it.
        let fr_dir = model_dir.join("sherpa-onnx-fire-red-asr2-zh_en-int8-2026-02-26");
        std::fs::create_dir_all(&fr_dir).unwrap();
        std::fs::write(fr_dir.join("encoder.int8.onnx"), b"enc").unwrap();
        std::fs::write(fr_dir.join("decoder.int8.onnx"), b"dec").unwrap();
        std::fs::write(fr_dir.join("tokens.txt"), b"tok").unwrap();

        let mut updates2 = serde_json::Map::new();
        updates2.insert(
            "ASR_LOCAL_MODEL".to_string(),
            Value::String("fire-red-asr2".to_string()),
        );
        settings.apply_settings(&updates2).unwrap();
        let active2 = engine.active_model(&settings);
        assert_eq!(active2.id, "fire-red-asr2");
        assert!(engine.models_present_for(&model_dir, active2));
        assert!(installer.models_present_for(active2));

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
