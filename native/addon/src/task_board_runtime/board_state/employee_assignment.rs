//! 内部专用员工投影持久 CAS，不经过普通任务注册的冲突保全逻辑。
use super::*;
use crate::host_api::{fold_string, json_call};
use serde_json::{json, Value};

fn projection(v: L<'_>) -> Result<Value> {
    if !v.truthy()? {
        return Ok(Value::Null);
    }
    let mut out = serde_json::Map::new();
    for key in [
        "id",
        "chatSessionId",
        "assigneeEmployeeId",
        "assigneeSnapshot",
        "employeeAssignmentVersion",
    ] {
        let value = v.get_key(text(v, key)?)?;
        let parsed = if value.nullish()? {
            if key == "employeeAssignmentVersion" {
                json!(0)
            } else {
                Value::Null
            }
        } else {
            let encoded = json_call(v, c"stringify", value)?;
            serde_json::from_str(&fold_string(encoded)?)
                .map_err(|e| v.type_error(&e.to_string()))?
        };
        out.insert(key.into(), parsed);
    }
    Ok(Value::Object(out))
}

pub(super) fn load<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let loaded = call(p.get(c"boardStore")?, c"loadPersisted", &[])?;
    let raw = loaded.get(c"raw")?;
    if !raw.truthy()? {
        return null(p);
    }
    let tasks = raw.get(c"tasks")?;
    if !tasks.truthy()? {
        return null(p);
    }
    fallback(tasks.get_key(id)?, V::Null)
}

pub(super) fn compare_and_set<'a>(
    p: L<'a>,
    id: L<'a>,
    before: L<'a>,
    after: L<'a>,
) -> Result<L<'a>> {
    let frame = fields(
        p,
        &[
            ("ports", p),
            ("id", id),
            ("before", before),
            ("after", after),
        ],
    )?;
    let run = function(frame, "", 1, 1, |f, args| {
        let p = f.get(c"ports")?;
        let id = f.get(c"id")?;
        let before_value = f.get(c"before")?;
        let after_value = f.get(c"after")?;
        for key in [
            "assigneeEmployeeId",
            "assigneeSnapshot",
            "employeeAssignmentVersion",
        ] {
            if after_value.get_key(text(p, key)?)?.undefined()? {
                return failure(p, text(p, "invalid_employee_assignment")?);
            }
        }
        let before = projection(before_value)?;
        let after = projection(after_value)?;
        let current = Host(p).tasks()?.get_key(id)?;
        let live = projection(current)?;
        let disk = projection(load(p, id)?)?;
        let identity_ok = before["id"] == after["id"]
            && before["id"].as_str() == Some(&fold_string(id)?)
            && before["chatSessionId"] == after["chatSessionId"]
            && !before["chatSessionId"].is_null();
        let next = before["employeeAssignmentVersion"]
            .as_u64()
            .and_then(|n| n.checked_add(1));
        if !identity_ok || next != after["employeeAssignmentVersion"].as_u64() {
            return failure(p, text(p, "invalid_employee_assignment")?);
        }
        if live == after && disk == after {
            return fields(p, &[("ok", flag(p, true)?), ("replayed", flag(p, true)?)]);
        }
        if live != before || disk != before {
            return failure(p, text(p, "board_cas_conflict")?);
        }
        for key in [
            "assigneeEmployeeId",
            "assigneeSnapshot",
            "employeeAssignmentVersion",
        ] {
            let k = text(p, key)?;
            current.set_key(k, f.get(c"after")?.get_key(k)?)?;
        }
        let previous = bump_revision(p)?;
        let saved = call(p.get(c"boardStore")?, c"persistStrict", &[previous]);
        if let Err(err) = saved {
            let reason = caught(p, err)?;
            let code = fold_string(fallback(reason.optional(c"code")?, V::from(""))?)?;
            args[0].call_plain(&[])?;
            return failure(
                p,
                text(
                    p,
                    if code == "TASK_BOARD_REVISION_CONFLICT" {
                        "board_cas_conflict"
                    } else {
                        "persistence_failed"
                    },
                )?,
            );
        }
        // 写成功后不得因读回异常回滚内存，否则会把已提交的磁盘记录伪装成未提交。
        let readback = p.catch(|| projection(load(p, id)?))?;
        if readback.as_ref() != Some(&after) {
            return failure(p, text(p, "board_readback_conflict")?);
        }
        fields(p, &[("ok", flag(p, true)?)])
    })?;
    call(p.get(c"boardStore")?, c"transaction", &[run])
}
