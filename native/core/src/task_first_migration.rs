//! Pure-Rust task-first migration planner, steady-state signature hasher, and
//! memoization state machine.
//!
//! Moves migration eligibility rules, known/indexed/deleted lookup indexes, and
//! steady-state cache invalidation out of V8 `Map`/`Set` objects into
//! `multicc_core` so both `multicc-addon` and `multicc-gateway` share one
//! deterministic implementation with zero V8 container allocations on the hot path.

use std::collections::{HashMap, HashSet};

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

#[derive(Clone, Copy, Debug)]
pub struct FnvHasher {
    hash: u64,
}

impl Default for FnvHasher {
    fn default() -> Self {
        Self::new()
    }
}

impl FnvHasher {
    pub fn new() -> Self {
        Self { hash: FNV_OFFSET }
    }

    pub fn write_bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.hash ^= u64::from(b);
            self.hash = self.hash.wrapping_mul(FNV_PRIME);
        }
    }

    pub fn write_undefined(&mut self) {
        self.write_bytes(&[0, 0xff]);
    }

    pub fn write_null(&mut self) {
        self.write_bytes(&[1, 0xff]);
    }

    pub fn write_bool_tag(&mut self, value: bool) {
        self.write_bytes(&[2, if value { 1 } else { 0 }, 0xff]);
    }

    pub fn write_flag(&mut self, value: bool) {
        self.write_bytes(&[if value { 1 } else { 0 }, 0xff]);
    }

    pub fn write_number(&mut self, value: f64) {
        self.write_bytes(&[3]);
        self.write_bytes(&value.to_le_bytes());
        self.write_bytes(&[0xff]);
    }

    pub fn write_str_bytes(&mut self, bytes: &[u8]) {
        self.write_bytes(&[4]);
        self.write_bytes(&(bytes.len() as u64).to_le_bytes());
        self.write_bytes(bytes);
        self.write_bytes(&[0xff]);
    }

    pub fn write_other_str(&mut self, text: &str) {
        self.write_bytes(&[5]);
        self.write_bytes(&(text.len() as u64).to_le_bytes());
        self.write_bytes(text.as_bytes());
        self.write_bytes(&[0xff]);
    }

    pub fn finish(&self) -> u64 {
        self.hash
    }
}

/// Deterministic signature builder for `migrateTaskSessions` steady-state
/// short-circuiting. Covers:
/// - `store.epoch(['task', 'task-first:indexed'])`
/// - `board.revision` and `board.deletedTaskIds`
/// - `directories` presence map
/// - every migration-relevant field of `records`
#[derive(Clone, Debug)]
pub struct MigrationSignatureBuilder {
    store_epoch: String,
    board_hash: FnvHasher,
    deleted_count: u64,
    dir_hash: FnvHasher,
    dir_count: u64,
    rec_hash: FnvHasher,
    rec_count: u64,
}

impl MigrationSignatureBuilder {
    pub fn new(store_epoch: String) -> Self {
        Self {
            store_epoch,
            board_hash: FnvHasher::new(),
            deleted_count: 0,
            dir_hash: FnvHasher::new(),
            dir_count: 0,
            rec_hash: FnvHasher::new(),
            rec_count: 0,
        }
    }

    pub fn board_hasher(&mut self) -> &mut FnvHasher {
        &mut self.board_hash
    }

    pub fn note_deleted_id(&mut self) -> &mut FnvHasher {
        self.deleted_count += 1;
        &mut self.board_hash
    }

    pub fn note_directory(&mut self) -> &mut FnvHasher {
        self.dir_count += 1;
        &mut self.dir_hash
    }

    pub fn note_record(&mut self) -> &mut FnvHasher {
        self.rec_count += 1;
        &mut self.rec_hash
    }

    pub fn finish(self) -> String {
        format!(
            "{}|{:016x}:{}|{:016x}:{}|{:016x}:{}",
            self.store_epoch,
            self.board_hash.finish(),
            self.deleted_count,
            self.dir_hash.finish(),
            self.dir_count,
            self.rec_hash.finish(),
            self.rec_count
        )
    }
}

