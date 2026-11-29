//! Request policy for the Node HTTP adapter to the native CPR transport.
mod candidate;
mod observation;
use crate::event_push_ports::util::*;
use napi_derive::napi;

fn opt(p: L<'_>) -> Result<L<'_>> {
    p.get(c"options")
}
fn native(p: L<'_>) -> Result<L<'_>> {
    p.get(c"native")
}
fn route(p: L<'_>) -> Result<L<'_>> {
    p.get(c"route")
}
fn claude(p: L<'_>) -> Result<bool> {
    eq(p.get(c"protocol")?, "claude")
}
fn safe<'a>(p: L<'a>, callback: L<'a>, args: &[L<'a>]) -> Result<()> {
    if !callback.nullish()? {
        p.catch(|| callback.call_plain(args))?;
    }
    Ok(())
}
fn freeze(v: L<'_>) -> Result<L<'_>> {
    call(v.global()?.get(c"Object")?, c"freeze", &[v])
}
fn status_error<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let err = a[0];
    err.assign(c"safeCprMessage", err.get(c"message")?)?;
    err.assign(c"statusCode", num(p, 400.)?)?;
    Err(err.throw_error())
}
fn kernel<'a>(p: L<'a>, name: &std::ffi::CStr, input: L<'a>) -> Result<L<'a>> {
    let result = async_result(p, || call(native(p)?, name, &[stringify(input)?]))?;
    recover(then(result, p, |_, a| parse(a[0]))?, p, status_error)
}
fn authorize<'a>(p: L<'a>, r: L<'a>, req: L<'a>, credentials: L<'a>) -> Result<L<'a>> {
    p.set(c"route", r)?;
    let facts = pick(
        r,
        &[c"providerId", c"sessionId", c"agentRole", c"routeName"],
    )?;
    facts.set(c"cli", p.get(c"protocol")?)?;
    facts.set(c"roleKind", r.get(c"role")?)?;
    let file = credentials.get(c"dataFile")?;
    let required = opt(p)?.get(c"requireHopCredential")?;
    if file.truthy()? {
        let input = fields(
            p,
            &[
                ("file", file),
                ("route", facts),
                ("headers", req.get(c"headers")?),
                ("requireManaged", flag(p, required.is_true()?)?),
                ("now", date_now(p)?),
            ],
        )?;
        then(
            call(
                native(p)?,
                c"authorizeProviderRequest",
                &[stringify(input)?],
            )?,
            p,
            |_, a| parse(a[0]),
        )
    } else {
        call(
            root(p)?,
            c"authorizeManaged",
            &[
                req,
                facts,
                credentials,
                fields(p, &[("requireManaged", required)])?,
            ],
        )
    }
}
fn request<'a>(owner: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let p = copy(
        owner,
        &[
            ("options", a[0]),
            ("req", a[1]),
            ("protocol", a[2]),
            ("started", date_now(owner)?),
        ],
    )?;
    let handle = native(p)?.get(c"RustProviderRequest")?.construct(&[])?;
    p.set(c"request", handle)?;
    let out = defaulted_methods(
        p,
        &[
            ("route", 1, 1, |p, a| {
                p.set(c"body", a[0])?;
                kernel(
                    p,
                    c"cprRoute",
                    fields(
                        p,
                        &[
                            ("protocol", p.get(c"protocol")?),
                            ("url", p.get(c"req")?.get(c"url")?),
                            ("body", a[0]),
                        ],
                    )?,
                )
            }),
            ("authorize", 2, 2, |p, a| {
                authorize(p, a[0], p.get(c"req")?, a[1])
            }),
            ("prepareCandidate", 0, 0, |p, _| candidate::start(p)),
            ("prepare", 1, 1, |p, a| kernel(p, c"cprPrepare", a[0])),
            ("activity", 1, 2, |p, a| {
                observation::activity(p, a[0], a[1])
            }),
            ("settle", 2, 6, |p, a| observation::settle(p, a)),
            ("terminal", 0, 0, |p, _| {
                flag(p, p.get(c"terminal")?.truthy()?)
            }),
            ("context", 0, 0, |p, _| p.get(c"context")),
            ("heldAuth", 1, 1, |p, a| {
                let status = a[0].number_value()?;
                flag(
                    p,
                    opt(p)?.get(c"recoverOfficialCredential")?.truthy()?
                        && p.get(c"input")?.get(c"officialToken")?.truthy()?
                        && p.get(c"credentialAccountId")?.truthy()?
                        && matches!(status, Some(401.0 | 403.0)),
                )
            }),
            ("upstreamError", 2, 2, |p, a| {
                observation::upstream_error(p, a[0], a[1])
            }),
            ("recordChunk", 3, 3, |p, a| {
                observation::chunk(p, a[0], a[1], a[2])
            }),
            ("finishChunk", 1, 1, |p, a| {
                let failed = a[0].get(c"failed")?.truthy()?;
                observation::settle(
                    p,
                    &mut [
                        text(p, if failed { "error" } else { "success" })?,
                        if failed {
                            text(p, "UPSTREAM_RESPONSE_FAILED")?
                        } else {
                            undef(p)?
                        },
                        a[0].get(c"usage")?,
                        a[0].get(c"statusCode")?,
                        undef(p)?,
                        undef(p)?,
                    ],
                )
            }),
            ("errorHeaders", 2, 2, |p, a| {
                if a[1].get(c"noRetry")?.is_true()? {
                    copy(a[0], &[("x-should-retry", text(p, "false")?)])
                } else {
                    Ok(a[0])
                }
            }),
        ],
    )?;
    out.set(c"request", handle)?;
    Ok(out)
}
fn mount<'a>(p: L<'a>, app: L<'a>, options: L<'a>, protocol: &str) -> Result<L<'a>> {
    let key = if protocol == "claude" {
        c"claudeProxyPath"
    } else {
        c"codexProxyPath"
    };
    let path = or(
        options.get(key)?,
        or(
            options.get(c"mountPath")?,
            text(p, &format!("/{protocol}-proxy"))?,
        )?,
    )?;
    let prefix = format!("/{}", s(path)?.trim_matches('/'));
    let handler = call(
        root(p)?,
        c"createHandler",
        &[
            native(p)?,
            text(p, protocol)?,
            options,
            function(p, "beginRequest", 3, 3, request)?,
        ],
    )?;
    let handle = handler.get(c"handle")?;
    if protocol == "claude" {
        call(app, c"use", &[text(p, &prefix)?, handle])?;
    } else {
        let invoke = call(root(p)?, c"codexRequest", &[handle])?;
        for suffix in [
            "/:providerId/:sessionId/:role/responses",
            "/:providerId/responses",
        ] {
            call(
                app,
                c"post",
                &[text(p, &format!("{prefix}{suffix}"))?, invoke],
            )?;
        }
    }
    freeze(fields(p, &[("close", handler.get(c"close")?)])?)
}
fn create<'a>(ports: L<'a>, router: L<'a>, opts: L<'a>) -> Result<L<'a>> {
    let unavailable = || {
        error_value(
            ports,
            "Rust CPR 模块不可用或版本不匹配，请重新构建 Rust 模块",
        )
    };
    let injected = opts.get(c"native")?;
    let native = if injected.truthy()? {
        injected
    } else {
        ports.get(c"native")?
    };
    for (method, version) in [
        (c"cprProtocolVersion", 1.),
        (c"cprRequestLifecycleVersion", 3.),
    ] {
        let f = native.optional(method)?;
        if !callable(f)? || f.call(native, &[])?.number_value()? != Some(version) {
            return Err(unavailable()?.throw_error());
        }
    }
    for key in [
        c"cprRoute",
        c"cprPrepare",
        c"cprCreateExchange",
        c"RustProviderRequest",
        c"authorizeProviderRequest",
        c"codexOfficialError",
    ] {
        if !callable(native.get(key)?)? {
            return Err(unavailable()?.throw_error());
        }
    }
    let state = fields(
        ports,
        &[
            ("ports", ports),
            ("native", native),
            (
                "env",
                with_default(opts.get(c"env")?, ports.get(c"process")?.get(c"env")?)?,
            ),
        ],
    )?;
    let out = spread(router)?;
    let caps = copy(
        router.get(c"CAPABILITIES")?,
        &[
            ("rustProtocolProxy", text(ports, "1.0.0")?),
            ("rustOfficialProxy", text(ports, "1.0.0")?),
        ],
    )?;
    out.set(c"CAPABILITIES", freeze(caps)?)?;
    out.spread_from(defaulted_methods(
        state,
        &[
            ("mountClaudeProxy", 1, 2, |p, a| {
                mount(p, a[0], default_object(a[1])?, "claude")
            }),
            ("mountCodexProxy", 1, 2, |p, a| {
                mount(p, a[0], default_object(a[1])?, "codex")
            }),
        ],
    )?)?;
    freeze(out)
}
#[napi]
pub fn cpr_host_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(defaulted_methods(
        p,
        &[("createRustCprRouter", 1, 2, |p, a| {
            create(p, a[0], default_object(a[1])?)
        })],
    )?
    .raw())
}
