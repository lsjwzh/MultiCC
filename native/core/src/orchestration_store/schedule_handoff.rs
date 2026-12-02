//! Opt-in durable handoff fence. No legacy scheduler/outbox path uses this yet.
//! Before production adoption every launcher, cancellation and lease recovery
//! path must honor these rows. A launch reservation is not delivery evidence.
#![allow(dead_code)]
use super::{err, meta, record, set_meta, write_record_json, Result, Store};
use crate::{auth_security::timing_safe_equal_text, js::JsValue as V, quota_guard};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde_json::json;
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, PartialEq, Eq)]
struct Fence {
    session: String,
    token_hash: Option<String>,
    launcher: Option<String>,
    state: String,
    receipt: Option<String>,
}

fn hash(token: &str) -> String {
    format!("{:x}", Sha256::digest(token.as_bytes()))
}
fn required(value: &str) -> Result<()> {
    if value.is_empty() || value.len() > 512 {
        Err("handoff_invalid_identity".into())
    } else {
        Ok(())
    }
}
fn value<'a>(item: &'a V, key: &str) -> &'a V {
    item.get(key).unwrap_or(&V::Null)
}
fn string(item: &V, key: &str) -> Option<String> {
    match value(item, key) {
        V::String(s) => Some(s.to_string_lossy()),
        _ => None,
    }
}
fn get(tx: &Connection, entry: &str) -> Result<Option<Fence>> {
    tx.query_row("SELECT session_id,token_hash,launcher_id,state,receipt_id FROM orchestration_handoff_fences WHERE entry_id=?1", [entry], |r| {
        Ok(Fence { session:r.get(0)?, token_hash:r.get(1)?, launcher:r.get(2)?, state:r.get(3)?, receipt:r.get(4)? })
    }).optional().map_err(err)
}
fn outbox(tx: &Connection, entry: &str, session: &str) -> Result<V> {
    let raw = record::get_json(tx, "outbox", entry, &[])?.ok_or("handoff_not_found")?;
    let item = record::parse(&raw)?;
    if string(&item, "id").as_deref() != Some(entry)
        || string(&item, "sessionId").as_deref() != Some(session)
    {
        return Err("handoff_not_found".into());
    }
    Ok(item)
}
fn check_lease(item: &V, token: &str, now: i64, require_unexpired: bool) -> Result<()> {
    required(token)?;
    let matches = string(item, "state").as_deref() == Some("leased")
        && string(item, "leaseTokenHash")
            .is_some_and(|h| timing_safe_equal_text(&h.to_ascii_lowercase(), &hash(token)));
    let valid_time =
        matches!(value(item, "leasedUntil"), V::Number(n) if n.is_finite() && *n > now as f64);
    if !matches || (require_unexpired && !valid_time) {
        Err("handoff_lease_lost".into())
    } else {
        Ok(())
    }
}

/// A durable receipt plus the still-owned fence permits a late ack even when
/// time expired; the exact outbox token must remain unchanged.
pub(super) fn same_handoff_lease(item: &V, token: &str, at: i64) -> bool {
    check_lease(item, token, at, false).is_ok()
}
fn fenced(f: &Fence, session: &str, token: &str, launcher: &str) -> Result<()> {
    required(token)?;
    required(launcher)?;
    if f.session != session
        || f.launcher.as_deref() != Some(launcher)
        || !f
            .token_hash
            .as_deref()
            .is_some_and(|v| timing_safe_equal_text(v, &hash(token)))
    {
        return Err("handoff_fence_mismatch".into());
    }
    Ok(())
}
fn save_state(tx: &Transaction<'_>, entry: &str, item: &mut V, state: &str, at: i64) -> Result<()> {
    quota_guard::set(item, "state", V::string(state));
    quota_guard::set(item, "updatedAt", V::Number(at as f64));
    if state == "delivered" {
        quota_guard::set(item, "deliveredAt", V::Number(at as f64));
    }
    for key in ["leasedAt", "leasedUntil", "leaseOwner", "leaseTokenHash"] {
        quota_guard::set(item, key, V::Null);
    }
    write_record_json(tx, "outbox", entry, &record::encode(item)?)?;
    let rev = meta(tx, "revision")?.as_u64().ok_or("invalid revision")?;
    if rev >= 9_007_199_254_740_991 {
        return Err("schedule revision exhausted".into());
    }
    set_meta(tx, "revision", &json!(rev + 1))?;
    set_meta(tx, "updatedAt", &json!(at))
}

/// Explicit initialization only; opening an existing store is unchanged.
pub(super) fn initialize(db: &Connection) -> Result<()> {
    db.execute_batch("SAVEPOINT handoff_initialize")
        .map_err(err)?;
    let result = (|| -> Result<()> {
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS orchestration_handoff_fences(
            entry_id TEXT PRIMARY KEY, session_id TEXT NOT NULL, token_hash TEXT,
            launcher_id TEXT, state TEXT NOT NULL, receipt_id TEXT, updated_at INTEGER NOT NULL
        ) WITHOUT ROWID;",
        )
        .map_err(err)?;
        for (name, definition) in [
            ("orchestration_handoff_outbox_update", "BEFORE UPDATE ON orchestration_outbox WHEN EXISTS (SELECT 1 FROM orchestration_handoff_fences f WHERE f.entry_id=OLD.id AND f.state NOT IN ('cancelled','committing_delivery','committing_cancel')) BEGIN SELECT RAISE(ABORT,'HANDOFF_FENCED'); END"),
            ("orchestration_handoff_outbox_delete", "BEFORE DELETE ON orchestration_outbox WHEN EXISTS (SELECT 1 FROM orchestration_handoff_fences f WHERE f.entry_id=OLD.id AND f.state NOT IN ('cancelled','committing_delivery','committing_cancel')) BEGIN SELECT RAISE(ABORT,'HANDOFF_FENCED'); END"),
            ("orchestration_handoff_outbox_insert", "BEFORE INSERT ON orchestration_outbox WHEN EXISTS (SELECT 1 FROM orchestration_handoff_fences f WHERE f.entry_id=NEW.id AND f.state NOT IN ('committing_delivery','committing_cancel')) AND NOT EXISTS (SELECT 1 FROM orchestration_outbox o WHERE o.id=NEW.id) BEGIN SELECT RAISE(ABORT,'HANDOFF_FENCED'); END"),
        ] {
            db.execute_batch(&format!("CREATE TRIGGER IF NOT EXISTS {name} {definition};")).map_err(err)?;
            let actual: String = db.query_row("SELECT sql FROM sqlite_master WHERE type='trigger' AND name=?1", [name], |r|r.get(0)).map_err(err)?;
            let normalize = |s: &str| s.trim_end_matches(';').split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_lowercase();
            if normalize(&actual) != normalize(&format!("CREATE TRIGGER {name} {definition}")) {
                return Err("HANDOFF_FENCE_TRIGGER_INVALID".into());
            }
        }
        Ok(())
    })();
    if let Err(error) = result {
        let _ = db.execute_batch("ROLLBACK TO handoff_initialize; RELEASE handoff_initialize");
        return Err(error);
    }
    db.execute_batch("RELEASE handoff_initialize").map_err(err)
}

