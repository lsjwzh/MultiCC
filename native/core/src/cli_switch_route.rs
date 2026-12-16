//! Codex switch preparation. Resolve the history authority before attempting a
//! migration: absence starts a checkpoint-backed thread, ambiguity and I/O
//! errors preserve the old session and fail closed. Called on an addon worker.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const MAX_ENTRIES: usize = 100_000;
const MANAGED_MODEL_PROVIDER: &str = "multicc_native";
const PROVIDERLESS_MODEL_PROVIDER: &str = "openai";
static TEMP_ID: AtomicU64 = AtomicU64::new(0);

/// Returns true when a Codex provider id routes through MultiCC's local proxy
/// and therefore stores its rollout under `.multicc/codex-session-homes/`.
/// Empty, `_default_`, and `codex-official` all run providerless against
/// `~/.codex/`.
pub fn is_managed_provider(provider_id: Option<&str>) -> bool {
    provider_id
        .map(str::trim)
        .is_some_and(|id| !id.is_empty() && !matches!(id, "_default_" | "codex-official"))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Input {
    pub cli: String,
    pub logical_session_id: String,
    pub home_dir: PathBuf,
    #[serde(default)]
    pub native_session_id: Option<String>,
    #[serde(default)]
    pub from_provider_id: Option<String>,
    #[serde(default)]
    pub to_provider_id: Option<String>,
    #[serde(default)]
    pub fresh: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Prepared {
    pub probe_handled: bool,
    pub native_session_exists: Option<bool>,
    pub synchronized: bool,
}

fn failure(code: &str, detail: impl std::fmt::Display) -> String {
    format!("{code}: {detail}")
}

fn metadata(path: &Path) -> Result<Option<Metadata>, String> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(failure("CODEX_SESSION_HISTORY_IO", error)),
    }
}

fn identity(value: &str) -> Result<(), String> {
    if value.is_empty()
        || value.len() > 512
        || value
            .chars()
            .any(|c| c.is_control() || c == '/' || c == '\\')
        || value == "."
        || value == ".."
    {
        return Err(failure(
            "CODEX_SESSION_IDENTITY_INVALID",
            "invalid session identity",
        ));
    }
    Ok(())
}

fn canonical_home(base: &Path, id: &str) -> PathBuf {
    let mut prefix = String::new();
    let mut invalid = false;
    for c in id.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
            prefix.push(c);
            invalid = false;
        } else if !invalid {
            prefix.push('-');
            invalid = true;
        }
    }
    let prefix: String = prefix.trim_matches('-').chars().take(48).collect();
    let prefix = if prefix.is_empty() {
        "session"
    } else {
        &prefix
    };
    let hash = format!("{:x}", Sha256::digest(id.as_bytes()));
    base.join(".multicc/codex-session-homes")
        .join(format!("{prefix}-{}", &hash[..20]))
}

fn find(root: &Path, id: &str, inspected: &mut usize) -> Result<Option<PathBuf>, String> {
    let Some(meta) = metadata(root)? else {
        return Ok(None);
    };
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err(failure(
            "CODEX_SESSION_HISTORY_PATH_INVALID",
            "history root must be a real directory",
        ));
    }
    let mut stack = vec![root.to_path_buf()];
    let suffix = format!("-{id}.jsonl");
    let mut found = None;
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(dir).map_err(|e| failure("CODEX_SESSION_HISTORY_IO", e))? {
            let entry = entry.map_err(|e| failure("CODEX_SESSION_HISTORY_IO", e))?;
            *inspected += 1;
            if *inspected > MAX_ENTRIES {
                return Err(failure(
                    "CODEX_SESSION_ROLLOUT_SCAN_LIMIT",
                    "history scan limit exceeded",
                ));
            }
            let kind = entry
                .file_type()
                .map_err(|e| failure("CODEX_SESSION_HISTORY_IO", e))?;
            if kind.is_dir() {
                stack.push(entry.path());
            } else if kind.is_file() && entry.file_name().to_string_lossy().ends_with(&suffix) {
                if found.is_some() {
                    return Err(failure(
                        "CODEX_SESSION_ROLLOUT_AMBIGUOUS",
                        "multiple rollout sources",
                    ));
                }
                found = Some(entry.path());
            }
        }
    }
    Ok(found)
}

