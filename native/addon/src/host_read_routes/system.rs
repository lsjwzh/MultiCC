use super::*;

fn remote<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let opts = fields(
        s,
        &[
            ("timeout", num(s, 15000.)?),
            ("kind", text(s, "version-check")?),
        ],
    )?;
    let pending = async_result(s, || {
        s.get(c"gitRun")?
            .call_plain(&[s.get(c"rootDir")?, s.get(c"args")?, opts])
    })?;
    let res = a[0];
    call(
        pending,
        c"then",
        &[
            function(res, "success", 1, 1, |r, a| {
                send(
                    r,
                    None,
                    fields(
                        r,
                        &[
                            ("ok", flag(r, true)?),
                            ("output", string(or(a[0], text(r, "")?)?)?),
                        ],
                    )?,
                )
            })?,
            function(res, "failure", 0, 0, |r, _| {
                send(r, None, fields(r, &[("ok", flag(r, false)?)])?)
            })?,
        ],
    )
}
pub(super) fn mount<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let app = a[0];
    assert_post(app, "system")?;
    let o = default_object(a[1])?;
    for k in [c"fs", c"path", c"rootDir"] {
        if !o.get(k)?.truthy()? {
            return Err(p.type_error("[system-host] fs, path and rootDir are required"));
        }
    }
    for k in [c"networkInterfaces", c"getPort", c"authRequired", c"gitRun"] {
        if !callable(o.get(k)?)? {
            return Err(p.type_error(&format!(
                "[system-host] {} must be a function",
                k.to_string_lossy()
            )));
        }
    }
    let version = o
        .catch(|| {
            let path = call(
                o.get(c"path")?,
                c"join",
                &[o.get(c"rootDir")?, text(o, "package.json")?],
            )?;
            or(
                parse(call(
                    o.get(c"fs")?,
                    c"readFileSync",
                    &[path, text(o, "utf8")?],
                )?)?
                .get(c"version")?,
                text(o, "0.0.0")?,
            )
        })?
        .unwrap_or(null(p)?);
    let facts = pick(
        o,
        &[
            c"networkInterfaces",
            c"getPort",
            c"getBindHost",
            c"bindHost",
            c"authRequired",
        ],
    )?;
    facts.set(
        c"now",
        default_function(p, o.get(c"now")?, p.global()?.get(c"Date")?.get(c"now")?)?,
    )?;
    facts.set(
        c"uptimeSeconds",
        default_function(p, o.get(c"uptimeSeconds")?, p.get(c"uptime")?)?,
    )?;
    let s = fields(
        p,
        &[
            ("ports", p),
            ("facts", facts),
            ("version", version),
            ("gitRun", o.get(c"gitRun")?),
            ("rootDir", o.get(c"rootDir")?),
            (
                "args",
                strings(
                    p,
                    &[
                        "ls-remote",
                        "--tags",
                        "https://github.com/lsjwzh/MultiCC.git",
                        "refs/tags/v*",
                    ],
                )?,
            ),
        ],
    )?;
    s.set(
        c"readFacts",
        function(s, "facts", 0, 0, |s, _| {
            call(
                native(s)?,
                c"systemHostFacts",
                &[s.get(c"facts")?, s.get(c"version")?],
            )
        })?,
    )?;
    s.set(c"remote", function(s, "lsRemote", 1, 1, remote)?)?;
    let h = function(s, "systemHost", 2, 2, |s, a| {
        async_result(s, || {
            call(
                native(s)?,
                c"systemHostOperation",
                &[
                    object_body(a[0])?,
                    a[1],
                    s.get(c"readFacts")?,
                    s.get(c"remote")?,
                    root(s)?.get(c"trace")?,
                ],
            )
        })
    })?;
    register(app, SYSTEM, or(o.get(c"isLocal")?, p.get(c"isLocal")?)?, h)
}
pub(super) fn relay<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let app = a[0];
    let o = a[1];
    let local = with_default(o.get(c"isLocal")?, p.get(c"isLocal")?)?;
    let s = fields(
        p,
        &[
            ("ports", p),
            ("app", app),
            ("auth", o.get(c"authRuntime")?),
            ("catalog", o.get(c"modelCatalogRuntime")?),
        ],
    )?;
    let h = function(s, "providerRelay", 2, 2, |s, a| {
        let res = a[1];
        let body = or(a[0].get(c"body")?, obj(s)?)?;
        let respond = function(res, "respond", 2, 2, |res, a| {
            let ctx = fields(res, &[("res", res), ("json", a[0])])?;
            then(a[1], ctx, |ctx, a| {
                ctx.get(c"json")?.call(ctx.get(c"res")?, &[a[0]])
            })
        })?;
        let work = async_result(s, || {
            call(
                native(s)?,
                c"relayHostOperation",
                &[
                    s.get(c"app")?,
                    body,
                    s.get(c"auth")?,
                    s.get(c"catalog")?,
                    respond,
                    res,
                ],
            )
        })?;
        recover(work, res, |res, _| {
            error(res, 500, "host operation failed", false)
        })
    })?;
    register(app, RELAY, local, h)
}
