//! Live tmux session creation, recovery and capture over the existing host ports.
mod terminal_io;
use crate::host_api::*;
use napi_derive::napi;
use std::ffi::CStr;

fn ports(p: L<'_>) -> Result<L<'_>> {
    p.get(c"ports")
}

fn port<'a>(p: L<'a>, name: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    ports(p)?.get(name)?.call_plain(args)
}

fn id(p: L<'_>) -> Result<L<'_>> {
    p.get(c"id")
}

fn current(p: L<'_>) -> Result<bool> {
    call(ports(p)?.get(c"sessions")?, c"get", &[id(p)?])?.equals(p.get(c"session")?)
}

fn date<'a>(p: L<'a>, args: &[L<'a>]) -> Result<L<'a>> {
    p.global()?.get(c"Date")?.construct(args)
}

fn log(p: L<'_>, level: &CStr, message: &str) -> Result<()> {
    call(ports(p)?.get(c"logger")?, level, &[text(p, message)?])?;
    Ok(())
}

fn fail<'a>(p: L<'a>, message: &str) -> Result<L<'a>> {
    Err(error_value(p, message)?.throw_error())
}

fn terminal_env<'a>(p: L<'a>, record: L<'a>, spawn: L<'a>) -> Result<L<'a>> {
    let term = fields(p, &[])?;
    term.spread_from(spawn.get(c"env")?)?;
    term.spread_from(record.get(c"loginEnv")?)?;
    call(
        port(p, c"getSecretsVault", &[])?,
        c"applyEnvOverlay",
        &[
            term,
            fields(
                p,
                &[
                    ("source", text(p, "terminal")?),
                    ("sessionId", record.get(c"id")?),
                ],
            )?,
        ],
    )?;
    if record.get(c"loginFlow")?.is_string("commandcode-login")? {
        term.assign(c"COMMAND_CODE_API_KEY", text(p, "")?)?;
    }
    let cli = record.get(c"cli")?;
    if cli.is_string("claude")? || cli.is_string("codex")? {
        let providers = ports(p)?.get(c"providers")?;
        let claude = cli.is_string("claude")?;
        if claude {
            let reflect = p.global()?.get(c"Reflect")?;
            providers.get(c"CLAUDE_ROUTING_KEYS")?.for_each(|key| {
                if !call(reflect, c"has", &[term, key])?.truthy()? {
                    term.set_key(key, text(p, "")?)?;
                }
                Ok(())
            })?;
        }
        let options = fields(
            p,
            &[
                ("providerId", record.get(c"provider")?),
                ("sessionId", p.get(c"routeSession")?),
                ("subagent", record.get(c"subagent")?),
                ("port", port(p, c"getPort", &[])?),
            ],
        )?;
        if claude {
            options.set(c"officialOAuth", ports(p)?.get(c"officialOAuth")?)?;
        }
        call(
            providers,
            if claude {
                c"applyClaudeProxyEnv"
            } else {
                c"applyCodexProxyConfig"
            },
            &[term, options],
        )?;
    }
    Ok(term)
}

fn validate_and_prepare<'a>(p: L<'a>) -> Result<L<'a>> {
    let id = id(p)?;
    let label = fold_string(id)?;
    let ports = ports(p)?;
    let record = call(ports.get(c"persistedSessions")?, c"get", &[id])?;
    if !record.truthy()? {
        return fail(p, &format!("Session {label} has no persisted record. Create it via /api/directories/:id/sessions first."));
    }
    let kind = record.get(c"type")?;
    if kind.is_string("aux")? || kind.is_string("gateway")? {
        return fail(
            p,
            &format!("Session {label} is a system session, not a terminal"),
        );
    }
    let kind = record.get(c"kind")?;
    if kind.truthy()? && !kind.is_string("terminal")? {
        return fail(
            p,
            &format!(
                "Session {label} is kind={}, not a terminal",
                fold_string(kind)?
            ),
        );
    }
    let invalid = ports.get(c"invalidSessions")?;
    if call(invalid, c"has", &[id])?.truthy()? {
        return fail(
            p,
            &format!(
                "Session {label} is invalid: {}",
                fold_string(call(invalid, c"get", &[id])?)?
            ),
        );
    }
    let mut cwd = port(p, c"cwdForSession", &[record])?;
    if !cwd.truthy()? || !port(p, c"existsSync", &[cwd])?.truthy()? {
        if cwd.truthy()? {
            log(
                p,
                c"warn",
                &format!(
                    "[multicc] cwd \"{}\" not found, falling back to home dir",
                    fold_string(cwd)?
                ),
            )?;
        }
        cwd = port(p, c"homeDir", &[])?;
    }
    let provider = port(p, c"providerFor", &[record])?;
    let route = call(
        port(p, c"getTerminalProxyRoutes", &[])?,
        c"sessionSegment",
        &[record],
    )?;
    p.set(c"routeSession", route)?;
    let spawn = call(
        ports.get(c"providerRouterRuntime")?,
        c"resolveSpawnEnv",
        &[record],
    )?;
    let term = terminal_env(p, record, spawn)?;
    if provider.get(c"name")?.is_string("claude")? && !record.get(c"cliSessionId")?.truthy()? {
        record.assign(c"cliSessionId", port(p, c"randomUUID", &[])?)?;
        port(
            p,
            c"saveSessions",
            &[text(p, "runtime.terminal-session-id")?],
        )?;
    }
    for (key, value) in [
        (c"record", record),
        (c"cwd", cwd),
        (c"provider", provider),
        (c"spawn", spawn),
        (c"termEnv", term),
        (c"launchTime", call(p.global()?.get(c"Date")?, c"now", &[])?),
    ] {
        p.set(key, value)?;
    }
    then(port(p, c"tmuxHasSession", &[id])?, p, launch_or_attach)
}