fn private_dir(path: &Path) -> Result<(), String> {
    if let Some(meta) = metadata(path)? {
        if !meta.is_dir() || meta.file_type().is_symlink() {
            return Err(failure(
                "CODEX_SESSION_HISTORY_PATH_INVALID",
                "destination must be a real directory",
            ));
        }
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        private_dir(parent)?;
    }
    match fs::create_dir(path) {
        Ok(()) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(path, fs::Permissions::from_mode(0o700))
                    .map_err(|e| failure("CODEX_SESSION_HISTORY_IO", e))?;
            }
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => private_dir(path),
        Err(e) => Err(failure("CODEX_SESSION_HISTORY_IO", e)),
    }
}

#[derive(PartialEq)]
struct Version {
    size: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
}

fn version(path: &Path) -> Result<Option<Version>, String> {
    metadata(path)?
        .map(|meta| {
            if !meta.is_file() || meta.file_type().is_symlink() {
                return Err(failure(
                    "CODEX_SESSION_HISTORY_PATH_INVALID",
                    "rollout must be a real file",
                ));
            }
            Ok(Version {
                size: meta.len(),
                modified: meta.modified().ok(),
                #[cfg(unix)]
                identity: {
                    use std::os::unix::fs::MetadataExt;
                    (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec())
                },
            })
        })
        .transpose()
}

fn rewrite_rollout_stream(input: File, output: &mut File, target_provider: &str) -> io::Result<()> {
    let mut reader = BufReader::new(input);
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = reader.read_until(b'\n', &mut line)?;
        if read == 0 {
            break;
        }
        let eol_len = if line.ends_with(b"\r\n") {
            2
        } else if line.ends_with(b"\n") {
            1
        } else {
            0
        };
        let body = &line[..line.len() - eol_len];
        let eol = &line[line.len() - eol_len..];
        let mut rewritten = false;
        if body.first() == Some(&b'{') {
            if let Ok(mut parsed) = serde_json::from_slice::<serde_json::Value>(body) {
                let kind = parsed
                    .get("type")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned);
                if let Some(payload) = parsed
                    .get_mut("payload")
                    .and_then(serde_json::Value::as_object_mut)
                {
                    if kind.as_deref() == Some("session_meta") {
                        payload.insert(
                            "model_provider".to_owned(),
                            serde_json::Value::String(target_provider.to_owned()),
                        );
                        if target_provider != PROVIDERLESS_MODEL_PROVIDER {
                            payload.remove("creator_user_id");
                            payload.remove("creator_account_id");
                        }
                        rewritten = true;
                    } else if kind.as_deref() == Some("event_msg")
                        && payload.get("type").and_then(serde_json::Value::as_str)
                            == Some("thread_settings_applied")
                    {
                        if let Some(settings) = payload
                            .get_mut("thread_settings")
                            .and_then(serde_json::Value::as_object_mut)
                        {
                            if settings.contains_key("model_provider_id") {
                                settings.insert(
                                    "model_provider_id".to_owned(),
                                    serde_json::Value::String(target_provider.to_owned()),
                                );
                                rewritten = true;
                            }
                        }
                    }
                }
                if rewritten {
                    serde_json::to_writer(&mut *output, &parsed).map_err(io::Error::other)?;
                    output.write_all(eol)?;
                }
            }
        }
        if !rewritten {
            output.write_all(&line)?;
        }
    }
    Ok(())
}

