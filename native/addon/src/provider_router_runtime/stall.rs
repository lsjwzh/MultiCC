//! Each response has an idle budget and an independent absolute deadline.
use super::*;
use std::ffi::CStr;
const IDLE: &str = "stream_idle_timeout";
const BEFORE: &str = "response_stalled_before_response";
const DEADLINE: &str = "model_request_deadline";
const CONNECT: &str = "model_connect_timeout";
fn code(p: L<'_>, progressed: bool) -> Result<L<'_>> {
    text(p, if progressed { IDLE } else { BEFORE })
}
fn known(v: L<'_>) -> Result<bool> {
    let v = call(v.clean_text()?, c"toLowerCase", &[])?;
    Ok(matches!(s(v)?.as_str(), BEFORE | IDLE | DEADLINE | CONNECT))
}
#[napi]
pub fn provider_stall_watch_api(
    env: napi::Env,
    ports: napi::bindgen_prelude::Unknown<'_>,
) -> Result<sys::napi_value> {
    let ports = L::new(&env, ports);
    let api = defaulted_methods(
        ports,
        &[
            ("isProxyStallCode", 1, 1, |p, a| flag(p, known(a[0])?)),
            ("stallCodeFor", 1, 1, |p, a| code(p, a[0].truthy()?)),
            ("terminateStalledResponse", 1, 2, |p, a| {
                let opt = default_object(a[1])?;
                terminate(
                    p,
                    a[0],
                    opt.get(c"code")?,
                    with_default(opt.get(c"timeoutMs")?, num(p, 0.)?)?,
                    opt.get(c"progressed")?.truthy()?,
                )
            }),
            ("createProxyStallWatch", 0, 1, |p, a| {
                create(p, default_object(a[0])?)
            }),
            ("recoverModelTimeout", 1, 1, |p, a| {
                let opts = a[0];
                let schedule =
                    with_default(opts.get(c"setTimeout")?, p.global()?.get(c"setTimeout")?)?;
                call(
                    p.get(c"native")?,
                    c"recoverModelTimeout",
                    &[
                        opts.get(c"event")?,
                        opts.get(c"outcome")?,
                        opts.get(c"chatSessions")?,
                        opts.get(c"chatStream")?,
                        function(p, "isProxyStallCode", 1, 1, |p, a| flag(p, known(a[0])?))?,
                        function(p, "markTimeout", 2, 2, |p, a| {
                            a[0].assign(c"modelTimeoutStopping", flag(p, true)?)?;
                            a[0].assign(c"sawApiError", flag(p, true)?)?;
                            a[0].assign(c"apiErrorRaw", a[1])?;
                            undef(p)
                        })?,
                        call(p, c"processStopper", &[schedule])?,
                    ],
                )
            }),
        ],
    )?;
    for (key, name) in [
        (c"MODEL_REQUEST_DEADLINE", DEADLINE),
        (c"MODEL_CONNECT_TIMEOUT", CONNECT),
        (c"RESPONSE_STALLED_BEFORE_RESPONSE", BEFORE),
        (c"STREAM_IDLE_TIMEOUT", IDLE),
    ] {
        api.set(key, text(ports, name)?)?;
    }
    api.set(
        c"PROXY_STALL_CODES",
        freeze(strings(ports, &[BEFORE, IDLE, DEADLINE, CONNECT])?)?,
    )?;
    Ok(api.raw())
}
fn terminate<'a>(
    p: L<'a>,
    res: L<'a>,
    code: L<'a>,
    timeout: L<'a>,
    progressed: bool,
) -> Result<L<'a>> {
    if !res.truthy()? {
        return flag(p, false);
    }
    if !progressed {
        let math = p.global()?.get(c"Math")?;
        let rounded = call(math, c"round", &[num(p, timeout.number()? / 1000.)?])?;
        let seconds = call(math, c"max", &[num(p, 1.)?, rounded])?;
        let message = if eq(code, DEADLINE)? {
            text(p, "model request budget exhausted")?
        } else {
            cat(
                p,
                &[
                    text(p, "upstream made no progress for ")?,
                    seconds,
                    text(p, "s")?,
                ],
            )?
        };
        let body = stringify(fields(
            p,
            &[(
                "error",
                fields(
                    p,
                    &[
                        ("type", text(p, "upstream_stalled")?),
                        ("code", code),
                        ("message", message),
                    ],
                )?,
            )],
        )?)?;
        p.catch(|| {
            if callable(res.get(c"writeHead")?)? {
                call(
                    res,
                    c"writeHead",
                    &[
                        num(p, 504.)?,
                        fields(
                            p,
                            &[
                                ("content-type", text(p, "application/json")?),
                                (
                                    "content-length",
                                    call(p.get(c"Buffer")?, c"byteLength", &[body])?,
                                ),
                                ("x-should-retry", text(p, "false")?),
                            ],
                        )?,
                    ],
                )?;
            }
            if callable(res.get(c"write")?)? {
                call(res, c"write", &[body])?;
            } else if callable(res.get(c"end")?)? {
                call(res, c"end", &[body])?;
            }
            undef(p)
        })?;
    }
    for key in [c"destroy", c"end"] {
        if callable(res.get(key)?)? {
            call(res, key, &[])?;
            return flag(p, true);
        }
    }
    flag(p, false)
}
fn core<'a>(s: L<'a>, key: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    call(s.get(c"state")?, key, args)
}
fn cancel(s: L<'_>, key: &CStr) -> Result<()> {
    let timer = s.get(key)?;
    if !timer.equals(null(s)?)? {
        s.get(c"cancel")?.call_plain(&[timer])?;
        s.set(key, null(s)?)?;
    }
    Ok(())
}
fn unref(v: L<'_>) -> Result<()> {
    if callable(v.optional(c"unref")?)? {
        call(v, c"unref", &[])?;
    }
    Ok(())
}
fn delay(v: f64) -> f64 {
    if v.is_finite() && v > 0. && v <= 2147483647. {
        v.trunc().max(1.)
    } else {
        1.
    }
}
fn monotonic(s: L<'_>) -> Result<f64> {
    call(root(s)?.get(c"performance")?, c"now", &[])?.number()
}
fn rearm(s: L<'_>) -> Result<()> {
    cancel(s, c"timer")?;
    let idle = core(s, c"idleMs", &[])?;
    if core(s, c"finished", &[])?.truthy()? || idle.number()? <= 0. {
        return Ok(());
    }
    s.set(c"idleAt", num(s, monotonic(s)? + delay(idle.number()?))?)?;
    let timer = s.get(c"schedule")?.call_plain(&[
        function(s, "onTimeout", 0, 0, |s, _| {
            timeout(s, undef(s)?, core(s, c"idleMs", &[])?)
        })?,
        idle,
    ])?;
    s.set(c"timer", timer)?;
    unref(timer)
}
fn finish(s: L<'_>) -> Result<()> {
    if core(s, c"finish", &[])?.truthy()? {
        cancel(s, c"timer")?;
        cancel(s, c"deadlineTimer")?;
        let watch = s.get(c"nativeWatch")?;
        if watch.truthy()? {
            call(watch, c"stopStreamWatch", &[])?;
        }
        s.set(c"nativeWatch", null(s)?)?;
    }
    Ok(())
}
fn timeout<'a>(s: L<'a>, forced: L<'a>, ms: L<'a>) -> Result<L<'a>> {
    if core(s, c"finished", &[])?.truthy()? {
        return undef(s);
    }
    let progressed = core(s, c"progressed", &[])?;
    let code = or(forced, code(s, progressed.truthy()?)?)?;
    let options = s.get(c"options")?;
    let detail = fields(
        s,
        &[
            ("code", code),
            ("timeoutMs", ms),
            ("progressed", progressed),
            ("protocol", s.get(c"protocol")?),
            ("requestKind", s.get(c"kind")?),
        ],
    )?;
    for key in [c"sessionId", c"providerId", c"role"] {
        detail.set(key, or(options.get(key)?.clean_text()?, null(s)?)?)?;
    }
    s.catch(|| {
        call(
            s.get(c"observation")?,
            c"settle",
            &[fields(
                s,
                &[
                    ("status", text(s, "error")?),
                    ("errorCode", code),
                    ("timeoutMs", ms),
                ],
            )?],
        )
    })?;
    let on_stall = s.get(c"onStall")?;
    if callable(on_stall)? {
        s.catch(|| on_stall.call_plain(&[detail]))?;
    }
    finish(s)?;
    s.catch(|| {
        let res = s.get(c"res")?;
        terminate(
            root(s)?,
            res,
            code,
            ms,
            core(s, c"progressed", &[])?.truthy()? || res.optional(c"headersSent")?.is_true()?,
        )
    })?;
    Ok(detail)
}
fn progress(s: L<'_>) -> Result<()> {
    let watch = s.get(c"nativeWatch")?;
    if watch.truthy()? && !call(watch, c"noteStreamProgress", &[])?.truthy()? {
        let code = call(watch, c"streamTimeoutCode", &[])?;
        if code.truthy()? {
            native_timeout(s, code, call(watch, c"streamProgressed", &[])?)?;
        }
    } else if core(s, c"progress", &[])?.truthy()?
        && !watch.truthy()?
        && !s.get(c"timer")?.equals(null(s)?)?
    {
        rearm(s)?;
    }
    Ok(())
}
fn native_timeout<'a>(s: L<'a>, code: L<'a>, progressed: L<'a>) -> Result<()> {
    if !s.get(c"nativeWatch")?.truthy()? || core(s, c"finished", &[])?.truthy()? {
        return Ok(());
    }
    if progressed.truthy()? {
        core(s, c"progress", &[])?;
    }
    timeout(
        s,
        code,
        if eq(code, DEADLINE)? {
            s.get(c"deadlineTimeout")?
        } else {
            core(s, c"idleMs", &[])?
        },
    )?;
    Ok(())
}
fn disconnect(s: L<'_>) -> Result<bool> {
    let watch = s.get(c"nativeWatch")?;
    if !watch.truthy()? || core(s, c"finished", &[])?.truthy()? {
        return Ok(false);
    }
    let code = call(watch, c"abort", &[])?;
    if !code.truthy()? {
        return Ok(false);
    }
    native_timeout(s, code, call(watch, c"streamProgressed", &[])?)?;
    Ok(true)
}
fn deadline(s: L<'_>, ms: L<'_>) -> Result<()> {
    let absolute = core(s, c"deadlineAt", &[])?.number()?;
    let remaining = call(
        s.global()?.get(c"Math")?,
        c"max",
        &[
            num(s, 1.)?,
            num(s, absolute - s.get(c"now")?.call_plain(&[])?.number()?)?,
        ],
    )?;
    s.set(
        c"deadlineDue",
        num(s, monotonic(s)? + delay(remaining.number()?))?,
    )?;
    s.set(c"deadlineTimeout", ms)?;
    let state = fields(s, &[("watch", s), ("ms", ms)])?;
    let callback = function(state, "", 0, 0, |p, _| {
        timeout(p.get(c"watch")?, text(p, DEADLINE)?, p.get(c"ms")?)
    })?;
    let timer = s.get(c"schedule")?.call_plain(&[callback, remaining])?;
    s.set(c"deadlineTimer", timer)?;
    unref(timer)
}
fn arm<'a>(s: L<'a>, attempt: L<'a>) -> Result<L<'a>> {
    let res = s.get(c"res")?;
    if core(s, c"armed", &[])?.truthy()?
        || core(s, c"finished", &[])?.truthy()?
        || !eq(s.get(c"kind")?, "inference")?
        || !res.truthy()?
        || !callable(s.get(c"observation")?.optional(c"settle")?)?
    {
        return flag(s, false);
    }
    let numeric = |key: &CStr| {
        let v = if attempt.truthy()? {
            attempt.get(key)?
        } else {
            attempt
        };
        num(s, v.number()?)
    };
    let idle = numeric(c"stallTimeoutMs")?;
    let total = numeric(c"requestTimeoutMs")?;
    if !core(s, c"accepts", &[idle, total])?.truthy()? {
        return flag(s, false);
    }
    let connect = numeric(c"connectTimeoutMs")?;
    let has_deadline = total.number()? > 0.;
    let start = if has_deadline {
        s.get(c"now")?.call_plain(&[])?.number()?
    } else {
        0.
    };
    let requested = if has_deadline {
        numeric(c"requestDeadlineAt")?
    } else {
        num(s, 0.)?
    };
    if !core(
        s,
        c"arm",
        &[
            idle,
            total,
            or(connect, num(s, 0.)?)?,
            requested,
            num(s, start)?,
        ],
    )?
    .truthy()?
    {
        return flag(s, false);
    }
    if has_deadline {
        deadline(s, total)?;
    }
    call(
        root(s)?,
        c"observeResponse",
        &[
            res,
            function(s, "write", 1, 1, |s, a| {
                if !s.get(c"nativeProgress")?.truthy()? && !a[0].nullish()? {
                    let mut read = s.get(c"readProgress")?;
                    if !read.truthy()? {
                        read = call(root(s)?, c"createModelStreamProgress", &[])?;
                        s.set(c"readProgress", read)?;
                    }
                    if read.call_plain(&[a[0]])?.truthy()? {
                        progress(s)?;
                    }
                }
                undef(s)
            })?,
            function(s, "finish", 0, 0, |s, _| {
                finish(s)?;
                undef(s)
            })?,
            function(s, "finishOnDisconnect", 0, 0, |s, _| {
                if !disconnect(s)? {
                    finish(s)?;
                }
                undef(s)
            })?,
        ],
    )?;
    rearm(s)?;
    flag(s, true)
}
fn use_native<'a>(s: L<'a>, exchange: L<'a>) -> Result<L<'a>> {
    if !core(s, c"armed", &[])?.truthy()? || core(s, c"finished", &[])?.truthy()? {
        return flag(s, false);
    }
    s.set(c"nativeProgress", flag(s, true)?)?;
    if !s.get(c"injected")?.truthy()? && callable(exchange.optional(c"startStreamWatch")?)? {
        let now = monotonic(s)?;
        let idle = if s.get(c"timer")?.equals(null(s)?)? {
            0.
        } else {
            delay(core(s, c"idleMs", &[])?.number()?)
        };
        let remaining = if idle > 0. {
            delay((s.get(c"idleAt")?.number()? - now).max(1.))
        } else {
            0.
        };
        let absolute = if s.get(c"deadlineTimer")?.equals(null(s)?)? {
            0.
        } else {
            delay((s.get(c"deadlineDue")?.number()? - now).max(1.))
        };
        call(
            exchange,
            c"startStreamWatch",
            &[
                num(s, idle)?,
                num(s, remaining)?,
                num(s, absolute)?,
                core(s, c"progressed", &[])?,
                function(s, "", 1, 1, |s, a| {
                    s.catch(|| {
                        let d = parse(a[0])?;
                        native_timeout(
                            s,
                            d.get(c"code")?,
                            flag(s, d.get(c"progressed")?.is_true()?)?,
                        )
                    })?;
                    undef(s)
                })?,
            ],
        )?;
        s.set(c"nativeWatch", exchange)?;
        cancel(s, c"timer")?;
        cancel(s, c"deadlineTimer")?;
    }
    flag(s, true)
}
fn create<'a>(ports: L<'a>, opt: L<'a>) -> Result<L<'a>> {
    let native = ports.get(c"native")?;
    let protocol = call(opt.get(c"protocol")?.clean_text()?, c"toLowerCase", &[])?;
    let requested = opt.get(c"requestKind")?;
    let kind = if requested.truthy()? {
        requested
    } else {
        call(
            ports.get(c"outcome")?,
            c"proxyRequestKind",
            &[protocol, opt.get(c"req")?],
        )?
    };
    let schedule = opt.get(c"setTimeout")?;
    let cancel = opt.get(c"clearTimeout")?;
    let injected = callable(schedule)? || callable(cancel)?;
    let schedule = if callable(schedule)? {
        schedule
    } else if injected {
        ports.global()?.get(c"setTimeout")?
    } else {
        native.get(c"scheduleRequestTimer")?
    };
    let cancel = if callable(cancel)? {
        cancel
    } else if injected {
        ports.global()?.get(c"clearTimeout")?
    } else {
        function(ports, "", 1, 1, |_, a| call(a[0], c"cancel", &[]))?
    };
    let state = fields(
        ports,
        &[
            ("ports", ports),
            ("options", opt),
            ("res", opt.get(c"res")?),
            ("observation", opt.get(c"observation")?),
            ("protocol", protocol),
            ("kind", kind),
            ("injected", flag(ports, injected)?),
            ("onStall", opt.get(c"onStall")?),
            (
                "now",
                or(opt.get(c"now")?, ports.global()?.get(c"Date")?.get(c"now")?)?,
            ),
            ("schedule", schedule),
            ("cancel", cancel),
            ("state", native.get(c"RustRequestWatch")?.construct(&[])?),
            ("timer", null(ports)?),
            ("deadlineTimer", null(ports)?),
            ("nativeWatch", null(ports)?),
            ("deadlineTimeout", num(ports, 0.)?),
        ],
    )?;
    freeze(methods(
        state,
        &[
            ("arm", 1, |s, a| arm(s, a[0])),
            ("noteProgress", 0, |s, _| {
                progress(s)?;
                undef(s)
            }),
            ("isolateRetryBudget", 0, |s, _| {
                if core(s, c"isolateRetryBudget", &[])?.truthy()? {
                    self::cancel(s, c"deadlineTimer")?;
                    deadline(s, core(s, c"idleMs", &[])?)?;
                }
                undef(s)
            }),
            ("dispose", 0, |s, _| {
                finish(s)?;
                undef(s)
            }),
            ("isArmed", 0, |s, _| core(s, c"armed", &[])),
            ("timeoutMs", 0, |s, _| core(s, c"idleMs", &[])),
            ("progressed", 0, |s, _| core(s, c"progressed", &[])),
            ("deadlineAt", 0, |s, _| {
                coalesce(core(s, c"deadlineAt", &[])?, null(s)?)
            }),
            ("connectTimeout", 0, |s, _| {
                if core(s, c"armed", &[])?.truthy()? && !core(s, c"finished", &[])?.truthy()? {
                    timeout(s, text(s, CONNECT)?, core(s, c"connectMs", &[])?)?;
                }
                undef(s)
            }),
            ("nativeStreamTimeout", 2, |s, a| {
                native_timeout(s, a[0], a[1])?;
                undef(s)
            }),
            ("handleNativeDisconnect", 0, |s, _| flag(s, disconnect(s)?)),
            ("useNativeProgress", 1, |s, a| use_native(s, a[0])),
        ],
    )?)
}
