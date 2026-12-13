//! Peer receipt state is stored on the dispatch row owned by the scheduler.
use super::{
    err,
    schedule_admit_live::put,
    standalone::{bump, finish, row, write},
    Result, Store,
};
use crate::{
    cross_machine_dispatch::owner_matches,
    js::{from_serde, to_serde},
};
use rusqlite::{params, Connection, TransactionBehavior};
use serde_json::{json, Value};

fn terminal(status: &Value) -> bool {
    status.as_str().is_some_and(super::is_terminal_task_status)
}

fn settle(op: &Value) -> u64 {
    op["resultSettles"].as_u64().filter(|n| *n > 0).unwrap_or(1)
}

pub(super) const OUTGOING_SQL: &str =
    "SELECT id FROM orchestration_operations WHERE kind='dispatch'
             AND ?1='' AND id>?2
             AND (CASE WHEN json_valid(data_json) THEN json_type(data_json,'$.spec.remoteMachineId')='text' ELSE 1 END)
             AND (status NOT IN ('completed','failed','cancelled','interrupted')
                  OR json_extract(data_json,'$.result.source')
                       IN ('missing_dispatch_slave','turn_failed')
                  OR COALESCE(json_extract(data_json,'$.crossMachineReceivedSettle'),0)
                       > COALESCE(json_extract(data_json,'$.crossMachineSentAck'),0))
             ORDER BY id LIMIT 100";

fn list(db: &Connection, action: &str, input: &Value) -> Result<Value> {
    let after = input["after"].as_str().unwrap_or_default();
    let (sql, scope) = if action == "crossMachinePendingReceipts" {
        (
            "SELECT id FROM orchestration_operations WHERE kind='dispatch'
             AND owner_session_id=?1 AND id>?2
             AND status IN ('completed','failed','cancelled','interrupted')
             AND COALESCE(json_extract(data_json,'$.remoteReceiptAckedSettle'),0)
                  < COALESCE(json_extract(data_json,'$.resultSettles'),1)
             ORDER BY id LIMIT 100",
            format!(
                "__remote_machine__:{}",
                input["ownerId"].as_str().ok_or("ownerId required")?
            ),
        )
    } else {
        (OUTGOING_SQL, String::new())
    };
    let mut statement = db.prepare_cached(sql).map_err(err)?;
    let ids = statement
        .query_map(params![scope, after], |row| row.get::<_, String>(0))
        .map_err(err)?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(err)?;
    let mut operations = Vec::with_capacity(ids.len());
    for id in &ids {
        let op = to_serde(&row(db, "operations", id)?);
        if action != "crossMachinePendingReceipts"
            || owner_matches(
                op["spec"]["remoteMasterMachineId"].as_str(),
                input["ownerId"].as_str().unwrap_or_default(),
            )
        {
            operations.push(op);
        }
    }
    Ok(json!({"operations":operations,"after":ids.last().filter(|_| ids.len() == 100)}))
}