fn rollout_recorded_provider(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    if reader.read_line(&mut line).ok()? == 0 {
        return None;
    }
    let parsed: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    if parsed.get("type").and_then(serde_json::Value::as_str) != Some("session_meta") {
        return None;
    }
    parsed
        .get("payload")?
        .get("model_provider")?
        .as_str()
        .map(str::to_owned)
}

// Sources are retained. A failed switch/persistence operation never consumes
// history; temp cleanup is scoped to this copy, never another thread's files.
fn copy_checked(
    source: &Path,
    destination: &Path,
    replace: bool,
    target_provider: Option<&str>,
) -> Result<(), String> {
    if source == destination && !(replace && target_provider.is_some()) {
        return Ok(());
    }
    let source_before = version(source)?;
    let destination_before = version(destination)?;
    let parent = destination
        .parent()
        .ok_or_else(|| failure("CODEX_SESSION_HISTORY_PATH_INVALID", "missing parent"))?;
    private_dir(parent)?;
    let temp = parent.join(format!(
        ".switch-{}-{}",
        std::process::id(),
        TEMP_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut output = options
            .open(&temp)
            .map_err(|e| failure("CODEX_SESSION_HISTORY_IO", e))?;
        let mut input = File::open(source).map_err(|e| failure("CODEX_SESSION_HISTORY_IO", e))?;
        if let Some(target) = target_provider {
            rewrite_rollout_stream(input, &mut output, target)
                .map_err(|e| failure("CODEX_SESSION_HISTORY_IO", e))?;
        } else {
            io::copy(&mut input, &mut output)
                .map_err(|e| failure("CODEX_SESSION_HISTORY_IO", e))?;
            drop(input);
        }
        output
            .sync_all()
            .map_err(|e| failure("CODEX_SESSION_HISTORY_IO", e))?;
        drop(output);
        if source_before.is_none()
            || source_before != version(source)?
            || destination_before != version(destination)?
        {
            return Err(failure(
                "CODEX_SESSION_ROUTE_SOURCE_CHANGED",
                "history changed during preparation",
            ));
        }
        if replace {
            fs::rename(&temp, destination).map_err(|e| failure("CODEX_SESSION_HISTORY_IO", e))?;
        } else {
            fs::hard_link(&temp, destination)
                .map_err(|e| failure("CODEX_SESSION_ROLLOUT_RACE", e))?;
        }
        #[cfg(unix)]
        File::open(parent)
            .and_then(|file| file.sync_all())
            .map_err(|e| failure("CODEX_SESSION_HISTORY_IO", e))?;
        Ok(())
    })();
    let _ = fs::remove_file(temp);
    result
}

fn normalize_managed_rollout_if_providerless(path: &Path) -> Result<bool, String> {
    if rollout_recorded_provider(path).as_deref() == Some(PROVIDERLESS_MODEL_PROVIDER) {
        copy_checked(path, path, true, Some(MANAGED_MODEL_PROVIDER))?;
        return Ok(true);
    }
    Ok(false)
}

fn check_canonical_ancestors(canonical: &Path) -> Result<(), String> {
    for path in canonical.ancestors().take(3) {
        if let Some(meta) = metadata(path)? {
            if !meta.is_dir() || meta.file_type().is_symlink() {
                return Err(failure(
                    "CODEX_SESSION_HISTORY_PATH_INVALID",
                    "canonical history must use real directories",
                ));
            }
        }
    }
    Ok(())
}

