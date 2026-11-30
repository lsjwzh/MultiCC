use super::*;
fn plan<'a>(p: L<'a>, v: L<'a>) -> Result<L<'a>> {
    let f = capture(p)?;
    f.set(c"route", undef(p)?)?;
    let on = function(f, "plannedRoute", 1, 1, |f, a| {
        f.set(c"route", a[0])?;
        undef(f)
    })?;
    patch::run(copy(
        p,
        &[
            ("preview", desired(p, v)?),
            ("res", f.get(c"res")?),
            ("onRoute", on),
        ],
    )?)?;
    Ok(f)
}
fn conflict(p: L<'_>) -> Result<L<'_>> {
    bad(
        p,
        409,
        "session configuration changed during Codex rollout preparation",
    )
}
fn can_apply(p: L<'_>) -> Result<bool> {
    let v = session(p)?;
    Ok(
        get(deps(p)?.get(c"persistedSessions")?, v.get(c"id")?)?.equals(v)?
            && stringify(v)?.equals(p.get(c"signature")?)?
            && !busy(p, v.get(c"id")?)?,
    )
}
fn apply<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    if !can_apply(p)? {
        return conflict(p);
    }
    let verified = plan(p, session(p)?)?;
    if verified.get(c"status")?.number()? != 200. {
        return reply(
            p,
            verified.get(c"status")?.number()? as u16,
            verified.get(c"body")?,
        );
    }
    if !stringify(verified.get(c"route")?)?.equals(p.get(c"expected")?)? {
        return conflict(p);
    }
    let frame = copy(p, &[("outcome", a[0])])?;
    let on = function(frame, "preparedRoute", 1, 1, |p, a| {
        if !stringify(a[0])?.equals(p.get(c"expected")?)? {
            return Err(error_value(p, "Codex route changed before persistence")?.throw_error());
        }
        let outcome = p.get(c"outcome")?;
        if outcome.truthy()?
            && outcome
                .get(c"nativeSessionExists")?
                .equals(flag(p, false)?)?
        {
            let v = session(p)?;
            v.set(c"cliSessionId", null(p)?)?;
            v.delete(c"_streamSessionId")?;
        }
        undef(p)
    })?;
    patch::run(copy(p, &[("onRoute", on)])?)
}
fn failed<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let e = a[0];
    let code = e.optional(c"code")?;
    if e.truthy()?
        && (code.is_string("CODEX_SESSION_ROLLOUT_NOT_FOUND")?
            || code.is_string("CODEX_SESSION_ROUTE_SOURCE_NOT_FOUND")?)
    {
        return apply(
            p,
            &mut [fields(
                p,
                &[
                    ("nativeSessionExists", flag(p, false)?),
                    ("synchronized", flag(p, false)?),
                ],
            )?],
        );
    }
    let status = e.optional(c"status")?;
    let status = if integer(status)? && status.number()? >= 400. && status.number()? < 500. {
        Some(status.number()? as u16)
    } else if code.kind()? == sys::ValueType::napi_string
        && call(code, c"startsWith", &[text(p, "CODEX_SESSION_")?])?.truthy()?
    {
        Some(409)
    } else {
        None
    };
    if let Some(status) = status {
        let message = if e.get(c"safe")?.truthy()?
            && e.get(c"message")?.kind()? == sys::ValueType::napi_string
        {
            e.get(c"message")?
        } else {
            text(p, "Codex 会话历史校验失败，无法切换线路。")?
        };
        let b = fields(p, &[("error", message)])?;
        if code.kind()? == sys::ValueType::napi_string {
            b.set(c"code", code)?;
        }
        return reply(p, status, b);
    }
    Err(e.throw_error())
}
fn prepare<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    if !can_apply(p)? {
        return conflict(p);
    }
    let sync = or(
        p.get(c"rawDeps")?.get(c"synchronizeCodexProfileRoute")?,
        deps(p)?
            .get(c"providers")?
            .get(c"synchronizeCodexSessionRoute")?,
    )?;
    let prepared = match sync.call_plain(&[p.get(c"route")?]) {
        Ok(v) => v,
        Err(e) => return failed(p, &mut [caught_value(p, e)?]),
    };
    if prepared.truthy()? && callable(prepared.get(c"then")?)? {
        call(
            prepared,
            c"then",
            &[
                function(p, "apply", 1, 1, apply)?,
                function(p, "failPreparation", 1, 1, failed)?,
            ],
        )
    } else {
        apply(p, &mut [prepared])
    }
}
pub(super) fn run(p: L<'_>) -> Result<L<'_>> {
    let v = get(
        deps(p)?.get(c"persistedSessions")?,
        p.get(c"req")?.get(c"params")?.get(c"id")?,
    )?;
    let b = body(p)?;
    if !v.optional(c"cliSessionId")?.truthy()?
        || !codex(v)?
        || (b.optional(c"provider")?.undefined()?
            && b.optional(c"providerSelection")?.undefined()?)
        || v.get(c"pendingConfiguration")?.truthy()?
        || busy(p, v.get(c"id")?)?
    {
        return patch::run(p);
    }
    let planned = plan(p, v)?;
    if planned.get(c"status")?.number()? != 200. {
        return reply(
            p,
            planned.get(c"status")?.number()? as u16,
            planned.get(c"body")?,
        );
    }
    let route = planned.get(c"route")?;
    if !route.truthy()? {
        return patch::run(p);
    }
    let p = copy(
        p,
        &[
            ("session", v),
            ("route", route),
            ("signature", stringify(v)?),
            ("expected", stringify(route)?),
        ],
    )?;
    let guard = p.get(c"rawDeps")?.get(c"withConfigurationPreparation")?;
    if guard.truthy()? {
        let r = guard.call(
            p.get(c"rawDeps")?,
            &[v.get(c"id")?, function(p, "prepare", 0, 0, prepare)?],
        )?;
        if r.truthy()? {
            Ok(r)
        } else {
            conflict(p)
        }
    } else {
        prepare(p, &mut [])
    }
}
