//! 网关侧 Aux 辅助模型语义任务评估器（默认主源，失败/超时/未配置时返回降级标记，
//! 由 `multicc_core::smart_routing::evaluate_task` 无缝回退到本地多语言规则引擎）。
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Mutex, OnceLock},
    time::Instant,
};

use multicc_core::{
    auth_runtime, auto_provider_routing,
    smart_routing::{self, ExternalVerdict, TaskEvalInput},
};
use serde_json::Value;

use super::aux_transport;

const CACHE_TTL_MS: f64 = 10.0 * 60_000.0;
const CACHE_MAX_ENTRIES: usize = 256;

#[derive(Clone)]
struct CachedVerdict {
    stored_at_ms: f64,
    verdict: ExternalVerdict,
}

static EVAL_CACHE: OnceLock<Mutex<BTreeMap<String, CachedVerdict>>> = OnceLock::new();

fn cache_lock() -> &'static Mutex<BTreeMap<String, CachedVerdict>> {
    EVAL_CACHE.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn cache_key(
    root: &Path,
    session_id: Option<&str>,
    text: &str,
    health_fp: &str,
    catalog_fp: &str,
) -> String {
    let root_hash =
        auto_provider_routing::text_hash(Some(&Value::String(root.to_string_lossy().into_owned())));
    let hash = auto_provider_routing::text_hash(Some(&Value::String(text.to_string())));
    let health_sig = auto_provider_routing::text_hash(Some(&Value::String(health_fp.to_string())));
    let catalog_sig =
        auto_provider_routing::text_hash(Some(&Value::String(catalog_fp.to_string())));
    match session_id.filter(|s| !s.is_empty()) {
        Some(sid) => format!("{root_hash}:{sid}:{hash}:{health_sig}:{catalog_sig}"),
        None => format!("{root_hash}:_preview_:{hash}:{health_sig}:{catalog_sig}"),
    }
}

fn get_cached(key: &str, now_ms: f64) -> Option<ExternalVerdict> {
    let mut map = cache_lock().lock().ok()?;
    let entry = map.get(key)?;
    if now_ms - entry.stored_at_ms > CACHE_TTL_MS {
        map.remove(key);
        return None;
    }
    Some(entry.verdict.clone())
}

