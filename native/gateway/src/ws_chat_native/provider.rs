//! Each managed child gets a scoped loopback capability. The gateway alone reads
//! the selected provider and uses the shared CPR request and streaming code.
use axum::{
    body::{to_bytes, Body, Bytes},
    extract::{Request, State},
    http::{HeaderName, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
    Router,
};
use futures_util::stream;
use multicc_core::provider_catalog::LocalLogins;
use multicc_core::{
    auth_runtime,
    auth_security::timing_safe_equal_text,
    auto_provider_policy,
    claude_lane::LaunchInput,
    exact_secret::{normalize_secrets, redact_fragments, Secrets, StreamRedactor},
    js::{self, buffer::Utf8Decoder, JsString, JsValue as V},
    provider_attempt_identity, provider_catalog, provider_limit_store, provider_store, random_id,
};
use multicc_cpr::{plan, transport::Exchange};
use serde_json::{json, Value};
use std::{
    io,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{net::TcpListener, sync::watch, task::JoinHandle};
use url::Url;

const MAX_REQUEST: usize = multicc_cpr::payload_prune::HARD_READ_LIMIT_BYTES;
const MODEL_KEYS: [&str; 5] = [
    "ANTHROPIC_MODEL",
    "ANTHROPIC_DEFAULT_SONNET_MODEL",
    "ANTHROPIC_DEFAULT_OPUS_MODEL",
    "ANTHROPIC_DEFAULT_HAIKU_MODEL",
    "ANTHROPIC_DEFAULT_FABLE_MODEL",
];

#[derive(Clone)]
pub(super) struct SubagentTarget {
    pub id: String,
    pub name: String,
    pub model: String,
    pub provider: Value,
    pub env: Value,
    pub codex_credential: Option<Value>,
    pub claude_official_token: Option<String>,
}

impl SubagentTarget {
    pub(super) fn stream_idle_timeout_ms(&self) -> u64 {
        stream_idle_timeout_ms_of(&self.provider)
    }
}

#[derive(Clone, Debug)]
pub(super) struct SmartRouteMeta {
    pub tier: Option<String>,
    pub preferred_tier: Option<String>,
    pub routing: Value,
}

#[derive(Clone, Debug)]
pub(super) struct SmartCrossCliPlan {
    pub cli: String,
    pub provider_id: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub smart_route: SmartRouteMeta,
}

#[derive(Clone)]
pub(super) struct Provider {
    pub id: String,
    pub name: String,
    pub model: Option<String>,
    effort: Option<String>,
    claude_workflow: Option<bool>,
    pub revision: String,
    provider: Value,
    env: Value,
    codex_credential: Option<Value>,
    claude_official_token: Option<String>,
    #[cfg(test)]
    official_base_url: Option<String>,
    pub subagent: Option<Box<SubagentTarget>>,
    protocol: &'static str,
    data_root: std::path::PathBuf,
    pub vendor_env: Vec<(String, String)>,
    pub vendor_redactions: Vec<String>,
    pub smart_route: Option<SmartRouteMeta>,
}

pub(super) enum CliRelay {
    Claude(crate::claude_relay_client::ClaudeCliRelayTarget),
    Codex(crate::codex_relay_client::CodexCliRelayTarget),
}

impl Provider {
    /// 这条线路的流式空闲超时（毫秒）：`settingsConfig.streamIdleTimeoutMs`，
    /// 给那种整段生成完才回数据的上游（本机 Web2API 转发 Gemini）放宽用。
    pub(super) fn stream_idle_timeout_ms(&self) -> u64 {
        stream_idle_timeout_ms_of(&self.provider)
    }

    /// Only for a one-way in-memory spawn-contract digest. This includes the
    /// credentials so credential rotation forces a resident process recycle.
    pub(super) fn resident_contract(&self) -> Value {
        json!({"id":self.id,"model":self.model,"effort":self.effort,
            "workflow":self.claude_workflow,"revision":self.revision,
            "protocol":self.protocol,"provider":self.provider,"env":self.env,
            "claudeOfficialToken":self.claude_official_token})
    }
    /// Resolve the CLI transport from the selected provider before creating a
    /// local inference proxy. The credential stays in the client relay.
    pub(super) fn cli_relay(&self, public_port: u16) -> Option<CliRelay> {
        let target = multicc_core::provider_routing::targets::relay(
            self.protocol,
            &self.provider,
            std::env::var("MULTICC_CLI_RELAY_FORCE").as_deref() == Ok("1"),
            &public_port.to_string(),
        );
        let relay_base_url = target["relayBaseUrl"].as_str()?.to_owned();
        let relay_auth_token = target["relayAuthToken"].as_str()?.to_owned();
        match self.protocol {
            "claude" => Some(CliRelay::Claude(
                crate::claude_relay_client::ClaudeCliRelayTarget {
                    relay_base_url,
                    relay_auth_token,
                },
            )),
            "codex" => Some(CliRelay::Codex(
                crate::codex_relay_client::CodexCliRelayTarget {
                    relay_base_url,
                    relay_auth_token,
                },
            )),
            _ => None,
        }
    }

    pub async fn load(
        app: &Arc<crate::app::App>,
        record: &V,
        prompt: Option<&str>,
    ) -> Result<Option<Self>, String> {
        Self::load_with_attempted(app, record, prompt, &[]).await
    }

    pub async fn load_with_attempted(
        app: &Arc<crate::app::App>,
        record: &V,
        prompt: Option<&str>,
        attempted: &[String],
    ) -> Result<Option<Self>, String> {
        if super::store::is_codex(record) {
            return Self::load_codex_for_app(app, record, attempted).await;
        }
        if !super::store::is_claude(record) {
            return Self::load_vendor_with_attempted(
                &app.data_root,
                &app.home_dir,
                record,
                attempted,
            )
            .await;
        }
        let root = &app.data_root;
        let home = &app.home_dir;
        let effective_raw = effective_provider_selection(root, home, record);
        let Some(mut sel) = (match effective_raw.as_ref() {
            Some(raw) => selection_from_value(raw)?,
            None => None,
        }) else {
            if !attempted.is_empty() {
                return Err("AUTO_PROVIDER_POOL_EXHAUSTED".into());
            }
            let mut loaded = Self::load_fixed_for_app(app, record).await?;
            if let Some(provider) = loaded.as_mut() {
                provider.subagent = Self::load_claude_subagent(root, home, record).await;
            }
            return Ok(loaded);
        };
        // Saved selections (including sticky smart routes) can predate the switch.
        // Disable in place so candidate indices still match the original selection.
        let logins = local_logins(root).await?;
        filter_terminal_candidates(&mut sel, &logins)?;
        refresh_expired_claude_candidates(app, &sel, attempted).await;
        let mut record_json = js::to_serde(record);
        if let Some(raw) = effective_raw {
            record_json["providerSelection"] = raw;
        }
        let has_custom_rules = sel["routing"]["customRules"]
            .as_str()
            .and_then(multicc_core::smart_routing::clean_custom_rules)
            .is_some();
        let external_verdict = if attempted.is_empty() || has_custom_rules {
            if let Some(prompt) = prompt {
                record_json["lastPromptText"] = json!(prompt);
                prepare_smart_verdict(app, &record_json, &sel, attempted).await
            } else {
                None
            }
        } else {
            if let Some(prompt) = prompt {
                record_json["lastPromptText"] = json!(prompt);
            }
            None
        };
        let root_owned = root.to_owned();
        let home_owned = home.to_owned();
        let attempted_owned = attempted.to_vec();
        let mut loaded = tokio::task::spawn_blocking(move || {
            choose(
                &root_owned,
                &home_owned,
                &record_json,
                &sel,
                external_verdict,
                &attempted_owned,
            )
        })
        .await
        .map_err(|error| error.to_string())??;
        if let Some(provider) = loaded.as_mut() {
            provider.subagent = Self::load_claude_subagent(root, home, record).await;
        }
        Ok(loaded)
    }

    pub(super) fn effort(&self) -> Option<&str> {
        self.effort.as_deref()
    }

    pub(super) fn uses_smart_routing(record: &V) -> bool {
        raw_smart_selection(record).is_some()
    }

    pub(super) fn uses_cross_cli_smart_routing(record: &V) -> bool {
        raw_smart_selection(record).is_some_and(|sel| {
            sel["cliSwitch"].as_str() == Some("routing")
                || multicc_core::run_config_presets::is_official_global_smart_selection(&sel)
        })
    }

    pub(super) fn has_custom_routing_rules_for(app: &crate::app::App, record: &V) -> bool {
        effective_smart_selection(&app.data_root, &app.home_dir, record).is_some_and(|sel| {
            sel["routing"]["customRules"]
                .as_str()
                .and_then(multicc_core::smart_routing::clean_custom_rules)
                .is_some()
        })
    }

    /// 跨 CLI 智能路由（`cliSwitch == "routing"`）：将池中所有受支持 CLI（claude / codex / agy 等）
    /// 的可用线路与前沿模型目录一并提交给 Aux/智能路由器决策。
    /// 若当前处于 24h 缓存保护锁内（首轮且未触发升/降档、冷却或破锁词），返回 `Ok(None)` 以保持原线路缓存复用。
    pub(super) async fn plan_smart_cross_cli_route(
        app: &Arc<crate::app::App>,
        record: &V,
        prompt: &str,
        attempted_providers: &[String],
        attempted_clis: &[String],
    ) -> Result<Option<SmartCrossCliPlan>, String> {
        let root = &app.data_root;
        let home = &app.home_dir;
        let Some(sel) = effective_smart_selection(root, home, record) else {
            return Ok(None);
        };
        if sel["cliSwitch"].as_str() != Some("routing") {
            return Ok(None);
        }
        let home_cli = multicc_core::cli_capability::name_of(&super::store::cli(record));
        let mut record_json = js::to_serde(record);
        record_json["providerSelection"] = sel.clone();
        record_json["lastPromptText"] = json!(prompt);
        let now = auth_runtime::now_ms();
        let (context_tokens, turn_count) = session_eval_meta(&record_json);
        let tier_nudge = if attempted_providers.is_empty() && attempted_clis.is_empty() {
            multicc_core::smart_routing::TierNudge::parse(record_json["smartTierNudge"].as_str())
        } else {
            None
        };
        let routing = &sel["routing"];
        let reeval_interval = routing["reevalIntervalMs"]
            .as_f64()
            .filter(|n| n.is_finite() && *n >= 0.0)
            .unwrap_or(multicc_core::auto_provider_config::DEFAULT_SMART_REEVAL_INTERVAL_MS as f64);

        // 首轮在 24h 缓存保护窗口内且原 CLI 线路健康时直接返回 None，沿用原线路保护缓存
        if attempted_providers.is_empty()
            && attempted_clis.is_empty()
            && reeval_interval > 0.0
            && tier_nudge.is_none()
            && sel["sticky"] != false
        {
            let key_matches = record_json["autoProviderLastRoute"]["selectionKey"]
                == multicc_core::auto_provider_selection_key::key_of(
                    &record_json["providerSelection"],
                );
            let locked_cli = record_json["autoProviderLastRoute"]["cli"]
                .as_str()
                .map(multicc_core::cli_capability::name_of);
            let locked_pid = record_json["autoProviderLastRoute"]["providerId"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if key_matches && locked_cli.as_deref() == Some(home_cli.as_str()) {
                if let (Some(pid), Some(ts)) = (
                    locked_pid,
                    record_json["autoProviderLastRoute"]["lastActiveAt"]
                        .as_f64()
                        .or_else(|| record_json["autoProviderLastRoute"]["decidedAt"].as_f64())
                        .filter(|n| n.is_finite() && *n > 0.0),
                ) {
                    let idle = now - ts;
                    if idle >= -600_000.0 && idle < reeval_interval {
                        let locked_model = record_json["autoProviderLastRoute"]["model"].as_str();
                        let lock_cooling = multicc_core::route_health::evaluate_route(
                            Some(root),
                            &home_cli,
                            pid,
                            locked_model,
                            now,
                        )
                        .state
                            == "cooling_down";
                        let limit_entries = load_limit_entries(root);
                        let lock_exhausted = is_candidate_exhausted(
                            &limit_entries,
                            &home_cli,
                            pid,
                            locked_model,
                            now,
                        );
                        if !lock_exhausted
                            && !multicc_core::smart_routing::should_break_cache_lock(
                                prompt,
                                turn_count.max(1),
                                tier_nudge,
                                lock_cooling,
                            )
                        {
                            return Ok(None);
                        }
                    }
                }
            }
        }

        let logins = local_logins(root).await?;
        let root_owned = root.to_owned();
        let home_owned = home.to_owned();
        let record_for_cands = record_json.clone();
        let sel_for_cands = sel.clone();
        let home_cli_for_cands = home_cli.clone();
        let attempted_c_owned = attempted_clis.to_vec();
        let (health_notes, smart_candidates) = tokio::task::spawn_blocking(move || {
            build_smart_candidates_for_pool(
                &root_owned,
                &home_owned,
                &record_for_cands,
                &sel_for_cands,
                &logins,
                &home_cli_for_cands,
                true,
                // Already-attempted lines stay in the pool: `LinePolicy` excludes them
                // for the Aux table and the pick alike, and the trust pin can still
                // resolve when the sticky line is the one that just failed.
                &[],
                &attempted_c_owned,
            )
        })
        .await
        .map_err(|error| error.to_string())?;

        if smart_candidates.is_empty() {
            return Ok(None);
        }

        let allow_auto_effort = routing["allowAutoEffort"] != false;
        let sticky_pid = (sel["sticky"] != false
            && record_json["autoProviderLastRoute"]["selectionKey"]
                == multicc_core::auto_provider_selection_key::key_of(
                    &record_json["providerSelection"],
                ))
        .then(|| {
            record_json["autoProviderLastRoute"]["providerId"]
                .as_str()
                .map(ToOwned::to_owned)
        })
        .flatten();
        // The Aux table and the pick read the same line rules.
        let line_policy = multicc_core::smart_routing::LinePolicy {
            home_cli: home_cli.clone(),
            allow_cross_cli: true,
            allow_cross_trust: sel["allowCrossTrust"] == true,
            background_active: false,
            sticky_provider_id: sticky_pid,
            attempted_provider_ids: attempted_providers.to_vec(),
        };
        if smart_candidates
            .iter()
            .all(|c| line_policy.exclusion(c, &smart_candidates).is_some())
        {
            return Ok(None);
        }
        let preference =
            multicc_core::smart_routing::SmartPreference::parse(routing["preference"].as_str());
        let custom_rules = routing["customRules"]
            .as_str()
            .and_then(multicc_core::smart_routing::clean_custom_rules);
        let session_tier = last_route_tier(&record_json);
        let previous_turn = last_route_turn(&record_json);
        let previous_failed = !attempted_providers.is_empty() || !attempted_clis.is_empty();
        let evaluator = routing["evaluator"].as_str().unwrap_or_else(|| {
            if routing["gateway"].is_string() || routing["endpoint"].is_string() {
                "jev"
            } else {
                "aux"
            }
        });
        let timeout_ms = routing["auxTimeoutMs"]
            .as_u64()
            .unwrap_or(multicc_core::smart_routing::DEFAULT_AUX_EVAL_TIMEOUT_MS);

        let gate_probe = multicc_core::smart_routing::TaskEvalInput {
            text: prompt.to_string(),
            context_tokens,
            turn_count,
            previous_failed,
            tier_nudge,
            custom_rules: custom_rules.clone(),
            ..Default::default()
        };
        let external_verdict =
            match multicc_core::smart_routing::aux_gate(&gate_probe, session_tier) {
                multicc_core::smart_routing::AuxGate::Skip => None,
                multicc_core::smart_routing::AuxGate::Inherit => {
                    session_tier.map(multicc_core::smart_routing::inherited_verdict)
                }
                multicc_core::smart_routing::AuxGate::Eval => {
                    let session_id = record_json["id"].as_str();
                    if evaluator == "jev" {
                        Some(
                            crate::app::auto_provider_routing::evaluate(
                                app, routing, prompt, session_id,
                            )
                            .await,
                        )
                    } else if evaluator.eq_ignore_ascii_case("aux") {
                        let catalog = multicc_core::smart_routing::build_aux_candidate_specs(
                            &smart_candidates,
                            &line_policy,
                            now,
                            5.0 * 60_000.0,
                            allow_auto_effort,
                        );
                        let eval_input = multicc_core::smart_routing::TaskEvalInput {
                            text: prompt.to_string(),
                            context_tokens,
                            turn_count,
                            previous_failed,
                            route_health_notes: health_notes.clone(),
                            candidate_catalog: catalog,
                            preference: Some(preference),
                            custom_rules: custom_rules.clone(),
                            tier_nudge,
                            previous_turn: previous_turn.clone(),
                            ..Default::default()
                        };
                        crate::app::smart_eval::evaluate_for_smart(
                            root,
                            home,
                            session_id,
                            &eval_input,
                            evaluator,
                            timeout_ms,
                        )
                        .await
                    } else {
                        None
                    }
                }
            };

        let evaluator_model = external_verdict
            .as_ref()
            .and_then(|v| v.evaluator_model.clone());
        let jev_meta = external_verdict
            .as_ref()
            .filter(|v| v.source.as_deref() == Some("jev") && v.ok)
            .map(|v| (v.tier_index, v.tier_count, v.code.clone()));
        let req = multicc_core::smart_routing::SmartSelectRequest {
            home_cli: line_policy.home_cli.clone(),
            now_ms: now,
            stale_after_ms: 5.0 * 60_000.0,
            task: multicc_core::smart_routing::TaskEvalInput {
                text: prompt.to_string(),
                context_tokens,
                turn_count,
                previous_failed,
                external_verdict,
                route_health_notes: health_notes,
                tier_nudge,
                previous_turn,
                custom_rules,
                ..Default::default()
            },
            candidates: smart_candidates,
            attempted_provider_ids: line_policy.attempted_provider_ids,
            sticky_cli: Some(home_cli),
            sticky_provider_id: line_policy.sticky_provider_id,
            sticky: sel["sticky"] != false,
            prefer_max_quota: sel["preferMaxQuota"] != false,
            allow_auto_effort,
            allow_cross_cli: line_policy.allow_cross_cli,
            allow_cross_trust: line_policy.allow_cross_trust,
            background_active: line_policy.background_active,
            preference,
            sticky_hysteresis: multicc_core::smart_routing::DEFAULT_STICKY_HYSTERESIS,
            cross_cli_penalty: multicc_core::smart_routing::DEFAULT_CROSS_CLI_PENALTY,
        };
        let result = multicc_core::smart_routing::select_best(&req);
        let trace = multicc_core::smart_routing::build_routing_trace(
            &req,
            &result,
            routing["customRules"].as_str(),
        );
        let Some(picked) = result.chosen else {
            return Ok(None);
        };
        let tier_str = result.demand.tier.as_str().to_owned();
        let effective_eval_model = matches!(result.demand.source.as_str(), "aux" | "hybrid")
            .then_some(evaluator_model)
            .flatten();
        let mut routing_meta = json!({
            "source": "smart",
            "evaluatorSource": result.demand.source,
            "evaluatorModel": effective_eval_model,
            "tier": tier_str,
            "tierLabel": result.demand.tier.zh_label(),
            "evalReason": result.demand.reason,
            "fallbackReason": result.demand.fallback_reason,
            "reasonCode": null,
            "prevProviderName": null,
            "latencyMs": result.demand.latency_ms,
            "cacheLocked": false,
            "reasonSummary": result.reason_summary,
            "trace": trace,
        });
        if let Some((tier_index, tier_count, code)) = jev_meta {
            if let Some(obj) = routing_meta.as_object_mut() {
                if let Some(idx) = tier_index {
                    obj.insert("tierIndex".into(), json!(idx));
                }
                if let Some(cnt) = tier_count {
                    obj.insert("tierCount".into(), json!(cnt));
                }
                if let Some(code) = code {
                    obj.insert("reasonCode".into(), json!(code));
                }
            }
        }
        let target_cli = multicc_core::cli_capability::name_of(&picked.cli);
        Ok(Some(SmartCrossCliPlan {
            cli: target_cli,
            provider_id: picked.provider_id,
            model: picked.model,
            effort: picked.effort,
            smart_route: SmartRouteMeta {
                tier: Some(tier_str),
                preferred_tier: None,
                routing: routing_meta,
            },
        }))
    }

    /// 按 `plan_smart_cross_cli_route` 产出的精确 `(cli, provider_id, model, effort)` 加载 Provider，
    /// 并附带完整的 `SmartRouteMeta`（确保 claude / codex / agy 均展示一致的判定详情）。
    pub(super) async fn load_planned(
        app: &Arc<crate::app::App>,
        record: &V,
        plan: &SmartCrossCliPlan,
    ) -> Result<Option<Self>, String> {
        let root = app.data_root.clone();
        let home = app.home_dir.clone();
        let plan_owned = plan.clone();
        let record_owned = record.clone();
        let mut loaded = match plan.cli.as_str() {
            "claude" => {
                let mut loaded = tokio::task::spawn_blocking(move || {
                    let list = stored_catalog(&root)?.unwrap_or_default();
                    let Some(config) =
                        lookup_claude_provider(&root, &home, &list, &plan_owned.provider_id)?
                    else {
                        return Err("provider_not_found".to_string());
                    };
                    let mut p = Self::configured_claude(
                        config,
                        plan_owned.provider_id.clone(),
                        plan_owned.model.clone(),
                        &home,
                        &root,
                    )?;
                    if let Some(provider) = p.as_mut() {
                        if let Some(model) = plan_owned.model.clone() {
                            provider.model = Some(model);
                        }
                        if let Some(effort) = plan_owned.effort.clone() {
                            provider.effort = Some(effort);
                        }
                    }
                    Ok(p)
                })
                .await
                .map_err(|error| error.to_string())??;
                if let Some(provider) = loaded.as_mut() {
                    provider.subagent =
                        Self::load_claude_subagent(&app.data_root, &app.home_dir, record).await;
                }
                loaded
            }
            "codex" => {
                if plan.provider_id == "codex-official" {
                    None
                } else {
                    tokio::task::spawn_blocking(move || {
                        let list = stored_catalog(&root)?.unwrap_or_default();
                        let Some(config) =
                            lookup_codex_provider(&root, &home, &list, &plan_owned.provider_id)?
                        else {
                            return Err("provider_not_found".to_string());
                        };
                        let mut p = Self::configured_codex(
                            config,
                            plan_owned.provider_id.clone(),
                            plan_owned.model.clone(),
                            &home,
                            &root,
                        )?;
                        if let Some(model) = plan_owned.model.clone() {
                            p.model = Some(model);
                        }
                        if let Some(effort) = plan_owned.effort.clone() {
                            p.effort = Some(effort);
                        }
                        Ok(Some(p))
                    })
                    .await
                    .map_err(|error| error.to_string())??
                }
            }
            lane => {
                let lane_owned = lane.to_owned();
                tokio::task::spawn_blocking(move || {
                    if multicc_core::provider_registry::NativeProviderLine::parse(
                        &plan_owned.provider_id,
                    )
                    .is_some_and(|line| line.cli() == lane_owned)
                    {
                        let mut p = Self::make_native_line(
                            &root,
                            &lane_owned,
                            plan_owned.provider_id.clone(),
                            plan_owned.model.clone(),
                        );
                        if lane_owned == "agy" {
                            let record_json = js::to_serde(&record_owned);
                            let (agy_name, _, _) = collect_agy_provider_info(&home, &record_json);
                            if !agy_name.is_empty() {
                                p.name = agy_name;
                            }
                        }
                        if let Some(effort) = plan_owned.effort.clone() {
                            p.effort = Some(effort);
                        }
                        return Ok::<Option<Self>, String>(Some(p));
                    }
                    if multicc_core::provider_catalog::is_official_provider_id(
                        &lane_owned,
                        Some(&json!(plan_owned.provider_id)),
                    ) {
                        return Ok(None);
                    }
                    if !super::cli_runner::env::supports_vendor_provider(&lane_owned) {
                        return Ok(None);
                    }
                    let mut p = super::cli_runner::env::prepare_vendor_provider_for_candidate(
                        &root,
                        &home,
                        &lane_owned,
                        &record_owned,
                        &plan_owned.provider_id,
                        plan_owned.model.as_deref(),
                    )?
                    .map(|vendor_plan| Self::from_vendor_plan(&root, vendor_plan));
                    if let Some(provider) = p.as_mut() {
                        if let Some(model) = plan_owned.model.clone() {
                            provider.model = Some(model);
                        }
                        if let Some(effort) = plan_owned.effort.clone() {
                            provider.effort = Some(effort);
                        }
                    }
                    Ok(p)
                })
                .await
                .map_err(|error| error.to_string())??
            }
        };
        if let Some(provider) = loaded.as_mut() {
            provider.smart_route = Some(plan.smart_route.clone());
        }
        Ok(loaded)
    }

    pub(super) fn auto_route_payload(
        &self,
        route_phase: &str,
        override_routing: Option<Value>,
    ) -> Option<(Value, String)> {
        let (tier, preferred_tier, routing) = match override_routing {
            Some(routing) => (
                self.smart_route.as_ref().and_then(|m| m.tier.clone()),
                self.smart_route
                    .as_ref()
                    .and_then(|m| m.preferred_tier.clone()),
                routing,
            ),
            None => {
                let meta = self.smart_route.as_ref()?;
                (
                    meta.tier.clone(),
                    meta.preferred_tier.clone(),
                    meta.routing.clone(),
                )
            }
        };
        let protocol = match self.protocol {
            "claude" => "anthropic",
            "codex" => "openai_responses",
            other => other,
        };
        let payload = json!({
            "version": 1,
            "mode": "auto",
            "routePhase": route_phase,
            "protocol": protocol,
            "providerId": self.id,
            "providerName": self.name,
            "model": self.model,
            "effort": self.effort,
            "tier": tier,
            "preferredTier": preferred_tier,
            "routing": routing,
        });
        let content = format_auto_route_fallback(&payload);
        Some((payload, content))
    }

    pub(super) fn max_failover_attempts(record: &V) -> u32 {
        let configured = record
            .get("providerSelection")
            .filter(|raw| js::truthy(raw))
            .map(js::to_serde)
            .and_then(|sel| {
                if sel["mode"] == "auto" {
                    sel["maxAttempts"]
                        .as_u64()
                        .or_else(|| sel["candidates"].as_array().map(|arr| arr.len() as u64))
                } else {
                    None
                }
            })
            .unwrap_or(4);
        configured.clamp(1, 8) as u32
    }

    pub async fn load_vendor(root: &Path, home: &Path, record: &V) -> Result<Option<Self>, String> {
        Self::load_vendor_with_attempted(root, home, record, &[]).await
    }

    pub async fn load_vendor_with_attempted(
        root: &Path,
        home: &Path,
        record: &V,
        attempted: &[String],
    ) -> Result<Option<Self>, String> {
        let cli = super::store::cli(record);
        let lane = multicc_core::cli_capability::name_of(&cli);
        let root_owned = root.to_owned();
        let home_owned = home.to_owned();
        let record_owned = record.clone();
        let attempted_owned = attempted.to_vec();
        tokio::task::spawn_blocking(move || {
            Self::load_vendor_sync(
                &root_owned,
                &home_owned,
                &record_owned,
                &lane,
                &attempted_owned,
            )
        })
        .await
        .map_err(|error| error.to_string())?
    }

    fn make_native_line(root: &Path, lane: &str, id: String, model: Option<String>) -> Self {
        let name = multicc_core::provider_registry::NativeProviderLine::parse(&id)
            .map(|line| line.name().to_owned())
            .unwrap_or_else(|| super::store::display_name(lane));
        let revision = provider_attempt_identity::provider_revision(&JsString::from_rust_str(
            &format!("{lane}:native:{id}:{}", model.as_deref().unwrap_or("")),
        ));
        Self {
            id,
            name,
            model,
            effort: None,
            claude_workflow: None,
            revision,
            provider: Value::Null,
            env: Value::Null,
            codex_credential: None,
            claude_official_token: None,
            #[cfg(test)]
            official_base_url: None,
            subagent: None,
            protocol: "vendor",
            data_root: root.to_path_buf(),
            vendor_env: Vec::new(),
            vendor_redactions: Vec::new(),
            smart_route: None,
        }
    }

    fn from_vendor_plan(root: &Path, plan: super::cli_runner::env::VendorProviderPlan) -> Self {
        Self {
            id: plan.id,
            name: plan.name,
            model: plan.model,
            effort: None,
            claude_workflow: None,
            revision: plan.revision,
            provider: Value::Null,
            env: Value::Null,
            codex_credential: None,
            claude_official_token: None,
            #[cfg(test)]
            official_base_url: None,
            subagent: None,
            protocol: "vendor",
            data_root: root.to_path_buf(),
            vendor_env: plan.env,
            vendor_redactions: plan.redactions,
            smart_route: None,
        }
    }

    fn load_vendor_sync(
        root: &Path,
        home: &Path,
        record: &V,
        lane: &str,
        attempted: &[String],
    ) -> Result<Option<Self>, String> {
        let is_attempted = |id: &str| attempted.iter().any(|seen| seen == id);
        let record_model =
            super::optional_text(record, "model").filter(|model| !model.trim().is_empty());
        let logins = LocalLogins::read(root)?;
        if lane == "agy" && agy_unavailable(&logins, home, record) {
            return Err("本机 agy 登录已禁用，请选择其他账号".into());
        }
        let record_json = js::to_serde(record);
        let selection = record_json
            .get("providerSelection")
            .filter(|sel| sel.get("mode").and_then(Value::as_str) == Some("auto"));
        let fixed = super::optional_text(record, "provider")
            .filter(|id| !id.is_empty() && id != "_default_");
        if selection.is_none() {
            if let Some(id) = fixed {
                if logins.terminal_disabled(&id) {
                    return Err("同终端登录已禁用，请选择其他 Provider".into());
                }
                if is_attempted(&id) {
                    return Err("AUTO_PROVIDER_POOL_EXHAUSTED".into());
                }
                if multicc_core::provider_registry::NativeProviderLine::parse(&id)
                    .is_some_and(|line| line.cli() == lane)
                {
                    return Ok(Some(Self::make_native_line(root, lane, id, record_model)));
                }
                if !super::cli_runner::env::supports_vendor_provider(lane) {
                    return Ok(None);
                }
                return Ok(
                    super::cli_runner::env::prepare_vendor_provider_for_candidate(
                        root, home, lane, record, &id, None,
                    )?
                    .map(|plan| Self::from_vendor_plan(root, plan)),
                );
            }
            if !attempted.is_empty() {
                return Err("AUTO_PROVIDER_POOL_EXHAUSTED".into());
            }
            return Ok(None);
        }
        let selection = selection.expect("checked Some above");

        let mut lane_candidates: Vec<(f64, usize, String, Option<String>)> = selection
            .get("candidates")
            .and_then(Value::as_array)
            .map(|rows| {
                rows.iter()
                    .enumerate()
                    .filter(|(_, row)| row.get("enabled") != Some(&Value::Bool(false)))
                    .filter(|(_, row)| {
                        row.get("cli")
                            .and_then(Value::as_str)
                            .is_some_and(|c| multicc_core::cli_capability::name_of(c) == lane)
                    })
                    .filter_map(|(idx, row)| {
                        let id = row.get("providerId").and_then(Value::as_str)?.trim();
                        if id.is_empty() {
                            return None;
                        }
                        let priority = row
                            .get("priority")
                            .and_then(Value::as_f64)
                            .filter(|p| p.is_finite())
                            .unwrap_or(idx as f64);
                        let model = row
                            .get("model")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|m| !m.is_empty())
                            .map(ToOwned::to_owned);
                        Some((priority, idx, id.to_owned(), model))
                    })
                    .collect()
            })
            .unwrap_or_default();

        if lane_candidates.is_empty() {
            if !attempted.is_empty() {
                return Err("AUTO_PROVIDER_POOL_EXHAUSTED".into());
            }
            return Ok(None);
        }
        lane_candidates.retain(|(_, _, id, _)| !logins.terminal_disabled(id));
        if lane_candidates.is_empty() {
            return Err("AUTO_PROVIDER_POOL_EXHAUSTED".into());
        }
        lane_candidates.sort_by(|a, b| {
            a.0.partial_cmp(&b.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.1.cmp(&b.1))
        });

        let now = auth_runtime::now_ms();
        let limit_entries = load_limit_entries(root);
        let mut healthy = Vec::new();
        let mut cooling = Vec::new();
        for (_, _, id, model) in lane_candidates {
            if is_attempted(&id) {
                continue;
            }
            let effective_model = model.clone().or_else(|| record_model.clone());
            if is_candidate_exhausted(&limit_entries, lane, &id, effective_model.as_deref(), now) {
                continue;
            }
            let health = multicc_core::route_health::evaluate_route(
                Some(root),
                lane,
                &id,
                effective_model.as_deref(),
                now,
            );
            if health.state == "cooling_down" {
                // Hard-blocked routes are not a fallback: only short cooldowns may
                // be retried after every healthy line is gone.
                if health.hard_blocked {
                    continue;
                }
                cooling.push((id, model));
            } else {
                healthy.push((id, model));
            }
        }

        let ordered = healthy.into_iter().chain(cooling);
        let mut last_err: Option<String> = None;
        for (cand_id, cand_model) in ordered {
            if multicc_core::provider_registry::NativeProviderLine::parse(&cand_id)
                .is_some_and(|line| line.cli() == lane)
            {
                return Ok(Some(Self::make_native_line(
                    root,
                    lane,
                    cand_id,
                    cand_model.or(record_model),
                )));
            }
            if multicc_core::provider_catalog::is_official_provider_id(lane, Some(&json!(cand_id)))
            {
                return Ok(None);
            }
            if !super::cli_runner::env::supports_vendor_provider(lane) {
                continue;
            }
            match super::cli_runner::env::prepare_vendor_provider_for_candidate(
                root,
                home,
                lane,
                record,
                &cand_id,
                cand_model.as_deref(),
            ) {
                Ok(Some(plan)) => return Ok(Some(Self::from_vendor_plan(root, plan))),
                Ok(None) => return Ok(None),
                Err(err) => {
                    last_err = Some(err);
                }
            }
        }

        if !attempted.is_empty() {
            Err("AUTO_PROVIDER_POOL_EXHAUSTED".into())
        } else if let Some(err) = last_err {
            Err(err)
        } else {
            Ok(None)
        }
    }

    #[cfg(test)]
    fn native_line_target(record: &V, cli: &str) -> Option<(String, Option<String>)> {
        let lane = multicc_core::cli_capability::name_of(cli);
        let record_model =
            super::optional_text(record, "model").filter(|model| !model.trim().is_empty());
        let fixed = super::optional_text(record, "provider")
            .filter(|id| !id.is_empty() && id != "_default_");
        if let Some(id) = fixed {
            // A pinned native line uses the session's own model.
            return multicc_core::provider_registry::NativeProviderLine::parse(&id)
                .is_some_and(|line| line.cli() == lane)
                .then_some((id, record_model));
        }
        let record = js::to_serde(record);
        let selection = record.get("providerSelection")?;
        if selection.get("mode").and_then(Value::as_str) != Some("auto") {
            return None;
        }
        // The first enabled candidate of this lane decides the route. A BYOK
        // candidate stays with the vendor plan; only a native line needs its
        // model carried over here.
        let row = selection
            .get("candidates")?
            .as_array()?
            .iter()
            .filter(|row| row.get("enabled") != Some(&Value::Bool(false)))
            .find(|row| {
                row.get("cli")
                    .and_then(Value::as_str)
                    .is_some_and(|row_cli| multicc_core::cli_capability::name_of(row_cli) == lane)
            })?;
        let id = row.get("providerId").and_then(Value::as_str)?;
        let line = multicc_core::provider_registry::NativeProviderLine::parse(id)?;
        if line.cli() != lane {
            return None;
        }
        // In auto mode the pool's model wins (the retired implementation used
        // `candidate.model || provider.model`); the session model is only the
        // fallback for a candidate without one.
        let model = row
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|model| !model.is_empty())
            .map(str::to_owned)
            .or(record_model);
        Some((id.to_owned(), model))
    }

    async fn load_fixed_for_app(
        app: &Arc<crate::app::App>,
        record: &V,
    ) -> Result<Option<Self>, String> {
        match Self::load_fixed(&app.data_root, &app.home_dir, record).await {
            Ok(loaded) => Ok(loaded),
            Err(err)
                if matches!(
                    err.as_str(),
                    "access_token_expired" | "access_token_missing" | "credential_unreadable"
                ) =>
            {
                let Some(id) =
                    super::optional_text(record, "provider").filter(|id| id != "_default_")
                else {
                    return Err(err);
                };
                let root = app.data_root.clone();
                let home = app.home_dir.clone();
                let acct_id = tokio::task::spawn_blocking(move || {
                    let stored = stored_catalog(&root).ok().flatten().unwrap_or_default();
                    let row = lookup_claude_provider(&root, &home, &stored, &id).ok()??;
                    claude_official_account_id(&row, &id)
                })
                .await
                .ok()
                .flatten();
                if let Some(acct_id) = acct_id {
                    let _ = crate::app::account_routes::refresh_account(
                        app,
                        multicc_core::official_accounts::Vendor::Claude,
                        &acct_id,
                        true,
                    )
                    .await;
                    return Self::load_fixed(&app.data_root, &app.home_dir, record).await;
                }
                Err(err)
            }
            Err(err) => Err(err),
        }
    }

    pub async fn load_fixed(root: &Path, home: &Path, record: &V) -> Result<Option<Self>, String> {
        let id = super::optional_text(record, "provider").filter(|id| id != "_default_");
        if id.as_deref().is_none_or(|id| id == "claude-official")
            && local_logins(root).await?.claude_disabled
        {
            return Err("同 Claude 终端登录已禁用，请选择其他 Provider".into());
        }
        let Some(id) = id else {
            return Ok(None);
        };
        let root = root.to_owned();
        let home = home.to_owned();
        let model = super::optional_text(record, "model");
        tokio::task::spawn_blocking(move || {
            let stored = stored_catalog(&root)?;
            let list = stored.as_deref().unwrap_or_default();
            let Some(provider) = lookup_claude_provider(&root, &home, list, &id)? else {
                return Err("provider_not_found".into());
            };
            Self::configured_claude(provider, id, model, &home, &root)
        })
        .await
        .map_err(|error| error.to_string())?
    }

    fn configured_claude(
        provider: Value,
        id: String,
        model: Option<String>,
        home: &Path,
        data_root: &Path,
    ) -> Result<Option<Self>, String> {
        if is_official_claude_record(&provider) {
            let Some(account_id) = claude_official_account_id(&provider, &id) else {
                return Ok(None);
            };
            let token = read_claude_official_token_sync(home, &account_id)?;
            let name = provider["name"].as_str().unwrap_or(&id).to_owned();
            let revision =
                provider_attempt_identity::provider_revision(&JsString::from_rust_str(&format!(
                    "claude:anthropic:{id}:official:{account_id}:{}",
                    model.as_deref().unwrap_or("")
                )));
            return Ok(Some(Self {
                id,
                name,
                model,
                effort: None,
                claude_workflow: None,
                revision,
                provider,
                env: json!({}),
                codex_credential: None,
                claude_official_token: Some(token),
                #[cfg(test)]
                official_base_url: None,
                subagent: None,
                protocol: "claude",
                data_root: data_root.to_path_buf(),
                vendor_env: Vec::new(),
                vendor_redactions: Vec::new(),
                smart_route: None,
            }));
        }
        Self::configured(provider, id, model, data_root).map(Some)
    }

    fn configured(
        mut provider: Value,
        id: String,
        model: Option<String>,
        data_root: &Path,
    ) -> Result<Self, String> {
        let config = &provider["settingsConfig"];
        let config = match config.as_str() {
            Some(raw) => {
                serde_json::from_str::<Value>(raw).map_err(|_| "provider_invalid_settings")?
            }
            None => config.clone(),
        };
        if provider["apiFormat"]
            .as_str()
            .or_else(|| config["apiFormat"].as_str())
            .is_some_and(|format| format != "anthropic")
        {
            return Err("provider_protocol_unavailable".into());
        }
        let mut env = config["env"].clone();
        if !env.is_object() {
            return Err("provider_invalid_settings".into());
        }
        let base = env["ANTHROPIC_BASE_URL"]
            .as_str()
            .filter(|v| !v.trim().is_empty())
            .ok_or("provider_requires_account_route")?
            .to_owned();
        let parsed = Url::parse(&base).map_err(|_| "provider_invalid_address")?;
        if !matches!(parsed.scheme(), "http" | "https")
            || !parsed.username().is_empty()
            || parsed.password().is_some()
        {
            return Err("provider_invalid_address".into());
        }
        if keys(&env).next().is_none() {
            return Err("provider_credential_unavailable".into());
        }
        let mut models: Vec<_> = MODEL_KEYS
            .iter()
            .filter_map(|key| env[*key].as_str())
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned)
            .collect();
        let default_model = models.first().cloned();
        // 同时把 settingsConfig.modelCatalog 与 relayModelCatalog 中的合法模型纳入校验，
        // 避免远程共享/中转线路显式指定 claude-opus-5-5 等目录内模型时被误退回默认模型。
        if let Some(catalog_models) = config["modelCatalog"]["models"].as_array() {
            for item in catalog_models {
                if let Some(v) = item
                    .as_str()
                    .or_else(|| item["model"].as_str())
                    .or_else(|| item["id"].as_str())
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                {
                    let owned = v.to_owned();
                    if !models.contains(&owned) {
                        models.push(owned);
                    }
                }
            }
        }
        if let Some(relay_models) = provider["relayModelCatalog"]["models"].as_array() {
            for item in relay_models {
                if let Some(v) = item
                    .as_str()
                    .or_else(|| item["model"].as_str())
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                {
                    let owned = v.to_owned();
                    if !models.contains(&owned) {
                        models.push(owned);
                    }
                }
            }
        }
        if env["ANTHROPIC_MODEL"].as_str().is_none_or(str::is_empty) {
            if let Some(default_model) = default_model.as_ref() {
                env["ANTHROPIC_MODEL"] = json!(default_model);
            }
        }
        let model = model
            .filter(|value| {
                models.contains(value)
                    || matches!(
                        value.to_ascii_lowercase().as_str(),
                        "sonnet" | "opus" | "haiku" | "fable" | "default"
                    )
            })
            .or(default_model);
        let name = provider["name"].as_str().unwrap_or(&id).to_owned();
        let revision =
            provider_attempt_identity::provider_revision(&JsString::from_rust_str(&format!(
                "claude:anthropic:{id}:{base}:{}",
                model.as_deref().unwrap_or("")
            )));
        provider["settingsConfig"] = config;
        provider["settingsConfig"]["env"] = env.clone();
        Ok(Self {
            id,
            name,
            model,
            effort: None,
            claude_workflow: None,
            revision,
            provider,
            env,
            codex_credential: None,
            claude_official_token: None,
            #[cfg(test)]
            official_base_url: None,
            subagent: None,
            protocol: "claude",
            data_root: data_root.to_path_buf(),
            vendor_env: Vec::new(),
            vendor_redactions: Vec::new(),
            smart_route: None,
        })
    }

    async fn load_codex_for_app(
        app: &Arc<crate::app::App>,
        record: &V,
        attempted: &[String],
    ) -> Result<Option<Self>, String> {
        match Self::load_codex_with_attempted(&app.data_root, &app.home_dir, record, attempted)
            .await
        {
            Ok(loaded) => Ok(loaded),
            Err(err) if err == "access_token_expired" => {
                let root = app.data_root.clone();
                let home = app.home_dir.clone();
                let fixed_id =
                    super::optional_text(record, "provider").filter(|id| id != "_default_");
                let record_json = js::to_serde(record);
                let attempted_owned = attempted.to_vec();
                let acct_id = tokio::task::spawn_blocking(move || {
                    let stored = stored_catalog(&root).ok().flatten().unwrap_or_default();
                    let target_id = fixed_id
                        .filter(|id| !attempted_owned.iter().any(|seen| seen == id))
                        .or_else(|| {
                            record_json["providerSelection"]["candidates"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter(|row| {
                                    row["enabled"] != false
                                        && row["cli"]
                                            .as_str()
                                            .is_some_and(|c| matches!(c, "codex" | "codex-exp"))
                                })
                                .filter_map(|row| row["providerId"].as_str().map(str::trim))
                                .find(|id| {
                                    !id.is_empty()
                                        && *id != "codex-official"
                                        && !attempted_owned.iter().any(|seen| seen == id)
                                })
                                .map(str::to_owned)
                        })?;
                    let row = lookup_codex_provider(&root, &home, &stored, &target_id).ok()??;
                    codex_official_account_id(&row, &target_id)
                })
                .await
                .ok()
                .flatten();
                if let Some(acct_id) = acct_id {
                    let _ = crate::app::account_routes::refresh_account(
                        app,
                        multicc_core::official_accounts::Vendor::Codex,
                        &acct_id,
                        true,
                    )
                    .await;
                    return Self::load_codex_with_attempted(
                        &app.data_root,
                        &app.home_dir,
                        record,
                        attempted,
                    )
                    .await;
                }
                Err(err)
            }
            Err(err) => Err(err),
        }
    }

    pub async fn load_codex(root: &Path, home: &Path, record: &V) -> Result<Option<Self>, String> {
        Self::load_codex_with_attempted(root, home, record, &[]).await
    }

    pub async fn load_codex_with_attempted(
        root: &Path,
        home: &Path,
        record: &V,
        attempted: &[String],
    ) -> Result<Option<Self>, String> {
        let logins = local_logins(root).await?;
        let fixed_id = super::optional_text(record, "provider")
            .filter(|id| id != "_default_" && !logins.terminal_disabled(id));
        let auto_candidates: Vec<(String, Option<String>)> = record
            .get("providerSelection")
            .filter(|raw| js::truthy(raw))
            .map(js::to_serde)
            .filter(|sel| sel["mode"] == "auto")
            .and_then(|sel| sel["candidates"].as_array().cloned())
            .unwrap_or_default()
            .into_iter()
            .filter(|row| {
                row["enabled"] != false
                    && row["cli"]
                        .as_str()
                        .is_some_and(|cli| matches!(cli, "codex" | "codex-exp"))
            })
            .filter_map(|row| {
                let id = row["providerId"].as_str()?.trim();
                (!id.is_empty() && !logins.terminal_disabled(id))
                    .then(|| (id.to_owned(), row["model"].as_str().map(ToOwned::to_owned)))
            })
            .collect();
        if fixed_id.is_none() && auto_candidates.is_empty() {
            if logins.codex_disabled {
                return Err("同 Codex 终端登录已禁用，请选择其他 Provider".into());
            }
            if !attempted.is_empty() {
                return Err("AUTO_PROVIDER_POOL_EXHAUSTED".into());
            }
            return Ok(None);
        }
        let root_for_sub = root.to_owned();
        let home_for_sub = home.to_owned();
        let root = root.to_owned();
        let home = home.to_owned();
        let model = super::optional_text(record, "model");
        let attempted_owned = attempted.to_vec();
        let mut loaded = tokio::task::spawn_blocking(move || {
            let is_attempted = |id: &str| attempted_owned.iter().any(|seen| seen == id);
            let stored = stored_catalog(&root)?;
            let list = stored.as_deref().unwrap_or_default();
            if let Some(id) = fixed_id.as_deref() {
                if !is_attempted(id) {
                    if let Some(provider) = lookup_codex_provider(&root, &home, list, id)? {
                        return Self::configured_codex(
                            provider,
                            id.to_owned(),
                            model,
                            &home,
                            &root,
                        )
                        .map(Some);
                    }
                    if id == "codex-official" {
                        return Ok(None);
                    }
                } else if auto_candidates.is_empty() && stored.is_some() {
                    return Err("AUTO_PROVIDER_POOL_EXHAUSTED".into());
                }
            }
            for (cand_id, cand_model) in &auto_candidates {
                if is_attempted(cand_id) {
                    continue;
                }
                if cand_id == "codex-official" {
                    return Ok(None);
                }
                if let Some(provider) = lookup_codex_provider(&root, &home, list, cand_id)? {
                    return Self::configured_codex(
                        provider,
                        cand_id.clone(),
                        cand_model.clone().or(model),
                        &home,
                        &root,
                    )
                    .map(Some);
                }
            }
            if stored.is_some() && !attempted_owned.is_empty() {
                Err("AUTO_PROVIDER_POOL_EXHAUSTED".into())
            } else {
                Err("provider_not_found".into())
            }
        })
        .await
        .map_err(|error| error.to_string())??;
        if let Some(provider) = loaded.as_mut() {
            provider.subagent =
                Self::load_codex_subagent(&root_for_sub, &home_for_sub, record).await;
        }
        Ok(loaded)
    }

    fn configured_codex(
        mut provider: Value,
        id: String,
        model: Option<String>,
        home: &Path,
        data_root: &Path,
    ) -> Result<Self, String> {
        if let Some(raw) = provider["settingsConfig"].as_str() {
            provider["settingsConfig"] =
                serde_json::from_str(raw).map_err(|_| "provider_invalid_settings")?;
        }
        let config = &provider["settingsConfig"];
        let model = model.or_else(|| {
            multicc_core::codex_provider_home::configured_model(config["config"].as_str()?)
        });
        let route = plan::Route {
            protocol: "codex".into(),
            provider_id: id.clone(),
            main_provider_id: id.clone(),
            session_id: String::new(),
            role: "main".into(),
            agent_role: String::new(),
            route_name: "main".into(),
            model: model.clone().unwrap_or_default(),
            api_path: "/responses".into(),
            query: String::new(),
            is_stream: true,
        };
        let mut input = json!({"provider":provider,"route":route,"method":"POST",
            "body":json!({"model":model,"stream":true}).to_string()});
        let mut planned = plan::prepare(input.clone())?;
        let codex_credential = if let Some(request) = planned.get("credentialRequest") {
            let account = request["accountId"].as_str().unwrap_or("");
            let file = multicc_core::account_subscription::codex_auth_file(home, account);
            let current = provider_store::read(&file)?.unwrap_or(Value::Null);
            let credential = multicc_core::provider_credentials::codex_credential(
                &current,
                auth_runtime::now_ms(),
            );
            if credential["ok"] != true {
                return Err(credential["reason"]
                    .as_str()
                    .unwrap_or("provider_credential_unavailable")
                    .into());
            }
            input["codexCredential"] = credential.clone();
            planned = plan::prepare(input)?;
            Some(credential)
        } else {
            None
        };
        let base = planned["plan"]["url"]
            .as_str()
            .ok_or("provider_invalid_address")?;
        let revision =
            provider_attempt_identity::provider_revision(&JsString::from_rust_str(&format!(
                "codex:openai_responses:{id}:{base}:{}",
                model.as_deref().unwrap_or("")
            )));
        let name = provider["name"].as_str().unwrap_or(&id).to_owned();
        Ok(Self {
            id,
            name,
            model,
            effort: None,
            claude_workflow: None,
            revision,
            provider,
            env: Value::Null,
            codex_credential,
            claude_official_token: None,
            #[cfg(test)]
            official_base_url: None,
            subagent: None,
            protocol: "codex",
            data_root: data_root.to_path_buf(),
            vendor_env: Vec::new(),
            vendor_redactions: Vec::new(),
            smart_route: None,
        })
    }

    async fn load_claude_subagent(
        root: &Path,
        home: &Path,
        record: &V,
    ) -> Option<Box<SubagentTarget>> {
        let (sub_id, sub_model) = subagent_spec(record)?;
        let root = root.to_owned();
        let home = home.to_owned();
        tokio::task::spawn_blocking(move || {
            let stored = stored_catalog(&root).ok()?;
            let row = lookup_claude_provider(
                &root,
                &home,
                stored.as_deref().unwrap_or_default(),
                &sub_id,
            )
            .ok()??;
            let configured =
                Self::configured_claude(row, sub_id, Some(sub_model.clone()), &home, &root)
                    .ok()??;
            let resolved_model = resolve_claude_subagent_model(&configured.env, &sub_model);
            Some(Box::new(SubagentTarget {
                id: configured.id,
                name: configured.name,
                model: resolved_model,
                provider: configured.provider,
                env: configured.env,
                codex_credential: None,
                claude_official_token: configured.claude_official_token,
            }))
        })
        .await
        .ok()
        .flatten()
    }

    async fn load_codex_subagent(
        root: &Path,
        home: &Path,
        record: &V,
    ) -> Option<Box<SubagentTarget>> {
        let (sub_id, sub_model) = subagent_spec(record)?;
        let root = root.to_owned();
        let home = home.to_owned();
        tokio::task::spawn_blocking(move || {
            let stored = stored_catalog(&root).ok()?;
            let row =
                lookup_codex_provider(&root, &home, stored.as_deref().unwrap_or_default(), &sub_id)
                    .ok()??;
            let configured =
                Self::configured_codex(row, sub_id, Some(sub_model.clone()), &home, &root).ok()?;
            let resolved_model = configured.model.unwrap_or(sub_model);
            Some(Box::new(SubagentTarget {
                id: configured.id,
                name: configured.name,
                model: resolved_model,
                provider: configured.provider,
                env: Value::Null,
                codex_credential: configured.codex_credential,
                claude_official_token: None,
            }))
        })
        .await
        .ok()
        .flatten()
    }

    pub async fn open(self, launch: &mut LaunchInput, session: &str) -> io::Result<Proxy> {
        // Authentication and upstream selection are fixed by the persisted
        // provider for the turn. The child never receives its credentials.
        launch.env.retain(|key, _| !key.starts_with("ANTHROPIC_"));
        for key in MODEL_KEYS {
            if let Some(value) = self.env[key].as_str() {
                launch.env.insert(key.into(), json!(value));
            }
        }
        if let Some(sub) = self.subagent.as_ref() {
            launch.env.insert(
                "CLAUDE_CODE_SUBAGENT_MODEL".into(),
                json!(format!("cpr:{}:{}", sub.id, sub.model)),
            );
        } else {
            launch.env.remove("CLAUDE_CODE_SUBAGENT_MODEL");
        }
        for key in [
            "CLAUDE_CODE_OAUTH_TOKEN",
            "CLAUDE_CODE_USE_BEDROCK",
            "CLAUDE_CODE_USE_VERTEX",
            "CLAUDE_CODE_USE_FOUNDRY",
            "ANTHROPIC_BEDROCK_BASE_URL",
            "ANTHROPIC_VERTEX_BASE_URL",
            "ANTHROPIC_FOUNDRY_BASE_URL",
        ] {
            launch.env.insert(key.into(), json!(""));
        }
        for key in ["NO_PROXY", "no_proxy"] {
            let previous = launch.env.get(key).and_then(Value::as_str).unwrap_or("");
            launch
                .env
                .insert(key.into(), json!(format!("127.0.0.1,{previous}")));
        }
        self.apply_claude_model(launch);
        let data_root = self.data_root.clone();
        let (proxy, endpoint, token) = self.start_proxy(session).await?;
        launch.env.insert(
            "ANTHROPIC_BASE_URL".into(),
            json!(format!("{endpoint}/{token}")),
        );
        launch
            .env
            .insert("ANTHROPIC_AUTH_TOKEN".into(), json!(token));
        // Mirror routing env into a per-session `--settings` override file and
        // blank any absent routing keys so `~/.claude/settings.json` cannot
        // override the managed loopback proxy or leak another provider's models.
        super::launch::apply_claude_settings_override(&data_root, session, launch, false);
        Ok(proxy)
    }

    /// Apply selected model and effort for both local and CLI-relayed turns.
    pub(super) fn apply_claude_model(&self, launch: &mut LaunchInput) {
        launch.model = self.model.clone();
        if let Some(flag) = self.claude_workflow {
            launch.claude_workflow = flag;
        }
        if let Some(level) = &self.effort {
            launch.effort = Some(level.clone());
        }
    }

    pub async fn start_proxy(self, session: &str) -> io::Result<(Proxy, String, String)> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("http://{}", listener.local_addr()?);
        let token = random_id::prefixed_id("proxy-route").map_err(io::Error::other)?;
        let (stop, stopped) = watch::channel(false);
        let mut shutdown = stopped.clone();
        let fault_recorded = Arc::new(AtomicBool::new(false));
        let failover_resolver = Arc::new(tokio::sync::RwLock::new(None));
        let app = Router::new()
            .fallback(forward)
            .with_state(Arc::new(ProxyState {
                active_provider: tokio::sync::RwLock::new(self),
                token: token.clone(),
                stopped,
                session: session.into(),
                fault_recorded: Arc::clone(&fault_recorded),
                hot_switched: AtomicBool::new(false),
                failover_resolver: Arc::clone(&failover_resolver),
            }));
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = shutdown.changed().await;
                })
                .await;
        });
        Ok((
            Proxy {
                stop,
                server,
                fault_recorded,
                failover_resolver,
            },
            endpoint,
            token,
        ))
    }

    fn secrets(&self) -> Vec<JsString> {
        let mut out = Vec::new();
        collect_provider_secrets(
            &self.provider,
            &self.env,
            self.codex_credential.as_ref(),
            self.claude_official_token.as_deref(),
            &mut out,
        );
        if let Some(sub) = self.subagent.as_ref() {
            collect_provider_secrets(
                &sub.provider,
                &sub.env,
                sub.codex_credential.as_ref(),
                sub.claude_official_token.as_deref(),
                &mut out,
            );
        }
        out
    }
}

