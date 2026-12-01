//! Synchronous host composition for the native session guard.
//! Filesystem policy/state remain in core::native_session_guard; callbacks keep
//! their live Node identity, fail-open handling and frozen results here.
use crate::event_push_ports::util::*;
use napi_derive::napi;

fn replay<'a>(f: L<'a>, envelope: L<'a>) -> Result<L<'a>> {
    let logger = f.get(c"logger")?;
    envelope.get(c"logs")?.for_each(|log| {
        f.catch(|| {
            logger
                .get_key(log.get(c"level")?)?
                .call(logger, &[log.get(c"name")?, log.get(c"fields")?])
        })?;
        Ok(())
    })?;
    envelope.get(c"result")?.freeze()
}
fn enforce<'a>(f: L<'a>, rec: L<'a>, opts: L<'a>) -> Result<L<'a>> {
    let cli = if rec.truthy()? { rec.get(c"cli")? } else { rec };
    let handle = f.get(c"handle")?;
    if !rec.truthy()?
        || !call(handle, c"storeTruthy", &[cli])?.truthy()?
        || !rec.get(c"cliSessionId")?.truthy()?
    {
        return fields(f, &[("action", text(f, "skipped")?)])?.freeze();
    }
    let force = flag(f, default_object(opts)?.get(c"force")?.is_true()?)?;
    let homes = obj(f)?;
    let prepare = || -> Result<()> {
        for (lane, callback, key) in [
            ("zcode", c"zcodeSessionHomeFor", c"zcodeSessionHome"),
            ("kimi", c"kimiSessionHomeFor", c"kimiSessionHome"),
        ] {
            if cli.is_string(lane)? && (lane != "kimi" || rec.get(c"provider")?.truthy()?) {
                let cb = f.get(callback)?;
                if cb.truthy()? && rec.get(c"id")?.truthy()? {
                    homes.set(key, cb.call_plain(&[string(rec.get(c"id")?)?])?)?;
                }
            }
        }
        Ok(())
    };
    if let Err(error) = prepare() {
        let err = caught_value(f, error)?;
        let message = string(or(err.optional(c"message")?, err)?)?;
        f.catch(|| {
            let logger = f.get(c"logger")?;
            let warn = logger.get(c"warn")?;
            if warn.nullish()? {
                return undef(f);
            }
            warn.call(
                logger,
                &[
                    text(f, "native_session_guard_error")?,
                    fields(
                        f,
                        &[
                            ("sessionId", rec.get(c"id")?),
                            ("cli", cli),
                            ("error", message),
                        ],
                    )?,
                ],
            )
        })?;
        return fields(f, &[("action", text(f, "error")?), ("error", message)])?.freeze();
    }
    replay(
        f,
        call(
            handle,
            c"enforce",
            &[
                fields(
                    f,
                    &[
                        ("cli", cli),
                        ("cliSessionId", rec.get(c"cliSessionId")?),
                        ("provider", rec.get(c"provider")?),
                        ("id", rec.get(c"id")?),
                    ],
                )?,
                force,
                homes,
            ],
        )?,
    )
}
fn create<'a>(h: L<'a>, deps: L<'a>) -> Result<L<'a>> {
    let d = default_object(deps)?;
    let home = d.get(c"homeDir")?;
    let home = if home.truthy()? {
        home
    } else {
        h.get(c"homedir")?.call_plain(&[])?
    };
    let logger = d.get(c"logger")?;
    let logger = if logger.truthy()? {
        logger
    } else {
        h.global()?.get(c"console")?
    };
    let env = d.get(c"env")?;
    let env = if env.truthy()? { env } else { h.get(c"env")? };

    let f = obj(h)?;
    f.set(c"logger", logger)?;
    for key in [c"zcodeSessionHomeFor", c"kimiSessionHomeFor"] {
        let callback = if callable(d.get(key)?)? {
            d.get(key)?
        } else {
            null(h)?
        };
        f.set(key, callback)?;
    }
    // Read the environment only for missing overrides. Injected options and
    // environment objects can both have getters.
    let setting = |option, variable| {
        if d.get(option)?.undefined()? {
            env.get(variable)
        } else {
            d.get(option)
        }
    };
    let ctor = h.get(c"addon")?.get(c"RustNativeSessionGuard")?;
    let opts = fields(
        h,
        &[
            ("homeDir", home),
            ("kimiCodeHome", env.get(c"KIMI_CODE_HOME")?),
            ("zcodeHomesDir", or(d.get(c"zcodeHomesDir")?, null(h)?)?),
            ("kimiHomesDir", or(d.get(c"kimiHomesDir")?, null(h)?)?),
            (
                "maxBytes",
                setting(c"maxBytes", c"MULTICC_NATIVE_SESSION_MAX_BYTES")?,
            ),
            (
                "archiveTtlDays",
                setting(
                    c"archiveTtlDays",
                    c"MULTICC_NATIVE_SESSION_ARCHIVE_TTL_DAYS",
                )?,
            ),
        ],
    )?;
    let handle = ctor.construct(&[opts])?;
    let max_bytes = handle.get(c"maxBytes")?;
    let archive_ttl = handle.get(c"archiveTtlMs")?;
    f.set(c"handle", handle)?;
    f.set(c"archiveTtlMs", archive_ttl)?;
    let api = defaulted_methods(
        f,
        &[
            ("handles", 1, 1, |f, a| {
                call(f.get(c"handle")?, c"handles", &[a[0]])
            }),
            ("enforce", 1, 2, |f, a| enforce(f, a[0], a[1])),
            ("sweepExpiredArchives", 0, 1, |f, a| {
                let handle = f.get(c"handle")?;
                if f.get(c"archiveTtlMs")?.number()? <= 0. {
                    return replay(f, call(handle, c"sweep", &[flag(f, true)?, num(f, 0.)?])?);
                }
                let opts = default_object(a[0])?;
                let ms = opts.get(c"nowMs")?;
                let now = if ms.undefined()? {
                    ms
                } else {
                    num(f, opts.get(c"nowMs")?.explicit_number()?)?
                };
                replay(
                    f,
                    call(
                        handle,
                        c"sweep",
                        &[flag(f, opts.get(c"force")?.is_true()?)?, now],
                    )?,
                )
            }),
        ],
    )?;
    api.set(c"maxBytes", max_bytes)?;
    api.set(c"archiveTtlMs", archive_ttl)?;
    api.freeze()
}
#[napi]
pub fn native_session_guard_host(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let api = defaulted_methods(
        p,
        &[("createNativeSessionGuard", 0, 1, |p, a| create(p, a[0]))],
    )?;
    let defaults = call(p.get(c"addon")?, c"nativeSessionGuardDefaults", &[])?;
    for (key, member) in [
        (c"DEFAULT_MAX_BYTES", c"maxBytes"),
        (c"ARCHIVE_DIRNAME", c"archiveDirname"),
        (c"DEFAULT_ARCHIVE_TTL_DAYS", c"archiveTtlDays"),
    ] {
        api.set(key, defaults.get(member)?)?
    }
    Ok(api.raw())
}
