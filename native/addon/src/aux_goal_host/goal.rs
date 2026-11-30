use super::*;
pub(super) fn clamp<'a>(v: L<'a>, low: f64, high: f64, fallback: f64) -> Result<L<'a>> {
    let n = v
        .global()?
        .get(c"parseInt")?
        .call_plain(&[v, num(v, 10.)?])?
        .number()?;
    num(
        v,
        (if n.is_finite() { n } else { fallback }).clamp(low, high),
    )
}
pub(super) fn normalize<'a>(p: L<'a>, v: L<'a>) -> Result<L<'a>> {
    let dims = obj(p)?;
    let input = v.optional(c"dimensions")?;
    keys(p.get(c"labels")?)?.for_each(|key| {
        let val = if input.truthy()? {
            input.get_key(key)?
        } else {
            undef(p)?
        };
        let default = match s(key)?.as_str() {
            "objective" | "criteria" | "scope" | "executable" => flag(p, true)?,
            _ => undef(p)?,
        };
        dims.set_key(
            key,
            if val.kind()? == sys::ValueType::napi_boolean {
                val
            } else {
                default
            },
        )
    })?;
    fields(
        p,
        &[
            ("dimensions", dims),
            ("minScore", clamp(v.optional(c"minScore")?, 0., 100., 60.)?),
        ],
    )
}
pub(super) fn prompt<'a>(p: L<'a>, task: L<'a>, dimensions: L<'a>) -> Result<L<'a>> {
    let enabled = function(dimensions, "enabled", 1, 1, |dim, a| dim.get_key(a[0]))?;
    p.get(c"prompt")?
        .call_plain(&[p.get(c"labels")?, enabled, task])
}
fn text_array(v: L<'_>) -> Result<L<'_>> {
    let out = array(v)?;
    if v.is_array()? {
        v.for_each(|i| {
            if i.kind()? == sys::ValueType::napi_string {
                let entry = call(i, c"trim", &[])?;
                if entry.truthy()? {
                    push(out, entry)?;
                }
            }
            Ok(())
        })?;
    }
    Ok(out)
}
pub(super) fn verdict(v: L<'_>) -> Result<L<'_>> {
    let raw = string(or(v, text(v, "")?)?)?;
    let mut parsed = raw
        .catch(|| parse(call(raw, c"trim", &[])?))?
        .unwrap_or(null(v)?);
    if !parsed.truthy()? {
        let start = call(raw, c"indexOf", &[text(v, "{")?])?.number()?;
        let end = call(raw, c"lastIndexOf", &[text(v, "}")?])?.number()?;
        if start >= 0. && end > start {
            parsed = raw
                .catch(|| parse(slice(raw, start, Some(end + 1.))?))?
                .unwrap_or(null(v)?);
        }
    }
    if !parsed.truthy()? || !object(parsed)? {
        return fields(
            v,
            &[
                ("verdict", text(v, "needs_work")?),
                ("score", num(v, 0.)?),
                (
                    "issues",
                    strings(v, &["辅助 AI 未能给出可解析的结果，请人工确认或直接发送"])?,
                ),
                ("questions", array(v)?),
                ("criteria", array(v)?),
                ("revised", text(v, "")?),
                ("raw", raw),
            ],
        );
    }
    let ok = parsed.get(c"verdict")?.is_string("ok")?;
    let revised = parsed.get(c"revised")?;
    fields(
        v,
        &[
            ("verdict", text(v, if ok { "ok" } else { "needs_work" })?),
            (
                "score",
                clamp(parsed.get(c"score")?, 0., 100., if ok { 80. } else { 40. })?,
            ),
            ("issues", text_array(parsed.get(c"issues")?)?),
            ("questions", text_array(parsed.get(c"questions")?)?),
            ("criteria", text_array(parsed.get(c"criteria")?)?),
            (
                "revised",
                if revised.kind()? == sys::ValueType::napi_string {
                    call(revised, c"trim", &[])?
                } else {
                    text(v, "")?
                },
            ),
        ],
    )
}
pub(super) fn wait_ms(o: L<'_>) -> Result<f64> {
    let v = o.get(c"env")?.get(c"GOAL_PRECHECK_TIMEOUT_MS")?.number()?;
    Ok((if v == 0. || v.is_nan() {
        30000f64.max(o.get(c"timeout")?.number()? * 2.)
    } else {
        v
    })
    .max(1000.))
}
fn finish<'a>(ctx: L<'a>, body: L<'a>) -> Result<L<'a>> {
    if !ctx.get(c"settled")?.truthy()? {
        ctx.set(c"settled", flag(ctx, true)?)?;
        ctx.global()?
            .get(c"clearTimeout")?
            .call_plain(&[ctx.get(c"timer")?])?;
        ctx.catch(|| send(ctx.get(c"res")?, None, body))?;
    }
    undef(ctx)
}
pub(super) fn precheck<'a>(o: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let res = a[1];
    let body = or(a[0].get(c"body")?, obj(o)?)?;
    let task = call(or(body.get(c"task")?, text(o, "")?)?, c"trim", &[])?;
    if !task.truthy()? {
        return error(res, 400, "task required", false);
    }
    let goal = o.get(c"goal")?;
    let dims = body.get(c"dimensions")?;
    let dims = if dims.truthy()? && object(dims)? {
        normalize(root(o)?, fields(o, &[("dimensions", dims)])?)?.get(c"dimensions")?
    } else {
        goal.get(c"dimensions")?
    };
    let min = clamp(
        body.get(c"minScore")?,
        0.,
        100.,
        goal.get(c"minScore")?.number()?,
    )?;
    let wait = wait_ms(o)?;
    let ctx = fields(
        o,
        &[
            ("owner", o),
            ("res", res),
            ("dims", dims),
            ("min", min),
            ("wait", num(o, wait)?),
        ],
    )?;
    let timeout = function(ctx, "timeout", 0, 0, |ctx, _| {
        if !ctx.get(c"settled")?.truthy()? {
            ctx.set(c"settled", flag(ctx, true)?)?;
            let seconds = (ctx.get(c"wait")?.number()? / 1000.).round();
            send(ctx.get(c"res")?,None,fields(ctx,&[("ok",flag(ctx,false)?),("code",text(ctx,"AUX_TIMEOUT")?),("error",text(ctx,&format!("预检超时（辅助模型 {seconds} 秒内未返回）。请检查辅助模型的可用性与配额，或直接「用原文发送」。"))?)])?)?;
        }
        undef(ctx)
    })?;
    let timer = o
        .global()?
        .get(c"setTimeout")?
        .call_plain(&[timeout, num(o, wait)?])?;
    ctx.set(c"timer", timer)?;
    let item = fields(
        o,
        &[
            ("type", text(o, "goal_check")?),
            ("priority", text(o, "interactive")?),
            ("prompt", prompt(root(o)?, task, dims)?),
            (
                "meta",
                fields(
                    o,
                    &[
                        ("taskLen", task.get(c"length")?),
                        ("timeout", o.get(c"timeout")?),
                    ],
                )?,
            ),
        ],
    )?;
    let work = then(call(q(o)?, c"enqueue", &[item])?, ctx, |ctx, a| {
        let result = verdict(a[0].get(c"text")?)?;
        let threshold = ctx.get(c"min")?;
        if threshold.number()? > 0.
            && result.get(c"verdict")?.is_string("ok")?
            && result.get(c"score")?.number()? < threshold.number()?
        {
            result.set(c"verdict", text(ctx, "needs_work")?)?;
            call(
                result.get(c"issues")?,
                c"unshift",
                &[text(
                    ctx,
                    &format!(
                        "符合度 {} 低于设定阈值 {}",
                        s(result.get(c"score")?)?,
                        s(threshold)?
                    ),
                )?],
            )?;
        }
        finish(
            ctx,
            merged(
                ctx,
                &[
                    fields(ctx, &[("ok", flag(ctx, true)?)])?,
                    result,
                    fields(
                        ctx,
                        &[("dimensions", ctx.get(c"dims")?), ("minScore", threshold)],
                    )?,
                ],
            )?,
        )
    })?;
    recover(work, ctx, |ctx, a| {
        finish(
            ctx,
            fields(
                ctx,
                &[
                    ("ok", flag(ctx, false)?),
                    (
                        "error",
                        safe(root(ctx.get(c"owner")?)?, a[0], text(ctx, "aux failed")?)?,
                    ),
                ],
            )?,
        )
    })?;
    undef(o)
}
