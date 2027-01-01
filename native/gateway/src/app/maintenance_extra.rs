//! Extra periodic daemon maintenance and watchdog loops for `--no-node`
//! standalone mode:
//!
//! 1. `run_hibernation_loop`: every 15 minutes (boot +30s), sweeps idle
//!    task-bound worktrees via `air_routes::native::workspace::sweep`.
//! 2. `run_runtime_homes_janitor_loop`: every 1 hour (boot +45s), prunes
//!    expired orphan directories/files under isolated runtime home roots
//!    (`codex-attempt-homes`, `codex-session-homes`, `codex-homes`,
//!    `zcode-homes`, `claude-settings-overrides`, `.claude-settings-overrides`)
//!    while preserving every active session ID in `app.session_records()`.
//! 3. `run_process_watchdog_loop`: every 60 seconds (boot +30s), detects
//!    zombie sessions still marked `processing` / `running` / `P` with no live
//!    execution in `app.native_chat` past the silent grace window (default 5m)
//!    and resets them cleanly, plus checks `provider_limit_history` and active
//!    error log health.
//! 4. `run_claude_usage_loop`: every 10 minutes (boot +30s), polls logged-in
//!    Claude official accounts (global CLI login + isolated accounts) and
//!    records 5h/7d utilization snapshots into `provider-limit-cache.db` and
//!    `app.provider_limit_history`.
//! 5. `relay_probe::run_relay_probe_loop`: every 30 seconds (boot +20s),
//!    dials every configured borrowed-CLI relay host and appends the outcome
//!    to the relay log, so tunnel reachability is a continuous series rather
//!    than something only a failed turn reveals.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use multicc_core::account_subscription as sub_paths;
use multicc_core::js::{self, JsValue};
use multicc_core::network_policy::env_enabled;
use multicc_core::official_accounts::{self, Vendor};
use multicc_core::provider_credentials;
use multicc_core::session_records::is_record_marked_processing;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::task::JoinHandle;
use tokio::time::{Instant, MissedTickBehavior};

use super::{account_routes, air_routes, now_ms, provider_limit_history, App};
use crate::ws_chat_native::{frames, lifecycle};

const HIBERNATION_BOOT_DELAY_MS: u64 = 30_000;
const HIBERNATION_INTERVAL_MS: u64 = 15 * 60 * 1000;
const HIBERNATION_MIN_INTERVAL_MS: u64 = 60_000;

const JANITOR_BOOT_DELAY: Duration = Duration::from_secs(45);
const JANITOR_INTERVAL: Duration = Duration::from_secs(3600);
const DEFAULT_RUNTIME_HOME_TTL_DAYS: f64 = 7.0;
const DEFAULT_ATTEMPT_HOME_TTL_HOURS: f64 = 24.0;
const DEFAULT_CODEX_TEMP_TTL_HOURS: f64 = 1.0;
const CODEX_SESSION_TEMP_SUBDIRS: &[&str] = &[".tmp", "tmp"];

const WATCHDOG_BOOT_DELAY: Duration = Duration::from_secs(30);
const WATCHDOG_DEFAULT_INTERVAL_SECS: u64 = 60;
const WATCHDOG_DEFAULT_GRACE_MS: i64 = 5 * 60 * 1000;
const WATCHDOG_HEALTH_WARN_COOLDOWN_MS: i64 = 15 * 60 * 1000;
const WATCHDOG_LOG_TAIL_BYTES: u64 = 64 * 1024;
const WATCHDOG_LOG_BURST_THRESHOLD: usize = 20;
const WATCHDOG_LOG_MAX_BYTES: u64 = 256 * 1024 * 1024;
const WATCHDOG_LIMIT_DB_MAX_BYTES: u64 = 128 * 1024 * 1024;
const WATCHDOG_LOG_FILES: &[&str] = &["multicc-error.log", "standalone.log", "multicc.log"];

const CLAUDE_USAGE_BOOT_DELAY: Duration = Duration::from_secs(30);
const CLAUDE_USAGE_DEFAULT_INTERVAL_SECS: u64 = 600;
const MINUTE_MS: i64 = 60_000;

/// Start all 5 extra periodic maintenance/watchdog loops for a `--no-node`
/// standalone daemon.
pub fn start_extra_workers(app: Arc<App>) -> Vec<JoinHandle<()>> {
    vec![
        tokio::spawn(run_hibernation_loop(Arc::clone(&app))),
        tokio::spawn(run_runtime_homes_janitor_loop(Arc::clone(&app))),
        tokio::spawn(run_process_watchdog_loop(Arc::clone(&app))),
        tokio::spawn(run_claude_usage_loop(Arc::clone(&app))),
        tokio::spawn(super::relay_probe::run_relay_probe_loop(app)),
    ]
}

fn env_flag_enabled(name: &str) -> bool {
    std::env::var(name)
        .ok()
        .is_some_and(|value| env_enabled(&value))
}

fn env_u64(name: &str) -> Option<u64> {
    std::env::var(name)
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
}

fn env_f64(name: &str) -> Option<f64> {
    std::env::var(name)
        .ok()
        .and_then(|raw| raw.trim().parse::<f64>().ok())
        .filter(|value| value.is_finite())
}

// ── 1. Automatic Idle Worktree Hibernation Loop ──────────────────────────────

