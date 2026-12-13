//! Compare-and-write commands on the existing orchestration owner connection.
//! A terminal wait or job and its FIFO entry share the same commit.
use super::{
    err, meta, operation_admit, record, set_meta, wakeup, write_record_json, Result, Store,
};
use crate::{auth_security::timing_safe_equal_text, js, random_id};
use rusqlite::{params, Connection, Params, TransactionBehavior};
use serde_json::{json, Value};

fn row(db: &Connection, collection: &str, id: &str) -> Result<Value> {
    let Some(raw) = record::get_json(db, collection, id, &[])? else {
        return Ok(Value::Null);
    };
    Ok(js::to_serde(&record::parse(&raw)?))
}

fn write(db: &Connection, collection: &str, row: &Value) -> Result<()> {
    let id = field(row, "id")?;
    write_record_json(db, collection, id, &super::encode(row)?)?;
    Ok(())
}

fn ids(db: &Connection, sql: &str, args: impl Params) -> Result<Vec<String>> {
    let mut stmt = db.prepare_cached(sql).map_err(err)?;
    let rows = stmt.query_map(args, |row| row.get(0)).map_err(err)?;
    rows.collect::<rusqlite::Result<Vec<_>>>().map_err(err)
}

fn field<'a>(value: &'a Value, name: &str) -> Result<&'a str> {
    value[name]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err(format!("{name} required")))
}

fn failure(code: &str) -> Value {
    json!({"ok":false,"code":code})
}

fn hash(value: &Value) -> Result<String> {
    operation_admit::canonical(&js::from_serde(value)).map(|v| operation_admit::digest(&v))
}

fn enqueue(
    db: &Connection,
    id: &str,
    session: &Value,
    payload: Value,
    source: Value,
    at: i64,
) -> Result<()> {
    let digest = hash(&payload)?;
    let prior = row(db, "outbox", id)?;
    if !prior.is_null() {
        return if prior["sessionId"] == *session && prior["payloadHash"] == digest {
            Ok(())
        } else {
            Err(err("outbox identity conflicts with a previous delivery"))
        };
    }
    let sequence = meta(db, "nextOutboxSequence")?
        .as_u64()
        .filter(|n| *n < 9_007_199_254_740_991)
        .ok_or("outbox sequence exhausted")?;
    write(
        db,
        "outbox",
        &json!({
            "id":id,"sessionId":session,"sequence":sequence,"state":"pending","payload":payload,
            "payloadHash":digest,"source":source,"attempts":0,"availableAt":at,"createdAt":at,
            "updatedAt":at,"leasedAt":null,"leasedUntil":null,"leaseOwner":null,"leaseTokenHash":null,
            "deliveredAt":null,"deadLetterAt":null,"lastError":null,
        }),
    )?;
    set_meta(db, "nextOutboxSequence", &json!(sequence + 1))
}

fn resolve(
    db: &Connection,
    mut wait: Value,
    data: &Value,
    delivery: Value,
    at: i64,
) -> Result<Value> {
    let id = field(&wait, "id")?.to_owned();
    let digest = hash(data)?;
    if wait["status"] == "resolved" {
        let outbox = &wait["outboxId"];
        return Ok(if wait["resolutionPayloadHash"] == digest {
            json!({"ok":true,"idempotent":true,"waitId":id,"outboxId":outbox})
        } else {
            json!({"ok":false,"code":"payload_conflict","statusCode":409,"waitId":id,"outboxId":outbox})
        });
    }
    if wait["status"] != "pending" {
        return Ok(json!({"ok":false,"code":"not_pending","status":wait["status"]}));
    }
    let outbox = format!("wait:{id}");
    let mut payload = json!({
        "type":"wait.resolved","waitId":id,"mode":wait["mode"],"injectPrefix":wait["injectPrefix"],
        "data":data,"deliveryText":delivery,
    });
    for field in ["taskId", "originDispatchId"] {
        if let Some(value) = wait["metadata"].get(field) {
            payload[field] = value.clone();
        }
    }
    if payload["deliveryText"].is_null() {
        let message = super::queue_preview::wait_delivery_text(&js::from_serde(&payload))
            .ok_or("invalid wait result payload")?;
        payload["deliveryText"] = json!(message.to_string_lossy());
    }
    enqueue(
        db,
        &outbox,
        &wait["sessionId"],
        payload,
        json!({"type":"wait","waitId":id}),
        at,
    )?;
    wait["status"] = json!("resolved");
    wait["resolvedAt"] = json!(at);
    wait["updatedAt"] = json!(at);
    wait["resolutionPayloadHash"] = json!(digest);
    wait["outboxId"] = json!(outbox);
    write(db, "waits", &wait)?;
    Ok(json!({"ok":true,"idempotent":false,"waitId":id,"outboxId":outbox}))
}