pub fn prepare(input: &Input) -> Result<Prepared, String> {
    let mut result = Prepared {
        probe_handled: crate::cli_capability::name_of(&input.cli) == "codex",
        native_session_exists: None,
        synchronized: false,
    };
    if !result.probe_handled || input.fresh {
        return Ok(result);
    }
    let Some(id) = input
        .native_session_id
        .as_deref()
        .filter(|id| !id.is_empty())
    else {
        return Ok(result);
    };
    identity(id)?;
    identity(&input.logical_session_id)?;
    let canonical = canonical_home(&input.home_dir, &input.logical_session_id).join("sessions");
    check_canonical_ancestors(&canonical)?;
    let global = input.home_dir.join(".codex/sessions");
    let managed = is_managed_provider(input.from_provider_id.as_deref());
    let to_managed = is_managed_provider(input.to_provider_id.as_deref());
    let mut inspected = 0;
    let mut source_root = if managed {
        canonical.clone()
    } else {
        global.clone()
    };
    let mut source = find(&source_root, id, &mut inspected)?;
    if managed && source.is_none() {
        let homes = input.home_dir.join(".multicc/codex-homes");
        let mut roots = vec![global.clone()];
        if let Some(meta) = metadata(&homes)? {
            if !meta.is_dir() || meta.file_type().is_symlink() {
                return Err(failure(
                    "CODEX_SESSION_HISTORY_PATH_INVALID",
                    "legacy homes must be a real directory",
                ));
            }
            for entry in fs::read_dir(&homes).map_err(|e| failure("CODEX_SESSION_HISTORY_IO", e))? {
                let entry = entry.map_err(|e| failure("CODEX_SESSION_HISTORY_IO", e))?;
                inspected += 1;
                if inspected > MAX_ENTRIES {
                    return Err(failure(
                        "CODEX_SESSION_ROLLOUT_SCAN_LIMIT",
                        "history scan limit exceeded",
                    ));
                }
                if entry
                    .file_type()
                    .map_err(|e| failure("CODEX_SESSION_HISTORY_IO", e))?
                    .is_dir()
                {
                    roots.push(entry.path().join("sessions"));
                }
            }
        }
        for root in roots {
            if let Some(file) = find(&root, id, &mut inspected)? {
                if source.is_some() {
                    return Err(failure(
                        "CODEX_SESSION_ROLLOUT_AMBIGUOUS",
                        "multiple legacy rollout sources",
                    ));
                }
                source = Some(file);
                source_root = root;
            }
        }
    }
    let Some(mut source) = source else {
        result.native_session_exists = Some(false);
        return Ok(result);
    };
    result.native_session_exists = Some(true);
    if managed && source_root != canonical {
        let destination = canonical.join(
            source
                .strip_prefix(&source_root)
                .map_err(|e| failure("CODEX_SESSION_HISTORY_PATH_INVALID", e))?,
        );
        let rewrite = (source_root == global).then_some(MANAGED_MODEL_PROVIDER);
        copy_checked(&source, &destination, false, rewrite)?;
        source = destination;
        source_root = canonical.clone();
        result.synchronized = true;
    }
    if managed != to_managed {
        let target_root = if to_managed { canonical } else { global };
        let relative = source
            .strip_prefix(&source_root)
            .map_err(|e| failure("CODEX_SESSION_HISTORY_PATH_INVALID", e))?;
        let destination =
            find(&target_root, id, &mut inspected)?.unwrap_or_else(|| target_root.join(relative));
        let target_provider = if to_managed {
            MANAGED_MODEL_PROVIDER
        } else {
            PROVIDERLESS_MODEL_PROVIDER
        };
        copy_checked(&source, &destination, true, Some(target_provider))?;
        result.synchronized = true;
    } else if to_managed && normalize_managed_rollout_if_providerless(&source)? {
        result.synchronized = true;
    }
    Ok(result)
}

