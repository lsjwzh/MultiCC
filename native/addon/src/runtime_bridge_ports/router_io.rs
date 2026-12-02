//! Tool process/stream lifetimes and Express continuation ownership.
use super::*;
pub(super) fn secret_tools(p: L<'_>) -> Result<L<'_>> {
    factory(
        p,
        c"secretToolsApi",
        fields(
            p,
            &[
                ("SecretToolError", errors::class(p, 2)?),
                ("audit", binding(p)?.get(c"secretAudit")?),
                ("runCommand", function(p, "runCommand", 2, 2, run_command)?),
                ("readBody", function(p, "readBody", 2, 2, read_body)?),
                ("exists", require(p, "node:fs")?.get(c"existsSync")?),
                ("spawn", require(p, "node:child_process")?.get(c"spawn")?),
                (
                    "fetch",
                    variadic(p, "fetch", 0, |p, a| {
                        p.global()?.get(c"fetch")?.call_plain(a)
                    })?,
                ),
                (
                    "baseEnv",
                    function(p, "baseEnv", 0, 0, |p, _| process(p)?.get(c"env"))?,
                ),
                (
                    "dropBody",
                    function(p, "dropBody", 1, 1, |p, a| {
                        async_result(p, || {
                            let body = a[0].get(c"body")?;
                            let result = if body.nullish()? {
                                undef(p)?
                            } else {
                                let cancel = body.get(c"cancel")?;
                                if cancel.nullish()? {
                                    undef(p)?
                                } else {
                                    call(
                                        cancel.call(body, &[])?,
                                        c"catch",
                                        &[function(p, "", 0, 0, no_op)?],
                                    )?
                                }
                            };
                            then(result, p, no_op)
                        })
                    })?,
                ),
            ],
        )?,
    )
}
pub(super) fn host(p: L<'_>) -> Result<L<'_>> {
    factory(
        p,
        c"routerHostApi",
        fields(
            p,
            &[
                (
                    "getRuntime",
                    function(p, "getRuntime", 1, 1, |p, a| {
                        call(
                            binding(p)?.get(c"routerToolRuntime")?,
                            c"createRouterToolRuntime",
                            a,
                        )
                    })?,
                ),
                (
                    "applyMcp",
                    variadic(p, "applyMcp", 0, |p, a| {
                        call(binding(p)?.get(c"routerMcp")?, c"applyRouterMcpEnv", a)
                    })?,
                ),
                (
                    "overlay",
                    function(p, "overlay", 2, 2, |p, a| {
                        call(binding(p)?.get(c"secretsVault")?, c"applyEnvOverlay", a)
                    })?,
                ),
                (
                    "detachedSpawn",
                    function(p, "detachedSpawn", 0, 0, |p, _| {
                        call(
                            call(binding(p)?, c"getWriterGroup", &[])?,
                            c"detachedSpawn",
                            &[],
                        )
                    })?,
                ),
                (
                    "routerMcpScript",
                    call(
                        require(p, "node:path")?,
                        c"resolve",
                        &[
                            ports(p)?.get(c"moduleDir")?,
                            text(p, "../../scripts/multicc-router-mcp.js")?,
                        ],
                    )?,
                ),
                (
                    "detachedClient",
                    ports(p)?
                        .get(c"resolve")?
                        .call_plain(&[text(p, "./detached-client-entry")?])?,
                ),
                ("mountRoute", function(p, "mountRoute", 3, 3, mount_route)?),
            ],
        )?,
    )
}
fn kill_group<'a>(p: L<'a>, signal: &str) -> Result<()> {
    let child = p.get(c"child")?;
    let signal = text(p, signal)?;
    if p.catch(|| {
        call(
            process(p)?,
            c"kill",
            &[num(p, -child.get(c"pid")?.number()?)?, signal],
        )
    })?
    .is_none()
    {
        p.catch(|| call(child, c"kill", &[signal]))?;
    }
    Ok(())
}
fn stop<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    kill_group(p, "SIGTERM")?;
    if p.get(c"killTimer")?.nullish()? {
        p.set(
            c"killTimer",
            timer(
                p,
                |p, _| {
                    kill_group(p, "SIGKILL")?;
                    undef(p)
                },
                num(p, 2000.)?,
            )?,
        )?;
    }
    undef(p)
}
fn clean(p: L<'_>) -> Result<()> {
    clear_timer(p, c"timer")?;
    clear_timer(p, c"killTimer")?;
    let signal = p.get(c"signal")?;
    if !signal.nullish()? {
        call(
            signal,
            c"removeEventListener",
            &[text(p, "abort")?, p.get(c"onAbort")?],
        )?;
    }
    Ok(())
}
fn run_command<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(p, || {
        let opts = a[1];
        let command = opts.get(c"command")?;
        let cwd = opts.get(c"cwd")?;
        let env = opts.get(c"env")?;
        let timeout = opts.get(c"timeout")?;
        let signal = opts.get(c"signal")?;
        let out = opts.get(c"out")?;
        let err = opts.get(c"err")?;
        let shell = if call(
            require(p, "node:fs")?,
            c"existsSync",
            &[text(p, "/bin/bash")?],
        )?
        .truthy()?
        {
            "/bin/bash"
        } else {
            "/bin/sh"
        };
        let started = date_now(p)?;
        let child = a[0].call_plain(&[
            text(p, shell)?,
            array_of(p, &[text(p, "-c")?, command])?,
            fields(
                p,
                &[
                    ("cwd", cwd),
                    ("env", env),
                    ("stdio", strings(p, &["ignore", "pipe", "pipe"])?),
                    ("detached", flag(p, true)?),
                ],
            )?,
        ])?;
        let owner = state(
            p,
            &[
                ("child", child),
                ("signal", signal),
                ("out", out),
                ("err", err),
                ("timeout", timeout),
                ("started", started),
                ("aborted", flag(p, false)?),
                ("timedOut", flag(p, false)?),
            ],
        )?;
        promise(owner, |p, a| {
            callbacks(p, a)?;
            let abort = function(p, "onAbort", 0, 0, |p, a| {
                p.set(c"aborted", flag(p, true)?)?;
                stop(p, a)
            })?;
            p.set(c"onAbort", abort)?;
            p.set(
                c"timer",
                timer(
                    p,
                    |p, a| {
                        p.set(c"timedOut", flag(p, true)?)?;
                        stop(p, a)
                    },
                    p.get(c"timeout")?,
                )?,
            )?;
            let signal = p.get(c"signal")?;
            if signal.optional(c"aborted")?.truthy()? {
                abort.call_plain(&[])?;
            } else if !signal.nullish()? {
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
            let child = p.get(c"child")?;
            call(child.get(c"stdout")?, c"setEncoding", &[text(p, "utf8")?])?;
            call(child.get(c"stderr")?, c"setEncoding", &[text(p, "utf8")?])?;
            call(
                child.get(c"stdout")?,
                c"on",
                &[text(p, "data")?, p.get(c"out")?.get(c"push")?],
            )?;
            call(
                child.get(c"stderr")?,
                c"on",
                &[text(p, "data")?, p.get(c"err")?.get(c"push")?],
            )?;
            call(
                child,
                c"once",
                &[
                    text(p, "error")?,
                    function(p, "", 1, 1, |p, a| {
                        clean(p)?;
                        p.get(c"reject")?.call_plain(&[a[0]])
                    })?,
                ],
            )?;
            call(
                child,
                c"once",
                &[
                    text(p, "close")?,
                    function(p, "", 2, 2, |p, a| {
                        clean(p)?;
                        kill_group(p, "SIGKILL")?;
                        p.get(c"resolve")?.call_plain(&[fields(
                            p,
                            &[
                                ("exit_code", a[0]),
                                ("signal", or(a[1], null(p)?)?),
                                ("timed_out", p.get(c"timedOut")?),
                                ("aborted", p.get(c"aborted")?),
                                (
                                    "duration_ms",
                                    num(p, date_now(p)?.number()? - p.get(c"started")?.number()?)?,
                                ),
                            ],
                        )?])
                    })?,
                ],
            )?;
            undef(p)
        })
    })
}
fn read_body<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    start_task(
        state(p, &[("response", a[0]), ("collector", a[1])])?,
        |p, _| {
            let response = p.get(c"response")?;
            if !response.get(c"body")?.truthy()? {
                return complete(p, undef(p)?);
            }
            p.set(c"reader", call(response.get(c"body")?, c"getReader", &[])?)?;
            p.set(
                c"decoder",
                p.global()?
                    .get(c"TextDecoder")?
                    .construct(&[text(p, "utf-8")?])?,
            )?;
            read_next(p)
        },
    )
}
fn read_next(p: L<'_>) -> Result<L<'_>> {
    await_into(
        p,
        call(p.get(c"reader")?, c"read", &[])?,
        |p, a| {
            let done = a[0].get(c"done")?;
            let value = a[0].get(c"value")?;
            if done.truthy()? {
                return complete(p, undef(p)?);
            }
            call(
                p.get(c"collector")?,
                c"push",
                &[call(
                    p.get(c"decoder")?,
                    c"decode",
                    &[value, fields(p, &[("stream", flag(p, true)?)])?],
                )?],
            )?;
            if call(p.get(c"collector")?, c"isCapped", &[])?.truthy()? {
                let job = call(
                    call(p.get(c"reader")?, c"cancel", &[])?,
                    c"catch",
                    &[function(p, "", 0, 0, no_op)?],
                )?;
                await_into(p, job, |p, _| complete(p, undef(p)?), reject_task)
            } else {
                read_next(p)
            }
        },
        reject_task,
    )
}
fn mount_route<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let owner = state(p, &[("bridge", a[2])])?;
    call(
        a[0],
        c"post",
        &[
            text(p, "/api/internal/router-tools/:tool")?,
            a[1],
            function(owner, "", 2, 2, handle)?,
        ],
    )?;
    undef(p)
}
fn frame<'a>(p: L<'a>, value: L<'a>) -> Result<()> {
    let res = p.get(c"res")?;
    if !res.get(c"writableEnded")?.truthy()? {
        call(
            res,
            c"write",
            &[cat(p, &[stringify(value)?, text(p, "\n")?])?],
        )?;
    }
    Ok(())
}
fn handle<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    start_task(
        state(
            p,
            &[("req", a[0]), ("res", a[1]), ("bridge", p.get(c"bridge")?)],
        )?,
        |p, _| {
            let req = p.get(c"req")?;
            let res = p.get(c"res")?;
            let id = res.optional(c"locals")?.optional(c"requestId")?;
            let id = if id.truthy()? {
                id
            } else {
                or(req.get(c"id")?, null(p)?)?
            };
            p.set(c"requestId", id)?;
            let opened = call(p.get(c"bridge")?, c"open", &[req, id])?;
            if opened.get(c"status")?.truthy()? {
                return complete(
                    p,
                    call(
                        call(res, c"status", &[opened.get(c"status")?])?,
                        c"json",
                        &[opened.get(c"body")?],
                    )?,
                );
            }
            let controller = p.global()?.get(c"AbortController")?.construct(&[])?;
            p.set(c"controller", controller)?;
            let abort = function(p, "abort", 0, 0, |p, _| {
                if !p.get(c"res")?.get(c"writableEnded")?.truthy()? {
                    call(p.get(c"controller")?, c"abort", &[])?;
                }
                undef(p)
            })?;
            p.set(c"abort", abort)?;
            call(req, c"once", &[text(p, "aborted")?, abort])?;
            call(res, c"once", &[text(p, "close")?, abort])?;
            let runtime = opened.get(c"runtime")?;
            let tool = opened.get(c"tool")?;
            let streaming = opened.get(c"streaming")?;
            p.set(c"tool", tool)?;
            p.set(c"streaming", streaming)?;
            if streaming.truthy()? {
                call(res, c"status", &[num(p, 200.)?])?;
                call(
                    res,
                    c"setHeader",
                    &[
                        text(p, "content-type")?,
                        text(p, "application/x-ndjson; charset=utf-8")?,
                    ],
                )?;
                call(
                    res,
                    c"setHeader",
                    &[text(p, "cache-control")?, text(p, "no-store")?],
                )?;
                optional_call(res, c"flushHeaders", &[])?;
            }
            let started = (|| {
                let capability = or(
                    call(req, c"get", &[text(p, "x-multicc-router-capability")?])?,
                    text(p, "")?,
                )?;
                let args = req.optional(c"body")?.optional(c"arguments")?;
                let opts = fields(
                    p,
                    &[
                        ("signal", controller.get(c"signal")?),
                        (
                            "onProgress",
                            if streaming.truthy()? {
                                function(p, "onProgress", 1, 1, |p, a| {
                                    frame(
                                        p,
                                        fields(
                                            p,
                                            &[("type", text(p, "progress")?), ("progress", a[0])],
                                        )?,
                                    )?;
                                    undef(p)
                                })?
                            } else {
                                undef(p)?
                            },
                        ),
                    ],
                )?;
                call(runtime, c"execute", &[capability, tool, args, opts])
            })();
            match started {
                Ok(job) => await_into(p, job, route_success, route_failure),
                Err(error) => route_failure(p, &mut [caught_value(p, error)?]),
            }
        },
    )
}
fn route_clean(p: L<'_>) -> Result<()> {
    call(
        p.get(c"req")?,
        c"removeListener",
        &[text(p, "aborted")?, p.get(c"abort")?],
    )?;
    call(
        p.get(c"res")?,
        c"removeListener",
        &[text(p, "close")?, p.get(c"abort")?],
    )?;
    Ok(())
}
fn route_success<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let result = (|| {
        let res = p.get(c"res")?;
        let id = p.get(c"requestId")?;
        if !p.get(c"streaming")?.truthy()? {
            return call(
                res,
                c"json",
                &[fields(
                    p,
                    &[("ok", flag(p, true)?), ("result", a[0]), ("requestId", id)],
                )?],
            );
        }
        frame(
            p,
            fields(
                p,
                &[
                    ("type", text(p, "result")?),
                    ("result", a[0]),
                    ("requestId", id),
                ],
            )?,
        )?;
        call(res, c"end", &[])
    })();
    match result {
        Ok(value) => {
            route_clean(p)?;
            complete(p, value)
        }
        Err(error) => route_failure(p, &mut [caught_value(p, error)?]),
    }
}
fn route_failure<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let result = (|| {
        let failure = call(
            p.get(c"bridge")?,
            c"failure",
            &[
                a[0],
                p.get(c"requestId")?,
                p.get(c"tool")?,
                p.get(c"streaming")?,
            ],
        )?;
        let res = p.get(c"res")?;
        if !p.get(c"streaming")?.truthy()? {
            return call(
                call(res, c"status", &[failure.get(c"status")?])?,
                c"json",
                &[failure.get(c"body")?],
            );
        }
        frame(p, failure.get(c"body")?)?;
        call(res, c"end", &[])
    })();
    let result = match result {
        Ok(v) => Ok(v),
        Err(error) => Err(caught_value(p, error)?),
    };
    route_clean(p)?;
    match result {
        Ok(v) => complete(p, v),
        Err(e) => reject_task(p, &mut [e]),
    }
}