/// Old databases have no table until this feature is explicitly initialized.
pub(super) fn protected(db: &Connection, entry: &str) -> Result<bool> {
    let exists = initialized(db)?;
    if !exists {
        return Ok(false);
    }
    db.query_row("SELECT EXISTS(SELECT 1 FROM orchestration_handoff_fences WHERE entry_id=?1 AND state!='cancelled')", [entry], |r| r.get(0)).map_err(err)
}

fn initialized(db: &Connection) -> Result<bool> {
    db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='orchestration_handoff_fences')", [], |r| r.get(0)).map_err(err)
}

/// Read from the caller's transaction without upgrading legacy databases.
pub(super) fn protected_ids(db: &Connection) -> Result<serde_json::Value> {
    if !initialized(db)? {
        return Ok(json!([]));
    }
    let mut stmt = db.prepare("SELECT entry_id FROM orchestration_handoff_fences WHERE state!='cancelled' ORDER BY entry_id").map_err(err)?;
    let ids = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(err)?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(err)?;
    Ok(json!(ids))
}

/// Reserve the exact launch attempt before it can launch. A surviving row,
/// including one from an expired lease, is never silently recycled.
pub(super) fn begin(
    db: &mut Connection,
    entry: &str,
    session: &str,
    token: &str,
    launcher: &str,
    at: i64,
) -> Result<()> {
    for s in [entry, session, token, launcher] {
        required(s)?;
    }
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(err)?;
    let item = outbox(&tx, entry, session)?;
    begin_in_transaction(&tx, &item, entry, session, token, launcher, at)?;
    tx.commit().map_err(err)
}

/// Called by opt-in claim while the outbox lease is still in the same write
/// transaction; this closes the gap in which cancellation could miss a claim.
pub(super) fn begin_in_transaction(
    tx: &Connection,
    item: &V,
    entry: &str,
    session: &str,
    token: &str,
    launcher: &str,
    at: i64,
) -> Result<()> {
    if tx.transaction_state(Some("main")).map_err(err)? != rusqlite::TransactionState::Write {
        return Err("handoff_requires_write_transaction".into());
    }
    for s in [entry, session, token, launcher] {
        required(s)?;
    }
    if string(item, "id").as_deref() != Some(entry)
        || string(item, "sessionId").as_deref() != Some(session)
    {
        return Err("handoff_not_found".into());
    }
    check_lease(item, token, at, true)?;
    if let Some(f) = get(tx, entry)? {
        fenced(&f, session, token, launcher)?;
        if f.state != "launch_reserved" {
            return Err("handoff_closed".into());
        }
    } else {
        tx.execute("INSERT INTO orchestration_handoff_fences VALUES (?1,?2,?3,?4,'launch_reserved',NULL,?5)", params![entry,session,hash(token),launcher,at]).map_err(err)?;
    }
    Ok(())
}

pub(super) fn validate_reserved_claim(
    db: &Connection,
    entry: &str,
    session: &str,
    token: &str,
    launcher: &str,
    at: i64,
) -> Result<()> {
    let f = get(db, entry)?.ok_or("handoff_not_found")?;
    fenced(&f, session, token, launcher)?;
    if f.state != "launch_reserved" {
        return Err("handoff_closed".into());
    }
    check_lease(&outbox(db, entry, session)?, token, at, true)
}

pub(super) fn reserve_claim_in_transaction(
    db: &Connection,
    entry: &str,
    session: &str,
    token: &str,
    launcher: &str,
    at: i64,
) -> Result<()> {
    let item = outbox(db, entry, session)?;
    begin_in_transaction(db, &item, entry, session, token, launcher, at)
}

/// Validate generic outbox claim plans against the unmodified SQLite rows.
/// The caller holds BEGIN IMMEDIATE and subsequently writes rows and fences in
/// that same transaction; no separate post-claim reservation is accepted.
pub(super) fn validate_claim_plans(
    db: &Connection,
    changes: &[serde_json::Value],
    plans: &[serde_json::Value],
) -> Result<()> {
    if db.transaction_state(Some("main")).map_err(err)? != rusqlite::TransactionState::Write {
        return Err("handoff_requires_write_transaction".into());
    }
    let mut required_ids = std::collections::HashSet::new();
    for change in changes {
        if change["collection"] != "outbox" || change["deleted"] == true {
            continue;
        }
        let id = change["key"].as_str().ok_or("handoff_entry_required")?;
        let raw = change["valueJson"]
            .as_str()
            .ok_or("handoff_invalid_claim")?;
        let after = record::parse(raw)?;
        if string(&after, "state").as_deref() != Some("leased")
            || string(value(&after, "payload"), "type").as_deref() != Some("session.work")
        {
            continue;
        }
        let before = record::get_json(db, "outbox", id, &[])?.ok_or("handoff_invalid_claim")?;
        let before = record::parse(&before)?;
        if string(&before, "state").as_deref() == Some("pending") {
            required_ids.insert(id.to_string());
        }
    }
    let mut ids = std::collections::HashSet::new();
    for plan in plans {
        let id = plan["entryId"].as_str().ok_or("handoff_entry_required")?;
        let session = plan["sessionId"]
            .as_str()
            .ok_or("handoff_session_required")?;
        let token = plan["leaseToken"]
            .as_str()
            .ok_or("handoff_token_required")?;
        let launcher = plan["launcherId"]
            .as_str()
            .ok_or("handoff_launcher_required")?;
        for field in [id, session, token, launcher] {
            required(field)?;
        }
        if plan["at"].as_i64().filter(|at| *at >= 0).is_none()
            || !ids.insert(id.to_string())
            || !required_ids.contains(id)
        {
            return Err("handoff_invalid_claim".into());
        }
        let before = outbox(db, id, session)?;
        if string(&before, "state").as_deref() != Some("pending") {
            return Err("handoff_invalid_claim".into());
        }
    }
    if ids != required_ids {
        return Err("handoff_missing_claim_fence".into());
    }
    Ok(())
}

