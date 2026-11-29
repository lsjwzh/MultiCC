//! Both admission checks use the same classification of the provider, session and role.
use super::*;

#[napi]
pub fn provider_proxy_guard_api(
    env: napi::Env,
    ports: napi::bindgen_prelude::Unknown<'_>,
) -> Result<sys::napi_value> {
    let ports = L::new(&env, ports);
    let api = defaulted_methods(
        ports,
        &[
            ("classifyProviderProxyRoute", 1, 2, |p, a| {
                classify(p, a[0], with_default(a[1], array(p)?)?)
            }),
            ("routeSegments", 1, 1, |_, a| segments(a[0])),
            ("createProviderProxyGuard", 0, 1, |p, a| {
                create(p, default_object(a[0])?)
            }),
            ("createProviderProxyAdmission", 0, 1, |p, a| {
                admission::create(p, default_object(a[0])?)
            }),
        ],
    )?;
    api.set(
        c"ProviderProxyAdmissionError",
        ports.get(c"AdmissionError")?,
    )?;
    Ok(api.raw())
}
pub(super) fn clean(value: L<'_>) -> Result<L<'_>> {
    value.clean_text()
}
pub(super) fn segments(req: L<'_>) -> Result<L<'_>> {
    let mut value = req;
    if req.truthy()? {
        value = req.get(c"url")?;
        if !value.truthy()? {
            value = req.get(c"originalUrl")?;
        }
    }
    let path = call(clean(value)?, c"split", &[text(req, "?")?])?.element(0)?;
    let parts = call(path, c"split", &[text(req, "/")?])?;
    let decoded = req.catch(|| {
        let out = array(req)?;
        let decode = req.global()?.get(c"decodeURIComponent")?;
        parts.for_each(|part| {
            if part.truthy()? {
                push(out, decode.call_plain(&[part])?)?;
            }
            Ok(())
        })?;
        Ok(out)
    })?;
    match decoded {
        Some(v) => Ok(v),
        None => array(req),
    }
}
pub(super) fn classify<'a>(p: L<'a>, protocol: L<'a>, parts: L<'a>) -> Result<L<'a>> {
    let provider = clean(parts.element(0)?)?;
    let session = clean(parts.element(1)?)?;
    let codex = eq(protocol, "codex")?;
    let role = if codex {
        or(clean(parts.element(2)?)?, text(p, "main")?)?
    } else {
        text(p, "main")?
    };
    let host = !provider.truthy()?
        || !session.truthy()?
        || (codex && (!parts.element(2)?.truthy()? || eq(session, "responses")?))
        || (eq(protocol, "claude")?
            && matches!(
                s(session)?.as_str(),
                "aux" | "remote" | "speedtest" | "probe"
            ));
    freeze(fields(
        p,
        &[
            ("scope", text(p, if host { "host" } else { "attempt" })?),
            ("providerId", provider),
            ("sessionId", session),
            ("role", role),
        ],
    )?)
}
pub(super) fn rejection<'a>(state: L<'a>, detail: L<'a>) -> Result<()> {
    let options = state.get(c"options")?;
    if callable(options.get(c"onRejected")?)? {
        state.catch(|| call(options, c"onRejected", &[detail]))?;
    }
    Ok(())
}
pub(super) fn reject<'a>(state: L<'a>, res: L<'a>, code: L<'a>) -> Result<L<'a>> {
    call(
        root(state)?.get(c"trace")?,
        c"markStage",
        &[res, text(state, "guard")?],
    )?;
    let cleaned = clean(code)?;
    let guarded = call(cleaned, c"startsWith", &[text(state, "quota_guard:")?])?.truthy()?;
    let msg = if guarded {
        cat(
            state,
            &[
                text(state, "quota guard: ")?,
                slice(cleaned, 12., None)?,
                text(
                    state,
                    " of the subscription window used; requests are held until it resets",
                )?,
            ],
        )?
    } else {
        text(state, "provider route attempt is no longer active")?
    };
    let body = fields(state, &[("error", msg)])?;
    if guarded {
        body.set(c"code", code)?;
    }
    let body = stringify(body)?;
    let stalled = eq(cleaned, "attempt_stalled")?;
    if callable(res.optional(c"status")?)? && callable(res.get(c"json")?)? {
        if stalled && callable(res.get(c"setHeader")?)? {
            call(
                res,
                c"setHeader",
                &[text(state, "x-should-retry")?, text(state, "false")?],
            )?;
        }
        return call(
            call(res, c"status", &[num(state, 409.)?])?,
            c"json",
            &[parse(body)?],
        );
    }
    if callable(res.optional(c"writeHead")?)? {
        let headers = fields(state, &[("content-type", text(state, "application/json")?)])?;
        if stalled {
            headers.set(c"x-should-retry", text(state, "false")?)?;
        }
        call(res, c"writeHead", &[num(state, 409.)?, headers])?;
    } else if res.truthy()? {
        res.assign(c"statusCode", num(state, 409.)?)?;
        if callable(res.get(c"setHeader")?)? {
            call(
                res,
                c"setHeader",
                &[
                    text(state, "content-type")?,
                    text(state, "application/json")?,
                ],
            )?;
        }
    }
    if callable(res.optional(c"end")?)? {
        call(res, c"end", &[body])
    } else {
        undef(state)
    }
}
fn next(n: L<'_>) -> Result<L<'_>> {
    if callable(n)? {
        n.call_plain(&[])
    } else {
        undef(n)
    }
}
fn create<'a>(ports: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let protocol = call(clean(options.get(c"protocol")?)?, c"toLowerCase", &[])?;
    let auth = options.get(c"authorizeProxyRequest")?;
    if !eq(protocol, "codex")? && !eq(protocol, "claude")? {
        return Err(ports.type_error("provider proxy guard protocol must be claude or codex"));
    }
    if !callable(auth)? {
        return Err(ports.type_error("provider proxy guard authorizer is required"));
    }
    let state = fields(
        ports,
        &[
            ("ports", ports),
            ("options", options),
            ("protocol", protocol),
            ("authorize", auth),
        ],
    )?;
    function(state, "providerProxyGuard", 3, 3, |s, a| {
        let protocol = s.get(c"protocol")?;
        let parts = segments(a[0])?;
        let route = classify(s, protocol, parts)?;
        if !eq(route.get(c"scope")?, "attempt")? {
            return next(a[2]);
        }
        let method = call(clean(a[0].optional(c"method")?)?, c"toUpperCase", &[])?;
        let input = fields(
            s,
            &[
                ("protocol", protocol),
                ("providerId", route.get(c"providerId")?),
                ("sessionId", route.get(c"sessionId")?),
                ("role", route.get(c"role")?),
                ("method", method),
            ],
        )?;
        let state = copy(
            s,
            &[
                ("next", a[2]),
                ("res", a[1]),
                ("parts", parts),
                ("input", input),
            ],
        )?;
        if callable(s.get(c"options")?.get(c"authorizeProxyRequestAsync")?)? {
            let gate = then(undef(s)?, state, |s, _| {
                call(
                    s.get(c"options")?,
                    c"authorizeProxyRequestAsync",
                    &[s.get(c"input")?],
                )
            })?;
            then(recover(gate, state, |s, _| null(s))?, state, |s, a| {
                finish(s, a[0])
            })
        } else {
            let decision = s
                .catch(|| s.get(c"authorize")?.call_plain(&[input]))?
                .unwrap_or(null(s)?);
            finish(state, decision)
        }
    })
}
fn finish<'a>(s: L<'a>, decision: L<'a>) -> Result<L<'a>> {
    let input = s.get(c"input")?;
    let res = s.get(c"res")?;
    if !decision.optional(c"ok")?.is_true()? {
        let code = clean(decision.optional(c"code")?)?;
        rejection(
            s,
            copy(
                input,
                &[
                    ("stage", text(s, "http_guard")?),
                    ("reason", or(code, text(s, "attempt_not_active")?)?),
                ],
            )?,
        )?;
        return reject(s, res, code);
    }
    let api = join(slice(s.get(c"parts")?, 2., None)?, "/")?;
    if eq(s.get(c"protocol")?, "claude")?
        && eq(input.get(c"method")?, "HEAD")?
        && (eq(api, "")? || eq(api, "api/hello")?)
    {
        res.assign(c"statusCode", num(s, 200.)?)?;
        return call(res, c"end", &[]);
    }
    next(s.get(c"next")?)
}
