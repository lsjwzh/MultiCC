//! One logical request may recover once after a rejected managed OAuth credential.
//! AsyncLocalStorage associates events with their request and survives Promise boundaries.
use super::oauth_response as response;
use super::*;

#[napi]
pub fn provider_oauth_recovery_api(
    env: napi::Env,
    ports: napi::bindgen_prelude::Unknown<'_>,
) -> Result<sys::napi_value> {
    let ports = L::new(&env, ports);
    Ok(defaulted_methods(
        ports,
        &[("createClaudeOAuthProxyRecovery", 1, 2, |p, a| {
            create(p, a[0], default_object(a[1])?)
        })],
    )?
    .raw())
}
fn create<'a>(ports: L<'a>, app: L<'a>, opts: L<'a>) -> Result<L<'a>> {
    if !callable(opts.get(c"recoverOfficialCredential")?)?
        || !callable(opts.get(c"readOfficialCredential")?)?
    {
        return fields(ports, &[("app", app), ("options", opts)]);
    }
    let state = fields(
        ports,
        &[
            ("ports", ports),
            ("app", app),
            ("options", opts),
            ("contexts", ports.get(c"AsyncLocalStorage")?.construct(&[])?),
        ],
    )?;
    let app = methods(
        state,
        &[("use", 2, |s, a| {
            let owner = copy(s, &[("handler", a[1])])?;
            let handler = function(owner, "", 3, 3, |p, a| {
                async_result(p, || {
                    let logical = fields(
                        p,
                        &[
                            ("started", flag(p, false)?),
                            ("replayable", flag(p, true)?),
                            ("chunks", array(p)?),
                            ("requestBytes", num(p, 0.)?),
                        ],
                    )?;
                    let request = copy(
                        p,
                        &[
                            ("logical", logical),
                            ("req", a[0]),
                            ("res", a[1]),
                            ("next", a[2]),
                        ],
                    )?;
                    attempt(request, false)
                })
            })?;
            call(s.get(c"app")?, c"use", &[a[0], handler])
        })],
    )?;
    let options = spread(opts)?;
    options.set(
        c"readOfficialCredential",
        function(state, "readOfficialCredential", 1, 1, |s, a| {
            async_result(s, || {
                let owner = copy(s, &[("arg", a[0])])?;
                let value = call(s.get(c"options")?, c"readOfficialCredential", &[a[0]])?;
                then(value, owner, |s, a| {
                    let state = call(s.get(c"contexts")?, c"getStore", &[])?;
                    let arg = s.get(c"arg")?;
                    if state.truthy()?
                        && object(arg)?
                        && arg.get(c"accountId")?.truthy()?
                        && a[0].optional(c"token")?.truthy()?
                    {
                        state.set(
                            c"credential",
                            fields(s, &[("arg", arg), ("token", a[0].get(c"token")?)])?,
                        )?;
                    }
                    Ok(a[0])
                })
            })
        })?,
    )?;
    for name in ["onActivity", "onUsageEvent"] {
        let key = text(state, name)?;
        if callable(opts.get_key(key)?)? {
            let owner = copy(state, &[("name", key)])?;
            options.set_key(key, function(owner, "", 1, 1, |s, a| observe(s, a[0]))?)?;
        }
    }
    fields(ports, &[("app", app), ("options", options)])
}

