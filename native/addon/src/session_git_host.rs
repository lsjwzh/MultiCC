//! Session Git host facts and async transaction ordering, behind loopback admission.
use crate::event_push_ports::util::*;
use napi_derive::napi;
mod transactions;
const HOST_PATH: &str = "/api/__host/session-git";
fn deps(p: L<'_>) -> Result<L<'_>> {
    p.get(c"deps")
}
fn project<'a>(v: L<'a>, directory: bool) -> Result<L<'a>> {
    if !v.truthy()? {
        return null(v);
    }
    let out = fields(v, &[("id", v.get(c"id")?)])?;
    if directory {
        out.set(c"path", v.get(c"path")?)?;
    }
    let keys = if directory {
        &[c"baseBranch"][..]
    } else {
        &[c"worktreePath", c"branch", c"workspaceState"][..]
    };
    for key in keys {
        if !v.get(key)?.undefined()? {
            out.set(key, v.get(key)?)?;
        }
    }
    Ok(out)
}
fn error_facts(error: L<'_>) -> Result<L<'_>> {
    let out = fields(
        error,
        &[("stderr", null(error)?), ("message", null(error)?)],
    )?;
    if error.truthy()? {
        if !error.get(c"code")?.undefined()? {
            out.set(c"code", string(error.get(c"code")?)?)?;
        }
        for key in [c"stderr", c"message"] {
            if error.get(key)?.truthy()? {
                out.set(key, string(error.get(key)?)?)?;
            }
        }
        for key in [c"operationId", c"queueDepth"] {
            if !error.get(key)?.undefined()? {
                out.set(key, error.get(key)?)?;
            }
        }
    }
    Ok(out)
}
fn task_identity(info: L<'_>) -> Result<L<'_>> {
    fields(
        info,
        &[
            ("id", or(info.get(c"token")?, info.get(c"branch")?)?),
            ("worktreePath", info.get(c"worktreePath")?),
            ("branch", info.get(c"branch")?),
        ],
    )
}
fn valid_task(info: L<'_>) -> Result<bool> {
    Ok(info.truthy()?
        && info.get(c"dir")?.truthy()?
        && info.get(c"worktreePath")?.truthy()?
        && info.get(c"branch")?.truthy()?)
}
fn pair<'a>(p: L<'a>, body: L<'a>) -> Result<(L<'a>, L<'a>)> {
    let d = deps(p)?;
    let session = call(d.get(c"records")?, c"get", &[body.get(c"sessionId")?])?;
    let dir = if session.truthy()? {
        call(d.get(c"directories")?, c"get", &[session.get(c"dirId")?])?
    } else {
        null(p)?
    };
    Ok((session, dir))
}
fn missing(p: L<'_>) -> Result<L<'_>> {
    fields(
        p,
        &[(
            "error",
            fields(
                p,
                &[
                    ("code", text(p, "git_operation_failed")?),
                    ("stderr", null(p)?),
                    ("message", text(p, "Git operation failed")?),
                ],
            )?,
        )],
    )
}
fn exists<'a>(p: L<'a>, value: L<'a>, key: &std::ffi::CStr) -> Result<bool> {
    Ok(value.truthy()?
        && value.get(key)?.truthy()?
        && call(deps(p)?, c"existsSync", &[value.get(key)?])?.truthy()?)
}
fn session<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let d = deps(p)?;
    let requested = call(d.get(c"records")?, c"get", &[id])?;
    let persisted = if requested.optional(c"workspaceOwnerSessionId")?.truthy()? {
        call(
            d.get(c"records")?,
            c"get",
            &[requested.get(c"workspaceOwnerSessionId")?],
        )?
    } else {
        requested
    };
    if !persisted.truthy()? {
        return fields(p, &[("error", text(p, "session not found")?)]);
    }
    let dir = call(d.get(c"directories")?, c"get", &[persisted.get(c"dirId")?])?;
    if !dir.truthy()? {
        return fields(p, &[("error", text(p, "directory not found")?)]);
    }
    fields(
        p,
        &[
            ("session", project(persisted, false)?),
            ("dir", project(dir, true)?),
            (
                "worktreeExists",
                flag(p, exists(p, persisted, c"worktreePath")?)?,
            ),
        ],
    )
}
fn merge_state<'a>(p: L<'a>, body: L<'a>) -> Result<L<'a>> {
    let d = deps(p)?;
    let (dir, identity) = if !body.get(c"taskId")?.nullish()? {
        let info = call(d, c"resolveTaskWorktree", &[body.get(c"taskId")?])?;
        if !valid_task(info)? {
            return fields(p, &[("error", text(p, "task_not_found")?)]);
        }
        (info.get(c"dir")?, task_identity(info)?)
    } else {
        let persisted = call(d.get(c"records")?, c"get", &[body.get(c"sessionId")?])?;
        if !persisted.truthy()? {
            return fields(p, &[("error", text(p, "session not found")?)]);
        }
        let dir = call(d.get(c"directories")?, c"get", &[persisted.get(c"dirId")?])?;
        if !dir.truthy()? {
            return fields(p, &[("error", text(p, "directory not found")?)]);
        }
        (dir, persisted)
    };
    if body.get(c"refresh")?.truthy()? {
        then(call(d, c"mergeStateFresh", &[dir, identity])?, p, |p, a| {
            fields(p, &[("value", a[0])])
        })
    } else {
        fields(
            p,
            &[(
                "value",
                call(
                    d,
                    c"mergeStateCached",
                    &[
                        dir,
                        identity,
                        fields(p, &[("priority", flag(p, truth(body.get(c"priority")?)?)?)])?,
                    ],
                )?,
            )],
        )
    }
}
fn string_array(value: L<'_>) -> Result<L<'_>> {
    if !call(value.global()?.get(c"Array")?, c"isArray", &[value])?.truthy()? {
        return array(value);
    }
    call(value, c"map", &[value.global()?.get(c"String")?])
}
fn run_git<'a>(p: L<'a>, body: L<'a>, base: bool) -> Result<L<'a>> {
    let d = deps(p)?;
    let argv = if base {
        array(p)?
    } else {
        string_array(body.get(c"args")?)?
    };
    let result = async_result(p, || {
        if base {
            call(d, c"gitBaseBranch", &[body.get(c"dirPath")?])
        } else {
            call(
                d,
                c"gitRunQueued",
                &[
                    body.get(c"repo")?,
                    argv,
                    fields(
                        p,
                        &[
                            (
                                "maxBuffer",
                                or(
                                    num(p, body.get(c"maxBuffer")?.explicit_number()?)?,
                                    undef(p)?,
                                )?,
                            ),
                            ("raw", flag(p, truth(body.get(c"raw")?)?)?),
                        ],
                    )?,
                ],
            )
        }
    })?;
    let ctx = fields(p, &[("base", flag(p, base)?)])?;
    call(
        resolved(result)?,
        c"then",
        &[
            function(ctx, "", 1, 1, |ctx, a| {
                fields(
                    ctx,
                    &[
                        ("ok", flag(ctx, true)?),
                        (
                            if ctx.get(c"base")?.truthy()? {
                                "baseBranch"
                            } else {
                                "stdout"
                            },
                            if ctx.get(c"base")?.truthy()? {
                                a[0]
                            } else {
                                string(coalesce(a[0], text(ctx, "")?)?)?
                            },
                        ),
                    ],
                )
            })?,
            function(ctx, "", 1, 1, |ctx, a| {
                let e = a[0];
                let out = fields(ctx, &[("ok", flag(ctx, false)?)])?;
                for key in [c"stderr", c"message"] {
                    let value = if e.truthy()? && e.get(key)?.truthy()? {
                        string(e.get(key)?)?
                    } else {
                        null(ctx)?
                    };
                    out.set(key, value)?;
                }
                if !ctx.get(c"base")?.truthy()? {
                    out.set(
                        c"maxBuffer",
                        flag(
                            ctx,
                            e.truthy()?
                                && eq(e.get(c"code")?, "ERR_CHILD_PROCESS_STDIO_MAXBUFFER")?,
                        )?,
                    )?;
                }
                Ok(out)
            })?,
        ],
    )
}
fn read_next<'a>(ctx: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let index = ctx.get(c"index")?.number()? as u32;
    let paths = ctx.get(c"paths")?;
    if index >= length(paths)? {
        return fields(ctx, &[("facts", ctx.get(c"facts")?)]);
    }
    let p = ctx.get(c"host")?;
    let d = deps(p)?;
    let relative = paths.element(index)?;
    ctx.set(c"relative", relative)?;
    then(
        call(
            d,
            c"untrackedFileFacts",
            &[
                d.get(c"readFile")?,
                ctx.get(c"body")?.get(c"worktree")?,
                relative,
            ],
        )?,
        ctx,
        |ctx, a| {
            push(
                ctx.get(c"facts")?,
                fields(
                    ctx,
                    &[
                        ("path", ctx.get(c"relative")?),
                        ("additions", a[0].get(c"additions")?),
                        ("binary", a[0].get(c"binary")?),
                    ],
                )?,
            )?;
            ctx.set(c"index", num(ctx, ctx.get(c"index")?.number()? + 1.)?)?;
            read_next(ctx, &mut [])
        },
    )
}
fn handle<'a>(p: L<'a>, body: L<'a>) -> Result<L<'a>> {
    async_result(p, || {
        let op = body.get(c"op")?;
        if op.kind()? != sys::ValueType::napi_string {
            return null(p);
        }
        let d = deps(p)?;
        match s(op)?.as_str() {
            "session" => session(p, body.get(c"sessionId")?),
            "lookup" => {
                let persisted = if !body.get(c"sessionId")?.nullish()? {
                    call(d.get(c"records")?, c"get", &[body.get(c"sessionId")?])?
                } else {
                    null(p)?
                };
                let dir = if !body.get(c"dirId")?.nullish()? {
                    call(d.get(c"directories")?, c"get", &[body.get(c"dirId")?])?
                } else {
                    null(p)?
                };
                fields(
                    p,
                    &[
                        ("session", project(persisted, false)?),
                        ("dir", project(dir, true)?),
                        (
                            "sessionWorktreeExists",
                            flag(p, exists(p, persisted, c"worktreePath")?)?,
                        ),
                        ("dirPathExists", flag(p, exists(p, dir, c"path")?)?),
                    ],
                )
            }
            "merge-state" => merge_state(p, body),
            "base-branch" => run_git(p, body, true),
            "git" => run_git(p, body, false),
            "read-facts" => read_next(
                fields(
                    p,
                    &[
                        ("host", p),
                        ("body", body),
                        ("paths", string_array(body.get(c"paths")?)?),
                        ("facts", array(p)?),
                        ("index", num(p, 0.)?),
                    ],
                )?,
                &mut [],
            ),
            "read-text" => {
                let file = call(
                    p.get(c"ports")?.get(c"path")?,
                    c"join",
                    &[body.get(c"worktree")?, body.get(c"path")?],
                )?;
                let promise = call(
                    call(d, c"readFile", &[file])?,
                    c"catch",
                    &[function(p, "", 0, 0, |p, _| null(p))?],
                )?;
                then(promise, p, |p, a| {
                    if !a[0].truthy()? {
                        return fields(
                            p,
                            &[
                                ("exists", flag(p, false)?),
                                ("binary", flag(p, false)?),
                                ("text", text(p, "")?),
                            ],
                        );
                    }
                    let binary = call(deps(p)?, c"isProbablyBinary", &[a[0]])?;
                    fields(
                        p,
                        &[
                            ("exists", flag(p, true)?),
                            ("binary", binary),
                            (
                                "text",
                                if binary.truthy()? {
                                    text(p, "")?
                                } else {
                                    call(a[0], c"toString", &[text(p, "utf8")?])?
                                },
                            ),
                        ],
                    )
                })
            }
            "task-worktree" => {
                let info = call(d, c"resolveTaskWorktree", &[body.get(c"taskId")?])?;
                if !valid_task(info)? {
                    return fields(p, &[("info", null(p)?)]);
                }
                let out = fields(
                    p,
                    &[
                        ("worktreePath", info.get(c"worktreePath")?),
                        ("branch", info.get(c"branch")?),
                    ],
                )?;
                if !info.get(c"token")?.undefined()? {
                    out.set(c"token", info.get(c"token")?)?;
                }
                out.set(c"dir", project(info.get(c"dir")?, true)?)?;
                fields(
                    p,
                    &[
                        ("info", out),
                        (
                            "worktreeExists",
                            flag(
                                p,
                                call(d, c"existsSync", &[info.get(c"worktreePath")?])?.truthy()?,
                            )?,
                        ),
                    ],
                )
            }
            "sync-gate-facts" => {
                let persisted = call(d.get(c"records")?, c"get", &[body.get(c"sessionId")?])?;
                let state = if persisted.truthy()? && persisted.get(c"taskState")?.truthy()? {
                    or(
                        persisted.get(c"taskState")?.get(c"classifyState")?,
                        null(p)?,
                    )?
                } else {
                    null(p)?
                };
                fields(
                    p,
                    &[
                        (
                            "active",
                            call(d, c"isWorktreeActive", &[body.get(c"sessionId")?])?,
                        ),
                        ("classifyState", state),
                    ],
                )
            }
            "session-merge" => transactions::session_merge(p, body),
            "session-sync" => transactions::session_sync(p, body),
            "session-rebase" => transactions::session_rebase(p, body),
            "task-merge" => transactions::task_merge(p, body),
            "task-cleanup" => transactions::task_cleanup(p, body),
            _ => null(p),
        }
    })
}
fn mount<'a>(ports: L<'a>, app: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let options = with_default(options, obj(ports)?)?;
    if !app.truthy()? || !callable(app.get(c"post")?)? {
        return Err(ports.type_error("[session-git-host] Express-compatible app is required"));
    }
    if !options.truthy()? || !object(options)? {
        return Err(ports.type_error("[session-git-host] dependencies are required"));
    }
    for key in [
        "existsSync",
        "readFile",
        "gitRunQueued",
        "gitBaseBranch",
        "mergeStateCached",
        "mergeStateFresh",
        "isWorktreeActive",
        "executeMergeBack",
        "autoSyncSiblingWorktrees",
        "appendEvent",
        "workspaceBroadcast",
        "gitMergeBack",
        "gitSyncFromBase",
        "gitRebaseResolve",
        "resolveTaskWorktree",
        "cleanupTaskWorktree",
        "untrackedFileFacts",
        "isProbablyBinary",
    ] {
        if !callable(options.get_key(text(ports, key)?)?)? {
            return Err(ports.type_error(&format!("[session-git-host] dependency missing: {key}")));
        }
    }
    let records = options.get(c"records")?;
    if !records.truthy()? || !callable(records.get(c"get")?)? || !callable(records.get(c"values")?)?
    {
        return Err(ports.type_error("[session-git-host] records must be a Map"));
    }
    let dirs = options.get(c"directories")?;
    if !dirs.truthy()? || !callable(dirs.get(c"get")?)? {
        return Err(ports.type_error("[session-git-host] directories must be a Map"));
    }
    let is_local = options.get(c"isLocal")?;
    let is_local = if is_local.truthy()? {
        is_local
    } else {
        ports.get(c"isLocalRequest")?
    };
    let p = fields(
        ports,
        &[
            ("ports", ports),
            ("deps", options),
            ("isLocal", is_local),
            (
                "log",
                or(options.get(c"logger")?, ports.global()?.get(c"console")?)?,
            ),
            (
                "errorText",
                or(
                    options.get(c"errorText")?,
                    function(ports, "", 1, 1, |_p, a| {
                        let e = a[0];
                        let value = if e.truthy()? {
                            or(e.get(c"stderr")?, e.get(c"message")?)?
                        } else {
                            e
                        };
                        string(or(value, e)?)
                    })?,
                )?,
            ),
        ],
    )?;
    call(
        app,
        c"post",
        &[
            text(p, HOST_PATH)?,
            function(p, "", 2, 2, |p, a| {
                let req = a[0];
                let res = a[1];
                if !p.get(c"isLocal")?.call_plain(&[req])?.truthy()? {
                    return call(
                        call(res, c"status", &[num(p, 404.)?])?,
                        c"json",
                        &[fields(p, &[("error", text(p, "not found")?)])?],
                    );
                }
                let body = req.get(c"body")?;
                let body = if body.truthy()?
                    && object(req.get(c"body")?)?
                    && !call(p.global()?.get(c"Array")?, c"isArray", &[req.get(c"body")?])?
                        .truthy()?
                {
                    req.get(c"body")?
                } else {
                    obj(p)?
                };
                call(
                    resolved(handle(p, body)?)?,
                    c"then",
                    &[
                        function(res, "", 1, 1, |res, a| {
                            if a[0].equals(null(res)?)? {
                                call(
                                    call(res, c"status", &[num(res, 400.)?])?,
                                    c"json",
                                    &[fields(
                                        res,
                                        &[("error", text(res, "unknown host operation")?)],
                                    )?],
                                )
                            } else {
                                call(res, c"json", &[a[0]])
                            }
                        })?,
                        function(res, "", 0, 0, |res, _| {
                            call(
                                call(res, c"status", &[num(res, 500.)?])?,
                                c"json",
                                &[fields(
                                    res,
                                    &[("error", text(res, "host operation failed")?)],
                                )?],
                            )
                        })?,
                    ],
                )
            })?,
        ],
    )?;
    undef(ports)
}
#[napi]
pub fn session_git_host_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let out = defaulted_methods(
        p,
        &[("mountSessionGitHostRoute", 1, 2, |p, a| {
            mount(p, a[0], a[1])
        })],
    )?;
    out.set(c"HOST_PATH", text(p, HOST_PATH)?)?;
    Ok(out.raw())
}