pub(super) fn command(store: &mut Store, action: &str, input: &Value) -> Result<Value> {
    if store.active || store.pending {
        return Err("cross-machine operation requires an idle owner connection".into());
    }
    if matches!(
        action,
        "crossMachinePendingReceipts" | "crossMachineOutgoing"
    ) {
        return list(store.conn()?, action, input);
    }
    let id = input["operationId"]
        .as_str()
        .ok_or("operationId required")?;
    let at = input["at"].as_i64().ok_or("clock required")?;
    let tx = store
        .connection
        .as_mut()
        .ok_or("database closed")?
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(err)?;
    let mut operation = row(&tx, "operations", id)?;
    let op = to_serde(&operation);
    let spec = &op["spec"];
    let owns = if action == "crossMachineAck" {
        owner_matches(
            spec["remoteMasterMachineId"].as_str(),
            input["ownerId"].as_str().unwrap_or_default(),
        )
    } else {
        input["machineId"].is_string()
            && spec["remoteMachineId"] == input["machineId"]
            && input["ownerSessionId"].is_string()
            && op["ownerSessionId"] == input["ownerSessionId"]
    };
    if op["kind"] != "dispatch" || !owns {
        return Ok(json!({"ok":false,"code":"dispatch_not_found"}));
    }
    let requested = input["settle"].as_u64().unwrap_or_default();
    let received = op["crossMachineReceivedSettle"]
        .as_u64()
        .unwrap_or_default();
    let changed;
    let response = match action {
        "crossMachineAck" => {
            if !terminal(&op["status"]) || requested == 0 || requested > settle(&op) {
                return Ok(json!({"ok":false,"code":"invalid_receipt_settle"}));
            }
            let previous = op["remoteReceiptAckedSettle"].as_u64().unwrap_or_default();
            let ack = requested.max(previous);
            changed = ack != previous;
            if changed {
                put(
                    &mut operation,
                    "remoteReceiptAckedSettle",
                    from_serde(&json!(ack)),
                )?;
            }
            json!({"ok":true,"operationId":id,"ackedSettle":ack})
        }
        "crossMachineObserve" => {
            let started = input["status"] == "running" && op["status"] == "admitted";
            changed = op["crossMachineAdmitted"] != true || started;
            if changed {
                put(
                    &mut operation,
                    "crossMachineAdmitted",
                    from_serde(&json!(true)),
                )?;
            }
            if started {
                put(&mut operation, "status", from_serde(&json!("running")))?;
                put(&mut operation, "updatedAt", from_serde(&json!(at)))?;
            }
            json!({"ok":true})
        }
        "crossMachineReject" => {
            changed = !terminal(&op["status"]) && op["crossMachineAdmitted"] != true;
            if changed {
                let result = json!({"status":"failed","source":"remote_admission_rejected", "error":input["error"]});
                finish(&tx, id, &mut operation, from_serde(&result), at, false)?;
                put(
                    &mut operation,
                    "crossMachineAdmissionError",
                    from_serde(&input["error"]),
                )?;
            }
            json!({"ok":true})
        }
        "crossMachineCancelRequested" => {
            let prior = &op["crossMachineCancel"];
            let upgrades =
                prior["cancelRunning"] != true && input["cancel"]["cancelRunning"] == true;
            changed = !terminal(&op["status"]) && (prior.is_null() || upgrades);
            if changed {
                put(
                    &mut operation,
                    "crossMachineCancel",
                    from_serde(&input["cancel"]),
                )?;
            }
            json!({"ok":true})
        }
        "crossMachineReceipt" => {
            let mut result = input["result"].clone();
            if !terminal(&input["status"]) || requested == 0 {
                return Ok(json!({"ok":false,"code":"invalid_receipt_settle"}));
            }
            changed = requested > received;
            if changed {
                if !result.is_object() {
                    result = json!({});
                }
                result["status"] = input["status"].clone();
                finish(
                    &tx,
                    id,
                    &mut operation,
                    from_serde(&result),
                    at,
                    received != 0,
                )?;
                put(
                    &mut operation,
                    "crossMachineReceivedSettle",
                    from_serde(&json!(requested)),
                )?;
                put(
                    &mut operation,
                    "crossMachineAdmitted",
                    from_serde(&json!(true)),
                )?;
            }
            json!({"ok":true,"settle":received.max(requested),"duplicate":!changed})
        }
        "crossMachineAckSent" => {
            let last = op["crossMachineSentAck"].as_u64().unwrap_or_default();
            let ack = requested.min(received).max(last);
            changed = ack != last;
            if changed {
                put(
                    &mut operation,
                    "crossMachineSentAck",
                    from_serde(&json!(ack)),
                )?;
            }
            json!({"ok":true,"ackedSettle":ack})
        }
        _ => return Err("unknown cross-machine operation".into()),
    };
    if changed {
        write(&tx, "operations", id, &operation)?;
        bump(&tx, at)?;
    }
    tx.commit().map_err(err)?;
    Ok(response)
}
