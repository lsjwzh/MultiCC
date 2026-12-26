//! Native Rust Event Rules & Session Triggers storage, evaluation engine and
//! action runner for standalone (`--no-node`) mode.
//!
//! On-disk schema compatibility:
//! * Global rules & pending chains: `<data_root>/event_rules.json`
//!   (`{ "version": 1, "rules": [...], "chains": [...] }`).
//! * Per-session triggers: `record["triggers"]` inside `SessionRecords`
//!   (`<data_root>/sessions.json`).
//! * Annotation-live targets: `<data_root>/annotation-live.json`.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::future::join_all;
use multicc_core::event_routes::{Identity, MAX_GLOBAL_RULES};
use multicc_core::events;
use multicc_core::js::{self, serde::truthy, string::utf16_prefix, JsString};
use multicc_core::quota_guard;
use multicc_core::random_id::random_uuid_v4;
use multicc_core::session_records;
use multicc_core::state_file;
use multicc_core::task_store::TaskStore;
use regex::Regex;
use ring::hmac;
use serde_json::{json, Map, Value};
use url::Url;

use super::{now_ms, App};

pub const MAX_FANOUT: usize = 20;
pub const MAX_DEPTH: i64 = 2;
const MAX_RUNS: usize = 100;
const MAX_CHAINS: usize = 200;
const CHAIN_STEP_TIMEOUT_MS: i64 = 21_600_000;
const WEBHOOK_TIMEOUT_MS: u64 = 5_000;
const WEBHOOK_MAX_BODY_UNITS: usize = 16_384;
const ANNOTATION_RELAY_TIMEOUT_MS: u64 = 8_000;
const DEFAULT_TRIGGER_PROMPT: &str = "【multicc 自动触发】请使用 multicc-trigger skill 执行检查流程：查看当前 git 改动（git status/diff），提醒我该提交或该补/跑测试的地方；简短汇报即可，不要擅自修改代码或提交。";

#[derive(Clone, Debug)]
struct ChainEntry {
    session_id: String,
    rule_id: String,
    owner: Option<String>,
    index: usize,
    since: i64,
    awaiting: String,
    saw_trigger: bool,
    saw_other: bool,
    dry_run: bool,
}

impl ChainEntry {
    fn to_json(&self) -> Value {
        json!({
            "sessionId": self.session_id,
            "ruleId": self.rule_id,
            "owner": self.owner,
            "index": self.index,
            "since": self.since,
            "awaiting": self.awaiting,
            "sawTrigger": self.saw_trigger,
            "sawOther": self.saw_other,
            "dryRun": self.dry_run,
        })
    }
}

#[derive(Default)]
struct EngineState {
    loaded: bool,
    rules: Vec<Value>,
    chains: Vec<ChainEntry>,
    runs: VecDeque<Value>,
    last_fired: HashMap<String, i64>,
    self_injected: HashMap<String, String>,
}

#[derive(Default)]
pub(crate) struct EventEngine {
    state: Mutex<EngineState>,
}

struct MatchedRule {
    rule: Value,
    owner: Option<String>,
}

struct ActionOutcome {
    ok: bool,
    error: Option<String>,
    target: Option<String>,
    delivery_id: Option<Value>,
}

impl EventEngine {
    fn rules_path(root: &Path) -> PathBuf {
        root.join("event_rules.json")
    }

    fn ensure_loaded_locked(state: &mut EngineState, root: &Path) {
        if state.loaded {
            return;
        }
        state.loaded = true;
        let path = Self::rules_path(root);
        let Ok(bytes) = std::fs::read(&path) else {
            return;
        };
        let Ok(doc) = serde_json::from_slice::<Value>(&bytes) else {
            return;
        };
        if let Some(rules) = doc.get("rules").and_then(Value::as_array) {
            state.rules = rules.clone();
        }
        if let Some(chains) = doc.get("chains").and_then(Value::as_array) {
            let now = now_ms();
            for item in chains {
                let Some(sid) = item.get("sessionId").and_then(Value::as_str) else {
                    continue;
                };
                let Some(rule_id) = item.get("ruleId").and_then(Value::as_str) else {
                    continue;
                };
                let Some(index) = item
                    .get("index")
                    .and_then(Value::as_u64)
                    .filter(|index| *index >= 1)
                else {
                    continue;
                };
                let entry = ChainEntry {
                    session_id: sid.to_string(),
                    rule_id: rule_id.to_string(),
                    owner: item
                        .get("owner")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    index: index as usize,
                    since: item.get("since").and_then(Value::as_i64).unwrap_or(now),
                    awaiting: item
                        .get("awaiting")
                        .and_then(Value::as_str)
                        .unwrap_or("turn")
                        .to_string(),
                    saw_trigger: item.get("sawTrigger") == Some(&Value::Bool(true)),
                    saw_other: item.get("sawOther") == Some(&Value::Bool(true)),
                    dry_run: item.get("dryRun") == Some(&Value::Bool(true)),
                };
                if let Some(pos) = state.chains.iter().position(|c| c.session_id == sid) {
                    state.chains.remove(pos);
                }
                state.chains.push(entry);
            }
        }
    }

    fn persist_snapshot(root: &Path, rules: &[Value], chains: &[ChainEntry]) -> Result<(), String> {
        let doc = json!({
            "version": 1,
            "rules": rules,
            "chains": chains.iter().map(ChainEntry::to_json).collect::<Vec<_>>(),
        });
        state_file::write_json_atomic(&Self::rules_path(root), &doc)
            .map_err(|error| error.to_string())
    }

    fn push_run_locked(state: &mut EngineState, entry: Value) {
        state.runs.push_back(entry);
        while state.runs.len() > MAX_RUNS {
            state.runs.pop_front();
        }
    }

    pub(crate) fn record_run(&self, entry: Value) {
        let mut state = self.state.lock().unwrap();
        Self::push_run_locked(&mut state, entry);
    }

    pub(crate) fn recent_runs(&self) -> Vec<Value> {
        let state = self.state.lock().unwrap();
        state.runs.iter().cloned().collect()
    }

    pub(crate) fn pending_chains(&self, root: &Path) -> Vec<Value> {
        let mut state = self.state.lock().unwrap();
        Self::ensure_loaded_locked(&mut state, root);
        state.chains.iter().map(ChainEntry::to_json).collect()
    }

    pub(crate) fn rules_list(&self, root: &Path) -> Vec<Value> {
        let mut state = self.state.lock().unwrap();
        Self::ensure_loaded_locked(&mut state, root);
        state.rules.clone()
    }

    pub(crate) fn rules_count(&self, root: &Path) -> i64 {
        let mut state = self.state.lock().unwrap();
        Self::ensure_loaded_locked(&mut state, root);
        state.rules.len() as i64
    }

    pub(crate) fn rules_get(&self, root: &Path, id: &str) -> Option<Value> {
        let mut state = self.state.lock().unwrap();
        Self::ensure_loaded_locked(&mut state, root);
        state
            .rules
            .iter()
            .find(|rule| rule.get("id").and_then(Value::as_str) == Some(id))
            .cloned()
    }

    pub(crate) fn rules_add(&self, root: &Path, rule: Value) -> Result<(), String> {
        let (rules, chains) = {
            let mut state = self.state.lock().unwrap();
            Self::ensure_loaded_locked(&mut state, root);
            if state.rules.len() >= MAX_GLOBAL_RULES {
                return Err("too many global rules".into());
            }
            state.rules.push(rule);
            (state.rules.clone(), state.chains.clone())
        };
        Self::persist_snapshot(root, &rules, &chains)
    }

    pub(crate) fn rules_replace(&self, root: &Path, id: &str, rule: Value) -> Result<bool, String> {
        let snapshot = {
            let mut state = self.state.lock().unwrap();
            Self::ensure_loaded_locked(&mut state, root);
            let Some(slot) = state
                .rules
                .iter_mut()
                .find(|item| item.get("id").and_then(Value::as_str) == Some(id))
            else {
                return Ok(false);
            };
            *slot = rule;
            (state.rules.clone(), state.chains.clone())
        };
        Self::persist_snapshot(root, &snapshot.0, &snapshot.1)?;
        Ok(true)
    }

    pub(crate) fn rules_remove(&self, root: &Path, id: &str) -> Result<bool, String> {
        let snapshot = {
            let mut state = self.state.lock().unwrap();
            Self::ensure_loaded_locked(&mut state, root);
            let before = state.rules.len();
            state
                .rules
                .retain(|item| item.get("id").and_then(Value::as_str) != Some(id));
            if state.rules.len() == before {
                return Ok(false);
            }
            (state.rules.clone(), state.chains.clone())
        };
        Self::persist_snapshot(root, &snapshot.0, &snapshot.1)?;
        Ok(true)
    }
}

// ── Public route helpers ────────────────────────────────────────────────────

pub(crate) fn generate_identity() -> Result<Identity, String> {
    Ok(Identity {
        id: random_uuid_v4().map_err(|error| error.to_string())?,
        created_at: session_records::iso_timestamp_now(),
    })
}

/// Validate a 5-field (or 6-field with leading seconds) cron expression.
pub(crate) fn validate_cron_expression(expression: &str) -> bool {
    super::trigger_scheduler::CronExpr::parse(expression).is_some()
}

