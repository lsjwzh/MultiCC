//! Hook setup, launch epochs and the ordered spool-to-ledger handoff.
mod spool;
use crate::host_api::*;
use napi_derive::napi;
use std::{
    ffi::CStr,
    fs,
    path::{Path, PathBuf},
};

fn io(err: std::io::Error) -> napi::Error {
    napi::Error::from_reason(err.to_string())
}
fn root(s: L<'_>) -> Result<PathBuf> {
    Ok(PathBuf::from(fold_string(s.get(c"root")?)?))
}
fn path_value<'a>(s: L<'a>, path: &Path) -> Result<L<'a>> {
    text(s, &path.to_string_lossy())
}
fn quote(v: L<'_>) -> Result<L<'_>> {
    text(v, &format!("'{}'", fold_string(v)?.replace('\'', "'\\''")))
}
fn log(s: L<'_>, method: &CStr, message: &str) -> Result<()> {
    let logger = s.get(c"logger")?;
    let f = logger.get(method)?;
    if !f.nullish()? {
        f.call(logger, &[text(s, message)?])?;
    }
    Ok(())
}
fn write_json(s: L<'_>, path: &Path, value: L<'_>) -> Result<()> {
    let encoded = json_call(s, c"stringify", value)?;
    if encoded.undefined()? {
        return Err(s.type_error("Cannot write undefined JSON"));
    }
    spool::write(path, &fold_string(encoded)?).map_err(io)
}
fn prepare<'a>(s: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    let [session, env] = [args[0], args[1]];
    let id = session.optional(c"id")?;
    if !id.truthy()? {
        return Ok(session);
    }
    let sid = fold_string(id)?;
    let cli = session.get(c"cli")?;
    if !spool::session_id(&sid)
        || !(cli.is_string("claude")? || cli.is_string("codex")?)
        || !env.truthy()?
    {
        return Ok(session);
    }
    let run = (|| -> Result<L<'a>> {
        let installer = s.get(c"installer")?;
        let p = s.get(c"ports")?;
        call(installer, c"install", &[])?;
        let launches = s.get(c"launches")?;
        let prev = launches.get_key(id)?;
        let mut epoch_base = fallback(prev.optional(c"epoch")?, V::Number(0.))?;
        let reserved = prev.optional(c"_reservedEpoch")?;
        if reserved
            .number_value()?
            .is_some_and(|epoch| epoch.is_finite() && epoch.fract() == 0.)
            && reserved.number()? > epoch_base.number()?
        {
            epoch_base = reserved;
        }
        let epoch = p.get(c"increment")?.call_plain(&[epoch_base])?;
        let mut home = env.get(c"CODEX_HOME")?;
        if !home.truthy()? {
            home = p.get(c"codexHome")?.call_plain(&[])?;
        }
        let worktree = session.get(c"worktreePath")?;
        let cwd = if worktree.truthy()? {
            worktree
        } else {
            fallback(session.get(c"cwd")?, V::Null)?
        };
        let record = fields(
            s,
            &[
                ("epoch", epoch),
                ("cli", cli),
                ("launchedAt", now(p)?),
                ("cwd", cwd),
            ],
        )?;
        if cli.is_string("codex")? {
            record.set(c"codexHome", home)?;
        }
        launches.set_key(id, record)?;
        let root = root(s)?;
        spool::mkdir(&root).map_err(io)?;
        let file = root.join("sessions.json");
        let tmp = root.join(format!("sessions.json.{}.tmp", std::process::id()));
        write_json(s, &tmp, launches)?;
        fs::rename(&tmp, &file).map_err(io)?;
        let spool = root.join("spool");
        spool::mkdir(&spool.join(&sid)).map_err(io)?;
        for (k, v) in [
            (c"MULTICC_TURN_HOOK_SPOOL", path_value(s, &spool)?),
            (c"MULTICC_TURN_HOOK_SESSION", id),
            (c"MULTICC_TURN_HOOK_EPOCH", string(epoch)?),
            (c"MULTICC_TURN_HOOK_CLI", cli),
            (c"MULTICC_TURN_HOOK_NODE", s.get(c"node")?),
        ] {
            env.assign(k, v)?;
        }
        if cli.is_string("claude")? {
            let dir = root.join("settings");
            spool::mkdir(&dir).map_err(io)?;
            let file = dir.join(format!("{sid}.json"));
            let workflow = session.get(c"claudeWorkflow")?.is_true()?
                || fold_string(call(
                    call(
                        string(fallback(session.get(c"effort")?, "".into())?)?,
                        c"trim",
                        &[],
                    )?,
                    c"toLowerCase",
                    &[],
                )?)? == "ultracode";
            let extra = fields(s, &[])?;
            if workflow
                && p.get(c"supportsEffort")?
                    .call_plain(&[cli, session.get(c"model")?, text(s, "xhigh")?])?
                    .truthy()?
            {
                extra.set(c"ultracode", flag(s, true)?)?;
            }
            write_json(s, &file, call(installer, c"claudeSettings", &[extra])?)?;
            let out = spread(session)?;
            out.set(c"turnHookSettingsArg", quote(path_value(s, &file)?)?)?;
            Ok(out)
        } else {
            let out = spread(session)?;
            out.set(
                c"turnHookConfigArgs",
                call(installer, c"codexConfigArgs", &[])?,
            )?;
            Ok(out)
        }
    })();
    match run {
        Ok(v) => Ok(v),
        Err(err) => {
            let reason = match s.exception_value()? {
                Some(e) => fold_string(e.get(c"message")?)?,
                None => err.reason,
            };
            log(
                s,
                c"warn",
                &format!("[turn-ledger] hook setup skipped for {sid}: {reason}"),
            )?;
            Ok(session)
        }
    }
}

