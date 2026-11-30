use super::*;

pub(super) fn execute<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(p, || {
        let tool = a[1];
        let name = tool
            .string()?
            .map(|s| s.to_string_lossy())
            .unwrap_or_default();
        let args = default_object(a[2])?;
        let options = default_object(a[3])?;
        let j = fields(
            p,
            &[
                ("runtime", p),
                ("tool", tool),
                ("token", a[0]),
                ("args", args),
                ("options", options),
            ],
        )?;
        if matches!(
            name.as_str(),
            "list_secrets"
                | "request_secret_input"
                | "run_with_secrets"
                | "http_request_with_secret"
        ) {
            let c = context_for(p, &mut [a[0]])?;
            let names = match name.as_str() {
                "run_with_secrets" => args.optional(c"secrets")?,
                "http_request_with_secret" => {
                    let host = p.get(c"options")?.get(c"secretTools")?;
                    if callable(host.optional(c"namesForHttp")?)? {
                        or(call(host, c"namesForHttp", &[args])?, array(p)?)?
                    } else {
                        array(p)?
                    }
                }
                _ => array_of(p, &[args.optional(c"name")?])?,
            };
            return call(
                p.get(c"host")?.get(c"audit")?,
                c"call",
                &[
                    tool,
                    copy(c, &[("source", text(p, "mcp")?)])?,
                    names,
                    function(j, "execute", 0, 0, |j, _| async_result(j, || run(j)))?,
                ],
            );
        }
        run(j)
    })
}

