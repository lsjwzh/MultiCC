//! 本地任务评估规则目录（Task Evaluation Rules Catalog）。
//!
//! 随包编译一份多语言规则快照（`task_eval_rules.json`），运行期由网关从 GitHub
//! （Raw 主源 + jsDelivr 备源）定期同步到本地 `<data_root>/catalogs/task-eval-rules.json`，
//! 支持按文本字符集与词法自动识别语言（中文/英文/日文/韩文/西/法/德及通用技术词），
//! 新增或微调语言规则只需更新 GitHub 规则文件并递增 `revision`，无需重新发版。
use crate::provider_store;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::Path;
use std::sync::{Arc, LazyLock, RwLock};

pub const MAX_BYTES: usize = 512 * 1024;
pub const SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TierThresholds {
    pub standard: f64,
    pub complex: f64,
    pub frontier: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TierScores {
    pub simple: f64,
    pub standard: f64,
    pub complex: f64,
    pub frontier: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScoringParams {
    pub base_score: f64,
    pub tier_thresholds: TierThresholds,
    pub tier_required_scores: TierScores,
    pub tier_floor_scores: TierScores,
    pub frontier_min_score: f64,
    pub complex_min_score: f64,
    pub quick_max_score: f64,
    pub retry_escalation_min_score: f64,
    pub retry_escalation_bonus: f64,
    pub explicit_high_bonus: f64,
    pub explicit_low_penalty: f64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PhraseSet {
    #[serde(default)]
    pub architecture: Vec<String>,
    #[serde(default)]
    pub debug: Vec<String>,
    #[serde(default)]
    pub coding: Vec<String>,
    #[serde(default)]
    pub quick: Vec<String>,
    #[serde(default)]
    pub writing: Vec<String>,
    #[serde(default)]
    pub frontier_signals: Vec<String>,
    #[serde(default)]
    pub complex_signals: Vec<String>,
    #[serde(default)]
    pub explicit_high: Vec<String>,
    #[serde(default)]
    pub explicit_low: Vec<String>,
    #[serde(default)]
    pub retry_phrases: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskEvalRulesCatalog {
    pub schema_version: u32,
    pub revision: u64,
    pub updated_at: String,
    pub scoring: ScoringParams,
    pub common: PhraseSet,
    pub languages: BTreeMap<String, PhraseSet>,
}

struct ActiveRules {
    catalog: Arc<TaskEvalRulesCatalog>,
    source: &'static str,
}

fn score_0_100(v: f64) -> bool {
    v.is_finite() && (0.0..=100.0).contains(&v)
}

fn clean_phrase_list(items: &mut Vec<String>) {
    items.retain(|s| !s.trim().is_empty() && s.len() <= 120);
    for item in items.iter_mut() {
        *item = item.trim().to_lowercase();
    }
}

fn clean_phrase_set(set: &mut PhraseSet) {
    clean_phrase_list(&mut set.architecture);
    clean_phrase_list(&mut set.debug);
    clean_phrase_list(&mut set.coding);
    clean_phrase_list(&mut set.quick);
    clean_phrase_list(&mut set.writing);
    clean_phrase_list(&mut set.frontier_signals);
    clean_phrase_list(&mut set.complex_signals);
    clean_phrase_list(&mut set.explicit_high);
    clean_phrase_list(&mut set.explicit_low);
    clean_phrase_list(&mut set.retry_phrases);
}

pub fn parse(bytes: &[u8]) -> Result<TaskEvalRulesCatalog, &'static str> {
    if bytes.len() > MAX_BYTES {
        return Err("任务评估规则表体积超限");
    }
    let mut catalog: TaskEvalRulesCatalog =
        serde_json::from_slice(bytes).map_err(|_| "任务评估规则表 JSON 格式无效")?;
    if catalog.schema_version != SCHEMA_VERSION
        || catalog.revision == 0
        || catalog.updated_at.trim().is_empty()
        || catalog.languages.is_empty()
    {
        return Err("不支持的任务评估规则表版本或空语言目录");
    }
    let s = &catalog.scoring;
    if !score_0_100(s.base_score)
        || !score_0_100(s.tier_thresholds.standard)
        || !score_0_100(s.tier_thresholds.complex)
        || !score_0_100(s.tier_thresholds.frontier)
        || !(s.tier_thresholds.standard < s.tier_thresholds.complex
            && s.tier_thresholds.complex < s.tier_thresholds.frontier)
        || !score_0_100(s.tier_required_scores.simple)
        || !score_0_100(s.tier_required_scores.standard)
        || !score_0_100(s.tier_required_scores.complex)
        || !score_0_100(s.tier_required_scores.frontier)
        || !score_0_100(s.tier_floor_scores.simple)
        || !score_0_100(s.tier_floor_scores.standard)
        || !score_0_100(s.tier_floor_scores.complex)
        || !score_0_100(s.tier_floor_scores.frontier)
        || !score_0_100(s.frontier_min_score)
        || !score_0_100(s.complex_min_score)
        || !score_0_100(s.quick_max_score)
        || !score_0_100(s.retry_escalation_min_score)
        || !score_0_100(s.retry_escalation_bonus)
        || !score_0_100(s.explicit_high_bonus)
        || !score_0_100(s.explicit_low_penalty)
    {
        return Err("任务评估规则表阈值越界或顺序非法");
    }
    clean_phrase_set(&mut catalog.common);
    let mut normalized_langs = BTreeMap::new();
    for (lang, mut set) in catalog.languages {
        let code = lang.trim().to_ascii_lowercase();
        if code.is_empty()
            || code.len() > 16
            || !code
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b == b'-' || b == b'_')
        {
            return Err("任务评估规则表包含非法语言代码");
        }
        clean_phrase_set(&mut set);
        normalized_langs.insert(code, set);
    }
    catalog.languages = normalized_langs;
    Ok(catalog)
}

static BUNDLED: LazyLock<Arc<ActiveRules>> = LazyLock::new(|| {
    let catalog =
        parse(include_bytes!("task_eval_rules.json")).expect("bundled task_eval_rules.json valid");
    Arc::new(ActiveRules {
        catalog: Arc::new(catalog),
        source: "bundled",
    })
});

static ACTIVE: LazyLock<RwLock<Arc<ActiveRules>>> = LazyLock::new(|| RwLock::new(BUNDLED.clone()));

pub fn snapshot() -> Arc<TaskEvalRulesCatalog> {
    ACTIVE.read().unwrap().catalog.clone()
}

pub fn active_source() -> &'static str {
    ACTIVE.read().unwrap().source
}

fn activate(catalog: TaskEvalRulesCatalog, source: &'static str) {
    let mut active = ACTIVE.write().unwrap();
    if catalog.revision > active.catalog.revision {
        *active = Arc::new(ActiveRules {
            catalog: Arc::new(catalog),
            source,
        });
    }
}

fn read_cache(file: &Path) -> Result<Option<TaskEvalRulesCatalog>, &'static str> {
    let handle = match File::open(file) {
        Ok(handle) => handle,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("读取任务评估规则表缓存失败"),
    };
    let mut bytes = Vec::new();
    handle
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "读取任务评估规则表缓存失败")?;
    parse(&bytes).map(Some)
}

