//! CPR host transport state machine. No JavaScript policy is evaluated here.
use super::*;
mod body;
mod response;
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    let cached = ports(p)?.get(c"cprExports")?;
    if !cached.undefined()? {
        return Ok(cached);
    }
    let path = require(p, "node:path")?;
    let uuid = require(p, "node:crypto")?.get(c"randomUUID")?;
    let root = call(
        path,
        c"dirname",
        &[ports(p)?
            .get(c"resolve")?
            .call_plain(&[text(p, "cli-provider-router")?])?],
    )?;
    let hooks = ports(p)?.get(c"require")?.call_plain(&[call(
        path,
        c"join",
        &[root, text(p, "proxy/request-hook")?],
    )?])?;
    let create_hooks = hooks.get(c"createRequestHooks")?;
    let create_stage = hooks.get(c"createRequestStage")?;
    let credentials = ports(p)?.get(c"require")?.call_plain(&[call(
        path,
        c"join",
        &[root, text(p, "proxy/hop-credentials")?],
    )?])?;
    let owner = state(
        p,
        &[
            ("createHooks", create_hooks),
            ("createStage", create_stage),
            (
                "createCredentials",
                credentials.get(c"createHopCredentialStore")?,
            ),
            ("randomUUID", uuid),
        ],
    )?;
    let out = fields(
        p,
        &[
            (
                "createHandler",
                function(owner, "createHandler", 4, 4, create)?,
            ),
            ("codexRequest", function(p, "codexRequest", 1, 1, codex)?),
            (
                "authorizeManaged",
                credentials.get(c"authorizeManagedRequest")?,
            ),
            ("randomUUID", uuid),
        ],
    )?;
    ports(p)?.set(c"cprExports", out)?;
    Ok(out)
}
fn options(p: L<'_>) -> Result<L<'_>> {
    p.get(c"handler")?.get(c"options")
}
fn exchange(p: L<'_>) -> Result<L<'_>> {
    p.get(c"exchange")
}
fn exchanges(p: L<'_>) -> Result<L<'_>> {
    p.get(c"handler")?.get(c"exchanges")
}
fn policy(p: L<'_>) -> Result<L<'_>> {
    p.get(c"policy")
}
fn gone(p: L<'_>) -> Result<bool> {
    p.get(c"gone")?.truthy()
}
fn closed(p: L<'_>) -> Result<bool> {
    p.get(c"handler")?.get(c"closed")?.truthy()
}
fn settle<'a>(p: L<'a>, args: &[L<'a>]) -> Result<L<'a>> {
    p.get(c"settle")?.call_plain(args)
}
fn activity<'a>(p: L<'a>, args: &[L<'a>]) -> Result<L<'a>> {
    p.get(c"activity")?.call_plain(args)
}
fn request(p: L<'_>) -> Result<L<'_>> {
    p.get(c"request")
}
fn client(p: L<'_>) -> Result<L<'_>> {
    p.get(c"res")
}
fn reply<'a>(res: L<'a>, code: L<'a>, value: L<'a>) -> Result<L<'a>> {
    call(
        res,
        c"writeHead",
        &[
            code,
            fields(res, &[("content-type", text(res, "application/json")?)])?,
        ],
    )?;
    call(res, c"end", &[stringify(value)?])?;
    undef(res)
}
fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let hooks = p.get(c"createHooks")?.call_plain(&[a[2]])?;
    let credentials = a[2].get(c"hopCredentials")?;
    let credentials = if credentials.truthy()? {
        credentials
    } else {
        p.get(c"createCredentials")?.call_plain(&[fields(
            p,
            &[
                ("paths", a[2].get(c"paths")?),
                ("cprHome", a[2].get(c"cprHome")?),
            ],
        )?])?
    };
    let owner = state(
        p,
        &[
            ("native", a[0]),
            ("protocol", a[1]),
            ("options", a[2]),
            ("beginRequest", a[3]),
            ("hooks", hooks),
            ("credentials", credentials),
            ("exchanges", set(p)?),
            ("observed", p.global()?.get(c"WeakSet")?.construct(&[])?),
            ("closed", flag(p, false)?),
            ("createStage", p.get(c"createStage")?),
            ("randomUUID", p.get(c"randomUUID")?),
        ],
    )?;
    methods(owner, &[("handle", 2, handle), ("close", 0, close)])
}
fn close<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(p, || {
        p.set(c"closed", flag(p, true)?)?;
        let exchanges = p.get(c"exchanges")?;
        exchanges.for_each(|item| {
            call(item, c"abort", &[])?;
            Ok(())
        })?;
        let items = list(exchanges)?;
        let jobs = array(p)?;
        for i in 0..length(items)? {
            push(jobs, call(items.element(i)?, c"close", &[])?)?;
        }
        then(
            call(p.global()?.get(c"Promise")?, c"allSettled", &[jobs])?,
            p,
            |p, _| {
                clear(p.get(c"exchanges")?)?;
                undef(p)
            },
        )
    })
}
fn handle<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(p, || {
        if p.get(c"closed")?.truthy()? {
            return reply(
                a[1],
                num(p, 503.)?,
                fields(p, &[("error", text(p, "Rust CPR 已关闭")?)])?,
            );
        }
        let req = a[0];
        let res = a[1];
        let gone = flag(p, res.get(c"destroyed")?.truthy()?)?;
        let policy_value =
            p.get(c"beginRequest")?
                .call_plain(&[p.get(c"options")?, req, p.get(c"protocol")?])?;
        let request_value = policy_value.get(c"request")?;
        let settle_value = policy_value.get(c"settle")?;
        let activity_value = policy_value.get(c"activity")?;
        let prepare = policy_value.get(c"prepare")?;
        let owner = state(
            p,
            &[
                ("handler", p),
                ("req", req),
                ("res", res),
                ("gone", gone),
                ("policy", policy_value),
                ("request", request_value),
                ("settle", settle_value),
                ("activity", activity_value),
                ("prepare", prepare),
            ],
        )?;
        let disconnect = function(owner, "disconnect", 0, 0, |p, _| {
            if client(p)?.get(c"writableEnded")?.truthy()?
                || call(policy(p)?, c"terminal", &[])?.truthy()?
            {
                return undef(p);
            }
            p.set(c"gone", flag(p, true)?)?;
            call(request(p)?, c"cancel", &[])?;
            settle(p, &[text(p, "error")?, text(p, "CLIENT_DISCONNECTED")?])?;
            let exchange = exchange(p)?;
            if !exchange.nullish()? {
                call(exchange, c"abort", &[])?;
            }
            undef(p)
        })?;
        owner.set(c"disconnect", disconnect)?;
        call(res, c"once", &[text(p, "close")?, disconnect])?;
        if !has(p.get(c"observed")?, res)? {
            call(p.get(c"observed")?, c"add", &[res])?;
            call(
                res,
                c"on",
                &[text(p, "error")?, function(p, "", 0, 0, no_op)?],
            )?;
        }
        call(res, c"on", &[text(p, "error")?, disconnect])?;
        let job = async_result(owner, || then(body::read(owner, req)?, owner, route))?;
        let job = recover(job, owner, failure)?;
        finally(job, owner, cleanup)
    })
}
fn route<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    if gone(p)? {
        return undef(p);
    }
    then(call(policy(p)?, c"route", &[a[0]])?, p, |p, a| {
        let route = a[0];
        if eq(p.get(c"handler")?.get(c"protocol")?, "claude")?
            && eq(p.get(c"req")?.get(c"method")?, "HEAD")?
            && eq(route.get(c"apiPath")?, "/")?
        {
            return reply(client(p)?, num(p, 200.)?, obj(p)?);
        }
        then(
            call(
                policy(p)?,
                c"authorize",
                &[route, p.get(c"handler")?.get(c"credentials")?],
            )?,
            p,
            |p, a| {
                if !a[0].get(c"ok")?.truthy()? {
                    return reply(
                        client(p)?,
                        num(p, 401.)?,
                        fields(
                            p,
                            &[
                                ("error", text(p, "路由能力凭据无效")?),
                                ("reason", a[0].get(c"reason")?),
                            ],
                        )?,
                    );
                }
                candidate(p)
            },
        )
    })
}
fn candidate(p: L<'_>) -> Result<L<'_>> {
    if gone(p)? || closed(p)? {
        call(request(p)?, c"cancel", &[])?;
        return undef(p);
    }
    then(call(policy(p)?, c"prepareCandidate", &[])?, p, |p, a| {
        let candidate = a[0];
        if candidate.get(c"errorBody")?.truthy()? {
            return reply(
                client(p)?,
                candidate.get(c"status")?,
                candidate.get(c"errorBody")?,
            );
        }
        for key in [
            c"plan",
            c"input",
            c"provider",
            c"virtual",
            c"virtualRuntime",
            c"context",
        ] {
            p.set(key, candidate.get(key)?)?;
        }
        let plan = p.get(c"plan")?;
        p.set(c"diagnosticPlan", plan)?;
        let context = spread(p.get(c"context")?)?;
        context.set(
            c"protocol",
            text(
                p,
                if eq(p.get(c"handler")?.get(c"protocol")?, "claude")? {
                    "anthropic-messages"
                } else {
                    "openai-responses"
                },
            )?,
        )?;
        context.set(c"mode", plan.get(c"mode")?)?;
        context.set(c"body", plan.get(c"body")?)?;
        let stage = p
            .get(c"handler")?
            .get(c"createStage")?
            .call_plain(&[p.get(c"handler")?.get(c"hooks")?, context])?;
        p.set(c"stage", stage)?;
        then(call(stage, c"prepare", &[])?, p, resolve_agent)
    })
}
fn resolve_agent<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    if options(p)?.get(c"resolveUpstreamAgent")?.truthy()? {
        let resolver = options(p)?.get(c"resolveUpstreamAgent")?;
        let args = spread(p.get(c"context")?)?;
        if p.get(c"virtual")?.truthy()? {
            args.set(c"providerId", p.get(c"provider")?.get(c"id")?)?;
        }
        args.set(c"provider", p.get(c"provider")?)?;
        args.set(c"url", p.get(c"plan")?.get(c"url")?)?;
        args.set(
            c"isOfficialOAuth",
            flag(p, p.get(c"input")?.get(c"officialToken")?.truthy()?)?,
        )?;
        if callable(resolver.get(c"resolveProxyUrl")?)? {
            return then(call(resolver, c"resolveProxyUrl", &[args])?, p, |p, a| {
                p.get(c"plan")?.assign(c"proxyUrl", a[0])?;
                resolve_policy(p)
            });
        }
        return then(resolver.call_plain(&[args])?, p, |p, a| {
            if a[0].truthy()? {
                let error = error_value(p, "Rust CPR 需要出口地址接口，无法使用 Node 专属 Agent")?;
                error.assign(c"code", text(p, "RUST_CPR_EGRESS_UNSUPPORTED")?)?;
                return Err(error.throw_error());
            }
            resolve_policy(p)
        });
    }
    resolve_policy(p)
}
fn resolve_policy(p: L<'_>) -> Result<L<'_>> {
    p.set(c"attempt", num(p, 1.)?)?;
    if !p.get(c"plan")?.get(c"proxyUrl")?.truthy()? {
        return then(
            call(
                binding(p)?.get(c"outbound")?.get(c"policy")?,
                c"proxyForUrl",
                &[p.get(c"plan")?.get(c"url")?],
            )?,
            p,
            |p, a| {
                p.get(c"plan")?.assign(c"proxyUrl", or(a[0], undef(p)?)?)?;
                attempt(p)
            },
        );
    }
    attempt(p)
}
fn attempt(p: L<'_>) -> Result<L<'_>> {
    if gone(p)? {
        return undef(p);
    }
    p.get(c"input")?
        .assign(c"body", p.get(c"stage")?.get(c"text")?)?;
    then(
        p.get(c"prepare")?.call_plain(&[p.get(c"input")?])?,
        p,
        |p, a| {
            let updated = a[0].get(c"plan")?;
            updated.assign(c"proxyUrl", p.get(c"plan")?.get(c"proxyUrl")?)?;
            p.set(c"diagnosticPlan", updated)?;
            let timeout = optional_call(options(p)?, c"nativeConnectTimeoutMs", &[])?;
            if !timeout.undefined()? {
                updated.assign(c"connectTimeoutMs", timeout)?;
            }
            then(
                call(
                    p.get(c"handler")?.get(c"native")?,
                    c"cprCreateExchange",
                    &[stringify(updated)?],
                )?,
                p,
                |p, a| {
                    p.set(c"exchange", a[0])?;
                    p.set(
                        c"transportId",
                        p.get(c"handler")?.get(c"randomUUID")?.call_plain(&[])?,
                    )?;
                    call(exchanges(p)?, c"add", &[a[0]])?;
                    if gone(p)? || closed(p)? {
                        call(a[0], c"abort", &[])?;
                        return undef(p);
                    }
                    let job =
                        async_result(p, || then(call(a[0], c"open", &[])?, p, |_, a| parse(a[0])))?;
                    let job = recover(job, p, |p, a| {
                        let message = a[0].optional(c"message")?;
                        if !message.nullish()?
                            && call(message, c"startsWith", &[text(p, "MODEL_CONNECT_TIMEOUT")?])?
                                .truthy()?
                        {
                            optional_call(options(p)?, c"nativeConnectTimedOut", &[])?;
                        }
                        Err(a[0].throw_error())
                    })?;
                    then(job, p, response::head)
                },
            )
        },
    )
}
fn failure<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let error = a[0];
    if eq(error.optional(c"name")?, "ProviderProxyAdmissionError")?
        || eq(
            error.optional(c"code")?,
            "PROVIDER_PROXY_ADMISSION_REJECTED",
        )?
    {
        return Err(error.throw_error());
    }
    let failure = call(
        policy(p)?,
        c"upstreamError",
        &[error, p.get(c"diagnosticPlan")?],
    )?;
    if failure.get(c"timeout")?.truthy()? {
        let f = options(p)?.get(c"nativeStreamTimedOut")?;
        if !f.nullish()? {
            let progress = if exchange(p)?.nullish()? {
                undef(p)?
            } else {
                optional_call(exchange(p)?, c"streamProgressed", &[])?
            };
            f.call(
                options(p)?,
                &[error.get(c"message")?, flag(p, progress.is_true()?)?],
            )?;
        }
    }
    settle(
        p,
        &[
            text(p, "error")?,
            failure.get(c"code")?,
            null(p)?,
            undef(p)?,
            undef(p)?,
            failure.get(c"detail")?,
        ],
    )?;
    if gone(p)? || client(p)?.get(c"destroyed")?.truthy()? {
        return undef(p);
    }
    if client(p)?.get(c"headersSent")?.truthy()? {
        call(client(p)?, c"destroy", &[])?;
        undef(p)
    } else {
        reply(client(p)?, failure.get(c"status")?, failure.get(c"body")?)
    }
}
fn cleanup<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    call(request(p)?, c"cancel", &[])?;
    if exchange(p)?.truthy()? {
        return then(call(exchange(p)?, c"close", &[])?, p, |p, _| {
            delete(exchanges(p)?, exchange(p)?)?;
            remove_listeners(p)
        });
    }
    remove_listeners(p)
}
fn remove_listeners(p: L<'_>) -> Result<L<'_>> {
    call(
        client(p)?,
        c"removeListener",
        &[text(p, "close")?, p.get(c"disconnect")?],
    )?;
    call(
        client(p)?,
        c"removeListener",
        &[text(p, "error")?, p.get(c"disconnect")?],
    )?;
    undef(p)
}
fn codex<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let p = state(p, &[("handle", a[0])])?;
    function(p, "", 2, 2, |p, a| {
        let owner = state(p, &[("req", a[0])])?;
        let get = function(owner, "get", 2, 2, |p, a| {
            if eq(a[1], "url")? {
                let req = p.get(c"req")?;
                let encode = p.global()?.get(c"encodeURIComponent")?;
                let provider = encode.call_plain(&[req.get(c"params")?.get(c"providerId")?])?;
                let session = if req.get(c"params")?.get(c"sessionId")?.truthy()? {
                    cat(
                        p,
                        &[
                            encode.call_plain(&[req.get(c"params")?.get(c"sessionId")?])?,
                            text(p, "/")?,
                            encode.call_plain(&[req.get(c"params")?.get(c"role")?])?,
                            text(p, "/")?,
                        ],
                    )?
                } else {
                    text(p, "")?
                };
                return cat(
                    p,
                    &[
                        text(p, "/")?,
                        provider,
                        text(p, "/")?,
                        session,
                        text(p, "responses")?,
                    ],
                );
            }
            proxy_member(p, a[0], a[1])
        })?;
        p.get(c"handle")?.call_plain(&[
            p.global()?
                .get(c"Proxy")?
                .construct(&[a[0], fields(p, &[("get", get)])?])?,
            a[1],
        ])
    })
}
