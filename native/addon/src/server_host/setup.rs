use crate::event_push_ports::util::*;
use multicc_core::session_persistence::{host_retry_delay_ms, DEFAULT_MAX_RETRIES};
use napi_derive::napi;

#[napi]
pub fn host_client_chat_clis(
    env: Env,
    supported: Unknown<'_>,
    is_alias: Unknown<'_>,
) -> Result<sys::napi_value> {
    let supported = L::new(&env, supported);
    let predicate = function(
        L::new(&env, is_alias),
        "isClientCli",
        1,
        1,
        |is_alias, a| flag(is_alias, !is_alias.call_plain(a)?.truthy()?),
    )?;
    let clients = call(supported, c"filter", &[predicate])?;
    Ok(call(supported.global()?.get(c"Object")?, c"freeze", &[clients])?.raw())
}

#[napi]
pub fn host_agent_resources_reporter(env: Env, logger: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(
        function(L::new(&env, logger), "reportError", 2, 2, |logger, a| {
            let detail = fields(logger, &[])?;
            detail.spread_from(a[1])?;
            detail.set(
                c"error",
                if a[0].truthy()? {
                    a[0].get(c"message")?
                } else {
                    a[0]
                },
            )?;
            call(
                logger,
                c"error",
                &[text(logger, "agent_resources_failure")?, detail],
            )?;
            undef(logger)
        })?
        .raw(),
    )
}

#[napi]
pub fn host_legacy_auth_flags(env: Env, vars: Unknown<'_>) -> Result<sys::napi_value> {
    let vars = L::new(&env, vars);
    let result = obj(vars)?;
    for (name, key) in [
        (
            c"allowLegacyTokenQuery",
            c"MULTICC_ALLOW_LEGACY_TOKEN_QUERY",
        ),
        (c"allowLegacyWsToken", c"MULTICC_ALLOW_LEGACY_WS_TOKEN"),
        (c"allowLegacyWsCookie", c"MULTICC_ALLOW_LEGACY_WS_COOKIE"),
    ] {
        let value = fallback(vars.get(key)?, V::from(""))?;
        let enabled = multicc_core::network_policy::env_enabled(&s(value)?);
        result.set(name, flag(vars, enabled)?)?;
    }
    Ok(result.raw())
}

#[napi]
pub fn host_scoped_request_authorizer(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(function(p, "authorizeScopedRequest", 1, 1, |p, a| {
        let request = a[0];
        let machine = call(p.get(c"machines")?, c"authorize", &[request])?;
        if machine.truthy()? {
            return Ok(machine);
        }
        let fleet = p.get(c"getFleet")?.call_plain(&[])?;
        if fleet.nullish()? {
            return flag(p, false);
        }
        let headers = request.get(c"headers")?;
        let grant = fields(
            p,
            &[
                ("token", headers.get(c"x-multicc-fleet-token")?),
                ("grant", headers.get(c"x-multicc-fleet-grant")?),
                ("method", request.get(c"method")?),
                ("pathname", request.get(c"originalUrl")?),
            ],
        )?;
        flag(p, call(fleet, c"authorizeRequest", &[grant])?.is_true()?)
    })?
    .raw())
}