fn format_auto_route_fallback(payload: &Value) -> String {
    let provider_name = payload["providerName"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| payload["providerId"].as_str())
        .unwrap_or("Auto");
    let model = payload["model"].as_str().filter(|s| !s.is_empty());
    let effort = payload["effort"].as_str().filter(|s| !s.is_empty());
    let mut target = match model {
        Some(m) => format!("{provider_name}（{m}）"),
        None => provider_name.to_owned(),
    };
    if let Some(e) = effort {
        target.push_str(&format!(" · {e}"));
    }
    let routing = &payload["routing"];
    let source = routing["source"].as_str().unwrap_or("");
    if source == "smart_cached" {
        return format!("🧭 复用上次智能路由 · {target}");
    }
    if source == "smart_switch" || payload["routePhase"] == "switched" {
        let prev = routing["prevProviderName"]
            .as_str()
            .filter(|s| !s.is_empty());
        let mut line = match prev {
            Some(prev) => format!("🧭 自动切线：{prev} → {target}"),
            None => format!("🧭 自动切线 → {target}"),
        };
        if let Some(code) = routing["reasonCode"].as_str().filter(|s| !s.is_empty()) {
            line.push_str(&format!("（{code}）"));
        }
        return line;
    }
    let tier_label = routing["tierLabel"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| routing["tier"].as_str().filter(|s| !s.is_empty()));
    let eval_model = routing["evaluatorModel"].as_str().filter(|s| !s.is_empty());
    let eval_reason = routing["evalReason"].as_str().filter(|s| !s.is_empty());
    let mut head = String::from("🧭 智能路由");
    if let Some(m) = eval_model {
        head.push_str(&format!("（{m}）"));
    }
    if let Some(t) = tier_label {
        head.push_str(&format!("判定为{t}"));
    }
    let mut line = format!("{head} · 选用 {target}");
    if let Some(reason) = eval_reason {
        line.push_str(&format!(" · {reason}"));
    }
    line
}

