//! Serial, non-reentrant sweeps shared by the three independent observers.
use super::util::*;
pub(super) fn validate(d: L<'_>, prefix: &str, names: &[&str]) -> Result<()> {
    for name in names {
        if !callable(d.get_key(text(d, name)?)?)? {
            return Err(d.type_error(&format!("[{prefix}] {name} must be a function")));
        }
    }
    Ok(())
}
pub(super) fn base<'a>(p: L<'a>, d: L<'a>, failure: &str) -> Result<L<'a>> {
    fields(
        p,
        &[
            ("ports", root(p)?),
            ("deps", d),
            (
                "now",
                callable_default(d.get(c"now")?, p.global()?.get(c"Date")?.get(c"now")?)?,
            ),
            (
                "logger",
                or(d.get(c"logger")?, p.global()?.get(c"console")?)?,
            ),
            ("suspects", map(p)?),
            ("sweeping", flag(p, false)?),
            ("failure", text(p, failure)?),
        ],
    )
}
pub(super) fn limit<'a>(d: L<'a>, key: &std::ffi::CStr, floor: f64, default: f64) -> Result<L<'a>> {
    js_max(
        d,
        num(d, floor)?,
        or(num(d, d.get(key)?.number()?)?, num(d, default)?)?,
    )
}
pub(super) fn clear_suspect<'a>(p: L<'a>, id: L<'a>) -> Result<()> {
    delete(p.get(c"suspects")?, id)?;
    Ok(())
}
pub(super) fn row<'a>(p: L<'a>, action: &str, reason: L<'a>) -> Result<L<'a>> {
    fields(
        p,
        &[
            ("sessionId", p.get(c"id")?),
            ("action", text(p, action)?),
            ("reason", reason),
        ],
    )
}
pub(super) fn outcome<'a>(p: L<'a>, action: &str, reason: &str) -> Result<L<'a>> {
    row(p, action, text(p, reason)?)
}
pub(super) fn cleared<'a>(p: L<'a>, action: &str, reason: &str) -> Result<L<'a>> {
    clear_suspect(p, p.get(c"id")?)?;
    outcome(p, action, reason)
}
pub(super) fn warn<'a>(p: L<'a>, event: &str, details: L<'a>) -> Result<()> {
    optional_call(p.get(c"logger")?, c"warn", &[text(p, event)?, details])?;
    Ok(())
}
pub(super) fn error_detail<'a>(p: L<'a>, e: L<'a>) -> Result<L<'a>> {
    fields(
        p,
        &[
            ("sessionId", p.get(c"id")?),
            ("error", or(e.optional(c"message")?, string(e)?)?),
        ],
    )
}
pub(super) fn result_code(r: L<'_>) -> Result<L<'_>> {
    or(
        r.optional(c"code")?,
        text(
            r,
            if r.optional(c"ok")?.truthy()? {
                "ok"
            } else {
                "unknown"
            },
        )?,
    )
}
pub(super) fn exported(p: L<'_>, inspect: Action, clear: bool) -> Result<L<'_>> {
    let inspect_fn = function(p, "inspect", 3, 3, inspect)?;
    p.set(c"inspect", inspect_fn)?;
    p.set(c"clearFiltered", flag(p, clear)?)?;
    let out = methods(p, &[("sweep", 0, sweep)])?;
    out.set(c"inspect", inspect_fn)?;
    if clear {
        out.set(
            c"clearSuspect",
            function(p, "clearSuspect", 1, 1, |p, a| {
                clear_suspect(p, a[0])?;
                undef(p)
            })?,
        )?;
    }
    Ok(out)
}
pub(super) fn frame<'a>(p: L<'a>, a: &[L<'a>]) -> Result<L<'a>> {
    copy(p, &[("id", a[0]), ("record", a[1]), ("at", a[2])])
}
fn sweep<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(p, || {
        if p.get(c"sweeping")?.truthy()? {
            return fields(
                p,
                &[
                    ("ok", flag(p, false)?),
                    ("code", text(p, "sweep_in_progress")?),
                    ("results", array(p)?),
                ],
            );
        }
        p.set(c"sweeping", flag(p, true)?)?;
        let at = now(p)?;
        let work = async_result(p, || {
            let records = call(p.get(c"deps")?, c"listRecords", &[])?;
            let iterator = records
                .get_key(p.global()?.get(c"Symbol")?.get(c"iterator")?)?
                .call(records, &[])?;
            next(
                fields(
                    p,
                    &[
                        ("owner", p),
                        ("iterator", iterator),
                        ("at", at),
                        ("results", array(p)?),
                    ],
                )?,
                &mut [],
            )
        })?;
        finally(work, p, |p, _| {
            p.set(c"sweeping", flag(p, false)?)?;
            undef(p)
        })
    })
}
fn next<'a>(state: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let p = state.get(c"owner")?;
    loop {
        let item = call(state.get(c"iterator")?, c"next", &[])?;
        if item.get(c"done")?.truthy()? {
            return fields(
                p,
                &[("ok", flag(p, true)?), ("results", state.get(c"results")?)],
            );
        }
        let pair = list(item.get(c"value")?)?;
        let id = pair.element(0)?;
        let r = pair.element(1)?;
        if !r.truthy()?
            || !eq(r.get(c"kind")?, "chat")?
            || eq(r.get(c"type")?, "aux")?
            || eq(r.get(c"type")?, "gateway")?
        {
            if p.get(c"clearFiltered")?.truthy()? {
                clear_suspect(p, id)?;
            }
            continue;
        }
        let frame = copy(state, &[("id", id)])?;
        let work = async_result(p, || {
            p.get(c"inspect")?.call_plain(&[id, r, state.get(c"at")?])
        })?;
        let work = call(
            work,
            c"then",
            &[
                function(frame, "", 1, 1, |p, a| {
                    push(p.get(c"results")?, a[0])?;
                    undef(p)
                })?,
                function(frame, "", 1, 1, |p, a| {
                    let owner = p.get(c"owner")?;
                    optional_call(
                        owner.get(c"logger")?,
                        c"warn",
                        &[owner.get(c"failure")?, error_detail(p, a[0])?],
                    )?;
                    push(
                        p.get(c"results")?,
                        outcome(p, "error", "inspection_failed")?,
                    )?;
                    undef(p)
                })?,
            ],
        )?;
        return then(work, state, next);
    }
}
