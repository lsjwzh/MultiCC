//! The cross-file state journal (`src/state/tx.js` before this module).
//!
//! One JSON entry per transaction captures the intended final payload of every
//! state file involved. Writing it first and deleting it only after every file
//! is durable is what makes a directory delete (directories.json + sessions.json)
//! recoverable from a crash between the two writes. The entry and the applied
//! files use the normal StateStore envelope; the entry itself never rotates
//! backups because each journal name is single-use.
use crate::{
    durable_state,
    js::{self, JsString, JsValue},
    state_file,
};
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

/// `crypto.randomBytes(8).toString('hex')`.
pub fn new_tx_id() -> Result<String, String> {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).map_err(|_| "STATE_TX_ENTROPY: random source unavailable")?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// `Date.now()` (milliseconds). The host `now` port can override it.
pub fn now_millis() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as f64)
        .unwrap_or(0.0)
}

/// `path.join(journalDir, `tx-${id}.json`)`.
pub fn journal_file(journal_dir: &Path, id: &str) -> PathBuf {
    journal_dir.join(format!("tx-{id}.json"))
}

/// `^tx-.+\.json$`.
pub fn is_journal_name(name: &str) -> bool {
    name.strip_prefix("tx-")
        .and_then(|rest| rest.strip_suffix(".json"))
        .is_some_and(|middle| !middle.is_empty())
}

pub struct JournalFile {
    pub path: PathBuf,
    /// Serialized payload. `None` is a journal file entry without `payload`
    /// (`JSON.stringify` would drop the key).
    pub payload: Option<String>,
    pub kind: String,
    pub version: u32,
    pub rotate: usize,
}

pub struct JournalEntry {
    pub id: String,
    pub kind: String,
    /// Already in `String(ts)` form so the entry documents JS number
    /// formatting without another JSON bridge.
    pub ts: String,
    pub files: Vec<JournalFile>,
}

/// The compact `{ id, kind, ts, files }` document stored in the journal
/// envelope. Keys are emitted in the same order the Node literal used.
pub fn encode(entry: &JournalEntry) -> String {
    let mut out = String::with_capacity(256 + entry.files.len() * 128);
    out.push_str("{\"id\":");
    out.push_str(&js::json_quote_str(&entry.id));
    out.push_str(",\"kind\":");
    out.push_str(&js::json_quote_str(&entry.kind));
    out.push_str(",\"ts\":");
    out.push_str(&entry.ts);
    out.push_str(",\"files\":[");
    for (index, file) in entry.files.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str("{\"path\":");
        out.push_str(&js::json_quote_str(&file.path.to_string_lossy()));
        if let Some(payload) = &file.payload {
            out.push_str(",\"payload\":");
            out.push_str(payload);
        }
        out.push_str(",\"kind\":");
        out.push_str(&js::json_quote_str(&file.kind));
        out.push_str(",\"schemaVersion\":");
        out.push_str(&file.version.to_string());
        if file.rotate != durable_state::DEFAULT_BACKUPS {
            out.push_str(",\"rotate\":");
            out.push_str(&file.rotate.to_string());
        }
        out.push('}');
    }
    out.push_str("]}");
    out
}

fn string_field(value: &JsValue, key: &str) -> Option<String> {
    match value.get(key) {
        Some(JsValue::String(text)) => Some(text.to_string_lossy()),
        _ => None,
    }
}

fn number_field(value: &JsValue, key: &str) -> Option<f64> {
    match value.get(key) {
        Some(JsValue::Number(number)) if number.is_finite() => Some(*number),
        _ => None,
    }
}

/// Decode one parsed journal envelope payload. Every failure is an apply
/// failure, which the boot replayer moves aside (same as the Node code).
pub fn decode(value: &JsValue) -> Result<JournalEntry, String> {
    let files = match value.get("files") {
        Some(JsValue::Array(files)) => files,
        _ => return Err("[state-tx] malformed journal entry".into()),
    };
    let mut decoded = Vec::with_capacity(files.len());
    for file in files {
        let Some(path) = string_field(file, "path").filter(|path| !path.is_empty()) else {
            return Err("[state-tx] journal file entry missing path".into());
        };
        let payload = file.get("payload").and_then(js::json_stringify);
        let kind = string_field(file, "kind")
            .filter(|kind| !kind.is_empty())
            .unwrap_or_else(|| "unknown".into());
        let version = number_field(file, "schemaVersion")
            .map(|value| value.max(0.0) as u32)
            .unwrap_or(1);
        let rotate = number_field(file, "rotate")
            .map(|value| value.max(0.0) as usize)
            .unwrap_or(3);
        decoded.push(JournalFile {
            path: PathBuf::from(path),
            payload,
            kind,
            version,
            rotate,
        });
    }
    Ok(JournalEntry {
        id: string_field(value, "id").unwrap_or_default(),
        kind: string_field(value, "kind").unwrap_or_default(),
        ts: number_field(value, "ts").map_or_else(|| "0".into(), js::number_to_string),
        files: decoded,
    })
}

