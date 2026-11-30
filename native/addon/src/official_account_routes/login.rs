use super::*;

fn state<'a>(p: L<'a>, name: &str) -> Result<L<'a>> {
    fields(p, &[("state", text(p, name)?)])
}
pub(super) fn status<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let stored = get(p.get(c"states")?, id)?;
    if !stored.truthy()? {
        return state(p, "idle");
    }
    let current = p.get(c"pending")?;
    if stored.get(c"state")?.is_string("pending")?
        && current.truthy()?
        && current.get(c"id")?.equals(id)?
    {
        return copy(stored, &[("oauthUrl", current.get(c"oauthUrl")?)]);
    }
    Ok(stored)
}
pub(super) fn status_route<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let id = req_id(a[0])?;
    if by_id(rows(p)?, id)?.nullish()? {
        return not_found(a[1]);
    }
    let out = ok(p)?;
    out.set(c"accountId", id)?;
    out.spread_from(status(p, id)?)?;
    send(a[1], None, out)
}
fn fail<'a>(flow: L<'a>, error: L<'a>, event: &str) -> Result<L<'a>> {
    let p = flow.get(c"manager")?;
    let id = flow.get(c"id")?;
    let message = error.get(c"message")?;
    let failed = state(p, "error")?;
    failed.set(c"error", message)?;
    put(p.get(c"states")?, id, failed)?;
    notify(
        p,
        c"warn",
        event,
        fields(p, &[("accountId", id), ("error", message)])?,
    )?;
    fields(p, &[("ok", flag(p, false)?), ("error", message)])
}
fn exchange<'a>(flow: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let p = flow.get(c"manager")?;
    let reply = a[0];
    let returned = reply.get(c"state")?;
    if returned.truthy()? && !returned.equals(flow.get(c"state")?)? {
        return Err(
            error_value(p, "state mismatch (possible CSRF) — login discarded")?.throw_error(),
        );
    }
    let params = fields(
        p,
        &[
            ("code", reply.get(c"code")?),
            ("codeVerifier", flow.get(c"pkce")?.get(c"codeVerifier")?),
        ],
    )?;
    if codex(p)? {
        params.set(c"redirectUri", flow.get(c"listener")?.get(c"redirectUri")?)?
    } else {
        params.set(c"state", flow.get(c"state")?)?;
    }
    let ctx = fields(p, &[("flow", flow), ("params", params)])?;
    let fetch = p.get(c"egress")?.call_plain(&[flow.get(c"id")?])?;
    then(fetch, ctx, |ctx, a| {
        let p = ctx.get(c"flow")?.get(c"manager")?;
        call(
            p.get(c"oauth")?,
            c"exchangeCode",
            &[or(a[0], p.get(c"fetch")?)?, ctx.get(c"params")?],
        )
    })
}
fn complete<'a>(flow: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let p = flow.get(c"manager")?;
    let id = flow.get(c"id")?;
    let token = a[0];
    if codex(p)? {
        call(
            accounts(p)?,
            c"writeCodexCredential",
            &[id, token.get(c"auth")?],
        )?;
    } else {
        call(
            accounts(p)?,
            c"writeClaudeCredential",
            &[
                id,
                copy(
                    token,
                    &[
                        ("source", text(p, "login")?),
                        ("importedRefreshHash", undef(p)?),
                    ],
                )?,
            ],
        )?;
    }
    let email = fallback(token.get(c"email")?, "".into())?;
    let done = state(p, "complete")?;
    done.set(c"email", email)?;
    put(p.get(c"states")?, id, done)?;
    notify(
        p,
        c"info",
        "login_complete",
        fields(p, &[("accountId", id), ("email", email)])?,
    )?;
    if codex(p)? {
        let job = then(undef(p)?, flow, |flow, _| {
            let p = flow.get(c"manager")?;
            let mut runtime = deps(p)?.get(c"modelCatalogRuntime")?;
            if !runtime.truthy()? {
                runtime = call(root(p)?, c"modelCatalog", &[])?;
            }
            call(
                runtime,
                c"refreshAccount",
                &[flow.get(c"id")?, fields(p, &[("force", flag(p, true)?)])?],
            )
        })?;
        recover(job, flow, |flow, _| {
            let p = flow.get(c"manager")?;
            notify(
                p,
                c"warn",
                "models_refresh_failed",
                fields(p, &[("accountId", flow.get(c"id")?)])?,
            )?;
            undef(p)
        })?;
    }
    undef(p)
}
fn start<'a>(flow: L<'a>, listener: L<'a>) -> Result<L<'a>> {
    let p = flow.get(c"manager")?;
    let id = flow.get(c"id")?;
    flow.set(c"listener", listener)?;
    if codex(p)? {
        let params = flow.get(c"params")?;
        params.set(c"redirectUri", listener.get(c"redirectUri")?)?;
        flow.set(
            c"oauthUrl",
            call(p.get(c"oauth")?, c"buildAuthorizeUrl", &[params])?,
        )?;
    }
    p.set(c"pending", flow)?;
    put(p.get(c"states")?, id, state(p, "pending")?)?;
    let job = then(listener.get(c"promise")?, flow, exchange)?;
    let job = then(job, flow, complete)?;
    let job = recover(job, flow, |flow, a| fail(flow, a[0], "login_failed"))?;
    call(
        job,
        c"finally",
        &[function(flow, "clearLogin", 0, 0, |flow, _| {
            let p = flow.get(c"manager")?;
            let pending = p.get(c"pending")?;
            if pending.truthy()? && pending.get(c"id")?.equals(flow.get(c"id")?)? {
                p.set(c"pending", null(p)?)?;
            }
            undef(p)
        })?],
    )?;
    fields(
        p,
        &[
            ("ok", flag(p, true)?),
            ("oauthUrl", flow.get(c"oauthUrl")?),
            ("reused", flag(p, false)?),
        ],
    )
}
fn begin<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let pending = p.get(c"pending")?;
    if pending.truthy()? {
        let previous = pending.get(c"id")?;
        if previous.equals(id)? {
            return fields(
                p,
                &[
                    ("ok", flag(p, true)?),
                    ("oauthUrl", pending.get(c"oauthUrl")?),
                    ("reused", flag(p, true)?),
                ],
            );
        }
        notify(
            p,
            c"warn",
            "login_superseded",
            fields(p, &[("previous", previous), ("next", id)])?,
        )?;
        let failed = state(p, "error")?;
        failed.set(c"error", text(p, "superseded by a newer login")?)?;
        put(p.get(c"states")?, previous, failed)?;
        call(pending.get(c"listener")?, c"cancel", &[])?;
        p.set(c"pending", null(p)?)?;
    }
    let oauth = p.get(c"oauth")?;
    let pkce = call(oauth, c"generatePkce", &[])?;
    let nonce = call(oauth, c"generateState", &[])?;
    let params = fields(
        p,
        &[
            ("state", nonce),
            ("codeChallenge", pkce.get(c"codeChallenge")?),
        ],
    )?;
    let flow = fields(
        p,
        &[
            ("manager", p),
            ("id", id),
            ("pkce", pkce),
            ("state", nonce),
            ("params", params),
        ],
    )?;
    if !codex(p)? {
        flow.set(c"oauthUrl", call(oauth, c"buildAuthorizeUrl", &[params])?)?;
        return start(flow, p.get(c"listener")?.call_plain(&[obj(p)?])?);
    }
    let opening = async_result(p, || p.get(c"listener")?.call_plain(&[obj(p)?]))?;
    let begun = then(opening, flow, |flow, a| start(flow, a[0]))?;
    recover(begun, flow, |flow, a| {
        let listener = flow.get(c"listener")?;
        if listener.truthy()? {
            call(listener, c"cancel", &[])?;
        }
        fail(flow, a[0], "login_listener_failed")
    })
}
pub(super) fn respond<'a>(
    p: L<'a>,
    id: L<'a>,
    pid: L<'a>,
    res: L<'a>,
    create: bool,
) -> Result<L<'a>> {
    let ctx = fields(
        p,
        &[
            ("id", id),
            ("pid", pid),
            ("res", res),
            ("create", flag(p, create)?),
        ],
    )?;
    let value = begin(p, id)?;
    if codex(p)? {
        then(value, ctx, render)
    } else {
        render(ctx, &mut [value])
    }
}
fn render<'a>(ctx: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let login = a[0];
    let create = ctx.get(c"create")?.is_true()?;
    let good = login.get(c"ok")?.truthy()?;
    let out = fields(
        ctx,
        &[
            ("ok", flag(ctx, create || good)?),
            ("accountId", ctx.get(c"id")?),
        ],
    )?;
    if create {
        out.set(c"providerId", ctx.get(c"pid")?)?;
    }
    out.set(
        c"oauthUrl",
        if good {
            login.get(c"oauthUrl")?
        } else {
            null(ctx)?
        },
    )?;
    out.set(c"reused", flag(ctx, login.get(c"reused")?.is_true()?)?)?;
    if !good {
        out.set(
            if create { c"loginError" } else { c"error" },
            fallback(login.get(c"error")?, "login unavailable".into())?,
        )?;
    }
    send(
        ctx.get(c"res")?,
        if create {
            Some(201)
        } else if good {
            None
        } else {
            Some(502)
        },
        out,
    )
}
pub(super) fn relogin<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let run = || {
        let id = req_id(a[0])?;
        if by_id(rows(p)?, id)?.nullish()? {
            return not_found(a[1]);
        }
        respond(p, id, null(p)?, a[1], false)
    };
    if codex(p)? {
        async_result(p, run)
    } else {
        run()
    }
}
pub(super) fn callback<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let id = req_id(a[0])?;
    let res = a[1];
    if by_id(rows(p)?, id)?.nullish()? {
        return not_found(res);
    }
    let out = ok(p)?;
    out.set(c"accountId", id)?;
    if status(p, id)?.get(c"state")?.is_string("complete")? {
        out.set(c"state", text(p, "complete")?)?;
        out.set(c"accepted", flag(p, false)?)?;
        return send(res, None, out);
    }
    let flow = p.get(c"pending")?;
    if !flow.truthy()? || !flow.get(c"id")?.equals(id)? {
        return error(res, 409, "没有等待中的登录，请先点「重新登录」", true);
    }
    let listener = flow.get(c"listener")?;
    if !callable(listener.get(c"submit")?)? {
        return error(res, 501, "当前登录方式不支持粘贴回调", true);
    }
    let body = a[0].get(c"body")?;
    let mut raw = body.optional(c"callback")?;
    if raw.nullish()? {
        raw = body.optional(c"url")?;
    }
    if raw.nullish()? {
        raw = body.optional(c"code")?;
    }
    if raw.kind()? != sys::ValueType::napi_string || !call(raw, c"trim", &[])?.truthy()? {
        return error(
            res,
            400,
            "请粘贴浏览器地址栏里的完整链接，或授权码 code#state",
            true,
        );
    }
    if let Err(e) = call(
        listener,
        c"submit",
        &[raw, fields(p, &[("expectedState", flow.get(c"state")?)])?],
    ) {
        let message = caught_value(p, e)?.get(c"message")?;
        return send(
            res,
            Some(400),
            fields(p, &[("ok", flag(p, false)?), ("error", message)])?,
        );
    }
    notify(
        p,
        c"info",
        "login_callback_pasted",
        fields(p, &[("accountId", id)])?,
    )?;
    out.set(c"accepted", flag(p, true)?)?;
    send(res, None, out)
}
