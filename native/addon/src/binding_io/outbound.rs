use super::*;

pub(super) fn shutdown_dispatcher<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(p, || {
        let dispatcher = a[0];
        dispatcher.assign(c"closed", flag(p, true)?)?;
        let agents = array_of(p, &[dispatcher.get(c"direct")?])?;
        call(dispatcher.get(c"proxies")?, c"values", &[])?.for_each(|agent| push(agents, agent))?;
        let close = if a[1].truthy()? { c"destroy" } else { c"close" };
        let mut args = Vec::new();
        if a[1].truthy()? {
            args.push(a[2]);
        }
        let jobs = array(p)?;
        agents.for_each(|agent| push(jobs, call(agent, close, &args)?))?;
        then(all(jobs)?, p, |p, _| undef(p))
    })
}

fn abortable<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(p, || {
        let signal = a[1];
        if !signal.truthy()? {
            return Ok(a[0]);
        }
        call(signal, c"throwIfAborted", &[])?;
        let state = fields(p, &[("signal", signal)])?;
        let aborted = promise(state, |p, a| {
            let signal = p.get(c"signal")?;
            let ctx = fields(p, &[("signal", signal), ("reject", a[1])])?;
            let abort = function(ctx, "", 0, 0, |p, _| {
                p.get(c"reject")?
                    .call_plain(&[p.get(c"signal")?.get(c"reason")?])
            })?;
            p.set(c"abort", abort)?;
            call(
                signal,
                c"addEventListener",
                &[text(p, "abort")?, abort, once(p)?],
            )?;
            undef(p)
        })?;
        let winner = call(
            p.global()?.get(c"Promise")?,
            c"race",
            &[array_of(p, &[a[0], aborted])?],
        )?;
        finally(winner, state, |p, _| {
            call(
                p.get(c"signal")?,
                c"removeEventListener",
                &[text(p, "abort")?, p.get(c"abort")?],
            )?;
            undef(p)
        })
    })
}

fn request<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(p, || {
        let result = (|| {
            let mut input = a[0];
            let init = default_object(a[1])?;
            let request = p.get(c"Request")?;
            if input.truthy()?
                && input.get(c"url")?.kind()? == sys::ValueType::napi_string
                && !input.instance_of(request)?
            {
                if input.get(c"bodyUsed")?.truthy()? {
                    return Err(p.type_error("请求正文已经被读取"));
                }
                input = request.construct(&[input.get(c"url")?, input])?;
            }
            let signal = init.get(c"signal")?;
            let signal = if signal.nullish()? {
                input.optional(c"signal")?
            } else {
                signal
            };
            if !signal.nullish()? {
                call(signal, c"throwIfAborted", &[])?;
            }
            let url = p.global()?.get(c"URL")?;
            let url_value =
                if input.kind()? == sys::ValueType::napi_string || input.instance_of(url)? {
                    input
                } else {
                    input.get(c"url")?
                };
            let hostname = url.construct(&[url_value])?.get(c"hostname")?;
            let hostname = call(hostname, c"toLowerCase", &[])?;
            call(
                p.get(c"addon")?,
                c"outboundRequest",
                &[p.get(c"ports")?, input, init, signal, hostname],
            )
        })();
        match result {
            Ok(value) => Ok(value),
            Err(error) => {
                let cause = p.exception_value()?.ok_or(error)?;
                if cause.truthy()? && object(cause)? {
                    cause.assign(c"multiccProxyMode", text(p, "proxy-discovery")?)?;
                }
                Err(cause.throw_error())
            }
        }
    })
}

pub(super) fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let input = a[0];
    let policy = input.get(c"policy")?;
    let dispatcher = input.get(c"dispatcher")?;
    let ctx = fields(
        p,
        &[
            ("addon", p.get(c"addon")?),
            ("process", p.get(c"process")?),
            ("policy", policy),
            ("agent", input.get(c"agent")?),
            ("dispatcher", dispatcher),
            ("Request", input.get(c"Request")?),
            (
                "ports",
                fields(
                    p,
                    &[
                        ("fetch", input.get(c"fetch")?),
                        ("policy", policy),
                        ("dispatcher", dispatcher),
                        ("abortable", function(p, "abortable", 2, 2, abortable)?),
                    ],
                )?,
            ),
        ],
    )?;
    let proxy_env = function(ctx, "getChildProxyEnv", 0, 1, |p, a| {
        async_result(p, || {
            let base = if a[0].undefined()? {
                p.get(c"process")?.get(c"env")?
            } else {
                a[0]
            };
            let owner = fields(p, &[("base", base), ("addon", p.get(c"addon")?)])?;
            then(
                call(p.get(c"policy")?, c"configuration", &[])?,
                owner,
                |p, a| {
                    call(
                        p.get(c"addon")?,
                        c"outboundChildEnv",
                        &[p.get(c"base")?, a[0]],
                    )
                },
            )
        })
    })?;
    let close = function(ctx, "close", 0, 0, |p, _| {
        async_result(p, || {
            let agent = p.get(c"agent")?;
            call(agent, c"destroy", &[])?;
            for key in [c"httpAgent", c"httpsAgent"] {
                call(agent.get(key)?, c"destroy", &[])?;
            }
            then(call(p.get(c"dispatcher")?, c"close", &[])?, p, |p, _| {
                undef(p)
            })
        })
    })?;
    let fetch = function(ctx, "outboundFetch", 1, 2, request)?;
    fetch.assign(c"close", close)?;
    fields(
        p,
        &[
            ("outboundFetch", fetch),
            ("getChildProxyEnv", proxy_env),
            ("close", close),
        ],
    )
}
