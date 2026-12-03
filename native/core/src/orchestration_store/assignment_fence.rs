//! Experimental, internal queue freeze for employee reassignment.
//!
//! A database freeze alone does not prove that a legacy launcher has stopped
//! after a delivery. The caller must independently fence ingress and prove all
//! old writers/launchers and receipts quiescent before changing identity. Do
//! not expose this as a production assignment API by itself.
#![allow(dead_code)]

use super::{err, Result};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

const TABLE: &str = "CREATE TABLE IF NOT EXISTS orchestration_assignment_fences (
    session_id TEXT PRIMARY KEY, token TEXT NOT NULL, created_at INTEGER NOT NULL
) WITHOUT ROWID";

// The generic draft path, native fast paths and recovery all write these same
// tables. SQLite triggers cover those paths in the same transaction as their
// mutation, including an UPSERT's INSERT arm. Restrict both OLD and NEW session
// for UPDATE so changing session_id cannot move work across a fence.
const TRIGGERS: &[(&str, &str)] = &[
    ("assignment_outbox_insert", "BEFORE INSERT ON orchestration_outbox WHEN EXISTS (SELECT 1 FROM orchestration_assignment_fences WHERE session_id=NEW.session_id) BEGIN SELECT RAISE(ABORT,'ASSIGNMENT_FENCED'); END"),
    ("assignment_outbox_update", "BEFORE UPDATE ON orchestration_outbox WHEN EXISTS (SELECT 1 FROM orchestration_assignment_fences WHERE session_id IN (OLD.session_id,NEW.session_id)) BEGIN SELECT RAISE(ABORT,'ASSIGNMENT_FENCED'); END"),
    ("assignment_outbox_delete", "BEFORE DELETE ON orchestration_outbox WHEN EXISTS (SELECT 1 FROM orchestration_assignment_fences WHERE session_id=OLD.session_id) BEGIN SELECT RAISE(ABORT,'ASSIGNMENT_FENCED'); END"),
    ("assignment_schedule_insert", "BEFORE INSERT ON orchestration_session_schedules WHEN EXISTS (SELECT 1 FROM orchestration_assignment_fences WHERE session_id=NEW.session_id) BEGIN SELECT RAISE(ABORT,'ASSIGNMENT_FENCED'); END"),
    ("assignment_schedule_update", "BEFORE UPDATE ON orchestration_session_schedules WHEN EXISTS (SELECT 1 FROM orchestration_assignment_fences WHERE session_id IN (OLD.session_id,NEW.session_id)) BEGIN SELECT RAISE(ABORT,'ASSIGNMENT_FENCED'); END"),
    ("assignment_schedule_delete", "BEFORE DELETE ON orchestration_session_schedules WHEN EXISTS (SELECT 1 FROM orchestration_assignment_fences WHERE session_id=OLD.session_id) BEGIN SELECT RAISE(ABORT,'ASSIGNMENT_FENCED'); END"),
    ("assignment_work_insert", "BEFORE INSERT ON orchestration_session_work_state WHEN EXISTS (SELECT 1 FROM orchestration_assignment_fences WHERE session_id=NEW.session_id) BEGIN SELECT RAISE(ABORT,'ASSIGNMENT_FENCED'); END"),
    ("assignment_work_update", "BEFORE UPDATE ON orchestration_session_work_state WHEN EXISTS (SELECT 1 FROM orchestration_assignment_fences WHERE session_id IN (OLD.session_id,NEW.session_id)) BEGIN SELECT RAISE(ABORT,'ASSIGNMENT_FENCED'); END"),
    ("assignment_work_delete", "BEFORE DELETE ON orchestration_session_work_state WHEN EXISTS (SELECT 1 FROM orchestration_assignment_fences WHERE session_id=OLD.session_id) BEGIN SELECT RAISE(ABORT,'ASSIGNMENT_FENCED'); END"),
    ("assignment_handoff_insert", "BEFORE INSERT ON orchestration_handoff_fences WHEN EXISTS (SELECT 1 FROM orchestration_assignment_fences WHERE session_id=NEW.session_id) BEGIN SELECT RAISE(ABORT,'ASSIGNMENT_FENCED'); END"),
    ("assignment_handoff_update", "BEFORE UPDATE ON orchestration_handoff_fences WHEN EXISTS (SELECT 1 FROM orchestration_assignment_fences WHERE session_id IN (OLD.session_id,NEW.session_id)) BEGIN SELECT RAISE(ABORT,'ASSIGNMENT_FENCED'); END"),
    ("assignment_handoff_delete", "BEFORE DELETE ON orchestration_handoff_fences WHEN EXISTS (SELECT 1 FROM orchestration_assignment_fences WHERE session_id=OLD.session_id) BEGIN SELECT RAISE(ABORT,'ASSIGNMENT_FENCED'); END"),
];

