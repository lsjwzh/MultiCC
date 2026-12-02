use super::*;
use crate::event_push_ports::util::{cat, obj, stringify};

fn directory<'a>(process: L<'a>, vars: L<'a>) -> Result<L<'a>> {
    let args = process.get(c"argv")?;
    let index = call(args, c"indexOf", &[text(args, "--directory-id")?])?.number()?;
    let from_args = if index >= 0. {
        call(str_or_empty(args.element(index as u32 + 1)?)?, c"trim", &[])?
    } else {
        text(args, "")?
    };
    if from_args.truthy()? {
        Ok(from_args)
    } else {
        or(vars.get(c"MULTICC_DIRECTORY_ID")?, text(vars, "")?)
    }
}

fn initialize<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let requested = a[0].get(c"params")?.get(c"protocolVersion")?;
    let version = p.get(c"version")?;
    if !requested.equals(version)? {
        let message = cat(p, &[text(p, "unsupported ACP protocol ")?, requested])?;
        return Err(p
            .global()?
            .get(c"Error")?
            .construct(&[message])?
            .throw_error());
    }
    let directory = p.get(c"directory")?;
    let meta = if directory.truthy()? {
        fields(p, &[("directoryId", directory)])?
    } else {
        fields(p, &[("routing", text(p, "voice-launch")?)])?
    };
    meta.set(c"taskAuthority", text(p, "multicc-task-board")?)?;
    meta.set(c"qwenExternalMcp", text(p, "ignored")?)?;
    let prompt = fields(
        p,
        &[
            ("image", flag(p, false)?),
            ("audio", flag(p, false)?),
            ("embeddedContext", flag(p, false)?),
        ],
    )?;
    let sessions = fields(p, &[("resume", obj(p)?), ("close", obj(p)?)])?;
    let capabilities = fields(
        p,
        &[
            ("loadSession", flag(p, false)?),
            ("promptCapabilities", prompt),
            ("sessionCapabilities", sessions),
        ],
    )?;
    let title = if directory.truthy()? {
        "MultiCC Fleet Voice Gateway"
    } else {
        "MultiCC Voice Gateway"
    };
    fields(
        p,
        &[
            ("protocolVersion", version),
            ("agentCapabilities", capabilities),
            (
                "agentInfo",
                fields(
                    p,
                    &[
                        ("name", text(p, "multicc-voice-gateway")?),
                        ("title", text(p, title)?),
                        ("version", text(p, "1.0.0")?),
                    ],
                )?,
            ),
            ("_meta", fields(p, &[("multicc", meta)])?),
        ],
    )
}

fn prompt<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let request = a[0];
    let params = request.get(c"params")?;
    let notification = fields(
        p,
        &[
            ("client", request.get(c"client")?),
            ("update", p.get(c"update")?),
            ("params", params),
        ],
    )?;
    let update = function(notification, "", 1, 1, |p, a| {
        let payload = fields(
            p,
            &[
                ("sessionId", p.get(c"params")?.get(c"sessionId")?),
                ("update", a[0]),
            ],
        )?;
        call(p.get(c"client")?, c"notify", &[p.get(c"update")?, payload])
    })?;
    call(
        p.get(c"bridge")?,
        c"prompt",
        &[params, update, request.get(c"signal")?],
    )
}

#[napi]
pub fn run_voice_acp_agent(env: Env, ports: Unknown<'_>) -> Result<()> {
    let p = L::new(&env, ports);
    let process = p.get(c"process")?;
    let vars = process.get(c"env")?;
    let directory = directory(process, vars)?;
    let sdk = p.get(c"acp")?;
    let log = function(process, "log", 2, 2, |process, a| {
        let detail = stringify(or(a[1], obj(process)?)?)?;
        let line = cat(
            process,
            &[
                text(process, "[multicc-acp] ")?,
                a[0],
                text(process, " ")?,
                detail,
                text(process, "\n")?,
            ],
        )?;
        call(process.get(c"stderr")?, c"write", &[line])?;
        undef(process)
    })?;
    let bridge = p.get(c"createBridge")?.call_plain(&[fields(
        p,
        &[
            ("directoryId", directory),
            (
                "baseUrl",
                or(
                    vars.get(c"MULTICC_BASE_URL")?,
                    text(p, "http://127.0.0.1:3000")?,
                )?,
            ),
            (
                "accessToken",
                or(vars.get(c"MULTICC_ACCESS_TOKEN")?, text(p, "")?)?,
            ),
            ("log", log),
        ],
    )?])?;
    let methods = sdk.get(c"methods")?;
    let agent = methods.get(c"agent")?;
    let sessions = agent.get(c"session")?;
    let ctx = fields(
        p,
        &[
            ("bridge", bridge),
            ("version", sdk.get(c"PROTOCOL_VERSION")?),
            ("directory", directory),
            (
                "update",
                methods.get(c"client")?.get(c"session")?.get(c"update")?,
            ),
        ],
    )?;
    let mut app = call(
        sdk,
        c"agent",
        &[fields(p, &[("name", text(p, "multicc-voice-gateway")?)])?],
    )?;
    app = call(
        app,
        c"onRequest",
        &[
            agent.get(c"initialize")?,
            function(ctx, "", 1, 1, initialize)?,
        ],
    )?;
    for (method, name) in [
        (c"new", c"createSession"),
        (c"resume", c"resumeSession"),
        (c"close", c"closeSession"),
    ] {
        let handler = function(bridge, "", 1, 1, move |bridge, a| {
            call(bridge, name, &[a[0].get(c"params")?])
        })?;
        app = call(app, c"onRequest", &[sessions.get(method)?, handler])?;
    }
    app = call(
        app,
        c"onRequest",
        &[sessions.get(c"prompt")?, function(ctx, "", 1, 1, prompt)?],
    )?;
    let cancel = function(bridge, "", 1, 1, |bridge, a| {
        call(bridge, c"cancel", &[a[0].get(c"params")?])
    })?;
    app = call(app, c"onNotification", &[sessions.get(c"cancel")?, cancel])?;
    let output = call(p.get(c"Writable")?, c"toWeb", &[process.get(c"stdout")?])?;
    let input = call(p.get(c"Readable")?, c"toWeb", &[process.get(c"stdin")?])?;
    let stream = call(sdk, c"ndJsonStream", &[output, input])?;
    let connection = call(app, c"connect", &[stream])?;
    let shutdown_ctx = fields(p, &[("bridge", bridge), ("connection", connection)])?;
    let shutdown = function(shutdown_ctx, "shutdown", 0, 0, |p, _| {
        async_result(p, || {
            then(
                call(p.get(c"bridge")?, c"stop", &[])?,
                p.get(c"connection")?,
                |conn, _| call(conn, c"close", &[]),
            )
        })
    })?;
    let on_signal = function(shutdown, "", 0, 0, |shutdown, _| {
        shutdown.call_plain(&[])?;
        undef(shutdown)
    })?;
    for signal in ["SIGINT", "SIGTERM"] {
        call(process, c"once", &[text(process, signal)?, on_signal])?;
    }
    recover(
        finish_with(connection.get(c"closed")?, bridge, |bridge, _| {
            call(bridge, c"stop", &[])
        })?,
        bridge,
        noop,
    )?;
    Ok(())
}
