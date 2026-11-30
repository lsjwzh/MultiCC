use super::*;

fn revoke<'a>(owner: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    if !owner.get(c"revoked")?.truthy()? {
        owner.set(c"revoked", flag(owner, true)?)?;
        let runtime = owner.get(c"host")?.get(c"runtime")?;
        if !runtime.nullish()? {
            call(runtime, c"revoke", &[owner.get(c"token")?])?;
        }
    }
    undef(owner)
}
fn issue<'a>(host: L<'a>, args: L<'a>) -> Result<L<'a>> {
    let runtime = host.get(c"runtime")?;
    if !runtime.truthy()? {
        return Err(error_value(host, "router tool runtime is not configured")?.throw_error());
    }
    let ctx = pick(args, &[c"sessionId", c"turnId", c"baseUrl"])?;
    for (key, default) in [
        (c"requestId", text(host, "")?),
        (c"originDispatchId", null(host)?),
        (c"userText", text(host, "")?),
        (c"taskId", null(host)?),
        (c"taskStart", flag(host, false)?),
        (c"taskSource", null(host)?),
        (c"dynamic", flag(host, false)?),
    ] {
        ctx.set(key, with_default(args.get(key)?, default)?)?;
    }
    let token = call(runtime, c"issueContext", &[ctx])?;
    let owner = fields(
        host,
        &[
            ("host", host),
            ("token", token),
            ("revoked", flag(host, false)?),
        ],
    )?;
    let revoke_fn = function(owner, "revoke", 0, 0, revoke)?;
    let id = ctx.get(c"sessionId")?;
    let env = fields(
        host,
        &[
            ("MULTICC_SESSION_ID", id),
            (
                "MULTICC_DETACHED_CLIENT",
                root(host)?.get(c"detachedClient")?,
            ),
            ("MULTICC_BASE_URL", ctx.get(c"baseUrl")?),
            ("MULTICC_TURN_ID", ctx.get(c"turnId")?),
            (
                "MULTICC_ORIGIN_DISPATCH_ID",
                or(ctx.get(c"originDispatchId")?, text(host, "")?)?,
            ),
            ("MULTICC_ROUTER_CAPABILITY", token),
            ("MULTICC_IMAGE_BRIDGE", marker(host, id)?),
        ],
    )?
    .freeze()?;
    fields(
        host,
        &[
            ("env", env),
            (
                "expiresAt",
                call(runtime, c"capabilityExpiresAt", &[token])?,
            ),
            ("revoke", revoke_fn),
            (
                "bind",
                function(revoke_fn, "bind", 1, 1, |f, a| {
                    call(a[0], c"once", &[text(f, "error")?, f])?;
                    call(a[0], c"once", &[text(f, "close")?, f])?;
                    undef(f)
                })?,
            ),
        ],
    )?
    .freeze()
}
pub(super) fn context<'a>(host: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    issue(host, default_object(a[0])?)
}
pub(super) fn release<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let holder = a[0];
    let cap = holder.optional(c"_routerToolProcess")?;
    if callable(cap.optional(c"revoke")?)? {
        call(cap, c"revoke", &[])?;
    }
    if holder.truthy()? {
        holder.assign(c"_routerToolProcess", null(p)?)?;
    }
    undef(p)
}
fn overlay<'a>(p: L<'a>, env: L<'a>, cap: L<'a>) -> Result<()> {
    call(
        p.global()?.get(c"Object")?,
        c"assign",
        &[env, cap.get(c"env")?],
    )?;
    Ok(())
}
pub(super) fn refresh<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    release(p, &mut [a[0]])?;
    let ctx = spread(a[2])?;
    ctx.set(c"dynamic", flag(p, true)?)?;
    let cap = issue(p, ctx)?;
    overlay(p, a[1], cap)?;
    a[0].assign(c"_routerToolProcess", cap)?;
    undef(p)
}
fn mcp<'a>(p: L<'a>, env: L<'a>, cli: L<'a>, cwd: L<'a>) -> Result<()> {
    root(p)?.get(c"applyMcp")?.call_plain(&[
        env,
        cli,
        p.get(c"node")?,
        p.get(c"script")?,
        fields(p, &[("cwd", cwd)])?,
    ])?;
    Ok(())
}
pub(super) fn prepare<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    a[0].assign(
        c"MULTICC_IMAGE_BRIDGE",
        marker(p, a[0].get(c"MULTICC_SESSION_ID")?)?,
    )?;
    mcp(p, a[0], a[1], a[2])?;
    undef(p)
}
pub(super) fn spawn<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let spec = default_object(a[0])?;
    let ctx = pick(
        spec,
        &[
            c"sessionId",
            c"turnId",
            c"requestId",
            c"originDispatchId",
            c"userText",
            c"taskId",
            c"taskStart",
            c"taskSource",
            c"baseUrl",
        ],
    )?;
    let cap = issue(p, ctx)?;
    let env = spec.get(c"env")?;
    overlay(p, env, cap)?;
    let cwd = spec.get(c"cwd")?;
    mcp(p, env, spec.get(c"cli")?, cwd)?;
    let audit_ctx = pick(spec, &[c"sessionId", c"turnId", c"taskId"])?;
    audit_ctx.set(c"source", text(p, "cli_spawn")?)?;
    root(p)?.get(c"overlay")?.call_plain(&[env, audit_ctx])?;
    let child = (|| {
        let opts = fields(
            p,
            &[("cwd", cwd), ("env", env), ("windowsHide", flag(p, true)?)],
        )?;
        opts.spread_from(root(p)?.get(c"detachedSpawn")?.call_plain(&[])?)?;
        opts.set(c"stdio", strings(p, &["ignore", "pipe", "pipe"])?)?;
        spec.get(c"spawn")?
            .call_plain(&[spec.get(c"command")?, spec.get(c"args")?, opts])
    })();
    match child {
        Ok(child) => {
            call(cap, c"bind", &[child])?;
            Ok(child)
        }
        Err(err) => {
            let reason = caught_value(p, err)?;
            call(cap, c"revoke", &[])?;
            Err(reason.throw_error())
        }
    }
}
