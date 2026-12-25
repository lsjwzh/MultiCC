//! Local speech model artifacts, resumable HTTP validation and installation ownership.
use fs2::FileExt;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

pub const DEFAULT_MODEL_ID: &str = "sense-voice-funasr-nano";
pub const SV_DIR: &str = "sherpa-onnx-sense-voice-funasr-nano-int8-2025-12-17";
pub const SV_HF_REPO: &str = "csukuangfj/sherpa-onnx-sense-voice-funasr-nano-int8-2025-12-17";

pub const FUNASR_NANO_ID: &str = "funasr-nano";
pub const FUNASR_NANO_DIR: &str = "sherpa-onnx-funasr-nano-int8-2025-12-30";
pub const FUNASR_NANO_HF_REPO: &str = "csukuangfj/sherpa-onnx-funasr-nano-int8-2025-12-30";

pub const FIRE_RED_ASR2_ID: &str = "fire-red-asr2";
pub const FIRE_RED_ASR2_DIR: &str = "sherpa-onnx-fire-red-asr2-zh_en-int8-2026-02-26";
pub const FIRE_RED_ASR2_HF_REPO: &str =
    "csukuangfj2/sherpa-onnx-fire-red-asr2-zh_en-int8-2026-02-26";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalAsrModelKind {
    SenseVoice,
    FunAsrNano,
    FireRedAsr,
}

impl LocalAsrModelKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::SenseVoice => "sense-voice",
            Self::FunAsrNano => "funasr-nano",
            Self::FireRedAsr => "fire-red-asr",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Artifact {
    pub id: &'static str,
    pub dir: &'static str,
    pub hf_repo: &'static str,
    pub file: &'static str,
    pub bytes: u64,
}

impl Artifact {
    pub fn relative(&self) -> String {
        if self.id == "vad" {
            self.file.into()
        } else {
            format!("{}/{}", self.dir, self.file)
        }
    }

    pub fn sources(&self) -> [String; 2] {
        if self.id == "vad" {
            let gh = format!(
                "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/{}",
                self.file
            );
            [gh.clone(), format!("https://gh-proxy.com/{gh}")]
        } else {
            ["huggingface.co", "hf-mirror.com"]
                .map(|host| format!("https://{host}/{}/resolve/main/{}", self.hf_repo, self.file))
        }
    }
}

const VAD_ARTIFACT: Artifact = Artifact {
    id: "vad",
    dir: "",
    hf_repo: "",
    file: "silero_vad.onnx",
    bytes: 643_854,
};

pub const SENSE_VOICE_ARTIFACTS: [Artifact; 3] = [
    VAD_ARTIFACT,
    Artifact {
        id: "tokens",
        dir: SV_DIR,
        hf_repo: SV_HF_REPO,
        file: "tokens.txt",
        bytes: 939_815,
    },
    Artifact {
        id: "recognizer",
        dir: SV_DIR,
        hf_repo: SV_HF_REPO,
        file: "model.int8.onnx",
        bytes: 263_531_902,
    },
];

pub const FUNASR_NANO_ARTIFACTS: [Artifact; 7] = [
    VAD_ARTIFACT,
    Artifact {
        id: "merges",
        dir: FUNASR_NANO_DIR,
        hf_repo: FUNASR_NANO_HF_REPO,
        file: "Qwen3-0.6B/merges.txt",
        bytes: 1_671_853,
    },
    Artifact {
        id: "vocab",
        dir: FUNASR_NANO_DIR,
        hf_repo: FUNASR_NANO_HF_REPO,
        file: "Qwen3-0.6B/vocab.json",
        bytes: 2_776_833,
    },
    Artifact {
        id: "tokenizer",
        dir: FUNASR_NANO_DIR,
        hf_repo: FUNASR_NANO_HF_REPO,
        file: "Qwen3-0.6B/tokenizer.json",
        bytes: 11_422_654,
    },
    Artifact {
        id: "embedding",
        dir: FUNASR_NANO_DIR,
        hf_repo: FUNASR_NANO_HF_REPO,
        file: "embedding.int8.onnx",
        bytes: 155_584_380,
    },
    Artifact {
        id: "encoder_adaptor",
        dir: FUNASR_NANO_DIR,
        hf_repo: FUNASR_NANO_HF_REPO,
        file: "encoder_adaptor.int8.onnx",
        bytes: 237_792_748,
    },
    Artifact {
        id: "llm",
        dir: FUNASR_NANO_DIR,
        hf_repo: FUNASR_NANO_HF_REPO,
        file: "llm.int8.onnx",
        bytes: 600_356_593,
    },
];