fn observe<'a>(p: L<'a>, event: L<'a>) -> Result<L<'a>> {
    let state = call(p.get(c"contexts")?, c"getStore", &[])?;
    let name = p.get(c"name")?;
    if state.optional(c"holding")?.truthy()?
        && (eq(name, "onUsageEvent")? || !eq(event.get(c"phase")?, "request")?)
    {
        push(state.get(c"deferred")?, array_of(p, &[name, event])?)?;
        return undef(p);
    }
    if eq(name, "onActivity")? && eq(event.get(c"phase")?, "request")? && state.truthy()? {
        let logical = state.get(c"logical")?;
        if logical.get(c"started")?.truthy()? {
            return undef(p);
        }
        logical.set(c"started", flag(p, true)?)?;
    }
    let opts = p.get(c"options")?;
    let listener = opts.get_key(name)?;
    if listener.nullish()? {
        undef(p)
    } else {
        listener.call(opts, &[event])
    }
}
pub(super) fn flush_events(s: L<'_>, disconnected: bool) -> Result<()> {
    let deferred = call(s.get(c"deferred")?, c"splice", &[num(s, 0.)?])?;
    let opts = s.get(c"options")?;
    deferred.for_each(|pair| {
        let name = pair.element(0)?;
        let event = pair.element(1)?;
        let event = if disconnected && eq(name, "onUsageEvent")? {
            copy(
                event,
                &[
                    ("status", text(s, "error")?),
                    ("statusCode", undef(s)?),
                    ("errorCode", text(s, "DOWNSTREAM_DISCONNECT")?),
                ],
            )?
        } else {
            event
        };
        s.catch(|| {
            let listener = opts.get_key(name)?;
            if listener.nullish()? {
                undef(s)
            } else {
                listener.call(opts, &[event])
            }
        })?;
        Ok(())
    })
}
fn attempt<'a>(owner: L<'a>, retry: bool) -> Result<L<'a>> {
    let state = copy(
        owner,
        &[
            ("holding", flag(owner, false)?),
            ("deferred", array(owner)?),
            ("credential", null(owner)?),
            ("retry", flag(owner, retry)?),
            ("owner", owner),
        ],
    )?;
    response::install(state)?;
    let operation = async_result(state, || {
        let logical = state.get(c"logical")?;
        let capture = function(state, "capture", 1, 1, |s, a| {
            let logical = s.get(c"logical")?;
            let size = logical.get(c"requestBytes")?.number()? + a[0].get(c"length")?.number()?;
            logical.set(c"requestBytes", num(s, size)?)?;
            if logical.get(c"replayable")?.truthy()? && size <= 50. * 1024. * 1024. {
                push(
                    logical.get(c"chunks")?,
                    call(root(s)?.get(c"Buffer")?, c"from", &[a[0]])?,
                )?;
            } else {
                logical.set(c"replayable", flag(s, false)?)?;
                logical.set(c"chunks", array(s)?)?;
            }
            undef(s)
        })?;
        let request = call(
            root(state)?,
            c"requestStream",
            &[
                state.get(c"req")?,
                if retry {
                    logical.get(c"chunks")?
                } else {
                    null(state)?
                },
                capture,
            ],
        )?;
        let promise = call(
            state.get(c"contexts")?,
            c"run",
            &[
                state,
                state.get(c"handler")?,
                request,
                state.get(c"sink")?,
                state.get(c"next")?,
            ],
        )?;
        let done = then(promise, state, |s, _| s.get(c"done"))?;
        then(done, state, |s, a| decide(s, a[0]))
    })?;
    let disposed = call(
        resolved(operation)?,
        c"finally",
        &[function(state, "dispose", 0, 0, |s, _| {
            response::dispose(s)
        })?],
    )?;
    then(disposed, state, |s, a| {
        if a[0].is_true()? {
            attempt(s.get(c"owner")?, true)
        } else {
            undef(s)
        }
    })
}
fn can_send(s: L<'_>) -> Result<bool> {
    let res = s.get(c"res")?;
    Ok(!res.get(c"destroyed")?.truthy()? && !res.get(c"headersSent")?.truthy()?)
}
fn decide<'a>(s: L<'a>, complete: L<'a>) -> Result<L<'a>> {
    if !s.get(c"holding")?.truthy()? {
        return undef(s);
    }
    s.set(c"complete", complete)?;
    let status = s.get(c"sink")?.get(c"statusCode")?.number()?;
    let auth = status == 401.
        || (status == 403.
            && call(
                regex(s, "OAuth (?:access )?token (?:has been |was )?revoked", "i")?,
                c"test",
                &[response::body(s)?],
            )?
            .truthy()?);
    if complete.truthy()?
        && s.get(c"logical")?.get(c"replayable")?.truthy()?
        && auth
        && can_send(s)?
    {
        let credential = s.get(c"credential")?;
        let result = async_result(s, || {
            call(
                s.get(c"options")?,
                c"recoverOfficialCredential",
                &[credential.get(c"arg")?, credential.get(c"token")?],
            )
        })?;
        let recovery = recover(result, s, |s, _| undef(s))?;
        return then(recovery, s, |s, a| {
            let token = a[0].optional(c"token")?;
            if token.truthy()?
                && !token.equals(s.get(c"credential")?.get(c"token")?)?
                && can_send(s)?
            {
                s.set(c"deferred", array(s)?)?;
                return flag(s, true);
            }
            finish(s)
        });
    }
    finish(s)
}
fn finish(s: L<'_>) -> Result<L<'_>> {
    let res = s.get(c"res")?;
    if !res.get(c"destroyed")?.truthy()? {
        response::flush(s)?;
        let key = if s.get(c"complete")?.truthy()? {
            c"end"
        } else {
            c"destroy"
        };
        call(res, key, &[])?;
    }
    undef(s)
}
