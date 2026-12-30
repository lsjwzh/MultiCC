//! Transactional operation and timer endpoints of the standalone scheduler.
use super::{
    err, meta, operation_admit, record,
    schedule_admit_live::{field, is, put},
    set_meta, write_record_json, Result, Store,
};
use crate::js::{from_serde, to_serde, JsValue as V};
use rusqlite::{params, Connection, TransactionBehavior};
use serde_json::{json, Value};

pub(super) fn row(db: &Connection, table: &str, id: &str) -> Result<V> {
    let Some(raw) = record::get_json(db, table, id, &[])? else {
        return Ok(V::Null);
    };
    record::parse(&raw)
}

pub(super) fn write(db: &Connection, table: &str, id: &str, value: &V) -> Result<()> {
    write_record_json(db, table, id, &record::encode(value)?)?;
    Ok(())
}

pub(super) fn bump(db: &Connection, at: i64) -> Result<()> {
    let next = meta(db, "revision")?
        .as_u64()
        .filter(|rev| *rev < 9_007_199_254_740_991)
        .ok_or("schedule revision exhausted")?
        + 1;
    set_meta(db, "revision", &json!(next))?;
    set_meta(db, "updatedAt", &json!(at))
}

fn text<'a>(input: &'a Value, name: &str) -> Result<&'a str> {
    input[name]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("{name} required"))
}

fn terminal(op: &V) -> bool {
    ["completed", "failed", "cancelled", "interrupted"]
        .iter()
        .any(|status| is(&field(op, "status"), status))
}

fn public(op: &V) -> Value {
    let mut value = to_serde(op);
    if let Some(fields) = value.as_object_mut() {
        for field in ["requestHash", "idempotencyKeyHash", "resultHash"] {
            fields.remove(field);
        }
    }
    value
}

/// Sessions with due work the scheduler can actually claim.
///
/// A pending row parked behind the session's still-open user question
/// (`blockedByUserInput` equal to the unresolved pending request id) is skipped
/// by `select`, so waking its session only re-runs a claim that cannot succeed.
/// That used to happen every second for as long as the question stayed open.
/// Once the question is resolved or replaced the row is no longer excluded.
const READY_SESSIONS_SQL: &str = "SELECT DISTINCT o.session_id FROM orchestration_outbox o
    WHERE o.state='pending' AND o.available_at<=?1 AND o.session_id IS NOT NULL
    AND json_extract(o.data_json,'$.payload.type') IN
        ('dispatch.request','dispatch.result','session.work','wait.result','wait.callback','wait.resolved','detached.result','task.interrupted')
    AND NOT EXISTS (
        SELECT 1 FROM orchestration_session_work_state w
        WHERE w.session_id=o.session_id
        AND json_extract(o.data_json,'$.blockedByUserInput') IS NOT NULL
        AND json_valid(w.pending_question_json)
        AND json_extract(w.pending_question_json,'$.requestId')=json_extract(o.data_json,'$.blockedByUserInput')
        AND COALESCE(json_extract(w.pending_question_json,'$.resolved'),0)<>1)
    ORDER BY o.session_id";

fn query_ids<P: rusqlite::Params>(db: &Connection, sql: &str, args: P) -> Result<Vec<String>> {
    let mut query = db.prepare_cached(sql).map_err(err)?;
    let ids = query
        .query_map(args, |row| row.get(0))
        .map_err(err)?
        .collect::<std::result::Result<_, _>>()
        .map_err(err)?;
    Ok(ids)
}

fn failure(code: &str) -> Value {
    json!({"ok":false,"code":code})
}

/// Session ids that currently have at least one non-terminal dispatch targeted
/// at them (`spec.chatId`), regardless of which machine originated it. The
/// cross-machine roster uses this to keep rescued/archived sessions visible
/// while work is still parked on them.
fn active_dispatch_targets(db: &Connection) -> Result<Vec<String>> {
    let mut stmt = db
        .prepare_cached(
            "SELECT DISTINCT json_extract(data_json,'$.spec.chatId') AS sid
             FROM orchestration_operations
             WHERE kind='dispatch' AND json_valid(data_json)
               AND json_extract(data_json,'$.spec.chatId') IS NOT NULL
               AND status NOT IN ('completed','failed','interrupted','cancelled')
             ORDER BY sid",
        )
        .map_err(err)?;
    let rows = stmt
        .query_map([], |row| row.get::<_, Option<String>>(0))
        .map_err(err)?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(err)?;
    Ok(rows.into_iter().flatten().collect())
}

