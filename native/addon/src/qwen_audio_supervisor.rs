//! Qwen process lifecycle owner. Node supplies process/socket/fetch primitives;
//! validation, environment policy, health, restart budgets and serialization live here.
//! Live N-API values retain injected callbacks, Maps and Promise ordering.
use crate::event_push_ports::util::*;
use napi_derive::napi;
use std::ffi::CStr;

const GLOBAL: &str = "__global__";
const WINDOW: f64 = 600000.;
fn finish<'a>(work: L<'a>, owner: L<'a>, action: Action) -> Result<L<'a>> {
    call(
        work,
        c"finally",
        &[function(owner, "finally", 0, 0, action)?],
    )
}
const ERRORS: &[(&str, &str)] = &[
    ("directory_not_found", "工作区不存在"),
    (
        "voice_gateway_not_found",
        "该工作区尚未配置 Qwen Audio Gateway",
    ),
    (
        "voice_gateway_disabled",
        "该工作区的 Qwen Audio Gateway 已停用",
    ),
    ("commander_not_found", "该工作区没有唯一 Commander"),
    ("commander_ambiguous", "该工作区存在多个 Commander"),
    (
        "commander_binding_stale",
        "Qwen Audio Gateway 的 Commander 绑定已过期",
    ),
    (
        "voice_gateway_ambiguous",
        "该工作区存在重复的 Qwen Audio Gateway",
    ),
    ("qwen_runtime_not_installed", "Qwen Audio Runtime 尚未安装"),
    (
        "qwen_api_key_missing",
        "尚未配置 Qwen Audio 的 DashScope API Key",
    ),
    ("directory_path_missing", "工作区路径不可用"),
    ("port_unavailable", "没有可用的 Qwen Audio 本地端口"),
    ("spawn_failed", "Qwen Audio 进程启动失败"),
    ("startup_failed", "Qwen Audio Gateway 未能通过启动自检"),
    (
        "restart_budget_exhausted",
        "Qwen Audio 连续异常退出，已暂停自动重启",
    ),
];
fn public_error<'a>(p: L<'a>, code: L<'a>) -> Result<L<'a>> {
    let key = fold_string(code)?;
    let message = ERRORS
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, m)| *m)
        .unwrap_or("Qwen Audio Gateway 未能通过启动自检");
    fields(p, &[("code", code), ("message", text(p, message)?)])
}
fn failure(s: L<'_>, code: &str) -> Result<()> {
    s.set(c"lastError", public_error(s, text(s, code)?)?)
}
fn runtime_key<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    slice(hash(p, string(id)?)?, 0., Some(32.))
}
fn preferred<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let h = call(
        root(p)?.get(c"crypto")?,
        c"createHash",
        &[text(p, "sha256")?],
    )?;
    let digest = call(
        call(h, c"update", &[string(a[0])?, text(p, "utf8")?])?,
        c"digest",
        &[],
    )?;
    let offset = call(digest, c"readUInt32BE", &[num(p, 0.)?])?.number()?
        % with_default(a[2], num(p, 3000.)?)?.number()?;
    add_number(with_default(a[1], num(p, 32100.)?)?, offset)
}
fn redact<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let mut line = slice(
        replace(string(or(a[0], text(p, "")?)?)?, "[\\r\\n]+", "g", " ")?,
        0.,
        Some(1000.),
    )?;
    let secrets = list(with_default(a[1], array(p)?)?)?;
    for i in 0..length(secrets)? {
        let secret = secrets.element(i)?;
        if secret.truthy()? {
            line = join(call(line, c"split", &[secret])?, "[REDACTED]")?;
        }
    }
    replace(
        line,
        "Bearer\\s+[A-Za-z0-9._~+/=-]{8,}",
        "gi",
        "Bearer [REDACTED]",
    )
}
fn unref(timer: L<'_>) -> Result<()> {
    if callable(timer.get(c"unref")?)? {
        call(timer, c"unref", &[])?;
    }
    Ok(())
}
fn available<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let ctx = fields(
        p,
        &[
            ("ports", root(p)?),
            ("port", a[0]),
            ("host", with_default(a[1], text(p, "127.0.0.1")?)?),
        ],
    )?;
    let executor = function(ctx, "listen", 2, 2, |s, a| {
        s.set(c"resolve", a[0])?;
        let server = call(root(s)?.get(c"net")?, c"createServer", &[])?;
        s.set(c"server", server)?;
        call(server, c"unref", &[])?;
        call(
            server,
            c"once",
            &[
                text(s, "error")?,
                function(s, "unavailable", 0, 0, |s, _| {
                    s.get(c"resolve")?.call_plain(&[flag(s, false)?])
                })?,
            ],
        )?;
        call(
            server,
            c"listen",
            &[
                s.get(c"port")?,
                s.get(c"host")?,
                function(s, "listening", 0, 0, |s, _| {
                    call(
                        s.get(c"server")?,
                        c"close",
                        &[function(s, "closed", 0, 0, |s, _| {
                            s.get(c"resolve")?.call_plain(&[flag(s, true)?])
                        })?],
                    )
                })?,
            ],
        )?;
        undef(s)
    })?;
    p.global()?.get(c"Promise")?.construct(&[executor])
}
fn owner(s: L<'_>) -> Result<L<'_>> {
    s.get(c"owner")
}
fn domain<'a>(s: L<'a>, key: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    call(root(s)?.get(c"domain")?, key, args)
}
fn global_record(s: L<'_>) -> Result<L<'_>> {
    let record = get(
        s.get(c"records")?,
        root(s)?.get(c"domain")?.get(c"GLOBAL_VOICE_GATEWAY_ID")?,
    )?;
    Ok(
        if domain(s, c"isGlobalVoiceGatewayRecord", &[record])?.truthy()? {
            record
        } else {
            null(s)?
        },
    )
}
fn gateway<'a>(s: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let result = domain(s, c"resolveVoiceGateway", &[s.get(c"records")?, id])?;
    Ok(if result.get(c"ok")?.truthy()? {
        result.get(c"record")?
    } else {
        null(s)?
    })
}
fn desired<'a>(s: L<'a>, id: L<'a>) -> Result<bool> {
    if eq(id, GLOBAL)? {
        let record = global_record(s)?;
        return Ok(record.truthy()? && record.get(c"enabled")?.is_true()?);
    }
    if global_record(s)?.truthy()? {
        return Ok(false);
    }
    let record = gateway(s, id)?;
    Ok(record.truthy()? && record.get(c"enabled")?.is_true()?)
}
fn known<'a>(s: L<'a>, id: L<'a>) -> Result<bool> {
    Ok(eq(id, GLOBAL)? || has(s.get(c"directories")?, id)?)
}
fn state_for<'a>(s: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let states = s.get(c"states")?;
    let existing = get(states, id)?;
    if existing.truthy()? {
        return Ok(existing);
    }
    let state = fields(
        s,
        &[
            ("ports", root(s)?),
            ("owner", s),
            ("directoryId", id),
            (
                "scope",
                text(s, if eq(id, GLOBAL)? { "global" } else { "fleet" })?,
            ),
            ("state", text(s, "stopped")?),
            ("desired", flag(s, false)?),
            ("healthFailures", num(s, 0.)?),
            ("restartTimes", array(s)?),
            ("intentionalStop", flag(s, false)?),
            ("logs", array(s)?),
        ],
    )?;
    for k in [
        c"child",
        c"port",
        c"url",
        c"startPromise",
        c"restartTimer",
        c"healthTimer",
        c"lastError",
        c"lastExitAt",
        c"health",
    ] {
        state.set(k, null(s)?)?;
    }
    put(states, id, state)?;
    Ok(state)
}
fn status<'a>(s: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let global = eq(id, GLOBAL)?;
    let missing = !global && !has(s.get(c"directories")?, id)?;
    let state = if missing { null(s)? } else { state_for(s, id)? };
    if !missing {
        state.set(c"desired", flag(s, desired(s, id)?)?)?;
    }
    let installed = call(s.get(c"installer")?, c"status", &[])?;
    let version = if installed.get(c"installed")?.truthy()? {
        installed.get(c"package")?.get(c"version")?
    } else {
        null(s)?
    };
    let out = if global {
        fields(
            s,
            &[
                ("scope", text(s, "global")?),
                (
                    "id",
                    root(s)?.get(c"domain")?.get(c"GLOBAL_VOICE_GATEWAY_ID")?,
                ),
            ],
        )?
    } else {
        fields(s, &[("directoryId", id)])?
    };
    let mut count = 0.;
    if !missing {
        let times = state.get(c"restartTimes")?;
        for i in 0..length(times)? {
            if now(s)?.number()? - times.element(i)?.number()? < WINDOW {
                count += 1.;
            }
        }
    }
    let health = if missing {
        null(s)?
    } else {
        state.get(c"health")?
    };
    let health = if health.truthy()? {
        fields(
            s,
            &[
                (
                    "voiceConfigured",
                    flag(s, health.get(c"voiceConfigured")?.is_true()?)?,
                ),
                (
                    "backendReady",
                    flag(s, health.get(c"backend")?.optional(c"ok")?.is_true()?)?,
                ),
                ("model", or(health.get(c"realtimeModel")?, null(s)?)?),
            ],
        )?
    } else {
        null(s)?
    };
    for (k, v) in [
        (
            c"desired",
            if missing {
                flag(s, false)?
            } else {
                state.get(c"desired")?
            },
        ),
        (
            c"state",
            if missing {
                text(s, "directory_not_found")?
            } else {
                state.get(c"state")?
            },
        ),
        (
            c"url",
            if missing {
                null(s)?
            } else {
                state.get(c"url")?
            },
        ),
        (c"installedVersion", version),
        (c"restartCount", num(s, count)?),
        (c"health", health),
        (
            c"lastError",
            if missing {
                public_error(s, text(s, "directory_not_found")?)?
            } else {
                state.get(c"lastError")?
            },
        ),
        (
            c"lastExitAt",
            if missing {
                null(s)?
            } else {
                state.get(c"lastExitAt")?
            },
        ),
    ] {
        out.set(k, v)?;
    }
    Ok(out)
}
fn current_status(s: L<'_>) -> Result<L<'_>> {
    status(owner(s)?, s.get(c"directoryId")?)
}
fn clear_timers(s: L<'_>) -> Result<()> {
    for (key, method) in [
        (c"restartTimer", c"clearTimeout"),
        (c"healthTimer", c"clearInterval"),
    ] {
        let timer = s.get(key)?;
        if timer.truthy()? {
            s.global()?.get(method)?.call_plain(&[timer])?;
        }
        s.set(key, null(s)?)?;
    }
    Ok(())
}
fn child_alive(child: L<'_>) -> Result<bool> {
    Ok(child.truthy()?
        && child.get(c"exitCode")?.equals(null(child)?)?
        && child.get(c"signalCode")?.equals(null(child)?)?)
}
fn stop_child(s: L<'_>, signal: &str) -> Result<()> {
    let child = s.get(c"child")?;
    if !child_alive(child)? {
        return Ok(());
    }
    let process = root(s)?.get(c"process")?;
    if !eq(process.get(c"platform")?, "win32")? && integer(child.get(c"pid")?)? {
        match call(
            process,
            c"kill",
            &[num(s, -child.get(c"pid")?.number()?)?, text(s, signal)?],
        ) {
            Ok(_) => return Ok(()),
            Err(e) => {
                caught_value(s, e)?;
            }
        }
    }
    s.catch(|| call(child, c"kill", &[text(s, signal)?]))?;
    Ok(())
}
fn health_ok(h: L<'_>) -> Result<bool> {
    Ok(h.optional(c"voiceConfigured")?.is_true()?
        && h.optional(c"backend")?.optional(c"ok")?.is_true()?)
}
fn read_health(s: L<'_>) -> Result<L<'_>> {
    async_result(s, || {
        let fetch = owner(s)?.get(c"fetchImpl")?;
        if !callable(fetch)? {
            return null(s);
        }
        let controller = s.global()?.get(c"AbortController")?.construct(&[])?;
        let ctx = fields(s, &[("controller", controller)])?;
        let timer = s.global()?.get(c"setTimeout")?.call_plain(&[
            function(ctx, "abort", 0, 0, |s, _| {
                call(s.get(c"controller")?, c"abort", &[])
            })?,
            num(s, 2500.)?,
        ])?;
        unref(timer)?;
        ctx.set(c"timer", timer)?;
        let work = async_result(s, || {
            fetch.call_plain(&[
                cat(s, &[s.get(c"url")?, text(s, "/api/health")?])?,
                fields(
                    s,
                    &[
                        (
                            "headers",
                            fields(s, &[("Accept", text(s, "application/json")?)])?,
                        ),
                        ("signal", controller.get(c"signal")?),
                    ],
                )?,
            ])
        })?;
        let work = then(work, ctx, |_, a| call(a[0], c"json", &[]))?;
        let work = recover(work, ctx, |s, _| null(s))?;
        finish(work, ctx, |s, _| {
            s.global()?
                .get(c"clearTimeout")?
                .call_plain(&[s.get(c"timer")?])
        })
    })
}
fn schedule_restart(s: L<'_>) -> Result<()> {
    let o = owner(s)?;
    if o.get(c"shuttingDown")?.truthy()?
        || !desired(o, s.get(c"directoryId")?)?
        || s.get(c"restartTimer")?.truthy()?
    {
        return Ok(());
    }
    let cutoff = now(o)?.number()? - WINDOW;
    let times = s.get(c"restartTimes")?;
    let kept = array(s)?;
    for i in 0..length(times)? {
        let ts = times.element(i)?;
        if ts.number()? >= cutoff {
            push(kept, ts)?;
        }
    }
    s.set(c"restartTimes", kept)?;
    let n = length(kept)? as usize;
    if n >= 5 {
        s.set(c"state", text(s, "failed")?)?;
        return failure(s, "restart_budget_exhausted");
    }
    let delay = [1000., 2000., 5000., 10000., 30000.][n];
    push(kept, now(o)?)?;
    s.set(c"state", text(s, "backoff")?)?;
    let timer = s.global()?.get(c"setTimeout")?.call_plain(&[
        function(s, "restart", 0, 0, |s, _| {
            s.set(c"restartTimer", null(s)?)?;
            recover(start(owner(s)?, s.get(c"directoryId")?)?, s, |s, _| {
                undef(s)
            })?;
            undef(s)
        })?,
        num(s, delay)?,
    ])?;
    s.set(c"restartTimer", timer)?;
    unref(timer)
}
fn attach_health(s: L<'_>) -> Result<()> {
    let previous = s.get(c"healthTimer")?;
    if previous.truthy()? {
        s.global()?.get(c"clearInterval")?.call_plain(&[previous])?;
    }
    let callback = function(s, "health", 0, 0, |s, _| {
        async_result(s, || {
            if !s.get(c"child")?.truthy()? || !eq(s.get(c"state")?, "running")? {
                return undef(s);
            }
            then(read_health(s)?, s, |s, a| {
                if health_ok(a[0])? {
                    s.set(c"health", a[0])?;
                    s.set(c"healthFailures", num(s, 0.)?)?;
                    return undef(s);
                }
                let failures = s.get(c"healthFailures")?.number()? + 1.;
                s.set(c"healthFailures", num(s, failures)?)?;
                if failures >= 3. {
                    failure(s, "startup_failed")?;
                    stop_child(s, "SIGTERM")?;
                }
                undef(s)
            })
        })
    })?;
    let timer = s
        .global()?
        .get(c"setInterval")?
        .call_plain(&[callback, owner(s)?.get(c"healthIntervalMs")?])?;
    s.set(c"healthTimer", timer)?;
    unref(timer)
}
fn allocate(s: L<'_>) -> Result<L<'_>> {
    async_result(s, || {
        let first = preferred(s, &mut [s.get(c"directoryId")?, undef(s)?, undef(s)?])?;
        let reserved = set(s)?;
        let states = list(call(owner(s)?.get(c"states")?, c"values", &[])?)?;
        for i in 0..length(states)? {
            let port = states.element(i)?.get(c"port")?;
            if port.truthy()? {
                call(reserved, c"add", &[port])?;
            }
        }
        allocate_next(fields(
            s,
            &[
                ("ports", root(s)?),
                ("first", first),
                ("reserved", reserved),
                ("offset", num(s, 0.)?),
            ],
        )?)
    })
}
fn allocate_next(s: L<'_>) -> Result<L<'_>> {
    let mut offset = s.get(c"offset")?.number()?;
    while offset < 128. {
        let candidate = num(
            s,
            32100. + ((s.get(c"first")?.number()? - 32100. + offset) % 3000.),
        )?;
        offset += 1.;
        s.set(c"offset", num(s, offset)?)?;
        if has(s.get(c"reserved")?, candidate)? {
            continue;
        }
        s.set(c"candidate", candidate)?;
        return then(available(s, &mut [candidate, undef(s)?])?, s, |s, a| {
            if a[0].truthy()? {
                s.get(c"candidate")
            } else {
                allocate_next(s)
            }
        });
    }
    null(s)
}
fn path<'a>(s: L<'a>, parts: &[L<'a>]) -> Result<L<'a>> {
    call(root(s)?.get(c"path")?, c"join", parts)
}
fn config_dir<'a>(s: L<'a>, runtime: L<'a>) -> Result<L<'a>> {
    path(
        s,
        &[
            runtime.get(c"fleetConfigRoot")?,
            runtime_key(s, s.get(c"directoryId")?)?,
        ],
    )
}
fn environment<'a>(s: L<'a>, source: L<'a>) -> Result<L<'a>> {
    let o = owner(s)?;
    let valid = s.get(c"validated")?;
    let runtime = valid.get(c"runtime")?;
    let config = valid.get(c"config")?;
    let directory = valid.get(c"directory")?;
    let id = s.get(c"directoryId")?;
    let global = eq(id, GLOBAL)?;
    let config_directory = config_dir(s, runtime)?;
    let args = array_of(s, &[o.get(c"acpAgentPath")?])?;
    if !global {
        push(args, text(s, "--directory-id")?)?;
        push(args, id)?;
    }
    let env = fields(
        s,
        &[
            ("HOME", or(source.get(c"HOME")?, text(s, "")?)?),
            (
                "PATH",
                cat(
                    s,
                    &[
                        call(
                            root(s)?.get(c"path")?,
                            c"dirname",
                            &[runtime.get(c"nodePath")?],
                        )?,
                        root(s)?.get(c"path")?.get(c"delimiter")?,
                        or(source.get(c"PATH")?, text(s, "")?)?,
                    ],
                )?,
            ),
            ("HOST", text(s, "127.0.0.1")?),
            ("PORT", string(s.get(c"port")?)?),
            ("NODE_ENV", text(s, "production")?),
            ("QWAUDIO_CONFIG_DIR", config_directory),
            (
                "QWEN_AUDIO_AGENT_RUNTIME_ROOT",
                runtime.get(c"packageRoot")?,
            ),
            (
                "QWEN_AUDIO_AGENT_FRONTEND_PROMPT_DIR",
                o.get(c"frontendPromptDir")?,
            ),
            ("QWEN_AUDIO_REALTIME_API_KEY", config.get(c"apiKey")?),
            (
                "QWEN_AUDIO_REALTIME_MODEL",
                or(
                    config.get(c"model")?,
                    text(s, "qwen-audio-3.0-realtime-plus")?,
                )?,
            ),
            (
                "QWEN_AUDIO_REALTIME_VOICE",
                or(config.get(c"voice")?, text(s, "longanqian")?)?,
            ),
            ("AGENT_PROTOCOL", text(s, "acp")?),
            ("ACP_COMMAND", runtime.get(c"nodePath")?),
            ("ACP_ARGS", stringify(args)?),
            (
                "ACP_LABEL",
                text(
                    s,
                    if global {
                        "MultiCC 实时语音"
                    } else {
                        "MultiCC Commander"
                    },
                )?,
            ),
            (
                "ACP_WORKSPACE",
                if global {
                    config_directory
                } else {
                    or(directory.get(c"path")?, directory.get(c"cwd")?)?
                },
            ),
            ("QWEN_AUDIO_AGENT_BACKEND_MODEL", text(s, "")?),
            (
                "QWEN_AUDIO_AGENT_BACKEND_PERMISSION_MODE",
                text(s, "native")?,
            ),
            ("MULTICC_BASE_URL", o.get(c"getBaseUrl")?.call_plain(&[])?),
        ],
    )?;
    if config.get(c"baseUrl")?.truthy()? {
        env.set(c"QWEN_AUDIO_REALTIME_BASE_URL", config.get(c"baseUrl")?)?;
    }
    for k in [
        c"TMPDIR",
        c"TMP",
        c"TEMP",
        c"LANG",
        c"LC_ALL",
        c"HTTPS_PROXY",
        c"HTTP_PROXY",
        c"NO_PROXY",
        c"https_proxy",
        c"http_proxy",
        c"no_proxy",
        c"ALL_PROXY",
        c"all_proxy",
        c"NODE_EXTRA_CA_CERTS",
        c"SSL_CERT_FILE",
        c"MULTICC_RUST_ADDON",
        c"MULTICC_RUST_PREBUILT_DIR",
    ] {
        let v = source.get(k)?;
        if v.truthy()? {
            env.set(k, v)?;
        }
    }
    Ok(env)
}
fn wait_ready(s: L<'_>) -> Result<L<'_>> {
    async_result(s, || {
        let ctx = fields(
            s,
            &[
                ("state", s),
                (
                    "deadline",
                    add_number(now(owner(s)?)?, owner(s)?.get(c"startTimeoutMs")?.number()?)?,
                ),
            ],
        )?;
        poll_ready(ctx)
    })
}
fn poll_ready(ctx: L<'_>) -> Result<L<'_>> {
    let s = ctx.get(c"state")?;
    if now(owner(s)?)?.number()? >= ctx.get(c"deadline")?.number()?
        || !child_alive(s.get(c"child")?)?
    {
        return null(s);
    }
    then(read_health(s)?, ctx, |ctx, a| {
        if health_ok(a[0])? {
            return Ok(a[0]);
        }
        then(promise_after(ctx, num(ctx, 250.)?)?, ctx, |ctx, _| {
            poll_ready(ctx)
        })
    })
}
fn invalid<'a>(s: L<'a>, code: L<'a>) -> Result<L<'a>> {
    fields(s, &[("ok", flag(s, false)?), ("code", code)])
}
fn validate<'a>(s: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let global = eq(id, GLOBAL)?;
    let g = if global {
        global_record(s)?
    } else {
        gateway(s, id)?
    };
    if !g.truthy()? {
        return invalid(s, text(s, "voice_gateway_not_found")?);
    }
    if global {
        if !g.get(c"enabled")?.is_true()? {
            return invalid(s, text(s, "voice_gateway_disabled")?);
        }
    } else {
        let b = domain(s, c"bindingState", &[s.get(c"records")?, g])?;
        if !b.get(c"ready")?.truthy()? {
            return invalid(s, or(b.get(c"code")?, text(s, "startup_failed")?)?);
        }
    }
    let runtime = call(s.get(c"installer")?, c"resolveInstalled", &[])?;
    if !runtime.truthy()? {
        return invalid(s, text(s, "qwen_runtime_not_installed")?);
    }
    let config = s.get(c"getConfig")?.call_plain(&[])?;
    if !config.optional(c"apiKey")?.truthy()? {
        return invalid(s, text(s, "qwen_api_key_missing")?);
    }
    let dir = if global {
        null(s)?
    } else {
        get(s.get(c"directories")?, id)?
    };
    if !global && (!dir.truthy()? || !or(dir.get(c"path")?, dir.get(c"cwd")?)?.truthy()?) {
        return invalid(s, text(s, "directory_path_missing")?);
    }
    fields(
        s,
        &[
            ("ok", flag(s, true)?),
            ("gateway", g),
            ("runtime", runtime),
            ("config", config),
            ("directory", dir),
        ],
    )
}
fn remember<'a>(ctx: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let s = ctx.get(c"state")?;
    let line = redact(s, &mut [a[0], ctx.get(c"secrets")?])?;
    if line.truthy()? {
        let logs = s.get(c"logs")?;
        push(logs, line)?;
        let n = length(logs)?;
        if n > 40 {
            call(logs, c"splice", &[num(s, 0.)?, num(s, (n - 40) as f64)?])?;
        }
    }
    undef(s)
}
fn wire_child<'a>(s: L<'a>, child: L<'a>) -> Result<()> {
    s.set(c"child", child)?;
    let ctx = fields(
        s,
        &[
            ("state", s),
            (
                "secrets",
                array_of(s, &[s.get(c"validated")?.get(c"config")?.get(c"apiKey")?])?,
            ),
        ],
    )?;
    for key in [c"stdout", c"stderr"] {
        let stream = child.get(key)?;
        if !stream.nullish()? {
            call(
                stream,
                c"on",
                &[
                    text(s, "data")?,
                    function(ctx, "rememberLog", 1, 1, remember)?,
                ],
            )?;
        }
    }
    call(
        child,
        c"once",
        &[
            text(s, "error")?,
            function(s, "error", 0, 0, |s, _| {
                failure(s, "spawn_failed")?;
                undef(s)
            })?,
        ],
    )?;
    call(
        child,
        c"once",
        &[
            text(s, "exit")?,
            function(s, "exit", 0, 0, |s, _| {
                let intentional = s.get(c"intentionalStop")?.truthy()?;
                clear_timers(s)?;
                s.set(c"child", null(s)?)?;
                s.set(c"health", null(s)?)?;
                s.set(c"lastExitAt", iso(now(owner(s)?)?)?)?;
                s.set(
                    c"state",
                    text(s, if intentional { "stopped" } else { "failed" })?,
                )?;
                s.set(c"intentionalStop", flag(s, false)?)?;
                if !intentional {
                    if !s.get(c"lastError")?.truthy()? {
                        failure(s, "startup_failed")?;
                    }
                    schedule_restart(s)?;
                }
                undef(s)
            })?,
        ],
    )?;
    Ok(())
}
fn spawn_failed(s: L<'_>) -> Result<L<'_>> {
    s.set(c"state", text(s, "failed")?)?;
    failure(s, "spawn_failed")?;
    schedule_restart(s)?;
    current_status(s)
}
fn spawn_ready<'a>(s: L<'a>, source: L<'a>) -> Result<L<'a>> {
    let spawned = (|| {
        let env = environment(s, source)?;
        let runtime = s.get(c"validated")?.get(c"runtime")?;
        owner(s)?.get(c"spawnImpl")?.call_plain(&[
            runtime.get(c"nodePath")?,
            array_of(s, &[runtime.get(c"serverEntry")?])?,
            fields(
                s,
                &[
                    (
                        "cwd",
                        path(s, &[runtime.get(c"packageRoot")?, text(s, "server")?])?,
                    ),
                    ("env", env),
                    (
                        "detached",
                        flag(
                            s,
                            !eq(root(s)?.get(c"process")?.get(c"platform")?, "win32")?,
                        )?,
                    ),
                    ("stdio", strings(s, &["ignore", "pipe", "pipe"])?),
                ],
            )?,
        ])
    })();
    let child = match spawned {
        Ok(child) => child,
        Err(e) => {
            caught_value(s, e)?;
            return spawn_failed(s);
        }
    };
    wire_child(s, child)?;
    then(wait_ready(s)?, s, |s, a| {
        if !a[0].truthy()? {
            let o = owner(s)?;
            if o.get(c"shuttingDown")?.truthy()?
                || !desired(o, s.get(c"directoryId")?)?
                || eq(s.get(c"state")?, "stopped")?
            {
                return current_status(s);
            }
            if !s.get(c"lastError")?.truthy()? {
                failure(s, "startup_failed")?;
            }
            stop_child(s, "SIGTERM")?;
            schedule_restart(s)?;
            return current_status(s);
        }
        s.set(c"state", text(s, "running")?)?;
        s.set(c"health", a[0])?;
        s.set(c"healthFailures", num(s, 0.)?)?;
        attach_health(s)?;
        current_status(s)
    })
}
fn launch(s: L<'_>) -> Result<L<'_>> {
    let work = then(allocate(s)?, s, |s, a| {
        if !a[0].truthy()? {
            s.set(c"state", text(s, "failed")?)?;
            failure(s, "port_unavailable")?;
            return current_status(s);
        }
        s.set(c"port", a[0])?;
        s.set(c"url", cat(s, &[text(s, "http://127.0.0.1:")?, a[0]])?)?;
        let runtime = s.get(c"validated")?.get(c"runtime")?;
        root(s)?
            .get(c"ensurePrivateDir")?
            .call_plain(&[runtime.get(c"fleetConfigRoot")?])?;
        root(s)?
            .get(c"ensurePrivateDir")?
            .call_plain(&[config_dir(s, runtime)?])?;
        let proxy = async_result(s, || {
            owner(s)?
                .get(c"childProxyEnv")?
                .call_plain(&[root(s)?.get(c"process")?.get(c"env")?])
        })?;
        // Attach child listeners in the very continuation that calls spawn.
        // A child may emit exit/error in the next microtask; an extra .then here
        // would miss it. Only proxy/env/spawn failures take the spawn catch path.
        call(
            proxy,
            c"then",
            &[
                function(s, "spawn", 1, 1, |s, a| spawn_ready(s, a[0]))?,
                function(s, "spawnFailed", 1, 1, |s, _| spawn_failed(s))?,
            ],
        )
    })?;
    finish(work, s, |s, _| {
        s.set(c"startPromise", null(s)?)?;
        undef(s)
    })
}
fn start<'a>(o: L<'a>, id: L<'a>) -> Result<L<'a>> {
    async_result(o, || {
        if !known(o, id)? {
            return status(o, id);
        }
        let s = state_for(o, id)?;
        s.set(c"desired", flag(s, desired(o, id)?)?)?;
        let pending = s.get(c"startPromise")?;
        if pending.truthy()? {
            return Ok(pending);
        }
        if s.get(c"child")?.truthy()? && eq(s.get(c"state")?, "running")? {
            return status(o, id);
        }
        let valid = validate(o, id)?;
        if !valid.get(c"ok")?.truthy()? {
            let code = valid.get(c"code")?;
            s.set(
                c"state",
                if eq(code, "voice_gateway_disabled")? {
                    text(s, "stopped")?
                } else {
                    code
                },
            )?;
            s.set(c"lastError", public_error(s, code)?)?;
            return status(o, id);
        }
        s.set(c"validated", valid)?;
        s.set(c"lastError", null(s)?)?;
        s.set(c"intentionalStop", flag(s, false)?)?;
        s.set(c"state", text(s, "starting")?)?;
        let pending = launch(s)?;
        s.set(c"startPromise", pending)?;
        Ok(pending)
    })
}
fn stop<'a>(o: L<'a>, id: L<'a>) -> Result<L<'a>> {
    async_result(o, || {
        if !known(o, id)? {
            return status(o, id);
        }
        let s = state_for(o, id)?;
        s.set(c"desired", flag(s, desired(o, id)?)?)?;
        clear_timers(s)?;
        s.set(c"intentionalStop", flag(s, true)?)?;
        let child = s.get(c"child")?;
        if !child_alive(child)? {
            s.set(c"child", null(s)?)?;
            s.set(c"state", text(s, "stopped")?)?;
            s.set(c"url", null(s)?)?;
            return status(o, id);
        }
        stop_child(s, "SIGTERM")?;
        let ctx = fields(
            s,
            &[("state", s), ("child", child), ("settled", flag(s, false)?)],
        )?;
        let executor = function(ctx, "waitExit", 2, 2, |s, a| {
            s.set(c"resolve", a[0])?;
            call(
                s.get(c"child")?,
                c"once",
                &[text(s, "exit")?, function(s, "finish", 0, 0, finish_stop)?],
            )?;
            let timer = s.global()?.get(c"setTimeout")?.call_plain(&[
                function(s, "kill", 0, 0, |s, a| {
                    stop_child(s.get(c"state")?, "SIGKILL")?;
                    finish_stop(s, a)
                })?,
                num(s, 3000.)?,
            ])?;
            unref(timer)?;
            undef(s)
        })?;
        then(
            s.global()?.get(c"Promise")?.construct(&[executor])?,
            s,
            |s, _| {
                s.set(c"url", null(s)?)?;
                s.set(c"state", text(s, "stopped")?)?;
                current_status(s)
            },
        )
    })
}
fn finish_stop<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    if !s.get(c"settled")?.truthy()? {
        s.set(c"settled", flag(s, true)?)?;
        s.get(c"resolve")?.call_plain(&[])?;
    }
    undef(s)
}
fn report<'a>(s: L<'a>, label: &str, detail: L<'a>) -> Result<()> {
    s.catch(|| {
        let logger = s.get(c"log")?;
        let method = logger.get(c"error")?;
        if !method.nullish()? {
            method.call(logger, &[text(s, label)?, detail])?;
        }
        undef(s)
    })?;
    Ok(())
}
fn reconcile<'a>(o: L<'a>, id: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let options = default_object(options)?;
    // Destructure before state creation, as in the public synchronous interface.
    let install = with_default(options.get(c"installIfNeeded")?, flag(o, false)?)?;
    let s = state_for(o, id)?;
    let wanted = desired(o, id)?;
    s.set(c"desired", flag(s, wanted)?)?;
    if !wanted {
        recover(stop(o, id)?, s, |s, _| undef(s))?;
        return status(o, id);
    }
    if !call(o.get(c"installer")?, c"resolveInstalled", &[])?.truthy()? && install.truthy()? {
        s.set(c"state", text(s, "installing")?)?;
        s.set(c"lastError", null(s)?)?;
        let work = then(call(o.get(c"installer")?, c"install", &[])?, s, |s, _| {
            start(owner(s)?, s.get(c"directoryId")?)
        })?;
        recover(work, s, |s, a| {
            s.set(c"state", text(s, "failed")?)?;
            let error = call(owner(s)?.get(c"installer")?, c"status", &[])?.get(c"lastError")?;
            s.set(
                c"lastError",
                if error.truthy()? {
                    error
                } else {
                    public_error(s, or(a[0].optional(c"code")?, text(s, "startup_failed")?)?)?
                },
            )?;
            undef(s)
        })?;
        return status(o, id);
    }
    recover(start(o, id)?, s, |s, a| {
        report(
            owner(s)?,
            "[multicc/qwen-audio] start failed",
            fields(
                s,
                &[
                    ("directoryId", s.get(c"directoryId")?),
                    ("error", a[0].optional(c"message")?),
                ],
            )?,
        )?;
        undef(s)
    })?;
    status(o, id)
}
fn legacy_ids(o: L<'_>) -> Result<L<'_>> {
    let records = list(call(o.get(c"records")?, c"values", &[])?)?;
    let ids = array(o)?;
    for i in 0..length(records)? {
        let record = records.element(i)?;
        if domain(o, c"isVoiceGatewayRecord", &[record])?.truthy()? {
            push(ids, record.get(c"dirId")?)?;
        }
    }
    Ok(ids)
}
fn settled(a: L<'_>) -> Result<L<'_>> {
    call(a.global()?.get(c"Promise")?, c"allSettled", &[a])
}
fn reconcile_all<'a>(o: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let ctx = fields(
        o,
        &[("owner", o), ("options", with_default(options, obj(o)?)?)],
    )?;
    let work = then(o.get(c"lifecycleChain")?, ctx, |ctx, _| {
        let o = owner(ctx)?;
        let run = async_result(o, || {
            let ids = legacy_ids(o)?;
            if global_record(o)?.truthy()? {
                let stops = array(o)?;
                for i in 0..length(ids)? {
                    push(stops, stop(o, ids.element(i)?)?)?;
                }
                return then(settled(stops)?, ctx, |ctx, _| {
                    reconcile(owner(ctx)?, text(ctx, GLOBAL)?, ctx.get(c"options")?)
                });
            }
            for i in 0..length(ids)? {
                reconcile(o, ids.element(i)?, ctx.get(c"options")?)?;
            }
            undef(o)
        })?;
        recover(run, o, |o, a| {
            report(
                o,
                "[multicc/qwen-audio] reconcileAll failed",
                fields(o, &[("error", a[0].optional(c"message")?)])?,
            )?;
            undef(o)
        })
    })?;
    o.set(c"lifecycleChain", work)?;
    Ok(work)
}
fn restart<'a>(o: L<'a>, id: L<'a>) -> Result<L<'a>> {
    async_result(o, || {
        let s = state_for(o, id)?;
        s.set(c"restartTimes", array(s)?)?;
        then(stop(o, id)?, s, |s, _| {
            start(owner(s)?, s.get(c"directoryId")?)
        })
    })
}
fn restart_all(o: L<'_>) -> Result<L<'_>> {
    async_result(o, || {
        let ids = list(call(o.get(c"states")?, c"keys", &[])?)?;
        let wanted = array(o)?;
        for i in 0..length(ids)? {
            let id = ids.element(i)?;
            if desired(o, id)? {
                push(wanted, id)?;
            }
        }
        let work = array(o)?;
        for i in 0..length(wanted)? {
            push(work, restart(o, wanted.element(i)?)?)?;
        }
        settled(work)
    })
}
fn stop_all(o: L<'_>) -> Result<L<'_>> {
    async_result(o, || {
        o.set(c"shuttingDown", flag(o, true)?)?;
        let ids = o
            .global()?
            .get(c"Set")?
            .construct(&[call(o.get(c"states")?, c"keys", &[])?])?;
        let legacy = legacy_ids(o)?;
        for i in 0..length(legacy)? {
            call(ids, c"add", &[legacy.element(i)?])?;
        }
        if global_record(o)?.truthy()? {
            call(ids, c"add", &[text(o, GLOBAL)?])?;
        }
        let ids = list(ids)?;
        let work = array(o)?;
        for i in 0..length(ids)? {
            let id = ids.element(i)?;
            if id.truthy()? {
                push(work, stop(o, id)?)?;
            }
        }
        then(settled(work)?, o, |o, _| undef(o))
    })
}
fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let options = default_object(a[0])?;
    let o = fields(
        p,
        &[
            ("ports", root(p)?),
            ("states", map(p)?),
            ("shuttingDown", flag(p, false)?),
            ("lifecycleChain", resolved(undef(p)?)?),
        ],
    )?;
    for (key, default) in [
        (c"records", undef(p)?),
        (c"directories", undef(p)?),
        (c"installer", undef(p)?),
        (c"getConfig", undef(p)?),
        (c"getBaseUrl", undef(p)?),
        (c"acpAgentPath", undef(p)?),
        (c"frontendPromptDir", root(p)?.get(c"frontendPromptDir")?),
        (c"spawnImpl", root(p)?.get(c"spawn")?),
        (c"fetchImpl", root(p)?.get(c"outboundFetch")?),
        (c"childProxyEnv", root(p)?.get(c"getChildProxyEnv")?),
        (c"now", function(p, "now", 0, 0, |p, _| date_now(p))?),
        (c"log", p.global()?.get(c"console")?),
        (c"healthIntervalMs", num(p, 15000.)?),
        (c"startTimeoutMs", num(p, 45000.)?),
    ] {
        o.set(key, with_default(options.get(key)?, default)?)?;
    }
    for (key, message) in [
        (c"records", "qwen supervisor requires records Map"),
        (c"directories", "qwen supervisor requires directories Map"),
    ] {
        if !o.get(key)?.instance_of(p.global()?.get(c"Map")?)? {
            return Err(p.type_error(message));
        }
    }
    let installer = o.get(c"installer")?;
    if !installer.truthy()? || !callable(installer.get(c"resolveInstalled")?)? {
        return Err(p.type_error("qwen supervisor requires installer"));
    }
    for (key, message) in [
        (c"getConfig", "qwen supervisor requires getConfig"),
        (c"getBaseUrl", "qwen supervisor requires getBaseUrl"),
    ] {
        if !callable(o.get(key)?)? {
            return Err(p.type_error(message));
        }
    }
    if !call(
        root(p)?.get(c"path")?,
        c"isAbsolute",
        &[or(o.get(c"acpAgentPath")?, text(p, "")?)?],
    )?
    .truthy()?
    {
        return Err(p.type_error("qwen supervisor requires absolute acpAgentPath"));
    }
    let api = fields(o, &[("globalKey", text(o, GLOBAL)?)])?;
    api.spread_from(defaulted_methods(
        o,
        &[
            ("hasGlobalGateway", 0, 0, |o, _| {
                flag(o, global_record(o)?.truthy()?)
            }),
            ("reconcile", 1, 2, |o, a| reconcile(o, a[0], a[1])),
            ("reconcileAll", 0, 1, |o, a| reconcile_all(o, a[0])),
            ("reconcileGlobal", 0, 1, |o, a| {
                reconcile(o, text(o, GLOBAL)?, a[0])
            }),
            ("restart", 1, 1, |o, a| restart(o, a[0])),
            ("restartAll", 0, 0, |o, _| restart_all(o)),
            ("restartGlobal", 0, 0, |o, _| restart(o, text(o, GLOBAL)?)),
            ("start", 1, 1, |o, a| start(o, a[0])),
            ("startGlobal", 0, 0, |o, _| start(o, text(o, GLOBAL)?)),
            ("status", 1, 1, |o, a| status(o, a[0])),
            ("statusGlobal", 0, 0, |o, _| status(o, text(o, GLOBAL)?)),
            ("stop", 1, 1, |o, a| stop(o, a[0])),
            ("stopGlobal", 0, 0, |o, _| stop(o, text(o, GLOBAL)?)),
            ("stopAll", 0, 0, |o, _| stop_all(o)),
        ],
    )?)?;
    call(o.global()?.get(c"Object")?, c"freeze", &[api])
}
#[napi]
pub fn qwen_audio_supervisor_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let ctx = fields(p, &[("ports", p)])?;
    let api = defaulted_methods(
        ctx,
        &[
            ("createQwenAudioSupervisor", 0, 1, create),
            ("fleetRuntimeKey", 1, 1, |p, a| runtime_key(p, a[0])),
            ("portAvailable", 1, 2, available),
            ("preferredPort", 1, 3, preferred),
            ("publicError", 1, 1, |p, a| public_error(p, a[0])),
            ("redactLogLine", 1, 2, redact),
        ],
    )?;
    api.set(c"GLOBAL_KEY", text(p, GLOBAL)?)?;
    for (k, v) in [
        (c"HEALTH_INTERVAL_MS", 15000.),
        (c"MAX_RESTARTS_PER_WINDOW", 5.),
        (c"RESTART_WINDOW_MS", WINDOW),
        (c"START_TIMEOUT_MS", 45000.),
    ] {
        api.set(k, num(p, v)?)?;
    }
    Ok(api.raw())
}
