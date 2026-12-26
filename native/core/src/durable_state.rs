//! Existing StateStore envelope, legacy arrays and rolling-backup recovery.
//! Callers run this on an I/O worker and publish memory only after save succeeds.
use crate::js::{self, JsValue};
use fs2::FileExt;
use std::{
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
};

// Sessions writes (including directory cascades and journal replay) share the
// same advisory lock with the employee projection CAS.
pub(crate) struct SessionsLock(File);

impl Drop for SessionsLock {
    fn drop(&mut self) {
        // Closing alone may leave flock held by a child that inherited the open
        // description during a concurrent fork. Explicit unlock releases it for
        // all duplicated descriptors before the owner's guard goes away.
        let _ = FileExt::unlock(&self.0);
    }
}

pub(crate) fn sessions_lock(file: &Path) -> Result<SessionsLock, String> {
    if let Some(parent) = file.parent().filter(|p| !p.as_os_str().is_empty()) {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(crate::state_file::DIR_MODE);
        }
        builder
            .create(parent)
            .map_err(|_| "STATE_WRITE_FAILED: state lock directory".to_string())?;
    }
    let mut lock_name = file.as_os_str().to_os_string();
    lock_name.push(".lock");
    let mut options = OpenOptions::new();
    options.create(true).read(true).write(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(crate::state_file::FILE_MODE);
    }
    let lock = options
        .open(PathBuf::from(lock_name))
        .map_err(|_| "STATE_WRITE_FAILED: state lock".to_string())?;
    FileExt::try_lock_exclusive(&lock)
        .map_err(|_| "STATE_WRITE_CONFLICT: state lock busy".to_string())?;
    Ok(SessionsLock(lock))
}

/// Atomically compare the complete persisted sessions snapshot and save its
/// replacement. Comparing the complete snapshot prevents overwriting other
/// session updates when this owner has a stale in-memory table.
pub fn compare_and_save_sessions(
    file: &Path,
    before: &JsValue,
    after_compact: &str,
) -> Result<(), String> {
    compare_and_save_sessions_with(file, before, after_compact, |file, compact| {
        save_compact_with_unlocked(file, "sessions", 1, 3, Some(compact))
    })
}

fn compare_and_save_sessions_with(
    file: &Path,
    before: &JsValue,
    after_compact: &str,
    write: impl FnOnce(&Path, &str) -> Result<(), String>,
) -> Result<(), String> {
    let _lock = sessions_lock(file)?;
    let original = read(file).map_err(|e| format!("STATE_READ_FAILED: {}", e.code()))?;
    let current = original.clone().unwrap_or(JsValue::Array(vec![]));
    if &current != before {
        return Err("SESSION_REVISION_CONFLICT".into());
    }
    serde_json::from_str::<serde::de::IgnoredAny>(after_compact)
        .map_err(|_| "STATE_WRITE_FAILED: invalid session snapshot".to_string())?;
    if let Err(error) = write(file, after_compact) {
        let after = js::json_parse(after_compact)
            .map_err(|_| "STATE_WRITE_FAILED: invalid session snapshot".to_string())?;
        // A failure after rename leaves commit/durability uncertain. Do not
        // turn this into an ordinary pre-write failure or discard a journal.
        return match read(file) {
            Ok(value) if value == original => Err(error),
            Ok(value) if value.as_ref() == Some(&after) => {
                Err("SESSION_COMMIT_UNCERTAIN_AFTER".into())
            }
            _ => Err("SESSION_COMMIT_UNCERTAIN_CONFLICT".into()),
        };
    }
    Ok(())
}

fn backup(file: &Path, index: usize) -> PathBuf {
    let mut name = file.as_os_str().to_os_string();
    name.push(format!(".bak{index}"));
    name.into()
}

fn link_backup_atomic(source: &Path, destination: &Path) -> bool {
    let mut temp_name = destination.as_os_str().to_os_string();
    temp_name.push(format!(".lnk-{}", std::process::id()));
    let temp = PathBuf::from(temp_name);
    let _ = fs::remove_file(&temp);
    if fs::hard_link(source, &temp).is_ok() {
        if fs::rename(&temp, destination).is_ok() {
            return true;
        }
        let _ = fs::remove_file(&temp);
    }
    false
}

