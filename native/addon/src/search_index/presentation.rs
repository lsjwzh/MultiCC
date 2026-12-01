use super::*;
use multicc_core::js::string::{is_js_whitespace, JsString};

pub(super) fn terms<'a>(p: L<'a>, query: L<'a>) -> Result<L<'a>> {
    let tokenizer = p.get(c"tokenizer")?;
    let strong = call(tokenizer, c"indexTokens", &[query])?;
    if len(strong)? > 0. {
        return Ok(strong);
    }
    let map = call(tokenizer, c"tokenize", &[query])?;
    call(
        p.global()?.get(c"Array")?,
        c"from",
        &[call(map, c"keys", &[])?],
    )
}
fn find(hay: &[u16], needle: &[u16]) -> Option<usize> {
    if needle.is_empty() {
        None
    } else {
        hay.windows(needle.len()).position(|w| w == needle)
    }
}
fn collapse(v: JsString) -> JsString {
    let mut units = Vec::new();
    let mut space = false;
    for &u in v.as_units() {
        if is_js_whitespace(u) {
            space = !units.is_empty();
        } else {
            if space {
                units.push(32);
                space = false;
            }
            units.push(u);
        }
    }
    JsString::from_units(units)
}
pub(super) fn snippet<'a>(p: L<'a>, body: L<'a>, terms: L<'a>) -> Result<L<'a>> {
    let body = null_string(body)?;
    let original = body.coerce_string()?;
    let lower = call(body, c"toLowerCase", &[])?.coerce_string()?;
    let mut at = None;
    let mut length = 0;
    terms.for_each(|term| {
        let needle = call(string(term)?, c"toLowerCase", &[])?.coerce_string()?;
        if needle.len() > length {
            if let Some(found) = find(lower.as_units(), needle.as_units()) {
                at = Some(found);
                length = needle.len();
            }
        }
        Ok(())
    })?;
    let window = if let Some(at) = at {
        collapse(original.slice_units(at.saturating_sub(40), at + length + 40))
    } else {
        collapse(original).truncate_units(200)
    };
    let live = p.from_value(&V::String(window))?;
    let lower = call(live, c"toLowerCase", &[])?.coerce_string()?;
    let mut ranges = Vec::new();
    terms.for_each(|term| {
        let needle = call(string(term)?, c"toLowerCase", &[])?.coerce_string()?;
        let mut start = 0;
        while let Some(at) = find(&lower.as_units()[start..], needle.as_units()) {
            let from = start + at;
            start = from + needle.len();
            ranges.push((from, start));
        }
        Ok(())
    })?;
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (a, b) in ranges {
        if let Some(last) = merged.last_mut().filter(|x| a <= x.1) {
            last.1 = last.1.max(b);
        } else {
            merged.push((a, b));
        }
    }
    fields(
        p,
        &[
            ("text", live),
            (
                "ranges",
                p.from_value(&V::Array(
                    merged
                        .into_iter()
                        .map(|(a, b)| V::Array(vec![(a as f64).into(), (b as f64).into()]))
                        .collect(),
                ))?,
            ),
        ],
    )
}
pub(super) fn escape(v: L<'_>) -> Result<L<'_>> {
    let s = string(v)?.coerce_string()?;
    let mut out = Vec::new();
    for &u in s.as_units() {
        if [92, 37, 95].contains(&u) {
            out.push(92);
        }
        out.push(u);
    }
    v.from_value(&V::String(JsString::from_units(out)))
}
pub(super) fn strings(v: L<'_>) -> Result<Vec<L<'_>>> {
    let mut out = Vec::new();
    if v.is_array()? {
        // Array.map skips holes; for-of would turn them into "undefined" IDs.
        let mapped = call(v, c"map", &[v.global()?.get(c"String")?])?;
        let filtered = call(mapped, c"filter", &[v.global()?.get(c"Boolean")?])?;
        filtered.for_each(|s| {
            out.push(s);
            Ok(())
        })?;
    }
    Ok(out)
}
fn filters(v: L<'_>) -> Result<(String, Vec<L<'_>>)> {
    let mut clauses = Vec::new();
    let mut params = Vec::new();
    for (key, col, negate) in [
        (c"kinds", "c.kind", false),
        (c"dirId", "c.dir_id", false),
        (c"taskId", "c.task_id", false),
        (c"refIds", "c.ref_id", false),
        (c"excludeRefIds", "c.ref_id", true),
    ] {
        let value = v.get(key)?;
        if key == c"dirId" || key == c"taskId" {
            let value = if key == c"taskId" {
                trim(null_string(value)?)?
            } else {
                value
            };
            if value.truthy()? {
                clauses.push(format!("{col} = ?"));
                params.push(string(value)?);
            }
        } else {
            let values = strings(value)?;
            if !values.is_empty() {
                clauses.push(format!(
                    "{col} {} ({})",
                    if negate { "NOT IN" } else { "IN" },
                    vec!["?"; values.len()].join(",")
                ));
                params.extend(values);
            }
        }
    }
    Ok((
        if clauses.is_empty() {
            String::new()
        } else {
            format!(" AND {}", clauses.join(" AND "))
        },
        params,
    ))
}
pub(super) fn search<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let options = default_object(a[0])?;
    let raw = trim(null_string(options.get(c"text")?)?)?;
    let scope = trim(str_or_empty(options.get(c"scope")?)?)?;
    if !scope.truthy()? {
        return Err(scope.type_error("search index requires a scope"));
    }
    if !raw.truthy()? {
        return empty_search(p, "empty");
    }
    if len(raw)? > 200. {
        return empty_search(p, "rejected");
    }
    let n = options.get(c"limit")?.explicit_number()?;
    let limit = if !n.is_finite() || n <= 0. {
        20.
    } else {
        n.floor().min(50.)
    };
    let (filter, extra) = filters(options)?;
    let terms = terms(p, raw)?;
    let expression = call(p.get(c"tokenizer")?, c"matchExpression", &[raw])?;
    let fts = expression.truthy()?;
    let mut params = if fts {
        vec![expression, scope]
    } else {
        vec![
            scope,
            call(text(p, "%")?, c"concat", &[escape(raw)?, text(p, "%")?])?,
        ]
    };
    params.extend(extra);
    params.push(num(p, limit)?);
    let rows = query(
        p,
        &(if fts { MATCH_SQL } else { LIKE_SQL }).replace("__FILTERS__", &filter),
        c"all",
        &params,
    )?;
    let results = array(p)?;
    let needle = call(raw, c"toLowerCase", &[])?.coerce_string()?;
    rows.for_each(|row| {
        let out = pick(
            row,
            &[
                c"scope",
                c"refId",
                c"ord",
                c"itemId",
                c"kind",
                c"dirId",
                c"taskId",
                c"contentHash",
                c"updatedAt",
            ],
        )?;
        for k in [c"ord", c"updatedAt"] {
            out.set(k, num(p, number_or_zero(row.get(k)?)?)?)?;
        }
        for k in [c"taskId", c"contentHash"] {
            out.set(k, fallback(row.get(k)?, "".into())?)?;
        }
        let body = if fts {
            row.get(c"text")?
        } else {
            string(row.get(c"text")?)?
        };
        let score = if fts {
            -row.get(c"rank")?.explicit_number()?
        } else {
            let hay = call(body, c"toLowerCase", &[])?.coerce_string()?;
            let mut start = 0;
            let mut count = 0.;
            while let Some(at) = find(&hay.as_units()[start..], needle.as_units()) {
                count += 1.;
                start += at + needle.len();
            }
            count * 100. + 10000. / (len(body)? + 100.)
        };
        // V8 Math.round preserves negative zero and ties toward positive infinity.
        let rounded = call(
            p.global()?.get(c"Math")?,
            c"round",
            &[num(p, score * 1000.)?],
        )?
        .number()?
            / 1000.;
        out.set(c"score", num(p, rounded)?)?;
        out.set(c"text", body)?;
        out.set(c"snippet", snippet(p, body, terms)?)?;
        push(results, out)
    })?;
    if !fts {
        call(
            results,
            c"sort",
            &[function(p, "scoreOrder", 2, 2, |p, a| {
                num(
                    p,
                    a[1].get(c"score")?.number()? - a[0].get(c"score")?.number()?,
                )
            })?],
        )?;
    }
    fields(
        p,
        &[
            ("mode", text(p, if fts { "fts" } else { "like" })?),
            ("terms", terms),
            ("results", results),
        ],
    )
}
