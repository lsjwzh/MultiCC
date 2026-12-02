use super::*;

pub(super) fn run<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let process = p.get(c"process")?;
    let vars = process.get(c"env")?;
    let image = vars.get(c"MULTICC_IMAGE_BRIDGE")?.is_string("1")?;
    let catalog = parse(text(
        p,
        &multicc_core::router_mcp_catalog::catalog(image).to_string(),
    )?)?;
    let ctx = fields(
        p,
        &[
            ("process", process),
            ("catalog", catalog),
            ("inflight", map(p)?),
        ],
    )?;
    let lines = a[0].call_plain(&[fields(
        p,
        &[
            ("input", process.get(c"stdin")?),
            ("crlfDelay", num(p, f64::INFINITY)?),
        ],
    )?])?;
    let receive = function(ctx, "line", 1, 1, |p, a| {
        if let Some(request) = p.catch(|| parse(a[0]))? {
            let job = async_result(p, || handle(p, request))?;
            let ctx = fields(p, &[("process", p.get(c"process")?), ("request", request)])?;
            recover(job, ctx, |ctx, _| {
                let id = ctx.get(c"request")?.optional(c"id")?;
                if !id.nullish()? {
                    rpc_error(ctx, id, -32603., "Internal error")?;
                }
                undef(ctx)
            })?;
        }
        undef(p)
    })?;
    call(lines, c"on", &[text(p, "line")?, receive])?;
    undef(p)
}

fn write<'a>(p: L<'a>, message: L<'a>) -> Result<L<'a>> {
    let line = cat(p, &[stringify(message)?, text(p, "\n")?])?;
    call(p.get(c"process")?.get(c"stdout")?, c"write", &[line])?;
    undef(p)
}

fn reply<'a>(p: L<'a>, id: L<'a>, result: L<'a>) -> Result<L<'a>> {
    write(
        p,
        fields(
            p,
            &[("jsonrpc", text(p, "2.0")?), ("id", id), ("result", result)],
        )?,
    )
}

fn rpc_error<'a>(p: L<'a>, id: L<'a>, code: f64, message: &str) -> Result<L<'a>> {
    let error = fields(
        p,
        &[("code", num(p, code)?), ("message", text(p, message)?)],
    )?;
    write(
        p,
        fields(
            p,
            &[("jsonrpc", text(p, "2.0")?), ("id", id), ("error", error)],
        )?,
    )
}

fn tool_reply<'a>(p: L<'a>, id: L<'a>, result: L<'a>, failed: bool) -> Result<L<'a>> {
    let content = array_of(
        p,
        &[fields(
            p,
            &[("type", text(p, "text")?), ("text", stringify(result)?)],
        )?],
    )?;
    reply(
        p,
        id,
        fields(
            p,
            &[
                ("content", content),
                ("structuredContent", result),
                ("isError", flag(p, failed)?),
            ],
        )?,
    )
}

fn handle<'a>(p: L<'a>, request: L<'a>) -> Result<L<'a>> {
    if !request.truthy()? || !request.get(c"jsonrpc")?.is_string("2.0")? {
        return undef(p);
    }
    let method = request.get(c"method")?;
    if method.kind()? != sys::ValueType::napi_string {
        return undef(p);
    }
    if method.is_string("notifications/cancelled")? {
        let id = request.get(c"params")?.optional(c"requestId")?;
        let pending = get(p.get(c"inflight")?, id)?;
        if !pending.nullish()? {
            call(pending, c"abort", &[])?;
        }
        return undef(p);
    }
    let id = request.get(c"id")?;
    if id.nullish()? {
        return undef(p);
    }
    let params = default_object(request.get(c"params")?)?;
    match method.coerce_string()?.to_string_lossy().as_str() {
        "initialize" => initialize(p, id, params),
        "ping" => reply(p, id, obj(p)?),
        "tools/list" => reply(
            p,
            id,
            fields(p, &[("tools", p.get(c"catalog")?.get(c"tools")?)])?,
        ),
        "tools/call" => tool_call(p, id, params),
        _ => rpc_error(p, id, -32601., "Method not found"),
    }
}

fn initialize<'a>(p: L<'a>, id: L<'a>, params: L<'a>) -> Result<L<'a>> {
    let catalog = p.get(c"catalog")?;
    let tools = fields(p, &[("listChanged", flag(p, false)?)])?;
    let server = fields(
        p,
        &[
            ("name", catalog.get(c"name")?),
            ("version", catalog.get(c"version")?),
        ],
    )?;
    reply(
        p,
        id,
        fields(
            p,
            &[
                (
                    "protocolVersion",
                    or(params.get(c"protocolVersion")?, text(p, "2025-06-18")?)?,
                ),
                ("capabilities", fields(p, &[("tools", tools)])?),
                ("serverInfo", server),
            ],
        )?,
    )
}

