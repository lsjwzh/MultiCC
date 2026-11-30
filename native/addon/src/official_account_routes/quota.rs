use super::*;

pub(super) fn route<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(p, || {
        let id = req_id(a[0])?;
        let res = a[1];
        if by_id(rows(p)?, id)?.nullish()? {
            return send(
                res,
                Some(404),
                fields(
                    p,
                    &[
                        ("status", text(p, "no_auth")?),
                        ("error", text(p, "账号不存在")?),
                    ],
                )?,
            );
        }
        let ctx = fields(p, &[("manager", p), ("res", res), ("id", id)])?;
        then(
            call(deps(p)?.get(c"credentials")?, c"peekAccountToken", &[id])?,
            ctx,
            fetch,
        )
    })
}
fn fetch<'a>(ctx: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let p = ctx.get(c"manager")?;
    let cred = a[0];
    let token = cred.get(c"token")?;
    let res = ctx.get(c"res")?;
    if !token.truthy()? {
        let reason = cred.get(c"reason")?;
        let status = if reason.is_string("credential_unreadable")?
            || reason.is_string("access_token_missing")?
        {
            401
        } else {
            503
        };
        return send(
            res,
            Some(status),
            fields(
                p,
                &[
                    ("status", text(p, "no_auth")?),
                    ("error", cat(p, &[text(p, "账号凭证不可用：")?, reason])?),
                ],
            )?,
        );
    }
    let job = invoke(p.get(c"oauth")?, c"fetchUsage", &[p.get(c"fetch")?, token])?;
    let job = then(job, ctx, |ctx, a| {
        let p = ctx.get(c"manager")?;
        let usage = a[0];
        ctx.set(c"usage", usage)?;
        let record = deps(p)?.get(c"recordUsage")?;
        if callable(record)? {
            let recorded = async_result(ctx, || {
                record.call_plain(&[provider_id(p, ctx.get(c"id")?)?, usage])
            })?;
            return then(recover(recorded, ctx, |ctx, _| undef(ctx))?, ctx, success);
        }
        success(ctx, &mut [])
    })?;
    recover(job, ctx, |ctx, a| {
        let err = a[0];
        let revoked = err.optional(c"status")?.equals(num(ctx, 401.)?)?;
        let message = err.get(c"message")?;
        send(
            ctx.get(c"res")?,
            Some(if revoked { 401 } else { 502 }),
            fields(
                ctx,
                &[
                    (
                        "status",
                        text(ctx, if revoked { "no_auth" } else { "unavailable" })?,
                    ),
                    (
                        "error",
                        if revoked {
                            cat(ctx, &[text(ctx, "账号凭证已失效，请重新登录：")?, message])?
                        } else {
                            message
                        },
                    ),
                ],
            )?,
        )
    })
}
fn success<'a>(ctx: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    send(
        ctx.get(c"res")?,
        None,
        fields(
            ctx,
            &[
                ("status", text(ctx, "ok")?),
                ("fetchedAt", date_now(ctx)?),
                ("usage", ctx.get(c"usage")?),
            ],
        )?,
    )
}
