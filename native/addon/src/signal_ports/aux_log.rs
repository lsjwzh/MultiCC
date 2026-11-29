//! Bounded attribution evidence journal; injected filesystems retain their contract.
use super::util::*;
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    let out = defaulted_methods(
        p,
        &[
            ("createAuxRunLog", 0, 1, create),
            ("safeSessionName", 1, 1, |p, a| safe(p, a[0])),
        ],
    )?;
    out.set(c"DEFAULT_MAX_RUNS_PER_SESSION", num(p, 200.)?)?;
    out.set(c"DEFAULT_MAX_FIELD_CHARS", num(p, 20000.)?)?;
    Ok(out)
}
fn safe<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    call(
        native(p)?,
        c"journalFileStem",
        &[str0(id)?, flag(p, false)?],
    )
}
fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let d = default_object(a[0])?;
    if !d.get(c"dir")?.truthy()? {
        return Err(p.type_error("[aux-run-log] dir is required"));
    }
    let p = fields(
        p,
        &[
            ("ports", root(p)?),
            ("dir", d.get(c"dir")?),
            (
                "now",
                with_default(d.get(c"now")?, p.global()?.get(c"Date")?.get(c"now")?)?,
            ),
            (
                "log",
                with_default(d.get(c"log")?, function(p, "", 0, 0, noop)?)?,
            ),
            (
                "maxRuns",
                with_default(d.get(c"maxRunsPerSession")?, num(p, 200.)?)?,
            ),
            (
                "maxChars",
                with_default(d.get(c"maxFieldChars")?, num(p, 20000.)?)?,
            ),
            (
                "fs",
                with_default(d.get(c"fileSystem")?, root(p)?.get(c"fs")?)?,
            ),
        ],
    )?;
    p.set(
        c"arithmetic",
        methods(
            p,
            &[
                ("within", 2, |p, a| {
                    flag(p, a[0].number()? <= a[1].number()?)
                }),
                ("over", 2, |p, a| num(p, a[0].number()? - a[1].number()?)),
            ],
        )?,
    )?;
    defaulted_methods(
        p,
        &[
            ("record", 1, 2, record),
            ("list", 1, 2, |p, a| {
                let runs = read(p, a[0])?;
                let limit =
                    with_default(default_object(a[1])?.get(c"limit")?, num(p, 0.)?)?.number()?;
                if limit > 0. && length(runs)? as f64 > limit {
                    slice(runs, length(runs)? as f64 - limit, None)
                } else {
                    Ok(runs)
                }
            }),
            ("get", 2, 2, |p, a| {
                if !a[1].truthy()? {
                    return null(p);
                }
                let runs = read(p, a[0])?;
                for i in (0..length(runs)?).rev() {
                    let r = runs.element(i)?;
                    if r.get(c"runId")?.equals(a[1])? {
                        return Ok(r);
                    }
                }
                null(p)
            }),
            ("byAnchor", 2, 2, |p, a| {
                select(p, a[0], a[1], c"anchorMessageId")
            }),
            ("byTask", 2, 2, |p, a| select(p, a[0], a[1], c"taskId")),
            ("sessions", 0, 0, sessions),
            ("fileFor", 1, 1, |p, a| file(p, a[0])),
        ],
    )
}
fn file<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    call(
        root(p)?.get(c"path")?,
        c"join",
        &[p.get(c"dir")?, cat(p, &[safe(p, id)?, text(p, ".jsonl")?])?],
    )
}
fn report<'a>(p: L<'a>, event: &str, key: &str, id: L<'a>, e: L<'a>) -> Result<()> {
    p.get(c"log")?.call_plain(&[
        text(p, event)?,
        fields(p, &[(key, id), ("error", e.get(c"message")?)])?,
    ])?;
    Ok(())
}
fn read<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let result = (|| {
        call(
            p.get(c"fs")?,
            c"readFileSync",
            &[file(p, id)?, text(p, "utf8")?],
        )
    })();
    match result {
        Ok(v) => call(native(p)?, c"journalDecode", &[v, flag(p, true)?])?.get(c"rows"),
        Err(e) => {
            let e = caught_value(p, e)?;
            if !eq(e.get(c"code")?, "ENOENT")? {
                report(p, "aux_run_log_read_failed", "sessionId", id, e)?;
            }
            array(p)
        }
    }
}
fn rotate<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let runs = read(p, id)?;
    let cap = p.get(c"maxRuns")?.number()?;
    if length(runs)? as f64 <= cap {
        return flag(p, false);
    }
    let kept = slice(runs, length(runs)? as f64 - cap, None)?;
    let lines = array(p)?;
    for i in 0..length(kept)? {
        push(
            lines,
            cat(p, &[stringify(kept.element(i)?)?, text(p, "\n")?])?,
        )?;
    }
    let target = file(p, id)?;
    let temp = cat(p, &[target, text(p, ".rotate.tmp")?])?;
    let result = (|| {
        call(
            p.get(c"fs")?,
            c"writeFileSync",
            &[
                temp,
                join(lines, "")?,
                fields(p, &[("mode", num(p, 384.)?)])?,
            ],
        )?;
        call(p.get(c"fs")?, c"renameSync", &[temp, target])?;
        flag(p, true)
    })();
    match result {
        Ok(v) => Ok(v),
        Err(e) => {
            report(
                p,
                "aux_run_log_rotate_failed",
                "sessionId",
                id,
                caught_value(p, e)?,
            )?;
            p.catch(|| call(p.get(c"fs")?, c"unlinkSync", &[temp]))?;
            flag(p, false)
        }
    }
}
fn record<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let key = str0(a[0])?;
    if !key.truthy()? {
        return null(p);
    }
    let entry = call(
        native(p)?,
        c"auxLogRecord",
        &[
            key,
            default_object(a[1])?,
            p.get(c"now")?,
            function(p, "", 1, 1, |p, a| {
                call(
                    native(p)?,
                    c"auxLogClip",
                    &[a[0], p.get(c"maxChars")?, p.get(c"arithmetic")?],
                )
            })?,
        ],
    )?;
    let mkdir = call(
        p.get(c"fs")?,
        c"mkdirSync",
        &[
            p.get(c"dir")?,
            fields(p, &[("recursive", flag(p, true)?), ("mode", num(p, 448.)?)])?,
        ],
    );
    if let Err(e) = mkdir {
        let e = caught_value(p, e)?;
        report(p, "aux_run_log_mkdir_failed", "dir", p.get(c"dir")?, e)?;
        return Ok(entry);
    }
    let append = (|| {
        call(
            p.get(c"fs")?,
            c"appendFileSync",
            &[
                file(p, key)?,
                cat(p, &[stringify(entry)?, text(p, "\n")?])?,
                fields(p, &[("mode", num(p, 384.)?)])?,
            ],
        )
    })();
    if let Err(e) = append {
        report(
            p,
            "aux_run_log_append_failed",
            "sessionId",
            key,
            caught_value(p, e)?,
        )?;
        return Ok(entry);
    }
    p.catch(|| {
        if call(p.get(c"fs")?, c"statSync", &[file(p, key)?])?
            .get(c"size")?
            .number()?
            > p.get(c"maxRuns")?.number()? * 512.
        {
            rotate(p, key)?;
        }
        undef(p)
    })?;
    Ok(entry)
}
fn select<'a>(p: L<'a>, id: L<'a>, value: L<'a>, key: &std::ffi::CStr) -> Result<L<'a>> {
    let out = array(p)?;
    if !value.truthy()? {
        return Ok(out);
    }
    let runs = read(p, id)?;
    for i in 0..length(runs)? {
        let r = runs.element(i)?;
        if r.get(key)?.equals(value)? {
            push(out, r)?;
        }
    }
    Ok(out)
}
fn sessions<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let result = (|| {
        let files = call(p.get(c"fs")?, c"readdirSync", &[p.get(c"dir")?])?;
        let out = array(p)?;
        for i in 0..length(files)? {
            let f = files.element(i)?;
            if call(f, c"endsWith", &[text(p, ".jsonl")?])?.truthy()? {
                push(out, slice(f, 0., Some(-6.))?)?;
            }
        }
        Ok(out)
    })();
    match result {
        Ok(v) => Ok(v),
        Err(e) => {
            let e = caught_value(p, e)?;
            if !eq(e.get(c"code")?, "ENOENT")? {
                report(
                    p,
                    "aux_run_log_list_sessions_failed",
                    "dir",
                    p.get(c"dir")?,
                    e,
                )?;
            }
            array(p)
        }
    }
}