fn collect_provider_secrets(
    provider: &Value,
    env: &Value,
    codex_credential: Option<&Value>,
    claude_official_token: Option<&str>,
    out: &mut Vec<JsString>,
) {
    let config = &provider["settingsConfig"];
    let credential = codex_credential.unwrap_or(&Value::Null);
    out.extend(keys(env));
    out.extend(
        [
            &config["proxyTarget"]["apiKey"],
            &config["auth"]["OPENAI_API_KEY"],
            &config["auth"]["tokens"]["access_token"],
            &credential["accessToken"],
            &credential["accountId"],
        ]
        .into_iter()
        .filter_map(Value::as_str)
        .chain(claude_official_token)
        .filter(|secret| !secret.is_empty())
        .map(JsString::from_rust_str),
    );
}

fn subagent_spec(record: &V) -> Option<(String, String)> {
    let sub = record.get("subagent").filter(|v| js::truthy(v))?;
    let obj = js::to_serde(sub);
    let provider_id = obj["providerId"].as_str()?.trim();
    let model = obj["model"].as_str()?.trim();
    if provider_id.is_empty() || model.is_empty() {
        return None;
    }
    Some((provider_id.to_owned(), model.to_owned()))
}

fn resolve_claude_subagent_model(env: &Value, model: &str) -> String {
    let key = match model.trim().to_ascii_lowercase().as_str() {
        "opus" => Some("ANTHROPIC_DEFAULT_OPUS_MODEL"),
        "sonnet" => Some("ANTHROPIC_DEFAULT_SONNET_MODEL"),
        "haiku" => Some("ANTHROPIC_DEFAULT_HAIKU_MODEL"),
        "fable" => Some("ANTHROPIC_DEFAULT_FABLE_MODEL"),
        "default" => Some("ANTHROPIC_MODEL"),
        _ => None,
    };
    key.and_then(|k| env[k].as_str().filter(|s| !s.trim().is_empty()))
        .or_else(|| {
            key.and_then(|_| {
                env["ANTHROPIC_MODEL"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
            })
        })
        .unwrap_or(model)
        .to_owned()
}

fn raw_auto_selection(record: &V) -> Option<Value> {
    let raw = js::to_serde(record.get("providerSelection")?);
    (raw.get("mode").and_then(Value::as_str) == Some("auto")
        && raw.get("candidates").and_then(Value::as_array).is_some())
    .then_some(raw)
}

fn raw_smart_selection(record: &V) -> Option<Value> {
    let raw = raw_auto_selection(record)?;
    if multicc_core::run_config_presets::is_official_global_smart_selection(&raw) {
        return Some(raw);
    }
    let routing = raw.get("routing")?;
    (routing["provider"].as_str() == Some("smart")
        || routing["tiering"].as_str() == Some("intelligence"))
    .then_some(raw)
}

fn effective_provider_selection(root: &Path, home: &Path, record: &V) -> Option<Value> {
    let raw = record
        .get("providerSelection")
        .filter(|raw| js::truthy(raw))?;
    let raw = js::to_serde(raw);
    Some(crate::app::run_config_presets::enrich_official_global_smart_selection(root, home, &raw))
}

fn effective_smart_selection(root: &Path, home: &Path, record: &V) -> Option<Value> {
    let raw = effective_provider_selection(root, home, record)?;
    if raw.get("mode").and_then(Value::as_str) != Some("auto")
        || raw.get("candidates").and_then(Value::as_array).is_none()
    {
        return None;
    }
    let routing = raw.get("routing")?;
    (routing["provider"].as_str() == Some("smart")
        || routing["tiering"].as_str() == Some("intelligence"))
    .then_some(raw)
}

pub(super) fn remembered_route(
    root: &Path,
    home: &Path,
    record: &V,
    route: &super::route::Route,
) -> Option<V> {
    let effective = effective_provider_selection(root, home, record)?;
    if effective.get("mode").and_then(Value::as_str) != Some("auto")
        || effective
            .get("candidates")
            .and_then(Value::as_array)
            .is_none()
    {
        return None;
    }
    let selection_key = multicc_core::auto_provider_selection_key::key_of(&effective);
    let now = auth_runtime::now_ms() as f64;
    let prev = record.get("autoProviderLastRoute");
    let same_provider = prev
        .and_then(|p| p.get("providerId"))
        .is_some_and(|p| p == &super::property(&route.scope, "providerId"));
    // 手动升/降档是一次显式重判：即便落回同一条线路、只换了模型，也从此刻
    // 重新起算缓存保护窗口，而不是继承上一次的 decidedAt。
    let nudged = record
        .get("smartTierNudge")
        .map(js::to_serde)
        .is_some_and(|value| matches!(value.as_str(), Some("up" | "down")));
    let decided_at = if same_provider && !nudged {
        prev.and_then(|p| p.get("decidedAt"))
            .and_then(|v| match v {
                V::Number(n) if n.is_finite() && *n > 0.0 => Some(*n),
                _ => None,
            })
            .unwrap_or(now)
    } else {
        now
    };
    // 缓存复用轮不带新档位（它根本没重判）：此时沿用上次的锚点，否则一次
    // 缓存命中就会把档位抹成空，下一条「继续」又退回按字面判。
    let tier = match route.smart_tier.as_deref() {
        Some(tier) => V::from(tier),
        None => prev
            .and_then(|p| p.get("tier"))
            .filter(|t| matches!(t, V::String(_)))
            .cloned()
            .unwrap_or(V::Null),
    };
    Some(V::object(vec![
        ("cli", super::property(&route.scope, "cli")),
        ("providerId", super::property(&route.scope, "providerId")),
        ("providerName", route.provider_name.clone()),
        ("model", route.model.clone()),
        ("tier", tier),
        ("lastTurn", last_turn(route, None)),
        ("selectionKey", V::from(selection_key)),
        ("decidedAt", V::Number(decided_at)),
        ("lastActiveAt", V::Number(now)),
    ]))
}

/// 失败轮次不锁定故障线路（清空 `providerId` / 缓存锁时间戳），但保留本轮智能判定出的
/// `tier` 锚点（若本轮未重判则保留既有锚点），避免用户紧接着发「继续」时错误退回到更早
/// 轮次的简单档位。
///
/// The failed line itself is kept under `lastTurn`, with the error, so the next
/// turn's judgement knows what ran and why it failed.
pub(super) fn remembered_route_on_failure(
    root: &Path,
    home: &Path,
    record: &V,
    route: &super::route::Route,
    api_error: &V,
) -> Option<V> {
    let effective = effective_smart_selection(root, home, record)?;
    let prev = record.get("autoProviderLastRoute");
    let tier = match route.smart_tier.as_deref() {
        Some(tier) if !tier.trim().is_empty() => Some(tier.trim().to_owned()),
        _ => prev.and_then(|p| p.get("tier")).and_then(|t| match t {
            V::String(s) => {
                let text = s.to_string_lossy();
                let trimmed = text.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_owned())
            }
            _ => None,
        }),
    };
    let selection_key = multicc_core::auto_provider_selection_key::key_of(&effective);
    Some(V::object(vec![
        ("cli", V::Null),
        ("providerId", V::Null),
        ("providerName", V::Null),
        ("model", V::Null),
        ("tier", tier.map_or(V::Null, V::from)),
        ("lastTurn", last_turn(route, Some(api_error))),
        ("selectionKey", V::from(selection_key)),
        ("decidedAt", V::Null),
        ("lastActiveAt", V::Null),
    ]))
}

pub(super) fn last_route(record: &V) -> Option<Value> {
    let last = record.get("autoProviderLastRoute")?;
    if !matches!(last, V::Object(_)) {
        return None;
    }
    Some(json!({
        "cli":super::optional_text(last, "cli"),
        "providerId":super::optional_text(last, "providerId"),
        "providerName":super::optional_text(last, "providerName"),
        "model":super::optional_text(last, "model")
    }))
}

fn load_limit_entries(root: &Path) -> V {
    let limits_file = root.join("provider-limit-cache.db");
    if limits_file.try_exists().unwrap_or(false) {
        provider_limit_store::Store::open_existing(&limits_file)
            .ok()
            .and_then(|store| store.snapshot().ok())
            .unwrap_or(V::Null)
    } else {
        V::Null
    }
}

fn is_candidate_exhausted(
    entries: &V,
    lane: &str,
    provider_id: &str,
    model: Option<&str>,
    now: f64,
) -> bool {
    let key = format!("{lane}:{provider_id}");
    let entry = entries.get("entries").and_then(|map| map.get(&key));
    let Some(entry) = entry else {
        return false;
    };
    let facts = json!({"entry": js::to_serde(entry), "model": model, "now": now});
    auto_provider_policy::limit_state(&facts.to_string())
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .is_some_and(|state| state["state"] == "exhausted")
}

fn cli_switch_enabled(selection: &Value) -> bool {
    selection
        .get("cliSwitch")
        .is_some_and(multicc_core::js::serde::truthy)
}

#[derive(Clone, Debug)]
struct PoolCandidate {
    priority: f64,
    index: usize,
    lane: String,
    provider_id: String,
    model: Option<String>,
}

async fn local_logins(root: &Path) -> Result<LocalLogins, String> {
    let root = root.to_owned();
    super::shell::blocking(move || LocalLogins::read(&root).map_err(str::to_owned)).await
}

fn filter_terminal_candidates(selection: &mut Value, logins: &LocalLogins) -> Result<(), String> {
    let rows = selection["candidates"]
        .as_array_mut()
        .ok_or("INVALID_AUTO_PROVIDER_CONFIG")?;
    for row in rows.iter_mut() {
        if logins.terminal_disabled(row["providerId"].as_str().unwrap_or_default()) {
            row["enabled"] = json!(false);
        }
    }
    if !rows.iter().any(|row| row["enabled"] != false) {
        return Err("AUTO_PROVIDER_POOL_EXHAUSTED".into());
    }
    Ok(())
}

fn agy_unavailable(logins: &LocalLogins, home: &Path, record: &V) -> bool {
    let account = record
        .get("cliAccounts")
        .and_then(|accounts| super::optional_text(accounts, "agy"));
    logins.agy_unavailable(home, account.as_deref())
}

fn enabled_auto_candidates(
    root: &Path,
    home: &Path,
    record: &V,
    default_lane: &str,
) -> Option<(Value, Vec<PoolCandidate>)> {
    let raw = effective_provider_selection(root, home, record)?;
    if raw.get("mode").and_then(Value::as_str) != Some("auto") {
        return None;
    }
    let rows = raw.get("candidates")?.as_array()?;
    let logins = LocalLogins::read(root).ok()?;
    let mut out: Vec<PoolCandidate> = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| row.get("enabled") != Some(&Value::Bool(false)))
        .filter_map(|(index, row)| {
            let id = row.get("providerId").and_then(Value::as_str)?.trim();
            if id.is_empty() {
                return None;
            }
            let lane_raw = row
                .get("cli")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(default_lane);
            let lane = multicc_core::cli_capability::name_of(lane_raw);
            if logins.terminal_disabled(id)
                || (lane == "agy" && agy_unavailable(&logins, home, record))
            {
                return None;
            }
            let priority = row
                .get("priority")
                .and_then(Value::as_f64)
                .filter(|p| p.is_finite())
                .unwrap_or(index as f64);
            let model = row
                .get("model")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|m| !m.is_empty())
                .map(ToOwned::to_owned);
            Some(PoolCandidate {
                priority,
                index,
                lane,
                provider_id: id.to_owned(),
                model,
            })
        })
        .collect();
    out.sort_by(|a, b| {
        a.priority
            .partial_cmp(&b.priority)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.index.cmp(&b.index))
    });
    Some((raw, out))
}

/// Pick the next cross-CLI candidate when the active CLI's candidates are
/// exhausted and `providerSelection.cliSwitch` is enabled.
pub(super) fn next_cross_cli_candidate(
    root: &Path,
    home: &Path,
    record: &V,
    attempted_providers: &[String],
    attempted_clis: &[String],
) -> Option<(String, String, Option<String>)> {
    let current_lane = multicc_core::cli_capability::name_of(&super::store::cli(record));
    let (selection, candidates) = enabled_auto_candidates(root, home, record, &current_lane)?;
    if !cli_switch_enabled(&selection) {
        return None;
    }
    let now = auth_runtime::now_ms();
    let entries = load_limit_entries(root);
    let mut healthy = Vec::new();
    let mut cooling = Vec::new();
    for cand in candidates {
        if cand.lane == current_lane
            || attempted_clis.iter().any(|c| c == &cand.lane)
            || attempted_providers.iter().any(|p| p == &cand.provider_id)
            || !multicc_core::cli_switch::SUPPORTED_CHAT_CLIS.contains(&cand.lane.as_str())
        {
            continue;
        }
        if is_candidate_exhausted(
            &entries,
            &cand.lane,
            &cand.provider_id,
            cand.model.as_deref(),
            now,
        ) {
            continue;
        }
        let health = multicc_core::route_health::evaluate_route(
            Some(root),
            &cand.lane,
            &cand.provider_id,
            cand.model.as_deref(),
            now,
        );
        if health.state == "cooling_down" {
            // Same rule as the same-lane fallback: a hard-blocked cross-CLI
            // target is never the last resort.
            if health.hard_blocked {
                continue;
            }
            cooling.push(cand);
        } else {
            healthy.push(cand);
        }
    }
    healthy
        .into_iter()
        .chain(cooling)
        .next()
        .map(|cand| (cand.lane, cand.provider_id, cand.model))
}

/// At turn start, if every enabled candidate on the session's current CLI is
/// exhausted or cooling down while `cliSwitch` is enabled and another CLI has
/// a healthy candidate, return that target CLI so `prepare_turn` can hand off
/// cleanly before launching a doomed attempt.
pub(super) fn should_preempt_cross_cli(root: &Path, home: &Path, record: &V) -> Option<String> {
    let current_lane = multicc_core::cli_capability::name_of(&super::store::cli(record));
    let (selection, candidates) = enabled_auto_candidates(root, home, record, &current_lane)?;
    if !cli_switch_enabled(&selection) {
        return None;
    }
    let now = auth_runtime::now_ms();
    let entries = load_limit_entries(root);
    let has_healthy_current = candidates
        .iter()
        .filter(|cand| cand.lane == current_lane)
        .any(|cand| {
            !is_candidate_exhausted(
                &entries,
                &cand.lane,
                &cand.provider_id,
                cand.model.as_deref(),
                now,
            ) && multicc_core::route_health::evaluate_route(
                Some(root),
                &cand.lane,
                &cand.provider_id,
                cand.model.as_deref(),
                now,
            )
            .state
                != "cooling_down"
        });
    if has_healthy_current {
        return None;
    }
    candidates
        .into_iter()
        .filter(|cand| {
            cand.lane != current_lane
                && multicc_core::cli_switch::SUPPORTED_CHAT_CLIS.contains(&cand.lane.as_str())
        })
        .find(|cand| {
            !is_candidate_exhausted(
                &entries,
                &cand.lane,
                &cand.provider_id,
                cand.model.as_deref(),
                now,
            ) && multicc_core::route_health::evaluate_route(
                Some(root),
                &cand.lane,
                &cand.provider_id,
                cand.model.as_deref(),
                now,
            )
            .state
                != "cooling_down"
        })
        .map(|cand| cand.lane)
}

fn stored_catalog(root: &Path) -> Result<Option<Vec<Value>>, String> {
    provider_store::read(&root.join("providers.json"))?
        .map(|value| {
            value
                .as_array()
                .or_else(|| value["providers"].as_array())
                .cloned()
                .ok_or_else(|| "PROVIDER_STORE_INVALID_SCHEMA".into())
        })
        .transpose()
}

fn catalog(root: &Path) -> Result<Vec<Value>, String> {
    stored_catalog(root)?.ok_or_else(|| "provider_not_found".into())
}

fn is_official_claude_record(provider: &Value) -> bool {
    provider["builtinOfficial"] == true || provider_catalog::is_official(provider).unwrap_or(false)
}

pub(super) const DEFAULT_STREAM_IDLE_TIMEOUT_MS: u64 = 90_000;
const MIN_STREAM_IDLE_TIMEOUT_MS: u64 = 10_000;
const MAX_STREAM_IDLE_TIMEOUT_MS: u64 = 600_000;

/// 线路记录里的 `settingsConfig.streamIdleTimeoutMs`（对象或 JSON 字符串两种形态都认）。
/// 缺失或非法值回默认 90 秒；给值则钳制到 10 秒–600 秒（外层还有 cli-runner 的帧死线兜底）。
pub(super) fn stream_idle_timeout_ms_of(record: &Value) -> u64 {
    let config = match record.get("settingsConfig") {
        Some(Value::String(raw)) => serde_json::from_str::<Value>(raw).unwrap_or(Value::Null),
        Some(v) => v.clone(),
        None => return DEFAULT_STREAM_IDLE_TIMEOUT_MS,
    };
    let raw = config.get("streamIdleTimeoutMs");
    let ms = raw
        .and_then(Value::as_u64)
        .or_else(|| raw.and_then(Value::as_f64).map(|f| f as u64));
    match ms {
        Some(v) if v > 0 => v.clamp(MIN_STREAM_IDLE_TIMEOUT_MS, MAX_STREAM_IDLE_TIMEOUT_MS),
        _ => DEFAULT_STREAM_IDLE_TIMEOUT_MS,
    }
}

fn official_account_id_from_record(kind: &str, provider: &Value, id: &str) -> Option<String> {
    let cfg = match provider.get("settingsConfig") {
        Some(Value::String(raw)) => serde_json::from_str::<Value>(raw).unwrap_or(Value::Null),
        Some(v) => v.clone(),
        None => Value::Null,
    };
    if let Some(acct) = cfg["officialAccount"]["id"]
        .as_str()
        .filter(|acct| multicc_core::official_accounts::valid_id(acct))
    {
        return Some(acct.to_owned());
    }
    let prefix = format!("{kind}-official-");
    id.strip_prefix(&prefix)
        .filter(|acct| multicc_core::official_accounts::valid_id(acct))
        .map(str::to_owned)
}

fn claude_official_account_id(provider: &Value, id: &str) -> Option<String> {
    official_account_id_from_record("claude", provider, id)
}

fn codex_official_account_id(provider: &Value, id: &str) -> Option<String> {
    official_account_id_from_record("codex", provider, id)
}

fn read_claude_official_token_sync(home: &Path, account_id: &str) -> Result<String, String> {
    let file = multicc_core::account_subscription::claude_account_file(home, account_id);
    let data = multicc_core::official_accounts::credential(&file, "readJson", None, false, None)
        .unwrap_or(Value::Null);
    let stored = multicc_core::provider_credentials::stored(&data);
    let usable = multicc_core::provider_credentials::run(&json!({
        "operation": "usable",
        "stored": stored,
        "now": auth_runtime::now_ms(),
        "margin": 0,
    }))
    .map_err(|_| "provider_credential_unavailable".to_owned())?;
    usable["token"]
        .as_str()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            usable["reason"]
                .as_str()
                .unwrap_or("provider_credential_unavailable")
                .to_owned()
        })
}

fn claude_official_base_url() -> Option<String> {
    std::env::var("CLAUDE_OFFICIAL_BASE_URL")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

pub(super) fn is_legacy_claude_official(root: &Path, id: &str) -> bool {
    if id == "claude-official" {
        return true;
    }
    stored_catalog(root).ok().flatten().is_some_and(|rows| {
        rows.iter()
            .find(|row| row["id"] == id && row["appType"] == "claude")
            .is_some_and(|row| provider_catalog::is_official(row).unwrap_or(false))
    })
}

fn lookup_claude_provider(
    root: &Path,
    home: &Path,
    stored: &[Value],
    id: &str,
) -> Result<Option<Value>, String> {
    if id == "claude-official"
        || provider_catalog::is_official_provider_id("claude", Some(&json!(id)))
    {
        return provider_catalog::lookup(root, home, "claude", id)
            .map_err(|()| "provider_lookup_failed".into());
    }
    let Some(row) = stored
        .iter()
        .find(|provider| provider["id"] == id && provider["appType"] == "claude")
    else {
        return Ok(None);
    };
    if provider_catalog::is_official(row).unwrap_or(false) {
        return provider_catalog::lookup(root, home, "claude", id)
            .map_err(|()| "provider_lookup_failed".into());
    }
    Ok(Some(row.clone()))
}

async fn refresh_expired_claude_candidates(
    app: &Arc<crate::app::App>,
    selection: &Value,
    attempted: &[String],
) {
    let Some(rows) = selection["candidates"].as_array() else {
        return;
    };
    let mut to_refresh = Vec::new();
    for row in rows {
        if row["enabled"] == false {
            continue;
        }
        let Some(id) = row["providerId"].as_str() else {
            continue;
        };
        if attempted.iter().any(|seen| seen == id) {
            continue;
        }
        if let Some(acct_id) = id
            .strip_prefix("claude-official-")
            .filter(|acct| multicc_core::official_accounts::valid_id(acct))
        {
            let home = app.home_dir.clone();
            let acct = acct_id.to_owned();
            let needs_refresh = tokio::task::spawn_blocking(move || {
                matches!(
                    read_claude_official_token_sync(&home, &acct)
                        .err()
                        .as_deref(),
                    Some("access_token_expired")
                )
            })
            .await
            .unwrap_or(false);
            if needs_refresh && !to_refresh.iter().any(|existing| existing == acct_id) {
                to_refresh.push(acct_id.to_owned());
            }
        }
    }
    for acct_id in to_refresh {
        let _ = crate::app::account_routes::refresh_account(
            app,
            multicc_core::official_accounts::Vendor::Claude,
            &acct_id,
            true,
        )
        .await;
    }
}

fn lookup_codex_provider(
    root: &Path,
    home: &Path,
    stored: &[Value],
    id: &str,
) -> Result<Option<Value>, String> {
    if id != "codex-official"
        && provider_catalog::is_official_provider_id("codex", Some(&json!(id)))
    {
        return provider_catalog::lookup(root, home, "codex", id)
            .map_err(|()| "provider_lookup_failed".into());
    }
    Ok(stored
        .iter()
        .find(|provider| provider["id"] == id && provider["appType"] == "codex")
        .cloned())
}

struct ProviderNameCache {
    path: std::path::PathBuf,
    stamp: Option<(std::time::SystemTime, u64)>,
    names: std::sync::Arc<std::collections::HashMap<String, String>>,
}

pub(crate) fn provider_names(
    root: &Path,
) -> std::sync::Arc<std::collections::HashMap<String, String>> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<Option<ProviderNameCache>>> =
        std::sync::OnceLock::new();
    let file = root.join("providers.json");
    let stamp = std::fs::metadata(&file)
        .ok()
        .and_then(|meta| Some((meta.modified().ok()?, meta.len())));
    let lock = CACHE.get_or_init(|| std::sync::Mutex::new(None));
    if let Ok(guard) = lock.lock() {
        if let Some(cached) = guard.as_ref() {
            if cached.path == file && cached.stamp == stamp {
                return cached.names.clone();
            }
        }
    }
    let mut names = std::collections::HashMap::new();
    names.insert("claude-official".into(), "同 Claude 终端".into());
    names.insert("codex-official".into(), "同 Codex 终端".into());
    if let Ok(list) = catalog(root) {
        for item in list {
            if let (Some(id), Some(name)) = (
                item["id"].as_str().filter(|s| !s.is_empty()),
                item["name"].as_str().filter(|s| !s.is_empty()),
            ) {
                names.insert(id.to_owned(), name.to_owned());
            }
        }
    }
    let arc = std::sync::Arc::new(names);
    if let Ok(mut guard) = lock.lock() {
        *guard = Some(ProviderNameCache {
            path: file,
            stamp,
            names: arc.clone(),
        });
    }
    arc
}

pub(crate) fn provider_names_with_home(
    root: &Path,
    home: &Path,
) -> std::sync::Arc<std::collections::HashMap<String, String>> {
    struct HomeProviderNameCache {
        root: std::path::PathBuf,
        home: std::path::PathBuf,
        stamp: Option<(std::time::SystemTime, u64)>,
        cached_at: std::time::Instant,
        names: std::sync::Arc<std::collections::HashMap<String, String>>,
    }
    static CACHE: std::sync::OnceLock<std::sync::Mutex<Option<HomeProviderNameCache>>> =
        std::sync::OnceLock::new();
    let file = root.join("providers.json");
    let stamp = std::fs::metadata(&file)
        .ok()
        .and_then(|meta| Some((meta.modified().ok()?, meta.len())));
    let lock = CACHE.get_or_init(|| std::sync::Mutex::new(None));
    if let Ok(guard) = lock.lock() {
        if let Some(cached) = guard.as_ref() {
            if cached.root == root
                && cached.home == home
                && cached.stamp == stamp
                && cached.cached_at.elapsed() < std::time::Duration::from_secs(10)
            {
                return cached.names.clone();
            }
        }
    }
    let mut names = (*provider_names(root)).clone();
    if let Ok(rows) = provider_catalog::list(root, home, "") {
        for item in rows {
            if let (Some(id), Some(name)) = (
                item["id"].as_str().filter(|s| !s.is_empty()),
                item["name"].as_str().filter(|s| !s.is_empty()),
            ) {
                names.insert(id.to_owned(), name.to_owned());
            }
        }
    }
    let arc = std::sync::Arc::new(names);
    if let Ok(mut guard) = lock.lock() {
        *guard = Some(HomeProviderNameCache {
            root: root.to_path_buf(),
            home: home.to_path_buf(),
            stamp,
            cached_at: std::time::Instant::now(),
            names: arc.clone(),
        });
    }
    arc
}

#[cfg(test)]
pub(crate) fn resolve_provider_name(root: &Path, id: &str) -> Option<String> {
    if id.is_empty() || id == "_default_" {
        return None;
    }
    provider_names(root).get(id).cloned()
}

pub(crate) fn resolve_provider_name_in(root: &Path, home: &Path, id: &str) -> Option<String> {
    if id.is_empty() || id == "_default_" {
        return None;
    }
    if let Some(line) = multicc_core::provider_registry::NativeProviderLine::parse(id) {
        return Some(line.name().to_owned());
    }
    if provider_catalog::is_official_provider_id("claude", Some(&json!(id)))
        || provider_catalog::is_official_provider_id("codex", Some(&json!(id)))
    {
        if let Ok(Some(row)) = provider_catalog::lookup(root, home, "", id) {
            if let Some(name) = row["name"].as_str().filter(|s| !s.is_empty()) {
                return Some(name.to_owned());
            }
        }
    }
    provider_names(root).get(id).cloned()
}

pub(super) fn selection(record: &V) -> Result<Option<Value>, String> {
    let Some(raw) = record
        .get("providerSelection")
        .filter(|raw| js::truthy(raw))
    else {
        return Ok(None);
    };
    let raw = js::to_serde(raw);
    selection_from_value(&raw)
}

fn selection_from_value(raw: &Value) -> Result<Option<Value>, String> {
    if !js::serde::truthy(raw) {
        return Ok(None);
    }
    let list = raw["candidates"]
        .as_array()
        .filter(|rows| (1..=64).contains(&rows.len()))
        .ok_or("INVALID_AUTO_PROVIDER_CONFIG")?;
    if raw["mode"] != "auto" {
        return Err("unsupported_auto_provider_selection".into());
    }
    let routing = &raw["routing"];
    let smart = (js::serde::truthy(routing)
        && (routing["provider"] == "smart" || routing["tiering"] == "intelligence"))
        || raw["pick"] == "smart"
        || raw["tiering"] == "intelligence";
    let candidates: Vec<_> = list
        .iter()
        .enumerate()
        .filter(|(_, row)| {
            row["providerId"].as_str().is_some_and(|id| !id.is_empty())
                && row["cli"]
                    .as_str()
                    .is_none_or(|cli| matches!(cli, "" | "claude" | "claude-exp"))
        })
        .map(|(index, row)| {
            let mut candidate = json!({
                "providerId": row["providerId"], "cli": "claude",
                "model": row["model"].as_str(), "effort": row["effort"].as_str(),
                "autoModel": row["autoModel"] == true,
                "priority": row["priority"].as_f64().unwrap_or(index as f64),
                "enabled": row["enabled"] != false,
            });
            if let Some(flag) = row["claudeWorkflow"].as_bool() {
                candidate["claudeWorkflow"] = json!(flag);
            }
            candidate
        })
        .collect();
    if candidates.is_empty() {
        return Err("unsupported_auto_provider_selection".into());
    }
    let mut normalized = json!({
        "version":1,"mode":"auto","protocol":"anthropic",
        "maxAttempts":raw["maxAttempts"],"sticky":raw["sticky"] != false,
        "preferMaxQuota":raw["preferMaxQuota"] != false,
        "allowCrossTrust":raw["allowCrossTrust"] == true,
        "candidates":candidates
    });
    if smart {
        normalized["routing"] = if routing.is_object() {
            routing.clone()
        } else {
            json!({"provider":"smart","tiering":"intelligence"})
        };
    }
    Ok(Some(normalized))
}

fn push_unique_model(models: &mut Vec<String>, raw: &str) {
    let trimmed = raw.trim();
    if !trimmed.is_empty() && !models.iter().any(|existing| existing == trimmed) {
        models.push(trimmed.to_string());
    }
}

fn push_catalog_models(models: &mut Vec<String>, items: Option<&Vec<Value>>) {
    let Some(items) = items else {
        return;
    };
    for item in items {
        if let Some(v) = item
            .as_str()
            .or_else(|| item["model"].as_str())
            .or_else(|| item["id"].as_str())
        {
            push_unique_model(models, v);
        }
    }
}

fn read_official_claude_models(data_root: &Path) -> Vec<String> {
    let cache_path = data_root.join(multicc_core::claude_models::CACHE_FILE_NAME);
    if let Ok(raw) = std::fs::read_to_string(&cache_path) {
        if let Ok(parsed) = serde_json::from_str::<Value>(&raw) {
            let mut from_cache = Vec::new();
            push_catalog_models(&mut from_cache, parsed["models"].as_array());
            if !from_cache.is_empty() {
                return from_cache;
            }
        }
    }
    multicc_core::claude_models::fallback_models()
        .into_iter()
        .map(|m| m.model)
        .collect()
}

