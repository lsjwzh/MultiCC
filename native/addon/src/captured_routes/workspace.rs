use super::*;

pub(super) fn overview<'a>(ports: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    let compare = function(ports, "compareAuditTime", 2, 2, |_, rows| {
        call(
            string(rows[1].get(c"at")?)?,
            c"localeCompare",
            &[string(rows[0].get(c"at")?)?],
        )
    })?;
    call(
        ports.get(c"addon")?,
        c"workspaceOverview",
        &[args[0], compare],
    )
}

fn overview_route<'a>(ctx: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    let res = args[1];
    let result =
        overview(root(ctx)?, &mut [ctx.get(c"deps")?]).and_then(|value| send(res, None, value));
    if let Err(err) = result {
        let reason = caught_value(ctx, err)?;
        send(
            res,
            Some(500),
            fields(
                res,
                &[(
                    "error",
                    or(reason.optional(c"message")?, text(res, "overview failed")?)?,
                )],
            )?,
        )?;
    }
    undef(res)
}

fn sweep<'a>(ctx: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(ctx, || {
        let deps = ctx.get(c"deps")?;
        let runtime = call(deps, c"getHibernation", &[])?;
        if !runtime.truthy()? {
            return error(args[1], 503, "hibernation runtime not ready", false);
        }
        let frame = fields(ctx, &[("res", args[1]), ("req", args[0]), ("deps", deps)])?;
        let work = then(invoke(runtime, c"sweep", &[])?, frame, |f, a| {
            let second = copy(f, &[("sweep", a[0])])?;
            let orphans = if f
                .get(c"req")?
                .optional(c"query")?
                .optional(c"orphans")?
                .is_string("1")?
            {
                let scanner = call(f.get(c"deps")?, c"getOrphanScanner", &[])?;
                if scanner.nullish()? {
                    null(f)?
                } else {
                    call(scanner, c"scan", &[])?
                }
            } else {
                null(f)?
            };
            then(orphans, second, |f, a| {
                send(
                    f.get(c"res")?,
                    None,
                    fields(
                        f,
                        &[
                            ("ok", flag(f, true)?),
                            ("sweep", f.get(c"sweep")?),
                            ("orphans", or(a[0], null(f)?)?),
                        ],
                    )?,
                )?;
                undef(f)
            })
        })?;
        recover(work, frame, |f, a| {
            send(
                f.get(c"res")?,
                Some(500),
                fields(
                    f,
                    &[
                        ("ok", flag(f, false)?),
                        (
                            "error",
                            or(a[0].optional(c"message")?, text(f, "sweep failed")?)?,
                        ),
                    ],
                )?,
            )?;
            undef(f)
        })
    })
}

pub(super) fn mount<'a>(ports: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    let app = args[0];
    let deps = args[1];
    if !callable(app.optional(c"get")?)? {
        return Err(ports.type_error("Express app is required"));
    }
    for key in [c"getHibernation", c"getOrphanScanner"] {
        if !callable(deps.optional(key)?)? {
            return Err(ports.type_error(&format!(
                "workspace route dependency missing: {}",
                key.to_string_lossy()
            )));
        }
    }
    let map = ports.global()?.get(c"Map")?;
    for key in [c"records", c"directories"] {
        let v = deps.get(key)?;
        if !object(v)? || !v.instance_of(map)? {
            return Err(ports.type_error("workspace routes require record and directory maps"));
        }
    }
    let ctx = fields(ports, &[("ports", ports), ("deps", deps)])?;
    call(
        app,
        c"get",
        &[
            text(ports, "/api/workspaces/overview")?,
            function(ctx, "overviewHandler", 2, 2, overview_route)?,
        ],
    )?;
    call(
        app,
        c"post",
        &[
            text(ports, "/api/workspaces/sweep")?,
            function(ctx, "sweepHandler", 2, 2, sweep)?,
        ],
    )?;
    undef(ports)
}
