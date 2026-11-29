use super::*;
use std::ffi::CStr;

fn trim(v: L<'_>) -> Result<L<'_>> {
    call(string(v)?, c"trim", &[])
}
fn query(q: L<'_>) -> Result<L<'_>> {
    let mut v = q.optional(c"q")?;
    if v.nullish()? {
        v = q.optional(c"query")?
    }
    trim(coalesce(v, text(q, "")?)?)
}
fn dir<'a>(q: L<'a>, key: &CStr) -> Result<L<'a>> {
    trim(or(q.optional(key)?, text(q, "")?)?)
}
fn csv(v: L<'_>) -> Result<L<'_>> {
    let items = call(
        string(coalesce(v, text(v, "")?)?)?,
        c"split",
        &[text(v, ",")?],
    )?;
    let out = array(v)?;
    items.for_each(|item| {
        let entry = call(item, c"trim", &[])?;
        if entry.truthy()? {
            push(out, entry)?
        }
        Ok(())
    })?;
    if length(out)? > 0 {
        Ok(out)
    } else {
        null(v)
    }
}
fn aliases<'a>(q: L<'a>, a: &CStr, b: &CStr) -> Result<L<'a>> {
    let v = csv(q.optional(a)?)?;
    if v.truthy()? {
        Ok(v)
    } else {
        csv(q.optional(b)?)
    }
}
fn limit(q: L<'_>) -> Result<L<'_>> {
    let v = string(coalesce(q.optional(c"limit")?, text(q, "")?)?)?;
    let parsed = call(q.global()?.get(c"Number")?, c"parseInt", &[v, num(q, 10.)?])?.number()?;
    let n = if parsed.is_finite() && parsed > 0. {
        parsed.min(rules::MAX_LIMIT as f64)
    } else {
        rules::DEFAULT_LIMIT as f64
    };
    num(q, n)
}
fn too_long<'a>(res: L<'a>, message: &str, max: usize) -> Result<L<'a>> {
    send(
        res,
        Some(400),
        fields(
            res,
            &[
                ("error", text(res, message)?),
                ("maxLength", num(res, max as f64)?),
            ],
        )?,
    )
}
fn empty<'a>(q: L<'a>, res: L<'a>, warming: Option<bool>) -> Result<L<'a>> {
    let body = fields(
        q,
        &[
            ("ok", flag(q, true)?),
            ("query", text(q, "")?),
            ("count", num(q, 0.)?),
            ("results", array(q)?),
        ],
    )?;
    if let Some(w) = warming {
        body.set(c"warming", flag(q, w)?)?
    }
    send(res, None, body)
}
pub(super) fn board<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let q = a[0].get(c"query")?;
    let res = a[1];
    let text = query(q)?;
    if !text.truthy()? {
        return empty(q, res, None);
    }
    if length(text)? as usize > rules::MAX_QUERY_CHARS {
        return too_long(res, "query_too_long", rules::MAX_QUERY_CHARS);
    }
    let input = fields(
        p,
        &[
            ("query", text),
            ("limit", limit(q)?),
            ("dirId", or(dir(q, c"dirId")?, null(q)?)?),
            ("dirIds", csv(q.optional(c"dirIds")?)?),
            ("statuses", csv(q.optional(c"statuses")?)?),
            (
                "minScore",
                or(
                    q.global()?
                        .get(c"Number")?
                        .call_plain(&[q.optional(c"minScore")?])?,
                    num(q, 0.)?,
                )?,
            ),
        ],
    )?;
    then(search_board(p, input)?, res, |res, a| {
        let target = call(res, c"status", &[a[0].get(c"status")?])?;
        send(target, None, a[0].get(c"body")?)
    })
}
pub(super) fn messages<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let q = a[0].get(c"query")?;
    let res = a[1];
    let term = query(q)?;
    let state = scope(p)?;
    if state.optional(c"unavailable")?.truthy()? {
        return error(res, 503, "message_search_unavailable", false);
    }
    let warming = state.get(c"warming")?.is_true()?;
    if !term.truthy()? {
        return empty(q, res, Some(warming));
    }
    if length(term)? as usize > rules::MAX_QUERY_CHARS {
        return too_long(res, "query_too_long", rules::MAX_QUERY_CHARS);
    }
    let result = p.catch(|| {
        let kinds = aliases(q, c"role", c"kinds")?;
        let refs = aliases(q, c"session", c"sessions")?;
        let dir_id = dir(q, c"dirId")?;
        let task_id = dir(q, c"taskId")?;
        if length(dir_id)? as usize > rules::MAX_FILTER_CHARS
            || length(task_id)? as usize > rules::MAX_FILTER_CHARS
        {
            return too_long(res, "filter_too_long", rules::MAX_FILTER_CHARS);
        }
        let hits = find(
            p,
            fields(
                q,
                &[
                    ("text", term),
                    ("limit", limit(q)?),
                    ("kinds", kinds),
                    ("refIds", refs),
                    ("dirId", dir_id),
                    ("taskId", task_id),
                ],
            )?,
        )?;
        send(
            res,
            None,
            fields(
                q,
                &[
                    ("ok", flag(q, true)?),
                    ("query", term),
                    ("count", hits.get(c"length")?),
                    ("mode", text(q, "message")?),
                    ("warming", flag(q, warming)?),
                    ("results", hits),
                ],
            )?,
        )
    })?;
    match result {
        Some(v) => Ok(v),
        None => error(res, 503, "message_search_unavailable", false),
    }
}