/// Periodically hibernates idle, task-bound session worktrees (default every 15
/// minutes) using the safe snapshot + detach flow in `air_routes::native::workspace`.
pub async fn run_hibernation_loop(app: Arc<App>) {
    if env_flag_enabled("MULTICC_HIBERNATION_DISABLED") {
        return;
    }
    if env_u64("MULTICC_SESSION_HIBERNATE_IDLE_MS") == Some(0) {
        return;
    }
    let interval_ms = match env_u64("MULTICC_SESSION_HIBERNATE_INTERVAL_MS") {
        Some(0) => return,
        Some(value) => value.max(HIBERNATION_MIN_INTERVAL_MS),
        None => HIBERNATION_INTERVAL_MS,
    };
    let startup_delay_ms =
        env_u64("MULTICC_SESSION_HIBERNATE_STARTUP_DELAY_MS").unwrap_or(HIBERNATION_BOOT_DELAY_MS);

    let mut timer = tokio::time::interval_at(
        Instant::now() + Duration::from_millis(startup_delay_ms),
        Duration::from_millis(interval_ms),
    );
    timer.set_missed_tick_behavior(MissedTickBehavior::Skip);

    loop {
        timer.tick().await;
        match air_routes::native::workspace::sweep(&app, false).await {
            Ok(outcome) => {
                let sweep = &outcome["sweep"];
                let hibernated = sweep["hibernated"].as_u64().unwrap_or(0);
                let skipped = sweep["skipped"].as_u64().unwrap_or(0);
                let failed = sweep["failed"].as_u64().unwrap_or(0);
                if hibernated > 0 {
                    eprintln!(
                        "[multicc/hibernation] swept idle worktrees: hibernated={hibernated}, skipped={skipped}, failed={failed}"
                    );
                    if let Err(error) = air_routes::native::refresh_after_write(&app).await {
                        eprintln!(
                            "[multicc/hibernation] refresh after hibernation sweep failed: {error}"
                        );
                    }
                } else if failed > 0 {
                    eprintln!(
                        "[multicc/hibernation] sweep finished with {failed} failure(s) (skipped={skipped})"
                    );
                }
            }
            Err(error) => {
                eprintln!("[multicc/hibernation] sweep failed: {error}");
            }
        }
    }
}

// ── 2. Isolated Runtime Homes Janitor Loop ───────────────────────────────────

/// Periodically prunes expired orphan directories and override files from
/// isolated CLI runtime home directories while preserving active session IDs.
pub async fn run_runtime_homes_janitor_loop(app: Arc<App>) {
    if env_flag_enabled("MULTICC_RUNTIME_HOMES_JANITOR_DISABLED") {
        return;
    }
    let ttl_days =
        env_f64("MULTICC_RUNTIME_HOME_TTL_DAYS").unwrap_or(DEFAULT_RUNTIME_HOME_TTL_DAYS);
    if ttl_days <= 0.0 {
        return;
    }
    let attempt_ttl_hours =
        env_f64("MULTICC_ATTEMPT_HOME_TTL_HOURS").unwrap_or(DEFAULT_ATTEMPT_HOME_TTL_HOURS);
    let codex_temp_ttl_hours =
        env_f64("MULTICC_CODEX_TEMP_TTL_HOURS").unwrap_or(DEFAULT_CODEX_TEMP_TTL_HOURS);
    let ttl_ms = ttl_days * 24.0 * 3600.0 * 1000.0;
    let attempt_ttl_ms = attempt_ttl_hours.max(1.0) * 3600.0 * 1000.0;
    let codex_temp_ttl_ms =
        (codex_temp_ttl_hours > 0.0).then_some(codex_temp_ttl_hours * 3600.0 * 1000.0);

    let mut timer = tokio::time::interval_at(Instant::now() + JANITOR_BOOT_DELAY, JANITOR_INTERVAL);
    timer.set_missed_tick_behavior(MissedTickBehavior::Skip);

    loop {
        timer.tick().await;
        let Ok(records) = app.session_records() else {
            continue;
        };
        let active_from_store = match tokio::task::spawn_blocking(move || {
            records.read(|tables| {
                tables
                    .sessions
                    .values()
                    .filter_map(|row| match row.get("id") {
                        Some(js::JsValue::String(id)) => Some(id.to_string_lossy()),
                        _ => None,
                    })
                    .collect::<HashSet<String>>()
            })
        })
        .await
        {
            Ok(Ok(ids)) => ids,
            Ok(Err(error)) => {
                eprintln!(
                    "[multicc/janitor] skipped runtime-homes sweep (session records unreadable): {error}"
                );
                continue;
            }
            Err(error) => {
                eprintln!("[multicc/janitor] session-id snapshot task failed: {error}");
                continue;
            }
        };

        let live_ids = app.native_chat.active_session_ids().await;
        let mut active_ids = active_from_store;
        active_ids.extend(live_ids.iter().cloned());

        let data_root = app.data_root.clone();
        let home_dir = app.home_dir.clone();
        let now = now_ms() as f64;
        match tokio::task::spawn_blocking(move || {
            run_runtime_homes_janitor_once(
                &data_root,
                &home_dir,
                &active_ids,
                &live_ids,
                now,
                ttl_ms,
                attempt_ttl_ms,
                codex_temp_ttl_ms,
            )
        })
        .await
        {
            Ok(removed) if removed > 0 => {
                eprintln!(
                    "[multicc/janitor] pruned {removed} expired isolated runtime-home item(s)"
                );
            }
            Ok(_) => {}
            Err(error) => {
                eprintln!("[multicc/janitor] runtime-homes sweep task failed: {error}");
            }
        }
    }
}

fn codex_session_home_dir_name(session_id: &str) -> String {
    let prefix = session_id
        .to_ascii_lowercase()
        .trim_matches('-')
        .chars()
        .take(48)
        .collect::<String>();
    let prefix = if prefix.is_empty() {
        "session"
    } else {
        prefix.as_str()
    };
    let hash = format!("{:x}", Sha256::digest(session_id.as_bytes()));
    format!("{prefix}-{}", &hash[..20])
}