fn cli_args(value: L<'_>) -> Result<L<'_>> {
    if value.truthy()? {
        call(value, c"split", &[text(value, " ")?])
    } else {
        array(value)
    }
}

#[napi]
pub fn host_cli_env_args(env: Env, value: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(cli_args(L::new(&env, value))?.raw())
}

#[napi]
pub fn host_claude_launch_env(env: Env, vars: Unknown<'_>) -> Result<sys::napi_value> {
    let vars = L::new(&env, vars);
    let args = cli_args(vars.get(c"CLAUDE_ARGS")?)?;
    let tools = coalesce(
        vars.get(c"CLAUDE_CHAT_DISALLOWED_TOOLS")?,
        text(vars, "AskUserQuestion")?,
    )?;
    let disallowed = array(vars)?;
    call(tools, c"split", &[text(vars, ",")?])?.for_each(|tool| {
        let trimmed = call(tool, c"trim", &[])?;
        if trimmed.truthy()? {
            push(disallowed, trimmed)?;
        }
        Ok(())
    })?;
    Ok(fields(vars, &[("args", args), ("disallowedTools", disallowed)])?.raw())
}

#[napi]
pub fn host_force_official_claude_proxy(env: Env, vars: Unknown<'_>) -> Result<bool> {
    let vars = L::new(&env, vars);
    vars.assign(c"CLAUDE_OFFICIAL_VIA_PROXY", text(vars, "1")?)?;
    Ok(true)
}

#[napi]
pub fn host_persistence_policy(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let delay = host_retry_delay_ms(p.get(c"retryDelayMs")?.explicit_number()?);
    let on_state = function(p.get(c"metrics")?, "onState", 1, 1, |metrics, a| {
        let dirty = a[0].get(c"dirty")?.truthy()?;
        let retry_attempt = a[0].get(c"retryAttempt")?;
        let retry_scheduled = a[0].get(c"retryScheduled")?.truthy()?;
        for (metric, value) in [
            (
                "multicc_session_persistence_dirty",
                num(metrics, f64::from(u8::from(dirty)))?,
            ),
            ("multicc_session_persistence_retry_attempt", retry_attempt),
            (
                "multicc_session_persistence_retry_scheduled",
                num(metrics, f64::from(u8::from(retry_scheduled)))?,
            ),
        ] {
            call(metrics, c"set", &[text(metrics, metric)?, value])?;
        }
        undef(metrics)
    })?;
    Ok(fields(
        p,
        &[
            ("retryDelayMs", num(p, delay)?),
            ("maxRetries", num(p, DEFAULT_MAX_RETRIES)?),
            ("onState", on_state),
        ],
    )?
    .raw())
}

#[napi]
pub fn host_save_schema_migration(env: Env, ports: Unknown<'_>) -> Result<()> {
    let p = L::new(&env, ports);
    if p.get(c"state")?.get(c"needsSave")?.truthy()? {
        p.get(c"saveDirectories")?.call_plain(&[])?;
        let mark = function(p, "", 0, 0, |p, _| undef(p))?;
        call(
            p.get(c"persistence")?,
            c"mutate",
            &[text(p, "startup.schema-migration")?, mark],
        )?;
        let message = cat(
            p,
            &[
                text(p, "[multicc] Migration complete: ")?,
                p.get(c"directories")?.get(c"size")?,
                text(p, " directories, ")?,
                p.get(c"records")?.get(c"size")?,
                text(p, " sessions")?,
            ],
        )?;
        call(p.get(c"console")?, c"log", &[message])?;
    }
    Ok(())
}

#[napi]
pub fn host_liveness_runtime(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let probe = p.get(c"createProcessProbe")?.call_plain(&[])?;
    let sessions_dir = function(p, "sessionsDirFor", 1, 1, |p, a| {
        let path = p.get(c"path")?;
        let record = a[0];
        let base = if record.get(c"provider")?.truthy()? {
            call(
                p.get(c"providers")?,
                c"codexSessionHome",
                &[record.get(c"id")?],
            )?
        } else {
            call(
                path,
                c"join",
                &[p.get(c"homeDir")?.call_plain(&[])?, text(p, ".codex")?],
            )?
        };
        call(path, c"join", &[base, text(p, "sessions")?])
    })?;
    let resolver = p.get(c"createRolloutResolver")?.call_plain(&[fields(
        p,
        &[
            ("fs", p.get(c"fs")?),
            ("path", p.get(c"path")?),
            ("sessionsDirFor", sessions_dir),
        ],
    )?])?;
    let records = p.get(c"records")?;
    let ctx = fields(
        p,
        &[
            ("probe", probe),
            ("resolver", resolver),
            ("records", records),
        ],
    )?;
    let probe_session = function(ctx, "probeSession", 2, 2, |ctx, a| {
        async_result(ctx, || {
            let signal = a[1];
            let pid = if signal.truthy()? && integer(signal.get(c"pid")?)? {
                signal.get(c"pid")?
            } else {
                null(ctx)?
            };
            let record = call(ctx.get(c"records")?, c"get", &[a[0]])?;
            let path = call(ctx.get(c"resolver")?, c"resolve", &[record])?;
            call(ctx.get(c"probe")?, c"probe", &[pid, path])
        })
    })?;
    let stream = function(p, "chatStreamStatus", 1, 1, |p, a| {
        Ok(
            p.catch(|| call(p.get(c"getChatStream")?.call_plain(&[])?, c"status", a))?
                .unwrap_or(null(p)?),
        )
    })?;
    let heartbeat = function(p, "turnHeartbeatStatus", 1, 1, |p, a| {
        call(p.get(c"heartbeat")?, c"status", a)
    })?;
    let thresholds = obj(p)?;
    let stall = p.get(c"stallSilentMs")?;
    if stall.truthy()? {
        thresholds.set(c"stallSilentMs", num(p, stall.explicit_number()?)?)?;
    }
    Ok(p.get(c"createLivenessRuntime")?
        .call_plain(&[fields(
            p,
            &[
                ("records", records),
                ("chatSessions", p.get(c"chatSessions")?),
                ("chatStreamStatus", stream),
                ("turnHeartbeatStatus", heartbeat),
                ("timelineCurrentStage", p.get(c"timelineCurrentStage")?),
                ("thresholds", thresholds),
                ("probeSession", probe_session),
            ],
        )?])?
        .raw())
}

#[napi]
pub fn host_access_token_updater(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(function(p, "setAccessToken", 1, 1, |p, a| {
        p.get(c"env")?.assign(c"ACCESS_TOKEN", a[0])?;
        call(p.get(c"authSecurity")?, c"setAccessToken", a)?;
        call(p.get(c"lanDiscovery")?, c"reconcile", &[])?;
        undef(p)
    })?
    .raw())
}
