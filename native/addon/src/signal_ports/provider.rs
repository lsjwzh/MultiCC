//! Only a current-turn correlated provider ERROR may surface and stop a runner.
use super::{provider_text as t, util::*, watchdog as w};
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    let base = or(
        root(p)?
            .get(c"process")?
            .get(c"env")?
            .get(c"XDG_DATA_HOME")?,
        call(
            root(p)?.get(c"path")?,
            c"join",
            &[
                call(root(p)?.get(c"os")?, c"homedir", &[])?,
                text(p, ".local")?,
                text(p, "share")?,
            ],
        )?,
    )?;
    let path = call(
        root(p)?.get(c"path")?,
        c"join",
        &[
            base,
            text(p, "opencode")?,
            text(p, "log")?,
            text(p, "opencode.log")?,
        ],
    )?;
    let p = copy(p, &[("defaultPath", path)])?;
    let out = t::api(p)?;
    out.spread_from(defaulted_methods(
        p,
        &[("createProviderLogWatchdog", 0, 1, create)],
    )?)?;
    out.set(c"PROVIDER_LOG_WATCHDOG_INTERVAL_MS", num(p, 5000.)?)?;
    out.set(c"PROVIDER_LOG_WATCHDOG_MIN_SILENCE_MS", num(p, 10000.)?)?;
    Ok(out)
}
fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let d = default_object(a[0])?;
    w::validate(
        d,
        "provider-log-watchdog",
        &["listRecords", "getChatSession", "broadcast", "cancelTurn"],
    )?;
    if !d.get(c"replay")?.truthy()? || !callable(d.get(c"replay")?.get(c"push")?)? {
        return Err(p.type_error("[provider-log-watchdog] replay must be a chat replay hub"));
    }
    let state = w::base(p, d, "provider_log_watchdog_session_failed")?;
    state.set(c"defaultPath", p.get(c"defaultPath")?)?;
    state.set(c"surfaced", map(p)?)?;
    state.set(c"minSilence", w::limit(d, c"minSilenceMs", 0., 10000.)?)?;
    state.set(c"tailBytes", w::limit(d, c"tailBytes", 16384., 524288.)?)?;
    let out = w::exported(
        state,
        |p, a| async_result(p, || inspect(w::frame(p, a)?)),
        false,
    )?;
    out.set(
        c"PROVIDER_LOG_WATCHDOG_INTERVAL_MS",
        w::limit(d, c"intervalMs", 1000., 5000.)?,
    )?;
    freeze(out)
}
fn turn_key(cs: L<'_>) -> Result<L<'_>> {
    or(
        if cs.get(c"_activeTurn")?.truthy()? {
            cs.get(c"_activeTurn")?.get(c"turnId")?
        } else {
            cs.get(c"_activeTurn")?
        },
        str0(cs.get(c"turnStartedAt")?)?,
    )
}
fn inspect(p: L<'_>) -> Result<L<'_>> {
    let d = p.get(c"deps")?;
    let id = p.get(c"id")?;
    let r = p.get(c"record")?;
    if !eq(r.get(c"cli")?, "opencode")? {
        return w::outcome(p, "skip", "not_watched_cli");
    }
    let cs = call(d, c"getChatSession", &[id])?;
    if !cs.truthy()? || !cs.get(c"isStreaming")?.truthy()? {
        return w::outcome(p, "skip", "not_streaming");
    }
    let key = turn_key(cs)?;
    let prior = get(p.get(c"surfaced")?, id)?;
    if prior.truthy()? && prior.get(c"turnKey")?.equals(key)? {
        return w::outcome(p, "skip", "already_surfaced");
    }
    if cs.get(c"_adapterError")?.truthy()? {
        return w::outcome(p, "skip", "adapter_error_present");
    }
    let since = num(
        p,
        or(
            cs.get(c"turnStartedAt")?,
            or(cs.get(c"lastStreamAt")?, num(p, 0.)?)?,
        )?
        .number()?,
    )?;
    if !since.truthy()? {
        return w::outcome(p, "skip", "no_turn_baseline");
    }
    if p.get(c"at")?.number()? - or(num(p, cs.get(c"lastStreamAt")?.number()?)?, since)?.number()?
        < p.get(c"minSilence")?.number()?
    {
        return w::outcome(p, "skip", "active_stream");
    }
    let native_id = or(r.get(c"cliSessionId")?, text(p, "")?)?;
    if !native_id.truthy()? && !cs.get(c"cwd")?.truthy()? {
        return w::outcome(p, "skip", "no_correlation_key");
    }
    let state = copy(
        p,
        &[
            ("cs", cs),
            ("turnKey", key),
            ("since", since),
            ("nativeId", native_id),
            ("cwd", or(cs.get(c"cwd")?, text(p, "")?)?),
            ("runner", cs.get(c"_activeRunner")?),
        ],
    )?;
    let path = or(
        root(p)?
            .get(c"process")?
            .get(c"env")?
            .get(c"MULTICC_OPENCODE_LOG_PATH")?,
        p.get(c"defaultPath")?,
    )?;
    if callable(d.get(c"readLogTail")?)? {
        return after_tail(
            state,
            &mut [d
                .get(c"readLogTail")?
                .call_plain(&[path, p.get(c"tailBytes")?])?],
        );
    }
    then(
        call(native(p)?, c"signalLogTail", &[path, p.get(c"tailBytes")?])?,
        state,
        |p, a| {
            // The default reader now yields. A replaced runner must not inherit a late error.
            let cs = call(p.get(c"deps")?, c"getChatSession", &[p.get(c"id")?])?;
            if !cs.equals(p.get(c"cs")?)?
                || !cs.truthy()?
                || !cs.get(c"isStreaming")?.truthy()?
                || !turn_key(cs)?.equals(p.get(c"turnKey")?)?
                || !cs.get(c"_activeRunner")?.equals(p.get(c"runner")?)?
            {
                return w::outcome(p, "skip", "stale_turn");
            }
            if cs.get(c"_adapterError")?.truthy()? {
                return w::outcome(p, "skip", "adapter_error_present");
            }
            after_tail(p, a)
        },
    )
}
fn after_tail<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    if !a[0].truthy()? {
        return w::outcome(p, "skip", "log_unavailable");
    }
    let hit = t::correlated(p, a[0])?;
    if !hit.truthy()? {
        return w::outcome(p, "clean", "no_correlated_error");
    }
    let sanitized = t::sanitize(p, hit.get(c"text")?)?;
    if !sanitized.truthy()? {
        return w::outcome(p, "skip", "unusable_error_text");
    }
    let id = p.get(c"id")?;
    let cs = p.get(c"cs")?;
    let d = p.get(c"deps")?;
    let r = p.get(c"record")?;
    put(
        p.get(c"surfaced")?,
        id,
        fields(
            p,
            &[("turnKey", p.get(c"turnKey")?), ("message", sanitized)],
        )?,
    )?;
    cs.assign(c"_adapterError", sanitized)?;
    let runner = cs.get(c"_activeRunner")?;
    if runner.truthy()? {
        runner.assign(c"sawApiError", flag(p, true)?)?;
        runner.assign(c"adapterError", sanitized)?;
        runner.assign(
            c"apiErrorRaw",
            fields(
                p,
                &[
                    ("source", cat(p, &[r.get(c"cli")?, text(p, "_log")?])?),
                    ("provider", or(r.get(c"provider")?, r.get(c"cli")?)?),
                    ("code", text(p, "provider_log_error")?),
                    ("message", hit.get(c"text")?),
                ],
            )?,
        )?;
    }
    let info = t::rate_limit(p, hit.get(c"text")?, p.get(c"at")?)?;
    if info.truthy()? {
        if callable(d.get(c"recordLimit")?)? {
            ignored(p, || d.get(c"recordLimit")?.call_plain(&[id, info]))?;
        }
        let quota = root(p)?.get(c"quota")?;
        let bar = call(
            quota,
            c"windowEventBar",
            &[
                call(quota, c"normalizeWindowEvent", &[info, p.get(c"at")?])?,
                p.get(c"at")?,
            ],
        )?;
        let event = fields(
            p,
            &[
                ("type", text(p, "rate_limit_event")?),
                ("sessionId", id),
                ("rate_limit_info", info),
                ("bar", bar),
            ],
        )?;
        p.catch(|| call(d.get(c"replay")?, c"push", &[id, event]))?;
        call(d, c"broadcast", &[id, event])?;
    }
    let event = fields(
        p,
        &[
            ("type", text(p, "error")?),
            ("error", cat(p, &[text(p, "OpenCode 出错：")?, sanitized])?),
        ],
    )?;
    p.catch(|| call(d.get(c"replay")?, c"push", &[id, event]))?;
    call(d, c"broadcast", &[id, event])?;
    call(
        p.get(c"logger")?,
        c"warn",
        &[
            text(p, "provider_log_error_surfaced")?,
            fields(
                p,
                &[
                    ("sessionId", id),
                    ("provider", r.get(c"cli")?),
                    ("run", or(hit.get(c"run")?, null(p)?)?),
                    ("nativeSession", or(hit.get(c"sessionId")?, null(p)?)?),
                    (
                        "correlation",
                        text(
                            p,
                            if p.get(c"nativeId")?.truthy()? {
                                "session"
                            } else {
                                "directory_run"
                            },
                        )?,
                    ),
                ],
            )?,
        ],
    )?;
    call(
        async_result(p, || {
            call(
                d,
                c"cancelTurn",
                &[
                    id,
                    fields(
                        p,
                        &[
                            ("reason", text(p, "provider_log_error")?),
                            (
                                "source",
                                cat(p, &[r.get(c"cli")?, text(p, "_log_watchdog")?])?,
                            ),
                            ("providerError", flag(p, true)?),
                        ],
                    )?,
                ],
            )
        })?,
        c"then",
        &[
            function(p, "", 1, 1, |p, a| {
                let out = w::outcome(p, "surfaced_and_stopped", "correlated_error")?;
                out.set(c"stop", a[0])?;
                Ok(out)
            })?,
            function(p, "", 1, 1, |p, a| {
                call(
                    p.get(c"logger")?,
                    c"warn",
                    &[
                        text(p, "provider_log_error_stop_failed")?,
                        w::error_detail(p, a[0])?,
                    ],
                )?;
                w::outcome(p, "surfaced_stop_failed", "stop_error")
            })?,
        ],
    )
}
