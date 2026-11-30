//! Match complete UTF-16 forms in one pass; names stay associated with the
//! first vault entry that registered a form. Never recursively redact markers.
use super::*;
use multicc_core::js::{JsString, UnitFinder};

pub(super) fn redactor<'a>(p: L<'a>, secrets: L<'a>) -> Result<L<'a>> {
    let mut forms = Vec::<(JsString, Vec<u16>)>::new();
    secrets.for_each(|entry| {
        let name = entry.get(c"name")?;
        let value = entry.get(c"value")?;
        let replacement =
            cat(p, &[text(p, "[REDACTED:")?, name, text(p, "]")?])?.coerce_string()?;
        let mut add = |form: L<'a>| -> Result<()> {
            let form = form.coerce_string()?;
            if !form.is_empty() && !forms.iter().any(|(s, _)| s == &form) {
                forms.push((form, replacement.as_units().to_vec()));
            }
            Ok(())
        };
        add(value)?;
        if length(value)? < 6 {
            return Ok(());
        }
        let buf = call(
            p.global()?.get(c"Buffer")?,
            c"from",
            &[value, text(p, "utf8")?],
        )?;
        for enc in ["base64", "base64url"] {
            add(call(buf, c"toString", &[text(p, enc)?])?)?;
        }
        add(p
            .global()?
            .get(c"encodeURIComponent")?
            .call_plain(&[value])?)?;
        add(slice(stringify(value)?, 1., Some(-1.))?)?;
        Ok(())
    })?;
    forms.sort_by_key(|(s, _)| std::cmp::Reverse(s.len()));
    let longest = forms.first().map_or(0, |(s, _)| s.len());
    let patterns: Vec<_> = forms
        .into_iter()
        .map(|(s, marker)| (UnitFinder::new(s.as_units()), marker))
        .collect();
    let redact = function(p, "redact", 1, 1, move |p, a| {
        let original = if a[0].nullish()? {
            text(p, "")?
        } else {
            string(a[0])?
        };
        let value = original.coerce_string()?;
        let units = value.as_units();
        let mut output = Vec::new();
        let mut cursor = 0;
        // Each finder advances independently. Scanning a long string for an
        // absent form once per match would make repeated short values quadratic.
        let mut hits: Vec<_> = patterns
            .iter()
            .map(|(finder, _)| finder.find(units, 0))
            .collect();
        loop {
            let Some((index, start)) = hits
                .iter()
                .enumerate()
                .filter_map(|(index, hit)| hit.map(|start| (index, start)))
                .min_by_key(|(_, start)| *start)
            else {
                break;
            };
            let (finder, marker) = &patterns[index];
            output.extend_from_slice(&units[cursor..start]);
            output.extend_from_slice(marker);
            cursor = start + finder.needle().len();
            for ((finder, _), hit) in patterns.iter().zip(&mut hits) {
                if hit.is_some_and(|index| index < cursor) {
                    *hit = finder.find(units, cursor);
                }
            }
        }
        if cursor == 0 {
            return Ok(original);
        }
        output.extend_from_slice(&units[cursor..]);
        p.from_value(&V::String(JsString::from_units(output)))
    })?;
    fields(
        p,
        &[("redact", redact), ("maxLength", num(p, longest as f64)?)],
    )
}

pub(super) fn collector<'a>(p: L<'a>, cap: L<'a>) -> Result<L<'a>> {
    let state = fields(
        p,
        &[
            ("cap", cap),
            ("text", text(p, "")?),
            ("capped", flag(p, false)?),
        ],
    )?;
    methods(
        state,
        &[
            ("push", 1, |p, a| {
                if !p.get(c"capped")?.truthy()? {
                    let value = call(p.get(c"text")?, c"concat", &[a[0]])?;
                    let cap = p.get(c"cap")?.number()?;
                    if f64::from(length(value)?) > cap {
                        p.set(c"text", slice(value, 0., Some(cap))?)?;
                        p.set(c"capped", flag(p, true)?)?;
                    } else {
                        p.set(c"text", value)?;
                    }
                }
                undef(p)
            }),
            ("isCapped", 0, |p, _| p.get(c"capped")),
            ("finish", 1, |p, a| {
                let capped = p.get(c"capped")?;
                let mut body = p.get(c"text")?;
                let max = a[0].get(c"maxLength")?.number()?;
                if capped.truthy()? && max > 1. {
                    body = slice(body, 0., Some(1. - max))?;
                }
                fields(
                    p,
                    &[
                        ("text", call(a[0], c"redact", &[body])?),
                        ("capped", capped),
                    ],
                )
            }),
        ],
    )
}

pub(super) fn finish<'a>(collector: L<'a>, redactor: L<'a>, cap: u32) -> Result<(L<'a>, L<'a>)> {
    let result = call(collector, c"finish", &[redactor])?;
    let body = result.get(c"text")?;
    if length(body)? > cap {
        Ok((slice(body, 0., Some(cap.into()))?, flag(body, true)?))
    } else {
        Ok((body, result.get(c"capped")?))
    }
}
