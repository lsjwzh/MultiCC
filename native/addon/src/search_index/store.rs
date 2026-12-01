use super::*;

fn normalize(row: L<'_>) -> Result<Option<L<'_>>> {
    let scope = trim(str_or_empty(row.optional(c"scope")?)?)?;
    let id = trim(str_or_empty(row.optional(c"refId")?)?)?;
    let body = null_string(row.optional(c"text")?)?;
    if !scope.truthy()? {
        return Err(row.type_error("search index row requires a scope"));
    }
    if !id.truthy()? {
        return Err(row.type_error("search index row requires a refId"));
    }
    if !trim(body)?.truthy()? {
        return Ok(None);
    }
    let out = fields(
        row,
        &[
            ("scope", scope),
            ("refId", id),
            ("text", body),
            ("ord", integer(row.optional(c"ord")?)?),
        ],
    )?;
    for k in [c"itemId", c"kind", c"dirId", c"taskId"] {
        out.set(k, str_or_empty(row.optional(k)?)?)?;
    }
    out.set(c"updatedAt", integer(row.optional(c"updatedAt")?)?)?;
    let mtime = row.optional(c"sourceMtime")?;
    out.set(
        c"sourceMtime",
        integer(if mtime.nullish()? {
            row.optional(c"updatedAt")?
        } else {
            mtime
        })?,
    )?;
    Ok(Some(out))
}
fn upsert_rows<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let (mut inserted, mut updated, mut skipped) = (0., 0., 0.);
    a[0].for_each(|raw|{
        let Some(row)=normalize(raw)? else {skipped+=1.;return Ok(());};
        let body=row.get(c"text")?;let hash=hash(p,&mut [body])?;
        let scope=row.get(c"scope")?;let ref_id=row.get(c"refId")?;let ord=row.get(c"ord")?;
        let existing=query(p,"SELECT id, content_hash, task_id, dir_id FROM search_chunk WHERE scope = ? AND ref_id = ? AND ord = ?",c"get",&[scope,ref_id,ord])?;
        if existing.truthy()? && existing.get(c"content_hash")?.equals(hash)? {
            if !str_or_empty(existing.get(c"task_id")?)?.equals(row.get(c"taskId")?)? || !str_or_empty(existing.get(c"dir_id")?)?.equals(row.get(c"dirId")?)? {
                query(p,"UPDATE search_chunk SET task_id = ?, dir_id = ? WHERE id = ?",c"all",&[row.get(c"taskId")?,row.get(c"dirId")?,num(p,existing.get(c"id")?.explicit_number()?)?])?;updated+=1.;
            }else{skipped+=1.;}
            return Ok(());
        }
        let mut values=Vec::new();for k in [c"itemId",c"kind",c"dirId",c"taskId",c"text"]{values.push(row.get(k)?);}
        values.extend([hash,row.get(c"updatedAt")?,row.get(c"sourceMtime")?]);
        let id=if existing.truthy()? {
            let id=num(p,existing.get(c"id")?.explicit_number()?)?;values.push(id);
            query(p,"UPDATE search_chunk SET item_id = ?, kind = ?, dir_id = ?, task_id = ?, text = ?, content_hash = ?, updated_at = ?, source_mtime = ? WHERE id = ?",c"all",&values)?;
            updated+=1.;id
        }else{
            let mut args=vec![scope,ref_id,ord];args.extend(values);
            let created=query(p,"INSERT INTO search_chunk (scope, ref_id, ord, item_id, kind, dir_id, task_id, text, content_hash, updated_at, source_mtime) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING id",c"get",&args)?;
            inserted+=1.;num(p,created.get(c"id")?.explicit_number()?)?
        };
        let tokens=call(call(p.get(c"tokenizer")?,c"indexTokens",&[body])?,c"join",&[text(p," ")?])?;
        if tokens.truthy()? {query(p,"INSERT OR REPLACE INTO search_fts(rowid, tokens) VALUES (?, ?)",c"all",&[id,tokens])?;}
        else{query(p,"DELETE FROM search_fts WHERE rowid = ?",c"all",&[id])?;}
        Ok(())
    })?;
    counts(p, inserted, updated, skipped)
}
fn delete_rows<'a>(p: L<'a>, rows: L<'a>) -> Result<f64> {
    let mut removed = 0.;
    rows.for_each(|row| {
        let id = row.get(c"id")?;
        query(p, "DELETE FROM search_fts WHERE rowid = ?", c"all", &[id])?;
        query(p, "DELETE FROM search_chunk WHERE id = ?", c"all", &[id])?;
        removed += 1.;
        Ok(())
    })?;
    Ok(removed)
}
fn remove_rows<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let mut removed = 0.;
    a[1].for_each(|id| {
        removed += delete_rows(
            p,
            query(
                p,
                "SELECT id FROM search_chunk WHERE scope = ? AND ref_id = ?",
                c"all",
                &[a[0], id],
            )?,
        )?;
        Ok(())
    })?;
    num(p, removed)
}
fn prune_rows<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    num(
        p,
        delete_rows(
            p,
            query(
                p,
                "SELECT id FROM search_chunk WHERE scope = ? AND ref_id = ? AND ord > ?",
                c"all",
                &[a[0], a[1], num(p, a[2].number()?.floor())?],
            )?,
        )?,
    )
}
fn marker<'a>(p: L<'a>, scope: L<'a>, id: L<'a>) -> Result<L<'a>> {
    // Template interpolation uses ToString (unlike String(Symbol)).
    let scope = p.from_value(&V::String(scope.coerce_string()?))?;
    let id = p.from_value(&V::String(id.coerce_string()?))?;
    call(text(p, "ref:")?, c"concat", &[scope, text(p, ":")?, id])
}
fn read_marker<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let row = query(
        p,
        "SELECT value FROM search_meta WHERE key = ?",
        c"get",
        &[marker(p, a[0], a[1])?],
    )?;
    if row.truthy()? {
        string(row.get(c"value")?)
    } else {
        null(p)
    }
}
fn write_marker<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    query(
        p,
        "INSERT OR REPLACE INTO search_meta(key, value) VALUES (?, ?)",
        c"all",
        &[marker(p, a[0], a[1])?, string(a[2])?],
    )?;
    undef(p)
}
fn list_markers<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let prefix = marker(p, a[0], text(p, "")?)?;
    let length = num(p, len(prefix)?)?;
    let out = array(p)?;
    query(
        p,
        "SELECT key FROM search_meta WHERE substr(key, 1, ?) = ? ORDER BY key",
        c"all",
        &[length, prefix],
    )?
    .for_each(|r| push(out, call(string(r.get(c"key")?)?, c"slice", &[length])?))?;
    Ok(out)
}
fn drop_markers<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    if !a[1].get(c"length")?.truthy()? {
        return num(p, 0.);
    }
    let mut dropped = 0.;
    a[1].for_each(|id| {
        dropped += len(query(
            p,
            "DELETE FROM search_meta WHERE key = ? RETURNING key",
            c"all",
            &[marker(p, a[0], id)?],
        )?)?;
        Ok(())
    })?;
    num(p, dropped)
}
fn list_refs<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let rows=query(p,"SELECT ref_id AS refId, count(*) AS chunks, max(source_mtime) AS updatedAt, max(dir_id) AS dirId FROM search_chunk WHERE scope = ? GROUP BY ref_id ORDER BY ref_id",c"all",&[string(a[0])?])?;
    rows.for_each(|r| {
        for k in [c"chunks", c"updatedAt"] {
            r.set(k, num(p, number_or_zero(r.get(k)?)?)?)?;
        }
        r.set(c"dirId", str_or_empty(r.get(c"dirId")?)?)
    })?;
    Ok(rows)
}
fn update_dir<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let id = str_or_empty(a[1])?;
    if !id.truthy()? {
        return num(p, 0.);
    }
    num(
        p,
        len(query(
            p,
            "UPDATE search_chunk SET dir_id = ? WHERE scope = ? AND ref_id = ? RETURNING id",
            c"all",
            &[string(a[2])?, string(a[0])?, id],
        )?)?,
    )
}
fn hashes_before<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let out = array(p)?;
    let id = str_or_empty(a[1])?;
    if !id.truthy()? {
        return Ok(out);
    }
    query(
        p,
        "SELECT content_hash AS hash FROM search_chunk WHERE scope = ? AND ref_id = ? AND ord < ?",
        c"all",
        &[string(a[0])?, id, num(p, number_or_zero(a[2])?.floor())?],
    )?
    .for_each(|r| push(out, string(r.get(c"hash")?)?))?;
    Ok(out)
}
fn stats<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let mut bytes = 0.;
    let mut page = 0.;
    p.catch(|| {
        page = number_or_zero(pragma(p, "page_size")?)?;
        bytes = number_or_zero(pragma(p, "page_count")?)? * page;
        Ok(())
    })?;
    let empty = number_or_zero(
        query(
            p,
            "SELECT count(*) AS n FROM search_meta WHERE substr(key, 1, ?) = ?",
            c"get",
            &[num(p, 4.)?, text(p, "ref:")?],
        )?
        .optional(c"n")?,
    )?;
    let scopes=query(p,"SELECT scope, count(*) AS chunks, count(DISTINCT ref_id) AS refs, sum(length(text)) AS chars, sum(length(CAST(text AS BLOB))) AS bytes FROM search_chunk GROUP BY scope ORDER BY scope",c"all",&[])?;
    scopes.for_each(|r| {
        for k in [c"chunks", c"refs", c"chars", c"bytes"] {
            r.set(k, num(p, number_or_zero(r.get(k)?)?)?)?;
        }
        Ok(())
    })?;
    fields(
        p,
        &[
            ("available", flag(p, true)?),
            ("dbFile", p.get(c"dbFile")?),
            ("bytes", num(p, bytes)?),
            ("pageSize", num(p, page)?),
            ("tokenizer", text(p, SIGNATURE)?),
            ("emptyRefs", num(p, empty)?),
            ("scopes", scopes),
        ],
    )
}
pub(super) fn attach(p: L<'_>) -> Result<L<'_>> {
    // Prepare outside the open-failure catch, matching the public constructor's
    // error boundary. Query templates with filters remain lazily cached.
    for sql in PREPARED {
        let key = text(p, sql)?;
        let stmt = call(p.get(c"db")?, c"prepare", &[key])?;
        call(p.get(c"cache")?, c"set", &[key, stmt])?;
    }
    for (key, n, run) in [
        (c"upsertTxn", 1, upsert_rows as Action),
        (c"removeTxn", 2, remove_rows as Action),
        (c"pruneTxn", 3, prune_rows as Action),
    ] {
        p.set(
            key,
            call(
                p.get(c"db")?,
                c"transaction",
                &[function(p, "indexTransaction", n, n, run)?],
            )?,
        )?;
    }
    let out = defaulted_methods(
        p,
        &[
            ("upsert", 1, 1, |p, a| {
                if !a[0].is_array()? || len(a[0])? == 0. {
                    counts(p, 0., 0., 0.)
                } else {
                    p.get(c"upsertTxn")?.call_plain(&[a[0]])
                }
            }),
            ("removeRefs", 2, 2, |p, a| {
                let ids = presentation::strings(a[1])?;
                if ids.is_empty() {
                    return num(p, 0.);
                }
                let list = array(p)?;
                for id in ids {
                    push(list, id)?;
                }
                p.get(c"removeTxn")?.call_plain(&[string(a[0])?, list])
            }),
            ("pruneRef", 3, 3, |p, a| {
                let id = str_or_empty(a[1])?;
                if !id.truthy()? {
                    return num(p, 0.);
                }
                p.get(c"pruneTxn")?.call_plain(&[
                    string(a[0])?,
                    id,
                    num(p, a[2].explicit_number()?)?,
                ])
            }),
            ("readMarker", 2, 2, read_marker),
            ("writeMarker", 3, 3, write_marker),
            ("listMarkers", 1, 1, list_markers),
            ("dropMarkers", 2, 2, drop_markers),
            ("listRefs", 1, 1, list_refs),
            ("updateRefDirId", 3, 3, update_dir),
            ("hashesBefore", 3, 3, hashes_before),
            ("search", 0, 1, presentation::search),
            ("stats", 0, 0, stats),
            ("close", 0, 0, |p, _| {
                p.catch(|| call(p.get(c"db")?, c"close", &[]))?;
                undef(p)
            }),
        ],
    )?;
    out.set(c"available", flag(p, true)?)?;
    out.set(c"reason", text(p, "")?)?;
    out.set(c"dbFile", p.get(c"dbFile")?)?;
    out.freeze()
}