fn encode_claude_override_stem(session_id: &str) -> String {
    let raw = if session_id.is_empty() {
        "session"
    } else {
        session_id
    };
    let mut encoded = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn modified_ms(metadata: &fs::Metadata) -> io::Result<f64> {
    let modified = metadata.modified()?;
    Ok(match modified.duration_since(UNIX_EPOCH) {
        Ok(delta) => delta.as_secs_f64() * 1000.0,
        Err(error) => -error.duration().as_secs_f64() * 1000.0,
    })
}

fn is_entry_stale(path: &Path, cutoff_ms: f64) -> io::Result<bool> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() {
        return Ok(false);
    }
    if modified_ms(&metadata)? >= cutoff_ms {
        return Ok(false);
    }
    if metadata.is_dir() {
        if let Ok(entries) = fs::read_dir(path) {
            for entry in entries.flatten() {
                let child_modified =
                    fs::symlink_metadata(entry.path()).and_then(|meta| modified_ms(&meta));
                if child_modified.is_ok_and(|time| time >= cutoff_ms) {
                    return Ok(false);
                }
            }
        }
    }
    Ok(true)
}

fn sweep_isolated_collection(
    dir: &Path,
    cutoff_ms: f64,
    protected_names: &HashSet<String>,
    strip_json_ext: bool,
) -> u32 {
    if !fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir()) {
        return 0;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0u32;
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if protected_names.contains(&name) {
            continue;
        }
        if strip_json_ext {
            if let Some(stem) = name.strip_suffix(".json") {
                if protected_names.contains(stem) {
                    continue;
                }
            }
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if !is_entry_stale(&path, cutoff_ms).unwrap_or(false) {
            continue;
        }
        let outcome = if meta.is_dir() {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
        match outcome {
            Ok(()) => removed += 1,
            Err(error) if error.kind() == io::ErrorKind::NotFound => removed += 1,
            Err(_) => {}
        }
    }
    removed
}

fn sweep_codex_session_home_temps(
    dir: &Path,
    cutoff_ms: f64,
    live_protected: &HashSet<String>,
) -> u32 {
    if !fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir()) {
        return 0;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0u32;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if live_protected.contains(&name) {
            continue;
        }
        let home_path = entry.path();
        let Ok(home_meta) = fs::symlink_metadata(&home_path) else {
            continue;
        };
        if home_meta.file_type().is_symlink() || !home_meta.is_dir() {
            continue;
        }
        for sub in CODEX_SESSION_TEMP_SUBDIRS {
            let target = home_path.join(sub);
            let Ok(meta) = fs::symlink_metadata(&target) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.is_dir() {
                continue;
            }
            if !is_entry_stale(&target, cutoff_ms).unwrap_or(false) {
                continue;
            }
            match fs::remove_dir_all(&target) {
                Ok(()) => removed += 1,
                Err(error) if error.kind() == io::ErrorKind::NotFound => removed += 1,
                Err(_) => {}
            }
        }
    }
    removed
}

#[allow(clippy::too_many_arguments)]
fn run_runtime_homes_janitor_once(
    data_root: &Path,
    home_dir: &Path,
    active_session_ids: &HashSet<String>,
    live_session_ids: &HashSet<String>,
    now_ms: f64,
    ttl_ms: f64,
    attempt_ttl_ms: f64,
    codex_temp_ttl_ms: Option<f64>,
) -> u32 {
    let multicc_home = home_dir.join(".multicc");
    let regular_cutoff = now_ms - ttl_ms;
    let attempt_cutoff = now_ms - attempt_ttl_ms;

    let mut codex_protected = active_session_ids.clone();
    let mut claude_override_protected = active_session_ids.clone();
    for id in active_session_ids {
        codex_protected.insert(codex_session_home_dir_name(id));
        claude_override_protected.insert(encode_claude_override_stem(id));
    }

    let mut removed = 0u32;
    removed += sweep_isolated_collection(
        &multicc_home.join("codex-attempt-homes"),
        attempt_cutoff,
        active_session_ids,
        false,
    );
    removed += sweep_isolated_collection(
        &multicc_home.join("codex-session-homes"),
        regular_cutoff,
        &codex_protected,
        false,
    );
    // Sweep `.tmp` / `tmp` inside retained idle session homes AFTER orphan
    // removal so removing a subdir never bumps an expired orphan home's mtime.
    if let Some(temp_ttl_ms) = codex_temp_ttl_ms {
        let mut live_codex_protected = live_session_ids.clone();
        for id in live_session_ids {
            live_codex_protected.insert(codex_session_home_dir_name(id));
        }
        removed += sweep_codex_session_home_temps(
            &multicc_home.join("codex-session-homes"),
            now_ms - temp_ttl_ms,
            &live_codex_protected,
        );
    }
    removed += sweep_isolated_collection(
        &multicc_home.join("codex-homes"),
        regular_cutoff,
        active_session_ids,
        false,
    );
    removed += sweep_isolated_collection(
        &multicc_home.join("zcode-homes"),
        regular_cutoff,
        active_session_ids,
        false,
    );
    removed += sweep_isolated_collection(
        &multicc_home.join("claude-settings-overrides"),
        regular_cutoff,
        &claude_override_protected,
        true,
    );

    let data_overrides = data_root.join(".claude-settings-overrides");
    let home_overrides = multicc_home.join(".claude-settings-overrides");
    removed += sweep_isolated_collection(
        &data_overrides,
        regular_cutoff,
        &claude_override_protected,
        true,
    );
    if home_overrides != data_overrides {
        removed += sweep_isolated_collection(
            &home_overrides,
            regular_cutoff,
            &claude_override_protected,
            true,
        );
    }

    removed
}

// ── 3. Global Process / Stalled-Turn / Log Health Watchdog Loop ──────────────