fn collect_provider_models(provider: &Provider) -> Vec<String> {
    let mut models = Vec::new();
    for key in MODEL_KEYS {
        if let Some(v) = provider.env[key].as_str() {
            push_unique_model(&mut models, v);
        }
    }
    push_catalog_models(&mut models, provider.provider["modelOptions"].as_array());
    // 原始 providers.json 记录不含 API 层的 modelOptions，完整模型表在
    // settingsConfig.modelCatalog.models 与 relayModelCatalog.models 中。
    push_catalog_models(
        &mut models,
        provider.provider["settingsConfig"]["modelCatalog"]["models"].as_array(),
    );
    push_catalog_models(
        &mut models,
        provider.provider["relayModelCatalog"]["models"].as_array(),
    );
    // 官方 Claude 账号 env 为空，从本机 claude-models 缓存 / 内置表补齐前沿可选模型。
    let is_official_claude = provider.protocol == "claude"
        && (provider.claude_official_token.is_some()
            || provider.provider["builtinOfficial"] == true
            || provider.provider["isOfficial"] == true);
    if models.is_empty() && is_official_claude {
        for m in read_official_claude_models(&provider.data_root) {
            push_unique_model(&mut models, &m);
        }
    }
    models
}

/// 本轮判定可用的会话元信息：上一轮真实的单请求上下文水位与已发生的轮次数。
///
/// 这是新设计的判定单元「会话状态 × 当前消息」里的会话那一半：没有它，一条
/// 「继续」在判定器眼里和首轮的「你好」完全同形。
fn session_eval_meta(record: &Value) -> (u64, usize) {
    let usage = &record["lastContextUsage"];
    let context_tokens = usage["lastRequest"]["contextTokens"]
        .as_u64()
        .filter(|n| *n > 0)
        .unwrap_or(0);
    let turn_count = usage["requestCount"].as_u64().unwrap_or(0) as usize;
    (context_tokens, turn_count)
}

/// 上次智能判定留下的档位锚点。
fn last_route_tier(record: &Value) -> Option<multicc_core::smart_routing::TaskTier> {
    match record["autoProviderLastRoute"]["tier"].as_str()?.trim() {
        "simple" => Some(multicc_core::smart_routing::TaskTier::Simple),
        "standard" => Some(multicc_core::smart_routing::TaskTier::Standard),
        "complex" => Some(multicc_core::smart_routing::TaskTier::Complex),
        "frontier" => Some(multicc_core::smart_routing::TaskTier::Frontier),
        _ => None,
    }
}

/// What a finished turn ran and how it ended, stored as
/// `autoProviderLastRoute.lastTurn` and read back by [`last_route_turn`].
fn last_turn(route: &super::route::Route, failure: Option<&V>) -> V {
    let scope = js::to_serde(&route.scope);
    let text = |value: &Value| value.as_str().map_or(V::Null, V::from);
    let mut fields = vec![
        ("cli", text(&scope["cli"])),
        ("providerId", text(&scope["providerId"])),
        ("providerName", route.provider_name.clone()),
        ("model", route.model.clone()),
        ("effort", route.effort.as_deref().map_or(V::Null, V::from)),
        (
            "outcome",
            V::from(if failure.is_some() {
                "failed"
            } else {
                "succeeded"
            }),
        ),
    ];
    if let Some(error) = failure.map(js::to_serde) {
        let summary = ["rootCause", "reason"]
            .iter()
            .find_map(|key| {
                error[*key]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .map(|s| s.chars().take(160).collect::<String>());
        fields.push((
            "error",
            V::object(vec![
                ("category", text(&error["category"])),
                (
                    "httpStatus",
                    error["httpStatus"].as_f64().map_or(V::Null, V::Number),
                ),
                ("summary", summary.map_or(V::Null, V::from)),
            ]),
        ));
    }
    V::object(fields)
}

/// The session's previous turn, read back from `autoProviderLastRoute`. A record
/// written before `lastTurn` existed yields what its top-level fields carry.
fn last_route_turn(record: &Value) -> Option<multicc_core::smart_routing::PreviousTurn> {
    let route = &record["autoProviderLastRoute"];
    let turn = if route["lastTurn"].is_object() {
        &route["lastTurn"]
    } else {
        route
    };
    let text = |value: &Value| {
        value
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
    };
    let error = &turn["error"];
    let previous = multicc_core::smart_routing::PreviousTurn {
        cli: text(&turn["cli"]),
        provider_id: text(&turn["providerId"]),
        provider_name: text(&turn["providerName"]),
        model: text(&turn["model"]),
        effort: text(&turn["effort"]),
        tier: last_route_tier(record),
        failed: turn["outcome"] == "failed",
        error: error
            .is_object()
            .then(|| multicc_core::smart_routing::PreviousTurnError {
                category: text(&error["category"]),
                http_status: error["httpStatus"]
                    .as_f64()
                    .filter(|n| (100.0..600.0).contains(n))
                    .map(|n| n as u16),
                summary: text(&error["summary"]),
            }),
    };
    (previous != Default::default()).then_some(previous)
}

fn collect_codex_provider_models(config: &Value, home: &Path, is_official: bool) -> Vec<String> {
    let mut models = Vec::new();
    push_catalog_models(&mut models, config["modelOptions"].as_array());
    push_catalog_models(
        &mut models,
        config["settingsConfig"]["modelCatalog"]["models"].as_array(),
    );
    push_catalog_models(
        &mut models,
        config["relayModelCatalog"]["models"].as_array(),
    );
    if models.is_empty() && is_official {
        if let Ok(raw) = multicc_core::codex_models::load(&home.to_string_lossy()) {
            if let Ok(parsed) = serde_json::from_str::<Value>(&raw) {
                push_catalog_models(&mut models, parsed["models"].as_array());
            }
        }
    }
    models
}

fn collect_agy_provider_info(home: &Path, record_json: &Value) -> (String, Vec<String>, bool) {
    let explicit_id = record_json["cliAccounts"]["agy"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let active = explicit_id.or_else(|| multicc_core::agy_accounts::active_id(home));
    let (provider_name, is_official) = match active.as_deref() {
        Some(acct_id) => {
            if let Some((label, _)) = multicc_core::agy_accounts::get_remote_account(home, acct_id)
            {
                let trimmed = label.trim();
                let decorated = if trimmed.is_empty() {
                    "Antigravity · 远程共享".to_string()
                } else if trimmed.contains("借用")
                    || trimmed.contains("借道")
                    || trimmed.contains("共享")
                {
                    format!("Antigravity · {trimmed}")
                } else {
                    format!("Antigravity · {trimmed} · 远程共享")
                };
                (decorated, false)
            } else if let Some(label) =
                multicc_core::agy_accounts::get_local_account_label(home, acct_id)
            {
                let trimmed = label.trim();
                let name = if trimmed.is_empty() {
                    "Antigravity".to_string()
                } else {
                    format!("Antigravity · {trimmed}")
                };
                (name, true)
            } else {
                ("Antigravity".to_string(), true)
            }
        }
        None => ("Antigravity".to_string(), true),
    };
    let key = active.unwrap_or_else(|| "__default__".to_string());
    let cache_path = multicc_core::agy_accounts::account_root(home)
        .join("model-cache")
        .join(format!("{key}.json"));
    let mut models = Vec::new();
    if let Ok(raw) = std::fs::read_to_string(&cache_path) {
        if let Ok(parsed) = serde_json::from_str::<Value>(&raw) {
            if let Some(map) = parsed["models"].as_object() {
                for model_id in map.keys() {
                    push_unique_model(&mut models, model_id);
                }
            }
        }
    }
    (provider_name, models, is_official)
}

fn load_base_quota_guard_config(root: &Path, now_ms: f64) -> V {
    let env: serde_json::Map<String, Value> = std::env::vars()
        .filter(|(k, _)| k.starts_with("MULTICC_QUOTA_GUARD"))
        .map(|(k, v)| (k, v.into()))
        .collect();
    multicc_core::quota_guard::Guard::new(Some(root.join("quota-guard.json")))
        .config(&js::from_serde(&Value::Object(env)), now_ms)
}

fn quota_guard_blocked_reason(
    base_config: &V,
    stored_list: &[Value],
    lane: &str,
    provider_id: &str,
    limit_entry: Option<&Value>,
    now_ms: f64,
) -> Option<String> {
    let entry = limit_entry?;
    let override_val = stored_list
        .iter()
        .find(|p| p["id"].as_str() == Some(provider_id) && p["appType"].as_str() == Some(lane))
        .and_then(|p| p.get("quotaGuard"));
    let (applies, effective) = multicc_core::quota_guard::effective_provider_config(
        &js::from_serde(&json!(provider_id)),
        override_val,
        base_config,
    );
    if !applies {
        return None;
    }
    let verdict = js::to_serde(&multicc_core::quota_guard::guard_verdict(
        &js::from_serde(entry),
        &effective,
        now_ms,
    ));
    (verdict["blocked"] == true).then(|| {
        verdict["reason"]
            .as_str()
            .unwrap_or("quota_guard")
            .to_string()
    })
}

#[allow(clippy::too_many_arguments)]
fn build_smart_candidates_for_pool(
    root: &Path,
    home: &Path,
    record_json: &Value,
    selection: &Value,
    logins: &LocalLogins,
    home_cli: &str,
    allow_cross_cli: bool,
    attempted_providers: &[String],
    attempted_clis: &[String],
) -> (
    Vec<String>,
    Vec<multicc_core::smart_routing::SmartCandidateInput>,
) {
    let now = auth_runtime::now_ms();
    let base_guard_config = load_base_quota_guard_config(root, now as f64);
    let limits_file = root.join("provider-limit-cache.db");
    let snap_json = provider_limit_store::Store::open_existing(&limits_file)
        .ok()
        .and_then(|store| store.snapshot().ok())
        .map(|snap| js::to_serde(&snap))
        .unwrap_or(Value::Null);
    if let Some(map) = snap_json.get("entries").and_then(Value::as_object) {
        for (k, entry) in map {
            if let Some((cli, pid)) = k.split_once(':') {
                multicc_core::route_health::sync_limit_entry(Some(root), cli, pid, entry, now);
            }
        }
    }
    let notes = multicc_core::route_health::active_context_notes(Some(root), now);
    let mut smart_cands = Vec::new();
    let list = stored_catalog(root).ok().flatten().unwrap_or_default();
    let record_v = js::from_serde(record_json);
    let Some(rows) = selection["candidates"].as_array() else {
        return (notes, smart_cands);
    };
    for (idx, row) in rows.iter().enumerate() {
        if row["enabled"] == false {
            continue;
        }
        let Some(id) = row["providerId"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if logins.terminal_disabled(id) || attempted_providers.iter().any(|seen| seen == id) {
            continue;
        }
        let lane_raw = row["cli"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(home_cli);
        let lane = multicc_core::cli_capability::name_of(lane_raw);
        if attempted_clis.iter().any(|seen| seen == &lane) {
            continue;
        }
        if !allow_cross_cli && lane != home_cli {
            continue;
        }
        if allow_cross_cli
            && lane != home_cli
            && !multicc_core::cli_switch::SUPPORTED_CHAT_CLIS.contains(&lane.as_str())
        {
            continue;
        }
        let row_model = row["model"]
            .as_str()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(ToOwned::to_owned);
        let (provider_name, model, model_options, is_official) = match lane.as_str() {
            "claude" => {
                let Ok(Some(config)) = lookup_claude_provider(root, home, &list, id) else {
                    continue;
                };
                match Provider::configured_claude(
                    config.clone(),
                    id.to_owned(),
                    row_model.clone(),
                    home,
                    root,
                ) {
                    Ok(Some(provider)) => (
                        provider.name.clone(),
                        provider.model.clone(),
                        collect_provider_models(&provider),
                        provider.provider["isOfficial"] == true
                            || provider.provider["builtinOfficial"] == true,
                    ),
                    Ok(None) => (
                        config["name"].as_str().unwrap_or(id).to_owned(),
                        row_model,
                        read_official_claude_models(root),
                        true,
                    ),
                    Err(_) => continue,
                }
            }
            "codex" => {
                if id == "codex-official" {
                    let models = collect_codex_provider_models(&Value::Null, home, true);
                    ("Codex Official".to_string(), row_model, models, true)
                } else {
                    let Ok(Some(config)) = lookup_codex_provider(root, home, &list, id) else {
                        continue;
                    };
                    let official = config["isOfficial"] == true
                        || config["builtinOfficial"] == true
                        || provider_catalog::is_official_provider_id("codex", Some(&json!(id)));
                    let name = config["name"].as_str().unwrap_or(id).to_owned();
                    let models = collect_codex_provider_models(&config, home, official);
                    (name, row_model, models, official)
                }
            }
            "agy" => {
                if agy_unavailable(logins, home, &record_v) {
                    continue;
                }
                let (name, models, official) = collect_agy_provider_info(home, record_json);
                (name, row_model, models, official)
            }
            other_lane => {
                let native_name = multicc_core::provider_registry::NativeProviderLine::parse(id)
                    .filter(|line| line.cli() == other_lane)
                    .map(|line| line.name().to_owned());
                let name = native_name.unwrap_or_else(|| {
                    list.iter()
                        .find(|p| p["id"].as_str() == Some(id))
                        .and_then(|p| p["name"].as_str())
                        .unwrap_or(id)
                        .to_owned()
                });
                let official = multicc_core::provider_registry::NativeProviderLine::parse(id)
                    .is_some()
                    || provider_catalog::is_official_provider_id(other_lane, Some(&json!(id)));
                (name, row_model, Vec::new(), official)
            }
        };
        let key = format!("{lane}:{id}");
        let entry = snap_json.get("entries").and_then(|m| m.get(&key)).cloned();
        let guard_blocked_reason = quota_guard_blocked_reason(
            &base_guard_config,
            &list,
            &lane,
            id,
            entry.as_ref(),
            now as f64,
        );
        let route_health_sig =
            multicc_core::route_health::evaluate_route(Some(root), &lane, id, None, now);
        let mut pool_models: Vec<String> = model.iter().cloned().collect();
        pool_models.extend(model_options.iter().cloned());
        let blocked_models =
            multicc_core::route_health::blocked_models(Some(root), &lane, id, &pool_models, now);
        smart_cands.push(multicc_core::smart_routing::SmartCandidateInput {
            index: idx,
            cli: lane,
            provider_id: id.to_string(),
            provider_name,
            enabled: true,
            model,
            model_options,
            auto_model: row["autoModel"] == true,
            effort: row["effort"].as_str().map(ToOwned::to_owned),
            priority: row["priority"].as_i64().unwrap_or(idx as i64 + 1),
            is_official,
            cli_available: true,
            limit_entry: entry,
            guard_blocked_reason,
            in_flight_turns: 0,
            claude_workflow: row["claudeWorkflow"].as_bool(),
            route_health: Some(route_health_sig),
            blocked_models,
        });
    }
    (notes, smart_cands)
}

async fn prepare_smart_verdict(
    app: &crate::app::App,
    record: &Value,
    selection: &Value,
    attempted: &[String],
) -> Option<multicc_core::smart_routing::ExternalVerdict> {
    let routing = selection.get("routing")?;
    let smart = routing["provider"].as_str() == Some("smart")
        || routing["tiering"].as_str() == Some("intelligence");
    if !smart {
        return None;
    }
    let root = &app.data_root;
    let evaluator = routing["evaluator"].as_str().unwrap_or_else(|| {
        if routing["gateway"].is_string() || routing["endpoint"].is_string() {
            "jev"
        } else {
            "aux"
        }
    });
    if !matches!(evaluator, "aux" | "jev") {
        return None;
    }
    let prompt_text = record["lastPromptText"]
        .as_str()
        .or_else(|| record["promptText"].as_str())
        .unwrap_or("");
    if prompt_text.trim().is_empty() {
        return None;
    }
    let (context_tokens, turn_count) = session_eval_meta(record);
    let session_tier = last_route_tier(record);
    let tier_nudge = if attempted.is_empty() {
        multicc_core::smart_routing::TierNudge::parse(record["smartTierNudge"].as_str())
    } else {
        None
    };
    let custom_rules = routing["customRules"]
        .as_str()
        .and_then(multicc_core::smart_routing::clean_custom_rules);
    let previous_failed = !attempted.is_empty();
    // 门控：免评估 / 继承上次档位 / 送 Aux。判定单元是「会话状态 × 当前消息」，
    // 同时透传 tier_nudge（升/降档必重评）与 custom_rules（首轮有规则不被寒暄词表截断）。
    let gate_probe = multicc_core::smart_routing::TaskEvalInput {
        text: prompt_text.to_string(),
        context_tokens,
        turn_count,
        previous_failed,
        tier_nudge,
        custom_rules: custom_rules.clone(),
        ..Default::default()
    };
    match multicc_core::smart_routing::aux_gate(&gate_probe, session_tier) {
        multicc_core::smart_routing::AuxGate::Skip => return None,
        multicc_core::smart_routing::AuxGate::Inherit => {
            return session_tier.map(multicc_core::smart_routing::inherited_verdict)
        }
        multicc_core::smart_routing::AuxGate::Eval => {}
    }

    // 若在 24h 缓存保护窗口内且未触发升/降档、重试、线路冷却或显式高强度/纠错升级，跳过 Aux 调用保护缓存与延迟
    let reeval_interval = routing["reevalIntervalMs"]
        .as_f64()
        .filter(|n| n.is_finite() && *n >= 0.0)
        .unwrap_or(multicc_core::auto_provider_config::DEFAULT_SMART_REEVAL_INTERVAL_MS as f64);
    if attempted.is_empty() && reeval_interval > 0.0 && tier_nudge.is_none() {
        if let Some(ts) = record["autoProviderLastRoute"]["lastActiveAt"]
            .as_f64()
            .or_else(|| record["autoProviderLastRoute"]["decidedAt"].as_f64())
            .filter(|n| n.is_finite() && *n > 0.0)
        {
            let now = auth_runtime::now_ms();
            let idle = now - ts;
            if idle >= -600_000.0 && idle < reeval_interval {
                let locked_pid = record["autoProviderLastRoute"]["providerId"]
                    .as_str()
                    .unwrap_or("");
                let locked_model = record["autoProviderLastRoute"]["model"].as_str();
                let lock_cooling = !locked_pid.is_empty()
                    && multicc_core::route_health::evaluate_route(
                        Some(root),
                        "claude",
                        locked_pid,
                        locked_model,
                        now,
                    )
                    .state
                        == "cooling_down";
                if !multicc_core::smart_routing::should_break_cache_lock(
                    prompt_text,
                    turn_count.max(1),
                    tier_nudge,
                    lock_cooling,
                ) {
                    return None;
                }
            }
        }
    }
    let session_id = record["id"].as_str();
    if evaluator == "jev" {
        return Some(
            crate::app::auto_provider_routing::evaluate(app, routing, prompt_text, session_id)
                .await,
        );
    }
    let timeout_ms = routing["auxTimeoutMs"]
        .as_u64()
        .unwrap_or(multicc_core::smart_routing::DEFAULT_AUX_EVAL_TIMEOUT_MS);
    let preference =
        multicc_core::smart_routing::SmartPreference::parse(routing["preference"].as_str());
    let allow_auto_effort = routing["allowAutoEffort"] != false;
    let root_for_health = root.to_path_buf();
    let home_for_health = app.home_dir.clone();
    let selection_for_aux = selection.clone();
    let record_for_aux = record.clone();
    let line_policy = claude_pool_line_policy(record, selection, attempted);
    let logins = local_logins(root).await.ok()?;
    let (health_notes, candidate_catalog) = tokio::task::spawn_blocking(move || {
        let now = auth_runtime::now_ms();
        let (notes, smart_cands) = build_smart_candidates_for_pool(
            &root_for_health,
            &home_for_health,
            &record_for_aux,
            &selection_for_aux,
            &logins,
            "claude",
            false,
            // `LinePolicy` excludes already-attempted lines, so the pool keeps them
            // and the trust pin resolves exactly as it does in `choose`.
            &[],
            &[],
        );
        let specs = multicc_core::smart_routing::build_aux_candidate_specs(
            &smart_cands,
            &line_policy,
            now,
            5.0 * 60_000.0,
            allow_auto_effort,
        );
        (notes, specs)
    })
    .await
    .unwrap_or_default();
    let eval_input = multicc_core::smart_routing::TaskEvalInput {
        text: prompt_text.to_string(),
        context_tokens,
        turn_count,
        previous_failed,
        route_health_notes: health_notes,
        candidate_catalog,
        preference: Some(preference),
        custom_rules,
        tier_nudge,
        previous_turn: last_route_turn(record),
        ..Default::default()
    };
    crate::app::smart_eval::evaluate_for_smart(
        root,
        &app.home_dir,
        session_id,
        &eval_input,
        evaluator,
        timeout_ms,
    )
    .await
}

/// The line the claude-lane pool sticks to: the last route's, while the pool
/// that produced it is still the session's selection.
fn claude_pool_sticky<'a>(record: &'a Value, selection: &Value) -> Option<&'a str> {
    record["autoProviderLastRoute"]["providerId"]
        .as_str()
        .filter(|_| {
            selection["sticky"] == true
                && record["autoProviderLastRoute"]["selectionKey"]
                    == multicc_core::auto_provider_selection_key::key_of(
                        &record["providerSelection"],
                    )
        })
}

/// Line rules for the claude-lane pool. `prepare_smart_verdict` builds the Aux
/// table from it and `choose` picks with it, so the two cannot drift apart.
fn claude_pool_line_policy(
    record: &Value,
    selection: &Value,
    attempted: &[String],
) -> multicc_core::smart_routing::LinePolicy {
    multicc_core::smart_routing::LinePolicy {
        home_cli: "claude".to_string(),
        allow_cross_cli: false,
        allow_cross_trust: selection["allowCrossTrust"] == true,
        background_active: false,
        sticky_provider_id: claude_pool_sticky(record, selection).map(ToOwned::to_owned),
        attempted_provider_ids: attempted.to_vec(),
    }
}

fn choose(
    root: &Path,
    home: &Path,
    record: &Value,
    selection: &Value,
    external_verdict: Option<multicc_core::smart_routing::ExternalVerdict>,
    attempted: &[String],
) -> Result<Option<Provider>, String> {
    let list = stored_catalog(root)?.unwrap_or_default();
    let now_for_guard = auth_runtime::now_ms() as f64;
    let base_guard_config = load_base_quota_guard_config(root, now_for_guard);
    let limits_file = root.join("provider-limit-cache.db");
    let entries = if limits_file
        .try_exists()
        .map_err(|_| "provider_limit_unavailable")?
    {
        provider_limit_store::Store::open_existing(&limits_file)?.snapshot()?
    } else {
        V::Null
    };
    let mut providers: Vec<Option<Provider>> = Vec::new();
    let mut provider_names_list: Vec<String> = Vec::new();
    let mut provider_official_flags: Vec<bool> = Vec::new();
    let mut candidates = Vec::new();
    for (index, row) in selection["candidates"]
        .as_array()
        .expect("normalized selection")
        .iter()
        .enumerate()
    {
        if row["enabled"] == false {
            continue;
        }
        let id = row["providerId"].as_str().expect("normalized provider id");
        let Ok(Some(config)) = lookup_claude_provider(root, home, &list, id) else {
            continue;
        };
        let Ok(mut provider_opt) = Provider::configured_claude(
            config.clone(),
            id.to_owned(),
            row["model"].as_str().map(ToOwned::to_owned),
            home,
            root,
        ) else {
            continue;
        };
        let resolved_model = if let Some(provider) = provider_opt.as_mut() {
            provider.claude_workflow = row["claudeWorkflow"]
                .as_bool()
                .or((row["effort"] == "ultracode").then_some(true));
            provider.effort = (if row["effort"] == "ultracode" {
                multicc_core::cli_capability::legacy_claude_effort(
                    provider.model.as_deref().unwrap_or(""),
                )
            } else {
                row["effort"].as_str()
            })
            .filter(|level| {
                multicc_core::cli_capability::supports_effort(
                    "claude",
                    provider.model.as_deref().unwrap_or(""),
                    level,
                )
            })
            .map(str::to_owned);
            provider.model.clone()
        } else {
            row["model"].as_str().map(ToOwned::to_owned)
        };
        let display_name = provider_opt
            .as_ref()
            .map(|p| p.name.clone())
            .unwrap_or_else(|| config["name"].as_str().unwrap_or(id).to_owned());
        let is_official = provider_opt.as_ref().is_none_or(|p| {
            p.provider["isOfficial"] == true || p.provider["builtinOfficial"] == true
        });
        let key = format!("claude:{id}");
        let entry = entries.get("entries").and_then(|entries| entries.get(&key));
        let entry_serde = entry.map(js::to_serde);
        let facts =
            json!({"entry":entry_serde,"model":resolved_model,"now":auth_runtime::now_ms()});
        let limit: Value =
            serde_json::from_str(&auto_provider_policy::limit_state(&facts.to_string())?)
                .map_err(|_| "provider_limit_unavailable")?;
        let guard_reason = quota_guard_blocked_reason(
            &base_guard_config,
            &list,
            "claude",
            id,
            entry_serde.as_ref(),
            now_for_guard,
        );
        let mut candidate = row.clone();
        candidate["index"] = json!(index);
        candidate["model"] = json!(resolved_model);
        if let Some(reason) = guard_reason {
            candidate["limitState"] = json!("exhausted");
            candidate["limitReason"] = json!(reason);
        } else {
            candidate["limitState"] = limit["state"].clone();
            candidate["limitReason"] = limit["reason"].clone();
        }
        candidate["usedPercent"] = limit["usedPercent"].clone();
        providers.push(provider_opt);
        provider_names_list.push(display_name);
        provider_official_flags.push(is_official);
        candidates.push(candidate);
    }
    let smart = selection["routing"]["provider"] == "smart"
        || selection["routing"]["tiering"] == "intelligence";
    let sticky = claude_pool_sticky(record, selection);
    if smart {
        let now = auth_runtime::now_ms() as f64;
        let prompt_text = record["lastPromptText"]
            .as_str()
            .or_else(|| record["promptText"].as_str())
            .unwrap_or("");
        let (context_tokens, turn_count) = session_eval_meta(record);
        let reeval_interval = selection["routing"]["reevalIntervalMs"]
            .as_f64()
            .filter(|n| n.is_finite() && *n >= 0.0)
            .unwrap_or(multicc_core::auto_provider_config::DEFAULT_SMART_REEVAL_INTERVAL_MS as f64);
        // 一次性的升/降档提示只在第一轮生效：它是个明确的「现在重新判一次」，
        // 必须破掉缓存锁；重试轮次已经由失败信号自己升档，不再叠加。
        let tier_nudge = if attempted.is_empty() {
            multicc_core::smart_routing::TierNudge::parse(record["smartTierNudge"].as_str())
        } else {
            None
        };
        // 缓存保留期内（默认 24 小时）：若上次智能线路仍健康且未接近耗尽，直接复用以保护 Prompt Cache
        if attempted.is_empty() && reeval_interval > 0.0 && tier_nudge.is_none() {
            if let Some(last_id) = sticky {
                let last_active = record["autoProviderLastRoute"]["lastActiveAt"]
                    .as_f64()
                    .or_else(|| record["autoProviderLastRoute"]["decidedAt"].as_f64())
                    .filter(|n| n.is_finite() && *n > 0.0);
                if let Some(ts) = last_active {
                    let idle = now - ts;
                    if idle >= -600_000.0 && idle < reeval_interval {
                        let locked_model = record["autoProviderLastRoute"]["model"].as_str();
                        let lock_cooling = multicc_core::route_health::evaluate_route(
                            Some(root),
                            "claude",
                            last_id,
                            locked_model,
                            now,
                        )
                        .state
                            == "cooling_down";
                        let break_lock = multicc_core::smart_routing::should_break_cache_lock(
                            prompt_text,
                            turn_count.max(1),
                            tier_nudge,
                            lock_cooling,
                        );
                        if !break_lock {
                            if let Some(pos) = candidates.iter().position(|c| {
                                c["providerId"].as_str() == Some(last_id)
                                    && c["limitState"] != "exhausted"
                                    && c["usedPercent"].as_f64().is_none_or(|u| {
                                        u < auto_provider_policy::NEAR_LIMIT_PERCENT
                                    })
                            }) {
                                let mut reused = providers
                                    .into_iter()
                                    .nth(pos)
                                    .ok_or_else(|| "provider_selection_failed".to_string())?;
                                if let Some(reused) = reused.as_mut() {
                                    if let Some(m) =
                                        record["autoProviderLastRoute"]["model"].as_str()
                                    {
                                        if !m.is_empty() {
                                            reused.model = Some(m.to_string());
                                        }
                                    }
                                    let cached_model = reused.model.clone();
                                    let cached_name = reused.name.clone();
                                    let cached_id = reused.id.clone();
                                    let locked_tier = last_route_tier(record);
                                    let cached_trace = json!({
                                        "version": 1,
                                        "request": {
                                            "homeCli": "claude",
                                            "preference": selection["routing"]["preference"].as_str().unwrap_or("balanced"),
                                            "sticky": selection["sticky"] == true,
                                            "stickyProviderId": last_id,
                                            "lockedModel": cached_model,
                                            "reevalIntervalMs": reeval_interval,
                                            "idleMs": idle.max(0.0).round(),
                                            "promptText": multicc_core::smart_routing::clip_trace_text(prompt_text, 2400),
                                            "candidateCount": candidates.len(),
                                        },
                                        "evaluator": {
                                            "ok": true,
                                            "evaluator": "cache",
                                            "model": Value::Null,
                                            "cacheHit": true,
                                        },
                                        "response": {
                                            "decisionMode": "cache_locked",
                                            "aiDirectPicked": false,
                                            "demand": {
                                                "tier": locked_tier.map(|t| t.as_str()),
                                                "tierLabel": locked_tier.map(|t| t.zh_label()),
                                                "domain": Value::Null,
                                                "complexity": Value::Null,
                                                "requiredScore": locked_tier.map(|t| t.required_score()),
                                                "confidence": Value::Null,
                                                "source": "cache",
                                                "reason": "缓存保护期内直接复用上次线路以保留 Prompt Cache",
                                                "effortHint": Value::Null,
                                                "escalatedByRetry": false,
                                            },
                                            "chosen": {
                                                "candidateIndex": pos,
                                                "cli": "claude",
                                                "providerId": cached_id,
                                                "providerName": cached_name,
                                                "model": cached_model,
                                                "reason": "缓存保护期内直接复用上次线路",
                                            },
                                            "alternatives": [],
                                            "skipped": [],
                                            "healthNotes": [],
                                            "reasonSummary": format!(
                                                "缓存锁复用 · 距上次活跃 {:.0}s（保护窗 {:.0}s）→ {}",
                                                idle.max(0.0) / 1000.0,
                                                reeval_interval / 1000.0,
                                                cached_name
                                            ),
                                        },
                                    });
                                    reused.smart_route = Some(SmartRouteMeta {
                                        tier: None,
                                        preferred_tier: None,
                                        routing: json!({
                                            "source": "smart_cached",
                                            "evaluatorSource": "cache",
                                            "evaluatorModel": null,
                                            "tier": null,
                                            "tierLabel": null,
                                            "evalReason": null,
                                            "fallbackReason": null,
                                            "reasonCode": null,
                                            "prevProviderName": null,
                                            "latencyMs": null,
                                            "cacheLocked": true,
                                            "trace": cached_trace,
                                        }),
                                    });
                                }
                                return Ok(reused);
                            }
                        }
                    }
                }
            }
        }
        let smart_candidates: Vec<multicc_core::smart_routing::SmartCandidateInput> = candidates
            .iter()
            .enumerate()
            .map(|(idx, c)| {
                let id = c["providerId"].as_str().unwrap_or("").to_string();
                let key = format!("claude:{id}");
                let entry = entries
                    .get("entries")
                    .and_then(|map| map.get(&key))
                    .map(js::to_serde);
                if let Some(ref e) = entry {
                    multicc_core::route_health::sync_limit_entry(Some(root), "claude", &id, e, now);
                }
                let model_opt = c["model"].as_str().map(ToOwned::to_owned);
                // 线路级信号只看 provider/CLI 层（model=None）；型号级阻断落到
                // blocked_models，默认型号坏掉不会牵连整条线路。
                let route_health_sig = multicc_core::route_health::evaluate_route(
                    Some(root),
                    "claude",
                    &id,
                    None,
                    now,
                );
                let models: Vec<String> = providers
                    .get(idx)
                    .and_then(|p| p.as_ref())
                    .map(collect_provider_models)
                    .unwrap_or_default();
                let mut pool_models: Vec<String> = model_opt.iter().cloned().collect();
                pool_models.extend(models.iter().cloned());
                let blocked_models = multicc_core::route_health::blocked_models(
                    Some(root),
                    "claude",
                    &id,
                    &pool_models,
                    now,
                );
                multicc_core::smart_routing::SmartCandidateInput {
                    index: idx,
                    cli: "claude".to_string(),
                    provider_id: id.clone(),
                    provider_name: provider_names_list.get(idx).cloned().unwrap_or(id),
                    enabled: true,
                    model: model_opt,
                    model_options: models,
                    auto_model: c["autoModel"] == true,
                    effort: c["effort"].as_str().map(ToOwned::to_owned),
                    priority: c["priority"].as_i64().unwrap_or(idx as i64 + 1),
                    is_official: provider_official_flags.get(idx).copied().unwrap_or(false),
                    cli_available: true,
                    limit_entry: entry,
                    guard_blocked_reason: (c["limitState"] == "exhausted")
                        .then(|| c["limitReason"].as_str().unwrap_or("exhausted").to_string()),
                    in_flight_turns: 0,
                    claude_workflow: c["claudeWorkflow"].as_bool(),
                    route_health: Some(route_health_sig),
                    blocked_models,
                }
            })
            .collect();
        let health_notes: Vec<String> = smart_candidates
            .iter()
            .filter_map(|c| c.route_health.as_ref().and_then(|h| h.context_note.clone()))
            .collect();
        let evaluator_model = external_verdict
            .as_ref()
            .and_then(|v| v.evaluator_model.clone());
        let jev_meta = external_verdict
            .as_ref()
            .filter(|v| v.source.as_deref() == Some("jev") && v.ok)
            .map(|v| (v.tier_index, v.tier_count, v.code.clone()));
        let line_policy = claude_pool_line_policy(record, selection, attempted);
        let req = multicc_core::smart_routing::SmartSelectRequest {
            home_cli: line_policy.home_cli.clone(),
            now_ms: now,
            stale_after_ms: 5.0 * 60_000.0,
            task: multicc_core::smart_routing::TaskEvalInput {
                text: prompt_text.to_string(),
                context_tokens,
                turn_count,
                previous_failed: !attempted.is_empty(),
                external_verdict,
                route_health_notes: health_notes,
                tier_nudge,
                previous_turn: last_route_turn(record),
                custom_rules: selection["routing"]["customRules"]
                    .as_str()
                    .and_then(multicc_core::smart_routing::clean_custom_rules),
                ..Default::default()
            },
            candidates: smart_candidates,
            attempted_provider_ids: line_policy.attempted_provider_ids,
            sticky_cli: Some("claude".to_string()),
            sticky_provider_id: line_policy.sticky_provider_id,
            sticky: selection["sticky"] == true,
            prefer_max_quota: selection["preferMaxQuota"] != false,
            allow_auto_effort: selection["routing"]["allowAutoEffort"] != false,
            allow_cross_cli: line_policy.allow_cross_cli,
            allow_cross_trust: line_policy.allow_cross_trust,
            background_active: line_policy.background_active,
            preference: multicc_core::smart_routing::SmartPreference::parse(
                selection["routing"]["preference"].as_str(),
            ),
            sticky_hysteresis: multicc_core::smart_routing::DEFAULT_STICKY_HYSTERESIS,
            cross_cli_penalty: multicc_core::smart_routing::DEFAULT_CROSS_CLI_PENALTY,
        };
        let result = multicc_core::smart_routing::select_best(&req);
        let trace = multicc_core::smart_routing::build_routing_trace(
            &req,
            &result,
            selection["routing"]["customRules"].as_str(),
        );
        let picked = result.chosen.ok_or("AUTO_PROVIDER_POOL_EXHAUSTED")?;
        let mut provider = providers
            .into_iter()
            .nth(picked.candidate_index)
            .ok_or_else(|| "provider_selection_failed".to_string())?;
        if let Some(provider) = provider.as_mut() {
            if let Some(model) = picked.model {
                provider.model = Some(model);
            }
            if let Some(effort) = picked.effort {
                provider.effort = Some(effort);
            }
            let tier_str = result.demand.tier.as_str().to_owned();
            let effective_eval_model = matches!(result.demand.source.as_str(), "aux" | "hybrid")
                .then_some(evaluator_model)
                .flatten();
            let mut routing = json!({
                "source": "smart",
                "evaluatorSource": result.demand.source,
                "evaluatorModel": effective_eval_model,
                "tier": tier_str,
                "tierLabel": result.demand.tier.zh_label(),
                "evalReason": result.demand.reason,
                "fallbackReason": result.demand.fallback_reason,
                "reasonCode": null,
                "prevProviderName": null,
                "latencyMs": result.demand.latency_ms,
                "cacheLocked": false,
                "reasonSummary": result.reason_summary,
                "trace": trace,
            });
            if let Some((tier_index, tier_count, code)) = jev_meta {
                if let Some(obj) = routing.as_object_mut() {
                    if let Some(idx) = tier_index {
                        obj.insert("tierIndex".into(), json!(idx));
                    }
                    if let Some(cnt) = tier_count {
                        obj.insert("tierCount".into(), json!(cnt));
                    }
                    if let Some(code) = code {
                        obj.insert("code".into(), json!(code));
                    }
                }
            }
            provider.smart_route = Some(SmartRouteMeta {
                tier: Some(tier_str.clone()),
                preferred_tier: Some(tier_str),
                routing,
            });
        }
        return Ok(provider);
    }
    let args = json!({"candidates":candidates,"attempted":attempted,"stickyProviderId":sticky,
        "preferCli":"claude","byQuota":selection["preferMaxQuota"]});
    let chosen: Value =
        serde_json::from_str(&auto_provider_policy::choose_candidate(&args.to_string())?)
            .map_err(|_| "provider_selection_failed")?;
    let index = chosen["candidate"]
        .as_u64()
        .ok_or("AUTO_PROVIDER_POOL_EXHAUSTED")? as usize;
    providers
        .into_iter()
        .nth(index)
        .ok_or_else(|| "provider_selection_failed".into())
}

#[derive(Clone)]
pub(super) struct ProxySwitchOutcome {
    pub prev_provider_id: String,
}

#[derive(Clone)]
pub(super) struct ProxyFailoverContext {
    pub app: Arc<crate::app::App>,
    pub session_id: String,
    pub turn_id: String,
    pub record: V,
    pub prompt: String,
    pub session: Arc<tokio::sync::Mutex<super::Session>>,
    pub switch_outcome: Arc<tokio::sync::Mutex<Option<ProxySwitchOutcome>>>,
    pub switch_seq: Arc<std::sync::atomic::AtomicU32>,
}

#[derive(Clone)]
pub(super) enum ProxyFailoverResolver {
    Live(ProxyFailoverContext),
    #[cfg(test)]
    Static(Arc<Vec<Provider>>),
}

pub(super) struct Proxy {
    stop: watch::Sender<bool>,
    server: JoinHandle<()>,
    fault_recorded: Arc<AtomicBool>,
    failover_resolver: Arc<tokio::sync::RwLock<Option<ProxyFailoverResolver>>>,
}

impl Proxy {
    pub(super) fn fault_recorded_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.fault_recorded)
    }

    pub(super) async fn set_failover_context(&self, ctx: Option<ProxyFailoverContext>) {
        *self.failover_resolver.write().await = ctx.map(ProxyFailoverResolver::Live);
    }

    pub(super) async fn transfer_failover_context_from(&self, other: &Proxy) {
        let incoming = other.failover_resolver.read().await.clone();
        *self.failover_resolver.write().await = incoming;
    }

    #[cfg(test)]
    async fn set_static_failover_candidates(&self, candidates: Vec<Provider>) {
        *self.failover_resolver.write().await =
            Some(ProxyFailoverResolver::Static(Arc::new(candidates)));
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.stop.send_replace(true);
        self.server.abort();
    }
}

struct ProxyState {
    active_provider: tokio::sync::RwLock<Provider>,
    token: String,
    stopped: watch::Receiver<bool>,
    session: String,
    fault_recorded: Arc<AtomicBool>,
    hot_switched: AtomicBool,
    failover_resolver: Arc<tokio::sync::RwLock<Option<ProxyFailoverResolver>>>,
}

const MAX_PROXY_FAILOVER_HOPS: usize = 5;

fn strip_model_context_suffix(model: &str) -> &str {
    let model = model.trim();
    model
        .rfind('[')
        .filter(|_| model.ends_with(']'))
        .map_or(model, |i| model[..i].trim_end())
}

fn resolved_proxy_claude_model(provider: &Provider, fallback_model: &str) -> String {
    let raw = provider
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            MODEL_KEYS.iter().find_map(|key| {
                provider.env[*key]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
        })
        .unwrap_or(fallback_model);
    strip_model_context_suffix(raw).to_owned()
}

fn should_proxy_failover(status: StatusCode, kind: multicc_core::route_health::FaultKind) -> bool {
    use multicc_core::route_health::FaultKind;
    matches!(
        kind,
        FaultKind::LoadConflict
            | FaultKind::QuotaExhausted
            | FaultKind::AuthError
            | FaultKind::TransientUpstream
            | FaultKind::ModelUnsupported
    ) || matches!(status.as_u16(), 429 | 502 | 503 | 504 | 529)
}

fn is_thinking_signature_error(snippet: Option<&str>) -> bool {
    let Some(text) = snippet else {
        return false;
    };
    let lower = text.to_lowercase();
    (lower.contains("thinking")
        && (lower.contains("signature")
            || lower.contains("invalid")
            || lower.contains("unsupported")
            || lower.contains("modified")
            || lower.contains("redacted")))
        || lower.contains("invalid signature")
}

/// 当代理层在单轮中途把 Anthropic 请求切到另一条线路时，旧线路产出的带签名 `thinking` /
/// `redacted_thinking` 块可能不被新线路认可；移除顶层 `thinking` 参数和历史消息里的思考块，
/// 让新线路基于完整对话与工具记录无损续接。
fn strip_anthropic_thinking_from_body(body: &mut Value) -> bool {
    let Some(obj) = body.as_object_mut() else {
        return false;
    };
    let mut changed = obj.remove("thinking").is_some();
    if let Some(messages) = obj.get_mut("messages").and_then(Value::as_array_mut) {
        for msg in messages.iter_mut() {
            let Some(blocks) = msg.get_mut("content").and_then(Value::as_array_mut) else {
                continue;
            };
            let before = blocks.len();
            blocks.retain(|block| {
                !matches!(
                    block.get("type").and_then(Value::as_str),
                    Some("thinking" | "redacted_thinking")
                )
            });
            if blocks.len() != before {
                changed = true;
                if blocks.is_empty() {
                    blocks.push(json!({"type": "text", "text": " "}));
                }
            }
        }
    }
    changed
}

async fn pick_next_proxy_claude_provider(
    resolver: &ProxyFailoverResolver,
    tried_ids: &mut Vec<String>,
) -> Option<Provider> {
    match resolver {
        #[cfg(test)]
        ProxyFailoverResolver::Static(candidates) => {
            for cand in candidates.iter() {
                if !tried_ids.iter().any(|id| id == &cand.id) {
                    tried_ids.push(cand.id.clone());
                    return Some(cand.clone());
                }
            }
            None
        }
        ProxyFailoverResolver::Live(ctx) => {
            // 仅在 auto 选线池启用代理层热切；固定单线不擅自切走。
            let effective =
                effective_provider_selection(&ctx.app.data_root, &ctx.app.home_dir, &ctx.record)?;
            if effective.get("mode").and_then(Value::as_str) != Some("auto") {
                return None;
            }
            let use_cross_cli_rules = Provider::uses_cross_cli_smart_routing(&ctx.record)
                && Provider::has_custom_routing_rules_for(&ctx.app, &ctx.record);
            for _ in 0..8 {
                if use_cross_cli_rules {
                    let Ok(Some(plan)) = Provider::plan_smart_cross_cli_route(
                        &ctx.app,
                        &ctx.record,
                        &ctx.prompt,
                        tried_ids,
                        &[],
                    )
                    .await
                    else {
                        return None;
                    };
                    // 若用户自定义规则把其他 CLI（如 agy/codex）排在剩余 Claude 线路之前，
                    // 代理层让渡给轮次级中途续接切线，避免越权消耗中转站额度。
                    if plan.cli != "claude" {
                        return None;
                    }
                    if tried_ids.iter().any(|id| id == &plan.provider_id) {
                        return None;
                    }
                    tried_ids.push(plan.provider_id.clone());
                    if let Ok(Some(p)) = Provider::load_planned(&ctx.app, &ctx.record, &plan).await
                    {
                        if p.protocol == "claude" && p.cli_relay(ctx.app.public_port()).is_none() {
                            return Some(p);
                        }
                    }
                } else {
                    let Ok(Some(p)) = Provider::load_with_attempted(
                        &ctx.app,
                        &ctx.record,
                        Some(&ctx.prompt),
                        tried_ids,
                    )
                    .await
                    else {
                        return None;
                    };
                    if tried_ids.iter().any(|id| id == &p.id) {
                        return None;
                    }
                    tried_ids.push(p.id.clone());
                    if p.protocol == "claude" && p.cli_relay(ctx.app.public_port()).is_none() {
                        return Some(p);
                    }
                }
            }
            None
        }
    }
}

async fn publish_proxy_hot_switch(
    ctx: &ProxyFailoverContext,
    prev_provider_id: &str,
    prev_provider_name: &str,
    new_provider: &Provider,
    reason_code: &str,
) {
    let seq = ctx.switch_seq.fetch_add(1, Ordering::AcqRel) + 1;
    let switch_reason = format!("proxy_{reason_code}");
    {
        let mut guard = ctx.switch_outcome.lock().await;
        *guard = Some(ProxySwitchOutcome {
            prev_provider_id: prev_provider_id.to_owned(),
        });
    }
    let next_meta_routing = new_provider.smart_route.as_ref().map(|m| &m.routing);
    let mut switch_routing = json!({
        "source": "smart_switch",
        "evaluatorSource": "proxy_failover",
        "evaluatorModel": next_meta_routing
            .and_then(|r| r.get("evaluatorModel"))
            .cloned()
            .unwrap_or(Value::Null),
        "tier": next_meta_routing
            .and_then(|r| r.get("tier"))
            .cloned()
            .unwrap_or(Value::Null),
        "tierLabel": next_meta_routing
            .and_then(|r| r.get("tierLabel"))
            .cloned()
            .unwrap_or(Value::Null),
        "evalReason": "代理层单次请求 429/上游故障热切，本轮上下文与工具状态无损续接",
        "fallbackReason": Value::Null,
        "reasonCode": switch_reason,
        "prevProviderName": (!prev_provider_name.is_empty()).then_some(prev_provider_name),
        "latencyMs": Value::Null,
        "cacheLocked": false,
    });
    if let Some(summary) = next_meta_routing.and_then(|r| r.get("reasonSummary")) {
        switch_routing["reasonSummary"] = summary.clone();
    }
    let switch_auto_route = new_provider.auto_route_payload("switched", Some(switch_routing));

    let host = &ctx.app.native_chat;
    let mut state = ctx.session.lock().await;
    let Some(active) = state.active.as_mut().filter(|a| a.id == ctx.turn_id) else {
        return;
    };
    let next_attempt_no = match active.route.scope.get("attemptNo") {
        Some(V::Number(n)) if n.is_finite() && *n >= 1.0 => (*n as u32) + 1,
        _ => 2,
    };
    let prev_smart_tier = active.route.smart_tier.clone();
    let Ok(mut next_route) = host.route_attempt(
        &ctx.turn_id,
        next_attempt_no,
        &ctx.record,
        Some(new_provider),
    ) else {
        return;
    };
    if next_route.smart_tier.is_none() {
        next_route.smart_tier = prev_smart_tier;
    }
    let mut switched = next_route.event(&ctx.session_id, "switched", "none");
    multicc_core::quota_guard::set(&mut switched, "reasonCode", V::from(switch_reason.as_str()));
    active.route = next_route;
    let active_task_id = active.task.clone();
    host.publish(&ctx.session_id, active.attribute(switched), false);

    if let Some((payload, content)) = switch_auto_route {
        let note_client_msg_id = format!("auto-route-{}-proxy-{seq}", ctx.turn_id);
        let (note_row, auto_route_frame) = super::build_auto_route_artifacts(
            &ctx.turn_id,
            &note_client_msg_id,
            active_task_id.as_deref(),
            payload,
            content,
        );
        if let Err(error) = super::save_row(&mut state.stored, note_row).await {
            eprintln!(
                "[multicc-gateway] unable to persist proxy hot-switch auto_route note ({}): {error}",
                ctx.session_id
            );
        } else {
            let app_refresh = ctx.app.clone();
            tokio::spawn(async move {
                let _ = crate::app::air_routes::native::refresh_after_write(&app_refresh).await;
            });
        }
        if let Some(active) = state.active.as_ref().filter(|a| a.id == ctx.turn_id) {
            host.publish(&ctx.session_id, active.attribute(auto_route_frame), false);
        }
    }
    eprintln!(
        "[multicc-gateway] proxy hot-switch #{seq} for {}: {} -> {} ({})",
        ctx.session_id, prev_provider_id, new_provider.id, switch_reason
    );
}

fn keys(env: &Value) -> impl Iterator<Item = JsString> + '_ {
    ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"]
        .into_iter()
        .filter_map(|key| env[key].as_str())
        .filter(|secret| !secret.is_empty())
        .map(JsString::from_rust_str)
}

