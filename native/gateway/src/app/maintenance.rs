//! Periodic daemon housekeeping loops for `--no-node` standalone mode:
//!
//! * `artifact_cleanup`: boot +30s delay, then every 6 hours — expires files
//!   under `<data_root>/artifacts` older than 7 days while preserving permanent
//!   (and transitively referenced) artifact IDs from `docs_registry.json`.
//! * `chat_history_maintenance`: boot +60s delay, then every 12 hours — runs
//!   `multicc_core::chat_history_maintenance::maintain_all` (skipping actively
//!   streaming sessions) and `prune_aux_runs` with the 14-day TTL.
//! * `log_housekeeping`: boot +30s delay, then every 1 hour — copy-truncates
//!   active logs and prunes expired `.log` files and `restart-*` directories
//!   under `<data_root>/logs`.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};

use multicc_core::{
    artifact_cleanup, artifact_reference::is_artifact_id, artifact_retention,
    chat_history_maintenance, log_housekeeping, relay_observability,
};
use serde_json::{json, Value};
use tokio::task::JoinHandle;

use super::{docs_memory_routes, now_ms, App};

const ARTIFACT_BOOT_DELAY: Duration = Duration::from_secs(30);
const ARTIFACT_INTERVAL: Duration = Duration::from_secs(6 * 3600);
pub(crate) const ARTIFACT_MAX_AGE_MS: f64 = 7.0 * 24.0 * 3600.0 * 1000.0;

const HISTORY_BOOT_DELAY: Duration = Duration::from_secs(60);
const HISTORY_INTERVAL: Duration = Duration::from_secs(12 * 3600);

const LOG_BOOT_DELAY: Duration = Duration::from_secs(30);
const LOG_INTERVAL: Duration = Duration::from_secs(3600);

const AUX_MAINTENANCE_BOOT_DELAY: Duration = Duration::from_secs(45);
const AUX_MAINTENANCE_INTERVAL: Duration = Duration::from_secs(30 * 60);
const AUX_MAINTENANCE_MAX_BATCHES: usize = 10;

const ORCHESTRATION_BOOT_DELAY: Duration = Duration::from_secs(90);
const ORCHESTRATION_INTERVAL: Duration = Duration::from_secs(30 * 60);
const ORCHESTRATION_MAX_BATCHES: usize = 10;

const ACTIVE_LOG_FILES: &[&str] = &[
    "multicc.log",
    "multicc-error.log",
    "server.log",
    "standalone.log",
];

pub(crate) struct Handles {
    tasks: Vec<JoinHandle<()>>,
}

impl Handles {
    pub(crate) async fn stop(self) {
        for handle in self.tasks {
            handle.abort();
            let _ = handle.await;
        }
    }
}

