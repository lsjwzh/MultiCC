//! napi wrappers for Auto Provider difficulty routing.
//!
//! The decisions and the verdict store live in
//! `multicc_core::auto_provider_routing`; this file marshals values and owns
//! the per-process store instance. The Jev call, the single-flight promise and
//! the host wiring stay in `src/chat/auto-provider-routing.js`.

use multicc_core::auto_provider_routing as kernel;
use multicc_core::js::serde::{js_string, js_to_number, to_serde};
use multicc_core::js::JsValue as V;
use napi::{
    bindgen_prelude::{JsValue as _, Unknown},
    Env, Result,
};
use napi_derive::napi;
use serde_json::Value;
use std::cell::RefCell;

fn read(env: Env, value: Unknown<'_>) -> Result<V> {
    unsafe { crate::js_bridge::read_value(env.raw(), value.raw(), 0, &mut Vec::new()) }
}

/// The JS value as ordinary JSON data. `undefined` arrives as `null`, which is
/// what every field read here treats it as.
fn data(env: Env, value: Unknown<'_>) -> Result<Value> {
    Ok(to_serde(&read(env, value)?))
}

fn reason(error: String) -> napi::Error {
    napi::Error::from_reason(error)
}

#[napi]
pub fn auto_provider_text_hash(env: Env, text: Unknown<'_>) -> Result<String> {
    let text = data(env, text)?;
    Ok(kernel::text_hash(Some(&text)))
}

#[napi]
pub fn auto_provider_unknown_tier(
    env: Env,
    routing: Unknown<'_>,
    verdict: Unknown<'_>,
) -> Result<String> {
    let routing = data(env, routing)?;
    let verdict = data(env, verdict)?;
    let answer = kernel::unknown_tier(Some(&routing), Some(&verdict));
    serde_json::to_string(&answer).map_err(|error| reason(error.to_string()))
}

#[napi]
pub fn auto_provider_resolve_tier(env: Env, request: Unknown<'_>) -> Result<String> {
    let request = data(env, request)?;
    let answer = kernel::resolve_tier(&request).unwrap_or(Value::Null);
    serde_json::to_string(&answer).map_err(|error| reason(error.to_string()))
}

/// The store's own defaults, so JavaScript never restates them.
#[napi]
pub fn auto_provider_routing_defaults() -> Result<String> {
    Ok(format!(
        "{{\"defaultTtlMs\":{},\"maxEntries\":{}}}",
        kernel::DEFAULT_TTL_MS,
        kernel::MAX_ENTRIES
    ))
}