pub const FIRE_RED_ASR2_ARTIFACTS: [Artifact; 4] = [
    VAD_ARTIFACT,
    Artifact {
        id: "tokens",
        dir: FIRE_RED_ASR2_DIR,
        hf_repo: FIRE_RED_ASR2_HF_REPO,
        file: "tokens.txt",
        bytes: 79_172,
    },
    Artifact {
        id: "decoder",
        dir: FIRE_RED_ASR2_DIR,
        hf_repo: FIRE_RED_ASR2_HF_REPO,
        file: "decoder.int8.onnx",
        bytes: 417_291_928,
    },
    Artifact {
        id: "encoder",
        dir: FIRE_RED_ASR2_DIR,
        hf_repo: FIRE_RED_ASR2_HF_REPO,
        file: "encoder.int8.onnx",
        bytes: 817_286_833,
    },
];

/// Back-compatible alias for the default baseline model's artifacts.
pub const ARTIFACTS: [Artifact; 3] = SENSE_VOICE_ARTIFACTS;

#[derive(Debug, Clone, Copy)]
pub struct LocalAsrModelSpec {
    pub id: &'static str,
    pub dir: &'static str,
    pub hf_repo: &'static str,
    pub kind: LocalAsrModelKind,
    pub is_default: bool,
    pub artifacts: &'static [Artifact],
}

impl LocalAsrModelSpec {
    pub fn total_bytes(&self) -> u64 {
        self.artifacts.iter().map(|a| a.bytes).sum()
    }
}

pub const MODELS: [LocalAsrModelSpec; 3] = [
    LocalAsrModelSpec {
        id: DEFAULT_MODEL_ID,
        dir: SV_DIR,
        hf_repo: SV_HF_REPO,
        kind: LocalAsrModelKind::SenseVoice,
        is_default: true,
        artifacts: &SENSE_VOICE_ARTIFACTS,
    },
    LocalAsrModelSpec {
        id: FUNASR_NANO_ID,
        dir: FUNASR_NANO_DIR,
        hf_repo: FUNASR_NANO_HF_REPO,
        kind: LocalAsrModelKind::FunAsrNano,
        is_default: false,
        artifacts: &FUNASR_NANO_ARTIFACTS,
    },
    LocalAsrModelSpec {
        id: FIRE_RED_ASR2_ID,
        dir: FIRE_RED_ASR2_DIR,
        hf_repo: FIRE_RED_ASR2_HF_REPO,
        kind: LocalAsrModelKind::FireRedAsr,
        is_default: false,
        artifacts: &FIRE_RED_ASR2_ARTIFACTS,
    },
];

pub fn default_model() -> &'static LocalAsrModelSpec {
    &MODELS[0]
}

pub fn find_model(id_or_dir: &str) -> Option<&'static LocalAsrModelSpec> {
    let trimmed = id_or_dir.trim();
    if trimmed.is_empty() {
        return None;
    }
    MODELS
        .iter()
        .find(|m| m.id.eq_ignore_ascii_case(trimmed) || m.dir.eq_ignore_ascii_case(trimmed))
}

pub fn total_bytes() -> u64 {
    default_model().total_bytes()
}

pub struct DownloadLock {
    // A stable inode serializes reclaimed markers and prevents a slow live owner from
    // being evicted when its marker is six hours old. Dropping the file unlocks it.
    _guard: File,
    marker: PathBuf,
}
impl DownloadLock {
    pub fn acquire(root: &Path, now_ms: f64) -> io::Result<Option<Self>> {
        fs::create_dir_all(root)?;
        let guard = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(root.join(".download.guard"))?;
        if guard.try_lock_exclusive().is_err() {
            return Ok(None);
        }
        let marker = root.join(".download.lock");
        match fs::metadata(&marker) {
            Ok(info) => {
                let modified = info
                    .modified()?
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs_f64()
                    * 1000.;
                if now_ms - modified < 6. * 3_600_000. {
                    return Ok(None);
                }
                fs::remove_file(&marker)?;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&marker)?;
        let lock = Self {
            _guard: guard,
            marker,
        };
        writeln!(file, "{}", std::process::id())?;
        Ok(Some(lock))
    }
}
impl Drop for DownloadLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.marker);
    }
}

