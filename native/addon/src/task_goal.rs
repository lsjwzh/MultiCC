//! Task achievement uses the session-admin writer and preserves synchronous facts/write ports.
use crate::host_api::*;
use napi_derive::napi;

fn fail<'a>(p: L<'a>, status: f64, code: &str, message: &str) -> Result<L<'a>> {
    let e = error_value(p, message)?;
    e.set(c"status", num(p, status)?)?;
    e.set(c"code", text(p, code)?)?;
    Err(e.throw_error())
}
fn resolve<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let d = a[0];
    let records = d.optional(c"records")?;
    if !d.truthy()? || !records.truthy()? || !callable(d.get(c"getTaskState")?)? {
        return null(d);
    }
    let iterable = records.get_key(d.global()?.get(c"Symbol")?.get(c"iterator")?)?;
    if !callable(iterable)? {
        return null(d);
    }
    let mut result = null(d)?;
    let mut legacy = null(d)?;
    records.for_each_while(|entry| {
        let record = entry.element(1)?;
        if !record.truthy()?
            || !record.get(c"kind")?.is_string("chat")?
            || call(p.get(c"EXCLUDED_TYPES")?, c"has", &[record.get(c"type")?])?.truthy()?
        {
            return Ok(true);
        }
        if record.get(c"taskBoundTaskId")?.equals(a[1])? {
            result = fields(d, &[("sessionId", entry.element(0)?), ("record", record)])?;
            return Ok(false);
        }
        if !legacy.truthy()?
            && call(d, c"getTaskState", &[record])?
                .get(c"taskId")?
                .equals(a[1])?
        {
            legacy = fields(d, &[("sessionId", entry.element(0)?), ("record", record)])?;
        }
        Ok(true)
    })?;
    Ok(if result.truthy()? { result } else { legacy })
}
fn id(v: L<'_>) -> Result<L<'_>> {
    if v.kind()? == sys::ValueType::napi_string {
        call(v, c"trim", &[])
    } else {
        text(v, "")
    }
}
fn facts<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let d = a[0];
    let task_id = id(a[1])?;
    if !task_id.truthy()? {
        return fail(p, 400., "task_id_required", "taskId is required");
    }
    if !callable(d.get(c"setTaskState")?)? {
        return fields(p, &[("unavailable", flag(p, true)?)]);
    }
    let found = resolve(p, &mut [d, task_id])?;
    if !found.truthy()? {
        return fields(p, &[("found", flag(p, false)?), ("sessionId", null(p)?)]);
    }
    let sid = found.get(c"sessionId")?;
    let task = call(d, c"getTaskState", &[found.get(c"record")?])?;
    let chats = d.get(c"chatSessions")?;
    let chat = if chats.truthy()? && callable(chats.get(c"get")?)? {
        call(chats, c"get", &[sid])?
    } else {
        null(p)?
    };
    fields(
        p,
        &[
            ("found", flag(p, true)?),
            ("goalState", task.get(c"goalState")?),
            ("classifyState", task.get(c"classifyState")?),
            (
                "streaming",
                flag(p, chat.optional(c"isStreaming")?.truthy()?)?,
            ),
            ("sessionId", sid),
        ],
    )
}
fn write<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let d = a[0];
    if !callable(d.get(c"setTaskState")?)? {
        return fail(
            p,
            501.,
            "task_state_unavailable",
            "task state writes unavailable",
        );
    }
    call(
        d,
        c"setTaskState",
        &[
            a[2],
            fields(
                p,
                &[
                    ("goalState", p.get(c"GOAL_STATES")?.get(c"achieved")?),
                    (
                        "goalStateManualAt",
                        call(p.global()?.get(c"Date")?, c"now", &[])?,
                    ),
                ],
            )?,
        ],
    )?;
    fields(p, &[("ok", flag(p, true)?), ("taskId", a[1])])
}
fn mark<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let f = facts(p, a)?;
    if f.get(c"unavailable")?.truthy()? {
        return fail(
            p,
            501.,
            "task_state_unavailable",
            "task state writes unavailable",
        );
    }
    if !f.get(c"found")?.truthy()? {
        return fail(p, 404., "task_not_found", "任务不存在");
    }
    if !f
        .get(c"goalState")?
        .equals(p.get(c"GOAL_STATES")?.get(c"interact")?)?
        || !call(p, c"isTerminalLetter", &[f.get(c"classifyState")?])?.truthy()?
    {
        return fail(
            p,
            409.,
            "mark_achieved_not_applicable",
            "只有需要交互的任务才能标记达成目标",
        );
    }
    if f.get(c"streaming")?.truthy()? {
        return fail(p, 409., "task_streaming", "任务正在执行，无法标记达成目标");
    }
    let w = write(p, &mut [a[0], id(a[1])?, f.get(c"sessionId")?])?;
    fields(
        p,
        &[
            ("ok", flag(p, true)?),
            ("taskId", w.get(c"taskId")?),
            ("goalState", p.get(c"GOAL_STATES")?.get(c"achieved")?),
        ],
    )
}
#[napi]
pub fn task_goal_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = spread(L::new(&env, ports))?;
    let names = array(p)?;
    call(names, c"push", &[text(p, "aux")?, text(p, "gateway")?])?;
    p.set(
        c"EXCLUDED_TYPES",
        p.global()?.get(c"Set")?.construct(&[names])?,
    )?;
    let out = methods(
        p,
        &[
            ("resolveExecution", 2, resolve),
            ("markTaskAchieved", 2, mark),
            ("markTaskAchievedFacts", 2, facts),
            ("markTaskAchievedWrite", 3, write),
        ],
    )?;
    out.set(c"EXCLUDED_TYPES", p.get(c"EXCLUDED_TYPES")?)?;
    Ok(out.raw())
}
