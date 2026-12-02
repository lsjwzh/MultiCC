//! Registry inputs and injected request lifecycle; Node supplies TLS roots and streams.
use crate::event_push_ports::util::*;
use napi_derive::napi;

fn request<'a>(p: L<'a>, op: &str, input: L<'a>) -> Result<L<'a>> {
    call(
        p.get(c"native")?,
        c"cliUpstreamVersionRequest",
        &[text(p, op)?, input],
    )
}
fn registry<'a>(p: L<'a>, env: L<'a>, options: L<'a>, force: bool) -> Result<L<'a>> {
    let selected = if env.truthy()? {
        let out = obj(p)?;
        for key in [
            "npm_config_registry",
            "NPM_CONFIG_REGISTRY",
            "NPM_CONFIG_USERCONFIG",
            "npm_config_userconfig",
            "MULTICC_CLI_REGISTRY_FALLBACKS",
        ] {
            let key = text(p, key)?;
            out.set_key(key, env.get_key(key)?)?;
        }
        out
    } else {
        env
    };
    let input = fields(
        p,
        &[
            ("env", selected),
            (
                "options",
                fields(p, &[("npmrcPath", options.get(c"npmrcPath")?)])?,
            ),
            ("forceRead", flag(p, force)?),
        ],
    )?;
    if request(p, "registryNeedsHome", input)?.truthy()? {
        let home = options.get(c"homeDir")?;
        let home = if home.truthy()? {
            home
        } else {
            call(p.get(c"os")?, c"homedir", &[])?
        };
        input.set(
            c"defaultNpmrcPath",
            call(p.get(c"path")?, c"join", &[home, text(p, ".npmrc")?])?,
        )?;
    }
    Ok(input)
}
fn registry_call<'a>(p: L<'a>, a: &mut [L<'a>], op: &str, force: bool) -> Result<L<'a>> {
    let env = if a[0].undefined()? {
        p.get(c"process")?.get(c"env")?
    } else {
        a[0]
    };
    request(
        p,
        op,
        registry(p, env, with_default(a[1], obj(p)?)?, force)?,
    )
}
fn state<'a>(ctx: L<'a>, op: &str, input: L<'a>) -> Result<L<'a>> {
    call(
        ctx.get(c"fetch")?.get(c"state")?,
        c"request",
        &[text(ctx, op)?, input],
    )
}
fn finish(ctx: L<'_>) -> Result<L<'_>> {
    if !ctx.get(c"settled")?.truthy()? {
        ctx.set(c"settled", flag(ctx, true)?)?;
        ctx.get(c"resolve")?.call_plain(&[])?;
    }
    undef(ctx)
}
fn fail<'a>(ctx: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    if !ctx.get(c"settled")?.truthy()? {
        state(ctx, "fail", null(ctx)?)?;
        finish(ctx)?;
    }
    undef(ctx)
}
fn response<'a>(ctx: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let res = a[0];
    if ctx
        .catch(|| {
            if ctx.get(c"settled")?.truthy()? {
                ctx.catch(|| call(res, c"resume", &[]))?;
                return undef(ctx);
            }
            let headers = res.get(c"headers")?;
            let location = if headers.truthy()? {
                headers.get(c"location")?
            } else {
                headers
            };
            if !state(
                ctx,
                "response",
                fields(
                    ctx,
                    &[("status", res.get(c"statusCode")?), ("location", location)],
                )?,
            )?
            .truthy()?
            {
                ctx.catch(|| call(res, c"resume", &[]))?;
                return finish(ctx);
            }
            call(res, c"setEncoding", &[text(ctx, "utf8")?])?;
            let capture = fields(ctx, &[("ctx", ctx), ("res", res)])?;
            call(
                res,
                c"on",
                &[
                    text(ctx, "data")?,
                    function(capture, "", 1, 1, |capture, a| {
                        let ctx = capture.get(c"ctx")?;
                        if !ctx.get(c"settled")?.truthy()?
                            && !state(ctx, "chunk", a[0])?.truthy()?
                        {
                            finish(ctx)?;
                            ctx.catch(|| call(capture.get(c"res")?, c"destroy", &[]))?;
                        }
                        undef(ctx)
                    })?,
                ],
            )?;
            call(
                res,
                c"on",
                &[
                    text(ctx, "end")?,
                    function(ctx, "", 0, 0, |ctx, _| {
                        if !ctx.get(c"settled")?.truthy()? {
                            state(ctx, "end", null(ctx)?)?;
                            finish(ctx)?;
                        }
                        undef(ctx)
                    })?,
                ],
            )?;
            call(
                res,
                c"on",
                &[text(ctx, "error")?, function(ctx, "", 0, 0, fail)?],
            )?;
            undef(ctx)
        })?
        .is_none()
    {
        fail(ctx, &mut [])?;
    }
    undef(ctx)
}
fn injected_next<'a>(fetch: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let plan = call(
        fetch.get(c"state")?,
        c"request",
        &[text(fetch, "plan")?, null(fetch)?],
    )?;
    if plan.get(c"done")?.truthy()? {
        return plan.get(c"result");
    }
    let ctx = fields(
        fetch,
        &[
            ("fetch", fetch),
            ("plan", plan),
            ("settled", flag(fetch, false)?),
        ],
    )?;
    let executor = function(ctx, "", 1, 1, |ctx, a| {
        ctx.set(c"resolve", a[0])?;
        let plan = ctx.get(c"plan")?;
        let req = ctx.catch(|| {
            call(
                ctx.get(c"fetch")?.get(c"transport")?,
                c"get",
                &[plan.get(c"url")?, plan.get(c"options")?],
            )
        })?;
        let Some(req) = req else {
            return fail(ctx, &mut []);
        };
        ctx.set(c"req", req)?;
        call(
            req,
            c"on",
            &[
                text(ctx, "timeout")?,
                function(ctx, "", 0, 0, |ctx, _| {
                    if !ctx.get(c"settled")?.truthy()? {
                        fail(ctx, &mut [])?;
                        ctx.catch(|| call(ctx.get(c"req")?, c"destroy", &[]))?;
                    }
                    undef(ctx)
                })?,
            ],
        )?;
        call(
            req,
            c"on",
            &[text(ctx, "error")?, function(ctx, "", 0, 0, fail)?],
        )?;
        call(
            req,
            c"on",
            &[text(ctx, "response")?, function(ctx, "", 1, 1, response)?],
        )?;
        undef(ctx)
    })?;
    let result = fetch.global()?.get(c"Promise")?.construct(&[executor])?;
    let result = recover(result, ctx, |ctx, _| {
        state(ctx, "fail", null(ctx)?)?;
        undef(ctx)
    })?;
    then(result, fetch, injected_next)
}
fn fetch_latest<'a>(p: L<'a>, pkg: L<'a>, options: L<'a>) -> Result<L<'a>> {
    async_result(p, || {
        let options = with_default(options, obj(p)?)?;
        let registry_base = options.get(c"registryBase")?;
        let env = options.get(c"env")?;
        let env = if env.undefined()? {
            p.get(c"process")?.get(c"env")?
        } else {
            env
        };
        let timeout = options.get(c"timeoutMs")?;
        let transport = options.get(c"httpsImpl")?;
        let input = fields(
            p,
            &[
                ("pkg", pkg),
                ("registryBase", registry_base),
                ("timeoutMs", timeout),
            ],
        )?;
        if request(p, "fetchNeedsRegistry", input)?.truthy()? {
            input.spread_from(registry(p, env, obj(p)?, false)?)?;
        }
        if !transport.undefined()? {
            let state = p
                .get(c"native")?
                .get(c"RustCliUpstreamFetch")?
                .construct(&[input])?;
            return injected_next(
                fields(p, &[("state", state), ("transport", transport)])?,
                &mut [],
            );
        }
        if !p.get(c"transportConfigured")?.truthy()? {
            let roots = p.get(c"trustRoots")?.call_plain(&[])?;
            p.set(
                c"transportConfigured",
                request(p, "configureTransport", fields(p, &[("roots", roots)])?)?,
            )?;
        }
        call(p.get(c"native")?, c"cliUpstreamVersionFetch", &[input])
    })
}
#[napi]
pub fn cli_upstream_host_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let packages = call(p.get(c"capability")?, c"npmPackages", &[])?;
    call(p.global()?.get(c"Object")?, c"freeze", &[packages])?;
    p.set(c"packages", packages)?;
    let constants = request(p, "constants", obj(p)?)?;
    call(
        p.global()?.get(c"Object")?,
        c"freeze",
        &[constants.get(c"FALLBACK_REGISTRIES")?],
    )?;
    let out = defaulted_methods(
        p,
        &[
            ("parseSemver", 1, 1, |p, a| {
                request(p, "parseSemver", fields(p, &[("value", a[0])])?)
            }),
            ("compareSemver", 2, 2, |p, a| {
                request(
                    p,
                    "compareSemver",
                    fields(p, &[("left", a[0]), ("right", a[1])])?,
                )
            }),
            ("normalizeRegistry", 1, 1, |p, a| {
                request(p, "normalizeRegistry", fields(p, &[("value", a[0])])?)
            }),
            ("readNpmrcRegistry", 0, 2, |p, a| {
                registry_call(p, a, "readNpmrcRegistry", true)
            }),
            ("resolveRegistryBase", 0, 2, |p, a| {
                registry_call(p, a, "resolveRegistryBase", false)
            }),
            ("resolveRegistryCandidates", 0, 2, |p, a| {
                registry_call(p, a, "resolveRegistryCandidates", false)
            }),
            ("latestUrl", 2, 2, |p, a| {
                request(
                    p,
                    "latestUrl",
                    fields(p, &[("pkg", a[0]), ("registryBase", a[1])])?,
                )
            }),
            ("classifyUpdate", 2, 2, |p, a| {
                request(
                    p,
                    "classifyUpdate",
                    fields(p, &[("installed", a[0]), ("latest", a[1])])?,
                )
            }),
            ("npmPackageFor", 1, 1, |p, a| {
                request(
                    p,
                    "npmPackageFor",
                    fields(p, &[("cli", a[0]), ("packages", p.get(c"packages")?)])?,
                )
            }),
            ("fetchLatestVersionWithSource", 1, 2, |p, a| {
                fetch_latest(p, a[0], a[1])
            }),
            ("fetchLatestVersion", 1, 2, |p, a| {
                then(fetch_latest(p, a[0], a[1])?, p, |_, a| a[0].get(c"version"))
            }),
        ],
    )?;
    out.set(c"NPM_PACKAGES", packages)?;
    for key in [
        c"DEFAULT_REGISTRY",
        c"FALLBACK_REGISTRIES",
        c"FETCH_TIMEOUT_MS",
    ] {
        out.set(key, constants.get(key)?)?;
    }
    Ok(out.raw())
}
