//! Opt-in session-file coordination primitives. Existing session writers and
//! legacy journals are not routed here; callers must coordinate *all* writers
//! and outstanding journals before relying on this for a public operation.
use crate::{
    durable_state,
    js::{self, JsValue},
};
use sha2::{Digest, Sha256};
use std::path::Path;

const CONFLICT: &str = "SESSION_SNAPSHOT_CONFLICT";
const INVALID: &str = "SESSION_JOURNAL_INVALID";

#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    /// A missing file is distinct from a persisted empty array.
    pub payload: Option<JsValue>,
    pub fingerprint: String,
}

/// The new, explicitly versioned journal format. It must not be confused with
/// legacy state-tx journals, which do not carry a checked before image.
#[derive(Clone, Debug, PartialEq)]
pub struct Transition {
    pub before: String,
    pub after: String,
    pub payload: JsValue,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recovery {
    Applied,
    AlreadyApplied,
}

fn fingerprint(payload: Option<&JsValue>) -> Result<String, String> {
    let mut hash = Sha256::new();
    match payload {
        None => hash.update(b"missing\0"),
        Some(value) => {
            hash.update(b"present\0");
            hash.update(
                js::json_stringify(value)
                    .ok_or("SESSION_SNAPSHOT_INVALID")?
                    .as_bytes(),
            );
        }
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn read_locked(file: &Path) -> Result<Snapshot, String> {
    // Never silently recover from an older backup inside a CAS: doing so could
    // replace an unreadable newer primary with stale data.
    let payload = durable_state::read(file)
        .map_err(|e| format!("SESSION_SNAPSHOT_READ_FAILED: {}", e.code()))?;
    if payload
        .as_ref()
        .is_some_and(|v| !matches!(v, JsValue::Array(_)))
    {
        return Err("SESSION_SNAPSHOT_INVALID".into());
    }
    Ok(Snapshot {
        fingerprint: fingerprint(payload.as_ref())?,
        payload,
    })
}

fn valid_fingerprint(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn plan_locked(
    file: &Path,
    expected: &str,
    change: impl FnOnce(&mut JsValue) -> Result<(), String>,
) -> Result<Transition, String> {
    let current = read_locked(file)?;
    if !valid_fingerprint(expected) || current.fingerprint != expected {
        return Err(CONFLICT.into());
    }
    let mut payload = current.payload.unwrap_or(JsValue::Array(vec![]));
    change(&mut payload)?;
    if !matches!(payload, JsValue::Array(_)) {
        return Err("SESSION_SNAPSHOT_INVALID".into());
    }
    Ok(Transition {
        before: current.fingerprint,
        after: fingerprint(Some(&payload))?,
        payload,
    })
}

fn validate(transition: &Transition) -> Result<(), String> {
    if !valid_fingerprint(&transition.before)
        || !valid_fingerprint(&transition.after)
        || !matches!(transition.payload, JsValue::Array(_))
        || fingerprint(Some(&transition.payload))? != transition.after
    {
        return Err(INVALID.into());
    }
    Ok(())
}

fn apply_locked(file: &Path, transition: &Transition) -> Result<Recovery, String> {
    apply_locked_with(file, transition, |file, compact| {
        durable_state::save_compact_with_unlocked(file, "sessions", 1, 3, Some(compact))
    })
}

fn apply_locked_with(
    file: &Path,
    transition: &Transition,
    write: impl FnOnce(&Path, &str) -> Result<(), String>,
) -> Result<Recovery, String> {
    validate(transition)?;
    let current = read_locked(file)?;
    if current.fingerprint == transition.after {
        return Ok(Recovery::AlreadyApplied);
    }
    if current.fingerprint != transition.before {
        return Err(CONFLICT.into());
    }
    let compact = js::json_stringify(&transition.payload).ok_or(INVALID)?;
    if let Err(error) = write(file, &compact) {
        // chmod/fsync may fail after atomic rename. Never describe that as a
        // rollback: callers must retain the journal and reconcile by readback.
        return match read_locked(file) {
            Ok(after) if after.fingerprint == transition.before => Err(error),
            Ok(after) if after.fingerprint == transition.after => {
                Err("SESSION_SNAPSHOT_COMMIT_UNCERTAIN_AFTER".into())
            }
            _ => Err("SESSION_SNAPSHOT_COMMIT_UNCERTAIN_CONFLICT".into()),
        };
    }
    Ok(Recovery::Applied)
}

/// Read under the same lock used for compare/write.
pub fn snapshot(file: &Path) -> Result<Snapshot, String> {
    let _guard = durable_state::sessions_lock(file)?;
    read_locked(file)
}

/// Execute an optimistic read/change/write while continuously holding the lock.
/// For crash recovery callers must first persist a prepared transition; an
/// uncertain post-rename failure must be resolved by reading the durable file.
pub fn transact(
    file: &Path,
    expected: &str,
    change: impl FnOnce(&mut JsValue) -> Result<(), String>,
) -> Result<Transition, String> {
    let _guard = durable_state::sessions_lock(file)?;
    let transition = plan_locked(file, expected, change)?;
    apply_locked(file, &transition)?;
    Ok(transition)
}

/// Create a transition for a caller-owned durable journal. A subsequent apply
/// rechecks the preimage under lock; planning alone does not reserve the file.
pub fn prepare(
    file: &Path,
    expected: &str,
    change: impl FnOnce(&mut JsValue) -> Result<(), String>,
) -> Result<Transition, String> {
    let _guard = durable_state::sessions_lock(file)?;
    plan_locked(file, expected, change)
}

/// Apply or replay a checked transition. A conflicting current file is left
/// untouched and the caller must retain its journal and block dependent work.
pub fn recover(file: &Path, transition: &Transition) -> Result<Recovery, String> {
    let _guard = durable_state::sessions_lock(file)?;
    apply_locked(file, transition)
}

impl Transition {
    pub fn encode(&self) -> Result<String, String> {
        validate(self)?;
        Ok(format!(
            "{{\"version\":1,\"before\":{},\"after\":{},\"payload\":{}}}",
            js::json_quote_str(&self.before),
            js::json_quote_str(&self.after),
            js::json_stringify(&self.payload).ok_or(INVALID)?
        ))
    }

    pub fn decode(encoded: &str) -> Result<Self, String> {
        let value = js::json_parse(encoded).map_err(|_| INVALID.to_string())?;
        if value.get("version") != Some(&JsValue::Number(1.0)) {
            return Err(INVALID.into());
        }
        let read_string = |name| match value.get(name) {
            Some(JsValue::String(s)) => Ok(s.to_string_lossy()),
            _ => Err(INVALID.to_string()),
        };
        let transition = Self {
            before: read_string("before")?,
            after: read_string("after")?,
            payload: value.get("payload").cloned().ok_or(INVALID)?,
        };
        validate(&transition)?;
        Ok(transition)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        sync::{
            atomic::{AtomicU64, Ordering},
            Arc, Barrier,
        },
        thread,
        time::{SystemTime, UNIX_EPOCH},
    };

    struct Fixture(std::path::PathBuf);
    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = std::env::temp_dir().join(format!(
                "multicc-session-coordinator-{}-{nonce}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn file(&self) -> std::path::PathBuf {
            self.0.join("sessions.json")
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn row(id: &str) -> JsValue {
        JsValue::object(vec![("id", JsValue::string(id))])
    }
    fn add(id: &str) -> impl FnOnce(&mut JsValue) -> Result<(), String> + '_ {
        move |v| match v {
            JsValue::Array(rows) => {
                rows.push(row(id));
                Ok(())
            }
            _ => Err("not an array".into()),
        }
    }

    #[test]
    fn missing_and_empty_have_distinct_versions_and_stale_writes_fail() {
        let f = Fixture::new();
        let file = f.file();
        let missing = snapshot(&file).unwrap();
        assert!(missing.payload.is_none());
        let created = transact(&file, &missing.fingerprint, |_| Ok(())).unwrap();
        let empty = snapshot(&file).unwrap();
        assert_ne!(missing.fingerprint, empty.fingerprint);
        assert_eq!(created.after, empty.fingerprint);
        assert_eq!(
            transact(&file, &missing.fingerprint, add("stale")).unwrap_err(),
            CONFLICT
        );
        assert_eq!(snapshot(&file).unwrap(), empty);
    }

    #[test]
    fn failed_mutation_and_invalid_payload_leave_file_unchanged() {
        let f = Fixture::new();
        let file = f.file();
        let first = snapshot(&file).unwrap();
        transact(&file, &first.fingerprint, add("one")).unwrap();
        let before = snapshot(&file).unwrap();
        assert_eq!(
            transact(&file, &before.fingerprint, |v| {
                *v = JsValue::Null;
                Err("injected".into())
            })
            .unwrap_err(),
            "injected"
        );
        assert!(transact(&file, &before.fingerprint, |v| {
            *v = JsValue::Null;
            Ok(())
        })
        .is_err());
        assert_eq!(snapshot(&file).unwrap(), before);
    }

    #[test]
    fn journal_before_after_roundtrips_recovers_idempotently_and_rejects_conflict() {
        let f = Fixture::new();
        let file = f.file();
        let initial = snapshot(&file).unwrap();
        let pending = prepare(&file, &initial.fingerprint, add("one")).unwrap();
        assert_eq!(
            snapshot(&file).unwrap(),
            initial,
            "preparation must not write"
        );
        let decoded = Transition::decode(&pending.encode().unwrap()).unwrap();
        assert_eq!(decoded, pending);
        assert_eq!(recover(&file, &decoded).unwrap(), Recovery::Applied);
        assert_eq!(recover(&file, &decoded).unwrap(), Recovery::AlreadyApplied);
        let newer = snapshot(&file).unwrap();
        transact(&file, &newer.fingerprint, add("two")).unwrap();
        let stable = snapshot(&file).unwrap();
        assert_eq!(recover(&file, &decoded).unwrap_err(), CONFLICT);
        assert_eq!(snapshot(&file).unwrap(), stable);
    }

    #[test]
    fn invalid_or_legacy_journal_and_corrupt_file_fail_closed() {
        let f = Fixture::new();
        let file = f.file();
        assert_eq!(Transition::decode(r#"{"files":[]}"#).unwrap_err(), INVALID);
        let initial = snapshot(&file).unwrap();
        let mut transition = prepare(&file, &initial.fingerprint, add("one")).unwrap();
        transition.payload = JsValue::Array(vec![row("tampered")]);
        assert_eq!(recover(&file, &transition).unwrap_err(), INVALID);
        assert!(!file.exists());
        fs::write(&file, "not json").unwrap();
        assert!(snapshot(&file)
            .unwrap_err()
            .starts_with("SESSION_SNAPSHOT_READ_FAILED"));
        assert!(recover(&file, &transition).is_err());
        assert_eq!(fs::read_to_string(file).unwrap(), "not json");
    }

    #[test]
    fn write_errors_distinguish_unchanged_file_and_uncertain_post_rename() {
        let f = Fixture::new();
        let file = f.file();
        let initial = snapshot(&file).unwrap();
        let transition = prepare(&file, &initial.fingerprint, add("one")).unwrap();
        {
            let _guard = durable_state::sessions_lock(&file).unwrap();
            assert_eq!(
                apply_locked_with(&file, &transition, |_, _| Err("before rename".into()))
                    .unwrap_err(),
                "before rename"
            );
            assert_eq!(read_locked(&file).unwrap(), initial);
            assert_eq!(
                apply_locked_with(&file, &transition, |file, compact| {
                    durable_state::save_compact_with_unlocked(
                        file,
                        "sessions",
                        1,
                        3,
                        Some(compact),
                    )?;
                    Err("directory fsync failed".into())
                })
                .unwrap_err(),
                "SESSION_SNAPSHOT_COMMIT_UNCERTAIN_AFTER"
            );
        }
        assert_eq!(
            recover(&file, &transition).unwrap(),
            Recovery::AlreadyApplied
        );
        let after = snapshot(&file).unwrap();
        let next = prepare(&file, &after.fingerprint, add("two")).unwrap();
        {
            let _guard = durable_state::sessions_lock(&file).unwrap();
            assert_eq!(
                apply_locked_with(&file, &next, |file, _| {
                    durable_state::save_compact_with_unlocked(
                        file,
                        "sessions",
                        1,
                        3,
                        Some(r#"[{"id":"third"}]"#),
                    )?;
                    Err("unexpected state".into())
                })
                .unwrap_err(),
                "SESSION_SNAPSHOT_COMMIT_UNCERTAIN_CONFLICT"
            );
        }
        assert_eq!(recover(&file, &next).unwrap_err(), CONFLICT);
    }

    #[test]
    fn concurrent_writers_cannot_both_commit_the_same_before_image() {
        let f = Fixture::new();
        let file = f.file();
        let before = snapshot(&file).unwrap().fingerprint;
        let barrier = Arc::new(Barrier::new(3));
        let workers: Vec<_> = ["one", "two"]
            .into_iter()
            .map(|id| {
                let file = file.clone();
                let before = before.clone();
                let barrier = barrier.clone();
                thread::spawn(move || {
                    barrier.wait();
                    transact(&file, &before, add(id))
                })
            })
            .collect();
        barrier.wait();
        let results: Vec<_> = workers.into_iter().map(|w| w.join().unwrap()).collect();
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
        assert!(results
            .iter()
            .filter_map(|r| r.as_ref().err())
            .all(|e| e == CONFLICT || e.starts_with("STATE_WRITE_CONFLICT")));
        assert!(
            matches!(snapshot(&file).unwrap().payload, Some(JsValue::Array(rows)) if rows.len() == 1)
        );
    }
}