/// Steady-state memo holder for `migrateTaskSessions`. Only caches when the
/// run succeeded with zero errors AND the global signature stayed identical
/// before and after the async migration (preventing race-induced missed
/// migrations and preventing failed outcomes from sticking).
#[derive(Clone, Debug, Default)]
pub struct MigrationMemo<T> {
    entry: Option<(String, T)>,
}

impl<T> MigrationMemo<T> {
    pub fn new() -> Self {
        Self { entry: None }
    }

    pub fn get(&self, signature: &str) -> Option<&T> {
        self.entry
            .as_ref()
            .filter(|(sig, _)| sig == signature)
            .map(|(_, value)| value)
    }

    pub fn update_after_run(
        &mut self,
        before_sig: Option<&str>,
        after_sig: Option<&str>,
        ok: bool,
        errors_empty: bool,
        payload: Option<T>,
    ) {
        if ok && errors_empty {
            if let (Some(before), Some(after), Some(value)) = (before_sig, after_sig, payload) {
                if before == after {
                    self.entry = Some((after.to_string(), value));
                    return;
                }
            }
        }
        self.entry = None;
    }

    pub fn clear(&mut self) {
        self.entry = None;
    }
}

#[derive(Clone, Debug)]
pub struct KnownTaskMeta {
    pub id: String,
    pub task_first: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct RecordMigrationFields<'a> {
    pub id: Option<&'a str>,
    pub kind: Option<&'a str>,
    pub record_type: Option<&'a str>,
    pub task_bound_task_id: Option<&'a str>,
    pub task_execution_slot: bool,
    pub experimental_mode: bool,
}

/// Pure eligibility filter matching `task_first_adopt`:
/// only non-slot, non-experimental `chat` sessions whose `type` is neither
/// `"aux"` nor `"gateway"` can be adopted as task-first entries.
pub fn is_record_eligible(record: &RecordMigrationFields<'_>) -> bool {
    record.kind == Some("chat")
        && !record.task_execution_slot
        && !record.experimental_mode
        && !matches!(record.record_type, Some("aux" | "gateway"))
}

/// Pure-Rust index and decision engine for a single `migrateTaskSessions` run.
/// Replaces V8 `new Map()` (`known`) and `new Set()` (`indexed`, `deleted`).
#[derive(Debug, Default)]
pub struct TaskFirstPlanner {
    known_by_session: HashMap<String, KnownTaskMeta>,
    indexed: HashSet<String>,
    deleted: HashSet<String>,
    bulk_deleted: bool,
}

impl TaskFirstPlanner {
    pub fn new(bulk_deleted: bool) -> Self {
        Self {
            known_by_session: HashMap::new(),
            indexed: HashSet::new(),
            deleted: HashSet::new(),
            bulk_deleted,
        }
    }

    pub fn set_bulk_deleted(&mut self, bulk_deleted: bool) {
        self.bulk_deleted = bulk_deleted;
    }

    pub fn bulk_deleted(&self) -> bool {
        self.bulk_deleted
    }

    pub fn register_task(&mut self, id: String, session_id: Option<String>, task_first: bool) {
        if let Some(session_id) = session_id {
            self.known_by_session
                .insert(session_id, KnownTaskMeta { id, task_first });
        }
    }

    pub fn register_indexed(&mut self, task_id: String) {
        self.indexed.insert(task_id);
    }

    pub fn is_indexed(&self, task_id: &str) -> bool {
        self.indexed.contains(task_id)
    }

    pub fn add_deleted(&mut self, task_id: String) {
        self.deleted.insert(task_id);
    }

    pub fn is_deleted_bulk(&self, task_id: &str) -> bool {
        self.deleted.contains(task_id)
    }

    pub fn known_task(&self, session_id: &str) -> Option<&KnownTaskMeta> {
        self.known_by_session.get(session_id)
    }

    pub fn is_session_already_migrated(&self, session_id: &str) -> bool {
        self.known_by_session
            .get(session_id)
            .is_some_and(|meta| meta.task_first && self.indexed.contains(&meta.id))
    }

