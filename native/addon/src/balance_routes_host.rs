use crate::event_push_ports::util::*;
use crate::host_read_routes::object_body;
use napi_derive::napi;
const PATH: &str = "/api/__host/provider-balance";
fn success<'a>(p: L<'a>, pairs: &[(&str, L<'a>)]) -> Result<L<'a>> {
    let out = fields(p, &[("ok", flag(p, true)?)])?;
    for (key, v) in pairs {
        out.set_key(text(p, key)?, *v)?;
    }
    Ok(out)
}
fn as_text(v: L<'_>) -> Result<L<'_>> {
    if v.kind()? == sys::ValueType::napi_string {
        Ok(v)
    } else {
        text(v, "")
    }
}
fn credentials<'a>(p: L<'a>, target: L<'a>) -> Result<L<'a>> {
    let strategy = target.get(c"strategy")?;
    let ports = root(p)?;
    if strategy.is_string("codex-oauth-usage")? {
        return call(ports, c"codexAuth", &[target.get(c"authFile")?]);
    }
    if !strategy.is_string("claude-oauth-usage")? {
        return null(p);
    }
    let id = target.get(c"officialAccountId")?;
    if id.truthy()? {
        return then(call(ports, c"peek", &[id])?, p, |p, a| {
            let token = a[0].optional(c"token")?;
            if !token.truthy()? {
                return Err(error_value(
                    p,
                    &format!(
                        "Claude quota credential unavailable: {}",
                        s(fallback(a[0].optional(c"reason")?, "missing".into())?)?
                    ),
                )?
                .throw_error());
            }
            fields(p, &[("accessToken", token)])
        });
    }
    then(call(ports, c"cliAuth", &[])?, p, |p, a| {
        let v = a[0];
        let expiry = v.optional(c"expiresAt")?;
        if !v.optional(c"ok")?.truthy()?
            || !v.get(c"accessToken")?.truthy()?
            || (!expiry.nullish()? && expiry.number()? <= date_now(p)?.number()?)
        {
            return Err(
                error_value(p, "Claude quota CLI credential unavailable or expired")?.throw_error(),
            );
        }
        pick(v, &[c"accessToken"])
    })
}
fn handle<'a>(p: L<'a>, body: L<'a>) -> Result<L<'a>> {
    let deps = p.get(c"deps")?;
    let ports = root(p)?;
    let op = body.get(c"op")?;
    let ty = as_text(body.get(c"appType")?)?;
    let id = as_text(body.get(c"id")?)?;
    if op.is_string("list")? {
        let list = call(deps, c"listProviders", &[])?;
        let out = array(p)?;
        for i in 0..length(list)? {
            let row = list.element(i)?;
            let item = pick(row, &[c"appType", c"id"])?;
            item.set(c"name", fallback(row.get(c"name")?, "".into())?)?;
            push(out, item)?;
        }
        return success(p, &[("providers", out)]);
    }
    if op.is_string("credentials")? {
        return then(
            credentials(p, or(body.get(c"target")?, obj(p)?)?)?,
            p,
            |p, a| success(p, &[("auth", a[0])]),
        );
    }
    if op.is_string("refreshCodexAuth")? {
        let file = fallback(body.optional(c"target")?.optional(c"authFile")?, V::Null)?;
        return then(
            call(ports, c"refresh", &[fields(p, &[("authFile", file)])?])?,
            p,
            |p, a| success(p, &[("refreshed", a[0])]),
        );
    }
    let ctx = fields(p, &[("ports", ports), ("now", body.get(c"now")?)])?;
    if op.is_string("record")? {
        let record = deps.get(c"onResult")?;
        let entry = if record.nullish()? {
            undef(p)?
        } else {
            record.call(deps, &[ty, id, body.get(c"result")?])?
        };
        return then(entry, ctx, |ctx, a| {
            success(
                ctx,
                &[(
                    "snapshot",
                    call(root(ctx)?, c"snapshot", &[a[0], ctx.get(c"now")?])?,
                )],
            )
        });
    }
    let provider = call(deps, c"getProvider", &[ty, id])?;
    if !provider.truthy()? {
        return success(p, &[("found", flag(p, false)?)]);
    }
    if op.is_string("cached")? {
        let cached = deps.get(c"lookupCached")?;
        let entry = if cached.nullish()? {
            undef(p)?
        } else {
            cached.call(deps, &[provider.get(c"appType")?, id])?
        };
        return then(entry, ctx, |ctx, a| {
            let entry = fallback(a[0], V::Null)?;
            success(
                ctx,
                &[
                    ("found", flag(ctx, true)?),
                    ("entry", entry),
                    (
                        "snapshot",
                        call(root(ctx)?, c"snapshot", &[entry, ctx.get(c"now")?])?,
                    ),
                ],
            )
        });
    }
    if op.is_string("virtualMember")? {
        let v = ports.get(c"virtualProvider")?;
        let asynchronous =
            deps.get(c"lookupCached")?.truthy()? && deps.get(c"asyncLimitCache")?.is_true()?;
        ctx.set(c"virtual", v)?;
        ctx.set(c"provider", provider)?;
        ctx.set(c"async", flag(p, asynchronous)?)?;
        return then(
            call(
                v,
                if asynchronous {
                    c"refreshAsync"
                } else {
                    c"refresh"
                },
                &[provider],
            )?,
            ctx,
            |ctx, _| {
                let resolved = invoke(
                    ctx.get(c"virtual")?,
                    if ctx.get(c"async")?.is_true()? {
                        c"resolveAsync"
                    } else {
                        c"resolve"
                    },
                    &[ctx.get(c"provider")?],
                )?;
                let projected = then(resolved, ctx, |ctx, a| {
                    success(ctx, &[("member", pick(a[0], &[c"appType", c"id"])?)])
                })?;
                recover(projected, ctx, |ctx, a| {
                    if !a[0]
                        .get(c"code")?
                        .is_string("VIRTUAL_NO_AVAILABLE_MEMBER")?
                    {
                        return Err(a[0].throw_error());
                    }
                    success(ctx, &[("member", null(ctx)?)])
                })
            },
        );
    }
    if op.is_string("facts")? {
        let dto = pick(provider, &[c"appType", c"id"])?;
        let virtual_ = provider.get(c"virtual")?.truthy()?;
        dto.set(c"virtual", flag(p, virtual_)?)?;
        dto.set(
            c"egressBinding",
            fallback(provider.get(c"egressBinding")?, V::Null)?,
        )?;
        dto.set(
            c"egressIpAllowlist",
            or(provider.get(c"egressIpAllowlist")?, array(p)?)?,
        )?;
        return success(
            p,
            &[
                ("found", flag(p, true)?),
                ("provider", dto),
                (
                    "target",
                    if virtual_ {
                        null(p)?
                    } else {
                        call(deps, c"getProviderLimitTarget", &[ty, id])?
                    },
                ),
                ("egress", call(ports, c"checkEgress", &[provider])?),
            ],
        );
    }
    null(p)
}
fn host<'a>(p: L<'a>, app: L<'a>, opts: L<'a>) -> Result<L<'a>> {
    let mounts = p.get(c"mounts")?;
    let existing = get(mounts, app)?;
    if existing.truthy()? {
        call(p.global()?.get(c"Object")?, c"assign", &[existing, opts])?;
        return undef(p);
    }
    let deps = spread(opts)?;
    put(mounts, app, deps)?;
    let state = fields(p, &[("ports", root(p)?), ("deps", deps)])?;
    let handler = function(state, "balanceHost", 2, 2, |p, a| {
        let local = or(p.get(c"deps")?.get(c"isLocal")?, root(p)?.get(c"isLocal")?)?;
        if !local.call_plain(&[a[0]])?.truthy()? {
            return error(a[1], 404, "not found", false);
        }
        let res = a[1];
        let job = async_result(p, || handle(p, object_body(a[0])?))?;
        let ctx = fields(p, &[("res", res), ("ports", root(p)?)])?;
        call(
            job,
            c"then",
            &[
                function(res, "respond", 1, 1, |res, a| {
                    if a[0].equals(null(res)?)? {
                        error(res, 400, "unknown host operation", false)
                    } else {
                        send(res, None, a[0])
                    }
                })?,
                function(ctx, "refused", 1, 1, |ctx, a| {
                    let detail = call(
                        root(ctx)?,
                        c"sanitize",
                        &[
                            a[0].optional(c"message")?,
                            text(ctx, "provider balance host failed")?,
                        ],
                    )?;
                    send(
                        ctx.get(c"res")?,
                        None,
                        fields(ctx, &[("ok", flag(ctx, false)?), ("detail", detail)])?,
                    )
                })?,
            ],
        )
    })?;
    call(app, c"post", &[text(p, PATH)?, handler])?;
    undef(p)
}
fn request<'a>(ctx: L<'a>, path: L<'a>) -> Result<L<'a>> {
    async_result(ctx, || {
        let ports = root(ctx)?;
        let url = call(ports, c"url", &[ctx.get(c"opts")?, path])?;
        let signal = call(
            ctx.global()?.get(c"AbortSignal")?,
            c"timeout",
            &[num(ctx, 60_000.)?],
        )?;
        then(
            call(
                ports,
                c"outboundFetch",
                &[url, fields(ctx, &[("signal", signal)])?],
            )?,
            ctx,
            |_, a| call(a[0], c"json", &[]),
        )
    })
}
fn runtime<'a>(p: L<'a>, opts: L<'a>) -> Result<L<'a>> {
    let ctx = fields(p, &[("ports", root(p)?), ("opts", default_object(opts)?)])?;
    let refresh = function(ctx, "refreshOne", 2, 2, |ctx, a| {
        let path = call(root(ctx)?, c"path", &[a[0], a[1], flag(ctx, false)?])?;
        recover(request(ctx, path)?, ctx, |p, _| null(p))
    })?;
    let out = fields(p, &[("queryOne", refresh), ("refreshOne", refresh)])?;
    out.set(
        c"queryAll",
        function(ctx, "queryAll", 0, 0, |ctx, _| {
            request(ctx, text(ctx, "/api/providers/balances")?)
        })?,
    )?;
    out.set(
        c"readCached",
        function(ctx, "readCached", 2, 2, |ctx, a| {
            request(
                ctx,
                call(root(ctx)?, c"path", &[a[0], a[1], flag(ctx, true)?])?,
            )
        })?,
    )?;
    out.freeze()
}
#[napi]
pub fn balance_routes_host_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let ports = L::new(&env, ports);
    let p = fields(
        ports,
        &[
            ("ports", ports),
            ("mounts", ports.global()?.get(c"WeakMap")?.construct(&[])?),
        ],
    )?;
    let api = defaulted_methods(
        p,
        &[
            ("mountProviderBalanceHost", 2, 2, |p, a| host(p, a[0], a[1])),
            ("createProviderBalanceRuntime", 0, 1, |p, a| {
                runtime(p, a[0])
            }),
            ("mountProviderBalanceRoutes", 1, 2, |p, a| {
                let opts = default_object(a[1])?;
                host(p, a[0], opts)?;
                let existing = opts.get(c"runtime")?;
                if existing.truthy()? {
                    Ok(existing)
                } else {
                    runtime(p, opts)
                }
            }),
        ],
    )?;
    api.set(
        c"mountProviderRelayQuotaRoutes",
        api.get(c"mountProviderBalanceRoutes")?,
    )?;
    api.set(c"HOST_PATH", text(p, PATH)?)?;
    Ok(api.raw())
}