/// Validate channel actions on a rule against resident channel plugins.
pub(crate) async fn check_channels(app: &App, rule: &Value) -> Option<String> {
    let actions = events::channel_actions(Some(rule));
    let items = actions.as_array()?;
    for action in items {
        let plugin = action.get("plugin").and_then(Value::as_str).unwrap_or("");
        let target = action.get("target").and_then(Value::as_str).unwrap_or("");
        let row = app.channels.row(plugin);
        if row.is_null() || !truthy(row.get("channel").unwrap_or(&Value::Null)) {
            return Some("unknown channel plugin".to_string());
        }
        if row.get("ready") != Some(&Value::Bool(true)) {
            return Some("channel plugin not running".to_string());
        }
        match app
            .channels
            .request(plugin, json!({}), "targets", Duration::from_secs(3))
            .await
        {
            Ok(reply) => {
                if let Some(targets) = reply.get("targets").and_then(Value::as_array) {
                    if !targets
                        .iter()
                        .any(|entry| entry.get("id").and_then(Value::as_str) == Some(target))
                    {
                        return Some("unknown channel target".to_string());
                    }
                }
            }
            Err(_) => return Some("channel plugin not running".to_string()),
        }
    }
    None
}

/// `GET /api/event-triggers`: combined view of global event rules and session
/// `type: "event"` triggers, each decorated with its latest run.
pub(crate) async fn list_all(app: &Arc<App>) -> Result<Value, String> {
    let app = app.clone();
    tokio::task::spawn_blocking(move || {
        let (rules, runs) = {
            let mut state = app.event_engine.state.lock().unwrap();
            EventEngine::ensure_loaded_locked(&mut state, &app.data_root);
            (state.rules.clone(), state.runs.clone())
        };
        let mut last_by_rule: HashMap<String, Value> = HashMap::new();
        for run in runs {
            if let Some(id) = run.get("ruleId").and_then(Value::as_str) {
                last_by_rule.insert(id.to_string(), run);
            }
        }
        let mut out = Vec::new();
        for rule in rules {
            let last_run = rule
                .get("id")
                .and_then(Value::as_str)
                .and_then(|id| last_by_rule.get(id))
                .cloned()
                .unwrap_or(Value::Null);
            out.push(json!({
                "scope": "global",
                "sessionId": Value::Null,
                "sessionLabel": Value::Null,
                "rule": rule,
                "lastRun": last_run,
            }));
        }
        if let Ok(records) = app.session_records() {
            let session_rows = records.read(|tables| {
                tables
                    .sessions
                    .values()
                    .map(|row| {
                        let value = js::to_serde(row);
                        let sid = value
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        (sid, value)
                    })
                    .collect::<Vec<_>>()
            })?;
            for (sid, record) in session_rows {
                let Some(triggers) = record.get("triggers").and_then(Value::as_array) else {
                    continue;
                };
                let label = record
                    .get("label")
                    .filter(|value| truthy(value))
                    .cloned()
                    .unwrap_or_else(|| json!(sid));
                for trigger in triggers {
                    if trigger.get("type").and_then(Value::as_str) != Some("event") {
                        continue;
                    }
                    let last_run = trigger
                        .get("id")
                        .and_then(Value::as_str)
                        .and_then(|id| last_by_rule.get(id))
                        .cloned()
                        .unwrap_or(Value::Null);
                    out.push(json!({
                        "scope": "session",
                        "sessionId": sid,
                        "sessionLabel": label,
                        "rule": trigger,
                        "lastRun": last_run,
                    }));
                }
            }
        }
        Ok(Value::Array(out))
    })
    .await
    .map_err(|error| error.to_string())?
}

// ── Session trigger CRUD ────────────────────────────────────────────────────

pub(crate) async fn session_trigger_add(
    app: &Arc<App>,
    session_id: String,
    trigger: Value,
    label: String,
) -> Result<bool, String> {
    let records = app.session_records()?;
    let root = app.data_root.clone();
    let stream = app.workspace_stream.clone();
    let sid = session_id.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        let key = JsString::from(sid.as_str());
        let dir_id = records.mutate("http.create-session-trigger", |tables| {
            let Some(record) = tables.sessions.get_mut(&key) else {
                return Ok(None);
            };
            let mut list = record
                .get("triggers")
                .map(js::to_serde)
                .and_then(|v| v.as_array().cloned())
                .unwrap_or_default();
            list.push(trigger);
            quota_guard::set(record, "triggers", js::from_serde(&Value::Array(list)));
            let dir = record
                .get("dirId")
                .map(js::to_serde)
                .and_then(|v| v.as_str().map(str::to_string));
            Ok(Some(dir))
        })?;
        if let Some(Some(dir)) = &dir_id {
            if !dir.trim().is_empty() {
                let _ = super::workspace_stream::append(
                    &stream,
                    &root,
                    dir,
                    json!({
                        "type": "trigger_added",
                        "sessionId": sid,
                        "label": label,
                        "ts": now_ms(),
                    }),
                );
            }
        }
        Ok::<_, String>(dir_id.is_some())
    })
    .await
    .map_err(|error| error.to_string())??;
    Ok(outcome)
}

pub(crate) async fn session_trigger_replace(
    app: &Arc<App>,
    session_id: String,
    tid: String,
    trigger: Value,
) -> Result<Result<(), &'static str>, String> {
    let records = app.session_records()?;
    tokio::task::spawn_blocking(move || {
        let key = JsString::from(session_id.as_str());
        records.mutate("http.update-session-trigger", |tables| {
            let Some(record) = tables.sessions.get_mut(&key) else {
                return Ok(Err("not found"));
            };
            let Some(mut list) = record
                .get("triggers")
                .map(js::to_serde)
                .and_then(|v| v.as_array().cloned())
            else {
                return Ok(Err("not found"));
            };
            let Some(index) = list
                .iter()
                .position(|item| item.get("id").and_then(Value::as_str) == Some(tid.as_str()))
            else {
                return Ok(Err("trigger not found"));
            };
            list[index] = trigger;
            quota_guard::set(record, "triggers", js::from_serde(&Value::Array(list)));
            Ok(Ok(()))
        })
    })
    .await
    .map_err(|error| error.to_string())?
}

pub(crate) async fn session_trigger_delete(
    app: &Arc<App>,
    session_id: String,
    tid: String,
) -> Result<Result<(), &'static str>, String> {
    let records = app.session_records()?;
    tokio::task::spawn_blocking(move || {
        let key = JsString::from(session_id.as_str());
        records.mutate("http.delete-session-trigger", |tables| {
            let Some(record) = tables.sessions.get_mut(&key) else {
                return Ok(Err("not found"));
            };
            let Some(mut list) = record
                .get("triggers")
                .map(js::to_serde)
                .and_then(|v| v.as_array().cloned())
            else {
                return Ok(Err("not found"));
            };
            let before = list.len();
            list.retain(|item| item.get("id").and_then(Value::as_str) != Some(tid.as_str()));
            if list.len() == before {
                return Ok(Err("trigger not found"));
            }
            quota_guard::set(record, "triggers", js::from_serde(&Value::Array(list)));
            Ok(Ok(()))
        })
    })
    .await
    .map_err(|error| error.to_string())?
}

pub(crate) async fn session_trigger_test(
    app: &Arc<App>,
    session_id: String,
    trigger: Value,
) -> Result<Result<(), &'static str>, String> {
    let records = app.session_records()?;
    let sid = session_id.clone();
    let exists = tokio::task::spawn_blocking(move || {
        records.read(|tables| tables.sessions.get(&JsString::from(sid.as_str())).is_some())
    })
    .await
    .map_err(|error| error.to_string())??;
    if !exists {
        return Ok(Err("not found"));
    }
    let app_clone = app.clone();
    tokio::spawn(async move {
        fire_session_trigger(&app_clone, &session_id, &trigger, "manual-test").await;
    });
    Ok(Ok(()))
}

// ── Annotation-live native config & relay ───────────────────────────────────

fn annotation_config_path(app: &App) -> PathBuf {
    app.data_root.join("annotation-live.json")
}

fn load_annotation_targets(path: &Path) -> Vec<Value> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    let Ok(Value::Array(items)) = serde_json::from_slice::<Value>(&bytes) else {
        return Vec::new();
    };
    items
        .into_iter()
        .filter(|item| {
            item.as_object()
                .and_then(|obj| obj.get("url"))
                .and_then(Value::as_str)
                .is_some_and(|url| url.starts_with("http://") || url.starts_with("https://"))
        })
        .collect()
}

fn regex_matches(pattern: Option<&Value>, value: &str) -> bool {
    let Some(raw) = pattern.and_then(Value::as_str) else {
        return true;
    };
    if raw.is_empty() {
        return true;
    }
    static RULE_REGEX_CACHE: std::sync::LazyLock<
        std::sync::Mutex<std::collections::HashMap<String, Option<Regex>>>,
    > = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    let mut cache = RULE_REGEX_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if !cache.contains_key(raw) {
        if cache.len() >= 128 {
            cache.clear();
        }
        let compiled = regex::RegexBuilder::new(raw)
            .size_limit(1 << 20)
            .build()
            .ok();
        cache.insert(raw.to_string(), compiled);
    }
    cache
        .get(raw)
        .and_then(|opt| opt.as_ref())
        .is_some_and(|re| re.is_match(value))
}