// Keep the primary in place until the new primary is atomically installed.
// Renaming it to bak1 first leaves an observable missing-file window.
fn rotate_backups(file: &Path, rotate: usize) {
    for index in (1..=rotate).rev() {
        let source = if index == 1 {
            file.to_path_buf()
        } else {
            backup(file, index - 1)
        };
        let destination = backup(file, index);
        if !source.exists() {
            continue;
        }
        let rotated = if index == 1 {
            link_backup_atomic(&source, &destination)
                || fs::read(&source).ok().is_some_and(|bytes| {
                    crate::state_file::write_bytes_atomic_traced(&destination, &bytes, 0o600, 0o700)
                        .is_ok()
                })
        } else {
            fs::rename(&source, &destination).is_ok()
        };
        if !rotated {
            // Rotation remains best effort; never log state-file contents.
            eprintln!("[multicc/state-store] backup rotation failed");
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if fs::set_permissions(&destination, fs::Permissions::from_mode(0o600)).is_err() {
                eprintln!("[multicc/state-store] backup permission update failed");
            }
        }
    }
}

/// Why a state file could not be read as payload. The caller owns the user
/// facing message because it knows the target path; this keeps the same
/// information the Node `CorruptedStateError` carried (`file`, `raw`).
#[derive(Clone, Debug)]
pub enum LoadFailure {
    Unreadable { detail: String },
    Corrupt { raw: String, detail: String },
    UnexpectedLegacyArray,
    MissingEnvelope,
}

impl LoadFailure {
    pub fn kind(&self) -> &'static str {
        match self {
            LoadFailure::Unreadable { .. } => "unreadable",
            LoadFailure::Corrupt { .. } => "corrupt",
            LoadFailure::UnexpectedLegacyArray => "legacy-array",
            LoadFailure::MissingEnvelope => "envelope",
        }
    }
    /// `raw.slice(0, 200)` for a parse failure.
    pub fn raw_excerpt(&self) -> Option<&str> {
        match self {
            LoadFailure::Corrupt { raw, .. } => Some(raw),
            _ => None,
        }
    }
    pub fn detail(&self) -> Option<&str> {
        match self {
            LoadFailure::Unreadable { detail } | LoadFailure::Corrupt { detail, .. } => {
                Some(detail)
            }
            LoadFailure::MissingEnvelope | LoadFailure::UnexpectedLegacyArray => None,
        }
    }
    pub fn code(&self) -> &'static str {
        match self {
            LoadFailure::Unreadable { .. } => "STATE_UNREADABLE: unreadable state file",
            LoadFailure::Corrupt { .. } => "STATE_CORRUPTED: corrupt state JSON",
            LoadFailure::UnexpectedLegacyArray => "STATE_CORRUPTED: unexpected bare-array shape",
            LoadFailure::MissingEnvelope => "STATE_CORRUPTED: state envelope missing",
        }
    }
}

/// One successful primary/backup read.
pub struct Loaded {
    pub value: Option<JsValue>,
    /// The backup path that supplied the value, when the primary was damaged.
    pub recovered_from: Option<PathBuf>,
}

pub const SCHEMA_KEY: &str = "__multiccSchema";
pub const DEFAULT_BACKUPS: usize = 3;

#[derive(Debug, PartialEq)]
pub struct Document {
    pub data: JsValue,
    pub envelope: JsValue,
    pub recovered_from: Option<PathBuf>,
}

/// File-backed StateStore for a Rust domain. Its on-disk format is shared with
/// the compatibility runtime and with the state transaction journal.
pub struct Store {
    pub file: PathBuf,
    pub kind: String,
    pub schema_version: u32,
    pub legacy_is_array: bool,
    pub rotate: usize,
}

impl Store {
    pub fn new(file: impl Into<PathBuf>, kind: impl Into<String>) -> Self {
        Self {
            file: file.into(),
            kind: kind.into(),
            schema_version: 1,
            legacy_is_array: true,
            rotate: DEFAULT_BACKUPS,
        }
    }

    pub fn load(&self) -> Result<Option<Document>, LoadFailure> {
        read_document(&self.file, self.legacy_is_array)
    }

    pub fn recover_from_backup(&self) -> Option<Document> {
        recover_document(&self.file, self.legacy_is_array, self.rotate)
    }

    pub fn load_or_recover(&self) -> Result<Option<Document>, LoadFailure> {
        self.load()
            .or_else(|error| self.recover_from_backup().map(Some).ok_or(error))
    }

    pub fn save(&self, value: &JsValue) -> Result<(), String> {
        let data = js::json_stringify(value).ok_or("STATE_WRITE_FAILED: missing JSON payload")?;
        save_compact_with(
            &self.file,
            &self.kind,
            self.schema_version,
            self.rotate,
            Some(&data),
        )
    }
}

