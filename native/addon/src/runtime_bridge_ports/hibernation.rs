//! Isolate-local FIFO leases and startup traversal; all continuations retain
//! live Maps and Promises through their V8 owner, never raw cross-turn handles.
use super::*;
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    let fs = require(p, "node:fs")?;
    let os = require(p, "node:os")?;
    let input = fields(
        p,
        &[
            ("native", native(p)?),
            (
                "coordination",
                function(p, "coordination", 0, 0, coordination)?,
            ),
            ("visitRecords", function(p, "visitRecords", 4, 4, visit)?),
            ("existsSync", fs.get(c"existsSync")?),
            ("homeDir", os.get(c"homedir")?),
            ("path", require(p, "node:path")?),
            (
                "moduleDir",
                join_path(
                    p,
                    &[
                        ports(p)?.get(c"moduleDir")?,
                        text(p, "..")?,
                        text(p, "session")?,
                    ],
                )?,
            ),
            ("noop", function(p, "noop", 0, 0, no_op)?),
            ("empty", function(p, "empty", 0, 0, |p, _| array(p))?),
            (
                "close",
                function(p, "close", 0, 0, |p, _| {
                    async_result(p, || fields(p, &[("closed", flag(p, true)?)]))
                })?,
            ),
            (
                "pathExists",
                function(p, "pathExists", 1, 1, |p, a| {
                    let path = a[0].optional(c"worktreePath")?;
                    if !path.truthy()? {
                        flag(p, false)
                    } else {
                        call(
                            require(p, "node:fs")?,
                            c"existsSync",
                            &[a[0].get(c"worktreePath")?],
                        )
                    }
                })?,
            ),
        ],
    )?;
    factory(p, c"sessionHibernationApi", input)
}
fn coordination<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let p = state(p, &[("tails", map(p)?), ("operations", set(p)?)])?;
    methods(
        p,
        &[
            ("acquire", 1, acquire),
            ("isLocked", 1, |p, a| {
                call(p.get(c"tails")?, c"has", &[a[0]])
            }),
            ("serialized", 2, serialized),
            ("once", 1, once),
            ("sweeping", 0, |p, _| flag(p, p.get(c"sweep")?.truthy()?)),
            ("active", 0, |p, _| p.get(c"operations")?.get(c"size")),
            ("join", 1, join),
        ],
    )
}
fn acquire<'a>(owner: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let p = state(owner, &[("owner", owner), ("id", a[0])])?;
    promise(p, |p, a| {
        callbacks(p, a)?;
        let owner = p.get(c"owner")?;
        let id = p.get(c"id")?;
        let previous = get(owner.get(c"tails")?, id)?;
        let previous = if previous.truthy()? {
            previous
        } else {
            call(p.global()?.get(c"Promise")?, c"resolve", &[])?
        };
        let gate = promise(p, |p, a| {
            p.set(c"releaseGate", a[0])?;
            undef(p)
        })?;
        p.set(c"gate", gate)?;
        let swallow = function(p, "", 0, 0, no_op)?;
        let tail = call(
            call(previous, c"catch", &[swallow])?,
            c"then",
            &[function(p, "", 0, 0, |p, _| p.get(c"gate"))?],
        )?;
        p.set(c"tail", tail)?;
        put(owner.get(c"tails")?, id, tail)?;
        await_into(
            p,
            call(previous, c"catch", &[swallow])?,
            |p, _| complete(p, function(p, "", 0, 0, release)?),
            reject_task,
        )
    })
}
fn release<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    if p.get(c"released")?.truthy()? {
        return undef(p);
    }
    p.set(c"released", flag(p, true)?)?;
    p.get(c"releaseGate")?.call_plain(&[])?;
    finally(p.get(c"tail")?, p, |p, _| {
        let tails = p.get(c"owner")?.get(c"tails")?;
        if get(tails, p.get(c"id")?)?.equals(p.get(c"tail")?)? {
            delete(tails, p.get(c"id")?)?;
        }
        undef(p)
    })?;
    undef(p)
}
fn serialized<'a>(owner: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let p = state(owner, &[("owner", owner), ("id", a[0]), ("run", a[1])])?;
    promise(p, |p, a| {
        callbacks(p, a)?;
        await_into(
            p,
            acquire(p.get(c"owner")?, &mut [p.get(c"id")?])?,
            |p, a| {
                p.set(c"release", a[0])?;
                let operation = call(
                    call(p.global()?.get(c"Promise")?, c"resolve", &[])?,
                    c"then",
                    &[p.get(c"run")?],
                )?;
                p.set(c"operation", operation)?;
                call(p.get(c"owner")?.get(c"operations")?, c"add", &[operation])?;
                await_into(
                    p,
                    operation,
                    |p, a| {
                        serialized_clean(p)?;
                        complete(p, a[0])
                    },
                    |p, a| {
                        serialized_clean(p)?;
                        reject_task(p, a)
                    },
                )
            },
            reject_task,
        )
    })
}
fn serialized_clean(p: L<'_>) -> Result<()> {
    delete(p.get(c"owner")?.get(c"operations")?, p.get(c"operation")?)?;
    p.get(c"release")?.call_plain(&[])?;
    Ok(())
}
fn once<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    if !p.get(c"sweep")?.truthy()? {
        let sweep = finally(a[0].call_plain(&[])?, p, |p, _| {
            p.set(c"sweep", null(p)?)?;
            undef(p)
        })?;
        p.set(c"sweep", sweep)?;
    }
    p.get(c"sweep")
}
fn join<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let items = array(p)?;
    let sweep = p.get(c"sweep")?;
    if sweep.truthy()? {
        push(items, sweep)?;
    }
    push(items, a[0])?;
    for values in [
        list(p.get(c"operations")?)?,
        list(call(p.get(c"tails")?, c"values", &[])?)?,
    ] {
        for index in 0..length(values)? {
            push(items, values.element(index)?)?;
        }
    }
    call(p.global()?.get(c"Promise")?, c"allSettled", &[items])
}
fn visit<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let p = state(
        p,
        &[
            ("records", a[0]),
            ("phase", a[1]),
            ("onProgress", a[2]),
            ("visit", a[3]),
        ],
    )?;
    promise(p, |p, a| {
        callbacks(p, a)?;
        let ids = list(call(p.get(c"records")?, c"keys", &[])?)?;
        p.set(c"ids", ids)?;
        p.set(c"total", ids.get(c"length")?)?;
        p.set(c"index", num(p, 0.)?)?;
        if !p.get(c"onProgress")?.nullish()? {
            progress(p, 0.)?;
        }
        p.set(c"next", add_number(date_now(p)?, 2000.)?)?;
        step(p)
    })
}
fn progress(p: L<'_>, completed: f64) -> Result<()> {
    p.get(c"onProgress")?.call_plain(&[fields(
        p,
        &[
            ("phase", p.get(c"phase")?),
            ("completed", num(p, completed)?),
            ("total", p.get(c"total")?),
        ],
    )?])?;
    Ok(())
}
fn advance(p: L<'_>) -> Result<()> {
    let index = p.get(c"index")?.number()?;
    let total = p.get(c"total")?.number()?;
    if p.get(c"onProgress")?.truthy()?
        && (index + 1. == total || date_now(p)?.number()? >= p.get(c"next")?.number()?)
    {
        progress(p, index + 1.)?;
        p.set(c"next", add_number(date_now(p)?, 2000.)?)?;
    }
    p.set(c"index", num(p, index + 1.)?)?;
    Ok(())
}
fn step(p: L<'_>) -> Result<L<'_>> {
    while p.get(c"index")?.number()? < p.get(c"total")?.number()? {
        let id = p.get(c"ids")?.element(p.get(c"index")?.number()? as u32)?;
        let records = p.get(c"records")?;
        if has(records, id)? {
            let pending = p.get(c"visit")?.call_plain(&[get(records, id)?])?;
            if !pending.nullish()? {
                return await_into(
                    p,
                    pending,
                    |p, _| {
                        advance(p)?;
                        step(p)
                    },
                    reject_task,
                );
            }
        }
        advance(p)?;
    }
    complete(p, undef(p)?)
}
