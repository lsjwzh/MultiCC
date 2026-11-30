use super::*;
pub(super) fn quota(ctx: L<'_>) -> Result<L<'_>> {
    let b = body(ctx)?;
    let d = deps(ctx)?;
    let session = as_text(b.get(c"session")?)?;
    ctx.set(c"session", session)?;
    ctx.set(c"failed", flag(ctx, false)?)?;
    let force = b.get(c"force")?.is_true()?;
    let read = || {
        let key = call(d, c"claudeUsageKey", &[session])?;
        call(
            d,
            if force {
                c"enqueueClaudeUsage"
            } else {
                c"readClaudeUsage"
            },
            &[key],
        )
    };
    if force {
        let job = async_result(ctx, read)?;
        return call(
            job,
            c"then",
            &[
                function(ctx, "render", 1, 1, |ctx, a| render(ctx, a[0]))?,
                function(ctx, "unavailable", 1, 1, |ctx, _| {
                    ctx.set(c"failed", flag(ctx, true)?)?;
                    render(ctx, null(ctx)?)
                })?,
            ],
        );
    }
    let entry = match ctx.catch(read)? {
        Some(v) => v,
        None => {
            ctx.set(c"failed", flag(ctx, true)?)?;
            null(ctx)?
        }
    };
    render(ctx, entry)
}
fn render<'a>(ctx: L<'a>, entry: L<'a>) -> Result<L<'a>> {
    let d = deps(ctx)?;
    let session = ctx.get(c"session")?;
    let at = clock(ctx)?;
    let mut usage = undef(ctx)?;
    let mut live = null(ctx)?;
    let success = ctx.catch(|| -> Result<()> {
        let key = call(d, c"claudeUsageKey", &[session])?;
        let current = call(d, c"readClaudeUsage", &[key])?;
        if current.truthy()? {
            usage = current.get(c"result")?;
        }
        live = call(d, c"readClaudeLive", &[session, at])?;
        Ok(())
    })?;
    fields(
        ctx,
        &[
            (
                "threw",
                flag(ctx, success.is_none() || ctx.get(c"failed")?.is_true()?)?,
            ),
            ("entry", or(entry, null(ctx)?)?),
            (
                "result",
                if entry.truthy()? {
                    entry.get(c"result")?
                } else {
                    null(ctx)?
                },
            ),
            ("usage", usage),
            ("live", with_default(live, null(ctx)?)?),
            ("nowMs", at),
        ],
    )
}