pub enum ResponsePlan {
    Complete,
    Body { offset: u64, expected: Option<u64> },
}

fn invalid_range() -> String {
    "传输不完整（Content-Range 无法验证）".into()
}
fn range_value(value: Option<&str>) -> Result<&str, String> {
    let (unit, value) = value
        .and_then(|v| v.trim().split_once(' '))
        .ok_or_else(invalid_range)?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return Err(invalid_range());
    }
    Ok(value)
}
fn byte_count(value: &str) -> Result<u64, String> {
    if !value.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid_range());
    }
    value.parse().map_err(|_| invalid_range())
}
pub fn response_plan(
    status: u16,
    have: u64,
    length: Option<&str>,
    range: Option<&str>,
) -> Result<ResponsePlan, String> {
    if status == 416 {
        // Older mirrors omit Content-Range on 416. They historically signal an
        // already complete partial through the status code alone.
        let total = match range {
            Some(_) => byte_count(
                range_value(range)?
                    .strip_prefix("*/")
                    .ok_or_else(invalid_range)?,
            )?,
            None => have,
        };
        return if have > 0 && total == have {
            Ok(ResponsePlan::Complete)
        } else {
            Err(invalid_range())
        };
    }
    let length = length.map(|s| byte_count(s.trim())).transpose()?;
    match status {
        206 => {
            if range.is_none() {
                let expected = length
                    .map(|n| have.checked_add(n).ok_or_else(invalid_range))
                    .transpose()?;
                return Ok(ResponsePlan::Body {
                    offset: have,
                    expected,
                });
            }
            let (span, total) = range_value(range)?
                .split_once('/')
                .ok_or_else(invalid_range)?;
            let (start, end) = span.split_once('-').ok_or_else(invalid_range)?;
            let (start, end, total) = (byte_count(start)?, byte_count(end)?, byte_count(total)?);
            if start != have
                || end < start
                || end.checked_add(1) != Some(total)
                || length.is_some_and(|n| n != total - start)
            {
                return Err(invalid_range());
            }
            Ok(ResponsePlan::Body {
                offset: have,
                expected: Some(total),
            })
        }
        200..=299 => Ok(ResponsePlan::Body {
            offset: 0,
            expected: length,
        }),
        _ => Err(format!("HTTP {status}")),
    }
}

