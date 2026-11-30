//! Sequence the admission, execution and close reducers over the same live
//! objects. Per-invocation scopes survive awaits through bound Promise callbacks.
use crate::host_api::*;
use napi_derive::napi;

fn admit<'a>(work: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(work, || {
        let state = call(work, c"start", args)?;
        let blocked = state.get(c"blocked")?;
        if blocked.truthy()? {
            return Ok(blocked);
        }
        let scope = fields(
            work,
            &[
                ("work", work),
                ("state", state),
                ("session", args[0]),
                ("text", args[1]),
                ("options", args[2]),
            ],
        )?;
        let submit = function(scope, "admit", 0, 0, |s, _| {
            async_result(s, || {
                call(
                    s.get(c"work")?,
                    c"admit",
                    &[s.get(c"session")?, s.get(c"text")?, s.get(c"options")?],
                )
            })
        })?;
        let dispatched = async_result(work, || call(work, c"dispatch", &[state, args[0], submit]))?;
        call(
            dispatched,
            c"then",
            &[
                function(scope, "admitted", 1, 1, |s, a| {
                    call(s.get(c"work")?, c"finish", &[s.get(c"session")?, a[0]])
                })?,
                function(scope, "failed", 1, 1, |s, a| {
                    call(
                        s.get(c"work")?,
                        c"failed",
                        &[s.get(c"state")?, s.get(c"session")?, a[0]],
                    )
                })?,
            ],
        )
    })
}
fn settle(s: L<'_>) -> Result<L<'_>> {
    let v = async_result(s, || {
        call(s.get(c"exec")?, c"settle", &[s.get(c"context")?])
    })?;
    recover(v, s, |s, a| {
        call(
            s.get(c"exec")?,
            c"settleFailed",
            &[s.get(c"context")?, a[0]],
        )?;
        undef(s)
    })
}
// Release in the same continuation as the terminal decision. A microtask
// scheduled by the runner may already be probing delivery ownership.
fn release<'a>(s: L<'a>, outcome: Result<L<'a>>) -> Result<L<'a>> {
    let saved = outcome.map_err(|e| crate::event_push_ports::util::caught_value(s, e));
    call(s.get(c"exec")?, c"release", &[s.get(c"context")?])?;
    match saved {
        Ok(value) => Ok(value),
        Err(reason) => Err(reason?.throw_error()),
    }
}
fn failed<'a>(s: L<'a>, e: L<'a>) -> Result<L<'a>> {
    let handled =
        call(s.get(c"exec")?, c"failed", &[s.get(c"context")?, e]).and_then(|v| v.truthy());
    match handled {
        Ok(true) => release(s, flag(s, true)),
        Err(error) => release(s, Err(error)),
        Ok(false) => call(
            settle(s)?,
            c"then",
            &[
                function(s, "settled", 0, 0, |s, _| release(s, flag(s, false)))?,
                function(s, "settleFailed", 1, 1, |s, a| {
                    release(s, Err(a[0].throw_error()))
                })?,
            ],
        ),
    }
}
enum Step<'a> {
    Wait(L<'a>),
    Settle(L<'a>),
    Done(L<'a>),
}
fn next<'a>(s: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    let decide = || {
        let mut input = vec![s.get(c"context")?];
        input.extend_from_slice(args);
        let v = call(s.get(c"exec")?, c"next", &input)?;
        if v.get(c"waiting")?.truthy()? {
            Ok(Step::Wait(v.get(c"pending")?))
        } else if v.get(c"settle")?.truthy()? {
            Ok(Step::Settle(v))
        } else {
            Ok(Step::Done(v.get(c"result")?))
        }
    };
    let step = match decide() {
        Ok(x) => x,
        Err(e) => return failed(s, crate::event_push_ports::util::caught_value(s, e)?),
    };
    match step {
        Step::Done(value) => release(s, Ok(value)),
        Step::Wait(pending) => call(
            resolved(pending)?,
            c"then",
            &[
                function(s, "next", 1, 1, next)?,
                function(s, "failed", 1, 1, |s, a| failed(s, a[0]))?,
            ],
        ),
        Step::Settle(step) => {
            s.set(c"step", step)?;
            call(
                settle(s)?,
                c"then",
                &[
                    function(s, "settled", 0, 0, |s, _| {
                        match s.get(c"step")?.get(c"result") {
                            Ok(result) => release(s, Ok(result)),
                            Err(e) => failed(s, crate::event_push_ports::util::caught_value(s, e)?),
                        }
                    })?,
                    function(s, "failed", 1, 1, |s, a| failed(s, a[0]))?,
                ],
            )
        }
    }
}
fn run<'a>(exec: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(exec, || {
        let s = fields(
            exec,
            &[("exec", exec), ("session", args[0]), ("options", args[2])],
        )?;
        then(call(exec, c"gate", args)?, s, |s, a| {
            let exec = s.get(c"exec")?;
            let begin = call(
                exec,
                c"begin",
                &[s.get(c"session")?, s.get(c"options")?, a[0]],
            )?;
            let context = begin.get(c"context")?;
            if !context.truthy()? {
                return begin.get(c"result");
            }
            s.set(c"context", context)?;
            next(s, &mut [])
        })
    })
}
fn commit<'a>(finish: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(finish, || {
        let context = args[0];
        let s = fields(finish, &[("finish", finish), ("context", context)])?;
        let p = call(finish, c"pendingInputs", &[context.get(c"runner")?])?;
        fn buffered<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
            let v = call(s.get(c"finish")?, c"buffered", &[s.get(c"context")?])?;
            then(v, s, |s, _| {
                let usage = call(s.get(c"finish")?, c"commit", &[s.get(c"context")?])?;
                if usage.truthy()? {
                    then(usage.get(c"pending")?, s, |s, _| undef(s))
                } else {
                    undef(s)
                }
            })
        }
        if p.truthy()? {
            then(p, s, buffered)
        } else {
            buffered(s, &mut [])
        }
    })
}
#[napi]
pub fn chat_turn_driver(
    env: Env,
    work: Unknown<'_>,
    execution: Unknown<'_>,
    services: Unknown<'_>,
    finish: Unknown<'_>,
) -> Result<sys::napi_value> {
    let work = L::new(&env, work);
    let services = L::new(&env, services);
    let out = fields(
        work,
        &[
            ("admit", function(work, "admit", 3, 3, admit)?),
            ("run", function(L::new(&env, execution), "run", 3, 3, run)?),
            (
                "commit",
                function(L::new(&env, finish), "commit", 1, 1, commit)?,
            ),
            (
                "deliver",
                function(services, "deliver", 1, 1, |p, a| {
                    async_result(p, || {
                        let step = call(p, c"delivery", a)?;
                        let pending = step.get(c"pending")?;
                        if step.get(c"turn")?.truthy()? {
                            return Ok(pending);
                        }
                        then(
                            pending,
                            fields(p, &[("service", p), ("step", step)])?,
                            |s, a| {
                                call(
                                    s.get(c"service")?,
                                    c"notifyDelivery",
                                    &[s.get(c"step")?, a[0]],
                                )
                            },
                        )
                    })
                })?,
            ),
            (
                "handoff",
                function(services, "handoff", 4, 4, |p, a| {
                    async_result(p, || {
                        let step = call(p, c"beginHandoff", &a[..3])?;
                        if !step.truthy()? {
                            return null(p);
                        }
                        let s = fields(
                            p,
                            &[
                                ("service", p),
                                ("session", a[0]),
                                ("turn", a[1]),
                                ("prep", a[2]),
                                ("supervised", a[3]),
                            ],
                        )?;
                        then(step.get(c"pending")?, s, |s, a| {
                            call(
                                s.get(c"service")?,
                                c"endHandoff",
                                &[
                                    s.get(c"session")?,
                                    s.get(c"turn")?,
                                    s.get(c"prep")?,
                                    s.get(c"supervised")?,
                                    a[0],
                                ],
                            )
                        })
                    })
                })?,
            ),
        ],
    )?;
    Ok(out.raw())
}
