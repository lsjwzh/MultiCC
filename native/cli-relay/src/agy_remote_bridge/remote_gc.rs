//! Remote replica bookkeeping and expiry sweep.
//!
//! Every turn records which remote workspace it used, in a registry that sits beside the
//! synchronized roots instead of inside them. Replicas left unused past the retention
//! window are then reclaimed, so a borrowed VPS does not accumulate one directory per
//! worktree forever.

use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use multicc_core::agy_remote::{
    is_workspace_hash, plan_remote_workspace_sweep, posix_shell_quote, split_remote_workspace_path,
    workspace_hash, RemoteAgyTarget, RemoteWorkspaceRecord, MAX_REMOTE_WORKSPACE_RETENTION_DAYS,
    REMOTE_WORKSPACE_REGISTRY_DIR,
};
use multicc_core::mutagen_runtime::MutagenSyncSession;

use super::mutagen_session::Mutagen;

/// Reclaiming only serves long-idle replicas, so it is not worth an extra SSH round trip
/// per turn.
const SWEEP_INTERVAL_SECS: u64 = 24 * 60 * 60;
const RECORD_MARKER: &str = "MULTICC_WS_RECORD ";
/// Per-machine override for the retention window, so adjusting it never requires editing
/// (or re-importing) a provider's remote configuration.
const RETENTION_ENV: &str = "MULTICC_AGY_REMOTE_RETENTION_DAYS";
/// Twelve lowercase hex characters, the exact shape `workspace_hash` produces.
const HASH_GLOB: &str = "[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]";

/// An unparseable or out-of-range override is ignored rather than silently changing the
/// configured window.
fn resolve_retention_days(override_raw: Option<&str>, configured: u64) -> u64 {
    override_raw
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .filter(|days| *days <= MAX_REMOTE_WORKSPACE_RETENTION_DAYS)
        .unwrap_or(configured)
}

pub(super) fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs())
        .unwrap_or(0)
}

/// Shell appended to the bootstrap script. A registry write must never fail the turn, so
/// every step tolerates an unwritable remote directory.
pub(super) fn touch_script(record: &RemoteWorkspaceRecord) -> String {
    if !is_workspace_hash(&record.hash) {
        return String::new();
    }
    let payload = posix_shell_quote(&serde_json::to_string(record).unwrap_or_default());
    let file = posix_shell_quote(&format!("{}.json", record.hash));
    format!(
        r#"multicc_registry="${{multicc_workspace%/*}}/{REMOTE_WORKSPACE_REGISTRY_DIR}"
if mkdir -p "$multicc_registry" 2>/dev/null; then
  printf '%s\n' {payload} > "$multicc_registry/"{file} 2>/dev/null || :
fi
"#
    )
}

/// Lists every registered replica, backfilling a record for directories an older version
/// created so they also gain a retention baseline, and dropping records whose directory
/// is already gone. Backfill prefers the replica's own mtime (GNU then BSD `stat`) so a
/// long-abandoned directory is not credited with a fresh timestamp just for being found.
fn collect_script(registry: &str, now: u64) -> String {
    let registry = posix_shell_quote(registry);
    format!(
        r#"multicc_registry={registry}
multicc_base="${{multicc_registry%/*}}"
mkdir -p "$multicc_registry" 2>/dev/null || :
for multicc_dir in "$multicc_base"/{HASH_GLOB}; do
  if [ ! -d "$multicc_dir" ] || [ -L "$multicc_dir" ]; then continue; fi
  multicc_hash="${{multicc_dir##*/}}"
  multicc_meta="$multicc_registry/$multicc_hash.json"
  if [ ! -f "$multicc_meta" ]; then
    multicc_seen=$(stat -c %Y "$multicc_dir" 2>/dev/null || stat -f %m "$multicc_dir" 2>/dev/null || :)
    case "$multicc_seen" in
      ''|*[!0-9]*) multicc_seen={now} ;;
    esac
    if [ "$multicc_seen" -gt {now} ]; then multicc_seen={now}; fi
    printf '{{"hash":"%s","lastUsedAt":%s}}\n' "$multicc_hash" "$multicc_seen" > "$multicc_meta" 2>/dev/null || :
  fi
done
for multicc_meta in "$multicc_registry"/{HASH_GLOB}.json; do
  if [ ! -f "$multicc_meta" ]; then continue; fi
  multicc_hash="${{multicc_meta##*/}}"
  multicc_hash="${{multicc_hash%.json}}"
  multicc_dir="$multicc_base/$multicc_hash"
  if [ ! -d "$multicc_dir" ] || [ -L "$multicc_dir" ]; then
    rm -f -- "$multicc_meta" 2>/dev/null || :
    continue
  fi
  printf '{RECORD_MARKER}%s ' "$multicc_hash"
  tr -d '\r\n' < "$multicc_meta" 2>/dev/null || :
  printf '\n'
done
"#
    )
}