/// Start all background maintenance loops for a standalone (`--no-node`) daemon.
pub(crate) fn start(app: Arc<App>) -> Handles {
    let artifact_task = spawn_periodic(ARTIFACT_BOOT_DELAY, ARTIFACT_INTERVAL, {
        let app = Arc::clone(&app);
        move || {
            let app = Arc::clone(&app);
            async move {
                let data_root = app.data_root.clone();
                let home_dir = app.home_dir.clone();
                let now = now_ms() as f64;
                match tokio::task::spawn_blocking(move || {
                    run_artifact_cleanup_once(&data_root, &home_dir, now, ARTIFACT_MAX_AGE_MS)
                })
                .await
                {
                    Ok(Ok(removed)) if removed > 0 => {
                        eprintln!("[multicc/artifacts] cleaned up {removed} expired artifact(s)");
                    }
                    Ok(Ok(_)) => {}
                    Ok(Err(err)) => {
                        eprintln!("[multicc/artifacts] artifact_cleanup_pin_read_failed: {err}");
                    }
                    Err(err) => {
                        eprintln!("[multicc/artifacts] cleanup task failed: {err}");
                    }
                }
            }
        }
    });

    let history_task = spawn_periodic(HISTORY_BOOT_DELAY, HISTORY_INTERVAL, {
        let app = Arc::clone(&app);
        move || {
            let app = Arc::clone(&app);
            async move {
                let skip = app.native_chat.active_session_ids().await;
                let data_root = app.data_root.clone();
                let opts = chat_history_maintenance::Options::default();
                let ttl = chat_history_maintenance::DEFAULT_AUX_RUN_TTL;
                match tokio::task::spawn_blocking(move || {
                    run_chat_history_maintenance_once(&data_root, &skip, &opts, ttl)
                })
                .await
                {
                    Ok(Ok((report, pruned_runs))) => {
                        let compacted = report
                            .sessions
                            .iter()
                            .filter(|s| s.before_bytes != s.after_bytes)
                            .count();
                        let blobs_removed = report.blobs.as_ref().map_or(0, |b| b.removed);
                        if compacted > 0 || blobs_removed > 0 || pruned_runs > 0 {
                            eprintln!(
                                "[multicc/maintenance] chat history compacted={compacted}, blobs_removed={blobs_removed}, aux_runs_removed={pruned_runs}"
                            );
                        }
                    }
                    Ok(Err(err)) => {
                        eprintln!("[multicc/maintenance] chat_history_maintenance_failed: {err}");
                    }
                    Err(err) => {
                        eprintln!(
                            "[multicc/maintenance] chat_history_maintenance task failed: {err}"
                        );
                    }
                }
            }
        }
    });

    let log_task = spawn_periodic(LOG_BOOT_DELAY, LOG_INTERVAL, {
        let app = Arc::clone(&app);
        move || {
            let app = Arc::clone(&app);
            async move {
                let data_root = app.data_root.clone();
                let now = now_ms() as f64;
                match tokio::task::spawn_blocking(move || {
                    run_log_housekeeping_once(&data_root, now)
                })
                .await
                {
                    Ok(result) => {
                        if let Some(error) = result.get("error") {
                            eprintln!("[multicc/maintenance] log_housekeeping_failed: {error}");
                        }
                    }
                    Err(err) => {
                        eprintln!("[multicc/maintenance] log_housekeeping task failed: {err}");
                    }
                }
            }
        }
    });

    // Reclaim temporary startup allocations after catalog and archive work.
    // Keep the cache sweep independent of the optional process watchdog.
    let memory_task = spawn_periodic(Duration::from_secs(20), Duration::from_secs(60), || async {
        let _ = tokio::task::spawn_blocking(|| {
            multicc_cli_runner::store::expire_cold_transcripts();
            #[cfg(target_os = "macos")]
            release_unused_pages();
        })
        .await;
    });

    let aux_task = spawn_periodic(AUX_MAINTENANCE_BOOT_DELAY, AUX_MAINTENANCE_INTERVAL, {
        let app = Arc::clone(&app);
        move || {
            let app = Arc::clone(&app);
            async move {
                let Some(aux) = app.aux_jobs.get() else {
                    return;
                };
                let mut total_stripped = 0usize;
                let mut total_deleted = 0usize;
                for _ in 0..AUX_MAINTENANCE_MAX_BATCHES {
                    match aux.run_maintenance().await {
                        Ok((stripped, deleted)) => {
                            total_stripped += stripped;
                            total_deleted += deleted;
                            if stripped + deleted == 0 {
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(500)).await;
                        }
                        Err(err) => {
                            eprintln!("[multicc/maintenance] aux_jobs_maintenance_failed: {err}");
                            break;
                        }
                    }
                }
                if total_stripped > 0 || total_deleted > 0 {
                    eprintln!(
                        "[multicc/maintenance] aux_jobs stripped={total_stripped}, deleted={total_deleted}"
                    );
                }
            }
        }
    });

    let orchestration_task = spawn_periodic(ORCHESTRATION_BOOT_DELAY, ORCHESTRATION_INTERVAL, {
        let app = Arc::clone(&app);
        move || {
            let app = Arc::clone(&app);
            async move {
                if !app.data_root.join("orchestration.sqlite").exists() {
                    return;
                }
                let mut total_tasks = 0u64;
                let mut total_outbox = 0u64;
                let mut total_ops = 0u64;
                for _ in 0..ORCHESTRATION_MAX_BATCHES {
                    match app
                        .orchestration
                        .request("retention", json!({"apply": true, "now": now_ms()}))
                        .await
                    {
                        Ok(result) => {
                            let dt = result["deletedTasks"].as_u64().unwrap_or(0);
                            let do_ = result["deletedOutbox"].as_u64().unwrap_or(0);
                            let dop = result["deletedOperations"].as_u64().unwrap_or(0);
                            total_tasks += dt;
                            total_outbox += do_;
                            total_ops += dop;
                            let capacity = result["capacityTriggered"] == true;
                            if !capacity || dt + do_ + dop == 0 {
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(1100)).await;
                        }
                        Err(err) => {
                            eprintln!(
                                "[multicc/maintenance] orchestration_retention_failed: {err}"
                            );
                            break;
                        }
                    }
                }
                if total_tasks > 0 || total_outbox > 0 || total_ops > 0 {
                    eprintln!(
                        "[multicc/maintenance] orchestration retention tasks={total_tasks}, outbox={total_outbox}, ops={total_ops}"
                    );
                }
            }
        }
    });

    Handles {
        tasks: vec![
            artifact_task,
            history_task,
            log_task,
            memory_task,
            aux_task,
            orchestration_task,
        ],
    }
}