/// Periodically inspects persisted sessions for zombie `processing` states with
/// no live runner in `app.native_chat`, resets them after the grace window, and
/// checks `provider_limit_history` + recent error log health.
pub async fn run_process_watchdog_loop(app: Arc<App>) {
    if env_flag_enabled("MULTICC_PROCESS_WATCHDOG_DISABLED") {
        return;
    }
    let interval_secs = env_u64("MULTICC_PROCESS_WATCHDOG_INTERVAL_SECS")
        .unwrap_or(WATCHDOG_DEFAULT_INTERVAL_SECS)
        .max(10);
    let grace_ms = env_u64("MULTICC_PROCESS_WATCHDOG_GRACE_MS")
        .map(|ms| ms as i64)
        .unwrap_or(WATCHDOG_DEFAULT_GRACE_MS);

    let mut timer = tokio::time::interval_at(
        Instant::now() + WATCHDOG_BOOT_DELAY,
        Duration::from_secs(interval_secs),
    );
    timer.set_missed_tick_behavior(MissedTickBehavior::Skip);

    let mut suspects: HashMap<String, i64> = HashMap::new();
    let mut log_offsets: HashMap<PathBuf, u64> = HashMap::new();
    let mut last_health_warn_ms: i64 = 0;
    let mut tick_count: u64 = 0;

    loop {
        timer.tick().await;
        tick_count = tick_count.wrapping_add(1);
        let now = now_ms();
        let stalled_recovery = env_flag_enabled("MULTICC_STALLED_TURN_RECOVERY");

        sweep_zombie_processing_sessions(&app, &mut suspects, now, grace_ms, stalled_recovery)
            .await;

        if tick_count % 5 == 1 {
            check_limit_history_health(&app, now, &mut last_health_warn_ms).await;
        }
        check_error_logs_health(&app, now, &mut log_offsets, &mut last_health_warn_ms).await;
    }
}

fn processing_candidate(record: &JsValue) -> Option<(String, Option<i64>)> {
    if record.get("taskExecutionSlot") == Some(&JsValue::Bool(true))
        || matches!(record.get("type"), Some(JsValue::String(kind)) if kind == "aux" || kind == "gateway" || kind == "system")
        || !is_record_marked_processing(record)
    {
        return None;
    }
    let JsValue::String(id) = record.get("id")? else {
        return None;
    };
    (!id.is_empty()).then(|| (id.to_string_lossy(), record_processing_timestamp_ms(record)))
}

fn parse_timestamp_ms(value: &Value) -> Option<i64> {
    if let Some(n) = value.as_i64() {
        return (n > 0).then_some(n);
    }
    if let Some(n) = value.as_f64() {
        return (n.is_finite() && n > 0.0).then_some(n as i64);
    }
    if let Some(text) = value.as_str() {
        if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(text.trim()) {
            return Some(dt.timestamp_millis());
        }
        if let Ok(n) = text.trim().parse::<f64>() {
            if n.is_finite() && n > 0.0 {
                return Some(n as i64);
            }
        }
    }
    None
}

fn record_processing_timestamp_ms(record: &JsValue) -> Option<i64> {
    let task = record.get("taskState");
    let candidates = [
        task.and_then(|t| t.get("classifyUpdatedAt")),
        task.and_then(|t| t.get("startedAt")),
        record.get("runStateAt"),
        record.get("lastActivity"),
        record.get("updatedAt"),
    ];
    candidates
        .into_iter()
        .flatten()
        .map(js::to_serde)
        .filter_map(|value| parse_timestamp_ms(&value))
        .max()
}

fn reset_processing_fields(record: &mut Value, now: i64) -> bool {
    let mut changed = false;
    if record.get("processing").and_then(Value::as_bool) == Some(true) {
        record["processing"] = json!(false);
        changed = true;
    }
    let mut became_error = false;
    if let Some(task) = record.get_mut("taskState").and_then(Value::as_object_mut) {
        let cancelled = task
            .get("cancelledAt")
            .is_some_and(|v| !v.is_null() && v != &Value::Bool(false));
        if !cancelled && task.get("classifyState").and_then(Value::as_str) == Some("P") {
            task.insert("classifyState".to_owned(), json!("E"));
            task.insert("phase".to_owned(), json!("idle"));
            task.insert("endedAt".to_owned(), json!(now));
            task.insert("classifyUpdatedAt".to_owned(), json!(now));
            became_error = true;
            changed = true;
        }
        let next_run_state = if became_error { "error" } else { "idle" };
        if task.get("runState").and_then(Value::as_str) == Some("running")
            || (became_error && task.get("runState").and_then(Value::as_str) != Some("error"))
        {
            task.insert("runState".to_owned(), json!(next_run_state));
            changed = true;
        }
    }
    let top_run_state = if became_error { "error" } else { "idle" };
    if record.get("runState").and_then(Value::as_str) == Some("running")
        || (became_error
            && record
                .get("runState")
                .and_then(Value::as_str)
                .is_some_and(|s| s != "error"))
    {
        record["runState"] = json!(top_run_state);
        record["runStateAt"] = json!(now);
        changed = true;
    }
    changed
}

