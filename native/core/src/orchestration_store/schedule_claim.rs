//! Confirm a transport lease against the canonical outbox row and move the
//! session into starting in the same write transaction.
use super::{
    err, header, meta,
    queue_preview::{wait_delivery_text, WAIT_TYPES},
    record,
    schedule_admit_live::{
        fallback, field, initial_schedule, is, kind, public_schedule, put, queue_rows,
        related_control, select, task_id,
    },
    session_work_state, set_meta, write_record_json, Result, Store,
};
use crate::{
    auth_security::timing_safe_equal_text,
    js::{js_to_number, truthy, JsValue as V},
    random_id,
};
use rusqlite::{Connection, TransactionBehavior};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub(super) fn commit(store: &mut Store, input: &Value) -> Result<Value> {
    if store.active || store.pending {
        return Err(err("schedule claim requires an idle owner connection"));
    }
    let entry_id = input["entryId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| err("schedule claim requires entryId"))?;
    let session = input["sessionId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| err("schedule claim requires sessionId"))?;
    let at = input["at"]
        .as_f64()
        .ok_or_else(|| err("invalid claim clock"))?;
    let updated_at = input["updatedAt"]
        .as_number()
        .ok_or_else(|| err("invalid orchestration clock"))?;
    let db = store
        .connection
        .as_mut()
        .ok_or_else(|| err("database closed"))?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(err)?;
    let reject = |code: &str| -> Result<Value> {
        Ok(json!({"result":{"ok":false,"code":code},"state":header(&tx)?}))
    };
    if super::schedule_handoff::protected(&tx, entry_id)? {
        let valid = input["handoffFence"] == true
            && input["leaseToken"]
                .as_str()
                .zip(input["launcherId"].as_str())
                .zip(input["at"].as_i64())
                .is_some_and(|((token, launcher), at)| {
                    super::schedule_handoff::validate_reserved_claim(
                        &tx, entry_id, session, token, launcher, at,
                    )
                    .is_ok()
                });
        if !valid {
            return reject("handoff_fenced");
        }
    }
    let Some(raw) = record::get_json(&tx, "outbox", entry_id, &[])? else {
        return reject("delivery_not_leased");
    };
    let mut item = record::parse(&raw)?;
    let id = V::string(entry_id);
    if field(&item, "id") != id
        || !is(&field(&item, "sessionId"), session)
        || !is(&field(&item, "state"), "leased")
        || !lease_matches(&item, input["leaseToken"].as_str(), at)
    {
        return reject("delivery_not_leased");
    }
    // Legacy workers can resolve dispatch lineage from operation records
    // after taking the transport lease. Other claim fields come from disk.
    if let Some(raw) = input["lineageJson"].as_str() {
        let lineage = record::parse(raw)?;
        if matches!(lineage, V::Object(_)) {
            put(&mut item, "turnLineage", lineage)?;
        }
    }

    let mut schedule = record::get_json(&tx, "sessionSchedules", session, &[])?
        .map(|raw| record::parse(&raw))
        .transpose()?
        .unwrap_or_else(|| initial_schedule(session, at));
    if !matches!(schedule, V::Object(_)) || !is(&field(&schedule, "sessionId"), session) {
        return Err(err("invalid session schedule"));
    }
    if !start_claim(&mut schedule, &item, at)? {
        return reject("session_gate_closed");
    }
    write_record_json(
        &tx,
        "sessionSchedules",
        session,
        &record::encode(&schedule)?,
    )?;
    advance_revision(&tx, &Value::Number(updated_at.clone()))?;
    let queue = queue_rows(&tx, session, &schedule)?;
    let projection = public_schedule(&tx, &schedule, &queue)?;
    let result = V::object(vec![("ok", V::Bool(true)), ("schedule", projection)]);
    let result_json = record::encode(&result)?;
    let state = header(&tx)?;
    tx.commit().map_err(err)?;
    Ok(json!({"resultJson":result_json,"state":state}))
}

fn start_claim(schedule: &mut V, item: &V, at: f64) -> Result<bool> {
    let id = field(item, "id");
    let mut active = field(schedule, "active");
    let task = task_id(item);
    let origin = origin_dispatch(item);
    let clock = V::Number(at);
    if !truthy(&active) || is(&field(schedule, "state"), "idle") {
        let source = fallback(
            field(&field(item, "payload"), "source"),
            fallback(field(&field(item, "source"), "type"), V::string("legacy")),
        );
        active = V::object(vec![
            ("entryId", id.clone()),
            ("deliveryId", id.clone()),
            ("taskId", task),
            ("originDispatchId", origin),
            ("source", source),
            ("workKind", kind(item)),
            ("admittedAt", field(item, "createdAt")),
            ("claimedAt", clock.clone()),
            ("startedAt", V::Null),
            ("attempt", field(item, "attempts")),
        ]);
        if field(schedule, "priorityEntryId") == id {
            put(schedule, "priorityEntryId", V::Null)?;
        }
    } else {
        let active_id = fallback(field(&active, "deliveryId"), field(&active, "entryId"));
        if active_id != id && !related_control(schedule, &active, item) {
            return Ok(false);
        }
        put(&mut active, "deliveryId", id)?;
        put(&mut active, "workKind", kind(item))?;
        put(&mut active, "attempt", field(item, "attempts"))?;
        if !truthy(&field(&active, "taskId")) && truthy(&task) {
            put(&mut active, "taskId", task)?;
        }
        if !truthy(&field(&active, "originDispatchId")) && truthy(&origin) {
            put(&mut active, "originDispatchId", origin)?;
        }
    }
    put(schedule, "active", active)?;
    put(schedule, "state", V::string("starting"))?;
    put(schedule, "freezeReason", V::Null)?;
    put(schedule, "updatedAt", clock)?;
    Ok(true)
}

/// Repair the gap left by older gateways between clearing a native writer
/// and completing its schedule. The terminal verdict must already be owned
/// by SQLite. The transcript only identifies which delivered attempt ended.
fn recover_completed_delivery(
    db: &Connection,
    schedule: &mut V,
    input: &Value,
    snapshot: &Value,
    category: &V,
    pending: &V,
    at: i64,
) -> Result<()> {
    let proof = &input["completedDelivery"];
    let state = field(schedule, "state");
    if input["standalone"] != true
        || !proof.is_object()
        || !(is(&state, "assessing") || is(&state, "running"))
        || !is(&field(category, "classifyState"), "D")
        || snapshot["activeTurnJson"] != "null"
        || truthy(&field(category, "nativeWriter"))
        || truthy(&field(category, "residentWriter"))
        || crate::session_question::is_open(pending)
    {
        return Ok(());
    }
    let (Some(session), Some(task), Some(turn), Some(delivery), Some(ended)) = (
        input["sessionId"].as_str(),
        input["taskId"].as_str(),
        proof["turnId"].as_str(),
        proof["deliveryId"].as_str(),
        proof["endedAt"].as_f64(),
    ) else {
        return Ok(());
    };
    let active = field(schedule, "active");
    if turn.is_empty()
        || delivery.is_empty()
        || !is(&field(category, "userInputSignalTurnId"), turn)
        || proof["taskId"] != task
        || !is(&field(&active, "taskId"), task)
        || !is(&field(&active, "deliveryId"), delivery)
        || truthy(&field(&active, "originDispatchId"))
        || ended > at as f64
    {
        return Ok(());
    }
    let row = super::standalone::row(db, "outbox", delivery)?;
    if !is(&field(&row, "sessionId"), session)
        || field(&row, "nativeClaim") != V::Bool(true)
        || !is(&field(&row, "state"), "delivered")
        || !matches!(field(&row, "attempts"), V::Number(n) if n > 0.0)
        || field(&row, "attempts") != field(&active, "attempt")
        || !matches!(field(&row, "deliveredAt"), V::Number(t) if t > 0.0 && t <= ended)
    {
        return Ok(());
    }
    let observed =
        crate::js::from_serde(&json!({"classifyState":"D","taskId":task,"endedAt":ended}));
    let (recovered, _) = super::schedule_recover::transition(
        session,
        Some(schedule.clone()),
        &observed,
        at as f64,
        false,
    )?;
    if !truthy(&field(&recovered, "active")) {
        *schedule = recovered;
    }
    Ok(())
}

/// Pick from the same FIFO as admission. Older work is left for its owner;
/// the gateway may claim only work it admitted for this specific task.
pub(super) fn claim_chat(store: &mut Store, input: &Value) -> Result<Value> {
    if store.active || store.pending {
        return Err(err("schedule claim requires an idle owner connection"));
    }
    let session = input["sessionId"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("sessionId required")?;
    let task = input["taskId"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("taskId required")?;
    let owner = input["workerId"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("workerId required")?;
    let at = input["at"].as_i64().ok_or("claim clock required")?;
    let fenced = input["handoffFence"] == true;
    let db = store.connection.as_mut().ok_or("database closed")?;
    if fenced {
        super::schedule_handoff::initialize(db)?;
    }
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(err)?;
    let mut schedule = record::get_json(&tx, "sessionSchedules", session, &[])?
        .map(|raw| record::parse(&raw))
        .transpose()?
        .unwrap_or_else(|| initial_schedule(session, at as f64));
    if input["standalone"] != true
        && (!is(&field(&schedule, "state"), "idle") || truthy(&field(&schedule, "active")))
    {
        return Ok(Value::Null);
    }
    let mut snapshot = session_work_state::snapshot_in_write_transaction(&tx, session)?;
    if snapshot["exists"] != true {
        if let Some(initial) = input.get("initial") {
            let encode = |key: &str| -> Result<String> {
                record::encode(&crate::js::from_serde(&initial[key]))
            };
            snapshot = session_work_state::initialize_in_transaction(
                &tx,
                session,
                &session_work_state::EncodedState {
                    pending_question_json: encode("pendingQuestion")?,
                    active_turn_json: "null".into(),
                    category_json: encode("category")?,
                },
            )?;
        } else if input["standalone"] == true {
            return Ok(Value::Null);
        }
    }
    let pending = record::parse(
        snapshot["pendingQuestionJson"]
            .as_str()
            .ok_or("invalid pending question")?,
    )?;
    let mut category = record::parse(
        snapshot["categoryJson"]
            .as_str()
            .ok_or("invalid schedule category")?,
    )?;
    // Keep `category.unattended` aligned with the caller's fresh session-record
    // snapshot so stopping/starting unattended mode takes effect on existing
    // `orchestration_session_work_state` rows before `select()` evaluates them.
    if let Some(latest_unattended) = input
        .get("initial")
        .and_then(|initial| initial.get("category"))
        .and_then(|cat| cat.as_object())
        .and_then(|cat| cat.get("unattended"))
    {
        let next_unattended = crate::js::from_serde(latest_unattended);
        if matches!(category, V::Object(_)) && field(&category, "unattended") != next_unattended {
            put(&mut category, "unattended", next_unattended)?;
            let next_category_json = record::encode(&category)?;
            let expected_version = snapshot["version"].as_u64().unwrap_or(0);
            session_work_state::write_in_transaction(
                &tx,
                session,
                expected_version,
                &session_work_state::EncodedState {
                    pending_question_json: snapshot["pendingQuestionJson"]
                        .as_str()
                        .unwrap_or("null")
                        .to_owned(),
                    active_turn_json: snapshot["activeTurnJson"]
                        .as_str()
                        .unwrap_or("null")
                        .to_owned(),
                    category_json: next_category_json,
                },
            )?;
        }
    }
    let mut queue = queue_rows(&tx, session, &schedule)?;
    // Neither expired transport leases nor work with unknown launch state
    // can be silently replayed by a fresh gateway process.
    if queue
        .iter()
        .any(|entry| is(&field(entry, "state"), "leased"))
    {
        return Ok(Value::Null);
    }
    queue.retain(|entry| js_to_number(&field(entry, "availableAt")) <= at as f64);
    if !queue.is_empty() {
        recover_completed_delivery(
            &tx,
            &mut schedule,
            input,
            &snapshot,
            &category,
            &pending,
            at,
        )?;
    }
    let selected = select(&queue, &schedule, &pending, &category, at)?;
    let Some(mut item) = queue
        .into_iter()
        .find(|entry| field(entry, "id") == selected)
    else {
        return Ok(Value::Null);
    };
    let mut payload = field(&item, "payload");
    let typ = field(&payload, "type");
    let options = field(&payload, "options");
    let shell = is(&typ, "session.work")
        && is(&field(&payload, "source"), "task-shell")
        && (field(&options, "nativeShellWork") == V::Bool(true) || input["standalone"] == true);
    let dispatch = is(&typ, "dispatch.request");
    let manual = is(&typ, "session.work")
        && is(&field(&payload, "source"), "manual-resolution")
        && field(&options, "nativeStandalone") == V::Bool(true);
    let wait = WAIT_TYPES.iter().any(|kind| is(&typ, kind));
    let explicit_text =
        matches!(payload.get("deliveryText"), Some(V::String(text)) if !text.is_empty());
    if wait && !explicit_text {
        // Render the claimed copy for the worker. The stored payload and its
        // hash still describe the original outbox entry.
        let text = wait_delivery_text(&payload)
            .map(V::String)
            .ok_or("invalid wait result payload")?;
        put(&mut payload, "deliveryText", text)?;
    }
    let callback = wait
        || (explicit_text
            && ["dispatch.result", "detached.result", "task.interrupted"]
                .iter()
                .any(|kind| is(&typ, kind)));
    if !(shell || (input["standalone"] == true && (dispatch || callback || manual)))
        || (!callback && !is(&task_id(&item), task))
    {
        return Ok(Value::Null);
    }
    if dispatch {
        let op_id = crate::js::to_serde(&field(&payload, "operationId"));
        let Some(op_id) = op_id.as_str() else {
            return Ok(Value::Null);
        };
        let operation = super::standalone::row(&tx, "operations", op_id)?;
        let spec = field(&operation, "spec");
        if operation == V::Null
            || field(&operation, "requestOutboxId") != selected
            || !is(&field(&operation, "status"), "admitted")
            || !is(&field(&spec, "chatId"), session)
            || !is(&field(&spec, "taskId"), task)
        {
            return Ok(Value::Null);
        }
    }
    if callback {
        put(
            &mut item,
            "turnLineage",
            V::object(vec![
                ("taskId", V::string(task)),
                ("workKind", V::string("callback")),
            ]),
        )?;
    }
    let V::String(id) = selected else {
        return Err(err("invalid selected outbox entry"));
    };
    let id = id.to_string_lossy();
    if super::schedule_handoff::protected(&tx, &id)? {
        return Ok(Value::Null);
    }
    let token = random_id::random_uuid_v4().map_err(err)?;
    let launcher = if fenced {
        Some(random_id::random_uuid_v4().map_err(err)?)
    } else {
        None
    };
    let hash = format!("{:x}", Sha256::digest(token.as_bytes()));
    let attempt = js_to_number(&field(&item, "attempts")) + 1.0;
    if !attempt.is_finite() || !(1.0..=9_007_199_254_740_991.0).contains(&attempt) {
        return Err(err("invalid delivery attempt"));
    }
    for (key, val) in [
        ("state", V::string("leased")),
        ("attempts", V::Number(attempt)),
        ("leasedAt", V::Number(at as f64)),
        ("leasedUntil", V::Number(at as f64 + 30_000.0)),
        ("leaseOwner", V::string(owner)),
        ("leaseTokenHash", V::string(&hash)),
        ("updatedAt", V::Number(at as f64)),
    ] {
        put(&mut item, key, val)?;
    }
    if input["standalone"] == true {
        put(&mut item, "nativeClaim", V::Bool(true))?;
    }
    if !start_claim(&mut schedule, &item, at as f64)? {
        return Err(err("selected delivery could not be claimed"));
    }
    write_record_json(&tx, "outbox", &id, &record::encode(&item)?)?;
    if let Some(launcher) = launcher.as_deref() {
        super::schedule_handoff::begin_in_transaction(
            &tx, &item, &id, session, &token, launcher, at,
        )?;
    }
    write_record_json(
        &tx,
        "sessionSchedules",
        session,
        &record::encode(&schedule)?,
    )?;
    advance_revision(&tx, &json!(at))?;
    tx.commit().map_err(err)?;
    let mut result = json!({"entryId":id,"attempt":attempt,"leaseToken":token,"payloadJson":record::encode(&payload)?});
    if let Some(launcher) = launcher {
        result["launcherId"] = json!(launcher);
    }
    Ok(result)
}

pub(super) fn release_chat(store: &mut Store, input: &Value) -> Result<Value> {
    if store.active || store.pending {
        return Err(err("schedule release requires an idle owner connection"));
    }
    let session = input["sessionId"].as_str().ok_or("sessionId required")?;
    let entry = input["entryId"].as_str().ok_or("entryId required")?;
    let at = input["at"].as_i64().ok_or("release clock required")?;
    let tx = store
        .connection
        .as_mut()
        .ok_or("database closed")?
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(err)?;
    if super::schedule_handoff::protected(&tx, entry)? {
        return Err("handoff_fenced".into());
    }
    let raw_item = record::get_json(&tx, "outbox", entry, &[])?.ok_or("delivery_not_leased")?;
    let raw_schedule = record::get_json(&tx, "sessionSchedules", session, &[])?
        .ok_or("active_delivery_mismatch")?;
    let mut item = record::parse(&raw_item)?;
    let mut schedule = record::parse(&raw_schedule)?;
    let active = field(&schedule, "active");
    // A failed pre-launch can release its own expired transport lease, but
    // never a lease that has been replaced by another worker.
    let hash = input["leaseToken"]
        .as_str()
        .map(|token| format!("{:x}", Sha256::digest(token.as_bytes())));
    if !is(&field(&item, "sessionId"), session)
        || !is(&field(&item, "state"), "leased")
        || !hash.is_some_and(|hash| is(&field(&item, "leaseTokenHash"), &hash))
        || !is(&field(&active, "deliveryId"), entry)
        || !is(&field(&schedule, "state"), "starting")
    {
        return Err(err("active_delivery_mismatch"));
    }
    let defer = input["defer"] == true;
    let clock = V::Number(at as f64);
    put(&mut schedule, "active", V::Null)?;
    put(&mut schedule, "state", V::string("idle"))?;
    put(&mut schedule, "updatedAt", clock.clone())?;
    put(
        &mut item,
        "state",
        V::string(if defer { "pending" } else { "dead-letter" }),
    )?;
    put(
        &mut item,
        "lastError",
        crate::js::from_serde(&input["reason"]),
    )?;
    put(&mut item, "updatedAt", clock.clone())?;
    if defer {
        let attempts = js_to_number(&field(&item, "attempts"));
        put(&mut item, "attempts", V::Number((attempts - 1.0).max(0.0)))?;
        put(&mut item, "availableAt", V::Number(at as f64 + 1000.0))?;
    } else {
        put(&mut item, "deadLetterAt", clock)?;
    }
    for key in ["leasedAt", "leasedUntil", "leaseOwner", "leaseTokenHash"] {
        put(&mut item, key, V::Null)?;
    }
    write_record_json(&tx, "outbox", entry, &record::encode(&item)?)?;
    write_record_json(
        &tx,
        "sessionSchedules",
        session,
        &record::encode(&schedule)?,
    )?;
    if !defer && input["standalone"] == true {
        super::standalone::finish_delivery(
            &tx,
            session,
            entry,
            &json!({
                "status":"failed","error":input["reason"],"source":"dispatch_start_failed",
            }),
            at,
        )?;
    }
    advance_revision(&tx, &json!(at))?;
    tx.commit().map_err(err)?;
    Ok(json!({"ok":true}))
}

/// Acknowledge a chat input after its transcript write is durable. Compact
/// that same outbox record and advance only the matching active attempt.
pub(super) fn handoff(store: &mut Store, input: &Value) -> Result<Value> {
    if store.active || store.pending {
        return Err(err("delivery handoff requires an idle owner connection"));
    }
    let entry = input["entryId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| err("delivery handoff requires entryId"))?;
    let session = input["sessionId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| err("delivery handoff requires sessionId"))?;
    let at = input["at"]
        .as_f64()
        .ok_or_else(|| err("invalid handoff clock"))?;
    let tx = store
        .connection
        .as_mut()
        .ok_or_else(|| err("database closed"))?
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(err)?;
    let reject = |code: &str| -> Result<Value> {
        Ok(json!({"result":{"acknowledged":{"ok":false,"code":code}},"state":header(&tx)?}))
    };
    let fenced = super::schedule_handoff::protected(&tx, entry)?;
    let mut fenced_at = None;
    if fenced {
        if input["handoffFence"] != true {
            return reject("handoff_fenced");
        }
        let Some(token) = input["leaseToken"].as_str() else {
            return reject("lease_lost");
        };
        let Some(launcher) = input["launcherId"].as_str() else {
            return reject("handoff_fenced");
        };
        let Some(receipt) = input["receiptId"].as_str() else {
            return reject("handoff_receipt_required");
        };
        let Some(timestamp) = input["at"].as_i64() else {
            return reject("handoff_clock_required");
        };
        let replayed = match super::schedule_handoff::authorize_handoff_in_transaction(
            &tx, entry, session, token, launcher, receipt,
        ) {
            Ok(value) => value,
            Err(_) => return reject("handoff_fenced"),
        };
        if replayed {
            let Some(raw) = record::get_json(&tx, "outbox", entry, &[])? else {
                return reject("not_found");
            };
            let item = record::parse(&raw)?;
            if !is(&field(&item, "sessionId"), session) || !is(&field(&item, "state"), "delivered")
            {
                return reject("handoff_fenced");
            }
            return Ok(
                json!({"result":{"acknowledged":{"ok":true,"duplicate":true},"started":null},"state":header(&tx)?}),
            );
        }
        fenced_at = Some(timestamp);
    }
    let Some(raw) = record::get_json(&tx, "outbox", entry, &[])? else {
        return reject("not_found");
    };
    let mut item = record::parse(&raw)?;
    let id = V::string(entry);
    let lease_valid = if let Some(timestamp) = fenced_at {
        input["leaseToken"].as_str().is_some_and(|token| {
            super::schedule_handoff::same_handoff_lease(&item, token, timestamp)
        })
    } else {
        lease_matches(&item, input["leaseToken"].as_str(), at)
    };
    if field(&item, "id") != id
        || !is(&field(&item, "sessionId"), session)
        || !is(&field(&item, "state"), "leased")
        || !lease_valid
    {
        return reject("lease_lost");
    }
    let mut payload = field(&item, "payload");
    let typ = field(&payload, "type");
    let dispatch = is(&typ, "dispatch.request");
    if !is(&typ, "session.work") && input["standalone"] != true {
        return reject("delivery_type_mismatch");
    }
    let native = input["standalone"] == true
        || field(&field(&payload, "options"), "nativeShellWork") == V::Bool(true);
    if dispatch {
        let op_id = crate::js::to_serde(&field(&payload, "operationId"));
        let Some(op_id) = op_id.as_str() else {
            return reject("dispatch_execution_mismatch");
        };
        let mut op = super::standalone::row(&tx, "operations", op_id)?;
        if !is(&field(&op, "status"), "admitted")
            || !is(&field(&op, "requestOutboxId"), entry)
            || !is(&field(&field(&op, "spec"), "chatId"), session)
        {
            return reject("dispatch_execution_mismatch");
        }
        put(&mut op, "status", V::string("running"))?;
        put(&mut op, "startedAt", V::Number(at))?;
        put(&mut op, "updatedAt", V::Number(at))?;
        super::standalone::write(&tx, "operations", op_id, &op)?;
    }
    let clock = V::Number(at);
    put(&mut item, "state", V::string("delivered"))?;
    put(&mut item, "deliveredAt", clock.clone())?;
    put(&mut item, "updatedAt", clock.clone())?;
    for key in ["leasedAt", "leasedUntil", "leaseOwner", "leaseTokenHash"] {
        put(&mut item, key, V::Null)?;
    }
    let mut public = item.clone();
    if let V::Object(fields) = &mut public {
        fields.retain(|(name, _)| name != "leaseTokenHash");
    }
    if let V::Object(fields) = &mut payload {
        if fields.iter().any(|(name, _)| name == "message") {
            fields.retain(|(name, _)| name != "message");
            put(
                &mut payload,
                "messageRef",
                V::object(vec![("sessionId", V::string(session)), ("deliveryId", id)]),
            )?;
            put(&mut item, "payload", payload)?;
        }
    }
    write_record_json(&tx, "outbox", entry, &record::encode(&item)?)?;
    let started = mark_running(&tx, session, entry, &item, clock)?;
    if native && started.is_nullish() {
        return reject("active_delivery_mismatch");
    }
    advance_revision(&tx, &input["updatedAt"])?;
    if let Some(at) = fenced_at {
        super::schedule_handoff::finish_handoff_in_transaction(&tx, entry, at)?;
    }
    let result = V::object(vec![
        (
            "acknowledged",
            V::object(vec![("ok", V::Bool(true)), ("item", public)]),
        ),
        ("started", started),
    ]);
    let result_json = record::encode(&result)?;
    let state = header(&tx)?;
    tx.commit().map_err(err)?;
    Ok(json!({"resultJson":result_json,"state":state}))
}

fn mark_running(db: &Connection, session: &str, entry: &str, item: &V, at: V) -> Result<V> {
    let Some(raw) = record::get_json(db, "sessionSchedules", session, &[])? else {
        return Ok(V::Null);
    };
    let mut schedule = record::parse(&raw)?;
    let mut active = field(&schedule, "active");
    let attempt = field(item, "attempts");
    let claimed = field(&active, "attempt");
    let state = field(&schedule, "state");
    if !is(&field(&active, "deliveryId"), entry)
        || (truthy(&attempt) && truthy(&claimed) && attempt != claimed)
        || is(&state, "assessing")
        || is(&state, "frozen")
    {
        return Ok(V::Null);
    }
    let started_at = fallback(field(&active, "startedAt"), at.clone());
    put(&mut active, "startedAt", started_at)?;
    put(&mut active, "attempt", attempt)?;
    put(&mut schedule, "active", active)?;
    put(&mut schedule, "state", V::string("running"))?;
    put(&mut schedule, "freezeReason", V::Null)?;
    put(&mut schedule, "awaitingRequestId", V::Null)?;
    put(&mut schedule, "classifyState", V::string("P"))?;
    put(&mut schedule, "updatedAt", at)?;
    write_record_json(db, "sessionSchedules", session, &record::encode(&schedule)?)?;
    let queue = queue_rows(db, session, &schedule)?;
    public_schedule(db, &schedule, &queue)
}

fn advance_revision(db: &Connection, updated_at: &Value) -> Result<()> {
    if !updated_at.is_number() {
        return Err(err("invalid orchestration clock"));
    }
    let revision = meta(db, "revision")?
        .as_u64()
        .filter(|n| *n < 9_007_199_254_740_991)
        .ok_or_else(|| err("schedule revision exhausted"))?;
    set_meta(db, "revision", &json!(revision + 1))?;
    set_meta(db, "updatedAt", updated_at)
}

fn origin_dispatch(item: &V) -> V {
    let payload = field(item, "payload");
    let operation = if is(&field(&payload, "type"), "dispatch.request") {
        field(&payload, "operationId")
    } else {
        V::Null
    };
    fallback(
        field(&field(item, "turnLineage"), "originDispatchId"),
        fallback(
            field(&payload, "originDispatchId"),
            fallback(operation, V::Null),
        ),
    )
}

fn lease_matches(item: &V, token: Option<&str>, at: f64) -> bool {
    let until = field(item, "leasedUntil");
    match (field(item, "leaseTokenHash"), token) {
        (V::String(hash), Some(token)) if matches!(until, V::Number(expires) if expires > at) => {
            let actual = format!("{:x}", Sha256::digest(token.as_bytes()));
            timing_safe_equal_text(&hash.to_string_lossy().to_ascii_lowercase(), &actual)
        }
        // Older imported leases may have neither an expiry nor a token.
        (V::Undefined | V::Null, None) => until.is_nullish(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::super::Store;
    use serde_json::json;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDb {
        dir: PathBuf,
        path: PathBuf,
    }

    impl TempDb {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(1);
            let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "multicc-schedule-claim-{label}-{}-{seq}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("orchestration.sqlite");
            Self { dir, path }
        }
    }

    impl Drop for TempDb {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn open_store_with_pending(
        label: &str,
        initial_unattended: serde_json::Value,
    ) -> (TempDb, Store) {
        let tmp = TempDb::new(label);
        let mut store = Store::open(
            tmp.path.to_str().unwrap(),
            None,
            1,
            crate::orchestration_retention::RetentionPolicy::default(),
        )
        .unwrap();
        let entry = json!({
            "id": "e1",
            "sessionId": "s1",
            "state": "pending",
            "sequence": 1,
            "attempts": 0,
            "availableAt": 50,
            "directRun": true,
            "payload": {
                "type": "session.work",
                "source": "task-shell",
                "taskId": "t1",
                "message": "continue task",
                "options": {
                    "taskId": "t1",
                    "nativeShellWork": true
                }
            }
        });
        let category = json!({
            "classifyState": "D",
            "unattended": initial_unattended
        });
        let conn = store.connection.as_mut().unwrap();
        let tx = conn.transaction().unwrap();
        super::write_record_json(
            &tx,
            "outbox",
            "e1",
            &super::super::record::encode(&crate::js::from_serde(&entry)).unwrap(),
        )
        .unwrap();
        super::write_record_json(
            &tx,
            "sessionSchedules",
            "s1",
            &json!({"sessionId":"s1","state":"idle","active":null,"classifyState":"D"}).to_string(),
        )
        .unwrap();
        super::session_work_state::initialize_in_transaction(
            &tx,
            "s1",
            &super::session_work_state::EncodedState {
                pending_question_json: "null".into(),
                active_turn_json: "null".into(),
                category_json: super::super::record::encode(&crate::js::from_serde(&category))
                    .unwrap(),
            },
        )
        .unwrap();
        tx.commit().unwrap();
        (tmp, store)
    }

    #[test]
    fn delayed_insert_recovers_only_the_proven_finished_delivery() {
        let (_tmp, mut store) = open_store_with_pending("stale-assessment", json!(null));
        let db = store.conn().unwrap();
        let write = |collection, id, value: serde_json::Value| {
            super::write_record_json(db, collection, id, &value.to_string()).unwrap();
        };
        write(
            "outbox",
            "e1",
            json!({"id":"e1","sessionId":"s1","sequence":1,
            "state":"pending","attempts":0,"availableAt":80,
            "payload":{"type":"wait.resolved","mode":"delay","deliveryText":"other"}}),
        );
        write(
            "outbox",
            "old",
            json!({"id":"old","sessionId":"s1","sequence":2,
            "state":"delivered","nativeClaim":true,"attempts":1,"deliveredAt":55,"payload":{"taskId":"t1"}}),
        );
        write(
            "outbox",
            "w",
            json!({"id":"w","sessionId":"s1","sequence":3,
            "state":"pending","attempts":0,"availableAt":80,
            "payload":{"type":"wait.resolved","mode":"delay","deliveryText":"resume"}}),
        );
        write(
            "sessionSchedules",
            "s1",
            json!({"sessionId":"s1","state":"assessing",
            "active":{"entryId":"old","deliveryId":"old","taskId":"t1","startedAt":55,"attempt":1},
            "classifyState":"P"}),
        );
        let category =
            json!({"classifyState":"D","userInputSignalTurnId":"turn_1","lastTurnEndedAt":null});
        let set_category = |store: &Store, value: &serde_json::Value| {
            store.conn().unwrap().execute(
                "UPDATE orchestration_session_work_state SET category_json=?1 WHERE session_id='s1'",
                [value.to_string()],
            ).unwrap();
        };
        set_category(&store, &category);
        let inserted = store
            .request(
                "schedulerQueueChange",
                &json!({"sessionId":"s1","action":"insert_queued","entryId":"w","at":90}),
            )
            .unwrap();
        assert_eq!(inserted["ok"], true);
        let command = json!({"standalone":true,"sessionId":"s1","taskId":"t1","workerId":"worker","at":100,
            "completedDelivery":{"turnId":"turn_1","taskId":"t1","deliveryId":"old","endedAt":70}});
        for (name, bad) in [
            ("turnId", json!("other")),
            ("deliveryId", json!("other")),
            ("taskId", json!("other")),
            ("endedAt", json!(54)),
            ("endedAt", json!(101)),
        ] {
            let mut invalid = command.clone();
            invalid["completedDelivery"][name] = bad;
            assert!(
                store
                    .request("scheduleClaimChat", &invalid)
                    .unwrap()
                    .is_null(),
                "{name}"
            );
        }
        for (name, value) in [
            (
                "nativeWriter",
                json!({"turnId":"turn_1","transport":"stopped"}),
            ),
            ("residentWriter", json!({"guardTurnId":"turn_1"})),
            ("classifyState", json!("P")),
        ] {
            let mut blocked = category.clone();
            blocked[name] = value;
            set_category(&store, &blocked);
            assert!(
                store
                    .request("scheduleClaimChat", &command)
                    .unwrap()
                    .is_null(),
                "{name}"
            );
        }
        set_category(&store, &category);
        let set_turn = |store: &Store, turn: &str, pending: &str| {
            store.conn().unwrap().execute(
                "UPDATE orchestration_session_work_state SET active_turn_json=?1,pending_question_json=?2 WHERE session_id='s1'",
                [turn, pending],
            ).unwrap();
        };
        set_turn(&store, r#"{"_activeTurn":{"turnId":"turn_1"}}"#, "null");
        assert!(store
            .request("scheduleClaimChat", &command)
            .unwrap()
            .is_null());
        set_turn(&store, "null", r#"{"requestId":"q"}"#);
        assert!(store
            .request("scheduleClaimChat", &command)
            .unwrap()
            .is_null());
        set_turn(&store, "null", "null");
        let picked = store.request("scheduleClaimChat", &command).unwrap();
        assert_eq!(picked["entryId"], "w");
        assert_eq!(picked["attempt"], 1.0);
        let schedule =
            super::super::standalone::row(store.conn().unwrap(), "sessionSchedules", "s1").unwrap();
        let schedule = crate::js::to_serde(&schedule);
        assert_eq!(schedule["active"]["entryId"], "w");
        assert_eq!(schedule["lastDecision"]["action"], "superseded");
        assert!(schedule["priorityEntryId"].is_null());
        assert!(store
            .request("scheduleClaimChat", &command)
            .unwrap()
            .is_null());
    }

    #[test]
    fn completing_a_native_writer_and_its_schedule_is_atomic() {
        let (_tmp, mut store) = open_store_with_pending("atomic-writer", json!(null));
        let db = store.conn().unwrap();
        super::write_record_json(
            db,
            "sessionSchedules",
            "s1",
            &json!({
                "sessionId":"s1","state":"running","active":{
                    "entryId":"old","deliveryId":"old","taskId":"t1","attempt":1}
            })
            .to_string(),
        )
        .unwrap();
        let category =
            json!({"classifyState":"D","nativeWriter":{"turnId":"turn_1","transport":"stopped"}});
        db.execute(
            "UPDATE orchestration_session_work_state SET category_json=?1",
            [category.to_string()],
        )
        .unwrap();
        let op = "scheduleCompleteAtomicExperimental";
        let command = json!({"sessionId":"s1","at":100,"updatedAt":100,"expectedTaskIdJson":"\"t1\"",
            "expectedDeliveryId":"old","expectedAttempt":1,"expectedNativeWriterTurnId":"turn_1",
            "dispatchOutcome":{"turnId":"turn_1","status":"completed"},"reasonJson":"\"succeeded\"",
            "awaitingRequestIdJson":"null","classifyStateJson":"\"D\""});
        let mut stale = command.clone();
        stale["expectedNativeWriterTurnId"] = json!("turn_2");
        stale["dispatchOutcome"]["turnId"] = json!("turn_2");
        assert!(store.request(op, &stale).unwrap()["resultJson"]
            .as_str()
            .unwrap()
            .contains("writer_lease_stale"));
        store
            .conn()
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER reject_schedule BEFORE UPDATE ON orchestration_session_schedules
             BEGIN SELECT RAISE(ABORT, 'reject schedule'); END;",
            )
            .unwrap();
        assert!(store
            .request(op, &command)
            .unwrap_err()
            .contains("reject schedule"));
        let saved =
            super::session_work_state::snapshot_encoded(store.conn().unwrap(), "s1").unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(saved["categoryJson"].as_str().unwrap())
                .unwrap(),
            category
        );
        store
            .conn()
            .unwrap()
            .execute_batch("DROP TRIGGER reject_schedule")
            .unwrap();
        let response = store.request(op, &command).unwrap();
        let result: serde_json::Value =
            serde_json::from_str(response["resultJson"].as_str().unwrap()).unwrap();
        assert_eq!(result["ok"], true);
        assert_eq!(result["schedule"]["state"], "idle");
        let saved =
            super::session_work_state::snapshot_encoded(store.conn().unwrap(), "s1").unwrap();
        let category: serde_json::Value =
            serde_json::from_str(saved["categoryJson"].as_str().unwrap()).unwrap();
        assert!(category["nativeWriter"].is_null());
    }

    #[test]
    fn claim_chat_allows_active_unattended_session_via_select_queued() {
        let (_tmp, mut store) = open_store_with_pending(
            "active-unattended",
            json!({"status": "active", "deadlineAt": 9_999_999}),
        );
        let picked = store
            .request(
                "scheduleClaimChat",
                &json!({
                    "sessionId": "s1",
                    "taskId": "t1",
                    "workerId": "w1",
                    "at": 100
                }),
            )
            .unwrap();
        assert_eq!(picked["entryId"], "e1");
    }

    #[test]
    fn claim_chat_syncs_stopped_unattended_from_initial_category() {
        // Stale row in DB has unattended active with a pending retryAt on E
        // (so unattended holds back ordinary FIFO while active). Passing fresh
        // `stopped` in `initial.category.unattended` must sync the row and
        // immediately allow ordinary FIFO claiming.
        let (_tmp, mut store) = open_store_with_pending(
            "sync-stopped",
            json!({"status": "active", "deadlineAt": 9_999_999, "retryAt": 9_999_999}),
        );
        {
            let conn = store.connection.as_mut().unwrap();
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .unwrap();
            let stale_cat = json!({
                "classifyState": "E",
                "unattended": {"status": "active", "deadlineAt": 9_999_999, "retryAt": 9_999_999}
            });
            super::session_work_state::write_in_transaction(
                &tx,
                "s1",
                1,
                &super::session_work_state::EncodedState {
                    pending_question_json: "null".into(),
                    active_turn_json: "null".into(),
                    category_json: super::super::record::encode(&crate::js::from_serde(&stale_cat))
                        .unwrap(),
                },
            )
            .unwrap();
            tx.commit().unwrap();
        }
        let deferred = store
            .request(
                "scheduleClaimChat",
                &json!({
                    "sessionId": "s1",
                    "taskId": "t1",
                    "workerId": "w1",
                    "at": 100
                }),
            )
            .unwrap();
        assert!(
            deferred.is_null(),
            "active unattended retry should defer FIFO"
        );

        let picked = store
            .request(
                "scheduleClaimChat",
                &json!({
                    "sessionId": "s1",
                    "taskId": "t1",
                    "workerId": "w1",
                    "at": 100,
                    "initial": {
                        "pendingQuestion": null,
                        "category": {
                            "classifyState": "E",
                            "unattended": {"status": "stopped"}
                        }
                    }
                }),
            )
            .unwrap();
        assert_eq!(picked["entryId"], "e1");
        let conn = store.connection.as_ref().unwrap();
        let snap = super::session_work_state::snapshot_encoded(conn, "s1").unwrap();
        let cat: serde_json::Value =
            serde_json::from_str(snap["categoryJson"].as_str().unwrap()).unwrap();
        assert_eq!(cat["unattended"]["status"], "stopped");
    }

    #[test]
    fn insert_queued_unblocks_waiting_to_insert_during_unattended_fault_backoff_and_cancel_clears_supersession(
    ) {
        let (_tmp, mut store) = open_store_with_pending(
            "insert-unblocks-fault-backoff",
            json!({"status": "active", "deadlineAt": 9_999_999, "retryAt": 9_999_999}),
        );
        {
            let conn = store.connection.as_mut().unwrap();
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .unwrap();
            let fault_cat = json!({
                "classifyState": "E",
                "unattended": {"status": "active", "deadlineAt": 9_999_999, "retryAt": 9_999_999}
            });
            super::session_work_state::write_in_transaction(
                &tx,
                "s1",
                1,
                &super::session_work_state::EncodedState {
                    pending_question_json: "null".into(),
                    active_turn_json: "null".into(),
                    category_json: super::super::record::encode(&crate::js::from_serde(&fault_cat))
                        .unwrap(),
                },
            )
            .unwrap();
            tx.commit().unwrap();
        }
        // Before `insert_queued`, ordinary FIFO is held back by unattended retryAt.
        let deferred = store
            .request(
                "scheduleClaimChat",
                &json!({"sessionId":"s1","taskId":"t1","workerId":"w1","at":100}),
            )
            .unwrap();
        assert!(deferred.is_null());

        // Clicking "立即插入" (`insert_queued`) sets `priorityEntryId` ("等待插入")
        // and must allow immediate claiming without wedging behind `retryAt`.
        let inserted = store
            .request(
                "schedulerQueueChange",
                &json!({"sessionId":"s1","action":"insert_queued","entryId":"e1","at":110}),
            )
            .unwrap();
        assert_eq!(inserted["ok"], true, "{inserted}");

        let picked = store
            .request(
                "scheduleClaimChat",
                &json!({"sessionId":"s1","taskId":"t1","workerId":"w1","at":120}),
            )
            .unwrap();
        assert_eq!(picked["entryId"], "e1");

        // Now e1 is active ("starting"); stage e2 and e3, insert e2, cancel e2,
        // and verify inserting e3 is NOT blocked by `active_supersession_in_progress`.
        {
            let conn = store.connection.as_mut().unwrap();
            let tx = conn.transaction().unwrap();
            for (id, seq) in [("e2", 2), ("e3", 3)] {
                let row = json!({
                    "id": id,
                    "sessionId": "s1",
                    "state": "pending",
                    "sequence": seq,
                    "attempts": 0,
                    "availableAt": 120,
                    "directRun": true,
                    "payload": {
                        "type": "session.work",
                        "source": "task-shell",
                        "taskId": "t1",
                        "message": id,
                        "options": {"taskId": "t1", "nativeShellWork": true}
                    }
                });
                super::write_record_json(
                    &tx,
                    "outbox",
                    id,
                    &super::super::record::encode(&crate::js::from_serde(&row)).unwrap(),
                )
                .unwrap();
            }
            tx.commit().unwrap();
        }
        let ins2 = store
            .request(
                "schedulerQueueChange",
                &json!({"sessionId":"s1","action":"insert_queued","entryId":"e2","at":130}),
            )
            .unwrap();
        assert_eq!(ins2["ok"], true, "{ins2}");
        let cancel2 = store
            .request(
                "schedulerQueueChange",
                &json!({"sessionId":"s1","action":"cancel_queued","entryId":"e2","reason":"user removed","at":140}),
            )
            .unwrap();
        assert_eq!(cancel2["ok"], true, "{cancel2}");
        let queue_view = store
            .request("schedulerQueue", &json!({"sessionId":"s1","at":141}))
            .unwrap();
        assert_eq!(
            queue_view["active"]["supersededByEntryId"],
            serde_json::Value::Null
        );
        let ins3 = store
            .request(
                "schedulerQueueChange",
                &json!({"sessionId":"s1","action":"insert_queued","entryId":"e3","at":150}),
            )
            .unwrap();
        assert_eq!(ins3["ok"], true, "{ins3}");
    }

    #[test]
    fn claim_chat_standalone_claims_legacy_task_shell_entry_without_native_shell_work_flag() {
        let (_tmp, mut store) =
            open_store_with_pending("legacy-task-shell", serde_json::Value::Null);
        {
            let conn = store.connection.as_mut().unwrap();
            let tx = conn.transaction().unwrap();
            let legacy = json!({
                "id": "e1",
                "sessionId": "s1",
                "state": "pending",
                "sequence": 1,
                "attempts": 0,
                "availableAt": 50,
                "directRun": false,
                "payload": {
                    "type": "session.work",
                    "source": "task-shell",
                    "taskId": "t1",
                    "message": "legacy cron task-shell",
                    "options": {"taskId": "t1", "taskShellReceiptId": "sr_legacy"}
                }
            });
            super::write_record_json(
                &tx,
                "outbox",
                "e1",
                &super::super::record::encode(&crate::js::from_serde(&legacy)).unwrap(),
            )
            .unwrap();
            tx.commit().unwrap();
        }
        let non_standalone = store
            .request(
                "scheduleClaimChat",
                &json!({"sessionId":"s1","taskId":"t1","workerId":"w1","at":100}),
            )
            .unwrap();
        assert!(non_standalone.is_null());

        let standalone = store
            .request(
                "scheduleClaimChat",
                &json!({"sessionId":"s1","taskId":"t1","workerId":"w1","at":100,"standalone":true}),
            )
            .unwrap();
        assert_eq!(standalone["entryId"], "e1");
    }
}
