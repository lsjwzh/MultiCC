use super::*;

pub(super) fn probe_child<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let ctx = fields(
        p,
        &[
            ("host", p),
            ("command", a[0]),
            ("args", a[1]),
            ("env", a[2]),
            ("output", text(p, "")?),
        ],
    )?;
    promise(ctx, |p, a| {
        let host = p.get(c"host")?;
        let cfg = fields(
            p,
            &[("env", p.get(c"env")?), ("windowsHide", flag(p, true)?)],
        )?;
        let child = host
            .get(c"spawn")?
            .call_plain(&[p.get(c"command")?, p.get(c"args")?, cfg])?;
        p.set(c"child", child)?;
        p.set(c"resolve", a[0])?;
        let capture = function(p, "", 1, 1, |p, a| {
            let output = p.get(c"output")?;
            if length(output)? < 2048 {
                p.set(c"output", cat(p, &[output, call(a[0], c"toString", &[])?])?)?;
            }
            undef(p)
        })?;
        for key in [c"stdout", c"stderr"] {
            call(child.get(key)?, c"on", &[text(p, "data")?, capture])?;
        }
        let kill = function(child, "", 0, 0, |child, _| {
            child.catch(|| call(child, c"kill", &[text(child, "SIGKILL")?]))?;
            undef(child)
        })?;
        let schedule = host.get(c"setTimeout")?;
        let schedule = if schedule.undefined()? {
            p.global()?.get(c"setTimeout")?
        } else {
            schedule
        };
        p.set(c"timer", schedule.call_plain(&[kill, num(p, 25000.)?])?)?;
        let failed = function(p, "", 0, 0, |p, _| finish_probe(p, null(p)?))?;
        let closed = function(p, "", 0, 0, |p, _| finish_probe(p, p.get(c"output")?))?;
        call(child, c"on", &[text(p, "error")?, failed])?;
        call(child, c"on", &[text(p, "close")?, closed])?;
        undef(p)
    })
}

fn finish_probe<'a>(p: L<'a>, value: L<'a>) -> Result<L<'a>> {
    clear_timer(p, p.get(c"timer")?)?;
    p.get(c"resolve")?.call_plain(&[value])
}

pub(super) fn quota_bridge<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let [app, options, extract] = [a[0], a[1], a[2]];
    if !callable(options.get(c"onRateLimit")?)? || extract.call_plain(&[obj(p)?])?.undefined()? {
        return fields(p, &[("app", app), ("options", options)]);
    }
    let hooks = call(
        p.get(c"addon")?,
        c"claudeQuotaHeaderHooks",
        &[fields(p, &[("extract", extract), ("options", options)])?],
    )?;
    let contexts = p.get(c"AsyncLocalStorage")?.construct(&[])?;
    let ctx = fields(
        p,
        &[
            ("app", app),
            ("contexts", contexts),
            ("hooks", hooks),
            ("wrapWriteHead", p.get(c"wrapWriteHead")?),
        ],
    )?;
    let attach = function(ctx, "use", 2, 2, |p, a| {
        let ctx = fields(p, &[("owner", p), ("handler", a[1])])?;
        let middleware = function(ctx, "", 3, 3, quota_middleware)?;
        call(p.get(c"app")?, c"use", &[a[0], middleware])
    })?;
    let updated = spread(options)?;
    for (name, method) in [("onActivity", c"activity"), ("onRateLimit", c"rateLimit")] {
        updated.define_key(
            text(p, name)?,
            function(ctx, name, 1, 1, move |p, a| {
                let state = call(p.get(c"contexts")?, c"getStore", &[])?;
                call(p.get(c"hooks")?, method, &[state, a[0]])
            })?,
        )?;
    }
    fields(
        p,
        &[
            ("app", fields(p, &[("use", attach)])?),
            ("options", updated),
        ],
    )
}