async fn sweep_zombie_processing_sessions(
    app: &Arc<App>,
    suspects: &mut HashMap<String, i64>,
    now: i64,
    grace_ms: i64,
    stalled_recovery: bool,
) {
    let Ok(records) = app.session_records() else {
        return;
    };
    let sessions = match tokio::task::spawn_blocking(move || {
        records.read(|tables| {
            tables
                .sessions
                .processing_candidates()
                .filter_map(processing_candidate)
                .collect::<Vec<_>>()
        })
    })
    .await
    {
        Ok(Ok(rows)) => rows,
        _ => return,
    };

    let live_active = app.native_chat.active_session_ids().await;
    let mut seen_suspects = HashSet::new();
    let mut any_reset = false;

    for (id, timestamp) in sessions {
        let id = id.as_str();
        if live_active.contains(id) || app.native_chat.runtime(id).await.busy() {
            continue;
        }

        seen_suspects.insert(id.to_owned());
        let first_seen = match suspects.get(id).copied() {
            Some(ts) => ts,
            None => {
                // First observation: require a second tick to confirm no runner
                // is transiently starting up.
                suspects.insert(id.to_owned(), now);
                continue;
            }
        };

        let elapsed = match timestamp {
            Some(ts) => now.saturating_sub(ts),
            None => now.saturating_sub(first_seen),
        };
        if elapsed < grace_ms {
            continue;
        }

        let reset_at = now;
        let result = lifecycle::change_record(app, id, move |current, busy| {
            if busy {
                return Err("session is still active".to_owned());
            }
            if !is_record_marked_processing(&js::from_serde(current)) {
                return Err("already_idle".to_owned());
            }
            if !reset_processing_fields(current, reset_at) {
                return Err("already_idle".to_owned());
            }
            Ok(())
        })
        .await;

        match result {
            Ok(updated) => {
                suspects.remove(id);
                seen_suspects.remove(id);
                any_reset = true;

                let updated_js = js::from_serde(&updated);
                let task_id = updated["taskState"]["taskId"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        updated["taskBoundTaskId"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                    })
                    .map(str::to_owned);
                let next_run_state = updated["taskState"]["runState"]
                    .as_str()
                    .or_else(|| updated["runState"].as_str())
                    .unwrap_or("idle")
                    .to_owned();
                if let Some(task_id) = task_id {
                    let root = app.data_root.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        let _ = crate::ws_chat_native::first_tasks::sync_task_board_run_state(
                            &root,
                            &task_id,
                            &next_run_state,
                            reset_at as f64,
                        );
                    })
                    .await;
                }
                app.native_chat.publish(
                    id,
                    frames::task_state_payload_from_record(&updated_js),
                    false,
                );
                lifecycle::publish(
                    app,
                    id,
                    json!({
                        "type": "session_updated",
                        "sessionId": id,
                        "processing": false,
                    }),
                );

                if stalled_recovery {
                    let goal = updated["taskState"]["goal"].as_str().unwrap_or_default();
                    let (notify, _) = frames::notify_frame(
                        "error",
                        goal,
                        Some("E"),
                        None,
                        "",
                        Some("检测到卡死会话，已自动恢复空闲状态"),
                    );
                    app.native_chat.publish(id, notify, false);
                    eprintln!(
                        "[multicc/watchdog] stalled_turn_recovered session={id} idle_ms={elapsed}"
                    );
                } else {
                    eprintln!(
                        "[multicc/watchdog] reset zombie processing session={id} idle_ms={elapsed}"
                    );
                }
            }
            Err(error) if error == "session is still active" || error == "already_idle" => {
                suspects.remove(id);
                seen_suspects.remove(id);
            }
            Err(error) => {
                eprintln!("[multicc/watchdog] failed to reset session {id}: {error}");
            }
        }
    }

    suspects.retain(|id, _| seen_suspects.contains(id));

    if any_reset {
        let _ = air_routes::native::refresh_after_write(app).await;
    }
}

async fn check_limit_history_health(app: &Arc<App>, now: i64, last_warn_ms: &mut i64) {
    let app_clone = Arc::clone(app);
    let check = tokio::task::spawn_blocking(move || {
        let db_path = app_clone.data_root.join(provider_limit_history::FILE_NAME);
        let db_size = fs::metadata(&db_path).map(|m| m.len()).unwrap_or(0);
        let available = match app_clone.provider_limit_history.lock() {
            Ok(mut guard) => {
                let probe = provider_limit_history::get(
                    &app_clone.data_root,
                    &app_clone.home_dir,
                    "/api/providers/limit-history?appType=claude&id=__watchdog_health__&points=2",
                    now,
                    &mut guard,
                );
                probe["available"] == true
            }
            Err(_) => false,
        };
        (available, db_size)
    })
    .await;

    if let Ok((available, db_size)) = check {
        let can_warn = now.saturating_sub(*last_warn_ms) >= WATCHDOG_HEALTH_WARN_COOLDOWN_MS;
        if !available && can_warn {
            *last_warn_ms = now;
            eprintln!("[multicc/watchdog] provider_limit_history database is unavailable");
        } else if db_size > WATCHDOG_LIMIT_DB_MAX_BYTES && can_warn {
            *last_warn_ms = now;
            eprintln!(
                "[multicc/watchdog] provider_limit_history database size is large ({} MiB)",
                db_size / (1024 * 1024)
            );
        }
    }
}

fn inspect_log_tail(path: &Path, prev_offset: u64) -> Option<(u64, u64, usize)> {
    let meta = fs::metadata(path).ok()?;
    let len = meta.len();
    let start = if prev_offset == 0 || len < prev_offset {
        len.saturating_sub(WATCHDOG_LOG_TAIL_BYTES)
    } else if len == prev_offset {
        return Some((len, len, 0));
    } else {
        prev_offset.max(len.saturating_sub(WATCHDOG_LOG_TAIL_BYTES))
    };

    let mut file = fs::File::open(path).ok()?;
    file.seek(SeekFrom::Start(start)).ok()?;
    let to_read = len.saturating_sub(start).min(WATCHDOG_LOG_TAIL_BYTES) as usize;
    let mut buf = vec![0u8; to_read];
    let n = file.read(&mut buf).ok()?;
    buf.truncate(n);

    let text = String::from_utf8_lossy(&buf);
    let errors = text.lines().filter(|line| is_error_log_line(line)).count();
    Some((len, len, errors))
}

