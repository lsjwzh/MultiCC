//! Dispatch status is scoped to the issuing session. Enrich each bounded
//! response with scheduler or peer queue information after checking ownership.
use super::*;

const SINGLE_TERMINAL: &str =
    "This dispatch is terminal. Re-routing is safe only if the user still wants another execution.";
const SINGLE_LIVE: &str = "This dispatch is still live. Do not re-dispatch the same task; wait, or call dispatch_cancel with this operation_id before re-routing.";
const LIST_LIVE: &str = "One or more dispatches are still live. Do not infer completion from session active/streaming flags or repository state. Wait, or cancel the original operation before re-routing.";
const LIST_IDLE: &str = "No matching live dispatch owned by this session was found.";

fn owned<'a>(j: L<'a>, op: L<'a>) -> Result<bool> {
    Ok(op.truthy()?
        && op.get(c"kind")?.is_string("dispatch")?
        && op.get(c"ownerSessionId")?.equals(caller(j)?)?)
}
fn render<'a>(frame: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let op = frame.get(c"operation")?;
    let spec = op.get(c"spec")?;
    let result = dispatch::result_text(op)?;
    let out = fields(
        op,
        &[
            ("operation_id", op.get(c"id")?),
            ("status", op.get(c"status")?),
            ("terminal", flag(op, term(op.get(c"status")?)?)?),
        ],
    )?;
    let machine = frame.get(c"machine")?;
    if machine.truthy()? {
        out.set(c"machine_id", machine)?;
        out.set(
            c"machine_name",
            or(spec.optional(c"remoteMachineName")?, machine)?,
        )?;
        out.set(
            c"remote_operation_id",
            or(spec.optional(c"remoteOperationId")?, op.get(c"id")?)?,
        )?;
    }
    out.set(c"target_session_id", absent(spec.optional(c"targetId")?)?)?;
    out.set(c"execution_session_id", frame.get(c"chatId")?)?;
    out.set(c"task_id", absent(spec.optional(c"taskId")?)?)?;
    let mode = spec.optional(c"resultMode")?;
    let mode = if mode.truthy()? {
        mode
    } else if spec.optional(c"oneWay")?.truthy()? {
        text(op, "one_way")?
    } else {
        null(op)?
    };
    out.set(c"mode", mode)?;
    out.set(c"queue_state", frame.get(c"queueState")?)?;
    let position = frame.get(c"position")?;
    if !position.nullish()? {
        out.set(c"queue_position", position)?;
    }
    for (key, name) in [
        (c"createdAt", c"created_at"),
        (c"startedAt", c"started_at"),
        (c"completedAt", c"completed_at"),
        (c"updatedAt", c"updated_at"),
    ] {
        out.set(name, absent(op.get(key)?)?)?;
    }
    if result.truthy()? {
        out.set(c"result", result)?;
    }
    Ok(out)
}
fn local_queue<'a>(frame: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let schedule = a[0];
    let entry = frame.get(c"entryId")?;
    let queued = or(schedule.optional(c"queued")?, array(frame)?)?;
    let matches = function(entry, "", 1, 1, |entry, a| {
        flag(entry, a[0].get(c"entryId")?.equals(entry)?)
    })?;
    let row = call(queued, c"find", &[matches])?;
    if row.truthy()? {
        frame.set(c"queueState", text(frame, "queued")?)?;
        let v = row.get(c"position")?;
        frame.set(c"position", if finite(v)? { v } else { null(frame)? })?;
    } else {
        let active = schedule.optional(c"active")?;
        if active.truthy()?
            && (active.get(c"entryId")?.equals(entry)?
                || active.get(c"deliveryId")?.equals(entry)?)
        {
            frame.set(c"queueState", text(frame, "started")?)?;
        } else if frame
            .get(c"operation")?
            .get(c"status")?
            .is_string("running")?
        {
            frame.set(c"queueState", text(frame, "running")?)?;
        }
    }
    undef(frame)
}
fn remote_queue<'a>(frame: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let res = a[0];
    if !res.optional(c"status")?.is_number(200.)? {
        return undef(frame);
    }
    let remote = res.optional(c"data")?.optional(c"dispatch")?;
    if !remote.truthy()? {
        return undef(frame);
    }
    let state = remote.get(c"queueState")?;
    if state.truthy()? {
        frame.set(c"queueState", state)?;
    }
    let position = remote.get(c"queuePosition")?;
    if finite(position)? {
        frame.set(c"position", position)?;
    }
    if !remote.get(c"terminal")?.truthy()? {
        return undef(frame);
    }
    let j = frame.get(c"job")?;
    let settle = remote::settle(rt(j)?, frame.get(c"machine")?, remote)?;
    then(settle, frame, |frame, _| {
        let j = frame.get(c"job")?;
        let read = ops(j, c"get", &[frame.get(c"operation")?.get(c"id")?])?;
        then(read, frame, |frame, a| {
            if a[0].truthy()? {
                frame.set(c"operation", a[0])?;
            }
            frame.set(c"queueState", text(frame, "terminal")?)?;
            undef(frame)
        })
    })
}
fn summary<'a>(j: L<'a>, op: L<'a>) -> Result<L<'a>> {
    let spec = op.get(c"spec")?;
    let machine = fallback(spec.optional(c"remoteMachineId")?, "".into())?;
    let chat = spec.optional(c"chatId")?;
    let chat = if chat.truthy()? {
        chat
    } else {
        absent(spec.optional(c"targetId")?)?
    };
    let entry = op.get(c"requestOutboxId")?;
    let entry = if entry.truthy()? {
        entry
    } else {
        cat(
            j,
            &[text(j, "operation:")?, op.get(c"id")?, text(j, ":request")?],
        )?
    };
    let terminal = term(op.get(c"status")?)?;
    let frame = fields(
        j,
        &[
            ("job", j),
            ("operation", op),
            ("machine", machine),
            ("chatId", chat),
            ("entryId", entry),
            (
                "queueState",
                text(j, if terminal { "terminal" } else { "unknown" })?,
            ),
            ("position", null(j)?),
        ],
    )?;
    if terminal {
        return render(frame, &mut []);
    }
    let details = if machine.truthy()? {
        let cm = rt(j)?.get(c"cm")?;
        if !cm.truthy()? {
            return render(frame, &mut []);
        }
        async_result(j, || {
            let path = path_id(j, "/api/cross-machine/dispatches/", op.get(c"id")?, "")?;
            let work = call(
                cm,
                c"requestJson",
                &[machine, text(j, "GET")?, path, null(j)?],
            )?;
            then(work, frame, remote_queue)
        })?
    } else if chat.truthy()? {
        async_result(j, || {
            then(port(j, c"schedulerStatus", &[chat])?, frame, local_queue)
        })?
    } else {
        return render(frame, &mut []);
    };
    then(recover(details, frame, noop)?, frame, render)
}

