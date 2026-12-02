//! Router cancellation and cross-machine transport continuations.
use super::*;
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    let input = fields(
        p,
        &[
            ("addon", native(p)?),
            ("audit", binding(p)?.get(c"secretAudit")?),
            ("RouterToolError", errors::class(p, 3)?),
            ("crypto", require(p, "node:crypto")?),
            ("sleep", function(p, "sleep", 4, 4, sleep)?),
            ("connect", function(p, "connect", 1, 1, connect)?),
            ("now", p.global()?.get(c"Date")?.get(c"now")?),
            ("setTimeout", p.global()?.get(c"setTimeout")?),
            ("clearTimeout", p.global()?.get(c"clearTimeout")?),
        ],
    )?;
    factory(p, c"routerToolRuntimeApi", input)
}
fn cancelled(p: L<'_>) -> Result<L<'_>> {
    errors::class(p, 3)?.construct(&[
        text(p, "tool_call_cancelled")?,
        text(p, "tool call was cancelled")?,
        num(p, 499.)?,
    ])
}
fn sleep<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    if a[1].optional(c"aborted")?.truthy()? {
        return call(p.global()?.get(c"Promise")?, c"reject", &[cancelled(p)?]);
    }
    let p = state(
        p,
        &[
            ("ms", a[0]),
            ("signal", a[1]),
            ("setTimer", a[2]),
            ("clearTimer", a[3]),
        ],
    )?;
    promise(p, |p, a| {
        callbacks(p, a)?;
        let abort = function(p, "abort", 0, 0, |p, _| {
            p.get(c"clearTimer")?.call_plain(&[p.get(c"timer")?])?;
            p.get(c"reject")?.call_plain(&[cancelled(p)?])
        })?;
        p.set(c"abort", abort)?;
        let finish = function(p, "finish", 0, 0, |p, _| {
            let signal = p.get(c"signal")?;
            if !signal.nullish()? {
                call(
                    signal,
                    c"removeEventListener",
                    &[text(p, "abort")?, p.get(c"abort")?],
                )?;
            }
            p.get(c"resolve")?.call_plain(&[])
        })?;
        let timer = p.get(c"setTimer")?.call_plain(&[finish, p.get(c"ms")?])?;
        p.set(c"timer", timer)?;
        unref(timer)?;
        let signal = p.get(c"signal")?;
        if !signal.nullish()? {
            call(
                signal,
                c"addEventListener",
                &[
                    text(p, "abort")?,
                    abort,
                    fields(p, &[("once", flag(p, true)?)])?,
                ],
            )?;
        }
        undef(p)
    })
}
fn connect<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    if !a[0].truthy()? {
        return null(p);
    }
    let p = state(p, &[("root", a[0])])?;
    methods(
        p,
        &[
            ("listMachines", 0, |p, _| {
                promise(state(p, &[("root", p.get(c"root")?)])?, |p, a| {
                    callbacks(p, a)?;
                    let job = call(
                        native(p)?,
                        c"machineOperation",
                        &[string(p.get(c"root")?)?, text(p, "list")?, text(p, "{}")?],
                    )?;
                    await_into(p, job, |p, a| complete(p, parse(a[0])?), reject_task)
                })
            }),
            ("requestJson", 4, |p, a| {
                promise(
                    state(
                        p,
                        &[
                            ("root", p.get(c"root")?),
                            ("id", a[0]),
                            ("method", a[1]),
                            ("path", a[2]),
                            ("body", a[3]),
                        ],
                    )?,
                    |p, a| {
                        callbacks(p, a)?;
                        let body = p.get(c"body")?;
                        let job = call(
                            native(p)?,
                            c"crossMachineRequestJson",
                            &[
                                string(p.get(c"root")?)?,
                                p.get(c"id")?,
                                p.get(c"method")?,
                                p.get(c"path")?,
                                if body.nullish()? {
                                    null(p)?
                                } else {
                                    stringify(body)?
                                },
                            ],
                        )?;
                        await_into(p, job, |p, a| complete(p, parse(a[0])?), reject_task)
                    },
                )
            }),
            ("watchStart", 2, |p, a| {
                call(
                    native(p)?,
                    c"crossMachineWatchStart",
                    &[string(p.get(c"root")?)?, a[0], a[1]],
                )
            }),
            ("watchStop", 1, |p, a| {
                call(native(p)?, c"crossMachineWatchStop", &[a[0]])
            }),
        ],
    )
}