fn identity(s: &str) -> Result<()> {
    if s.is_empty() || s.len() > 512 || s.contains('\0') {
        return Err("assignment_invalid_identity".into());
    }
    Ok(())
}

fn normalized(s: &str) -> String {
    s.trim_end_matches(';')
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

/// Explicit setup only. Trigger definitions are checked, not silently trusted
/// if another version has already installed incompatible definitions.
fn initialize(db: &Connection) -> Result<()> {
    db.execute_batch("SAVEPOINT assignment_fence_initialize")
        .map_err(err)?;
    let result = (|| -> Result<()> {
        // A legacy database may not yet have this optional table. Install its
        // schema before our triggers so later handoff initialization cannot
        // create an unguarded reservation behind an existing assignment fence.
        super::schedule_handoff::initialize(db)?;
        let handoff: String = db.query_row("SELECT sql FROM sqlite_master WHERE type='table' AND name='orchestration_handoff_fences'", [], |r| r.get(0)).map_err(err)?;
        let expected_handoff = "CREATE TABLE orchestration_handoff_fences(
            entry_id TEXT PRIMARY KEY, session_id TEXT NOT NULL, token_hash TEXT,
            launcher_id TEXT, state TEXT NOT NULL, receipt_id TEXT, updated_at INTEGER NOT NULL
        ) WITHOUT ROWID";
        if normalized(&handoff) != normalized(expected_handoff) {
            return Err("assignment_handoff_schema_invalid".into());
        }
        db.execute_batch(TABLE).map_err(err)?;
        let actual: String = db.query_row("SELECT sql FROM sqlite_master WHERE type='table' AND name='orchestration_assignment_fences'", [], |r| r.get(0)).map_err(err)?;
        let expected = TABLE.replace(" IF NOT EXISTS", "");
        if normalized(&actual) != normalized(&expected) {
            return Err("assignment_fence_schema_invalid".into());
        }
        for (name, definition) in TRIGGERS {
            db.execute_batch(&format!(
                "CREATE TRIGGER IF NOT EXISTS {name} {definition};"
            ))
            .map_err(err)?;
            let actual: String = db
                .query_row(
                    "SELECT sql FROM sqlite_master WHERE type='trigger' AND name=?1",
                    [name],
                    |r| r.get(0),
                )
                .map_err(err)?;
            if normalized(&actual) != normalized(&format!("CREATE TRIGGER {name} {definition}")) {
                return Err("assignment_fence_trigger_invalid".into());
            }
        }
        Ok(())
    })();
    if let Err(error) = result {
        let _ = db.execute_batch(
            "ROLLBACK TO assignment_fence_initialize; RELEASE assignment_fence_initialize",
        );
        return Err(error);
    }
    db.execute_batch("RELEASE assignment_fence_initialize")
        .map_err(err)
}