#[cfg(target_os = "macos")]
fn release_unused_pages() {
    unsafe extern "C" {
        fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
    }
    // SAFETY: malloc/malloc.h specifies NULL for all zones and zero for all
    // reclaimable pages. The allocator retains ownership of live allocations.
    unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) };
}

fn spawn_periodic<F, Fut>(boot_delay: Duration, period: Duration, mut tick_fn: F) -> JoinHandle<()>
where
    F: FnMut() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    tokio::spawn(async move {
        let mut interval =
            tokio::time::interval_at(tokio::time::Instant::now() + boot_delay, period);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            tick_fn().await;
        }
    })
}

fn served_artifact_roots(data_root: &Path, home_dir: &Path) -> Vec<PathBuf> {
    let primary = data_root.join("artifacts");
    let legacy = home_dir.join(".multicc").join("artifacts");
    if primary == legacy {
        vec![primary]
    } else {
        vec![primary, legacy]
    }
}

/// Run one artifact expiration pass. Refuses to delete anything if the docs
/// registry or transitive artifact dependency scan cannot be read.
pub(crate) fn run_artifact_cleanup_once(
    data_root: &Path,
    home_dir: &Path,
    now_ms: f64,
    max_age_ms: f64,
) -> Result<u32, String> {
    let roots = served_artifact_roots(data_root, home_dir);
    let entries = docs_memory_routes::load_docs_registry(data_root)?;
    let retained = artifact_retention::retained(&entries, &roots).map_err(|e| e.to_string())?;
    let pinned: HashSet<String> = retained
        .into_iter()
        .filter(|id| is_artifact_id(id))
        .collect();
    let primary = data_root.join("artifacts");
    // Ensure the primary root exists via `artifact_cleanup::files::open_root`
    // before sweeping; a missing directory is a clean no-op.
    if artifact_cleanup::files::open_root(&primary).is_err() {
        return Ok(0);
    }
    Ok(artifact_cleanup::sweep(
        &primary, now_ms, max_age_ms, &pinned,
    ))
}

/// Run one chat history compaction + aux_runs TTL pruning pass.
///
/// Any session ID in `skip_sessions` (e.g. an actively streaming turn) is
/// excluded from compaction so transcripts are never rewritten mid-append.
pub(crate) fn run_chat_history_maintenance_once(
    data_root: &Path,
    skip_sessions: &HashSet<String>,
    opts: &chat_history_maintenance::Options,
    aux_run_ttl: Duration,
) -> Result<(chat_history_maintenance::RunReport, usize), String> {
    let history_root = data_root.join("chat_history");
    let mut report = if !history_root.is_dir() {
        chat_history_maintenance::RunReport::default()
    } else if skip_sessions.is_empty() {
        chat_history_maintenance::maintain_all(&history_root, &[], opts)
            .map_err(|e| e.to_string())?
    } else {
        let mut eligible = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&history_root) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().is_some_and(|ext| ext == "json") {
                    if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                        if !skip_sessions.contains(stem) {
                            eligible.push(stem.to_owned());
                        }
                    }
                }
            }
        }
        if eligible.is_empty() {
            chat_history_maintenance::RunReport::default()
        } else {
            chat_history_maintenance::maintain_all(&history_root, &eligible, opts)
                .map_err(|e| e.to_string())?
        }
    };

    let aux_runs_dir = data_root.join("aux_runs");
    let pruned =
        chat_history_maintenance::prune_aux_runs(&aux_runs_dir, SystemTime::now(), aux_run_ttl);
    report.aux_runs_removed = pruned;
    Ok((report, pruned))
}