/// Write one journal file entry atomically with its recorded rotation and
/// schema version.
pub fn apply_file(file: &JournalFile) -> Result<(), String> {
    durable_state::save_compact_with(
        &file.path,
        &file.kind,
        file.version,
        file.rotate,
        file.payload.as_deref(),
    )
}

pub(crate) fn write_journal(journal_dir: &Path, entry: &JournalEntry) -> Result<PathBuf, String> {
    let path = journal_file(journal_dir, &entry.id);
    durable_state::save_compact_with(&path, "state-tx-journal", 1, 0, Some(&encode(entry)))?;
    // The first transaction can create .journal. Make its own entry durable
    // in the data root before replacing any primary.
    state_file::sync_parent(journal_dir)
        .map_err(|error| format!("[state-tx] sync journal directory: {error}"))?;
    Ok(path)
}

pub(crate) fn finish_journal(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("[state-tx] remove journal: {error}")),
    }
    state_file::sync_parent(path)
        .map_err(|error| format!("[state-tx] sync journal removal: {error}"))
}

#[derive(Default)]
pub struct ReplayReport {
    pub replayed: u32,
    pub skipped: u32,
    pub crashed: bool,
    pub messages: Vec<String>,
}

/// Replay before loading the live tables. The interruption port is used by
/// the crash harness to leave a partially applied entry for the next boot.
pub fn replay_journals(
    journal_dir: &Path,
    mut interrupt_after: impl FnMut(usize) -> bool,
) -> ReplayReport {
    let mut report = ReplayReport::default();
    let Ok(entries) = fs::read_dir(journal_dir) else {
        return report;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !is_journal_name(&name) {
            continue;
        }
        let full = journal_dir.join(&name);
        let parsed = match durable_state::read(&full) {
            Ok(Some(value)) => value,
            Ok(None) => continue,
            Err(failure) => {
                report.skipped += 1;
                report.messages.push(format!(
                    "[state-tx] skipping unreadable journal {name}: {}",
                    failure.code()
                ));
                move_aside(&full);
                continue;
            }
        };
        match replay_entry(&parsed, &mut interrupt_after) {
            Ok(true) => {
                report.crashed = true;
                break;
            }
            Ok(false) => {
                let _ = fs::remove_file(&full);
                report.replayed += 1;
                report
                    .messages
                    .push(format!("[state-tx] replayed journal {name}"));
            }
            Err(error) => {
                report.skipped += 1;
                report
                    .messages
                    .push(format!("[state-tx] apply failed for {name}: {error}"));
                move_aside(&full);
            }
        }
    }
    report
}

fn replay_entry(
    parsed: &JsValue,
    interrupt_after: &mut impl FnMut(usize) -> bool,
) -> Result<bool, String> {
    for (index, file) in decode(parsed)?.files.iter().enumerate() {
        apply_file(file)?;
        if interrupt_after(index + 1) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Best-effort `broken/<name>.<Date.now()>` move for an unusable journal.
pub fn move_aside(file: &Path) {
    let _ = quarantine(file);
}

pub(crate) fn quarantine(file: &Path) -> Result<(), String> {
    fn failure(error: io::Error) -> String {
        format!("[state-tx] quarantine journal: {error}")
    }
    let Some(parent) = file.parent() else {
        return Err("[state-tx] journal parent is missing".into());
    };
    let broken = parent.join("broken");
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(state_file::DIR_MODE);
    }
    builder.create(&broken).map_err(failure)?;
    let Some(name) = file.file_name() else {
        return Err("[state-tx] journal name is missing".into());
    };
    let mut name = name.to_os_string();
    name.push(format!(".{}", now_millis() as u64));
    let destination = broken.join(name);
    fs::rename(file, &destination).map_err(failure)?;
    state_file::sync_parent(&destination).map_err(failure)?;
    state_file::sync_parent(file).map_err(failure)
}

/// `JsString` helper kept here so callers do not re-implement the comparison.
pub fn same_name(name: &JsString, expected: &str) -> bool {
    name == expected
}