pub(crate) async fn annotation_get(app: &App) -> Result<Value, String> {
    let path = annotation_config_path(app);
    tokio::task::spawn_blocking(move || {
        let targets = load_annotation_targets(&path);
        Ok(json!({
            "config": path.to_string_lossy().into_owned(),
            "targets": targets,
        }))
    })
    .await
    .map_err(|error| error.to_string())?
}

pub(crate) async fn annotation_relay(app: &Arc<App>, payload: &Value) -> Result<Value, String> {
    let path = annotation_config_path(app);
    let session_id = payload
        .get("sessionId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let src = payload
        .get("src")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let urls: Vec<String> = tokio::task::spawn_blocking(move || {
        load_annotation_targets(&path)
            .into_iter()
            .filter(|target| {
                let m = target.get("match");
                let session_pat = m.and_then(|v| v.get("session"));
                let src_pat = m.and_then(|v| v.get("src"));
                regex_matches(session_pat, &session_id) && regex_matches(src_pat, &src)
            })
            .filter_map(|target| {
                target
                    .get("url")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .collect()
    })
    .await
    .map_err(|error| error.to_string())?;
    if urls.is_empty() {
        return Ok(json!({ "relayed": 0, "results": [] }));
    }
    let body = payload.to_string().into_bytes();
    let futures = urls.into_iter().map(|raw_url| {
        let app = app.clone();
        let body = body.clone();
        async move {
            let Ok(url) = Url::parse(&raw_url) else {
                return json!({ "ok": false, "refresh": false, "text": "", "error": "invalid url" });
            };
            let mut request = crate::outbound::Request::get(
                url,
                Duration::from_millis(ANNOTATION_RELAY_TIMEOUT_MS),
            );
            request.method = reqwest::Method::POST;
            request
                .headers
                .push(("Content-Type".into(), "application/json".into()));
            request.body = Some(body);
            request.max_body = Some(64 * 1024);
            match app.outbound.send(request).await {
                Ok(reply) => {
                    let data =
                        serde_json::from_slice::<Value>(&reply.body).unwrap_or_else(|_| json!({}));
                    let ok = (200..300).contains(&reply.status)
                        && data.get("ok") != Some(&Value::Bool(false));
                    let refresh = data.get("refresh") == Some(&Value::Bool(true));
                    let text = data
                        .get("text")
                        .and_then(Value::as_str)
                        .map(|s| utf16_prefix(s, 300))
                        .unwrap_or_default();
                    json!({ "ok": ok, "refresh": refresh, "text": text })
                }
                Err(error) => json!({
                    "ok": false,
                    "refresh": false,
                    "text": "",
                    "error": utf16_prefix(&error.message(), 200),
                }),
            }
        }
    });
    let results = join_all(futures).await;
    Ok(json!({
        "relayed": results.len(),
        "results": results,
    }))
}

// ── Real-time Event Rule & Trigger Evaluation Engine ────────────────────────

fn is_terminal_event(kind: &str) -> bool {
    matches!(
        kind,
        "task.finished" | "task.failed" | "task.waiting_user" | "task.waiting_background"
    )
}

#[allow(clippy::too_many_arguments)]
fn build_run_entry(
    rule_id: &str,
    event_id: Option<&str>,
    action_kind: &str,
    event_type: &str,
    ok: bool,
    duration_ms: u64,
    error: Option<String>,
    delivery_id: Option<Value>,
    progress: Option<(usize, usize)>,
) -> Value {
    let run_id = random_uuid_v4().unwrap_or_else(|_| format!("run-{}", now_ms()));
    let mut obj = Map::new();
    obj.insert("runId".into(), json!(run_id));
    obj.insert("ruleId".into(), json!(rule_id));
    obj.insert(
        "eventId".into(),
        event_id.map_or(Value::Null, |id| json!(id)),
    );
    obj.insert("type".into(), json!(action_kind));
    obj.insert("kind".into(), json!(action_kind));
    obj.insert("eventType".into(), json!(event_type));
    obj.insert("status".into(), json!(if ok { "ok" } else { "error" }));
    obj.insert("ok".into(), json!(ok));
    obj.insert("ts".into(), json!(now_ms()));
    obj.insert("durationMs".into(), json!(duration_ms));
    obj.insert("error".into(), error.map_or(Value::Null, |e| json!(e)));
    if let Some(delivery_id) = delivery_id.filter(|v| !v.is_null()) {
        obj.insert("deliveryId".into(), delivery_id);
    }
    if let Some((step, total)) = progress {
        obj.insert("step".into(), json!(step));
        obj.insert("total".into(), json!(total));
    }
    Value::Object(obj)
}

/// Evaluate all matching global rules and session `event` triggers for one
/// recorded event envelope and execute their actions asynchronously.
pub(crate) fn dispatch_event(app: &Arc<App>, event: Value) {
    let depth = event.get("depth").and_then(Value::as_i64).unwrap_or(0);
    if depth >= MAX_DEPTH {
        return;
    }
    let app = app.clone();
    tokio::spawn(async move {
        dispatch_event_inner(app, event).await;
    });
}

async fn dispatch_event_inner(app: Arc<App>, event: Value) {
    let event_type = event
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let event_id = event
        .get("eventId")
        .and_then(Value::as_str)
        .map(str::to_string);
    let session_id = event
        .get("sessionId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    // 1. Sweep expired chains and advance any parked chain for this session.
    let (expired_once, advanced_chain, mut suppress) =
        sweep_and_advance_chains(&app, &event, &event_type, session_id.as_deref()).await;

    for (rule_id, owner) in expired_once {
        consume_once_rule(&app, &rule_id, owner.as_deref(), None).await;
    }
    if let Some((rule, owner, next_step, dry_run)) = advanced_chain {
        let app_clone = app.clone();
        let event_clone = event.clone();
        tokio::spawn(async move {
            execute_rule_steps(&app_clone, event_clone, rule, owner, next_step, dry_run).await;
        });
    }

    // Check self-injected suppression on terminal task events.
    if let Some(sid) = session_id.as_deref() {
        if is_terminal_event(&event_type) {
            let mut state = app.event_engine.state.lock().unwrap();
            if state.self_injected.remove(sid).is_some() {
                suppress = true;
            }
        }
    }

    // 2. Collect candidate rules: enabled global rules + enabled session event triggers.
    let mut candidates: Vec<MatchedRule> = Vec::new();
    {
        let mut state = app.event_engine.state.lock().unwrap();
        EventEngine::ensure_loaded_locked(&mut state, &app.data_root);
        for rule in &state.rules {
            if truthy(rule.get("enabled").unwrap_or(&Value::Null)) {
                candidates.push(MatchedRule {
                    rule: rule.clone(),
                    owner: None,
                });
            }
        }
    }
    if let Some(sid) = session_id.clone() {
        if let Ok(records) = app.session_records() {
            let sid_key = sid.clone();
            if let Ok(Ok(session_triggers)) = tokio::task::spawn_blocking(move || {
                records.read(|tables| {
                    tables
                        .sessions
                        .get(&JsString::from(sid_key.as_str()))
                        .and_then(|row| row.get("triggers"))
                        .map(js::to_serde)
                        .and_then(|v| v.as_array().cloned())
                        .unwrap_or_default()
                })
            })
            .await
            {
                for trigger in session_triggers {
                    if trigger.get("type").and_then(Value::as_str) == Some("event")
                        && truthy(trigger.get("enabled").unwrap_or(&Value::Null))
                    {
                        candidates.push(MatchedRule {
                            rule: trigger,
                            owner: Some(sid.clone()),
                        });
                    }
                }
            }
        }
    }

    // 3. Match patterns, filters, cooldowns, and enforce MAX_FANOUT.
    let mut matched: Vec<MatchedRule> = Vec::new();
    let mut global_stamped: Vec<(String, i64)> = Vec::new();
    let mut session_stamped: Vec<(String, String, i64)> = Vec::new();
    let now = now_ms();

    {
        let mut state = app.event_engine.state.lock().unwrap();
        let mut count = 0usize;
        for candidate in candidates {
            let rule = &candidate.rule;
            let wants = if event_type == "trigger.fired" {
                rule.get("on")
                    .and_then(Value::as_array)
                    .is_some_and(|list| list.iter().any(|item| item == "trigger.fired"))
            } else {
                events::matches_any(rule.get("on"), event.get("type")).unwrap_or(false)
            };
            if !wants {
                continue;
            }
            if !events::matches_filter(Some(rule), Some(&event)).unwrap_or(false) {
                continue;
            }
            if let Some(owner_sid) = candidate.owner.as_deref() {
                if let Some(ids) = rule
                    .get("filter")
                    .and_then(|f| f.get("sessionIds"))
                    .and_then(Value::as_array)
                {
                    if !ids.is_empty() && !ids.iter().any(|id| id.as_str() == Some(owner_sid)) {
                        continue;
                    }
                }
            }
            let action_kind = rule
                .get("action")
                .and_then(|a| a.get("kind"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if suppress && action_kind == "inject-prompt" {
                continue;
            }
            let Some(rule_id) = rule.get("id").and_then(Value::as_str) else {
                continue;
            };
            let cooldown_key = match &candidate.owner {
                Some(owner_sid) => format!("{rule_id}:{owner_sid}"),
                None => rule_id.to_string(),
            };
            let cooldown_ms = rule.get("cooldownMs").and_then(Value::as_i64).unwrap_or(0);
            if cooldown_ms > 0 {
                if let Some(&last_ts) = state.last_fired.get(&cooldown_key) {
                    if now.saturating_sub(last_ts) < cooldown_ms {
                        continue;
                    }
                }
            }
            count += 1;
            if count > MAX_FANOUT {
                EventEngine::push_run_locked(
                    &mut state,
                    build_run_entry(
                        rule_id,
                        event_id.as_deref(),
                        action_kind,
                        &event_type,
                        false,
                        0,
                        Some("fanout cap".to_string()),
                        None,
                        None,
                    ),
                );
                break;
            }
            state.last_fired.insert(cooldown_key, now);
            if let Some(owner_sid) = &candidate.owner {
                session_stamped.push((owner_sid.clone(), rule_id.to_string(), now));
            } else {
                if let Some(live_rule) = state
                    .rules
                    .iter_mut()
                    .find(|r| r.get("id").and_then(Value::as_str) == Some(rule_id))
                {
                    if let Some(obj) = live_rule.as_object_mut() {
                        obj.insert("lastFiredAt".into(), json!(now));
                    }
                }
                global_stamped.push((rule_id.to_string(), now));
            }
            matched.push(candidate);
        }
    }

    // Persist `lastFiredAt` stamps asynchronously on session triggers & global rules.
    if !global_stamped.is_empty() {
        let root = app.data_root.clone();
        let (rules_snap, chains_snap) = {
            let state = app.event_engine.state.lock().unwrap();
            (state.rules.clone(), state.chains.clone())
        };
        let _ = tokio::task::spawn_blocking(move || {
            let _ = EventEngine::persist_snapshot(&root, &rules_snap, &chains_snap);
        })
        .await;
    }
    for (owner_sid, rule_id, at) in session_stamped {
        stamp_session_trigger_last_fired(&app, &owner_sid, &rule_id, at).await;
    }

    // 4. Execute each matched rule asynchronously.
    for candidate in matched {
        let app_clone = app.clone();
        let event_clone = event.clone();
        tokio::spawn(async move {
            execute_rule_steps(
                &app_clone,
                event_clone,
                candidate.rule,
                candidate.owner,
                0,
                false,
            )
            .await;
        });
    }
}

async fn sweep_and_advance_chains(
    app: &Arc<App>,
    event: &Value,
    event_type: &str,
    session_id: Option<&str>,
) -> (
    Vec<(String, Option<String>)>,
    Option<(Value, Option<String>, usize, bool)>,
    bool,
) {
    let now = now_ms();
    let mut expired_once = Vec::new();
    let mut stopped_once: Option<(String, Option<String>)> = None;
    let mut to_advance: Option<(ChainEntry, bool)> = None;
    let mut persist_needed = false;
    let mut suppress = false;

    {
        let mut state = app.event_engine.state.lock().unwrap();
        EventEngine::ensure_loaded_locked(&mut state, &app.data_root);
        let mut retained = Vec::with_capacity(state.chains.len());
        let mut timed_out = Vec::new();
        for chain in state.chains.drain(..) {
            if now.saturating_sub(chain.since) >= CHAIN_STEP_TIMEOUT_MS {
                timed_out.push(chain);
                persist_needed = true;
            } else {
                retained.push(chain);
            }
        }
        state.chains = retained;
        for chain in timed_out {
            EventEngine::push_run_locked(
                &mut state,
                build_run_entry(
                    &chain.rule_id,
                    None,
                    "chain",
                    "chain.timeout",
                    false,
                    0,
                    Some("chain timed out".to_string()),
                    None,
                    Some((chain.index + 1, chain.index + 1)),
                ),
            );
            if !chain.dry_run {
                expired_once.push((chain.rule_id, chain.owner));
            }
        }

        if let Some(sid) = session_id {
            if let Some(pos) = state.chains.iter().position(|c| c.session_id == sid) {
                if event_type == "turn.completed" {
                    if state.chains[pos].awaiting == "turn" {
                        let is_trigger = event
                            .get("data")
                            .and_then(|d| d.get("lineageKind"))
                            .and_then(Value::as_str)
                            == Some("trigger");
                        if is_trigger {
                            state.chains[pos].saw_trigger = true;
                        } else {
                            state.chains[pos].saw_other = true;
                        }
                        persist_needed = true;
                    }
                } else if is_terminal_event(event_type) {
                    let chain = &state.chains[pos];
                    let ignore_turn =
                        chain.awaiting == "turn" && chain.saw_other && !chain.saw_trigger;
                    let ignore_inject = chain.awaiting == "inject" && event_type != "task.finished";
                    if !ignore_turn && !ignore_inject {
                        let stop = event_type == "task.failed" || event_type == "task.waiting_user";
                        if event_type == "task.finished" || stop {
                            let removed = state.chains.remove(pos);
                            persist_needed = true;
                            suppress = true;
                            if stop {
                                EventEngine::push_run_locked(
                                    &mut state,
                                    build_run_entry(
                                        &removed.rule_id,
                                        event.get("eventId").and_then(Value::as_str),
                                        "chain",
                                        event_type,
                                        false,
                                        0,
                                        Some(format!("chain stopped: {event_type}")),
                                        None,
                                        Some((removed.index + 1, removed.index + 1)),
                                    ),
                                );
                                if !removed.dry_run {
                                    stopped_once = Some((removed.rule_id, removed.owner));
                                }
                            } else {
                                to_advance = Some((removed, false));
                            }
                        } else {
                            suppress = true;
                        }
                    }
                }
            }
        }
    }

    if persist_needed {
        let root = app.data_root.clone();
        let (rules_snap, chains_snap) = {
            let state = app.event_engine.state.lock().unwrap();
            (state.rules.clone(), state.chains.clone())
        };
        let _ = tokio::task::spawn_blocking(move || {
            let _ = EventEngine::persist_snapshot(&root, &rules_snap, &chains_snap);
        })
        .await;
    }

    if let Some((rule_id, owner)) = stopped_once {
        consume_once_rule(app, &rule_id, owner.as_deref(), Some(event)).await;
    }

    let advanced_chain = if let Some((chain, _)) = to_advance {
        let live = find_live_rule(app, &chain.rule_id, chain.owner.as_deref()).await;
        let valid = live.as_ref().is_some_and(|rule| {
            truthy(rule.get("enabled").unwrap_or(&Value::Null))
                && rule
                    .get("then")
                    .and_then(Value::as_array)
                    .is_some_and(|then| chain.index <= then.len())
        });
        if valid {
            live.map(|rule| (rule, chain.owner, chain.index, chain.dry_run))
        } else {
            app.event_engine.record_run(build_run_entry(
                &chain.rule_id,
                event.get("eventId").and_then(Value::as_str),
                "chain",
                event_type,
                false,
                0,
                Some("chain cancelled (rule changed)".to_string()),
                None,
                Some((chain.index + 1, chain.index + 1)),
            ));
            None
        }
    } else {
        None
    };

    (expired_once, advanced_chain, suppress)
}

async fn find_live_rule(app: &Arc<App>, rule_id: &str, owner: Option<&str>) -> Option<Value> {
    match owner {
        None => app.event_engine.rules_get(&app.data_root, rule_id),
        Some(sid) => {
            let records = app.session_records().ok()?;
            let sid = sid.to_string();
            let rid = rule_id.to_string();
            tokio::task::spawn_blocking(move || {
                records
                    .read(|tables| {
                        tables
                            .sessions
                            .get(&JsString::from(sid.as_str()))
                            .and_then(|row| row.get("triggers"))
                            .map(js::to_serde)
                            .and_then(|v| v.as_array().cloned())
                            .and_then(|list| {
                                list.into_iter().find(|item| {
                                    item.get("id").and_then(Value::as_str) == Some(rid.as_str())
                                })
                            })
                    })
                    .ok()
                    .flatten()
            })
            .await
            .ok()
            .flatten()
        }
    }
}

async fn park_chain(
    app: &Arc<App>,
    target_sid: &str,
    rule_id: &str,
    owner: Option<&str>,
    index: usize,
    awaiting: &str,
    dry_run: bool,
) {
    let (rules_snap, chains_snap) = {
        let mut state = app.event_engine.state.lock().unwrap();
        EventEngine::ensure_loaded_locked(&mut state, &app.data_root);
        if let Some(pos) = state.chains.iter().position(|c| c.session_id == target_sid) {
            let prev = state.chains.remove(pos);
            if prev.rule_id != rule_id || prev.index != index {
                EventEngine::push_run_locked(
                    &mut state,
                    build_run_entry(
                        &prev.rule_id,
                        None,
                        "chain",
                        "chain.drop",
                        false,
                        0,
                        Some("chain superseded".to_string()),
                        None,
                        Some((prev.index + 1, prev.index + 1)),
                    ),
                );
            }
        }
        state.chains.push(ChainEntry {
            session_id: target_sid.to_string(),
            rule_id: rule_id.to_string(),
            owner: owner.map(str::to_string),
            index,
            since: now_ms(),
            awaiting: awaiting.to_string(),
            saw_trigger: false,
            saw_other: false,
            dry_run,
        });
        while state.chains.len() > MAX_CHAINS {
            let dropped = state.chains.remove(0);
            EventEngine::push_run_locked(
                &mut state,
                build_run_entry(
                    &dropped.rule_id,
                    None,
                    "chain",
                    "chain.drop",
                    false,
                    0,
                    Some("chain dropped (too many pending)".to_string()),
                    None,
                    Some((dropped.index + 1, dropped.index + 1)),
                ),
            );
        }
        (state.rules.clone(), state.chains.clone())
    };
    let root = app.data_root.clone();
    let _ = tokio::task::spawn_blocking(move || {
        let _ = EventEngine::persist_snapshot(&root, &rules_snap, &chains_snap);
    })
    .await;
}

async fn consume_once_rule(
    app: &Arc<App>,
    rule_id: &str,
    owner: Option<&str>,
    event: Option<&Value>,
) {
    let at = now_ms();
    let consumed_rule: Option<Value> = match owner {
        None => {
            let snapshot = {
                let mut state = app.event_engine.state.lock().unwrap();
                EventEngine::ensure_loaded_locked(&mut state, &app.data_root);
                let mut found = None;
                if let Some(rule) = state
                    .rules
                    .iter_mut()
                    .find(|r| r.get("id").and_then(Value::as_str) == Some(rule_id))
                {
                    if truthy(rule.get("enabled").unwrap_or(&Value::Null))
                        && rule.get("once") == Some(&Value::Bool(true))
                    {
                        if let Some(obj) = rule.as_object_mut() {
                            obj.insert("enabled".into(), Value::Bool(false));
                            obj.insert("firedAt".into(), json!(at));
                        }
                        found = Some(rule.clone());
                    }
                }
                found.map(|rule| (rule, state.rules.clone(), state.chains.clone()))
            };
            if let Some((rule, rules_snap, chains_snap)) = snapshot {
                let root = app.data_root.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = EventEngine::persist_snapshot(&root, &rules_snap, &chains_snap);
                })
                .await;
                Some(rule)
            } else {
                None
            }
        }
        Some(owner_sid) => {
            let Ok(records) = app.session_records() else {
                return;
            };
            let sid = owner_sid.to_string();
            let rid = rule_id.to_string();
            tokio::task::spawn_blocking(move || {
                records
                    .mutate("runtime.event-rule-consumed", |tables| {
                        let Some(record) = tables.sessions.get_mut(&JsString::from(sid.as_str()))
                        else {
                            return Ok(None);
                        };
                        let Some(mut list) = record
                            .get("triggers")
                            .map(js::to_serde)
                            .and_then(|v| v.as_array().cloned())
                        else {
                            return Ok(None);
                        };
                        let Some(item) = list.iter_mut().find(|item| {
                            item.get("id").and_then(Value::as_str) == Some(rid.as_str())
                        }) else {
                            return Ok(None);
                        };
                        if !truthy(item.get("enabled").unwrap_or(&Value::Null))
                            || item.get("once") != Some(&Value::Bool(true))
                        {
                            return Ok(None);
                        }
                        if let Some(obj) = item.as_object_mut() {
                            obj.insert("enabled".into(), Value::Bool(false));
                            obj.insert("firedAt".into(), json!(at));
                        }
                        let consumed = item.clone();
                        quota_guard::set(record, "triggers", js::from_serde(&Value::Array(list)));
                        Ok(Some(consumed))
                    })
                    .ok()
                    .flatten()
            })
            .await
            .ok()
            .flatten()
        }
    };

    if let Some(rule) = consumed_rule {
        let action_kind = rule
            .get("action")
            .and_then(|a| a.get("kind"))
            .and_then(Value::as_str)
            .unwrap_or("action");
        if action_kind != "notify" {
            let name = rule
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let label = if !name.is_empty() {
                name.to_string()
            } else {
                let on = rule
                    .get("on")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default();
                format!("{on} → {action_kind}")
            };
            let target_sid = event
                .and_then(|e| e.get("sessionId"))
                .and_then(Value::as_str)
                .or(owner)
                .unwrap_or("events");
            let _ = super::web_push::send_event_notification(
                app,
                target_sid,
                "succeeded",
                &format!("一次性钩子已触发并自动关闭：{label}"),
                None,
                None,
            )
            .await;
        }
    }
}

async fn stamp_session_trigger_last_fired(app: &Arc<App>, sid: &str, tid: &str, at: i64) {
    let Ok(records) = app.session_records() else {
        return;
    };
    let sid = sid.to_string();
    let tid = tid.to_string();
    let _ = tokio::task::spawn_blocking(move || {
        let _ = records.mutate("runtime.event-rule-fired", |tables| {
            let Some(record) = tables.sessions.get_mut(&JsString::from(sid.as_str())) else {
                return Ok(());
            };
            let Some(mut list) = record
                .get("triggers")
                .map(js::to_serde)
                .and_then(|v| v.as_array().cloned())
            else {
                return Ok(());
            };
            if let Some(item) = list
                .iter_mut()
                .find(|item| item.get("id").and_then(Value::as_str) == Some(tid.as_str()))
            {
                if let Some(obj) = item.as_object_mut() {
                    obj.insert("lastFiredAt".into(), json!(at));
                }
                quota_guard::set(record, "triggers", js::from_serde(&Value::Array(list)));
            }
            Ok(())
        });
    })
    .await;
}

async fn execute_rule_steps(
    app: &Arc<App>,
    event: Value,
    rule: Value,
    owner: Option<String>,
    start_step: usize,
    dry_run: bool,
) {
    let rule_id = rule
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let event_type = event
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let event_id = event
        .get("eventId")
        .and_then(Value::as_str)
        .map(str::to_string);
    let depth = event.get("depth").and_then(Value::as_i64).unwrap_or(0);
    let then_steps = rule
        .get("then")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let total = 1 + then_steps.len();

    let mut step = start_step;
    while step < total {
        let action = if step == 0 {
            rule.get("action").cloned().unwrap_or(Value::Null)
        } else {
            then_steps[step - 1].clone()
        };
        let action_kind = action
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let progress = (total > 1).then_some((step + 1, total));

        let started = Instant::now();
        let outcome = execute_action(app, &event, &rule, &action).await;
        let duration_ms = started.elapsed().as_millis() as u64;

        let is_inject = action_kind == "inject-prompt";
        if step > 0 && is_inject && outcome.error.as_deref() == Some("target_busy") {
            app.event_engine.record_run(build_run_entry(
                &rule_id,
                event_id.as_deref(),
                &action_kind,
                &event_type,
                false,
                duration_ms,
                Some("chain waiting: target busy".to_string()),
                None,
                progress,
            ));
            let target = outcome
                .target
                .as_deref()
                .or_else(|| event.get("sessionId").and_then(Value::as_str))
                .unwrap_or("");
            if !target.is_empty() {
                park_chain(
                    app,
                    target,
                    &rule_id,
                    owner.as_deref(),
                    step,
                    "inject",
                    false,
                )
                .await;
            }
            return;
        }

        app.event_engine.record_run(build_run_entry(
            &rule_id,
            event_id.as_deref(),
            &action_kind,
            &event_type,
            outcome.ok,
            duration_ms,
            outcome.error.clone(),
            outcome.delivery_id.clone(),
            progress,
        ));

        if is_inject && outcome.ok {
            if let Some(target) = &outcome.target {
                let mut state = app.event_engine.state.lock().unwrap();
                state.self_injected.insert(target.clone(), rule_id.clone());
            }
        }

        // Emit `trigger.fired` at depth + 1.
        let mut fired_data = json!({
            "ruleId": rule_id,
            "actionKind": action_kind,
            "ok": outcome.ok,
            "cause": event_type,
        });
        if let Some((s, t)) = progress {
            fired_data["step"] = json!(s);
            fired_data["total"] = json!(t);
        }
        let session_val = event.get("sessionId").cloned().unwrap_or(Value::Null);
        let dir_val = event.get("dirId").cloned().unwrap_or(Value::Null);
        let origin = json!(format!("rule:{rule_id}"));
        if let Ok((fired_event, true)) = super::standalone_events::record_with_meta(
            app,
            "trigger.fired",
            session_val,
            dir_val,
            fired_data,
            origin,
            depth + 1,
        )
        .await
        {
            if depth + 1 < MAX_DEPTH {
                dispatch_event(app, fired_event);
            }
        }

        let next = step + 1;
        if outcome.ok && next < total {
            if is_inject {
                if let Some(target) = outcome.target.as_deref() {
                    park_chain(
                        app,
                        target,
                        &rule_id,
                        owner.as_deref(),
                        next,
                        "turn",
                        dry_run,
                    )
                    .await;
                }
                return;
            }
            step = next;
            continue;
        }

        if outcome.ok && rule.get("once") == Some(&Value::Bool(true)) && !dry_run {
            consume_once_rule(app, &rule_id, owner.as_deref(), Some(&event)).await;
        }
        return;
    }
}

// ── Action Executors ────────────────────────────────────────────────────────

async fn execute_action(
    app: &Arc<App>,
    event: &Value,
    rule: &Value,
    action: &Value,
) -> ActionOutcome {
    match action.get("kind").and_then(Value::as_str).unwrap_or("") {
        "webhook" => execute_webhook(app, event, action).await,
        "notify" => execute_notify(app, event, action).await,
        "inject-prompt" => execute_inject_prompt(app, event, rule, action).await,
        "channel" => execute_channel(app, event, rule, action).await,
        other => ActionOutcome {
            ok: false,
            error: Some(format!("unknown action kind: {other}")),
            target: None,
            delivery_id: None,
        },
    }
}

// ── Webhook Action (SSRF protection + HMAC-SHA256 + retry) ──────────────────

fn allow_private_webhooks() -> bool {
    std::env::var("MULTICC_EVENT_WEBHOOK_ALLOW_PRIVATE")
        .ok()
        .is_some_and(|v| v == "1")
}

pub(crate) fn is_private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, _, _] = v4.octets();
            a == 0
                || a == 10
                || a == 127
                || (a == 169 && b == 254)
                || (a == 172 && (16..=31).contains(&b))
                || (a == 192 && b == 168)
                || (a == 100 && (64..=127).contains(&b))
                || v4.is_multicast()
                || v4.is_broadcast()
                || v4.is_unspecified()
        }
        IpAddr::V6(v6) => {
            if v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() {
                return true;
            }
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_private_ip(IpAddr::V4(mapped));
            }
            let first = v6.segments()[0];
            // fc00::/7 (ULA) or fe80::/10 (link-local)
            (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
        }
    }
}

