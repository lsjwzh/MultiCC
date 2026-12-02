use super::*;
fn db_path<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let env = if a[0].undefined()? {
        process(p)?.get(c"env")?
    } else {
        a[0]
    };
    let root = env.get(c"XDG_DATA_HOME")?;
    let root = if root.truthy()? {
        root
    } else {
        join_path(
            p,
            &[
                call(require(p, "node:os")?, c"homedir", &[])?,
                text(p, ".local")?,
                text(p, "share")?,
            ],
        )?
    };
    join_path(p, &[root, text(p, "opencode")?, text(p, "opencode.db")?])
}
fn resume<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let id = if eq(a[0], "claude")? {
        let id = a[1].optional(c"streamSessionId")?;
        if id.truthy()? {
            id
        } else {
            a[1].optional(c"cliSessionId")?
        }
    } else {
        a[1].optional(c"cliSessionId")?
    };
    if id.truthy()? {
        string(id)
    } else {
        null(p)
    }
}
fn probe<'a>(p: L<'a>, a: &mut [L<'a>], asynchronous: bool) -> Result<L<'a>> {
    let opts = default_object(a[2])?;
    let env = opts.get(c"env")?;
    let env = if env.truthy()? {
        env
    } else {
        process(p)?.get(c"env")?
    };
    let id = resume(p, &mut [a[0], a[1]])?;
    if !id.truthy()? || eq(env.get(c"MULTICC_NATIVE_SESSION_PROBE")?, "0")? {
        return null(p);
    }
    let cli = string(a[0])?;
    let home = opts.get(c"homeDir")?;
    let home = if home.truthy()? {
        home
    } else {
        call(require(p, "node:os")?, c"homedir", &[])?
    };
    let claude = or(env.get(c"CLAUDE_CONFIG_DIR")?, null(p)?)?;
    let codex = or(env.get(c"CODEX_HOME")?, null(p)?)?;
    let db = if opts.get(c"dbPath")?.undefined()? {
        db_path(p, &mut [undef(p)?])?
    } else {
        opts.get(c"dbPath")?
    };
    let input = stringify(fields(
        p,
        &[
            ("cli", cli),
            ("id", id),
            ("home", home),
            ("claudeConfig", claude),
            ("codexHome", codex),
            ("dbPath", db),
        ],
    )?)?;
    if asynchronous && !opts.get(c"fs")?.truthy()? {
        call(native(p)?, c"nativeSessionProbeAsync", &[input])
    } else {
        call(
            native(p)?,
            c"nativeSessionProbeSync",
            &[input, opts.get(c"fs")?],
        )
    }
}
pub(super) fn probe_api(p: L<'_>) -> Result<L<'_>> {
    defaulted_methods(
        p,
        &[
            ("opencodeDbPath", 0, 1, db_path),
            ("resumeId", 2, 2, resume),
            ("opencodeSessionExists", 1, 2, |p, a| {
                let opts = default_object(a[1])?;
                let db = opts.get(c"dbPath")?;
                let db = if db.undefined()? {
                    db_path(p, &mut [undef(p)?])?
                } else {
                    db
                };
                if a[0].truthy()? && db.truthy()? {
                    call(native(p)?, c"opencodeSessionProbe", &[db, string(a[0])?])
                } else {
                    null(p)
                }
            }),
            ("nativeSessionExists", 2, 3, |p, a| probe(p, a, false)),
            ("nativeSessionExistsAsync", 2, 3, |p, a| probe(p, a, true)),
        ],
    )
}
pub(super) fn read_tail<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let fs = a[0];
    let fd = call(fs, c"openSync", &[a[1], text(p, "r")?])?;
    let result = (|| {
        let size = call(fs, c"fstatSync", &[fd])?.get(c"size")?;
        let length = call(p.global()?.get(c"Math")?, c"min", &[size, a[2]])?;
        let buffer = call(p.global()?.get(c"Buffer")?, c"alloc", &[length])?;
        call(
            fs,
            c"readSync",
            &[
                fd,
                buffer,
                num(p, 0.)?,
                length,
                num(p, size.number()? - length.number()?)?,
            ],
        )?;
        call(buffer, c"toString", &[text(p, "utf8")?])
    })();
    let result = match result {
        Ok(v) => Ok(v),
        Err(error) => Err(caught_value(p, error)?),
    };
    call(fs, c"closeSync", &[fd])?;
    result.map_err(|error| error.throw_error())
}
fn notice_failed<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let message = a[0].optional(c"message")?;
    let message = if message.truthy()? {
        message
    } else {
        string(a[0])?
    };
    optional_call(
        p.get(c"log")?,
        c"warn",
        &[
            text(p, "chat_cli_switch_notice_persist_failed")?,
            fields(
                p,
                &[
                    ("sessionId", p.get(c"sessionId")?),
                    ("fromCli", p.get(c"fromCli")?),
                    ("toCli", p.get(c"toCli")?),
                    ("message", message),
                ],
            )?,
        ],
    )?;
    undef(p)
}
pub(super) fn append_notice<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let log = a[0].get(c"logger")?;
    let log = if log.truthy()? {
        log
    } else {
        p.global()?.get(c"console")?
    };
    let owner = state(
        p,
        &[
            ("log", log),
            ("sessionId", a[1]),
            ("fromCli", a[3]),
            ("toCli", a[4]),
        ],
    )?;
    let result = (|| {
        let saved = call(a[0], c"appendMessage", &[a[1], a[2]])?;
        if saved.truthy()? && callable(saved.get(c"then")?)? {
            call(
                saved,
                c"then",
                &[
                    function(owner, "", 1, 1, |p, a| {
                        if a[0].equals(flag(p, false)?)? {
                            optional_call(
                                p.get(c"log")?,
                                c"warn",
                                &[
                                    text(p, "chat_cli_switch_notice_not_persisted")?,
                                    fields(
                                        p,
                                        &[
                                            ("sessionId", p.get(c"sessionId")?),
                                            ("fromCli", p.get(c"fromCli")?),
                                            ("toCli", p.get(c"toCli")?),
                                        ],
                                    )?,
                                ],
                            )?;
                        }
                        undef(p)
                    })?,
                    function(owner, "failed", 1, 1, notice_failed)?,
                ],
            )?;
        }
        undef(p)
    })();
    match result {
        Ok(v) => Ok(v),
        Err(error) => notice_failed(owner, &mut [caught_value(p, error)?]),
    }
}
fn clear_poll(p: L<'_>) -> Result<()> {
    p.global()?
        .get(c"clearInterval")?
        .call_plain(&[p.get(c"timer")?])?;
    Ok(())
}
pub(super) fn poll<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let owner = state(
        p,
        &[
            ("lookup", a[0]),
            ("isCurrent", a[1]),
            ("finish", a[2]),
            ("ticks", num(p, 0.)?),
            ("scanning", flag(p, false)?),
        ],
    )?;
    let callback = function(owner, "", 0, 0, |p, _| {
        start_task(state(p, &[("poll", p)])?, |t, _| {
            let p = t.get(c"poll")?;
            if !p.get(c"isCurrent")?.call_plain(&[])?.truthy()? {
                clear_poll(p)?;
                return complete(t, undef(t)?);
            }
            let ticks = p.get(c"ticks")?.number()? + 1.;
            p.set(c"ticks", num(p, ticks)?)?;
            if ticks == 30. {
                clear_poll(p)?;
            }
            if p.get(c"scanning")?.truthy()? {
                return complete(t, undef(t)?);
            }
            p.set(c"scanning", flag(p, true)?)?;
            match p.get(c"lookup")?.call_plain(&[]) {
                Ok(job) => await_into(t, job, poll_success, poll_failure),
                Err(error) => poll_failure(t, &mut [caught_value(t, error)?]),
            }
        })
    })?;
    let timer = p
        .global()?
        .get(c"setInterval")?
        .call_plain(&[callback, num(p, 1000.)?])?;
    owner.set(c"timer", timer)?;
    Ok(timer)
}
fn poll_success<'a>(t: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let p = t.get(c"poll")?;
    p.set(c"scanning", flag(p, false)?)?;
    if p.get(c"isCurrent")?.call_plain(&[])?.truthy()?
        && (a[0].truthy()? || p.get(c"ticks")?.number()? >= 30.)
    {
        clear_poll(p)?;
        p.get(c"finish")?.call_plain(&[a[0]])?;
    }
    complete(t, undef(t)?)
}
fn poll_failure<'a>(t: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let p = t.get(c"poll")?;
    let result = (|| {
        clear_poll(p)?;
        if p.get(c"isCurrent")?.call_plain(&[])?.truthy()? {
            p.get(c"finish")?.call_plain(&[null(p)?, a[0]])?;
        }
        undef(p)
    })();
    let result = match result {
        Ok(v) => Ok(v),
        Err(error) => Err(caught_value(p, error)?),
    };
    p.set(c"scanning", flag(p, false)?)?;
    match result {
        Ok(_) => complete(t, undef(t)?),
        Err(error) => reject_task(t, &mut [error]),
    }
}
