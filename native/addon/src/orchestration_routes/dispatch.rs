use super::*;
pub(super) fn terminal(op: L<'_>) -> Result<bool> {
    Ok(matches!(
        s(op.get(c"status")?)?.as_str(),
        "completed" | "failed" | "cancelled" | "interrupted"
    ))
}
pub(super) fn target(op: L<'_>) -> Result<L<'_>> {
    let spec = op.get(c"spec")?;
    or(spec.optional(c"chatId")?, spec.optional(c"targetId")?)
}
pub(super) fn entry(op: L<'_>) -> Result<L<'_>> {
    let id = op.get(c"requestOutboxId")?;
    if id.truthy()? {
        Ok(id)
    } else {
        cat(
            op,
            &[
                text(op, "operation:")?,
                op.get(c"id")?,
                text(op, ":request")?,
            ],
        )
    }
}
pub(super) fn active_matches<'a>(schedule: L<'a>, entry: L<'a>) -> Result<bool> {
    let active = schedule.optional(c"active")?;
    Ok(active.truthy()?
        && (active.get(c"entryId")?.equals(entry)? || active.get(c"deliveryId")?.equals(entry)?))
}
pub(super) fn queue_fields<'a>(out: L<'a>, op: L<'a>, schedule: L<'a>) -> Result<()> {
    let entry = entry(op)?;
    let items = schedule.optional(c"queued")?;
    let mut queued = None;
    if items.truthy()? {
        items.for_each_while(|q| {
            if q.get(c"entryId")?.equals(entry)? {
                queued = Some(q);
            }
            Ok(queued.is_none())
        })?;
    }
    let state = if terminal(op)? {
        "terminal"
    } else if queued.is_some() {
        "queued"
    } else if active_matches(schedule, entry)? {
        "started"
    } else if op.get(c"status")?.is_string("running")? {
        "running"
    } else {
        "unknown"
    };
    out.set(c"queueState", text(out, state)?)?;
    if let Some(q) = queued {
        let pos = q.get(c"position")?;
        if finite(pos)? {
            out.set(c"queuePosition", pos)?;
        }
        out.set(c"queueLength", items.get(c"length")?)?;
    }
    Ok(())
}
fn project<'a>(p: L<'a>, op: L<'a>, schedule: L<'a>) -> Result<L<'a>> {
    let spec = op.get(c"spec")?;
    let session = id(p)?;
    let target_id = or(spec.optional(c"targetId")?, null(p)?)?;
    let record = if target_id.truthy()? {
        get(deps(p)?.get(c"records")?, target_id)?
    } else {
        null(p)?
    };
    let owner = op.get(c"ownerSessionId")?;
    let relation = if owner.equals(session)? {
        if spec.optional(c"chatId")?.equals(session)? {
            "self"
        } else {
            "owner"
        }
    } else {
        "target"
    };
    let out = fields(
        p,
        &[
            ("operationId", op.get(c"id")?),
            ("status", op.get(c"status")?),
            ("terminal", flag(p, terminal(op)?)?),
            ("relation", text(p, relation)?),
            ("ownerSessionId", owner),
            ("targetSessionId", target_id),
        ],
    )?;
    let remote = spec.optional(c"remoteMachineId")?;
    let label = record.optional(c"label")?;
    let label = if label.kind()? == sys::ValueType::napi_string && label.truthy()? {
        label
    } else if remote.truthy()? {
        spec.optional(c"targetLabel")?
    } else {
        undef(p)?
    };
    if label.kind()? == sys::ValueType::napi_string && label.truthy()? {
        out.set(c"targetLabel", label)?;
    }
    let task = record.optional(c"taskBoundTaskId")?;
    if task.kind()? == sys::ValueType::napi_string && task.truthy()? {
        out.set(c"targetTaskBoundTaskId", task)?;
    }
    if remote.truthy()? {
        out.set(c"machineId", remote)?;
        for (from, to) in [
            (c"remoteMachineName", c"machineName"),
            (c"remoteOperationId", c"remoteOperationId"),
        ] {
            let v = spec.get(from)?;
            if v.truthy()? {
                out.set(to, v)?;
            }
        }
    }
    out.set(c"executionSessionId", or(target(op)?, null(p)?)?)?;
    out.set(c"taskId", or(spec.optional(c"taskId")?, null(p)?)?)?;
    out.set(
        c"mode",
        or(
            spec.optional(c"resultMode")?,
            if spec.optional(c"oneWay")?.truthy()? {
                text(p, "one_way")?
            } else {
                null(p)?
            },
        )?,
    )?;
    queue_fields(out, op, schedule)?;
    for k in [c"createdAt", c"startedAt", c"completedAt", c"updatedAt"] {
        out.set(k, or(op.get(k)?, null(p)?)?)?;
    }
    Ok(out)
}
pub(super) fn list(p: L<'_>) -> Result<L<'_>> {
    let query = p.get(c"req")?.get(c"query")?;
    let relation = s(or(query.get(c"relation")?, text(p, "both")?)?)?;
    if !matches!(relation.as_str(), "both" | "owner" | "target") {
        return problem(p, 400, "invalid relation");
    }
    p.set(c"relation", text(p, &relation)?)?;
    p.set(
        c"activeOnly",
        flag(p, !query.get(c"activeOnly")?.is_string("false")?)?,
    )?;
    let recent = query.get(c"recentTerminalLimit")?;
    if !recent.nullish()? {
        let msg = "recentTerminalLimit must be an integer between 0 and 20";
        let val = string(recent)?;
        if !matches(val, r"^\d+$")? {
            return problem(p, 400, msg);
        }
        let n = val.number()?;
        if n > 20. {
            return problem(p, 400, msg);
        }
        p.set(c"recent", num(p, n)?)?;
    }
    then(
        references(p, fields(p, &[("kind", text(p, "dispatch")?)])?)?,
        p,
        select,
    )
}
fn sort_rows<'a>(rows: L<'a>, recent: bool) -> Result<()> {
    let cmp = function(flag(rows, recent)?, "newestFirst", 2, 2, |recent, a| {
        let time = |op: L<'_>| -> Result<f64> {
            let at = op.get(c"createdAt")?;
            if recent.is_true()? {
                or(
                    op.get(c"completedAt")?,
                    or(op.get(c"updatedAt")?, or(at, num(op, 0.)?)?)?,
                )?
                .number()
            } else {
                at.number()
            }
        };
        let diff = time(a[1])? - time(a[0])?;
        if diff == 0. || diff.is_nan() {
            call(a[1].get(c"id")?, c"localeCompare", &[a[0].get(c"id")?])
        } else {
            num(recent, diff)
        }
    })?;
    call(rows, c"sort", &[cmp])?;
    Ok(())
}
fn select<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let related = array(p)?;
    let id = id(p)?;
    let relation = s(p.get(c"relation")?)?;
    a[0].for_each(|op| {
        let owner = op.get(c"ownerSessionId")?.equals(id)?;
        let spec = op.get(c"spec")?;
        let target =
            spec.optional(c"chatId")?.equals(id)? || spec.optional(c"targetId")?.equals(id)?;
        if (owner && relation != "target") || (target && relation != "owner") {
            push(related, op)?;
        }
        Ok(())
    })?;
    sort_rows(related, false)?;
    let active = array(p)?;
    let ended = array(p)?;
    related.for_each(|op| push(if terminal(op)? { ended } else { active }, op))?;
    let live = slice(active, 0., Some(100.))?;
    let recent = p.get(c"recent")?;
    let rows = if p.get(c"activeOnly")?.is_true()? {
        live
    } else if recent.undefined()? {
        slice(related, 0., Some(100.))?
    } else {
        sort_rows(ended, true)?;
        call(
            live,
            c"concat",
            &[slice(ended, 0., Some(recent.number()?))?],
        )?
    };
    p.set(c"rows", rows)?;
    p.set(c"activeCount", active.get(c"length")?)?;
    p.set(c"terminalCount", ended.get(c"length")?)?;
    let schedules = map(p)?;
    p.set(c"schedules", schedules)?;
    let sched = scheduler(p)?;
    if !sched.truthy()? {
        return output(p, &mut []);
    }
    let pending = array(p)?;
    rows.for_each(|op| {
        let id = target(op)?;
        if !id.truthy()? || has(schedules, id)? {
            return Ok(());
        }
        put(schedules, id, null(p)?)?;
        let scope = fields(p, &[("schedules", schedules), ("id", id)])?;
        let status = async_result(p, || call(sched, c"status", &[id]))?;
        let read = recover(status, p, |p, _| null(p))?;
        push(
            pending,
            then(read, scope, |s, a| {
                put(s.get(c"schedules")?, s.get(c"id")?, a[0])?;
                undef(s)
            })?,
        )
    })?;
    then(all(pending)?, p, output)
}
fn output<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let dispatches = array(p)?;
    let mut ended = 0;
    p.get(c"rows")?.for_each(|op| {
        if terminal(op)? {
            ended += 1;
        }
        push(
            dispatches,
            project(p, op, get(p.get(c"schedules")?, target(op)?)?)?,
        )
    })?;
    let out = fields(
        p,
        &[
            ("ok", flag(p, true)?),
            ("sessionId", id(p)?),
            ("activeOnly", p.get(c"activeOnly")?),
            ("dispatches", dispatches),
            ("count", dispatches.get(c"length")?),
        ],
    )?;
    if !p.get(c"recent")?.undefined()? {
        out.set(c"activeCount", p.get(c"activeCount")?)?;
        out.set(
            c"activeTruncated",
            flag(p, p.get(c"activeCount")?.number()? > 100.)?,
        )?;
        out.set(c"terminalCount", p.get(c"terminalCount")?)?;
        out.set(c"returnedTerminalCount", num(p, ended as f64)?)?;
        out.set(c"recentTerminalLimit", p.get(c"recent")?)?;
    }
    out.set(
        c"authoritative",
        text(p, "durable_operation_plus_target_fifo")?,
    )?;
    out.set(
        c"note",
        text(
            p,
            "active/streaming/clients are process-presence signals, not dispatch completion.",
        )?,
    )?;
    respond(p, 200, out)
}