fn dispatch_status(db: &Connection, input: &Value) -> Result<Value> {
    if let Some(id) = input["operationId"].as_str() {
        let op = row(db, "operations", id)?;
        return Ok(if is(&field(&op, "kind"), "dispatch") {
            projected(db, &op, &mut std::collections::HashMap::new())?
        } else {
            Value::Null
        });
    }
    let session = text(input, "sessionId")?;
    let relation = input["relation"].as_str().unwrap_or("owner");
    let target_filter = input["targetId"].as_str();
    let active_only = input["activeOnly"] == true;
    let limit = input["limit"].as_u64().unwrap_or(50).clamp(1, 200);
    let rows: Vec<(String, String)> = match relation {
        "owner" => {
            let mut stmt = db
                .prepare_cached(
                    "SELECT id, data_json FROM orchestration_operations
                     WHERE kind='dispatch' AND owner_session_id=?1
                       AND (?2 IS NULL OR json_extract(data_json,'$.spec.targetId')=?2)
                       AND (NOT ?3 OR status NOT IN ('completed','failed','cancelled','interrupted'))
                     ORDER BY updated_at DESC, id LIMIT ?4",
                )
                .map_err(err)?;
            let out = stmt
                .query_map(params![session, target_filter, active_only, limit], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .map_err(err)?
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(err)?;
            out
        }
        "target" => {
            let mut stmt = db
                .prepare_cached(
                    "SELECT id, data_json FROM orchestration_operations
                     WHERE kind='dispatch' AND json_valid(data_json)
                       AND json_extract(data_json,'$.spec.chatId')=?1
                       AND (?2 IS NULL OR json_extract(data_json,'$.spec.targetId')=?2)
                       AND (NOT ?3 OR status NOT IN ('completed','failed','cancelled','interrupted'))
                     ORDER BY updated_at DESC, id LIMIT ?4",
                )
                .map_err(err)?;
            let out = stmt
                .query_map(params![session, target_filter, active_only, limit], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .map_err(err)?
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(err)?;
            out
        }
        _ => {
            // Push LIMIT into each indexed branch, UNION only tiny (id, updated_at),
            // then PK-join data_json for the final rows (avoids sorting large JSON blobs).
            let mut stmt = db
                .prepare_cached(
                    "SELECT o.id, o.data_json FROM (
                         SELECT id, updated_at FROM (
                             SELECT id, updated_at FROM (
                                 SELECT id, updated_at FROM orchestration_operations
                                 WHERE kind='dispatch' AND owner_session_id=?1
                                   AND (?2 IS NULL OR json_extract(data_json,'$.spec.targetId')=?2)
                                   AND (NOT ?3 OR status NOT IN ('completed','failed','cancelled','interrupted'))
                                 ORDER BY updated_at DESC, id LIMIT ?4
                             )
                             UNION
                             SELECT id, updated_at FROM (
                                 SELECT id, updated_at FROM orchestration_operations
                                 WHERE kind='dispatch' AND json_valid(data_json)
                                   AND json_extract(data_json,'$.spec.chatId')=?1
                                   AND (?2 IS NULL OR json_extract(data_json,'$.spec.targetId')=?2)
                                   AND (NOT ?3 OR status NOT IN ('completed','failed','cancelled','interrupted'))
                                 ORDER BY updated_at DESC, id LIMIT ?4
                             )
                         )
                         ORDER BY updated_at DESC, id LIMIT ?4
                     ) matched JOIN orchestration_operations o ON o.id = matched.id
                     ORDER BY matched.updated_at DESC, matched.id",
                )
                .map_err(err)?;
            let out = stmt
                .query_map(params![session, target_filter, active_only, limit], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .map_err(err)?
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(err)?;
            out
        }
    };
    let mut queue_cache = std::collections::HashMap::new();
    let mut items = Vec::with_capacity(rows.len());
    for (_, raw) in rows {
        let op = record::parse(&raw)?;
        items.push(projected(db, &op, &mut queue_cache)?);
    }
    Ok(json!(items))
}

fn dispatch_by_key(db: &Connection, input: &Value) -> Result<Value> {
    let owner = text(input, "sessionId")?;
    let key = operation_admit::digest(text(input, "idempotencyKey")?);
    let ids = query_ids(
        db,
        "SELECT id FROM orchestration_operations WHERE owner_session_id=?1 AND kind='dispatch'
          AND json_extract(data_json,'$.idempotencyKeyHash')=?2 ORDER BY id LIMIT 1",
        params![owner, key],
    )?;
    match ids.first() {
        Some(id) => projected(
            db,
            &row(db, "operations", id)?,
            &mut std::collections::HashMap::new(),
        ),
        None => Ok(Value::Null),
    }
}

fn projected(
    db: &Connection,
    op: &V,
    queue_cache: &mut std::collections::HashMap<String, (V, Vec<V>)>,
) -> Result<Value> {
    let mut value = public(op);
    // Terminal dispatches never sit in a live queue; skip sessionSchedules/outbox reads.
    if terminal(op) {
        value["queueState"] = json!("terminal");
        return Ok(value);
    }
    let target = value["spec"]["chatId"].as_str().unwrap_or_default();
    let (schedule, queue) = if let Some(cached) = queue_cache.get(target) {
        cached
    } else {
        let schedule = row(db, "sessionSchedules", target)?;
        let queue = super::schedule_admit_live::queue_rows(db, target, &schedule)?;
        queue_cache
            .entry(target.to_owned())
            .or_insert((schedule, queue))
    };
    let request = value["requestOutboxId"].as_str().unwrap_or_default();
    let position = queue
        .iter()
        .position(|item| is(&field(item, "id"), request));
    let active = is(&field(&field(schedule, "active"), "deliveryId"), request);
    value["queueState"] = json!(if active {
        "started"
    } else if position.is_some() {
        "queued"
    } else if value["status"] == "running" {
        "running"
    } else {
        "unknown"
    });
    if let Some(position) = position {
        value["queuePosition"] = json!(position + 1);
        value["queueLength"] = json!(queue.len());
    }
    Ok(value)
}

/// A short, greppable prefix for a failed dispatch result (`[429 · 可重试]`)
/// so the Master can route on the typed cause without parsing worker prose.
/// Empty when the turn carried no structured API error.
fn failure_tag(result: &Value) -> String {
    if result["status"] == "completed" {
        return String::new();
    }
    let mut parts: Vec<String> = Vec::new();
    match &result["errorCategory"] {
        Value::String(text) if !text.is_empty() => parts.push(text.clone()),
        Value::Number(code) => parts.push(code.to_string()),
        _ => {}
    }
    if let Some(name) = result["providerName"]
        .as_str()
        .or(result["providerId"].as_str())
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        parts.push(name.to_owned());
    }
    if let Some(retryable) = result["retryable"].as_bool() {
        parts.push(
            if retryable {
                "可重试"
            } else {
                "不可重试"
            }
            .to_owned(),
        );
    }
    if parts.is_empty() {
        return String::new();
    }
    format!("[{}] ", parts.join(" · "))
}

fn enqueue_result(
    db: &Connection,
    op: &V,
    id: &str,
    result: &V,
    at: i64,
    version: u64,
    corrected: bool,
) -> Result<V> {
    if is(&field(result, "status"), "cancelled") {
        return Ok(V::Null);
    }
    let spec = field(op, "spec");
    if !field(&spec, "remoteMasterMachineId").is_nullish()
        || !["async", "tool"]
            .iter()
            .any(|mode| is(&field(&spec, "resultMode"), mode))
    {
        return Ok(V::Null);
    }
    let session = field(op, "resultSessionId");
    if !matches!(&session, V::String(s) if !s.is_empty()) {
        return Ok(V::Null);
    }
    let sequence = meta(db, "nextOutboxSequence")?
        .as_u64()
        .filter(|n| *n < 9_007_199_254_740_991)
        .ok_or("outbox sequence exhausted")?;
    let outbox = if version == 1 {
        format!("operation:{id}:result")
    } else {
        format!("operation:{id}:result:{version}")
    };
    let result = to_serde(result);
    let target = to_serde(&field(&spec, "targetId"));
    let label = target.as_str().unwrap_or_default();
    let detail = result["error"]
        .as_str()
        .or(result["text"].as_str())
        .unwrap_or_default();
    let tag = failure_tag(&result);
    let correction = if corrected {
        "📜 dispatch 迟到回执（已校正此前的自动判失败）\n"
    } else {
        ""
    };
    let failed = if result["status"] == "completed" {
        ""
    } else {
        "❌ "
    };
    let payload = from_serde(&json!({
        "type":"dispatch.result", "operationId":id, "targetId":target, "result":result,
        "deliveryText":
            format!("{correction}📜 dispatch 结果回流 [{label}]: {failed}{tag}{detail}"),
    }));
    let hash = operation_admit::digest(&operation_admit::canonical(&payload)?);
    let mut item = from_serde(&json!({
        "id":outbox,"sequence":sequence,"state":"pending","attempts":0,"payloadHash":hash,
        "source":{"type":"operation","operationId":id,"kind":"dispatch"},
        "availableAt":at,"createdAt":at,"updatedAt":at,
    }));
    put(&mut item, "sessionId", session)?;
    put(&mut item, "payload", payload)?;
    write(db, "outbox", &outbox, &item)?;
    set_meta(db, "nextOutboxSequence", &json!(sequence + 1))?;
    Ok(V::string(&outbox))
}

pub(super) fn finish(
    db: &Connection,
    id: &str,
    op: &mut V,
    result: V,
    at: i64,
    corrected: bool,
) -> Result<()> {
    let status = field(&result, "status");
    let hash = operation_admit::digest(&operation_admit::canonical(&result)?);
    let prior = to_serde(&field(op, "resultSettles"))
        .as_f64()
        .unwrap_or(if corrected { 1.0 } else { 0.0 });
    let version = (prior as u64)
        .checked_add(1)
        .ok_or("dispatch result version exhausted")?;
    let outbox = enqueue_result(db, op, id, &result, at, version, corrected)?;
    let clock = from_serde(&json!(at));
    let error = result.get("error").cloned().unwrap_or(V::Null);
    if is(&status, "cancelled") {
        put(op, "cancelledAt", clock.clone())?;
    }
    for (name, value) in [
        ("status", status),
        ("resultOutboxId", outbox),
        ("resultSettles", V::Number(version as f64)),
        ("lastError", error),
        ("result", result),
        ("resultHash", V::string(&hash)),
        ("completedAt", clock.clone()),
        ("updatedAt", clock),
    ] {
        put(op, name, value)?;
    }
    write(db, "operations", id, op)
}

pub(super) fn finish_delivery(
    db: &Connection,
    session: &str,
    entry: &str,
    result: &Value,
    at: i64,
) -> Result<()> {
    let item = row(db, "outbox", entry)?;
    let payload = field(&item, "payload");
    if !is(&field(&payload, "type"), "dispatch.request") {
        return Ok(());
    }
    let Some(id) = to_serde(&field(&payload, "operationId"))
        .as_str()
        .map(ToOwned::to_owned)
    else {
        return Err("missing dispatch operation".into());
    };
    let mut op = row(db, "operations", &id)?;
    if !is(&field(&op, "requestOutboxId"), entry)
        || !is(&field(&field(&op, "spec"), "chatId"), session)
    {
        return Err("dispatch execution binding changed".into());
    }
    if terminal(&op) {
        return Ok(());
    }
    let result = outcome(&op, result);
    finish(db, &id, &mut op, result, at, false)
}

fn outcome(op: &V, result: &Value) -> V {
    let mut result = result.clone();
    if result["status"] == "cancelled" && !field(op, "cancelRequestedAt").is_nullish() {
        result["source"] = json!("dispatch_cancel");
        result["error"] = to_serde(&field(op, "cancelReason"));
    }
    let mode = to_serde(&field(&field(op, "spec"), "resultMode"));
    if matches!(mode.as_str(), Some("async" | "tool"))
        && result["source"] == "turn_end"
        && result["status"] != "cancelled"
    {
        result["status"] = json!("failed");
        result["source"] = json!("missing_dispatch_slave");
        result["error"] = json!("The dispatched turn ended without calling dispatch_slave.");
    }
    from_serde(&result)
}

fn settle(db: &Connection, input: &Value, at: i64) -> Result<Value> {
    let id = text(input, "operationId")?;
    let mut op = row(db, "operations", id)?;
    if !is(&field(&op, "kind"), "dispatch") {
        return Ok(failure("operation_not_found"));
    }
    let spec = field(&op, "spec");
    let session = text(input, "sessionId")?;
    let cancel = input["action"] == "cancel";
    let scope = if cancel {
        field(&op, "ownerSessionId")
    } else {
        field(&spec, "chatId")
    };
    if !is(&scope, session) {
        return Ok(failure("forbidden"));
    }
    let mode = field(&spec, "resultMode");
    if !cancel && !["async", "tool"].iter().any(|value| is(&mode, value)) {
        return Ok(failure("invalid_result_mode"));
    }
    let prior_source = to_serde(&field(&field(&op, "result"), "source"));
    let missing = prior_source
        .as_str()
        .is_some_and(super::is_correctable_failure_source);
    if !cancel && !field(&op, "cancelRequestedAt").is_nullish() && !terminal(&op) {
        return Ok(failure("dispatch_cancellation_in_progress"));
    }
    let corrected = is(&field(&op, "status"), "failed")
        && !cancel
        && missing
        && input["correctMissingReceipt"] == true;
    if terminal(&op) && !corrected {
        return Ok(json!({"ok":true,"duplicate":true,"operation":public(&op)}));
    }
    if cancel && !field(&op, "cancelRequestedAt").is_nullish() {
        return Ok(
            json!({"ok":true,"duplicate":true,"cancellationPending":true,"operation":public(&op)}),
        );
    }
    let mut result = input["result"].clone();
    if cancel {
        let execution = to_serde(&field(&spec, "chatId"));
        let execution = execution.as_str().unwrap_or_default();
        let entry = to_serde(&field(&op, "requestOutboxId"));
        let entry = entry.as_str().unwrap_or_default();
        let mut item = row(db, "outbox", entry)?;
        if is(&field(&item, "state"), "pending") && !super::schedule_handoff::protected(db, entry)?
        {
            put(&mut item, "state", V::string("cancelled"))?;
            put(&mut item, "updatedAt", from_serde(&json!(at)))?;
            put(&mut item, "cancelledAt", from_serde(&json!(at)))?;
            write(db, "outbox", entry, &item)?;
        } else if !entry.is_empty()
            && input["activeEntryId"] == entry
            && input["cancelRunning"] == true
            && is(
                &field(
                    &field(&row(db, "sessionSchedules", execution)?, "active"),
                    "deliveryId",
                ),
                entry,
            )
        {
            let duplicate = !field(&op, "cancelRequestedAt").is_nullish();
            if !duplicate {
                put(&mut op, "cancelRequestedAt", V::Number(at as f64))?;
                put(&mut op, "cancelReason", from_serde(&input["reason"]))?;
                put(&mut op, "updatedAt", V::Number(at as f64))?;
                write(db, "operations", id, &op)?;
                bump(db, at)?;
            }
            return Ok(
                json!({"ok":true,"duplicate":duplicate,"interrupt":true,"operation":public(&op)}),
            );
        } else {
            return Ok(failure("dispatch_already_started"));
        }
        result = json!({"status":"cancelled","source":"dispatch_cancel","error":input["reason"]});
    } else {
        let entry = to_serde(&field(&op, "requestOutboxId"));
        let schedule = row(db, "sessionSchedules", session)?;
        let live = entry.as_str().is_some_and(|entry| {
            is(&field(&field(&schedule, "active"), "deliveryId"), entry)
                && input["activeEntryId"] == entry
        });
        if !is(
            &field(&spec, "taskId"),
            input["taskId"].as_str().unwrap_or_default(),
        ) || (!corrected && (!live || input["originDispatchId"] != id))
        {
            return Ok(failure("dispatch_execution_mismatch"));
        }
    }
    finish(db, id, &mut op, from_serde(&result), at, corrected)?;
    bump(db, at)?;
    Ok(
        json!({"ok":true,"duplicate":false,"corrected":corrected,"interrupt":false,"operation":public(&op)}),
    )
}

fn scheduled(wait: &V) -> bool {
    is(
        &field(&field(wait, "metadata"), "kind"),
        "scheduled_message",
    )
}

fn scheduled_view(wait: &V) -> Value {
    let wait = to_serde(wait);
    let meta = &wait["metadata"];
    json!({
        "id":wait["id"],"sessionId":wait["sessionId"],"message":
            meta["scheduledMessageText"].as_str().or(meta["scheduledMessagePreview"].as_str()).unwrap_or_default(),
        "dueAt":meta["dueAt"],"delaySeconds":meta["delaySec"],"status":wait["status"],
        "createdAt":wait["createdAt"],"resolvedAt":wait["resolvedAt"],"cancelledAt":wait["cancelledAt"],
    })
}

pub(super) fn take_timer(db: &Connection, timer: &str, session: &V, at: i64) -> Result<bool> {
    let mut wait = row(db, "waits", timer)?;
    let due = to_serde(&field(&field(&wait, "metadata"), "dueAt"));
    if !scheduled(&wait)
        || field(&wait, "sessionId") != *session
        || !is(&field(&wait, "status"), "pending")
        || due.as_f64().is_none_or(|due| due > at as f64)
    {
        return Ok(false);
    }
    let at = V::Number(at as f64);
    put(&mut wait, "status", V::string("resolved"))?;
    put(&mut wait, "resolvedAt", at.clone())?;
    put(&mut wait, "updatedAt", at)?;
    write(db, "waits", timer, &wait)?;
    Ok(true)
}

fn timer_change(db: &Connection, action: &str, input: &Value, at: i64) -> Result<Value> {
    let id = text(input, "id")?;
    let session = text(input, "sessionId")?;
    let mut wait = row(db, "waits", id)?;
    if action == "timerAdmit" {
        if scheduled(&wait) {
            if field(&field(&wait, "metadata"), "scheduledMessageFingerprint")
                != from_serde(&input["fingerprint"])
            {
                return Ok(failure("SCHEDULED_MESSAGE_CONFLICT"));
            }
            return Ok(
                json!({"ok":true,"duplicate":true,"scheduledMessage":scheduled_view(&wait)}),
            );
        }
        if wait != V::Null {
            return Ok(failure("SCHEDULED_MESSAGE_CONFLICT"));
        }
        let delay = input["delaySeconds"]
            .as_i64()
            .filter(|d| (1..=604800).contains(d))
            .ok_or("invalid timer delay")?;
        let due = at + delay * 1000;
        wait = from_serde(
            &json!({"id":id,"sessionId":session,"mode":"delay","status":"pending",
            "createdAt":at,"updatedAt":at,"metadata":{
                "source":"chat-composer","kind":"scheduled_message","dueAt":due,"nextAt":due,"delaySec":delay,
                "scheduledMessageText":input["message"],"scheduledMessageFingerprint":input["fingerprint"],
                "clientScheduleId":input["clientScheduleId"],
            }}),
        );
    } else if !scheduled(&wait) || !is(&field(&wait, "sessionId"), session) {
        return Ok(failure("not_found"));
    } else if !is(&field(&wait, "status"), "pending") {
        return Ok(failure("already_settled"));
    } else {
        let status = if action == "timerCancel" {
            "cancelled"
        } else {
            "resolved"
        };
        let clock = from_serde(&json!(at));
        put(&mut wait, "status", V::string(status))?;
        put(&mut wait, "updatedAt", clock.clone())?;
        put(
            &mut wait,
            if action == "timerCancel" {
                "cancelledAt"
            } else {
                "resolvedAt"
            },
            clock,
        )?;
    }
    write(db, "waits", id, &wait)?;
    bump(db, at)?;
    Ok(json!({"ok":true,"duplicate":false,"scheduledMessage":scheduled_view(&wait)}))
}

fn timers(db: &Connection, action: &str, input: &Value) -> Result<Value> {
    let ids = if action == "timerDue" {
        query_ids(db, "SELECT id FROM orchestration_waits WHERE status='pending' AND next_at<=?1
            AND json_extract(data_json,'$.metadata.kind')='scheduled_message' ORDER BY next_at,id LIMIT 128",
            [input["at"].as_i64().ok_or("clock required")?])?
    } else {
        query_ids(
            db,
            "SELECT id FROM orchestration_waits WHERE status='pending' AND session_id=?1
            AND json_extract(data_json,'$.metadata.kind')='scheduled_message' ORDER BY next_at,id",
            [text(input, "sessionId")?],
        )?
    };
    // Only combine the reads when no timer admission can enqueue work.
    // A nonempty timer batch always requires a fresh query after admission.
    if action == "timerDue" && input["includeReady"] == true && ids.is_empty() {
        let at = input["at"].as_i64().ok_or("clock required")?;
        return Ok(json!({"ready":query_ids(db,READY_SESSIONS_SQL,[at])?}));
    }
    let waits = ids
        .into_iter()
        .map(|id| Ok(scheduled_view(&row(db, "waits", &id)?)))
        .collect::<Result<Vec<_>>>()?;
    Ok(json!(waits))
}

fn recovery_candidates(db: &Connection) -> Result<Value> {
    let ids = query_ids(db, "SELECT id FROM orchestration_operations op
        WHERE kind='dispatch' AND (
          status='running'
          OR (status='admitted' AND EXISTS (SELECT 1 FROM orchestration_outbox
              WHERE id=json_extract(op.data_json,'$.requestOutboxId') AND state='leased'))
          OR EXISTS (SELECT 1 FROM orchestration_session_schedules
              WHERE session_id=json_extract(op.data_json,'$.spec.chatId')
              AND json_extract(data_json,'$.active.deliveryId')=json_extract(op.data_json,'$.requestOutboxId'))
        ) ORDER BY id", [])?;
    let mut candidates = Vec::new();
    for id in ids {
        let op = public(&row(db, "operations", &id)?);
        if op["spec"]["remoteMachineId"].is_string() || op["requestOutboxId"].is_null() {
            continue;
        }
        candidates.push(json!({"operationId":id,"entryId":op["requestOutboxId"],
            "sessionId":op["spec"]["chatId"],"status":op["status"]}));
    }
    Ok(json!(candidates))
}

fn idle_schedule(
    db: &Connection,
    session: &str,
    mut schedule: V,
    active: &V,
    at: i64,
    recovering: bool,
) -> Result<()> {
    let saved = super::session_work_state::snapshot_in_write_transaction(db, session)?;
    let mut category = if saved["exists"] == true {
        record::parse(text(&saved, "categoryJson")?)?
    } else {
        V::Null
    };
    let pending = if recovering && is(&field(&category, "classifyState"), "W") {
        record::parse(text(&saved, "pendingQuestionJson")?)?
    } else {
        V::Null
    };
    let awaiting = if crate::session_question::is_open(&pending) {
        field(&pending, "requestId")
    } else {
        V::Null
    };
    let classification = V::string(if awaiting.is_nullish() { "D" } else { "W" });
    let clock = V::Number(at as f64);
    for (key, val) in [
        ("active", V::Null),
        ("state", V::string("idle")),
        ("freezeReason", V::Null),
        ("awaitingRequestId", awaiting),
        ("classifyState", classification.clone()),
        ("updatedAt", clock.clone()),
    ] {
        put(&mut schedule, key, val)?;
    }
    if !active.is_nullish() {
        put(&mut schedule, "lastDecision", active.clone())?;
    }
    write(db, "sessionSchedules", session, &schedule)?;
    if saved["exists"] == true {
        if matches!(category, V::Object(_)) {
            put(&mut category, "classifyState", classification)?;
        } else {
            category = V::object(vec![
                ("classifyState", classification),
                ("recoveryRecordType", V::Null),
            ]);
        }
        let snapshot = super::session_work_state::EncodedState {
            pending_question_json: text(&saved, "pendingQuestionJson")?.into(),
            active_turn_json: "null".into(),
            category_json: record::encode(&category)?,
        };
        super::session_work_state::write_in_transaction(
            db,
            session,
            saved["version"]
                .as_u64()
                .ok_or("invalid session work version")?,
            &snapshot,
        )?;
    }
    Ok(())
}

fn native_writer_pending(db: &Connection, session: &str) -> Result<bool> {
    let saved = super::session_work_state::snapshot_encoded(db, session)?;
    if saved["exists"] != true {
        return Ok(false);
    }
    let category = record::parse(text(&saved, "categoryJson")?)?;
    Ok(matches!(category.get("nativeWriter"), Some(V::Object(_))))
}

fn recover_native_leases(db: &Connection, at: i64) -> Result<usize> {
    let ids = query_ids(db, "SELECT id FROM orchestration_outbox WHERE state='leased' AND
        json_extract(data_json,'$.nativeClaim')=1 AND json_extract(data_json,'$.payload.type')!='dispatch.request'
        ORDER BY sequence", [])?;
    let mut count = 0;
    for id in ids {
        if super::schedule_handoff::protected(db, &id)? {
            continue;
        }
        let mut item = row(db, "outbox", &id)?;
        let session = to_serde(&field(&item, "sessionId"));
        let session = session.as_str().ok_or("invalid recovery session")?;
        if native_writer_pending(db, session)? {
            continue;
        }
        let schedule = row(db, "sessionSchedules", session)?;
        if is(&field(&field(&schedule, "active"), "deliveryId"), &id) {
            idle_schedule(db, session, schedule, &V::Null, at, true)?;
        }
        reset_lease(&mut item, at)?;
        write(db, "outbox", &id, &item)?;
        count += 1;
    }
    Ok(count)
}

fn reset_lease(item: &mut V, at: i64) -> Result<()> {
    for key in ["leaseOwner", "leaseTokenHash", "leasedAt", "leasedUntil"] {
        put(item, key, V::Null)?;
    }
    put(item, "state", V::string("pending"))?;
    put(item, "availableAt", V::Number(at as f64))?;
    put(item, "updatedAt", V::Number(at as f64))
}

fn recover(db: &Connection, input: &Value, at: i64) -> Result<Value> {
    let outcomes = input["outcomes"]
        .as_array()
        .ok_or("dispatch recovery outcomes required")?;
    let mut recovered = recover_native_leases(db, at)?;
    for outcome in outcomes {
        let id = text(outcome, "operationId")?;
        let mut op = row(db, "operations", id)?;
        if op == V::Null {
            continue;
        }
        let op_json = public(&op);
        let session = text(&op_json["spec"], "chatId")?;
        if native_writer_pending(db, session)? {
            continue;
        }
        let entry = text(&op_json, "requestOutboxId")?;
        let mut item = row(db, "outbox", entry)?;
        if super::schedule_handoff::protected(db, entry)? {
            continue;
        }
        if op_json["status"] == "admitted" && is(&field(&item, "state"), "leased") {
            // Handoff never happened. The chat owner can reuse a durable
            // transcript input by delivery ID before starting the provider.
            reset_lease(&mut item, at)?;
            write(db, "outbox", entry, &item)?;
        } else if op_json["status"] == "running" {
            if outcome["result"]["status"] == "completed" {
                let result = self::outcome(&op, &outcome["result"]);
                finish(db, id, &mut op, result, at, false)?;
            } else {
                let result = from_serde(&json!({"status":"interrupted","source":"restart",
                    "error":"No durable final result exists for the dispatched turn."}));
                finish(db, id, &mut op, result, at, false)?;
            }
        } else if !terminal(&op) {
            continue;
        }
        let schedule = row(db, "sessionSchedules", session)?;
        if is(&field(&field(&schedule, "active"), "deliveryId"), entry) {
            idle_schedule(db, session, schedule, &V::Null, at, true)?;
        }
        recovered += 1;
    }
    if recovered > 0 {
        bump(db, at)?;
    }
    Ok(json!({"recovered":recovered}))
}

fn resolve_queue(db: &Connection, input: &Value, at: i64) -> Result<Value> {
    let session = text(input, "sessionId")?;
    let schedule = row(db, "sessionSchedules", session)?;
    let mut active = field(&schedule, "active");
    if active.is_nullish() {
        return Ok(failure("no_active_task"));
    }
    if !is(&field(&schedule, "state"), "frozen") {
        return Ok(failure("active_task_not_frozen"));
    }
    let entry = to_serde(&field(&active, "deliveryId"));
    if let Some(entry) = entry.as_str() {
        let item = row(db, "outbox", entry)?;
        if is(&field(&item, "state"), "leased") || super::schedule_handoff::protected(db, entry)? {
            return Ok(failure("queued_entry_already_claimed"));
        }
        finish_delivery(
            db,
            session,
            entry,
            &json!({"status":"cancelled","source":"queue_resolution",
            "error":input["reason"]}),
            at,
        )?;
    }
    put(&mut active, "action", from_serde(&input["action"]))?;
    put(&mut active, "reason", from_serde(&input["reason"]))?;
    put(&mut active, "actor", V::string("user"))?;
    put(&mut active, "at", V::Number(at as f64))?;
    idle_schedule(db, session, schedule, &active, at, false)?;
    bump(db, at)?;
    Ok(json!({"ok":true,"resolved":to_serde(&active)}))
}

fn insert_queue(
    db: &Connection,
    item: &mut V,
    session: &str,
    entry: &str,
    at: i64,
) -> Result<Value> {
    let mut schedule = row(db, "sessionSchedules", session)?;
    if schedule == V::Null {
        schedule = super::schedule_admit_live::initial_schedule(session, at as f64);
    }
    let mut active = field(&schedule, "active");
    let superseded = field(&active, "supersededByEntryId");
    if !superseded.is_nullish() && !is(&superseded, entry) {
        let superseded_live = match &superseded {
            V::String(prev_id) if prev_id.is_well_formed() => {
                let prev = row(db, "outbox", &prev_id.to_string_lossy())?;
                is(&field(&prev, "state"), "pending") || is(&field(&prev, "state"), "leased")
            }
            _ => false,
        };
        if superseded_live {
            return Ok(failure("active_supersession_in_progress"));
        }
    }
    if !active.is_nullish() {
        put(&mut active, "supersededByEntryId", V::string(entry))?;
        put(&mut active, "supersededAt", V::Number(at as f64))?;
        put(&mut schedule, "active", active)?;
    }
    let snapshot = super::session_work_state::snapshot_in_write_transaction(db, session)?;
    let pending = snapshot["pendingQuestionJson"]
        .as_str()
        .map(record::parse)
        .transpose()?
        .unwrap_or(V::Null);
    let request = field(&pending, "requestId");
    put(
        item,
        "userInputOverrideId",
        if request.is_nullish() {
            V::Null
        } else {
            request
        },
    )?;
    put(item, "directRun", V::Bool(true))?;
    put(&mut schedule, "priorityEntryId", V::string(entry))?;
    put(&mut schedule, "updatedAt", V::Number(at as f64))?;
    write(db, "sessionSchedules", session, &schedule)?;
    Ok(json!({"ok":true,"inserted":{"entryId":entry,"actor":"user","at":at}}))
}

fn queue_change(db: &Connection, input: &Value, at: i64) -> Result<Value> {
    let session = text(input, "sessionId")?;
    let entry = text(input, "entryId")?;
    let check = super::schedule_admit_live::reorder_check(db, input)?;
    if check["ok"] != true {
        return Ok(check);
    }
    if super::schedule_handoff::protected(db, entry)? {
        return Ok(failure("queued_entry_already_claimed"));
    }
    let mut item = row(db, "outbox", entry)?;
    let mut payload = field(&item, "payload");
    let action = text(input, "action")?;
    let dispatch = is(&field(&payload, "type"), "dispatch.request");
    let clock = V::Number(at as f64);
    let result = if action == "insert_queued" {
        let inserted = insert_queue(db, &mut item, session, entry, at)?;
        if inserted["ok"] != true {
            return Ok(inserted);
        }
        inserted
    } else {
        json!({"ok":true,"entryId":entry})
    };
    if action == "cancel_queued" {
        put(&mut item, "state", V::string("cancelled"))?;
        put(&mut item, "cancelledAt", clock.clone())?;
        let mut schedule = row(db, "sessionSchedules", session)?;
        if schedule != V::Null {
            let mut schedule_dirty = false;
            if is(&field(&schedule, "priorityEntryId"), entry) {
                put(&mut schedule, "priorityEntryId", V::Null)?;
                schedule_dirty = true;
            }
            let mut active = field(&schedule, "active");
            if !active.is_nullish() && is(&field(&active, "supersededByEntryId"), entry) {
                put(&mut active, "supersededByEntryId", V::Null)?;
                put(&mut active, "supersededAt", V::Null)?;
                put(&mut schedule, "active", active)?;
                schedule_dirty = true;
            }
            if schedule_dirty {
                put(&mut schedule, "updatedAt", clock.clone())?;
                write(db, "sessionSchedules", session, &schedule)?;
            }
        }
        if dispatch {
            let operation = to_serde(&field(&payload, "operationId"));
            let id = operation
                .as_str()
                .ok_or("invalid dispatch operation reference")?;
            let mut op = row(db, "operations", id)?;
            if !is(&field(&field(&op, "spec"), "chatId"), session)
                || !is(&field(&op, "requestOutboxId"), entry)
            {
                return Ok(failure("dispatch_execution_mismatch"));
            }
            if !terminal(&op) {
                finish(
                    db,
                    id,
                    &mut op,
                    from_serde(&json!({
                        "status":"cancelled","source":"queue_cancel","error":input["reason"],
                    })),
                    at,
                    false,
                )?;
            }
        }
    } else if action == "edit_queued" {
        let message = text(input, "text")?;
        if message.encode_utf16().count() > 262_144 {
            return Ok(failure("queued_entry_text_required"));
        }
        put(&mut payload, "message", V::string(message))?;
        let hash = operation_admit::digest(&operation_admit::canonical(&payload)?);
        put(&mut item, "payloadHash", V::string(&hash))?;
        put(&mut item, "payload", payload)?;
    } else if action != "insert_queued" {
        return Ok(failure("invalid_action"));
    }
    put(&mut item, "updatedAt", clock)?;
    write(db, "outbox", entry, &item)?;
    bump(db, at)?;
    Ok(result)
}

pub(super) fn command(store: &mut Store, action: &str, input: &Value) -> Result<Value> {
    if store.active || store.pending {
        return Err(err(
            "standalone operation requires an idle owner connection",
        ));
    }
    match action {
        "dispatchStatus" => return dispatch_status(store.conn()?, input),
        "activeDispatchTargets" => {
            return Ok(json!({"sessions": active_dispatch_targets(store.conn()?)?}));
        }
        "dispatchByKey" => return dispatch_by_key(store.conn()?, input),
        "timerDue" | "timerList" => return timers(store.conn()?, action, input),
        "dispatchRecoveryCandidates" => return recovery_candidates(store.conn()?),
        "schedulerQueue" => {
            let db = store.conn()?;
            let session = text(input, "sessionId")?;
            let schedule = row(db, "sessionSchedules", session)?;
            let schedule = if schedule == V::Null {
                super::schedule_admit_live::initial_schedule(
                    session,
                    input["at"].as_f64().unwrap_or_default(),
                )
            } else {
                schedule
            };
            let queue = super::schedule_admit_live::queue_rows(db, session, &schedule)?;
            return Ok(to_serde(&super::schedule_admit_live::public_schedule(
                db, &schedule, &queue,
            )?));
        }

        "schedulerReadySessions" => {
            return Ok(json!(query_ids(
                store.conn()?,
                READY_SESSIONS_SQL,
                [input["at"].as_i64().ok_or("clock required")?]
            )?));
        }
        _ => {}
    }
    let at = input["at"].as_i64().ok_or("clock required")?;
    let tx = store
        .connection
        .as_mut()
        .ok_or("database closed")?
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(err)?;
    let result = match action {
        "dispatchSettle" => settle(&tx, input, at)?,
        "dispatchRecover" => recover(&tx, input, at)?,
        "schedulerQueueChange" => queue_change(&tx, input, at)?,
        "schedulerQueueResolve" => resolve_queue(&tx, input, at)?,
        "timerAdmit" | "timerCancel" | "timerResolve" => timer_change(&tx, action, input, at)?,
        _ => return Err("unknown standalone scheduler operation".into()),
    };
    tx.commit().map_err(err)?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outbox(
        db: &Connection,
        id: &str,
        session: &str,
        state: &str,
        available_at: i64,
        extra: &str,
    ) {
        let body = format!(
            r#"{{"id":"{id}","sessionId":"{session}","payload":{{"type":"session.work"}}{extra}}}"#
        );
        db.execute(
            "INSERT INTO orchestration_outbox (id, session_id, state, available_at, data_json)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![id, session, state, available_at, body],
        )
        .unwrap();
    }

    fn pending(db: &Connection, session: &str, question: &str) {
        db.execute(
            "INSERT INTO orchestration_session_work_state (session_id, pending_question_json)
             VALUES (?1, ?2)",
            params![session, question],
        )
        .unwrap();
    }

    #[test]
    fn ready_sessions_skip_only_rows_parked_behind_the_open_question() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE orchestration_outbox (id TEXT PRIMARY KEY, session_id TEXT, state TEXT,
                available_at INTEGER, data_json TEXT NOT NULL);
             CREATE TABLE orchestration_session_work_state (session_id TEXT PRIMARY KEY,
                pending_question_json TEXT NOT NULL);",
        )
        .unwrap();
        let blocked = r#","blockedByUserInput":"q1""#;

        // Parked behind the question that is still open: nothing to claim.
        outbox(&db, "a", "open-question", "pending", 0, blocked);
        pending(
            &db,
            "open-question",
            r#"{"requestId":"q1","resolved":false}"#,
        );
        // The question has been resolved, so the row is claimable again.
        outbox(&db, "b", "resolved", "pending", 0, blocked);
        pending(&db, "resolved", r#"{"requestId":"q1","resolved":true}"#);
        // The row was parked behind an earlier question; a new one is open.
        outbox(&db, "c", "replaced", "pending", 0, blocked);
        pending(&db, "replaced", r#"{"requestId":"q2","resolved":false}"#);
        // No pending question at all.
        outbox(&db, "d", "none", "pending", 0, blocked);
        pending(&db, "none", "null");
        // No work-state row, or one that is not valid JSON, never hides work.
        outbox(&db, "e", "no-state", "pending", 0, blocked);
        outbox(&db, "f", "garbled", "pending", 0, blocked);
        pending(&db, "garbled", "{not json");
        // An unblocked row keeps its session ready next to a blocked one.
        outbox(&db, "g", "mixed", "pending", 0, blocked);
        outbox(&db, "h", "mixed", "pending", 0, "");
        pending(&db, "mixed", r#"{"requestId":"q1","resolved":false}"#);
        // Plain due work, and the rows that were never ready.
        outbox(&db, "i", "plain", "pending", 0, "");
        outbox(&db, "j", "later", "pending", 99, "");
        outbox(&db, "k", "leased", "leased", 0, "");

        let ready = query_ids(&db, READY_SESSIONS_SQL, [10]).unwrap();
        assert_eq!(
            ready,
            ["garbled", "mixed", "no-state", "none", "plain", "replaced", "resolved"]
        );
        db.execute_batch("CREATE TABLE orchestration_waits (id TEXT PRIMARY KEY,status TEXT,next_at INTEGER,data_json TEXT);").unwrap();
        assert_eq!(
            timers(&db, "timerDue", &json!({"at":10})).unwrap(),
            json!([])
        );
        assert_eq!(
            timers(&db, "timerDue", &json!({"at":10,"includeReady":true})).unwrap(),
            json!({"ready":ready})
        );
    }

    fn operation(mode: &str) -> V {
        from_serde(&json!({"kind":"dispatch","spec":{"resultMode":mode}}))
    }

    #[test]
    fn a_turn_that_died_on_its_own_keeps_its_real_cause() {
        let op = operation("async");
        let settled = to_serde(&outcome(
            &op,
            &json!({"status":"failed","source":"turn_failed","text":"",
                "error":"upstream 429 (anthropic-official)","errorCategory":"429",
                "retryable":true}),
        ));
        // The missing-receipt rewrite must not swallow a real upstream failure:
        // that is what left the Master unable to decide on a retry.
        assert_eq!(settled["source"], "turn_failed");
        assert_eq!(settled["error"], "upstream 429 (anthropic-official)");
        assert_eq!(settled["errorCategory"], "429");
        assert_eq!(settled["retryable"], true);

        // A turn that ended cleanly without a receipt is still auto-failed.
        let silent = to_serde(&outcome(
            &op,
            &json!({"status":"completed","source":"turn_end","text":"done"}),
        ));
        assert_eq!(silent["status"], "failed");
        assert_eq!(silent["source"], "missing_dispatch_slave");

        // Both verdicts stay correctable by a late receipt.
        for source in ["turn_failed", "missing_dispatch_slave"] {
            assert!(super::super::is_correctable_failure_source(source));
        }
        assert!(!super::super::is_correctable_failure_source(
            "dispatch_cancel"
        ));

        // One-way dispatch never synthesizes a receipt verdict at all.
        let one_way = to_serde(&outcome(
            &operation("none"),
            &json!({"status":"completed","source":"turn_end","text":"done"}),
        ));
        assert_eq!(one_way["status"], "completed");
        assert_eq!(one_way["source"], "turn_end");
    }

    #[test]
    fn the_delivery_tag_reports_only_typed_failure_causes() {
        assert_eq!(
            failure_tag(&json!({"status":"failed","errorCategory":"429",
                "providerName":"官方线路","retryable":true})),
            "[429 · 官方线路 · 可重试] "
        );
        // A numeric category and a provider id-only result still read cleanly.
        assert_eq!(
            failure_tag(&json!({"status":"failed","errorCategory":404,
                "providerId":"line-7","retryable":false})),
            "[404 · line-7 · 不可重试] "
        );
        // Untyped failures and successes both stay bare.
        assert_eq!(failure_tag(&json!({"status":"failed","error":"boom"})), "");
        assert_eq!(
            failure_tag(&json!({"status":"completed","errorCategory":"429"})),
            ""
        );
    }

    #[test]
    fn active_dispatch_targets_lists_only_non_terminal_targets() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE orchestration_operations (id TEXT PRIMARY KEY,
                data_json TEXT NOT NULL, kind TEXT, owner_session_id TEXT,
                status TEXT, updated_at INTEGER) WITHOUT ROWID;",
        )
        .unwrap();
        let op = |id: &str, chat: &str, status: &str| {
            db.execute(
                "INSERT INTO orchestration_operations
                 (id, data_json, kind, owner_session_id, status, updated_at)
                 VALUES (?1, ?2, 'dispatch', '__remote_machine__:m1', ?3, 0)",
                params![id, format!(r#"{{"spec":{{"chatId":"{chat}"}}}}"#), status],
            )
            .unwrap();
        };
        op("op-live-1", "task-live", "admitted");
        op("op-live-2", "task-live", "queued");
        op("op-done", "task-done", "completed");
        op("op-failed", "task-failed", "failed");
        op("op-null-chat", "", "admitted");
        db.execute(
            "UPDATE orchestration_operations SET data_json='{{\"broken\"}}' WHERE id='op-null-chat'",
            [],
        )
        .unwrap();
        let mut targets = active_dispatch_targets(&db).unwrap();
        targets.sort();
        assert_eq!(targets, vec!["task-live".to_string()]);
    }
}