fn quota_middleware<'a>(ctx: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    use crate::host_methods::{env, raw, variadic_method};
    let p = ctx.get(c"owner")?;
    let res = a[1];
    let state = fields(p, &[("context", null(p)?), ("fallback", null(p)?)])?;
    let original = res.get(c"writeHead")?;
    let ctx = fields(
        p,
        &[
            ("state", state),
            ("res", res),
            ("original", original),
            ("hooks", p.get(c"hooks")?),
            ("handler", ctx.get(c"handler")?),
            ("args", array_of(p, a)?),
        ],
    )?;
    let e = env(ctx);
    let write = variadic_method(&e, ctx, "", 2, |p, a| {
        let res = p.get(c"res")?;
        let original = p.get(c"original")?;
        res.assign(c"writeHead", original)?;
        let status = a.get(1).copied().unwrap_or(undef(p)?);
        let rest = array_of(p, a.get(2..).unwrap_or_default())?;
        p.catch(|| {
            call(
                p.get(c"hooks")?,
                c"writeHead",
                &[p.get(c"state")?, res, status, rest],
            )
        })?;
        original.call(a[0], &a[1..])
    })?;
    let wrapped = p
        .get(c"wrapWriteHead")?
        .call_plain(&[raw(ctx, write.raw())])?;
    res.assign(c"writeHead", wrapped)?;
    let handler = function(ctx, "", 0, 0, |p, _| {
        let args = p.get(c"args")?;
        p.get(c"handler")?
            .call_plain(&[args.element(0)?, args.element(1)?, args.element(2)?])
    })?;
    call(p.get(c"contexts")?, c"run", &[state, handler])
}

pub(super) fn usage_queue<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let addon = p.get(c"addon")?;
    let default_now = function(p, "defaultNow", 0, 0, |p, _| date_now(p))?;
    let cache = map(p)?;
    let inflight = map(p)?;
    let queue = fields(
        p,
        &[
            ("entries", cache),
            ("inflight", inflight),
            ("defaultNow", default_now),
            ("now", default_now),
        ],
    )?;
    let before = function(p, "before", 2, 2, |p, a| {
        let first = a[0].number_hint_primitive()?;
        let second = a[1].number_hint_primitive()?;
        let earlier = if first.kind()? == sys::ValueType::napi_string
            && second.kind()? == sys::ValueType::napi_string
        {
            first.coerce_string()?.as_units() < second.coerce_string()?.as_units()
        } else {
            first.number()? < second.number()?
        };
        flag(p, earlier)
    })?;
    let fetch = function(queue, "fetch", 2, 2, |p, a| {
        let name = a[0];
        let id = a[1];
        let fetcher = p.get(c"fetchUsage")?;
        let request = async_result(p, || {
            if id.truthy()? {
                fetcher.call_plain(&[fields(p, &[("accountId", id)])?])
            } else {
                fetcher.call_plain(&[])
            }
        })?;
        let result = recover(request, p, |p, a| {
            let reason = a[0];
            let error = or(reason.optional(c"message")?, reason)?;
            fields(
                p,
                &[
                    ("status", text(p, "unavailable")?),
                    ("error", string(error)?),
                ],
            )
        })?;
        let ctx = fields(p, &[("queue", p), ("name", name)])?;
        then(result, ctx, |p, a| {
            call(
                p.get(c"queue")?.get(c"store")?,
                c"finish",
                &[p.get(c"name")?, a[0]],
            )
        })
    })?;
    let input = fields(
        p,
        &[
            ("entries", cache),
            ("inflight", inflight),
            ("before", before),
            ("fetch", fetch),
            (
                "now",
                function(queue, "now", 0, 0, |p, _| call(p, c"now", &[]))?,
            ),
            (
                "fresh",
                function(queue, "fresh", 1, 1, |p, a| {
                    flag(
                        p,
                        call(p, c"now", &[])?.number()? - a[0].get(c"at")?.number()? < 60000.,
                    )
                })?,
            ),
            (
                "resolved",
                function(p, "resolved", 1, 1, |_, a| resolved(a[0]))?,
            ),
            (
                "account",
                function(p, "account", 1, 1, |p, a| {
                    let slice = a[0].get(c"slice")?;
                    if !callable(slice)? {
                        return Err(p.type_error("name.slice is not a function"));
                    }
                    slice.call(a[0], &[num(p, 7.)?])
                })?,
            ),
        ],
    )?;
    let configured = function(queue, "configured", 0, 0, |p, _| {
        flag(p, callable(p.get(c"fetchUsage")?)?)
    })?;
    let descriptor = fields(
        p,
        &[
            ("get", configured),
            ("enumerable", flag(p, true)?),
            ("configurable", flag(p, true)?),
        ],
    )?;
    call(
        p.global()?.get(c"Object")?,
        c"defineProperty",
        &[input, text(p, "configured")?, descriptor],
    )?;
    queue.set(c"store", call(addon, c"claudeUsageCache", &[input])?)?;
    call(addon, c"claudeUsageQueueApi", &[queue])
}

