//! Developer tools policy and job lifecycle. Node supplies injectable child
//! processes, streams and timers until those host transports migrate.
use crate::host_api::*;
use napi_derive::napi;
fn d(s: L<'_>) -> Result<L<'_>> {
    s.get(c"deps")
}
fn mac(s: L<'_>) -> Result<bool> {
    d(s)?.get(c"platform")?.is_string("darwin")
}
fn exec<'a>(s: L<'a>, file: L<'a>, args: L<'a>, timeout: f64) -> Result<L<'a>> {
    let o = fields(
        s,
        &[
            ("s", s),
            ("file", file),
            ("args", args),
            ("timeout", num(s, timeout)?),
        ],
    )?;
    s.global()?
        .get(c"Promise")?
        .construct(&[function(o, "execute", 2, 2, |o, a| {
            let cb = function(a[0], "complete", 3, 3, |resolve, a| {
                let stdout = if a[1].truthy()? {
                    string(a[1])?
                } else {
                    text(resolve, "")?
                };
                let stderr = if a[2].truthy()? {
                    string(a[2])?
                } else {
                    text(resolve, "")?
                };
                let code = if a[0].truthy()? {
                    let c = a[0].get(c"code")?;
                    if c.kind()? == sys::ValueType::napi_number {
                        c
                    } else {
                        num(resolve, -1.0)?
                    }
                } else {
                    num(resolve, 0.0)?
                };
                resolve.call_plain(&[fields(
                    resolve,
                    &[
                        ("failed", flag(resolve, a[0].truthy()?)?),
                        ("code", code),
                        ("stdout", call(stdout, c"trim", &[])?),
                        (
                            "text",
                            call(
                                text(
                                    resolve,
                                    &format!("{}{}", fold_string(stdout)?, fold_string(stderr)?),
                                )?,
                                c"trim",
                                &[],
                            )?,
                        ),
                        (
                            "missing",
                            flag(
                                resolve,
                                a[0].truthy()? && a[0].get(c"code")?.is_string("ENOENT")?,
                            )?,
                        ),
                    ],
                )?])
            })?;
            d(o.get(c"s")?)?.get(c"run")?.call_plain(&[
                o.get(c"file")?,
                o.get(c"args")?,
                fields(
                    o,
                    &[
                        ("timeout", o.get(c"timeout")?),
                        ("windowsHide", flag(o, true)?),
                    ],
                )?,
                cb,
            ])?;
            undef(o)
        })?])
}
fn command<'a>(s: L<'a>, file: &str, args: &[&str], timeout: f64) -> Result<L<'a>> {
    let list = array(s)?;
    for a in args {
        call(list, c"push", &[text(s, a)?])?;
    }
    exec(s, text(s, file)?, list, timeout)
}
fn installed(s: L<'_>) -> Result<L<'_>> {
    then(command(s, "xcode-select", &["-p"], 5000.0)?, s, |s, a| {
        flag(s, !a[0].get(c"failed")?.truthy()?)
    })
}
fn version<'a>(s: L<'a>, path: L<'a>) -> Result<L<'a>> {
    let args = array(s)?;
    call(args, c"push", &[text(s, "--version")?])?;
    then(exec(s, path, args, 5000.0)?, s, |s, a| {
        let mut ok = !a[0].get(c"failed")?.truthy()?;
        if d(s)?.get(c"platform")?.is_string("win32")? {
            let re = s
                .global()?
                .get(c"RegExp")?
                .construct(&[text(s, r"^git version \S+")?])?;
            ok = ok && call(re, c"test", &[a[0].get(c"stdout")?])?.truthy()?;
        }
        flag(s, ok)
    })
}
fn resolve_git(s: L<'_>) -> Result<L<'_>> {
    then(
        command(s, "/bin/sh", &["-c", "command -v git"], 5000.0)?,
        s,
        |s, a| {
            let path = if a[0].get(c"failed")?.truthy()? {
                text(s, "")?
            } else {
                call(
                    call(a[0].get(c"stdout")?, c"split", &[text(s, "\n")?])?.get(c"0")?,
                    c"trim",
                    &[],
                )?
            };
            if !path.truthy()? || (mac(s)? && path.is_string("/usr/bin/git")?) {
                return flag(s, false);
            }
            version(s, path)
        },
    )
}
fn git_works(s: L<'_>) -> Result<L<'_>> {
    if d(s)?.get(c"platform")?.is_string("win32")? {
        let refresh = recover(
            async_result(s, || {
                d(s)?
                    .get(c"refreshEnv")?
                    .call_plain(&[fields(s, &[("force", flag(s, true)?)])?])
            })?,
            s,
            |s, _| undef(s),
        )?;
        return then(refresh, s, |s, _| {
            let path = d(s)?.get(c"findGit")?.call_plain(&[])?;
            if path.truthy()? {
                version(s, path)
            } else {
                flag(s, false)
            }
        });
    }
    if mac(s)? {
        then(installed(s)?, s, |s, a| {
            if a[0].truthy()? {
                flag(s, true)
            } else {
                resolve_git(s)
            }
        })
    } else {
        resolve_git(s)
    }
}
fn reply<'a>(s: L<'a>, status: Option<i32>, body: L<'a>) -> Result<L<'a>> {
    send(s.get(c"res")?, status, body)
}
fn ok_status<'a>(s: L<'a>, status: &str) -> Result<L<'a>> {
    fields(s, &[("ok", flag(s, true)?), ("status", text(s, status)?)])
}
fn not_applicable(s: L<'_>, portable: bool) -> Result<L<'_>> {
    reply(
        s,
        Some(400),
        fields(
            s,
            &[
                ("ok", flag(s, false)?),
                ("code", text(s, "NOT_APPLICABLE")?),
                (
                    "error",
                    text(
                        s,
                        if portable {
                            "The portable git is for macOS; install git with your package manager."
                        } else {
                            "Command Line Tools are a macOS concept; install git with your package manager."
                        },
                    )?,
                ),
            ],
        )?,
    )
}
fn status(s: L<'_>) -> Result<L<'_>> {
    then(git_works(s)?, s, |s, a| {
        s.set(c"git", a[0])?;
        then(
            if mac(s)? {
                installed(s)?
            } else {
                flag(s, true)?
            },
            s,
            |s, a| {
                reply(
                    s,
                    None,
                    fields(
                        s,
                        &[
                            ("ok", flag(s, true)?),
                            ("platform", d(s)?.get(c"platform")?),
                            ("applicable", flag(s, mac(s)? && !s.get(c"git")?.truthy()?)?),
                            ("gitWorks", s.get(c"git")?),
                            ("installed", a[0]),
                            (
                                "portableGit",
                                if mac(s)? {
                                    call(d(s)?.get(c"portableGit")?, c"isInstalled", &[])?
                                } else {
                                    flag(s, false)?
                                },
                            ),
                        ],
                    )?,
                )
            },
        )
    })
}
fn install(s: L<'_>) -> Result<L<'_>> {
    if !mac(s)? {
        return not_applicable(s, false);
    }
    then(installed(s)?, s, |s, a| {
        if a[0].truthy()? {
            return reply(s, None, ok_status(s, "already-installed")?);
        }
        then(
            command(s, "xcode-select", &["--install"], 20000.0)?,
            s,
            |s, a| {
                let r = a[0];
                let t = r.get(c"text")?;
                let lower = fold_string(call(t, c"toLowerCase", &[])?)?;
                let status = if !r.get(c"failed")?.truthy()? {
                    call(
                        d(s)?.get(c"log")?,
                        c"log",
                        &[text(
                            s,
                            "[multicc] developer-tools: system install dialog requested",
                        )?],
                    )?;
                    Some("requested")
                } else if lower.contains("already installed") || lower.contains("已安装") {
                    Some("already-installed")
                } else if lower.contains("install requested")
                    || lower.contains("已请求")
                    || lower.contains("software update")
                {
                    Some("already-requested")
                } else {
                    None
                };
                if let Some(status) = status {
                    let b = ok_status(s, status)?;
                    b.set(c"detail", if t.truthy()? { t } else { null(s)? })?;
                    return reply(s, None, b);
                }
                call(
                    d(s)?.get(c"log")?,
                    c"warn",
                    &[text(
                        s,
                        &format!(
                            "[multicc] developer-tools: xcode-select --install failed ({}): {}",
                            fold_string(r.get(c"code")?)?,
                            fold_string(t)?
                        ),
                    )?],
                )?;
                reply(
                    s,
                    Some(500),
                    fields(
                        s,
                        &[
                            ("ok", flag(s, false)?),
                            (
                                "code",
                                text(
                                    s,
                                    if r.get(c"missing")?.truthy()? {
                                        "XCODE_SELECT_MISSING"
                                    } else {
                                        "INSTALL_REQUEST_FAILED"
                                    },
                                )?,
                            ),
                            (
                                "error",
                                if t.truthy()? {
                                    t
                                } else {
                                    text(s, "xcode-select --install failed")?
                                },
                            ),
                            ("command", text(s, "xcode-select --install")?),
                        ],
                    )?,
                )
            },
        )
    })
}
fn view(s: L<'_>) -> Result<L<'_>> {
    let j = s.get(c"owner")?.get(c"job")?;
    fields(
        s,
        &[
            ("ok", flag(s, true)?),
            (
                "state",
                if j.truthy()? {
                    j.get(c"state")?
                } else {
                    text(s, "idle")?
                },
            ),
            (
                "error",
                if j.truthy()? && j.get(c"error")?.truthy()? {
                    j.get(c"error")?
                } else {
                    null(s)?
                },
            ),
            (
                "logTail",
                if j.truthy()? {
                    call(j.get(c"log")?, c"slice", &[num(s, -4000.0)?])?
                } else {
                    text(s, "")?
                },
            ),
        ],
    )
}
fn finish<'a>(j: L<'a>, error: L<'a>) -> Result<L<'a>> {
    if !j.get(c"state")?.is_string("running")? {
        return undef(j);
    }
    let deps = j.get(c"deps")?;
    if error.truthy()? {
        j.set(c"state", text(j, "failed")?)?;
        j.set(c"error", error)?;
        call(
            deps.get(c"log")?,
            c"warn",
            &[text(
                j,
                &format!(
                    "[multicc] developer-tools: portable git install failed: {}",
                    fold_string(error)?
                ),
            )?],
        )?;
    } else {
        call(deps.get(c"portableGit")?, c"addToPath", &[])?;
        j.set(c"state", text(j, "done")?)?;
        call(
            deps.get(c"log")?,
            c"log",
            &[text(
                j,
                "[multicc] developer-tools: portable git installed",
            )?],
        )?;
    }
    undef(j)
}
fn start_job(s: L<'_>) -> Result<L<'_>> {
    let j = fields(
        s,
        &[
            ("state", text(s, "running")?),
            ("log", text(s, "")?),
            ("error", null(s)?),
            ("deps", d(s)?),
            ("ports", s.get(c"ports")?),
        ],
    )?;
    s.get(c"owner")?.set(c"job", j)?;
    let work = async_result(j, || {
        then(d(s)?.get(c"childEnv")?.call_plain(&[])?, j, |j, a| {
            let deps = j.get(c"deps")?;
            let p = j.get(c"ports")?;
            let args = array(j)?;
            call(
                args,
                c"push",
                &[call(deps.get(c"portableGit")?, c"installScriptPath", &[])?],
            )?;
            let stdio = array(j)?;
            for v in ["ignore", "pipe", "pipe"] {
                call(stdio, c"push", &[text(j, v)?])?;
            }
            let child = deps.get(c"spawnProcess")?.call_plain(&[
                text(j, "/bin/sh")?,
                args,
                fields(j, &[("env", a[0]), ("stdio", stdio)])?,
            ])?;
            j.set(c"child", child)?;
            let timer = p.get(c"setTimeout")?.call_plain(&[
                function(j, "timeout", 0, 0, |j, _| {
                    call(j.get(c"child")?, c"kill", &[text(j, "SIGKILL")?])?;
                    finish(j, text(j, "timed out")?)
                })?,
                num(j, 900000.0)?,
            ])?;
            j.set(c"timer", timer)?;
            if callable(timer.get(c"unref")?)? {
                call(timer, c"unref", &[])?;
            }
            for key in [c"stdout", c"stderr"] {
                let stream = child.get(key)?;
                if !stream.nullish()? {
                    call(
                        stream,
                        c"on",
                        &[
                            text(j, "data")?,
                            function(j, "append", 1, 1, |j, a| {
                                let joined = call(j.get(c"log")?, c"concat", &[string(a[0])?])?;
                                j.set(c"log", call(joined, c"slice", &[num(j, -16000.0)?])?)?;
                                undef(j)
                            })?,
                        ],
                    )?;
                }
            }
            call(
                child,
                c"on",
                &[
                    text(j, "error")?,
                    function(j, "error", 1, 1, |j, a| {
                        j.get(c"ports")?
                            .get(c"clearTimeout")?
                            .call_plain(&[j.get(c"timer")?])?;
                        finish(j, a[0].get(c"message")?)
                    })?,
                ],
            )?;
            call(
                child,
                c"on",
                &[
                    text(j, "close")?,
                    function(j, "close", 1, 1, |j, a| {
                        j.get(c"ports")?
                            .get(c"clearTimeout")?
                            .call_plain(&[j.get(c"timer")?])?;
                        let error = if a[0].equals(num(j, 0.0)?)? {
                            null(j)?
                        } else {
                            let lines = call(
                                call(j.get(c"log")?, c"trim", &[])?,
                                c"split",
                                &[text(j, "\n")?],
                            )?;
                            let last = call(lines, c"pop", &[])?;
                            if last.truthy()? {
                                last
                            } else {
                                text(j, &format!("exit {}", fold_string(a[0])?))?
                            }
                        };
                        finish(j, error)
                    })?,
                ],
            )?;
            undef(j)
        })
    })?;
    then(
        recover(work, j, |j, a| finish(j, a[0].get(c"message")?))?,
        s,
        |s, _| {
            let b = view(s)?;
            b.set(c"status", text(s, "started")?)?;
            reply(s, Some(202), b)
        },
    )
}
fn install_git(s: L<'_>) -> Result<L<'_>> {
    if !mac(s)? {
        return not_applicable(s, true);
    }
    let j = s.get(c"owner")?.get(c"job")?;
    if j.truthy()? && j.get(c"state")?.is_string("running")? {
        let b = view(s)?;
        b.set(c"status", text(s, "running")?)?;
        return reply(s, None, b);
    }
    if call(d(s)?.get(c"portableGit")?, c"isInstalled", &[])?.truthy()? {
        return then(git_works(s)?, s, |s, a| {
            if a[0].truthy()? {
                call(d(s)?.get(c"portableGit")?, c"addToPath", &[])?;
                let b = ok_status(s, "already-installed")?;
                b.set(c"state", text(s, "done")?)?;
                reply(s, None, b)
            } else {
                start_job(s)
            }
        });
    }
    start_job(s)
}
#[napi]
pub fn developer_tools_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(defaulted_methods(
        p,
        &[("createDeveloperToolsRoutes", 0, 1, |p, a| {
            let options = default_object(a[0])?;
            let deps = fields(p, &[])?;
            for key in [
                c"platform",
                c"run",
                c"log",
                c"spawnProcess",
                c"portableGit",
                c"childEnv",
                c"refreshEnv",
                c"findGit",
            ] {
                deps.set(key, with_default(options.get(key)?, p.get(key)?)?)?;
            }
            // findGit's default captures the selected platform, just like the old closure.
            if deps.get(c"findGit")?.undefined()? {
                deps.set(
                    c"findGit",
                    function(
                        fields(p, &[("ports", p), ("deps", deps)])?,
                        "findGit",
                        0,
                        0,
                        |s, _| {
                            s.get(c"ports")?.get(c"findExecutable")?.call_plain(&[
                                text(s, "git")?,
                                fields(
                                    s,
                                    &[(
                                        "isWindows",
                                        flag(s, d(s)?.get(c"platform")?.is_string("win32")?)?,
                                    )],
                                )?,
                            ])
                        },
                    )?,
                )?;
            }
            let o = fields(p, &[("ports", p), ("deps", deps), ("job", null(p)?)])?;
            let api = fields(p, &[])?;
            for (name, action) in [
                (
                    "statusHandler",
                    status as for<'a> fn(L<'a>) -> Result<L<'a>>,
                ),
                ("installHandler", install),
                ("installGitHandler", install_git),
            ] {
                api.define_key(
                    text(o, name)?,
                    function(o, name, 2, 2, move |o, a| {
                        let state = fields(
                            o,
                            &[
                                ("owner", o),
                                ("ports", o.get(c"ports")?),
                                ("deps", d(o)?),
                                ("res", a[1]),
                            ],
                        )?;
                        async_result(state, || action(state))
                    })?,
                )?;
            }
            api.set(
                c"installGitStatusHandler",
                function(o, "installGitStatusHandler", 2, 2, |o, a| {
                    let s = fields(o, &[("owner", o)])?;
                    send(a[1], None, view(s)?)
                })?,
            )?;
            let mount = function(api, "mountRoutes", 1, 1, |api, a| {
                for (method, path, key) in [
                    (c"get", "/api/system/developer-tools", c"statusHandler"),
                    (
                        c"post",
                        "/api/system/developer-tools/install",
                        c"installHandler",
                    ),
                    (
                        c"get",
                        "/api/system/developer-tools/install-git",
                        c"installGitStatusHandler",
                    ),
                    (
                        c"post",
                        "/api/system/developer-tools/install-git",
                        c"installGitHandler",
                    ),
                ] {
                    call(a[0], method, &[text(api, path)?, api.get(key)?])?;
                }
                undef(api)
            })?;
            let exports = fields(p, &[("mountRoutes", mount)])?;
            exports.spread_from(api)?;
            Ok(exports)
        })],
    )?
    .raw())
}
