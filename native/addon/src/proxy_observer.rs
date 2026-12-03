use crate::{
    host_methods::{default_object, function},
    route_response::*,
};
use napi_derive::napi;

fn outcome<'a>(p: L<'a>, event: L<'a>) -> Result<L<'a>> {
    let event = default_object(event)?;
    call(
        p.get(c"state")?,
        c"outcome",
        &[
            p.get(c"id")?,
            p.get(c"kind")?,
            num(p, event.get(c"statusCode")?.explicit_number()?)?,
            event,
        ],
    )
}
fn settle<'a>(p: L<'a>, event: L<'a>) -> Result<L<'a>> {
    let result = outcome(p, event)?;
    if call(p.get(c"state")?, c"claimTerminal", &[])?.truthy()? {
        p.catch(|| {
            let callback = p.get(c"onTerminal")?;
            if callback.undefined()? {
                return p.from_value(&V::Undefined);
            }
            callback.call_plain(&[result, event])
        })?;
    }
    Ok(result)
}
fn once<'a>(obj: L<'a>, name: &str, handler: L<'a>) -> Result<()> {
    let once = obj.optional(c"once")?;
    if !once.nullish()? {
        once.call(obj, &[text(obj, name)?, handler])?;
    }
    Ok(())
}
#[napi]
pub fn observe_proxy_response(
    env: Env,
    ports: Unknown<'_>,
    req: Unknown<'_>,
    res: Unknown<'_>,
) -> Result<sys::napi_value> {
    Ok(observe_response(L::new(&env, ports), L::new(&env, req), L::new(&env, res))?.raw())
}

fn observe_response<'a>(p: L<'a>, req: L<'a>, res: L<'a>) -> Result<L<'a>> {
    p.set(c"res", res)?;
    let close = function(p, "closed", 0, 0, |p, _| {
        let res = p.get(c"res")?;
        if !res.optional(c"writableEnded")?.truthy()? {
            let expired = p
                .catch(|| {
                    let before = p.get(c"beforeDisconnect")?;
                    Ok(!before.undefined()? && before.call_plain(&[])?.is_true()?)
                })?
                .unwrap_or(false);
            if !expired {
                call(p.get(c"state")?, c"disconnect", &[])?;
                settle(
                    p,
                    fields(
                        p,
                        &[
                            ("status", text(p, "error")?),
                            ("statusCode", res.optional(c"statusCode")?),
                            ("errorCode", text(p, "DOWNSTREAM_DISCONNECT")?),
                        ],
                    )?,
                )?;
            }
        }
        p.from_value(&V::Undefined)
    })?;
    once(req, "aborted", close)?;
    once(res, "close", close)?;
    once(
        res,
        "finish",
        function(p, "finished", 0, 0, |p, _| {
            let status = p.get(c"res")?.get(c"statusCode")?;
            if status.number()? >= 400. {
                settle(
                    p,
                    fields(p, &[("status", text(p, "error")?), ("statusCode", status)])?,
                )?;
            }
            p.from_value(&V::Undefined)
        })?,
    )?;
    fields(
        p,
        &[
            (
                "outcome",
                function(p, "outcome", 0, 1, |p, a| outcome(p, a[0]))?,
            ),
            (
                "settle",
                function(p, "settle", 1, 1, |p, a| settle(p, a[0]))?,
            ),
        ],
    )?
    .freeze()
}

fn request_kind<'a>(protocol: L<'a>, req: L<'a>) -> Result<L<'a>> {
    let claude = protocol.is_string("claude")?;
    let string = protocol.global()?.get(c"String")?;
    let method = fallback(req.optional(c"method")?, "".into())?;
    let method = call(string.call_plain(&[method])?, c"toUpperCase", &[])?;
    let url = req.optional(c"url")?;
    let url = if url.truthy()? {
        url
    } else {
        fallback(req.optional(c"originalUrl")?, "".into())?
    };
    let url = string.call_plain(&[url])?;
    text(
        protocol,
        crate::provider_outcome::proxy_classify_request(
            claude,
            method.coerce_string()?.to_string_lossy(),
            url.coerce_string()?.to_string_lossy(),
        ),
    )
}

#[napi]
pub fn proxy_outcome_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let classify = function(p, "proxyRequestKind", 2, 2, |_, a| request_kind(a[0], a[1]))?;
    let normalize = function(p, "normalizeProxyOutcome", 1, 1, |_, a| {
        crate::provider_outcome::normalize_proxy_outcome(a[0])
    })?;
    let observe = function(p, "observeProxyRequest", 3, 5, |p, a| {
        let id = call(p.get(c"crypto")?, c"randomUUID", &[])?;
        let kind = request_kind(a[0], a[1])?;
        let state = p
            .get(c"native")?
            .get(c"ProxyObservationState")?
            .construct(&[])?;
        let ports = fields(
            p,
            &[
                ("id", id),
                ("kind", kind),
                ("state", state),
                ("onTerminal", a[3]),
                ("beforeDisconnect", a[4]),
            ],
        )?;
        observe_response(ports, a[1], a[2])
    })?;
    Ok(fields(
        p,
        &[
            ("proxyRequestKind", classify),
            ("normalizeProxyOutcome", normalize),
            ("observeProxyRequest", observe),
        ],
    )?
    .raw())
}