/// Ensure a Codex rollout is present and provider-compatible in the concrete
/// target `CODEX_HOME` right before starting a turn (covers Auto Provider
/// switching and in-turn failover between `codex-official` and managed routes,
/// as well as healing sessions whose rollout was left in the other home).
/// Never invents or clears a thread id when no rollout exists anywhere on disk.
pub fn ensure_turn_rollout(
    home_dir: &Path,
    logical_session_id: &str,
    native_session_id: &str,
    to_managed: bool,
) -> Result<Prepared, String> {
    let mut result = Prepared {
        probe_handled: true,
        native_session_exists: None,
        synchronized: false,
    };
    if native_session_id.is_empty() {
        return Ok(result);
    }
    identity(native_session_id)?;
    identity(logical_session_id)?;
    let canonical = canonical_home(home_dir, logical_session_id).join("sessions");
    check_canonical_ancestors(&canonical)?;
    let global = home_dir.join(".codex/sessions");
    let mut inspected = 0;
    let in_canonical = find(&canonical, native_session_id, &mut inspected)?;
    let in_global = find(&global, native_session_id, &mut inspected)?;
    match (to_managed, in_canonical, in_global) {
        (true, Some(c), Some(g)) => {
            result.native_session_exists = Some(true);
            let c_mtime = version(&c)?.and_then(|v| v.modified);
            let g_mtime = version(&g)?.and_then(|v| v.modified);
            if matches!((g_mtime, c_mtime), (Some(gt), Some(ct)) if gt > ct) {
                copy_checked(&g, &c, true, Some(MANAGED_MODEL_PROVIDER))?;
                result.synchronized = true;
            } else if normalize_managed_rollout_if_providerless(&c)? {
                result.synchronized = true;
            }
            Ok(result)
        }
        (true, Some(c), None) => {
            result.native_session_exists = Some(true);
            if normalize_managed_rollout_if_providerless(&c)? {
                result.synchronized = true;
            }
            Ok(result)
        }
        (true, None, Some(g)) => {
            let relative = g
                .strip_prefix(&global)
                .map_err(|e| failure("CODEX_SESSION_HISTORY_PATH_INVALID", e))?;
            let destination = canonical.join(relative);
            copy_checked(&g, &destination, true, Some(MANAGED_MODEL_PROVIDER))?;
            result.native_session_exists = Some(true);
            result.synchronized = true;
            Ok(result)
        }
        (true, None, None) => prepare(&Input {
            cli: "codex".into(),
            logical_session_id: logical_session_id.into(),
            home_dir: home_dir.to_path_buf(),
            native_session_id: Some(native_session_id.into()),
            from_provider_id: Some("managed".into()),
            to_provider_id: Some("managed".into()),
            fresh: false,
        }),
        (false, Some(c), Some(g)) => {
            result.native_session_exists = Some(true);
            let c_mtime = version(&c)?.and_then(|v| v.modified);
            let g_mtime = version(&g)?.and_then(|v| v.modified);
            if matches!((c_mtime, g_mtime), (Some(ct), Some(gt)) if ct > gt) {
                copy_checked(&c, &g, true, Some(PROVIDERLESS_MODEL_PROVIDER))?;
                result.synchronized = true;
            }
            Ok(result)
        }
        (false, None, Some(_)) => {
            result.native_session_exists = Some(true);
            Ok(result)
        }
        (false, Some(c), None) => {
            let relative = c
                .strip_prefix(&canonical)
                .map_err(|e| failure("CODEX_SESSION_HISTORY_PATH_INVALID", e))?;
            let destination = global.join(relative);
            copy_checked(&c, &destination, true, Some(PROVIDERLESS_MODEL_PROVIDER))?;
            result.native_session_exists = Some(true);
            result.synchronized = true;
            Ok(result)
        }
        (false, None, None) => {
            result.native_session_exists = Some(false);
            Ok(result)
        }
    }
}

/// Locate the active Codex rollout JSONL file for a turn in either the managed
/// per-session `CODEX_HOME` (`managed == true`) or `~/.codex` (`managed == false`).
pub fn find_turn_rollout(
    home_dir: &Path,
    logical_session_id: &str,
    native_session_id: &str,
    managed: bool,
) -> Result<Option<PathBuf>, String> {
    if native_session_id.is_empty() {
        return Ok(None);
    }
    identity(native_session_id)?;
    identity(logical_session_id)?;
    let root = if managed {
        let canonical = canonical_home(home_dir, logical_session_id).join("sessions");
        check_canonical_ancestors(&canonical)?;
        canonical
    } else {
        home_dir.join(".codex/sessions")
    };
    let mut inspected = 0;
    find(&root, native_session_id, &mut inspected)
}

