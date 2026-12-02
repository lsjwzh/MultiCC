use super::*;
pub(super) fn head<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    p.set(c"head", a[0])?;
    if p.get(c"virtual")?.truthy()? && a[0].get(c"rateLimit")?.truthy()? {
        let job = async_result(p, || {
            call(
                p.get(c"virtualRuntime")?,
                c"observe",
                &[p.get(c"provider")?, a[0].get(c"rateLimit")?],
            )
        })?;
        return then(
            call(job, c"catch", &[function(p, "", 0, 0, no_op)?])?,
            p,
            after_observe,
        );
    }
    after_observe(p, &mut [])
}
fn after_observe<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let head = p.get(c"head")?;
    p.get(c"context")?
        .assign(c"isStream", head.get(c"isStream")?)?;
    if head.get(c"status")?.number()? < 200. || head.get(c"status")?.number()? >= 300. {
        if p.get(c"virtual")?.truthy()? {
            if options(p)?.get(c"getProviderAsync")?.truthy()? {
                return then(
                    call(
                        p.get(c"virtualRuntime")?,
                        c"outcomeAsync",
                        &[
                            p.get(c"provider")?,
                            head.get(c"status")?,
                            client(p)?.get(c"headersSent")?,
                            undef(p)?,
                            request(p)?,
                        ],
                    )?,
                    p,
                    after_outcome,
                );
            }
            let outcome = call(
                p.get(c"virtualRuntime")?,
                c"outcome",
                &[
                    p.get(c"provider")?,
                    head.get(c"status")?,
                    client(p)?.get(c"headersSent")?,
                    undef(p)?,
                    request(p)?,
                ],
            )?;
            return after_outcome(p, &mut [outcome]);
        }
        return error_body(p);
    }
    success(p)
}
fn after_outcome<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    if a[0].truthy()? {
        return then(call(exchange(p)?, c"close", &[])?, p, |p, _| {
            delete(exchanges(p)?, exchange(p)?)?;
            p.set(c"exchange", null(p)?)?;
            activity(
                p,
                &[
                    text(p, "end")?,
                    fields(p, &[("status", text(p, "switching")?)])?,
                ],
            )?;
            candidate(p)
        });
    }
    error_body(p)
}
fn error_body(p: L<'_>) -> Result<L<'_>> {
    let head = p.get(c"head")?;
    let held = call(policy(p)?, c"heldAuth", &[head.get(c"status")?])?;
    p.set(c"heldAuth", held)?;
    if held.truthy()? && !gone(p)? {
        call(
            client(p)?,
            c"writeHead",
            &[head.get(c"status")?, head.get(c"headers")?],
        )?;
    }
    then(call(exchange(p)?, c"errorBody", &[])?, p, |p, a| {
        p.set(c"errorBody", a[0])?;
        if !a[0].get(c"complete")?.truthy()? {
            if p.get(c"input")?.get(c"codexCredential")?.truthy()? {
                settle(
                    p,
                    &[
                        text(p, "error")?,
                        text(p, "UPSTREAM_HTTP_ERROR")?,
                        null(p)?,
                        p.get(c"head")?.get(c"status")?,
                    ],
                )?;
                if !gone(p)? {
                    return codex_reply(p, false);
                }
                return undef(p);
            }
            if !p.get(c"heldAuth")?.truthy()? && !gone(p)? {
                call(
                    client(p)?,
                    c"writeHead",
                    &[
                        p.get(c"head")?.get(c"status")?,
                        p.get(c"head")?.get(c"headers")?,
                    ],
                )?;
            }
            if !gone(p)? && !call(client(p)?, c"write", &[a[0].get(c"data")?])?.truthy()? {
                return then(body::writable(client(p)?)?, p, |p, _| error_read(p));
            }
            return error_read(p);
        }
        p.set(
            c"detail",
            call(a[0].get(c"data")?, c"toString", &[text(p, "utf8")?])?,
        )?;
        then(call(exchange(p)?, c"close", &[])?, p, |p, _| {
            delete(exchanges(p)?, exchange(p)?)?;
            if !p.get(c"heldAuth")?.truthy()? && !gone(p)? {
                return then(
                    call(
                        p.get(c"stage")?,
                        c"repair",
                        &[fields(
                            p,
                            &[
                                ("status", p.get(c"head")?.get(c"status")?),
                                ("message", p.get(c"detail")?),
                                ("attempt", p.get(c"attempt")?),
                                ("errorCode", text(p, "UPSTREAM_HTTP_ERROR")?),
                            ],
                        )?],
                    )?,
                    p,
                    |p, a| {
                        if a[0].truthy()? {
                            p.set(c"attempt", num(p, p.get(c"attempt")?.number()? + 1.)?)?;
                            return attempt(p);
                        }
                        error_complete(p)
                    },
                );
            }
            error_complete(p)
        })
    })
}
fn codex_reply(p: L<'_>, complete: bool) -> Result<L<'_>> {
    let input = fields(p, &[("status", p.get(c"head")?.get(c"status")?)])?;
    if complete {
        input.set(c"body", p.get(c"detail")?)?;
        input.set(c"credential", p.get(c"input")?.get(c"codexCredential")?)?;
    }
    reply(
        client(p)?,
        p.get(c"head")?.get(c"status")?,
        parse(call(
            p.get(c"handler")?.get(c"native")?,
            c"codexOfficialError",
            &[stringify(input)?],
        )?)?,
    )
}
fn error_complete(p: L<'_>) -> Result<L<'_>> {
    let head = p.get(c"head")?;
    let error = p.get(c"errorBody")?;
    if p.get(c"input")?.get(c"codexCredential")?.truthy()? {
        settle(
            p,
            &[
                text(p, "error")?,
                text(p, "UPSTREAM_HTTP_ERROR")?,
                null(p)?,
                head.get(c"status")?,
                undef(p)?,
                error.get(c"detail")?,
            ],
        )?;
        if !gone(p)? {
            return codex_reply(p, true);
        }
        return undef(p);
    }
    let headers = call(policy(p)?, c"errorHeaders", &[head.get(c"headers")?, error])?;
    let rejection = p
        .catch(|| {
            if error.get(c"rejection")?.kind()? == sys::ValueType::napi_string {
                parse(error.get(c"rejection")?)
            } else {
                undef(p)
            }
        })?
        .unwrap_or(undef(p)?);
    if !p.get(c"heldAuth")?.truthy()? && !gone(p)? {
        call(client(p)?, c"writeHead", &[head.get(c"status")?, headers])?;
    }
    settle(
        p,
        &[
            text(p, "error")?,
            text(p, "UPSTREAM_HTTP_ERROR")?,
            null(p)?,
            head.get(c"status")?,
            rejection,
            error.get(c"detail")?,
        ],
    )?;
    if !gone(p)? {
        call(client(p)?, c"end", &[error.get(c"data")?])?;
    }
    undef(p)
}
fn error_read(p: L<'_>) -> Result<L<'_>> {
    start_task(state(p, &[("requestState", p)])?, |t, _| error_step(t))
}
fn error_step(t: L<'_>) -> Result<L<'_>> {
    let p = t.get(c"requestState")?;
    if gone(p)? {
        return complete(t, error_end(p)?);
    }
    await_into(
        t,
        call(exchange(p)?, c"read", &[])?,
        |t, a| {
            let p = t.get(c"requestState")?;
            t.set(c"chunk", a[0])?;
            if a[0].get(c"data")?.get(c"length")?.truthy()?
                && !call(client(p)?, c"write", &[a[0].get(c"data")?])?.truthy()?
            {
                return await_into(
                    t,
                    body::writable(client(p)?)?,
                    |t, _| error_meta(t),
                    reject_task,
                );
            }
            error_meta(t)
        },
        reject_task,
    )
}
fn error_meta(t: L<'_>) -> Result<L<'_>> {
    if parse(t.get(c"chunk")?.get(c"meta")?)?
        .get(c"done")?
        .truthy()?
    {
        complete(t, error_end(t.get(c"requestState")?)?)
    } else {
        error_step(t)
    }
}
fn error_end(p: L<'_>) -> Result<L<'_>> {
    settle(
        p,
        &[
            text(p, "error")?,
            text(p, "UPSTREAM_HTTP_ERROR")?,
            null(p)?,
            p.get(c"head")?.get(c"status")?,
            undef(p)?,
            p.get(c"errorBody")?.get(c"detail")?,
        ],
    )?;
    if !gone(p)? {
        call(client(p)?, c"end", &[])?;
    }
    undef(p)
}
fn success(p: L<'_>) -> Result<L<'_>> {
    if gone(p)? {
        return undef(p);
    }
    let head = p.get(c"head")?;
    if head.get(c"rateLimit")?.truthy()? {
        let callback = options(p)?.get(c"onRateLimit")?;
        let info = spread(p.get(c"context")?)?;
        info.set(c"rateLimitInfo", head.get(c"rateLimit")?)?;
        p.catch(|| {
            if callback.nullish()? {
                undef(p)
            } else {
                callback.call_plain(&[info])
            }
        })?;
    }
    call(request(p)?, c"commit", &[])?;
    p.set(
        c"nativeProgress",
        flag(
            p,
            optional_call(options(p)?, c"nativeStreamStarted", &[exchange(p)?])?.is_true()?,
        )?,
    )?;
    call(
        client(p)?,
        c"writeHead",
        &[head.get(c"status")?, head.get(c"headers")?],
    )?;
    optional_call(client(p)?, c"flushHeaders", &[])?;
    stream_read(p)
}
fn stream_read(p: L<'_>) -> Result<L<'_>> {
    start_task(state(p, &[("requestState", p)])?, |t, _| stream_step(t))
}
fn stream_step(t: L<'_>) -> Result<L<'_>> {
    let p = t.get(c"requestState")?;
    if gone(p)? {
        return complete(t, undef(t)?);
    }
    await_into(
        t,
        call(exchange(p)?, c"read", &[])?,
        |t, a| {
            let p = t.get(c"requestState")?;
            let timeout = call(exchange(p)?, c"streamTimeoutCode", &[])?;
            if timeout.truthy()? {
                return Err(p
                    .global()?
                    .get(c"Error")?
                    .construct(&[timeout])?
                    .throw_error());
            }
            let chunk = a[0];
            let meta = parse(chunk.get(c"meta")?)?;
            t.set(c"meta", meta)?;
            let first = call(
                policy(p)?,
                c"recordChunk",
                &[
                    meta,
                    p.get(c"transportId")?,
                    chunk.get(c"data")?.get(c"length")?,
                ],
            )?;
            if chunk.get(c"data")?.get(c"length")?.truthy()? {
                if p.get(c"nativeProgress")?.truthy()? && meta.get(c"modelProgress")?.truthy()? {
                    optional_call(options(p)?, c"nativeStreamProgress", &[])?;
                }
                if first.truthy()? {
                    activity(p, &[text(p, "first_byte")?])?;
                }
                if !call(client(p)?, c"write", &[chunk.get(c"data")?])?.truthy()? {
                    return await_into(
                        t,
                        body::writable(client(p)?)?,
                        |t, _| stream_meta(t),
                        reject_task,
                    );
                }
            }
            stream_meta(t)
        },
        reject_task,
    )
}
fn stream_meta(t: L<'_>) -> Result<L<'_>> {
    let p = t.get(c"requestState")?;
    if t.get(c"meta")?.get(c"done")?.truthy()? {
        let cause = call(exchange(p)?, c"finishStreamWatch", &[])?;
        if cause.truthy()? {
            return Err(p
                .global()?
                .get(c"Error")?
                .construct(&[cause])?
                .throw_error());
        }
        call(policy(p)?, c"finishChunk", &[t.get(c"meta")?])?;
        if !gone(p)? {
            call(client(p)?, c"end", &[])?;
        }
        complete(t, undef(t)?)
    } else {
        stream_step(t)
    }
}