pub struct Progress {
    pub phase: &'static str,
    pub error: Option<String>,
    pub current: Option<usize>,
    pub started: f64,
    pub finished: f64,
    pub rate: f64,
    pub done: u64,
    pub total: u64,
    artifacts: &'static [Artifact],
    base: u64,
    last_at: f64,
    last_bytes: u64,
}
impl Default for Progress {
    fn default() -> Self {
        Self::for_model(default_model())
    }
}
impl Progress {
    pub fn for_model(model: &'static LocalAsrModelSpec) -> Self {
        Self {
            phase: "missing",
            error: None,
            current: None,
            started: 0.,
            finished: 0.,
            rate: 0.,
            done: 0,
            total: model.total_bytes(),
            artifacts: model.artifacts,
            base: 0,
            last_at: 0.,
            last_bytes: 0,
        }
    }
    pub fn begin(&mut self, at: f64) {
        self.begin_for(at, default_model());
    }
    pub fn begin_for(&mut self, at: f64, model: &'static LocalAsrModelSpec) {
        *self = Self {
            phase: "downloading",
            started: at,
            ..Self::for_model(model)
        };
    }
    pub fn current_file(&self) -> Option<&'static str> {
        self.current
            .and_then(|idx| self.artifacts.get(idx))
            .map(|a| a.file)
    }
    pub fn fail(&mut self, error: String) {
        self.phase = "failed";
        self.error = Some(error);
    }
    pub fn artifact(&mut self, index: usize) {
        self.current = Some(index);
        self.base = self.artifacts[..index].iter().map(|a| a.bytes).sum();
        self.done = self.base;
    }
    pub fn update(&mut self, at: f64, received: u64, expected: Option<u64>) {
        let i = self.current.expect("download in progress");
        self.done = self.base.saturating_add(received);
        let baseline_total: u64 = self.artifacts.iter().map(|a| a.bytes).sum();
        if let Some(expected) = expected.filter(|n| *n > 0) {
            self.total = baseline_total
                .saturating_sub(self.artifacts[i].bytes)
                .saturating_add(expected);
        }
        if self.last_at != 0. {
            let elapsed = at - self.last_at;
            if elapsed < 1000. {
                return;
            }
            let instant = (self.done as f64 - self.last_bytes as f64) * 1000. / elapsed;
            self.rate = if self.rate != 0. {
                self.rate * 0.6 + instant * 0.4
            } else {
                instant
            };
        }
        self.last_at = at;
        self.last_bytes = self.done;
    }
    pub fn finish(&mut self, at: f64, ready: bool) {
        self.done = self.total;
        self.finished = at;
        if ready {
            self.phase = "ready";
        } else {
            self.fail("下载完成但模型文件校验失败".into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_content_ranges_are_validated() {
        assert!(matches!(
            response_plan(206, 6, Some("4"), Some("bytes 6-9/10")),
            Ok(ResponsePlan::Body {
                offset: 6,
                expected: Some(10)
            })
        ));
        for range in [
            Some("bytes 5-8/9"),
            Some("bytes 6-8/10"),
            Some("bytes 6-9/*"),
            Some("bytes 6-4/5"),
        ] {
            assert!(response_plan(206, 6, None, range).is_err());
        }
        assert!(response_plan(206, 6, Some("3"), Some("bytes 6-9/10")).is_err());
        assert!(response_plan(416, 6, None, Some("bytes */5")).is_err());
        assert!(matches!(
            response_plan(416, 6, None, None),
            Ok(ResponsePlan::Complete)
        ));
        assert!(matches!(
            response_plan(416, 6, None, Some("bytes */6")),
            Ok(ResponsePlan::Complete)
        ));
    }

    #[test]
    fn catalog_contains_default_baseline_and_optional_models() {
        assert_eq!(default_model().id, "sense-voice-funasr-nano");
        assert_eq!(
            default_model().dir,
            "sherpa-onnx-sense-voice-funasr-nano-int8-2025-12-17"
        );
        assert_eq!(MODELS.len(), 3);
        assert!(find_model("sense-voice-funasr-nano").is_some());
        assert!(find_model("sherpa-onnx-sense-voice-funasr-nano-int8-2025-12-17").is_some());
        assert!(find_model("funasr-nano").is_some());
        assert!(find_model("sherpa-onnx-funasr-nano-int8-2025-12-30").is_some());
        assert!(find_model("fire-red-asr2").is_some());
        assert!(find_model("sherpa-onnx-fire-red-asr2-zh_en-int8-2026-02-26").is_some());
        assert!(find_model("unknown-model").is_none());

        let sv = find_model("sense-voice-funasr-nano").unwrap();
        assert_eq!(sv.artifacts[0].relative(), "silero_vad.onnx");
        assert_eq!(
            sv.artifacts[2].sources(),
            [
                "https://huggingface.co/csukuangfj/sherpa-onnx-sense-voice-funasr-nano-int8-2025-12-17/resolve/main/model.int8.onnx".to_string(),
                "https://hf-mirror.com/csukuangfj/sherpa-onnx-sense-voice-funasr-nano-int8-2025-12-17/resolve/main/model.int8.onnx".to_string(),
            ]
        );

        let funasr = find_model("funasr-nano").unwrap();
        assert_eq!(
            funasr.artifacts[1].relative(),
            "sherpa-onnx-funasr-nano-int8-2025-12-30/Qwen3-0.6B/merges.txt"
        );
        assert_eq!(
            funasr.artifacts[6].sources()[0],
            "https://huggingface.co/csukuangfj/sherpa-onnx-funasr-nano-int8-2025-12-30/resolve/main/llm.int8.onnx"
        );

        let firered = find_model("fire-red-asr2").unwrap();
        assert_eq!(
            firered.artifacts[3].sources()[0],
            "https://huggingface.co/csukuangfj2/sherpa-onnx-fire-red-asr2-zh_en-int8-2026-02-26/resolve/main/encoder.int8.onnx"
        );
    }
}
