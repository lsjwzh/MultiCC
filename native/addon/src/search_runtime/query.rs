use super::*;

pub(super) fn search<'a>(s: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let corpus = s.get(c"corpus")?;
    let (mode, reason) = if !corpus.truthy()? {
        (
            "unavailable",
            or(s.get(c"opened")?.get(c"reason")?, text(s, "unavailable")?)?,
        )
    } else {
        match call(corpus, c"search", &[options]) {
            Ok(v) => return Ok(v),
            Err(e) => {
                let cause = caught_value(s, e)?;
                failure(s, "search_failed", cause, None)?;
                (
                    "error",
                    or(cause.optional(c"message")?, text(s, "search failed")?)?,
                )
            }
        }
    };
    fields(
        s,
        &[
            ("mode", text(s, mode)?),
            ("terms", array(s)?),
            ("results", array(s)?),
            ("reason", reason),
        ],
    )
}
pub(super) fn find<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let q = default_object(a[0])?;
    let max = root(s)?.get(c"MAX_LIMIT")?.number()?;
    let requested = with_default(q.get(c"limit")?, num(s, HITS)?)?
        .number()?
        .floor();
    let wanted = (if requested.is_nan() || requested == 0. {
        HITS
    } else {
        requested
    })
    .clamp(1., max);
    let opts = fields(
        s,
        &[
            ("text", with_default(q.get(c"text")?, text(s, "")?)?),
            ("limit", num(s, (wanted * 4.).min(max))?),
            (
                "kinds",
                with_default(q.get(c"kinds")?, strings(s, &["user", "assistant"])?)?,
            ),
        ],
    )?;
    for key in [c"refIds", c"excludeRefIds", c"dirId", c"taskId"] {
        let value = q.get(key)?;
        let v = if !value.truthy()? {
            undef(s)?
        } else if key == c"dirId" || key == c"taskId" {
            string(value)?
        } else {
            value
        };
        opts.set(key, v)?;
    }
    let result = search(s, opts)?;
    let hits = array(s)?;
    or(result.get(c"results")?, array(s)?)?.for_each(|r| {
        let empty = text(s, "")?;
        let row = fields(
            s,
            &[
                ("sessionId", string(or(r.get(c"refId")?, empty)?)?),
                ("messageId", or(r.get(c"itemId")?, empty)?),
                ("kind", or(r.get(c"kind")?, empty)?),
            ],
        )?;
        for k in [c"dirId", c"taskId", c"contentHash"] {
            row.set(k, string(or(r.get(k)?, empty)?)?)?;
        }
        for k in [c"updatedAt", c"score"] {
            row.set(k, or(num(s, r.get(k)?.number()?)?, num(s, 0.)?)?)?;
        }
        row.set(c"text", string(or(r.get(c"text")?, empty)?)?)?;
        row.set(
            c"snippet",
            or(
                r.get(c"snippet")?,
                fields(s, &[("text", empty), ("ranges", array(s)?)])?,
            )?,
        )?;
        if row.get(c"sessionId")?.truthy()? {
            push(hits, row)?;
        }
        Ok(())
    })?;
    let rules = fields(
        s,
        &[
            ("limit", num(s, wanted)?),
            (
                "perRefQuota",
                with_default(q.get(c"perRefQuota")?, num(s, 3.)?)?,
            ),
            (
                "dedupeContentHash",
                with_default(q.get(c"dedupeContentHash")?, flag(s, true)?)?,
            ),
        ],
    )?;
    match root(s)?.get(c"rerank")?.call_plain(&[hits, rules]) {
        Ok(v) => Ok(v),
        Err(e) => {
            failure(s, "rerank_failed", caught_value(s, e)?, None)?;
            slice(hits, 0., Some(wanted))
        }
    }
}
pub(super) fn stats<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let db = s.get(c"opened")?;
    let reason = if !db.get(c"available")?.truthy()? {
        db.get(c"reason")?
    } else {
        match call(db, c"stats", &[]) {
            Ok(v) => return Ok(v),
            Err(e) => {
                failure(s, "stats_failed", caught_value(s, e)?, None)?;
                text(s, "stats failed")?
            }
        }
    };
    fields(
        s,
        &[
            ("available", flag(s, false)?),
            ("reason", reason),
            ("dbFile", db.get(c"dbFile")?),
            ("scopes", array(s)?),
        ],
    )
}