/// 构造 Aux 辅助模型语义评估所需的 Prompt（并返回极短寒暄是否应本地短路）。
#[napi]
pub fn smart_routing_build_aux_prompt(env: Env, request: Unknown<'_>) -> Result<String> {
    let request = data(env, request)?;
    let preference = request
        .get("preference")
        .and_then(Value::as_str)
        .map(|s| multicc_core::smart_routing::SmartPreference::parse(Some(s)));
    let allow_auto_effort = request.get("allowAutoEffort") != Some(&Value::Bool(false));
    let now_ms = request
        .get("now")
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite() && *n > 0.0)
        .unwrap_or_else(|| multicc_core::auth_runtime::now_ms());
    let candidate_catalog = if let Some(specs) = request
        .get("candidateCatalog")
        .and_then(|v| serde_json::from_value::<Vec<multicc_core::smart_routing::AuxCandidateSpec>>(v.clone()).ok())
    {
        specs
    } else if let Some(raw_candidates) = request.get("candidates").and_then(Value::as_array) {
        let home_cli = request
            .get("cli")
            .and_then(Value::as_str)
            .unwrap_or("claude");
        let smart_inputs: Vec<multicc_core::smart_routing::SmartCandidateInput> = raw_candidates
            .iter()
            .enumerate()
            .filter(|(_, c)| c.get("enabled") != Some(&Value::Bool(false)))
            .map(|(idx, c)| {
                let cli = c
                    .get("cli")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(home_cli)
                    .to_string();
                let pid = c
                    .get("providerId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let pname = c
                    .get("providerName")
                    .or_else(|| c.get("name"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&pid)
                    .to_string();
                let model = c
                    .get("model")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let model_options: Vec<String> = c
                    .get("modelOptions")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                let limit_entry = c.get("limitEntry").filter(|v| v.is_object()).cloned();
                multicc_core::smart_routing::SmartCandidateInput {
                    index: idx,
                    cli,
                    provider_id: pid,
                    provider_name: pname,
                    enabled: true,
                    model,
                    model_options,
                    auto_model: c.get("autoModel") == Some(&Value::Bool(true)),
                    effort: c.get("effort").and_then(Value::as_str).map(str::to_string),
                    priority: c.get("priority").and_then(Value::as_i64).unwrap_or(idx as i64 + 1),
                    is_official: c.get("isOfficial") == Some(&Value::Bool(true)),
                    cli_available: true,
                    limit_entry,
                    guard_blocked_reason: None,
                    in_flight_turns: 0,
                    claude_workflow: c.get("claudeWorkflow").and_then(Value::as_bool),
                    route_health: None,
                }
            })
            .collect();
        multicc_core::smart_routing::build_aux_candidate_specs(
            &smart_inputs,
            now_ms,
            5.0 * 60_000.0,
            allow_auto_effort,
        )
    } else {
        Vec::new()
    };
    let input = multicc_core::smart_routing::TaskEvalInput {
        text: request
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        context_tokens: request
            .get("contextTokens")
            .and_then(Value::as_u64)
            .unwrap_or(0),
        has_images: request.get("hasImages") == Some(&Value::Bool(true)),
        attachment_count: request
            .get("attachmentCount")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize,
        previous_failed: request.get("previousFailed") == Some(&Value::Bool(true)),
        turn_count: request
            .get("turnCount")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize,
        external_verdict: None,
        route_health_notes: request
            .get("routeHealthNotes")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default(),
        candidate_catalog,
        preference,
    };
    let short_circuit = multicc_core::smart_routing::should_short_circuit_aux(&input);
    let (system_prompt, prompt) = if short_circuit {
        (String::new(), String::new())
    } else {
        multicc_core::smart_routing::build_aux_eval_prompt(&input)
    };
    serde_json::to_string(&serde_json::json!({
        "shortCircuit": short_circuit,
        "systemPrompt": system_prompt,
        "prompt": prompt,
    }))
    .map_err(|error| reason(error.to_string()))
}

/// 严格解析 Aux 辅助模型返回的语义评估 JSON；失败时返回带降级码的 fallback verdict。
#[napi]
pub fn smart_routing_parse_aux_verdict(raw: String, latency_ms: Option<f64>) -> Result<String> {
    let verdict = match multicc_core::smart_routing::parse_aux_eval_response(&raw, latency_ms) {
        Ok(v) => v,
        Err(code) => multicc_core::smart_routing::aux_fallback_verdict(code, latency_ms),
    };
    serde_json::to_string(&verdict).map_err(|error| reason(error.to_string()))
}

/// One process-wide verdict store. The caller owns it (one per runtime) and
/// passes the clock, so the kernel never reads time itself.
#[napi]
pub struct RustAutoProviderRouting {
    state: RefCell<kernel::Store>,
}

#[napi]
impl RustAutoProviderRouting {
    #[napi(constructor)]
    pub fn new(env: Env, options: Unknown<'_>) -> Result<Self> {
        let options = data(env, options)?;
        let number = |key: &str| options.get(key).map(js_to_number);
        Ok(Self {
            state: RefCell::new(kernel::Store::new(number("ttlMs"), number("maxEntries"))),
        })
    }

    /// `remember(sessionId, hash, verdict)`.
    #[napi]
    pub fn remember(&self, env: Env, request: Unknown<'_>) -> Result<()> {
        let request = data(env, request)?;
        let session_id = request.get("sessionId").map(js_string).unwrap_or_default();
        let hash = request.get("hash").map(js_string).unwrap_or_default();
        let now = request.get("now").map(js_to_number).unwrap_or(f64::NAN);
        let verdict = request.get("verdict").cloned().unwrap_or(Value::Null);
        self.state
            .borrow_mut()
            .remember(&session_id, &hash, verdict, now);
        Ok(())
    }

    /// `consume({ sessionId, text })` — the verdict as JSON, or `null`.
    #[napi]
    pub fn consume(&self, env: Env, request: Unknown<'_>) -> Result<String> {
        let request = data(env, request)?;
        let session_id = request.get("sessionId").map(js_string).unwrap_or_default();
        let now = request.get("now").map(js_to_number).unwrap_or(f64::NAN);
        let answer = self
            .state
            .borrow_mut()
            .consume(&session_id, request.get("text"), now);
        serde_json::to_string(&answer.unwrap_or(Value::Null))
            .map_err(|error| reason(error.to_string()))
    }

    #[napi]
    pub fn clear_session(&self, session_id: String) {
        self.state.borrow_mut().clear_session(&session_id);
    }

    #[napi(getter)]
    pub fn size(&self) -> u32 {
        self.state.borrow().size() as u32
    }

    /// The effective entries cap, for the JavaScript single-flight map.
    #[napi(getter)]
    pub fn max_entries(&self) -> f64 {
        self.state.borrow().max_entries()
    }
}