async fn check_webhook_ssrf(url: &Url) -> Option<&'static str> {
    if allow_private_webhooks() {
        return None;
    }
    let Some(host) = url.host_str() else {
        return Some("invalid webhook url");
    };
    let clean = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = clean.parse::<IpAddr>() {
        return is_private_ip(ip).then_some("private address blocked");
    }
    let lower = clean.to_ascii_lowercase();
    if lower == "localhost" || lower.ends_with(".localhost") || lower.ends_with(".local") {
        return Some("private address blocked");
    }
    let port = url.port_or_known_default().unwrap_or(80);
    let Ok(addrs) = tokio::net::lookup_host((clean, port)).await else {
        return Some("private address blocked");
    };
    let mut saw_any = false;
    for addr in addrs {
        saw_any = true;
        if is_private_ip(addr.ip()) {
            return Some("private address blocked");
        }
    }
    if !saw_any {
        return Some("private address blocked");
    }
    None
}

fn webhook_body(event: &Value, include_conclusion: bool) -> String {
    let data = event.get("data");
    let field = |key: &str| {
        data.and_then(|d| d.get(key))
            .filter(|v| truthy(v))
            .cloned()
            .unwrap_or(Value::Null)
    };
    let goal_str = data
        .and_then(|d| d.get("goal"))
        .filter(|v| truthy(v))
        .map(multicc_core::js::serde::js_string)
        .unwrap_or_default();
    let mut selected = Map::new();
    selected.insert("taskId".into(), field("taskId"));
    selected.insert("goal".into(), json!(utf16_prefix(&goal_str, 120)));
    for key in [
        "phase",
        "classifyState",
        "goalState",
        "from",
        "to",
        "source",
    ] {
        selected.insert(key.into(), field(key));
    }
    selected.insert(
        "cancelled".into(),
        json!(data.and_then(|d| d.get("cancelled")) == Some(&Value::Bool(true))),
    );
    selected.insert("errorCategory".into(), field("errorCategory"));
    if include_conclusion {
        for key in ["conclusion", "summary"] {
            let text = data
                .and_then(|d| d.get(key))
                .filter(|v| truthy(v))
                .cloned()
                .unwrap_or_else(|| json!(""));
            selected.insert(key.into(), text);
        }
    }
    let mut out = Map::new();
    for key in ["eventId", "seq", "ts", "type", "sessionId", "dirId"] {
        out.insert(key.into(), event.get(key).cloned().unwrap_or(Value::Null));
    }
    out.insert("data".into(), Value::Object(selected));
    utf16_prefix(&Value::Object(out).to_string(), WEBHOOK_MAX_BODY_UNITS)
}