async fn forward(State(state): State<Arc<ProxyState>>, req: Request) -> Response {
    let base_provider = state.active_provider.read().await.clone();
    let (head, body) = req.into_parts();
    let (capability, path) = if base_provider.protocol == "codex" {
        let capability = head
            .headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .unwrap_or("");
        (capability, head.uri.path().trim_start_matches('/'))
    } else {
        let Some(route) = head
            .uri
            .path()
            .trim_start_matches('/')
            .split_once('/')
            .or_else(|| {
                (head.method == Method::HEAD)
                    .then_some((head.uri.path().trim_start_matches('/'), ""))
            })
        else {
            return StatusCode::NOT_FOUND.into_response();
        };
        route
    };
    if !timing_safe_equal_text(capability, &state.token) {
        return StatusCode::NOT_FOUND.into_response();
    }
    if head.method == Method::HEAD && path.is_empty() {
        return StatusCode::OK.into_response();
    }
    if !matches!(
        (base_provider.protocol, head.method.as_str(), path),
        ("claude", "POST", "v1/messages" | "v1/messages/count_tokens")
            | ("claude", "GET", "v1/models")
            | ("codex", "POST", "responses" | "sub/responses")
    ) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let mut stopped = state.stopped.clone();
    if *stopped.borrow() {
        return StatusCode::GONE.into_response();
    }
    let mut raw = match tokio::select! {
        _ = stopped.changed() => return StatusCode::GONE.into_response(),
        bytes = to_bytes(body, MAX_REQUEST) => bytes
    } {
        Ok(bytes) => match std::str::from_utf8(&bytes) {
            Ok(text) => text.to_owned(),
            Err(_) => return StatusCode::BAD_REQUEST.into_response(),
        },
        Err(_) => {
            return payload_too_large_response(
                format!(
                    "请求体超过本地代理最大读取上限（{}），无法安全转发；请压缩上下文或新建会话后重试。",
                    multicc_cpr::payload_prune::format_mib(MAX_REQUEST)
                ),
                None,
                None,
                MAX_REQUEST,
            );
        }
    };
    let mut body: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
    let prune_protocol = match (base_provider.protocol, head.method.as_str(), path) {
        ("codex", "POST", "responses" | "sub/responses") => {
            Some(multicc_cpr::payload_prune::Protocol::CodexResponses)
        }
        ("claude", "POST", "v1/messages" | "v1/messages/count_tokens") => {
            Some(multicc_cpr::payload_prune::Protocol::ClaudeMessages)
        }
        _ => None,
    };
    let proxy_prune_policy = multicc_cpr::payload_prune::PrunePolicy::local_proxy();
    let incoming_raw_len = raw.len();
    if let Some(proto) = prune_protocol {
        if let Some(report) = multicc_cpr::payload_prune::prune_parsed_if_needed(
            proto,
            &mut body,
            &mut raw,
            proxy_prune_policy,
        ) {
            eprintln!(
                "[multicc-gateway] pruned {} old tool image(s) ({} entry/entries, {} kept) from {} request ({}): {} -> {}",
                report.pruned_images,
                report.pruned_entries,
                report.kept_images,
                base_provider.protocol,
                state.session,
                multicc_cpr::payload_prune::format_mib(report.before_bytes),
                multicc_cpr::payload_prune::format_mib(report.after_bytes),
            );
        }
        if raw.len() > proxy_prune_policy.max_forward_bytes {
            return payload_too_large_response(
                format!(
                    "请求体过大（原始 {}，裁剪旧工具图片后仍为 {}，超过本地代理上限 {}）。文本上下文或单条工具输出过长，请压缩上下文后重试。",
                    multicc_cpr::payload_prune::format_mib(incoming_raw_len),
                    multicc_cpr::payload_prune::format_mib(raw.len()),
                    multicc_cpr::payload_prune::format_mib(proxy_prune_policy.max_forward_bytes),
                ),
                Some(incoming_raw_len),
                Some(raw.len()),
                proxy_prune_policy.max_forward_bytes,
            );
        }
    }
    let mut is_subagent = false;
    let mut role = "main".to_owned();
    let mut agent_role = String::new();
    let mut route_name = "main".to_owned();
    let mut api_path = format!("/{path}");
    let mut model = body["model"].as_str().unwrap_or("").to_owned();

    if base_provider.protocol == "claude" {
        if let Some(encoded) = model
            .strip_prefix("cpr:")
            .or_else(|| model.strip_prefix("ccfw:"))
        {
            if let Some((sub_id, sub_model)) = encoded.split_once(':') {
                let (sub_id, sub_model) = (sub_id.trim(), sub_model.trim());
                if let Some(sub) = base_provider
                    .subagent
                    .as_deref()
                    .filter(|sub| sub.id == sub_id && !sub_model.is_empty())
                {
                    let wire_model = resolve_claude_subagent_model(&sub.env, sub_model);
                    if let Some(obj) = body.as_object_mut() {
                        obj.insert("model".into(), json!(wire_model));
                        raw = body.to_string();
                    }
                    model = wire_model;
                    is_subagent = true;
                    role = "sub".to_owned();
                    agent_role = "default".to_owned();
                    route_name = "default".to_owned();
                }
            }
        }
    } else if base_provider.protocol == "codex" && path == "sub/responses" {
        api_path = "/responses".to_owned();
        if base_provider.subagent.is_some() {
            is_subagent = true;
            role = "sub".to_owned();
            agent_role = "default".to_owned();
            route_name = "default".to_owned();
        }
    }

    let resolver = state.failover_resolver.read().await.clone();
    let failover_enabled = resolver.is_some()
        && !is_subagent
        && base_provider.protocol == "claude"
        && head.method == Method::POST
        && path == "v1/messages";
    let headers = head
        .headers
        .iter()
        .filter_map(|(name, value)| value.to_str().ok().map(|value| (name.as_str(), value)))
        .collect::<std::collections::BTreeMap<_, _>>();
    let query = head
        .uri
        .query()
        .map_or_else(String::new, |query| format!("?{query}"));
    let is_stream = body["stream"] == true;
    let was_hot_switched = !is_subagent
        && base_provider.protocol == "claude"
        && state.hot_switched.load(Ordering::Acquire);
    let original_provider_id = base_provider.id.clone();
    let original_provider_name = base_provider.name.clone();
    let original_model = model.clone();
    let original_body = body.clone();
    let mut current_provider = base_provider;
    let mut current_model = model;
    let mut current_body = body;
    let mut current_raw = raw;
    if was_hot_switched && head.method == Method::POST && path == "v1/messages" {
        let mapped_model = resolved_proxy_claude_model(&current_provider, &original_model);
        if !mapped_model.is_empty() && mapped_model != current_model {
            if let Some(obj) = current_body.as_object_mut() {
                obj.insert("model".into(), json!(mapped_model));
                current_raw = current_body.to_string();
            }
            current_model = mapped_model;
        }
    }
    let mut tried_ids = vec![current_provider.id.clone()];
    let mut hop: usize = 0;
    let mut stripped_thinking_for_hop = false;
    let mut pruned_on_upstream_413 = false;
    let mut last_fault_reason = String::from("rate_limit");

    loop {
        let (
            selected_provider,
            selected_provider_id,
            selected_provider_name,
            selected_codex_credential,
            selected_claude_official_token,
        ) = if is_subagent {
            let sub = current_provider
                .subagent
                .as_deref()
                .expect("subagent checked above");
            (
                &sub.provider,
                sub.id.clone(),
                sub.name.clone(),
                sub.codex_credential.as_ref(),
                sub.claude_official_token.as_deref(),
            )
        } else {
            (
                &current_provider.provider,
                current_provider.id.clone(),
                current_provider.name.clone(),
                current_provider.codex_credential.as_ref(),
                current_provider.claude_official_token.as_deref(),
            )
        };

        let route = plan::Route {
            protocol: current_provider.protocol.into(),
            provider_id: selected_provider_id.clone(),
            main_provider_id: current_provider.id.clone(),
            session_id: state.session.clone(),
            role: role.clone(),
            agent_role: agent_role.clone(),
            route_name: route_name.clone(),
            model: current_model.clone(),
            api_path: api_path.clone(),
            query: query.clone(),
            is_stream,
        };
        let mut plan_input = json!({"route":route,"provider":selected_provider,
            "body":current_raw,"headers":headers,"method":head.method.as_str(),"codexCredential":selected_codex_credential});
        if let Some(token) = selected_claude_official_token {
            plan_input["officialViaProxy"] = json!(true);
            plan_input["officialProviderId"] = json!(selected_provider_id);
            plan_input["officialToken"] = json!(token);
            #[cfg(test)]
            let base_override = current_provider
                .official_base_url
                .clone()
                .or_else(claude_official_base_url);
            #[cfg(not(test))]
            let base_override = claude_official_base_url();
            if let Some(base) = base_override {
                plan_input["officialBaseUrl"] = json!(base);
            }
        }
        let planned = match plan::prepare(plan_input) {
            Ok(plan) => plan,
            Err(error) => return upstream_error(error),
        };
        let exchange = match Exchange::new(planned["plan"].to_string()) {
            Ok(exchange) => exchange,
            Err(error) => return upstream_error(error),
        };
        let opened = match tokio::select! {
            _ = stopped.changed() => return StatusCode::GONE.into_response(),
            result = exchange.open() => result,
        } {
            Ok(value) => value,
            Err(error) => {
                let analysis = multicc_core::route_health::record_failure(
                    Some(&current_provider.data_root),
                    &multicc_core::route_health::FaultReport {
                        cli: current_provider.protocol.to_string(),
                        provider_id: selected_provider_id.clone(),
                        provider_name: Some(selected_provider_name.clone()),
                        model: (!current_model.is_empty())
                            .then(|| current_model.clone())
                            .or_else(|| current_provider.model.clone()),
                        message: Some(error.clone()),
                        ..Default::default()
                    },
                    auth_runtime::now_ms(),
                );
                if failover_enabled && hop < MAX_PROXY_FAILOVER_HOPS {
                    if let Some(res) = resolver.as_ref() {
                        if let Some(next_p) =
                            pick_next_proxy_claude_provider(res, &mut tried_ids).await
                        {
                            last_fault_reason = analysis.kind.as_str().to_owned();
                            let next_model = resolved_proxy_claude_model(&next_p, &original_model);
                            current_body = original_body.clone();
                            if let Some(obj) = current_body.as_object_mut() {
                                obj.insert("model".into(), json!(next_model));
                                current_raw = current_body.to_string();
                            }
                            current_model = next_model;
                            current_provider = next_p;
                            stripped_thinking_for_hop = false;
                            hop += 1;
                            continue;
                        }
                    }
                }
                state.fault_recorded.store(true, Ordering::Release);
                return upstream_error(error);
            }
        };
        let status = opened["status"]
            .as_u64()
            .and_then(|n| u16::try_from(n).ok())
            .and_then(|n| StatusCode::from_u16(n).ok())
            .unwrap_or(StatusCode::BAD_GATEWAY);
        if status.is_redirection() {
            return upstream_error("UPSTREAM_REDIRECT_REFUSED".into());
        }
        if opened["headers"]["content-encoding"]
            .as_str()
            .is_some_and(|value| !value.eq_ignore_ascii_case("identity"))
        {
            if status.as_u16() >= 400 {
                state.fault_recorded.store(true, Ordering::Release);
                multicc_core::route_health::record_failure(
                    Some(&current_provider.data_root),
                    &multicc_core::route_health::FaultReport {
                        cli: current_provider.protocol.to_string(),
                        provider_id: selected_provider_id.clone(),
                        provider_name: Some(selected_provider_name.clone()),
                        model: (!current_model.is_empty())
                            .then(|| current_model.clone())
                            .or_else(|| current_provider.model.clone()),
                        http_status: Some(status.as_u16()),
                        message: Some(format!("HTTP {}", status.as_u16())),
                        ..Default::default()
                    },
                    auth_runtime::now_ms(),
                );
            }
            return upstream_error("UPSTREAM_ENCODING_UNSUPPORTED".into());
        }
        let secrets = normalize_secrets(current_provider.secrets());
        let mut prefetched: Option<Vec<u8>> = None;
        if status.as_u16() >= 400 {
            let error_body = match tokio::select! {
                _ = stopped.changed() => return StatusCode::GONE.into_response(),
                result = exchange.error_body() => result,
            } {
                Ok(body) => body,
                Err(error) => {
                    let analysis = multicc_core::route_health::record_failure(
                        Some(&current_provider.data_root),
                        &multicc_core::route_health::FaultReport {
                            cli: current_provider.protocol.to_string(),
                            provider_id: selected_provider_id.clone(),
                            provider_name: Some(selected_provider_name.clone()),
                            model: (!current_model.is_empty())
                                .then(|| current_model.clone())
                                .or_else(|| current_provider.model.clone()),
                            http_status: Some(status.as_u16()),
                            message: Some(format!("HTTP {}: {error}", status.as_u16())),
                            ..Default::default()
                        },
                        auth_runtime::now_ms(),
                    );
                    if failover_enabled
                        && hop < MAX_PROXY_FAILOVER_HOPS
                        && should_proxy_failover(status, analysis.kind)
                    {
                        if let Some(res) = resolver.as_ref() {
                            if let Some(next_p) =
                                pick_next_proxy_claude_provider(res, &mut tried_ids).await
                            {
                                last_fault_reason = analysis.kind.as_str().to_owned();
                                let next_model =
                                    resolved_proxy_claude_model(&next_p, &original_model);
                                current_body = original_body.clone();
                                if let Some(obj) = current_body.as_object_mut() {
                                    obj.insert("model".into(), json!(next_model));
                                    current_raw = current_body.to_string();
                                }
                                current_model = next_model;
                                current_provider = next_p;
                                stripped_thinking_for_hop = false;
                                hop += 1;
                                continue;
                            }
                        }
                    }
                    state.fault_recorded.store(true, Ordering::Release);
                    return upstream_error(error);
                }
            };
            let (err_code, err_snippet) = extract_error_snippet(&error_body.data, &secrets);
            if status == StatusCode::PAYLOAD_TOO_LARGE && !pruned_on_upstream_413 {
                if let Some(proto) = prune_protocol {
                    if let Some(report) = multicc_cpr::payload_prune::prune_value_for_upstream_413(
                        proto,
                        &mut current_body,
                        &mut current_raw,
                    ) {
                        eprintln!(
                            "[multicc-gateway] upstream returned 413 for {} ({}); pruned {} tool image(s) ({} -> {}) and retrying once",
                            current_provider.protocol,
                            state.session,
                            report.pruned_images,
                            multicc_cpr::payload_prune::format_mib(report.before_bytes),
                            multicc_cpr::payload_prune::format_mib(report.after_bytes),
                        );
                        pruned_on_upstream_413 = true;
                        continue;
                    }
                }
            }
            if failover_enabled
                && (hop > 0 || was_hot_switched)
                && status == StatusCode::BAD_REQUEST
                && !stripped_thinking_for_hop
                && is_thinking_signature_error(err_snippet.as_deref())
                && strip_anthropic_thinking_from_body(&mut current_body)
            {
                current_raw = current_body.to_string();
                stripped_thinking_for_hop = true;
                continue;
            }
            let message = match err_snippet {
                Some(snippet) => format!("HTTP {}: {snippet}", status.as_u16()),
                None => format!("HTTP {}", status.as_u16()),
            };
            let analysis = multicc_core::route_health::record_failure(
                Some(&current_provider.data_root),
                &multicc_core::route_health::FaultReport {
                    cli: current_provider.protocol.to_string(),
                    provider_id: selected_provider_id.clone(),
                    provider_name: Some(selected_provider_name.clone()),
                    model: (!current_model.is_empty())
                        .then(|| current_model.clone())
                        .or_else(|| current_provider.model.clone()),
                    http_status: Some(status.as_u16()),
                    code: err_code,
                    message: Some(message),
                    ..Default::default()
                },
                auth_runtime::now_ms(),
            );
            if failover_enabled
                && hop < MAX_PROXY_FAILOVER_HOPS
                && should_proxy_failover(status, analysis.kind)
            {
                if let Some(res) = resolver.as_ref() {
                    if let Some(next_p) = pick_next_proxy_claude_provider(res, &mut tried_ids).await
                    {
                        last_fault_reason = analysis.kind.as_str().to_owned();
                        let next_model = resolved_proxy_claude_model(&next_p, &original_model);
                        current_body = original_body.clone();
                        if let Some(obj) = current_body.as_object_mut() {
                            obj.insert("model".into(), json!(next_model));
                            current_raw = current_body.to_string();
                        }
                        current_model = next_model;
                        current_provider = next_p;
                        stripped_thinking_for_hop = false;
                        hop += 1;
                        continue;
                    }
                }
            }
            state.fault_recorded.store(true, Ordering::Release);
            if error_body.complete {
                let mut decoder = Utf8Decoder::default();
                let mut redactor = StreamRedactor::new(current_provider.secrets());
                let mut text = decoder.feed(&error_body.data);
                text.push_str(&decoder.finish());
                let mut output = redactor.push(&JsString::from_rust_str(&text));
                output.push(&redactor.flush());
                let mut response = (status, Body::from(output.to_string_lossy())).into_response();
                copy_sanitized_headers(&opened["headers"], &secrets, response.headers_mut());
                return response;
            }
            prefetched = Some(error_body.data);
        } else if status.is_success() {
            multicc_core::route_health::record_success(
                Some(&current_provider.data_root),
                current_provider.protocol,
                &selected_provider_id,
                (!current_model.is_empty())
                    .then_some(current_model.as_str())
                    .or(current_provider.model.as_deref()),
                auth_runtime::now_ms(),
            );
            if hop > 0 {
                // 本轮后续请求直接走新健康线路，避免反复撞上冷却中的旧线路。
                *state.active_provider.write().await = current_provider.clone();
                state.hot_switched.store(true, Ordering::Release);
                state.fault_recorded.store(false, Ordering::Release);
                if let Some(ProxyFailoverResolver::Live(ctx)) = resolver.as_ref() {
                    publish_proxy_hot_switch(
                        ctx,
                        &original_provider_id,
                        &original_provider_name,
                        &current_provider,
                        &last_fault_reason,
                    )
                    .await;
                }
            }
        }
        let source = ProviderBody {
            exchange,
            stopped,
            idle_timeout: Duration::from_millis(current_provider.stream_idle_timeout_ms()),
            decoder: Utf8Decoder::default(),
            redactor: StreamRedactor::new(current_provider.secrets()),
            prefetched,
            done: false,
        };
        let mut response = (
            status,
            Body::from_stream(stream::unfold(source, ProviderBody::next)),
        )
            .into_response();
        copy_sanitized_headers(&opened["headers"], &secrets, response.headers_mut());
        return response;
    }
}