fn is_error_log_line(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    lower.contains("panic")
        || lower.contains("fatal")
        || lower.contains("database is locked")
        || lower.contains("sqlite_corrupt")
        || lower.contains("state_corrupted")
        || lower.contains("error:")
        || lower.contains("[error]")
}

async fn check_error_logs_health(
    app: &Arc<App>,
    now: i64,
    offsets: &mut HashMap<PathBuf, u64>,
    last_warn_ms: &mut i64,
) {
    let logs_dir = app.data_root.join("logs");
    let prev_offsets = offsets.clone();
    let scanned = tokio::task::spawn_blocking(move || {
        let mut updates = Vec::new();
        for name in WATCHDOG_LOG_FILES {
            let path = logs_dir.join(name);
            let prev = prev_offsets.get(&path).copied().unwrap_or(0);
            if let Some((new_offset, file_size, error_lines)) = inspect_log_tail(&path, prev) {
                updates.push((path, (*name).to_owned(), new_offset, file_size, error_lines));
            }
        }
        updates
    })
    .await;

    let Ok(updates) = scanned else {
        return;
    };
    for (path, name, new_offset, file_size, error_lines) in updates {
        let had_baseline = offsets.contains_key(&path);
        offsets.insert(path, new_offset);
        if had_baseline && error_lines >= WATCHDOG_LOG_BURST_THRESHOLD {
            eprintln!(
                "[multicc/watchdog] high error rate detected in {name}: {error_lines} error line(s) in last interval"
            );
        }
        if file_size > WATCHDOG_LOG_MAX_BYTES
            && now.saturating_sub(*last_warn_ms) >= WATCHDOG_HEALTH_WARN_COOLDOWN_MS
        {
            *last_warn_ms = now;
            eprintln!(
                "[multicc/watchdog] log file {name} exceeded threshold ({} MiB)",
                file_size / (1024 * 1024)
            );
        }
    }
}

// ── 4. Periodic Claude Official Account Usage Polling Loop ───────────────────

/// Periodically polls logged-in Claude official accounts (global CLI login +
/// isolated accounts) and persists 5h/7d utilization snapshots to both
/// `provider-limit-cache.db` and `app.provider_limit_history`.
pub async fn run_claude_usage_loop(app: Arc<App>) {
    if env_flag_enabled("MULTICC_CLAUDE_USAGE_POLL_DISABLED") {
        return;
    }
    let interval_secs = env_u64("MULTICC_CLAUDE_USAGE_POLL_INTERVAL_SECS")
        .unwrap_or(CLAUDE_USAGE_DEFAULT_INTERVAL_SECS)
        .max(60);

    let mut timer = tokio::time::interval_at(
        Instant::now() + CLAUDE_USAGE_BOOT_DELAY,
        Duration::from_secs(interval_secs),
    );
    timer.set_missed_tick_behavior(MissedTickBehavior::Skip);

    let mut blocked: HashMap<String, i64> = HashMap::new();

    loop {
        timer.tick().await;
        let now = now_ms();
        blocked.retain(|_, until| *until > now);

        let accounts = discover_logged_in_claude_accounts(&app, now).await;
        if accounts.is_empty() {
            continue;
        }
        let endpoint = claude_usage_endpoint();

        for (account_id, initial_token) in accounts {
            if blocked.contains_key(&account_id) {
                continue;
            }
            let refresh_key = if account_id == "global" {
                ""
            } else {
                account_id.as_str()
            };

            let token = match initial_token {
                Some(token) => token,
                None => {
                    let outcome =
                        account_routes::refresh_account(&app, Vendor::Claude, refresh_key, true)
                            .await;
                    if outcome["outcome"] != "refreshed" {
                        continue;
                    }
                    match read_claude_token(&app, &account_id, now_ms()).await {
                        Some(refreshed) => refreshed,
                        None => continue,
                    }
                }
            };

            let mut result = account_routes::claude_get(&app, &endpoint, &token, true).await;
            if matches!(result, Err(Some(401 | 403))) {
                let refreshed =
                    account_routes::refresh_account(&app, Vendor::Claude, refresh_key, true).await;
                if refreshed["outcome"] == "refreshed" {
                    if let Some(updated_token) =
                        read_claude_token(&app, &account_id, now_ms()).await
                    {
                        result =
                            account_routes::claude_get(&app, &endpoint, &updated_token, true).await;
                    }
                }
            }

            match result {
                Ok(usage) => {
                    let fetched_at = now_ms();
                    let (cache_windows, history_summary) = parse_claude_usage_windows(&usage);
                    if cache_windows.is_empty() {
                        continue;
                    }
                    let provider_id = Vendor::Claude.provider_id(&account_id);
                    let app_clone = Arc::clone(&app);
                    let acct = account_id.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        let _ = account_routes::record_windows(
                            &app_clone.data_root,
                            Vendor::Claude,
                            &acct,
                            cache_windows,
                            fetched_at as f64,
                        );
                        if let Ok(mut guard) = app_clone.provider_limit_history.lock() {
                            provider_limit_history::record(
                                &app_clone.data_root,
                                "claude",
                                &provider_id,
                                &history_summary,
                                fetched_at,
                                &mut guard,
                            );
                        }
                    })
                    .await;
                }
                Err(Some(status @ (401 | 403 | 429))) => {
                    let backoff_minutes = if status == 429 { 10 } else { 60 };
                    blocked.insert(account_id, now_ms() + backoff_minutes * MINUTE_MS);
                }
                Err(_) => {}
            }
        }
    }
}