fn due(wait: &Value, key: &str, at: i64) -> bool {
    wait["metadata"][key]
        .as_f64()
        .is_some_and(|time| time <= at as f64)
}

fn callback(db: &Connection, input: &Value, at: i64) -> Result<Value> {
    let mut wait = row(db, "waits", field(input, "id")?)?;
    if wait.is_null() {
        return Ok(failure("not_found"));
    }
    if wait["mode"] != "callback" {
        return Ok(failure("mode_mismatch"));
    }
    let token = input["token"].as_str().unwrap_or_default();
    let expected = wait["callbackTokenHash"].as_str().unwrap_or_default();
    if !timing_safe_equal_text(
        &expected.to_ascii_lowercase(),
        &operation_admit::digest(token),
    ) {
        return Ok(failure("invalid_token"));
    }
    if wait["status"] == "pending" && due(&wait, "expireAt", at) {
        cancel(db, &mut wait, at, "expired")?;
        return Ok(json!({"ok":false,"code":"not_pending","status":"cancelled"}));
    }
    resolve(db, wait, &input["data"], Value::Null, at)
}

fn withdraw(
    db: &Connection,
    item: &mut Value,
    at: i64,
    actor: &str,
    reason: &str,
) -> Result<Value> {
    let entry = field(item, "id")?.to_owned();
    let session = field(item, "sessionId")?.to_owned();
    let raw = record::get_json(db, "sessionSchedules", &session, &[])?;
    let mut schedule = match raw.as_deref() {
        Some(raw) => record::parse(raw)?,
        None => super::schedule_admit_live::initial_schedule(&session, at as f64),
    };
    use super::schedule_admit_live::{field as js_field, put};
    let active = js_field(&schedule, "active");
    if js_field(&active, "entryId") == js::JsValue::from(entry.as_str())
        || js_field(&active, "deliveryId") == js::JsValue::from(entry.as_str())
        || super::schedule_handoff::protected(db, &entry)?
    {
        return Ok(failure("queued_entry_already_claimed"));
    }
    item["state"] = json!("cancelled");
    item["cancelledAt"] = json!(at);
    item["updatedAt"] = json!(at);
    item["lastError"] = json!(reason);
    write(db, "outbox", item)?;
    if js_field(&schedule, "priorityEntryId") == js::JsValue::from(entry.as_str()) {
        put(&mut schedule, "priorityEntryId", js::JsValue::Null)?;
    }
    put(&mut schedule, "updatedAt", js::JsValue::Number(at as f64))?;
    write_record_json(
        db,
        "sessionSchedules",
        &session,
        &record::encode(&schedule)?,
    )?;
    let queue = super::schedule_admit_live::queue_rows(db, &session, &schedule)?;
    let public = super::schedule_admit_live::public_schedule(db, &schedule, &queue)?;
    Ok(
        json!({"ok":true,"cancelled":{"entryId":entry,"actor":actor,"at":at},
        "schedule":js::to_serde(&public)}),
    )
}

