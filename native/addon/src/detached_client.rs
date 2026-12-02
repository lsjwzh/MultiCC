//! Per-caller receipt/ACK state and Promise sequencing. Node supplies transport only.
use crate::event_push_ports::util::*;
use napi_derive::napi;

fn bridge<'a>(p: L<'a>, args: L<'a>) -> Result<L<'a>> {
    p.get(c"ports")?
        .get(c"callBridge")?
        .call_plain(&[text(p, "detached_result")?, args])
}
fn read(p: L<'_>) -> Result<L<'_>> {
    bridge(p, p.get(c"args")?)
}
fn acknowledge<'a>(p: L<'a>, version: L<'a>) -> Result<L<'a>> {
    if !version.truthy()? {
        return Err(error_value(p, "result_version is required")?.throw_error());
    }
    bridge(
        p,
        copy(p.get(c"args")?, &[("acknowledge_version", version)])?,
    )
}
fn consume<'a>(p: L<'a>, handler: L<'a>) -> Result<L<'a>> {
    if !callable(handler)? {
        return Err(p.type_error("handleResult is required"));
    }
    if !p.get(c"inFlight")?.truthy()? {
        let result = async_result(p, || {
            if p.get(c"handledVersion")?.truthy()? {
                return acknowledge(p, p.get(c"handledVersion")?);
            }
            let ctx = fields(p, &[("job", p), ("handler", handler)])?;
            then(read(p)?, ctx, |ctx, a| {
                let receipt = a[0];
                if !receipt.get(c"result_version")?.truthy()? {
                    return null(ctx);
                }
                ctx.set(c"receipt", receipt)?;
                let job = ctx.get(c"job")?;
                let result = ctx.get(c"handler")?.call_plain(&[
                    receipt.get(c"result")?,
                    fields(
                        ctx,
                        &[
                            ("operationId", job.get(c"operationId")?),
                            ("resultVersion", receipt.get(c"result_version")?),
                            ("status", receipt.get(c"status")?),
                        ],
                    )?,
                ])?;
                then(result, ctx, |ctx, _| {
                    let job = ctx.get(c"job")?;
                    // Read after handler fulfillment, just as the original await does.
                    job.set(
                        c"handledVersion",
                        ctx.get(c"receipt")?.get(c"result_version")?,
                    )?;
                    acknowledge(job, job.get(c"handledVersion")?)
                })
            })
        })?;
        let result = call(
            result,
            c"finally",
            &[function(p, "", 0, 0, |p, _| {
                p.set(c"inFlight", null(p)?)?;
                undef(p)
            })?],
        )?;
        p.set(c"inFlight", result)?;
    }
    p.get(c"inFlight")
}
fn job<'a>(ports: L<'a>, id: L<'a>) -> Result<L<'a>> {
    if id.kind()? != sys::ValueType::napi_string || !id.truthy()? {
        return Err(error_value(ports, "operationId is required")?.throw_error());
    }
    let p = fields(
        ports,
        &[
            ("ports", ports),
            ("operationId", id),
            ("args", fields(ports, &[("operation_id", id)])?),
        ],
    )?;
    let api = fields(p, &[("operationId", id)])?;
    api.spread_from(methods(
        p,
        &[
            ("read", 0, |p, _| read(p)),
            ("consume", 1, |p, a| consume(p, a[0])),
            ("acknowledge", 1, |p, a| acknowledge(p, a[0])),
        ],
    )?)?;
    Ok(api)
}
fn start<'a>(p: L<'a>, spec: L<'a>) -> Result<L<'a>> {
    async_result(p, || {
        let env = p.get(c"environment")?.call_plain(&[])?;
        let base = env.get(c"MULTICC_BASE_URL")?;
        let session = env.get(c"MULTICC_SESSION_ID")?;
        if !base.truthy()? || !session.truthy()? {
            return Err(
                error_value(p, "MultiCC session environment is unavailable")?.throw_error(),
            );
        }
        let encoded = p
            .global()?
            .get(c"encodeURIComponent")?
            .call_plain(&[session])?;
        let path = cat(
            p,
            &[
                text(p, "/api/sessions/")?,
                encoded,
                text(p, "/run-detached")?,
            ],
        )?;
        let url = p.global()?.get(c"URL")?.construct(&[path, base])?;
        let opts = fields(
            p,
            &[
                ("method", text(p, "POST")?),
                (
                    "headers",
                    fields(p, &[("content-type", text(p, "application/json")?)])?,
                ),
                ("redirect", text(p, "error")?),
                ("body", stringify(spec)?),
            ],
        )?;
        then(p.get(c"fetch")?.call_plain(&[url, opts])?, p, |p, a| {
            let ctx = fields(p, &[("ports", p), ("response", a[0])])?;
            then(call(a[0], c"json", &[])?, ctx, |ctx, a| {
                let started = a[0];
                let response = ctx.get(c"response")?;
                if !response.get(c"ok")?.truthy()? || !started.get(c"ok")?.truthy()? {
                    let message = started.get(c"error")?;
                    let message = if message.truthy()? {
                        message
                    } else {
                        cat(
                            ctx,
                            &[
                                text(ctx, "run-detached failed: ")?,
                                response.get(c"status")?,
                            ],
                        )?
                    };
                    return Err(ctx
                        .global()?
                        .get(c"Error")?
                        .construct(&[message])?
                        .throw_error());
                }
                let out = spread(started)?;
                out.spread_from(job(ctx.get(c"ports")?, started.get(c"operationId")?)?)?;
                Ok(out)
            })
        })
    })
}
#[napi]
pub fn detached_client_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(methods(
        p,
        &[
            ("startDetached", 1, |p, a| start(p, a[0])),
            ("detachedJob", 1, |p, a| job(p, a[0])),
        ],
    )?
    .raw())
}