/// The body of one state file: a legacy bare array or the `data` field of the
/// `{ "__multiccSchema": …, data }` envelope.
pub fn read(file: &Path) -> Result<Option<JsValue>, LoadFailure> {
    read_document(file, true).map(|loaded| loaded.map(|doc| doc.data))
}

pub fn read_document(file: &Path, legacy_is_array: bool) -> Result<Option<Document>, LoadFailure> {
    let bytes = match fs::read(file) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(LoadFailure::Unreadable {
                detail: error.to_string(),
            })
        }
    };
    let text = String::from_utf8_lossy(&bytes);
    let value = match js::json_parse(&text) {
        Ok(value) => value,
        Err(error) => {
            return Err(LoadFailure::Corrupt {
                raw: text.chars().take(200).collect(),
                detail: error.to_string(),
            })
        }
    };
    let (data, envelope) = if matches!(value, JsValue::Array(_)) {
        if !legacy_is_array {
            return Err(LoadFailure::UnexpectedLegacyArray);
        }
        (
            value,
            JsValue::object(vec![
                ("kind", "legacy-array".into()),
                ("version", 0.0.into()),
            ]),
        )
    } else {
        let JsValue::Object(mut fields) = value else {
            return Err(LoadFailure::MissingEnvelope);
        };
        let data = fields.iter().position(|(key, _)| key == "data");
        let schema = fields
            .iter()
            .position(|(key, value)| key == SCHEMA_KEY && js::truthy(value));
        let (Some(data), Some(schema)) = (data, schema) else {
            return Err(LoadFailure::MissingEnvelope);
        };
        let envelope = std::mem::replace(&mut fields[schema].1, JsValue::Undefined);
        (fields.swap_remove(data).1, envelope)
    };
    Ok(Some(Document {
        data,
        envelope,
        recovered_from: None,
    }))
}

fn recover_document(file: &Path, legacy_is_array: bool, rotate: usize) -> Option<Document> {
    for index in 1..=rotate {
        let path = backup(file, index);
        if let Ok(Some(mut doc)) = read_document(&path, legacy_is_array) {
            doc.recovered_from = Some(path);
            return Some(doc);
        }
    }
    None
}

/// Missing primary is empty, as in StateStore. Backup recovery occurs only
/// when the primary exists but is unreadable/corrupt, in most-recent order.
pub fn load_or_recover_report(file: &Path) -> Result<Loaded, LoadFailure> {
    match read(file) {
        Ok(value) => Ok(Loaded {
            value,
            recovered_from: None,
        }),
        Err(failure) => recover_document(file, true, DEFAULT_BACKUPS)
            .map(|doc| Loaded {
                value: Some(doc.data),
                recovered_from: doc.recovered_from,
            })
            .ok_or(failure),
    }
}

pub fn load_or_recover(file: &Path) -> Result<Option<JsValue>, String> {
    load_or_recover_report(file)
        .map(|loaded| loaded.value)
        .map_err(|failure| failure.code().to_string())
}

// Pretty-print the canonical lossless JSON without decoding strings/numbers
// through serde_json. Lone UTF-16 surrogates and unknown fields survive saves.
pub(crate) fn pretty(value: &JsValue) -> String {
    pretty_compact(&js::json_stringify(value).expect("JSON payload"))
}

/// `JSON.stringify(value, null, 2)` applied to an already-serialized compact
/// document. Only whitespace outside string literals changes, so a payload that
/// was serialized by the host engine stays byte-identical while the envelope
/// stays native.
const INDENT_SPACES: &str = "                                                                ";

#[inline]
fn push_indent(output: &mut String, depth: usize) {
    let spaces = depth * 2;
    if spaces <= INDENT_SPACES.len() {
        output.push_str(&INDENT_SPACES[..spaces]);
    } else {
        for _ in 0..depth {
            output.push_str("  ");
        }
    }
}

pub(crate) fn pretty_compact(compact: &str) -> String {
    let bytes = compact.as_bytes();
    let mut output = String::with_capacity(compact.len() + compact.len() / 4);
    let (mut depth, mut quoted, mut escaped) = (0, false, false);
    for (offset, ch) in compact.char_indices() {
        if quoted {
            output.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                quoted = false;
            }
            continue;
        }
        match ch {
            '"' => {
                quoted = true;
                output.push(ch);
            }
            '{' | '[' => {
                output.push(ch);
                depth += 1;
                if !matches!(bytes.get(offset + 1), Some(b'}' | b']')) {
                    output.push('\n');
                    push_indent(&mut output, depth);
                }
            }
            '}' | ']' => {
                depth -= 1;
                if offset > 0 && !matches!(bytes.get(offset - 1), Some(b'{' | b'[')) {
                    output.push('\n');
                    push_indent(&mut output, depth);
                }
                output.push(ch);
            }
            ',' => {
                output.push_str(",\n");
                push_indent(&mut output, depth);
            }
            ':' => output.push_str(": "),
            _ => output.push(ch),
        }
    }
    output
}