fn open_spool(s: L<'_>) -> Result<L<'_>> {
    call(
        s.get(c"ports")?.get(c"native")?,
        c"openTurnSpool",
        &[path_value(s, &root(s)?.join("spool"))?],
    )
}
fn current(s: L<'_>, cursor: L<'_>) -> Result<bool> {
    Ok(s.get(c"syncSpool")?.equals(cursor)?
        || s.get(c"flight")?.optional(c"cursor")?.equals(cursor)?)
}
fn cancel_flight(s: L<'_>) -> Result<()> {
    let flight = s.get(c"flight")?;
    if flight.truthy()? {
        s.set(c"flight", undef(s)?)?;
        call(flight.get(c"cursor")?, c"cancel", &[])?;
    }
    Ok(())
}

fn apply(s: L<'_>, cursor: L<'_>, encoded: L<'_>) -> Result<bool> {
    let rows = json_call(s, c"parse", encoded)?;
    if rows.nullish()? {
        return Ok(false);
    }
    let ledger = s.get(c"ledger")?;
    if rows.get(c"length")?.is_number(0.)? {
        call(ledger, c"tick", &[])?;
        return Ok(false);
    }
    let norm = s.get(c"ports")?.get(c"normalize")?;
    rows.for_each_while(|row| {
        if !current(s, cursor)? {
            return Ok(false);
        }
        let sid = row.element(0)?;
        let raw = s
            .catch(|| json_call(s, c"parse", row.element(2)?))?
            .unwrap_or(null(s)?);
        let event = norm.call_plain(&[raw])?;
        if event.truthy()? && event.get(c"sessionId")?.equals(sid)? {
            call(ledger, c"apply", &[event])?;
        } else {
            let name = fold_string(row.element(1)?)?;
            log(
                s,
                c"warn",
                &format!(
                    "[turn-ledger] dropped malformed spool record {}/{}",
                    fold_string(sid)?,
                    name
                ),
            )?;
        }
        // Advance only after this live callback succeeds. All unacknowledged
        // files remain recoverable if stop reenters or the process exits.
        call(cursor, c"applied", &[])?;
        Ok(true)
    })?;
    current(s, cursor)
}

fn apply_guarded(s: L<'_>, cursor: L<'_>, rows: L<'_>) -> Result<bool> {
    call(cursor, c"beginDelivery", &[])?;
    s.set(c"applying", flag(s, true)?)?;
    let result = apply(s, cursor, rows);
    let thrown = if result.is_err() {
        s.exception_value()?
    } else {
        None
    };
    s.set(c"applying", flag(s, false)?)?;
    call(cursor, c"endDelivery", &[])?;
    if let Some(e) = thrown {
        return Err(e.throw_error());
    }
    result
}

// Explicit sweeps preserve the synchronous snapshot contract. They claim and
// acknowledge through the same cursor as the asynchronous startup and watcher.
fn sweep<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    if s.get(c"applying")?.is_true()? {
        return undef(s);
    }
    cancel_flight(s)?;
    let cursor = open_spool(s)?;
    s.set(c"syncSpool", cursor)?;
    let result = (|| -> Result<()> {
        while current(s, cursor)? {
            let page = call(cursor, c"nextSync", &[])?;
            if !apply_guarded(s, cursor, page)? {
                break;
            }
        }
        Ok(())
    })();
    let thrown = if result.is_err() {
        s.exception_value()?
    } else {
        None
    };
    s.set(c"syncSpool", undef(s)?)?;
    call(cursor, c"cancel", &[])?;
    if let Some(e) = thrown {
        return Err(e.throw_error());
    }
    result?;
    undef(s)
}
fn next_page<'a>(f: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let s = f.get(c"owner")?;
    let cursor = f.get(c"cursor")?;
    if !current(s, cursor)? {
        return undef(s);
    }
    let page = call(cursor, c"nextPage", &[])?;
    then(page, f, |f, a| {
        let s = f.get(c"owner")?;
        let cursor = f.get(c"cursor")?;
        if current(s, cursor)? && apply_guarded(s, cursor, a[0])? {
            next_page(f, &mut [])
        } else {
            undef(s)
        }
    })
}
fn scan<'a>(s: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    let current = s.get(c"flight")?;
    if current.truthy()? {
        if let Some(changed) = args.first() {
            if changed.is_true()? {
                current.set(c"changed", flag(s, true)?)?;
            }
        }
        return current.get(c"promise");
    }
    let flight = fields(s, &[("owner", s), ("cursor", open_spool(s)?)])?;
    s.set(c"flight", flight)?;
    // Defer the first read if start() reenters from an onTransition. Any
    // acknowledgment from the enclosing callback completes before the worker.
    let applied = then(undef(s)?, flight, next_page)?;
    let complete = function(flight, "completeScan", 0, 0, |f, _| {
        let s = f.get(c"owner")?;
        if s.get(c"flight")?.equals(f)? {
            cancel_flight(s)?;
            // A file can arrive after the worker has enumerated its directory.
            // Coalesce filesystem changes, while overlapping timer ticks only join.
            if f.get(c"changed")?.is_true()? {
                f.set(c"followUp", scan(s, &mut [])?)?;
            }
        }
        undef(s)
    })?;
    let failed = function(flight, "scanFailed", 1, 1, |f, a| {
        let s = f.get(c"owner")?;
        if s.get(c"flight")?.equals(f)? {
            cancel_flight(s)?;
        }
        Err(a[0].throw_error())
    })?;
    let promise = call(applied, c"then", &[complete, failed])?;
    flight.set(c"promise", promise)?;
    // Timer and watcher callbacks do not await their result. Keep failures
    // visible there and leave the original promise rejected for ready callers.
    recover(promise, s, |s, a| {
        log(
            s,
            c"warn",
            &format!("[turn-ledger] spool scan failed: {}", fold_string(a[0])?),
        )?;
        undef(s)
    })?;
    Ok(promise)
}
fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let d = default_object(a[0])?;
    let data = d.get(c"dataDir")?;
    let logger = with_default(d.get(c"logger")?, p.global()?.get(c"console")?)?;
    let mut installer = d.get(c"installer")?;
    if installer.undefined()? {
        installer = p.get(c"createInstaller")?.call_plain(&[fields(
            p,
            &[("codexCmd", fallback(d.get(c"codexCmd")?, "codex".into())?)],
        )?])?;
    }
    if !data.truthy()? {
        return Err(p.type_error("[turn-ledger] dataDir is required"));
    }
    let path = PathBuf::from(fold_string(data)?).join("turn-hooks");
    let launches = fs::read(path.join("sessions.json")).ok().and_then(|raw| {
        p.catch(|| json_call(p, c"parse", text(p, &String::from_utf8_lossy(&raw))?))
            .ok()
            .flatten()
    });
    let launches = match launches {
        Some(v) if v.truthy()? => v,
        _ => fields(p, &[])?,
    };
    let s = fields(
        p,
        &[
            ("ports", p),
            ("root", path_value(p, &path)?),
            ("launches", launches),
            ("installer", installer),
            ("logger", logger),
            ("node", with_default(d.get(c"nodePath")?, p.get(c"node")?)?),
            (
                "intervalMs",
                with_default(d.get(c"sweepIntervalMs")?, num(p, 2000.)?)?,
            ),
        ],
    )?;
    let note = function(s, "onTransition", 1, 1, |s, a| {
        let t = a[0];
        let reason = t.get(c"reason")?;
        let suffix = if reason.truthy()? {
            format!("/{}", fold_string(reason)?)
        } else {
            String::new()
        };
        log(
            s,
            c"log",
            &format!(
                "[turn-ledger/shadow] {} {}→{} ({}{}) {}",
                fold_string(t.get(c"sessionId")?)?,
                fold_string(fallback(t.get(c"from")?, "-".into())?)?,
                fold_string(t.get(c"to")?)?,
                fold_string(t.get(c"evidence")?)?,
                suffix,
                fold_string(t.get(c"transitionId")?)?
            ),
        )?;
        undef(s)
    })?;
    let options = fields(
        p,
        &[
            ("confirmTurnEnd", p.get(c"native")?.get(c"confirmTurnEnd")?),
            ("onTransition", note),
            ("logger", logger),
        ],
    )?;
    options.spread_from(d.get(c"ledgerOptions")?)?;
    let ledger = p.get(c"createLedger")?.call_plain(&[options])?;
    s.set(c"ledger", ledger)?;
    let api = methods(
        s,
        &[
            ("prepareTerminal", 2, prepare),
            ("sweep", 0, sweep),
            ("start", 0, |s, _| {
                if !s.get(c"stopWatching")?.truthy()? {
                    let dir = root(s)?.join("spool");
                    let _ = spool::mkdir(&dir);
                    let initial = scan(s, &mut [])?;
                    // Wait for changes reported during initial recovery. Later
                    // arrivals are handled by the watcher without delaying listen.
                    let ready = then(initial, s.get(c"flight")?, |f, _| f.get(c"followUp"))?;
                    let api = s.get(c"api")?;
                    api.set(c"ready", ready)?;
                    let subscription = fields(s, &[("owner", s)])?;
                    s.set(c"subscription", subscription)?;
                    let stop = s.get(c"ports")?.get(c"watch")?.call_plain(&[
                        path_value(s, &dir)?,
                        s.get(c"intervalMs")?,
                        function(subscription, "sweepSpool", 0, 1, |subscription, a| {
                            let s = subscription.get(c"owner")?;
                            if s.get(c"subscription")?.equals(subscription)? {
                                scan(s, a)
                            } else {
                                undef(s)
                            }
                        })?,
                    ])?;
                    s.set(c"stopWatching", stop)?;
                }
                s.get(c"api")
            }),
            ("stop", 0, |s, _| {
                s.set(c"subscription", undef(s)?)?;
                let stop = s.get(c"stopWatching")?;
                if stop.truthy()? {
                    stop.call_plain(&[])?;
                }
                s.set(c"stopWatching", undef(s)?)?;
                cancel_flight(s)?;
                let sync = s.get(c"syncSpool")?;
                if sync.truthy()? {
                    s.set(c"syncSpool", undef(s)?)?;
                    call(sync, c"cancel", &[])?;
                }
                undef(s)
            }),
            ("launch", 1, |s, a| {
                let launch = fallback(s.get(c"launches")?.get_key(a[0])?, V::Null)?;
                let native = launch.optional(c"_native")?;
                let pending = launch.optional(c"_pendingLaunch")?;
                let reserved = launch.optional(c"_reservedEpoch")?;
                if native.undefined()? && pending.undefined()? && reserved.undefined()? {
                    return Ok(launch);
                }
                let phase = native.optional(c"phase")?;
                if launch.optional(c"epoch")?.nullish()?
                    || phase.is_string("prepared")?
                    || phase.is_string("aborted")?
                {
                    return null(s);
                }
                let public = spread(launch)?;
                public.delete(c"_native")?;
                public.delete(c"_pendingLaunch")?;
                public.delete(c"_reservedEpoch")?;
                Ok(public)
            }),
            ("record", 1, |s, a| call(s.get(c"ledger")?, c"record", a)),
            ("snapshot", 1, |s, a| {
                call(s.get(c"ledger")?, c"snapshot", a)
            }),
            ("ownership", 1, |s, a| {
                call(s.get(c"ledger")?, c"ownership", a)
            }),
            ("trust", 1, |s, a| {
                let input = a[0];
                let target = fields(
                    s,
                    &[
                        ("codexHome", input.get(c"codexHome")?),
                        ("cwd", input.get(c"cwd")?),
                    ],
                )?;
                call(
                    s.get(c"installer")?,
                    if input.get(c"write")?.truthy()? {
                        c"codexGrantTrust"
                    } else {
                        c"codexTrustStatus"
                    },
                    &[target],
                )
            }),
        ],
    )?;
    api.set(c"ledger", ledger)?;
    s.set(c"api", api)?;
    Ok(api)
}
#[napi]
pub fn turn_ledger_runtime_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(defaulted_methods(
        L::new(&env, ports),
        &[
            ("createTurnLedgerRuntime", 0, 1, create),
            ("shellQuote", 1, 1, |_, a| quote(a[0])),
        ],
    )?
    .raw())
}
