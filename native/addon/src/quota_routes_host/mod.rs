//! Quota fetchers, caches and managed browser handles are injected by the host.
mod claude;
mod vendors;
use crate::event_push_ports::util::*;
use crate::host_read_routes::object_body;
use napi_derive::napi;
const PATH: &str = "/api/__host/quota";
fn as_obj(v: L<'_>) -> Result<L<'_>> {
    if object(v)? && !v.is_array()? {
        Ok(v)
    } else {
        obj(v)
    }
}
fn as_text(v: L<'_>) -> Result<L<'_>> {
    if v.kind()? == sys::ValueType::napi_string {
        Ok(v)
    } else {
        text(v, "")
    }
}
fn deps(ctx: L<'_>) -> Result<L<'_>> {
    ctx.get(c"deps")
}
fn body(ctx: L<'_>) -> Result<L<'_>> {
    ctx.get(c"body")
}
fn unknown(ctx: L<'_>) -> Result<L<'_>> {
    ctx.get(c"unknown")
}
fn clock(ctx: L<'_>) -> Result<L<'_>> {
    let f = deps(ctx)?.get(c"now")?;
    if callable(f)? {
        f.call_plain(&[])
    } else {
        date_now(ctx)
    }
}
fn threw(ctx: L<'_>) -> Result<L<'_>> {
    fields(ctx, &[("threw", flag(ctx, true)?)])
}
fn record<'a>(ctx: L<'a>, payload: L<'a>, result: L<'a>) -> Result<L<'a>> {
    let f = deps(ctx)?.get(c"recordVendor")?;
    if !callable(f)? {
        return Ok(result);
    }
    let job = async_result(ctx, || f.call_plain(&[payload]))?;
    then(recover(job, ctx, |ctx, _| undef(ctx))?, result, constant)
}
fn run(ctx: L<'_>) -> Result<L<'_>> {
    let d = deps(ctx)?;
    let b = body(ctx)?;
    let op = b
        .get(c"op")?
        .string()?
        .map(|v| v.to_string_lossy())
        .unwrap_or_default();
    let price = d.get(c"priceTable")?;
    match op.as_str() {
        "pricing.status" => fields(ctx, &[("status", call(price, c"status", &[])?)]),
        "pricing.lookup" => fields(
            ctx,
            &[
                (
                    "prices",
                    call(price, c"lookupMany", &[or(b.get(c"models")?, array(ctx)?)?])?,
                ),
                ("status", call(price, c"status", &[])?),
            ],
        ),
        "pricing.refresh" => then(
            call(
                price,
                c"refresh",
                &[fields(
                    ctx,
                    &[("force", flag(ctx, b.get(c"force")?.is_true()?)?)],
                )?],
            )?,
            ctx,
            |ctx, a| fields(ctx, &[("status", a[0])]),
        ),
        "pricing.search" => {
            let q = as_text(b.get(c"query")?)?;
            let results = if q.truthy()? {
                call(price, c"search", &[q, pick(b, &[c"limit"])?])?
            } else {
                array(ctx)?
            };
            fields(
                ctx,
                &[
                    ("results", results),
                    ("status", call(price, c"status", &[])?),
                ],
            )
        }
        "qoder.cookies" => fields(
            ctx,
            &[(
                "saved",
                with_default(call(d, c"loadSavedCookies", &[])?, null(ctx)?)?,
            )],
        ),
        "bars.state" | "bars.commit" => {
            let selector = as_obj(b.get(c"selector")?)?;
            let cache = d.get(c"quotaBarCache")?;
            if op == "bars.state" {
                let snapshot = if cache.truthy()? {
                    call(cache, c"snapshotFor", &[selector])?
                } else {
                    fields(
                        ctx,
                        &[
                            ("status", text(ctx, "ok")?),
                            ("bars", obj(ctx)?),
                            ("updatedAt", num(ctx, 0.)?),
                        ],
                    )?
                };
                return fields(ctx, &[("snapshot", snapshot)]);
            }
            if b.get(c"record")?.is_true()? && cache.truthy()? {
                call(
                    cache,
                    c"record",
                    &[b.get(c"kind")?, b.get(c"result")?, b.get(c"bar")?, selector],
                )?;
            }
            fields(
                ctx,
                &[(
                    "cached",
                    if cache.truthy()? {
                        call(cache, c"get", &[b.get(c"kind")?, selector])?
                    } else {
                        null(ctx)?
                    },
                )],
            )
        }
        "claude.quota" => claude::quota(ctx),
        "claude.record" => {
            let f = d.get(c"recordClaude")?;
            if !callable(f)? {
                return obj(ctx);
            }
            let job = async_result(ctx, || {
                f.call_plain(&[b.get(c"session")?, b.get(c"result")?, b.get(c"text")?])
            })?;
            then(recover(job, ctx, |ctx, _| undef(ctx))?, ctx, |ctx, _| {
                obj(ctx)
            })
        }
        "opencode.login" | "qoder.login" | "kimi.login" | "claude.login" | "aliyun.login" => {
            let kind = op.split('.').next().unwrap_or_default();
            let url = d.get(c"loginUrl")?.get_key(text(ctx, kind)?)?;
            then(call(d, c"openLogin", &[url])?, ctx, |ctx, _| obj(ctx))
        }
        "ark.login" | "ark.install" => vendors::ark_command(ctx, &op),
        "bars.fetch" => vendors::quota(ctx, &s(as_text(b.get(c"kind")?)?)?, true),
        "opencode.quota" | "qoder.quota" | "codex.quota" | "ark.quota" | "kimi.quota"
        | "aliyun.quota" => vendors::quota(ctx, op.split('.').next().unwrap_or_default(), false),
        _ => unknown(ctx),
    }
}
fn handle<'a>(p: L<'a>, v: L<'a>) -> Result<L<'a>> {
    async_result(p, || {
        run(fields(
            p,
            &[
                ("deps", deps(p)?),
                ("body", as_obj(v)?),
                ("unknown", unknown(p)?),
            ],
        )?)
    })
}
fn mount<'a>(p: L<'a>, app: L<'a>) -> Result<L<'a>> {
    let f = function(p, "quotaRoute", 2, 2, |p, a| {
        let d = deps(p)?;
        let local = callable_default(d.get(c"isLocal")?, root(p)?.get(c"isLocal")?)?;
        if !local.call_plain(&[a[0]])?.truthy()? {
            return error(a[1], 404, "not found", false);
        }
        let b = object_body(a[0])?;
        let req = fields(p, &[("runtime", p), ("res", a[1]), ("body", b)])?;
        let job = then(undef(p)?, req, |req, _| {
            handle(req.get(c"runtime")?, body(req)?)
        })?;
        let job = call(
            job,
            c"then",
            &[
                function(req, "success", 1, 1, |req, a| {
                    let res = req.get(c"res")?;
                    if a[0].equals(unknown(req.get(c"runtime")?)?)? {
                        return error(res, 400, "unknown host operation", false);
                    }
                    send(
                        res,
                        None,
                        fields(
                            req,
                            &[
                                ("ok", flag(req, true)?),
                                ("value", with_default(a[0], null(req)?)?),
                            ],
                        )?,
                    )
                })?,
                function(req, "refusal", 1, 1, |req, a| {
                    let e = a[0];
                    let out = obj(req)?;
                    for k in [c"code", c"status", c"message"] {
                        let v = if e.truthy()? { e.get(k)? } else { e };
                        if !v.undefined()? && (k != c"message" || e.truthy()?) {
                            out.set(
                                k,
                                if k == c"status" {
                                    num(req, v.explicit_number()?)?
                                } else {
                                    string(v)?
                                },
                            )?;
                        }
                    }
                    send(
                        req.get(c"res")?,
                        None,
                        fields(req, &[("ok", flag(req, false)?), ("error", out)])?,
                    )
                })?,
            ],
        )?;
        recover(job, req, |req, a| {
            let d = deps(req.get(c"runtime")?)?;
            let logger = or(d.get(c"logger")?, req.global()?.get(c"console")?)?;
            if callable(logger.optional(c"error")?)? {
                call(
                    logger,
                    c"error",
                    &[
                        text(req, "[quota-host] operation failed")?,
                        body(req)?.get(c"op")?,
                        a[0],
                    ],
                )?;
            }
            error(req.get(c"res")?, 500, "host operation failed", false)
        })
    })?;
    call(app, c"post", &[text(app, PATH)?, f])?;
    undef(app)
}
fn runtime<'a>(ports: L<'a>, deps: L<'a>) -> Result<L<'a>> {
    let p = fields(
        ports,
        &[
            ("ports", ports),
            ("deps", or(deps, obj(ports)?)?),
            ("unknown", ports.get(c"unknown")?),
        ],
    )?;
    methods(
        p,
        &[
            ("handle", 1, |p, a| handle(p, a[0])),
            ("mount", 1, |p, a| mount(p, a[0])),
        ],
    )
}
#[napi]
pub fn quota_routes_host_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    p.set(
        c"unknown",
        p.global()?
            .get(c"Symbol")?
            .call_plain(&[text(p, "unknown")?])?,
    )?;
    let api = defaulted_methods(
        p,
        &[
            ("createQuotaRuntime", 1, 1, |p, a| runtime(p, a[0])),
            ("mountQuotaHostRoute", 1, 2, |p, a| {
                let base = call(p, c"defaultDeps", &[])?;
                let options = default_object(a[1])?;
                let d = merged(p, &[base, options])?;
                d.set(
                    c"loginUrl",
                    merged(p, &[base.get(c"loginUrl")?, options.get(c"loginUrl")?])?,
                )?;
                call(runtime(p, d)?, c"mount", &[a[0]])
            }),
        ],
    )?;
    api.set(c"defaultDeps", p.get(c"defaultDeps")?)?;
    api.set(c"HOST_PATH", text(p, PATH)?)?;
    Ok(api.raw())
}
