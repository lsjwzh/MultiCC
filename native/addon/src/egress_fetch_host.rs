//! Account-bound OAuth egress. Rust owns validation, selection and response lifecycle.
use crate::event_push_ports::util::*;
use napi_derive::napi;

fn response<'a>(ctx: L<'a>, res: L<'a>, body: L<'a>) -> Result<L<'a>> {
    let status = res.get(c"statusCode")?;
    let out = fields(
        ctx,
        &[
            (
                "ok",
                flag(ctx, status.number()? >= 200. && status.number()? < 300.)?,
            ),
            ("status", status),
            (
                "statusText",
                or(res.get(c"statusMessage")?, text(ctx, "")?)?,
            ),
            ("headers", res.get(c"headers")?),
            ("url", string(ctx.get(c"url")?)?),
        ],
    )?;
    out.spread_from(methods(
        body,
        &[
            ("text", 0, |body, _| resolved(body)),
            ("json", 0, |body, _| async_result(body, || parse(body))),
        ],
    )?)?;
    Ok(out)
}
fn fetch<'a>(p: L<'a>, input: L<'a>, init: L<'a>) -> Result<L<'a>> {
    let init = with_default(init, obj(p)?)?;
    let raw = if input.kind()? == sys::ValueType::napi_string {
        input
    } else if input.truthy()? {
        input.get(c"url")?
    } else {
        input
    };
    let parsed = p.catch(|| p.global()?.get(c"URL")?.construct(&[string(raw)?]))?;
    let valid = if let Some(url) = parsed {
        eq(url.get(c"protocol")?, "http:")? || eq(url.get(c"protocol")?, "https:")?
    } else {
        false
    };
    if !valid {
        let fallback = p.get(c"fallback")?;
        if fallback.truthy()? {
            return fallback.call_plain(&[input, init]);
        }
        return call(
            p.global()?.get(c"Promise")?,
            c"reject",
            &[p.global()?
                .get(c"Error")?
                .construct(&[cat(p, &[text(p, "专用出口只支持 HTTP(S) 请求：")?, raw])?])?],
        );
    }
    let url = parsed.unwrap();
    let ctx = fields(p, &[("p", p), ("url", url), ("init", init)])?;
    let executor = function(ctx, "", 2, 2, |ctx, a| {
        ctx.set(c"resolve", a[0])?;
        ctx.set(c"reject", a[1])?;
        let p = ctx.get(c"p")?;
        let ports = p.get(c"ports")?;
        let url = ctx.get(c"url")?;
        let init = ctx.get(c"init")?;
        let transport = ports.get(if eq(url.get(c"protocol")?, "https:")? {
            c"https"
        } else {
            c"http"
        })?;
        let options = fields(
            ctx,
            &[
                ("method", or(init.get(c"method")?, text(ctx, "GET")?)?),
                ("headers", or(init.get(c"headers")?, obj(ctx)?)?),
                ("agent", p.get(c"agent")?),
                ("signal", init.get(c"signal")?),
            ],
        )?;
        let on_response = function(ctx, "", 1, 1, |ctx, a| {
            let res = a[0];
            let capture = fields(ctx, &[("ctx", ctx), ("res", res), ("chunks", array(ctx)?)])?;
            call(
                res,
                c"on",
                &[
                    text(ctx, "data")?,
                    function(capture, "", 1, 1, |capture, a| {
                        push(capture.get(c"chunks")?, a[0])?;
                        undef(capture)
                    })?,
                ],
            )?;
            call(
                res,
                c"on",
                &[
                    text(ctx, "end")?,
                    function(capture, "", 0, 0, |capture, _| {
                        let ctx = capture.get(c"ctx")?;
                        let buffer = call(
                            ctx.get(c"p")?.get(c"ports")?.get(c"Buffer")?,
                            c"concat",
                            &[capture.get(c"chunks")?],
                        )?;
                        let body = call(buffer, c"toString", &[text(ctx, "utf8")?])?;
                        ctx.get(c"resolve")?.call_plain(&[response(
                            ctx,
                            capture.get(c"res")?,
                            body,
                        )?])?;
                        undef(ctx)
                    })?,
                ],
            )?;
            call(res, c"on", &[text(ctx, "error")?, ctx.get(c"reject")?])?;
            undef(ctx)
        })?;
        let req = call(transport, c"request", &[url, options, on_response])?;
        call(req, c"on", &[text(ctx, "error")?, ctx.get(c"reject")?])?;
        let body = init.get(c"body")?;
        if !body.nullish()? {
            call(req, c"write", &[init.get(c"body")?])?;
        }
        call(req, c"end", &[])?;
        undef(ctx)
    })?;
    p.global()?.get(c"Promise")?.construct(&[executor])
}
fn create<'a>(ports: L<'a>, proxy: L<'a>, fallback: L<'a>) -> Result<L<'a>> {
    let agent = ports.get(c"ProxyAgent")?.construct(&[fields(
        ports,
        &[("getProxyForUrl", function(proxy, "", 0, 0, constant)?)],
    )?])?;
    let p = fields(
        ports,
        &[("ports", ports), ("agent", agent), ("fallback", fallback)],
    )?;
    function(p, "egressFetch", 1, 2, |p, a| fetch(p, a[0], a[1]))
}
fn account<'a>(ports: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let options = with_default(options, obj(ports)?)?;
    let providers = options.get(c"providers")?;
    let app_type = options.get(c"appType")?;
    let provider_id = options.get(c"providerIdForAccount")?;
    let resolver = options.get(c"resolveProxyUrl")?;
    let logger = options.get(c"logger")?;
    let resolver = if resolver.truthy()? {
        resolver
    } else {
        call(
            ports.get(c"claudeEgress")?,
            c"createClaudeEgressAgentResolver",
            &[fields(ports, &[("logger", logger)])?],
        )?
        .get(c"resolveProxyUrl")?
    };
    let p = fields(
        ports,
        &[
            ("ports", ports),
            ("providers", providers),
            ("appType", app_type),
            ("providerId", provider_id),
            ("resolve", resolver),
        ],
    )?;
    function(p, "egressFetchForAccount", 1, 1, |p, a| {
        async_result(p, || {
            let id_fn = p.get(c"providerId")?;
            let id = if id_fn.truthy()? {
                id_fn.call_plain(&[p.get(c"appType")?, a[0]])?
            } else {
                text(p, "")?
            };
            if !id.truthy()? {
                return null(p);
            }
            let provider = call(
                p.get(c"providers")?,
                c"getProvider",
                &[p.get(c"appType")?, id],
            )?;
            let binding = if provider.truthy()? {
                provider.get(c"egressBinding")?
            } else {
                provider
            };
            if !binding.truthy()? {
                return null(p);
            }
            then(
                p.get(c"resolve")?
                    .call_plain(&[fields(p, &[("provider", provider), ("providerId", id)])?])?,
                p,
                |p, a| create(p.get(c"ports")?, a[0], undef(p)?),
            )
        })
    })
}
fn parse_binding<'a>(p: L<'a>, body: L<'a>) -> Result<L<'a>> {
    let value = if body.truthy()? {
        body.get(c"egressBinding")?
    } else {
        body
    };
    if value.nullish()? {
        return null(p);
    }
    if !object(value)? || call(p.global()?.get(c"Array")?, c"isArray", &[value])?.truthy()? {
        return Err(error_value(
            p,
            "egressBinding must be an object with pluginId and profileId",
        )?
        .throw_error());
    }
    let plugin = call(
        string(or(value.get(c"pluginId")?, text(p, "")?)?)?,
        c"trim",
        &[],
    )?;
    let profile = call(
        string(or(value.get(c"profileId")?, text(p, "")?)?)?,
        c"trim",
        &[],
    )?;
    if !plugin.truthy()? || !profile.truthy()? {
        return Err(error_value(p, "egressBinding needs pluginId and profileId")?.throw_error());
    }
    fields(p, &[("pluginId", plugin), ("profileId", profile)])
}
#[napi]
pub fn egress_fetch_host_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(defaulted_methods(
        p,
        &[
            ("createEgressFetch", 2, 2, |p, a| create(p, a[0], a[1])),
            ("createAccountEgressFetch", 0, 1, |p, a| account(p, a[0])),
            ("parseEgressBinding", 1, 1, |p, a| parse_binding(p, a[0])),
        ],
    )?
    .raw())
}