/// The directory name is the authority on identity: a hand-edited or truncated record can
/// never redirect the sweep at another replica.
fn parse_records(stdout: &str) -> Vec<RemoteWorkspaceRecord> {
    let mut records = Vec::new();
    for line in stdout.lines() {
        let Some(rest) = line.trim_end().strip_prefix(RECORD_MARKER) else {
            continue;
        };
        let Some((hash, payload)) = rest.split_once(' ') else {
            continue;
        };
        if !is_workspace_hash(hash) {
            continue;
        }
        let mut record = serde_json::from_str::<RemoteWorkspaceRecord>(payload).unwrap_or_default();
        record.hash = hash.to_string();
        records.push(record);
    }
    records
}

/// Deletes only directories whose name still matches the generated hash shape, and never
/// follows a symlink standing in for one.
fn sweep_script(registry: &str, hashes: &[String]) -> String {
    let registry = posix_shell_quote(registry);
    let list = hashes
        .iter()
        .filter(|hash| is_workspace_hash(hash))
        .map(|hash| posix_shell_quote(hash))
        .collect::<Vec<_>>()
        .join(" ");
    // An empty word list would expand into a malformed `for` loop on the remote.
    if list.is_empty() {
        return String::new();
    }
    format!(
        r#"multicc_registry={registry}
multicc_base="${{multicc_registry%/*}}"
for multicc_hash in {list}; do
  case "$multicc_hash" in
    {HASH_GLOB}) ;;
    *) continue ;;
  esac
  multicc_dir="$multicc_base/$multicc_hash"
  if [ -d "$multicc_dir" ] && [ ! -L "$multicc_dir" ]; then
    rm -rf -- "$multicc_dir" 2>/dev/null || :
  fi
  if [ ! -e "$multicc_dir" ]; then
    rm -f -- "$multicc_registry/$multicc_hash.json" 2>/dev/null || :
    printf 'MULTICC_WS_SWEPT %s\n' "$multicc_hash"
  fi
done
"#
    )
}

/// A replica backing a healthy local sync session is in use regardless of its timestamp.
/// A paused or safety-halted session is exactly what a stale replica looks like, so those
/// are left to the retention window to decide.
fn in_use_hashes(sessions: &[MutagenSyncSession]) -> Vec<String> {
    sessions
        .iter()
        .filter(|session| !session.paused && !session.status.starts_with("halted-"))
        .filter_map(remote_hash_of)
        .collect()
}

fn remote_hash_of(session: &MutagenSyncSession) -> Option<String> {
    let path = session.beta.path.to_str()?;
    let hash = path.rsplit('/').next()?;
    is_workspace_hash(hash).then(|| hash.to_string())
}

fn stamp_path(home: Option<&PathBuf>, registry: &str) -> Option<PathBuf> {
    Some(
        home?
            .join(".multicc")
            .join("agy-remote-gc")
            .join(format!("{}.stamp", workspace_hash(registry))),
    )
}