fn cancel(db: &Connection, wait: &mut Value, at: i64, reason: &str) -> Result<Value> {
    match wait["status"].as_str() {
        Some("cancelled") => Ok(json!({"ok":true,"status":"cancelled","idempotent":true})),
        Some("pending") => {
            wait["status"] = json!("cancelled");
            wait["cancelledAt"] = json!(at);
            wait["updatedAt"] = json!(at);
            write(db, "waits", wait)?;
            Ok(json!({"ok":true,"status":"cancelled","idempotent":false}))
        }
        Some("resolved") => {
            let fallback = format!("wait:{}", field(wait, "id")?);
            let entry = wait["outboxId"]
                .as_str()
                .filter(|v| !v.is_empty())
                .unwrap_or(&fallback);
            let mut item = row(db, "outbox", entry)?;
            let owner = &item["source"]["waitId"];
            if item.is_null()
                || item["sessionId"] != wait["sessionId"]
                || (*owner != wait["id"] && !(owner.is_null() && entry == fallback))
                || super::schedule_handoff::protected(db, entry)?
            {
                return Ok(json!({"ok":false,"code":"not_pending","status":"resolved"}));
            }
            let already = match wakeup::wait_withdrawal(item["state"].as_str()) {
                wakeup::WaitWithdrawal::CancelPending => {
                    if withdraw(db, &mut item, at, "wait_recipient", reason)?["ok"] != true {
                        return Ok(json!({"ok":false,"code":"not_pending","status":"resolved"}));
                    }
                    false
                }
                wakeup::WaitWithdrawal::AlreadyCancelled => true,
                wakeup::WaitWithdrawal::NotPending => {
                    return Ok(json!({"ok":false,"code":"not_pending","status":"resolved"}));
                }
            };
            Ok(json!({"ok":true,"status":"cancelled","idempotent":already,
                "withdrawnFromQueue":true}))
        }
        _ => Ok(failure("not_found")),
    }
}

fn related_waits(
    db: &Connection,
    session: &Value,
    key: &str,
    value: &Value,
) -> Result<Vec<String>> {
    ids(db, "SELECT id FROM orchestration_waits WHERE session_id=?1 AND status IN ('pending','resolved')
          AND json_extract(data_json,?2)=?3 ORDER BY id",
        params![session.as_str(), format!("$.metadata.{key}"), value.as_str()])
}

/// Bind a new wait or detached operation to the current FIFO entry. Use
/// indexed owner/entry facts to retract only the older wake-ups in that turn.
pub(super) fn new_registration(db: &Connection, session: &Value, at: i64) -> Result<Value> {
    let session_id = session.as_str().ok_or("session required")?;
    let schedule = record::get_json(db, "sessionSchedules", session_id, &["active".into()])?;
    let active = match schedule {
        Some(raw) => js::to_serde(&record::parse(&raw)?),
        None => Value::Null,
    };
    let Some(entry) = active["entryId"].as_str().or(active["deliveryId"].as_str()) else {
        return Ok(Value::Null);
    };
    let candidates = ids(
        db,
        "SELECT id FROM orchestration_operations WHERE owner_session_id=?1
        AND kind='detached' AND status IN ('completed','failed','interrupted','cancelled')
        AND json_extract(data_json,'$.metadata.createdInEntryId')=?2 ORDER BY id",
        params![session_id, entry],
    )?;
    for op_id in candidates {
        let op = row(db, "operations", &op_id)?;
        if let Some(outbox) = op["resultOutboxId"].as_str() {
            let mut item = row(db, "outbox", outbox)?;
            if item["state"] == "pending"
                && item["sessionId"] == *session
                && item["payload"]["type"] == "detached.result"
                && item["payload"]["operationId"] == op_id
            {
                withdraw(
                    db,
                    &mut item,
                    at,
                    "result_recipient",
                    "superseded_in_same_turn",
                )?;
            }
        }
        for wait_id in related_waits(db, session, "detachedTaskId", &op["externalId"])? {
            let mut wait = row(db, "waits", &wait_id)?;
            if wait["metadata"]["createdInEntryId"] == entry {
                cancel(db, &mut wait, at, "superseded_in_same_turn")?;
            }
        }
    }
    Ok(json!(entry))
}

