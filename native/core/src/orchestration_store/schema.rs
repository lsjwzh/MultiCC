pub const SQL: &str = r#"
    CREATE TABLE IF NOT EXISTS orchestration_meta (
      key TEXT PRIMARY KEY,
      value_json TEXT NOT NULL
    ) WITHOUT ROWID;

    CREATE TABLE IF NOT EXISTS orchestration_extras (
      key TEXT PRIMARY KEY,
      data_json TEXT NOT NULL
    ) WITHOUT ROWID;

    CREATE TABLE IF NOT EXISTS orchestration_waits (
      id TEXT PRIMARY KEY,
      data_json TEXT NOT NULL,
      session_id TEXT,
      status TEXT,
      next_at INTEGER,
      updated_at INTEGER
    ) WITHOUT ROWID;
    CREATE INDEX IF NOT EXISTS idx_orchestration_waits_due
      ON orchestration_waits(status, next_at);
    CREATE INDEX IF NOT EXISTS idx_orchestration_waits_session
      ON orchestration_waits(session_id, status);

    CREATE TABLE IF NOT EXISTS orchestration_outbox (
      id TEXT PRIMARY KEY,
      data_json TEXT NOT NULL,
      session_id TEXT,
      state TEXT,
      sequence INTEGER,
      available_at INTEGER,
      leased_until INTEGER,
      updated_at INTEGER
    ) WITHOUT ROWID;
    CREATE UNIQUE INDEX IF NOT EXISTS idx_orchestration_outbox_sequence
      ON orchestration_outbox(sequence);
    CREATE INDEX IF NOT EXISTS idx_orchestration_outbox_due
      ON orchestration_outbox(state, available_at, sequence);
    CREATE INDEX IF NOT EXISTS idx_orchestration_outbox_session
      ON orchestration_outbox(session_id, state, sequence);

    CREATE TABLE IF NOT EXISTS orchestration_operations (
      id TEXT PRIMARY KEY,
      data_json TEXT NOT NULL,
      kind TEXT,
      owner_session_id TEXT,
      status TEXT,
      updated_at INTEGER
    ) WITHOUT ROWID;
    CREATE INDEX IF NOT EXISTS idx_orchestration_operations_owner
      ON orchestration_operations(owner_session_id, status, kind);

    CREATE TABLE IF NOT EXISTS orchestration_tasks (
      id TEXT PRIMARY KEY,
      data_json TEXT NOT NULL,
      parent_session_id TEXT,
      status TEXT,
      updated_at INTEGER
    ) WITHOUT ROWID;
    CREATE INDEX IF NOT EXISTS idx_orchestration_tasks_parent
      ON orchestration_tasks(parent_session_id, status);

    CREATE TABLE IF NOT EXISTS orchestration_session_schedules (
      session_id TEXT PRIMARY KEY,
      data_json TEXT NOT NULL,
      state TEXT,
      updated_at INTEGER
    ) WITHOUT ROWID;
    CREATE INDEX IF NOT EXISTS idx_orchestration_schedules_state
      ON orchestration_session_schedules(state, updated_at);
"#;

// Installed when the writer opens both new and existing stores. Keep these
// predicates aligned with the background polls and dispatch status lookups.
pub(super) const POLL_INDEXES: &str = "
    CREATE INDEX IF NOT EXISTS idx_operations_active_detached
        ON orchestration_operations(id)
        WHERE kind='detached' AND status IN ('admitted','running');
    -- Keep damaged rows visible to the poller without parsing them at open.
    DROP INDEX IF EXISTS idx_operations_remote_dispatch;
    CREATE INDEX IF NOT EXISTS idx_operations_remote_dispatch_v2
        ON orchestration_operations(id)
        WHERE kind='dispatch' AND (CASE WHEN json_valid(data_json) THEN json_type(data_json,'$.spec.remoteMachineId')='text' ELSE 1 END);
    -- Partial indexes for dispatchStatus owner/target lookups (avoids full table scan).
    CREATE INDEX IF NOT EXISTS idx_operations_dispatch_owner
        ON orchestration_operations(owner_session_id, updated_at DESC, id)
        WHERE kind='dispatch';
    CREATE INDEX IF NOT EXISTS idx_operations_dispatch_chat
        ON orchestration_operations(json_extract(data_json,'$.spec.chatId'), updated_at DESC, id)
        WHERE kind='dispatch' AND json_valid(data_json);
";

#[cfg(test)]
mod tests {
    use super::super::{background_delivery::DETACHED_ACTIVE_SQL, cross_machine::OUTGOING_SQL};
    use rusqlite::{Connection, Params};

    fn plan(db: &Connection, sql: &str, args: impl Params) -> String {
        db.query_row(&format!("EXPLAIN QUERY PLAN {sql}"), args, |row| row.get(3))
            .unwrap()
    }