pub(super) fn subscription_query<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let owner = fields(p, &[("addon", p.get(c"addon")?), ("policy", a[0])])?;
    function(owner, "query", 1, 2, |p, a| {
        async_result(p, || {
            let fetch = default_object(a[1])?.get(c"fetch")?;
            let addon = p.get(c"addon")?;
            let job = call(
                addon,
                c"accountSubscriptionStart",
                &[stringify(a[0])?, flag(p, fetch.truthy()?)?],
            )?;
            let ctx = fields(p, &[("owner", p), ("fetch", fetch)])?;
            then(job, ctx, |ctx, a| {
                let result = parse(a[0])?;
                let mode = result.get(c"mode")?;
                if mode.is_string("done")? {
                    return result.get(c"result");
                }
                let p = ctx.get(c"owner")?;
                let plan = result.get(c"plan")?;
                if mode.is_string("proxy")? {
                    let url = call(p.get(c"policy")?, c"proxyForUrl", &[plan.get(c"url")?])?;
                    let ctx = fields(p, &[("addon", p.get(c"addon")?), ("plan", plan)])?;
                    return then(url, ctx, |p, a| {
                        let plan = p.get(c"plan")?;
                        plan.assign(c"proxyUrl", or(a[0], null(p)?)?)?;
                        then(
                            call(
                                p.get(c"addon")?,
                                c"queryAccountSubscription",
                                &[stringify(plan)?],
                            )?,
                            p,
                            |_, a| parse(a[0]),
                        )
                    });
                }
                subscription_fetch(p, plan, result, ctx.get(c"fetch")?)
            })
        })
    })
}

fn subscription_fetch<'a>(p: L<'a>, plan: L<'a>, result: L<'a>, fetch: L<'a>) -> Result<L<'a>> {
    let state = fields(
        p,
        &[
            ("addon", p.get(c"addon")?),
            ("plan", plan),
            ("status", num(p, 0.)?),
            ("body", null(p)?),
        ],
    )?;
    let request = async_result(state, || {
        let options = spread(result.get(c"request")?)?;
        let abort = call(
            p.global()?.get(c"AbortSignal")?,
            c"timeout",
            &[result.get(c"timeout")?],
        )?;
        options.define_key(text(p, "signal")?, abort)?;
        let job = fetch.call_plain(&[plan.get(c"url")?, options])?;
        then(job, state, |p, a| {
            let response = a[0];
            p.set(c"status", response.get(c"status")?)?;
            if !response.get(c"ok")?.truthy()? {
                return undef(p);
            }
            then(call(response, c"json", &[])?, p, |p, a| {
                p.set(c"body", a[0])?;
                undef(p)
            })
        })
    })?;
    let caught = recover(request, state, |p, _| {
        p.set(c"status", num(p, 0.)?)?;
        undef(p)
    })?;
    then(caught, state, |p, _| {
        let input = fields(
            p,
            &[
                ("plan", p.get(c"plan")?),
                ("status", p.get(c"status")?),
                ("body", p.get(c"body")?),
                ("now", date_now(p)?),
            ],
        )?;
        parse(call(
            p.get(c"addon")?,
            c"accountSubscriptionResult",
            &[stringify(input)?],
        )?)
    })
}

pub(super) fn process_probe<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let outbound = a[0].get(c"outboundHttps")?;
    let rollout = a[0].get(c"rolloutGrew")?;
    let ctx = fields(p, &[("outbound", outbound), ("rollout", rollout)])?;
    let probe = function(ctx, "probe", 2, 2, |p, a| {
        async_result(p, || {
            let process = p.get(c"outbound")?.call_plain(&[a[0]])?;
            let process = call(
                process,
                c"catch",
                &[function(p, "", 0, 0, |p, _| flag(p, false))?],
            )?;
            let rollout = fields(p, &[("probe", p.get(c"rollout")?), ("path", a[1])])?;
            let growth = then(undef(p)?, rollout, |p, _| {
                p.get(c"probe")?.call_plain(&[p.get(c"path")?])
            })?;
            let growth = recover(growth, p, |p, _| flag(p, false))?;
            then(all(array_of(p, &[process, growth])?)?, a[0], |pid, a| {
                fields(
                    pid,
                    &[
                        ("hasOutboundConnection", a[0].element(0)?),
                        ("rolloutGrowing", a[0].element(1)?),
                        ("pid", or(pid, null(pid)?)?),
                    ],
                )
            })
        })
    })?;
    fields(
        p,
        &[
            ("probe", probe),
            ("outboundHttps", outbound),
            ("rolloutGrew", rollout),
        ],
    )
}
