use super::*;
fn label<'a>(v: L<'a>, k: &CStr, default: L<'a>) -> Result<L<'a>> {
    if v.get(k)?.kind()? == sys::ValueType::napi_string && v.get(k)?.truthy()? {
        v.get(k)
    } else {
        Ok(default)
    }
}
fn push<'a>(map: L<'a>, key: L<'a>, record: L<'a>) -> Result<()> {
    if !key.truthy()? {
        return Ok(());
    }
    let bucket = call(map, c"get", &[key])?;
    if bucket.truthy()? {
        call(bucket, c"push", &[record])?;
    } else {
        call(map, c"set", &[key, list(map, &[record])?])?;
    }
    Ok(())
}
pub(super) fn build(catalog: L<'_>) -> Result<L<'_>> {
    let out = fields(catalog, &[])?;
    for k in [c"providers", c"byId", c"byNormalized"] {
        out.set(k, catalog.global()?.get(c"Map")?.construct(&[])?)?;
    }
    let records = array(catalog)?;
    let (mut models, mut priced) = (0., 0.);
    entries(catalog)?.for_each(|e| {
        let key = e.element(0)?;
        let provider = e.element(1)?;
        if !key.truthy()?
            || call(key, c"startsWith", &[text(key, "_")?])?.truthy()?
            || !provider.truthy()?
            || !object(provider)?
        {
            return Ok(());
        }
        let source = provider.get(c"models")?;
        if !source.truthy()? || !object(source)? {
            return Ok(());
        }
        let mut provider_models = 0.;
        entries(source)?.for_each(|e| {
            let id = e.element(0)?;
            let model = e.element(1)?;
            if !model.truthy()? || !object(model)? {
                return Ok(());
            }
            models += 1.;
            provider_models += 1.;
            let cost = fields(
                model,
                &[
                    ("input", price(andprop(model, c"cost", c"input")?)?),
                    ("output", price(andprop(model, c"cost", c"output")?)?),
                    ("cacheRead", price(andprop(model, c"cost", c"cache_read")?)?),
                    (
                        "cacheWrite",
                        price(andprop(model, c"cost", c"cache_write")?)?,
                    ),
                ],
            )?;
            let limit = fields(
                model,
                &[
                    ("context", price(andprop(model, c"limit", c"context")?)?),
                    ("output", price(andprop(model, c"limit", c"output")?)?),
                ],
            )?;
            let blend = blended(cost)?;
            let known = !blend.nullish()?;
            if known {
                priced += 1.;
            }
            let record = fields(
                model,
                &[
                    ("providerKey", key),
                    ("modelId", label(model, c"id", id)?),
                    ("name", label(model, c"name", id)?),
                    ("cost", cost),
                    ("limit", limit),
                    ("blended", blend),
                    ("priced", flag(model, known)?),
                ],
            )?;
            call(records, c"push", &[record])?;
            push(out.get(c"byId")?, lower(record.get(c"modelId")?)?, record)?;
            push(
                out.get(c"byNormalized")?,
                normalize(record.get(c"modelId")?)?,
                record,
            )?;
            Ok(())
        })?;
        if provider_models > 0. {
            call(
                out.get(c"providers")?,
                c"set",
                &[
                    key,
                    fields(
                        provider,
                        &[
                            ("id", label(provider, c"id", key)?),
                            ("name", label(provider, c"name", key)?),
                            ("modelCount", num(provider, provider_models)?),
                        ],
                    )?
                    .freeze()?,
                ],
            )?;
        }
        Ok(())
    })?;
    out.set(c"records", records)?;
    out.set(c"modelCount", num(out, models)?)?;
    out.set(c"pricedCount", num(out, priced)?)?;
    Ok(out)
}
fn best<'a>(candidates: L<'a>, hint: L<'a>) -> Result<L<'a>> {
    if !candidates.truthy()? || !yes(candidates, c"length")? {
        return null(candidates);
    }
    let priced = array(candidates)?;
    candidates.for_each(|r| {
        if yes(r, c"priced")? {
            call(priced, c"push", &[r])?;
        }
        Ok(())
    })?;
    if !yes(priced, c"length")? {
        return null(candidates);
    }
    let mut found = null(candidates)?;
    if hint.truthy()? {
        priced.for_each_while(|r| {
            if r.get(c"providerKey")?.equals(hint)? {
                found = r;
                return Ok(false);
            }
            Ok(true)
        })?;
        if found.truthy()? {
            return Ok(found);
        }
    }
    for name in FIRST {
        priced.for_each_while(|r| {
            if r.get(c"providerKey")?.is_string(name)? {
                found = r;
                return Ok(false);
            }
            Ok(true)
        })?;
        if found.truthy()? {
            return Ok(found);
        }
    }
    call(
        priced,
        c"sort",
        &[function(priced, "priceOrder", 2, 2, |p, a| {
            let diff = a[0].get(c"blended")?.number()? - a[1].get(c"blended")?.number()?;
            if diff != 0. && !diff.is_nan() {
                num(p, diff)
            } else {
                call(
                    a[0].get(c"providerKey")?,
                    c"localeCompare",
                    &[a[1].get(c"providerKey")?],
                )
            }
        })?],
    )?;
    priced.element((priced.get(c"length")?.number()? / 2.).floor() as u32)
}
pub(super) fn lookup<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let hint = default_object(a[1])?.get(c"providerHint")?;
    Ok(s.catch(|| {
        disk::ensure(s)?;
        disk::reload(s)?;
        let query = trim(if a[0].kind()? == sys::ValueType::napi_string {
            a[0]
        } else if a[0].nullish()? {
            text(s, "")?
        } else {
            string(a[0])?
        })?;
        if !query.truthy()? {
            return null(s);
        }
        let index = s.get(c"index")?;
        let slash = call(query, c"indexOf", &[text(s, "/")?])?.number()?;
        let vendor = if slash > 0. {
            lower(call(query, c"slice", &[num(s, 0.)?, num(s, slash)?])?)?
        } else {
            text(s, "")?
        };
        let mut first = null(s)?;
        if !hint.truthy()? && FIRST.iter().any(|k| vendor.is_string(k).unwrap_or(false)) {
            let rows = call(index.get(c"byNormalized")?, c"get", &[normalize(query)?])?;
            if rows.truthy()? {
                rows.for_each_while(|r| {
                    if yes(r, c"priced")? && r.get(c"providerKey")?.equals(vendor)? {
                        first = r;
                        return Ok(false);
                    }
                    Ok(true)
                })?;
            }
        }
        let mut matched = if first.truthy()? {
            "normalized"
        } else {
            "exact"
        };
        let mut record = if first.truthy()? {
            first
        } else {
            best(call(index.get(c"byId")?, c"get", &[lower(query)?])?, hint)?
        };
        if !record.truthy()? {
            matched = "normalized";
            let norm = normalize(query)?;
            record = if norm.truthy()? {
                best(call(index.get(c"byNormalized")?, c"get", &[norm])?, hint)?
            } else {
                null(s)?
            };
        }
        if !record.truthy()? {
            return null(s);
        }
        let cost = record.get(c"cost")?;
        fields(
            s,
            &[
                ("model", record.get(c"modelId")?),
                ("query", query),
                ("providerKey", record.get(c"providerKey")?),
                ("input", cost.get(c"input")?),
                ("output", cost.get(c"output")?),
                ("cacheRead", cost.get(c"cacheRead")?),
                ("cacheWrite", cost.get(c"cacheWrite")?),
                ("blended", record.get(c"blended")?),
                ("context", record.get(c"limit")?.get(c"context")?),
                ("source", s.get(c"source")?),
                ("matchedBy", text(s, matched)?),
                ("fetchedAt", s.get(c"fetchedAt")?),
            ],
        )?
        .freeze()
    })?
    .unwrap_or(null(s)?))
}
pub(super) fn search<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let limit = with_default(default_object(a[1])?.get(c"limit")?, num(s, 20.)?)?;
    Ok(s.catch(|| {
        disk::ensure(s)?;
        disk::reload(s)?;
        let needle = lower(trim(if a[0].nullish()? {
            text(s, "")?
        } else {
            string(a[0])?
        })?)?;
        let cap = if finite(limit)? {
            limit.number()?.floor()
        } else {
            20.
        }
        .clamp(1., 200.);
        let hits = array(s)?;
        if !needle.truthy()? {
            return Ok(hits);
        }
        s.get(c"index")?.get(c"records")?.for_each(|r| {
            if call(lower(r.get(c"modelId")?)?, c"includes", &[needle])?.truthy()?
                || call(lower(r.get(c"name")?)?, c"includes", &[needle])?.truthy()?
            {
                call(hits, c"push", &[r])?;
            }
            Ok(())
        })?;
        call(
            hits,
            c"sort",
            &[function(s, "searchOrder", 2, 2, |s, a| {
                let left = a[0];
                let right = a[1];
                let mut diff = (if yes(left, c"priced")? { 0. } else { 1. })
                    - (if yes(right, c"priced")? { 0. } else { 1. });
                if diff == 0. {
                    let l = left.get(c"blended")?;
                    let r = right.get(c"blended")?;
                    diff = (if l.nullish()? {
                        f64::INFINITY
                    } else {
                        l.number()?
                    }) - (if r.nullish()? {
                        f64::INFINITY
                    } else {
                        r.number()?
                    });
                }
                if diff == 0. || diff.is_nan() {
                    diff = call(
                        left.get(c"modelId")?,
                        c"localeCompare",
                        &[right.get(c"modelId")?],
                    )?
                    .number()?;
                }
                if diff == 0. || diff.is_nan() {
                    return call(
                        left.get(c"providerKey")?,
                        c"localeCompare",
                        &[right.get(c"providerKey")?],
                    );
                }
                num(s, diff)
            })?],
        )?;
        let out = array(s)?;
        call(hits, c"slice", &[num(s, 0.)?, num(s, cap)?])?.for_each(|r| {
            let cost = r.get(c"cost")?;
            let row = fields(
                s,
                &[
                    ("model", r.get(c"modelId")?),
                    ("name", r.get(c"name")?),
                    ("providerKey", r.get(c"providerKey")?),
                    ("input", cost.get(c"input")?),
                    ("output", cost.get(c"output")?),
                    ("cacheRead", cost.get(c"cacheRead")?),
                    ("cacheWrite", cost.get(c"cacheWrite")?),
                    ("blended", r.get(c"blended")?),
                    ("context", r.get(c"limit")?.get(c"context")?),
                    ("priced", r.get(c"priced")?),
                    ("source", s.get(c"source")?),
                    ("fetchedAt", s.get(c"fetchedAt")?),
                ],
            )?
            .freeze()?;
            call(out, c"push", &[row])?;
            Ok(())
        })?;
        Ok(out)
    })?
    .unwrap_or(array(s)?))
}