    fn ids(db: &Connection, sql: &str, args: impl Params) -> Vec<String> {
        db.prepare(sql)
            .unwrap()
            .query_map(args, |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    #[test]
    fn idle_probe_keeps_future_waits_and_running_jobs_visible() {
        use super::super::background_delivery::idle_claim;
        use serde_json::json;
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(super::SQL).unwrap();
        db.execute_batch(super::POLL_INDEXES).unwrap();
        assert_eq!(
            idle_claim(&db, &json!({"at":10})).unwrap(),
            Some(json!({"polls":[],"processed":0}))
        );
        let probe = json!({"at":10,"checkDetached":true});
        assert_eq!(
            idle_claim(&db, &probe).unwrap().unwrap()["detachedIdle"],
            true
        );
        db.execute_batch("INSERT INTO orchestration_operations(id,kind,status,data_json) VALUES('a','detached','running','{}');
            INSERT INTO orchestration_waits(id,status,next_at,data_json) VALUES('w','pending',11,'{}');").unwrap();
        assert_eq!(
            idle_claim(&db, &probe).unwrap().unwrap()["detachedIdle"],
            false
        );
        assert!(idle_claim(&db, &json!({"at":11})).unwrap().is_none());
    }

    #[test]
    fn damaged_dispatch_does_not_prevent_opening_poll_indexes() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(super::SQL).unwrap();
        db.execute_batch(
            "INSERT INTO orchestration_operations(id,kind,status,data_json)
            VALUES('bad','dispatch','running','{');",
        )
        .unwrap();
        db.execute_batch(super::POLL_INDEXES).unwrap();
        assert_eq!(ids(&db, OUTGOING_SQL, ["", ""]), ["bad"]);
    }

    #[test]
    fn polls_use_partial_indexes_on_existing_and_updated_operations() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(super::SQL).unwrap();
        db.execute_batch(r#"
            INSERT INTO orchestration_operations(id,kind,status,data_json) VALUES
                ('a','detached','admitted','{}'),
                ('b','detached','running','{}'),
                ('c','dispatch','running','{}'),
                ('d','dispatch','running','{"spec":{"remoteMachineId":"m"}}'),
                ('e','dispatch','completed','{"spec":{"remoteMachineId":"m"},"crossMachineReceivedSettle":1}');
        "#).unwrap();
        db.execute_batch(super::POLL_INDEXES).unwrap();
        db.execute_batch(super::POLL_INDEXES).unwrap();
        let detached = plan(&db, DETACHED_ACTIVE_SQL, [""]);
        let remote = plan(&db, OUTGOING_SQL, ["", ""]);
        assert!(
            detached.contains("idx_operations_active_detached"),
            "{detached}"
        );
        assert!(
            remote.contains("idx_operations_remote_dispatch"),
            "{remote}"
        );
        assert_eq!(ids(&db, DETACHED_ACTIVE_SQL, [""]), ["a", "b"]);
        assert_eq!(ids(&db, DETACHED_ACTIVE_SQL, ["a"]), ["b"]);
        assert_eq!(ids(&db, OUTGOING_SQL, ["", ""]), ["d", "e"]);
        assert_eq!(ids(&db, OUTGOING_SQL, ["", "d"]), ["e"]);
        db.execute_batch(
            "UPDATE orchestration_operations SET status='completed' WHERE id IN ('a','d');
            UPDATE orchestration_operations SET data_json='{}' WHERE id='e';",
        )
        .unwrap();
        assert_eq!(ids(&db, DETACHED_ACTIVE_SQL, [""]), ["b"]);
        assert!(ids(&db, OUTGOING_SQL, ["", ""]).is_empty());
    }

    #[test]
    fn dispatch_status_queries_use_partial_indexes() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(super::SQL).unwrap();
        db.execute_batch(super::POLL_INDEXES).unwrap();
        let owner_plan = plan(
            &db,
            "SELECT id, data_json FROM orchestration_operations
             WHERE kind='dispatch' AND owner_session_id=?1
             ORDER BY updated_at DESC, id LIMIT 10",
            ["s1"],
        );
        assert!(
            owner_plan.contains("idx_operations_dispatch_owner"),
            "{owner_plan}"
        );
        let chat_plan = plan(
            &db,
            "SELECT id, data_json FROM orchestration_operations
             WHERE kind='dispatch' AND json_valid(data_json)
               AND json_extract(data_json,'$.spec.chatId')=?1
             ORDER BY updated_at DESC, id LIMIT 10",
            ["s1"],
        );
        assert!(
            chat_plan.contains("idx_operations_dispatch_chat"),
            "{chat_plan}"
        );
    }
}
