use super::*;
use std::ffi::CStr;

fn log_result<'a>(logger: L<'a>, level: &CStr, event: &str, result: L<'a>) -> Result<()> {
    let mut log = logger.get(level)?;
    if !log.truthy()? {
        log = logger.get(c"log")?;
    }
    if callable(log)? {
        log.call(logger, &[text(logger, event)?, result])?;
    }
    Ok(())
}
fn report<'a>(
    ctx: L<'a>,
    status: &str,
    code: Option<L<'a>>,
    action: Option<&str>,
    session_id: Option<L<'a>>,
) -> Result<L<'a>> {
    let host = ctx.get(c"host")?;
    let id = ctx.get(c"id")?;
    let result = fields(ctx, &[("status", text(ctx, status)?)])?;
    if let Some(v) = code {
        result.set(c"code", v)?;
    }
    if let Some(v) = action {
        result.set(c"action", text(ctx, v)?)?;
    }
    if let Some(v) = session_id {
        result.set(c"sessionId", v)?;
    }
    call(host.get(c"state")?, c"setDirectory", &[id, result])?;
    let message = fields(
        ctx,
        &[
            ("directoryId", id),
            ("status", result.get(c"status")?),
            ("action", or(result.get(c"action")?, null(ctx)?)?),
            ("code", or(result.get(c"code")?, null(ctx)?)?),
            ("sessionId", or(result.get(c"sessionId")?, null(ctx)?)?),
        ],
    )?;
    log_result(
        host.get(c"logger")?,
        if status == "failed" {
            c"error"
        } else {
            c"info"
        },
        "commander_migration_directory",
        message,
    )?;
    merged(ctx, &[fields(ctx, &[("directoryId", id)])?, result])
}
fn check<'a>(ctx: L<'a>, key: &CStr, record: L<'a>, proceed: Action) -> Result<L<'a>> {
    let validate = ctx.get(c"host")?.get(key)?;
    if callable(validate)? {
        then(validate.call_plain(&[record])?, ctx, proceed)
    } else {
        proceed(ctx, &mut [fields(ctx, &[("valid", flag(ctx, true)?)])?])
    }
}
fn valid(value: L<'_>) -> Result<bool> {
    Ok(value.truthy()? && !value.get(c"valid")?.is_false()?)
}
fn option<'a>(ctx: L<'a>, name: &CStr) -> Result<L<'a>> {
    let f = ctx.get(c"host")?.get(name)?;
    if callable(f)? {
        f.call_plain(&[])
    } else {
        null(ctx)
    }
}
fn created<'a>(ctx: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let created = a[0];
    if !created.truthy()?
        || !created.get(c"ok")?.truthy()?
        || !typed(created.get(c"session")?, ctx.get(c"id")?)?
    {
        return report(
            ctx,
            "failed",
            Some(public_code(created, "commander_create_failed")?),
            None,
            None,
        );
    }
    report(
        ctx,
        "ready",
        None,
        Some("created"),
        Some(created.get(c"session")?.get(c"id")?),
    )
}
fn selected<'a>(ctx: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let runtime = a[0];
    if !runtime.optional(c"ok")?.truthy()? {
        return report(
            ctx,
            "failed",
            Some(public_code(runtime, "commander_runtime_unavailable")?),
            None,
            None,
        );
    }
    let params = fields(
        ctx,
        &[
            ("dir", ctx.get(c"dir")?),
            ("cli", runtime.get(c"cli")?),
            ("kind", text(ctx, "chat")?),
            ("label", text(ctx, LABEL)?),
            ("type", text(ctx, "commander")?),
            ("provider", runtime.get(c"provider")?),
            ("model", runtime.get(c"model")?),
            ("rolePrompt", ctx.get(c"prompt")?),
            ("persistence", text(ctx, "required")?),
            (
                "persistenceSource",
                text(ctx, "startup.commander-migration")?,
            ),
        ],
    )?;
    then(
        ctx.get(c"host")?
            .get(c"createSession")?
            .call_plain(&[params])?,
        ctx,
        created,
    )
}
fn session_checked<'a>(ctx: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    if !valid(a[0])? {
        return report(
            ctx,
            "failed",
            Some(public_code(a[0], "commander_session_invalid")?),
            None,
            None,
        );
    }
    let prompt = option(ctx, c"commanderPrompt")?;
    let record = ctx.get(c"record")?;
    let refresh = ctx.get(c"host")?.get(c"refreshSession")?;
    if clean(prompt)?.truthy()? && !record.get(c"rolePrompt")?.equals(prompt)? && callable(refresh)?
    {
        let update = refresh.call_plain(&[record.get(c"id")?, ctx.get(c"id")?, prompt])?;
        return then(update, ctx, |ctx, _| {
            report(
                ctx,
                "ready",
                None,
                Some("refreshed"),
                Some(ctx.get(c"record")?.get(c"id")?),
            )
        });
    }
    report(
        ctx,
        "ready",
        None,
        Some("existing"),
        Some(record.get(c"id")?),
    )
}
fn dir_checked<'a>(ctx: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    if !valid(a[0])? {
        return report(
            ctx,
            "skipped",
            Some(public_code(a[0], "commander_directory_invalid")?),
            None,
            None,
        );
    }
    let host = ctx.get(c"host")?;
    let id = ctx.get(c"id")?;
    let mut record = None;
    let mut count = 0;
    call(host.get(c"records")?, c"values", &[])?.for_each(|r| {
        if typed(r, id)? {
            record = Some(r);
            count += 1;
        }
        Ok(())
    })?;
    if count > 1 {
        return report(
            ctx,
            "failed",
            Some(text(ctx, "commander_ambiguous")?),
            None,
            None,
        );
    }
    if let Some(r) = record {
        ctx.set(c"record", r)?;
        return check(ctx, c"validateSession", r, session_checked);
    }
    let prompt = option(ctx, c"commanderPrompt")?;
    if !clean(prompt)?.truthy()? {
        return report(
            ctx,
            "failed",
            Some(text(ctx, "commander_preset_unavailable")?),
            None,
            None,
        );
    }
    ctx.set(c"prompt", prompt)?;
    let runtime = host
        .get(c"selectRuntime")?
        .call_plain(&[ctx.get(c"dir")?, option(ctx, c"commanderPreset")?])?;
    then(runtime, ctx, selected)
}
fn migrate<'a>(host: L<'a>, dir: L<'a>) -> Result<L<'a>> {
    async_result(host, || {
        let id = clean(dir.optional(c"id")?)?;
        let ctx = fields(
            host,
            &[
                ("host", host),
                ("dir", dir),
                ("id", or(id, text(dir, "unknown")?)?),
            ],
        )?;
        if !id.truthy()? {
            return report(
                ctx,
                "failed",
                Some(text(ctx, "commander_directory_invalid")?),
                None,
                None,
            );
        }
        let result = async_result(host, || check(ctx, c"validateDirectory", dir, dir_checked))?;
        recover(result, ctx, |ctx, a| {
            report(
                ctx,
                "failed",
                Some(public_code(a[0], "commander_migration_failed")?),
                None,
                None,
            )
        })
    })
}
fn next_dir<'a>(ctx: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let i = ctx.get(c"index")?.number()? as u32;
    let dirs = ctx.get(c"ordered")?;
    let host = ctx.get(c"host")?;
    let results = ctx.get(c"results")?;
    if i >= length(dirs)? {
        let state = host.get(c"state")?;
        call(state, c"setPhase", &[text(ctx, "complete")?])?;
        let summary = call(state, c"snapshot", &[])?;
        log_result(
            host.get(c"logger")?,
            if summary.get(c"ready")?.truthy()? {
                c"info"
            } else {
                c"error"
            },
            "commander_migration_complete",
            summary,
        )?;
        return copy(summary, &[("results", results)]);
    }
    ctx.set(c"index", num(ctx, f64::from(i) + 1.)?)?;
    then(migrate(host, dirs.element(i)?)?, ctx, |ctx, a| {
        push(ctx.get(c"results")?, a[0])?;
        next_dir(ctx, &mut [])
    })
}
fn run<'a>(host: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(host, || {
        call(host.get(c"state")?, c"setPhase", &[text(host, "running")?])?;
        let ordered = list(call(host.get(c"directories")?, c"values", &[])?)?;
        let cmp = function(host, "byDirectoryId", 2, 2, |_, a| {
            compare(clean(a[0].get(c"id")?)?, clean(a[1].get(c"id")?)?)
        })?;
        call(ordered, c"sort", &[cmp])?;
        let ctx = fields(
            host,
            &[
                ("host", host),
                ("ordered", ordered),
                ("results", array(host)?),
                ("index", num(host, 0.)?),
            ],
        )?;
        next_dir(ctx, &mut [])
    })
}
pub(super) fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let opts = default_object(a[0])?;
    let state = opts.get(c"state")?;
    if !callable(state.optional(c"setDirectory")?)? {
        return Err(p.type_error("commander migration state required"));
    }
    let map = p.global()?.get(c"Map")?;
    for k in [c"directories", c"records"] {
        let v = opts.get(k)?;
        if !object(v)? || !v.instance_of(map)? {
            return Err(p.type_error("commander migration Maps required"));
        }
    }
    if !callable(opts.get(c"selectRuntime")?)? || !callable(opts.get(c"createSession")?)? {
        return Err(p.type_error("commander migration session ports required"));
    }
    let host = pick(
        opts,
        &[
            c"state",
            c"directories",
            c"records",
            c"commanderPrompt",
            c"commanderPreset",
            c"selectRuntime",
            c"createSession",
            c"refreshSession",
            c"validateDirectory",
            c"validateSession",
        ],
    )?;
    host.set(
        c"logger",
        or(opts.get(c"logger")?, p.global()?.get(c"console")?)?,
    )?;
    methods(
        host,
        &[
            ("run", 0, run),
            ("migrateDirectory", 1, |h, a| migrate(h, a[0])),
        ],
    )?
    .freeze()
}