fn run(j: L<'_>) -> Result<L<'_>> {
    let p = rt(j)?;
    let tool = j
        .get(c"tool")?
        .string()?
        .map(|v| v.to_string_lossy())
        .unwrap_or_default();
    let handler: fn(L<'_>) -> Result<L<'_>> = match tool.as_str() {
        "wait_for_user_answer" | "request_user_input" => question,
        "request_secret_input" => secret_input,
        "list_secrets" => secret_list,
        "http_request_with_secret" | "run_with_secrets" => secret_call,
        "get_task_context" => task_context,
        "detached_result" => detached,
        "generate_image" => image,
        "wait_for_external_result" => external::register,
        "cancel_external_wait" | "get_external_wait" => external::inspect,
        "route_task" | "dispatch_master" => admission::route,
        "dispatch_cancel" => dispatch::cancel,
        "dispatch_status" => status::status,
        "dispatch_slave" => dispatch::receipt,
        "list_machines" => remote::machines,
        _ => return fail(p, "unknown_tool", "unknown router tool", 404),
    };
    if !object(args(j)?)? || args(j)?.is_array()? {
        return invalid(p, "tool arguments must be an object");
    }
    j.set(c"context", context_for(p, &mut [j.get(c"token")?])?)?;
    handler(j)
}

fn question(j: L<'_>) -> Result<L<'_>> {
    let spec = fields(
        j,
        &[
            ("sessionId", caller(j)?),
            ("turnId", ctx(j)?.get(c"turnId")?),
            ("args", args(j)?),
        ],
    )?;
    let plan = parse(call(
        rt(j)?.get(c"host")?.get(c"addon")?,
        c"sessionQuestionRequest",
        &[text(j, "toolSignal")?, stringify(spec)?],
    )?)?;
    let err = plan.get(c"error")?;
    if err.truthy()? {
        return fail(
            rt(j)?,
            &s(err.get(c"code")?)?,
            &s(err.get(c"message")?)?,
            err.get(c"status")?.number()? as i32,
        );
    }
    record_question(j, plan.get(c"signal")?)
}
fn secret_input(j: L<'_>) -> Result<L<'_>> {
    allowed(j, &["name", "question", "reason"])?;
    let a = args(j)?;
    let p = rt(j)?;
    let name = trimmed(a.get(c"name")?)?;
    if !matches(name, "^[A-Za-z_][A-Za-z0-9_]{0,63}$")? {
        return invalid(
            p,
            "name must be a valid env var identifier ([A-Za-z_][A-Za-z0-9_]*) and 1-64 characters",
        );
    }
    let question = clean(p, a.get(c"question")?, "question", 16384)?;
    let reason = opt_text(p, a.get(c"reason")?, "reason", 4096)?;
    let sid = caller(j)?;
    let turn = ctx(j)?.get(c"turnId")?;
    let hash = stable(p, &[sid, turn, text(j, "secret")?, name, question, reason])?;
    record_question(
        j,
        fields(
            j,
            &[
                ("requestId", cat(j, &[text(j, "usrq-")?, hash])?),
                ("sessionId", sid),
                ("turnId", turn),
                ("question", question),
                ("reason", reason),
                ("options", array(j)?),
                ("allowMultiple", flag(j, false)?),
                ("inputType", text(j, "secret")?),
                ("secretName", name),
            ],
        )?,
    )
}
fn record_question<'a>(j: L<'a>, signal: L<'a>) -> Result<L<'a>> {
    j.set(c"signal", signal)?;
    then(port(j, c"recordUserInput", &[signal])?, j, |j, a| {
        let v = a[0];
        let signal = j.get(c"signal")?;
        if !v.optional(c"ok")?.is_true()? {
            return fail(
                rt(j)?,
                &s(fallback(
                    v.optional(c"code")?,
                    "user_input_signal_rejected".into(),
                )?)?,
                &s(fallback(
                    v.optional(c"error")?,
                    "user input signal was rejected".into(),
                )?)?,
                fallback(v.optional(c"statusCode")?, V::Number(409.))?.number()? as i32,
            );
        }
        let secret = signal.get(c"inputType")?.is_string("secret")?;
        let status = if secret {
            "waiting_secret_input_recorded"
        } else {
            "waiting_reply_signal_recorded"
        };
        let instruction = if secret {
            "A secure local input dialog is now shown to the user. Tell the user the dialog is open and stop this turn without running more tools. The value they type is saved directly into the local MultiCC vault and is NEVER returned to you, logged, or sent through any LLM API; the next user message only confirms the entry name is stored."
        } else {
            "Present the recorded question to the user as the final response and stop this turn."
        };
        let out = ok_fields(
            j,
            &[
                ("request_id", signal.get(c"requestId")?),
                ("status", text(j, status)?),
                ("duplicate", flag(j, v.get(c"duplicate")?.is_true()?)?),
                ("instruction", text(j, instruction)?),
            ],
        )?;
        if secret {
            out.set(c"secret_name", signal.get(c"secretName")?)?;
        }
        Ok(out)
    })
}
fn secret_list(j: L<'_>) -> Result<L<'_>> {
    allowed(j, &[])?;
    let list = opts(j)?.get(c"listSecrets")?;
    let out = array(j)?;
    if callable(list)? {
        let entries = list.call_plain(&[])?;
        if entries.is_array()? {
            entries.for_each(|e| {
                let name = string_or_empty(e.get(c"name")?)?;
                let item = fields(
                    e,
                    &[
                        ("name", name),
                        ("description", string_or_empty(e.get(c"description")?)?),
                        ("updatedAt", absent(e.get(c"updatedAt")?)?),
                    ],
                )?;
                if name.truthy()? {
                    push(out, item)?;
                }
                Ok(())
            })?;
        }
    }
    ok_fields(j, &[("secrets", out)])
}
fn secret_call(j: L<'_>) -> Result<L<'_>> {
    let k = if j.get(c"tool")?.is_string("run_with_secrets")? {
        c"runWithSecrets"
    } else {
        c"httpRequestWithSecret"
    };
    let host = opts(j)?.get(c"secretTools")?;
    if !callable(host.optional(k)?)? {
        return fail(
            rt(j)?,
            "secret_tools_unavailable",
            "secret tools are not configured on this host",
            501,
        );
    }
    recover(
        async_result(j, || {
            call(host, k, &[ctx(j)?, args(j)?, j.get(c"options")?])
        })?,
        j,
        |j, a| {
            let e = a[0];
            if e.optional(c"secretToolError")?.truthy()? {
                return fail(
                    rt(j)?,
                    &s(e.get(c"code")?)?,
                    &s(e.get(c"message")?)?,
                    fallback(e.get(c"statusCode")?, V::Number(400.))?.number()? as i32,
                );
            }
            Err(e.throw_error())
        },
    )
}
fn task_context(j: L<'_>) -> Result<L<'_>> {
    allowed(j, &["task_id", "before", "message_id", "offset", "limit"])?;
    let a = args(j)?;
    for (key, label) in [
        (c"task_id", "task_id"),
        (c"before", "before"),
        (c"message_id", "message_id"),
    ] {
        let v = a.get(key)?;
        if !v.undefined()? && (v.string()?.is_none() || !matches(v, r"^[\w.:-]{1,400}$")?) {
            return invalid(rt(j)?, &format!("invalid {label}"));
        }
    }
    let limit = a.get(c"limit")?;
    let offset = a.get(c"offset")?;
    if (!limit.undefined()? && (!integer(limit)? || !(1. ..=50.).contains(&limit.number()?)))
        || (!offset.undefined()?
            && (!safe_integer(offset)?
                || offset.number()? < 0.
                || !a.get(c"message_id")?.truthy()?))
    {
        return invalid(rt(j)?, "invalid pagination");
    }
    then(port(j, c"getTaskContext", &[ctx(j)?, a])?, j, |j, a| {
        if a[0].truthy()? {
            Ok(a[0])
        } else {
            fail(
                rt(j)?,
                "task_context_unavailable",
                "task context is unavailable",
                404,
            )
        }
    })
}
fn detached(j: L<'_>) -> Result<L<'_>> {
    allowed(j, &["operation_id", "acknowledge_version"])?;
    let a = args(j)?;
    let p = rt(j)?;
    let op = a.get(c"operation_id")?;
    if op.string()?.is_none() {
        return invalid(p, "operation_id must be a string");
    }
    let op = id(p, op, "operation_id")?;
    let v = a.get(c"acknowledge_version")?;
    if !v.undefined()? && (v.string()?.is_none() || !matches(v, "^[a-f0-9]{64}$")?) {
        return invalid(p, "acknowledge_version must be the returned result_version");
    }
    then(
        port(j, c"detachedResult", &[caller(j)?, op, v])?,
        j,
        |j, a| {
            if a[0].get(c"ok")?.truthy()? {
                return Ok(a[0]);
            }
            let code = s(a[0].get(c"code")?)?;
            fail(
                rt(j)?,
                &code,
                &code,
                if code == "detached_operation_not_found" {
                    404
                } else {
                    409
                },
            )
        },
    )
}
fn image(j: L<'_>) -> Result<L<'_>> {
    allowed(j, &["prompt", "reference_image_paths"])?;
    let a = args(j)?;
    let p = rt(j)?;
    let prompt = clean(p, a.get(c"prompt")?, "prompt", 16384)?;
    let paths = coalesce(a.get(c"reference_image_paths")?, array(j)?)?;
    if !paths.is_array()? || length(paths)? > 4 {
        return invalid(p, "reference_image_paths is invalid");
    }
    paths.for_each(|v| {
        if v.string()?.is_none() || length(v)? > 1024 {
            invalid(p, "reference_image_paths is invalid")
        } else {
            Ok(())
        }
    })?;
    let bridge = opts(j)?.get(c"imageBridge")?;
    let session = get(opts(j)?.get(c"records")?, caller(j)?)?;
    if !callable(bridge.optional(c"isEligible")?)?
        || !call(bridge, c"isEligible", &[session])?.truthy()?
    {
        return fail(
            p,
            "image_generation_unavailable",
            "image generation is unavailable for this session",
            409,
        );
    }
    let req = fields(
        j,
        &[
            ("prompt", prompt),
            ("referenceImagePaths", paths),
            ("session", session),
            ("context", ctx(j)?),
            ("signal", j.get(c"options")?.get(c"signal")?),
        ],
    )?;
    recover(
        async_result(j, || call(bridge, c"generate", &[req]))?,
        j,
        |j, a| {
            let v = a[0].optional(c"code")?;
            let code = if v.string()?.is_some()
                && matches(v, "^image_generation_|^tool_call_cancelled$")?
            {
                s(v)?
            } else {
                "image_generation_failed".into()
            };
            let (msg, status) = match code.as_str() {
                "tool_call_cancelled" => ("image generation was cancelled", 499),
                "image_generation_busy" => ("image generation is busy; retry shortly", 409),
                _ => ("image generation could not be completed", 409),
            };
            fail(rt(j)?, &code, msg, status)
        },
    )
}
