//! Independent board/message relevance floors are applied before exclusions.
use super::{attribution::clean, util::*};
pub(super) fn query<'a>(p: L<'a>, d: L<'a>) -> Result<L<'a>> {
    let out = array(p)?;
    for key in [c"userText", c"replyText"] {
        let v = slice(
            trim(with_default(d.get(key)?, text(p, "")?)?)?,
            0.,
            Some(400.),
        )?;
        if v.truthy()? {
            push(out, v)?;
        }
    }
    join(out, "\n")
}
pub(super) fn session_map<'a>(p: L<'a>, board: L<'a>, index: L<'a>) -> Result<L<'a>> {
    let by_session = map(p)?;
    let tasks = if board.truthy()? && object(board.get(c"tasks")?)? {
        board.get(c"tasks")?
    } else {
        obj(p)?
    };
    let ranked = list(call(index.get(c"docs")?, c"values", &[])?)?;
    call(
        ranked,
        c"sort",
        &[function(p, "", 2, 2, |p, a| {
            num(
                p,
                or(num(p, a[1].get(c"updatedAt")?.number()?)?, num(p, 0.)?)?.number()?
                    - or(num(p, a[0].get(c"updatedAt")?.number()?)?, num(p, 0.)?)?.number()?,
            )
        })?],
    )?;
    for i in 0..length(ranked)? {
        let doc = ranked.element(i)?;
        let refs = tasks.get_key(doc.get(c"taskId")?)?.optional(c"refs")?;
        if !refs.is_array()? {
            continue;
        }
        for j in 0..length(refs)? {
            let id = trim(refs.element(j)?.optional(c"sessionId")?)?;
            if id.truthy()? && !has(by_session, id)? {
                put(by_session, id, doc)?;
            }
        }
    }
    Ok(by_session)
}
fn snippet(v: L<'_>) -> Result<L<'_>> {
    slice(
        call(replace(str0(v)?, r"\s+", "g", " ")?, c"trim", &[])?,
        0.,
        Some(90.),
    )
}
pub(super) fn messages<'a>(p: L<'a>, board: L<'a>, index: L<'a>, d: L<'a>) -> Result<L<'a>> {
    let hits = with_default(d.get(c"hits")?, array(p)?)?;
    let excluded = with_default(d.get(c"exclusions")?, set(p)?)?;
    let limit = with_default(d.get(c"limit")?, num(p, 3.)?)?;
    if !hits.is_array()? || length(hits)? == 0 || limit.number()? <= 0. {
        return array(p);
    }
    let by_session = session_map(p, board, index)?;
    let by_task = map(p)?;
    for i in 0..length(hits)? {
        let hit = hits.element(i)?;
        let doc = get(by_session, trim(hit.optional(c"sessionId")?)?)?;
        if !doc.truthy()? {
            continue;
        }
        let score = or(num(p, hit.optional(c"score")?.number()?)?, num(p, 0.)?)?;
        if score.number()? <= 0. {
            continue;
        }
        let current = get(by_task, doc.get(c"taskId")?)?;
        if current.truthy()? && current.get(c"score")?.number()? >= score.number()? {
            continue;
        }
        put(
            by_task,
            doc.get(c"taskId")?,
            fields(
                p,
                &[
                    ("taskId", doc.get(c"taskId")?),
                    ("taskName", clean(doc.get(c"title")?)?),
                    ("score", score),
                    (
                        "snippet",
                        snippet(or(
                            hit.optional(c"snippet")?.optional(c"text")?,
                            or(hit.optional(c"text")?, text(p, "")?)?,
                        )?)?,
                    ),
                ],
            )?,
        )?;
    }
    let values = list(call(by_task, c"values", &[])?)?;
    let mut top = num(p, 0.)?;
    for i in 0..length(values)? {
        top = js_max(p, top, values.element(i)?.get(c"score")?)?;
    }
    if top.number()? <= 0. {
        return array(p);
    }
    let out = array(p)?;
    for i in 0..length(values)? {
        let task = values.element(i)?;
        if !has(excluded, string(task.get(c"taskId")?)?)?
            && task.get(c"score")?.number()? >= top.number()? * 0.35
        {
            push(out, task)?;
        }
    }
    call(
        out,
        c"sort",
        &[function(p, "", 2, 2, |p, a| {
            let diff = num(
                p,
                a[1].get(c"score")?.number()? - a[0].get(c"score")?.number()?,
            )?;
            if diff.truthy()? {
                Ok(diff)
            } else {
                call(
                    string(a[0].get(c"taskId")?)?,
                    c"localeCompare",
                    &[string(a[1].get(c"taskId")?)?],
                )
            }
        })?],
    )?;
    call(out, c"slice", &[num(p, 0.)?, limit])
}
pub(super) fn retrieve<'a>(p: L<'a>, board: L<'a>, d: L<'a>) -> Result<L<'a>> {
    let query = query(p, d)?;
    if !board.truthy()? || !query.truthy()? {
        return array(p);
    }
    let raw_excluded = with_default(d.get(c"excludeTaskIds")?, array(p)?)?;
    let excluded = p.global()?.get(c"Set")?.construct(&[call(
        if raw_excluded.is_array()? {
            raw_excluded
        } else {
            array(p)?
        },
        c"map",
        &[p.global()?.get(c"String")?],
    )?])?;
    let limit = with_default(d.get(c"limit")?, num(p, 5.)?)?;
    let search = root(p)?.get(c"taskSearch")?;
    let work = (|| {
        if !call(search, c"analyzeQuery", &[query])?
            .get(c"strong")?
            .get(c"length")?
            .truthy()?
        {
            return Ok(None);
        }
        let index = call(search, c"buildTaskSearchIndex", &[board])?;
        let hits = call(
            search,
            c"searchTaskIndex",
            &[
                index,
                query,
                fields(
                    p,
                    &[(
                        "limit",
                        num(
                            p,
                            js_max(p, num(p, 1.)?, limit)?.number()? * 3. + size(excluded)?,
                        )?,
                    )],
                )?,
            ],
        )?;
        Ok(Some((index, hits)))
    })();
    let (index, hits) = match work {
        Ok(Some(pair)) => pair,
        Ok(None) => return array(p),
        Err(e) => {
            caught_value(p, e)?;
            return array(p);
        }
    };
    let top = or(
        num(p, hits.element(0)?.optional(c"score")?.number()?)?,
        num(p, 0.)?,
    )?
    .number()?;
    let tasks = array(p)?;
    if top > 0. {
        let filtered = array(p)?;
        for i in 0..length(hits)? {
            let h = hits.element(i)?;
            if !has(excluded, string(h.get(c"taskId")?)?)?
                && h.get(c"score")?.number()? >= top * 0.35
            {
                push(filtered, h)?;
            }
        }
        let filtered = call(
            filtered,
            c"slice",
            &[num(p, 0.)?, js_max(p, num(p, 1.)?, limit)?],
        )?;
        for i in 0..length(filtered)? {
            let h = filtered.element(i)?;
            push(
                tasks,
                fields(
                    p,
                    &[
                        ("taskId", h.get(c"taskId")?),
                        ("taskName", clean(h.get(c"title")?)?),
                        ("score", h.get(c"score")?),
                        ("snippet", snippet(h.get(c"snippet")?.optional(c"text")?)?),
                    ],
                )?,
            )?;
        }
    }
    let extra = (|| {
        let all_excluded = list(excluded)?;
        for i in 0..length(tasks)? {
            push(all_excluded, string(tasks.element(i)?.get(c"taskId")?)?)?;
        }
        messages(
            p,
            board,
            index,
            fields(
                p,
                &[
                    ("hits", with_default(d.get(c"messageHits")?, array(p)?)?),
                    (
                        "exclusions",
                        p.global()?.get(c"Set")?.construct(&[all_excluded])?,
                    ),
                    ("limit", with_default(d.get(c"messageLimit")?, num(p, 3.)?)?),
                ],
            )?,
        )
    })();
    let extra = match extra {
        Ok(v) => v,
        Err(e) => {
            caught_value(p, e)?;
            array(p)?
        }
    };
    for i in 0..length(extra)? {
        push(tasks, extra.element(i)?)?;
    }
    Ok(tasks)
}
