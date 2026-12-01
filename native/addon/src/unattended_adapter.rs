//! Supervisor construction and ordered fact sampling. Node only supplies timer
//! handles; the original live callbacks and their exception identities are kept.
use crate::host_api::*;
use napi_derive::napi;

fn callback<'a>(p: L<'a>, key: &std::ffi::CStr, args: &[L<'a>]) -> Result<L<'a>> {
    p.get(key)?.call_plain(args)
}
fn kernel(p: L<'_>) -> Result<L<'_>> {
    let held = p.get(c"kernel")?;
    if held.truthy()? {
        return Ok(held);
    }
    let value = call(p.get(c"addon")?, c"unattendedKernelApi", &[])?;
    p.set(c"kernel", value)?;
    Ok(value)
}
fn busy<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let value = p
        .catch(|| callback(p, c"isRunActive", &[id]).and_then(|v| v.is_true()))?
        .unwrap_or(false);
    flag(p, value)
}
fn backlog<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    async_result(p, || {
        if !callable(p.get(c"hasQueuedDeliveries")?)? {
            return flag(p, false);
        }
        let pending = async_result(p, || callback(p, c"hasQueuedDeliveries", &[id]))?;
        recover(
            then(pending, p, |p, a| flag(p, a[0].is_true()?))?,
            p,
            |p, _| flag(p, false),
        )
    })
}
fn retry_done<'a>(f: L<'a>, value: L<'a>) -> Result<L<'a>> {
    let out = fields(
        f,
        &[
            ("backlogPending", f.get(c"backlogPending")?),
            ("retryNotBefore", value),
        ],
    )?;
    Ok(out)
}
fn turn_retry<'a>(f: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    f.set(c"backlogPending", a[0])?;
    let p = f.get(c"ports")?;
    if !callable(p.get(c"getRetryNotBefore")?)? {
        return retry_done(f, undef(f)?);
    }
    let promise = async_result(p, || callback(p, c"getRetryNotBefore", &[f.get(c"id")?]))?;
    let checked = then(promise, f, |f, a| {
        let n = a[0].explicit_number()?;
        retry_done(
            f,
            if n.is_finite() && n > 0. {
                num(f, n)?
            } else {
                undef(f)?
            },
        )
    })?;
    recover(checked, f, |f, a| {
        let e = a[0];
        let message = e.optional(c"message")?;
        let message = if message.truthy()? { message } else { e };
        callback(
            f.get(c"ports")?,
            c"log",
            &[text(
                f,
                &format!(
                    "[unattended] retryNotBefore read failed for {}: {}",
                    fold_string(f.get(c"id")?)?,
                    fold_string(message)?
                ),
            )?],
        )?;
        retry_done(f, undef(f)?)
    })
}
fn create<'a>(p: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let out = fields(p, &[])?;
    for name in [
        "getRecord",
        "persistState",
        "getHistory",
        "setTaskState",
        "getPendingQuestion",
        "getAuxQueue",
        "deliver",
        "inject",
        "withdrawQueued",
        "notify",
        "broadcast",
        "appendMessage",
        "hasQueuedDeliveries",
        "isRunActive",
        "getRetryNotBefore",
        "getTaskState",
        "getSchedulerStatus",
        "listSessionIds",
        "now",
        "setTimeout",
        "clearTimeout",
        "log",
    ] {
        let key = text(p, name)?;
        let raw = options.get_key(key)?;
        let value = if !raw.undefined()? {
            raw
        } else {
            match name {
                "now" => p.global()?.get(c"Date")?.get(c"now")?,
                "setTimeout" => p.get(c"setTimeout")?,
                "clearTimeout" => p.get(c"clearTimeout")?,
                "withdrawQueued" | "appendMessage" => null(p)?,
                "getHistory" | "listSessionIds" => function(p, "", 0, 0, |p, _| array(p))?,
                "getTaskState" => function(p, "", 0, 0, |p, _| fields(p, &[]))?,
                "isRunActive" => function(p, "", 0, 0, |p, _| flag(p, false))?,
                "getPendingQuestion" | "getAuxQueue" | "getRetryNotBefore"
                | "getSchedulerStatus" => function(p, "", 0, 0, |p, _| null(p))?,
                "notify" | "broadcast" | "log" => function(p, "", 0, 0, |p, _| undef(p))?,
                _ => raw,
            }
        };
        out.set_key(key, value)?;
    }
    let k = options.get(c"kernel")?;
    out.set(c"kernel", if k.truthy()? { k } else { kernel(p)? })?;
    out.set(c"immediate", p.get(c"setImmediate")?)?;
    let callbacks: &[(&'static str, usize, Action)] = &[
        ("busy", 1, |p, a| busy(p, a[0])),
        ("backlog", 1, |p, a| backlog(p, a[0])),
        ("safeSchedulerStatus", 1, |p, a| {
            recover(
                async_result(p, || callback(p, c"getSchedulerStatus", &[a[0]]))?,
                p,
                |p, _| null(p),
            )
        }),
        ("readEvaluationFacts", 1, |p, a| {
            async_result(p, || {
                let f = fields(p, &[("ports", p), ("id", a[0]), ("busy", busy(p, a[0])?)])?;
                then(backlog(p, a[0])?, f, |f, a| {
                    let p = f.get(c"ports")?;
                    f.set(c"backlogPending", a[0])?;
                    f.set(
                        c"classifyState",
                        callback(p, c"getTaskState", &[f.get(c"id")?])?
                            .optional(c"classifyState")?,
                    )?;
                    then(
                        callback(p, c"getPendingQuestion", &[f.get(c"id")?])?,
                        f,
                        |f, a| {
                            fields(
                                f,
                                &[
                                    ("busy", f.get(c"busy")?),
                                    ("backlogPending", f.get(c"backlogPending")?),
                                    ("classifyState", f.get(c"classifyState")?),
                                    ("pendingQuestion", a[0]),
                                ],
                            )
                        },
                    )
                })
            })
        }),
        ("readTurnFacts", 2, |p, a| {
            async_result(p, || {
                let f = fields(p, &[("ports", p), ("id", a[0])])?;
                if a[1].is_string("settle")? {
                    then(backlog(p, a[0])?, f, turn_retry)
                } else {
                    turn_retry(f, &mut [flag(p, false)?])
                }
            })
        }),
        ("formatClock", 1, |p, a| {
            let date = p
                .global()?
                .get(c"Date")?
                .construct(&[num(p, a[0].explicit_number()?)?])?;
            if !call(date, c"getTime", &[])?.number()?.is_finite() {
                return text(p, "");
            }
            text(
                p,
                &format!(
                    "{:02}:{:02}",
                    call(date, c"getHours", &[])?.number()? as u32,
                    call(date, c"getMinutes", &[])?.number()? as u32
                ),
            )
        }),
    ];
    for &(name, n, action) in callbacks {
        out.set_key(text(p, name)?, function(out, name, n, n, action)?)?;
    }
    call(p.get(c"addon")?, c"unattendedHostApi", &[out])
}
#[napi]
pub fn unattended_adapter_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let status = fields(p, &[])?;
    for (key, value) in [
        ("ACTIVE", "active"),
        ("ACHIEVED", "achieved"),
        ("NEEDS_HUMAN", "needs_human"),
        ("EXHAUSTED", "exhausted"),
        ("STOPPED", "stopped"),
        ("ERROR", "error"),
    ] {
        status.set_key(text(p, key)?, text(p, value)?)?;
    }
    let out = fields(
        p,
        &[
            (
                "createUnattendedHost",
                function(p, "createUnattendedHost", 0, 1, |p, a| {
                    create(p, default_object(a[0])?)
                })?,
            ),
            ("STATUS", status.freeze()?),
        ],
    )?;
    call(
        p.global()?.get(c"Object")?,
        c"defineProperty",
        &[
            out,
            text(p, "kernel")?,
            fields(
                p,
                &[
                    ("enumerable", flag(p, true)?),
                    ("configurable", flag(p, true)?),
                    ("get", function(p, "get kernel", 0, 0, |p, _| kernel(p))?),
                ],
            )?,
        ],
    )?;
    Ok(out.raw())
}
