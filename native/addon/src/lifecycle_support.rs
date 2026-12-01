//! Shared preflight and failure reporting for host lifecycle launchers.
use crate::event_push_ports::util::*;
pub(crate) fn freeze(v: L<'_>) -> Result<L<'_>> {
    call(v.global()?.get(c"Object")?, c"freeze", &[v])
}
pub(crate) fn quote(v: L<'_>) -> Result<L<'_>> {
    cat(
        v,
        &[
            text(v, "'")?,
            replace(string(v)?, "'", "g", "'\\''")?,
            text(v, "'")?,
        ],
    )
}
pub(crate) fn preflight_error<'a>(
    p: L<'a>,
    update: bool,
    code: &str,
    message: &str,
    cause: L<'a>,
) -> Result<L<'a>> {
    p.get(if update {
        c"UpdatePreflightError"
    } else {
        c"RestartPreflightError"
    })?
    .construct(&[text(p, code)?, text(p, message)?, cause])
}
pub(crate) fn guarded<'a, F>(
    p: L<'a>,
    update: bool,
    code: &str,
    message: &str,
    f: F,
) -> Result<L<'a>>
where
    F: FnOnce() -> Result<L<'a>>,
{
    match f() {
        Ok(v) => Ok(v),
        Err(e) => {
            Err(preflight_error(p, update, code, message, caught_value(p, e)?)?.throw_error())
        }
    }
}
pub(crate) fn preflight<'a>(p: L<'a>, options: L<'a>, update: bool) -> Result<L<'a>> {
    let options = with_default(options, obj(p)?)?;
    let root = options.get(c"rootDir")?;
    let fs = with_default(options.get(c"fsImpl")?, p.get(c"fs")?)?;
    let path = with_default(options.get(c"pathImpl")?, p.get(c"path")?)?;
    let bash = with_default(options.get(c"bashPath")?, text(p, "/bin/bash")?)?;
    let manager = with_default(options.get(c"managerName")?, text(p, "multicc")?)?;
    let verb = if update { "update" } else { "restart" };
    let prefix = if update { "UPDATE" } else { "RESTART" };
    if !root.truthy()? {
        return Err(p.type_error(&format!("{verb} preflight requires rootDir")));
    }
    let manager = call(path, c"join", &[root, manager])?;
    let stat = guarded(
        p,
        update,
        &format!("{prefix}_MANAGER_MISSING"),
        &format!("{verb} manager is unavailable"),
        || call(fs, c"statSync", &[manager]),
    )?;
    if !call(stat, c"isFile", &[])?.truthy()? {
        return Err(preflight_error(
            p,
            update,
            &format!("{prefix}_MANAGER_INVALID"),
            &format!("{verb} manager is not a regular file"),
            undef(p)?,
        )?
        .throw_error());
    }
    guarded(
        p,
        update,
        &format!("{prefix}_MANAGER_UNREADABLE"),
        &format!("{verb} manager is not readable"),
        || {
            call(
                fs,
                c"accessSync",
                &[manager, fs.get(c"constants")?.get(c"R_OK")?],
            )
        },
    )?;
    if update {
        guarded(
            p,
            true,
            "UPDATE_NOT_A_GIT_CHECKOUT",
            "this install is not a git checkout",
            || {
                call(
                    fs,
                    c"statSync",
                    &[call(path, c"join", &[root, text(p, ".git")?])?],
                )
            },
        )?;
    }
    let stat = guarded(
        p,
        update,
        &format!("{prefix}_BASH_MISSING"),
        "bash is unavailable",
        || call(fs, c"statSync", &[bash]),
    )?;
    if !call(stat, c"isFile", &[])?.truthy()? {
        return Err(preflight_error(
            p,
            update,
            &format!("{prefix}_BASH_INVALID"),
            "bash is not a regular file",
            undef(p)?,
        )?
        .throw_error());
    }
    guarded(
        p,
        update,
        &format!("{prefix}_BASH_UNUSABLE"),
        "bash is not executable",
        || {
            call(
                fs,
                c"accessSync",
                &[bash, fs.get(c"constants")?.get(c"X_OK")?],
            )
        },
    )?;
    if update {
        let log_dir = call(
            path,
            c"dirname",
            &[call(path, c"join", &[root, p.get(c"updateLogRelative")?])?],
        )?;
        log_dir_check(p, fs, log_dir)?;
    }
    freeze(fields(p, &[("managerPath", manager), ("bashPath", bash)])?)
}
pub(crate) fn log_dir_check<'a>(p: L<'a>, fs: L<'a>, dir: L<'a>) -> Result<()> {
    guarded(
        p,
        true,
        "UPDATE_LOG_UNWRITABLE",
        "the update log directory is not writable",
        || {
            call(
                fs,
                c"mkdirSync",
                &[dir, fields(p, &[("recursive", flag(p, true)?)])?],
            )?;
            call(
                fs,
                c"accessSync",
                &[dir, fs.get(c"constants")?.get(c"W_OK")?],
            )
        },
    )?;
    Ok(())
}
pub(crate) fn report<'a>(ctx: L<'a>, code: &str, error: L<'a>, update: bool) -> Result<L<'a>> {
    if ctx.get(c"failureReported")?.truthy()? {
        return undef(ctx);
    }
    ctx.set(c"failureReported", flag(ctx, true)?)?;
    let constructor = ctx.global()?.get(c"Error")?;
    // instanceof is delegated to the language runtime, preserving Error subclasses.
    let has_instance = constructor.get_key(ctx.global()?.get(c"Symbol")?.get(c"hasInstance")?)?;
    let failure = if has_instance.call(constructor, &[error])?.truthy()? {
        error
    } else {
        error_value(ctx, code)?
    };
    failure.set(c"code", or(failure.get(c"code")?, text(ctx, code)?)?)?;
    let label = if update {
        "[multicc] /api/update: detached update failed"
    } else {
        "[multicc] /api/restart: detached restart failed"
    };
    call(
        ctx.get(c"log")?,
        c"error",
        &[text(ctx, label)?, failure.get(c"message")?],
    )?;
    if let Err(e) = ctx.get(c"onFailure")?.call_plain(&[failure]) {
        let error = caught_value(ctx, e)?;
        let message = if error.truthy()? {
            error.get(c"message")?
        } else {
            error
        };
        call(
            ctx.get(c"log")?,
            c"error",
            &[
                text(
                    ctx,
                    if update {
                        "[multicc] /api/update: failure callback failed"
                    } else {
                        "[multicc] /api/restart: failure callback failed"
                    },
                )?,
                message,
            ],
        )?;
    }
    undef(ctx)
}