fn envelope(kind: &str, version: u32, data: Option<&str>) -> String {
    let timestamp = js::json_quote_str(&crate::session_records::iso_timestamp_now());
    let head = format!(
        "{{\"__multiccSchema\":{{\"kind\":{},\"version\":{version},\"writtenAt\":{}}}}}",
        js::json_quote_str(kind),
        timestamp,
    );
    match data {
        // `JSON.stringify({ …, data: undefined })` drops the key entirely.
        None => head,
        Some(data) => {
            let mut out = head;
            out.pop(); // trailing `}`
            out.push_str(",\"data\":");
            out.push_str(data);
            out.push('}');
            out
        }
    }
}

pub fn save(file: &Path, kind: &str, data: &JsValue) -> Result<(), String> {
    let compact = js::json_stringify(data).ok_or("STATE_WRITE_FAILED: missing JSON payload")?;
    save_compact(file, kind, &compact)
}

/// Same file and envelope as [`save`], but the `data` document is already
/// serialized by the host engine. This keeps every JS formatting decision
/// (`-0`, lone surrogates, key order) byte-exact while Rust still owns the
/// envelope, rollback rotation and fsync.
pub fn save_compact(file: &Path, kind: &str, data: &str) -> Result<(), String> {
    save_compact_with(file, kind, 1, 3, Some(data))
}

/// General form used by the cross-file journal: the transaction journal keeps
/// no rolling backups (each name is single-use) and may describe a payload that
/// is absent (a journal file entry without `payload`).
pub fn save_compact_with(
    file: &Path,
    kind: &str,
    version: u32,
    rotate: usize,
    data: Option<&str>,
) -> Result<(), String> {
    let _lock = if matches!(kind, "sessions" | "directories") {
        Some(sessions_lock(file)?)
    } else {
        None
    };
    save_compact_with_unlocked(file, kind, version, rotate, data)
}

pub(crate) fn save_compact_with_unlocked(
    file: &Path,
    kind: &str,
    version: u32,
    rotate: usize,
    data: Option<&str>,
) -> Result<(), String> {
    write_compact_unlocked(file, kind, version, rotate, data)
        .map_err(|_| "STATE_WRITE_FAILED: state write failed".into())
}

const COMPACT_WRITE_THRESHOLD_BYTES: usize = 64 * 1024;

