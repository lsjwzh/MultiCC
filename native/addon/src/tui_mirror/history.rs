use super::*;
fn queued<'a>(p: L<'a>, value: L<'a>, id: L<'a>, state: &str) -> Result<L<'a>> {
    fields(
        p,
        &[
            ("type", text(p, "session_queue")?),
            ("event", text(p, "queued")?),
            ("queued", flag(p, false)?),
            ("message", value),
            ("clientMsgId", id),
            ("items", array(p)?),
            ("state", text(p, state)?),
        ],
    )
}
fn frame<'a>(out: L<'a>, live: bool, v: L<'a>) -> Result<()> {
    if live {
        push(out, fields(out, &[("frame", v)])?)?;
    }
    Ok(())
}
fn status<'a>(out: L<'a>, value: &str) -> Result<()> {
    push(out, fields(out, &[("status", text(out, value)?)])?)
}
fn new_turn(p: L<'_>) -> Result<L<'_>> {
    fields(p, &[("text", text(p, "")?), ("tools", array(p)?)])
}
fn find<'a>(rows: L<'a>, key: &std::ffi::CStr, id: L<'a>) -> Result<Option<u32>> {
    for i in 0..length(rows)? {
        if rows.element(i)?.get(key)?.equals(id)? {
            return Ok(Some(i));
        }
    }
    Ok(None)
}
fn insert_message<'a>(p: L<'a>, id: L<'a>, row: L<'a>) -> Result<()> {
    put(p.get(c"byId")?, id, row)?;
    push(p.get(c"messages")?, row)
}
fn content_frame<'a>(p: L<'a>, kind: &str, block: L<'a>, snapshot: bool) -> Result<L<'a>> {
    let msg = obj(p)?;
    if snapshot {
        msg.set(c"textSnapshot", flag(p, true)?)?;
    }
    msg.set(c"content", array_of(p, &[block])?)?;
    fields(p, &[("type", text(p, kind)?), ("message", msg)])
}
fn consume<'a>(p: L<'a>, raw: L<'a>, out: L<'a>, live: bool) -> Result<()> {
    let e = super::projection::project(p, raw, p.get(c"turnId")?)?;
    if e.nullish()? {
        return Ok(());
    }
    let kind = s(e.get(c"kind")?)?;
    let turn_id = or(e.get(c"turnId")?, p.get(c"turnId")?)?;
    let key = or(turn_id, text(p, "unknown")?)?;
    let id = e.get(c"id")?;
    let value = e.get(c"text")?;
    let turns = p.get(c"turns")?;
    match kind.as_str() {
        "session_meta" => return push(out, fields(p, &[("nativeId", e.get(c"sessionId")?)])?),
        "turn_start" => {
            let turn = or(
                e.get(c"turnId")?,
                cat(p, &[text(p, "turn-")?, e.get(c"at")?])?,
            )?;
            p.set(c"turnId", turn)?;
            p.set(c"running", flag(p, true)?)?;
            put(turns, turn, new_turn(p)?)?;
            status(out, "running")?;
            return frame(
                out,
                live,
                fields(
                    p,
                    &[
                        ("type", text(p, "stream_event")?),
                        (
                            "event",
                            fields(
                                p,
                                &[("type", text(p, "message_start")?), ("message", obj(p)?)],
                            )?,
                        ),
                    ],
                )?,
            );
        }
        "user" => {
            let pending = p.get(c"pending")?;
            let i = find(pending, c"text", value)?.unwrap_or(0);
            let row = call(pending, c"splice", &[num(p, i.into())?, num(p, 1.)?])?.element(0)?;
            let client = or(
                row.optional(c"clientMsgId")?,
                cat(p, &[text(p, "tui-")?, id])?,
            )?;
            let id = cat(p, &[text(p, "tui-user-")?, id])?;
            if !has(p.get(c"byId")?, id)? {
                let ts = call(p.global()?.get(c"Date")?, c"parse", &[e.get(c"at")?])?;
                insert_message(
                    p,
                    id,
                    fields(
                        p,
                        &[
                            ("id", id),
                            ("role", text(p, "user")?),
                            ("content", value),
                            ("clientMsgId", client),
                            ("ts", if ts.truthy()? { ts } else { date_now(p)? }),
                        ],
                    )?,
                )?;
            }
            if live && !row.truthy()? {
                frame(
                    out,
                    true,
                    queued(
                        p,
                        value,
                        client,
                        if p.get(c"running")?.truthy()? {
                            "running"
                        } else {
                            "idle"
                        },
                    )?,
                )?;
            }
            return Ok(());
        }
        _ => {}
    }
    let mut turn = get(turns, key)?;
    if !turn.truthy()? {
        turn = new_turn(p)?;
        put(turns, key, turn)?;
    }
    let tools = turn.get(c"tools")?;
    let wire = match kind.as_str() {
        "assistant" => {
            let old = turn.get(c"text")?;
            if value.truthy()? {
                turn.set(
                    c"text",
                    if old.truthy()? {
                        cat(p, &[old, text(p, "\n\n")?, value])?
                    } else {
                        value
                    },
                )?;
            }
            content_frame(
                p,
                "assistant",
                fields(
                    p,
                    &[("type", text(p, "text")?), ("text", turn.get(c"text")?)],
                )?,
                true,
            )?
        }
        "tool_start" => {
            let raw = e.get(c"input")?;
            let input = if !raw.truthy()? {
                obj(p)?
            } else if object(raw)? {
                raw
            } else {
                match p.catch(|| parse(raw))? {
                    Some(v) => v,
                    None => fields(p, &[("input", string(raw)?)])?,
                }
            };
            let id = or(e.get(c"callId")?, cat(p, &[text(p, "tool-")?, id])?)?;
            let name = or(e.get(c"name")?, text(p, "Tool")?)?;
            let tool = fields(p, &[("id", id), ("name", name), ("input", input)])?;
            if find(tools, c"id", id)?.is_none() {
                push(tools, tool)?;
            }
            let block = fields(p, &[("type", text(p, "tool_use")?)])?;
            block.spread_from(tool)?;
            content_frame(p, "assistant", block, false)?
        }
        "tool_result" => {
            let call_id = e.get(c"callId")?;
            let is_error = flag(p, e.get(c"isError")?.is_true()?)?;
            if let Some(i) = find(tools, c"id", call_id)? {
                let t = tools.element(i)?;
                t.set(c"result", value)?;
                t.set(c"is_error", is_error)?;
            }
            content_frame(
                p,
                "user",
                fields(
                    p,
                    &[
                        ("type", text(p, "tool_result")?),
                        ("tool_use_id", call_id),
                        ("content", value),
                        ("is_error", is_error),
                    ],
                )?,
                false,
            )?
        }
        "turn_complete" => {
            p.set(c"running", flag(p, false)?)?;
            p.set(c"turnId", null(p)?)?;
            status(out, "idle")?;
            fields(
                p,
                &[
                    ("type", text(p, "result")?),
                    ("durationMs", or(e.get(c"durationMs")?, null(p)?)?),
                    ("usage", null(p)?),
                ],
            )?
        }
        _ => {
            p.set(c"running", flag(p, false)?)?;
            status(out, "error")?;
            return frame(
                out,
                live,
                fields(
                    p,
                    &[
                        ("type", text(p, "error")?),
                        ("error", or(value, text(p, "TUI experiment failed")?)?),
                    ],
                )?,
            );
        }
    };
    let id = cat(p, &[text(p, "tui-assistant-")?, key])?;
    let mut row = get(p.get(c"byId")?, id)?;
    if !row.truthy()? {
        row = fields(
            p,
            &[
                ("id", id),
                ("role", text(p, "assistant")?),
                ("content", text(p, "")?),
                ("tools", array(p)?),
                ("ts", date_now(p)?),
            ],
        )?;
        insert_message(p, id, row)?;
    }
    row.set(c"content", turn.get(c"text")?)?;
    let snapshots = array(p)?;
    tools.for_each(|t| push(snapshots, spread(t)?))?;
    row.set(c"tools", snapshots)?;
    row.set(c"streaming", p.get(c"running")?)?;
    frame(out, live, wire)?;
    if kind == "turn_complete" {
        frame(out, live, fields(p, &[("type", text(p, "stream_end")?)])?)?;
        push(out, fields(p, &[("flush", flag(p, true)?)])?)?;
    }
    Ok(())
}
#[napi]
pub fn tui_history_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let ports = L::new(&env, ports);
    let p = fields(
        ports,
        &[
            ("ports", ports),
            ("turns", map(ports)?),
            ("turnId", null(ports)?),
            ("messages", array(ports)?),
            ("byId", map(ports)?),
            ("pending", array(ports)?),
            ("inputs", array(ports)?),
            ("running", flag(ports, false)?),
        ],
    )?;
    Ok(methods(
        p,
        &[
            ("messages", 0, |p, _| parse(stringify(p.get(c"messages")?)?)),
            ("running", 0, |p, _| p.get(c"running")),
            ("injected", 0, |p, _| {
                p.set(c"running", flag(p, true)?)?;
                undef(p)
            }),
            ("nextInput", 0, |p, _| {
                if p.get(c"running")?.truthy()? {
                    null(p)
                } else {
                    call(p.get(c"inputs")?, c"shift", &[])
                }
            }),
            ("consume", 2, |p, a| {
                let lines = call(a[0], c"split", &[text(p, "\n")?])?;
                let out = array(p)?;
                let live = a[1].is_true()?;
                let env = crate::host_methods::env(p);
                for i in 0..length(lines)? {
                    env.run_in_scope(|| {
                        let line = lines.element(i)?;
                        if line.truthy()? {
                            if let Some(raw) = p.catch(|| parse(line))? {
                                consume(p, raw, out, live)?;
                            }
                        }
                        Ok(())
                    })?;
                }
                Ok(out)
            }),
            ("admit", 3, |p, a| {
                let clean = call(string(or(a[0], text(p, "")?)?)?, c"trim", &[])?;
                if !clean.truthy()? {
                    return fields(
                        p,
                        &[(
                            "result",
                            fields(
                                p,
                                &[("ok", flag(p, false)?), ("code", text(p, "empty_message")?)],
                            )?,
                        )],
                    );
                }
                let supplied = a[1];
                let id = if supplied.kind()? == sys::ValueType::napi_string {
                    call(supplied, c"trim", &[])?
                } else {
                    undef(p)?
                };
                let id = if id.truthy()? {
                    id
                } else {
                    cat(p, &[text(p, "tui-")?, uuid(p)?])?
                };
                push(
                    p.get(c"pending")?,
                    fields(p, &[("text", clean), ("clientMsgId", id)])?,
                )?;
                push(p.get(c"inputs")?, clean)?;
                let idle = a[2].truthy()? && !p.get(c"running")?.truthy()?;
                let result = fields(
                    p,
                    &[
                        ("ok", flag(p, true)?),
                        ("experimental", flag(p, true)?),
                        ("mode", text(p, "tui-chat-mirror")?),
                        ("queued", flag(p, !idle)?),
                        ("clientMsgId", id),
                    ],
                )?;
                fields(
                    p,
                    &[
                        ("result", result),
                        (
                            "event",
                            queued(p, clean, id, if idle { "idle" } else { "starting" })?,
                        ),
                    ],
                )
            }),
        ],
    )?
    .raw())
}