struct ProviderBody {
    exchange: Exchange,
    stopped: watch::Receiver<bool>,
    idle_timeout: Duration,
    decoder: Utf8Decoder,
    redactor: StreamRedactor,
    prefetched: Option<Vec<u8>>,
    done: bool,
}

impl ProviderBody {
    async fn next(mut self) -> Option<(io::Result<Bytes>, Self)> {
        if self.done || *self.stopped.borrow() {
            return None;
        }
        loop {
            if let Some(first) = self.prefetched.take() {
                let text = self.decoder.feed(&first);
                let output = self.redactor.push(&JsString::from_rust_str(&text));
                if !output.is_empty() {
                    return Some((Ok(Bytes::from(output.to_string_lossy())), self));
                }
                continue;
            }
            let chunk = match tokio::select! {
                _ = self.stopped.changed() => return None,
                result = tokio::time::timeout(self.idle_timeout, self.exchange.read()) => result
                    .unwrap_or_else(|_| Err("UPSTREAM_IDLE_TIMEOUT".into())),
            } {
                Ok(chunk) => chunk,
                Err(error) => {
                    self.done = true;
                    return Some((Err(io::Error::other(error)), self));
                }
            };
            let mut text = self.decoder.feed(&chunk.data);
            self.done = chunk.meta["done"] == true;
            if self.done {
                text.push_str(&self.decoder.finish());
            }
            let mut output = self.redactor.push(&JsString::from_rust_str(&text));
            if self.done {
                output.push(&self.redactor.flush());
            }
            if !output.is_empty() {
                return Some((Ok(Bytes::from(output.to_string_lossy())), self));
            }
            if self.done {
                return None;
            }
        }
    }
}

fn copy_sanitized_headers(headers: &Value, secrets: &Secrets, dest: &mut axum::http::HeaderMap) {
    if let Some(headers) = headers.as_object() {
        for (name, value) in headers
            .iter()
            .filter(|(name, _)| !matches!(name.as_str(), "content-encoding" | "location"))
        {
            let value = sanitized_header(value, secrets);
            if let (Ok(name), Some(value)) = (HeaderName::from_bytes(name.as_bytes()), value) {
                dest.insert(name, value);
            }
        }
    }
}