/// Insert the freeze only under the same write lock that proves durable queue
/// and scheduler emptiness. Unknown/missing state and *all* leased rows fail
/// closed, regardless of lease expiry. Same-token retry resumes after a crash.
pub(super) fn acquire(db: &mut Connection, session: &str, token: &str, at: i64) -> Result<()> {
    identity(session)?;
    identity(token)?;
    if at < 0 {
        return Err("assignment_invalid_clock".into());
    }
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(err)?;
    // Schema creation and verification must occur under the same writer lock
    // as the empty-state check and the fence insert.
    initialize(&tx)?;
    let existing: Option<String> = tx
        .query_row(
            "SELECT token FROM orchestration_assignment_fences WHERE session_id=?1",
            [session],
            |r| r.get(0),
        )
        .optional()
        .map_err(err)?;
    if let Some(existing) = existing {
        return if existing == token {
            Ok(())
        } else {
            Err("assignment_fence_conflict".into())
        };
    }
    let schedule: Option<(Option<String>, String)> = tx
        .query_row(
            "SELECT state,data_json FROM orchestration_session_schedules WHERE session_id=?1",
            [session],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(err)?;
    let Some((Some(state), raw)) = schedule else {
        return Err("assignment_schedule_unknown".into());
    };
    let schedule: serde_json::Value =
        serde_json::from_str(&raw).map_err(|_| "assignment_schedule_unknown")?;
    if state != "idle"
        || schedule.get("state").and_then(|v| v.as_str()) != Some("idle")
        || schedule.get("sessionId").and_then(|v| v.as_str()) != Some(session)
        || !schedule.get("active").is_some_and(|v| v.is_null())
    {
        return Err("assignment_schedule_busy".into());
    }
    let work: Option<(String,String)> = tx.query_row("SELECT pending_question_json,active_turn_json FROM orchestration_session_work_state WHERE session_id=?1", [session], |r| Ok((r.get(0)?,r.get(1)?))).optional().map_err(err)?;
    let Some((question, active)) = work else {
        return Err("assignment_work_state_unknown".into());
    };
    if serde_json::from_str::<serde_json::Value>(&question).ok() != Some(serde_json::Value::Null)
        || serde_json::from_str::<serde_json::Value>(&active).ok() != Some(serde_json::Value::Null)
    {
        return Err("assignment_work_state_busy".into());
    }
    let queued: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM orchestration_outbox WHERE session_id=?1 AND (state IS NULL OR state NOT IN ('delivered','cancelled'))) ", [session], |r| r.get(0)).map_err(err)?;
    if queued {
        return Err("assignment_outbox_busy".into());
    }
    let has_handoff: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='orchestration_handoff_fences')", [], |r| r.get(0)).map_err(err)?;
    if has_handoff {
        let unfinished: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM orchestration_handoff_fences WHERE session_id=?1 AND state NOT IN ('delivered','cancelled'))", [session], |r| r.get(0)).map_err(err)?;
        if unfinished {
            return Err("assignment_handoff_busy".into());
        }
    }
    tx.execute("INSERT INTO orchestration_assignment_fences(session_id,token,created_at) VALUES (?1,?2,?3)", params![session,token,at]).map_err(err)?;
    tx.commit().map_err(err)
}

