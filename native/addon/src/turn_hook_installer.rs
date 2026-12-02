//! Stable terminal hooks and bounded Codex trust RPC. No implicit trust grants.
use crate::host_api::*;
use napi_derive::napi;
const WORKER_PATH_FILE: &str = "multicc-turn-hook.gateway";
const WRAPPER: &str = concat!(
    "#!/bin/sh\n# multicc terminal turn hook\n",
    "[ -n \"$MULTICC_TURN_HOOK_SPOOL\" ] || exit 0\n",
    "dir=$(dirname \"$0\")\n",
    "worker=$(cat \"$dir/multicc-turn-hook.gateway\" 2>/dev/null)\n",
    "if [ -x \"$worker\" ]; then exec \"$worker\" turn-hook 2>/dev/null; fi\n",
    "[ -r \"$dir/multicc-turn-hook.js\" ] || exit 0\n",
    "exec \"${MULTICC_TURN_HOOK_NODE:-node}\" \"$dir/multicc-turn-hook.js\" 2>/dev/null || exit 0\n",
);
const CLAUDE: &[(&str, Option<&str>)] = &[
    ("SessionStart", None),
    ("UserPromptSubmit", None),
    ("PreToolUse", Some("AskUserQuestion|ExitPlanMode")),
    ("PostToolUse", None),
    ("Notification", Some("permission_prompt|elicitation_dialog")),
    ("Stop", None),
    ("StopFailure", None),
    ("SessionEnd", None),
];
const CODEX: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "PermissionRequest",
    "PostToolUse",
    "Stop",
    "Interrupt",
    "SessionEnd",
];
fn list<'a>(p: L<'a>, items: &[L<'a>]) -> Result<L<'a>> {
    let out = array(p)?;
    call(out, c"push", items)?;
    Ok(out)
}
fn path<'a>(s: L<'a>, parts: &[L<'a>]) -> Result<L<'a>> {
    call(s.get(c"ports")?.get(c"path")?, c"join", parts)
}
fn default_bin(p: L<'_>) -> Result<L<'_>> {
    call(
        p.get(c"path")?,
        c"join",
        &[
            call(p, c"homedir", &[])?,
            text(p, ".multicc")?,
            text(p, "bin")?,
        ],
    )
}
fn install<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let fs = s.get(c"fs")?;
    let dir = s.get(c"binDir")?;
    let worker = s.get(c"gatewayPath")?;
    if fs.undefined()? {
        let io = |e: std::io::Error| napi::Error::from_reason(e.to_string());
        let dir = std::path::PathBuf::from(fold_string(dir)?);
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&dir).map_err(io)?;
        let wrapper = std::path::PathBuf::from(fold_string(s.get(c"wrapperPath")?)?);
        for (file, content, mode) in [
            (
                dir.join(WORKER_PATH_FILE),
                fold_string(worker)?.into_bytes(),
                0o600,
            ),
            (wrapper, WRAPPER.as_bytes().to_vec(), 0o755),
        ] {
            if std::fs::read(&file).ok().as_deref() != Some(content.as_slice()) {
                let temp = std::path::PathBuf::from(format!(
                    "{}.{}.tmp",
                    file.display(),
                    std::process::id()
                ));
                std::fs::write(&temp, &content).map_err(io)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(mode))
                        .map_err(io)?;
                }
                std::fs::rename(&temp, &file).map_err(io)?;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode))
                    .map_err(io)?;
            }
        }
        return s.get(c"wrapperPath");
    }
    call(
        fs,
        c"mkdirSync",
        &[
            dir,
            fields(s, &[("recursive", flag(s, true)?), ("mode", num(s, 448.)?)])?,
        ],
    )?;
    for (file, content, mode) in [
        (
            path(s, &[dir, text(s, WORKER_PATH_FILE)?])?,
            worker,
            num(s, 384.)?,
        ),
        (s.get(c"wrapperPath")?, text(s, WRAPPER)?, num(s, 493.)?),
    ] {
        let current = s.catch(|| call(fs, c"readFileSync", &[file, text(s, "utf8")?]))?;
        if !current.is_some_and(|v| v.equals(content).unwrap_or(false)) {
            let temp = text(
                s,
                &format!(
                    "{}.{}.tmp",
                    fold_string(file)?,
                    fold_string(s.get(c"ports")?.get(c"process")?.get(c"pid")?)?
                ),
            )?;
            call(
                fs,
                c"writeFileSync",
                &[temp, content, fields(s, &[("mode", mode)])?],
            )?;
            call(fs, c"renameSync", &[temp, file])?;
        }
        call(fs, c"chmodSync", &[file, mode])?;
    }
    s.get(c"wrapperPath")
}
fn claude<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let out = spread(default_object(a[0])?)?;
    let hooks = fields(s, &[])?;
    for (event, matcher) in CLAUDE {
        let hook = fields(
            s,
            &[
                ("type", text(s, "command")?),
                ("command", s.get(c"wrapperPath")?),
                ("timeout", num(s, 10.)?),
            ],
        )?;
        let group = fields(s, &[("hooks", list(s, &[hook])?)])?;
        if let Some(m) = matcher {
            group.set(c"matcher", text(s, m)?)?;
        }
        hooks.define_key(text(s, event)?, list(s, &[group])?)?;
    }
    out.set(c"hooks", hooks)?;
    Ok(out)
}
fn config<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let cmd = fold_string(json_call(s, c"stringify", s.get(c"wrapperPath")?)?)?;
    let out = array(s)?;
    for event in CODEX {
        call(
            out,
            c"push",
            &[text(
                s,
                &format!(
                    "hooks.{event}=[{{hooks=[{{type=\"command\",command={cmd},timeout=10}}]}}]"
                ),
            )?],
        )?;
    }
    Ok(out)
}
fn finish<'a>(f: L<'a>, error: L<'a>, value: L<'a>) -> Result<L<'a>> {
    if f.get(c"done")?.truthy()? {
        return undef(f);
    }
    f.set(c"done", flag(f, true)?)?;
    call(f.global()?, c"clearTimeout", &[f.get(c"timer")?])?;
    f.catch(|| call(f.get(c"child")?, c"kill", &[]))?;
    call(
        f,
        if error.truthy()? {
            c"reject"
        } else {
            c"resolve"
        },
        &[if error.truthy()? { error } else { value }],
    )?;
    undef(f)
}
fn request<'a>(f: L<'a>, method: &str, params: L<'a>) -> Result<L<'a>> {
    let id = f.get(c"nextId")?;
    f.set(c"nextId", num(f, id.number()? + 1.)?)?;
    let state = fields(
        f,
        &[
            ("frame", f),
            ("id", id),
            ("method", text(f, method)?),
            ("params", params),
        ],
    )?;
    f.global()?
        .get(c"Promise")?
        .construct(&[function(state, "rpc", 2, 2, |s, a| {
            let f = s.get(c"frame")?;
            let id = s.get(c"id")?;
            call(
                f.get(c"pending")?,
                c"set",
                &[id, fields(f, &[("res", a[0]), ("rej", a[1])])?],
            )?;
            let msg = fields(
                f,
                &[
                    ("id", id),
                    ("method", s.get(c"method")?),
                    ("params", s.get(c"params")?),
                ],
            )?;
            let line = text(
                f,
                &format!("{}\n", fold_string(json_call(f, c"stringify", msg)?)?),
            )?;
            call(f.get(c"child")?.get(c"stdin")?, c"write", &[line])?;
            undef(f)
        })?])
}
fn ours<'a>(f: L<'a>, value: L<'a>) -> Result<L<'a>> {
    let data = value.optional(c"data")?;
    let data = if data.truthy()? { data } else { array(f)? };
    let cwd = f.get(c"options")?.get(c"cwd")?;
    let mut selected = undef(f)?;
    data.for_each_while(|d| {
        if !cwd.truthy()? || d.get(c"cwd")?.equals(cwd)? {
            selected = d;
            return Ok(false);
        }
        Ok(true)
    })?;
    if !selected.truthy()? {
        selected = data.element(0)?;
    }
    let hooks = selected.optional(c"hooks")?;
    let out = array(f)?;
    if hooks.truthy()? {
        hooks.for_each(|h| {
            if h.get(c"source")?.is_string("sessionFlags")?
                && h.get(c"command")?
                    .equals(f.get(c"owner")?.get(c"wrapperPath")?)?
            {
                call(out, c"push", &[h])?;
            }
            Ok(())
        })?;
    }
    Ok(out)
}
fn summarize(hooks: L<'_>) -> Result<L<'_>> {
    let mut trusted = 0.;
    let rows = array(hooks)?;
    hooks.for_each(|h| {
        if h.get(c"trustStatus")?.is_string("trusted")? {
            trusted += 1.;
        }
        call(
            rows,
            c"push",
            &[fields(
                h,
                &[
                    ("key", h.get(c"key")?),
                    ("event", h.get(c"eventName")?),
                    ("trustStatus", h.get(c"trustStatus")?),
                ],
            )?],
        )?;
        Ok(())
    })?;
    let total = hooks.get(c"length")?.number()?;
    fields(
        hooks,
        &[
            ("total", num(hooks, total)?),
            ("trusted", num(hooks, trusted)?),
            (
                "state",
                text(
                    hooks,
                    if total == 0. {
                        "missing"
                    } else if trusted == total {
                        "trusted"
                    } else if trusted > 0. {
                        "partial"
                    } else {
                        "untrusted"
                    },
                )?,
            ),
            ("hooks", rows),
        ],
    )
}
fn list_hooks(f: L<'_>) -> Result<L<'_>> {
    let cwd = f.get(c"options")?.get(c"cwd")?;
    let home = call(f.get(c"owner")?.get(c"ports")?, c"homedir", &[])?;
    request(
        f,
        "hooks/list",
        fields(
            f,
            &[("cwds", list(f, &[if cwd.truthy()? { cwd } else { home }])?)],
        )?,
    )
}
fn trust<'a>(s: L<'a>, a: &mut [L<'a>], grant: bool) -> Result<L<'a>> {
    let options = a[0];
    let f = fields(
        s,
        &[
            ("owner", s),
            ("options", options),
            ("grant", flag(s, grant)?),
            ("nextId", num(s, 1.)?),
            ("pending", s.global()?.get(c"Map")?.construct(&[])?),
            ("buf", text(s, "")?),
            ("done", flag(s, false)?),
        ],
    )?;
    s.global()?
        .get(c"Promise")?
        .construct(&[function(f, "appServer", 2, 2, |f, a| {
            f.set(c"resolve", a[0])?;
            f.set(c"reject", a[1])?;
            let s = f.get(c"owner")?;
            let options = f.get(c"options")?;
            let args = list(s, &[text(s, "app-server")?])?;
            config(s, &mut [])?.for_each(|v| {
                call(args, c"push", &[text(s, "-c")?, v])?;
                Ok(())
            })?;
            let cmd = s.get(c"codexCmd")?;
            let cmd = if callable(cmd)? {
                cmd.call_plain(&[])?
            } else {
                cmd
            };
            let env = spread(s.get(c"ports")?.get(c"process")?.get(c"env")?)?;
            if options.get(c"codexHome")?.truthy()? {
                env.set(c"CODEX_HOME", options.get(c"codexHome")?)?;
            }
            let cwd = options.get(c"cwd")?;
            let cwd = if cwd.truthy()? {
                cwd
            } else {
                call(s.get(c"ports")?, c"homedir", &[])?
            };
            let child = call(
                s,
                c"spawn",
                &[
                    cmd,
                    args,
                    fields(
                        s,
                        &[
                            ("cwd", cwd),
                            ("env", env),
                            (
                                "stdio",
                                list(s, &[text(s, "pipe")?, text(s, "pipe")?, text(s, "ignore")?])?,
                            ),
                        ],
                    )?,
                ],
            )?;
            f.set(c"child", child)?;
            let timer = call(
                s.global()?,
                c"setTimeout",
                &[
                    function(f, "timeout", 0, 0, |f, _| {
                        finish(f, error_value(f, "codex app-server timed out")?, undef(f)?)
                    })?,
                    s.get(c"rpcTimeoutMs")?,
                ],
            )?;
            f.set(c"timer", timer)?;
            call(
                child,
                c"on",
                &[
                    text(s, "error")?,
                    function(f, "error", 1, 1, |f, a| finish(f, a[0], undef(f)?))?,
                ],
            )?;
            call(
                child,
                c"on",
                &[
                    text(s, "exit")?,
                    function(f, "exit", 0, 0, |f, _| {
                        finish(f, error_value(f, "codex app-server exited")?, undef(f)?)
                    })?,
                ],
            )?;
            call(
                child.get(c"stdout")?,
                c"on",
                &[
                    text(s, "data")?,
                    function(f, "data", 1, 1, |f, a| {
                        let mut buf = fold_string(f.get(c"buf")?)?;
                        buf.push_str(&fold_string(a[0])?);
                        while let Some(index) = buf.find('\n') {
                            let line = buf[..index].to_owned();
                            buf.drain(..=index);
                            let Some(msg) = f.catch(|| json_call(f, c"parse", text(f, &line)?))?
                            else {
                                continue;
                            };
                            let id = msg.optional(c"id")?;
                            let pending = call(f.get(c"pending")?, c"get", &[id])?;
                            if !pending.truthy()? {
                                continue;
                            }
                            call(f.get(c"pending")?, c"delete", &[id])?;
                            let e = msg.get(c"error")?;
                            if e.truthy()? {
                                let message =
                                    fallback(e.get(c"message")?, "codex rpc error".into())?;
                                call(
                                    pending,
                                    c"rej",
                                    &[f.global()?.get(c"Error")?.construct(&[message])?],
                                )?;
                            } else {
                                call(pending, c"res", &[msg.get(c"result")?])?;
                            }
                        }
                        f.set(c"buf", text(f, &buf)?)?;
                        undef(f)
                    })?,
                ],
            )?;
            let started = request(
                f,
                "initialize",
                fields(
                    f,
                    &[(
                        "clientInfo",
                        fields(
                            f,
                            &[
                                ("name", text(f, "multicc-turn-hooks")?),
                                ("version", text(f, "1")?),
                            ],
                        )?,
                    )],
                )?,
            )?;
            let result = then(started, f, |f, _| {
                call(
                    f.get(c"child")?.get(c"stdin")?,
                    c"write",
                    &[text(f, "{\"method\":\"initialized\"}\n")?],
                )?;
                list_hooks(f)
            })?;
            let result = then(result, f, |f, a| {
                let hooks = ours(f, a[0])?;
                if !f.get(c"grant")?.truthy()? {
                    return summarize(hooks);
                }
                let value = fields(f, &[])?;
                let mut count = 0;
                hooks.for_each(|h| {
                    if !h.get(c"trustStatus")?.is_string("trusted")?
                        && h.get(c"key")?.truthy()?
                        && h.get(c"currentHash")?.truthy()?
                    {
                        value.define_key(
                            h.get(c"key")?,
                            fields(f, &[("trusted_hash", h.get(c"currentHash")?)])?,
                        )?;
                        count += 1;
                    }
                    Ok(())
                })?;
                let written = if count > 0 {
                    request(
                        f,
                        "config/batchWrite",
                        fields(
                            f,
                            &[(
                                "edits",
                                list(
                                    f,
                                    &[fields(
                                        f,
                                        &[
                                            ("keyPath", text(f, "hooks.state")?),
                                            ("value", value),
                                            ("mergeStrategy", text(f, "upsert")?),
                                        ],
                                    )?],
                                )?,
                            )],
                        )?,
                    )?
                } else {
                    undef(f)?
                };
                let listed = then(written, f, |f, _| list_hooks(f))?;
                then(listed, f, |f, a| summarize(ours(f, a[0])?))
            })?;
            call(
                result,
                c"then",
                &[
                    function(f, "success", 1, 1, |f, a| finish(f, null(f)?, a[0]))?,
                    function(f, "failure", 1, 1, |f, a| finish(f, a[0], undef(f)?))?,
                ],
            )?;
            undef(f)
        })?])
}
fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let d = default_object(a[0])?;
    let s = fields(p, &[("ports", p)])?;
    for (key, default) in [
        (c"fs", p.get(c"fs")?),
        (c"spawn", p.get(c"spawn")?),
        (c"binDir", default_bin(p)?),
        (c"gatewayPath", p.get(c"gatewayPath")?),
        (c"codexCmd", text(p, "codex")?),
        (c"rpcTimeoutMs", num(p, 15000.)?),
    ] {
        s.set(key, with_default(d.get(key)?, default)?)?;
    }
    let wrapper = path(s, &[s.get(c"binDir")?, text(s, "multicc-turn-hook")?])?;
    s.set(c"wrapperPath", wrapper)?;
    let out = defaulted_methods(
        s,
        &[
            ("install", 0, 0, install),
            ("claudeSettings", 0, 1, claude),
            ("codexConfigArgs", 0, 0, config),
            ("codexTrustStatus", 1, 1, |s, a| trust(s, a, false)),
            ("codexGrantTrust", 1, 1, |s, a| trust(s, a, true)),
        ],
    )?;
    out.set(c"wrapperPath", wrapper)?;
    Ok(out)
}
#[napi]
pub fn turn_hook_installer_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let out = defaulted_methods(
        p,
        &[
            ("createHookInstaller", 0, 1, create),
            ("defaultBinDir", 0, 0, |p, _| default_bin(p)),
        ],
    )?;
    out.set(c"WRAPPER_SOURCE", text(p, WRAPPER)?)?;
    let events = array(p)?;
    for (event, matcher) in CLAUDE {
        let row = list(p, &[text(p, event)?])?;
        if let Some(m) = matcher {
            call(row, c"push", &[text(p, m)?])?;
        }
        call(events, c"push", &[row])?;
    }
    out.set(c"CLAUDE_EVENTS", events)?;
    let events = array(p)?;
    for event in CODEX {
        call(events, c"push", &[text(p, event)?])?;
    }
    out.set(c"CODEX_EVENTS", events)?;
    Ok(out.raw())
}