fn lookup<'a>(p: L<'a>, name: L<'a>) -> Result<Option<L<'a>>> {
    let catalog = p.get(c"catalog")?;
    for key in [c"tools", c"hidden"] {
        let tools = catalog.get(key)?;
        for i in 0..length(tools)? {
            let label = tools.element(i)?.get(c"name")?;
            if label.equals(name)? {
                return Ok(Some(label));
            }
        }
    }
    Ok(None)
}

fn tool_call<'a>(p: L<'a>, id: L<'a>, params: L<'a>) -> Result<L<'a>> {
    let Some(name) = lookup(p, params.get(c"name")?)? else {
        return tool_reply(
            p,
            id,
            fields(
                p,
                &[("ok", flag(p, false)?), ("code", text(p, "unknown_tool")?)],
            )?,
            true,
        );
    };
    let inflight = p.get(c"inflight")?;
    let controller = p.global()?.get(c"AbortController")?.construct(&[])?;
    put(inflight, id, controller)?;
    let ctx = fields(
        p,
        &[
            ("process", p.get(c"process")?),
            ("id", id),
            ("inflight", inflight),
        ],
    )?;
    let job = async_result(ctx, || {
        let token = params.get(c"_meta")?.optional(c"progressToken")?;
        let progress = if token.nullish()? {
            null(ctx)?
        } else {
            progress_notifier(ctx, token)?
        };
        http::bridge(
            ctx,
            &mut [
                name,
                or(params.get(c"arguments")?, obj(ctx)?)?,
                controller.get(c"signal")?,
                progress,
            ],
        )
    })?;
    let completed = then(job, ctx, |p, a| tool_reply(p, p.get(c"id")?, a[0], false))?;
    let handled = recover(completed, ctx, |p, a| failure(p, p.get(c"id")?, a[0]))?;
    call(
        handled,
        c"finally",
        &[function(ctx, "", 0, 0, |p, _| {
            delete(p.get(c"inflight")?, p.get(c"id")?)?;
            undef(p)
        })?],
    )
}

fn progress_notifier<'a>(p: L<'a>, token: L<'a>) -> Result<L<'a>> {
    let state = fields(
        p,
        &[
            ("process", p.get(c"process")?),
            ("token", token),
            ("progress", num(p, 0.)?),
        ],
    )?;
    function(state, "", 1, 1, |p, a| {
        let score = num(p, p.get(c"progress")?.number()? + 1.)?;
        p.set(c"progress", score)?;
        let update = a[0];
        let message = update.optional(c"message")?;
        let message = if message.truthy()? {
            message
        } else {
            or(update.optional(c"kind")?, text(p, "worker progress")?)?
        };
        let params = fields(
            p,
            &[
                ("progressToken", p.get(c"token")?),
                ("progress", score),
                ("message", string(message)?),
            ],
        )?;
        write(
            p,
            fields(
                p,
                &[
                    ("jsonrpc", text(p, "2.0")?),
                    ("method", text(p, "notifications/progress")?),
                    ("params", params),
                ],
            )?,
        )
    })
}

fn failure<'a>(p: L<'a>, id: L<'a>, error: L<'a>) -> Result<L<'a>> {
    let interrupted = error.optional(c"name")?.is_string("AbortError")?
        || error.optional(c"code")?.is_string("tool_call_cancelled")?
        || call(
            regex(
                p,
                "terminated|abort|cancelled|stream ended without a result",
                "i",
            )?,
            c"test",
            &[string(or(error.optional(c"message")?, text(p, "")?)?)?],
        )?
        .truthy()?;
    let (code, message) = if interrupted {
        (text(p, "router_call_interrupted")?, text(p, concat!(
            "The router call ended without a terminal receipt. This does not cancel an admitted dispatch. ",
            "Call dispatch_status (filter by target_session_id if operation_id is unknown); do not re-route until the original is terminal or dispatch_cancel succeeds."
        ))?)
    } else {
        let code = error.get(c"code")?;
        let code = if code.kind()? == sys::ValueType::napi_string {
            code
        } else {
            text(p, "router_error")?
        };
        (code, or(error.get(c"message")?, code)?)
    };
    let result = fields(
        p,
        &[
            ("ok", flag(p, false)?),
            ("code", code),
            ("message", message),
        ],
    )?;
    let retryable = error.get(c"retryable")?;
    if retryable.kind()? == sys::ValueType::napi_boolean {
        result.set(c"retryable", retryable)?;
    }
    if interrupted {
        result.set(c"recovery_tool", text(p, "dispatch_status")?)?;
    }
    tool_reply(p, id, result, true)
}