fn claude_usage_endpoint() -> String {
    std::env::var("MULTICC_CLAUDE_USAGE_URL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "https://api.anthropic.com/api/oauth/usage".to_owned())
}

async fn read_claude_token(app: &App, account_id: &str, now: i64) -> Option<String> {
    if account_id == "global" {
        let global = account_routes::read_global_claude(&app.home_dir).await;
        return sub_paths::global_claude_token(&global, now);
    }
    let home = app.home_dir.clone();
    let id = account_id.to_owned();
    tokio::task::spawn_blocking(move || read_isolated_claude_token(&home, &id, now as f64))
        .await
        .ok()
        .flatten()
}

fn read_isolated_claude_token(home: &Path, id: &str, now: f64) -> Option<String> {
    let file = sub_paths::claude_account_file(home, id);
    let data = official_accounts::credential(&file, "readJson", None, false, None).ok()?;
    let usable = provider_credentials::run(&json!({
        "operation": "usable",
        "stored": provider_credentials::stored(&data),
        "now": now,
        "margin": 0,
    }))
    .ok()?;
    usable["token"]
        .as_str()
        .filter(|token| !token.is_empty())
        .map(str::to_owned)
}

async fn discover_logged_in_claude_accounts(app: &App, now: i64) -> Vec<(String, Option<String>)> {
    let mut accounts = Vec::new();

    let global = account_routes::read_global_claude(&app.home_dir).await;
    if global["ok"] == true {
        let token = sub_paths::global_claude_token(&global, now);
        accounts.push(("global".to_owned(), token));
    }

    let home = app.home_dir.clone();
    let isolated = tokio::task::spawn_blocking(move || {
        let root = sub_paths::official_root(&home);
        let now_f64 = now as f64;
        Vendor::Claude
            .ids(&root)
            .into_iter()
            .filter_map(|id| {
                let desc = Vendor::Claude.describe(&root, &id, now_f64);
                if desc["loggedIn"] != true {
                    return None;
                }
                let token = read_isolated_claude_token(&home, &id, now_f64);
                Some((id, token))
            })
            .collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();

    accounts.extend(isolated);
    accounts
}

fn parse_claude_usage_windows(usage: &Value) -> (Vec<Value>, Value) {
    let mut cache_windows = Vec::new();
    let mut history_windows = Vec::new();

    for (key, cache_window, history_window, label) in [
        ("five_hour", "5h", "5h", "Current session"),
        ("seven_day", "7d", "1wk", "All models"),
    ] {
        let Some(section) = usage.get(key).filter(|v| v.is_object()) else {
            continue;
        };
        let Some(used) = section
            .get("utilization")
            .filter(|v| !v.is_null())
            .map(js::serde::js_to_number)
            .filter(|n| n.is_finite())
        else {
            continue;
        };
        let used = used.clamp(0.0, 100.0);
        let reset_ms = section
            .get("resets_at")
            .and_then(Value::as_str)
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.timestamp_millis());

        cache_windows.push(json!({
            "window": cache_window,
            "label": label,
            "usedPercent": used,
            "resetMs": reset_ms,
        }));
        history_windows.push(json!({
            "window": history_window,
            "label": label,
            "usedPercent": used,
            "resetMs": reset_ms,
        }));
    }

    let summary = json!({
        "kind": "window",
        "provider": "claude",
        "source": "oauth_poll",
        "windows": history_windows,
    });
    (cache_windows, summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "multicc-maint-extra-{tag}-{}-{nanos}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    #[test]
    fn janitor_preserves_active_sessions_and_prunes_stale_orphans() {
        let root = temp_dir("janitor");
        let data = root.join("data");
        let home = root.join("home");
        let multicc = home.join(".multicc");

        let active_id = "sess-active-1";
        let orphan_id = "sess-orphan-9";

        let active_codex = multicc
            .join("codex-session-homes")
            .join(codex_session_home_dir_name(active_id));
        let orphan_codex = multicc
            .join("codex-session-homes")
            .join(codex_session_home_dir_name(orphan_id));
        let orphan_attempt = multicc.join("codex-attempt-homes").join("attempt-old");
        let overrides_dir = data.join(".claude-settings-overrides");
        fs::create_dir_all(&active_codex).unwrap();
        fs::create_dir_all(&orphan_codex).unwrap();
        fs::create_dir_all(&orphan_attempt).unwrap();
        fs::create_dir_all(&overrides_dir).unwrap();

        let active_override =
            overrides_dir.join(format!("{}.json", encode_claude_override_stem(active_id)));
        let orphan_override =
            overrides_dir.join(format!("{}.json", encode_claude_override_stem(orphan_id)));
        fs::write(&active_override, "{}").unwrap();
        fs::write(&orphan_override, "{}").unwrap();

        let mut active = HashSet::new();
        active.insert(active_id.to_owned());
        let live = active.clone();

        let future_ms = now_ms() as f64 + 10.0 * 24.0 * 3600.0 * 1000.0;
        let removed = run_runtime_homes_janitor_once(
            &data,
            &home,
            &active,
            &live,
            future_ms,
            7.0 * 24.0 * 3600.0 * 1000.0,
            24.0 * 3600.0 * 1000.0,
            Some(3600.0 * 1000.0),
        );
        assert_eq!(removed, 3);
        assert!(active_codex.is_dir(), "active codex home must be kept");
        assert!(active_override.is_file(), "active override must be kept");
        assert!(!orphan_codex.exists(), "orphan codex home must be removed");
        assert!(
            !orphan_attempt.exists(),
            "orphan attempt home must be removed"
        );
        assert!(!orphan_override.exists(), "orphan override must be removed");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn janitor_prunes_stale_temp_dirs_in_idle_codex_session_homes_only() {
        let root = temp_dir("janitor-codex-temp");
        let data = root.join("data");
        let home = root.join("home");
        let codex_root = home.join(".multicc").join("codex-session-homes");

        let idle_id = "sess-idle-1";
        let live_id = "sess-live-2";
        let fresh_idle_id = "sess-idle-fresh-3";

        let idle_home = codex_root.join(codex_session_home_dir_name(idle_id));
        let live_home = codex_root.join(codex_session_home_dir_name(live_id));
        let fresh_home = codex_root.join(codex_session_home_dir_name(fresh_idle_id));

        for dir in [&idle_home, &live_home, &fresh_home] {
            fs::create_dir_all(dir.join(".tmp").join("plugins")).unwrap();
            fs::create_dir_all(dir.join("tmp").join("arg0")).unwrap();
            fs::create_dir_all(dir.join("sessions")).unwrap();
            fs::write(dir.join("config.toml"), "").unwrap();
        }

        let mut active = HashSet::new();
        active.insert(idle_id.to_owned());
        active.insert(live_id.to_owned());
        active.insert(fresh_idle_id.to_owned());
        let mut live = HashSet::new();
        live.insert(live_id.to_owned());

        // Stale temp sweep runs on idle_home and live_home when cutoff is in the future.
        let future_ms = now_ms() as f64 + 2.0 * 3600.0 * 1000.0;
        let removed_stale = run_runtime_homes_janitor_once(
            &data,
            &home,
            &active,
            &live,
            future_ms,
            7.0 * 24.0 * 3600.0 * 1000.0,
            24.0 * 3600.0 * 1000.0,
            Some(3600.0 * 1000.0),
        );
        assert_eq!(removed_stale, 4);
        assert!(!idle_home.join(".tmp").exists(), "idle stale .tmp removed");
        assert!(!idle_home.join("tmp").exists(), "idle stale tmp removed");
        assert!(idle_home.join("sessions").is_dir(), "sessions kept");
        assert!(idle_home.join("config.toml").is_file(), "config.toml kept");
        assert!(live_home.join(".tmp").is_dir(), "live .tmp protected");
        assert!(live_home.join("tmp").is_dir(), "live tmp protected");

        // Fresh temp dirs in retained idle session homes must be preserved.
        let fresh_tmp = fresh_home.join(".tmp");
        fs::create_dir_all(fresh_tmp.join("plugins")).unwrap();
        let removed_fresh = run_runtime_homes_janitor_once(
            &data,
            &home,
            &active,
            &live,
            now_ms() as f64,
            7.0 * 24.0 * 3600.0 * 1000.0,
            24.0 * 3600.0 * 1000.0,
            Some(3600.0 * 1000.0),
        );
        assert_eq!(removed_fresh, 0);
        assert!(fresh_tmp.is_dir(), "fresh idle .tmp must be kept");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn watchdog_detects_and_resets_zombie_processing_fields() {
        let mut record = json!({
            "id": "s1",
            "processing": true,
            "runState": "running",
            "taskState": {
                "classifyState": "P",
                "runState": "running",
                "phase": "implementing",
                "classifyUpdatedAt": 1_700_000_000_000i64,
                "cancelledAt": null
            }
        });
        assert_eq!(
            processing_candidate(&js::from_serde(&record)),
            Some(("s1".to_owned(), Some(1_700_000_000_000)))
        );
        for ignored in [
            json!({"id":"s","taskExecutionSlot":true,"processing":true}),
            json!({"id":"s","type":"aux","processing":true}),
            json!({"id":"s","taskState":{"classifyState":"P","cancelledAt":123}}),
        ] {
            assert!(processing_candidate(&js::from_serde(&ignored)).is_none());
        }
        assert!(reset_processing_fields(&mut record, 1_700_000_600_000));
        assert!(!is_record_marked_processing(&js::from_serde(&record)));
        assert_eq!(record["processing"], false);
        assert_eq!(record["runState"], "error");
        assert_eq!(record["taskState"]["runState"], "error");
        assert_eq!(record["taskState"]["classifyState"], "E");
        assert_eq!(record["taskState"]["phase"], "idle");

        // Cancelled sessions settle back to idle instead of error.
        let mut cancelled = json!({
            "id": "s2",
            "processing": true,
            "runState": "running",
            "taskState": {
                "classifyState": "P",
                "runState": "running",
                "phase": "implementing",
                "cancelledAt": 1_700_000_500_000i64
            }
        });
        assert!(reset_processing_fields(&mut cancelled, 1_700_000_600_000));
        assert_eq!(cancelled["runState"], "idle");
        assert_eq!(cancelled["taskState"]["runState"], "idle");
        assert_eq!(cancelled["taskState"]["classifyState"], "P");
    }

    #[test]
    fn parse_claude_usage_builds_cache_and_history_windows() {
        let usage = json!({
            "five_hour": {
                "utilization": 42.5,
                "resets_at": "2026-12-06T09:00:00Z"
            },
            "seven_day": {
                "utilization": 71.0,
                "resets_at": "2026-12-10T00:00:00Z"
            }
        });
        let (cache_windows, summary) = parse_claude_usage_windows(&usage);
        assert_eq!(cache_windows.len(), 2);
        assert_eq!(cache_windows[0]["window"], "5h");
        assert_eq!(cache_windows[0]["usedPercent"], 42.5);
        assert_eq!(cache_windows[1]["window"], "7d");
        assert_eq!(cache_windows[1]["usedPercent"], 71.0);

        let history_windows = summary["windows"].as_array().expect("windows");
        assert_eq!(history_windows.len(), 2);
        assert_eq!(history_windows[0]["window"], "5h");
        assert_eq!(history_windows[1]["window"], "1wk");
    }
}
