//! Session doctor policy, tool composition and ordered asynchronous search.
//! Node ports expose filesystem SDK errors/Buffer decoding, platform paths and
//! ChildProcess handles; no tool policy or traversal is implemented by the ports.
use crate::host_api::*;
use napi_derive::napi;
use std::ffi::CStr;
const SECRET_PATH: &str = r"(^|/)(\.env[^/]*|secrets?[^/]*|[^/]*\.(pem|key|p12|keystore)|id_(rsa|ed25519)[^/]*|auth\.json|providers\.json|sessions\.json|\.credentials[^/]*|[^/]*token[^/]*\.json)$";
const SECRET_TEXT: &str = r#"(sk-[A-Za-z0-9_-]{16,}|Bearer\s+[A-Za-z0-9._~+/=-]{16,}|((?:api[_-]?key|token|secret|password)["']?\s*[:=]\s*["']?)[^\s"',}]{8,})"#;
fn regex<'a>(p: L<'a>, pattern: L<'a>, flags: &str) -> Result<L<'a>> {
    p.global()?
        .get(c"RegExp")?
        .construct(&[pattern, text(p, flags)?])
}
fn matches(v: L<'_>, pattern: &str) -> Result<bool> {
    call(regex(v, text(v, pattern)?, "i")?, c"test", &[v])?.truthy()
}
fn rows(v: L<'_>) -> Result<Vec<L<'_>>> {
    let mut out = vec![];
    v.for_each(|v| {
        out.push(v);
        Ok(())
    })?;
    Ok(out)
}
fn cat<'a>(p: L<'a>, vs: &[L<'a>]) -> Result<L<'a>> {
    call(text(p, "")?, c"concat", vs)
}
fn slice(v: L<'_>, start: f64, end: f64) -> Result<L<'_>> {
    call(v, c"slice", &[num(v, start)?, num(v, end)?])
}
fn len(v: L<'_>) -> Result<f64> {
    v.get(c"length")?.number()
}
fn join<'a>(v: L<'a>, sep: &str) -> Result<L<'a>> {
    call(v, c"join", &[text(v, sep)?])
}
fn redact(v: L<'_>) -> Result<L<'_>> {
    call(
        string(v)?,
        c"replace",
        &[
            regex(v, text(v, SECRET_TEXT)?, "gi")?,
            function(v, "redactMatch", 3, 3, |p, a| {
                if a[2].truthy()? {
                    cat(p, &[a[2], text(p, "***")?])
                } else {
                    text(p, "***")
                }
            })?,
        ],
    )
}
fn clip(v: L<'_>) -> Result<L<'_>> {
    let s = redact(v)?;
    let n = len(s)?;
    if n > 12000. {
        cat(
            v,
            &[
                slice(s, 0., 12000.)?,
                text(v, &format!("\n…[truncated {} chars]", n - 12000.))?,
            ],
        )
    } else {
        Ok(s)
    }
}
fn redact_object(v: L<'_>, depth: f64) -> Result<L<'_>> {
    if depth > 4. || v.nullish()? {
        return Ok(v);
    }
    if v.kind()? == sys::ValueType::napi_string {
        return if len(v)? > 300. {
            cat(v, &[slice(v, 0., 300.)?, text(v, "…")?])
        } else {
            redact(v)
        };
    }
    if call(v.global()?.get(c"Array")?, c"isArray", &[v])?.truthy()? {
        let context = num(v, depth + 1.)?;
        return call(
            slice(v, 0., 20.)?,
            c"map",
            &[function(context, "redactItem", 1, 1, |depth, a| {
                redact_object(a[0], depth.number()?)
            })?],
        );
    }
    if object(v)? {
        let out = fields(v, &[])?;
        for entry in rows(call(v.global()?.get(c"Object")?, c"entries", &[v])?)? {
            let k = entry.get(c"0")?;
            let value = if matches(
                k,
                "token|key|secret|password|credential|authorization|cookie",
            )? {
                text(v, "***")?
            } else {
                redact_object(entry.get(c"1")?, depth + 1.)?
            };
            // Ordinary assignment intentionally preserves Object.prototype setter semantics.
            out.set_key(k, value)?;
        }
        return Ok(out);
    }
    Ok(v)
}
fn fixing(args: &[String]) -> bool {
    [
        ["rebase", "--abort"],
        ["merge", "--abort"],
        ["cherry-pick", "--abort"],
        ["worktree", "prune"],
    ]
    .iter()
    .any(|p| args.len() >= 2 && args[0] == p[0] && args[1] == p[1])
}
fn command(argv: L<'_>, autofix: bool) -> Result<Option<String>> {
    if !call(argv.global()?.get(c"Array")?, c"isArray", &[argv])?.truthy()? || len(argv)? == 0. {
        return Ok(Some("argv 必须是非空字符串数组".into()));
    }
    if call(
        argv,
        c"some",
        &[function(argv, "invalidArg", 1, 1, |p, a| {
            flag(p, a[0].kind()? != sys::ValueType::napi_string)
        })?],
    )?
    .truthy()?
    {
        return Ok(Some("argv 必须是非空字符串数组".into()));
    }
    let xs = rows(argv)?
        .into_iter()
        .map(fold_string)
        .collect::<Result<Vec<_>>>()?;
    let bin = &xs[0];
    let args = &xs[1..];
    let sub_value = argv.get(c"1")?;
    let sub = if sub_value.truthy()? {
        args.first().map(String::as_str).unwrap_or("")
    } else {
        ""
    };
    let plain = fields(
        argv,
        &[
            ("ps", num(argv, 1.)?),
            ("pgrep", num(argv, 1.)?),
            ("lsof", num(argv, 1.)?),
            ("df", num(argv, 1.)?),
        ],
    )?;
    let bad = if bin == "git" {
        if args.iter().any(|a| {
            [
                "-c",
                "-C",
                "--git-dir",
                "--work-tree",
                "--exec-path",
                "--upload-pack",
                "--output",
                "--ext-diff",
                "--textconv",
            ]
            .iter()
            .any(|p| a.starts_with(p))
        }) {
            Some("禁止的 git 参数".into())
        } else if [
            "status",
            "diff",
            "log",
            "branch",
            "rev-parse",
            "rev-list",
            "show",
            "ls-files",
            "remote",
            "blame",
            "reflog",
        ]
        .contains(&sub)
            || (["worktree", "stash"].contains(&sub)
                && args.get(1).map(String::as_str) == Some("list"))
        {
            None
        } else if fixing(args) {
            if autofix {
                None
            } else {
                Some("修复类 git 命令仅在 autofix 模式可用".into())
            }
        } else {
            Some(format!("git {sub} 不在白名单"))
        }
    } else if plain.get_key(argv.get(c"0")?)?.truthy()?
        || (bin == "node" && sub == "--check" && args.len() == 2)
    {
        None
    } else {
        Some(format!("命令 {bin} 不在白名单（可用：git 只读子命令、ps、pgrep、lsof、df、node --check <file>）"))
    };
    Ok(bad)
}
fn fs<'a>(s: L<'a>, name: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    call(s.get(c"ports")?.get(c"fs")?, name, args)
}
fn path<'a>(s: L<'a>, name: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    call(s.get(c"ports")?.get(c"path")?, name, args)
}
fn dep<'a>(s: L<'a>, name: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    s.get(c"deps")?.get(name)?.call_plain(args)
}
fn real<'a>(s: L<'a>, p: L<'a>) -> Result<L<'a>> {
    match s.catch(|| fs(s, c"realpathSync", &[p]))? {
        Some(v) => Ok(v),
        None => path(s, c"resolve", &[p]),
    }
}
fn within<'a>(s: L<'a>, root: L<'a>, target: L<'a>) -> Result<bool> {
    let rel = path(s, c"relative", &[root, target])?;
    Ok(rel.is_string("")?
        || (!call(rel, c"startsWith", &[text(s, "..")?])?.truthy()?
            && !path(s, c"isAbsolute", &[rel])?.truthy()?))
}
fn guard_read<'a>(s: L<'a>, p: L<'a>) -> Result<L<'a>> {
    if p.kind()? != sys::ValueType::napi_string || !p.truthy()? {
        return Err(napi::Error::from_reason("path 必填"));
    }
    let abs = real(
        s,
        if path(s, c"isAbsolute", &[p])?.truthy()? {
            p
        } else {
            path(s, c"join", &[s.get(c"main")?, p])?
        },
    )?;
    let mut allowed = false;
    for r in rows(s.get(c"roots")?)? {
        if within(s, r, abs)? {
            allowed = true;
            break;
        }
    }
    if !allowed {
        return Err(napi::Error::from_reason(format!(
            "路径不在可读范围内：{}",
            fold_string(p)?
        )));
    }
    let parts = call(
        abs,
        c"split",
        &[s.get(c"ports")?.get(c"path")?.get(c"sep")?],
    )?;
    if matches(abs, SECRET_PATH)?
        || call(parts, c"includes", &[text(s, "node_modules")?])?.truthy()?
    {
        return Err(napi::Error::from_reason(format!(
            "路径被拒绝（凭据或依赖目录）：{}",
            fold_string(p)?
        )));
    }
    Ok(abs)
}
fn guard_write<'a>(s: L<'a>, p: L<'a>) -> Result<(L<'a>, L<'a>)> {
    if !s.get(c"autofix")?.truthy()? {
        return Err(napi::Error::from_reason(
            "当前为只读诊断模式，未开启 autofix",
        ));
    }
    if p.kind()? != sys::ValueType::napi_string || !p.truthy()? {
        return Err(napi::Error::from_reason("path 必填"));
    }
    let abs = path(
        s,
        c"resolve",
        &[if path(s, c"isAbsolute", &[p])?.truthy()? {
            p
        } else {
            path(s, c"join", &[s.get(c"main")?, p])?
        }],
    )?;
    let parent = real(s, path(s, c"dirname", &[abs])?)?;
    let mut root = None;
    for r in [s.get(c"worktree")?, s.get(c"main")?] {
        if r.truthy()? && within(s, r, abs)? && within(s, r, parent)? {
            root = Some(r);
            break;
        }
    }
    let root = root
        .ok_or_else(|| napi::Error::from_reason("只允许写入 main 主仓或该会话自己的 worktree"))?;
    let rel = call(
        path(s, c"relative", &[root, abs])?,
        c"split",
        &[s.get(c"ports")?.get(c"path")?.get(c"sep")?],
    )?;
    let mut bad = matches(abs, SECRET_PATH)?;
    for seg in rows(rel)? {
        if seg.is_string(".git")? || seg.is_string("node_modules")? {
            bad = true;
        }
    }
    if root.equals(s.get(c"main")?)? {
        bad |= [
            ".git",
            "node_modules",
            ".multicc-worktrees",
            "chat_history",
            "aux_runs",
            "events",
            "bridges",
            "artifacts",
            ".journal",
            "logs",
            "memories",
        ]
        .contains(&fold_string(rel.get(c"0")?)?.as_str());
    }
    if bad {
        return Err(napi::Error::from_reason(
            "该路径禁止写入（运行数据、依赖、.git、其它会话的 worktree 或凭据）",
        ));
    }
    Ok((abs, root))
}
fn where_dir<'a>(s: L<'a>, w: L<'a>) -> Result<L<'a>> {
    if w.is_string("session")? {
        let wt = s.get(c"worktree")?;
        if wt.truthy()? {
            Ok(wt)
        } else {
            real(
                s,
                if s.get(c"cwd")?.truthy()? {
                    s.get(c"cwd")?
                } else {
                    s.get(c"deps")?.get(c"repoRoot")?
                },
            )
        }
    } else {
        s.get(c"main")
    }
}
fn note(s: L<'_>, kind: &str, detail: L<'_>) -> Result<()> {
    call(
        s.get(c"actions")?,
        c"push",
        &[fields(
            s,
            &[
                ("kind", text(s, kind)?),
                ("detail", detail),
                ("at", dep(s, c"now", &[])?),
            ],
        )?],
    )?;
    Ok(())
}
fn bounded(a: L<'_>, default: f64, max: f64) -> Result<f64> {
    let n = a.global()?.get(c"Number")?.call_plain(&[a])?.number()?;
    Ok(if n == 0. || n.is_nan() { default } else { n }
        .min(max)
        .max(1.))
}
fn read_text<'a>(s: L<'a>, p: L<'a>) -> Result<L<'a>> {
    fs(s, c"readFileSync", &[p, text(s, "utf8")?])
}
fn tool<'a>(s: L<'a>, name: &str, a: L<'a>) -> Result<L<'a>> {
    match name {
        "session_info" => {
            let id = if a.get(c"sessionId")?.truthy()? {
                a.get(c"sessionId")?
            } else {
                s.get(c"deps")?.get(c"sessionId")?
            };
            let rec = dep(s, c"getSession", &[id])?;
            if rec.truthy()? {
                redact_object(rec, 0.)
            } else {
                text(s, "会话不存在")
            }
        }
        "chat_tail" => {
            let id = if a.get(c"sessionId")?.truthy()? {
                a.get(c"sessionId")?
            } else {
                s.get(c"deps")?.get(c"sessionId")?
            };
            let msgs = dep(s, c"loadHistory", &[id])?;
            let msgs = if msgs.truthy()? { msgs } else { array(s)? };
            let msgs = call(
                msgs,
                c"slice",
                &[num(s, -bounded(a.get(c"count")?, 12., 40.)?)?],
            )?;
            let out = array(s)?;
            for m in rows(msgs)? {
                let content = m.get(c"content")?;
                let content = if content.kind()? == sys::ValueType::napi_string {
                    content
                } else {
                    json_call(s, c"stringify", fallback(content, V::from(""))?)?
                };
                let line = cat(
                    s,
                    &[
                        text(s, "[")?,
                        string(m.get(c"role")?)?,
                        text(
                            s,
                            if m.get(c"error")?.truthy()? {
                                " ERROR"
                            } else {
                                ""
                            },
                        )?,
                        if m.get(c"taskType")?.truthy()? {
                            cat(s, &[text(s, " ")?, m.get(c"taskType")?])?
                        } else {
                            text(s, "")?
                        },
                        text(s, "] ")?,
                        slice(content, 0., 1200.)?,
                    ],
                )?;
                call(out, c"push", &[line])?;
            }
            clip(join(out, "\n---\n")?)
        }
        "list_dir" => {
            let abs = guard_read(s, a.get(c"path")?)?;
            let entries = fs(
                s,
                c"readdirSync",
                &[abs, fields(s, &[("withFileTypes", flag(s, true)?)])?],
            )?;
            let out = array(s)?;
            for e in rows(slice(entries, 0., 200.)?)? {
                call(
                    out,
                    c"push",
                    &[cat(
                        s,
                        &[
                            text(
                                s,
                                if call(e, c"isDirectory", &[])?.truthy()? {
                                    "d "
                                } else {
                                    "- "
                                },
                            )?,
                            e.get(c"name")?,
                        ],
                    )?],
                )?;
            }
            join(out, "\n")
        }
        "read_file" => {
            let abs = guard_read(s, a.get(c"path")?)?;
            let lines = call(read_text(s, abs)?, c"split", &[text(s, "\n")?])?;
            let n = a
                .global()?
                .get(c"Number")?
                .call_plain(&[a.get(c"offset")?])?
                .number()?;
            let off = if n.is_nan() { 0. } else { n.max(0.) };
            let lim = bounded(a.get(c"limit")?, 200., 400.)?;
            let out = array(s)?;
            for (i, l) in rows(slice(lines, off, off + lim)?)?.into_iter().enumerate() {
                call(
                    out,
                    c"push",
                    &[cat(s, &[num(s, off + i as f64 + 1.)?, text(s, "\t")?, l])?],
                )?;
            }
            clip(join(out, "\n")?)
        }
        "tail_file" => tail(s, a),
        "search_text" => search(s, a),
        "edit_file" => edit(s, a),
        "run_command" | "remove_stale_git_lock" | "kill_process" => {
            async_result(s, || async_tool(s, name, a))
        }
        "propose_issue" => {
            if !a.get(c"title")?.truthy()? || !a.get(c"body")?.truthy()? {
                return Err(napi::Error::from_reason("title 与 body 必填"));
            }
            dep(
                s,
                c"onIssueDraft",
                &[fields(
                    s,
                    &[
                        ("title", string(a.get(c"title")?)?),
                        ("body", string(a.get(c"body")?)?),
                    ],
                )?],
            )?;
            text(s, "草稿已保存，等待用户点击提交。请继续调用 finish。")
        }
        _ => text(s, "ok"),
    }
}
fn tail<'a>(s: L<'a>, a: L<'a>) -> Result<L<'a>> {
    let abs = guard_read(s, a.get(c"path")?)?;
    let size = fs(s, c"statSync", &[abs])?.get(c"size")?.number()?;
    let fd = fs(s, c"openSync", &[abs, text(s, "r")?])?;
    let out = (|| {
        let n = size.min(512. * 1024.);
        let buf = call(s.global()?.get(c"Buffer")?, c"alloc", &[num(s, n)?])?;
        fs(
            s,
            c"readSync",
            &[fd, buf, num(s, 0.)?, num(s, n)?, num(s, size - n)?],
        )?;
        let mut lines = call(
            call(buf, c"toString", &[text(s, "utf8")?])?,
            c"split",
            &[text(s, "\n")?],
        )?;
        if a.get(c"filter")?.truthy()? {
            let re = regex(s, a.get(c"filter")?, "i")?;
            let out = array(s)?;
            for l in rows(lines)? {
                if call(re, c"test", &[l])?.truthy()? {
                    call(out, c"push", &[l])?;
                }
            }
            lines = out;
        }
        clip(join(
            call(
                lines,
                c"slice",
                &[num(s, -bounded(a.get(c"lines")?, 80., 300.)?)?],
            )?,
            "\n",
        )?)
    })();
    // Clear a pending JS exception while closing; a close error takes precedence.
    let out = match out {
        Ok(v) => Ok(v),
        Err(e) => Err(match s.exception_value()? {
            Some(v) => v,
            None => error_value(s, &e.reason)?,
        }),
    };
    fs(s, c"closeSync", &[fd])?;
    out.map_err(|e| e.throw_error())
}
fn edit<'a>(s: L<'a>, a: L<'a>) -> Result<L<'a>> {
    let (abs, root) = guard_write(s, a.get(c"path")?)?;
    let body = read_text(s, abs)?;
    let old = a.get(c"old")?;
    let count = len(call(body, c"split", &[old])?)? - 1.;
    if !old.truthy()? || count != 1. {
        return Err(napi::Error::from_reason(format!(
            "old 必须恰好出现 1 次，实际 {count} 次"
        )));
    }
    let backup = s.get(c"deps")?.get(c"backupDir")?;
    let mut suffix = text(s, "")?;
    if backup.truthy()? && fs(s, c"existsSync", &[abs])?.truthy()? {
        fs(
            s,
            c"mkdirSync",
            &[backup, fields(s, &[("recursive", flag(s, true)?)])?],
        )?;
        let dest = path(
            s,
            c"join",
            &[
                backup,
                cat(
                    s,
                    &[
                        dep(s, c"now", &[])?,
                        text(s, "-")?,
                        path(s, c"basename", &[abs])?,
                    ],
                )?,
            ],
        )?;
        fs(s, c"copyFileSync", &[abs, dest])?;
        suffix = cat(s, &[text(s, " (backup ")?, dest, text(s, ")")?])?;
    }
    let replacement = function(a.get(c"new")?, "replacement", 0, 0, constant)?;
    fs(
        s,
        c"writeFileSync",
        &[abs, call(body, c"replace", &[old, replacement])?],
    )?;
    note(
        s,
        "edit_file",
        cat(
            s,
            &[
                text(
                    s,
                    if root.equals(s.get(c"main")?)? {
                        "main:"
                    } else {
                        "session:"
                    },
                )?,
                path(s, c"relative", &[root, abs])?,
                suffix,
            ],
        )?,
    )?;
    text(s, "ok")
}
fn exec<'a>(s: L<'a>, argv: L<'a>, dir: L<'a>) -> Result<L<'a>> {
    dep(s, c"exec", &[argv, dir])
}
fn argv<'a>(s: L<'a>, xs: &[&str]) -> Result<L<'a>> {
    s.from_value(&V::Array(xs.iter().map(|v| V::from(*v)).collect()))
}
fn async_tool<'a>(s: L<'a>, name: &str, a: L<'a>) -> Result<L<'a>> {
    let c = fields(s, &[("s", s), ("a", a)])?;
    match name {
        "run_command" => {
            if let Some(bad) = command(a.get(c"argv")?, s.get(c"autofix")?.truthy()?)? {
                return Err(napi::Error::from_reason(bad));
            }
            then(
                exec(s, a.get(c"argv")?, where_dir(s, a.get(c"where")?)?)?,
                c,
                |c, r| {
                    let s = c.get(c"s")?;
                    let a = c.get(c"a")?;
                    let xs = rows(a.get(c"argv")?)?
                        .into_iter()
                        .map(fold_string)
                        .collect::<Result<Vec<_>>>()?;
                    if s.get(c"autofix")?.truthy()? && xs[0] == "git" && fixing(&xs[1..]) {
                        note(
                            s,
                            "command",
                            cat(
                                s,
                                &[
                                    join(a.get(c"argv")?, " ")?,
                                    text(
                                        s,
                                        if a.get(c"where")?.is_string("session")? {
                                            " @session"
                                        } else {
                                            " @main"
                                        },
                                    )?,
                                ],
                            )?,
                        )?;
                    }
                    clip(cat(
                        s,
                        &[
                            text(s, "exit=")?,
                            string(r[0].get(c"code")?)?,
                            text(s, "\n")?,
                            string(r[0].get(c"stdout")?)?,
                            if r[0].get(c"stderr")?.truthy()? {
                                cat(s, &[text(s, "\nSTDERR:\n")?, r[0].get(c"stderr")?])?
                            } else {
                                text(s, "")?
                            },
                        ],
                    )?)
                },
            )
        }
        "remove_stale_git_lock" => {
            let dir = where_dir(s, a.get(c"where")?)?;
            c.set(c"dir", dir)?;
            then(
                exec(s, argv(s, &["git", "rev-parse", "--git-dir"])?, dir)?,
                c,
                |c, r| {
                    let s = c.get(c"s")?;
                    let dir = c.get(c"dir")?;
                    let git = path(
                        s,
                        c"resolve",
                        &[dir, call(r[0].get(c"stdout")?, c"trim", &[])?],
                    )?;
                    let lock = path(s, c"join", &[git, text(s, "index.lock")?])?;
                    if !fs(s, c"existsSync", &[lock])?.truthy()? {
                        return text(s, "没有 index.lock");
                    }
                    c.set(c"lock", lock)?;
                    then(
                        exec(s, argv(s, &["pgrep", "-fl", "git"])?, dir)?,
                        c,
                        |c, r| {
                            let s = c.get(c"s")?;
                            let lock = c.get(c"lock")?;
                            if call(
                                regex(
                                    s,
                                    text(
                                        s,
                                        "git (add|commit|merge|rebase|checkout|stash|worktree)",
                                    )?,
                                    "",
                                )?,
                                c"test",
                                &[r[0].get(c"stdout")?],
                            )?
                            .truthy()?
                            {
                                return Err(napi::Error::from_reason(
                                    "仍有 git 进程在运行，拒绝删除锁",
                                ));
                            }
                            fs(s, c"unlinkSync", &[lock])?;
                            note(s, "remove_lock", lock)?;
                            cat(s, &[text(s, "已删除 ")?, lock])
                        },
                    )
                },
            )
        }
        _ => {
            let pid = s.global()?.get(c"Number")?.call_plain(&[a.get(c"pid")?])?;
            let wt = s.get(c"worktree")?;
            if !wt.truthy()?
                || !call(s.global()?.get(c"Number")?, c"isInteger", &[pid])?.truthy()?
                || pid.number()? <= 1.
                || pid.equals(s.get(c"serverPid")?)?
                || pid.equals(s.get(c"ports")?.get(c"process")?.get(c"ppid")?)?
            {
                return Err(napi::Error::from_reason("拒绝：pid 非法或指向服务本体"));
            }
            c.set(c"pid", pid)?;
            let args = argv(s, &["lsof", "-a", "-p"])?;
            call(
                args,
                c"push",
                &[
                    string(pid)?,
                    text(s, "-d")?,
                    text(s, "cwd")?,
                    text(s, "-Fn")?,
                ],
            )?;
            then(exec(s, args, wt)?, c, |c, r| {
                let s = c.get(c"s")?;
                let mut cwd = None;
                for l in rows(call(r[0].get(c"stdout")?, c"split", &[text(s, "\n")?])?)? {
                    if call(l, c"startsWith", &[text(s, "n")?])?.truthy()? {
                        cwd = Some(call(l, c"slice", &[num(s, 1.)?])?);
                        break;
                    }
                }
                let allowed = if let Some(dir) = cwd {
                    within(s, s.get(c"worktree")?, real(s, dir)?)?
                } else {
                    false
                };
                if !allowed {
                    return Err(napi::Error::from_reason(
                        "该进程 cwd 不在会话 worktree 内，拒绝",
                    ));
                }
                let pid = c.get(c"pid")?;
                call(
                    s.get(c"ports")?.get(c"process")?,
                    c"kill",
                    &[pid, text(s, "SIGTERM")?],
                )?;
                note(s, "kill", cat(s, &[text(s, "SIGTERM ")?, pid])?)?;
                cat(s, &[text(s, "已发送 SIGTERM 给 ")?, pid])
            })
        }
    }
}
// DFS frames keep the original readdir order. Each directory/stat/read is an
// asynchronous SDK call; only V8 RegExp matching and bounded output run on JS.
fn search<'a>(s: L<'a>, a: L<'a>) -> Result<L<'a>> {
    let p = if a.get(c"path")?.truthy()? {
        a.get(c"path")?
    } else if s.get(c"cwd")?.truthy()? {
        s.get(c"cwd")?
    } else {
        s.get(c"deps")?.get(c"repoRoot")?
    };
    let root = guard_read(s, p)?;
    let re = regex(s, a.get(c"pattern")?, "i")?;
    let c = fields(
        s,
        &[
            ("s", s),
            ("root", root),
            ("re", re),
            ("hits", array(s)?),
            ("stack", array(s)?),
        ],
    )?;
    let job = search_dir(c, root, 0.)?;
    then(job, c, |c, _| {
        let hits = join(c.get(c"hits")?, "\n")?;
        clip(if hits.truthy()? {
            hits
        } else {
            text(c, "无命中")?
        })
    })
}
fn afs<'a>(c: L<'a>, method: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    call(
        c.get(c"s")?.get(c"ports")?.get(c"fs")?.get(c"promises")?,
        method,
        args,
    )
}
fn search_dir<'a>(c: L<'a>, dir: L<'a>, depth: f64) -> Result<L<'a>> {
    let ctx = fields(c, &[("c", c), ("dir", dir), ("depth", num(c, depth)?)])?;
    let read = async_result(c, || {
        afs(
            c,
            c"readdir",
            &[dir, fields(c, &[("withFileTypes", flag(c, true)?)])?],
        )
    })?;
    // Recover only this readdir, never a later traversal or final serialization.
    let read = recover(read, c, |c, _| array(c))?;
    then(read, ctx, |ctx, a| {
        let c = ctx.get(c"c")?;
        let frame = fields(
            c,
            &[
                ("dir", ctx.get(c"dir")?),
                ("depth", ctx.get(c"depth")?),
                ("entries", a[0]),
                ("index", num(c, 0.)?),
            ],
        )?;
        call(c.get(c"stack")?, c"push", &[frame])?;
        search_next(c, &mut [])
    })
}
fn search_next<'a>(c: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let stack = c.get(c"stack")?;
    let s = c.get(c"s")?;
    while len(stack)? > 0. {
        if len(c.get(c"hits")?)? >= 60. {
            return undef(c);
        }
        let frame = stack.get_key(num(c, len(stack)? - 1.)?)?;
        let index = frame.get(c"index")?.number()?;
        let entries = frame.get(c"entries")?;
        if index >= len(entries)? {
            call(stack, c"pop", &[])?;
            continue;
        }
        frame.set(c"index", num(c, index + 1.)?)?;
        let entry = entries.get_key(num(c, index)?)?;
        let name = entry.get(c"name")?;
        if name.is_string("node_modules")? || name.is_string(".git")? {
            continue;
        }
        let full = path(s, c"join", &[frame.get(c"dir")?, name])?;
        if matches(full, SECRET_PATH)? {
            continue;
        }
        if call(entry, c"isDirectory", &[])?.truthy()? {
            let depth = frame.get(c"depth")?.number()? + 1.;
            if depth <= 8. {
                return search_dir(c, full, depth);
            }
        } else if call(entry, c"isFile", &[])?.truthy()? {
            let ctx = fields(c, &[("c", c), ("full", full)])?;
            let job = async_result(c, || afs(c, c"stat", &[full]))?;
            let job = then(job, ctx, |ctx, a| {
                let c = ctx.get(c"c")?;
                if a[0].get(c"size")?.number()? > 1024. * 1024. {
                    return undef(c);
                }
                then(
                    afs(c, c"readFile", &[ctx.get(c"full")?, text(c, "utf8")?])?,
                    ctx,
                    |ctx, a| {
                        let c = ctx.get(c"c")?;
                        let hits = c.get(c"hits")?;
                        let lines = call(a[0], c"split", &[text(c, "\n")?])?;
                        for (i, l) in rows(lines)?.into_iter().enumerate() {
                            if len(hits)? < 60. && call(c.get(c"re")?, c"test", &[l])?.truthy()? {
                                let relative = path(
                                    c.get(c"s")?,
                                    c"relative",
                                    &[c.get(c"root")?, ctx.get(c"full")?],
                                )?;
                                call(
                                    hits,
                                    c"push",
                                    &[cat(
                                        c,
                                        &[
                                            relative,
                                            text(c, &format!(":{}: ", i + 1))?,
                                            slice(call(l, c"trim", &[])?, 0., 200.)?,
                                        ],
                                    )?],
                                )?;
                            }
                        }
                        undef(c)
                    },
                )
            })?;
            let job = recover(job, c, |c, _| undef(c))?;
            return then(job, c, search_next);
        }
    }
    undef(c)
}
fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let d = pick(
        a[0],
        &[
            c"sessionId",
            c"getSession",
            c"loadHistory",
            c"cwdOf",
            c"repoRoot",
            c"dataDir",
            c"logDirs",
            c"autofix",
            c"serverPid",
            c"backupDir",
            c"exec",
            c"now",
            c"onIssueDraft",
        ],
    )?;
    for (key, value) in [
        (c"logDirs", array(p)?),
        (c"autofix", flag(p, false)?),
        (c"serverPid", p.get(c"process")?.get(c"pid")?),
        (c"exec", p.get(c"run")?),
        (c"now", p.global()?.get(c"Date")?.get(c"now")?),
        (
            c"onIssueDraft",
            function(p, "onIssueDraft", 0, 0, |p, _| undef(p))?,
        ),
    ] {
        d.set(key, with_default(d.get(key)?, value)?)?;
    }
    let s = fields(
        p,
        &[
            ("ports", p),
            ("deps", d),
            ("autofix", d.get(c"autofix")?),
            ("serverPid", d.get(c"serverPid")?),
            ("actions", array(p)?),
        ],
    )?;
    let session = dep(s, c"getSession", &[d.get(c"sessionId")?])?;
    let session = if session.truthy()? {
        session
    } else {
        fields(p, &[])?
    };
    let cwd = if d.get(c"cwdOf")?.truthy()? {
        dep(s, c"cwdOf", &[d.get(c"sessionId")?])?
    } else {
        null(p)?
    };
    s.set(c"cwd", cwd)?;
    let wt = session.get(c"worktreePath")?;
    let wt = if wt.truthy()? { real(s, wt)? } else { null(s)? };
    s.set(c"worktree", wt)?;
    s.set(c"main", real(s, d.get(c"repoRoot")?)?)?;
    let roots = array(p)?;
    for r in [d.get(c"repoRoot")?, cwd, wt, d.get(c"dataDir")?]
        .into_iter()
        .chain(rows(d.get(c"logDirs")?)?)
    {
        if r.truthy()? {
            call(roots, c"push", &[real(s, r)?])?;
        }
    }
    s.set(c"roots", roots)?;
    let tools = json_call(
        p,
        c"parse",
        text(p, include_str!("doctor_tools_schema.json"))?,
    )?;
    let out = array(p)?;
    for t in rows(tools)? {
        let name = fold_string(t.get(c"name")?)?;
        if ["edit_file", "remove_stale_git_lock", "kill_process"].contains(&name.as_str())
            && !s.get(c"autofix")?.truthy()?
        {
            continue;
        }
        let c = fields(s, &[("s", s), ("name", t.get(c"name")?)])?;
        let run = function(c, "run", if name == "finish" { 0 } else { 1 }, 1, |c, a| {
            tool(c.get(c"s")?, &fold_string(c.get(c"name")?)?, a[0])
        })?;
        t.set(c"run", run)?;
        call(out, c"push", &[t])?;
    }
    fields(p, &[("tools", out), ("actions", s.get(c"actions")?)])
}
#[napi]
pub fn doctor_tools_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(defaulted_methods(
        p,
        &[
            ("createDoctorTools", 1, 1, create),
            ("checkCommand", 2, 2, |p, a| {
                match command(a[0], a[1].truthy()?)? {
                    Some(s) => text(p, &s),
                    None => null(p),
                }
            }),
            ("redact", 1, 1, |_, a| redact(a[0])),
            ("redactObject", 1, 2, |p, a| {
                let depth = with_default(a[1], num(p, 0.)?)?.number()?;
                redact_object(a[0], depth)
            }),
        ],
    )?
    .raw())
}