pub fn request(input: &str) -> Result<String, String> {
    let input: Input = crate::json_lenient::from_str(input).map_err(|e| e.to_string())?;
    serde_json::to_string(&prepare(&input)?).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "multicc-cli-route-{}-{}",
                std::process::id(),
                TEMP_ID.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn input(&self) -> Input {
            Input {
                cli: "codex".into(),
                logical_session_id: "task-1".into(),
                home_dir: self.0.clone(),
                native_session_id: Some("thread-1".into()),
                from_provider_id: Some("old-provider".into()),
                to_provider_id: Some("chosen-provider".into()),
                fresh: false,
            }
        }
        fn write(&self, root: &str, body: &str) -> PathBuf {
            let file = self
                .0
                .join(root)
                .join("sessions/2026/11/07/rollout-now-thread-1.jsonl");
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(&file, body).unwrap();
            file
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn missing_history_starts_fresh_without_attempting_migration_or_creating_stores() {
        let f = Fixture::new();
        for cli in ["codex", "codex-exp"] {
            let mut input = f.input();
            input.cli = cli.into();
            let prepared = prepare(&input).unwrap();
            assert_eq!(prepared.native_session_exists, Some(false));
            assert!(!prepared.synchronized);
            assert!(!f.0.join(".multicc").exists());
        }
    }

    #[test]
    fn a_unique_legacy_rollout_is_migrated_and_canonical_wins_on_later_switches() {
        let f = Fixture::new();
        let legacy = f.write(".multicc/codex-homes/old-provider", "original");
        let input = f.input();
        assert!(prepare(&input).unwrap().synchronized);
        let canonical =
            canonical_home(&f.0, "task-1").join("sessions/2026/11/07/rollout-now-thread-1.jsonl");
        assert_eq!(fs::read_to_string(&canonical).unwrap(), "original");
        assert_eq!(fs::read_to_string(legacy).unwrap(), "original");
        f.write(".codex", "another legacy copy");
        assert!(!prepare(&input).unwrap().synchronized);
        assert_eq!(fs::read_to_string(canonical).unwrap(), "original");
    }

    #[test]
    fn ambiguous_history_is_an_error_and_does_not_create_or_delete_any_rollout() {
        let f = Fixture::new();
        let a = f.write(".codex", "A");
        let b = f.write(".multicc/codex-homes/provider", "B");
        assert!(prepare(&f.input())
            .unwrap_err()
            .starts_with("CODEX_SESSION_ROLLOUT_AMBIGUOUS:"));
        assert_eq!(fs::read_to_string(a).unwrap(), "A");
        assert_eq!(fs::read_to_string(b).unwrap(), "B");
        assert!(!canonical_home(&f.0, "task-1").exists());
    }

    #[test]
    fn providerless_and_managed_routes_keep_the_newest_authoritative_copy() {
        let f = Fixture::new();
        let global = f.write(".codex", "providerless latest");
        let mut input = f.input();
        input.from_provider_id = None;
        assert!(prepare(&input).unwrap().synchronized);
        let canonical =
            canonical_home(&f.0, "task-1").join("sessions/2026/11/07/rollout-now-thread-1.jsonl");
        assert_eq!(
            fs::read_to_string(&canonical).unwrap(),
            "providerless latest"
        );
        fs::write(&canonical, "managed latest").unwrap();
        input.from_provider_id = Some("managed".into());
        input.to_provider_id = None;
        assert!(prepare(&input).unwrap().synchronized);
        assert_eq!(fs::read_to_string(global).unwrap(), "managed latest");
        assert_eq!(fs::read_to_string(canonical).unwrap(), "managed latest");
    }

    #[test]
    fn non_codex_and_explicit_fresh_switches_do_not_inspect_history() {
        let f = Fixture::new();
        let mut input = f.input();
        fs::write(f.0.join(".multicc"), "not a directory").unwrap();
        input.fresh = true;
        assert_eq!(prepare(&input).unwrap().native_session_exists, None);
        input.fresh = false;
        input.cli = "claude-exp".into();
        assert!(!prepare(&input).unwrap().probe_handled);
    }

    #[test]
    fn invalid_ids_and_non_directory_roots_are_never_reported_as_missing() {
        let f = Fixture::new();
        let mut input = f.input();
        input.native_session_id = Some("../outside".into());
        assert!(prepare(&input)
            .unwrap_err()
            .starts_with("CODEX_SESSION_IDENTITY_INVALID:"));
        input.native_session_id = Some("thread-1".into());
        fs::create_dir_all(f.0.join(".codex")).unwrap();
        fs::write(f.0.join(".codex/sessions"), "not a directory").unwrap();
        assert!(prepare(&input)
            .unwrap_err()
            .starts_with("CODEX_SESSION_HISTORY_PATH_INVALID:"));
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_canonical_roots_fail_closed_and_copies_are_private() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let f = Fixture::new();
        f.write(".codex", "history");
        prepare(&f.input()).unwrap();
        let home = canonical_home(&f.0, "task-1");
        let file = home.join("sessions/2026/11/07/rollout-now-thread-1.jsonl");
        assert_eq!(
            fs::metadata(file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(&home).unwrap().permissions().mode() & 0o777,
            0o700
        );
        fs::remove_dir_all(&home).unwrap();
        symlink(f.0.join(".codex"), home).unwrap();
        assert!(prepare(&f.input())
            .unwrap_err()
            .starts_with("CODEX_SESSION_HISTORY_PATH_INVALID:"));
    }

    #[test]
    fn canonical_names_match_the_host_hash_and_prefix_contract() {
        let f = Fixture::new();
        assert!(canonical_home(&f.0, "task-1").ends_with("task-1-7afaa346b4bf92bf9dc2"));
    }

    #[test]
    fn profile_synchronization_reports_missing_history_instead_of_failing() {
        let f = Fixture::new();
        let raw = serde_json::json!({
            "cli": "codex",
            "logicalSessionId": "task-1",
            "homeDir": f.0,
            "nativeSessionId": "thread-missing",
            "fromProviderId": "codex-official",
            "toProviderId": "chosen-provider",
            "synchronizeProfile": true,
        })
        .to_string();
        let out: serde_json::Value = serde_json::from_str(&request(&raw).unwrap()).unwrap();
        assert_eq!(out["nativeSessionExists"], serde_json::Value::Bool(false));
        assert_eq!(out["synchronized"], serde_json::Value::Bool(false));
    }

    #[test]
    fn codex_official_is_providerless_and_rewrites_rollout_model_provider_both_ways() {
        assert!(!is_managed_provider(None));
        assert!(!is_managed_provider(Some("")));
        assert!(!is_managed_provider(Some("_default_")));
        assert!(!is_managed_provider(Some("codex-official")));
        assert!(is_managed_provider(Some("managed-1")));

        let f = Fixture::new();
        let official_rollout = concat!(
            r#"{"timestamp":"2026-12-12T11:51:32.021Z","ordinal":0,"type":"session_meta","payload":{"account_scoped":true,"creator_user_id":"user-1","creator_account_id":"acct-1","id":"thread-1","model_provider":"openai"}}"#,
            "\n",
            r#"{"timestamp":"2026-12-12T11:51:51.783Z","ordinal":1,"type":"event_msg","payload":{"type":"thread_settings_applied","thread_id":"thread-1","thread_settings":{"model":"gpt-6.3-astra","model_provider_id":"openai"}}}"#,
            "\n",
        );
        let global = f.write(".codex", official_rollout);
        let mut input = f.input();
        input.from_provider_id = Some("codex-official".into());
        input.to_provider_id = Some("managed-1".into());
        let prepared = prepare(&input).unwrap();
        assert_eq!(prepared.native_session_exists, Some(true));
        assert!(prepared.synchronized);

        let canonical =
            canonical_home(&f.0, "task-1").join("sessions/2026/11/07/rollout-now-thread-1.jsonl");
        let managed_lines: Vec<serde_json::Value> = fs::read_to_string(&canonical)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(
            managed_lines[0]["payload"]["model_provider"],
            "multicc_native"
        );
        assert!(managed_lines[0]["payload"].get("creator_user_id").is_none());
        assert!(managed_lines[0]["payload"]
            .get("creator_account_id")
            .is_none());
        assert_eq!(
            managed_lines[1]["payload"]["thread_settings"]["model_provider_id"],
            "multicc_native"
        );
        // Source file in ~/.codex stays intact.
        assert_eq!(fs::read_to_string(&global).unwrap(), official_rollout);

        // Switch back from managed -> codex-official rewrites destination to openai.
        input.from_provider_id = Some("managed-1".into());
        input.to_provider_id = Some("codex-official".into());
        let back = prepare(&input).unwrap();
        assert_eq!(back.native_session_exists, Some(true));
        assert!(back.synchronized);
        let back_lines: Vec<serde_json::Value> = fs::read_to_string(&global)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(back_lines[0]["payload"]["model_provider"], "openai");
        assert_eq!(
            back_lines[1]["payload"]["thread_settings"]["model_provider_id"],
            "openai"
        );
    }

    #[test]
    fn ensure_turn_rollout_syncs_across_homes_and_heals_providerless_canonical() {
        let f = Fixture::new();
        // Absent everywhere leaves disk untouched.
        let absent = ensure_turn_rollout(&f.0, "task-1", "thread-1", true).unwrap();
        assert_eq!(absent.native_session_exists, Some(false));
        assert!(!absent.synchronized);
        assert!(!f.0.join(".multicc").exists());

        // Present only in ~/.codex -> copied and rewritten for managed turn.
        let official_rollout = concat!(
            r#"{"type":"session_meta","payload":{"id":"thread-1","model_provider":"openai"}}"#,
            "\n"
        );
        let global = f.write(".codex", official_rollout);
        let synced = ensure_turn_rollout(&f.0, "task-1", "thread-1", true).unwrap();
        assert_eq!(synced.native_session_exists, Some(true));
        assert!(synced.synchronized);
        let canonical =
            canonical_home(&f.0, "task-1").join("sessions/2026/11/07/rollout-now-thread-1.jsonl");
        let meta: serde_json::Value =
            serde_json::from_str(fs::read_to_string(&canonical).unwrap().trim()).unwrap();
        assert_eq!(meta["payload"]["model_provider"], "multicc_native");

        // Un-rewritten openai rollout sitting inside canonical heals in-place.
        fs::write(&canonical, official_rollout).unwrap();
        let healed = ensure_turn_rollout(&f.0, "task-1", "thread-1", true).unwrap();
        assert!(healed.synchronized);
        let meta: serde_json::Value =
            serde_json::from_str(fs::read_to_string(&canonical).unwrap().trim()).unwrap();
        assert_eq!(meta["payload"]["model_provider"], "multicc_native");

        // Present only in canonical -> copied and rewritten for providerless turn.
        fs::remove_file(&global).unwrap();
        let to_official = ensure_turn_rollout(&f.0, "task-1", "thread-1", false).unwrap();
        assert_eq!(to_official.native_session_exists, Some(true));
        assert!(to_official.synchronized);
        let global_meta: serde_json::Value =
            serde_json::from_str(fs::read_to_string(&global).unwrap().trim()).unwrap();
        assert_eq!(global_meta["payload"]["model_provider"], "openai");
    }
}
