//! CDP daemon socket exchange and injectable process/time ports.
use super::*;
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    let p = state(
        p,
        &[(
            "execFile",
            require(p, "node:child_process")?.get(c"execFile")?,
        )],
    )?;
    let fs = require(p, "node:fs")?;
    let process = process(p)?;
    let out = fields(
        p,
        &[
            ("env", process.get(c"env")?),
            ("platform", process.get(c"platform")?),
            ("arch", process.get(c"arch")?),
            (
                "binName",
                text(
                    p,
                    if eq(process.get(c"platform")?, "win32")? {
                        "multicc-cdpd.exe"
                    } else {
                        "multicc-cdpd"
                    },
                )?,
            ),
            (
                "prebuilt",
                join_path(
                    p,
                    &[
                        ports(p)?.get(c"moduleDir")?,
                        text(p, "..")?,
                        text(p, "..")?,
                        text(p, "native")?,
                        text(p, "prebuilt")?,
                    ],
                )?,
            ),
            ("fs", fs),
            ("fileSystem", fs),
            ("os", require(p, "node:os")?),
            ("path", require(p, "node:path")?),
            ("netModule", require(p, "node:net")?),
            ("logger", p.global()?.get(c"console")?),
            ("spawnFn", require(p, "node:child_process")?.get(c"spawn")?),
        ],
    )?;
    out.spread_from(methods(
        p,
        &[
            ("deadline", 1, |p, a| numeric_left_add(date_now(p)?, a[0])),
            ("beforeDeadline", 1, |p, a| {
                flag(p, comparison::lt(date_now(p)?, a[0])?)
            }),
            ("wait", 1, |p, a| promise_after(p, a[0])),
        ],
    )?)?;
    out.set(c"startTimeoutMs", num(p, 4000.)?)?;
    out.spread_from(methods(
        p,
        &[
            ("safeUserName", 0, |p, _| {
                Ok(
                    p.catch(|| call(require(p, "node:os")?, c"userInfo", &[])?.get(c"username"))?
                        .unwrap_or(text(p, "default")?),
                )
            }),
            ("run", 1, run),
            ("request", 4, request),
        ],
    )?)?;
    Ok(out)
}
fn run<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    promise(
        state(p, &[("file", a[0]), ("execFile", p.get(c"execFile")?)])?,
        |p, a| {
            callbacks(p, a)?;
            p.get(c"execFile")?.call_plain(&[
                p.get(c"file")?,
                strings(p, &["--version"])?,
                fields(
                    p,
                    &[
                        ("windowsHide", flag(p, true)?),
                        ("encoding", text(p, "utf8")?),
                        ("timeout", num(p, 10000.)?),
                    ],
                )?,
                function(p, "", 2, 2, |p, a| {
                    p.get(c"resolve")?
                        .call_plain(&[fields(p, &[("stdout", a[1])])?])
                })?,
            ])?;
            undef(p)
        },
    )
}
fn request<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    promise(
        state(
            p,
            &[
                ("body", a[0]),
                ("socketPath", a[1]),
                ("netModule", a[2]),
                ("timeout", a[3]),
                ("buffer", text(p, "")?),
            ],
        )?,
        execute,
    )
}
fn done<'a>(p: L<'a>, value: L<'a>) -> Result<L<'a>> {
    if p.get(c"settled")?.truthy()? {
        return undef(p);
    }
    p.set(c"settled", flag(p, true)?)?;
    clear_timer(p, c"timer")?;
    p.catch(|| {
        let connection = p.get(c"connection")?;
        if connection.truthy()? {
            call(connection, c"destroy", &[])
        } else {
            undef(p)
        }
    })?;
    p.get(c"resolve")?.call_plain(&[value])?;
    undef(p)
}
fn closed<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    done(p, null(p)?)
}
fn execute<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    callbacks(p, a)?;
    let t = timer(p, closed, p.get(c"timeout")?)?;
    p.set(c"timer", t)?;
    unref(t)?;
    let connection = p.catch(|| {
        call(
            p.get(c"netModule")?,
            c"createConnection",
            &[fields(
                p,
                &[("path", p.get(c"socketPath")?.call_plain(&[])?)],
            )?],
        )
    })?;
    let Some(connection) = connection else {
        return closed(p, &mut []);
    };
    p.set(c"connection", connection)?;
    call(
        connection,
        c"on",
        &[
            text(p, "connect")?,
            function(p, "", 0, 0, |p, _| {
                call(
                    p.get(c"connection")?,
                    c"write",
                    &[cat(
                        p,
                        &[string(stringify(p.get(c"body")?)?)?, text(p, "\n")?],
                    )?],
                )
            })?,
        ],
    )?;
    call(
        connection,
        c"on",
        &[text(p, "data")?, function(p, "", 1, 1, data)?],
    )?;
    for event in ["error", "close"] {
        call(
            connection,
            c"on",
            &[text(p, event)?, function(p, "", 0, 0, closed)?],
        )?;
    }
    undef(p)
}
fn data<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    // Preserve the legacy per-chunk UTF-8 conversion, including split sequences.
    let buffer = numeric_left_add(
        p.get(c"buffer")?,
        call(a[0], c"toString", &[text(p, "utf8")?])?,
    )?;
    p.set(c"buffer", buffer)?;
    let newline = call(buffer, c"indexOf", &[text(p, "\n")?])?;
    if newline.number()? < 0. {
        return undef(p);
    }
    let run = || done(p, parse(call(buffer, c"slice", &[num(p, 0.)?, newline])?)?);
    match run() {
        Ok(v) => Ok(v),
        Err(error) => {
            caught_value(p, error)?;
            done(p, null(p)?)
        }
    }
}