fn register(db: &Connection, wait: &Value, at: i64) -> Result<Value> {
    let id = field(wait, "id")?;
    let prior = row(db, "waits", id)?;
    let scope = &wait["metadata"]["source"];
    if !prior.is_null() {
        if prior["sessionId"] != wait["sessionId"] || prior["metadata"]["source"] != *scope {
            return Ok(failure("not_found"));
        }
        if prior["mode"] != wait["mode"]
            || !prior["metadata"]["registrationFingerprint"].is_null()
                && prior["metadata"]["registrationFingerprint"]
                    != wait["metadata"]["registrationFingerprint"]
        {
            return Ok(failure("idempotency_conflict"));
        }
        return Ok(json!({"ok":true,"duplicate":true,"wait":prior}));
    }
    if scope == "router-mcp" {
        let pending: u64 = db
            .query_row(
                "SELECT count(*) FROM orchestration_waits WHERE session_id=?1 AND status='pending'
             AND json_extract(data_json,'$.metadata.source')='router-mcp'",
                [wait["sessionId"].as_str()],
                |r| r.get(0),
            )
            .map_err(err)?;
        if pending >= 8 {
            return Ok(failure("external_wait_limit"));
        }
    }
    if !wait["metadata"]["dedupeKey"].is_null() {
        for id in related_waits(
            db,
            &wait["sessionId"],
            "dedupeKey",
            &wait["metadata"]["dedupeKey"],
        )? {
            let mut old = row(db, "waits", &id)?;
            cancel(db, &mut old, at, "superseded_by_dedupe_key")?;
        }
    }
    let mut wait = wait.clone();
    wait["metadata"]["createdInEntryId"] = new_registration(db, &wait["sessionId"], at)?;
    write(db, "waits", &wait)?;
    Ok(json!({"ok":true,"duplicate":false,"wait":wait}))
}

fn claim(db: &Connection, at: i64, recover: bool) -> Result<Value> {
    let mut polls = Vec::new();
    let mut processed = 0;
    let candidates = ids(
        db,
        "SELECT id FROM orchestration_waits WHERE status='pending' AND next_at<=?1
        AND COALESCE(json_extract(data_json,'$.metadata.kind'),'')!='scheduled_message'
        AND (NOT ?2 OR json_extract(data_json,'$.mode') IN ('callback','delay'))
        AND (json_extract(data_json,'$.metadata.pollLeasedUntil') IS NULL OR
             json_extract(data_json,'$.metadata.pollLeasedUntil')<=?1)
        AND (json_extract(data_json,'$.metadata.delayLeasedUntil') IS NULL OR
             json_extract(data_json,'$.metadata.delayLeasedUntil')<=?1)
        ORDER BY next_at,id LIMIT 16",
        params![at, recover],
    )?;
    for id in candidates {
        let mut wait = row(db, "waits", &id)?;
        match wait["mode"].as_str() {
            Some("callback") if due(&wait, "expireAt", at) => {
                cancel(db, &mut wait, at, "expired")?;
            }
            Some("delay") if due(&wait, "dueAt", at) => {
                let reason = wait["metadata"]["reason"].as_str().unwrap_or_default();
                let text = if reason.is_empty() {
                    "🔇【延迟条件已到】请检查当前状态并继续处理。".into()
                } else {
                    format!("🔇【延迟条件已到】{reason}")
                };
                let data = json!({"dueAt":wait["metadata"]["dueAt"],"reason":reason});
                resolve(db, wait, &data, json!(text), at)?;
            }
            Some("poll") if due(&wait, "nextAt", at) => {
                wait["metadata"]["pollLeaseId"] = json!(random_id::random_uuid_v4().map_err(err)?);
                wait["metadata"]["pollLeasedUntil"] = json!(at + 30_000);
                wait["updatedAt"] = json!(at);
                write(db, "waits", &wait)?;
                polls.push(wait);
            }
            _ => continue,
        }
        processed += 1;
    }
    Ok(json!({"polls":polls,"processed":processed}))
}