fn launch_or_attach<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let name = port(p, c"tmuxSessionName", &[id(p)?])?;
    if a[0].truthy()? {
        log(
            p,
            c"log",
            &format!(
                "[multicc] Attaching to existing tmux session: {}",
                fold_string(name)?
            ),
        )?;
        p.set(c"recovery", flag(p, true)?)?;
        return pipe_tty(p, &mut []);
    }
    p.set(c"recovery", flag(p, false)?)?;
    let record = p.get(c"record")?;
    let provider = p.get(c"provider")?;
    let cwd = p.get(c"cwd")?;
    log(
        p,
        c"log",
        &format!(
            "[multicc] Creating tmux session: {} in {} ({} session: {})",
            fold_string(name)?,
            fold_string(cwd)?,
            fold_string(provider.get(c"name")?)?,
            fold_string(fallback(
                record.get(c"cliSessionId")?,
                V::from("<pending>")
            )?)?,
        ),
    )?;
    let model = p.get(c"spawn")?.get(c"qualifiedModel")?;
    let launch = if model.truthy()? {
        let launch = fields(p, &[])?;
        launch.spread_from(record)?;
        launch.define_key(text(p, "model")?, model)?;
        launch
    } else {
        record
    };
    let term = p.get(c"termEnv")?;
    let login = port(
        p,
        c"terminalLoginCommand",
        &[record.get(c"loginFlow")?, ports(p)?.get(c"cliCommands")?],
    )?;
    let command = if login.truthy()? {
        login
    } else {
        let input = call(
            ports(p)?.get(c"turnLedgerRuntime")?,
            c"prepareTerminal",
            &[launch, term],
        )?;
        call(provider, c"buildTerminalCmd", &[input])?
    };
    let creation = port(
        p,
        c"tmuxCreateSession",
        &[id(p)?, cwd, num(p, 80.)?, num(p, 24.)?, command, term],
    )?;
    then(creation, p, pipe_tty)
}

fn pipe_tty<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    then(port(p, c"tmuxPaneTty", &[id(p)?])?, p, |p, a| {
        p.set(c"tty", a[0])?;
        then(
            port(p, c"startOutputCapture", &[id(p)?])?,
            p,
            terminal_state,
        )
    })
}

fn terminal_state<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let record = p.get(c"record")?;
    let state = fields(
        p,
        &[
            ("id", id(p)?),
            ("cli", p.get(c"provider")?.get(c"name")?),
            (
                "cliSessionId",
                fallback(record.get(c"cliSessionId")?, V::Null)?,
            ),
            ("dirId", record.get(c"dirId")?),
            ("tmuxName", port(p, c"tmuxSessionName", &[id(p)?])?),
            ("ttyPath", p.get(c"tty")?),
            ("outputStream", a[0].get(c"stream")?),
            ("fifoPath", a[0].get(c"fifoPath")?),
            ("clients", p.global()?.get(c"Set")?.construct(&[])?),
            ("primaryClient", null(p)?),
            ("appliedCols", num(p, 0.)?),
            ("appliedRows", num(p, 0.)?),
            ("createdAt", date(p, &[record.get(c"createdAt")?])?),
        ],
    )?;
    p.set(c"session", state)?;
    if p.get(c"recovery")?.truthy()? {
        then(
            port(p, c"tmuxPaneActivity", &[id(p)?])?,
            p,
            register_session,
        )
    } else {
        register_session(p, &mut [undef(p)?])
    }
}

fn register_session<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let session = p.get(c"session")?;
    let record = p.get(c"record")?;
    let recovery = p.get(c"recovery")?.truthy()?;
    let activity = if a[0].truthy()? { a[0] } else { date(p, &[])? };
    let spawned = if recovery {
        undef(p)?
    } else {
        fallback(record.get(c"provider")?, V::Null)?
    };
    session.set(c"lastActivity", activity)?;
    session.set(c"spawnedProvider", spawned)?;
    session.set(c"cwd", p.get(c"cwd")?)?;
    session.set(c"exitCheckTimer", null(p)?)?;
    if p.get(c"provider")?
        .get(c"needsAsyncSessionIdCapture")?
        .truthy()?
        && !record.get(c"cliSessionId")?.truthy()?
        && !recovery
    {
        terminal_io::poll_session_id(p)?;
    }
    terminal_io::wire_stream(p, session.get(c"outputStream")?, true)?;
    terminal_io::track_exit(p)?;
    call(ports(p)?.get(c"sessions")?, c"set", &[id(p)?, session])?;
    Ok(session)
}

#[napi]
pub fn terminal_session_factory(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let ports = L::new(&env, ports);
    Ok(function(ports, "createSession", 1, 1, |ports, a| {
        async_result(ports, || {
            let p = fields(ports, &[("ports", ports), ("id", a[0])])?;
            validate_and_prepare(p)
        })
    })?
    .raw())
}