pub fn reload(file: &Path) -> Result<(), &'static str> {
    if let Some(catalog) = read_cache(file)? {
        activate(catalog, "cache");
    }
    Ok(())
}

pub fn install(file: &Path, bytes: &[u8]) -> Result<bool, String> {
    let candidate = parse(bytes)?;
    if candidate.revision <= snapshot().revision {
        return Ok(false);
    }
    let _lock = provider_store::lock(file)?;
    if let Ok(Some(cached)) = read_cache(file) {
        if cached.revision >= candidate.revision {
            activate(cached, "cache");
            return Ok(false);
        }
    }
    if candidate.revision > snapshot().revision {
        let value = serde_json::to_value(&candidate).map_err(|e| e.to_string())?;
        if serde_json::to_vec_pretty(&value)
            .map_err(|e| e.to_string())?
            .len()
            + 1
            > MAX_BYTES
        {
            return Err("任务评估规则表缓存过大".into());
        }
        provider_store::atomic_write(file, &value)?;
        activate(candidate, "github");
        return Ok(true);
    }
    Ok(false)
}

/// 根据文本字符脚本和典型停用词自动检测主要语言（支持中/日/韩/英/西/法/德，支持中英混排返回多语言列表）。
pub fn detect_languages(text: &str) -> Vec<&'static str> {
    let mut han = 0usize;
    let mut kana = 0usize;
    let mut hangul = 0usize;
    let mut latin = 0usize;
    let mut es_marks = 0usize;
    let mut fr_marks = 0usize;
    let mut de_marks = 0usize;

    for ch in text.chars() {
        let cp = ch as u32;
        if (0x3040..=0x30FF).contains(&cp) || (0x31F0..=0x31FF).contains(&cp) {
            kana += 1;
        } else if (0xAC00..=0xD7AF).contains(&cp) || (0x1100..=0x11FF).contains(&cp) {
            hangul += 1;
        } else if (0x4E00..=0x9FFF).contains(&cp) || (0x3400..=0x4DBF).contains(&cp) {
            han += 1;
        } else if ch.is_ascii_alphabetic() {
            latin += 1;
        } else if matches!(ch, 'ñ' | 'Ñ' | '¿' | '¡') {
            es_marks += 1;
            latin += 1;
        } else if matches!(ch, 'ç' | 'Ç' | 'œ' | 'Œ' | 'à' | 'è' | 'ê' | 'é' | 'ù') {
            fr_marks += 1;
            latin += 1;
        } else if matches!(ch, 'ß' | 'ä' | 'ö' | 'ü' | 'Ä' | 'Ö' | 'Ü') {
            de_marks += 1;
            latin += 1;
        }
    }

    let mut langs: Vec<&'static str> = Vec::new();
    // 含假名优先判定日文（日文常与汉字混排）
    if kana > 0 {
        langs.push("ja");
    }
    if hangul > 0 {
        langs.push("ko");
    }
    if han > 0 && kana == 0 {
        langs.push("zh");
    }
    if latin > 0 {
        let lower = text.to_lowercase();
        let es_hint = es_marks > 0
            || [
                " para ",
                " por favor",
                " cómo ",
                " sistema",
                "diseño",
                "arquitectura",
            ]
            .iter()
            .any(|w| lower.contains(w));
        let fr_hint = fr_marks > 0
            || [
                " pour ",
                " avec ",
                " comment ",
                " système",
                "concevoir",
                "erreur",
            ]
            .iter()
            .any(|w| lower.contains(w));
        let de_hint = de_marks > 0
            || [
                " bitte ",
                " fehler",
                " architektur",
                " funktion",
                " ursache",
                " übersetzen",
            ]
            .iter()
            .any(|w| lower.contains(w));
        if es_hint {
            langs.push("es");
        }
        if fr_hint {
            langs.push("fr");
        }
        if de_hint {
            langs.push("de");
        }
        // 技术文本常中英/多语混排，包含拉丁字母时始终附带 en 规则
        langs.push("en");
    }
    if langs.is_empty() {
        langs.push("en");
    }
    langs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_rules_load_and_detect_multiple_languages() {
        let snap = snapshot();
        assert_eq!(snap.schema_version, SCHEMA_VERSION);
        assert!(snap.languages.contains_key("zh"));
        assert!(snap.languages.contains_key("en"));
        assert!(snap.languages.contains_key("ja"));
        assert!(snap.languages.contains_key("ko"));
        assert!(snap.languages.contains_key("es"));
        assert!(snap.languages.contains_key("fr"));
        assert!(snap.languages.contains_key("de"));

        assert_eq!(detect_languages("请帮我重构这个架构"), vec!["zh"]);
        assert_eq!(
            detect_languages("请用 Rust 重构 state machine"),
            vec!["zh", "en"]
        );
        assert!(detect_languages("システム設計とデッドロックの原因調査").contains(&"ja"));
        assert!(detect_languages("아키텍처 리팩토링 및 데드락 원인 분석").contains(&"ko"));
        assert!(detect_languages("Por favor refactorizar la arquitectura").contains(&"es"));
        assert!(detect_languages("Veuillez déboguer cette erreur système").contains(&"fr"));
        assert!(detect_languages("Bitte Fehler und Speicherleck prüfen").contains(&"de"));
    }

    #[test]
    fn rejects_invalid_thresholds_or_oversized_rules() {
        assert!(parse(&vec![b' '; MAX_BYTES + 1]).is_err());
        let mut bad = serde_json::to_value(&*snapshot()).unwrap();
        bad["scoring"]["tierThresholds"]["standard"] = serde_json::json!(90.0);
        bad["scoring"]["tierThresholds"]["complex"] = serde_json::json!(70.0);
        assert!(parse(&serde_json::to_vec(&bad).unwrap()).is_err());
    }
}