pub(super) fn apply_claim_plans(db: &Connection, plans: &[serde_json::Value]) -> Result<()> {
    for plan in plans {
        let entry = plan["entryId"].as_str().ok_or("handoff_entry_required")?;
        let session = plan["sessionId"]
            .as_str()
            .ok_or("handoff_session_required")?;
        let at = plan["at"].as_i64().ok_or("handoff_clock_required")?;
        let item = outbox(db, entry, session)?;
        if value(&item, "leasedAt") != &V::Number(at as f64) {
            return Err("handoff_invalid_claim".into());
        }
        begin_in_transaction(
            db,
            &item,
            entry,
            session,
            plan["leaseToken"]
                .as_str()
                .ok_or("handoff_token_required")?,
            plan["launcherId"]
                .as_str()
                .ok_or("handoff_launcher_required")?,
            at,
        )?;
    }
    Ok(())
}

/// Persist a trusted receiver's durable receipt. The host must authenticate
/// the receiver and establish durable receipt before invoking this primitive.
/// This alone does not mark the outbox delivered.
pub(super) fn record_receipt(
    db: &mut Connection,
    entry: &str,
    session: &str,
    token: &str,
    launcher: &str,
    receipt: &str,
    at: i64,
) -> Result<()> {
    required(receipt)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(err)?;
    let f = get(&tx, entry)?.ok_or("handoff_not_found")?;
    fenced(&f, session, token, launcher)?;
    if !["launch_reserved", "accepted", "cancel_pending"].contains(&f.state.as_str()) {
        return Err("handoff_closed".into());
    }
    if f.receipt
        .as_deref()
        .is_some_and(|existing| existing != receipt)
    {
        return Err("handoff_receipt_conflict".into());
    }
    let state = if f.state == "cancel_pending" {
        "cancel_pending"
    } else {
        "accepted"
    };
    tx.execute("UPDATE orchestration_handoff_fences SET state=?2,receipt_id=?3,updated_at=?4 WHERE entry_id=?1", params![entry,state,receipt,at]).map_err(err)?;
    tx.commit().map_err(err)
}

/// Acknowledgement requires both the durable receiver receipt and a still
/// current outbox lease. The row and fence are committed atomically.
pub(super) fn acknowledge(
    db: &mut Connection,
    entry: &str,
    session: &str,
    token: &str,
    launcher: &str,
    receipt: &str,
    at: i64,
) -> Result<()> {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(err)?;
    let f = get(&tx, entry)?.ok_or("handoff_not_found")?;
    fenced(&f, session, token, launcher)?;
    if f.state == "delivered" && f.receipt.as_deref() == Some(receipt) {
        return Ok(());
    }
    if f.state != "accepted" || f.receipt.as_deref() != Some(receipt) {
        return Err("handoff_receipt_required".into());
    }
    let mut item = outbox(&tx, entry, session)?;
    check_lease(&item, token, at, true)?;
    tx.execute("UPDATE orchestration_handoff_fences SET state='committing_delivery' WHERE entry_id=?1 AND state='accepted'", [entry]).map_err(err)?;
    save_state(&tx, entry, &mut item, "delivered", at)?;
    tx.execute(
        "UPDATE orchestration_handoff_fences SET state='delivered',updated_at=?2 WHERE entry_id=?1",
        params![entry, at],
    )
    .map_err(err)?;
    tx.commit().map_err(err)
}

/// Used by the experimental scheduler handoff so outbox, schedule and fence
/// transition commit under the same SQLite transaction.
pub(super) fn authorize_handoff_in_transaction(
    tx: &Transaction<'_>,
    entry: &str,
    session: &str,
    token: &str,
    launcher: &str,
    receipt: &str,
) -> Result<bool> {
    let f = get(tx, entry)?.ok_or("handoff_not_found")?;
    fenced(&f, session, token, launcher)?;
    if f.receipt.as_deref() != Some(receipt) {
        return Err("handoff_receipt_required".into());
    }
    if f.state == "delivered" {
        return Ok(true);
    }
    if f.state != "accepted" {
        return Err("handoff_receipt_required".into());
    }
    let changed = tx.execute("UPDATE orchestration_handoff_fences SET state='committing_delivery' WHERE entry_id=?1 AND state='accepted'", [entry]).map_err(err)?;
    if changed != 1 {
        return Err("handoff_fence_mismatch".into());
    }
    Ok(false)
}

pub(super) fn finish_handoff_in_transaction(
    tx: &Transaction<'_>,
    entry: &str,
    at: i64,
) -> Result<()> {
    let changed = tx.execute("UPDATE orchestration_handoff_fences SET state='delivered',updated_at=?2 WHERE entry_id=?1 AND state='committing_delivery'", params![entry,at]).map_err(err)?;
    if changed != 1 {
        return Err("handoff_fence_mismatch".into());
    }
    Ok(())
}

/// Serialize cancellation against handoff. A reservation is a live launcher
/// until the host proves it cannot start another runner, even after a kill.
pub(super) fn cancel(
    db: &mut Connection,
    entry: &str,
    session: &str,
    at: i64,
) -> Result<&'static str> {
    required(entry)?;
    required(session)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(err)?;
    let mut item = outbox(&tx, entry, session)?;
    let status = if let Some(f) = get(&tx, entry)? {
        if f.session != session {
            return Err("handoff_not_found".into());
        }
        if f.state == "cancelled" {
            "cancelled"
        } else {
            tx.execute("UPDATE orchestration_handoff_fences SET state='cancel_pending',updated_at=?2 WHERE entry_id=?1", params![entry,at]).map_err(err)?;
            "cancel_pending"
        }
    } else {
        if string(&item, "state").as_deref() == Some("leased") {
            // A legacy worker may already be between claim and spawn. Without
            // its launcher fence a kill cannot prove no later launch occurs.
            return Err("handoff_unfenced".into());
        }
        if string(&item, "state").as_deref() != Some("pending") {
            return Err("handoff_closed".into());
        }
        tx.execute(
            "INSERT INTO orchestration_handoff_fences VALUES (?1,?2,NULL,NULL,'committing_cancel',NULL,?3)",
            params![entry, session, at],
        )
        .map_err(err)?;
        save_state(&tx, entry, &mut item, "cancelled", at)?;
        tx.execute(
            "UPDATE orchestration_handoff_fences SET state='cancelled' WHERE entry_id=?1",
            [entry],
        )
        .map_err(err)?;
        "cancelled"
    };
    tx.commit().map_err(err)?;
    Ok(status)
}

