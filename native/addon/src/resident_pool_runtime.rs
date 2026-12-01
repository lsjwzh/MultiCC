//! Capacity policy and sweep lifecycle. Live stream/process callbacks stay on
//! their host owners until those owners migrate; no child is killed here.
use crate::event_push_ports::util::*;
use napi_derive::napi;

fn freeze(v: L<'_>) -> Result<L<'_>> {
    call(v.global()?.get(c"Object")?, c"freeze", &[v])
}
fn noop<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    undef(p)
}
fn option(v: L<'_>, fallback: f64) -> Result<L<'_>> {
    let n = if v.nullish()? || eq(v, "")? {
        fallback
    } else {
        let n = v.global()?.get(c"Number")?.call_plain(&[v])?.number()?;
        if n.is_finite() {
            n
        } else {
            fallback
        }
    };
    num(v, n.trunc().max(0.0))
}
fn select(o: L<'_>) -> Result<L<'_>> {
    let residents = o.get(c"residents")?;
    let warm = if call(o.global()?.get(c"Array")?, c"isArray", &[residents])?.truthy()? {
        call(residents, c"filter", &[o.global()?.get(c"Boolean")?])?
    } else {
        array(o)?
    };
    let limit = o.get(c"limit")?.number()?;
    let excess = length(warm)? as f64 - limit;
    if limit <= 0.0 || excess <= 0.0 {
        return array(o);
    }
    let blocked = with_default(o.get(c"blocked")?, function(o, "blocked", 0, 0, noop)?)?;
    let candidates = array(o)?;
    for i in 0..length(warm)? {
        let r = warm.get_key(num(o, i as f64)?)?;
        let name = r.get(c"name")?;
        if name.truthy()?
            && !r.get(c"busy")?.truthy()?
            && !r.get(c"queued")?.truthy()?
            && !blocked.call_plain(&[name])?.truthy()?
        {
            push(candidates, r)?;
        }
    }
    let compare = function(o, "compare", 2, 2, |p, a| {
        let delta = or(a[0].get(c"lastUsedAt")?, num(p, 0.0)?)?.number()?
            - or(a[1].get(c"lastUsedAt")?, num(p, 0.0)?)?.number()?;
        if delta != 0.0 && !delta.is_nan() {
            num(p, delta)
        } else {
            let string = p.global()?.get(c"String")?;
            call(
                string.call_plain(&[a[0].get(c"name")?])?,
                c"localeCompare",
                &[string.call_plain(&[a[1].get(c"name")?])?],
            )
        }
    })?;
    call(candidates, c"sort", &[compare])?;
    let selected = slice(candidates, 0.0, Some(excess))?;
    let out = array(o)?;
    for i in 0..length(selected)? {
        push(
            out,
            fields(
                o,
                &[
                    ("name", selected.get_key(num(o, i as f64)?)?.get(c"name")?),
                    ("reason", text(o, "resident_pool_evict")?),
                ],
            )?,
        )?;
    }
    Ok(out)
}
fn result<'a>(p: L<'a>, ok: bool, warm: L<'a>, reclaimed: L<'a>) -> Result<L<'a>> {
    fields(
        p,
        &[
            ("ok", flag(p, ok)?),
            ("warm", warm),
            ("reclaimed", reclaimed),
        ],
    )
}
fn warn<'a>(p: L<'a>, key: &str, details: L<'a>) -> Result<()> {
    let logger = p.get(c"logger")?;
    let f = logger.get(c"warn")?;
    if !f.nullish()? {
        f.call(logger, &[text(p, key)?, details])?;
    }
    Ok(())
}
fn failure<'a>(p: L<'a>, key: &str, e: napi::Error, warm: Option<L<'a>>) -> Result<L<'a>> {
    let e = caught_value(p, e)?;
    warn(
        p,
        key,
        fields(
            p,
            &[("error", if e.truthy()? { e.get(c"message")? } else { e })],
        )?,
    )?;
    result(
        p,
        false,
        match warm {
            Some(v) => v.get(c"length")?,
            None => num(p, 0.0)?,
        },
        array(p)?,
    )
}
fn run(p: L<'_>) -> Result<L<'_>> {
    let warm = match p.get(c"residents")?.call_plain(&[]) {
        Ok(v) => or(v, array(p)?)?,
        Err(e) => return failure(p, "resident_pool_list_failed", e, None),
    };
    let chosen = match select(fields(
        p,
        &[
            ("residents", warm),
            ("limit", p.get(c"limit")?),
            ("blocked", p.get(c"blocked")?),
        ],
    )?) {
        Ok(v) => v,
        Err(e) => return failure(p, "resident_pool_select_failed", e, Some(warm)),
    };
    let reclaimed = array(p)?;
    for i in 0..length(chosen)? {
        let item = chosen.get_key(num(p, i as f64)?)?;
        let name = item.get(c"name")?;
        let reason = item.get(c"reason")?;
        let landed = match p.get(c"reclaim")?.call_plain(&[name, reason]) {
            Ok(v) => v,
            Err(e) => {
                let e = caught_value(p, e)?;
                warn(
                    p,
                    "resident_pool_reclaim_failed",
                    fields(
                        p,
                        &[
                            ("sessionId", name),
                            ("error", if e.truthy()? { e.get(c"message")? } else { e }),
                        ],
                    )?,
                )?;
                continue;
            }
        };
        let applied = if landed.truthy()? && object(landed)? {
            landed.get(c"applied")?
        } else {
            null(p)?
        };
        if eq(applied, "kill-failed")? || eq(applied, "unknown-session")? {
            warn(
                p,
                "resident_pool_reclaim_failed",
                fields(p, &[("sessionId", name), ("applied", applied)])?,
            )?;
            continue;
        }
        push(
            reclaimed,
            fields(
                p,
                &[
                    ("name", name),
                    ("applied", or(applied, text(p, "unknown")?)?),
                ],
            )?,
        )?;
        let event = freeze(fields(
            p,
            &[
                ("type", text(p, "resident_pool")?),
                ("action", text(p, "reclaim")?),
                ("reason", reason),
                ("sessionId", or(name, null(p)?)?),
                ("warm", warm.get(c"length")?),
            ],
        )?)?;
        p.catch(|| p.get(c"onEvent")?.call_plain(&[event]))?;
    }
    result(p, true, warm.get(c"length")?, reclaimed)
}
fn create(o: L<'_>) -> Result<L<'_>> {
    let p = obj(o)?;
    for k in [c"residents", c"reclaim"] {
        let v = o.get(k)?;
        if !callable(v)? {
            return Err(o.type_error(&format!(
                "[resident-pool] {} port is required",
                k.to_string_lossy()
            )));
        }
        p.set(k, v)?;
    }
    for k in [c"blocked", c"onEvent"] {
        p.set(k, with_default(o.get(k)?, function(o, "", 0, 0, noop)?)?)?;
    }
    p.set(
        c"logger",
        with_default(o.get(c"logger")?, o.global()?.get(c"console")?)?,
    )?;
    p.set(c"limit", option(o.get(c"limit")?, 8.0)?)?;
    p.set(c"sweepMs", option(o.get(c"sweepMs")?, 300000.0)?)?;
    p.set(c"sweeping", null(p)?)?;
    freeze(methods(
        p,
        &[
            ("sweep", 0, |p, _| {
                let running = p.get(c"sweeping")?;
                if running.truthy()? {
                    return Ok(running);
                }
                let promise = then(resolved(undef(p)?)?, p, |p, _| run(p))?;
                let promise = recover(promise, p, |p, a| {
                    let e = a[0];
                    warn(
                        p,
                        "resident_pool_sweep_failed",
                        fields(
                            p,
                            &[("error", if e.truthy()? { e.get(c"message")? } else { e })],
                        )?,
                    )?;
                    result(p, false, num(p, 0.0)?, array(p)?)
                })?;
                let promise = call(
                    promise,
                    c"finally",
                    &[function(p, "", 0, 0, |p, _| {
                        p.set(c"sweeping", null(p)?)?;
                        undef(p)
                    })?],
                )?;
                p.set(c"sweeping", promise)?;
                Ok(promise)
            }),
            ("policy", 0, |p, _| {
                freeze(fields(
                    p,
                    &[
                        ("limit", p.get(c"limit")?),
                        ("sweepMs", p.get(c"sweepMs")?),
                        ("enabled", flag(p, p.get(c"limit")?.number()? > 0.0)?),
                    ],
                )?)
            }),
            ("status", 0, |p, _| {
                let mut warm = null(p)?;
                let mut idle = null(p)?;
                let sample = (|| -> Result<()> {
                    let list = or(p.get(c"residents")?.call_plain(&[])?, array(p)?)?;
                    warm = list.get(c"length")?;
                    if warm.truthy()? {
                        let times = call(
                            list,
                            c"map",
                            &[function(p, "", 1, 1, |p, a| {
                                or(a[0].get(c"lastUsedAt")?, num(p, 0.0)?)
                            })?],
                        )?;
                        let math = p.global()?.get(c"Math")?;
                        let oldest = call(math.get(c"min")?, c"apply", &[undef(p)?, times])?;
                        if oldest.truthy()? {
                            idle = call(
                                math,
                                c"max",
                                &[
                                    num(p, 0.0)?,
                                    num(p, date_now(p)?.number()? - oldest.number()?)?,
                                ],
                            )?;
                        }
                    }
                    Ok(())
                })();
                if let Err(e) = sample {
                    caught_value(p, e)?;
                    warm = null(p)?;
                }
                freeze(fields(
                    p,
                    &[
                        ("limit", p.get(c"limit")?),
                        ("warm", warm),
                        ("oldestIdleMs", idle),
                    ],
                )?)
            }),
        ],
    )?)
}
#[napi]
pub fn resident_pool_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let api = defaulted_methods(
        p,
        &[
            ("selectEvictions", 1, 1, |_, a| select(a[0])),
            ("createResidentPool", 0, 1, |p, a| {
                create(with_default(a[0], obj(p)?)?)
            }),
            ("createResidentPoolComposition", 1, 1, |p, a| {
                let d = pick(
                    a[0],
                    &[
                        c"chatStream",
                        c"backgroundTaskRuntime",
                        c"getWorkspaceAdmission",
                        c"sessionWorkHost",
                        c"logger",
                    ],
                )?;
                d.set(c"ports", p)?;
                let o = fields(
                    p,
                    &[
                        (
                            "residents",
                            function(d, "residents", 0, 0, |d, _| {
                                call(d.get(c"chatStream")?, c"residents", &[])
                            })?,
                        ),
                        (
                            "reclaim",
                            function(d, "reclaim", 2, 2, |d, a| {
                                call(d.get(c"chatStream")?, c"recycle", a)
                            })?,
                        ),
                        (
                            "blocked",
                            function(d, "blocked", 1, 1, |d, a| {
                                call(
                                    d.get(c"ports")?.get(c"addon")?,
                                    c"residentPoolBlocker",
                                    &[
                                        d.get(c"backgroundTaskRuntime")?,
                                        d.get(c"getWorkspaceAdmission")?,
                                        d.get(c"sessionWorkHost")?,
                                        a[0],
                                    ],
                                )
                            })?,
                        ),
                        (
                            "onEvent",
                            function(d, "onEvent", 1, 1, |d, a| {
                                call(
                                    d.get(c"logger")?,
                                    c"info",
                                    &[text(d, "resident_pool")?, a[0]],
                                )
                            })?,
                        ),
                        ("logger", d.get(c"logger")?),
                        ("limit", p.get(c"env")?.get(c"MULTICC_RESIDENT_LIMIT")?),
                        ("sweepMs", p.get(c"env")?.get(c"MULTICC_RESIDENT_SWEEP_MS")?),
                    ],
                )?;
                create(o)
            }),
        ],
    )?;
    api.set(c"DEFAULT_LIMIT", num(p, 8.0)?)?;
    api.set(c"DEFAULT_SWEEP_MS", num(p, 300000.0)?)?;
    Ok(api.raw())
}
