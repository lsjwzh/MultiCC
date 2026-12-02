//! Doctor wire adapters and serial Promise loop. HTTP streams are a Node port.
use crate::host_api::*;
use napi_derive::napi;
fn push<'a>(a: L<'a>, v: L<'a>) -> Result<L<'a>> {
    call(a, c"push", &[v])
}
fn rows(v: L<'_>) -> Result<Vec<L<'_>>> {
    let mut out = vec![];
    v.for_each(|x| {
        out.push(x);
        Ok(())
    })?;
    Ok(out)
}
fn cat<'a>(p: L<'a>, v: &[L<'a>]) -> Result<L<'a>> {
    call(text(p, "")?, c"concat", v)
}
fn or_empty(v: L<'_>) -> Result<L<'_>> {
    if v.truthy()? {
        Ok(v)
    } else {
        text(v, "")
    }
}
fn args(v: L<'_>) -> Result<L<'_>> {
    if v.truthy()? && object(v)? {
        return Ok(v);
    }
    Ok(
        v.catch(|| json_call(v, c"parse", if v.truthy()? { v } else { text(v, "{}")? }))?
            .unwrap_or(fields(v, &[])?),
    )
}
fn history(s: L<'_>) -> Result<L<'_>> {
    s.get(c"history")
}
fn wire(s: L<'_>) -> Result<String> {
    fold_string(s.get(c"wire")?)
}
fn headers<'a>(s: L<'a>, key: L<'a>) -> Result<L<'a>> {
    if wire(s)? == "messages" {
        fields(
            s,
            &[
                ("x-api-key", key),
                ("anthropic-version", text(s, "2023-06-01")?),
            ],
        )
    } else {
        fields(s, &[])
    }
}
fn request(s: L<'_>) -> Result<L<'_>> {
    let w = wire(s)?;
    let ts = array(s)?;
    for t in rows(s.get(c"tools")?)? {
        let def = fields(
            s,
            &[
                ("name", t.get(c"name")?),
                ("description", t.get(c"description")?),
            ],
        )?;
        def.set(
            if w == "messages" {
                c"input_schema"
            } else {
                c"parameters"
            },
            t.get(c"parameters")?,
        )?;
        let def = if w == "chat_completions" {
            fields(s, &[("type", text(s, "function")?), ("function", def)])?
        } else {
            if w == "responses" {
                def.set(c"type", text(s, "function")?)?;
            }
            def
        };
        push(ts, def)?;
    }
    let r = fields(s, &[("model", s.get(c"model")?)])?;
    if w == "responses" {
        r.set(c"instructions", s.get(c"system")?)?;
        r.set(c"input", history(s)?)?;
        r.set(c"stream", flag(s, true)?)?;
        r.set(c"store", flag(s, false)?)?;
    } else {
        r.set(c"max_tokens", num(s, 8192.)?)?;
        if w == "messages" {
            r.set(c"system", s.get(c"system")?)?;
        }
        r.set(c"messages", history(s)?)?;
    }
    r.set(c"tools", ts)?;
    Ok(r)
}
fn absorb<'a>(s: L<'a>, res: L<'a>) -> Result<L<'a>> {
    let w = wire(s)?;
    let texts = array(s)?;
    let calls = array(s)?;
    if w == "chat_completions" {
        let choices = res.get(c"choices")?;
        let first = if choices.truthy()? {
            choices.get(c"0")?
        } else {
            choices
        };
        let msg = if first.truthy()? {
            first.get(c"message")?
        } else {
            first
        };
        let msg = if msg.truthy()? { msg } else { fields(s, &[])? };
        push(history(s)?, msg)?;
        let content = msg.get(c"content")?;
        if content.kind()? == sys::ValueType::napi_string {
            push(texts, content)?;
        } else if content.is_array()? {
            for b in rows(content)? {
                push(texts, or_empty(b.get(c"text")?)?)?;
            }
        }
        let cs = msg.get(c"tool_calls")?;
        if cs.truthy()? {
            for c in rows(cs)? {
                let f = c.get(c"function")?;
                push(
                    calls,
                    fields(
                        s,
                        &[
                            ("id", c.get(c"id")?),
                            ("name", if f.truthy()? { f.get(c"name")? } else { f }),
                            (
                                "args",
                                args(if f.truthy()? { f.get(c"arguments")? } else { f })?,
                            ),
                        ],
                    )?,
                )?;
            }
        }
    } else {
        let blocks = res.get(if w == "messages" {
            c"content"
        } else {
            c"output"
        })?;
        let blocks = if blocks.is_array()? {
            blocks
        } else {
            array(s)?
        };
        if w == "messages" {
            push(
                history(s)?,
                fields(s, &[("role", text(s, "assistant")?), ("content", blocks)])?,
            )?;
        }
        for b in rows(blocks)? {
            let ty = b.get(c"type")?;
            if w == "responses" && !ty.is_string("reasoning")? {
                push(history(s)?, b)?;
            }
            if w == "messages" && ty.is_string("text")? {
                push(texts, or_empty(b.get(c"text")?)?)?;
            }
            if w == "responses" && ty.is_string("message")? {
                let content = b.get(c"content")?;
                if content.truthy()? {
                    for c in rows(content)? {
                        if c.get(c"type")?.is_string("output_text")? {
                            push(texts, or_empty(c.get(c"text")?)?)?;
                        }
                    }
                }
            }
            if ty.is_string(if w == "messages" {
                "tool_use"
            } else {
                "function_call"
            })? {
                push(
                    calls,
                    fields(
                        s,
                        &[
                            (
                                "id",
                                b.get(if w == "messages" { c"id" } else { c"call_id" })?,
                            ),
                            ("name", b.get(c"name")?),
                            (
                                "args",
                                args(b.get(if w == "messages" {
                                    c"input"
                                } else {
                                    c"arguments"
                                })?)?,
                            ),
                        ],
                    )?,
                )?;
            }
        }
    }
    fields(
        s,
        &[
            (
                "text",
                call(
                    texts,
                    c"join",
                    &[text(s, if w == "messages" { "\n" } else { "" })?],
                )?,
            ),
            ("calls", calls),
        ],
    )
}
fn add_results<'a>(s: L<'a>, results: L<'a>) -> Result<L<'a>> {
    let w = wire(s)?;
    let blocks = array(s)?;
    for r in rows(results)? {
        let entry = if w == "messages" {
            fields(
                s,
                &[
                    ("type", text(s, "tool_result")?),
                    ("tool_use_id", r.get(c"id")?),
                    ("content", r.get(c"output")?),
                    (
                        "is_error",
                        if r.get(c"error")?.truthy()? {
                            r.get(c"error")?
                        } else {
                            undef(s)?
                        },
                    ),
                ],
            )?
        } else if w == "responses" {
            fields(
                s,
                &[
                    ("type", text(s, "function_call_output")?),
                    ("call_id", r.get(c"id")?),
                    ("output", r.get(c"output")?),
                ],
            )?
        } else {
            fields(
                s,
                &[
                    ("role", text(s, "tool")?),
                    ("tool_call_id", r.get(c"id")?),
                    ("content", r.get(c"output")?),
                ],
            )?
        };
        push(if w == "messages" { blocks } else { history(s)? }, entry)?;
    }
    if w == "messages" {
        push(
            history(s)?,
            fields(s, &[("role", text(s, "user")?), ("content", blocks)])?,
        )
    } else {
        undef(s)
    }
}
fn compact(s: L<'_>) -> Result<L<'_>> {
    let w = wire(s)?;
    let mut slots = vec![];
    for m in rows(history(s)?)? {
        if w == "messages" {
            if m.get(c"role")?.is_string("user")? && m.get(c"content")?.is_array()? {
                for b in rows(m.get(c"content")?)? {
                    if b.get(c"type")?.is_string("tool_result")? {
                        slots.push(b);
                    }
                }
            }
        } else if (w == "responses" && m.get(c"type")?.is_string("function_call_output")?)
            || (w == "chat_completions" && m.get(c"role")?.is_string("tool")?)
        {
            slots.push(m);
        }
    }
    let key = if w == "responses" {
        c"output"
    } else {
        c"content"
    };
    for slot in slots.iter().take(slots.len().saturating_sub(8)) {
        let v = slot.get(key)?;
        if v.kind()? == sys::ValueType::napi_string && v.get(c"length")?.number()? > 240. {
            slot.assign(
                key,
                cat(
                    s,
                    &[
                        call(v, c"slice", &[num(s, 0.)?, num(s, 240.)?])?,
                        text(s, "…[earlier output trimmed]")?,
                    ],
                )?,
            )?;
        }
    }
    undef(s)
}
fn adapter<'a>(p: L<'a>, w: &str, a: &[L<'a>]) -> Result<L<'a>> {
    let h = array(p)?;
    if w == "chat_completions" {
        push(
            h,
            fields(p, &[("role", text(p, "system")?), ("content", a[1])])?,
        )?;
    }
    let content = if w == "responses" {
        let x = array(p)?;
        push(
            x,
            fields(p, &[("type", text(p, "input_text")?), ("text", a[3])])?,
        )?;
        x
    } else {
        a[3]
    };
    push(
        h,
        fields(p, &[("role", text(p, "user")?), ("content", content)])?,
    )?;
    let s = fields(
        p,
        &[
            ("wire", text(p, w)?),
            ("model", a[0]),
            ("system", a[1]),
            ("tools", a[2]),
            ("history", h),
        ],
    )?;
    methods(
        s,
        &[
            ("headers", 1, |s, a| headers(s, a[0])),
            ("request", 0, |s, _| request(s)),
            ("absorb", 1, |s, a| absorb(s, a[0])),
            ("addResults", 1, |s, a| add_results(s, a[0])),
            ("compact", 0, |s, _| compact(s)),
        ],
    )
}
fn emit<'a>(s: L<'a>, kind: &str, extra: &[(&str, L<'a>)]) -> Result<()> {
    let e = fields(s, &[("type", text(s, kind)?), ("turn", s.get(c"turn")?)])?;
    e.spread_from(fields(s, extra)?)?;
    s.get(c"event")?.call_plain(&[e])?;
    Ok(())
}
fn outcome(s: L<'_>, done: bool, exhausted: bool) -> Result<L<'_>> {
    let r = fields(
        s,
        &[
            ("finished", flag(s, done)?),
            ("report", if done { s.get(c"report")? } else { null(s)? }),
            (
                "text",
                if exhausted {
                    text(s, "")?
                } else {
                    s.get(c"text")?
                },
            ),
            ("turns", s.get(if exhausted { c"max" } else { c"turn" })?),
        ],
    )?;
    if exhausted {
        r.set(c"exhausted", flag(s, true)?)?;
    }
    Ok(r)
}
fn result<'a>(s: L<'a>, output: L<'a>, failed: bool) -> Result<L<'a>> {
    let c = s.get(c"current")?;
    push(
        s.get(c"results")?,
        fields(
            s,
            &[
                ("id", c.get(c"id")?),
                ("output", output),
                ("error", flag(s, failed)?),
            ],
        )?,
    )?;
    emit(
        s,
        "result",
        &[
            ("name", c.get(c"name")?),
            ("error", flag(s, failed)?),
            (
                "preview",
                call(output, c"slice", &[num(s, 0.)?, num(s, 300.)?])?,
            ),
        ],
    )?;
    next_call(s)
}
fn next_call(s: L<'_>) -> Result<L<'_>> {
    let calls = s.get(c"calls")?;
    let mut i = s.get(c"index")?.number()? as u32;
    while (i as f64) < calls.get(c"length")?.number()? {
        let c = calls.element(i)?;
        i += 1;
        s.set(c"index", num(s, i as f64)?)?;
        s.set(c"current", c)?;
        let tool = call(s.get(c"byName")?, c"get", &[c.get(c"name")?])?;
        emit(
            s,
            "tool",
            &[("name", c.get(c"name")?), ("args", c.get(c"args")?)],
        )?;
        if c.get(c"name")?.is_string("finish")? {
            s.set(c"report", c.get(c"args")?)?;
            push(
                s.get(c"results")?,
                fields(s, &[("id", c.get(c"id")?), ("output", text(s, "ok")?)])?,
            )?;
            continue;
        }
        let job = async_result(s, || {
            if !tool.truthy()? {
                return Err(error_value(
                    s,
                    &format!("未知工具：{}", fold_string(c.get(c"name")?)?),
                )?
                .throw_error());
            }
            call(tool, c"run", &[c.get(c"args")?])
        })?;
        let converted = then(job, s, |s, a| {
            let v = a[0];
            if v.kind()? == sys::ValueType::napi_string {
                Ok(v)
            } else {
                call(
                    s.global()?.get(c"JSON")?,
                    c"stringify",
                    &[v, null(s)?, num(s, 1.)?],
                )
            }
        })?;
        let boxed = then(converted, s, |s, a| {
            fields(s, &[("output", a[0]), ("failed", flag(s, false)?)])
        })?;
        let boxed = recover(boxed, s, |s, a| {
            let e = a[0];
            let m = if e.truthy()? { e.get(c"message")? } else { e };
            fields(
                s,
                &[
                    (
                        "output",
                        cat(s, &[text(s, "ERROR: ")?, if m.truthy()? { m } else { e }])?,
                    ),
                    ("failed", flag(s, true)?),
                ],
            )
        })?;
        return then(boxed, s, |s, a| {
            result(s, a[0].get(c"output")?, a[0].get(c"failed")?.truthy()?)
        });
    }
    call(s.get(c"adapter")?, c"addResults", &[s.get(c"results")?])?;
    call(s.get(c"adapter")?, c"compact", &[])?;
    if s.get(c"report")?.truthy()? {
        outcome(s, true, false)
    } else {
        s.set(c"turn", num(s, s.get(c"turn")?.number()? + 1.)?)?;
        turn(s)
    }
}
fn turn(s: L<'_>) -> Result<L<'_>> {
    let max = s.get(c"max")?;
    if max.truthy()? && !(s.get(c"turn")?.number()? <= max.number()?) {
        return outcome(s, false, true);
    }
    let response = s.get(c"post")?.call_plain(&[
        s.get(c"target")?,
        call(s.get(c"adapter")?, c"request", &[])?,
        s.get(c"headers")?,
        s.get(c"timeout")?,
        s.get(c"signal")?,
    ])?;
    then(response, s, |s, a| {
        let absorbed = call(s.get(c"adapter")?, c"absorb", &[a[0]])?;
        let txt = absorbed.get(c"text")?;
        s.set(c"text", txt)?;
        if txt.truthy()? {
            emit(s, "thought", &[("text", txt)])?;
        }
        let cs = absorbed.get(c"calls")?;
        if !cs.get(c"length")?.truthy()? {
            return outcome(s, false, false);
        }
        s.set(c"calls", cs)?;
        s.set(c"index", num(s, 0.)?)?;
        s.set(c"results", array(s)?)?;
        s.set(c"report", null(s)?)?;
        next_call(s)
    })
}
fn run<'a>(api: L<'a>, o: L<'a>) -> Result<L<'a>> {
    async_result(api, || {
        let target = o.get(c"target")?;
        let w = if target.truthy()? {
            target.get(c"wireApi")?
        } else {
            target
        };
        let make = api.get(c"ADAPTERS")?.get_key(w)?;
        if !make.truthy()? {
            return Err(error_value(
                api,
                &format!("Doctor 不支持的 wire API：{}", fold_string(w)?),
            )?
            .throw_error());
        }
        let model = o.get(c"model")?;
        if !model.truthy()? {
            return Err(error_value(api, "Doctor Provider 没有可用模型")?.throw_error());
        }
        let ts = o.get(c"tools")?;
        let ad = make.call_plain(&[model, o.get(c"system")?, ts, o.get(c"user")?])?;
        let by = api.global()?.get(c"Map")?.construct(&[])?;
        for t in rows(ts)? {
            call(by, c"set", &[t.get(c"name")?, t])?;
        }
        let h = fields(
            api,
            &[
                ("Content-Type", text(api, "application/json")?),
                (
                    "Authorization",
                    cat(api, &[text(api, "Bearer ")?, target.get(c"apiKey")?])?,
                ),
            ],
        )?;
        h.spread_from(call(ad, c"headers", &[target.get(c"apiKey")?])?)?;
        let s = fields(
            api,
            &[
                ("target", target),
                ("adapter", ad),
                ("byName", by),
                ("headers", h),
                ("turn", num(api, 1.)?),
                ("max", with_default(o.get(c"maxTurns")?, num(api, 0.)?)?),
                (
                    "timeout",
                    with_default(o.get(c"timeoutMs")?, num(api, 90000.)?)?,
                ),
                ("signal", o.get(c"signal")?),
                (
                    "post",
                    with_default(o.get(c"post")?, api.get(c"postJson")?)?,
                ),
                (
                    "event",
                    with_default(
                        o.get(c"onEvent")?,
                        function(api, "noop", 0, 0, |p, _| undef(p))?,
                    )?,
                ),
            ],
        )?;
        turn(s)
    })
}
// HTTP decoding is native policy; Node only collects bounded UTF-8 stream chunks.
fn decode<'a>(p: L<'a>, a: &[L<'a>]) -> Result<L<'a>> {
    let target = a[0];
    let status = a[1];
    let media = a[2];
    let data = a[3];
    if status.number()? >= 400. {
        let mut message = cat(p, &[text(p, "HTTP ")?, status])?;
        let decoded = p.catch(|| {
            let parsed = json_call(p, c"parse", data)?;
            let e = crate::js_iteration::read(parsed, c"error")?;
            let m = if e.truthy()? {
                let m = e.get(c"message")?;
                if m.truthy()? {
                    m
                } else {
                    json_call(p, c"stringify", e)?
                }
            } else {
                e
            };
            if m.truthy()? {
                Ok(m)
            } else {
                let m = parsed.get(c"message")?;
                Ok(if m.truthy()? { m } else { message })
            }
        })?;
        if let Some(decoded) = decoded {
            message = decoded;
        } else {
            let snippet = call(data, c"slice", &[num(p, 0.)?, num(p, 200.)?])?;
            let re = p
                .global()?
                .get(c"RegExp")?
                .construct(&[text(p, "\n")?, text(p, "g")?])?;
            message = cat(
                p,
                &[
                    message,
                    text(p, ": ")?,
                    call(snippet, c"replace", &[re, text(p, " ")?])?,
                ],
            )?;
        }
        return Err(p
            .global()?
            .get(c"Error")?
            .construct(&[message])?
            .throw_error());
    }
    let re = p
        .global()?
        .get(c"RegExp")?
        .construct(&[text(p, r"^\s*(?:event:|data:)")?])?;
    let sse = call(
        string(or_empty(media)?)?,
        c"includes",
        &[text(p, "text/event-stream")?],
    )?
    .truthy()?
        || (target.get(c"wireApi")?.is_string("responses")?
            && call(re, c"test", &[data])?.truthy()?);
    let parsed = if sse {
        p.get(c"parseResponsesStream")?.call_plain(&[data])?
    } else {
        json_call(p, c"parse", data)?
    };
    let e = crate::js_iteration::read(parsed, c"error")?;
    if e.truthy()? {
        let m = e.get(c"message")?;
        return Err(p
            .global()?
            .get(c"Error")?
            .construct(&[if m.truthy()? {
                m
            } else {
                json_call(p, c"stringify", e)?
            }])?
            .throw_error());
    }
    Ok(parsed)
}
#[napi]
pub fn doctor_llm_loop_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let adapters = methods(
        p,
        &[
            ("messages", 4, |p, a| adapter(p, "messages", a)),
            ("chat_completions", 4, |p, a| {
                adapter(p, "chat_completions", a)
            }),
            ("responses", 4, |p, a| adapter(p, "responses", a)),
        ],
    )?;
    let decode = function(p, "decode", 4, 4, |p, a| decode(p, a))?;
    let post = p.get(c"createPost")?.call_plain(&[decode])?;
    let api = fields(p, &[("ADAPTERS", adapters), ("postJson", post)])?;
    api.set(
        c"runToolLoop",
        function(api, "runToolLoop", 1, 1, |p, a| run(p, a[0]))?,
    )?;
    Ok(api.raw())
}