/// Only the coordinator holding the durable token may unfreeze, after it has
/// proved or recovered all cross-store writes. Never expires on a timer.
pub(super) fn release(db: &mut Connection, session: &str, token: &str) -> Result<()> {
    identity(session)?;
    identity(token)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(err)?;
    initialize(&tx)?;
    let changed = tx
        .execute(
            "DELETE FROM orchestration_assignment_fences WHERE session_id=?1 AND token=?2",
            params![session, token],
        )
        .map_err(err)?;
    if changed != 1 {
        return Err("assignment_fence_mismatch".into());
    }
    tx.commit().map_err(err)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(super::super::schema::SQL).unwrap();
        db.execute_batch("CREATE TABLE orchestration_session_work_state(session_id TEXT PRIMARY KEY,version INTEGER NOT NULL,pending_question_json TEXT NOT NULL,active_turn_json TEXT NOT NULL,category_json TEXT NOT NULL) WITHOUT ROWID; INSERT INTO orchestration_session_work_state VALUES('s',1,'null','null','null'); INSERT INTO orchestration_session_schedules(session_id,data_json,state) VALUES('s','{\"sessionId\":\"s\",\"state\":\"idle\",\"active\":null}','idle');").unwrap();
        db
    }

    #[test]
    fn refuses_unknown_active_and_expired_leases() {
        let mut db = db();
        db.execute("INSERT INTO orchestration_outbox(id,data_json,session_id,state,sequence,leased_until) VALUES('old','{}','s','leased',1,1)", []).unwrap();
        assert_eq!(
            acquire(&mut db, "s", "token", 99).unwrap_err(),
            "assignment_outbox_busy"
        );
        db.execute("DELETE FROM orchestration_outbox WHERE id='old'", [])
            .unwrap();
        db.execute("UPDATE orchestration_session_work_state SET active_turn_json='{}' WHERE session_id='s'", []).unwrap();
        assert_eq!(
            acquire(&mut db, "s", "token", 99).unwrap_err(),
            "assignment_work_state_busy"
        );
        db.execute("UPDATE orchestration_session_work_state SET active_turn_json='null' WHERE session_id='s'", []).unwrap();
        db.execute(
            "DELETE FROM orchestration_session_schedules WHERE session_id='s'",
            [],
        )
        .unwrap();
        assert_eq!(
            acquire(&mut db, "s", "token", 99).unwrap_err(),
            "assignment_schedule_unknown"
        );
    }

    #[test]
    fn unfinished_handoff_blocks_freeze_even_after_lease_expiration() {
        let mut db = db();
        super::super::schedule_handoff::initialize(&db).unwrap();
        db.execute("INSERT INTO orchestration_handoff_fences(entry_id,session_id,state,updated_at) VALUES('h','s','launch_reserved',1)", []).unwrap();
        assert_eq!(
            acquire(&mut db, "s", "token", 999999).unwrap_err(),
            "assignment_handoff_busy"
        );
    }

    #[test]
    fn incompatible_handoff_schema_fails_closed_and_rolls_back_initialization() {
        let mut db = db();
        db.execute_batch("CREATE TABLE orchestration_handoff_fences(entry_id TEXT PRIMARY KEY,session_id TEXT NOT NULL,token_hash TEXT,launcher_id TEXT,state TEXT NOT NULL,receipt_id TEXT,updated_at TEXT NOT NULL) WITHOUT ROWID;").unwrap();
        assert_eq!(
            acquire(&mut db, "s", "token", 1).unwrap_err(),
            "assignment_handoff_schema_invalid"
        );
        let count: i64 = db.query_row("SELECT count(*) FROM sqlite_master WHERE name='orchestration_assignment_fences' OR name='orchestration_handoff_outbox_insert'", [], |r| r.get(0)).unwrap();
        assert_eq!(count, 0, "failed setup must roll back all DDL");
    }

    #[test]
    fn fence_blocks_all_sql_write_paths_and_requires_token() {
        let mut db = db();
        acquire(&mut db, "s", "token", 1).unwrap();
        acquire(&mut db, "s", "token", 999999).unwrap();
        assert_eq!(
            acquire(&mut db, "s", "other", 2).unwrap_err(),
            "assignment_fence_conflict"
        );
        assert!(db.execute("INSERT INTO orchestration_outbox(id,data_json,session_id,state,sequence) VALUES('x','{}','s','pending',1)", []).is_err());
        db.execute("INSERT INTO orchestration_outbox(id,data_json,session_id,state,sequence) VALUES('other','{}','other','pending',2)", []).unwrap();
        assert!(db
            .execute(
                "UPDATE orchestration_outbox SET session_id='s' WHERE id='other'",
                []
            )
            .is_err());
        assert!(db.execute("INSERT INTO orchestration_handoff_fences(entry_id,session_id,state,updated_at) VALUES('h','s','launch_reserved',1)", []).is_err());
        assert!(db
            .execute(
                "UPDATE orchestration_session_schedules SET state='running' WHERE session_id='s'",
                []
            )
            .is_err());
        assert!(db.execute("UPDATE orchestration_session_work_state SET active_turn_json='{}' WHERE session_id='s'", []).is_err());
        assert_eq!(
            release(&mut db, "s", "other").unwrap_err(),
            "assignment_fence_mismatch"
        );
        release(&mut db, "s", "token").unwrap();
        db.execute("INSERT INTO orchestration_outbox(id,data_json,session_id,state,sequence) VALUES('x','{}','s','pending',1)", []).unwrap();
    }

    #[test]
    fn persistent_fence_survives_reopen_and_serializes_other_writers() {
        let path = std::env::temp_dir().join(format!(
            "multicc-assignment-{}.sqlite",
            crate::random_id::random_uuid_v4().unwrap()
        ));
        let mut db = Connection::open(&path).unwrap();
        db.execute_batch(super::super::schema::SQL).unwrap();
        db.execute_batch("CREATE TABLE orchestration_session_work_state(session_id TEXT PRIMARY KEY,version INTEGER NOT NULL,pending_question_json TEXT NOT NULL,active_turn_json TEXT NOT NULL,category_json TEXT NOT NULL) WITHOUT ROWID; INSERT INTO orchestration_session_work_state VALUES('s',1,'null','null','null'); INSERT INTO orchestration_session_schedules(session_id,data_json,state) VALUES('s','{\"sessionId\":\"s\",\"state\":\"idle\",\"active\":null}','idle');").unwrap();
        let writer = Connection::open(&path).unwrap();
        writer.execute("INSERT INTO orchestration_outbox(id,data_json,session_id,state,sequence) VALUES('x','{}','s','pending',1)", []).unwrap();
        assert_eq!(
            acquire(&mut db, "s", "token", 1).unwrap_err(),
            "assignment_outbox_busy"
        );
        writer
            .execute("DELETE FROM orchestration_outbox WHERE id='x'", [])
            .unwrap();
        acquire(&mut db, "s", "token", 2).unwrap();
        drop(db);
        assert!(writer.execute("INSERT INTO orchestration_outbox(id,data_json,session_id,state,sequence) VALUES('x','{}','s','pending',1)", []).is_err());
        let mut db = Connection::open(&path).unwrap();
        acquire(&mut db, "s", "token", i64::MAX).unwrap();
        release(&mut db, "s", "token").unwrap();
        writer.execute("INSERT INTO orchestration_outbox(id,data_json,session_id,state,sequence) VALUES('x','{}','s','pending',1)", []).unwrap();
        drop(writer);
        drop(db);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn competing_writer_commits_before_freeze_and_is_observed() {
        use std::time::Duration;
        let path = std::env::temp_dir().join(format!(
            "multicc-assignment-race-{}.sqlite",
            crate::random_id::random_uuid_v4().unwrap()
        ));
        let db = Connection::open(&path).unwrap();
        db.execute_batch(super::super::schema::SQL).unwrap();
        db.execute_batch("CREATE TABLE orchestration_session_work_state(session_id TEXT PRIMARY KEY,version INTEGER NOT NULL,pending_question_json TEXT NOT NULL,active_turn_json TEXT NOT NULL,category_json TEXT NOT NULL) WITHOUT ROWID; INSERT INTO orchestration_session_work_state VALUES('s',1,'null','null','null'); INSERT INTO orchestration_session_schedules(session_id,data_json,state) VALUES('s','{\"sessionId\":\"s\",\"state\":\"idle\",\"active\":null}','idle');").unwrap();
        initialize(&db).unwrap();
        db.execute_batch("BEGIN IMMEDIATE").unwrap();
        db.execute("INSERT INTO orchestration_outbox(id,data_json,session_id,state,sequence) VALUES('x','{}','s','pending',1)", []).unwrap();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let thread_path = path.clone();
        let reader = std::thread::spawn(move || {
            let mut other = Connection::open(thread_path).unwrap();
            other.busy_timeout(Duration::from_secs(5)).unwrap();
            ready_tx.send(()).unwrap();
            acquire(&mut other, "s", "token", 1)
        });
        ready_rx.recv().unwrap();
        db.execute_batch("COMMIT").unwrap();
        assert_eq!(
            reader.join().unwrap().unwrap_err(),
            "assignment_outbox_busy"
        );
        drop(db);
        std::fs::remove_file(path).unwrap();
    }
}