fn finish_poll(db: &Connection, input: &Value, at: i64) -> Result<Value> {
    let mut wait = row(db, "waits", field(input, "id")?)?;
    if wait["mode"] != "poll"
        || wait["status"] != "pending"
        || wait["metadata"]["pollLeaseId"].as_str() != Some(field(input, "lease")?)
    {
        return Ok(failure("lease_lost"));
    }
    let metadata = &mut wait["metadata"];
    let checks = metadata["checks"].as_u64().unwrap_or(0).saturating_add(1);
    metadata["checks"] = json!(checks);
    metadata["pollLeaseId"] = Value::Null;
    metadata["pollLeasedUntil"] = Value::Null;
    if input["matched"] == true {
        return resolve(db, wait, &input["output"], Value::Null, at);
    }
    if checks >= metadata["maxChecks"].as_u64().unwrap_or(40) {
        let message = json!(format!(
            "[轮询超时] 等待的条件在 {checks} 次检查后仍未满足，请决定是继续等待还是改用其它方式。"
        ));
        return resolve(db, wait, &message, message.clone(), at);
    }
    let interval = metadata["intervalSec"].as_f64().unwrap_or(15.0).max(3.0);
    metadata["nextAt"] = json!(at as f64 + interval * 1000.0);
    wait["updatedAt"] = json!(at);
    write(db, "waits", &wait)?;
    Ok(json!({"ok":true}))
}

fn detached_settle(db: &Connection, input: &Value, at: i64) -> Result<Value> {
    let id = field(input, "id")?;
    let mut op = row(db, "operations", id)?;
    if op["kind"] != "detached" || op["externalId"] != input["externalId"] {
        return Ok(failure("detached_operation_not_found"));
    }
    if is_terminal(&op) {
        return Ok(op);
    }
    if let Some(status) = input["result"]["status"]
        .as_str()
        .filter(|s| super::is_terminal_task_status(s))
    {
        let result = &input["result"];
        let outbox = format!("operation:{id}:result");
        let payload = json!({
            "type":"detached.result","operationId":id,"result":result,"deliveryText":input["deliveryText"],
        });
        let target = &op["resultSessionId"];
        if target.as_str().is_some_and(|s| !s.is_empty()) {
            enqueue(
                db,
                &outbox,
                target,
                payload,
                json!({"type":"operation","kind":"detached","operationId":id}),
                at,
            )?;
            op["resultOutboxId"] = json!(outbox);
        } else {
            op["resultOutboxId"] = Value::Null;
        }
        op["status"] = json!(status);
        op["resultHash"] = json!(hash(result)?);
        op["result"] = result.clone();
        op["resultSettles"] = json!(1);
        op["completedAt"] = json!(at);
        op["lastError"] = result["error"].clone();
    } else if input["running"] == true && (op["status"] != "running" || op["pid"] != input["pid"]) {
        op["status"] = json!("running");
        op["pid"] = input["pid"].clone();
        if op["startedAt"].is_null() {
            op["startedAt"] = json!(at);
        }
    } else {
        return Ok(op);
    }
    op["updatedAt"] = json!(at);
    write(db, "operations", &op)?;
    Ok(op)
}

fn is_terminal(op: &Value) -> bool {
    op["status"]
        .as_str()
        .is_some_and(super::is_terminal_task_status)
}