/// An unreadable or future-dated stamp still counts as "swept recently": a sweep that
/// cannot record its own run must not turn into an SSH call every single turn.
async fn due_for_sweep(stamp: &PathBuf, now: u64) -> bool {
    match tokio::fs::read_to_string(stamp).await {
        Ok(raw) => raw
            .trim()
            .parse::<u64>()
            .map(|last| now.saturating_sub(last) >= SWEEP_INTERVAL_SECS)
            .unwrap_or(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => true,
        Err(_) => false,
    }
}

async fn record_sweep(stamp: &PathBuf, now: u64) {
    if let Some(parent) = stamp.parent() {
        let _ = tokio::fs::create_dir_all(parent).await;
    }
    let _ = tokio::fs::write(stamp, now.to_string()).await;
}

/// Reclaims remote replicas left idle past the retention window. Best effort throughout:
/// a failure here never affects the turn that just finished, it only defers the sweep.
pub(super) async fn maybe_sweep(
    target: &RemoteAgyTarget,
    remote_abs_workspace: &str,
    mutagen: Option<&Mutagen>,
) -> Result<usize, String> {
    let retention_days = resolve_retention_days(
        std::env::var(RETENTION_ENV).ok().as_deref(),
        target.retention_days(),
    );
    if retention_days == 0 {
        return Ok(0);
    }
    // Only Mutagen replicas hold real bytes, and only a Mutagen turn can see which
    // replicas local sessions still depend on. A `remote_mcp` turn has no such inventory,
    // so it must never be the one deciding what to reclaim.
    let Some(mutagen) = mutagen else {
        return Ok(0);
    };
    let (registry, keep) = split_remote_workspace_path(remote_abs_workspace)
        .ok_or_else(|| format!("远端工作区路径无法用于回收判定：{remote_abs_workspace}"))?;
    let now = now_secs();
    let stamp = stamp_path(super::home_dir().as_ref(), &registry)
        .ok_or_else(|| "无法解析本机 HOME，跳过远端副本回收".to_string())?;
    if !due_for_sweep(&stamp, now).await {
        return Ok(0);
    }
    record_sweep(&stamp, now).await;

    let (code, stdout, stderr) = super::run_ssh_script(
        target,
        &collect_script(&registry, now),
        Duration::from_secs(30),
    )
    .await?;
    if code != 0 {
        return Err(format!(
            "查询远端副本登记失败（exit {code}）: {}",
            stderr.trim()
        ));
    }
    let records = parse_records(&stdout);
    let sessions = mutagen.list().await?;
    let expired = plan_remote_workspace_sweep(
        &records,
        now,
        retention_days,
        &keep,
        &in_use_hashes(&sessions),
    );
    if expired.is_empty() {
        return Ok(0);
    }

    // Stopping the local session first keeps Mutagen from observing the remote root
    // disappear and halting a session that is about to be removed anyway.
    for session in &sessions {
        if remote_hash_of(session).is_some_and(|hash| expired.contains(&hash)) {
            if let Err(err) = mutagen.terminate(&session.identifier).await {
                eprintln!("[agy-remote-bridge] terminate stale sync session warning: {err}");
            }
        }
    }
    let (code, stdout, stderr) = super::run_ssh_script(
        target,
        &sweep_script(&registry, &expired),
        Duration::from_secs(120),
    )
    .await?;
    if code != 0 {
        return Err(format!(
            "回收远端副本失败（exit {code}）: {}",
            stderr.trim()
        ));
    }
    Ok(stdout
        .lines()
        .filter(|line| line.starts_with("MULTICC_WS_SWEPT "))
        .count())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;

    fn session(path: &str, status: &str, paused: bool) -> MutagenSyncSession {
        serde_json::from_value(json!({
            "identifier": format!("sync_{}", path.rsplit('/').next().unwrap_or("x")),
            "name": "multicc-session",
            "paused": paused,
            "status": status,
            "alpha": {"protocol": "local", "path": "/worktree"},
            "beta": {"protocol": "ssh", "path": path},
        }))
        .unwrap()
    }

    fn run(script: &str) -> (i32, String) {
        let out = std::process::Command::new("sh")
            .args(["-c", script])
            .output()
            .unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
        )
    }

    fn scratch(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "multicc-remote-gc-{label}-{}-{}",
            std::process::id(),
            now_secs()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn registry_of(base: &std::path::Path) -> String {
        base.join(REMOTE_WORKSPACE_REGISTRY_DIR)
            .to_string_lossy()
            .into_owned()
    }

    #[test]
    fn records_are_identified_by_directory_name_not_by_their_payload() {
        let stdout = format!(
            "{RECORD_MARKER}0123456789ab {{\"hash\":\"ffffffffffff\",\"localRoot\":\"/Users/me/app\",\"lastUsedAt\":42}}\n\
             {RECORD_MARKER}bbbbbbbbbbbb truncated-json\n\
             {RECORD_MARKER}not-a-hash {{\"lastUsedAt\":99}}\n\
             {RECORD_MARKER}cccccccccccc\n\
             unrelated remote chatter\n"
        );
        let records = parse_records(&stdout);
        assert_eq!(records.len(), 2);
        // The payload claimed a different replica; the directory name wins.
        assert_eq!(records[0].hash, "0123456789ab");
        assert_eq!(records[0].local_root, "/Users/me/app");
        assert_eq!(records[0].last_used_at, 42);
        // Unparseable payload keeps its identity but loses its baseline, so retention
        // cannot reclaim it until the next turn re-registers it.
        assert_eq!(records[1].hash, "bbbbbbbbbbbb");
        assert_eq!(records[1].last_used_at, 0);
    }

    #[test]
    fn only_healthy_sessions_protect_a_replica_from_the_retention_window() {
        let sessions = vec![
            session("/remote/ws/aaaaaaaaaaaa", "watching", false),
            session("/remote/ws/bbbbbbbbbbbb", "halted-on-root-deletion", false),
            session("/remote/ws/cccccccccccc", "watching", true),
            session("/remote/ws/scratch", "watching", false),
        ];
        assert_eq!(in_use_hashes(&sessions), vec!["aaaaaaaaaaaa".to_string()]);
    }

    #[test]
    fn collect_backfills_unregistered_replicas_and_drops_records_without_a_directory() {
        let base = scratch("collect");
        let registry = registry_of(&base);
        for name in ["aaaaaaaaaaaa", "bbbbbbbbbbbb", "scratch", "0123456789AB"] {
            std::fs::create_dir_all(base.join(name)).unwrap();
        }
        std::os::unix::fs::symlink(base.join("aaaaaaaaaaaa"), base.join("cccccccccccc")).unwrap();
        std::fs::create_dir_all(&registry).unwrap();
        std::fs::write(
            base.join(REMOTE_WORKSPACE_REGISTRY_DIR)
                .join("aaaaaaaaaaaa.json"),
            "{\"hash\":\"aaaaaaaaaaaa\",\"localRoot\":\"/Users/me/app\",\"lastUsedAt\":7}\n",
        )
        .unwrap();
        // A record whose replica is already gone, and one for a replica that is a symlink.
        for orphan in ["dddddddddddd.json", "cccccccccccc.json"] {
            std::fs::write(
                base.join(REMOTE_WORKSPACE_REGISTRY_DIR).join(orphan),
                "{\"lastUsedAt\":7}",
            )
            .unwrap();
        }

        // An abandoned replica should be credited with its own mtime, not with the
        // moment it happened to be discovered.
        let now = now_secs();
        let dir = base.join("bbbbbbbbbbbb");
        assert_eq!(run(&format!("touch -t 202001010000 {:?}", dir)).0, 0);
        let abandoned = run(&format!(
            "stat -c %Y {0:?} 2>/dev/null || stat -f %m {0:?}",
            dir
        ))
        .1
        .trim()
        .parse::<u64>()
        .unwrap();
        assert!(abandoned < now);

        let (code, stdout) = run(&collect_script(&registry, now));
        let mut records = parse_records(&stdout);
        records.sort_by(|a, b| a.hash.cmp(&b.hash));
        assert_eq!(code, 0);

        // Only real hash-shaped directories are reported; the symlink, the hand-made
        // `scratch` directory and the uppercase near-miss are all ignored.
        assert_eq!(
            records
                .iter()
                .map(|record| (record.hash.as_str(), record.last_used_at))
                .collect::<Vec<_>>(),
            vec![("aaaaaaaaaaaa", 7), ("bbbbbbbbbbbb", abandoned)]
        );
        // The existing baseline is preserved, the unregistered replica gained one, and
        // records pointing at nothing were cleaned up.
        assert_eq!(records[0].local_root, "/Users/me/app");
        assert!(base
            .join(REMOTE_WORKSPACE_REGISTRY_DIR)
            .join("bbbbbbbbbbbb.json")
            .is_file());
        for orphan in ["dddddddddddd.json", "cccccccccccc.json"] {
            assert!(!base
                .join(REMOTE_WORKSPACE_REGISTRY_DIR)
                .join(orphan)
                .exists());
        }
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn backfill_falls_back_to_now_when_the_remote_cannot_report_an_mtime() {
        let base = scratch("collect-mtime");
        std::fs::create_dir_all(base.join("aaaaaaaaaaaa")).unwrap();
        // A remote whose `stat` understands neither flavour, and one reporting a
        // nonsensical future timestamp, both fall back to the sweep's own clock.
        for stub in ["#!/bin/sh\nexit 1\n", "#!/bin/sh\necho 99999999999\n"] {
            let fake = scratch("collect-stat");
            std::fs::write(fake.join("stat"), stub).unwrap();
            std::fs::set_permissions(fake.join("stat"), std::fs::Permissions::from_mode(0o700))
                .unwrap();
            std::fs::remove_dir_all(base.join(REMOTE_WORKSPACE_REGISTRY_DIR)).ok();
            let (code, stdout) = run(&format!(
                "PATH={:?}:$PATH\n{}",
                fake.display(),
                collect_script(&registry_of(&base), 500)
            ));
            assert_eq!(code, 0);
            assert_eq!(
                parse_records(&stdout)
                    .iter()
                    .map(|record| record.last_used_at)
                    .collect::<Vec<_>>(),
                vec![500]
            );
            std::fs::remove_dir_all(fake).unwrap();
        }
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_machine_local_override_can_retune_or_disable_reclaiming() {
        assert_eq!(resolve_retention_days(None, 14), 14);
        assert_eq!(resolve_retention_days(Some("30"), 14), 30);
        assert_eq!(resolve_retention_days(Some(" 30 "), 14), 30);
        assert_eq!(resolve_retention_days(Some("0"), 14), 0);
        // Anything unparseable or out of range leaves the configured window alone.
        for raw in ["", "forever", "-1", "7.5", "99999"] {
            assert_eq!(resolve_retention_days(Some(raw), 14), 14, "{raw}");
        }
    }

    #[test]
    fn collect_tolerates_a_remote_tree_that_has_no_replicas_yet() {
        let base = scratch("collect-empty");
        let (code, stdout) = run(&collect_script(&registry_of(&base), 500));
        assert_eq!(code, 0);
        assert!(parse_records(&stdout).is_empty());
        assert!(base.join(REMOTE_WORKSPACE_REGISTRY_DIR).is_dir());
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn sweep_removes_only_named_replicas_and_never_follows_a_symlink() {
        let base = scratch("sweep");
        let registry = registry_of(&base);
        let keeper = base.join("aaaaaaaaaaaa");
        std::fs::create_dir_all(keeper.join("src")).unwrap();
        std::fs::write(keeper.join("src/main.rs"), "fn main() {}").unwrap();
        let doomed = base.join("dddddddddddd");
        std::fs::create_dir_all(doomed.join("src")).unwrap();
        std::fs::write(doomed.join("src/lib.rs"), "pub fn f() {}").unwrap();
        std::fs::create_dir_all(base.join("scratch")).unwrap();
        std::fs::create_dir_all(&registry).unwrap();
        for name in ["aaaaaaaaaaaa", "dddddddddddd", "eeeeeeeeeeee"] {
            std::fs::write(
                base.join(REMOTE_WORKSPACE_REGISTRY_DIR)
                    .join(format!("{name}.json")),
                "{}",
            )
            .unwrap();
        }
        // A symlink wearing a hash name must not become a path into the keeper.
        std::os::unix::fs::symlink(&keeper, base.join("ffffffffffff")).unwrap();

        // A caller left with nothing to reclaim must not emit a malformed `for` loop.
        assert!(sweep_script(&registry, &[]).is_empty());
        assert!(sweep_script(&registry, &["scratch".to_string()]).is_empty());

        let targets = [
            "dddddddddddd",
            "ffffffffffff",
            "eeeeeeeeeeee",
            "scratch",
            "../scratch",
            "aaaaaaaaaaaa/src",
            "",
        ]
        .map(String::from);
        let (code, stdout) = run(&sweep_script(&registry, &targets));
        assert_eq!(code, 0);

        let swept = stdout
            .lines()
            .filter_map(|line| line.strip_prefix("MULTICC_WS_SWEPT "))
            .collect::<Vec<_>>();
        // `eeeeeeeeeeee` had no directory left, so its stale record is cleared too.
        assert_eq!(swept, vec!["dddddddddddd", "eeeeeeeeeeee"]);
        assert!(!doomed.exists());
        assert!(!base
            .join(REMOTE_WORKSPACE_REGISTRY_DIR)
            .join("dddddddddddd.json")
            .exists());
        assert!(!base
            .join(REMOTE_WORKSPACE_REGISTRY_DIR)
            .join("eeeeeeeeeeee.json")
            .exists());
        // Everything the caller should never be able to reach is still intact.
        assert!(keeper.join("src/main.rs").is_file());
        assert!(base.join("scratch").is_dir());
        assert!(base.join("ffffffffffff").symlink_metadata().is_ok());
        assert!(base
            .join(REMOTE_WORKSPACE_REGISTRY_DIR)
            .join("aaaaaaaaaaaa.json")
            .is_file());
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn registering_a_replica_never_fails_the_turn_and_keeps_data_out_of_the_synced_root() {
        let base = scratch("touch");
        let workspace = base.join("0123456789ab");
        std::fs::create_dir_all(&workspace).unwrap();
        let record = RemoteWorkspaceRecord {
            hash: "0123456789ab".to_string(),
            local_root: "/Users/me/it's mine/app".to_string(),
            session_name: "multicc-macos-abc-0123456789ab".to_string(),
            last_used_at: 500,
        };
        let script = format!(
            "set -e\nmulticc_workspace={}\n{}",
            posix_shell_quote(&workspace.to_string_lossy()),
            touch_script(&record)
        );
        assert_eq!(run(&script).0, 0);

        // The registry sits beside the synchronized root, so nothing lands inside it.
        assert_eq!(std::fs::read_dir(&workspace).unwrap().count(), 0);
        let written = std::fs::read_to_string(
            base.join(REMOTE_WORKSPACE_REGISTRY_DIR)
                .join("0123456789ab.json"),
        )
        .unwrap();
        assert_eq!(
            parse_records(&format!("{RECORD_MARKER}0123456789ab {}", written.trim()))[0],
            record
        );

        // An unwritable parent degrades to a missing record, never to a failed turn.
        let locked = scratch("touch-locked");
        let blocked = locked.join("0123456789ab");
        std::fs::create_dir_all(&blocked).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();
        let script = format!(
            "set -e\nmulticc_workspace={}\n{}",
            posix_shell_quote(&blocked.to_string_lossy()),
            touch_script(&record)
        );
        assert_eq!(run(&script).0, 0);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();

        // A record that is not shaped like a generated replica emits no shell at all.
        assert!(touch_script(&RemoteWorkspaceRecord::default()).is_empty());

        std::fs::remove_dir_all(base).unwrap();
        std::fs::remove_dir_all(locked).unwrap();
    }

    #[tokio::test]
    async fn sweeping_is_rate_limited_and_an_unrecordable_run_does_not_retry_every_turn() {
        let dir = scratch("stamp");
        let stamp = dir.join("sweep.stamp");
        let now = 10 * SWEEP_INTERVAL_SECS;

        assert!(due_for_sweep(&stamp, now).await);
        record_sweep(&stamp, now).await;
        assert!(!due_for_sweep(&stamp, now).await);
        assert!(!due_for_sweep(&stamp, now + SWEEP_INTERVAL_SECS - 1).await);
        assert!(due_for_sweep(&stamp, now + SWEEP_INTERVAL_SECS).await);
        // A clock that moved backwards keeps the sweep pending rather than due.
        assert!(!due_for_sweep(&stamp, now - 1).await);
        // Garbage is treated as "never swept"; an unreadable path as "just swept".
        tokio::fs::write(&stamp, "not-a-timestamp").await.unwrap();
        assert!(due_for_sweep(&stamp, now).await);
        assert!(!due_for_sweep(&dir, now).await);

        // The stamp is per remote registry, so two VPS targets never share a window.
        let home = PathBuf::from("/Users/me");
        let first = stamp_path(
            Some(&home),
            "/home/a/.multicc-remote/workspaces/mac/.multicc-registry",
        );
        let second = stamp_path(
            Some(&home),
            "/home/b/.multicc-remote/workspaces/mac/.multicc-registry",
        );
        assert!(first.is_some() && first != second);
        assert!(stamp_path(None, "/home/a").is_none());

        std::fs::remove_dir_all(dir).unwrap();
    }
}
