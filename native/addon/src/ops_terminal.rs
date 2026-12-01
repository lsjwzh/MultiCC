//! Ops terminal policy and live job ownership. Node supplies process/stream ports
//! until native process supervision can preserve their cancellation lifetime.
use crate::host_api::*;
use napi_derive::napi;
mod probe;
const MAX_COMMAND: f64 = 2000.0;
const MAX_OUTPUT: f64 = 262144.0;
fn d(s: L<'_>) -> Result<L<'_>> {
    s.get(c"deps")
}
fn number(v: L<'_>) -> Result<f64> {
    v.explicit_number()
}
fn length(v: L<'_>) -> Result<f64> {
    number(v.get(c"length")?)
}
fn append<'a>(j: L<'a>, value: L<'a>) -> Result<L<'a>> {
    let output = call(j.get(c"output")?, c"concat", &[string(value)?])?;
    let cut = (length(output)? - MAX_OUTPUT).max(0.0);
    j.set(c"output", call(output, c"slice", &[num(j, cut)?])?)?;
    j.set(c"dropped", num(j, number(j.get(c"dropped")?)? + cut)?)?;
    undef(j)
}
fn snapshot<'a>(o: L<'a>, j: L<'a>, from: L<'a>) -> Result<L<'a>> {
    if !j.truthy()? {
        return null(o);
    }
    let n = number(from)?;
    let offset = if n.is_finite() && number(from)? > 0.0 {
        number(from)?.floor()
    } else {
        0.0
    };
    let dropped = number(j.get(c"dropped")?)?;
    let ended = j.get(c"endedAt")?;
    let time = if ended.truthy()? {
        ended
    } else {
        d(o)?.get(c"now")?.call_plain(&[])?
    };
    let out = pick(
        j,
        &[
            c"id",
            c"command",
            c"running",
            c"exitCode",
            c"timedOut",
            c"stopped",
            c"error",
        ],
    )?;
    out.set(
        c"durationMs",
        num(o, number(time)? - number(j.get(c"startedAt")?)?)?,
    )?;
    out.set(c"total", num(o, dropped + length(j.get(c"output")?)?)?)?;
    out.set(c"skipped", num(o, (dropped - offset).max(0.0))?)?;
    out.set(
        c"chunk",
        call(
            j.get(c"output")?,
            c"slice",
            &[num(o, (offset - dropped).max(0.0))?],
        )?,
    )?;
    Ok(out)
}
fn audit<'a>(o: L<'a>, event: &str, meta: L<'a>) -> Result<()> {
    o.catch(|| call(d(o)?.get(c"log")?, c"warn", &[text(o, event)?, meta]))?;
    Ok(())
}
fn finish<'a>(j: L<'a>, result: L<'a>) -> Result<L<'a>> {
    let o = j.get(c"owner")?;
    j.set(c"running", flag(j, false)?)?;
    let end = d(o)?.get(c"now")?.call_plain(&[])?;
    j.set(c"endedAt", end)?;
    let code = result.get(c"code")?;
    j.set(c"exitCode", if code.nullish()? { null(j)? } else { code })?;
    j.set(c"timedOut", flag(j, result.get(c"timedOut")?.truthy()?)?)?;
    let error = result.get(c"error")?;
    if error.truthy()? {
        let error = string(error)?;
        j.set(c"error", error)?;
        append(
            j,
            call(text(j, "\n")?, c"concat", &[error, text(j, "\n")?])?,
        )?;
    }
    audit(
        o,
        "ops_terminal_run",
        fields(
            j,
            &[
                ("jobId", j.get(c"id")?),
                ("exitCode", j.get(c"exitCode")?),
                (
                    "durationMs",
                    num(j, number(end)? - number(j.get(c"startedAt")?)?)?,
                ),
                ("timedOut", j.get(c"timedOut")?),
                ("stopped", j.get(c"stopped")?),
                (
                    "outputChars",
                    num(j, number(j.get(c"dropped")?)? + length(j.get(c"output")?)?)?,
                ),
            ],
        )?,
    )?;
    if d(o)?.get(c"platform")?.is_string("win32")? {
        // Keep the old synchronous-throw behavior; only Promise rejection is ignored.
        let refresh = d(o)?
            .get(c"refreshEnv")?
            .call_plain(&[fields(j, &[("force", flag(j, true)?)])?])?;
        recover(refresh, j, |j, _| undef(j))?;
    }
    undef(j)
}
fn start<'a>(o: L<'a>, req: L<'a>, res: L<'a>) -> Result<L<'a>> {
    let body = req.get(c"body")?;
    let command = if body.truthy()? {
        body.get(c"command")?
    } else {
        body
    };
    if command.kind()? != sys::ValueType::napi_string
        || !call(command, c"trim", &[])?.truthy()?
        || length(command)? > MAX_COMMAND
    {
        return send(
            res,
            Some(400),
            fields(
                o,
                &[
                    ("ok", flag(o, false)?),
                    ("code", text(o, "INVALID_COMMAND")?),
                    (
                        "message",
                        text(
                            o,
                            "command must be a non-empty string of at most 2000 characters",
                        )?,
                    ),
                ],
            )?,
        );
    }
    let old = o.get(c"job")?;
    if old.truthy()? && old.get(c"running")?.truthy()? {
        return send(
            res,
            Some(409),
            fields(
                o,
                &[
                    ("ok", flag(o, false)?),
                    ("code", text(o, "OPS_BUSY")?),
                    ("message", text(o, "a command is still running")?),
                    ("job", snapshot(o, old, num(o, 0.0)?)?),
                ],
            )?,
        );
    }
    let id = num(o, number(o.get(c"sequence")?)? + 1.0)?;
    o.set(c"sequence", id)?;
    let j = fields(
        o,
        &[
            ("owner", o),
            ("id", id),
            ("command", command),
            ("running", flag(o, true)?),
            ("exitCode", null(o)?),
            ("timedOut", flag(o, false)?),
            ("stopped", flag(o, false)?),
            ("error", null(o)?),
            ("startedAt", d(o)?.get(c"now")?.call_plain(&[])?),
            ("endedAt", null(o)?),
            ("output", text(o, "")?),
            ("dropped", num(o, 0.0)?),
            ("stop", function(o, "stop", 0, 0, |o, _| undef(o))?),
        ],
    )?;
    o.set(c"job", j)?;
    audit(
        o,
        "ops_terminal_start",
        fields(
            o,
            &[("jobId", id), ("commandChars", num(o, length(command)?)?)],
        )?,
    )?;
    let handle = d(o)?.get(c"start")?.call_plain(&[
        command,
        fields(
            o,
            &[
                ("timeoutMs", num(o, 600000.0)?),
                (
                    "onOutput",
                    function(j, "onOutput", 1, 1, |j, a| append(j, a[0]))?,
                ),
            ],
        )?,
    ])?;
    j.set(c"stop", handle.get(c"stop")?)?;
    let normalized = call(
        resolved(handle.get(c"done")?)?,
        c"then",
        &[
            function(j, "result", 1, 1, |j, a| {
                if a[0].truthy()? {
                    Ok(a[0])
                } else {
                    fields(j, &[])
                }
            })?,
            function(j, "rejected", 1, 1, |j, a| {
                fields(j, &[("code", null(j)?), ("error", a[0].get(c"message")?)])
            })?,
        ],
    )?;
    then(normalized, j, |j, a| finish(j, a[0]))?;
    send(
        res,
        None,
        fields(
            o,
            &[
                ("ok", flag(o, true)?),
                ("job", snapshot(o, j, num(o, 0.0)?)?),
            ],
        )?,
    )
}
fn env_reply(s: L<'_>) -> Result<L<'_>> {
    then(probe::begin(d(s)?)?, s, |s, a| {
        let b = fields(
            s,
            &[
                ("ok", flag(s, true)?),
                ("platform", d(s)?.get(c"platform")?),
            ],
        )?;
        b.spread_from(a[0])?;
        send(s.get(c"res")?, None, b)?;
        undef(s)
    })
}
fn routes<'a>(p: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let options = default_object(options)?;
    if options.nullish()? {
        return Err(options.type_error("Cannot read properties of null (reading 'platform')"));
    }
    let deps = fields(p, &[])?;
    for key in [
        c"platform",
        c"log",
        c"exec",
        c"start",
        c"now",
        c"findGit",
        c"runGit",
        c"refreshEnv",
    ] {
        deps.set(key, with_default(options.get(key)?, p.get(key)?)?)?;
    }
    let o = fields(
        p,
        &[
            ("deps", deps),
            ("job", null(p)?),
            ("sequence", num(p, 0.0)?),
        ],
    )?;
    let api = methods(
        o,
        &[
            ("envHandler", 3, |o, a| {
                let s = fields(o, &[("deps", d(o)?), ("res", a[1]), ("next", a[2])])?;
                let work = async_result(s, || {
                    if d(s)?.get(c"platform")?.is_string("win32")? {
                        let ready = recover(
                            async_result(s, || {
                                d(s)?
                                    .get(c"refreshEnv")?
                                    .call_plain(&[fields(s, &[("force", flag(s, true)?)])?])
                            })?,
                            s,
                            |s, _| undef(s),
                        )?;
                        then(ready, s, |s, _| env_reply(s))
                    } else {
                        env_reply(s)
                    }
                })?;
                recover(work, s, |s, a| {
                    s.get(c"next")?.call_plain(&[a[0]])?;
                    undef(s)
                })
            }),
            ("startHandler", 2, |o, a| start(o, a[0], a[1])),
            ("statusHandler", 2, |o, a| {
                let q = a[0].get(c"query")?;
                let from = if q.truthy()? { q.get(c"from")? } else { q };
                send(
                    a[1],
                    None,
                    fields(
                        o,
                        &[
                            ("ok", flag(o, true)?),
                            ("job", snapshot(o, o.get(c"job")?, from)?),
                        ],
                    )?,
                )?;
                undef(o)
            }),
            ("stopHandler", 2, |o, a| {
                let j = o.get(c"job")?;
                if j.truthy()? && j.get(c"running")?.truthy()? {
                    j.set(c"stopped", flag(o, true)?)?;
                    call(j, c"stop", &[])?;
                }
                let b = a[0].get(c"body")?;
                let from = if b.truthy()? { b.get(c"from")? } else { b };
                send(
                    a[1],
                    None,
                    fields(o, &[("ok", flag(o, true)?), ("job", snapshot(o, j, from)?)])?,
                )?;
                undef(o)
            }),
        ],
    )?;
    api.set(
        c"mountRoutes",
        function(api, "mountRoutes", 1, 1, |api, a| {
            let app = a[0];
            if !app.truthy()? || !callable(app.get(c"get")?)? || !callable(app.get(c"post")?)? {
                let e = api
                    .global()?
                    .get(c"TypeError")?
                    .construct(&[text(api, "Express app.get and app.post are required")?])?;
                return Err(e.throw_error());
            }
            for (m, path, key) in [
                (c"get", "/api/system/ops-env", c"envHandler"),
                (c"get", "/api/system/ops-run", c"statusHandler"),
                (c"post", "/api/system/ops-run", c"startHandler"),
                (c"post", "/api/system/ops-run/stop", c"stopHandler"),
            ] {
                call(app, m, &[text(api, path)?, api.get(key)?])?;
            }
            undef(api)
        })?,
    )?;
    Ok(api)
}
#[napi]
pub fn ops_terminal_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let exec = function(p, "execShell", 1, 1, |p, a| {
        async_result(p, || {
            let state = fields(p, &[("stdout", text(p, "")?)])?;
            let h = p.get(c"startShell")?.call_plain(&[
                a[0],
                fields(
                    p,
                    &[
                        ("timeoutMs", num(p, 15000.0)?),
                        (
                            "onOutput",
                            function(state, "onOutput", 2, 2, |s, a| {
                                if a[1].is_string("stdout")? && length(s.get(c"stdout")?)? < 65536.0
                                {
                                    s.set(c"stdout", call(s.get(c"stdout")?, c"concat", &[a[0]])?)?;
                                }
                                undef(s)
                            })?,
                        ),
                    ],
                )?,
            ])?;
            then(h.get(c"done")?, state, |s, a| {
                fields(
                    s,
                    &[("code", a[0].get(c"code")?), ("stdout", s.get(c"stdout")?)],
                )
            })
        })
    })?;
    p.set(c"exec", exec)?;
    p.set(c"start", p.get(c"startShell")?)?;
    let api = defaulted_methods(
        p,
        &[
            ("createOpsTerminalRoutes", 0, 1, |p, a| routes(p, a[0])),
            ("probeEnv", 4, 4, |p, a| {
                async_result(p, || {
                    probe::begin(fields(
                        p,
                        &[
                            ("exec", a[0]),
                            ("platform", a[1]),
                            ("findGit", a[2]),
                            ("runGit", a[3]),
                        ],
                    )?)
                })
            }),
        ],
    )?;
    api.set(c"execShell", exec)?;
    api.set(c"startShell", p.get(c"startShell")?)?;
    api.set(c"MAX_COMMAND_LENGTH", num(p, MAX_COMMAND)?)?;
    api.set(c"MAX_OUTPUT_CHARS", num(p, MAX_OUTPUT)?)?;
    api.set(c"GIT_INSTALL_COMMANDS", probe::commands(p)?)?;
    Ok(api.raw())
}