fn detached_result(db: &Connection, input: &Value, at: i64) -> Result<Value> {
    let id = field(input, "id")?;
    let op = row(db, "operations", id)?;
    if op["kind"] != "detached"
        || op["ownerSessionId"] != input["session"]
        || op["resultSessionId"] != input["session"]
    {
        return Ok(failure("detached_operation_not_found"));
    }
    let mut reply = json!({"ok":true,"operation_id":id,"status":op["status"]});
    let version = &op["resultHash"];
    let Some(ack) = input["version"].as_str() else {
        if !version.is_null() {
            reply["result_version"] = version.clone();
            reply["result"] = op["result"].clone();
        }
        return Ok(reply);
    };
    if version.is_null() {
        return Ok(failure("detached_result_not_ready"));
    }
    if *version != ack {
        return Ok(failure("detached_result_version_mismatch"));
    }
    reply["notification"] = if let Some(outbox) = op["resultOutboxId"].as_str() {
        let mut item = row(db, "outbox", outbox)?;
        if item.is_null() {
            return Ok(failure("detached_notification_not_found"));
        }
        if item["sessionId"] != input["session"]
            || item["payload"]["type"] != "detached.result"
            || item["payload"]["operationId"] != id
        {
            return Ok(failure("detached_notification_mismatch"));
        }
        if item["acknowledgedResultHash"] == ack {
            json!("withdrawn")
        } else if item["state"] == "pending" && !super::schedule_handoff::protected(db, outbox)? {
            item["acknowledgedResultHash"] = json!(ack);
            let change = withdraw(
                db,
                &mut item,
                at,
                "result_recipient",
                "terminal result acknowledged by originating session",
            )?;
            if change["ok"] != true {
                return Ok(change);
            }
            reply["queueChange"] = change;
            json!("withdrawn")
        } else {
            item["state"].clone()
        }
    } else if op.get("resultOutboxId") == Some(&Value::Null) {
        json!("none")
    } else {
        return Ok(failure("detached_notification_not_found"));
    };
    if let Some(external) = op["externalId"].as_str() {
        let candidates = ids(db, "SELECT id FROM orchestration_waits
            WHERE session_id=?1 AND status IN ('pending','resolved') AND json_extract(data_json,'$.mode')='poll'
            AND (json_extract(data_json,'$.metadata.detachedTaskId')=?2 OR
                 json_extract(data_json,'$.metadata.detachedTaskId') IS NULL)
            ORDER BY id", params![input["session"].as_str(), external])?;
        let mut pending = Vec::new();
        let mut cancelled = Vec::new();
        for id in candidates {
            let mut wait = row(db, "waits", &id)?;
            let metadata = &wait["metadata"];
            let bound = metadata["detachedTaskId"].as_str().or_else(|| {
                wakeup::detached_target(metadata["pollUrl"].as_str(), metadata["pollCmd"].as_str())
            });
            if bound != Some(external) {
                continue;
            }
            let change = cancel(db, &mut wait, at, "detached_result_acknowledged")?;
            if change["ok"] == true && change["idempotent"] != true {
                if change["withdrawnFromQueue"] == true {
                    cancelled.push(wait["outboxId"].clone());
                } else {
                    pending.push(id);
                }
            }
        }
        if !cancelled.is_empty() || !pending.is_empty() {
            reply["wakeupChanges"] = json!({"sessionId":input["session"],
                "cancelled":cancelled,"pendingWaitIds":pending,"schedule":null});
        }
    }
    Ok(reply)
}

fn rows(db: &Connection, collection: &str, sql: &str, args: impl Params) -> Result<Value> {
    let entries = ids(db, sql, args)?
        .iter()
        .map(|id| row(db, collection, id))
        .collect::<Result<Vec<_>>>()?;
    Ok(json!(entries))
}

fn inspect_wait(db: &Connection, input: &Value) -> Result<Value> {
    let wait = row(db, "waits", field(input, "id")?)?;
    if wait.is_null()
        || (input["router"] == true
            && (wait["sessionId"] != input["session"]
                || wait["metadata"]["source"] != "router-mcp"))
    {
        return Ok(failure("not_found"));
    }
    Ok(json!({"ok":true,"wait":wait}))
}

pub(super) const DETACHED_ACTIVE_SQL: &str = "SELECT id FROM orchestration_operations
            WHERE kind='detached' AND status IN ('admitted','running') AND id>?1 ORDER BY id LIMIT 64";

// A miss on the indexed superset is conclusive. A hit still enters the
// normal transaction and rechecks leases, ownership and due times there.
pub(super) fn idle_claim(db: &Connection, input: &Value) -> Result<Option<Value>> {
    let at = input["at"].as_i64().ok_or("delivery time required")?;
    let due: bool = db.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM orchestration_waits WHERE status='pending' AND next_at<=?1)"
    ).map_err(err)?.query_row([at], |r| r.get(0)).map_err(err)?;
    if due {
        return Ok(None);
    }
    let mut reply = json!({"polls":[],"processed":0});
    if input["checkDetached"] == true {
        let mut stmt = db.prepare_cached(DETACHED_ACTIVE_SQL).map_err(err)?;
        reply["detachedIdle"] = Value::Bool(!stmt.exists([""]).map_err(err)?);
    }
    Ok(Some(reply))
}