fn extract_error_snippet(raw: &[u8], secrets: &Secrets) -> (Option<String>, Option<String>) {
    if raw.is_empty() {
        return (None, None);
    }
    let parsed = serde_json::from_slice::<Value>(raw).ok();
    let code = parsed.as_ref().and_then(|value| {
        let field = value.pointer("/error/code").or_else(|| value.get("code"))?;
        match field {
            Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        }
    });
    let message = parsed
        .as_ref()
        .and_then(|value| {
            value
                .pointer("/error/message")
                .and_then(Value::as_str)
                .or_else(|| value.get("message").and_then(Value::as_str))
                .or_else(|| value.get("error").and_then(Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        })
        .or_else(|| {
            let text = String::from_utf8_lossy(&raw[..raw.len().min(2048)]);
            let trimmed = text.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        })
        .map(|text| {
            let parts = redact_fragments(vec![JsString::from_rust_str(&text)], secrets);
            let redacted = parts.first().map(JsString::to_string_lossy).unwrap_or(text);
            let mut truncated: String = redacted.chars().take(512).collect();
            if redacted.chars().count() > 512 {
                truncated.push_str("...");
            }
            truncated
        });
    (code, message)
}

impl Drop for ProviderBody {
    fn drop(&mut self) {
        self.exchange.abort();
    }
}

fn sanitized_header(value: &Value, secrets: &Secrets) -> Option<HeaderValue> {
    let parts = redact_fragments(vec![JsString::from_rust_str(value.as_str()?)], secrets);
    HeaderValue::from_str(&parts.first()?.to_string_lossy()).ok()
}

fn payload_too_large_response(
    message: String,
    before_bytes: Option<usize>,
    after_bytes: Option<usize>,
    max_bytes: usize,
) -> Response {
    (
        StatusCode::PAYLOAD_TOO_LARGE,
        axum::Json(multicc_cpr::payload_prune::payload_too_large_body(
            message,
            before_bytes,
            after_bytes,
            max_bytes,
        )),
    )
        .into_response()
}

fn upstream_error(message: String) -> Response {
    (
        StatusCode::BAD_GATEWAY,
        axum::Json(json!({
            "type":"error","error":{"type":"api_error","message":message}
        })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_idle_timeout_ms_per_provider_record() {
        // 缺失回默认 90 秒。
        assert_eq!(stream_idle_timeout_ms_of(&json!({"id": "x"})), 90_000);
        assert_eq!(
            stream_idle_timeout_ms_of(&json!({"settingsConfig": {}})),
            90_000
        );
        // 对象形态放宽到 240 秒（Web2API 线路）。
        assert_eq!(
            stream_idle_timeout_ms_of(&json!({"settingsConfig": {"streamIdleTimeoutMs": 240000}})),
            240_000
        );
        // JSON 字符串形态同样认。
        assert_eq!(
            stream_idle_timeout_ms_of(
                &json!({"settingsConfig": "{\"streamIdleTimeoutMs\":240000}"})
            ),
            240_000
        );
        // 钳制到 10 秒–600 秒；0 和负数回默认。
        assert_eq!(
            stream_idle_timeout_ms_of(&json!({"settingsConfig": {"streamIdleTimeoutMs": 1000}})),
            10_000
        );
        assert_eq!(
            stream_idle_timeout_ms_of(
                &json!({"settingsConfig": {"streamIdleTimeoutMs": 99999999}})
            ),
            600_000
        );
        assert_eq!(
            stream_idle_timeout_ms_of(&json!({"settingsConfig": {"streamIdleTimeoutMs": 0}})),
            90_000
        );
        assert_eq!(
            stream_idle_timeout_ms_of(&json!({"settingsConfig": {"streamIdleTimeoutMs": -5}})),
            90_000
        );
    }

    #[test]
    fn native_line_target_carries_the_auto_candidate_model() {
        let record = js::from_serde(&json!({
            "id": "task-cc",
            "cli": "commandcode",
            "model": null,
            "providerSelection": {
                "version": 1,
                "mode": "auto",
                "candidates": [
                    {"providerId":"claude-provider","model":"fable","cli":"claude-exp","enabled":true},
                    {"providerId":"commandcode-native:commandcode","model":"deepseek/deepseek-v4.1-flash","cli":"commandcode","enabled":true},
                    {"providerId":"commandcode-native:commandcode","model":"ignored","cli":"commandcode","enabled":false}
                ]
            }
        }));
        assert_eq!(
            Provider::native_line_target(&record, "commandcode"),
            Some((
                "commandcode-native:commandcode".to_owned(),
                Some("deepseek/deepseek-v4.1-flash".to_owned()),
            ))
        );
    }

    #[test]
    fn native_line_target_prefers_the_candidate_model_in_auto_mode() {
        // The retired implementation used `candidate.model || provider.model`:
        // a stale session model must not override what the pool selected.
        let stale = js::from_serde(&json!({
            "cli": "commandcode",
            "model": "stale/old-model",
            "providerSelection": {"mode":"auto","candidates":[
                {"providerId":"commandcode-native:commandcode","model":"deepseek/deepseek-v4.1-flash","cli":"commandcode","enabled":true}
            ]}
        }));
        assert_eq!(
            Provider::native_line_target(&stale, "commandcode").map(|(_, model)| model),
            Some(Some("deepseek/deepseek-v4.1-flash".to_owned()))
        );
        // A candidate without a model falls back to the session model.
        let bare = js::from_serde(&json!({
            "cli": "commandcode",
            "model": "deepseek/deepseek-v4.1-flash-fast",
            "providerSelection": {"mode":"auto","candidates":[
                {"providerId":"commandcode-native:commandcode","cli":"commandcode","enabled":true}
            ]}
        }));
        assert_eq!(
            Provider::native_line_target(&bare, "commandcode").map(|(_, model)| model),
            Some(Some("deepseek/deepseek-v4.1-flash-fast".to_owned()))
        );
        // A pinned native line uses the session model.
        let pinned = js::from_serde(&json!({
            "cli": "commandcode",
            "provider": "commandcode-native:commandcode",
            "model": "deepseek/deepseek-v4.1-flash"
        }));
        assert_eq!(
            Provider::native_line_target(&pinned, "commandcode"),
            Some((
                "commandcode-native:commandcode".to_owned(),
                Some("deepseek/deepseek-v4.1-flash".to_owned()),
            ))
        );
    }

    #[tokio::test]
    async fn load_vendor_carries_the_native_candidate_model() {
        let dir =
            std::env::temp_dir().join(format!("multicc-native-line-{}", auth_runtime::now_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        let record = js::from_serde(&json!({
            "id": "task-cc",
            "cli": "commandcode",
            "model": null,
            "providerSelection": {
                "mode": "auto",
                "candidates": [
                    {"providerId":"commandcode-native:commandcode","model":"deepseek/deepseek-v4.1-flash","cli":"commandcode","enabled":true}
                ]
            }
        }));
        let provider = Provider::load_vendor(&dir, &dir, &record)
            .await
            .unwrap()
            .expect("native provider");
        assert_eq!(provider.id, "commandcode-native:commandcode");
        assert_eq!(
            provider.model.as_deref(),
            Some("deepseek/deepseek-v4.1-flash")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn native_line_target_ignores_fixed_byok_and_other_cli_candidates() {
        let fixed = js::from_serde(&json!({
            "cli": "commandcode",
            "provider": "some-byok-id",
            "providerSelection": {"mode":"auto","candidates":[]}
        }));
        assert!(Provider::native_line_target(&fixed, "commandcode").is_none());
        let foreign = js::from_serde(&json!({
            "cli": "commandcode",
            "model": null,
            "providerSelection": {"mode":"auto","candidates":[
                {"providerId":"claude-a","model":"fable","cli":"claude-exp","enabled":true}
            ]}
        }));
        assert!(Provider::native_line_target(&foreign, "commandcode").is_none());
    }

    #[tokio::test]
    async fn load_codex_exp_resolves_codex_provider_and_name() {
        let dir = std::env::temp_dir().join(format!(
            "multicc-codex-provider-test-{}",
            auth_runtime::now_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("providers.json"),
            json!([
                {
                    "id": "prov-codex-1",
                    "appType": "codex",
                    "apiFormat": "openai_responses",
                    "name": "Codex 账号 · 测试",
                    "settingsConfig": {
                        "auth": { "OPENAI_API_KEY": "sk-test-123" },
                        "config": "model = \"gpt-6.2-sol\"\nmodel_provider = \"custom\"\n[model_providers.custom]\nname = \"custom\"\nbase_url = \"https://example.com/codex-proxy/a\"\nenv_key = \"OPENAI_API_KEY\"\nwire_api = \"responses\"\n"
                    }
                }
            ])
            .to_string(),
        )
        .unwrap();

        let record = js::from_serde(&json!({
            "id": "task-1",
            "cli": "codex-exp",
            "model": "gpt-6.2-sol",
            "provider": "prov-codex-1"
        }));
        let loaded = Provider::load_codex(&dir, &dir, &record)
            .await
            .unwrap()
            .expect("codex provider");
        assert_eq!(loaded.id, "prov-codex-1");
        assert_eq!(loaded.name, "Codex 账号 · 测试");
        assert_eq!(loaded.protocol, "codex");
        assert_eq!(
            resolve_provider_name(&dir, "prov-codex-1").as_deref(),
            Some("Codex 账号 · 测试")
        );
        assert_eq!(
            resolve_provider_name(&dir, "codex-official").as_deref(),
            Some("同 Codex 终端")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn load_codex_resolves_named_official_accounts_without_stored_providers() {
        let dir =
            std::env::temp_dir().join(random_id::prefixed_id("multicc-codex-account").unwrap());
        let main_id = "0123456789abcdef";
        let sub_id = "fedcba9876543210";
        for (id, label) in [(main_id, "main"), (sub_id, "worker")] {
            let auth_file = multicc_core::account_subscription::codex_auth_file(&dir, id);
            let account_dir = auth_file.parent().unwrap();
            std::fs::create_dir_all(account_dir).unwrap();
            std::fs::write(
                account_dir.join("account.json"),
                json!({"label": label}).to_string(),
            )
            .unwrap();
            std::fs::write(
                auth_file,
                json!({"tokens": {
                    "access_token": format!("fixture-token-{label}"),
                    "account_id": format!("fixture-account-{label}")
                }})
                .to_string(),
            )
            .unwrap();
        }
        let main = format!("codex-official-{main_id}");
        let worker = format!("codex-official-{sub_id}");
        let fixed = js::from_serde(&json!({
            "cli": "codex",
            "provider": main,
            "model": "gpt-6.2-sol",
            "subagent": {"providerId": worker, "model": "gpt-6.2-sol"}
        }));
        let loaded = Provider::load_codex(&dir, &dir, &fixed)
            .await
            .unwrap()
            .expect("named official Codex account");
        assert_eq!(loaded.id, main);
        assert_eq!(loaded.name, "Codex 账号 · main");
        let credential = loaded.codex_credential.as_ref().unwrap();
        assert_eq!(credential["accessToken"], "fixture-token-main");
        assert_eq!(credential["accountId"], "fixture-account-main");
        let subagent = loaded.subagent.as_ref().unwrap();
        assert_eq!(subagent.id, worker);
        let credential = subagent.codex_credential.as_ref().unwrap();
        assert_eq!(credential["accessToken"], "fixture-token-worker");
        assert_eq!(credential["accountId"], "fixture-account-worker");

        let auto = js::from_serde(&json!({
            "cli": "codex",
            "providerSelection": {"mode": "auto", "candidates": [
                {"providerId": "codex-official-0000000000000000", "cli": "codex"},
                {"providerId": main, "model": "gpt-6.2-sol", "cli": "codex"}
            ]}
        }));
        let loaded = Provider::load_codex(&dir, &dir, &auto)
            .await
            .unwrap()
            .expect("existing Auto Provider candidate");
        assert_eq!(loaded.id, main);
        assert_eq!(loaded.model.as_deref(), Some("gpt-6.2-sol"));

        let alias = js::from_serde(&json!({"cli": "codex", "provider": "codex-official"}));
        assert!(Provider::load_codex(&dir, &dir, &alias)
            .await
            .unwrap()
            .is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn selection_accepts_mixed_cli_auto_preset_and_filters_to_claude_candidates() {
        let record = js::from_serde(&json!({
            "id": "task-auto",
            "cli": "claude",
            "providerSelection": {
                "version": 1,
                "mode": "auto",
                "protocol": "anthropic",
                "cliSwitch": true,
                "maxAttempts": 16,
                "sticky": true,
                "routing": { "provider": "smart", "tiering": "intelligence" },
                "candidates": [
                    { "providerId": "claude-a", "cli": "claude", "priority": 1, "autoModel": true },
                    { "providerId": "codex-official", "cli": "codex-exp", "priority": 2, "autoModel": true },
                    { "providerId": "opencode-native:opencode", "cli": "opencode", "priority": 3, "autoModel": true },
                    { "providerId": "claude-b", "cli": "claude-exp", "priority": 4, "autoModel": true }
                ]
            }
        }));
        let normalized = selection(&record)
            .expect("mixed-cli auto selection should succeed")
            .expect("some selection");
        let ids: Vec<&str> = normalized["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|c| c["providerId"].as_str())
            .collect();
        assert_eq!(ids, vec!["claude-a", "claude-b"]);
        assert_eq!(normalized["routing"]["provider"], "smart");
    }

    #[tokio::test]
    async fn claude_and_codex_proxies_dispatch_subagent_requests_to_separate_provider() {
        use axum::{extract::State as AxumState, http::HeaderMap, routing::post};
        use std::sync::Mutex;

        type Log = Arc<Mutex<Vec<(String, String, Value)>>>;

        async fn record_handler(
            AxumState((tag, log)): AxumState<(String, Log)>,
            headers: HeaderMap,
            body: Bytes,
        ) -> Response {
            let auth = headers
                .get("authorization")
                .or_else(|| headers.get("x-api-key"))
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned();
            let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            log.lock().unwrap().push((tag.clone(), auth, parsed));
            (
                StatusCode::OK,
                [("content-type", "application/json")],
                json!({"ok": true, "upstream": tag}).to_string(),
            )
                .into_response()
        }

        async fn spawn_mock(tag: &str, log: Log) -> (String, JoinHandle<()>) {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = format!("http://{}", listener.local_addr().unwrap());
            let app = Router::new()
                .route("/v1/messages", post(record_handler))
                .route("/responses", post(record_handler))
                .with_state((tag.to_owned(), log));
            let handle = tokio::spawn(async move {
                let _ = axum::serve(listener, app).await;
            });
            (addr, handle)
        }

        let log: Log = Arc::new(Mutex::new(Vec::new()));
        let (main_claude_url, _h1) = spawn_mock("main-claude", log.clone()).await;
        let (sub_claude_url, _h2) = spawn_mock("sub-claude", log.clone()).await;
        let (main_codex_url, _h3) = spawn_mock("main-codex", log.clone()).await;
        let (sub_codex_url, _h4) = spawn_mock("sub-codex", log.clone()).await;

        let dir = std::env::temp_dir().join(format!(
            "multicc-subagent-proxy-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("providers.json"),
            json!([
                {
                    "id": "claude-main",
                    "appType": "claude",
                    "apiFormat": "anthropic",
                    "name": "Main Claude",
                    "settingsConfig": {
                        "env": {
                            "ANTHROPIC_BASE_URL": main_claude_url,
                            "ANTHROPIC_AUTH_TOKEN": "sk-main-claude",
                            "ANTHROPIC_MODEL": "claude-main-model"
                        }
                    }
                },
                {
                    "id": "claude-sub",
                    "appType": "claude",
                    "apiFormat": "anthropic",
                    "name": "Sub Claude",
                    "settingsConfig": {
                        "env": {
                            "ANTHROPIC_BASE_URL": sub_claude_url,
                            "ANTHROPIC_AUTH_TOKEN": "sk-sub-claude",
                            "ANTHROPIC_DEFAULT_OPUS_MODEL": "glm-sub-opus"
                        }
                    }
                },
                {
                    "id": "codex-main",
                    "appType": "codex",
                    "apiFormat": "openai_responses",
                    "name": "Main Codex",
                    "settingsConfig": {
                        "auth": { "OPENAI_API_KEY": "sk-main-codex" },
                        "config": format!("model = \"gpt-main\"\nmodel_provider = \"custom\"\n[model_providers.custom]\nname = \"custom\"\nbase_url = \"{main_codex_url}\"\nenv_key = \"OPENAI_API_KEY\"\nwire_api = \"responses\"\n")
                    }
                },
                {
                    "id": "codex-sub",
                    "appType": "codex",
                    "apiFormat": "openai_responses",
                    "name": "Sub Codex",
                    "settingsConfig": {
                        "auth": { "OPENAI_API_KEY": "sk-sub-codex" },
                        "config": format!("model = \"gpt-sub\"\nmodel_provider = \"custom\"\n[model_providers.custom]\nname = \"custom\"\nbase_url = \"{sub_codex_url}\"\nenv_key = \"OPENAI_API_KEY\"\nwire_api = \"responses\"\n")
                    }
                }
            ])
            .to_string(),
        )
        .unwrap();

        let client = reqwest::Client::new();

        // 1) Claude main + separate subagent provider
        let claude_record = js::from_serde(&json!({
            "id": "sess-c",
            "cli": "claude",
            "provider": "claude-main",
            "model": "claude-main-model",
            "subagent": { "providerId": "claude-sub", "model": "opus" }
        }));
        let mut claude_provider = Provider::load_fixed(&dir, &dir, &claude_record)
            .await
            .unwrap()
            .unwrap();
        claude_provider.subagent = Provider::load_claude_subagent(&dir, &dir, &claude_record).await;
        assert_eq!(
            claude_provider.subagent.as_ref().map(|s| s.model.as_str()),
            Some("glm-sub-opus")
        );
        let mut launch = LaunchInput::default();
        let _claude_proxy = claude_provider.open(&mut launch, "sess-c").await.unwrap();
        assert_eq!(
            launch.env["CLAUDE_CODE_SUBAGENT_MODEL"],
            json!("cpr:claude-sub:glm-sub-opus")
        );
        let base_url = launch.env["ANTHROPIC_BASE_URL"]
            .as_str()
            .unwrap()
            .to_owned();
        let token = launch.env["ANTHROPIC_AUTH_TOKEN"]
            .as_str()
            .unwrap()
            .to_owned();

        let r1 = client
            .post(format!("{base_url}/v1/messages"))
            .header("x-api-key", &token)
            .json(&json!({"model": "claude-main-model", "messages": []}))
            .send()
            .await
            .unwrap();
        assert_eq!(r1.status(), 200);
        let r2 = client
            .post(format!("{base_url}/v1/messages"))
            .header("x-api-key", &token)
            .json(&json!({"model": "cpr:claude-sub:glm-sub-opus", "messages": []}))
            .send()
            .await
            .unwrap();
        assert_eq!(r2.status(), 200);

        // 2) Codex main + separate subagent provider
        let codex_record = js::from_serde(&json!({
            "id": "sess-x",
            "cli": "codex-exp",
            "provider": "codex-main",
            "model": "gpt-main",
            "subagent": { "providerId": "codex-sub", "model": "gpt-sub" }
        }));
        let codex_provider = Provider::load_codex(&dir, &dir, &codex_record)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            codex_provider.subagent.as_ref().map(|s| s.id.as_str()),
            Some("codex-sub")
        );
        let (_codex_proxy, endpoint, codex_token) =
            codex_provider.start_proxy("sess-x").await.unwrap();

        let r3 = client
            .post(format!("{endpoint}/responses"))
            .header("authorization", format!("Bearer {codex_token}"))
            .json(&json!({"model": "gpt-main", "input": "hi"}))
            .send()
            .await
            .unwrap();
        assert_eq!(r3.status(), 200);
        let r4 = client
            .post(format!("{endpoint}/sub/responses"))
            .header("authorization", format!("Bearer {codex_token}"))
            .json(&json!({"model": "gpt-sub", "input": "explore"}))
            .send()
            .await
            .unwrap();
        assert_eq!(r4.status(), 200);

        let calls = log.lock().unwrap().clone();
        assert_eq!(calls.len(), 4);
        assert_eq!(calls[0].0, "main-claude");
        assert!(calls[0].1.contains("sk-main-claude"));
        assert_eq!(calls[0].2["model"], "claude-main-model");

        assert_eq!(calls[1].0, "sub-claude");
        assert!(calls[1].1.contains("sk-sub-claude"));
        assert_eq!(calls[1].2["model"], "glm-sub-opus");

        assert_eq!(calls[2].0, "main-codex");
        assert!(calls[2].1.contains("sk-main-codex"));
        assert_eq!(calls[2].2["model"], "gpt-main");

        assert_eq!(calls[3].0, "sub-codex");
        assert!(calls[3].1.contains("sk-sub-codex"));
        assert_eq!(calls[3].2["model"], "gpt-sub");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn claude_open_sets_settings_override_path_and_blanks_absent_routing_keys() {
        let dir = std::env::temp_dir().join(format!(
            "multicc-provider-settings-override-{}",
            random_id::random_uuid_v4().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let providers = json!([
            {
                "id": "deepseek-flash",
                "appType": "claude",
                "name": "DeepSeek Flash",
                "settingsConfig": {
                    "env": {
                        "ANTHROPIC_BASE_URL": "https://api.deepseek.com/anthropic",
                        "ANTHROPIC_AUTH_TOKEN": "sk-deepseek-secret",
                        "ANTHROPIC_MODEL": "deepseek-flash",
                        "ANTHROPIC_DEFAULT_OPUS_MODEL": "deepseek-v4-flash"
                    }
                }
            }
        ]);
        std::fs::write(dir.join("providers.json"), providers.to_string()).unwrap();

        let record = js::from_serde(&json!({
            "id": "task-settings-check",
            "cli": "claude",
            "provider": "deepseek-flash"
        }));
        let provider = Provider::load_fixed(&dir, &dir, &record)
            .await
            .unwrap()
            .unwrap();
        let mut launch = LaunchInput::default();
        launch.env.insert(
            "ANTHROPIC_DEFAULT_HAIKU_MODEL".into(),
            json!("stale-zhipu-haiku"),
        );
        let _proxy = provider
            .open(&mut launch, "task-settings-check")
            .await
            .unwrap();

        assert!(
            !launch.settings_path.is_empty(),
            "Claude provider open must populate settings_path so --settings overrides ~/.claude/settings.json"
        );
        assert!(launch.settings_path.contains(".claude-settings-overrides"));
        assert_eq!(launch.env["ANTHROPIC_MODEL"], json!("deepseek-flash"));
        assert_eq!(
            launch.env["ANTHROPIC_DEFAULT_OPUS_MODEL"],
            json!("deepseek-v4-flash")
        );
        // Keys not defined by this provider must be explicitly blanked to ""
        assert_eq!(launch.env["ANTHROPIC_DEFAULT_HAIKU_MODEL"], json!(""));
        assert_eq!(launch.env["ANTHROPIC_DEFAULT_SONNET_MODEL"], json!(""));
        assert_eq!(launch.env["ANTHROPIC_DEFAULT_FABLE_MODEL"], json!(""));
        assert_eq!(launch.env["ANTHROPIC_API_KEY"], json!(""));
        assert_eq!(launch.env["ANTHROPIC_CUSTOM_HEADERS"], json!(""));
        assert_eq!(launch.env["CLAUDE_CODE_SIMPLE"], json!(""));
        assert!(launch.env["ANTHROPIC_BASE_URL"]
            .as_str()
            .unwrap()
            .starts_with("http://127.0.0.1:"));
        let guard_bin = multicc_core::desktop_guard::bin_dir(&dir);
        assert!(launch.env["PATH"]
            .as_str()
            .unwrap()
            .starts_with(guard_bin.to_str().unwrap()));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn proxy_forward_records_http_400_1211_as_model_unsupported_and_preserves_body() {
        let dir = std::env::temp_dir().join(format!(
            "multicc-provider-400-1211-{}",
            random_id::random_uuid_v4().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let err_payload = json!({
            "error": {
                "code": "1211",
                "message": "[1211][模型不存在，请检查模型代码。][req-test-1211]"
            }
        });
        let err_payload_clone = err_payload.clone();
        let mock_app = Router::new().fallback(move || {
            let body = err_payload_clone.clone();
            async move { (StatusCode::BAD_REQUEST, axum::Json(body)) }
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _mock_server = tokio::spawn(async move {
            let _ = axum::serve(listener, mock_app).await;
        });

        let providers = json!([
            {
                "id": "zhipu-glm",
                "appType": "claude",
                "name": "Zhipu GLM",
                "settingsConfig": {
                    "env": {
                        "ANTHROPIC_BASE_URL": format!("http://{addr}"),
                        "ANTHROPIC_AUTH_TOKEN": "sk-zhipu-secret",
                        "ANTHROPIC_MODEL": "glm-5.4"
                    }
                }
            }
        ]);
        std::fs::write(dir.join("providers.json"), providers.to_string()).unwrap();

        let record = js::from_serde(&json!({
            "id": "sess-400",
            "cli": "claude",
            "provider": "zhipu-glm"
        }));
        let provider = Provider::load_fixed(&dir, &dir, &record)
            .await
            .unwrap()
            .unwrap();
        let mut launch = LaunchInput::default();
        let proxy = provider.open(&mut launch, "sess-400").await.unwrap();
        let fault_flag = proxy.fault_recorded_flag();
        let base_url = launch.env["ANTHROPIC_BASE_URL"]
            .as_str()
            .unwrap()
            .to_owned();
        let token = launch.env["ANTHROPIC_AUTH_TOKEN"]
            .as_str()
            .unwrap()
            .to_owned();

        let client = reqwest::Client::new();
        let resp = client
            .post(format!("{base_url}/v1/messages"))
            .header("x-api-key", &token)
            .json(&json!({"model": "glm-5.4", "messages": []}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 400);
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body, err_payload);
        assert!(fault_flag.load(Ordering::Acquire));

        let now = auth_runtime::now_ms();
        let bad_model_health = multicc_core::route_health::evaluate_route(
            Some(&dir),
            "claude",
            "zhipu-glm",
            Some("glm-5.4"),
            now,
        );
        assert_eq!(bad_model_health.state, "cooling_down");
        assert_eq!(
            bad_model_health.fault_kind,
            Some(multicc_core::route_health::FaultKind::ModelUnsupported)
        );

        let other_model_health = multicc_core::route_health::evaluate_route(
            Some(&dir),
            "claude",
            "zhipu-glm",
            Some("glm-5.3"),
            now,
        );
        assert_eq!(other_model_health.state, "healthy");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn choose_with_attempted_skips_failed_provider_even_within_sticky_window() {
        let dir = std::env::temp_dir().join(format!(
            "multicc-provider-attempted-{}",
            random_id::random_uuid_v4().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let providers = json!([
            {
                "id": "prov-a",
                "appType": "claude",
                "name": "Provider A",
                "settingsConfig": {
                    "env": {
                        "ANTHROPIC_BASE_URL": "https://a.example/anthropic",
                        "ANTHROPIC_AUTH_TOKEN": "sk-a",
                        "ANTHROPIC_MODEL": "model-a"
                    }
                }
            },
            {
                "id": "prov-b",
                "appType": "claude",
                "name": "Provider B",
                "settingsConfig": {
                    "env": {
                        "ANTHROPIC_BASE_URL": "https://b.example/anthropic",
                        "ANTHROPIC_AUTH_TOKEN": "sk-b",
                        "ANTHROPIC_MODEL": "model-b"
                    }
                }
            }
        ]);
        std::fs::write(dir.join("providers.json"), providers.to_string()).unwrap();

        let sel = json!({
            "version": 1,
            "mode": "auto",
            "protocol": "anthropic",
            "sticky": true,
            "candidates": [
                {"providerId": "prov-a", "cli": "claude", "priority": 1, "enabled": true},
                {"providerId": "prov-b", "cli": "claude", "priority": 2, "enabled": true}
            ],
            "routing": {
                "version": 1,
                "provider": "smart",
                "tiering": "intelligence",
                "reevalIntervalMs": 86400000
            }
        });
        let now = auth_runtime::now_ms();
        let sel_key = multicc_core::auto_provider_selection_key::key_of(&sel);
        let record = json!({
            "id": "sess-auto",
            "cli": "claude",
            "providerSelection": sel,
            "lastPromptText": "hello",
            "autoProviderLastRoute": {
                "providerId": "prov-a",
                "model": "model-a",
                "selectionKey": sel_key,
                "lastActiveAt": now
            }
        });
        let normalized_sel = selection(&js::from_serde(&record)).unwrap().unwrap();

        // First attempt respects sticky 24h cache -> prov-a
        let first = choose(&dir, &dir, &record, &normalized_sel, None, &[])
            .unwrap()
            .unwrap();
        assert_eq!(first.id, "prov-a");

        // Second attempt excludes prov-a -> switches to prov-b despite 24h sticky cache
        let second = choose(
            &dir,
            &dir,
            &record,
            &normalized_sel,
            None,
            &["prov-a".to_string()],
        )
        .unwrap()
        .unwrap();
        assert_eq!(second.id, "prov-b");

        // Exhausted pool returns AUTO_PROVIDER_POOL_EXHAUSTED
        let exhausted = choose(
            &dir,
            &dir,
            &record,
            &normalized_sel,
            None,
            &["prov-a".to_string(), "prov-b".to_string()],
        );
        assert_eq!(
            exhausted.err().as_deref(),
            Some("AUTO_PROVIDER_POOL_EXHAUSTED")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn load_vendor_with_attempted_fails_over_between_opencode_lines_and_cross_cli() {
        let dir = std::env::temp_dir().join(format!(
            "multicc-opencode-failover-{}",
            multicc_core::random_id::random_uuid_v4().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let record = js::from_serde(&json!({
            "id": "task-oc",
            "cli": "opencode",
            "model": null,
            "providerSelection": {
                "version": 1,
                "mode": "auto",
                "cliSwitch": "failover",
                "maxAttempts": 4,
                "candidates": [
                    {
                        "providerId": "opencode-native:opencode-go",
                        "model": "opencode-go/kimi-k2.5",
                        "cli": "opencode",
                        "priority": 1,
                        "enabled": true
                    },
                    {
                        "providerId": "opencode-native:opencode",
                        "model": "opencode/big-pickle",
                        "cli": "opencode",
                        "priority": 2,
                        "enabled": true
                    },
                    {
                        "providerId": "claude-backup",
                        "model": "sonnet",
                        "cli": "claude",
                        "priority": 3,
                        "enabled": true
                    }
                ]
            }
        }));

        // Attempt 1 picks priority 1 OpenCode native line.
        let first = Provider::load_vendor_with_attempted(&dir, &dir, &record, &[])
            .await
            .unwrap()
            .expect("first opencode line");
        assert_eq!(first.id, "opencode-native:opencode-go");
        assert_eq!(first.model.as_deref(), Some("opencode-go/kimi-k2.5"));

        // Attempt 2 skips opencode-go and picks opencode-native:opencode.
        let second = Provider::load_vendor_with_attempted(
            &dir,
            &dir,
            &record,
            &["opencode-native:opencode-go".to_string()],
        )
        .await
        .unwrap()
        .expect("second opencode line");
        assert_eq!(second.id, "opencode-native:opencode");
        assert_eq!(second.model.as_deref(), Some("opencode/big-pickle"));

        // Once all OpenCode lines are attempted, same-CLI pool returns exhausted...
        let exhausted = Provider::load_vendor_with_attempted(
            &dir,
            &dir,
            &record,
            &[
                "opencode-native:opencode-go".to_string(),
                "opencode-native:opencode".to_string(),
            ],
        )
        .await;
        assert_eq!(
            exhausted.err().as_deref(),
            Some("AUTO_PROVIDER_POOL_EXHAUSTED")
        );

        // ...and cross-CLI selector picks claude-backup.
        let cross = next_cross_cli_candidate(
            &dir,
            &dir,
            &record,
            &[
                "opencode-native:opencode-go".to_string(),
                "opencode-native:opencode".to_string(),
            ],
            &["opencode".to_string()],
        );
        assert_eq!(
            cross,
            Some((
                "claude".to_string(),
                "claude-backup".to_string(),
                Some("sonnet".to_string())
            ))
        );

        // When cliSwitch is absent/false, cross-CLI failover is disabled.
        let no_switch = js::from_serde(&json!({
            "id": "task-oc-no-switch",
            "cli": "opencode",
            "providerSelection": {
                "version": 1,
                "mode": "auto",
                "candidates": [
                    { "providerId": "opencode-native:opencode-go", "cli": "opencode", "priority": 1 },
                    { "providerId": "claude-backup", "cli": "claude", "priority": 2 }
                ]
            }
        }));
        assert!(next_cross_cli_candidate(
            &dir,
            &dir,
            &no_switch,
            &["opencode-native:opencode-go".to_string()],
            &["opencode".to_string()],
        )
        .is_none());

        // Turn-start preemption stays on OpenCode while at least one OpenCode line is healthy...
        assert!(should_preempt_cross_cli(&dir, &dir, &record).is_none());

        // ...and preempts to Claude once all OpenCode candidates are in route_health cooldown.
        let now = auth_runtime::now_ms();
        for (pid, model) in [
            ("opencode-native:opencode-go", "opencode-go/kimi-k2.5"),
            ("opencode-native:opencode", "opencode/big-pickle"),
        ] {
            multicc_core::route_health::record_failure(
                Some(&dir),
                &multicc_core::route_health::FaultReport {
                    cli: "opencode".into(),
                    provider_id: pid.into(),
                    model: Some(model.into()),
                    category: Some("provider_transient".into()),
                    message: Some("[prefill_cap_refused] the cell is at capacity".into()),
                    ..Default::default()
                },
                now,
            );
        }
        assert_eq!(
            should_preempt_cross_cli(&dir, &dir, &record).as_deref(),
            Some("claude")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn disabled_local_logins_skip_saved_routes_and_keep_agy_pins() {
        let dir = std::env::temp_dir().join(random_id::prefixed_id("disabled-logins").unwrap());
        std::fs::create_dir_all(&dir).unwrap();
        for (vendor, id) in [
            ("claude", "claude-official"),
            ("codex", "codex-official"),
            ("agy", "agy-native:agy"),
        ] {
            LocalLogins::set_disabled(&dir, vendor, id, true).unwrap();
        }
        let mut raw = json!({"cli":"codex","provider":"codex-official","providerSelection":{
        "mode":"auto","cliSwitch":"failover","candidates":[
            {"cli":"codex","providerId":"codex-official"},
            {"cli":"agy","providerId":"agy-native:agy"},
            {"cli":"claude","providerId":"claude-official"},
            {"cli":"claude","providerId":"other"}
        ]}});
        let record = js::from_serde(&raw);
        let mut selected = selection(&record).unwrap().unwrap();
        let logins = LocalLogins::read(&dir).unwrap();
        filter_terminal_candidates(&mut selected, &logins).unwrap();
        assert_eq!(selected["candidates"][0]["enabled"], false);
        assert_eq!(selected["candidates"][1]["enabled"], true);
        selected["candidates"].as_array_mut().unwrap().truncate(1);
        assert!(filter_terminal_candidates(&mut selected, &logins).is_err());
        assert!(Provider::load_codex(&dir, &dir, &record).await.is_err());
        assert_eq!(
            should_preempt_cross_cli(&dir, &dir, &record).as_deref(),
            Some("claude")
        );
        assert_eq!(
            next_cross_cli_candidate(&dir, &dir, &record, &[], &[])
                .unwrap()
                .1,
            "other"
        );
        let empty = js::from_serde(&json!({"cli":"claude"}));
        assert!(Provider::load_fixed(&dir, &dir, &empty).await.is_err());
        raw["cli"] = json!("agy");
        let unpinned = js::from_serde(&raw);
        assert!(Provider::load_vendor(&dir, &dir, &unpinned).await.is_err());
        let id = "0123456789abcdef";
        use multicc_core::agy_accounts;
        std::fs::create_dir_all(agy_accounts::account_home(&dir, id).unwrap()).unwrap();
        std::fs::write(agy_accounts::meta_file(&dir, id).unwrap(), "{}").unwrap();
        raw["cliAccounts"] = json!({"agy":id});
        assert!(Provider::load_vendor(&dir, &dir, &js::from_serde(&raw))
            .await
            .unwrap()
            .is_some());
        agy_accounts::set_active(&dir, Some(id)).unwrap();
        assert!(Provider::load_vendor(&dir, &dir, &unpinned)
            .await
            .unwrap()
            .is_some());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn load_claude_resolves_named_official_accounts_and_heals_legacy_records() {
        let dir =
            std::env::temp_dir().join(random_id::prefixed_id("multicc-claude-account").unwrap());
        let work_id = "0123456789abcdef";
        let personal_id = "fedcba9876543210";
        for (id, label) in [(work_id, "work"), (personal_id, "personal")] {
            let file = multicc_core::account_subscription::claude_account_file(&dir, id);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(
                file,
                json!({
                    "label": label,
                    "access_token": format!("oauth-token-{label}"),
                })
                .to_string(),
            )
            .unwrap();
        }
        let work = format!("claude-official-{work_id}");
        let personal = format!("claude-official-{personal_id}");

        // Reproduce legacy providers.json containing empty-env official records alongside real BYOK.
        std::fs::write(
            dir.join("providers.json"),
            json!({
                "providers": [
                    {"id": "claude-official", "appType": "claude", "name": "Claude Official", "settingsConfig": {"env": {}}},
                    {"id": "default", "appType": "claude", "name": "default", "settingsConfig": {"env": {}}},
                    {"id": work, "appType": "claude", "settingsConfig": {"env": {}}},
                    {
                        "id": "byok-real",
                        "appType": "claude",
                        "name": "Real BYOK",
                        "settingsConfig": {
                            "env": {
                                "ANTHROPIC_BASE_URL": "https://example.invalid/anthropic",
                                "ANTHROPIC_AUTH_TOKEN": "sk-byok-real",
                                "ANTHROPIC_MODEL": "claude-sonnet-4-5"
                            }
                        }
                    }
                ]
            })
            .to_string(),
        )
        .unwrap();

        // 1) Legacy empty-env claude-official and default auto-heal to native CLI route (Ok(None)).
        for legacy_id in ["claude-official", "default"] {
            let rec =
                js::from_serde(&json!({"cli": "claude", "provider": legacy_id, "model": "sonnet"}));
            assert!(
                Provider::load_fixed(&dir, &dir, &rec)
                    .await
                    .unwrap()
                    .is_none(),
                "{legacy_id} should resolve cleanly to native CLI route"
            );
            assert!(is_legacy_claude_official(&dir, legacy_id));
        }

        // 2) Real BYOK provider stays intact and is not misclassified as legacy official.
        let byok_rec = js::from_serde(&json!({"cli": "claude", "provider": "byok-real"}));
        let byok = Provider::load_fixed(&dir, &dir, &byok_rec)
            .await
            .unwrap()
            .expect("byok provider");
        assert_eq!(byok.id, "byok-real");
        assert!(byok.claude_official_token.is_none());
        assert!(!is_legacy_claude_official(&dir, "byok-real"));

        // 3) Named Claude accounts resolve both when shadowed by stale providers.json row and when absent from providers.json.
        let work_rec = js::from_serde(&json!({"cli": "claude", "provider": work, "model": "opus"}));
        let work_loaded = Provider::load_fixed(&dir, &dir, &work_rec)
            .await
            .unwrap()
            .expect("work official account");
        assert_eq!(work_loaded.id, work);
        assert_eq!(work_loaded.name, "Claude 账号 · work");
        assert_eq!(work_loaded.model.as_deref(), Some("opus"));
        assert_eq!(
            work_loaded.claude_official_token.as_deref(),
            Some("oauth-token-work")
        );
        assert!(work_loaded
            .secrets()
            .iter()
            .any(|s| s.to_string_lossy() == "oauth-token-work"));

        let personal_rec =
            js::from_serde(&json!({"cli": "claude", "provider": personal, "model": "sonnet"}));
        let personal_loaded = Provider::load_fixed(&dir, &dir, &personal_rec)
            .await
            .unwrap()
            .expect("personal official account");
        assert_eq!(personal_loaded.id, personal);
        assert_eq!(personal_loaded.name, "Claude 账号 · personal");
        assert_eq!(
            personal_loaded.claude_official_token.as_deref(),
            Some("oauth-token-personal")
        );
        assert_eq!(
            resolve_provider_name_in(&dir, &dir, &personal).as_deref(),
            Some("Claude 账号 · personal")
        );

        // 4) Non-existent named Claude account must fail instead of falling back to global CLI login.
        let missing_rec = js::from_serde(
            &json!({"cli": "claude", "provider": "claude-official-0000000000000000"}),
        );
        assert_eq!(
            Provider::load_fixed(&dir, &dir, &missing_rec)
                .await
                .err()
                .as_deref(),
            Some("provider_not_found")
        );

        // 5) Auto pool can route and fail over between two named Claude official accounts.
        let auto_record = json!({
            "id": "sess-auto-official",
            "cli": "claude",
            "providerSelection": {
                "version": 1,
                "mode": "auto",
                "candidates": [
                    {"providerId": work, "cli": "claude", "model": "sonnet", "priority": 1},
                    {"providerId": personal, "cli": "claude", "model": "haiku", "priority": 2}
                ]
            }
        });
        let sel = selection(&js::from_serde(&auto_record)).unwrap().unwrap();
        let first = choose(&dir, &dir, &auto_record, &sel, None, &[])
            .unwrap()
            .expect("first official account");
        assert_eq!(first.id, work);
        assert_eq!(
            first.claude_official_token.as_deref(),
            Some("oauth-token-work")
        );
        let second = choose(
            &dir,
            &dir,
            &auto_record,
            &sel,
            None,
            std::slice::from_ref(&work),
        )
        .unwrap()
        .expect("failover to second official account");
        assert_eq!(second.id, personal);
        assert_eq!(
            second.claude_official_token.as_deref(),
            Some("oauth-token-personal")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn claude_official_proxies_isolate_concurrent_named_accounts_and_subagent() {
        use axum::{extract::State as AxumState, http::HeaderMap, routing::post};
        use std::sync::Mutex;

        type CallLog = Arc<Mutex<Vec<(String, String, Option<String>, Value)>>>;

        async fn upstream_handler(
            AxumState(log): AxumState<CallLog>,
            headers: HeaderMap,
            body: Bytes,
        ) -> Response {
            let auth = headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned();
            let beta = headers
                .get("anthropic-beta")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned();
            let api_key = headers
                .get("x-api-key")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            log.lock().unwrap().push((auth, beta, api_key, parsed));
            (
                StatusCode::OK,
                [("content-type", "application/json")],
                json!({"id": "msg_ok", "type": "message"}).to_string(),
            )
                .into_response()
        }

        let log: CallLog = Arc::new(Mutex::new(Vec::new()));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let upstream = Router::new()
            .route("/v1/messages", post(upstream_handler))
            .with_state(Arc::clone(&log));
        let _server = tokio::spawn(async move {
            let _ = axum::serve(listener, upstream).await;
        });

        let dir = std::env::temp_dir()
            .join(random_id::prefixed_id("multicc-claude-official-proxy").unwrap());
        let id_a = "1111111111111111";
        let id_b = "2222222222222222";
        for (id, label) in [(id_a, "acct-a"), (id_b, "acct-b")] {
            let file = multicc_core::account_subscription::claude_account_file(&dir, id);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(
                file,
                json!({"label": label, "access_token": format!("secret-oauth-{label}")})
                    .to_string(),
            )
            .unwrap();
        }
        let prov_a = format!("claude-official-{id_a}");
        let prov_b = format!("claude-official-{id_b}");

        let rec_a = js::from_serde(&json!({
            "id": "sess-a",
            "cli": "claude",
            "provider": prov_a,
            "model": "sonnet",
            "subagent": {"providerId": prov_b, "model": "haiku"}
        }));
        let rec_b = js::from_serde(&json!({
            "id": "sess-b",
            "cli": "claude",
            "provider": prov_b,
            "model": "opus"
        }));

        let mut loaded_a = Provider::load_fixed(&dir, &dir, &rec_a)
            .await
            .unwrap()
            .expect("account A");
        loaded_a.subagent = Provider::load_claude_subagent(&dir, &dir, &rec_a).await;
        loaded_a.official_base_url = Some(format!("http://{addr}"));
        let mut loaded_b = Provider::load_fixed(&dir, &dir, &rec_b)
            .await
            .unwrap()
            .expect("account B");
        loaded_b.official_base_url = Some(format!("http://{addr}"));

        let mut launch_a = LaunchInput::default();
        let mut launch_b = LaunchInput::default();
        let _proxy_a = loaded_a.open(&mut launch_a, "sess-a").await.unwrap();
        let _proxy_b = loaded_b.open(&mut launch_b, "sess-b").await.unwrap();

        // Child processes never receive real OAuth tokens.
        assert_eq!(launch_a.env["CLAUDE_CODE_OAUTH_TOKEN"], json!(""));
        assert_eq!(launch_b.env["CLAUDE_CODE_OAUTH_TOKEN"], json!(""));
        assert_ne!(
            launch_a.env["ANTHROPIC_BASE_URL"],
            launch_b.env["ANTHROPIC_BASE_URL"]
        );

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let url_a = launch_a.env["ANTHROPIC_BASE_URL"]
            .as_str()
            .unwrap()
            .to_owned();
        let cap_a = launch_a.env["ANTHROPIC_AUTH_TOKEN"]
            .as_str()
            .unwrap()
            .to_owned();
        let url_b = launch_b.env["ANTHROPIC_BASE_URL"]
            .as_str()
            .unwrap()
            .to_owned();
        let cap_b = launch_b.env["ANTHROPIC_AUTH_TOKEN"]
            .as_str()
            .unwrap()
            .to_owned();

        // Send main A, subagent A->B, and main B requests concurrently against the isolated proxies.
        let r_a = client
            .post(format!("{url_a}/v1/messages"))
            .header("authorization", format!("Bearer {cap_a}"))
            .json(&json!({"model": "claude-sonnet-4-6", "messages": []}))
            .send()
            .await
            .unwrap();
        assert_eq!(r_a.status(), 200);

        let r_sub = client
            .post(format!("{url_a}/v1/messages"))
            .header("authorization", format!("Bearer {cap_a}"))
            .json(&json!({"model": format!("cpr:{prov_b}:haiku"), "messages": []}))
            .send()
            .await
            .unwrap();
        assert_eq!(r_sub.status(), 200);

        let r_b = client
            .post(format!("{url_b}/v1/messages"))
            .header("authorization", format!("Bearer {cap_b}"))
            .json(&json!({"model": "claude-opus-4-6", "messages": []}))
            .send()
            .await
            .unwrap();
        assert_eq!(r_b.status(), 200);

        let calls = log.lock().unwrap().clone();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[0].0, "Bearer secret-oauth-acct-a");
        assert!(calls[0].1.contains("oauth-2025-04-20"));
        assert!(calls[0].2.is_none());
        assert_eq!(calls[0].3["model"], "claude-sonnet-4-6");

        assert_eq!(calls[1].0, "Bearer secret-oauth-acct-b");
        assert!(calls[1].1.contains("oauth-2025-04-20"));
        assert!(calls[1].2.is_none());
        assert_eq!(calls[1].3["model"], "haiku");

        assert_eq!(calls[2].0, "Bearer secret-oauth-acct-b");
        assert!(calls[2].1.contains("oauth-2025-04-20"));
        assert!(calls[2].2.is_none());
        assert_eq!(calls[2].3["model"], "claude-opus-4-6");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn collect_provider_models_reads_relay_and_settings_model_catalogs() {
        let raw = json!({
            "id": "relay-claude-1",
            "appType": "claude",
            "apiFormat": "anthropic",
            "name": "Claude 借道共享",
            "settingsConfig": {
                "env": {
                    "ANTHROPIC_BASE_URL": "https://relay.example.com/v1",
                    "ANTHROPIC_API_KEY": "sk-test",
                    "ANTHROPIC_MODEL": "claude-opus-5[1m]"
                },
                "modelCatalog": {
                    "models": [
                        {"model": "claude-opus-5[1m]"},
                        {"model": "claude-opus-5-5"},
                        {"model": "claude-sonnet-5-5"},
                        {"model": "claude-haiku-5-5"}
                    ]
                }
            },
            "relayModelCatalog": {
                "version": 1,
                "preferredModel": "claude-opus-5[1m]",
                "models": [
                    "claude-opus-5[1m]",
                    "claude-opus-5-5",
                    "claude-sonnet-5-5",
                    "claude-fable-5-2",
                    "claude-haiku-5-5"
                ]
            }
        });
        let provider = Provider::configured(
            raw,
            "relay-claude-1".to_string(),
            Some("claude-opus-5-5".to_string()),
            Path::new("/tmp"),
        )
        .expect("configured relay provider");
        // 显式指定目录内的 claude-opus-5-5 不应被静默打回成 ANTHROPIC_MODEL (claude-opus-5[1m])
        assert_eq!(provider.model.as_deref(), Some("claude-opus-5-5"));
        let collected = collect_provider_models(&provider);
        assert!(collected.contains(&"claude-opus-5-5".to_string()));
        assert!(collected.contains(&"claude-sonnet-5-5".to_string()));
        assert!(collected.contains(&"claude-fable-5-2".to_string()));
        assert!(collected.contains(&"claude-haiku-5-5".to_string()));
    }

    #[test]
    fn cross_cli_pool_builder_exposes_claude_codex_and_agy_with_models_and_skips_attempted() {
        let dir = std::env::temp_dir().join(format!(
            "multicc-provider-cross-cli-{}",
            random_id::random_uuid_v4().unwrap()
        ));
        let root = dir.join("data");
        let home = dir.join("home");
        std::fs::create_dir_all(&root).unwrap();
        let agy_root = multicc_core::agy_accounts::account_root(&home);
        std::fs::create_dir_all(agy_root.join("model-cache")).unwrap();
        std::fs::write(agy_root.join("active.json"), r#"{"id":"008c8b7ced2cdeb9"}"#).unwrap();
        std::fs::write(
            agy_root.join("008c8b7ced2cdeb9.json"),
            serde_json::to_string(&json!({
                "id": "008c8b7ced2cdeb9",
                "kind": "remote",
                "label": "panwenye007 · SSH 借用",
                "remote": {
                    "transport": "ssh",
                    "sshTarget": "pan@example.com",
                    "sshPort": 22
                }
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            agy_root.join("model-cache/008c8b7ced2cdeb9.json"),
            serde_json::to_string(&json!({
                "fetched": 1797235136,
                "models": {
                    "gemini-4-neon-high": "Gemini 4 Neon (High)",
                    "claude-opus-5-5-high": "Claude Opus 5.5 (High)"
                }
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            root.join("providers.json"),
            serde_json::to_string(&json!([
                {
                    "id": "claude-borrow-1",
                    "appType": "claude",
                    "apiFormat": "anthropic",
                    "name": "Claude 账号 · demo · 远程共享",
                    "settingsConfig": {
                        "env": {
                            "ANTHROPIC_BASE_URL": "https://relay.example.com/v1",
                            "ANTHROPIC_API_KEY": "sk-test",
                            "ANTHROPIC_MODEL": "claude-opus-5[1m]"
                        },
                        "modelCatalog": {
                            "models": [{"model": "claude-opus-5-5"}, {"model": "claude-sonnet-5-5"}]
                        }
                    }
                },
                {
                    "id": "codex-borrow-1",
                    "appType": "codex",
                    "apiFormat": "openai_responses",
                    "name": "Codex 账号 · panwenye007 · 远程共享",
                    "settingsConfig": {
                        "modelCatalog": {
                            "models": [{"model": "gpt-6.3-astra"}, {"model": "gpt-6.2-astra"}]
                        }
                    }
                }
            ]))
            .unwrap(),
        )
        .unwrap();
        let selection = json!({
            "mode": "auto",
            "cliSwitch": "routing",
            "routing": {
                "provider": "smart",
                "tiering": "intelligence",
                "customRules": "优先使用claude借道账号的opus5.5，其次使用agy的借道 neon，最后codex借道的6.3astra"
            },
            "candidates": [
                {"providerId": "claude-borrow-1", "cli": "claude", "enabled": true, "autoModel": true, "priority": 1},
                {"providerId": "agy-native:agy", "cli": "agy", "enabled": true, "autoModel": true, "priority": 2},
                {"providerId": "codex-borrow-1", "cli": "codex", "enabled": true, "autoModel": true, "priority": 3}
            ]
        });
        let record_json = json!({"id": "s1", "cli": "claude", "providerSelection": selection});
        let logins = LocalLogins::read(&root).unwrap();
        let (_, all_cands) = build_smart_candidates_for_pool(
            &root,
            &home,
            &record_json,
            &selection,
            &logins,
            "claude",
            true,
            &[],
            &[],
        );
        assert_eq!(all_cands.len(), 3);
        let agy = all_cands
            .iter()
            .find(|c| c.cli == "agy")
            .expect("agy candidate");
        assert!(agy.provider_name.contains("SSH 借用"));
        assert!(agy.model_options.iter().any(|m| m == "gemini-4-neon-high"));
        let codex = all_cands
            .iter()
            .find(|c| c.cli == "codex")
            .expect("codex candidate");
        assert!(codex.model_options.iter().any(|m| m == "gpt-6.3-astra"));

        // failover 时剔除已失败的 claude-borrow-1，仍保留 agy 与 codex 供 Aux 按次优先级选择
        let (_, after_fail) = build_smart_candidates_for_pool(
            &root,
            &home,
            &record_json,
            &selection,
            &logins,
            "claude",
            true,
            &["claude-borrow-1".to_string()],
            &[],
        );
        assert_eq!(after_fail.len(), 2);
        assert!(after_fail
            .iter()
            .all(|c| c.provider_id != "claude-borrow-1"));
        assert!(after_fail.iter().any(|c| c.cli == "agy"));
        assert!(after_fail.iter().any(|c| c.cli == "codex"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn official_global_smart_merges_server_override_and_codex_for_stale_mobile_record() {
        let dir =
            std::env::temp_dir().join(format!("multicc-official-merge-{}", std::process::id()));
        let root = dir.join("data");
        let home = dir.join("home");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&home).unwrap();

        std::fs::write(
            root.join("run-config-presets.json"),
            serde_json::to_vec(&json!({
                "version": 1,
                "presets": [],
                "officialOverride": {
                    "customRules": "优先使用claude借道账号的opus5.5，其次使用agy的借道 neon，最后codex借道的6.3astra",
                    "smartPreference": "quota_saver",
                    "excludedProviders": ["claude:p-excluded"],
                    "savedAt": 1797232886707i64
                }
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            root.join("providers.json"),
            serde_json::to_vec(&json!([
                {
                    "id": "p-claude-borrow",
                    "appType": "claude",
                    "name": "Claude 账号 · test · 远程共享",
                    "settingsConfig": {
                        "env": { "ANTHROPIC_MODEL": "claude-opus-5[1m]" },
                        "modelCatalog": { "models": ["claude-opus-5-5", "claude-sonnet-5-5"] }
                    }
                },
                {
                    "id": "p-excluded",
                    "appType": "claude",
                    "name": "Excluded Claude",
                    "settingsConfig": { "env": { "ANTHROPIC_MODEL": "claude-sonnet-5-5" } }
                },
                {
                    "id": "p-codex-borrow",
                    "appType": "codex",
                    "name": "Codex 账号 · lsjwzh · 远程共享",
                    "settingsConfig": {
                        "modelCatalog": { "models": ["gpt-6.3-astra", "gpt-6.2-sol"] }
                    }
                }
            ]))
            .unwrap(),
        )
        .unwrap();

        // Stale mobile-created record: missing customRules, preference, cliSwitch, and codex lines.
        let record_v = js::from_serde(&json!({
            "id": "task-mobile-1",
            "cli": "claude",
            "providerSelection": {
                "version": 1,
                "mode": "auto",
                "presetId": "official:global-smart",
                "candidates": [
                    { "providerId": "p-claude-borrow", "cli": "claude", "priority": 1, "enabled": true, "autoModel": true, "model": null },
                    { "providerId": "p-excluded", "cli": "claude", "priority": 2, "enabled": true, "autoModel": true, "model": null }
                ],
                "routing": {
                    "version": 1,
                    "provider": "smart",
                    "apiKeyName": "vercel-api-key",
                    "onUnknown": "strong",
                    "tiering": "intelligence",
                    "tiers": [],
                    "escalation": {}
                }
            }
        }));

        assert!(Provider::uses_cross_cli_smart_routing(&record_v));
        let effective = effective_smart_selection(&root, &home, &record_v)
            .expect("effective official:global-smart selection");
        assert_eq!(effective["cliSwitch"], "routing");
        assert_eq!(
            effective["routing"]["customRules"],
            "优先使用claude借道账号的opus5.5，其次使用agy的借道 neon，最后codex借道的6.3astra"
        );
        assert_eq!(effective["routing"]["preference"], "quota_saver");
        assert!(effective["routing"].get("apiKeyName").is_none());

        let logins = LocalLogins::read(&root).unwrap();
        let mut record_json = js::to_serde(&record_v);
        record_json["providerSelection"] = effective.clone();
        let (_, smart_cands) = build_smart_candidates_for_pool(
            &root,
            &home,
            &record_json,
            &effective,
            &logins,
            "claude",
            true,
            &[],
            &[],
        );
        assert!(
            smart_cands.iter().all(|c| c.provider_id != "p-excluded"),
            "excluded provider must be filtered out"
        );
        let codex = smart_cands
            .iter()
            .find(|c| c.cli == "codex" && c.provider_id == "p-codex-borrow")
            .expect("missing codex provider must be backfilled from server catalog");
        assert!(codex.model_options.iter().any(|m| m == "gpt-6.3-astra"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn remembered_route_on_failure_preserves_smart_tier_without_sticking_failed_provider() {
        let dir = std::env::temp_dir().join(format!(
            "multicc-failed-tier-anchor-{}",
            random_id::random_uuid_v4().unwrap()
        ));
        let root = dir.join("root");
        let home = dir.join("home");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&home).unwrap();

        let record = js::from_serde(&json!({
            "cli": "claude",
            "providerSelection": {
                "version": 1,
                "mode": "auto",
                "protocol": "anthropic",
                "candidates": [
                    { "providerId": "p-a", "cli": "claude", "priority": 1, "enabled": true }
                ],
                "routing": { "provider": "smart", "tiering": "intelligence" }
            },
            "autoProviderLastRoute": {
                "cli": "claude",
                "providerId": "p-old-simple",
                "providerName": "Zhipu GLM",
                "model": "glm-5.4",
                "tier": "simple",
                "decidedAt": 1000.0,
                "lastActiveAt": 1000.0
            }
        }));
        let mut failed_route = super::super::route::Route::new_attempt(
            "epoch-1",
            "turn-1",
            "attempt-1",
            1,
            1,
            &record,
            None,
        );
        failed_route.smart_tier = Some("complex".to_owned());
        let persisted = remembered_route_on_failure(&root, &home, &record, &failed_route, &V::Null)
            .expect("failed complex smart turn must preserve tier anchor");
        let persisted_json = js::to_serde(&persisted);
        assert_eq!(persisted_json["tier"], json!("complex"));
        assert!(persisted_json["providerId"].is_null());
        assert!(persisted_json["model"].is_null());
        assert!(persisted_json["decidedAt"].is_null());
        assert!(persisted_json["lastActiveAt"].is_null());
        assert_eq!(
            last_route_tier(&json!({ "autoProviderLastRoute": persisted_json })),
            Some(multicc_core::smart_routing::TaskTier::Complex)
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A finished turn is written once and read back whole: line, model, effort,
    /// tier and outcome, and on failure the error, while the failed line is still
    /// not made sticky.
    #[test]
    fn previous_turn_round_trips_through_the_session_record() {
        use multicc_core::smart_routing::{PreviousTurn, PreviousTurnError, TaskTier};
        let dir = std::env::temp_dir().join(format!(
            "multicc-previous-turn-{}",
            random_id::random_uuid_v4().unwrap()
        ));
        let root = dir.join("root");
        let home = dir.join("home");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let record = js::from_serde(&json!({
            "cli": "claude",
            "providerSelection": {
                "version": 1,
                "mode": "auto",
                "protocol": "anthropic",
                "candidates": [
                    { "providerId": "p-glm", "cli": "claude", "priority": 1, "enabled": true }
                ],
                "routing": { "provider": "smart", "tiering": "intelligence" }
            }
        }));
        let mut route = super::super::route::Route::new_attempt("e", "t", "a", 1, 1, &record, None);
        multicc_core::quota_guard::set(&mut route.scope, "cli", V::from("claude"));
        multicc_core::quota_guard::set(&mut route.scope, "providerId", V::from("p-glm"));
        route.provider_name = V::from("Zhipu");
        route.model = V::from("glm-5.4");
        route.effort = Some("high".to_owned());
        route.smart_tier = Some("standard".to_owned());
        let read_back = |persisted: V| {
            last_route_turn(&json!({ "autoProviderLastRoute": js::to_serde(&persisted) }))
                .expect("a previous turn")
        };
        let ran = PreviousTurn {
            cli: Some("claude".to_owned()),
            provider_id: Some("p-glm".to_owned()),
            provider_name: Some("Zhipu".to_owned()),
            model: Some("glm-5.4".to_owned()),
            effort: Some("high".to_owned()),
            tier: Some(TaskTier::Standard),
            ..Default::default()
        };

        let ok = remembered_route(&root, &home, &record, &route).expect("success route");
        assert_eq!(read_back(ok), ran);

        let api_error = js::from_serde(&json!({
            "category": "quota_exhausted",
            "httpStatus": 402,
            "rootCause": "余额不足",
        }));
        let failed = remembered_route_on_failure(&root, &home, &record, &route, &api_error)
            .expect("failure route");
        assert!(
            js::to_serde(&failed)["providerId"].is_null(),
            "failed line is not sticky"
        );
        assert_eq!(
            read_back(failed),
            PreviousTurn {
                failed: true,
                error: Some(PreviousTurnError {
                    category: Some("quota_exhausted".to_owned()),
                    http_status: Some(402),
                    summary: Some("余额不足".to_owned()),
                }),
                ..ran.clone()
            }
        );

        // A record written before `lastTurn` existed still yields its model.
        let legacy = last_route_turn(&json!({ "autoProviderLastRoute": {
            "cli": "claude", "providerId": "p-glm", "model": "glm-5.4", "tier": "simple"
        }}))
        .expect("legacy record");
        assert_eq!(legacy.model(), Some("glm-5.4"));
        assert!(!legacy.failed);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn proxy_forward_hot_switches_on_429_rewrites_model_and_sticks_to_healthy_line() {
        use std::sync::atomic::AtomicUsize;

        let dir = std::env::temp_dir().join(format!(
            "multicc-proxy-429-hotswitch-{}",
            random_id::random_uuid_v4().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let hits_a = Arc::new(AtomicUsize::new(0));
        let hits_a_srv = Arc::clone(&hits_a);
        let mock_a = Router::new().fallback(move || {
            let hits = Arc::clone(&hits_a_srv);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                (
                    StatusCode::TOO_MANY_REQUESTS,
                    axum::Json(json!({
                        "type": "error",
                        "error": {
                            "type": "rate_limit_error",
                            "message": "This request would exceed your account's rate limit."
                        }
                    })),
                )
            }
        });
        let listener_a = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr_a = listener_a.local_addr().unwrap();
        let srv_a = tokio::spawn(async move {
            let _ = axum::serve(listener_a, mock_a).await;
        });

        let hits_b = Arc::new(AtomicUsize::new(0));
        let hits_b_srv = Arc::clone(&hits_b);
        let seen_models_b = Arc::new(tokio::sync::Mutex::new(Vec::<String>::new()));
        let seen_models_b_srv = Arc::clone(&seen_models_b);
        let mock_b = Router::new().fallback(move |req: Request| {
            let hits = Arc::clone(&hits_b_srv);
            let seen = Arc::clone(&seen_models_b_srv);
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                let bytes = to_bytes(req.into_body(), MAX_REQUEST).await.unwrap();
                let payload: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                if let Some(m) = payload["model"].as_str() {
                    seen.lock().await.push(m.to_owned());
                }
                (
                    StatusCode::OK,
                    axum::Json(json!({
                        "id": "msg_b_ok",
                        "type": "message",
                        "role": "assistant",
                        "content": [{ "type": "text", "text": "recovered on B" }]
                    })),
                )
            }
        });
        let listener_b = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr_b = listener_b.local_addr().unwrap();
        let srv_b = tokio::spawn(async move {
            let _ = axum::serve(listener_b, mock_b).await;
        });

        let make_provider = |id: &str, name: &str, addr: std::net::SocketAddr, model: &str| {
            Provider::configured(
                json!({
                    "id": id,
                    "name": name,
                    "appType": "claude",
                    "apiFormat": "anthropic",
                    "settingsConfig": {
                        "env": {
                            "ANTHROPIC_BASE_URL": format!("http://{addr}"),
                            "ANTHROPIC_AUTH_TOKEN": format!("tok-{id}"),
                            "ANTHROPIC_MODEL": model
                        }
                    }
                }),
                id.to_owned(),
                Some(model.to_owned()),
                &dir,
            )
            .unwrap()
        };

        let provider_a = make_provider("p-a", "Provider A", addr_a, "claude-opus-5-5");
        let provider_b = make_provider("p-b", "Provider B", addr_b, "claude-opus-5[1m]");

        let (proxy, endpoint, token) = provider_a.start_proxy("sess-429").await.unwrap();
        proxy.set_static_failover_candidates(vec![provider_b]).await;

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let url = format!("{endpoint}/{token}/v1/messages");
        let req_body = json!({
            "model": "claude-opus-5-5",
            "max_tokens": 64,
            "messages": [{ "role": "user", "content": "continue work" }]
        });

        // Request 1 hits A -> 429 -> seamlessly fails over to B (model suffix stripped)
        let resp1 = client.post(&url).json(&req_body).send().await.unwrap();
        assert_eq!(resp1.status(), StatusCode::OK);
        let body1: Value = resp1.json().await.unwrap();
        assert_eq!(body1["id"], json!("msg_b_ok"));
        assert_eq!(hits_a.load(Ordering::SeqCst), 1);
        assert_eq!(hits_b.load(Ordering::SeqCst), 1);

        // Request 2 in the same turn goes straight to B (also mapping model to B's model)
        let resp2 = client.post(&url).json(&req_body).send().await.unwrap();
        assert_eq!(resp2.status(), StatusCode::OK);
        assert_eq!(hits_a.load(Ordering::SeqCst), 1);
        assert_eq!(hits_b.load(Ordering::SeqCst), 2);
        assert_eq!(
            *seen_models_b.lock().await,
            vec!["claude-opus-5".to_owned(), "claude-opus-5".to_owned()]
        );

        drop(proxy);
        srv_a.abort();
        srv_b.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn proxy_forward_strips_foreign_thinking_blocks_after_hotswitch_and_does_not_failover_request_side_400(
    ) {
        use std::sync::atomic::AtomicUsize;

        let dir = std::env::temp_dir().join(format!(
            "multicc-proxy-thinking-strip-{}",
            random_id::random_uuid_v4().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let mock_a = Router::new().fallback(|| async {
            (
                StatusCode::TOO_MANY_REQUESTS,
                axum::Json(json!({ "error": { "message": "rate limit exceeded" } })),
            )
        });
        let listener_a = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr_a = listener_a.local_addr().unwrap();
        let srv_a = tokio::spawn(async move {
            let _ = axum::serve(listener_a, mock_a).await;
        });

        let calls_b = Arc::new(AtomicUsize::new(0));
        let calls_b_srv = Arc::clone(&calls_b);
        let mock_b = Router::new().fallback(move |req: Request| {
            let calls = Arc::clone(&calls_b_srv);
            async move {
                let n = calls.fetch_add(1, Ordering::SeqCst);
                let bytes = to_bytes(req.into_body(), MAX_REQUEST).await.unwrap();
                let payload: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                let has_thinking = payload.get("thinking").is_some()
                    || payload["messages"].as_array().is_some_and(|msgs| {
                        msgs.iter().any(|m| {
                            m["content"].as_array().is_some_and(|blocks| {
                                blocks.iter().any(|b| b["type"] == "thinking")
                            })
                        })
                    });
                if n == 0 && has_thinking {
                    return (
                        StatusCode::BAD_REQUEST,
                        axum::Json(json!({
                            "error": {
                                "type": "invalid_request_error",
                                "message": "Invalid signature in thinking block"
                            }
                        })),
                    );
                }
                assert!(
                    !has_thinking,
                    "retry after thinking-signature 400 must strip thinking blocks and top-level thinking"
                );
                (
                    StatusCode::OK,
                    axum::Json(json!({ "id": "msg_b_no_thinking_ok" })),
                )
            }
        });
        let listener_b = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr_b = listener_b.local_addr().unwrap();
        let srv_b = tokio::spawn(async move {
            let _ = axum::serve(listener_b, mock_b).await;
        });

        let make_provider = |id: &str, addr: std::net::SocketAddr, model: &str| {
            Provider::configured(
                json!({
                    "id": id,
                    "name": id,
                    "appType": "claude",
                    "apiFormat": "anthropic",
                    "settingsConfig": {
                        "env": {
                            "ANTHROPIC_BASE_URL": format!("http://{addr}"),
                            "ANTHROPIC_AUTH_TOKEN": format!("tok-{id}"),
                            "ANTHROPIC_MODEL": model
                        }
                    }
                }),
                id.to_owned(),
                Some(model.to_owned()),
                &dir,
            )
            .unwrap()
        };

        let provider_a = make_provider("p-a", addr_a, "claude-opus-5-5");
        let provider_b = make_provider("p-b", addr_b, "claude-opus-5");
        let (proxy, endpoint, token) = provider_a.start_proxy("sess-think").await.unwrap();
        proxy
            .set_static_failover_candidates(vec![provider_b.clone()])
            .await;

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let resp = client
            .post(format!("{endpoint}/{token}/v1/messages"))
            .json(&json!({
                "model": "claude-opus-5-5",
                "thinking": { "type": "enabled", "budget_tokens": 4096 },
                "messages": [
                    { "role": "user", "content": "analyze" },
                    { "role": "assistant", "content": [
                        { "type": "thinking", "thinking": "hmm", "signature": "sig-from-a" },
                        { "type": "text", "text": "step 1 done" }
                    ]},
                    { "role": "user", "content": "tool result" }
                ]
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["id"], json!("msg_b_no_thinking_ok"));
        assert_eq!(calls_b.load(Ordering::SeqCst), 2);

        // Verify non-failoverable request-side 400 (prompt too long) does NOT fail over
        let mock_c = Router::new().fallback(|| async {
            (
                StatusCode::BAD_REQUEST,
                axum::Json(json!({
                    "error": { "type": "invalid_request_error", "message": "prompt is too long" }
                })),
            )
        });
        let listener_c = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr_c = listener_c.local_addr().unwrap();
        let srv_c = tokio::spawn(async move {
            let _ = axum::serve(listener_c, mock_c).await;
        });
        let provider_c = make_provider("p-c", addr_c, "claude-opus-5-5");
        let (proxy_c, ep_c, tok_c) = provider_c.start_proxy("sess-400").await.unwrap();
        proxy_c
            .set_static_failover_candidates(vec![provider_b])
            .await;
        let resp_c = client
            .post(format!("{ep_c}/{tok_c}/v1/messages"))
            .json(&json!({ "model": "claude-opus-5-5", "messages": [] }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp_c.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            calls_b.load(Ordering::SeqCst),
            2,
            "prompt-too-long 400 must not fail over to provider B"
        );

        drop(proxy);
        drop(proxy_c);
        srv_a.abort();
        srv_b.abort();
        srv_c.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn codex_proxy_prunes_oversized_tool_images_and_retries_upstream_413() {
        let dir = std::env::temp_dir().join(format!(
            "multicc-codex-prune-proxy-{}",
            random_id::prefixed_id("t").unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let seen_bodies: Arc<tokio::sync::Mutex<Vec<Value>>> =
            Arc::new(tokio::sync::Mutex::new(Vec::new()));
        let seen_clone = Arc::clone(&seen_bodies);
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls_clone = Arc::clone(&calls);

        // Mock upstream accepts request #1 (oversized -> pre-pruned by local proxy),
        // then rejects request #2 with 413 if it still contains tool images, and
        // accepts request #3 (the aggressive-prune retry).
        let mock = Router::new().fallback(move |req: Request| {
            let seen = Arc::clone(&seen_clone);
            let calls = Arc::clone(&calls_clone);
            async move {
                let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                let bytes = to_bytes(req.into_body(), MAX_REQUEST).await.unwrap();
                let body: Value = serde_json::from_slice(&bytes).unwrap();
                seen.lock().await.push(body.clone());
                if n == 2 {
                    return (
                        StatusCode::PAYLOAD_TOO_LARGE,
                        axum::Json(json!({"error": {"message": "upstream limit"}})),
                    )
                        .into_response();
                }
                (
                    StatusCode::OK,
                    axum::Json(json!({"id": format!("resp_{n}"), "bytes": bytes.len()})),
                )
                    .into_response()
            }
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, mock).await;
        });

        let provider = Provider::configured_codex(
            json!({
                "id": "codex-test",
                "name": "Codex Test",
                "appType": "codex",
                "settingsConfig": {
                    "auth": { "OPENAI_API_KEY": "sk-test" },
                    "config": format!(
                        "model = \"gpt-5.4\"\nmodel_provider = \"custom\"\n[model_providers.custom]\nname = \"custom\"\nbase_url = \"http://{addr}\"\nenv_key = \"OPENAI_API_KEY\"\nwire_api = \"responses\"\n"
                    )
                }
            }),
            "codex-test".to_owned(),
            Some("gpt-5.4".to_owned()),
            &dir,
            &dir,
        )
        .unwrap();

        let (proxy, endpoint, token) = provider.start_proxy("sess-codex-prune").await.unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();

        // 1) >14 MiB Codex payload (4 x 4 MiB tool images + 1 user image) -> local proxy prunes oldest tool images.
        let big_img = format!("data:image/png;base64,{}", "A".repeat(4 * 1024 * 1024));
        let user_img = format!("data:image/png;base64,{}", "U".repeat(128 * 1024));
        let resp1 = client
            .post(format!("{endpoint}/responses"))
            .header("authorization", format!("Bearer {token}"))
            .json(&json!({
                "model": "gpt-5.4",
                "input": [
                    {
                        "type": "message",
                        "role": "user",
                        "content": [
                            {"type": "input_text", "text": "check this"},
                            {"type": "input_image", "image_url": user_img}
                        ]
                    },
                    {"type": "custom_tool_call_output", "call_id": "c1", "output": [{"type": "input_text", "text": "t1"}, {"type": "input_image", "image_url": big_img}]},
                    {"type": "custom_tool_call_output", "call_id": "c2", "output": [{"type": "input_text", "text": "t2"}, {"type": "input_image", "image_url": big_img}]},
                    {"type": "custom_tool_call_output", "call_id": "c3", "output": [{"type": "input_text", "text": "t3"}, {"type": "input_image", "image_url": big_img}]},
                    {"type": "custom_tool_call_output", "call_id": "c4", "output": [{"type": "input_text", "text": "t4"}, {"type": "input_image", "image_url": big_img}]}
                ]
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp1.status(), StatusCode::OK);
        let first_seen = seen_bodies.lock().await[0].clone();
        // User image kept, oldest tool images pruned, latest tool image kept.
        assert_eq!(first_seen["input"][0]["content"][1]["type"], "input_image");
        assert_eq!(first_seen["input"][1]["output"][1]["type"], "input_text");
        assert_eq!(first_seen["input"][2]["output"][1]["type"], "input_text");
        assert_eq!(first_seen["input"][3]["output"][1]["type"], "input_text");
        assert_eq!(first_seen["input"][4]["output"][1]["type"], "input_image");

        // 2) Sub-threshold payload rejected by upstream with 413 -> proxy aggressively prunes and retries once.
        let med_img = format!("data:image/png;base64,{}", "M".repeat(256 * 1024));
        let resp2 = client
            .post(format!("{endpoint}/responses"))
            .header("authorization", format!("Bearer {token}"))
            .json(&json!({
                "model": "gpt-5.4",
                "input": [
                    {"type": "custom_tool_call_output", "call_id": "m1", "output": [{"type": "input_text", "text": "old"}, {"type": "input_image", "image_url": med_img}]},
                    {"type": "custom_tool_call_output", "call_id": "m2", "output": [{"type": "input_text", "text": "new"}, {"type": "input_image", "image_url": med_img}]}
                ]
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp2.status(), StatusCode::OK);
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        let retried = seen_bodies.lock().await[2].clone();
        assert_eq!(retried["input"][0]["output"][1]["type"], "input_text");
        assert_eq!(retried["input"][1]["output"][1]["type"], "input_image");

        // 3) Unprunable >24 MiB pure-text payload -> structured 413 JSON (not empty Unknown error).
        let huge_text = "T".repeat(25 * 1024 * 1024);
        let resp3 = client
            .post(format!("{endpoint}/responses"))
            .header("authorization", format!("Bearer {token}"))
            .json(&json!({
                "model": "gpt-5.4",
                "input": [
                    {"type": "message", "role": "user", "content": [{"type": "input_text", "text": huge_text}]}
                ]
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp3.status(), StatusCode::PAYLOAD_TOO_LARGE);
        let err_json: Value = resp3.json().await.unwrap();
        assert_eq!(err_json["code"], "PAYLOAD_TOO_LARGE");
        assert!(err_json["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("请求体过大"));

        drop(proxy);
        srv.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