/// Evidence is supplied by a trusted host after it has joined/closed the exact
/// launcher and confirmed the matching runner stopped. A process kill alone is
/// insufficient because the launcher could spawn a replacement afterwards.
#[allow(clippy::too_many_arguments)] // 启动器和运行器的停止证据需要分别校验。
pub(super) fn finish_cancel(
    db: &mut Connection,
    entry: &str,
    session: &str,
    token: &str,
    launcher: &str,
    launcher_closed: bool,
    runner_stopped: bool,
    at: i64,
) -> Result<()> {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(err)?;
    let f = get(&tx, entry)?.ok_or("handoff_not_found")?;
    fenced(&f, session, token, launcher)?;
    if f.state == "cancelled" {
        return Ok(());
    }
    if f.state != "cancel_pending" || !launcher_closed || !runner_stopped {
        return Err("handoff_cancel_unsettled".into());
    }
    let mut item = outbox(&tx, entry, session)?;
    if string(&item, "state").as_deref() != Some("delivered") {
        // Never cancel a newer holder's outbox lease after our original lease
        // expired. The caller must retain the fence for explicit recovery.
        check_lease(&item, token, at, false)?;
        tx.execute("UPDATE orchestration_handoff_fences SET state='committing_cancel' WHERE entry_id=?1 AND state='cancel_pending'", [entry]).map_err(err)?;
        save_state(&tx, entry, &mut item, "cancelled", at)?;
    }
    tx.execute(
        "UPDATE orchestration_handoff_fences SET state='cancelled',updated_at=?2 WHERE entry_id=?1",
        params![entry, at],
    )
    .map_err(err)?;
    tx.commit().map_err(err)
}