/// Run one log housekeeping sweep over `<data_root>/logs`.
pub(crate) fn run_log_housekeeping_once(data_root: &Path, now_ms: f64) -> Value {
    let retain_env = std::env::var("MULTICC_LOG_RETAIN_DAYS")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(f64::NAN);
    let tail_env = std::env::var("MULTICC_LOG_KEEP_TAIL_BYTES")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(f64::NAN);
    let (retain, tail) = log_housekeeping::options(retain_env, tail_env);
    let logs_dir = data_root.join("logs");
    let active: Vec<String> = ACTIVE_LOG_FILES.iter().map(|s| (*s).to_owned()).collect();
    let mut result =
        log_housekeeping::sweep(&logs_dir.to_string_lossy(), retain, tail, now_ms, &active);
    let relay_removed = relay_observability::prune_old_daily_files(
        &logs_dir,
        now_ms,
        relay_observability::DEFAULT_RETAIN_DAYS,
    );
    if !relay_removed.is_empty() {
        if let Some(deleted) = result
            .get_mut("info")
            .and_then(|info| info.get_mut("deleted"))
            .and_then(Value::as_array_mut)
        {
            for item in relay_removed {
                deleted.push(Value::String(item));
            }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;
    use std::time::UNIX_EPOCH;

    fn temp_root(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "multicc-gateway-maint-{tag}-{}-{nanos}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn artifact_cleanup_preserves_permanent_and_deletes_expired() {
        let root = temp_root("artifacts");
        let home = root.join("home");
        let artifacts_dir = root.join("artifacts");
        fs::create_dir_all(&home).unwrap();
        artifact_cleanup::files::publish(&artifacts_dir, "perm_1", "index.html", b"<h1>keep</h1>")
            .unwrap();
        artifact_cleanup::files::publish(
            &artifacts_dir,
            "expired_1",
            "index.html",
            b"<h1>bye</h1>",
        )
        .unwrap();
        fs::write(
            root.join("docs_registry.json"),
            serde_json::to_vec_pretty(&json!([
                {
                    "id": "doc_1",
                    "url": "/artifacts/perm_1/index.html",
                    "title": "Permanent doc",
                    "permanent": true
                }
            ]))
            .unwrap(),
        )
        .unwrap();

        // Pretend it is 10 days in the future so both files exceed the 7-day window.
        let future_ms = now_ms() as f64 + 10.0 * 24.0 * 3600.0 * 1000.0;
        let removed =
            run_artifact_cleanup_once(&root, &home, future_ms, ARTIFACT_MAX_AGE_MS).unwrap();
        assert_eq!(removed, 1);
        assert!(artifacts_dir.join("perm_1").is_dir());
        assert!(!artifacts_dir.join("expired_1").exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn artifact_cleanup_aborts_if_registry_is_corrupt() {
        let root = temp_root("artifacts-corrupt");
        let home = root.join("home");
        let artifacts_dir = root.join("artifacts");
        fs::create_dir_all(&home).unwrap();
        artifact_cleanup::files::publish(&artifacts_dir, "art_1", "index.html", b"ok").unwrap();
        fs::write(root.join("docs_registry.json"), b"{not-valid-json").unwrap();

        let future_ms = now_ms() as f64 + 10.0 * 24.0 * 3600.0 * 1000.0;
        assert!(run_artifact_cleanup_once(&root, &home, future_ms, ARTIFACT_MAX_AGE_MS).is_err());
        assert!(
            artifacts_dir.join("art_1").is_dir(),
            "corrupt registry must never delete artifacts"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn chat_history_maintenance_compacts_idle_skips_active_and_prunes_aux_runs() {
        let root = temp_root("history");
        let history_dir = root.join("chat_history");
        let aux_runs_dir = root.join("aux_runs");
        fs::create_dir_all(&history_dir).unwrap();
        fs::create_dir_all(&aux_runs_dir).unwrap();

        let now = 1_800_000_000_000i64;
        let old_ts = now - 40 * 24 * 60 * 60 * 1000;
        let row = json!({
            "id": "m1",
            "role": "assistant",
            "ts": old_ts,
            "content": "old answer",
            "contextTrace": "heavy-trace",
            "timeline": []
        })
        .to_string();
        fs::write(history_dir.join("idle_sess.json"), format!("{row}\n")).unwrap();
        fs::write(history_dir.join("active_sess.json"), format!("{row}\n")).unwrap();
        fs::write(aux_runs_dir.join("old_run.jsonl"), "{}\n").unwrap();

        let mut skip = HashSet::new();
        skip.insert("active_sess".to_owned());
        let opts = chat_history_maintenance::Options {
            now_ms: now,
            ..Default::default()
        };
        // TTL of 0 prunes any existing .jsonl file immediately.
        let (report, pruned) =
            run_chat_history_maintenance_once(&root, &skip, &opts, Duration::ZERO).unwrap();

        assert_eq!(pruned, 1);
        assert_eq!(report.aux_runs_removed, 1);
        assert!(!aux_runs_dir.join("old_run.jsonl").exists());

        assert_eq!(report.sessions.len(), 1);
        assert_eq!(report.sessions[0].session, "idle_sess");
        assert_eq!(report.sessions[0].aged_cold, 1);

        let idle_after = fs::read_to_string(history_dir.join("idle_sess.json")).unwrap();
        assert!(idle_after.contains(r#""aged":"cold""#));
        assert!(!idle_after.contains("heavy-trace"));

        let active_after = fs::read_to_string(history_dir.join("active_sess.json")).unwrap();
        assert!(
            active_after.contains("heavy-trace"),
            "active session must be skipped"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn log_housekeeping_prunes_old_logs_and_restart_dirs() {
        let root = temp_root("logs");
        let logs = root.join("logs");
        let restart_dir = logs.join("restart-old");
        fs::create_dir_all(&restart_dir).unwrap();
        fs::write(restart_dir.join("restart.sh"), "#!/bin/sh\n").unwrap();
        fs::write(logs.join("stale.log"), "old line\n").unwrap();
        fs::write(logs.join("multicc.log"), "active line\n").unwrap();

        let future_ms = now_ms() as f64 + 10.0 * 24.0 * 3600.0 * 1000.0;
        let out = run_log_housekeeping_once(&root, future_ms);
        assert!(out.get("error").is_none());
        assert!(!logs.join("stale.log").exists());
        assert!(!restart_dir.exists());
        assert!(logs.join("multicc.log").is_file());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn log_housekeeping_prunes_expired_daily_relay_logs_after_seven_days() {
        let root = temp_root("relay-logs");
        let logs = root.join("logs");
        fs::create_dir_all(&logs).unwrap();
        let expired = relay_observability::daily_path(&logs, "2026-12-01");
        let fresh = relay_observability::daily_path(&logs, "2026-12-10");
        let audit = logs.join("secret-audit.jsonl");
        fs::write(&expired, "{\"ts\":\"2026-12-01T00:00:00.000Z\"}\n").unwrap();
        fs::write(&fresh, "{\"ts\":\"2026-12-10T00:00:00.000Z\"}\n").unwrap();
        fs::write(&audit, "{\"ts\":\"2026-12-01T00:00:00.000Z\"}\n").unwrap();

        let ref_ms = chrono::DateTime::parse_from_rfc3339("2026-12-13T12:00:00Z")
            .unwrap()
            .timestamp_millis() as f64;
        let out = run_log_housekeeping_once(&root, ref_ms);
        assert!(out.get("error").is_none());
        assert!(!expired.exists());
        assert!(fresh.is_file());
        assert!(audit.is_file());
        let deleted = out["info"]["deleted"].as_array().unwrap();
        assert!(deleted.iter().any(|v| v
            .as_str()
            .is_some_and(|s| s.starts_with("relay-2026-12-01.jsonl(12d,"))));

        let _ = fs::remove_dir_all(&root);
    }
}
