//! Supervisor and compatibility launch lifecycle. This module never launches on import.
use crate::event_push_ports::util::*;
use crate::lifecycle_support::{preflight, quote, report};
use napi_derive::napi;
const EXEC: &str =
    "if [ -x ./multicc ]; then exec ./multicc restart; else exec /bin/bash ./multicc restart; fi";
fn join_path<'a>(p: L<'a>, parts: &[L<'a>]) -> Result<L<'a>> {
    call(p.get(c"path")?, c"join", parts)
}
fn failure<'a>(p: L<'a>, message: &str, code: &str) -> Result<L<'a>> {
    let e = error_value(p, message)?;
    e.set(c"code", text(p, code)?)?;
    Err(e.throw_error())
}
fn is_executable_file(fs: L<'_>, file: L<'_>) -> Result<bool> {
    let mode = fs.get(c"constants")?.get(c"X_OK")?;
    Ok(fs
        .catch(|| call(fs, c"accessSync", &[file, mode]))?
        .is_some())
}
fn resolve_restart_binaries<'a>(p: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let fs = p.get(c"fs")?;
    let path = p.get(c"path")?;
    let process = p.get(c"process")?;
    let addon = options.get(c"addon")?;
    let root = options.get(c"rootDir")?;
    let data = options.get(c"dataDir")?;
    let mode = options.get(c"mode")?;
    let platform = {
        let value = options.get(c"platform")?;
        if value.undefined()? {
            process.get(c"platform")?
        } else {
            value
        }
    };
    let arch = {
        let value = options.get(c"arch")?;
        if value.undefined()? {
            process.get(c"arch")?
        } else {
            value
        }
    };
    let windows = eq(platform, "win32")?;
    let supervisor = text(
        p,
        if windows {
            "restart-supervisor.exe"
        } else {
            "restart-supervisor"
        },
    )?;
    let gateway = text(
        p,
        if windows {
            "multicc-gateway.exe"
        } else {
            "multicc-gateway"
        },
    )?;
    let dir = call(path, c"dirname", &[call(path, c"resolve", &[addon])?])?;
    let primary_binary = join_path(p, &[dir, supervisor])?;
    let primary_gateway = join_path(p, &[dir, gateway])?;
    if is_executable_file(fs, primary_binary)? {
        return fields(
            p,
            &[("binary", primary_binary), ("gateway", primary_gateway)],
        );
    }
    if eq(mode, "source")? || eq(mode, "background")? {
        let target = cat(p, &[platform, text(p, "-")?, arch])?;
        let first_base = join_path(p, &[root, text(p, "data")?, text(p, "rust-source")?])?;
        let second_base = join_path(p, &[data, text(p, "rust-source")?])?;
        let bases: &[L<'a>] = if first_base.equals(second_base)? {
            &[first_base]
        } else {
            &[first_base, second_base]
        };
        let mut best: Option<(L<'a>, L<'a>, bool, f64)> = None;
        for base in bases {
            let entries = p.catch(|| {
                call(
                    fs,
                    c"readdirSync",
                    &[*base, fields(p, &[("withFileTypes", flag(p, true)?)])?],
                )
            })?;
            let Some(entries) = entries else { continue };
            for index in 0..length(entries)? {
                let entry = entries.element(index)?;
                if !call(entry, c"isDirectory", &[])?.truthy()? {
                    continue;
                }
                let candidate = join_path(p, &[*base, entry.get(c"name")?, target])?;
                let binary = join_path(p, &[candidate, supervisor])?;
                if !is_executable_file(fs, binary)? {
                    continue;
                }
                let gateway_path = join_path(p, &[candidate, gateway])?;
                let has_gateway = is_executable_file(fs, gateway_path)?;
                let mtime = fs
                    .catch(|| call(fs, c"statSync", &[binary])?.get(c"mtimeMs")?.number())?
                    .unwrap_or(0.);
                let better = match best {
                    None => true,
                    Some((_, _, best_gateway, best_mtime)) => {
                        if has_gateway != best_gateway {
                            has_gateway
                        } else {
                            mtime > best_mtime
                        }
                    }
                };
                if better {
                    best = Some((binary, gateway_path, has_gateway, mtime));
                }
            }
        }
        if let Some((binary, gateway_path, _, _)) = best {
            return fields(p, &[("binary", binary), ("gateway", gateway_path)]);
        }
        let release = join_path(
            p,
            &[
                root,
                text(p, "native")?,
                text(p, "target")?,
                text(p, "release")?,
            ],
        )?;
        let release_binary = join_path(p, &[release, supervisor])?;
        if is_executable_file(fs, release_binary)? {
            return fields(
                p,
                &[
                    ("binary", release_binary),
                    ("gateway", join_path(p, &[release, gateway])?),
                ],
            );
        }
    }
    call(
        fs,
        c"accessSync",
        &[primary_binary, fs.get(c"constants")?.get(c"X_OK")?],
    )?;
    fields(
        p,
        &[("binary", primary_binary), ("gateway", primary_gateway)],
    )
}
fn write_script<'a>(p: L<'a>, root: L<'a>, fs: L<'a>) -> Result<L<'a>> {
    let fs = with_default(fs, p.get(c"fs")?)?;
    let logs = join_path(p, &[root, text(p, "logs")?])?;
    call(
        fs,
        c"mkdirSync",
        &[logs, fields(p, &[("recursive", flag(p, true)?)])?],
    )?;
    let dir = call(
        fs,
        c"mkdtempSync",
        &[join_path(p, &[logs, text(p, "restart-")?])?],
    )?;
    call(fs, c"chmodSync", &[dir, num(p, 448.)?])?;
    let script = join_path(p, &[dir, text(p, "restart.sh")?])?;
    let body = cat(
        p,
        &[
            text(p, "#!/bin/sh\ntrap '' HUP\n/bin/sleep 2\ncd ")?,
            quote(root)?,
            text(p, " || exit 1\n")?,
            text(p, EXEC)?,
            text(p, "\n")?,
        ],
    )?;
    call(
        fs,
        c"writeFileSync",
        &[script, body, fields(p, &[("mode", num(p, 448.)?)])?],
    )?;
    fields(
        p,
        &[
            ("scriptPath", script),
            ("logPath", join_path(p, &[dir, text(p, "restart.log")?])?),
        ],
    )
}
fn detached<'a>(p: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let options = with_default(options, obj(p)?)?;
    let spawn = options.get(c"spawn")?;
    let root = options.get(c"rootDir")?;
    let env = with_default(options.get(c"env")?, p.get(c"process")?.get(c"env")?)?;
    let logger = with_default(options.get(c"log")?, p.global()?.get(c"console")?)?;
    let on_failure = with_default(
        options.get(c"onFailure")?,
        function(p, "", 0, 0, |p, _| undef(p))?,
    )?;
    let fs = options.get(c"fsImpl")?;
    let path = options.get(c"pathImpl")?;
    if !callable(spawn)? {
        return Err(p.type_error("restart scheduler requires spawn"));
    }
    if !root.truthy()? {
        return Err(p.type_error("restart scheduler requires rootDir"));
    }
    if !callable(on_failure)? {
        return Err(p.type_error("restart scheduler requires onFailure function"));
    }
    preflight(
        p,
        fields(p, &[("rootDir", root), ("fsImpl", fs), ("pathImpl", path)])?,
        false,
    )?;
    let files = or(fs, p.get(c"fs")?)?;
    let paths = write_script(p, root, files)?;
    let output = call(
        files,
        c"openSync",
        &[paths.get(c"logPath")?, text(p, "a")?, num(p, 384.)?],
    )?;
    let child = (|| {
        spawn.call_plain(&[
            text(p, "/bin/sh")?,
            array_of(p, &[paths.get(c"scriptPath")?])?,
            fields(
                p,
                &[
                    ("cwd", root),
                    ("detached", flag(p, true)?),
                    ("stdio", array_of(p, &[text(p, "ignore")?, output, output])?),
                    (
                        "env",
                        copy(
                            env,
                            &[("MULTICC_NODE", p.get(c"process")?.get(c"execPath")?)],
                        )?,
                    ),
                ],
            )?,
        ])
    })();
    let caught = match child {
        Ok(v) => Ok(v),
        Err(e) => Err(caught_value(p, e)?),
    };
    call(files, c"closeSync", &[output])?;
    let child = caught.map_err(|e| e.throw_error())?;
    if !child.truthy()? || !callable(child.get(c"once")?)? || !callable(child.get(c"unref")?)? {
        return Err(p.type_error("restart scheduler received an invalid child process"));
    }
    let ctx = fields(p, &[("log", logger), ("onFailure", on_failure)])?;
    call(
        child,
        c"once",
        &[
            text(p, "error")?,
            function(ctx, "", 1, 1, |ctx, a| {
                report(ctx, "RESTART_CHILD_ERROR", a[0], false)
            })?,
        ],
    )?;
    call(
        child,
        c"once",
        &[
            text(p, "exit")?,
            function(ctx, "", 2, 2, |ctx, a| {
                if a[0].equals(num(ctx, 0.)?)? {
                    return undef(ctx);
                }
                let detail = if a[0].nullish()? {
                    cat(
                        ctx,
                        &[text(ctx, "signal ")?, or(a[1], text(ctx, "unknown")?)?],
                    )?
                } else {
                    cat(ctx, &[text(ctx, "exit ")?, a[0]])?
                };
                let e = ctx.global()?.get(c"Error")?.construct(&[cat(
                    ctx,
                    &[text(ctx, "restart manager terminated with ")?, detail],
                )?])?;
                e.set(c"code", text(ctx, "RESTART_CHILD_EXIT")?)?;
                e.set(c"exitCode", a[0])?;
                e.set(c"signal", or(a[1], null(ctx)?)?)?;
                report(ctx, "RESTART_CHILD_EXIT", e, false)
            })?,
        ],
    )?;
    call(child, c"unref", &[])?;
    call(
        logger,
        c"log",
        &[text(
            p,
            "[multicc] /api/restart: detached graceful restart scheduled",
        )?],
    )?;
    Ok(child)
}
fn handshake<'a>(ctx: L<'a>, error: L<'a>) -> Result<L<'a>> {
    if ctx.get(c"settled")?.truthy()? {
        return undef(ctx);
    }
    ctx.set(c"settled", flag(ctx, true)?)?;
    ctx.global()?
        .get(c"clearTimeout")?
        .call_plain(&[ctx.get(c"timer")?])?;
    let child = ctx.get(c"child")?;
    if error.truthy()? {
        ctx.catch(|| call(child, c"kill", &[]))?;
        ctx.catch(|| {
            let fs = ctx.get(c"fs")?;
            let file = ctx.get(c"generationFile")?;
            if call(fs, c"readFileSync", &[file, text(ctx, "utf8")?])?
                .equals(ctx.get(c"generation")?)?
            {
                call(fs, c"unlinkSync", &[file])?;
            }
            undef(ctx)
        })?;
        return ctx.get(c"reject")?.call_plain(&[error]);
    }
    call(child.get(c"stdout")?, c"destroy", &[])?;
    call(child, c"unref", &[])?;
    ctx.get(c"resolve")?.call_plain(&[fields(
        ctx,
        &[
            ("mode", ctx.get(c"mode")?),
            ("logPath", ctx.get(c"logPath")?),
            ("generation", ctx.get(c"generation")?),
            ("supervisorPid", child.get(c"pid")?),
        ],
    )?])
}
fn schedule<'a>(p: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let spawn = options.get(c"spawn")?;
    let root = options.get(c"rootDir")?;
    let data = options.get(c"dataDir")?;
    let port = options.get(c"port")?;
    let target = with_default(options.get(c"targetPort")?, port)?;
    let host = with_default(options.get(c"host")?, text(p, "127.0.0.1")?)?;
    let proc = p.get(c"process")?;
    let env = with_default(options.get(c"env")?, proc.get(c"env")?)?;
    let addon = env.get(c"MULTICC_RUST_ADDON")?;
    let addon = if addon.truthy()? {
        addon
    } else {
        let prebuilt = env.get(c"MULTICC_RUST_PREBUILT_DIR")?;
        let prebuilt = if prebuilt.truthy()? {
            prebuilt
        } else {
            join_path(p, &[root, text(p, "native")?, text(p, "prebuilt")?])?
        };
        join_path(
            p,
            &[
                prebuilt,
                cat(
                    p,
                    &[proc.get(c"platform")?, text(p, "-")?, proc.get(c"arch")?],
                )?,
                text(p, "multicc_core.node")?,
            ],
        )?
    };
    let old = num(p, env.get(c"MULTICC_GATEWAY_PID")?.explicit_number()?)?;
    if !addon.truthy()?
        || !eq(env.get(c"MULTICC_GATEWAY_CHILD")?, "1")?
        || !old.equals(proc.get(c"ppid")?)?
        || !integer(port)?
        || port.number()? < 1.
        || port.number()? > 65535.
    {
        return failure(
            p,
            "restart requires a verified gateway parent",
            "RESTART_GATEWAY_INVALID",
        );
    }
    if host.kind()? != sys::ValueType::napi_string || !host.truthy()? || length(host)? > 253 {
        return failure(
            p,
            "restart bind address is invalid",
            "RESTART_BIND_UNSUPPORTED",
        );
    }
    let path = p.get(c"path")?;
    let fs = p.get(c"fs")?;
    let dir = call(path, c"dirname", &[call(path, c"resolve", &[addon])?])?;
    let windows = eq(proc.get(c"platform")?, "win32")?;
    let binary = join_path(
        p,
        &[
            dir,
            text(
                p,
                if windows {
                    "restart-supervisor.exe"
                } else {
                    "restart-supervisor"
                },
            )?,
        ],
    )?;
    let gateway = join_path(
        p,
        &[
            dir,
            text(
                p,
                if windows {
                    "multicc-gateway.exe"
                } else {
                    "multicc-gateway"
                },
            )?,
        ],
    )?;
    call(
        fs,
        c"accessSync",
        &[binary, fs.get(c"constants")?.get(c"X_OK")?],
    )?;
    let mode = if eq(env.get(c"MULTICC_DESKTOP")?, "1")? {
        if eq(env.get(c"MULTICC_DESKTOP_SHELL")?, "1")? {
            "desktop"
        } else {
            "standalone"
        }
    } else if eq(env.get(c"MULTICC_SOURCE_FOREGROUND")?, "1")? {
        "source"
    } else {
        "background"
    };
    let generation = call(
        call(p.get(c"crypto")?, c"randomBytes", &[num(p, 24.)?])?,
        c"toString",
        &[text(p, "hex")?],
    )?;
    let logs = join_path(p, &[data, text(p, "logs")?])?;
    call(
        fs,
        c"mkdirSync",
        &[logs, fields(p, &[("recursive", flag(p, true)?)])?],
    )?;
    let log_path = join_path(p, &[logs, text(p, "restart-supervisor.log")?])?;
    if !target.equals(port)? && mode != "standalone" {
        return failure(
            p,
            "port changes require the standalone launcher",
            "RESTART_PORT_UNSUPPORTED",
        );
    }
    let generation_file = join_path(p, &[data, text(p, ".restart-generation")?])?;
    let config = fields(
        p,
        &[
            ("mode", text(p, mode)?),
            ("old_pid", old),
            ("port", target),
            ("current_port", port),
            ("probe_host", host),
            ("verify_initial", flag(p, true)?),
            ("generation", generation),
            ("generation_file", generation_file),
            (
                "lock_file",
                join_path(p, &[data, text(p, ".restart-supervisor.lock")?])?,
            ),
            (
                "port_file",
                join_path(p, &[data, text(p, ".restart-port")?])?,
            ),
            ("cwd", root),
            ("gateway", gateway),
            ("node", proc.get(c"execPath")?),
            ("log_path", log_path),
            (
                "source_launcher",
                if ["background", "source"].contains(&mode) {
                    join_path(
                        p,
                        &[root, text(p, "scripts")?, text(p, "start-gateway.js")?],
                    )?
                } else {
                    null(p)?
                },
            ),
        ],
    )?;
    if eq(env.get(c"NODE_ENV")?, "test")?
        && env.get(c"MULTICC_RESTART_TEST_TIMEOUT_MS")?.truthy()?
    {
        let timeout = num(
            p,
            env.get(c"MULTICC_RESTART_TEST_TIMEOUT_MS")?
                .explicit_number()?,
        )?;
        if integer(timeout)? && timeout.number()? >= 100. && timeout.number()? <= 30000. {
            config.set(c"old_timeout_ms", timeout)?;
            config.set(c"ready_timeout_ms", timeout)?;
        }
    }
    let output = call(fs, c"openSync", &[log_path, text(p, "a")?, num(p, 384.)?])?;
    let child = (|| {
        spawn.call_plain(&[
            binary,
            array(p)?,
            fields(
                p,
                &[
                    ("detached", flag(p, true)?),
                    ("cwd", root),
                    ("windowsHide", flag(p, true)?),
                    (
                        "stdio",
                        array_of(p, &[text(p, "ignore")?, text(p, "pipe")?, output])?,
                    ),
                    (
                        "env",
                        copy(env, &[("MULTICC_RESTART_CONFIG", stringify(config)?)])?,
                    ),
                ],
            )?,
        ])
    })();
    let child = match child {
        Ok(v) => Ok(v),
        Err(e) => Err(caught_value(p, e)?),
    };
    call(fs, c"closeSync", &[output])?;
    let child = child.map_err(|e| e.throw_error())?;
    let ctx = fields(
        p,
        &[
            ("child", child),
            ("fs", fs),
            ("generation", generation),
            ("generationFile", generation_file),
            ("mode", text(p, mode)?),
            ("logPath", log_path),
            ("message", text(p, "")?),
        ],
    )?;
    let executor = function(ctx, "", 2, 2, |ctx, a| {
        ctx.set(c"resolve", a[0])?;
        ctx.set(c"reject", a[1])?;
        ctx.set(
            c"timer",
            ctx.global()?.get(c"setTimeout")?.call_plain(&[
                function(ctx, "", 0, 0, |ctx, _| {
                    handshake(
                        ctx,
                        error_value(ctx, "restart supervisor handshake timed out")?,
                    )
                })?,
                num(ctx, 10000.)?,
            ])?,
        )?;
        let child = ctx.get(c"child")?;
        call(
            child.get(c"stdout")?,
            c"on",
            &[
                text(ctx, "data")?,
                function(ctx, "", 1, 1, |ctx, a| {
                    let msg = cat(ctx, &[ctx.get(c"message")?, call(a[0], c"toString", &[])?])?;
                    ctx.set(c"message", msg)?;
                    if contains(msg, text(ctx, "\n")?)? {
                        let ok = eq(call(msg, c"trim", &[])?, "READY")?;
                        handshake(
                            ctx,
                            if ok {
                                null(ctx)?
                            } else {
                                error_value(ctx, "invalid restart supervisor handshake")?
                            },
                        )?;
                    }
                    if length(msg)? > 256 {
                        handshake(
                            ctx,
                            error_value(ctx, "invalid restart supervisor handshake")?,
                        )?;
                    }
                    undef(ctx)
                })?,
            ],
        )?;
        call(
            child,
            c"once",
            &[
                text(ctx, "error")?,
                function(ctx, "", 1, 1, |ctx, a| handshake(ctx, a[0]))?,
            ],
        )?;
        call(
            child,
            c"once",
            &[
                text(ctx, "exit")?,
                function(ctx, "", 1, 1, |ctx, a| {
                    handshake(
                        ctx,
                        ctx.global()?.get(c"Error")?.construct(&[cat(
                            ctx,
                            &[
                                text(ctx, "restart supervisor exited before handshake: ")?,
                                a[0],
                            ],
                        )?])?,
                    )
                })?,
            ],
        )?;
        undef(ctx)
    })?;
    p.global()?.get(c"Promise")?.construct(&[executor])
}
fn request_finish<'a>(ctx: L<'a>, status: L<'a>) -> Result<L<'a>> {
    if !ctx.get(c"settled")?.truthy()? {
        ctx.set(c"settled", flag(ctx, true)?)?;
        ctx.global()?
            .get(c"clearTimeout")?
            .call_plain(&[ctx.get(c"timer")?])?;
        ctx.get(c"resolve")?.call_plain(&[status])?;
    }
    undef(ctx)
}
fn unavailable<'a>(ctx: L<'a>, error: L<'a>) -> Result<L<'a>> {
    call(
        ctx.get(c"ports")?.get(c"process")?.get(c"stderr")?,
        c"write",
        &[cat(
            ctx,
            &[
                text(ctx, "restart supervisor unavailable: ")?,
                error.get(c"message")?,
                text(ctx, "\n")?,
            ],
        )?],
    )?;
    request_finish(ctx, num(ctx, 1.)?)
}
fn request<'a>(p: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let binary = options.get(c"binary")?;
    let origin = options.get(c"origin")?;
    let expected = options.get(c"expectedPids")?;
    let port = options.get(c"port")?;
    let token = with_default(options.get(c"token")?, text(p, "")?)?;
    let spawn = with_default(options.get(c"spawn")?, p.get(c"spawn")?)?;
    let ctx = fields(
        p,
        &[
            ("ports", p),
            ("binary", binary),
            ("origin", origin),
            ("expected", expected),
            ("port", port),
            ("token", token),
            ("spawn", spawn),
        ],
    )?;
    let executor = function(ctx, "", 1, 1, |ctx, a| {
        ctx.set(c"resolve", a[0])?;
        let child = ctx.get(c"spawn")?.call_plain(&[
            ctx.get(c"binary")?,
            strings(ctx, &["--request"])?,
            fields(
                ctx,
                &[
                    ("stdio", strings(ctx, &["pipe", "inherit", "inherit"])?),
                    ("windowsHide", flag(ctx, true)?),
                ],
            )?,
        ]);
        let child = match child {
            Ok(v) => v,
            Err(e) => return unavailable(ctx, caught_value(ctx, e)?),
        };
        ctx.set(c"child", child)?;
        ctx.set(
            c"timer",
            ctx.global()?.get(c"setTimeout")?.call_plain(&[
                function(ctx, "", 0, 0, |ctx, _| {
                    ctx.catch(|| call(ctx.get(c"child")?, c"kill", &[]))?;
                    request_finish(ctx, num(ctx, 1.)?)
                })?,
                num(ctx, 740000.)?,
            ])?,
        )?;
        call(
            child,
            c"once",
            &[
                text(ctx, "error")?,
                function(ctx, "", 1, 1, |ctx, a| unavailable(ctx, a[0]))?,
            ],
        )?;
        call(
            child,
            c"once",
            &[
                text(ctx, "close")?,
                function(ctx, "", 1, 1, |ctx, a| {
                    request_finish(
                        ctx,
                        if a[0].equals(num(ctx, 0.)?)? {
                            num(ctx, 0.)?
                        } else {
                            or(a[0], num(ctx, 1.)?)?
                        },
                    )
                })?,
            ],
        )?;
        let stdin = child.get(c"stdin")?;
        call(
            stdin,
            c"once",
            &[
                text(ctx, "error")?,
                function(ctx, "", 0, 0, |ctx, _| {
                    ctx.catch(|| call(ctx.get(c"child")?, c"kill", &[]))?;
                    request_finish(ctx, num(ctx, 1.)?)
                })?,
            ],
        )?;
        call(
            stdin,
            c"end",
            &[stringify(fields(
                ctx,
                &[
                    ("origin", ctx.get(c"origin")?),
                    ("expected_pids", ctx.get(c"expected")?),
                    ("port", or(ctx.get(c"port")?, null(ctx)?)?),
                    ("token", ctx.get(c"token")?),
                ],
            )?)?],
        )?;
        undef(ctx)
    })?;
    p.global()?.get(c"Promise")?.construct(&[executor])
}
fn run_cli(p: L<'_>) -> Result<L<'_>> {
    let process = p.get(c"process")?;
    let env = process.get(c"env")?;
    let path = p.get(c"path")?;
    call(path, c"resolve", &[process.get(c"argv")?.element(3)?])?;
    let config = p.get(c"readEnvFile")?.call_plain(&[])?;
    let port = num(
        p,
        or(env.get(c"PORT")?, or(config.get(c"PORT")?, num(p, 3000.)?)?)?.explicit_number()?,
    )?;
    let host = or(
        env.get(c"HOST")?,
        or(config.get(c"HOST")?, text(p, "127.0.0.1")?)?,
    )?;
    let net = p.get(c"net")?;
    let probe = if eq(host, "::")? {
        text(p, "[::1]")?
    } else if eq(host, "0.0.0.0")? {
        text(p, "127.0.0.1")?
    } else if call(net, c"isIP", &[host])?.equals(num(p, 6.)?)? {
        cat(p, &[text(p, "[")?, host, text(p, "]")?])?
    } else if call(net, c"isIP", &[host])?.equals(num(p, 4.)?)?
        || call(regex(p, "^[a-z0-9.-]+$", "i")?, c"test", &[host])?.truthy()?
    {
        host
    } else {
        text(p, "")?
    };
    let expected = array(p)?;
    call(
        string(or(env.get(c"MULTICC_RESTART_PIDS")?, text(p, "")?)?)?,
        c"split",
        &[regex(p, r"\s+", "")?],
    )?
    .for_each(|value| {
        let n = num(p, value.explicit_number()?)?;
        if integer(n)? && n.number()? > 1. {
            push(expected, n)?;
        }
        Ok(())
    })?;
    let addon = env.get(c"MULTICC_RUST_ADDON")?;
    if !addon.truthy()?
        || !probe.truthy()?
        || !integer(port)?
        || port.number()? < 1.
        || port.number()? > 65535.
        || length(expected)? == 0
    {
        call(
            process.get(c"stderr")?,
            c"write",
            &[text(
                p,
                "Cannot verify the running MultiCC instance; restart was not requested.\n",
            )?],
        )?;
        process.set(c"exitCode", num(p, 1.)?)?;
        return undef(p);
    }
    let binary = call(
        path,
        c"join",
        &[
            call(path, c"dirname", &[addon])?,
            text(
                p,
                if eq(process.get(c"platform")?, "win32")? {
                    "restart-supervisor.exe"
                } else {
                    "restart-supervisor"
                },
            )?,
        ],
    )?;
    let result = request(
        p,
        fields(
            p,
            &[
                ("binary", binary),
                (
                    "origin",
                    cat(p, &[text(p, "http://")?, probe, text(p, ":")?, port])?,
                ),
                ("expectedPids", expected),
                (
                    "token",
                    or(
                        env.get(c"ACCESS_TOKEN")?,
                        or(config.get(c"ACCESS_TOKEN")?, text(p, "")?)?,
                    )?,
                ),
            ],
        )?,
    )?;
    then(result, process, |process, a| {
        process.set(c"exitCode", a[0])?;
        undef(process)
    })?;
    undef(p)
}

#[napi]
pub fn server_restart_host_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let out = defaulted_methods(
        p,
        &[
            ("runCliRequest", 0, 0, |p, _| run_cli(p)),
            ("scheduleRustRestart", 1, 1, |p, a| schedule(p, a[0])),
            ("resolveRestartBinaries", 1, 1, |p, a| {
                resolve_restart_binaries(p, a[0])
            }),
            ("requestRustRestart", 1, 1, |p, a| request(p, a[0])),
            ("preflightRestart", 0, 1, |p, a| preflight(p, a[0], false)),
            ("writeRestartScript", 1, 2, |p, a| {
                write_script(p, a[0], a[1])
            }),
            ("scheduleDetachedRestart", 0, 1, |p, a| detached(p, a[0])),
        ],
    )?;
    for (key, value) in [
        (c"BASH_PATH", "/bin/bash"),
        (c"MANAGER_NAME", "multicc"),
        (c"RESTART_EXEC_COMMAND", EXEC),
    ] {
        out.set(key, text(p, value)?)?;
    }
    out.set(
        c"RESTART_SHELL_COMMAND",
        text(p, &format!("sleep 2 && {EXEC}"))?,
    )?;
    out.set(c"RestartPreflightError", p.get(c"RestartPreflightError")?)?;
    Ok(out.raw())
}
