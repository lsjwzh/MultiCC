//! Shell process supervision. Signals only target the captured child/group;
//! completion clears delayed SIGKILL before a process id can be reused.
use super::*;
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    let child = require(p, "node:child_process")?;
    let p = state(
        p,
        &[
            ("spawn", child.get(c"spawn")?),
            ("execFile", child.get(c"execFile")?),
        ],
    )?;
    defaulted_methods(
        p,
        &[("startShell", 1, 2, start), ("execGitFile", 2, 2, git)],
    )
}
fn home_dir(p: L<'_>) -> Result<L<'_>> {
    let env = process(p)?.get(c"env")?;
    let home = env.get(c"HOME")?;
    if home.truthy()? {
        return Ok(home);
    }
    let home = env.get(c"USERPROFILE")?;
    or(home, undef(p)?)
}
fn start<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let opts = default_object(a[1])?;
    let timeout = with_default(opts.get(c"timeoutMs")?, num(p, 600000.)?)?;
    let output = with_default(
        opts.get(c"onOutput")?,
        function(p, "onOutput", 0, 0, no_op)?,
    )?;
    let win = eq(process(p)?.get(c"platform")?, "win32")?;
    let child = || {
        let options = fields(p, &[("cwd", home_dir(p)?)])?;
        options.set(
            if win { c"windowsHide" } else { c"detached" },
            flag(p, true)?,
        )?;
        options.set(c"stdio", strings(p, &["ignore", "pipe", "pipe"])?)?;
        p.get(c"spawn")?.call_plain(&[
            text(p, if win { "cmd.exe" } else { "/bin/sh" })?,
            array_of(p, &[text(p, if win { "/c" } else { "-c" })?, a[0]])?,
            options,
        ])
    };
    let child = match child() {
        Ok(child) => child,
        Err(error) => {
            let error = caught_value(p, error)?;
            return fields(
                p,
                &[
                    (
                        "done",
                        resolved(fields(
                            p,
                            &[
                                ("code", null(p)?),
                                ("timedOut", flag(p, false)?),
                                ("error", error.get(c"message")?),
                            ],
                        )?)?,
                    ),
                    ("stop", function(p, "stop", 0, 0, no_op)?),
                ],
            );
        }
    };
    let p = state(
        p,
        &[
            ("child", child),
            ("isWin", flag(p, win)?),
            ("onOutput", output),
            ("settled", flag(p, false)?),
            ("timedOut", flag(p, false)?),
            ("killTimer", null(p)?),
        ],
    )?;
    let stop = function(p, "stop", 0, 0, stop)?;
    let deadline = timer(p, deadline, timeout)?;
    p.set(c"deadline", deadline)?;
    unref(deadline)?;
    let done = promise(p, execute)?;
    fields(p, &[("done", done), ("stop", stop)])
}
fn kill<'a>(p: L<'a>, signal: &str) -> Result<()> {
    let child = p.get(c"child")?;
    let sig = text(p, signal)?;
    let attempt = p.catch(|| {
        if p.get(c"isWin")?.truthy()? {
            call(child, c"kill", &[sig])
        } else {
            call(
                process(p)?,
                c"kill",
                &[num(p, -child.get(c"pid")?.number()?)?, sig],
            )
        }
    })?;
    if attempt.is_none() {
        p.catch(|| call(child, c"kill", &[sig]))?;
    }
    Ok(())
}
fn stop<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    if p.get(c"settled")?.truthy()? || p.get(c"killTimer")?.truthy()? {
        return undef(p);
    }
    kill(p, "SIGTERM")?;
    let t = timer(
        p,
        |p, _| {
            if !p.get(c"settled")?.truthy()? {
                kill(p, "SIGKILL")?;
            }
            undef(p)
        },
        num(p, 2000.)?,
    )?;
    p.set(c"killTimer", t)?;
    unref(t)?;
    undef(p)
}
fn deadline<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    p.set(c"timedOut", flag(p, true)?)?;
    stop(p, &mut [])
}
fn execute<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    callbacks(p, a)?;
    p.set(c"spawnError", null(p)?)?;
    let child = p.get(c"child")?;
    for key in [c"stdout", c"stderr"] {
        call(child.get(key)?, c"setEncoding", &[text(p, "utf8")?])?;
    }
    call(
        child.get(c"stdout")?,
        c"on",
        &[
            text(p, "data")?,
            function(p, "", 1, 1, |p, a| {
                p.get(c"onOutput")?.call_plain(&[a[0], text(p, "stdout")?])
            })?,
        ],
    )?;
    call(
        child.get(c"stderr")?,
        c"on",
        &[
            text(p, "data")?,
            function(p, "", 1, 1, |p, a| {
                p.get(c"onOutput")?.call_plain(&[a[0], text(p, "stderr")?])
            })?,
        ],
    )?;
    call(
        child,
        c"on",
        &[
            text(p, "error")?,
            function(p, "", 1, 1, |p, a| {
                p.set(c"spawnError", a[0].get(c"message")?)?;
                finish(p, null(p)?)
            })?,
        ],
    )?;
    call(
        child,
        c"on",
        &[
            text(p, "close")?,
            function(p, "", 1, 1, |p, a| finish(p, a[0]))?,
        ],
    )?;
    undef(p)
}
fn finish<'a>(p: L<'a>, code: L<'a>) -> Result<L<'a>> {
    if p.get(c"settled")?.truthy()? {
        return undef(p);
    }
    p.set(c"settled", flag(p, true)?)?;
    clear_timer(p, c"deadline")?;
    clear_timer(p, c"killTimer")?;
    p.get(c"resolve")?.call_plain(&[fields(
        p,
        &[
            ("code", code),
            ("timedOut", p.get(c"timedOut")?),
            ("error", p.get(c"spawnError")?),
        ],
    )?])?;
    undef(p)
}
fn git<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    promise(
        state(
            p,
            &[
                ("file", a[0]),
                ("args", a[1]),
                ("execFile", p.get(c"execFile")?),
            ],
        )?,
        |p, a| {
            callbacks(p, a)?;
            p.get(c"execFile")?.call_plain(&[
                p.get(c"file")?,
                p.get(c"args")?,
                fields(
                    p,
                    &[
                        ("timeout", num(p, 15000.)?),
                        ("windowsHide", flag(p, true)?),
                    ],
                )?,
                function(p, "", 2, 2, |p, a| {
                    let code = if a[0].truthy()? {
                        or(a[0].get(c"code")?, num(p, 1.)?)?
                    } else {
                        num(p, 0.)?
                    };
                    p.get(c"resolve")?.call_plain(&[fields(
                        p,
                        &[("code", code), ("stdout", string(or(a[1], text(p, "")?)?)?)],
                    )?])
                })?,
            ])?;
            undef(p)
        },
    )
}