fn one<'a>(j: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let op = a[0];
    if !owned(j, op)? {
        return fail(
            rt(j)?,
            "dispatch_not_found",
            &format!(
                "dispatch {} was not found for this session",
                s(j.get(c"operationId")?)?
            ),
            404,
        );
    }
    // The instruction describes the original record, including when a peer
    // supplies a terminal receipt during enrichment.
    j.set(c"originalOperation", op)?;
    then(summary(j, op)?, j, |j, a| {
        let terminal = term(j.get(c"originalOperation")?.get(c"status")?)?;
        ok_fields(
            j,
            &[
                ("dispatch", a[0]),
                (
                    "instruction",
                    text(
                        j,
                        if terminal {
                            SINGLE_TERMINAL
                        } else {
                            SINGLE_LIVE
                        },
                    )?,
                ),
            ],
        )
    })
}
fn materialize<'a>(j: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let page = j.get(c"page")?;
    let index = j.get(c"index")?.number()? as u32;
    if index >= length(page)? {
        let rows = j.get(c"dispatches")?;
        let live = j.get(c"hasLive")?.truthy()?;
        return ok_fields(
            j,
            &[
                ("active_only", j.get(c"activeOnly")?),
                ("target_session_id", absent(j.get(c"targetId")?)?),
                ("dispatches", rows),
                ("count", rows.get(c"length")?),
                (
                    "instruction",
                    text(j, if live { LIST_LIVE } else { LIST_IDLE })?,
                ),
            ],
        );
    }
    let row = page.element(index)?;
    j.set(c"index", num(j, (index + 1).into())?)?;
    let pending = if j.get(c"useReferences")?.truthy()? {
        ops(j, c"get", &[row.get(c"id")?])?
    } else {
        row
    };
    then(pending, j, |j, a| {
        if !owned(j, a[0])? {
            return materialize(j, &mut []);
        }
        then(summary(j, a[0])?, j, |j, a| {
            push(j.get(c"dispatches")?, a[0])?;
            if !a[0].get(c"terminal")?.truthy()? {
                j.set(c"hasLive", flag(j, true)?)?;
            }
            materialize(j, &mut [])
        })
    })
}
fn select_page<'a>(j: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let target = j.get(c"targetId")?;
    let mut refs = a[0];
    if target.truthy()? {
        let matches = function(target, "", 1, 1, |target, a| {
            flag(
                target,
                a[0].get(c"spec")?.optional(c"targetId")?.equals(target)?,
            )
        })?;
        refs = call(refs, c"filter", &[matches])?;
    }
    let cmp = function(j, "", 2, 2, |j, a| {
        let delta = a[1].get(c"createdAt")?.number()? - a[0].get(c"createdAt")?.number()?;
        if delta != 0. && !delta.is_nan() {
            return num(j, delta);
        }
        call(a[1].get(c"id")?, c"localeCompare", &[a[0].get(c"id")?])
    })?;
    let sorted = call(refs, c"sort", &[cmp])?;
    j.set(
        c"page",
        slice(sorted, 0., Some(j.get(c"limit")?.number()?))?,
    )?;
    j.set(c"index", num(j, 0.)?)?;
    j.set(c"dispatches", array(j)?)?;
    materialize(j, &mut [])
}
pub(super) fn status(j: L<'_>) -> Result<L<'_>> {
    allowed(
        j,
        &["operation_id", "target_session_id", "active_only", "limit"],
    )?;
    let a = args(j)?;
    let raw = trimmed(a.get(c"operation_id")?)?;
    let target = a.get(c"target_session_id")?;
    let target = if target.nullish()? {
        text(j, "")?
    } else {
        id(rt(j)?, target, "target_session_id")?
    };
    let active = !a.get(c"active_only")?.is_false()?;
    let limit = fallback_number(a.get(c"limit")?, 20.)?;
    if limit.fract() != 0. || !(1. ..=100.).contains(&limit) {
        return invalid(rt(j)?, "limit must be an integer from 1 through 100");
    }
    if raw.truthy()? {
        let operation_id = id(rt(j)?, raw, "operation_id")?;
        j.set(c"operationId", operation_id)?;
        return then(ops(j, c"get", &[operation_id])?, j, one);
    }
    let statuses = if active {
        strings(j, &["admitted", "queued", "running", "pending"])?
    } else {
        undef(j)?
    };
    let refs = callable(opts(j)?.get(c"operations")?.get(c"listReferences")?)?;
    let query = fields(
        j,
        &[
            ("kind", text(j, "dispatch")?),
            ("ownerSessionId", caller(j)?),
            ("statuses", statuses),
        ],
    )?;
    j.set(c"targetId", target)?;
    j.set(c"activeOnly", flag(j, active)?)?;
    j.set(c"useReferences", flag(j, refs)?)?;
    j.set(c"limit", num(j, limit)?)?;
    let rows = ops(j, if refs { c"listReferences" } else { c"list" }, &[query])?;
    then(rows, j, select_page)
}