fn put_cached(key: String, now_ms: f64, verdict: ExternalVerdict) {
    let Ok(mut map) = cache_lock().lock() else {
        return;
    };
    if map.len() >= CACHE_MAX_ENTRIES {
        // 清理过期项，若仍超限则淘汰最早的一条
        map.retain(|_, v| now_ms - v.stored_at_ms <= CACHE_TTL_MS);
        if map.len() >= CACHE_MAX_ENTRIES {
            if let Some(oldest_key) = map
                .iter()
                .min_by(|a, b| {
                    a.1.stored_at_ms
                        .partial_cmp(&b.1.stored_at_ms)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .map(|(k, _)| k.clone())
            {
                map.remove(&oldest_key);
            }
        }
    }
    map.insert(
        key,
        CachedVerdict {
            stored_at_ms: now_ms,
            verdict,
        },
    );
}

/// 异步调用 Aux 辅助模型对当前任务进行语义评估。
///
/// - 当 `evaluator == "local"` 时直接返回 `None`（纯本地规则引擎）；
/// - 当 `evaluator == "aux"`（默认）时：
///   1. 命中进程缓存（10 分钟）直接返回；
///   2. 否则在 `timeout_ms`（默认 2500ms）内直调 Aux 辅助模型并严格解析 JSON；
///   3. 未配置、超时、请求失败或解析失败时返回 `aux_fallback_verdict`，让调用方无缝回退到本地规则引擎。
///
/// 「要不要评估」的门控（免评估 / 继承上次档位 / 送评估）由调用方用
/// `smart_routing::aux_gate` 先行判定——它需要会话档位锚点，本函数只负责评估本身。
pub async fn evaluate_for_smart(
    root: &Path,
    home: &Path,
    session_id: Option<&str>,
    input: &TaskEvalInput,
    evaluator: &str,
    timeout_ms: u64,
) -> Option<ExternalVerdict> {
    if !evaluator.eq_ignore_ascii_case("aux") {
        return None;
    }
    let now_ms = auth_runtime::now_ms();
    let health_fp = multicc_core::route_health::health_fingerprint(Some(root), now_ms);
    let mut catalog_fp = smart_routing::aux_catalog_fingerprint(
        &input.candidate_catalog,
        input.preference,
        input.custom_rules.as_deref(),
    );
    // The prompt shows the previous turn whether or not a nudge is set, so the
    // cache key carries it too.
    if let Some(previous) = input.previous_turn.as_ref() {
        catalog_fp.push_str(&format!(";prev={}", previous.fingerprint()));
    }
    if let Some(nudge) = input.tier_nudge {
        catalog_fp.push_str(&format!(";nudge={}", nudge.as_str()));
    }
    let key = cache_key(root, session_id, &input.text, &health_fp, &catalog_fp);
    if let Some(mut hit) = get_cached(&key, now_ms) {
        if let Some(trace) = hit.trace.as_mut() {
            trace.cache_hit = true;
        }
        return Some(hit);
    }

    let (system_prompt, user_prompt) = smart_routing::build_aux_eval_prompt(input);
    let max_tokens: u64 = 512;
    let started = Instant::now();
    let reply = aux_transport::execute_quick_with_meta(
        root.to_path_buf(),
        home.to_path_buf(),
        system_prompt.clone(),
        user_prompt.clone(),
        timeout_ms,
        max_tokens,
    )
    .await;
    let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
    let traced_sys = smart_routing::clip_trace_text(&system_prompt, 12_000);
    let traced_user = smart_routing::clip_trace_text(&user_prompt, 12_000);

    match reply {
        Ok((raw, resolved_model)) => {
            match smart_routing::parse_aux_eval_response(&raw, Some(elapsed_ms)) {
                Ok(mut verdict) => {
                    if let Some(idx) = verdict.selected_candidate_index {
                        if let Some(spec) = input.candidate_catalog.iter().find(|c| c.index == idx)
                        {
                            if verdict.selected_provider_id.is_none() {
                                verdict.selected_provider_id = Some(spec.provider_id.clone());
                            }
                            if verdict.selected_cli.is_none() {
                                verdict.selected_cli = Some(spec.cli.clone());
                            }
                        }
                    }
                    verdict.evaluator_model = resolved_model.clone();
                    let mut trace = verdict.trace.take().unwrap_or_default();
                    trace.evaluator = Some("aux".to_string());
                    trace.model = resolved_model;
                    trace.system_prompt = Some(traced_sys);
                    trace.user_prompt = Some(traced_user);
                    trace.raw_response = Some(smart_routing::clip_trace_text(&raw, 6_000));
                    trace.timeout_ms = Some(timeout_ms);
                    trace.max_tokens = Some(max_tokens);
                    trace.cache_hit = false;
                    verdict.trace = Some(trace);
                    put_cached(key, now_ms, verdict.clone());
                    Some(verdict)
                }
                Err(code) => {
                    let mut verdict = smart_routing::aux_fallback_verdict(code, Some(elapsed_ms));
                    verdict.evaluator_model = resolved_model.clone();
                    verdict.trace = Some(smart_routing::EvalTrace {
                        evaluator: Some("aux".to_string()),
                        model: resolved_model,
                        system_prompt: Some(traced_sys),
                        user_prompt: Some(traced_user),
                        raw_response: Some(smart_routing::clip_trace_text(&raw, 6_000)),
                        parsed_verdict: None,
                        error: Some(code.to_string()),
                        cache_hit: false,
                        timeout_ms: Some(timeout_ms),
                        max_tokens: Some(max_tokens),
                    });
                    Some(verdict)
                }
            }
        }
        Err(code) => {
            let mut verdict = smart_routing::aux_fallback_verdict(code.clone(), Some(elapsed_ms));
            verdict.trace = Some(smart_routing::EvalTrace {
                evaluator: Some("aux".to_string()),
                model: None,
                system_prompt: Some(traced_sys),
                user_prompt: Some(traced_user),
                raw_response: None,
                parsed_verdict: None,
                error: Some(code),
                cache_hit: false,
                timeout_ms: Some(timeout_ms),
                max_tokens: Some(max_tokens),
            });
            Some(verdict)
        }
    }
}
