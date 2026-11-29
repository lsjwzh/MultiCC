use super::*;

fn plain_error(p: L<'_>, message: &str) -> Result<napi::Error> {
    Ok(p.global()?
        .get(c"Error")?
        .construct(&[text(p, message)?])?
        .throw_error())
}
fn normalize<'a>(p: L<'a>, e: L<'a>) -> Result<L<'a>> {
    let constructor = p.global()?.get(c"Error")?;
    let mut instance = false;
    napi::check_status!(unsafe {
        sys::napi_instanceof(p.env(), e.raw(), constructor.raw(), &mut instance)
    })?;
    if instance && (!e.get(c"code")?.truthy()? || is(e.get(c"code")?, "GenericFailure")?) {
        let message = strval(e.get(c"message")?)?;
        if let Some(tail) = message.strip_prefix("code_") {
            if !tail.is_empty()
                && tail.len() <= 60
                && tail.bytes().all(|c| c.is_ascii_lowercase() || c == b'_')
            {
                e.assign(c"code", e.get(c"message")?)?;
            }
        }
    }
    Err(e.throw_error())
}
fn path_job<'a>(f: L<'a>, op: &str, path: L<'a>) -> Result<L<'a>> {
    then(
        call(
            native(f.get(c"ports")?)?,
            c"taskShellCodePath",
            &[text(f, op)?, path, f.get(c"depth")?],
        )?,
        f,
        |f, v| {
            let result = parse(v)?;
            if !result.get(c"ok")?.truthy()? {
                let reason = result.get(c"error")?;
                let e = f
                    .global()?
                    .get(c"Error")?
                    .construct(&[reason.get(c"message")?])?;
                if !reason.get(c"code")?.undefined()? {
                    e.set(c"code", reason.get(c"code")?)?;
                }
                return Err(e.throw_error());
            }
            Ok(result)
        },
    )
}
fn resolved<'a>(f: L<'a>, path: L<'a>) -> Result<L<'a>> {
    call(
        f.get(c"ports")?.get(c"path")?,
        c"resolve",
        &[f.get(c"cwd")?, path],
    )
}
fn git<'a>(f: L<'a>, args: &[&str]) -> Result<L<'a>> {
    f.get(c"execGit")?.call_plain(&[
        f.get(c"cwd")?,
        strings(f, args)?,
        fields(
            f,
            &[
                ("env", fields(f, &[("GIT_OPTIONAL_LOCKS", text(f, "0")?)])?),
                ("timeout", num(f, 30000.)?),
                ("raw", flag(f, args.contains(&"-z"))?),
            ],
        )?,
    ])
}
fn initial<'a>(f: L<'a>, real: L<'a>) -> Result<L<'a>> {
    f.set(c"cwd", real.get(c"path")?)?;
    then(
        git(f, &["rev-parse", "--git-common-dir"])?,
        f,
        |f, common| {
            then(
                path_job(f, "realpath", resolved(f, common)?)?,
                f,
                |f, common| {
                    f.set(c"repoId", common.get(c"repoId")?)?;
                    then(git(f, &["rev-parse", "HEAD"])?, f, |f, head| {
                        f.set(c"head", head)?;
                        then(
                            git(
                                f,
                                &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
                            )?,
                            f,
                            |f, status| {
                                f.set(c"status", status)?;
                                then(git(f, &["rev-parse", "--git-dir"])?, f, |f, dir| {
                                    then(path_job(f, "markers", resolved(f, dir)?)?, f, |f, _| {
                                        then(
                                            git(f, &["ls-files", "--stage", "-z"])?,
                                            f,
                                            |f, entries| {
                                                f.set(c"entries", entries)?;
                                                then(
                                                    git(f, &["ls-files", "-v", "-z"])?,
                                                    f,
                                                    parse_index,
                                                )
                                            },
                                        )
                                    })
                                })
                            },
                        )
                    })
                },
            )
        },
    )
}
fn parse_index<'a>(f: L<'a>, flags: L<'a>) -> Result<L<'a>> {
    for line in strval(flags)?.split('\0').filter(|s| !s.is_empty()) {
        if line.as_bytes()[0] == b'S' || line.as_bytes()[0].is_ascii_lowercase() {
            return Err(plain_error(f, "code_index_unsupported")?);
        }
    }
    let tracked = map(f)?;
    let links = map(f)?;
    // Split only the header separators; tabs/newlines in a filename are data.
    let lines = call(f.get(c"entries")?, c"split", &[text(f, "\0")?])?;
    lines.for_each(|line| {
        if !line.truthy()? {
            return Ok(());
        }
        let units = line.coerce_string()?;
        let units = units.as_units();
        let tab = units
            .iter()
            .position(|c| *c == 9)
            .ok_or_else(|| napi::Error::from_reason("code_index_unsupported"))?;
        let header = String::from_utf16_lossy(&units[..tab]);
        let parts = header.split(' ').collect::<Vec<_>>();
        if parts.len() != 3
            || parts[0].is_empty()
            || !parts[0].bytes().all(|c| c.is_ascii_digit())
            || parts[1].is_empty()
            || !parts[1]
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            || parts[2] != "0"
            || tab + 1 == units.len()
        {
            return Err(plain_error(f, "code_index_unsupported")?);
        }
        let name = slice(line, (tab + 1) as f64, None)?;
        if parts[0] == "160000" {
            call(links, c"set", &[name, text(f, parts[1])?])?;
        } else {
            call(tracked, c"set", &[name, text(f, parts[0])?])?;
        }
        Ok(())
    })?;
    f.set(c"tracked", tracked)?;
    f.set(c"links", links)?;
    then(
        git(f, &["ls-files", "--others", "--exclude-standard", "-z"])?,
        f,
        |f, untracked| {
            let all = set(f)?;
            call(f.get(c"tracked")?, c"keys", &[])?.for_each(|file| {
                call(all, c"add", &[file])?;
                Ok(())
            })?;
            call(untracked, c"split", &[text(f, "\0")?])?.for_each(|file| {
                if file.truthy()? {
                    call(all, c"add", &[file])?;
                }
                Ok(())
            })?;
            let files = list(all)?;
            call(files, c"sort", &[])?;
            if len(files)? as f64 > f.get(c"maxFiles")?.number()? {
                return Err(plain_error(f, "code_observation_limit")?);
            }
            f.set(c"files", files)?;
            let pending = caught(
                async_result(f, || git(f, &["config", "--bool", "core.filemode"]))?,
                f,
                |f, _| text(f, "true"),
            )?;
            then(pending, f, observe_files)
        },
    )
}
fn observe_files<'a>(f: L<'a>, mode: L<'a>) -> Result<L<'a>> {
    let modes = array(f)?;
    f.get(c"files")?.for_each(|file| {
        push(
            modes,
            or(call(f.get(c"tracked")?, c"get", &[file])?, text(f, "")?)?,
        )
    })?;
    let pending = async_result(f, || {
        call(
            native(f.get(c"ports")?)?,
            c"observeCodeFiles",
            &[
                f.get(c"cwd")?,
                f.get(c"files")?,
                modes,
                flag(f, !is(mode, "false")?)?,
                f.get(c"maxBytes")?,
            ],
        )
    })?;
    then(caught(pending, f, normalize)?, f, |f, hash| {
        f.set(c"digest", hash)?;
        let links = list(f.get(c"links")?)?;
        call(
            links,
            c"sort",
            &[function(f, "", 2, 2, |f, a| {
                let left = at(a[0], 0)?.coerce_string()?;
                let right = at(a[1], 0)?.coerce_string()?;
                num(
                    f,
                    match left.cmp(&right) {
                        std::cmp::Ordering::Less => -1.,
                        std::cmp::Ordering::Equal => 0.,
                        std::cmp::Ordering::Greater => 1.,
                    },
                )
            })?],
        )?;
        f.set(c"sortedLinks", links)?;
        f.set(c"linkIndex", num(f, 0.)?)?;
        f.set(c"gitlinkLines", text(f, "")?)?;
        next_link(f)
    })
}
fn link_state<'a>(f: L<'a>, state: L<'a>) -> Result<L<'a>> {
    let link = f.get(c"link")?;
    let line = stringify(array_of(
        f,
        &[at(link, 0)?, text(f, "160000")?, at(link, 1)?, state],
    )?)?;
    f.set(
        c"gitlinkLines",
        call(f.get(c"gitlinkLines")?, c"concat", &[line, text(f, "\n")?])?,
    )?;
    next_link(f)
}
fn link_checked<'a>(f: L<'a>, info: L<'a>) -> Result<L<'a>> {
    let state = info.get(c"state")?;
    if !is(state, "repository")? {
        return link_state(f, state);
    }
    let absolute = f.get(c"absolute")?;
    let pending = f.get(c"execGit")?.call_plain(&[
        absolute,
        strings(f, &["rev-parse", "--show-toplevel"])?,
        fields(
            f,
            &[
                ("env", fields(f, &[("GIT_OPTIONAL_LOCKS", text(f, "0")?)])?),
                ("timeout", num(f, 30000.)?),
            ],
        )?,
    ])?;
    then(pending, f, |f, top| {
        then(path_job(f, "realpath", top)?, f, |f, real| {
            if !real.get(c"path")?.equals(f.get(c"absolute")?)? {
                return Err(plain_error(f, "code_index_unsupported")?);
            }
            let opts = fields(
                f,
                &[
                    ("maxBytes", f.get(c"maxBytes")?),
                    ("maxFiles", f.get(c"maxFiles")?),
                    ("depth", num(f, f.get(c"depth")?.number()? + 1.)?),
                ],
            )?;
            then(
                observe(
                    f.get(c"ports")?,
                    f.get(c"absolute")?,
                    f.get(c"execGit")?,
                    opts,
                )?,
                f,
                |f, nested| {
                    link_state(
                        f,
                        text(
                            f,
                            &format!(
                                "{} {}",
                                strval(nested.get(c"head")?)?,
                                strval(nested.get(c"revision")?)?
                            ),
                        )?,
                    )
                },
            )
        })
    })
}
fn next_link(f: L<'_>) -> Result<L<'_>> {
    let i = f.get(c"linkIndex")?.number()? as u32;
    let links = f.get(c"sortedLinks")?;
    if i >= len(links)? {
        return then(git(f, &["rev-parse", "HEAD"])?, f, |f, head| {
            if !head.equals(f.get(c"head")?)? {
                return Err(plain_error(f, "code_changed_during_observation")?);
            }
            then(
                git(
                    f,
                    &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
                )?,
                f,
                |f, status| {
                    if !status.equals(f.get(c"status")?)? {
                        return Err(plain_error(f, "code_changed_during_observation")?);
                    }
                    fields(
                        f,
                        &[
                            ("repoId", f.get(c"repoId")?),
                            ("head", f.get(c"head")?),
                            (
                                "revision",
                                text(
                                    f,
                                    &format!(
                                        "code_{}",
                                        strval(call(
                                            f.get(c"digest")?,
                                            c"finish",
                                            &[f.get(c"gitlinkLines")?]
                                        )?)?
                                    ),
                                )?,
                            ),
                            ("dirty", flag(f, f.get(c"status")?.truthy()?)?),
                            ("observedAt", now(f)?),
                            ("writersStopped", flag(f, false)?),
                        ],
                    )
                },
            )
        });
    }
    let link = at(links, i)?;
    f.set(c"link", link)?;
    f.set(c"linkIndex", num(f, (i + 1) as f64)?)?;
    let absolute = resolved(f, at(link, 0)?)?;
    let prefix = call(
        f.get(c"cwd")?,
        c"concat",
        &[f.get(c"ports")?.get(c"path")?.get(c"sep")?],
    )?;
    if !call(absolute, c"startsWith", &[prefix])?.truthy()? {
        return Err(plain_error(f, "code_path_unsupported")?);
    }
    f.set(c"absolute", absolute)?;
    then(path_job(f, "gitlink", absolute)?, f, link_checked)
}
fn observe<'a>(p: L<'a>, cwd: L<'a>, exec: L<'a>, options: L<'a>) -> Result<L<'a>> {
    async_result(p, || {
        let o = default_object(options)?;
        let f = fields(
            p,
            &[
                ("ports", p),
                ("cwd", cwd),
                ("execGit", exec),
                (
                    "maxBytes",
                    default(o.get(c"maxBytes")?, num(p, 268435456.)?)?,
                ),
                ("maxFiles", default(o.get(c"maxFiles")?, num(p, 50000.)?)?),
                ("depth", default(o.get(c"depth")?, num(p, 0.)?)?),
            ],
        )?;
        then(path_job(f, "realpath", cwd)?, f, initial)
    })
}
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    fields(
        p,
        &[
            (
                "observeCodeRevision",
                function(p, "observeCodeRevision", 2, 3, |p, a| {
                    observe(p, a[0], a[1], a[2])
                })?,
            ),
            (
                "captureCodeRevision",
                function(p, "captureCodeRevision", 1, 1, |p, a| {
                    async_result(p, || {
                        let f = fields(p, &[("ports", p), ("cwd", a[0])])?;
                        call(
                            p.get(c"repoActor")?,
                            c"run",
                            &[
                                a[0],
                                text(p, "code-revision")?,
                                function(f, "", 0, 0, |f, _| {
                                    async_result(f, || {
                                        let pending = async_result(f, || {
                                            call(
                                                native(f.get(c"ports")?)?,
                                                c"observeCodeRevision",
                                                &[f.get(c"cwd")?],
                                            )
                                        })?;
                                        then(caught(pending, f, normalize)?, f, |f, value| {
                                            let out = spread(value)?;
                                            out.assign(c"observedAt", now(f)?)?;
                                            out.assign(c"writersStopped", flag(f, false)?)?;
                                            Ok(out)
                                        })
                                    })
                                })?,
                            ],
                        )
                    })
                })?,
            ),
        ],
    )
}