/// Internal experimental command; a caller must authenticate durable receipts
/// and process-stop evidence. No HTTP route exposes this command.
pub(super) fn command(store: &mut Store, input: &serde_json::Value) -> Result<serde_json::Value> {
    if store.active || store.pending {
        return Err("handoff_requires_idle_connection".into());
    }
    let action = input["action"].as_str().ok_or("handoff_action_required")?;
    let db = store.connection.as_mut().ok_or("database closed")?;
    if action == "initialize" {
        initialize(db)?;
        return Ok(json!({"ok":true}));
    }
    if ![
        "inspect",
        "cancel",
        "begin",
        "recordReceipt",
        "finishCancel",
    ]
    .contains(&action)
    {
        return Err("handoff_action_invalid".into());
    }
    let entry = input["entryId"].as_str().ok_or("handoff_entry_required")?;
    let session = input["sessionId"]
        .as_str()
        .ok_or("handoff_session_required")?;
    required(entry)?;
    required(session)?;
    if !initialized(db)? {
        return if action == "inspect" {
            Ok(serde_json::Value::Null)
        } else {
            Err("handoff_not_initialized".into())
        };
    }
    if action == "inspect" {
        let f = get(db, entry)?;
        return match f {
            None => Ok(serde_json::Value::Null),
            Some(f) if f.session == session => Ok(
                json!({"entryId":entry,"sessionId":session,"launcherId":f.launcher,"state":f.state,"receiptId":f.receipt}),
            ),
            Some(_) => Err("handoff_not_found".into()),
        };
    }
    let at = input["at"]
        .as_i64()
        .filter(|at| *at >= 0)
        .ok_or("handoff_clock_required")?;
    if action == "cancel" {
        return Ok(json!({"ok":true,"state":cancel(db, entry, session, at)?}));
    }
    let token = input["leaseToken"]
        .as_str()
        .ok_or("handoff_token_required")?;
    let launcher = input["launcherId"]
        .as_str()
        .ok_or("handoff_launcher_required")?;
    match action {
        "begin" => begin(db, entry, session, token, launcher, at)?,
        "recordReceipt" => record_receipt(
            db,
            entry,
            session,
            token,
            launcher,
            input["receiptId"]
                .as_str()
                .ok_or("handoff_receipt_required")?,
            at,
        )?,
        "finishCancel" => finish_cancel(
            db,
            entry,
            session,
            token,
            launcher,
            input["launcherClosed"] == true,
            input["runnerStopped"] == true,
            at,
        )?,
        _ => return Err("handoff_action_invalid".into()),
    }
    Ok(json!({"ok":true}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        path::PathBuf,
        sync::{
            atomic::{AtomicU64, Ordering},
            Arc, Barrier,
        },
        thread,
        time::Duration,
    };

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "multicc-handoff-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            let f = Self(path);
            let db = f.connection();
            db.execute_batch(super::super::schema::SQL).unwrap();
            super::super::receipts::install(&db).unwrap();
            set_meta(&db, "revision", &json!(0)).unwrap();
            set_meta(&db, "updatedAt", &json!(0)).unwrap();
            initialize(&db).unwrap();
            let item = json!({"id":"e1","sessionId":"s1","state":"leased","sequence":1,
                "leasedUntil":1000,"leaseTokenHash":hash("token1"),"payload":{"message":"work"}});
            write_record_json(&db, "outbox", "e1", &item.to_string()).unwrap();
            f
        }
        fn connection(&self) -> Connection {
            let db = Connection::open(self.0.join("orchestration.sqlite")).unwrap();
            db.busy_timeout(Duration::from_secs(5)).unwrap();
            db
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn state(db: &Connection) -> String {
        string(&outbox(db, "e1", "s1").unwrap(), "state").unwrap()
    }

    #[test]
    fn initialization_failure_rolls_back_table_and_triggers_together() {
        let db = Connection::open_in_memory().unwrap();
        assert!(initialize(&db).is_err());
        let count: i64 = db
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE name LIKE 'orchestration_handoff_%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 0);
        assert!(db.is_autocommit());
    }

    #[test]
    fn initialization_rejects_replaced_fence_trigger() {
        let f = Fixture::new();
        let db = f.connection();
        db.execute_batch("DROP TRIGGER orchestration_handoff_outbox_update; CREATE TRIGGER orchestration_handoff_outbox_update BEFORE UPDATE ON orchestration_outbox BEGIN SELECT 1; END;").unwrap();
        assert_eq!(
            initialize(&db).unwrap_err(),
            "HANDOFF_FENCE_TRIGGER_INVALID"
        );
        assert!(db.is_autocommit());
    }

    #[test]
    fn cancellation_before_launch_tombstones_and_denies_handoff() {
        let f = Fixture::new();
        let mut db = f.connection();
        let mut item = outbox(&db, "e1", "s1").unwrap();
        quota_guard::set(&mut item, "state", V::string("pending"));
        write_record_json(&db, "outbox", "e1", &record::encode(&item).unwrap()).unwrap();
        assert_eq!(cancel(&mut db, "e1", "s1", 100).unwrap(), "cancelled");
        assert_eq!(state(&db), "cancelled");
        assert!(begin(&mut db, "e1", "s1", "token1", "launcher1", 101).is_err());
        assert_eq!(cancel(&mut db, "e1", "s1", 102).unwrap(), "cancelled");
    }

    #[test]
    fn unregistered_leased_worker_cannot_be_treated_as_stopped() {
        let f = Fixture::new();
        let mut db = f.connection();
        assert_eq!(
            cancel(&mut db, "e1", "s1", 100).unwrap_err(),
            "handoff_unfenced"
        );
        assert_eq!(state(&db), "leased");
        assert!(get(&db, "e1").unwrap().is_none());
    }

    #[test]
    fn cancellation_waits_for_exact_launcher_and_runner_to_stop() {
        let f = Fixture::new();
        let mut db = f.connection();
        begin(&mut db, "e1", "s1", "token1", "launcher1", 100).unwrap();
        assert_eq!(cancel(&mut db, "e1", "s1", 101).unwrap(), "cancel_pending");
        assert!(begin(&mut db, "e1", "s1", "token1", "launcher1", 102).is_err());
        assert_eq!(
            finish_cancel(&mut db, "e1", "s1", "token1", "launcher1", false, true, 103)
                .unwrap_err(),
            "handoff_cancel_unsettled"
        );
        assert_eq!(
            finish_cancel(&mut db, "e1", "s1", "token1", "other", true, true, 103).unwrap_err(),
            "handoff_fence_mismatch"
        );
        assert_eq!(state(&db), "leased");
        // Only after closing the producer may the host prove no later runner
        // can start; a prior kill alone must not settle the cancellation.
        finish_cancel(&mut db, "e1", "s1", "token1", "launcher1", true, true, 104).unwrap();
        assert_eq!(state(&db), "cancelled");
    }

    #[test]
    fn delivery_requires_durable_receipt_and_current_lease() {
        let f = Fixture::new();
        let mut db = f.connection();
        assert!(begin(&mut db, "e1", "s1", "wrong", "launcher1", 100).is_err());
        begin(&mut db, "e1", "s1", "token1", "launcher1", 100).unwrap();
        assert_eq!(
            acknowledge(&mut db, "e1", "s1", "token1", "launcher1", "r1", 101).unwrap_err(),
            "handoff_receipt_required"
        );
        assert_eq!(state(&db), "leased");
        record_receipt(&mut db, "e1", "s1", "token1", "launcher1", "r1", 102).unwrap();
        assert_eq!(
            record_receipt(&mut db, "e1", "s1", "token1", "launcher1", "r2", 102).unwrap_err(),
            "handoff_receipt_conflict"
        );
        acknowledge(&mut db, "e1", "s1", "token1", "launcher1", "r1", 103).unwrap();
        acknowledge(&mut db, "e1", "s1", "token1", "launcher1", "r1", 104).unwrap();
        assert_eq!(state(&db), "delivered");
        assert_eq!(cancel(&mut db, "e1", "s1", 105).unwrap(), "cancel_pending");
        finish_cancel(&mut db, "e1", "s1", "token1", "launcher1", true, true, 106).unwrap();
        assert_eq!(state(&db), "delivered", "历史交接事实不得被取消抹掉");
    }

    #[test]
    fn expired_lease_cannot_acknowledge_a_persisted_receipt() {
        let f = Fixture::new();
        let mut db = f.connection();
        begin(&mut db, "e1", "s1", "token1", "launcher1", 100).unwrap();
        record_receipt(&mut db, "e1", "s1", "token1", "launcher1", "r1", 101).unwrap();
        assert_eq!(
            acknowledge(&mut db, "e1", "s1", "token1", "launcher1", "r1", 1000).unwrap_err(),
            "handoff_lease_lost"
        );
        assert_eq!(state(&db), "leased");
        assert_eq!(get(&db, "e1").unwrap().unwrap().state, "accepted");
    }

    #[test]
    fn crash_and_newer_lease_cannot_convert_uncertain_launch_into_delivery() {
        let f = Fixture::new();
        {
            let mut db = f.connection();
            begin(&mut db, "e1", "s1", "token1", "launcher1", 100).unwrap();
        }
        let mut db = f.connection();
        assert_eq!(state(&db), "leased");
        assert_eq!(get(&db, "e1").unwrap().unwrap().state, "launch_reserved");
        assert!(acknowledge(&mut db, "e1", "s1", "token1", "launcher1", "r1", 101).is_err());
        let mut item = outbox(&db, "e1", "s1").unwrap();
        quota_guard::set(&mut item, "leaseTokenHash", V::string(&hash("token2")));
        assert!(write_record_json(&db, "outbox", "e1", &record::encode(&item).unwrap()).is_err());
        assert!(begin(&mut db, "e1", "s1", "token2", "launcher2", 102).is_err());
        assert_eq!(cancel(&mut db, "e1", "s1", 103).unwrap(), "cancel_pending");
        assert!(
            finish_cancel(&mut db, "e1", "s1", "token2", "launcher2", true, true, 104).is_err()
        );
        assert_eq!(state(&db), "leased");
    }

    #[test]
    fn concurrent_cancel_and_reserve_are_serialized() {
        let f = Fixture::new();
        let file = f.0.join("orchestration.sqlite");
        let barrier = Arc::new(Barrier::new(3));
        let b = barrier.clone();
        let path = file.clone();
        let launch = thread::spawn(move || {
            let mut db = Connection::open(path).unwrap();
            db.busy_timeout(Duration::from_secs(5)).unwrap();
            b.wait();
            begin(&mut db, "e1", "s1", "token1", "launcher1", 100)
        });
        let b = barrier.clone();
        let stop = thread::spawn(move || {
            let mut db = Connection::open(file).unwrap();
            db.busy_timeout(Duration::from_secs(5)).unwrap();
            b.wait();
            cancel(&mut db, "e1", "s1", 101)
        });
        barrier.wait();
        let launch = launch.join().unwrap();
        let stop = stop.join().unwrap();
        let db = f.connection();
        assert!(launch.is_ok());
        match stop {
            Ok(status) => assert_eq!(status, "cancel_pending"),
            Err(error) => assert_eq!(error, "handoff_unfenced"),
        }
        assert_eq!(state(&db), "leased");
        assert_ne!(state(&db), "delivered");
    }

    #[test]
    fn receipt_survives_crash_without_implicit_delivery() {
        let f = Fixture::new();
        {
            let mut db = f.connection();
            begin(&mut db, "e1", "s1", "token1", "launcher1", 100).unwrap();
            record_receipt(&mut db, "e1", "s1", "token1", "launcher1", "r1", 101).unwrap();
        }
        let mut db = f.connection();
        assert_eq!(state(&db), "leased");
        assert_eq!(
            get(&db, "e1").unwrap().unwrap().receipt.as_deref(),
            Some("r1")
        );
        acknowledge(&mut db, "e1", "s1", "token1", "launcher1", "r1", 102).unwrap();
        assert_eq!(state(&db), "delivered");
    }

    #[test]
    fn concurrent_acknowledge_and_cancel_keep_a_stop_fence() {
        let f = Fixture::new();
        let file = f.0.join("orchestration.sqlite");
        {
            let mut db = f.connection();
            begin(&mut db, "e1", "s1", "token1", "launcher1", 100).unwrap();
            record_receipt(&mut db, "e1", "s1", "token1", "launcher1", "r1", 101).unwrap();
        }
        let barrier = Arc::new(Barrier::new(3));
        let b = barrier.clone();
        let path = file.clone();
        let ack = thread::spawn(move || {
            let mut db = Connection::open(path).unwrap();
            db.busy_timeout(Duration::from_secs(5)).unwrap();
            b.wait();
            acknowledge(&mut db, "e1", "s1", "token1", "launcher1", "r1", 102)
        });
        let b = barrier.clone();
        let stop = thread::spawn(move || {
            let mut db = Connection::open(file).unwrap();
            db.busy_timeout(Duration::from_secs(5)).unwrap();
            b.wait();
            cancel(&mut db, "e1", "s1", 103)
        });
        barrier.wait();
        let ack = ack.join().unwrap();
        assert_eq!(stop.join().unwrap().unwrap(), "cancel_pending");
        let mut db = f.connection();
        assert_eq!(get(&db, "e1").unwrap().unwrap().state, "cancel_pending");
        assert_eq!(state(&db), if ack.is_ok() { "delivered" } else { "leased" });
        assert!(
            finish_cancel(&mut db, "e1", "s1", "token1", "launcher1", false, true, 104).is_err()
        );
        finish_cancel(&mut db, "e1", "s1", "token1", "launcher1", true, true, 105).unwrap();
        assert_eq!(
            state(&db),
            if ack.is_ok() {
                "delivered"
            } else {
                "cancelled"
            }
        );
    }

    #[test]
    fn triggers_protect_against_preexisting_connection_and_roll_back_temporary_authority() {
        let f = Fixture::new();
        let mut current = f.connection();
        current.execute_batch("DROP TRIGGER orchestration_handoff_outbox_update; DROP TRIGGER orchestration_handoff_outbox_delete; DROP TRIGGER orchestration_handoff_outbox_insert; DROP TABLE orchestration_handoff_fences;").unwrap();
        let legacy = f.connection();
        let mut precompiled = legacy
            .prepare("UPDATE orchestration_outbox SET state='pending' WHERE id='e1'")
            .unwrap();
        initialize(&current).unwrap();
        begin(&mut current, "e1", "s1", "token1", "launcher1", 100).unwrap();
        assert!(precompiled
            .execute([])
            .unwrap_err()
            .to_string()
            .contains("HANDOFF_FENCED"));
        assert!(legacy
            .execute("DELETE FROM orchestration_outbox WHERE id='e1'", [])
            .unwrap_err()
            .to_string()
            .contains("HANDOFF_FENCED"));
        {
            let tx = current
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .unwrap();
            tx.execute("UPDATE orchestration_handoff_fences SET state='committing_cancel' WHERE entry_id='e1'", []).unwrap();
            tx.execute(
                "UPDATE orchestration_outbox SET state='cancelled' WHERE id='e1'",
                [],
            )
            .unwrap();
            // Simulates a crash before the final fence state and COMMIT.
        }
        assert_eq!(
            get(&current, "e1").unwrap().unwrap().state,
            "launch_reserved"
        );
        assert_eq!(state(&current), "leased");
        assert!(
            precompiled.execute([]).is_err(),
            "rolled-back authority must not remain usable"
        );
    }

    #[test]
    fn legacy_expiry_and_ack_skip_fenced_entries_but_process_unfenced_entries() {
        let f = Fixture::new();
        let mut db = f.connection();
        begin(&mut db, "e1", "s1", "token1", "launcher1", 100).unwrap();
        let item = json!({"id":"e2","sessionId":"s2","state":"leased","sequence":2,"leasedUntil":1000,"attempts":1,"leaseTokenHash":hash("token2")});
        write_record_json(&db, "outbox", "e2", &item.to_string()).unwrap();
        let params = json!({"at":2000,"maxAttempts":3,"baseBackoffMs":100,"maxBackoffMs":1000});
        let (changes, recovered, _) = super::super::outbox_recover::recover(&db, &params).unwrap();
        assert_eq!(recovered, 1);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].0, "e2");
        let mut request = params.clone();
        request["action"] = json!("ack");
        request["id"] = json!("e1");
        request["tokenJson"] = json!("\"token1\"");
        let result = super::super::outbox_recover::plan(&db, &request).unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(result["resultJson"].as_str().unwrap())
                .unwrap()["code"],
            "handoff_fenced"
        );
        assert_eq!(state(&db), "leased");
    }

    #[test]
    fn receipt_compaction_skips_a_protected_delivered_row() {
        let f = Fixture::new();
        let db = f.connection();
        db.execute("UPDATE orchestration_outbox SET state='delivered',data_json=?1 WHERE id='e1'", [json!({"id":"e1","sessionId":"s1","state":"delivered","sequence":1,"payload":{"message":"keep"}}).to_string()]).unwrap();
        db.execute("INSERT INTO orchestration_handoff_fences VALUES ('e1','s1',?1,'launcher1','delivered','r1',100)", [hash("token1")]).unwrap();
        db.execute("INSERT INTO orchestration_outbox(id,data_json,session_id,state,sequence) VALUES ('e2',?1,'s2','delivered',2)", [json!({"id":"e2","sessionId":"s2","state":"delivered","sequence":2,"payload":{"message":"compact"}}).to_string()]).unwrap();
        let result = super::super::receipts::compact(&db, 100).unwrap();
        assert_eq!(result["compactedRecords"], 1);
        let refs: (i64, i64) = (
            db.query_row(
                "SELECT body_ref FROM orchestration_outbox WHERE id='e1'",
                [],
                |r| r.get(0),
            )
            .unwrap(),
            db.query_row(
                "SELECT body_ref FROM orchestration_outbox WHERE id='e2'",
                [],
                |r| r.get(0),
            )
            .unwrap(),
        );
        assert_eq!(refs, (0, 1));
    }

    #[test]
    fn legacy_store_claim_ack_release_and_draft_delete_respect_fence() {
        use crate::orchestration_retention::RetentionPolicy;
        let f = Fixture::new();
        let path = f.0.join("legacy-store.sqlite");
        let mut store =
            super::super::Store::open(path.to_str().unwrap(), None, 1, RetentionPolicy::default())
                .unwrap();
        initialize(store.conn().unwrap()).unwrap();
        for (id, sequence) in [("e1", 1), ("e2", 2)] {
            let item = json!({"id":id,"sessionId":"s1","state":"leased","sequence":sequence,"leasedUntil":1000,"leaseTokenHash":hash("token1"),"payload":{"type":"session.work"}});
            write_record_json(store.conn().unwrap(), "outbox", id, &item.to_string()).unwrap();
        }
        begin(
            store.connection.as_mut().unwrap(),
            "e1",
            "s1",
            "token1",
            "launcher1",
            100,
        )
        .unwrap();
        let input =
            json!({"entryId":"e1","sessionId":"s1","leaseToken":"token1","at":101,"updatedAt":101});
        assert_eq!(
            super::super::schedule_claim::commit(&mut store, &input).unwrap()["result"]["code"],
            "handoff_fenced"
        );
        assert_eq!(
            super::super::schedule_claim::handoff(&mut store, &input).unwrap()["result"]
                ["acknowledged"]["code"],
            "handoff_fenced"
        );
        assert_eq!(
            super::super::schedule_claim::release_chat(&mut store, &input).unwrap_err(),
            "handoff_fenced"
        );
        let header = store.request("begin", &serde_json::Value::Null).unwrap();
        let mut next = header.clone();
        next["revision"] = json!(header["revision"].as_u64().unwrap() + 1);
        next["updatedAt"] = json!(102);
        let draft = |id: &str| json!({"expectedRevision":header["revision"],"state":next,"changes":[{"collection":"outbox","key":id,"deleted":true}]});
        assert!(store
            .request("prepare", &draft("e1"))
            .unwrap_err()
            .contains("HANDOFF_FENCED"));
        assert_eq!(state(store.conn().unwrap()), "leased");
        store.request("prepare", &draft("e2")).unwrap();
        store.request("commit", &serde_json::Value::Null).unwrap();
        assert!(record::get_json(store.conn().unwrap(), "outbox", "e2", &[])
            .unwrap()
            .is_none());
        store.request("close", &serde_json::Value::Null).unwrap();
    }

    fn pending_store(f: &Fixture) -> super::super::Store {
        use crate::orchestration_retention::RetentionPolicy;
        let path = f.0.join("claim-store.sqlite");
        let store =
            super::super::Store::open(path.to_str().unwrap(), None, 1, RetentionPolicy::default())
                .unwrap();
        let item = json!({"id":"e1","sessionId":"s1","state":"pending","sequence":1,"attempts":0,"availableAt":0,"directRun":true,
            "payload":{"type":"session.work","source":"task-shell","taskId":"t1","message":"work","options":{"nativeShellWork":true}}});
        write_record_json(store.conn().unwrap(), "outbox", "e1", &item.to_string()).unwrap();
        write_record_json(
            store.conn().unwrap(),
            "sessionSchedules",
            "s1",
            &json!({"sessionId":"s1","state":"idle","active":null,"classifyState":"D"}).to_string(),
        )
        .unwrap();
        store
    }

    #[test]
    fn opt_in_claim_and_fence_commit_together_and_survive_restart() {
        let f = Fixture::new();
        let mut store = pending_store(&f);
        let pick = store.request("scheduleClaimChat", &json!({"sessionId":"s1","taskId":"t1","workerId":"w1","at":100,"handoffFence":true})).unwrap();
        let token = pick["leaseToken"].as_str().unwrap().to_string();
        let launcher = pick["launcherId"].as_str().unwrap().to_string();
        assert_eq!(state(store.conn().unwrap()), "leased");
        assert_eq!(
            get(store.conn().unwrap(), "e1").unwrap().unwrap().state,
            "launch_reserved"
        );
        store.request("close", &serde_json::Value::Null).unwrap();
        let path = f.0.join("claim-store.sqlite");
        let mut reopened = super::super::Store::open(
            path.to_str().unwrap(),
            None,
            1,
            crate::orchestration_retention::RetentionPolicy::default(),
        )
        .unwrap();
        let inspected = reopened
            .request(
                "scheduleHandoffFenceExperimental",
                &json!({"action":"inspect","entryId":"e1","sessionId":"s1"}),
            )
            .unwrap();
        assert_eq!(inspected["state"], "launch_reserved");
        assert_eq!(inspected["launcherId"], launcher);
        let cancelled = reopened
            .request(
                "scheduleHandoffFenceExperimental",
                &json!({"action":"cancel","entryId":"e1","sessionId":"s1","at":101}),
            )
            .unwrap();
        assert_eq!(cancelled["state"], "cancel_pending");
        let stop = json!({"action":"finishCancel","entryId":"e1","sessionId":"s1","leaseToken":token,"launcherId":launcher,"launcherClosed":false,"runnerStopped":true,"at":102});
        assert_eq!(
            reopened
                .request("scheduleHandoffFenceExperimental", &stop)
                .unwrap_err(),
            "handoff_cancel_unsettled"
        );
        assert_eq!(state(reopened.conn().unwrap()), "leased");
        reopened.request("close", &serde_json::Value::Null).unwrap();
    }

    #[test]
    fn fenced_handoff_needs_receipt_and_replays_after_commit() {
        let f = Fixture::new();
        let mut store = pending_store(&f);
        let pick = store.request("scheduleClaimChat", &json!({"sessionId":"s1","taskId":"t1","workerId":"w1","at":100,"handoffFence":true})).unwrap();
        let token = pick["leaseToken"].as_str().unwrap();
        let launcher = pick["launcherId"].as_str().unwrap();
        let mut input = json!({"entryId":"e1","sessionId":"s1","leaseToken":token,"launcherId":launcher,"receiptId":"durable-r1","at":101,"updatedAt":101,"handoffFence":true});
        assert_eq!(
            store.request("scheduleHandoff", &input).unwrap()["result"]["acknowledged"]["ok"],
            false
        );
        assert_eq!(state(store.conn().unwrap()), "leased");
        store.request("scheduleHandoffFenceExperimental", &json!({"action":"recordReceipt","entryId":"e1","sessionId":"s1","leaseToken":token,"launcherId":launcher,"receiptId":"durable-r1","at":102})).unwrap();
        input["at"] = json!(103);
        input["updatedAt"] = json!(103);
        let result = store.request("scheduleHandoff", &input).unwrap();
        let result: serde_json::Value =
            serde_json::from_str(result["resultJson"].as_str().unwrap()).unwrap();
        assert_eq!(result["acknowledged"]["ok"], true);
        assert_eq!(state(store.conn().unwrap()), "delivered");
        assert_eq!(
            get(store.conn().unwrap(), "e1").unwrap().unwrap().state,
            "delivered"
        );
        assert_eq!(
            store.request("scheduleHandoff", &input).unwrap()["result"]["acknowledged"]
                ["duplicate"],
            true
        );
        store.request("close", &serde_json::Value::Null).unwrap();
    }

    #[test]
    fn legacy_claim_remains_unfenced_and_retains_original_response_shape() {
        let f = Fixture::new();
        let mut store = pending_store(&f);
        assert_eq!(
            store
                .request(
                    "scheduleHandoffFenceExperimental",
                    &json!({"action":"inspect","entryId":"e1","sessionId":"s1"})
                )
                .unwrap(),
            serde_json::Value::Null
        );
        assert_eq!(
            store
                .request(
                    "scheduleHandoffFenceExperimental",
                    &json!({"action":"invalid"})
                )
                .unwrap_err(),
            "handoff_action_invalid"
        );
        assert!(!initialized(store.conn().unwrap()).unwrap());
        let pick = store
            .request(
                "scheduleClaimChat",
                &json!({"sessionId":"s1","taskId":"t1","workerId":"w1","at":100}),
            )
            .unwrap();
        assert_eq!(pick["entryId"], "e1");
        assert!(pick.get("launcherId").is_none());
        assert!(!protected(store.conn().unwrap(), "e1").unwrap());
        assert!(!initialized(store.conn().unwrap()).unwrap());
        store.request("close", &serde_json::Value::Null).unwrap();
    }

    #[test]
    fn real_fenced_claim_and_cancel_compete_atomically_across_store_connections() {
        let f = Fixture::new();
        let mut seed = pending_store(&f);
        seed.request(
            "scheduleHandoffFenceExperimental",
            &json!({"action":"initialize"}),
        )
        .unwrap();
        seed.request("close", &serde_json::Value::Null).unwrap();
        let file = f.0.join("claim-store.sqlite");
        let barrier = Arc::new(Barrier::new(3));
        let path = file.clone();
        let gate = barrier.clone();
        let claim = thread::spawn(move || {
            let mut store = super::super::Store::open(
                path.to_str().unwrap(),
                None,
                1,
                crate::orchestration_retention::RetentionPolicy::default(),
            )
            .unwrap();
            gate.wait();
            store.request("scheduleClaimChat", &json!({"sessionId":"s1","taskId":"t1","workerId":"w1","at":100,"handoffFence":true}))
        });
        let path = file.clone();
        let gate = barrier.clone();
        let cancel = thread::spawn(move || {
            let mut store = super::super::Store::open(
                path.to_str().unwrap(),
                None,
                1,
                crate::orchestration_retention::RetentionPolicy::default(),
            )
            .unwrap();
            gate.wait();
            store.request(
                "scheduleHandoffFenceExperimental",
                &json!({"action":"cancel","entryId":"e1","sessionId":"s1","at":101}),
            )
        });
        barrier.wait();
        let claim = claim.join().unwrap().unwrap();
        let cancel = cancel.join().unwrap().unwrap();
        let store = super::super::Store::open(
            file.to_str().unwrap(),
            None,
            1,
            crate::orchestration_retention::RetentionPolicy::default(),
        )
        .unwrap();
        if claim.is_null() {
            assert_eq!(cancel["state"], "cancelled");
            assert_eq!(state(store.conn().unwrap()), "cancelled");
        } else {
            assert_eq!(cancel["state"], "cancel_pending");
            assert_eq!(state(store.conn().unwrap()), "leased");
            assert_eq!(
                get(store.conn().unwrap(), "e1").unwrap().unwrap().state,
                "cancel_pending"
            );
        }
    }

    #[test]
    fn generic_claim_plans_commit_atomically_and_allow_proven_late_retry() {
        let f = Fixture::new();
        let mut store = pending_store(&f);
        store
            .request(
                "scheduleHandoffFenceExperimental",
                &json!({"action":"initialize"}),
            )
            .unwrap();
        let header = store.request("begin", &serde_json::Value::Null).unwrap();
        let mut next = header.clone();
        next["revision"] = json!(header["revision"].as_u64().unwrap() + 1);
        next["updatedAt"] = json!(100);
        let mut item = outbox(store.conn().unwrap(), "e1", "s1").unwrap();
        for (key, v) in [
            ("state", V::string("leased")),
            ("leaseTokenHash", V::string(&hash("tok"))),
            ("leasedAt", V::Number(100.)),
            ("leasedUntil", V::Number(200.)),
            ("attempts", V::Number(1.)),
        ] {
            quota_guard::set(&mut item, key, v);
        }
        let base = json!({"expectedRevision":header["revision"],"state":next,"changes":[{"collection":"outbox","key":"e1","valueJson":record::encode(&item).unwrap()}],"handoffFenceClaim":true,"handoffClaims":[]});
        assert_eq!(
            store.request("prepare", &base).unwrap_err(),
            "handoff_missing_claim_fence"
        );
        assert_eq!(state(store.conn().unwrap()), "pending");
        let plan = json!({"entryId":"e1","sessionId":"s1","leaseToken":"bad","launcherId":"launch","at":100});
        let mut attempt = base.clone();
        attempt["handoffClaims"] = json!([plan]);
        assert_eq!(
            store.request("prepare", &attempt).unwrap_err(),
            "handoff_lease_lost"
        );
        assert_eq!(state(store.conn().unwrap()), "pending");
        assert!(get(store.conn().unwrap(), "e1").unwrap().is_none());
        attempt["handoffClaims"][0]["leaseToken"] = json!("tok");
        store.request("prepare", &attempt).unwrap();
        store.request("commit", &serde_json::Value::Null).unwrap();
        let claim = json!({"entryId":"e1","sessionId":"s1","leaseToken":"tok","launcherId":"launch","handoffFence":true,"at":101,"updatedAt":101});
        let accepted = store.request("scheduleClaim", &claim).unwrap();
        let accepted: serde_json::Value =
            serde_json::from_str(accepted["resultJson"].as_str().unwrap()).unwrap();
        assert_eq!(accepted["ok"], true);
        let mut handoff = claim.clone();
        handoff["receiptId"] = json!("r1");
        handoff["at"] = json!(201);
        handoff["updatedAt"] = json!(201);
        assert_eq!(
            store.request("scheduleHandoff", &handoff).unwrap()["result"]["acknowledged"]["ok"],
            false
        );
        store.request("scheduleHandoffFenceExperimental", &json!({"action":"recordReceipt","entryId":"e1","sessionId":"s1","leaseToken":"tok","launcherId":"launch","receiptId":"r1","at":201})).unwrap();
        let result = store.request("scheduleHandoff", &handoff).unwrap();
        let result: serde_json::Value =
            serde_json::from_str(result["resultJson"].as_str().unwrap()).unwrap();
        assert_eq!(result["acknowledged"]["ok"], true);
        assert_eq!(state(store.conn().unwrap()), "delivered");
        assert_eq!(
            store.request("scheduleHandoff", &handoff).unwrap()["result"]["acknowledged"]
                ["duplicate"],
            true
        );
        store.request("close", &serde_json::Value::Null).unwrap();
    }
}