pub(crate) fn write_compact_unlocked(
    file: &Path,
    kind: &str,
    version: u32,
    rotate: usize,
    data: Option<&str>,
) -> Result<(), crate::state_file::WriteFailure> {
    let compact = envelope(kind, version, data);
    let owned_pretty;
    let payload = if kind == "sessions" || compact.len() > COMPACT_WRITE_THRESHOLD_BYTES {
        compact.as_bytes()
    } else {
        owned_pretty = pretty_compact(&compact);
        owned_pretty.as_bytes()
    };
    crate::state_file::write_bytes_atomic_with(
        file,
        payload,
        crate::state_file::AtomicWriteOptions::default(),
        || {
            rotate_backups(file, rotate);
            Ok(())
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[cfg(unix)]
    #[test]
    fn session_lock_releases_even_if_forked_child_still_has_descriptor() {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "multicc-session-lock-fork-{}-{unique}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("sessions.json");
        let guard = sessions_lock(&file).unwrap();
        assert!(
            sessions_lock(&file).is_err(),
            "active owner must exclude a second lock"
        );
        let mut pipe = [0; 2];
        assert_eq!(unsafe { libc::pipe(pipe.as_mut_ptr()) }, 0);
        let child = unsafe { libc::fork() };
        assert!(child >= 0);
        if child == 0 {
            // Only async-signal-safe syscalls after fork in the child.
            unsafe {
                libc::close(pipe[1]);
                let mut byte = 0u8;
                libc::read(pipe[0], (&mut byte as *mut u8).cast(), 1);
                libc::_exit(0);
            }
        }
        unsafe {
            libc::close(pipe[0]);
        }
        drop(guard);
        // The child remains alive and retains its inherited file descriptor.
        let next = sessions_lock(&file);
        unsafe {
            libc::write(pipe[1], b"x".as_ptr().cast(), 1);
            libc::close(pipe[1]);
            libc::waitpid(child, std::ptr::null_mut(), 0);
        }
        assert!(
            next.is_ok(),
            "owner drop must explicitly release an inherited flock"
        );
        drop(next);
        assert!(sessions_lock(&file).is_ok());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sessions_compare_and_save_rejects_stale_snapshots() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "multicc-session-cas-{}-{unique}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("sessions.json");
        let old = js::json_parse(r#"[{"id":"one","version":0}]"#).unwrap();
        let other = js::json_parse(r#"[{"id":"one","version":1},{"id":"two"}]"#).unwrap();
        save(&file, "sessions", &old).unwrap();
        save(&file, "sessions", &other).unwrap();
        assert!(
            compare_and_save_sessions(&file, &old, r#"[{"id":"one","version":2}]"#)
                .unwrap_err()
                .contains("SESSION_REVISION_CONFLICT")
        );
        assert_eq!(load_or_recover(&file).unwrap(), Some(other.clone()));
        compare_and_save_sessions(&file, &other, r#"[{"id":"one","version":2},{"id":"two"}]"#)
            .unwrap();
        assert_eq!(
            load_or_recover(&file).unwrap(),
            Some(js::json_parse(r#"[{"id":"one","version":2},{"id":"two"}]"#).unwrap())
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sessions_cas_write_failure_distinguishes_before_after_and_other_values() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "multicc-session-cas-failure-{}-{unique}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("sessions.json");
        let before = js::json_parse(r#"[{"id":"one","version":0}]"#).unwrap();
        let after = r#"[{"id":"one","version":1}]"#;
        save(&file, "sessions", &before).unwrap();
        assert_eq!(
            compare_and_save_sessions_with(&file, &before, after, |_, _| Err(
                "injected_before_rename".into()
            ))
            .unwrap_err(),
            "injected_before_rename"
        );
        assert_eq!(read(&file).unwrap(), Some(before.clone()));
        assert_eq!(
            compare_and_save_sessions_with(&file, &before, after, |file, payload| {
                save_compact_with_unlocked(file, "sessions", 1, 3, Some(payload))?;
                Err("injected_post_rename".into())
            })
            .unwrap_err(),
            "SESSION_COMMIT_UNCERTAIN_AFTER"
        );
        assert_eq!(read(&file).unwrap(), Some(js::json_parse(after).unwrap()));
        save(&file, "sessions", &before).unwrap();
        assert_eq!(
            compare_and_save_sessions_with(&file, &before, after, |file, _| {
                save_compact_with_unlocked(
                    file,
                    "sessions",
                    1,
                    3,
                    Some(r#"[{"id":"different"}]"#),
                )?;
                Err("injected_other_value".into())
            })
            .unwrap_err(),
            "SESSION_COMMIT_UNCERTAIN_CONFLICT"
        );
        assert_eq!(
            read(&file).unwrap(),
            Some(js::json_parse(r#"[{"id":"different"}]"#).unwrap())
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rotation_keeps_primary_readable_and_preserves_backup_order() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "multicc-state-rotation-{}-{unique}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("sessions.json");
        fs::write(&file, b"current").unwrap();
        fs::write(backup(&file, 1), b"previous").unwrap();
        fs::write(backup(&file, 2), b"older").unwrap();

        rotate_backups(&file, 3);

        assert_eq!(fs::read(&file).unwrap(), b"current");
        assert_eq!(fs::read(backup(&file, 1)).unwrap(), b"current");
        assert_eq!(fs::read(backup(&file, 2)).unwrap(), b"previous");
        assert_eq!(fs::read(backup(&file, 3)).unwrap(), b"older");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sessions_write_compact_while_small_config_stays_pretty() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "multicc-state-compact-{}-{unique}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();

        let sessions_file = dir.join("sessions.json");
        save_compact(&sessions_file, "sessions", r#"[{"id":"s1","label":"a"}]"#).unwrap();
        let sessions_raw = fs::read_to_string(&sessions_file).unwrap();
        assert!(
            !sessions_raw.contains('\n'),
            "sessions.json should be written compactly without newlines"
        );
        let parsed = load_or_recover(&sessions_file).unwrap().unwrap();
        assert!(matches!(parsed, JsValue::Array(ref rows) if rows.len() == 1));

        let small_file = dir.join("directories.json");
        save_compact(&small_file, "directories", r#"[{"id":"d1"}]"#).unwrap();
        let small_raw = fs::read_to_string(&small_file).unwrap();
        assert!(
            small_raw.contains('\n'),
            "small state files should remain pretty-printed"
        );

        let _ = fs::remove_dir_all(dir);
    }
}
