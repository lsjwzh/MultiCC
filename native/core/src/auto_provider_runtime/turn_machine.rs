use super::*;

/// Per-session state of one turn closure.
pub(super) struct Turn {
    pub(super) session_id: String,
    pub(super) turn_id: Value,
    pub(super) cli: String,
    pub(super) selection: Value,
    pub(super) candidates: Vec<Value>,
    pub(super) other_lanes: Vec<Value>,
    pub(super) routing: Value,
    pub(super) preferred_tier: Value,
    pub(super) ladder: Value,
    pub(super) by_price: bool,
    pub(super) price_tiered: bool,
    pub(super) smart_mode: bool,
    pub(super) prompt_text: String,
    pub(super) tier_nudge: Option<smart_routing::TierNudge>,
    pub(super) now_ms: f64,
    pub(super) attempted: Vec<Value>,
    pub(super) pending: Option<Value>,
    pub(super) current: Option<Value>,
    pub(super) physical_attempt: i64,
    pub(super) selection_failure_reason: Option<String>,
}

/// The per-session route state and the turns that read it. One instance per
/// `createAutoProviderRuntime` call, exactly like the JS closure it replaced.
#[derive(Default)]
pub struct Runtime {
    pub(super) sticky: BTreeMap<String, String>,
    pub(super) current: BTreeMap<String, Value>,
    pub(super) selection_key: BTreeMap<String, Value>,
    pub(super) pending: BTreeMap<String, Value>,
    pub(super) seed_lane: BTreeMap<String, Value>,
    pub(super) hops: BTreeMap<String, i64>,
    pub(super) hop_request: BTreeMap<String, String>,
    pub(super) smart_locks: BTreeMap<String, SmartSessionLock>,
    pub(super) health: RouteHealthLedger,
    pub(super) turns: BTreeMap<u64, Turn>,
    pub(super) next_turn: u64,
}