pub(crate) fn sign_webhook(secret: &str, body: &str, timestamp: &str) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    let message = format!("{timestamp}.{body}");
    let tag = hmac::sign(&key, message.as_bytes());
    let mut hex = String::with_capacity(tag.as_ref().len() * 2);
    for byte in tag.as_ref() {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    format!("sha256={hex}")
}

async fn execute_webhook(app: &Arc<App>, event: &Value, action: &Value) -> ActionOutcome {
    let raw_url = action.get("url").and_then(Value::as_str).unwrap_or("");
    let Ok(url) = Url::parse(raw_url) else {
        return ActionOutcome {
            ok: false,
            error: Some("invalid webhook url".to_string()),
            target: None,
            delivery_id: None,
        };
    };
    if !matches!(url.scheme(), "http" | "https") {
        return ActionOutcome {
            ok: false,
            error: Some("webhook url must be http(s)".to_string()),
            target: None,
            delivery_id: None,
        };
    }
    if let Some(blocked) = check_webhook_ssrf(&url).await {
        return ActionOutcome {
            ok: false,
            error: Some(blocked.to_string()),
            target: None,
            delivery_id: None,
        };
    }
    let include_conclusion = action.get("includeConclusion") == Some(&Value::Bool(true));
    let body = webhook_body(event, include_conclusion);
    let timestamp = (now_ms() / 1000).to_string();
    let mut headers = vec![
        ("Content-Type".to_string(), "application/json".to_string()),
        (
            "X-Multicc-Event".to_string(),
            event
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        ),
        (
            "X-Multicc-Event-Id".to_string(),
            event
                .get("eventId")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        ),
        ("X-Multicc-Timestamp".to_string(), timestamp.clone()),
    ];
    if let Some(secret_name) = action
        .get("secretName")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        let session_id = event.get("sessionId").and_then(Value::as_str);
        let Some(secret) =
            super::secrets_vault::read_key(app, secret_name, "event-webhook", session_id).await
        else {
            return ActionOutcome {
                ok: false,
                error: Some("webhook secret not found".to_string()),
                target: None,
                delivery_id: None,
            };
        };
        headers.push((
            "X-Multicc-Signature".to_string(),
            sign_webhook(&secret, &body, &timestamp),
        ));
    }

    let mut last_error = "webhook failed".to_string();
    for attempt in 1u64..=3 {
        let mut request =
            crate::outbound::Request::get(url.clone(), Duration::from_millis(WEBHOOK_TIMEOUT_MS));
        request.method = reqwest::Method::POST;
        request.headers = headers.clone();
        request.body = Some(body.as_bytes().to_vec());
        request.max_body = Some(64 * 1024);
        match app.outbound.send(request).await {
            Ok(reply) if (200..300).contains(&reply.status) => {
                return ActionOutcome {
                    ok: true,
                    error: None,
                    target: None,
                    delivery_id: None,
                };
            }
            Ok(reply) => {
                last_error = format!("http {}", reply.status);
                if (400..500).contains(&reply.status) && reply.status != 429 {
                    break;
                }
            }
            Err(error) => {
                last_error = utf16_prefix(&error.message(), 40);
            }
        }
        if attempt < 3 {
            tokio::time::sleep(Duration::from_millis(500 * attempt)).await;
        }
    }
    ActionOutcome {
        ok: false,
        error: Some(last_error),
        target: None,
        delivery_id: None,
    }
}

