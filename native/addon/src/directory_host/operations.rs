use super::*;

fn branch<'a>(s: L<'a>, d: L<'a>) -> Result<L<'a>> {
    async_result(s, || {
        let b = d.get(c"baseBranch")?;
        if b.truthy()? {
            Ok(b)
        } else {
            host(s, c"git", c"baseBranch", &[d.get(c"path")?])
        }
    })
}
fn annotated(s: L<'_>) -> Result<L<'_>> {
    let dirs = host(s, c"repo", c"list", &[])?;
    let per = s
        .global()?
        .get(c"Array")?
        .construct(&[dirs.get(c"length")?])?;
    let ctx = fields(s, &[("s", s), ("dirs", dirs), ("per", per)])?;
    let map = function(ctx, "annotate", 2, 2, |ctx, a| {
        async_result(ctx, || {
            let s = ctx.get(c"s")?;
            let d = a[0];
            let sessions = host(s, c"sessions", c"listByDir", &[d.get(c"id")?])?;
            ctx.get(c"per")?.set_key(
                a[1],
                call(
                    sessions,
                    c"map",
                    &[function(s, "sessionKind", 1, 1, |_, a| {
                        pick(a[0], &[c"cli", c"kind"])
                    })?],
                )?,
            )?;
            let row = fields(s, &[("s", s), ("dir", d)])?;
            let state = then(branch(s, d)?, row, |r, b| {
                host(
                    r.get(c"s")?,
                    c"git",
                    c"pushState",
                    &[r.get(c"dir")?.get(c"path")?, b[0]],
                )
            })?;
            call(
                state,
                c"then",
                &[
                    function(s, "okState", 1, 1, |s, a| {
                        fields(s, &[("ok", flag(s, true)?), ("value", a[0])])
                    })?,
                    function(s, "errorState", 1, 1, |s, a| {
                        fields(
                            s,
                            &[("ok", flag(s, false)?), ("error", a[0].get(c"message")?)],
                        )
                    })?,
                ],
            )
        })
    })?;
    let rows = call(dirs, c"map", &[map])?;
    then(
        call(s.global()?.get(c"Promise")?, c"all", &[rows])?,
        ctx,
        |ctx, a| {
            fields(
                ctx,
                &[
                    ("dirs", ctx.get(c"dirs")?),
                    ("sessions", ctx.get(c"per")?),
                    ("pushStates", a[0]),
                ],
            )
        },
    )
}
fn paths<'a>(s: L<'a>, body: L<'a>, owner: &'static CStr, method: &'static CStr) -> Result<L<'a>> {
    let paths = body.get(c"paths")?;
    if !paths.is_array()? {
        return array(s);
    }
    call(
        paths,
        c"map",
        &[function(s, "pathFact", 1, 1, move |s, a| {
            host(s, owner, method, &[string(a[0])?])
        })?],
    )
}
fn git<'a>(s: L<'a>, body: L<'a>, op: &str) -> Result<L<'a>> {
    let d = found(s, body.get(c"id")?)?;
    if !d.truthy()? {
        return missing(s);
    }
    let ctx = fields(
        s,
        &[("s", s), ("dir", d), ("op", text(s, op)?), ("body", body)],
    )?;
    capture_async(s, || {
        if op == "status-porcelain" || op == "commit-default-message" {
            let status = host(s, c"git", c"statusPorcelain", &[d.get(c"path")?])?;
            return then(status, ctx, |ctx, a| {
                if ctx.get(c"op")?.is_string("status-porcelain")? {
                    return one(ctx, "out", a[0]);
                }
                let message = ctx
                    .get(c"s")?
                    .get(c"ports")?
                    .get(c"quickCommitMessage")?
                    .call_plain(&[a[0]])?;
                then(message, ctx, |ctx, a| one(ctx, "message", a[0]))
            });
        }
        then(branch(s, d)?, ctx, |ctx, b| {
            let s = ctx.get(c"s")?;
            let dir = ctx.get(c"dir")?;
            let path = dir.get(c"path")?;
            let branch = b[0];
            if ctx.get(c"op")?.is_string("git-push")? {
                return then(host(s, c"git", c"push", &[path, branch])?, s, |s, a| {
                    one(s, "result", a[0])
                });
            }
            ctx.set(c"branch", branch)?;
            if ctx.get(c"op")?.is_string("commit-facts")? {
                return forced_state(ctx);
            }
            let staged = host(s, c"git", c"stageAll", &[path])?;
            let committed = then(staged, ctx, |ctx, _| {
                host(
                    ctx.get(c"s")?,
                    c"git",
                    c"commit",
                    &[
                        ctx.get(c"dir")?.get(c"path")?,
                        string(ctx.get(c"body")?.get(c"message")?)?,
                    ],
                )
            })?;
            then(committed, ctx, |ctx, _| {
                host(
                    ctx.get(c"s")?,
                    c"git",
                    c"invalidatePushCache",
                    &[ctx.get(c"dir")?.get(c"path")?, ctx.get(c"branch")?],
                )?;
                forced_state(ctx)
            })
        })
    })
}
fn forced_state(ctx: L<'_>) -> Result<L<'_>> {
    let value = host(
        ctx.get(c"s")?,
        c"git",
        c"pushState",
        &[
            ctx.get(c"dir")?.get(c"path")?,
            ctx.get(c"branch")?,
            one(ctx, "force", flag(ctx, true)?)?,
        ],
    )?;
    then(value, ctx, |ctx, a| one(ctx, "pushState", a[0]))
}
fn cascade<'a>(s: L<'a>, body: L<'a>) -> Result<L<'a>> {
    let id = body.get(c"dirId")?;
    let dir = found(s, id)?;
    let given = body.get(c"session")?;
    let session = if given.truthy()? && given.get(c"id")?.truthy()? {
        given
    } else {
        let all = host(s, c"sessions", c"listByDir", &[string(id)?])?;
        call(
            all,
            c"find",
            &[function(body, "sameSession", 1, 1, |b, a| {
                flag(b, a[0].get(c"id")?.equals(b.get(c"sessionId")?)?)
            })?],
        )?
    };
    if !session.truthy()? {
        return one(s, "result", null(s)?);
    }
    let result = host(
        s,
        c"sessions",
        c"destroyCascade",
        &[
            session,
            dir,
            one(s, "force", flag(s, body.get(c"force")?.is_true()?)?)?,
        ],
    )?;
    then(result, s, |s, a| {
        one(s, "result", if a[0].undefined()? { null(s)? } else { a[0] })
    })
}
pub(super) fn invoke<'a>(s: L<'a>, b: L<'a>) -> Result<L<'a>> {
    let op = b
        .get(c"op")?
        .string()?
        .map(|v| v.to_string_lossy())
        .unwrap_or_default();
    let id = || b.get(c"id");
    let dir = || found(s, id()?);
    let path = || string(b.get(c"path")?);
    match op.as_str() {
        "browse-facts" => browse_facts(s, b.get(c"path")?),
        "browse-read" => browse_read(s, b.get(c"base")?),
        "dirs-annotated" => annotated(s),
        "dir-ids" => list_ids(s),
        "dir-get" => one(s, "dir", fallback(dir()?, V::Null)?),
        "resolve-path" => one(
            s,
            "resolved",
            host(
                s,
                c"helpers",
                c"resolveCwd",
                &[host(s, c"fsPort", c"homedir", &[])?, path()?],
            )?,
        ),
        "real-paths" => fields(
            s,
            &[
                ("real", paths(s, b, c"helpers", c"realPathOf")?),
                (
                    "home",
                    host(
                        s,
                        c"helpers",
                        c"realPathOf",
                        &[host(s, c"fsPort", c"homedir", &[])?],
                    )?,
                ),
            ],
        ),
        "path-facts" => fields(
            s,
            &[
                ("exists", paths(s, b, c"fsPort", c"exists")?),
                ("isDirectory", paths(s, b, c"fsPort", c"isDirectory")?),
            ],
        ),
        "find-by-path" => one(
            s,
            "found",
            fallback(
                host(
                    s,
                    c"repo",
                    c"findByPath",
                    &[path()?, fallback(b.get(c"excludeId")?, V::Undefined)?],
                )?,
                V::Null,
            )?,
        ),
        "mkdirp" => caught(s, || {
            host(s, c"fsPort", c"mkdirp", &[path()?])?;
            empty(s)
        }),
        "new-id" => one(s, "id", s.get(c"newId")?.call_plain(&[])?),
        "register-add" => {
            host(s, c"repo", c"add", &[b.get(c"dir")?])?;
            empty(s)
        }
        "register-rollback" => {
            host(s, c"repo", c"remove", &[string(id()?)?])?;
            empty(s)
        }
        "register-commit" => {
            let d = dir()?;
            if !d.truthy()? {
                return missing(s);
            }
            if let Err(e) = host(s, c"repo", c"save", &[]) {
                return one(s, "error", message(s, e)?);
            }
            let ctx = fields(s, &[("s", s), ("id", id()?)])?;
            then(seed(s, d)?, ctx, |ctx, _| {
                one(
                    ctx,
                    "dir",
                    fallback(found(ctx.get(c"s")?, ctx.get(c"id")?)?, V::Null)?,
                )
            })
        }
        "ensure-ready" => {
            let d = dir()?;
            if !d.truthy()? {
                return fields(
                    s,
                    &[
                        ("ok", flag(s, false)?),
                        ("reason", text(s, "path-missing")?),
                    ],
                );
            }
            then(host(s, c"git", c"ensureReady", &[d])?, s, |s, a| {
                if a[0].truthy()? && a[0].get(c"ok")?.truthy()? {
                    return one(s, "ok", flag(s, true)?);
                }
                fields(
                    s,
                    &[
                        ("ok", flag(s, false)?),
                        (
                            "reason",
                            if a[0].truthy()? {
                                a[0].get(c"reason")?
                            } else {
                                undef(s)?
                            },
                        ),
                    ],
                )
            })
        }
        "dir-set-name" => {
            let d = dir()?;
            if d.truthy()? {
                d.assign(c"name", string(b.get(c"name")?)?)?;
            }
            empty(s)
        }
        "realpath-equal" => {
            let d = dir()?;
            one(
                s,
                "equal",
                flag(
                    s,
                    !d.truthy()?
                        || host(s, c"helpers", c"realPathOf", &[path()?])?.equals(host(
                            s,
                            c"helpers",
                            c"realPathOf",
                            &[d.get(c"path")?],
                        )?)?,
                )?,
            )
        }
        "dir-set-path" => {
            let d = dir()?;
            if !d.truthy()? {
                return missing(s);
            }
            d.assign(c"path", path()?)?;
            host(s, c"git", c"unmarkReady", &[d.get(c"id")?])?;
            empty(s)
        }
        "dir-set-role" => {
            let d = dir()?;
            if d.truthy()? {
                let v = b.get(c"value")?;
                d.assign(
                    c"rolePrompt",
                    if v.nullish()? { null(s)? } else { string(v)? },
                )?;
            }
            empty(s)
        }
        "dir-save" => caught(s, || {
            host(s, c"repo", c"save", &[])?;
            empty(s)
        }),
        "sessions-by-dir" => one(
            s,
            "sessions",
            host(s, c"sessions", c"listByDir", &[string(id()?)?])?,
        ),
        "destroy-cascade" => cascade(s, b),
        "dir-remove" => caught(s, || {
            host(s, c"repo", c"remove", &[string(id()?)?])?;
            empty(s)
        }),
        "tx-commit" => caught(s, || {
            let reason = format!(
                "dir={} force={}",
                fold_string(id()?)?,
                b.get(c"force")?.is_true()?
            );
            host(
                s,
                c"tx",
                c"commitCrossFileWrite",
                &[fields(
                    s,
                    &[
                        ("kind", text(s, "delete-directory")?),
                        ("reason", text(s, &reason)?),
                    ],
                )?],
            )?;
            empty(s)
        }),
        "git-push"
        | "status-porcelain"
        | "commit-facts"
        | "commit-default-message"
        | "commit-run" => git(s, b, &op),
        "events-append" => {
            host(
                s,
                c"events",
                c"append",
                &[
                    string(b.get(c"dirId")?)?,
                    string(b.get(c"kind")?)?,
                    b.get(c"text")?,
                ],
            )?;
            empty(s)
        }
        "commit-validate" => one(s, "ok", flag(s, true)?),
        "dirs-reorder" => caught(s, || {
            let order = b.get(c"order")?;
            if order.is_array()? {
                order.for_each(|id| {
                    let dir = found(s, id)?;
                    if dir.truthy()? {
                        host(s, c"repo", c"remove", &[dir.get(c"id")?])?;
                        host(s, c"repo", c"add", &[dir])?;
                    }
                    Ok(())
                })?;
            }
            host(s, c"repo", c"save", &[])?;
            list_ids(s)
        }),
        "sample-ensure" => caught(s, || {
            let p = s.get(c"ports")?;
            call(
                p.get(c"native")?,
                c"directoryEnsureSample",
                &[s.get(c"fsPort")?, p.get(c"path")?],
            )
        }),
        "sample-mark" => {
            let d = dir()?;
            if !d.truthy()? {
                return missing(s);
            }
            d.assign(c"sample", flag(s, true)?)?;
            caught(s, || {
                host(s, c"repo", c"save", &[])?;
                one(s, "dir", d)
            })
        }
        "dir-reason" => {
            let reason = fallback(b.get(c"reason")?, V::Null)?;
            fields(
                s,
                &[
                    (
                        "detail",
                        host(s, c"helpers", c"friendlyDirReason", &[reason])?,
                    ),
                    ("fix", host(s, c"helpers", c"dirReasonFix", &[reason])?),
                ],
            )
        }
        "layout-load" => host(s, c"uiLayout", c"load", &[]),
        "layout-known" => host(s, c"uiLayout", c"known", &[]),
        "layout-save" => {
            host(s, c"uiLayout", c"save", &[b.get(c"doc")?])?;
            empty(s)
        }
        _ => s.get(c"unknown"),
    }
}