impl Runtime {
    /// 尝试在缓存保留期（默认 24 小时）内复用会话当前已锁定的智能线路，避免任务进行中频繁切换破坏 Prompt Cache。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_reuse_smart_lock(
        &mut self,
        session_id: &str,
        home_cli: &str,
        selection: &Value,
        candidates: &[Value],
        prompt_text: &str,
        now_ms: f64,
        attempted: &[Value],
        tier_nudge: Option<smart_routing::TierNudge>,
    ) -> Option<(Value, Value)> {
        let interval = smart_reeval_interval_ms(selection);
        if interval <= 0.0 || tier_nudge.is_some() {
            return None;
        }
        let lock = self.smart_locks.get(session_id)?.clone();
        if lock.cli != home_cli {
            return None;
        }
        let anchor = if lock.last_active_at_ms.is_finite() && lock.last_active_at_ms > 0.0 {
            lock.last_active_at_ms
        } else {
            lock.decided_at_ms
        };
        let idle_ms = now_ms - anchor;
        // 超过缓存保留时间（或时钟回拨超过 10 分钟），触发重新智能判定
        if !idle_ms.is_finite() || idle_ms >= interval || idle_ms < -600_000.0 {
            return None;
        }
        // 本轮若包含显式升/降档、高强度提示或纠错/重试信号，允许提前破锁重评（轻量检测，不跑完整本地打分）
        if smart_routing::should_break_cache_lock(prompt_text, 1, tier_nudge, false) {
            return None;
        }
        let candidate = candidates.iter().find(|c| {
            lane_of(c, home_cli) == lock.cli
                && field(Some(c), "providerId").map(js_string).as_deref()
                    == Some(lock.provider_id.as_str())
                && field(Some(c), "enabled") != Some(&Value::Bool(false))
                && !is_exhausted(c)
                && !contains_value(attempted, &provider_id_of(c))
        })?;
        // 锁定线路若当前处于异常冷却期，提前破锁触发重新判定
        let lock_health =
            self.health
                .evaluate_route(&lock.cli, &lock.provider_id, lock.model.as_deref(), now_ms);
        if lock_health.state == "cooling_down" {
            return None;
        }
        // 锁定线路若已接近耗尽（>= 90%），提前破锁重评切换宽裕线路
        if field(Some(candidate), "usedPercent")
            .and_then(Value::as_f64)
            .is_some_and(|u| u >= crate::auto_provider_policy::NEAR_LIMIT_PERCENT)
        {
            return None;
        }
        let mut reused = candidate.clone();
        if let Some(obj) = reused.as_object_mut() {
            if let Some(m) = &lock.model {
                obj.insert("model".to_string(), Value::String(m.clone()));
            }
            if let Some(e) = &lock.effort {
                obj.insert("effort".to_string(), Value::String(e.clone()));
            }
        }
        if let Some(entry) = self.smart_locks.get_mut(session_id) {
            entry.last_active_at_ms = now_ms;
        }
        let remaining_hours = ((interval - idle_ms.max(0.0)) / 3_600_000.0).max(0.1);
        let provider_label = field(Some(&reused), "providerName")
            .filter(|v| truthy(v))
            .map(js_string)
            .unwrap_or_else(|| lock.provider_id.clone());
        let model_label = lock
            .model
            .as_deref()
            .or_else(|| field(Some(&reused), "model").and_then(Value::as_str))
            .unwrap_or("默认模型");
        let summary = format!(
            "缓存保护期内复用当前线路：{} / {}（约 {:.1} 小时后重新智能评估）",
            provider_label, model_label, remaining_hours
        );
        let decision = json!({
            "source": "smart_cached",
            "cacheLocked": true,
            "decidedAt": lock.decided_at_ms,
            "lastActiveAt": now_ms,
            "reevalIntervalMs": interval,
            "reasonSummary": summary,
            "chosenEffort": lock.effort,
        });
        Some((reused, decision))
    }

    /// 判断当前会话这一轮是否需要触发智能判定（如 Aux 语义评估）。
    /// 当会话处于 24h Prompt Cache 锁定窗口内且未触发显式高强度或纠错升级时返回 `false`，
    /// 避免任务进行中产生无谓的 Aux 延迟或破坏缓存。
    pub fn needs_smart_eval(&self, request: &Value) -> bool {
        let session_id = field_text(Some(request), "sessionId").unwrap_or_default();
        let selection = field(Some(request), "selection").unwrap_or(&Value::Null);
        if !is_smart_routing(selection) {
            return false;
        }
        let prompt_text = field(Some(request), "promptText")
            .or_else(|| field(Some(request), "text"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let eval_input = TaskEvalInput {
            text: prompt_text.to_string(),
            turn_count: 1,
            custom_rules: field(Some(selection), "routing")
                .and_then(|r| field(Some(r), "customRules"))
                .and_then(Value::as_str)
                .and_then(smart_routing::clean_custom_rules),
            tier_nudge: smart_routing::TierNudge::parse(
                field(Some(request), "tierNudge").and_then(Value::as_str),
            ),
            ..Default::default()
        };
        // Skip（免评估）和 Inherit（继承上次档位）都不需要一次 Aux 往返：
        // 前者本地规则秒判，后者由 `choose_smart` 合成继承判定。
        let session_tier = self
            .smart_locks
            .get(&session_id)
            .and_then(|lock| lock.tier)
            .or_else(|| {
                field(Some(request), "lastRoute")
                    .and_then(|last| field(Some(last), "tier"))
                    .and_then(Value::as_str)
                    .and_then(parse_tier_text)
            });
        if smart_routing::aux_gate(&eval_input, session_tier) != AuxGate::Eval {
            return false;
        }
        let interval = smart_reeval_interval_ms(selection);
        if interval <= 0.0 || session_id.is_empty() {
            return true;
        }
        let now_ms = field(Some(request), "now").map(js_to_number).unwrap_or(0.0);
        let lock_ts = self
            .smart_locks
            .get(&session_id)
            .map(|l| l.last_active_at_ms.max(l.decided_at_ms))
            .or_else(|| {
                let last = field(Some(request), "lastRoute")?;
                field(Some(last), "lastActiveAt")
                    .or_else(|| field(Some(last), "decidedAt"))
                    .and_then(Value::as_f64)
                    .filter(|n| n.is_finite() && *n > 0.0)
            });
        let Some(last_ts) = lock_ts else {
            return true;
        };
        let idle = now_ms - last_ts;
        if !(idle >= -600_000.0 && idle < interval) {
            return true;
        }
        // 若当前锁定线路正处于异常冷却期，立即破锁触发重新判定
        let lock_cooling = self.smart_locks.get(&session_id).is_some_and(|lock| {
            self.health
                .evaluate_route(&lock.cli, &lock.provider_id, lock.model.as_deref(), now_ms)
                .state
                == "cooling_down"
        });
        // 在 24h 锁内，仅当用户显式升/降档、线路冷却或显式要求深度思考/纠错重试时破锁重评
        smart_routing::should_break_cache_lock(prompt_text, 1, eval_input.tier_nudge, lock_cooling)
    }

    /// 返回当前活跃的线路异常/恢复摘要，供 Aux 评估上下文构建与缓存指纹使用。
    pub fn health_context_notes(&self, now_ms: f64) -> Vec<String> {
        let snap = self.health.status_snapshot(now_ms);
        let mut notes = Vec::new();
        for key in ["active", "recentlyRecovered"] {
            if let Some(arr) = snap.get(key).and_then(Value::as_array) {
                for item in arr {
                    if let Some(note) = item.get("contextNote").and_then(Value::as_str) {
                        if !note.is_empty() && !notes.iter().any(|n| n == note) {
                            notes.push(note.to_string());
                        }
                    }
                }
            }
        }
        notes
    }

    pub(super) fn record_smart_lock(
        &mut self,
        session_id: &str,
        cli: &str,
        picked: &Value,
        decision: &Value,
        now_ms: f64,
    ) {
        let Some(pid) = field(Some(picked), "providerId")
            .filter(|v| truthy(v))
            .map(js_string)
        else {
            return;
        };
        let model = field(Some(picked), "model")
            .filter(|v| truthy(v))
            .map(js_string);
        let effort = field(Some(picked), "effort")
            .filter(|v| truthy(v))
            .map(js_string);
        self.smart_locks.insert(
            session_id.to_string(),
            SmartSessionLock {
                cli: cli.to_string(),
                provider_id: pid,
                model,
                effort,
                tier: field(Some(decision), "tier")
                    .and_then(Value::as_str)
                    .and_then(parse_tier_text),
                decided_at_ms: now_ms,
                last_active_at_ms: now_ms,
            },
        );
    }
    /// `syncSelection` first half: reset this session's route state when its
    /// policy key changed, then say what host fact (if any) the second half
    /// needs.
    pub fn sync_prepare(&mut self, request: &Value) -> Value {
        let session_id = field_text(Some(request), "sessionId").unwrap_or_default();
        let key = field(Some(request), "key").cloned().unwrap_or(Value::Null);
        let cli = field(Some(request), "cli")
            .map(js_string)
            .unwrap_or_else(|| "claude".to_string());
        let selection = field(Some(request), "selection")
            .cloned()
            .unwrap_or(Value::Null);
        let last = field(Some(request), "lastRoute")
            .cloned()
            .unwrap_or(Value::Null);
        let has_key_field = field(Some(request), "lastRouteHasSelectionKey")
            .map(truthy)
            .unwrap_or(false);
        if crate::auto_provider_selection_key::key_values_match(
            self.selection_key.get(&session_id),
            Some(&key),
        ) {
            return record(vec![("action", text("same"))]);
        }
        let first_seen = !self.selection_key.contains_key(&session_id);
        self.sticky.remove(&session_id);
        self.current.remove(&session_id);
        self.pending.remove(&session_id);
        self.seed_lane.remove(&session_id);
        self.hops.remove(&session_id);
        self.hop_request.remove(&session_id);
        self.smart_locks.remove(&session_id);
        self.selection_key.insert(session_id.clone(), key.clone());
        if !truthy(&last) {
            // seedFromPool also needs a `lastGoodRoute` lookup; JavaScript owns
            // that call and reports back through `sync_finish_seed`.
            let want = truthy(&key) && sticky_enabled(&selection);
            return record(vec![("action", text("seed")), ("want", Value::Bool(want))]);
        }
        if !first_seen || !truthy(&key) || !sticky_enabled(&selection) {
            return record(vec![("action", text("none"))]);
        }
        if let Some(last_cli) = field(Some(&last), "cli") {
            if truthy(last_cli) && js_string(last_cli) != cli {
                return record(vec![("action", text("none"))]);
            }
        }
        let candidates = list_of(field(Some(&selection), "candidates"));
        let last_provider = field(Some(&last), "providerId");
        let found = candidates.iter().find(|item| {
            if field(Some(item), "enabled") == Some(&Value::Bool(false)) {
                return false;
            }
            if !strict_eq(field(Some(item), "providerId"), last_provider) {
                return false;
            }
            match field(Some(item), "cli") {
                Some(item_cli) if truthy(item_cli) => js_string(item_cli) == cli,
                _ => true,
            }
        });
        let Some(candidate) = found else {
            return record(vec![("action", text("none"))]);
        };
        if has_key_field {
            let matches = crate::auto_provider_selection_key::key_values_match(
                field(Some(&last), "selectionKey"),
                Some(&key),
            );
            if matches {
                if let Some(provider) = field(Some(candidate), "providerId") {
                    let pid = js_string(provider);
                    self.sticky.insert(session_id.clone(), pid.clone());
                    if is_smart_routing(&selection) {
                        let decided_at = field(Some(&last), "decidedAt")
                            .or_else(|| field(Some(&last), "lastActiveAt"))
                            .map(js_to_number)
                            .filter(|n| n.is_finite() && *n > 0.0);
                        if let Some(ts) = decided_at {
                            let active_ts = field(Some(&last), "lastActiveAt")
                                .map(js_to_number)
                                .filter(|n| n.is_finite() && *n > 0.0)
                                .unwrap_or(ts);
                            self.smart_locks.insert(
                                session_id,
                                SmartSessionLock {
                                    cli: cli.clone(),
                                    provider_id: pid,
                                    model: field(Some(&last), "model")
                                        .filter(|v| truthy(v))
                                        .map(js_string),
                                    effort: field(Some(&last), "effort")
                                        .filter(|v| truthy(v))
                                        .map(js_string),
                                    tier: field(Some(&last), "tier")
                                        .and_then(Value::as_str)
                                        .and_then(parse_tier_text),
                                    decided_at_ms: ts,
                                    last_active_at_ms: active_ts,
                                },
                            );
                        }
                    }
                }
            }
            return record(vec![("action", text("none"))]);
        }
        record(vec![
            ("action", text("legacy")),
            (
                "candidate",
                record(vec![
                    (
                        "providerId",
                        field(Some(candidate), "providerId")
                            .cloned()
                            .unwrap_or(Value::Null),
                    ),
                    (
                        "model",
                        field(Some(candidate), "model")
                            .cloned()
                            .unwrap_or(Value::Null),
                    ),
                    (
                        "autoModel",
                        Value::Bool(truthy_opt(field(Some(candidate), "autoModel"))),
                    ),
                    ("cli", Value::String(cli)),
                ]),
            ),
        ])
    }

    /// `seedFromPool` second half, once JavaScript has the pool-memory record.
    pub fn sync_finish_seed(&mut self, request: &Value) -> Value {
        let session_id = field_text(Some(request), "sessionId").unwrap_or_default();
        let cli = field(Some(request), "cli")
            .map(js_string)
            .unwrap_or_else(|| "claude".to_string());
        let selection = field(Some(request), "selection")
            .cloned()
            .unwrap_or(Value::Null);
        let Some(seed) = field(Some(request), "seed").filter(|seed| truthy(seed)) else {
            return envelope(Value::Null, Vec::new());
        };
        let Some(provider) = field(Some(seed), "providerId").filter(|value| truthy(value)) else {
            return envelope(Value::Null, Vec::new());
        };
        let seed_cli = match field(Some(seed), "cli") {
            Some(value) if truthy(value) => js_string(value),
            _ => cli.clone(),
        };
        let candidates = list_of(field(Some(&selection), "candidates"));
        let known = candidates.iter().any(|item| {
            field(Some(item), "enabled") != Some(&Value::Bool(false))
                && strict_eq(field(Some(item), "providerId"), Some(provider))
                && {
                    let lane = match field(Some(item), "cli") {
                        Some(value) if truthy(value) => js_string(value),
                        _ => cli.clone(),
                    };
                    lane == seed_cli
                }
        });
        if !known {
            return envelope(Value::Null, Vec::new());
        }
        if seed_cli == cli {
            self.sticky.insert(session_id.clone(), js_string(provider));
        } else if cli_switch(&selection).is_some() && !routing_configured(&selection) {
            self.seed_lane.insert(
                session_id.clone(),
                record(vec![
                    ("cli", Value::String(seed_cli.clone())),
                    ("providerId", provider.clone()),
                ]),
            );
        } else {
            return envelope(Value::Null, Vec::new());
        }
        let fields = record(vec![
            ("sessionId", Value::String(session_id.clone())),
            ("cli", Value::String(seed_cli)),
            ("providerId", provider.clone()),
            ("succeededAt", or_null(field(Some(seed), "succeededAt"))),
        ]);
        envelope(
            Value::Null,
            vec![info_effect("auto_provider_pool_memory_seed", fields)],
        )
    }

    /// The legacy (unsigned) route match: the persisted model must still be one
    /// the line runs.
    pub fn sync_finish_legacy(&mut self, request: &Value) -> Value {
        let session_id = field_text(Some(request), "sessionId").unwrap_or_default();
        if !field(Some(request), "found").map(truthy).unwrap_or(false) {
            return envelope(Value::Null, Vec::new());
        }
        let choices = list_of(field(Some(request), "choices"));
        let model = field(Some(request), "model")
            .cloned()
            .unwrap_or(Value::Null);
        let last_model = field(Some(request), "lastModel")
            .cloned()
            .unwrap_or(Value::Null);
        let matches = if choices.is_empty() {
            or_null(Some(&last_model)) == model
        } else {
            contains_value(&choices, &last_model)
        };
        if matches {
            if let Some(provider) = field(Some(request), "providerId") {
                self.sticky.insert(session_id, js_string(provider));
            }
        }
        envelope(Value::Null, Vec::new())
    }

    /// `planTurn`: may this turn run on another lane?
    pub fn plan_turn(&mut self, request: &Value) -> Value {
        let session_id = field_text(Some(request), "sessionId").unwrap_or_default();
        let cli = field(Some(request), "cli")
            .map(js_string)
            .unwrap_or_else(|| "claude".to_string());
        let selection = field(Some(request), "selection")
            .cloned()
            .unwrap_or(Value::Null);
        let candidates = list_of(field(Some(request), "candidates"));
        let ladder = field(Some(request), "ladder")
            .cloned()
            .unwrap_or(Value::Null);
        let decision = field(Some(request), "routingDecision")
            .cloned()
            .unwrap_or(Value::Null);
        let by_price = field(Some(request), "byPrice").map(truthy).unwrap_or(false);
        let price_tiered = field(Some(request), "priceTiered")
            .map(truthy)
            .unwrap_or(false);
        let origin_continue = field(Some(request), "originContinue")
            .map(truthy)
            .unwrap_or(false);
        let direct_input = field(Some(request), "directUserInput")
            .map(truthy)
            .unwrap_or(false);
        let background = field(Some(request), "backgroundNotification")
            .map(truthy)
            .unwrap_or(false);
        let available = |lane: &str| -> bool {
            field(Some(request), "availability")
                .and_then(|map| field(Some(map), lane))
                .map(|value| value == &Value::Bool(true))
                .unwrap_or(true)
        };

        // Independent user/scheduler deliveries get their own switch budget.
        // A redelivery or an automatic continuation stays on the same budget.
        if !background && (!origin_continue || direct_input) {
            if let Some(id) = request
                .get("requestId")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
            {
                if self.hop_request.get(&session_id).map(String::as_str) != Some(id) {
                    self.hop_request.insert(session_id.clone(), id.to_owned());
                    self.hops.remove(&session_id);
                }
            }
        }
        let pending = self.pending.get(&session_id).cloned();
        if let Some(pending) = &pending {
            // Re-admission is completing an already reserved switch, not
            // choosing another lane. It must neither spend another hop nor
            // discard the destination while the host temporarily cannot use it.
            if background {
                return envelope(Value::Null, Vec::new());
            }
            if let Some(pending_cli) = field(Some(pending), "cli").filter(|value| truthy(value)) {
                if js_string(pending_cli) != cli {
                    if !available(&js_string(pending_cli)) {
                        return envelope(Value::Null, Vec::new());
                    }
                    let mut effects = Vec::new();
                    let value = self.plan(
                        &session_id,
                        &cli,
                        pending,
                        None,
                        &Value::Null,
                        false,
                        &mut effects,
                    );
                    return envelope(value, effects);
                }
            }
            return envelope(Value::Null, Vec::new());
        }
        let hops = self.hops.get(&session_id).copied().unwrap_or(0);
        if (hops as f64) >= max_attempts(&selection) {
            return envelope(Value::Null, Vec::new());
        }
        let reachable: Vec<Value> = candidates
            .iter()
            .filter(|candidate| {
                lane_of(candidate, &cli) == cli || available(&lane_of(candidate, &cli))
            })
            .cloned()
            .collect();
        let preferred_tier = or_null(field(Some(&decision), "tier"));
        let sticky = if sticky_enabled(&selection) {
            self.sticky
                .get(&session_id)
                .map(|id| Value::String(id.clone()))
                .unwrap_or(Value::Null)
        } else {
            Value::Null
        };
        let choose_list = |list: Vec<Value>| -> Option<Value> {
            let knobs = Choose {
                attempted: Vec::new(),
                preferred_tier: preferred_tier.clone(),
                ladder: ladder.clone(),
                pinned: None,
                sticky_provider_id: sticky.clone(),
                prefer_cli: Value::String(cli.clone()),
                by_price,
                by_quota: prefers_max_quota(&selection),
            };
            choose(&list, &knobs).0
        };
        let lane_list = |keep: &dyn Fn(&str) -> bool| -> Vec<Value> {
            reachable
                .iter()
                .filter(|candidate| keep(&lane_of(candidate, &cli)))
                .cloned()
                .collect()
        };
        if background {
            // A background notification reports on tools of this lane's
            // session, so it stays while the lane still has a usable line.
            // Once the lane is out of lines nothing else would wake an
            // unattended run, so it may move to a sibling adapter of the same
            // CLI (claude <-> claude-exp, codex <-> codex-exp), never to an
            // unrelated CLI. A reservation or a remembered lane belongs to the
            // next ordinary turn and is left untouched.
            if pending.is_some() || choose_list(lane_list(&|lane| lane == cli)).is_some() {
                return envelope(Value::Null, Vec::new());
            }
            let family = lane_family(&cli).to_string();
            let siblings = lane_list(&|lane| lane != cli && lane_family(lane) == family);
            let Some(picked) = choose_list(siblings) else {
                return envelope(Value::Null, Vec::new());
            };
            let mut effects = Vec::new();
            let value = self.reserve(
                &session_id,
                &cli,
                &picked,
                "auto_cli_background_fallback",
                &Value::Null,
                false,
                &mut effects,
            );
            return envelope(value, effects);
        }
        // A continuation stays on its lane unless a handoff reserved another
        // one, or that lane is already out of usable lines.
        if origin_continue && !direct_input {
            if routing_configured(&selection) {
                return envelope(Value::Null, Vec::new());
            }
            let home_usable = candidates.iter().any(|candidate| {
                lane_of(candidate, &cli) == cli
                    && field(Some(candidate), "enabled") != Some(&Value::Bool(false))
                    && !is_exhausted(candidate)
            });
            if home_usable {
                return envelope(Value::Null, Vec::new());
            }
        }
        if let Some(seed) = self.seed_lane.remove(&session_id) {
            let seed_cli = field_text(Some(&seed), "cli").unwrap_or_default();
            let remembered = candidates.iter().find(|candidate| {
                field_text(Some(candidate), "cli").as_deref() == Some(seed_cli.as_str())
                    && strict_eq(
                        field(Some(candidate), "providerId"),
                        field(Some(&seed), "providerId"),
                    )
                    && field(Some(candidate), "enabled") != Some(&Value::Bool(false))
                    && !is_exhausted(candidate)
            });
            if let Some(remembered) = remembered {
                if available(&lane_of(remembered, &cli)) {
                    let reservation = record(vec![
                        ("sessionId", Value::String(session_id.clone())),
                        ("originTurnId", Value::Null),
                        ("fromCli", Value::String(cli.clone())),
                        ("cli", Value::String(seed_cli)),
                        ("fromProviderId", Value::Null),
                        ("fromProviderName", Value::Null),
                        ("providerId", provider_id_of(remembered)),
                        (
                            "providerName",
                            or_null(field(Some(remembered), "providerName")),
                        ),
                        ("model", or_null(field(Some(remembered), "model"))),
                        ("reasonCode", text("auto_pool_memory")),
                        ("planned", Value::Bool(true)),
                    ]);
                    self.pending.insert(session_id.clone(), reservation.clone());
                    self.hops.insert(session_id.clone(), hops + 1);
                    let mut effects = Vec::new();
                    let value = self.plan(
                        &session_id,
                        &cli,
                        &reservation,
                        Some(remembered),
                        &Value::Null,
                        false,
                        &mut effects,
                    );
                    return envelope(value, effects);
                }
            }
        }
        let smart_mode = is_smart_routing(&selection);
        let prompt_text = field(Some(request), "promptText")
            .or_else(|| field(Some(request), "text"))
            .filter(|v| truthy(v))
            .map(js_string)
            .unwrap_or_default();
        let now_ms = field(Some(request), "now")
            .map(js_to_number)
            .filter(|n| n.is_finite() && *n > 0.0)
            .unwrap_or_else(crate::auth_runtime::now_ms);
        let tier_nudge = smart_routing::TierNudge::parse(
            field(Some(request), "tierNudge").and_then(Value::as_str),
        );
        let mut decision_for_plan = decision.clone();
        let picked = if smart_mode {
            // 缓存保护期内当前 CLI 线路健康，直接留在原 CLI 保护 Prompt Cache，不触发跨 CLI 切换
            if self
                .try_reuse_smart_lock(
                    &session_id,
                    &cli,
                    &selection,
                    &reachable,
                    &prompt_text,
                    now_ms,
                    &[],
                    tier_nudge,
                )
                .is_some()
            {
                return envelope(Value::Null, Vec::new());
            }
            let session_tier = self.smart_locks.get(&session_id).and_then(|l| l.tier);
            let previous_model = self
                .smart_locks
                .get(&session_id)
                .and_then(|l| l.model.clone());
            let allow_cross = cli_switch(&selection).as_deref() == Some("routing");
            if allow_cross {
                let (picked, _, smart_decision) = choose_smart(
                    &mut self.health,
                    &reachable,
                    &cli,
                    &selection,
                    &prompt_text,
                    now_ms,
                    &decision,
                    &[],
                    sticky.as_str(),
                    true,
                    false,
                    false,
                    session_tier,
                    previous_model,
                    tier_nudge,
                );
                decision_for_plan = smart_decision;
                picked
            } else {
                let home_list = lane_list(&|lane| lane == cli);
                let (home_pick, _, _) = choose_smart(
                    &mut self.health,
                    &home_list,
                    &cli,
                    &selection,
                    &prompt_text,
                    now_ms,
                    &decision,
                    &[],
                    sticky.as_str(),
                    false,
                    false,
                    false,
                    session_tier,
                    previous_model.clone(),
                    tier_nudge,
                );
                if home_pick.is_some() {
                    return envelope(Value::Null, Vec::new());
                }
                let other_list = lane_list(&|lane| lane != cli);
                let (other_pick, _, smart_decision) = choose_smart(
                    &mut self.health,
                    &other_list,
                    &cli,
                    &selection,
                    &prompt_text,
                    now_ms,
                    &decision,
                    &[],
                    None,
                    true,
                    false,
                    false,
                    session_tier,
                    previous_model,
                    tier_nudge,
                );
                decision_for_plan = smart_decision;
                other_pick
            }
        } else {
            match cli_switch(&selection).as_deref() {
                Some("routing") => choose_list(reachable.clone()),
                _ => {
                    if choose_list(lane_list(&|lane| lane == cli)).is_some() {
                        return envelope(Value::Null, Vec::new());
                    }
                    choose_list(lane_list(&|lane| lane != cli))
                }
            }
        };
        let Some(picked) = picked else {
            return envelope(Value::Null, Vec::new());
        };
        if lane_of(&picked, &cli) == cli {
            return envelope(Value::Null, Vec::new());
        }
        let reason_code = if cli_switch(&selection).as_deref() == Some("routing") {
            if smart_mode {
                "auto_cli_smart_routing"
            } else {
                "auto_cli_routing"
            }
        } else {
            "auto_cli_failover"
        };
        let mut effects = Vec::new();
        let value = self.reserve(
            &session_id,
            &cli,
            &picked,
            reason_code,
            &decision_for_plan,
            price_tiered,
            &mut effects,
        );
        envelope(value, effects)
    }

    /// Reserve `picked`'s lane for the next turn, then narrate the switch.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn reserve(
        &mut self,
        session_id: &str,
        cli: &str,
        picked: &Value,
        reason_code: &str,
        decision: &Value,
        price_tiered: bool,
        effects: &mut Vec<Value>,
    ) -> Value {
        let reservation = record(vec![
            ("sessionId", Value::String(session_id.to_string())),
            ("originTurnId", Value::Null),
            ("fromCli", Value::String(cli.to_string())),
            ("cli", Value::String(lane_of(picked, cli))),
            ("fromProviderId", Value::Null),
            ("fromProviderName", Value::Null),
            ("providerId", provider_id_of(picked)),
            ("providerName", or_null(field(Some(picked), "providerName"))),
            ("model", or_null(field(Some(picked), "model"))),
            ("effort", or_null(field(Some(picked), "effort"))),
            ("reasonCode", text(reason_code)),
            ("planned", Value::Bool(true)),
        ]);
        self.pending
            .insert(session_id.to_string(), reservation.clone());
        let hops = self.hops.get(session_id).copied().unwrap_or(0);
        self.hops.insert(session_id.to_string(), hops + 1);
        self.plan(
            session_id,
            cli,
            &reservation,
            Some(picked),
            decision,
            price_tiered,
            effects,
        )
    }

    /// `plan(...)`: narrate an existing reservation and hand back the switch.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn plan(
        &mut self,
        session_id: &str,
        from_cli: &str,
        reservation: &Value,
        candidate: Option<&Value>,
        decision: &Value,
        price_tiered: bool,
        effects: &mut Vec<Value>,
    ) -> Value {
        let mut event = map();
        put(&mut event, "type", text("provider_auto_route"));
        put(&mut event, "version", Value::from(1));
        put(&mut event, "mode", text("auto"));
        put(
            &mut event,
            "sessionId",
            Value::String(session_id.to_string()),
        );
        put(&mut event, "turnId", Value::Null);
        put(&mut event, "routePhase", text("cli_switch_planned"));
        put(
            &mut event,
            "cli",
            field(Some(reservation), "cli")
                .cloned()
                .unwrap_or(Value::Null),
        );
        put(&mut event, "fromCli", Value::String(from_cli.to_string()));
        put(
            &mut event,
            "providerId",
            field(Some(reservation), "providerId")
                .cloned()
                .unwrap_or(Value::Null),
        );
        put(
            &mut event,
            "providerName",
            or_null(field(Some(reservation), "providerName")),
        );
        put(
            &mut event,
            "model",
            or_null(field(Some(reservation), "model")),
        );
        put(&mut event, "tier", or_null(field(candidate, "tier")));
        put(
            &mut event,
            "reasonCode",
            or_null(field(Some(reservation), "reasonCode")),
        );
        put(&mut event, "routing", decision.clone());
        if price_tiered {
            if let Some(price) = field(candidate, "price").filter(|price| truthy(price)) {
                put(
                    &mut event,
                    "price",
                    field(Some(price), "blended")
                        .cloned()
                        .unwrap_or(Value::Null),
                );
                put(
                    &mut event,
                    "priceSource",
                    or_null(field(Some(price), "source")),
                );
            }
        }
        let event = object(event);
        effects.push(emit_effect(session_id, event));
        let fields = record(vec![
            ("sessionId", Value::String(session_id.to_string())),
            ("fromCli", Value::String(from_cli.to_string())),
            (
                "cli",
                field(Some(reservation), "cli")
                    .cloned()
                    .unwrap_or(Value::Null),
            ),
            (
                "providerId",
                field(Some(reservation), "providerId")
                    .cloned()
                    .unwrap_or(Value::Null),
            ),
            (
                "reasonCode",
                or_null(field(Some(reservation), "reasonCode")),
            ),
        ]);
        effects.push(info_effect("auto_provider_cli_switch_planned", fields));
        record(vec![
            (
                "cli",
                field(Some(reservation), "cli")
                    .cloned()
                    .unwrap_or(Value::Null),
            ),
            ("fromCli", Value::String(from_cli.to_string())),
            (
                "providerId",
                field(Some(reservation), "providerId")
                    .cloned()
                    .unwrap_or(Value::Null),
            ),
            (
                "providerName",
                or_null(field(Some(reservation), "providerName")),
            ),
            ("model", or_null(field(Some(reservation), "model"))),
            (
                "reasonCode",
                or_null(field(Some(reservation), "reasonCode")),
            ),
        ])
    }

    /// `beginTurn`: pin this turn's pool and return a handle to it.
    pub fn begin_turn(&mut self, request: &Value) -> Value {
        let session_id = field_text(Some(request), "sessionId").unwrap_or_default();
        let turn_id = field(Some(request), "turnId")
            .cloned()
            .unwrap_or(Value::Null);
        let cli = field(Some(request), "cli")
            .map(js_string)
            .unwrap_or_else(|| "claude".to_string());
        let selection = field(Some(request), "selection")
            .cloned()
            .unwrap_or(Value::Null);
        let pool = list_of(field(Some(request), "candidates"));
        let routing = field(Some(request), "routingDecision")
            .cloned()
            .unwrap_or(Value::Null);
        let ladder = field(Some(request), "ladder")
            .cloned()
            .unwrap_or(Value::Null);
        let by_price = field(Some(request), "byPrice").map(truthy).unwrap_or(false);
        let price_tiered = field(Some(request), "priceTiered")
            .map(truthy)
            .unwrap_or(false);
        let smart_mode = is_smart_routing(&selection);
        let prompt_text = field(Some(request), "promptText")
            .or_else(|| field(Some(request), "text"))
            .filter(|v| truthy(v))
            .map(js_string)
            .unwrap_or_default();
        let tier_nudge = smart_routing::TierNudge::parse(
            field(Some(request), "tierNudge").and_then(Value::as_str),
        );
        let now_ms = field(Some(request), "now")
            .map(js_to_number)
            .filter(|n| n.is_finite() && *n > 0.0)
            .unwrap_or_else(crate::auth_runtime::now_ms);
        let (candidates, other_lanes): (Vec<Value>, Vec<Value>) = pool
            .into_iter()
            .partition(|candidate| lane_of(candidate, &cli) == cli);
        let preferred_tier = or_null(field(Some(&routing), "tier"));
        if !self.pending_cli_switch(&session_id, &cli).is_null() {
            // Configuration admission must apply the reserved lane before a
            // turn can select a provider. Keeping the reservation lets a busy
            // or interrupted switch resume without falling back to the spent
            // lane and misreporting an exhausted provider pool.
            return envelope_error(
                "Auto Provider must apply the pending CLI switch before starting the turn",
                "AUTO_PROVIDER_CLI_SWITCH_REQUIRED",
                Vec::new(),
            );
        }
        let pending = self.pending.get(&session_id).cloned();
        let mut attempted = Vec::new();
        if let Some(reservation) = &pending {
            if let Some(from) =
                field(Some(reservation), "fromProviderId").filter(|value| truthy(value))
            {
                let from_cli_ok = match field(Some(reservation), "fromCli") {
                    Some(value) if truthy(value) => js_string(value) == cli,
                    _ => true,
                };
                if from_cli_ok {
                    attempted.push(from.clone());
                }
            }
        }
        self.next_turn += 1;
        let handle = self.next_turn;
        let turn = Turn {
            session_id,
            turn_id,
            cli,
            selection,
            candidates,
            other_lanes,
            routing,
            preferred_tier,
            ladder,
            by_price,
            price_tiered,
            smart_mode,
            prompt_text,
            tier_nudge,
            now_ms,
            attempted,
            pending,
            current: None,
            physical_attempt: 0,
            selection_failure_reason: None,
        };
        self.turns.insert(handle, turn);
        while self.turns.len() > MAX_TURNS {
            let oldest = *self.turns.keys().next().expect("non-empty");
            self.turns.remove(&oldest);
        }
        envelope(record(vec![("handle", Value::from(handle))]), Vec::new())
    }

    pub(super) fn with_turn<R>(
        &mut self,
        handle: u64,
        f: impl FnOnce(&mut Self, &mut Turn) -> R,
    ) -> Option<R> {
        let mut turn = self.turns.remove(&handle)?;
        let result = f(self, &mut turn);
        self.turns.insert(handle, turn);
        Some(result)
    }

    /// `initial()`.
    pub fn turn_initial(&mut self, handle: u64) -> Value {
        self.with_turn(handle, |runtime, turn| {
            let mut effects = Vec::new();
            match runtime.select(turn, &mut effects, "auto_initial_selection") {
                Some(value) => envelope(value, effects),
                None => envelope_error(
                    "Auto Provider has no eligible candidate",
                    "AUTO_PROVIDER_POOL_EXHAUSTED",
                    effects,
                ),
            }
        })
        .unwrap_or_else(|| {
            envelope_error(
                "unknown auto provider turn",
                "AUTO_PROVIDER_TURN_UNKNOWN",
                Vec::new(),
            )
        })
    }

    /// `failover(decision, attempt)`.
    pub fn turn_failover(&mut self, request: &Value) -> Value {
        let handle = field(Some(request), "handle")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let decision = field(Some(request), "decision")
            .cloned()
            .unwrap_or(Value::Null);
        let attempt = field(Some(request), "attempt")
            .cloned()
            .unwrap_or(Value::Null);
        let now = field(Some(request), "now")
            .map(js_to_number)
            .unwrap_or(f64::NAN);
        let background = field(Some(request), "backgroundActive")
            .map(truthy)
            .unwrap_or(false);
        self.with_turn(handle, |runtime, turn| {
            let mut effects = Vec::new();
            // 对本次失败归因并记录到自适应健康账本（409 负载冲突短冷却、请求侧错误不惩罚）
            let fail_ts = if now.is_finite() && now > 0.0 {
                now
            } else {
                turn.now_ms
            };
            if let Some(report) =
                extract_fault_report(&turn.cli, &decision, &attempt, turn.current.as_ref())
            {
                let analysis = runtime.health.record_failure(&report, fail_ts);
                if analysis.penalize {
                    runtime.smart_locks.remove(&turn.session_id);
                }
            }
            let (ok, reason) = safety(&decision, &attempt);
            if !ok {
                let current = turn.current.clone();
                let reason = reason.unwrap_or_else(|| "unknown".to_string());
                runtime.publish(
                    turn,
                    &mut effects,
                    "blocked",
                    current.as_ref(),
                    &[("reasonCode", Value::String(reason))],
                );
                return envelope(Value::Null, effects);
            }
            if background {
                let current = turn.current.clone();
                runtime.publish(
                    turn,
                    &mut effects,
                    "blocked",
                    current.as_ref(),
                    &[("reasonCode", text("background_tasks_active"))],
                );
                let value = runtime.terminal_failure(
                    turn,
                    &decision,
                    "auto_background_tasks_active",
                    &attempt,
                );
                return envelope(value, effects);
            }
            let safety_reason = reason.unwrap_or_default();
            let Some(result) = runtime.select(turn, &mut effects, &safety_reason) else {
                let terminal = turn
                    .selection_failure_reason
                    .clone()
                    .unwrap_or_else(|| "provider_exhausted".to_string());
                let value = runtime.terminal_failure(
                    turn,
                    &decision,
                    &format!("auto_{terminal}"),
                    &attempt,
                );
                return envelope(value, effects);
            };
            let from_candidate = turn
                .candidates
                .iter()
                .find(|candidate| {
                    strict_eq(
                        field(Some(candidate), "providerId"),
                        field(Some(&attempt), "providerId"),
                    )
                })
                .cloned();
            let from_id = field(Some(&attempt), "providerId")
                .cloned()
                .unwrap_or(Value::Null);
            let category = field(Some(&decision), "error")
                .and_then(|error| field(Some(error), "category"))
                .cloned()
                .unwrap_or_else(|| text("unknown"));
            let provider_failover = record(vec![
                ("fromProviderId", from_id.clone()),
                (
                    "toProviderId",
                    field(Some(&result), "providerId")
                        .cloned()
                        .unwrap_or(Value::Null),
                ),
                (
                    "fromTrustDomain",
                    or_null(field(from_candidate.as_ref(), "trustDomain")),
                ),
                (
                    "toTrustDomain",
                    or_null(field(turn.current.as_ref(), "trustDomain")),
                ),
                ("category", category),
            ]);
            // `{ ...decision, action, reason, delayMs, retryAt, attempt, providerFailover }`.
            let mut retry = match decision.clone() {
                Value::Object(map) => map,
                _ => map(),
            };
            retry.insert("action".to_string(), text("retry"));
            retry.insert("reason".to_string(), text("provider_failover"));
            retry.insert("delayMs".to_string(), Value::from(0));
            retry.insert("retryAt".to_string(), Value::from(now));
            retry.insert(
                "attempt".to_string(),
                Value::from(turn.physical_attempt - 1),
            );
            retry.insert("providerFailover".to_string(), provider_failover);
            let from_name = or_null(field(from_candidate.as_ref(), "providerName"));
            let from_name = if truthy(&from_name) {
                from_name
            } else if truthy(&from_id) {
                from_id
            } else {
                Value::Null
            };
            let value = record(vec![
                ("invocationOptions", result),
                ("decision", object(retry)),
                ("fromProviderName", from_name),
                (
                    "toProviderName",
                    or_null(field(turn.current.as_ref(), "providerName")),
                ),
            ]);
            envelope(value, effects)
        })
        .unwrap_or_else(|| {
            envelope_error(
                "unknown auto provider turn",
                "AUTO_PROVIDER_TURN_UNKNOWN",
                Vec::new(),
            )
        })
    }

    /// `prepareHandoff(decision, attempt)`.
    pub fn turn_prepare_handoff(&mut self, request: &Value) -> Value {
        let handle = field(Some(request), "handle")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let decision = field(Some(request), "decision")
            .cloned()
            .unwrap_or(Value::Null);
        let attempt = field(Some(request), "attempt")
            .cloned()
            .unwrap_or(Value::Null);
        let background = field(Some(request), "backgroundActive")
            .map(truthy)
            .unwrap_or(false);
        let available = |lane: &str| -> bool {
            field(Some(request), "availability")
                .and_then(|map| field(Some(map), lane))
                .map(|value| value == &Value::Bool(true))
                .unwrap_or(true)
        };
        self.with_turn(handle, |runtime, turn| {
            let mut effects = Vec::new();
            if let Some(report) =
                extract_fault_report(&turn.cli, &decision, &attempt, turn.current.as_ref())
            {
                let analysis = runtime.health.record_failure(&report, turn.now_ms);
                if analysis.penalize {
                    runtime.smart_locks.remove(&turn.session_id);
                }
            }
            let (ok, reason) = safety(&decision, &attempt);
            let reason = reason.unwrap_or_default();
            let unsafe_handoff = !ok && UNSAFE_HANDOFF_REASONS.contains(&reason.as_str());
            let switching = cli_switch(&turn.selection).is_some();
            if !unsafe_handoff && !(ok && switching) {
                return envelope(Value::Null, effects);
            }
            if background {
                return envelope(Value::Null, effects);
            }
            let mut excluded = turn.attempted.clone();
            if let Some(provider) =
                field(Some(&attempt), "providerId").filter(|value| truthy(value))
            {
                if !contains_value(&excluded, provider) {
                    excluded.push(provider.clone());
                }
            }
            let by_quota = prefers_max_quota(&turn.selection);
            let build = |list: &[Value]| -> (Option<Value>, Value) {
                let knobs = Choose {
                    attempted: excluded.clone(),
                    preferred_tier: turn.preferred_tier.clone(),
                    ladder: turn.ladder.clone(),
                    pinned: None,
                    sticky_provider_id: Value::Null,
                    prefer_cli: Value::Null,
                    by_price: turn.by_price,
                    by_quota,
                };
                choose(list, &knobs)
            };
            let (mut picked, mut skipped) = if unsafe_handoff {
                build(&turn.candidates)
            } else {
                (None, Value::Array(Vec::new()))
            };
            if picked.is_none() && switching {
                let hops = runtime.hops.get(&turn.session_id).copied().unwrap_or(0);
                if (hops as f64) < max_attempts(&turn.selection) {
                    let other: Vec<Value> = turn
                        .other_lanes
                        .iter()
                        .filter(|candidate| available(&lane_of(candidate, &turn.cli)))
                        .cloned()
                        .collect();
                    let (next, next_skipped) = build(&other);
                    picked = next;
                    skipped = next_skipped;
                }
            }
            let Some(picked) = picked else {
                return envelope(Value::Null, effects);
            };
            let reason_code = if unsafe_handoff {
                reason.clone()
            } else {
                "lane_pool_exhausted".to_string()
            };
            let from_provider = field(Some(&attempt), "providerId")
                .filter(|value| truthy(value))
                .cloned()
                .or_else(|| {
                    field(turn.current.as_ref(), "providerId")
                        .filter(|value| truthy(value))
                        .cloned()
                })
                .unwrap_or(Value::Null);
            let from_name = turn
                .candidates
                .iter()
                .find(|candidate| {
                    strict_eq(
                        field(Some(candidate), "providerId"),
                        field(Some(&attempt), "providerId"),
                    )
                })
                .and_then(|candidate| {
                    field(Some(candidate), "providerName")
                        .filter(|value| truthy(value))
                        .cloned()
                })
                .or_else(|| {
                    field(Some(&attempt), "providerId")
                        .filter(|value| truthy(value))
                        .cloned()
                })
                .or_else(|| {
                    field(turn.current.as_ref(), "providerName")
                        .filter(|value| truthy(value))
                        .cloned()
                })
                .unwrap_or(Value::Null);
            let mut reservation = map();
            put(
                &mut reservation,
                "sessionId",
                Value::String(turn.session_id.clone()),
            );
            put(&mut reservation, "originTurnId", turn.turn_id.clone());
            put(&mut reservation, "fromProviderId", from_provider.clone());
            put(&mut reservation, "fromProviderName", from_name.clone());
            put(&mut reservation, "providerId", provider_id_of(&picked));
            put(
                &mut reservation,
                "providerName",
                or_null(field(Some(&picked), "providerName")),
            );
            put(
                &mut reservation,
                "model",
                or_null(field(Some(&picked), "model")),
            );
            put(
                &mut reservation,
                "reasonCode",
                Value::String(reason_code.clone()),
            );
            if lane_of(&picked, &turn.cli) != turn.cli {
                put(
                    &mut reservation,
                    "cli",
                    Value::String(lane_of(&picked, &turn.cli)),
                );
                put(&mut reservation, "fromCli", Value::String(turn.cli.clone()));
                let hops = runtime.hops.get(&turn.session_id).copied().unwrap_or(0);
                runtime.hops.insert(turn.session_id.clone(), hops + 1);
            }
            let reservation = object(reservation);
            runtime
                .pending
                .insert(turn.session_id.clone(), reservation.clone());
            let from_trust = turn
                .candidates
                .iter()
                .find(|candidate| {
                    strict_eq(field(Some(candidate), "providerId"), Some(&from_provider))
                })
                .and_then(|candidate| field(Some(candidate), "trustDomain").cloned())
                .unwrap_or(Value::Null);
            let details = [
                ("fromProviderId", from_provider),
                ("fromProviderName", from_name),
                ("fromTrustDomain", from_trust),
                (
                    "toTrustDomain",
                    or_null(field(Some(&picked), "trustDomain")),
                ),
                ("reasonCode", Value::String(reason_code)),
                ("skipped", skipped),
            ];
            runtime.publish(
                turn,
                &mut effects,
                "handoff_pending",
                Some(&picked),
                &details,
            );
            envelope(reservation, effects)
        })
        .unwrap_or_else(|| {
            envelope_error(
                "unknown auto provider turn",
                "AUTO_PROVIDER_TURN_UNKNOWN",
                Vec::new(),
            )
        })
    }

    /// `recordSuccess(attempt)` — returns `undefined`.
    pub fn turn_record_success(&mut self, request: &Value) -> Value {
        let handle = field(Some(request), "handle")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let attempt = field(Some(request), "attempt")
            .cloned()
            .unwrap_or(Value::Null);
        self.with_turn(handle, |runtime, turn| {
            let mut effects = Vec::new();
            let provider = field(Some(&attempt), "providerId")
                .filter(|value| truthy(value))
                .cloned()
                .or_else(|| {
                    field(turn.current.as_ref(), "providerId")
                        .filter(|value| truthy(value))
                        .cloned()
                });
            let Some(provider) = provider else {
                return envelope_undefined(effects);
            };
            if sticky_enabled(&turn.selection) {
                runtime
                    .sticky
                    .insert(turn.session_id.clone(), js_string(&provider));
            }
            // 成功响应立即清零该线路与 CLI 的异常冷却计数
            let model_opt = field(Some(&attempt), "model")
                .filter(|v| truthy(v))
                .map(js_string)
                .or_else(|| {
                    field(turn.current.as_ref(), "model")
                        .filter(|v| truthy(v))
                        .map(js_string)
                });
            runtime.health.record_success(
                &turn.cli,
                &js_string(&provider),
                model_opt.as_deref(),
                turn.now_ms,
            );
            runtime.hops.remove(&turn.session_id);
            let current = turn.current.clone();
            runtime.publish(
                turn,
                &mut effects,
                "succeeded",
                current.as_ref(),
                &[("reasonCode", text("turn_succeeded"))],
            );
            envelope_undefined(effects)
        })
        .unwrap_or_else(|| {
            envelope_error(
                "unknown auto provider turn",
                "AUTO_PROVIDER_TURN_UNKNOWN",
                Vec::new(),
            )
        })
    }

    /// `pendingCliSwitch(sessionId, cli)` — a reservation which still needs
    /// its lane applied. This query never consumes a hop or narrates a plan.
    pub fn pending_cli_switch(&self, session_id: &str, cli: &str) -> Value {
        self.pending
            .get(session_id)
            .filter(|reservation| {
                field(Some(reservation), "cli")
                    .filter(|value| truthy(value))
                    .map(|pending_cli| js_string(pending_cli) != cli)
                    .unwrap_or(false)
            })
            .cloned()
            .unwrap_or(Value::Null)
    }

    /// `snapshot(sessionId)` — the last route event of that session.
    pub fn snapshot(&self, session_id: &str) -> Value {
        self.current.get(session_id).cloned().unwrap_or(Value::Null)
    }

    /// `clearSession(sessionId)`.
    pub fn clear_session(&mut self, session_id: &str) {
        self.sticky.remove(session_id);
        self.current.remove(session_id);
        self.selection_key.remove(session_id);
        self.pending.remove(session_id);
        self.seed_lane.remove(session_id);
        self.hops.remove(session_id);
        self.hop_request.remove(session_id);
        self.smart_locks.remove(session_id);
        let stale: Vec<u64> = self
            .turns
            .iter()
            .filter(|(_, turn)| turn.session_id == session_id)
            .map(|(handle, _)| *handle)
            .collect();
        for handle in stale {
            self.turns.remove(&handle);
        }
    }

    /// `select(reasonCode)`: the next line of this turn's pool, or `None`.
    pub(super) fn select(
        &mut self,
        turn: &mut Turn,
        effects: &mut Vec<Value>,
        reason_code: &str,
    ) -> Option<Value> {
        turn.selection_failure_reason = None;
        if (turn.physical_attempt as f64) >= max_attempts(&turn.selection) {
            let all = turn.candidates.iter().all(|candidate| {
                field(Some(candidate), "enabled") == Some(&Value::Bool(false))
                    || contains_value(&turn.attempted, &provider_id_of(candidate))
            });
            let reason = if all {
                "candidate_pool_exhausted"
            } else {
                "attempt_budget_exhausted"
            };
            turn.selection_failure_reason = Some(reason.to_string());
            let current = turn.current.clone();
            self.publish(
                turn,
                effects,
                "exhausted",
                current.as_ref(),
                &[("reasonCode", text(reason))],
            );
            return None;
        }
        let sticky = if sticky_enabled(&turn.selection) {
            self.sticky
                .get(&turn.session_id)
                .map(|id| Value::String(id.clone()))
                .unwrap_or(Value::Null)
        } else {
            Value::Null
        };
        let pinned = turn.pending.as_ref().map(|pending| {
            record(vec![
                (
                    "providerId",
                    field(Some(pending), "providerId")
                        .cloned()
                        .unwrap_or(Value::Null),
                ),
                ("model", or_null(field(Some(pending), "model"))),
            ])
        });
        let session_tier = self.smart_locks.get(&turn.session_id).and_then(|l| l.tier);
        let previous_model = self
            .smart_locks
            .get(&turn.session_id)
            .and_then(|l| l.model.clone());
        let (picked, skipped) = if turn.smart_mode && turn.pending.is_none() {
            if turn.physical_attempt == 0 {
                if let Some((reused, cached_decision)) = self.try_reuse_smart_lock(
                    &turn.session_id,
                    &turn.cli,
                    &turn.selection,
                    &turn.candidates,
                    &turn.prompt_text,
                    turn.now_ms,
                    &turn.attempted,
                    turn.tier_nudge,
                ) {
                    turn.routing = cached_decision;
                    (Some(reused), Value::Array(Vec::new()))
                } else {
                    let (picked, skipped, smart_decision) = choose_smart(
                        &mut self.health,
                        &turn.candidates,
                        &turn.cli,
                        &turn.selection,
                        &turn.prompt_text,
                        turn.now_ms,
                        &turn.routing,
                        &turn.attempted,
                        sticky.as_str(),
                        false,
                        false,
                        false,
                        session_tier,
                        previous_model,
                        turn.tier_nudge,
                    );
                    if let Some(ref chosen) = picked {
                        self.record_smart_lock(
                            &turn.session_id,
                            &turn.cli,
                            chosen,
                            &smart_decision,
                            turn.now_ms,
                        );
                    }
                    turn.routing = smart_decision;
                    (picked, skipped)
                }
            } else {
                let (picked, skipped, smart_decision) = choose_smart(
                    &mut self.health,
                    &turn.candidates,
                    &turn.cli,
                    &turn.selection,
                    &turn.prompt_text,
                    turn.now_ms,
                    &turn.routing,
                    &turn.attempted,
                    sticky.as_str(),
                    false,
                    false,
                    true,
                    session_tier,
                    previous_model,
                    None,
                );
                if let Some(ref chosen) = picked {
                    self.record_smart_lock(
                        &turn.session_id,
                        &turn.cli,
                        chosen,
                        &smart_decision,
                        turn.now_ms,
                    );
                }
                turn.routing = smart_decision;
                (picked, skipped)
            }
        } else {
            let knobs = Choose {
                attempted: turn.attempted.clone(),
                preferred_tier: turn.preferred_tier.clone(),
                ladder: turn.ladder.clone(),
                pinned,
                sticky_provider_id: sticky,
                prefer_cli: Value::Null,
                by_price: turn.by_price,
                by_quota: prefers_max_quota(&turn.selection),
            };
            choose(&turn.candidates, &knobs)
        };
        let Some(picked) = picked else {
            turn.selection_failure_reason = Some("candidate_pool_exhausted".to_string());
            let current = turn.current.clone();
            self.publish(
                turn,
                effects,
                "exhausted",
                current.as_ref(),
                &[
                    ("reasonCode", text("candidate_pool_exhausted")),
                    ("skipped", skipped),
                ],
            );
            return None;
        };
        let previous = turn.current.clone();
        turn.current = Some(picked.clone());
        if sticky_enabled(&turn.selection) {
            self.sticky
                .insert(turn.session_id.clone(), js_string(&provider_id_of(&picked)));
        }
        if turn.pending.is_some() {
            self.pending.remove(&turn.session_id);
        }
        turn.attempted.push(provider_id_of(&picked));
        turn.physical_attempt += 1;
        let details = [
            (
                "fromProviderId",
                previous
                    .as_ref()
                    .and_then(|candidate| field(Some(candidate), "providerId"))
                    .cloned()
                    .unwrap_or(Value::Null),
            ),
            (
                "fromProviderName",
                previous
                    .as_ref()
                    .and_then(|candidate| field(Some(candidate), "providerName"))
                    .cloned()
                    .unwrap_or(Value::Null),
            ),
            (
                "fromTrustDomain",
                previous
                    .as_ref()
                    .and_then(|candidate| field(Some(candidate), "trustDomain"))
                    .cloned()
                    .unwrap_or(Value::Null),
            ),
            (
                "toTrustDomain",
                or_null(field(Some(&picked), "trustDomain")),
            ),
            ("reasonCode", Value::String(reason_code.to_string())),
            ("skipped", skipped),
        ];
        let phase = if previous.is_some() {
            "switched"
        } else {
            "selected"
        };
        self.publish(turn, effects, phase, Some(&picked), &details);
        let mut options = record(vec![
            ("providerId", provider_id_of(&picked)),
            ("model", or_null(field(Some(&picked), "model"))),
            ("reasonCode", Value::String(reason_code.to_string())),
        ]);
        if let Some(flag) = picked.get("claudeWorkflow") {
            options["claudeWorkflow"] = flag.clone();
        }
        if let Some(level) = picked.get("effort") {
            options["effort"] = level.clone();
        }
        Some(options)
    }

    /// `terminalFailure(...)`.
    pub(super) fn terminal_failure(
        &self,
        turn: &Turn,
        decision: &Value,
        reason_code: &str,
        attempt: &Value,
    ) -> Value {
        let mut terminal = match decision.clone() {
            Value::Object(map) => map,
            _ => map(),
        };
        let was_retryable = matches!(
            terminal.get("action"),
            Some(Value::String(action)) if action.as_str() == "retry"
        );
        terminal.insert("action".to_string(), text("fail_fast"));
        terminal.insert("reason".to_string(), Value::String(reason_code.to_string()));
        terminal.insert("delayMs".to_string(), Value::from(0));
        terminal.insert("retryAt".to_string(), Value::Null);
        if was_retryable {
            terminal.insert("poolExhausted".to_string(), Value::Bool(true));
        }
        let from_name = turn
            .candidates
            .iter()
            .find(|candidate| {
                strict_eq(
                    field(Some(candidate), "providerId"),
                    field(Some(attempt), "providerId"),
                )
            })
            .and_then(|candidate| {
                field(Some(candidate), "providerName")
                    .filter(|value| truthy(value))
                    .cloned()
            })
            .or_else(|| {
                field(Some(attempt), "providerId")
                    .filter(|value| truthy(value))
                    .cloned()
            })
            .or_else(|| {
                field(turn.current.as_ref(), "providerName")
                    .filter(|value| truthy(value))
                    .cloned()
            })
            .unwrap_or(Value::Null);
        record(vec![
            ("invocationOptions", Value::Null),
            ("decision", object(terminal)),
            ("terminal", Value::Bool(true)),
            ("reasonCode", Value::String(reason_code.to_string())),
            ("fromProviderName", from_name),
            ("toProviderName", Value::Null),
        ])
    }

    /// `publish(phase, candidate, details)`: store the event, then emit it, then
    /// log it.
    pub(super) fn publish(
        &mut self,
        turn: &mut Turn,
        effects: &mut Vec<Value>,
        phase: &str,
        candidate: Option<&Value>,
        details: &[(&str, Value)],
    ) {
        let mut event = map();
        put(&mut event, "type", text("provider_auto_route"));
        put(&mut event, "version", Value::from(1));
        put(&mut event, "mode", text("auto"));
        put(
            &mut event,
            "sessionId",
            Value::String(turn.session_id.clone()),
        );
        put(&mut event, "turnId", turn.turn_id.clone());
        put(
            &mut event,
            "protocol",
            match field(candidate, "protocol") {
                Some(value) if truthy(value) => value.clone(),
                _ => field(Some(&turn.selection), "protocol")
                    .cloned()
                    .unwrap_or(Value::Null),
            },
        );
        put(&mut event, "routePhase", Value::String(phase.to_string()));
        put(
            &mut event,
            "providerId",
            or_null(field(candidate, "providerId")),
        );
        put(
            &mut event,
            "providerName",
            or_null(field(candidate, "providerName")),
        );
        put(&mut event, "model", or_null(field(candidate, "model")));
        put(&mut event, "tier", or_null(field(candidate, "tier")));
        put(
            &mut event,
            "trustDomain",
            or_null(field(candidate, "trustDomain")),
        );
        put(&mut event, "fromTrustDomain", Value::Null);
        put(
            &mut event,
            "toTrustDomain",
            or_null(field(candidate, "trustDomain")),
        );
        put(&mut event, "attemptNo", Value::from(turn.physical_attempt));
        put(
            &mut event,
            "maxAttempts",
            field(Some(&turn.selection), "maxAttempts")
                .cloned()
                .unwrap_or(Value::Null),
        );
        put(&mut event, "preferredTier", turn.preferred_tier.clone());
        put(&mut event, "routing", turn.routing.clone());
        if truthy_opt(field(Some(&turn.selection), "cliSwitch")) {
            put(
                &mut event,
                "cli",
                match field(candidate, "cli") {
                    Some(value) if truthy(value) => value.clone(),
                    _ => Value::String(turn.cli.clone()),
                },
            );
        }
        if turn.price_tiered {
            if let Some(price) = field(candidate, "price").filter(|price| truthy(price)) {
                put(
                    &mut event,
                    "price",
                    field(Some(price), "blended")
                        .cloned()
                        .unwrap_or(Value::Null),
                );
                put(
                    &mut event,
                    "priceSource",
                    or_null(field(Some(price), "source")),
                );
            }
        }
        for (key, value) in details {
            event.insert((*key).to_string(), value.clone());
        }
        let event = object(event);
        self.current.insert(turn.session_id.clone(), event.clone());
        effects.push(emit_effect(&turn.session_id, event.clone()));
        let fields = record(vec![
            ("sessionId", Value::String(turn.session_id.clone())),
            ("turnId", turn.turn_id.clone()),
            ("phase", Value::String(phase.to_string())),
            (
                "providerId",
                field(Some(&event), "providerId")
                    .cloned()
                    .unwrap_or(Value::Null),
            ),
            (
                "fromProviderId",
                or_null(field(Some(&event), "fromProviderId")),
            ),
            (
                "trustDomain",
                field(Some(&event), "trustDomain")
                    .cloned()
                    .unwrap_or(Value::Null),
            ),
            (
                "fromTrustDomain",
                field(Some(&event), "fromTrustDomain")
                    .cloned()
                    .unwrap_or(Value::Null),
            ),
            (
                "toTrustDomain",
                field(Some(&event), "toTrustDomain")
                    .cloned()
                    .unwrap_or(Value::Null),
            ),
            ("reasonCode", or_null(field(Some(&event), "reasonCode"))),
            ("attemptNo", Value::from(turn.physical_attempt)),
        ]);
        let mut fields = fields;
        if phase == "exhausted" {
            // An empty pool is only diagnosable with the per-line verdicts and
            // the shape of every lane, including the ones this turn could not
            // use; the UI event already carries `skipped`, the log did not.
            if let Some(object) = fields.as_object_mut() {
                object.insert(
                    "skipped".into(),
                    field(Some(&event), "skipped")
                        .cloned()
                        .unwrap_or_else(|| Value::Array(Vec::new())),
                );
                object.insert("attempted".into(), Value::Array(turn.attempted.clone()));
                object.insert("lanes".into(), lane_counts(turn));
            }
        }
        effects.push(info_effect("auto_provider_route", fields));
    }
}

/// `{ <lane>: { total, enabled, usable } }` over the whole pool: the turn's
/// own lane and every other lane it set aside. `usable` = enabled and not
/// exhausted by its limit state.
pub(super) fn lane_counts(turn: &Turn) -> Value {
    let mut lanes: Map<String, Value> = Map::new();
    for candidate in turn.candidates.iter().chain(turn.other_lanes.iter()) {
        let lane = lane_of(candidate, &turn.cli);
        let enabled = field(Some(candidate), "enabled") != Some(&Value::Bool(false));
        let usable = enabled && !is_exhausted(candidate);
        if !lanes.contains_key(&lane) {
            lanes.insert(
                lane.clone(),
                json!({ "total": 0, "enabled": 0, "usable": 0 }),
            );
        }
        let entry = lanes.get_mut(&lane).expect("inserted above");
        for (key, counts) in [("total", true), ("enabled", enabled), ("usable", usable)] {
            if counts {
                let next = entry[key].as_u64().unwrap_or(0) + 1;
                entry[key] = Value::from(next);
            }
        }
    }
    Value::Object(lanes)
}