pub(super) fn command(store: &mut Store, action: &str, input: &Value) -> Result<Value> {
    if store.active || store.pending {
        return Err(err("background delivery requires an idle owner connection"));
    }
    let at = input["at"].as_i64().ok_or("delivery time required")?;
    let db = store.connection.as_mut().ok_or("database closed")?;
    match action {
        "backgroundWaitList" => {
            let waits = rows(
                db,
                "waits",
                "SELECT id FROM orchestration_waits
                WHERE session_id=?1 AND status='pending' ORDER BY updated_at DESC,id",
                [field(input, "session")?],
            )?;
            let count = |sql| db.query_row(sql, [], |r| r.get::<_, i64>(0)).map_err(err);
            return Ok(json!({"waits":waits,"stats":{
                "backend":"sqlite","legacyWaits":0,
                "waits":count("SELECT count(*) FROM orchestration_waits WHERE status='pending'")?,
                "resolvedWaits":count("SELECT count(*) FROM orchestration_waits WHERE status='resolved'")?,
                "pendingDeliveries":count("SELECT count(*) FROM orchestration_outbox WHERE state IN ('pending','leased')")?,
                "deadLetters":count("SELECT count(*) FROM orchestration_outbox WHERE state='dead-letter'")?,
            }}));
        }
        "backgroundWaitGet" => return inspect_wait(db, input),
        "backgroundDetachedList" => {
            return rows(
                db,
                "operations",
                "SELECT id FROM orchestration_operations
            WHERE kind='detached' AND (?1 IS NULL OR owner_session_id=?1)
            AND (?2 IS NULL OR json_extract(data_json,'$.externalId')=?2)
            ORDER BY updated_at DESC,id",
                params![input["session"].as_str(), input["externalId"].as_str()],
            )
        }
        "backgroundDetachedActive" => {
            return rows(
                db,
                "operations",
                DETACHED_ACTIVE_SQL,
                [input["after"].as_str().unwrap_or_default()],
            )
        }
        "backgroundDetachedResult" if input["version"].is_null() => {
            return detached_result(db, input, at)
        }
        _ => {}
    }
    let transaction = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(err)?;
    let before = transaction.total_changes();
    let result = match action {
        "backgroundWaitRegister" => register(&transaction, &input["wait"], at)?,
        "backgroundWaitCallback" => callback(&transaction, input, at)?,
        "backgroundWaitCancel" => {
            let checked = inspect_wait(&transaction, input)?;
            if checked["ok"] == true {
                cancel(
                    &transaction,
                    &mut checked["wait"].clone(),
                    at,
                    "wait_cancelled",
                )?
            } else {
                checked
            }
        }
        "backgroundWaitClaim" => claim(&transaction, at, input["recover"] == true)?,
        "backgroundWaitFinish" => finish_poll(&transaction, input, at)?,
        "backgroundDetachedSettle" => detached_settle(&transaction, input, at)?,
        "backgroundDetachedResult" => detached_result(&transaction, input, at)?,
        _ => return Err(err("unknown background delivery command")),
    };
    if transaction.total_changes() != before {
        let revision = meta(&transaction, "revision")?
            .as_u64()
            .filter(|n| *n < 9_007_199_254_740_991)
            .ok_or("delivery revision exhausted")?;
        set_meta(&transaction, "revision", &json!(revision + 1))?;
        set_meta(&transaction, "updatedAt", &json!(at))?;
    }
    transaction.commit().map_err(err)?;
    Ok(result)
}
