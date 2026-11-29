use super::*;

fn identifier(v: L<'_>, limit: f64) -> Result<L<'_>> {
    if v.kind()? == sys::ValueType::napi_string && v.truthy()? {
        slice(v, 0., Some(limit))
    } else {
        null(v)
    }
}
fn reference(m: L<'_>) -> Result<L<'_>> {
    fields(
        m,
        &[
            ("id", identifier(m.optional(c"id")?, 200.)?),
            (
                "sourceSessionId",
                identifier(m.optional(c"sourceSessionId")?, 200.)?,
            ),
            (
                "sourceMessageId",
                identifier(m.optional(c"sourceMessageId")?, 200.)?,
            ),
            ("ts", or(num(m, zero(m.optional(c"ts")?)?)?, null(m)?)?),
        ],
    )
}
fn entry<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    fields(
        p,
        &[
            ("taskId", id),
            ("taskName", null(p)?),
            ("segments", array(p)?),
            ("turnIds", set(p)?),
            ("messageCount", num(p, 0.)?),
            ("userMessageCount", num(p, 0.)?),
            ("firstMessageRef", null(p)?),
            ("lastMessageRef", null(p)?),
            ("segmentTruncated", flag(p, false)?),
        ],
    )
}
fn increment(o: L<'_>, key: &CStr) -> Result<()> {
    o.set(key, num(o, o.get(key)?.number()? + 1.)?)
}
fn display<'a>(o: L<'a>, entry: L<'a>, task: L<'a>, empty: bool) -> Result<L<'a>> {
    let id = entry.get(c"taskId")?;
    let code = if callable(o.get(c"codeFor")?)? {
        call(
            string(or(o.get(c"codeFor")?.call_plain(&[id])?, text(o, "")?)?)?,
            c"trim",
            &[],
        )?
    } else {
        text(o, "")?
    };
    let code = call(code, c"toUpperCase", &[])?;
    let code_text = strval(code)?;
    let valid = code_text.len() == 4
        && code_text
            .bytes()
            .all(|c| c.is_ascii_digit() || c.is_ascii_uppercase());
    let caps = if callable(o.get(c"capabilitiesOf")?)? {
        or(
            o.get(c"capabilitiesOf")?.call_plain(&[task, id])?,
            fields(o, &[])?,
        )?
    } else {
        fields(o, &[])?
    };
    let out = fields(
        o,
        &[
            ("taskId", id),
            ("shortCode", if valid { code } else { text(o, "")? }),
            (
                "title",
                or(
                    identifier(task.optional(c"title")?, 160.)?,
                    or(identifier(entry.get(c"taskName")?, 160.)?, text(o, "")?)?,
                )?,
            ),
            (
                "status",
                or(
                    identifier(task.optional(c"status")?, 40.)?,
                    text(o, "active")?,
                )?,
            ),
            (
                "state",
                or(identifier(task.optional(c"state")?, 40.)?, null(o)?)?,
            ),
            (
                "turnCount",
                or(
                    entry.get(c"turnIds")?.get(c"size")?,
                    entry.get(c"userMessageCount")?,
                )?,
            ),
            ("messageCount", entry.get(c"messageCount")?),
        ],
    )?;
    if empty {
        out.assign(c"empty", flag(o, true)?)?;
    }
    for key in [c"firstMessageRef", c"lastMessageRef"] {
        out.assign(key, entry.get(key)?)?;
    }
    out.assign(
        c"truncated",
        flag(o, entry.get(c"segmentTruncated")?.is_true()?)?,
    )?;
    out.assign(c"segments", entry.get(c"segments")?)?;
    let target =
        callable(o.get(c"isTarget")?)? && o.get(c"isTarget")?.call_plain(&[id])?.is_true()?;
    out.assign(c"target", flag(o, target)?)?;
    out.assign(
        c"capabilities",
        fields(
            o,
            &[
                ("canDetach", flag(o, caps.get(c"canDetach")?.is_true()?)?),
                (
                    "canSelectTarget",
                    flag(o, caps.get(c"canSelectTarget")?.is_true()?)?,
                ),
            ],
        )?,
    )?;
    Ok(out)
}
fn build<'a>(p: L<'a>, o: L<'a>) -> Result<L<'a>> {
    let rows = o.get(c"messages")?;
    let rows = if rows.is_array()? { rows } else { array(p)? };
    let by_id = map(p)?;
    let ordered = array(p)?;
    let records = map(p)?;
    let tasks = default(o.get(c"tasks")?, array(p)?)?;
    if tasks.is_array()? {
        tasks.for_each(|t| {
            if t.truthy()? && t.get(c"id")?.kind()? == sys::ValueType::napi_string {
                call(records, c"set", &[t.get(c"id")?, t])?;
            }
            Ok(())
        })?;
    }
    let mut unassigned = 0.;
    let mut first = null(p)?;
    let mut last = null(p)?;
    let mut truncated = false;
    let mut previous = null(p)?;
    rows.for_each(|message| {
        if !message.truthy()? || message.kind()? != sys::ValueType::napi_object {
            return Ok(());
        }
        let id = identifier(message.get(c"taskId")?, 200.)?;
        if !id.truthy()? {
            let r = reference(message)?;
            unassigned += 1.;
            first = or(first, r)?;
            last = r;
            previous = null(p)?;
            return Ok(());
        }
        let mut e = call(by_id, c"get", &[id])?;
        if !e.truthy()? {
            if len(ordered)? >= 400 {
                truncated = true;
                previous = null(p)?;
                return Ok(());
            }
            e = entry(p, id)?;
            call(by_id, c"set", &[id, e])?;
            push(ordered, e)?;
        }
        let r = reference(message)?;
        let segments = e.get(c"segments")?;
        let count = len(segments)?;
        let tail = if count > 0 {
            at(segments, count - 1)?
        } else {
            undef(p)?
        };
        if tail.truthy()? && previous.equals(id)? {
            tail.set(c"lastMessageRef", r)?;
            tail.set(c"lastTs", r.get(c"ts")?)?;
            increment(tail, c"messageCount")?;
        } else if count >= 200 {
            e.set(c"segmentTruncated", flag(p, true)?)?;
        } else {
            push(
                segments,
                fields(
                    p,
                    &[
                        ("firstMessageRef", r),
                        ("lastMessageRef", r),
                        ("messageCount", num(p, 1.)?),
                        ("firstTs", r.get(c"ts")?),
                        ("lastTs", r.get(c"ts")?),
                    ],
                )?,
            )?;
        }
        let turn = message.get(c"turnId")?;
        if turn.kind()? == sys::ValueType::napi_string && turn.truthy()? {
            call(e.get(c"turnIds")?, c"add", &[turn])?;
        }
        if is(message.get(c"role")?, "user")? {
            increment(e, c"userMessageCount")?;
        }
        increment(e, c"messageCount")?;
        e.set(c"firstMessageRef", or(e.get(c"firstMessageRef")?, r)?)?;
        e.set(c"lastMessageRef", r)?;
        let name = message.get(c"taskName")?;
        if !e.get(c"taskName")?.truthy()?
            && name.kind()? == sys::ValueType::napi_string
            && name.truthy()?
        {
            e.set(c"taskName", name)?;
        }
        previous = id;
        Ok(())
    })?;
    let entries = array(p)?;
    ordered.for_each(|e| {
        push(
            entries,
            display(
                o,
                e,
                or(call(records, c"get", &[e.get(c"taskId")?])?, null(p)?)?,
                false,
            )?,
        )
    })?;
    if default(o.get(c"includeEmpty")?, flag(p, false)?)?.truthy()? {
        records.for_each(|pair| {
            let id = at(pair, 0)?;
            if !call(by_id, c"has", &[id])?.truthy()? && len(entries)? < 400 {
                push(entries, display(o, entry(p, id)?, at(pair, 1)?, true)?)?;
            }
            Ok(())
        })?;
    }
    let revision_rows = array(p)?;
    entries.for_each(|e| {
        let segments = array(p)?;
        e.get(c"segments")?.for_each(|s| {
            push(
                segments,
                array_of(
                    p,
                    &[
                        s.get(c"firstMessageRef")?.optional(c"id")?,
                        s.get(c"lastMessageRef")?.optional(c"id")?,
                        s.get(c"messageCount")?,
                    ],
                )?,
            )
        })?;
        push(
            revision_rows,
            array_of(
                p,
                &[
                    e.get(c"taskId")?,
                    e.get(c"turnCount")?,
                    e.get(c"messageCount")?,
                    segments,
                ],
            )?,
        )
    })?;
    let revision = hash(
        p,
        stringify(fields(
            p,
            &[
                ("shellId", or(o.get(c"shellId")?, null(p)?)?),
                ("unassignedCount", num(p, unassigned)?),
                ("tasks", revision_rows),
            ],
        )?)?,
    )?;
    let cursor = o.get(c"cursorVersion")?.explicit_number()?;
    let generated = default(o.get(c"now")?, now(p)?)?;
    fields(
        p,
        &[
            ("version", num(p, 1.)?),
            (
                "shellId",
                or(identifier(o.get(c"shellId")?, 200.)?, null(p)?)?,
            ),
            ("scopeRevision", revision),
            (
                "cursorVersion",
                num(p, if cursor.is_finite() { cursor } else { 0. })?,
            ),
            ("generatedAt", or(num(p, zero(generated)?)?, now(p)?)?),
            ("truncated", flag(p, truncated)?),
            ("taskCount", num(p, len(entries)? as f64)?),
            (
                "unassigned",
                fields(
                    p,
                    &[
                        ("messageCount", num(p, unassigned)?),
                        ("firstMessageRef", first),
                        ("lastMessageRef", last),
                    ],
                )?,
            ),
            ("tasks", entries),
        ],
    )
}
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    fields(
        p,
        &[
            ("MAX_TASKS", num(p, 400.)?),
            ("MAX_SEGMENTS_PER_TASK", num(p, 200.)?),
            (
                "buildTaskIndex",
                function(p, "buildTaskIndex", 1, 1, |p, a| build(p, a[0]))?,
            ),
            (
                "collectTaskIndex",
                function(p, "collectTaskIndex", 3, 4, |p, a| {
                    let o = default_object(a[3])?;
                    let messages = super::history::project(
                        p,
                        a[0],
                        a[1],
                        a[2],
                        fields(
                            p,
                            &[
                                ("includeHidden", flag(p, true)?),
                                ("overlay", o.get(c"overlay")?),
                            ],
                        )?,
                    )?;
                    let options = fields(
                        p,
                        &[
                            (
                                "shellId",
                                or(a[0].optional(c"shellId")?, a[0].optional(c"id")?)?,
                            ),
                            ("messages", messages),
                        ],
                    )?;
                    for key in [
                        c"now",
                        c"tasks",
                        c"codeFor",
                        c"capabilitiesOf",
                        c"isTarget",
                        c"cursorVersion",
                    ] {
                        options.set(key, o.get(key)?)?;
                    }
                    options.set(
                        c"includeEmpty",
                        flag(p, o.get(c"includeEmpty")?.is_true()?)?,
                    )?;
                    build(p, options)
                })?,
            ),
        ],
    )
}
