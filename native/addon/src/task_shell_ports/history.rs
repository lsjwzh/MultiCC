use super::*;

pub(super) fn project<'a>(
    p: L<'a>,
    scope: L<'a>,
    read: L<'a>,
    state: L<'a>,
    options: L<'a>,
) -> Result<L<'a>> {
    let o = default_object(options)?;
    let messages = array(p)?;
    let timestamp = now(p)?;
    let clock = function(timestamp, "", 0, 0, |at, _| Ok(at))?;
    scope.get(c"sessionIds")?.for_each(|sid| {
        let live = if state.nullish()? {
            undef(p)?
        } else {
            state.call_plain(&[sid])?
        };
        let rows = read.call_plain(&[sid, flag(p, o.get(c"includeHidden")?.is_true()?)?])?;
        let replay = if live.optional(c"isStreaming")?.truthy()? {
            call(
                native(p)?,
                c"chatHistoryBuildReplayMessages",
                &[rows, live, clock],
            )?
        } else {
            rows
        };
        replay.for_each(|m| {
            let source = or(
                m.get(c"id")?,
                concat(
                    p,
                    &[
                        text(p, "live-")?,
                        or(live.optional(c"_currentTaskId")?, text(p, "turn")?)?,
                    ],
                )?,
            )?;
            let v = spread(m)?;
            v.assign(c"id", concat(p, &[sid, text(p, ":")?, source])?)?;
            v.assign(c"sourceSessionId", sid)?;
            v.assign(c"sourceMessageId", source)?;
            v.assign(
                c"streaming",
                flag(
                    p,
                    sid.equals(o.get(c"activeSessionId")?)? && m.get(c"streaming")?.is_true()?,
                )?,
            )?;
            push(messages, v)
        })
    })?;
    call(
        messages,
        c"sort",
        &[function(p, "", 2, 2, |p, a| {
            let difference = zero(a[0].get(c"ts")?)? - zero(a[1].get(c"ts")?)?;
            num(
                p,
                if difference == 0. || difference.is_nan() {
                    a[0].get(c"streaming")?.explicit_number()?
                        - a[1].get(c"streaming")?.explicit_number()?
                } else {
                    difference
                },
            )
        })?],
    )?;
    if callable(o.get(c"overlay")?)? {
        call(o, c"overlay", &[messages])
    } else {
        Ok(messages)
    }
}
fn page<'a>(p: L<'a>, scope: L<'a>, read: L<'a>, state: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let o = default_object(options)?;
    let messages = project(p, scope, read, state, o)?;
    let parsed = p
        .global()?
        .get(c"parseInt")?
        .call_plain(&[o.get(c"limit")?, num(p, 10.)?])?;
    let limit = zero(or(parsed, num(p, 5.)?)?)?.clamp(1., 100.);
    let around = o.get(c"around")?;
    let before = o.get(c"before")?;
    let target = or(around, before)?;
    let mut cursor = None;
    for i in 0..len(messages)? {
        let m = at(messages, i)?;
        if m.get(c"id")?.equals(target)? || m.get(c"sourceMessageId")?.equals(target)? {
            cursor = Some(i);
            break;
        }
    }
    if target.truthy()? && cursor.is_none() {
        return fields(
            p,
            &[
                ("messages", array(p)?),
                ("hasMore", flag(p, false)?),
                ("found", flag(p, false)?),
            ],
        );
    }
    let total = len(messages)? as f64;
    let cursor = cursor.map_or(-1., f64::from);
    let end = if around.truthy()? {
        total.min(cursor + (limit / 2.).ceil())
    } else if before.truthy()? {
        cursor
    } else {
        total
    };
    let start = (end - limit).max(0.);
    let out = fields(
        p,
        &[
            (
                "messages",
                parse(stringify(slice(messages, start, Some(end))?)?)?,
            ),
            ("hasMore", flag(p, start > 0.)?),
        ],
    )?;
    if around.truthy()? {
        out.assign(c"found", flag(p, true)?)?;
        out.assign(c"hasNewer", flag(p, end < total)?)?;
    }
    Ok(out)
}
fn hidden<'a>(f: L<'a>, value: L<'a>) -> Result<L<'a>> {
    let count = f.get(c"removedCount")?.number()? + zero(value)?;
    f.set(c"removedCount", num(f, count)?)?;
    clear_next(f)
}
fn clear_next(f: L<'_>) -> Result<L<'_>> {
    let i = f.get(c"index")?.number()? as u32;
    let groups = f.get(c"groups")?;
    if i >= len(groups)? {
        return fields(
            f,
            &[
                ("keep", f.get(c"keep")?),
                ("removedCount", f.get(c"removedCount")?),
                (
                    "retainedCount",
                    num(
                        f,
                        f.get(c"total")?.number()? - f.get(c"removedCount")?.number()?,
                    )?,
                ),
            ],
        );
    }
    let entry = at(groups, i)?;
    f.set(c"index", num(f, (i + 1) as f64)?)?;
    then(
        f.get(c"hide")?
            .call_plain(&[at(entry, 0)?, at(entry, 1)?])?,
        f,
        hidden,
    )
}
fn clear<'a>(p: L<'a>, scope: L<'a>, read: L<'a>, hide: L<'a>, keep: L<'a>) -> Result<L<'a>> {
    let visible = array(p)?;
    project(p, scope, read, null(p)?, undef(p)?)?.for_each(|m| {
        let id = m.get(c"sourceMessageId")?;
        if !m.get(c"_interim")?.truthy()?
            && id.truthy()?
            && !call(string(id)?, c"startsWith", &[text(p, "live-")?])?.truthy()?
        {
            push(visible, m)?;
        }
        Ok(())
    })?;
    let keep = default(keep, num(p, 0.)?)?;
    let math = p.global()?.get(c"Math")?;
    let retained = call(math, c"max", &[num(p, 0.)?, keep])?.number()?;
    let end = call(
        math,
        c"max",
        &[num(p, 0.)?, num(p, len(visible)? as f64 - retained)?],
    )?
    .number()?;
    let groups = map(p)?;
    slice(visible, 0., Some(end))?.for_each(|m| {
        let sid = m.get(c"sourceSessionId")?;
        if !call(groups, c"has", &[sid])?.truthy()? {
            call(groups, c"set", &[sid, array(p)?])?;
        }
        push(call(groups, c"get", &[sid])?, m.get(c"sourceMessageId")?)
    })?;
    clear_next(fields(
        p,
        &[
            ("keep", keep),
            ("hide", hide),
            ("total", num(p, len(visible)? as f64)?),
            ("removedCount", num(p, 0.)?),
            ("index", num(p, 0.)?),
            ("groups", list(groups)?),
        ],
    )?)
}
fn flush(f: L<'_>) -> Result<L<'_>> {
    f.set(c"timer", null(f)?)?;
    let pending = f.get(c"pending")?;
    let deps = f.get(c"deps")?;
    pending.for_each(|sid| {
        let result = (|| {
            let page = page(
                f.get(c"ports")?,
                fields(f, &[("sessionIds", array_of(f, &[sid])?)])?,
                deps.get(c"readMessages")?,
                deps.get(c"getState")?,
                fields(f, &[("limit", num(f, 5.)?)])?,
            )?;
            deps.get(c"emit")?.call_plain(&[fields(
                f,
                &[
                    ("type", text(f, "shell_history_update")?),
                    ("sourceSessionId", sid),
                    ("messages", page.get(c"messages")?),
                ],
            )?])
        })();
        if result.is_err() {
            f.exception_value()?;
        }
        Ok(())
    })?;
    call(pending, c"clear", &[])?;
    undef(f)
}
fn watch<'a>(p: L<'a>, scope: L<'a>, active: L<'a>, deps: L<'a>) -> Result<L<'a>> {
    let deps = fields(
        p,
        &[
            ("subscribe", deps.get(c"subscribe")?),
            ("readMessages", deps.get(c"readMessages")?),
            ("getState", deps.get(c"getState")?),
            ("emit", deps.get(c"emit")?),
        ],
    )?;
    if !deps.get(c"subscribe")?.truthy()? {
        return function(p, "", 0, 0, |p, _| undef(p));
    }
    let f = fields(
        p,
        &[
            ("ports", p),
            ("scope", scope),
            ("active", active),
            ("deps", deps),
            ("pending", set(p)?),
            ("timer", null(p)?),
        ],
    )?;
    let handler = function(f, "", 2, 2, |f, a| {
        if a[0].equals(f.get(c"active")?)?
            || !call(f.get(c"scope")?.get(c"sessionIds")?, c"includes", &[a[0]])?.truthy()?
        {
            return undef(f);
        }
        let kind = a[1].get(c"type")?;
        if ["progress_heartbeat", "typing", "task_state"]
            .iter()
            .any(|k| is(kind, k).unwrap_or(false))
        {
            return undef(f);
        }
        if is(kind, "chat_msg_deleted")? {
            let event = spread(a[1])?;
            event.assign(c"sourceSessionId", a[0])?;
            f.get(c"deps")?.get(c"emit")?.call_plain(&[event])?;
            return undef(f);
        }
        call(f.get(c"pending")?, c"add", &[a[0]])?;
        if f.get(c"timer")?.truthy()? {
            return undef(f);
        }
        let timer = f
            .global()?
            .get(c"setTimeout")?
            .call_plain(&[function(f, "", 0, 0, |f, _| flush(f))?, num(f, 250.)?])?;
        f.set(c"timer", timer)?;
        let unref = timer.get(c"unref")?;
        if !unref.nullish()? {
            unref.call(timer, &[])?;
        }
        undef(f)
    })?;
    f.set(
        c"unsubscribe",
        deps.get(c"subscribe")?.call_plain(&[handler])?,
    )?;
    function(f, "", 0, 0, |f, _| {
        f.get(c"unsubscribe")?.call_plain(&[])?;
        f.global()?
            .get(c"clearTimeout")?
            .call_plain(&[f.get(c"timer")?])?;
        call(f.get(c"pending")?, c"clear", &[])?;
        undef(f)
    })
}
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    fields(
        p,
        &[
            (
                "projectShellMessages",
                function(p, "projectShellMessages", 3, 4, |p, a| {
                    project(p, a[0], a[1], a[2], a[3])
                })?,
            ),
            (
                "shellHistoryPage",
                function(p, "shellHistoryPage", 3, 4, |p, a| {
                    page(p, a[0], a[1], a[2], a[3])
                })?,
            ),
            (
                "clearShellHistory",
                function(p, "clearShellHistory", 3, 4, |p, a| {
                    async_result(p, || clear(p, a[0], a[1], a[2], a[3]))
                })?,
            ),
            (
                "watchShellHistory",
                function(p, "watchShellHistory", 3, 3, |p, a| {
                    watch(p, a[0], a[1], a[2])
                })?,
            ),
        ],
    )
}
