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

#[derive(Clone, Debug)]
pub(super) enum SmartCrossCliDecision {
    NotApplicable,
    Reuse(SmartCrossCliPlan),
    Selected(SmartCrossCliPlan),
    Exhausted,
}

impl SmartCrossCliDecision {
    pub(super) fn into_plan(self) -> Option<SmartCrossCliPlan> {
        match self {
            Self::Reuse(plan) | Self::Selected(plan) => Some(plan),
            Self::NotApplicable | Self::Exhausted => None,
        }
    }
}

/// Whether the selection enables the line the last route locked. An agy
/// account's own line is enabled with the lane's row.
fn selection_enables_line(selection: &Value, pid: &str, home_cli: &str) -> bool {
    selection["candidates"].as_array().is_some_and(|rows| {
        rows.iter().any(|row| {
            let row_id = row["providerId"].as_str().map(str::trim);
            let named = row_id == Some(pid)
                || (multicc_core::agy_accounts::line_account(pid).is_some()
                    && row_id == Some("agy-native:agy"));
            row["enabled"] != false
                && named
                && multicc_core::cli_capability::name_of(row["cli"].as_str().unwrap_or(home_cli))
                    == home_cli
        })
    })
}

/// A saved route may outlive its account. A legacy bare lock refers to the
/// session's current account, or to the machine login if there is no pin.
fn agy_lock_available(
    home: &Path,
    record: &Value,
    pid: &str,
    accounts: &[String],
    logins: &LocalLogins,
) -> bool {
    if let Some(account) = multicc_core::agy_accounts::line_account(pid) {
        return accounts.iter().any(|id| id == account);
    }
    pid == "agy-native:agy"
        && effective_agy_account_id(home, record)
            .map_or(!logins.agy_disabled, |id| accounts.contains(&id))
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
    /// True for official local-CLI passthrough lines (`codex-official`, local
    /// terminal `claude-official`) that keep `protocol` = `"codex"`/`"claude"`
    /// for egress/event consistency while bypassing the managed HTTP proxy.
    native_passthrough: bool,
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
    pub(super) fn local_endpoint(&self) -> Option<crate::app::web2api::Endpoint> {
        crate::app::web2api::Endpoint::of(&self.provider)
    }

    /// 这条线路的流式空闲超时（毫秒）：`settingsConfig.streamIdleTimeoutMs`，
    /// 给那种整段生成完才回数据的上游（本机 Web2API 转发 Gemini）放宽用。
    pub(super) fn stream_idle_timeout_ms(&self) -> u64 {
        stream_idle_timeout_ms_of(&self.provider)
    }

    /// 解析当前线路的出站网络域（上游 URL、代理地址、归一化 `egress_key`）。
    pub(in crate::ws_chat_native) async fn egress_target(
        &self,
        app: Option<&crate::app::App>,
    ) -> crate::ws_chat_native::network_guard::EgressTarget {
        #[cfg(test)]
        let explicit = self.official_base_url.as_deref();
        #[cfg(not(test))]
        let explicit: Option<&str> = None;
        crate::ws_chat_native::network_guard::resolve_provider_egress(
            app,
            self.protocol,
            &self.provider,
            explicit,
        )
        .await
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
    /// 若当前处于 24h 缓存保护锁内（首轮且未触发升/降档、冷却或破锁词），返回 `Reuse(plan)` 显式恢复锁定线路与模型/强度。
    pub(super) async fn plan_smart_cross_cli_route(
        app: &Arc<crate::app::App>,
        record: &V,
        prompt: &str,
        attempted_providers: &[String],
        attempted_clis: &[String],
        active_turn_tier: Option<&str>,
    ) -> Result<SmartCrossCliDecision, String> {
        let root = &app.data_root;
        let home = &app.home_dir;
        let Some(sel) = effective_smart_selection(root, home, record) else {
            return Ok(SmartCrossCliDecision::NotApplicable);
        };
        if sel["cliSwitch"].as_str() != Some("routing") {
            return Ok(SmartCrossCliDecision::NotApplicable);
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
        let logins = local_logins(root).await?;
        // The pool only reads stored data; have what is on disk refreshed when
        // it is old. Nothing here blocks the decision.
        let pool_has_lane = |lane: &str| {
            home_cli == lane
                || sel["candidates"].as_array().is_some_and(|rows| {
                    rows.iter().any(|row| {
                        row["enabled"] != false
                            && row["cli"]
                                .as_str()
                                .map(multicc_core::cli_capability::name_of)
                                .as_deref()
                                == Some(lane)
                    })
                })
        };
        let agy_accounts = if pool_has_lane("agy") {
            let account_home = home.to_owned();
            let account_record = record_json.clone();
            let accounts = tokio::task::spawn_blocking(move || {
                agy_pool_accounts(&account_home, &account_record)
            })
            .await
            .map_err(|error| error.to_string())?;
            if accounts.is_empty()
                && !logins.agy_disabled
                && effective_agy_account_id(home, &record_json).is_none()
            {
                multicc_cli_relay::agy_quota::maybe_refresh_in_background(home, None, now);
            }
            for account in &accounts {
                multicc_cli_relay::agy_quota::maybe_refresh_in_background(home, Some(account), now);
                ensure_agy_model_cache(home, account).await;
            }
            accounts
        } else {
            Vec::new()
        };
        if pool_has_lane("opencode") {
            crate::app::quota_routes::ensure_opencode_quota_for_routing(app).await;
        }
        for lane in ["codebuddy", "grok"] {
            if pool_has_lane(lane) {
                crate::app::model_catalogs::ensure_lane_listing(app, lane, 30.0 * 60_000.0).await;
            }
        }

        // 首轮在 24h 缓存保护窗口内且原 CLI 线路仍启用且健康时，显式返回 `Reuse(plan)`
        // 恢复锁定的 `(cli, providerId, model, effort)`，避免 Codex/官方线回退到静态顺序加载。
        if attempted_providers.is_empty()
            && attempted_clis.is_empty()
            && reeval_interval > 0.0
            && tier_nudge.is_none()
            && sel["sticky"] != false
        {
            let key_matches = multicc_core::auto_provider_selection_key::keys_match(
                record_json["autoProviderLastRoute"]["selectionKey"].as_str(),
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
                    let locked_enabled = selection_enables_line(&sel, pid, &home_cli)
                        && (home_cli != "agy"
                            || agy_lock_available(home, &record_json, pid, &agy_accounts, &logins));
                    let idle = now - ts;
                    if locked_enabled
                        && !logins.terminal_disabled(pid)
                        && idle >= -600_000.0
                        && idle < reeval_interval
                    {
                        let locked_model = record_json["autoProviderLastRoute"]["model"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToOwned::to_owned);
                        let locked_effort = record_json["autoProviderLastRoute"]["lastTurn"]
                            ["effort"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToOwned::to_owned);
                        let route_eval = multicc_core::route_health::evaluate_route(
                            Some(root),
                            &home_cli,
                            pid,
                            locked_model.as_deref(),
                            now,
                        );
                        let lock_hard_blocked = route_eval.hard_blocked;
                        let lock_cooling = route_eval.state == "cooling_down";
                        let limit_entries = load_limit_entries(root);
                        let lock_exhausted = is_candidate_unfit_for_reuse(
                            &limit_entries,
                            home,
                            &record_json,
                            &home_cli,
                            pid,
                            locked_model.as_deref(),
                            now,
                        );
                        if !lock_hard_blocked
                            && !lock_exhausted
                            && !multicc_core::smart_routing::should_break_cache_lock(
                                prompt,
                                turn_count.max(1),
                                tier_nudge,
                                lock_cooling,
                            )
                        {
                            let locked_tier = last_route_tier(&record_json);
                            let locked_name = record_json["autoProviderLastRoute"]["providerName"]
                                .as_str()
                                .unwrap_or(pid);
                            let cached_trace = json!({
                                "version": 1,
                                "request": {
                                    "homeCli": home_cli,
                                    "preference": routing["preference"].as_str().unwrap_or("balanced"),
                                    "sticky": true,
                                    "stickyProviderId": pid,
                                    "lockedModel": locked_model,
                                    "reevalIntervalMs": reeval_interval,
                                    "idleMs": idle.max(0.0).round(),
                                    "promptText": multicc_core::smart_routing::clip_trace_text(prompt, 2400),
                                },
                                "evaluator": {
                                    "source": "cache_lock",
                                    "tier": locked_tier.map(|t| t.as_str()),
                                    "tierLabel": locked_tier.map(|t| t.zh_label()),
                                    "reason": "处于缓存保护窗口内，直接复用上次智能线路以保护 Prompt Cache",
                                },
                                "response": {
                                    "chosen": {
                                        "cli": home_cli,
                                        "providerId": pid,
                                        "providerName": locked_name,
                                        "model": locked_model,
                                        "effort": locked_effort,
                                    },
                                    "reasonSummary": format!(
                                        "缓存保护窗口内复用 {} / {}",
                                        locked_name,
                                        locked_model.as_deref().unwrap_or("默认模型")
                                    ),
                                },
                            });
                            return Ok(SmartCrossCliDecision::Reuse(SmartCrossCliPlan {
                                cli: home_cli,
                                provider_id: pid.to_owned(),
                                model: locked_model,
                                effort: locked_effort,
                                smart_route: SmartRouteMeta {
                                    tier: locked_tier.map(|t| t.as_str().to_owned()),
                                    preferred_tier: None,
                                    routing: json!({
                                        "source": "smart",
                                        "evaluatorSource": "cache_lock",
                                        "tier": locked_tier.map(|t| t.as_str()),
                                        "tierLabel": locked_tier.map(|t| t.zh_label()),
                                        "evalReason": "处于缓存保护窗口内，直接复用上次智能线路以保护 Prompt Cache",
                                        "cacheLocked": true,
                                        "reasonSummary": format!("缓存保护窗口内复用 {locked_name}"),
                                        "trace": cached_trace,
                                    }),
                                },
                            }));
                        }
                    }
                }
            }
        }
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
                // Already-attempted lines stay in the pool so `LinePolicy` excludes
                // them consistently for both the Aux table and `select_best` (recording
                // them in `skipped` with reason `"already_attempted"`).
                &[],
                &attempted_c_owned,
            )
        })
        .await
        .map_err(|error| error.to_string())?;

        if smart_candidates.is_empty() {
            return Ok(SmartCrossCliDecision::Exhausted);
        }
        for candidate in &smart_candidates {
            if needs_balance_refresh(candidate, now) {
                crate::app::provider_balance::refresh_for_routing(
                    app,
                    &candidate.cli,
                    &candidate.provider_id,
                );
            }
        }

        let allow_auto_effort = routing["allowAutoEffort"] != false;
        let sticky_pid = (sel["sticky"] != false
            && multicc_core::auto_provider_selection_key::keys_match(
                record_json["autoProviderLastRoute"]["selectionKey"].as_str(),
                &record_json["providerSelection"],
            ))
        .then(|| {
            record_json["autoProviderLastRoute"]["providerId"]
                .as_str()
                .map(ToOwned::to_owned)
        })
        .flatten();
        // The Aux table and the pick read the same line rules.
        // Native gateway does not track in-session background tasks yet, so
        // `background_active` stays false here.
        let line_policy = multicc_core::smart_routing::LinePolicy {
            home_cli: home_cli.clone(),
            allow_cross_cli: true,
            background_active: false,
            attempted_provider_ids: attempted_providers.to_vec(),
        };
        if smart_candidates
            .iter()
            .all(|c| line_policy.exclusion(c).is_some())
        {
            return Ok(SmartCrossCliDecision::Exhausted);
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
        // Failover retries without custom natural-language rules skip another
        // Aux LLM round-trip and reuse the CURRENT turn's tier (falling back to
        // historical `session_tier` only when unavailable) with local smart
        // scoring (`previous_failed = true`), keeping retries instant without
        // overwriting the current turn's complexity assessment with a stale tier.
        let external_verdict = if previous_failed && custom_rules.is_none() {
            active_turn_tier
                .and_then(parse_task_tier)
                .or(session_tier)
                .map(multicc_core::smart_routing::failover_inherited_verdict)
        } else {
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
            sticky_provider_id: sticky_pid,
            sticky: sel["sticky"] != false,
            prefer_max_quota: sel["preferMaxQuota"] != false,
            allow_auto_effort,
            allow_cross_cli: line_policy.allow_cross_cli,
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
            return Ok(SmartCrossCliDecision::Exhausted);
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
        Ok(SmartCrossCliDecision::Selected(SmartCrossCliPlan {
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
                // Same OAuth refresh the pool loader runs before `choose`, so a
                // planned/reused official account never launches with an
                // expired token.
                refresh_expired_claude_candidates(
                    app,
                    &json!({ "candidates": [{ "providerId": plan.provider_id }] }),
                    &[],
                )
                .await;
                let mut loaded = tokio::task::spawn_blocking(move || {
                    let list = stored_catalog(&root)?.unwrap_or_default();
                    let Some(config) =
                        lookup_claude_provider(&root, &home, &list, &plan_owned.provider_id)?
                    else {
                        return Err("provider_not_found".to_string());
                    };
                    let fallback_name = config["name"]
                        .as_str()
                        .unwrap_or(&plan_owned.provider_id)
                        .to_owned();
                    let mut p = Self::configured_claude(
                        config,
                        plan_owned.provider_id.clone(),
                        plan_owned.model.clone(),
                        &home,
                        &root,
                    )?;
                    if let Some(provider) = p.as_mut() {
                        if let Some(effort) = plan_owned.effort.clone() {
                            provider.effort = Some(effort);
                        }
                    } else {
                        p = Some(Self::make_native_claude_official(
                            &root,
                            plan_owned.provider_id.clone(),
                            fallback_name,
                            plan_owned.model.clone(),
                            plan_owned.effort.clone(),
                        ));
                    }
                    Ok(p)
                })
                .await
                .map_err(|error| error.to_string())??;
                if let Some(provider) = loaded.as_mut() {
                    if !provider.is_native_claude_official() {
                        provider.subagent =
                            Self::load_claude_subagent(&app.data_root, &app.home_dir, record).await;
                    }
                }
                loaded
            }
            "codex" => {
                if plan.provider_id == "codex-official" {
                    Some(Self::make_native_codex_official(
                        &root,
                        plan.model.clone(),
                        plan.effort.clone(),
                    ))
                } else {
                    let mut loaded = tokio::task::spawn_blocking(move || {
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
                        if let Some(effort) = plan_owned.effort.clone() {
                            p.effort = Some(effort);
                        }
                        Ok(Some(p))
                    })
                    .await
                    .map_err(|error| error.to_string())??;
                    if let Some(provider) = loaded.as_mut() {
                        provider.subagent =
                            Self::load_codex_subagent(&app.data_root, &app.home_dir, record).await;
                    }
                    loaded
                }
            }
            lane => {
                let lane_owned = lane.to_owned();
                tokio::task::spawn_blocking(move || {
                    if multicc_core::provider_registry::NativeProviderLine::parse(
                        &plan_owned.provider_id,
                    )
                    .is_some_and(|line| line.cli() == lane_owned)
                        || multicc_core::provider_catalog::is_official_provider_id(
                            &lane_owned,
                            Some(&json!(plan_owned.provider_id)),
                        )
                        || (lane_owned == "agy"
                            && multicc_core::agy_accounts::line_account(&plan_owned.provider_id)
                                .is_some())
                    {
                        let mut p = Self::make_native_line(
                            &root,
                            &lane_owned,
                            plan_owned.provider_id.clone(),
                            plan_owned.model.clone(),
                        );
                        if lane_owned == "agy" {
                            let account =
                                multicc_core::agy_accounts::line_account(&plan_owned.provider_id);
                            let (agy_name, _, _) = agy_provider_info(&home, account);
                            if !agy_name.is_empty() {
                                p.name = agy_name;
                            }
                        }
                        if let Some(effort) = plan_owned.effort.clone() {
                            p.effort = Some(effort);
                        }
                        return Ok::<Option<Self>, String>(Some(p));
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

    pub(super) fn is_native_codex_official(&self) -> bool {
        self.protocol == "codex" && self.native_passthrough
    }

    pub(super) fn is_native_claude_official(&self) -> bool {
        self.protocol == "claude" && self.native_passthrough
    }

    fn make_native_claude_official(
        root: &Path,
        id: String,
        name: String,
        model: Option<String>,
        effort: Option<String>,
    ) -> Self {
        let revision = provider_attempt_identity::provider_revision(&JsString::from_rust_str(
            &format!("claude:official:{id}:{}", model.as_deref().unwrap_or("")),
        ));
        Self {
            id,
            name,
            model,
            effort,
            claude_workflow: None,
            revision,
            provider: Value::Null,
            env: Value::Null,
            codex_credential: None,
            claude_official_token: None,
            #[cfg(test)]
            official_base_url: None,
            subagent: None,
            protocol: "claude",
            native_passthrough: true,
            data_root: root.to_path_buf(),
            vendor_env: Vec::new(),
            vendor_redactions: Vec::new(),
            smart_route: None,
        }
    }

    fn make_native_codex_official(
        root: &Path,
        model: Option<String>,
        effort: Option<String>,
    ) -> Self {
        let revision = provider_attempt_identity::provider_revision(&JsString::from_rust_str(
            &format!("codex:official:{}", model.as_deref().unwrap_or("")),
        ));
        Self {
            id: "codex-official".to_string(),
            name: "Codex Official".to_string(),
            model,
            effort,
            claude_workflow: None,
            revision,
            provider: Value::Null,
            env: Value::Null,
            codex_credential: None,
            claude_official_token: None,
            #[cfg(test)]
            official_base_url: None,
            subagent: None,
            protocol: "codex",
            native_passthrough: true,
            data_root: root.to_path_buf(),
            vendor_env: Vec::new(),
            vendor_redactions: Vec::new(),
            smart_route: None,
        }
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
            native_passthrough: false,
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
            native_passthrough: false,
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
        let any_cooling_egress = multicc_core::route_health::has_cooling_egress(Some(root), now);
        let limit_entries = load_limit_entries(root);
        let mut healthy = Vec::new();
        let mut cooling = Vec::new();
        for (_, _, id, model) in lane_candidates {
            if is_attempted(&id) {
                continue;
            }
            let effective_model = model.clone().or_else(|| record_model.clone());
            if is_candidate_exhausted(
                &limit_entries,
                home,
                &record_json,
                lane,
                &id,
                effective_model.as_deref(),
                now,
            ) {
                continue;
            }
            let egress_key = if any_cooling_egress {
                provider_catalog::lookup(root, home, lane, &id)
                    .ok()
                    .flatten()
                    .map(|row| crate::ws_chat_native::network_guard::quick_egress_key(lane, &row))
            } else {
                None
            };
            let health = multicc_core::route_health::evaluate_route_with_egress(
                Some(root),
                lane,
                &id,
                effective_model.as_deref(),
                egress_key.as_deref(),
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
                native_passthrough: false,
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
            native_passthrough: false,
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
        let is_official = provider["isOfficial"] == true
            || provider["builtinOfficial"] == true
            || multicc_core::provider_catalog::is_official_provider_id("codex", Some(&json!(id)))
            || multicc_core::provider_catalog::official_codex(&provider);
        let model = multicc_core::provider_catalog::resolve_codex_model(
            home,
            &provider,
            is_official,
            model,
        );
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
            native_passthrough: false,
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

#[cfg(test)]
mod lane_tests;
mod proxy;
mod selection_pool;
pub(in crate::ws_chat_native) use proxy::*;
#[cfg(test)]
pub(crate) use selection_pool::resolve_provider_name;
pub(in crate::ws_chat_native) use selection_pool::*;
pub(crate) use selection_pool::{
    provider_names, provider_names_with_home, resolve_provider_name_in,
};

#[cfg(test)]
mod tests;
