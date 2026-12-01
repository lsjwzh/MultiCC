//! Synchronous detached job owner. Node ports retain child_process event/descriptor
//! semantics and injectable fs/path transports; all validation, durable-write
//! ordering, recovery and cancellation decisions are made here. These ports can
//! retire once callers no longer inject Node filesystems or ChildProcess objects.
use crate::host_api::*;
use multicc_core::js::JsString;
use napi_derive::napi;
const DONE: &str = "__MULTICC_DETACHED_DONE__";
// Keep JavaScript UTF-16 intact until the Node process transport encodes it.
fn push_quoted(out: &mut JsString, value: L<'_>) -> Result<()> {
    out.push_str("'");
    for &unit in string(value)?.coerce_string()?.as_units() {
        if unit == u16::from(b'\'') {
            out.push_str("'\"'\"'");
        } else {
            out.push_unit(unit);
        }
    }
    out.push_str("'");
    Ok(())
}
fn id(v: L<'_>) -> Result<L<'_>> {
    let v = string(fallback(v, "".into())?)?;
    // Use the host RegExp semantics, including the final-line-terminator $ rule.
    let pattern = v
        .global()?
        .get(c"RegExp")?
        .construct(&[text(v, r"^d_[A-Za-z0-9_-]{4,80}$")?])?;
    if !call(pattern, c"test", &[v])?.truthy()? {
        return Err(error_value(v, "invalid detached task id")?.throw_error());
    }
    Ok(v)
}
fn fs<'a>(s: L<'a>, method: &std::ffi::CStr, a: &[L<'a>]) -> Result<L<'a>> {
    call(s.get(c"fs")?, method, a)
}
fn paths<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let id = id(a[0])?;
    let path = s.get(c"path")?;
    let dir = call(path, c"join", &[s.get(c"root")?, id])?;
    let out = fields(s, &[("id", id), ("dir", dir)])?;
    for (key, name) in [
        (c"logPath", "output.log"),
        (c"donePath", "done"),
        (c"metaPath", "meta.json"),
        (c"startedPath", "started"),
        (c"pidPath", "pid"),
    ] {
        out.set(key, call(path, c"join", &[dir, text(s, name)?])?)?;
    }
    Ok(out)
}
fn poll<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let mut command = JsString::from("if [ -f ");
    push_quoted(&mut command, a[1])?;
    command.push_str(" ]; then cat ");
    push_quoted(&mut command, a[1])?;
    command.push_str("; echo '----- output tail -----'; tail -c 3000 ");
    push_quoted(&mut command, a[0])?;
    command.push_str(" 2>/dev/null; fi");
    s.from_value(&V::String(command))
}
fn read<'a>(s: L<'a>, p: L<'a>) -> Result<L<'a>> {
    fs(s, c"readFileSync", &[p, text(s, "utf8")?])
}
fn meta<'a>(s: L<'a>, p: L<'a>) -> Result<L<'a>> {
    Ok(s.catch(|| json_call(s, c"parse", read(s, p)?))?
        .unwrap_or(null(s)?))
}
fn safe(v: L<'_>) -> Result<bool> {
    call(v.global()?.get(c"Number")?, c"isSafeInteger", &[v])?.truthy()
}
fn alive<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let pid = num(s, a[0].explicit_number()?)?;
    if !safe(pid)? || pid.number()? <= 0. {
        return flag(s, false);
    }
    flag(
        s,
        s.catch(|| {
            call(
                s.get(c"host")?.get(c"process")?,
                c"kill",
                &[pid, num(s, 0.)?],
            )
        })?
        .is_some(),
    )
}
fn status<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let p = paths(s, a)?;
    let m = meta(s, p.get(c"metaPath")?)?;
    if !m.truthy()? {
        return null(s);
    }
    let started = fs(s, c"existsSync", &[p.get(c"startedPath")?])?;
    let pid = s
        .catch(|| {
            let n = num(
                s,
                call(read(s, p.get(c"pidPath")?)?, c"trim", &[])?.explicit_number()?,
            )?;
            if safe(n)? && n.number()? > 0. {
                Ok(n)
            } else {
                null(s)
            }
        })?
        .unwrap_or(null(s)?);
    let pid = if pid.truthy()? {
        pid
    } else {
        let v = m.get(c"pid")?;
        if safe(v)? {
            v
        } else {
            null(s)?
        }
    };
    let mut done = false;
    let mut exit = null(s)?;
    s.catch(|| {
        let content = read(s, p.get(c"donePath")?)?;
        done = call(content, c"includes", &[text(s, DONE)?])?.truthy()?;
        let regex = s
            .global()?
            .get(c"RegExp")?
            .construct(&[text(s, r"exit=(-?\d+)")?])?;
        let matched = call(content, c"match", &[regex])?;
        if matched.truthy()? {
            exit = num(s, matched.element(1)?.explicit_number()?)?;
        }
        undef(s)
    })?;
    let tail = s
        .catch(|| call(read(s, p.get(c"logPath")?)?, c"slice", &[num(s, -3000.)?]))?
        .unwrap_or(text(s, "")?);
    let running = !done
        && started.truthy()?
        && pid.truthy()?
        && s.get(c"alive")?.call_plain(&[pid])?.truthy()?;
    fields(
        s,
        &[
            ("id", p.get(c"id")?),
            ("label", fallback(m.get(c"label")?, V::Null)?),
            ("command", m.get(c"command")?),
            ("cwd", m.get(c"cwd")?),
            ("startedAt", m.get(c"startedAt")?),
            ("started", started),
            ("pid", pid),
            ("running", flag(s, running)?),
            ("done", flag(s, done)?),
            ("exitCode", exit),
            ("logPath", p.get(c"logPath")?),
            ("logTail", tail),
        ],
    )
}
fn private_dir<'a>(s: L<'a>, dir: L<'a>) -> Result<()> {
    fs(
        s,
        c"mkdirSync",
        &[
            dir,
            fields(
                s,
                &[
                    ("recursive", flag(s, true)?),
                    ("mode", num(s, 0o700 as f64)?),
                ],
            )?,
        ],
    )?;
    fs(s, c"chmodSync", &[dir, num(s, 0o700 as f64)?])?;
    Ok(())
}
// Durable metadata writer: legacy ~/.multicc/detached remains a supported root.
fn write_meta<'a>(s: L<'a>, p: L<'a>, requested: L<'a>) -> Result<L<'a>> {
    private_dir(s, s.get(c"root")?)?;
    private_dir(s, p.get(c"dir")?)?;
    let file = p.get(c"metaPath")?;
    let existing = meta(s, file)?;
    if existing.truthy()? {
        if !existing
            .get(c"command")?
            .equals(requested.get(c"command")?)?
            || !existing.get(c"cwd")?.equals(requested.get(c"cwd")?)?
        {
            let err = error_value(
                s,
                &format!(
                    "detached task {} already exists with different content",
                    fold_string(p.get(c"id")?)?
                ),
            )?;
            err.set(c"code", text(s, "DETACHED_ID_CONFLICT")?)?;
            err.set(c"statusCode", num(s, 409.)?)?;
            return Err(err.throw_error());
        }
        fs(s, c"chmodSync", &[file, num(s, 0o600 as f64)?])?;
        return Ok(existing);
    }
    let fd = fs(
        s,
        c"openSync",
        &[file, text(s, "wx")?, num(s, 0o600 as f64)?],
    )?;
    let result = (|| {
        let json = call(
            s.global()?.get(c"JSON")?,
            c"stringify",
            &[requested, null(s)?, num(s, 2.)?],
        )?;
        fs(
            s,
            c"writeFileSync",
            &[
                fd,
                text(s, &format!("{}\n", fold_string(json)?))?,
                text(s, "utf8")?,
            ],
        )
    })();
    let pending = s.exception_value()?;
    let close = fs(s, c"closeSync", &[fd]);
    close?;
    if let Some(e) = pending {
        return Err(e.throw_error());
    }
    result?;
    fs(s, c"chmodSync", &[file, num(s, 0o600 as f64)?])?;
    Ok(requested)
}
fn wrapper<'a>(paths: L<'a>, command: L<'a>) -> Result<JsString> {
    let mut script = JsString::from("umask 077\nif ( set -C; : > ");
    push_quoted(&mut script, paths.get(c"startedPath")?)?;
    script.push_str(" ) 2>/dev/null; then\n  printf '%s\\n' \"$$\" > ");
    push_quoted(&mut script, paths.get(c"pidPath")?)?;
    script.push_str("\n  (\n");
    script.push(&command.coerce_string()?);
    script.push_str("\n)\n  __mc_code=$?\n  __mc_tmp=");
    push_quoted(&mut script, paths.get(c"donePath")?)?;
    script.push_str(".tmp.$$\n  printf '%s exit=%s\\n' '");
    script.push_str(DONE);
    script.push_str("' \"$__mc_code\" > \"$__mc_tmp\"\n  mv -f \"$__mc_tmp\" ");
    push_quoted(&mut script, paths.get(c"donePath")?)?;
    script.push_str("\nfi\n");
    Ok(script)
}
fn launch<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let opts = default_object(a[0])?;
    let host = s.get(c"host")?;
    let mut raw_id = opts.get(c"id")?;
    if raw_id.undefined()? {
        let bytes = call(host.get(c"crypto")?, c"randomBytes", &[num(s, 10.)?])?;
        raw_id = text(
            s,
            &format!(
                "d_{}",
                fold_string(call(bytes, c"toString", &[text(s, "hex")?])?)?
            ),
        )?;
    }
    let id = id(raw_id)?;
    let cmd = opts.get(c"command")?.clean_text()?;
    if !cmd.truthy()? {
        return Err(error_value(s, "command required")?.throw_error());
    }
    let home = host.get(c"homedir")?.call_plain(&[])?;
    let workdir = fallback(opts.get(c"cwd")?, V::Undefined)?;
    let workdir = if workdir.undefined()? { home } else { workdir };
    let is_dir = s
        .catch(|| call(fs(s, c"statSync", &[workdir])?, c"isDirectory", &[]))?
        .map(|v| v.truthy())
        .transpose()?
        .unwrap_or(false);
    let spawn_cwd = if is_dir { workdir } else { home };
    if !spawn_cwd.equals(workdir)? {
        call(
            s.global()?.get(c"console")?,
            c"warn",
            &[text(
                s,
                &format!(
                    "[multicc/detached] workspace {} missing for {}; falling back to {}",
                    fold_string(workdir)?,
                    fold_string(id)?,
                    fold_string(spawn_cwd)?
                ),
            )?],
        )?;
    }
    let p = paths(s, &mut [id])?;
    let m = write_meta(
        s,
        p,
        fields(
            s,
            &[
                ("id", id),
                ("label", fallback(opts.get(c"label")?, V::Null)?),
                ("command", cmd),
                ("cwd", workdir),
                ("startedAt", num(s, now(s)?.explicit_number()?)?),
            ],
        )?,
    )?;
    let existing = status(s, &mut [id])?;
    let out = fields(s, &[])?;
    out.spread_from(p)?;
    let reused = existing.truthy()?
        && (existing.get(c"started")?.truthy()? || existing.get(c"done")?.truthy()?);
    if reused {
        out.spread_from(existing)?;
    } else {
        let wrapper = wrapper(p, cmd)?;
        let fd = fs(
            s,
            c"openSync",
            &[p.get(c"logPath")?, text(s, "a")?, num(s, 0o600 as f64)?],
        )?;
        let result = (|| {
            let args = array(s)?;
            args.set_element(0, text(s, "-c")?)?;
            args.set_element(1, s.from_value(&V::String(wrapper))?)?;
            let stdio = array(s)?;
            stdio.set_element(0, text(s, "ignore")?)?;
            stdio.set_element(1, fd)?;
            stdio.set_element(2, fd)?;
            s.get(c"spawn")?.call_plain(&[
                text(s, "/bin/sh")?,
                args,
                fields(
                    s,
                    &[
                        ("cwd", spawn_cwd),
                        ("detached", flag(s, true)?),
                        ("stdio", stdio),
                        ("env", host.get(c"process")?.get(c"env")?),
                    ],
                )?,
            ])
        })();
        let pending = s.exception_value()?;
        s.catch(|| fs(s, c"closeSync", &[fd]))?;
        if let Some(e) = pending {
            return Err(e.throw_error());
        }
        let child = result?;
        if child.truthy()? && callable(child.get(c"unref")?)? {
            call(child, c"unref", &[])?;
        }
        if child.truthy()? && callable(child.get(c"on")?)? {
            call(
                child,
                c"on",
                &[
                    text(s, "error")?,
                    function(id, "spawnError", 1, 1, |id, a| {
                        call(
                            id.global()?.get(c"console")?,
                            c"error",
                            &[text(
                                id,
                                &format!(
                                    "[multicc/detached] spawn failed for {}: {}",
                                    fold_string(id)?,
                                    fold_string(a[0].get(c"message")?)?
                                ),
                            )?],
                        )
                    })?,
                ],
            )?;
        }
        for k in [c"label", c"command", c"cwd", c"startedAt"] {
            out.set(k, m.get(k)?)?;
        }
        out.set(
            c"pid",
            if child.truthy()? {
                child.get(c"pid")?
            } else {
                child
            },
        )?;
        out.set(c"started", flag(s, true)?)?;
        out.set(c"running", flag(s, true)?)?;
        out.set(c"done", flag(s, false)?)?;
    }
    out.set(
        c"pollCmd",
        poll(s, &mut [p.get(c"logPath")?, p.get(c"donePath")?])?,
    )?;
    out.set(c"doneMarker", text(s, DONE)?)?;
    out.set(c"reused", flag(s, reused)?)?;
    Ok(out)
}
fn cancel<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let current = status(s, a)?;
    if !current.truthy()? {
        return fields(
            s,
            &[("ok", flag(s, false)?), ("code", text(s, "not_found")?)],
        );
    }
    let pid = current.get(c"pid")?;
    if !current.get(c"running")?.truthy()? || !pid.truthy()? {
        return fields(s, &[("ok", flag(s, true)?), ("idempotent", flag(s, true)?)]);
    }
    let kill = s.get(c"kill")?;
    if s.catch(|| kill.call_plain(&[num(s, -pid.number()?)?, text(s, "SIGTERM")?]))?
        .is_none()
    {
        s.catch(|| kill.call_plain(&[pid, text(s, "SIGTERM")?]))?;
    }
    fields(
        s,
        &[
            ("ok", flag(s, true)?),
            ("idempotent", flag(s, false)?),
            ("pid", pid),
        ],
    )
}
fn list<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let rows = array(s)?;
    // The filter is inside the catch in the original public contract.
    let ids = s.catch(|| {
        let ids = fs(s, c"readdirSync", &[s.get(c"root")?])?;
        call(
            ids,
            c"filter",
            &[function(s, "isJob", 1, 1, |s, a| {
                call(a[0], c"startsWith", &[text(s, "d_")?])
            })?],
        )
    })?;
    let Some(ids) = ids else {
        return Ok(rows);
    };
    for i in 0..ids.get(c"length")?.number()? as u32 {
        if let Some(row) = s.catch(|| status(s, &mut [ids.element(i)?]))? {
            if row.truthy()? {
                call(rows, c"push", &[row])?;
            }
        }
    }
    call(
        rows,
        c"sort",
        &[function(s, "newest", 2, 2, |s, a| {
            num(
                s,
                fallback(a[1].get(c"startedAt")?, V::Number(0.0))?.number()?
                    - fallback(a[0].get(c"startedAt")?, V::Number(0.0))?.number()?,
            )
        })?],
    )?;
    let rows = call(
        rows,
        c"slice",
        &[num(s, 0.)?, with_default(a[0], num(s, 50.)?)?],
    )?;
    for i in 0..rows.get(c"length")?.number()? as u32 {
        rows.element(i)?.delete(c"logTail")?;
    }
    Ok(rows)
}
fn create<'a>(host: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let o = default_object(a[0])?;
    let path = with_default(o.get(c"pathImpl")?, host.get(c"path")?)?;
    let root = call(
        path,
        c"resolve",
        &[with_default(o.get(c"baseDir")?, host.get(c"legacyRoot")?)?],
    )?;
    let s = fields(
        host,
        &[
            ("host", host),
            ("root", root),
            ("path", path),
            ("fs", with_default(o.get(c"fsImpl")?, host.get(c"fs")?)?),
            (
                "spawn",
                with_default(o.get(c"spawnImpl")?, host.get(c"spawn")?)?,
            ),
            (
                "now",
                with_default(o.get(c"now")?, host.global()?.get(c"Date")?.get(c"now")?)?,
            ),
            (
                "kill",
                with_default(o.get(c"killImpl")?, host.get(c"kill")?)?,
            ),
        ],
    )?;
    s.set(
        c"alive",
        with_default(
            o.get(c"isProcessAlive")?,
            function(s, "isProcessAlive", 1, 1, alive)?,
        )?,
    )?;
    let api = fields(s, &[("BASE_DIR", root), ("DONE_MARKER", text(s, DONE)?)])?;
    api.spread_from(defaulted_methods(
        s,
        &[
            ("launch", 0, 1, launch),
            ("status", 1, 1, status),
            ("list", 0, 1, list),
            ("cancel", 1, 1, cancel),
            ("buildPollCmd", 2, 2, poll),
            ("jobPaths", 1, 1, paths),
        ],
    )?)?;
    api.freeze()
}
#[napi]
pub fn detached_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let host = L::new(&env, ports);
    let home = host.get(c"homedir")?.call_plain(&[])?;
    let legacy = call(
        host.get(c"path")?,
        c"join",
        &[home, text(host, ".multicc")?, text(host, "detached")?],
    )?;
    host.set(c"legacyRoot", legacy)?;
    let out = fields(host, &[])?;
    out.spread_from(create(
        host,
        &mut [fields(host, &[("baseDir", host.get(c"defaultRoot")?)])?],
    )?)?;
    out.set(c"BASE_DIR", host.get(c"defaultRoot")?)?;
    out.set(c"LEGACY_BASE_DIR", legacy)?;
    out.set(
        c"createDetached",
        function(host, "createDetached", 0, 1, create)?,
    )?;
    Ok(out.raw())
}
