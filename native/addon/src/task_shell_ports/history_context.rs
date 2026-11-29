use super::*;

pub(super) fn records<'a>(scope: L<'a>, read: L<'a>, state: L<'a>) -> Result<L<'a>> {
    let out = array(scope)?;
    scope.get(c"sessionIds")?.for_each(|sid| {
        let rows = read.call_plain(&[sid])?;
        let live = if state.nullish()? {
            undef(scope)?
        } else {
            state.call_plain(&[sid])?
        };
        let mut active = None;
        if live.optional(c"isStreaming")?.truthy()? {
            for i in 0..len(rows)? {
                if is(at(rows, i)?.get(c"role")?, "user")? {
                    active = Some(i);
                }
            }
        }
        for i in 0..len(rows)? {
            let row = at(rows, i)?;
            let value = spread(row)?;
            value.assign(c"sourceSessionId", sid)?;
            value.assign(c"sourceMessageId", row.get(c"id")?)?;
            value.assign(
                c"contextMessageId",
                concat(scope, &[sid, text(scope, ":")?, row.get(c"id")?])?,
            )?;
            if active.is_some_and(|start| i >= start) {
                value.assign(c"inProgress", flag(scope, true)?)?;
            }
            push(out, value)?;
        }
        Ok(())
    })?;
    call(
        out,
        c"sort",
        &[function(scope, "", 2, 2, |p, a| {
            num(p, zero(a[0].get(c"ts")?)? - zero(a[1].get(c"ts")?)?)
        })?],
    )
}
fn excerpt<'a>(message: L<'a>, max: f64) -> Result<L<'a>> {
    let out = fields(message, &[])?;
    for key in [
        c"id",
        c"role",
        c"taskId",
        c"turnId",
        c"ts",
        c"partial",
        c"error",
        c"cancelled",
        c"_interim",
        c"inProgress",
        c"sourceSessionId",
        c"sourceMessageId",
        c"contextMessageId",
        c"sourceWorkspace",
    ] {
        let v = message.get(key)?;
        if !v.undefined()? {
            out.set(key, v)?;
        }
    }
    let body = fields(
        message,
        &[
            ("content", message.get(c"content")?),
            ("tools", message.get(c"tools")?),
        ],
    )?;
    let text = stringify(body)?;
    let length = len(text)? as f64;
    if length <= max {
        out.assign(c"content", message.get(c"content")?)?;
        out.assign(c"tools", message.get(c"tools")?)?;
    } else {
        out.assign(c"evidenceExcerpt", slice(text, 0., Some(max))?)?;
        out.assign(c"truncated", flag(message, true)?)?;
        out.assign(c"nextOffset", num(message, max)?)?;
        out.assign(c"totalChars", num(message, length)?)?;
    }
    Ok(out)
}
pub(super) fn snapshot<'a>(p: L<'a>, task: L<'a>, rows: L<'a>, count: L<'a>) -> Result<L<'a>> {
    let selected = slice(rows, -10., None)?;
    let n = len(selected)?;
    let mut has_user = false;
    selected.for_each(|m| {
        has_user |= is(m.get(c"role")?, "user")?;
        Ok(())
    })?;
    if n > 0 && !has_user {
        for i in (0..len(rows)?).rev() {
            let row = at(rows, i)?;
            if is(row.get(c"role")?, "user")? {
                selected.set_key(num(p, 0.)?, row)?;
                break;
            }
        }
    }
    let messages = array(p)?;
    selected.for_each(|m| {
        push(
            messages,
            excerpt(m, (12000. / f64::from(n.max(1))).floor())?,
        )
    })?;
    let value = fields(
        p,
        &[
            ("version", num(p, 2.)?),
            ("taskId", task),
            ("messages", messages),
            (
                "omittedMessages",
                num(
                    p,
                    default(count, num(p, len(rows)? as f64)?)?.explicit_number()? - n as f64,
                )?,
            ),
        ],
    )?;
    value.assign(c"hash", hash(p, value)?)?;
    Ok(value)
}
fn handoff<'a>(p: L<'a>, task: L<'a>, history: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let turn = options.get(c"turnId")?;
    let receipt = options.get(c"receipt")?;
    let sid = options.get(c"sessionId")?;
    let mut end = None;
    for i in 0..len(history)? {
        if at(history, i)?
            .get(c"id")?
            .equals(options.get(c"anchorMessageId")?)?
        {
            end = Some(i);
            break;
        }
    }
    let candidates = if let Some(i) = end {
        slice(history, 0., Some((i + 1) as f64))?
    } else {
        history
    };
    let mut selected = array(p)?;
    candidates.for_each(|m| {
        if if turn.truthy()? {
            m.get(c"turnId")?.equals(turn)?
        } else {
            m.get(c"clientMsgId")?.equals(receipt.get(c"id")?)?
        } {
            push(selected, m)?;
        }
        Ok(())
    })?;
    if len(selected)? == 0 {
        if let Some(i) = end {
            if !at(history, i)?.get(c"turnId")?.truthy()? {
                let mut start = 0;
                for j in 0..len(candidates)? {
                    if is(at(candidates, j)?.get(c"role")?, "user")? {
                        start = j;
                    }
                }
                selected = slice(candidates, start as f64, None)?;
            }
        }
    }
    let rows = array(p)?;
    let mut has_user = false;
    selected.for_each(|m| {
        has_user |= is(m.get(c"role")?, "user")?;
        let row = spread(m)?;
        for (key, v) in [
            (c"taskId", task),
            (c"sourceSessionId", sid),
            (c"sourceWorkspace", options.get(c"sourceWorkspace")?),
            (c"sourceMessageId", m.get(c"id")?),
        ] {
            row.assign(key, v)?;
        }
        row.assign(
            c"contextMessageId",
            concat(p, &[sid, text(p, ":")?, m.get(c"id")?])?,
        )?;
        push(rows, row)
    })?;
    if !has_user {
        call(
            rows,
            c"unshift",
            &[fields(
                p,
                &[
                    ("role", text(p, "user")?),
                    ("content", receipt.get(c"payload")?.get(c"text")?),
                    ("taskId", task),
                    ("turnId", turn),
                    ("sourceSessionId", sid),
                    ("receiptId", receipt.get(c"id")?),
                ],
            )?],
        )?;
    }
    snapshot(p, task, rows, undef(p)?)
}
fn page<'a>(rows: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let o = default_object(options)?;
    let selected = array(rows)?;
    let task = o.get(c"task_id")?;
    rows.for_each(|m| {
        if !task.truthy()? || m.get(c"taskId")?.equals(task)? {
            push(selected, m)?;
        }
        Ok(())
    })?;
    let missing = || {
        fields(
            rows,
            &[("found", flag(rows, false)?), ("messages", array(rows)?)],
        )
    };
    let id = o.get(c"message_id")?;
    if id.truthy()? {
        for i in 0..len(selected)? {
            let m = at(selected, i)?;
            if m.get(c"contextMessageId")?.equals(id)? {
                let body = stringify(fields(
                    rows,
                    &[("content", m.get(c"content")?), ("tools", m.get(c"tools")?)],
                )?)?;
                let offset = default(o.get(c"offset")?, num(rows, 0.)?)?;
                // JS addition is intentional: a string offset keeps the old coercion contract.
                let sum = if offset.kind()? == sys::ValueType::napi_string {
                    text(rows, &format!("{}12000", strval(offset)?))?
                } else {
                    num(rows, offset.explicit_number()? + 12000.)?
                };
                let end = call(
                    rows.global()?.get(c"Math")?,
                    c"min",
                    &[num(rows, len(body)? as f64)?, sum],
                )?;
                let truncated = end.number()? < len(body)? as f64;
                let value = excerpt(m, 0.)?;
                value.assign(c"evidenceExcerpt", call(body, c"slice", &[offset, end])?)?;
                value.assign(c"offset", offset)?;
                value.assign(c"nextOffset", if truncated { end } else { null(rows)? })?;
                value.assign(c"truncated", flag(rows, truncated)?)?;
                return fields(rows, &[("found", flag(rows, true)?), ("message", value)]);
            }
        }
        return missing();
    }
    let before = o.get(c"before")?;
    let mut end = len(selected)? as i64;
    if before.truthy()? {
        end = -1;
        for i in 0..len(selected)? {
            if at(selected, i)?.get(c"contextMessageId")?.equals(before)? {
                end = i as i64;
                break;
            }
        }
    }
    if end < 0 {
        return missing();
    }
    let limit = default(o.get(c"limit")?, num(rows, 5.)?)?.explicit_number()?;
    let start = call(
        rows.global()?.get(c"Math")?,
        c"max",
        &[num(rows, 0.)?, num(rows, end as f64 - limit)?],
    )?;
    let messages = array(rows)?;
    slice(selected, start.number()?, Some(end as f64))?
        .for_each(|m| push(messages, excerpt(m, (24000. / limit).floor())?))?;
    fields(
        rows,
        &[
            ("found", flag(rows, true)?),
            ("messages", messages),
            ("hasMore", flag(rows, start.number()? > 0.)?),
            (
                "before",
                or(
                    selected.get_key(start)?.optional(c"contextMessageId")?,
                    null(rows)?,
                )?,
            ),
        ],
    )
}
fn snapshots<'a>(p: L<'a>, page: L<'a>) -> Result<L<'a>> {
    let groups = map(p)?;
    let rows = or(
        page.get(c"messages")?,
        if page.get(c"message")?.truthy()? {
            array_of(p, &[page.get(c"message")?])?
        } else {
            array(p)?
        },
    )?;
    rows.for_each(|m| {
        let id = or(m.get(c"taskId")?, null(p)?)?;
        if !call(groups, c"has", &[id])?.truthy()? {
            call(groups, c"set", &[id, array(p)?])?;
        }
        push(call(groups, c"get", &[id])?, m)
    })?;
    let out = array(p)?;
    list(groups)?.for_each(|entry| {
        let v = fields(
            p,
            &[
                ("version", num(p, 2.)?),
                ("taskId", at(entry, 0)?),
                ("messages", at(entry, 1)?),
            ],
        )?;
        v.assign(c"hash", hash(p, v)?)?;
        push(out, v)
    })?;
    Ok(out)
}
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    fields(
        p,
        &[
            (
                "shellRecords",
                function(p, "shellRecords", 3, 3, |_, a| records(a[0], a[1], a[2]))?,
            ),
            (
                "historySnapshot",
                function(p, "historySnapshot", 2, 3, |p, a| {
                    snapshot(p, a[0], a[1], a[2])
                })?,
            ),
            (
                "handoffSnapshot",
                function(p, "handoffSnapshot", 3, 3, |p, a| {
                    handoff(p, a[0], a[1], a[2])
                })?,
            ),
            (
                "contextPage",
                function(p, "contextPage", 1, 2, |_, a| page(a[0], a[1]))?,
            ),
            (
                "pageSnapshots",
                function(p, "pageSnapshots", 1, 1, |p, a| snapshots(p, a[0]))?,
            ),
            (
                "relatedHistory",
                function(p, "relatedHistory", 1, 1, |p, a| {
                    call(
                        native(p)?,
                        c"relatedTaskHistory",
                        &[
                            a[0],
                            function(p, "shellRecords", 3, 3, |_, a| records(a[0], a[1], a[2]))?,
                        ],
                    )
                })?,
            ),
        ],
    )
}