    pub fn is_task_already_promoted_and_indexed(&self, task_id: &str, task_first: bool) -> bool {
        task_first && self.indexed.contains(task_id)
    }

    pub fn should_index_after_promote(&self, was_promoted: bool, task_id: &str) -> bool {
        !was_promoted && !self.indexed.contains(task_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_changes_on_every_relevant_dimension_and_memo_rejects_unsteady_runs() {
        let build = |epoch: &str, del: &[&str], dir: bool, bound: Option<&str>| {
            let mut b = MigrationSignatureBuilder::new(epoch.to_string());
            b.board_hasher().write_number(1.0);
            for id in del {
                b.note_deleted_id().write_str_bytes(id.as_bytes());
            }
            let dh = b.note_directory();
            dh.write_str_bytes(b"d1");
            dh.write_flag(dir);
            let rh = b.note_record();
            rh.write_str_bytes(b"s1");
            rh.write_str_bytes(b"chat");
            rh.write_undefined();
            rh.write_str_bytes(b"d1");
            match bound {
                Some(id) => rh.write_str_bytes(id.as_bytes()),
                None => rh.write_undefined(),
            }
            rh.write_flag(false);
            rh.write_flag(false);
            b.finish()
        };

        let s1 = build("e1", &[], true, None);
        let s2 = build("e2", &[], true, None);
        let s3 = build("e1", &["tsk_1"], true, None);
        let s4 = build("e1", &[], false, None);
        let s5 = build("e1", &[], true, Some("tsk_a"));
        assert_ne!(s1, s2);
        assert_ne!(s1, s3);
        assert_ne!(s1, s4);
        assert_ne!(s1, s5);

        let mut memo = MigrationMemo::new();
        // Unsteady (before != after) must not cache.
        memo.update_after_run(Some(&s1), Some(&s2), true, true, Some("res"));
        assert_eq!(memo.get(&s2), None);
        // Error outcome must not cache.
        memo.update_after_run(Some(&s1), Some(&s1), false, false, Some("res"));
        assert_eq!(memo.get(&s1), None);
        // Steady + ok + zero errors caches.
        memo.update_after_run(Some(&s1), Some(&s1), true, true, Some("res"));
        assert_eq!(memo.get(&s1), Some(&"res"));
        assert_eq!(memo.get(&s5), None);
    }

    #[test]
    fn planner_filters_records_and_tracks_known_indexed_and_deleted() {
        let ok_rec = RecordMigrationFields {
            id: Some("s1"),
            kind: Some("chat"),
            record_type: Some("worker"),
            task_bound_task_id: None,
            task_execution_slot: false,
            experimental_mode: false,
        };
        assert!(is_record_eligible(&ok_rec));

        for ineligible in [
            RecordMigrationFields {
                kind: Some("terminal"),
                ..ok_rec
            },
            RecordMigrationFields {
                task_execution_slot: true,
                ..ok_rec
            },
            RecordMigrationFields {
                experimental_mode: true,
                ..ok_rec
            },
            RecordMigrationFields {
                record_type: Some("aux"),
                ..ok_rec
            },
            RecordMigrationFields {
                record_type: Some("gateway"),
                ..ok_rec
            },
        ] {
            assert!(!is_record_eligible(&ineligible));
        }

        let mut planner = TaskFirstPlanner::new(true);
        planner.register_task("tsk_1".into(), Some("s1".into()), true);
        planner.register_task("tsk_2".into(), Some("s2".into()), false);
        planner.register_indexed("tsk_1".into());
        planner.add_deleted("tsk_dead".into());

        assert!(planner.is_session_already_migrated("s1"));
        assert!(!planner.is_session_already_migrated("s2"));
        assert!(planner.is_deleted_bulk("tsk_dead"));
        assert!(planner.is_task_already_promoted_and_indexed("tsk_1", true));
        assert!(!planner.should_index_after_promote(true, "tsk_1"));
        assert!(planner.should_index_after_promote(false, "tsk_2"));
        planner.register_indexed("tsk_2".into());
        assert!(!planner.should_index_after_promote(false, "tsk_2"));
    }
}
