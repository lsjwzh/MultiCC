//! Commander routing admits work before recording its idempotent source message.
use super::*;

fn key(v: L<'_>) -> Result<L<'_>> {
    if v.kind()? != sys::ValueType::napi_string {
        return text(v, "");
    }
    call(
        call(v, c"trim", &[])?,
        c"slice",
        &[num(v, 0.)?, num(v, 128.)?],
    )
}
fn completed<'a>(ctx: L<'a>, deduplicated: L<'a>) -> Result<L<'a>> {
    let input = ctx.get(c"input")?;
    let host = ctx.get(c"host")?;
    broadcast(
        host,
        input.get(c"sessionName")?,
        fields(
            ctx,
            &[
                ("type", text(ctx, "result")?),
                ("commanderRoute", flag(ctx, true)?),
                (
                    "targetSessionId",
                    or(input.get(c"workerSessionId")?, null(ctx)?)?,
                ),
                ("operationId", or(input.get(c"operationId")?, null(ctx)?)?),
            ],
        )?,
    )?;
    fields(
        ctx,
        &[("ok", flag(ctx, true)?), ("deduplicated", deduplicated)],
    )
}
pub(super) fn record<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(s, || {
        let input = default_object(a[0])?;
        let id = input.get(c"sessionName")?;
        let task = input.get(c"taskId")?;
        let state = dep(s, c"getState", &[id])?;
        if state.truthy()? && task.truthy()? {
            state.set(c"_currentTaskId", task)?;
        }
        let k = key(input.get(c"clientMsgId")?)?;
        let duplicate = if k.truthy()? {
            dep(s, c"containsDelivery", &[id, k])?
        } else {
            flag(s, false)?
        };
        let ctx = fields(
            s,
            &[("host", s), ("input", input), ("duplicate", duplicate)],
        )?;
        if duplicate.truthy()? {
            return completed(ctx, duplicate);
        }
        let start = with_default(input.get(c"taskStart")?, flag(s, true)?)?;
        let content = or(input.get(c"text")?, text(s, "")?)?;
        let tt = input.get(c"taskText")?;
        let message = fields(
            s,
            &[
                ("role", text(s, "user")?),
                ("content", string(content)?),
                ("ts", clock(s)?),
                ("clientMsgId", or(k, undef(s)?)?),
                ("taskId", or(task, undef(s)?)?),
                ("taskStart", or(start, undef(s)?)?),
                (
                    "taskSource",
                    or(
                        with_default(input.get(c"taskSource")?, text(s, "commander")?)?,
                        undef(s)?,
                    )?,
                ),
                (
                    "taskText",
                    if start.truthy()? {
                        string(if tt.nullish()? { content } else { tt })?
                    } else {
                        undef(s)?
                    },
                ),
            ],
        )?;
        then(append(s, id, message)?, ctx, |ctx, a| {
            if a[0].truthy()? {
                completed(ctx, ctx.get(c"duplicate")?)
            } else {
                fields(
                    ctx,
                    &[
                        ("ok", flag(ctx, false)?),
                        ("code", text(ctx, "commander_history_not_persisted")?),
                    ],
                )
            }
        })
    })
}
fn handled<'a>(s: L<'a>, routed: L<'a>) -> Result<L<'a>> {
    let v = fields(s, &[("handled", flag(s, true)?)])?;
    v.spread_from(routed)?;
    Ok(v)
}
fn on_route<'a>(ctx: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let routed = a[0];
    let s = ctx.get(c"host")?;
    let id = ctx.get(c"id")?;
    if !routed.get(c"ok")?.truthy()? {
        let why = or(
            routed.get(c"code")?,
            or(routed.get(c"error")?, text(ctx, "dispatch_failed")?)?,
        )?;
        broadcast(
            s,
            id,
            fields(
                s,
                &[
                    ("type", text(s, "error")?),
                    (
                        "error",
                        call(text(s, "Commander 路由失败：")?, c"concat", &[why])?,
                    ),
                ],
            )?,
        )?;
        return handled(s, routed);
    }
    let start = !routed.get(c"taskStart")?.is_false()?;
    let txt = ctx.get(c"message")?.get(c"text")?;
    let input = fields(
        s,
        &[
            ("sessionName", id),
            ("text", txt),
            ("clientMsgId", ctx.get(c"key")?),
            ("taskId", routed.get(c"taskId")?),
            ("taskStart", flag(s, start)?),
            ("taskSource", ctx.get(c"source")?),
            ("taskText", if start { txt } else { undef(s)? }),
            (
                "workerSessionId",
                or(
                    routed.get(c"workerSessionId")?,
                    routed.get(c"targetSessionId")?,
                )?,
            ),
            ("operationId", routed.get(c"operationId")?),
        ],
    )?;
    ctx.set(c"routed", routed)?;
    then(record(s, &mut [input])?, ctx, |ctx, a| {
        let s = ctx.get(c"host")?;
        let r = a[0];
        let out = handled(s, ctx.get(c"routed")?)?;
        if !r.get(c"ok")?.truthy()? {
            broadcast(s,ctx.get(c"id")?,fields(s,&[("type",text(s,"error")?),
                ("error",text(s,"Commander 已完成路由，但源消息未能持久化；使用相同消息重试不会重复执行。")?)])?)?;
            out.spread_from(r)?;
        } else {
            out.set(c"commanderRecorded", flag(s, true)?)?;
        }
        Ok(out)
    })
}
pub(super) fn route<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(s, || {
        let input = a[0];
        if !input
            .get(c"persisted")?
            .optional(c"type")?
            .is_string("commander")?
        {
            return fields(s, &[("handled", flag(s, false)?)]);
        }
        let id = input.get(c"sessionName")?;
        let msg = input.get(c"message")?;
        let mut k = key(msg.get(c"clientMsgId")?)?;
        if !k.truthy()? {
            k = call(
                text(s, "commander-")?,
                c"concat",
                &[dep(s, c"randomUUID", &[])?],
            )?;
        }
        let source = text(
            s,
            if msg.get(c"taskSource")?.is_string("task-board")? {
                "task-board"
            } else {
                "commander"
            },
        )?;
        let board = dep(s, c"getTaskBoard", &[])?;
        let opts = fields(
            s,
            &[
                ("clientMsgId", k),
                ("source", source),
                ("goalNote", msg.get(c"goalNote")?),
            ],
        )?;
        let task = msg.get(c"taskId")?;
        let pending = if task.truthy()? && !msg.get(c"taskStart")?.is_true()? {
            call(
                board,
                c"routeCommanderFollowup",
                &[id, task, msg.get(c"text")?, opts],
            )?
        } else {
            call(
                board,
                c"routeCommanderInput",
                &[id, msg.get(c"text")?, opts],
            )?
        };
        then(
            pending,
            fields(
                s,
                &[
                    ("host", s),
                    ("id", id),
                    ("message", msg),
                    ("key", k),
                    ("source", source),
                ],
            )?,
            on_route,
        )
    })
}
