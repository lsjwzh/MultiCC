use super::*;
fn url(r: L<'_>) -> Result<L<'_>> {
    concat(
        r,
        &[
            text(r, "/artifacts/")?,
            r.get(c"artifactId")?,
            text(r, "/")?,
            or(r.get(c"relativePath")?, text(r, "index.html")?)?,
        ],
    )
}
fn add<'a>(f: L<'a>, reference: L<'a>, ts: L<'a>) -> Result<()> {
    let url = url(reference)?;
    let row = call(f.get(c"metadata")?, c"get", &[url])?;
    let items = f.get(c"items")?;
    let previous = call(items, c"get", &[url])?;
    let date = f
        .global()?
        .get(c"Date")?
        .construct(&[num(f, ts.explicit_number()?)?])?;
    let created = or(
        row.optional(c"createdAt")?,
        if ts.explicit_number()? > 0. && !date.number()?.is_nan() {
            call(date, c"toISOString", &[])?
        } else {
            null(f)?
        },
    )?;
    let path = or(reference.get(c"relativePath")?, text(f, "index.html")?)?;
    let exists = f.get(c"exists")?;
    let expired = if exists.undefined()? {
        false
    } else {
        exists
            .call_plain(&[reference.get(c"artifactId")?, path])?
            .equals(flag(f, false)?)?
    };
    let lower = strval(url)?.to_ascii_lowercase();
    let kind = if lower.ends_with(".htm") || lower.ends_with(".html") {
        "page"
    } else {
        "file"
    };
    let item = fields(
        f,
        &[
            ("registryId", or(row.optional(c"id")?, null(f)?)?),
            ("pinned", flag(f, row.optional(c"pinned")?.is_true()?)?),
            (
                "permanent",
                flag(f, row.optional(c"permanent")?.is_true()?)?,
            ),
            (
                "retained",
                call(
                    f.get(c"retained")?,
                    c"has",
                    &[reference.get(c"artifactId")?],
                )?,
            ),
            ("url", or(row.optional(c"url")?, url)?),
            ("artifactId", reference.get(c"artifactId")?),
            (
                "title",
                or(
                    row.optional(c"title")?,
                    or(
                        reference.get(c"relativePath")?,
                        reference.get(c"artifactId")?,
                    )?,
                )?,
            ),
            ("kind", or(row.optional(c"kind")?, text(f, kind)?)?),
            ("createdAt", created),
            ("expired", flag(f, expired)?),
        ],
    )?;
    if !previous.truthy()?
        || string(or(created, text(f, "")?)?)?.coerce_string()?
            > string(or(previous.get(c"createdAt")?, text(f, "")?)?)?.coerce_string()?
    {
        call(items, c"set", &[url, item])?;
    }
    Ok(())
}
fn refs<'a>(p: L<'a>, content: L<'a>) -> Result<L<'a>> {
    call(native(p)?, c"artifactReferenceExtract", &[content])
}
fn collect<'a>(p: L<'a>, entry: L<'a>, registry: L<'a>, exists: L<'a>) -> Result<L<'a>> {
    let task = entry.get(c"task")?;
    let id = task.get(c"id")?;
    let rows = array(p)?;
    let metadata = map(p)?;
    let retained = set(p)?;
    registry.for_each(|row| {
        let u = row.get(c"url")?;
        if !is(row.get(c"kind")?, "service")?
            && u.kind()? == sys::ValueType::napi_string
            && call(u, c"startsWith", &[text(p, "/artifacts/")?])?.truthy()?
        {
            push(rows, row)?;
        }
        Ok(())
    })?;
    rows.for_each(|row| {
        let reference = at(refs(p, row.get(c"url")?)?, 0)?;
        if reference.truthy()? {
            call(metadata, c"set", &[url(reference)?, row])?;
            if row.get(c"permanent")?.truthy()? || row.get(c"retained")?.truthy()? {
                call(retained, c"add", &[reference.get(c"artifactId")?])?;
            }
        }
        Ok(())
    })?;
    let items = map(p)?;
    let f = fields(
        p,
        &[
            ("metadata", metadata),
            ("retained", retained),
            ("items", items),
            ("exists", exists),
        ],
    )?;
    or(entry.get(c"messages")?, array(p)?)?.for_each(|m| {
        if m.get(c"inherited")?.truthy()?
            || !is(m.get(c"role")?, "assistant")?
            || (m.get(c"taskId")?.truthy()? && !m.get(c"taskId")?.equals(id)?)
        {
            return Ok(());
        }
        let content = array_of(p, &[m.get(c"content")?])?;
        let tools = m.get(c"tools")?;
        if tools.is_array()? {
            tools.for_each(|t| {
                if t.truthy()? && !t.get(c"is_error")?.truthy()? && !t.get(c"isError")?.truthy()? {
                    push(content, t.get(c"result")?)?;
                }
                Ok(())
            })?;
        }
        refs(p, content)?.for_each(|r| add(f, r, m.get(c"ts")?))
    })?;
    rows.for_each(|row| {
        let dedicated = text(
            p,
            &format!(
                "task-{}",
                strval(id)?.strip_prefix("tsk_").unwrap_or(&strval(id)?)
            ),
        )?;
        let legacy = !row.get(c"taskId")?.truthy()?
            && entry.get(c"sessionId")?.equals(dedicated)?
            && row.get(c"sessionId")?.equals(entry.get(c"sessionId")?)?;
        if !row.get(c"taskId")?.equals(id)? && !legacy {
            return Ok(());
        }
        refs(p, row.get(c"url")?)?.for_each(|r| add(f, r, undef(p)?))
    })?;
    let items = list(call(items, c"values", &[])?)?;
    call(
        items,
        c"sort",
        &[function(p, "", 2, 2, |p, a| {
            let rank = |v: L<'_>| -> Result<f64> {
                Ok(if v.get(c"permanent")?.truthy()? {
                    2.
                } else if v.get(c"pinned")?.truthy()? {
                    1.
                } else {
                    0.
                })
            };
            let diff = rank(a[1])? - rank(a[0])?;
            if diff != 0. {
                return num(p, diff);
            }
            let diff = call(
                string(or(a[1].get(c"createdAt")?, text(p, "")?)?)?,
                c"localeCompare",
                &[string(or(a[0].get(c"createdAt")?, text(p, "")?)?)?],
            )?;
            if diff.truthy()? {
                Ok(diff)
            } else {
                call(a[0].get(c"url")?, c"localeCompare", &[a[1].get(c"url")?])
            }
        })?],
    )?;
    fields(
        p,
        &[
            ("taskId", id),
            ("sessionId", entry.get(c"sessionId")?),
            ("title", task.get(c"title")?),
            ("items", items),
        ],
    )
}
fn memo<'a>(p: L<'a>, collect: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let o = default_object(options)?;
    let f = fields(
        p,
        &[
            ("collect", collect),
            ("memo", map(p)?),
            ("ms", default(o.get(c"memoMs")?, num(p, 8000.)?)?),
            ("max", default(o.get(c"maxEntries")?, num(p, 64.)?)?),
        ],
    )?;
    function(f, "", 1, 1, |f, a| {
        let memo = f.get(c"memo")?;
        let hit = call(memo, c"get", &[a[0]])?;
        if hit.truthy()?
            && now(f)?.number()? - hit.get(c"at")?.number()? < f.get(c"ms")?.number()?
        {
            return hit.get(c"promise");
        }
        let entry = fields(f, &[("at", now(f)?), ("promise", null(f)?)])?;
        let frame = fields(f, &[("memo", memo), ("id", a[0]), ("entry", entry)])?;
        let pending = resolve(f.get(c"collect")?.call_plain(&[a[0]])?)?;
        let pending = call(
            pending,
            c"then",
            &[
                function(frame, "", 1, 1, |f, a| {
                    f.get(c"entry")?.set(c"at", now(f)?)?;
                    Ok(a[0])
                })?,
                function(frame, "", 1, 1, |f, a| {
                    call(f.get(c"memo")?, c"delete", &[f.get(c"id")?])?;
                    Err(a[0].throw_error())
                })?,
            ],
        )?;
        entry.set(c"promise", pending)?;
        call(memo, c"set", &[a[0], entry])?;
        if memo.get(c"size")?.number()? > f.get(c"max")?.number()? {
            call(memo, c"keys", &[])?.for_each_while(|key| {
                call(memo, c"delete", &[key])?;
                Ok(memo.get(c"size")?.number()? > f.get(c"max")?.number()?)
            })?;
        }
        Ok(pending)
    })
}
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    fields(
        p,
        &[
            (
                "collectTaskArtifacts",
                function(p, "collectTaskArtifacts", 2, 3, |p, a| {
                    collect(p, a[0], a[1], a[2])
                })?,
            ),
            (
                "createArtifactsMemo",
                function(p, "createArtifactsMemo", 1, 2, |p, a| memo(p, a[0], a[1]))?,
            ),
            (
                "artifactFileExists",
                function(p, "artifactFileExists", 2, 2, |p, a| {
                    let mut found = false;
                    call(p.get(c"artifacts")?, c"servedRoots", &[])?.for_each_while(|root| {
                        let checked = (|| -> Result<bool> {
                            let file = call(p.get(c"path")?, c"join", &[root, a[0], a[1]])?;
                            Ok(std::fs::metadata(strval(file)?).is_ok_and(|m| m.is_file()))
                        })();
                        found = match checked {
                            Ok(value) => value,
                            Err(_) => {
                                p.exception_value()?;
                                false
                            }
                        };
                        Ok(!found)
                    })?;
                    flag(p, found)
                })?,
            ),
        ],
    )
}
