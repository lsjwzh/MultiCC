//! Read-only environment diagnosis, report normalization and bounded run ownership.
use crate::event_push_ports::util::*;
use crate::lifecycle_support::freeze;
use napi_derive::napi;
mod runtime;
const SYSTEM: &str = include_str!("environment_doctor_prompt.txt");
fn clip<'a>(p: L<'a>, value: L<'a>, cap: f64) -> Result<L<'a>> {
    let value = p
        .get(c"redact")?
        .call_plain(&[string(coalesce(value, text(p, "")?)?)?])?;
    let len = length(value)? as f64;
    if len > cap {
        cat(
            p,
            &[
                slice(value, 0., Some(cap))?,
                text(p, &format!("\n…[truncated {} chars]", len - cap))?,
            ],
        )
    } else {
        Ok(value)
    }
}
fn check(argv: L<'_>) -> Result<L<'_>> {
    let p = argv;
    let invalid = || text(p, "argv must be a non-empty array of strings");
    if !call(p.global()?.get(c"Array")?, c"isArray", &[argv])?.truthy()? || length(argv)? == 0 {
        return invalid();
    }
    let mut valid = true;
    argv.for_each(|v| {
        if v.kind()? != sys::ValueType::napi_string {
            valid = false;
        }
        Ok(())
    })?;
    if !valid {
        return invalid();
    }
    let bin = argv.element(0)?;
    let args = slice(argv, 1., None)?;
    if eq(bin, "git")? {
        let mut bad = false;
        args.for_each(|v|{if matches(v,"^(-c|-C|--git-dir|--work-tree|--exec-path|--upload-pack|--output|--ext-diff|--textconv|--config-env|--namespace)")?{bad=true;}Ok(())})?;
        if bad {
            return text(p, "that git flag is not allowed");
        }
        let sub = args.element(0)?;
        let rest = slice(args, 1., None)?;
        if eq(sub, "--version")? && length(rest)? == 0 {
            return null(p);
        }
        if eq(sub, "config")? {
            let keys = array(p)?;
            rest.for_each(|v| {
                if !["--global", "--system", "--local", "--show-origin"].contains(&s(v)?.as_str()) {
                    push(keys, v)?;
                }
                Ok(())
            })?;
            return if (eq(keys.element(0)?, "--get")? || eq(keys.element(0)?, "--get-all")?)
                && length(keys)? == 2
            {
                null(p)
            } else {
                text(p, "git config is limited to --get / --get-all <key>")
            };
        }
        if eq(sub, "branch")? || eq(sub, "remote")? {
            let flags = if eq(sub, "branch")? {
                &["-a", "-r", "-v", "-vv", "--list", "--show-current"][..]
            } else {
                &["-v"][..]
            };
            let mut allowed = true;
            rest.for_each(|v| {
                if !flags.contains(&s(v)?.as_str()) {
                    allowed = false;
                }
                Ok(())
            })?;
            return if allowed {
                null(p)
            } else {
                text(
                    p,
                    &format!("only listing forms of git {} are allowed", s(sub)?),
                )
            };
        }
        if eq(sub, "worktree")? {
            return if length(rest)? == 1 && eq(rest.element(0)?, "list")? {
                null(p)
            } else {
                text(p, "only git worktree list is allowed")
            };
        }
        return if ["status", "rev-parse", "log"].contains(&s(sub)?.as_str()) {
            null(p)
        } else {
            text(
                p,
                &format!("git {} is not allowed", s(or(sub, text(p, "")?)?)?),
            )
        };
    }
    if ["id", "whoami", "uname", "df", "ls", "stat", "which"].contains(&s(bin)?.as_str()) {
        return null(p);
    }
    if eq(bin, "getent")?
        && ["passwd", "group"].contains(&s(args.element(0)?)?.as_str())
        && length(args)? == 2
    {
        return null(p);
    }
    if eq(bin, "sudo")? && eq(join(args, " ")?, "-n -l")? {
        return null(p);
    }
    text(p,&format!("{} is not allowed (allowed: git read-only, id, whoami, uname, df, ls, stat, which, getent passwd|group <name>, sudo -n -l)",s(bin)?))
}
fn describe<'a>(p: L<'a>, path: L<'a>) -> Result<L<'a>> {
    let fs = p.get(c"fs")?;
    let stat = call(fs, c"statSync", &[path]);
    let stat = match stat {
        Ok(v) => v,
        Err(e) => {
            let e = caught_value(p, e)?;
            return fields(
                p,
                &[
                    ("path", path),
                    ("exists", flag(p, false)?),
                    ("error", or(e.get(c"code")?, e.get(c"message")?)?),
                ],
            );
        }
    };
    let can = |key| -> Result<L<'a>> {
        flag(
            p,
            p.catch(|| call(fs, c"accessSync", &[path, fs.get(c"constants")?.get(key)?]))?
                .is_some(),
        )
    };
    let dir = call(stat, c"isDirectory", &[])?.truthy()?;
    let kind = if dir {
        "directory"
    } else if call(stat, c"isFile", &[])?.truthy()? {
        "file"
    } else {
        "other"
    };
    let mode = (stat.get(c"mode")?.number()? as i32) & 0o7777;
    let out = fields(
        p,
        &[
            ("path", path),
            ("exists", flag(p, true)?),
            ("type", text(p, kind)?),
            ("mode", text(p, &format!("{mode:04o}"))?),
            ("uid", stat.get(c"uid")?),
            ("gid", stat.get(c"gid")?),
            ("readable", can(c"R_OK")?),
            ("writable", can(c"W_OK")?),
            (
                "searchable",
                if call(stat, c"isDirectory", &[])?.truthy()? {
                    can(c"X_OK")?
                } else {
                    undef(p)?
                },
            ),
            (
                "gitRepository",
                if call(stat, c"isDirectory", &[])?.truthy()? {
                    call(
                        fs,
                        c"existsSync",
                        &[call(p.get(c"path")?, c"join", &[path, text(p, ".git")?])?],
                    )?
                } else {
                    undef(p)?
                },
            ),
        ],
    )?;
    Ok(out)
}
fn inspect<'a>(p: L<'a>, target: L<'a>) -> Result<L<'a>> {
    let path = p.get(c"path")?;
    if target.kind()? != sys::ValueType::napi_string
        || !call(path, c"isAbsolute", &[target])?.truthy()?
    {
        return Err(error_value(p, "path must be absolute")?.throw_error());
    }
    let chain = array(p)?;
    let mut current = call(path, c"resolve", &[target])?;
    for i in 0..40 {
        let info = describe(p, current)?;
        push(chain, info)?;
        let parent = call(path, c"dirname", &[current])?;
        if (info.get(c"exists")?.truthy()? && i > 0) || parent.equals(current)? {
            break;
        }
        current = parent;
    }
    Ok(chain)
}
fn norm_text<'a>(p: L<'a>, value: L<'a>, cap: f64) -> Result<L<'a>> {
    let value = if value.kind()? == sys::ValueType::napi_string {
        call(value, c"trim", &[])?
    } else {
        text(p, "")?
    };
    call(clip(p, value, cap)?, c"trim", &[])
}
fn norm_list<'a>(p: L<'a>, value: L<'a>, cap: u32) -> Result<L<'a>> {
    let out = array(p)?;
    if call(p.global()?.get(c"Array")?, c"isArray", &[value])?.truthy()? {
        value.for_each(|v| {
            let v = norm_text(p, v, 400.)?;
            if v.truthy()? {
                push(out, v)?;
            }
            Ok(())
        })?;
    }
    slice(out, 0., Some(cap as f64))
}
fn normalize<'a>(p: L<'a>, raw: L<'a>, account: L<'a>) -> Result<L<'a>> {
    let read = |key| -> Result<L<'a>> {
        if raw.truthy()? {
            raw.get(key)
        } else {
            Ok(raw)
        }
    };
    let privileged = account.truthy()?
        && (account.get(c"uid")?.equals(num(p, 0.)?)? || truth(account.get(c"sudo")?)?);
    let commands = array(p)?;
    let inputs = read(c"commands")?;
    if call(p.global()?.get(c"Array")?, c"isArray", &[inputs])?.truthy()? {
        inputs.for_each(|item| {
            let command = if item.kind()? == sys::ValueType::napi_string {
                call(item, c"trim", &[])?
            } else {
                call(
                    string(or(
                        if item.truthy()? {
                            item.get(c"command")?
                        } else {
                            item
                        },
                        text(p, "")?,
                    )?)?,
                    c"trim",
                    &[],
                )?
            };
            if !command.truthy()? || length(command)? > 2000 {
                return Ok(());
            }
            let mut run_here = !(item.truthy()?
                && object(item)?
                && item.get(c"runHere")?.equals(flag(p, false)?)?);
            if !privileged
                && (matches(command, r"^(?:dnf|yum|apt|apt-get|apk|pacman|zypper)\b")?
                    || matches(command, r"(^|[;&|]\s*)sudo\b")?)
            {
                run_here = false;
            }
            let purpose = if item.truthy()? {
                item.get(c"purpose")?
            } else {
                item
            };
            push(
                commands,
                fields(
                    p,
                    &[
                        ("command", command),
                        ("purpose", norm_text(p, purpose, 300.)?),
                        ("runHere", flag(p, run_here)?),
                    ],
                )?,
            )
        })?;
    }
    fields(
        p,
        &[
            (
                "summary",
                or(norm_text(p, read(c"summary")?, 600.)?, text(p, "")?)?,
            ),
            (
                "rootCause",
                or(norm_text(p, read(c"rootCause")?, 600.)?, text(p, "")?)?,
            ),
            ("evidence", norm_list(p, read(c"evidence")?, 12)?),
            ("nextSteps", norm_list(p, read(c"nextSteps")?, 8)?),
            ("commands", slice(commands, 0., Some(6.))?),
        ],
    )
}
fn exec_argv<'a>(p: L<'a>, argv: L<'a>, cwd: L<'a>) -> Result<L<'a>> {
    let ctx = fields(p, &[("ports", p), ("argv", argv), ("cwd", cwd)])?;
    let executor = function(ctx, "", 1, 1, |ctx, a| {
        ctx.set(c"resolve", a[0])?;
        let p = ctx.get(c"ports")?;
        let argv = ctx.get(c"argv")?;
        let callback = function(ctx, "", 3, 3, |ctx, a| {
            let err = a[0];
            let code = if err.truthy()? {
                let code = err.get(c"code")?;
                if code.kind()? == sys::ValueType::napi_number {
                    code
                } else {
                    num(ctx, 127.)?
                }
            } else {
                num(ctx, 0.)?
            };
            let stderr = string(or(a[2], text(ctx, "")?)?)?;
            let stderr = if stderr.truthy()? {
                stderr
            } else if err.truthy()? && !a[2].truthy()? {
                err.get(c"message")?
            } else {
                text(ctx, "")?
            };
            ctx.get(c"resolve")?.call_plain(&[fields(
                ctx,
                &[
                    ("code", code),
                    ("stdout", string(or(a[1], text(ctx, "")?)?)?),
                    ("stderr", stderr),
                ],
            )?])
        })?;
        let options = fields(
            p,
            &[
                ("windowsHide", flag(p, true)?),
                ("cwd", ctx.get(c"cwd")?),
                ("timeout", num(p, 15000.)?),
                ("maxBuffer", num(p, 1048576.)?),
                (
                    "env",
                    copy(
                        p.get(c"process")?.get(c"env")?,
                        &[
                            ("LC_ALL", text(p, "C")?),
                            ("GIT_TERMINAL_PROMPT", text(p, "0")?),
                        ],
                    )?,
                ),
            ],
        )?;
        p.get(c"execFile")?.call_plain(&[
            argv.element(0)?,
            slice(argv, 1., None)?,
            options,
            callback,
        ])?;
        undef(ctx)
    })?;
    p.global()?.get(c"Promise")?.construct(&[executor])
}
#[napi]
pub fn environment_doctor_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let out = methods(
        p,
        &[
            ("createEnvironmentDoctor", 0, |p, _| {
                runtime::create(p, undef(p)?)
            }),
            ("checkArgv", 1, |_, a| check(a[0])),
            ("inspectPath", 1, |p, a| inspect(p, a[0])),
            ("normalizeReport", 2, |p, a| normalize(p, a[0], a[1])),
        ],
    )?;
    out.set(
        c"createEnvironmentDoctor",
        function(p, "createEnvironmentDoctor", 0, 1, |p, a| {
            runtime::create(p, a[0])
        })?,
    )?;
    out.set(c"SYSTEM_PROMPT", text(p, SYSTEM)?)?;
    Ok(out.raw())
}
