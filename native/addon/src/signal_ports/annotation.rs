//! Annotation configuration cache and bounded, independent webhook deliveries.
use super::util::*;
pub(super) fn get_api(p: L<'_>) -> Result<L<'_>> {
    let value = root(p)?.get(c"annotation")?;
    if value.undefined()? {
        api(p)
    } else {
        Ok(value)
    }
}
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    let paths = call(
        root(p)?.get(c"appPaths")?,
        c"createPaths",
        &[fields(
            p,
            &[(
                "dataDir",
                root(p)?
                    .get(c"process")?
                    .get(c"env")?
                    .get(c"MULTICC_DATA_DIR")?,
            )],
        )?],
    )?;
    let path = root(p)?.get(c"path")?;
    let config = if paths.get(c"root")?.equals(paths.get(c"pkgRoot")?)? {
        call(
            path,
            c"join",
            &[
                call(root(p)?.get(c"os")?, c"homedir", &[])?,
                text(p, ".multicc")?,
                text(p, "annotation-live.json")?,
            ],
        )?
    } else {
        call(
            path,
            c"join",
            &[paths.get(c"root")?, text(p, "annotation-live.json")?],
        )?
    };
    let p = fields(
        p,
        &[
            ("ports", root(p)?),
            ("CONFIG", config),
            ("cacheMtime", num(p, 0.)?),
            ("cacheTargets", null(p)?),
        ],
    )?;
    let out = defaulted_methods(
        p,
        &[
            ("loadTargets", 0, 1, |p, a| {
                load(p, with_default(a[0], p.get(c"CONFIG")?)?)
            }),
            ("relayTargets", 1, 2, |p, a| {
                targets(p, a[0], with_default(a[1], p.get(c"CONFIG")?)?)
            }),
            ("relay", 1, 1, |p, a| async_result(p, || relay(p, a[0]))),
            ("_resetForTests", 0, 0, |p, _| {
                p.set(c"cacheMtime", num(p, 0.)?)?;
                p.set(c"cacheTargets", null(p)?)?;
                undef(p)
            }),
        ],
    )?;
    out.set(c"CONFIG", config)?;
    root(p)?.set(c"annotation", out)?;
    Ok(out)
}
fn load<'a>(p: L<'a>, file: L<'a>) -> Result<L<'a>> {
    let production = file.equals(p.get(c"CONFIG")?)?;
    let result = (|| {
        let fs = root(p)?.get(c"fs")?;
        let st = call(fs, c"statSync", &[file])?;
        if production
            && p.get(c"cacheTargets")?.truthy()?
            && p.get(c"cacheMtime")?.equals(st.get(c"mtimeMs")?)?
        {
            return p.get(c"cacheTargets");
        }
        let raw = parse(call(fs, c"readFileSync", &[file, text(p, "utf8")?])?)?;
        let out = array(p)?;
        if raw.is_array()? {
            for i in 0..length(raw)? {
                let t = raw.element(i)?;
                if t.truthy()?
                    && t.get(c"url")?.kind()? == sys::ValueType::napi_string
                    && matches(t.get(c"url")?, r"^https?://")?
                {
                    push(out, t)?;
                }
            }
        }
        if production {
            p.set(c"cacheMtime", st.get(c"mtimeMs")?)?;
            p.set(c"cacheTargets", out)?;
        }
        Ok(out)
    })();
    match result {
        Ok(v) => Ok(v),
        Err(e) => {
            caught_value(p, e)?;
            if production {
                p.set(c"cacheTargets", array(p)?)?;
                p.set(c"cacheMtime", num(p, 0.)?)?;
            }
            array(p)
        }
    }
}
fn regex_ok<'a>(pattern: L<'a>, value: L<'a>) -> Result<bool> {
    if pattern.nullish()? || eq(pattern, "")? {
        return Ok(true);
    }
    let result = (|| {
        call(
            pattern.global()?.get(c"RegExp")?.construct(&[pattern])?,
            c"test",
            &[value],
        )?
        .truthy()
    })();
    match result {
        Ok(v) => Ok(v),
        Err(e) => {
            caught_value(pattern, e)?;
            Ok(false)
        }
    }
}
fn targets<'a>(p: L<'a>, input: L<'a>, file: L<'a>) -> Result<L<'a>> {
    let session = input.get(c"sessionId")?;
    let src = input.get(c"src")?;
    let loaded = load(p, file)?;
    let out = array(p)?;
    for i in 0..length(loaded)? {
        let t = loaded.element(i)?;
        let m = or(t.get(c"match")?, obj(p)?)?;
        if regex_ok(m.get(c"session")?, str0(session)?)? && regex_ok(m.get(c"src")?, str0(src)?)? {
            push(out, t)?;
        }
    }
    Ok(out)
}
fn relay<'a>(p: L<'a>, payload: L<'a>) -> Result<L<'a>> {
    let hits = targets(p, payload, p.get(c"CONFIG")?)?;
    let state = fields(p, &[("count", hits.get(c"length")?)])?;
    let pending = array(p)?;
    for i in 0..length(hits)? {
        let request = async_result(p, || {
            let response = p.global()?.get(c"fetch")?.call_plain(&[
                hits.element(i)?.get(c"url")?,
                fields(
                    p,
                    &[
                        ("method", text(p, "POST")?),
                        (
                            "headers",
                            fields(p, &[("Content-Type", text(p, "application/json")?)])?,
                        ),
                        ("body", stringify(payload)?),
                        (
                            "signal",
                            call(
                                p.global()?.get(c"AbortSignal")?,
                                c"timeout",
                                &[num(p, 8000.)?],
                            )?,
                        ),
                    ],
                )?,
            ])?;
            then(response, p, |p, a| {
                let response = a[0];
                let data = recover(call(response, c"json", &[])?, p, |p, _| obj(p))?;
                then(data, response, |response, a| {
                    let d = a[0];
                    fields(
                        response,
                        &[
                            (
                                "ok",
                                flag(
                                    response,
                                    response.get(c"ok")?.truthy()? && !d.get(c"ok")?.is_false()?,
                                )?,
                            ),
                            ("refresh", flag(response, d.get(c"refresh")?.is_true()?)?),
                            (
                                "text",
                                if d.get(c"text")?.kind()? == sys::ValueType::napi_string {
                                    slice(d.get(c"text")?, 0., Some(300.))?
                                } else {
                                    text(response, "")?
                                },
                            ),
                        ],
                    )
                })
            })
        })?;
        push(
            pending,
            recover(request, p, |p, a| {
                let e = a[0];
                fields(
                    p,
                    &[
                        ("ok", flag(p, false)?),
                        ("refresh", flag(p, false)?),
                        ("text", text(p, "")?),
                        (
                            "error",
                            slice(
                                string(or(if e.truthy()? { e.get(c"message")? } else { e }, e)?)?,
                                0.,
                                Some(200.),
                            )?,
                        ),
                    ],
                )
            })?,
        )?;
    }
    then(all(pending)?, state, |p, a| {
        fields(p, &[("relayed", p.get(c"count")?), ("results", a[0])])
    })
}