// ── Notify Action ───────────────────────────────────────────────────────────

async fn execute_notify(app: &Arc<App>, event: &Value, action: &Value) -> ActionOutcome {
    let event_type = event.get("type").and_then(Value::as_str).unwrap_or("");
    let kind = match event_type {
        "task.failed" => "error",
        "task.achieved" | "task.finished" => "succeeded",
        "task.needs_interaction" | "task.waiting_user" | "task.waiting_background" => "waiting",
        _ => "waiting",
    };
    let data = event.get("data");
    let goal = data
        .and_then(|d| d.get("goal"))
        .filter(|v| truthy(v))
        .map(multicc_core::js::serde::js_string)
        .map(|s| utf16_prefix(&s, 80))
        .unwrap_or_default();
    let custom = action.get("message").and_then(Value::as_str).unwrap_or("");
    let message = if !custom.is_empty() {
        custom.to_string()
    } else if !goal.is_empty() {
        format!("{event_type} · {goal}")
    } else {
        event_type.to_string()
    };
    let session_id = event
        .get("sessionId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("events");
    let classify_state = data
        .and_then(|d| d.get("classifyState"))
        .and_then(Value::as_str);
    let goal_state = data
        .and_then(|d| d.get("goalState"))
        .and_then(Value::as_str);
    let ok = super::web_push::send_event_notification(
        app,
        session_id,
        kind,
        &message,
        classify_state,
        goal_state,
    )
    .await;
    ActionOutcome {
        ok,
        error: (!ok).then(|| "notify failed".to_string()),
        target: None,
        delivery_id: None,
    }
}

// ── Inject-Prompt Action & Post-Turn Session Triggers ───────────────────────

fn sanitize_client_id(raw: &str) -> String {
    raw.chars()
        .take(160)
        .map(|c| {
            if c.is_ascii_alphanumeric() || "_.:-".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect()
}

async fn inject_prompt_into_session(
    app: &Arc<App>,
    target_session_id: &str,
    prompt: &str,
    client_msg_id: String,
) -> Result<(), String> {
    let root = app.data_root.clone();
    let sid = target_session_id.to_string();
    let task_id = tokio::task::spawn_blocking(move || {
        let store = TaskStore::open(
            root.join("task-shells.sqlite")
                .to_str()
                .ok_or_else(|| "invalid task store path".to_string())?,
        )?;
        let task = store.chat_task_for_session(&sid)?;
        task.get("id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| "target_not_found".to_string())
    })
    .await
    .map_err(|error| error.to_string())??;

    let body = json!({
        "text": prompt,
        "clientMsgId": sanitize_client_id(&client_msg_id),
        "intent": "work",
    });
    match crate::ws_chat_native::shell_system_delivery(app, &task_id, body, "trigger").await {
        Ok(result) if result.get("ok") == Some(&Value::Bool(true)) => Ok(()),
        Ok(result) => Err(result
            .get("code")
            .or_else(|| result.get("error"))
            .and_then(Value::as_str)
            .unwrap_or("target busy or missing")
            .to_string()),
        Err(error) => {
            let parsed = error
                .strip_prefix("TASK_RULE:")
                .and_then(|s| serde_json::from_str::<Value>(s).ok());
            Err(parsed
                .as_ref()
                .and_then(|v| v.get("code").or_else(|| v.get("message")))
                .and_then(Value::as_str)
                .unwrap_or("target busy or missing")
                .to_string())
        }
    }
}

async fn execute_inject_prompt(
    app: &Arc<App>,
    event: &Value,
    rule: &Value,
    action: &Value,
) -> ActionOutcome {
    let target_session = if let Some(spec) = action.get("newSession").filter(|v| truthy(v)) {
        let source_sid = event
            .get("sessionId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let (source_dir, source_cli) = if let Some(sid) = source_sid {
            let sid_owned = sid.to_string();
            let rec = app.session_records().ok();
            match rec {
                Some(records) => tokio::task::spawn_blocking(move || {
                    records
                        .read(|tables| {
                            tables
                                .sessions
                                .get(&JsString::from(sid_owned.as_str()))
                                .map(js::to_serde)
                        })
                        .ok()
                        .flatten()
                })
                .await
                .ok()
                .flatten()
                .map(|row| {
                    (
                        row.get("dirId").and_then(Value::as_str).map(str::to_string),
                        row.get("cli").and_then(Value::as_str).map(str::to_string),
                    )
                })
                .unwrap_or((None, None)),
                None => (None, None),
            }
        } else {
            (None, None)
        };
        let dir_id = spec
            .get("dirId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or(source_dir)
            .or_else(|| {
                event
                    .get("dirId")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            });
        let Some(dir_id) = dir_id else {
            return ActionOutcome {
                ok: false,
                error: Some("no workspace for the new session".to_string()),
                target: None,
                delivery_id: None,
            };
        };
        let title = spec
            .get("title")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                rule.get("name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
            .or_else(|| {
                event
                    .get("data")
                    .and_then(|d| d.get("goal"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(|s| utf16_prefix(s, 60))
            })
            .unwrap_or_else(|| "Hook".to_string());
        let cli = spec
            .get("cli")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or(source_cli)
            .unwrap_or_else(|| "claude".to_string());
        let client_key = sanitize_client_id(&format!(
            "hook:{}:{}",
            event.get("eventId").and_then(Value::as_str).unwrap_or(""),
            rule.get("id").and_then(Value::as_str).unwrap_or("")
        ));
        let Some(owner_sid) = source_sid else {
            return ActionOutcome {
                ok: false,
                error: Some("session create failed".to_string()),
                target: None,
                delivery_id: None,
            };
        };
        let create_spec = json!({
            "dirId": dir_id,
            "title": utf16_prefix(&title, 120),
            "cli": cli,
        });
        match crate::ws_chat_native::orchestration::create_dispatch_target(
            app,
            owner_sid,
            &client_key,
            create_spec,
        )
        .await
        {
            Ok(created) => match created.get("chatId").and_then(Value::as_str) {
                Some(chat_id) if !chat_id.is_empty() => chat_id.to_string(),
                _ => {
                    return ActionOutcome {
                        ok: false,
                        error: Some("session create failed".to_string()),
                        target: None,
                        delivery_id: None,
                    };
                }
            },
            Err(error) => {
                return ActionOutcome {
                    ok: false,
                    error: Some(error),
                    target: None,
                    delivery_id: None,
                };
            }
        }
    } else {
        let target = action
            .get("targetSessionId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                event
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            });
        let Some(target) = target else {
            return ActionOutcome {
                ok: false,
                error: Some("no target session".to_string()),
                target: None,
                delivery_id: None,
            };
        };
        target.to_string()
    };

    let instruction = action.get("prompt").and_then(Value::as_str);
    let prompt = match events::render_injection_value(event, instruction) {
        Ok(text) => text,
        Err(error) => {
            return ActionOutcome {
                ok: false,
                error: Some(error),
                target: Some(target_session),
                delivery_id: None,
            };
        }
    };
    let client_msg_id = format!(
        "event:{}:{}",
        event.get("eventId").and_then(Value::as_str).unwrap_or(""),
        rule.get("id").and_then(Value::as_str).unwrap_or("")
    );
    match inject_prompt_into_session(app, &target_session, &prompt, client_msg_id).await {
        Ok(()) => ActionOutcome {
            ok: true,
            error: None,
            target: Some(target_session),
            delivery_id: None,
        },
        Err(error) => ActionOutcome {
            ok: false,
            error: Some(error),
            target: Some(target_session),
            delivery_id: None,
        },
    }
}

// ── Channel Action ──────────────────────────────────────────────────────────

fn category_of_event(kind: &str) -> &'static str {
    match kind {
        "task.failed" => "error",
        "task.waiting_user" | "task.needs_interaction" => "question",
        "task.waiting_background" => "background",
        "task.finished" | "task.achieved" => "done",
        _ => "info",
    }
}

async fn execute_channel(
    app: &Arc<App>,
    event: &Value,
    rule: &Value,
    action: &Value,
) -> ActionOutcome {
    let plugin = action.get("plugin").and_then(Value::as_str).unwrap_or("");
    let target = action.get("target").and_then(Value::as_str).unwrap_or("");
    let rule_id = rule.get("id").and_then(Value::as_str).unwrap_or("");
    let event_type = event.get("type").and_then(Value::as_str).unwrap_or("");
    let session_id = event.get("sessionId").and_then(Value::as_str).unwrap_or("");
    let category = category_of_event(event_type);

    let (task_name, project) = if !session_id.is_empty() {
        let sid = session_id.to_string();
        if let Ok(records) = app.session_records() {
            tokio::task::spawn_blocking(move || {
                records
                    .read(|tables| {
                        let row = tables.sessions.get(&JsString::from(sid.as_str()))?;
                        let label = row
                            .get("label")
                            .map(js::to_serde)
                            .and_then(|v| v.as_str().map(str::to_string))
                            .unwrap_or_default();
                        let dir_id = row
                            .get("dirId")
                            .map(js::to_serde)
                            .and_then(|v| v.as_str().map(str::to_string))
                            .unwrap_or_default();
                        let dir_path = tables
                            .directories
                            .get(&JsString::from(dir_id.as_str()))
                            .and_then(|d| d.get("path"))
                            .map(js::to_serde)
                            .and_then(|v| v.as_str().map(str::to_string))
                            .unwrap_or_default();
                        let trimmed = dir_path.trim_end_matches('/');
                        let root = trimmed
                            .split("/.multicc-worktrees/")
                            .next()
                            .unwrap_or(trimmed);
                        let project = root.rsplit('/').next().unwrap_or("").to_string();
                        Some((utf16_prefix(&label, 80), utf16_prefix(&project, 80)))
                    })
                    .ok()
                    .flatten()
            })
            .await
            .ok()
            .flatten()
            .unwrap_or_default()
        } else {
            (String::new(), String::new())
        }
    } else {
        (String::new(), String::new())
    };

    let raw_summary = action
        .get("message")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            event
                .get("data")
                .and_then(|d| d.get("goal"))
                .and_then(Value::as_str)
        })
        .unwrap_or("");
    let cleaned = raw_summary
        .trim_start_matches("[Chat]")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let chosen = if !cleaned.is_empty() {
        cleaned
    } else if !task_name.is_empty() {
        task_name.clone()
    } else {
        category.to_string()
    };
    let summary = utf16_prefix(&chosen, 300);
    let occurred_at = event
        .get("ts")
        .and_then(Value::as_i64)
        .unwrap_or_else(now_ms);
    let dedup_key = if !session_id.is_empty() && category != "test" && category != "info" {
        json!(format!("{session_id}:{category}"))
    } else {
        Value::Null
    };
    let payload = json!({
        "target": target,
        "source": utf16_prefix(&format!("hook:{rule_id}"), 80),
        "sessionId": session_id,
        "taskName": task_name,
        "project": project,
        "category": category,
        "summary": summary,
        "occurredAt": occurred_at,
        "dedupKey": dedup_key,
    });
    match app
        .channels
        .request(plugin, payload, "deliver", Duration::from_secs(5))
        .await
    {
        Ok(reply) => {
            let delivery_id = reply.get("deliveryId").cloned().filter(|v| !v.is_null());
            ActionOutcome {
                ok: true,
                error: None,
                target: None,
                delivery_id,
            }
        }
        Err((_, message)) => ActionOutcome {
            ok: false,
            error: Some(message.to_string()),
            target: None,
            delivery_id: None,
        },
    }
}

// ── Post-Turn & Manual Session Trigger Firing ───────────────────────────────

pub(crate) fn dispatch_post_turn(app: &Arc<App>, session_id: String, lineage_kind: Option<String>) {
    if lineage_kind.as_deref() == Some("trigger") || session_id.is_empty() {
        return;
    }
    let app = app.clone();
    tokio::spawn(async move {
        let Ok(records) = app.session_records() else {
            return;
        };
        let sid = session_id.clone();
        let triggers = match tokio::task::spawn_blocking(move || {
            records.read(|tables| {
                tables
                    .sessions
                    .get(&JsString::from(sid.as_str()))
                    .and_then(|row| row.get("triggers"))
                    .map(js::to_serde)
                    .and_then(|v| v.as_array().cloned())
                    .unwrap_or_default()
            })
        })
        .await
        {
            Ok(Ok(list)) => list,
            _ => return,
        };
        let now = now_ms();
        for trigger in triggers {
            if trigger.get("type").and_then(Value::as_str) != Some("post-turn")
                || !truthy(trigger.get("enabled").unwrap_or(&Value::Null))
            {
                continue;
            }
            let tid = trigger.get("id").and_then(Value::as_str).unwrap_or("");
            let cooldown_ms = trigger
                .get("cooldownMs")
                .and_then(Value::as_i64)
                .unwrap_or(30_000);
            let key = format!("post-turn:{tid}:{session_id}");
            {
                let mut state = app.event_engine.state.lock().unwrap();
                if cooldown_ms > 0 {
                    if let Some(&last) = state.last_fired.get(&key) {
                        if now.saturating_sub(last) < cooldown_ms {
                            continue;
                        }
                    }
                }
                state.last_fired.insert(key, now);
            }
            fire_session_trigger(&app, &session_id, &trigger, "post-turn").await;
        }
    });
}

pub(crate) fn render_trigger_prompt(trigger: &Value, changed_files: Option<&[String]>) -> String {
    let base = trigger
        .get("prompt")
        .or_else(|| trigger.get("message"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_TRIGGER_PROMPT);
    let Some(files) = changed_files.filter(|list| !list.is_empty()) else {
        return base.to_string();
    };
    const MAX_LISTED_FILES: usize = 20;
    let listed = if files.len() > MAX_LISTED_FILES {
        format!(
            "{} (+{} more)",
            files[..MAX_LISTED_FILES].join(", "),
            files.len() - MAX_LISTED_FILES
        )
    } else {
        files.join(", ")
    };
    let first = files.first().map(String::as_str).unwrap_or("");
    if base.contains("{{files}}") || base.contains("{{file}}") {
        base.replace("{{files}}", &listed)
            .replace("{{file}}", first)
    } else {
        format!("{base}\n\n[文件变更] {listed}")
    }
}

/// Re-verify that a session trigger still exists and is enabled, enforce
/// `cooldownMs` against both in-memory state and persisted `lastFiredAt`,
/// and fire it through the shared session-trigger execution path.
pub(crate) async fn fire_background_session_trigger(
    app: &Arc<App>,
    session_id: &str,
    trigger_id: &str,
    reason: &str,
    changed_files: Option<&[String]>,
) -> bool {
    let Ok(records) = app.session_records() else {
        return false;
    };
    let sid = session_id.to_string();
    let tid = trigger_id.to_string();
    let live_trigger = match tokio::task::spawn_blocking(move || {
        records.read(|tables| {
            tables
                .sessions
                .get(&JsString::from(sid.as_str()))
                .and_then(|row| row.get("triggers"))
                .map(js::to_serde)
                .and_then(|v| v.as_array().cloned())
                .and_then(|list| {
                    list.into_iter()
                        .find(|item| item.get("id").and_then(Value::as_str) == Some(tid.as_str()))
                })
        })
    })
    .await
    {
        Ok(Ok(Some(trigger))) => trigger,
        _ => return false,
    };

    if !truthy(live_trigger.get("enabled").unwrap_or(&Value::Null)) {
        return false;
    }

    let now = now_ms();
    let cooldown_ms = live_trigger
        .get("cooldownMs")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let persisted_last = live_trigger
        .get("lastFiredAt")
        .or_else(|| live_trigger.get("lastTriggeredAt"))
        .and_then(Value::as_i64);
    let trigger_type = live_trigger
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("trigger");
    let cooldown_key = format!("{trigger_type}:{trigger_id}:{session_id}");
    {
        let mut state = app.event_engine.state.lock().unwrap();
        if cooldown_ms > 0 {
            let last_ts = match (state.last_fired.get(&cooldown_key).copied(), persisted_last) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            };
            if let Some(last) = last_ts {
                if now.saturating_sub(last) < cooldown_ms {
                    return false;
                }
            }
        }
        state.last_fired.insert(cooldown_key, now);
    }

    fire_session_trigger_with_files(app, session_id, &live_trigger, reason, changed_files).await;
    true
}

async fn fire_session_trigger(app: &Arc<App>, session_id: &str, trigger: &Value, reason: &str) {
    fire_session_trigger_with_files(app, session_id, trigger, reason, None).await;
}

async fn fire_session_trigger_with_files(
    app: &Arc<App>,
    session_id: &str,
    trigger: &Value,
    reason: &str,
    changed_files: Option<&[String]>,
) {
    let tid = trigger
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("trigger");
    let at = now_ms();
    stamp_session_trigger_last_fired(app, session_id, tid, at).await;

    let prompt = render_trigger_prompt(trigger, changed_files);
    let client_msg_id = format!("trigger:{tid}:{reason}:{at}");

    let started = Instant::now();
    let result = inject_prompt_into_session(app, session_id, &prompt, client_msg_id).await;
    let duration_ms = started.elapsed().as_millis() as u64;
    let (ok, error) = match result {
        Ok(()) => (true, None),
        Err(error) => (false, Some(error)),
    };
    app.event_engine.record_run(build_run_entry(
        tid,
        None,
        "inject-prompt",
        reason,
        ok,
        duration_ms,
        error,
        None,
        None,
    ));

    if let Ok(records) = app.session_records() {
        let sid = session_id.to_string();
        let root = app.data_root.clone();
        let stream = app.workspace_stream.clone();
        let label = format!(
            "{} · {}",
            multicc_core::event_routes::trigger_label(trigger),
            reason
        );
        let reason_owned = reason.to_string();
        let _ = tokio::task::spawn_blocking(move || {
            if let Ok(Some(dir)) = records.read(|tables| {
                tables
                    .sessions
                    .get(&JsString::from(sid.as_str()))
                    .and_then(|row| row.get("dirId"))
                    .map(js::to_serde)
                    .and_then(|v| v.as_str().map(str::to_string))
            }) {
                if !dir.trim().is_empty() {
                    let _ = super::workspace_stream::append(
                        &stream,
                        &root,
                        &dir,
                        json!({
                            "type": "trigger_fired",
                            "sessionId": sid,
                            "label": label,
                            "reason": reason_owned,
                            "ts": now_ms(),
                        }),
                    );
                }
            }
        })
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_ip_blocks_loopback_rfc1918_cgnat_link_local_and_ipv6_private() {
        for addr in [
            "0.0.0.0",
            "10.0.0.1",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "100.64.0.1",
            "100.127.255.254",
            "::1",
            "::",
            "::ffff:127.0.0.1",
            "fc00::1",
            "fd12::1",
            "fe80::1",
        ] {
            let ip: IpAddr = addr.parse().unwrap();
            assert!(is_private_ip(ip), "{addr} must be private");
        }
        for addr in [
            "8.8.8.8",
            "1.1.1.1",
            "172.15.0.1",
            "172.32.0.1",
            "2606:4700:4700::1111",
        ] {
            let ip: IpAddr = addr.parse().unwrap();
            assert!(!is_private_ip(ip), "{addr} must be public");
        }
    }

    #[test]
    fn webhook_signature_matches_sha256_hmac_contract() {
        let sig = sign_webhook("my-secret", "{\"a\":1}", "1700000000");
        assert!(sig.starts_with("sha256="), "{sig}");
        assert_eq!(sig.len(), 7 + 64);
        assert_eq!(sig, sign_webhook("my-secret", "{\"a\":1}", "1700000000"));
        assert_ne!(sig, sign_webhook("other", "{\"a\":1}", "1700000000"));
    }

    #[test]
    fn cron_validator_accepts_five_and_six_field_expressions() {
        assert!(validate_cron_expression("0 9 * * *"));
        assert!(validate_cron_expression("*/5 * * * *"));
        assert!(validate_cron_expression("30 0 9 * * *"));
        assert!(validate_cron_expression("0 9 * * 0"));
        assert!(validate_cron_expression("0 9 * * 7"));
        assert!(!validate_cron_expression("nope"));
        assert!(!validate_cron_expression("99 9 * * *"));
        assert!(!validate_cron_expression("* * *"));
    }
}
