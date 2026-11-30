use super::*;

fn watcher(s: L<'_>) -> Result<L<'_>> {
    if s.get(c"watcher")?.truthy()? {
        return undef(s);
    }
    let dir = s.get(c"shared")?;
    if !call(s.get(c"fs")?, c"existsSync", &[dir])?.truthy()? {
        return undef(s);
    }
    let finish = fields(
        s,
        &[
            ("stabilityThreshold", num(s, 2000.)?),
            ("pollInterval", num(s, 500.)?),
        ],
    )?;
    let opts = fields(
        s,
        &[
            ("ignoreInitial", flag(s, true)?),
            ("depth", num(s, 0.)?),
            ("awaitWriteFinish", finish),
        ],
    )?;
    let active = call(s.get(c"chokidar")?, c"watch", &[dir, opts])?;
    s.set(c"watcher", active)?;
    let sync = function(s, "syncFromWatcher", 0, 0, |s, _| {
        if let Err(e) = files::sync(s) {
            background(s, "watch sync", caught_value(s, e)?)?;
        }
        undef(s)
    })?;
    for name in ["addDir", "unlinkDir"] {
        call(active, c"on", &[text(s, name)?, sync])?;
    }
    call(
        active,
        c"on",
        &[
            text(s, "error")?,
            function(s, "watcherError", 1, 1, |s, a| {
                background(s, "watcher", a[0])?;
                undef(s)
            })?,
        ],
    )?;
    message(
        s,
        c"log",
        "[multicc/skills] watching ~/.agents/skills for changes".into(),
    )?;
    undef(s)
}
fn tick<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let work = || {
        let imported = call(s.get(c"skillConverter")?, c"importAllProviderSkills", &[])?;
        files::sync(s)?;
        record(
            s,
            fields(
                s,
                &[
                    (
                        "reverseImportCount",
                        or(imported, array(s)?)?.get(c"length")?,
                    ),
                    ("error", null(s)?),
                ],
            )?,
        )
    };
    if let Err(e) = work() {
        background(s, "periodic sync", caught_value(s, e)?)?;
    }
    undef(s)
}
pub(super) fn run(s: L<'_>) -> Result<L<'_>> {
    if s.get(c"running")?.truthy()? {
        let error = error_value(s, "sync already running")?;
        error.set(c"code", text(s, "SKILL_SYNC_RUNNING")?)?;
        return Err(error.throw_error());
    }
    s.set(c"running", flag(s, true)?)?;
    let work = || {
        let installed = files::install(s)?;
        let imported = call(s.get(c"skillConverter")?, c"importAllProviderSkills", &[])?;
        files::sync(s)?;
        record(
            s,
            fields(
                s,
                &[
                    ("bundledInstallCount", installed),
                    (
                        "reverseImportCount",
                        or(imported, array(s)?)?.get(c"length")?,
                    ),
                    ("error", null(s)?),
                ],
            )?,
        )
    };
    match work() {
        Ok(v) => {
            s.set(c"running", flag(s, false)?)?;
            Ok(v)
        }
        Err(e) => {
            let cause = caught_value(s, e)?;
            s.catch(|| record(s, fields(s, &[("error", safe(s, cause)?)])?))?;
            s.set(c"running", flag(s, false)?)?;
            Err(cause.throw_error())
        }
    }
}
pub(super) fn start(s: L<'_>) -> Result<L<'_>> {
    if s.get(c"started")?.truthy()? {
        return status(s);
    }
    s.set(c"accepting", flag(s, true)?)?;
    let bundled = files::install(s)?;
    let agent = s.get(c"agent")?;
    if agent.truthy()? {
        call(agent, c"ensure", &[])?;
    }
    let cdpd = s.get(c"cdpd")?;
    if cdpd.truthy()? {
        let ensure = call(cdpd, c"ensure", &[])?;
        call(
            ensure,
            c"catch",
            &[function(s, "cdpdFailure", 1, 1, |s, a| {
                background(s, "cdpd start", a[0])?;
                undef(s)
            })?],
        )?;
    }
    let mut imported = array(s)?;
    let mut sync = || -> Result<L<'_>> {
        imported = or(
            call(s.get(c"skillConverter")?, c"importAllProviderSkills", &[])?,
            array(s)?,
        )?;
        files::sync(s)
    };
    if let Err(e) = (sync)() {
        background(s, "startup sync", caught_value(s, e)?)?;
    }
    record(
        s,
        fields(
            s,
            &[
                ("bundledInstallCount", bundled),
                ("reverseImportCount", imported.get(c"length")?),
            ],
        )?,
    )?;
    s.catch(|| watcher(s))?;
    match s.get(c"setTimer")?.call_plain(&[
        function(s, "syncFromTimer", 0, 0, tick)?,
        s.get(c"interval")?,
    ]) {
        Ok(timer) => s.set(c"timer", timer)?,
        Err(e) => background(s, "timer setup", caught_value(s, e)?)?,
    }
    let timer = s.get(c"timer")?;
    if callable(timer.optional(c"unref")?)? {
        call(timer, c"unref", &[])?;
    }
    s.set(c"started", flag(s, timer.truthy()?)?)?;
    status(s)
}
fn stopped(s: L<'_>) -> Result<L<'_>> {
    s.set(c"started", flag(s, false)?)?;
    undef(s)
}
fn close_watcher(s: L<'_>) -> Result<L<'_>> {
    let w = s.get(c"watcher")?;
    if !w.truthy()? {
        return stopped(s);
    }
    s.set(c"watcher", null(s)?)?;
    let close = invoke(w, c"close", &[])?;
    let done = function(s, "stopped", 0, 0, |s, _| stopped(s))?;
    call(close, c"then", &[done, done])
}
pub(super) fn stop(s: L<'_>) -> Result<L<'_>> {
    async_result(s, || {
        s.set(c"accepting", flag(s, false)?)?;
        let timer = s.get(c"timer")?;
        if timer.truthy()? {
            s.get(c"clearTimer")?.call_plain(&[timer])?;
            s.set(c"timer", null(s)?)?;
        }
        let converter = s.get(c"skillConverter")?;
        s.catch(|| {
            if callable(converter.get(c"stop")?)? {
                call(converter, c"stop", &[])?;
            }
            undef(s)
        })?;
        let pending = s.get(c"pending")?;
        if size(pending)? > 0. {
            then(
                call(
                    s.global()?.get(c"Promise")?,
                    c"allSettled",
                    &[list(pending)?],
                )?,
                s,
                |s, _| close_watcher(s),
            )
        } else {
            close_watcher(s)
        }
    })
}
