//! CDP gateway provisioning policy. Host ports only supply Node IO and clocks.
use crate::host_api::*;
use napi_derive::napi;
use std::ffi::CStr;
fn opt<'a>(o: L<'a>, p: L<'a>, k: &CStr) -> Result<L<'a>> {
    with_default(o.get(k)?, p.get(k)?)
}
fn env<'a>(p: L<'a>, e: L<'a>) -> Result<L<'a>> {
    with_default(e, p.get(c"env")?)
}
fn disabled(e: L<'_>, auto: bool) -> Result<bool> {
    for k in [c"MULTICC_CDP_GATEWAY", c"MULTICC_CDP_AUTOSTART"]
        .into_iter()
        .take(if auto { 2 } else { 1 })
    {
        if call(string(fallback(e.get(k)?, V::from(""))?)?, c"trim", &[])?.is_string("0")? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn sanitize(v: L<'_>) -> Result<L<'_>> {
    let v = string(fallback(v, V::from(""))?)?;
    let re = v
        .global()?
        .get(c"RegExp")?
        .construct(&[text(v, "[^A-Za-z0-9._-]")?, text(v, "g")?])?;
    fallback(
        call(v, c"replace", &[re, text(v, "_")?])?,
        V::from("default"),
    )
}
fn paths<'a>(p: L<'a>, e: L<'a>, o: L<'a>) -> Result<L<'a>> {
    let o = default_object(o)?;
    let home = o.get(c"home")?;
    let home = if home.undefined()? {
        call(p.get(c"os")?, c"homedir", &[])?
    } else {
        home
    };
    let platform = with_default(o.get(c"platform")?, p.get(c"platform")?)?;
    let win = platform.is_string("win32")?;
    let path = p.get(c"path")?.get(if win { c"win32" } else { c"posix" })?;
    let base = e.get(if win { c"USERPROFILE" } else { c"HOME" })?;
    let base = if base.truthy()? { base } else { home };
    let dir = e.get(c"MULTICC_CDP_DIR")?;
    let dir = if dir.truthy()? {
        dir
    } else {
        call(
            path,
            c"join",
            &[base, text(p, ".multicc")?, text(p, "cdpd")?],
        )?
    };
    let socket = e.get(c"MULTICC_CDP_SOCK")?;
    let socket = if socket.truthy()? {
        socket
    } else if win {
        let user = e.get(c"USERNAME")?;
        let user = if user.truthy()? {
            user
        } else {
            call(p, c"safeUserName", &[])?
        };
        text(
            p,
            &format!(r"\\.\pipe\multicc-cdpd-{}", fold_string(sanitize(user)?)?),
        )?
    } else {
        call(path, c"join", &[dir, text(p, "cdp.sock")?])?
    };
    let out = fields(p, &[("dir", dir), ("socket", socket)])?;
    for (k, v) in [
        (c"lock", "cdpd.lock"),
        (c"log", "cdpd.log"),
        (c"endpoint", "endpoint.json"),
    ] {
        out.set(k, call(path, c"join", &[dir, text(p, v)?])?)?;
    }
    Ok(out)
}
fn binary<'a>(p: L<'a>, e: L<'a>) -> Result<L<'a>> {
    let b = e.get(c"MULTICC_CDP_BIN")?;
    if b.truthy()? {
        return Ok(b);
    }
    let path = p.get(c"path")?;
    let addon = e.get(c"MULTICC_RUST_ADDON")?;
    let addon = if addon.truthy()? {
        addon
    } else {
        let root = e.get(c"MULTICC_RUST_PREBUILT_DIR")?;
        let root = if root.truthy()? {
            root
        } else {
            p.get(c"prebuilt")?
        };
        call(
            path,
            c"join",
            &[
                root,
                text(
                    p,
                    &format!(
                        "{}-{}",
                        fold_string(p.get(c"platform")?)?,
                        fold_string(p.get(c"arch")?)?
                    ),
                )?,
                text(p, "multicc_core.node")?,
            ],
        )?
    };
    call(
        path,
        c"join",
        &[call(path, c"dirname", &[addon])?, p.get(c"binName")?],
    )
}
fn protocol(v: L<'_>) -> Result<L<'_>> {
    if v.truthy()? && v.get(c"ok")?.is_true()? {
        for k in [c"protocol", c"version"] {
            let n = v.get(k)?;
            if call(v.global()?.get(c"Number")?, c"isInteger", &[n])?.truthy()? {
                return Ok(n);
            }
        }
    }
    num(v, 0.)
}
fn daemon(e: L<'_>) -> Result<L<'_>> {
    let out = fields(e, &[])?;
    let entries = call(e.global()?.get(c"Object")?, c"entries", &[e])?;
    entries.for_each(|entry| {
        let k = entry.element(0)?;
        let v = entry.element(1)?;
        let key = fold_string(k)?;
        if !v.undefined()?
            && (key.starts_with("MULTICC_CDP_")
                || [
                    "HOME",
                    "USERPROFILE",
                    "LOCALAPPDATA",
                    "APPDATA",
                    "USERNAME",
                    "PATH",
                    "TMPDIR",
                    "TEMP",
                    "TMP",
                    "LANG",
                    "SystemRoot",
                    "SYSTEMROOT",
                ]
                .contains(&key.as_str()))
        {
            out.define_key(k, v)?;
        }
        Ok(())
    })?;
    Ok(out)
}
fn version<'a>(p: L<'a>, file: L<'a>, o: L<'a>) -> Result<L<'a>> {
    async_result(p, || {
        let o = default_object(o)?;
        let run = opt(o, p, c"run")?;
        let fs = opt(o, p, c"fileSystem")?;
        let Some(stamp) = p.catch(|| call(fs, c"statSync", &[file])?.get(c"mtimeMs"))? else {
            return null(p);
        };
        let cache = p.get(c"cache")?;
        let old = call(cache, c"get", &[file])?;
        if old.truthy()? && old.get(c"stamp")?.equals(stamp)? {
            return old.get(c"value");
        }
        let s = fields(p, &[("ports", p), ("file", file), ("stamp", stamp)])?;
        then(run.call_plain(&[file])?, s, |s, a| {
            let stdout = call(
                string(fallback(a[0].get(c"stdout")?, V::from(""))?)?,
                c"trim",
                &[],
            )?;
            let re = s
                .global()?
                .get(c"RegExp")?
                .construct(&[text(s, r"^multicc-cdpd (\d+) (\S+)")?])?;
            let m = call(re, c"exec", &[stdout])?;
            let value = if m.truthy()? {
                fields(
                    s,
                    &[
                        ("protocol", num(s, m.element(1)?.explicit_number()?)?),
                        ("version", m.element(2)?),
                    ],
                )?
            } else {
                null(s)?
            };
            call(
                s.get(c"ports")?.get(c"cache")?,
                c"set",
                &[
                    s.get(c"file")?,
                    fields(s, &[("stamp", s.get(c"stamp")?), ("value", value)])?,
                ],
            )?;
            Ok(value)
        })
    })
}
fn request<'a>(p: L<'a>, body: L<'a>, o: L<'a>) -> Result<L<'a>> {
    let o = default_object(o)?;
    let e = env(p, o.get(c"env")?)?;
    let owner = fields(p, &[("ports", p), ("env", e)])?;
    let socket = function(owner, "socketPath", 0, 0, |s, _| {
        paths(s.get(c"ports")?, s.get(c"env")?, undef(s)?)?.get(c"socket")
    })?;
    call(
        p,
        c"request",
        &[
            body,
            socket,
            opt(o, p, c"netModule")?,
            with_default(o.get(c"timeoutMs")?, num(p, 1500.)?)?,
        ],
    )
}
fn ping(s: L<'_>) -> Result<L<'_>> {
    request(s.get(c"ports")?, fields(s, &[("op", text(s, "ping")?)])?, s)
}
fn inspect(s: L<'_>) -> Result<L<'_>> {
    let p = s.get(c"ports")?;
    let e = s.get(c"env")?;
    let b = binary(p, e)?;
    let present = s
        .catch(|| call(call(s.get(c"fs")?, c"statSync", &[b])?, c"isFile", &[]))?
        .unwrap_or(flag(s, false)?);
    fields(
        s,
        &[
            ("binary", b),
            ("binaryPresent", present),
            ("paths", paths(p, e, undef(p)?)?),
            ("disabled", flag(s, disabled(e, true)?)?),
        ],
    )
}
fn skip<'a>(s: L<'a>, reason: &str) -> Result<L<'a>> {
    fields(
        s,
        &[("action", text(s, "skip")?), ("reason", text(s, reason)?)],
    )
}
fn running(s: L<'_>) -> Result<L<'_>> {
    let pong = s.get(c"pong")?;
    fields(
        s,
        &[
            ("action", text(s, "already-running")?),
            ("pid", pong.get(c"pid")?),
            ("version", pong.get(c"version")?),
        ],
    )
}
fn incompatible(s: L<'_>) -> Result<L<'_>> {
    let out = skip(s, "incompatible-running")?;
    out.set(c"protocol", protocol(s.get(c"pong")?)?)?;
    Ok(out)
}
fn log(s: L<'_>, warn: bool, message: &str) -> Result<()> {
    let logger = s.get(c"logger")?;
    let f = logger.get(if warn { c"warn" } else { c"log" })?;
    if !f.nullish()? {
        f.call(logger, &[text(s, message)?])?;
    }
    Ok(())
}
fn wait(s: L<'_>, next: Action) -> Result<L<'_>> {
    then(s.get(c"wait")?.call_plain(&[num(s, 100.)?])?, s, next)
}
fn start(s: L<'_>) -> Result<L<'_>> {
    let state = s.get(c"state")?;
    let b = state.get(c"binary")?;
    if !state.get(c"binaryPresent")?.truthy()? {
        let out = skip(s, "binary-missing")?;
        out.set(c"binary", b)?;
        return Ok(out);
    }
    let shipped = s.get(c"shipped")?;
    if shipped.truthy()? && !shipped.get(c"protocol")?.is_number(2.)? {
        let out = skip(s, "binary-protocol-mismatch")?;
        out.set(c"protocol", shipped.get(c"protocol")?)?;
        return Ok(out);
    }
    let dir = state.get(c"paths")?.get(c"dir")?;
    s.catch(|| {
        call(
            s.get(c"fs")?,
            c"mkdirSync",
            &[
                dir,
                fields(s, &[("recursive", flag(s, true)?), ("mode", num(s, 448.)?)])?,
            ],
        )
    })?;
    let args = array(s)?;
    call(args, c"push", &[text(s, "serve")?])?;
    let child = s.get(c"spawnFn")?.call_plain(&[
        b,
        args,
        fields(
            s,
            &[
                ("detached", flag(s, true)?),
                ("stdio", text(s, "ignore")?),
                ("cwd", dir),
                ("env", daemon(s.get(c"env")?)?),
                ("windowsHide", flag(s, true)?),
            ],
        )?,
    ])?;
    call(
        child,
        c"on",
        &[
            text(s, "error")?,
            function(s, "startError", 1, 1, |s, a| {
                log(
                    s,
                    true,
                    &format!(
                        "[cdpd] start failed: {}",
                        fold_string(a[0].get(c"message")?)?
                    ),
                )?;
                undef(s)
            })?,
        ],
    )?;
    call(child, c"unref", &[])?;
    s.set(
        c"deadline",
        call(s.get(c"ports")?, c"deadline", &[s.get(c"startTimeoutMs")?])?,
    )?;
    poll_start(s, &mut [])
}
fn finish_start<'a>(s: L<'a>, started: L<'a>) -> Result<L<'a>> {
    let state = s.get(c"state")?;
    let paths = state.get(c"paths")?;
    if started.truthy()? {
        log(
            s,
            false,
            &format!(
                "[cdpd] CDP gateway started (pid {})",
                fold_string(started.get(c"pid")?)?
            ),
        )?;
    } else {
        log(
            s,
            true,
            &format!(
                "[cdpd] CDP gateway did not answer within {}ms; see {}",
                fold_string(s.get(c"startTimeoutMs")?)?,
                fold_string(paths.get(c"log")?)?
            ),
        )?;
    }
    fields(
        s,
        &[
            (
                "action",
                text(
                    s,
                    if started.truthy()? {
                        "started"
                    } else {
                        "failed"
                    },
                )?,
            ),
            ("binary", state.get(c"binary")?),
            ("socket", paths.get(c"socket")?),
            (
                "pid",
                if started.truthy()? {
                    started.get(c"pid")?
                } else {
                    started
                },
            ),
        ],
    )
}
fn poll_start<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    if !call(s.get(c"ports")?, c"beforeDeadline", &[s.get(c"deadline")?])?.truthy()? {
        return finish_start(s, null(s)?);
    }
    then(ping(s)?, s, |s, a| {
        if protocol(a[0])?.is_number(2.)? {
            finish_start(s, a[0])
        } else {
            wait(s, poll_start)
        }
    })
}
fn retired<'a>(s: L<'a>, ok: bool) -> Result<L<'a>> {
    let force = s.get(c"force")?.truthy()?;
    let pong = s.get(c"pong")?;
    if !ok {
        if force {
            log(s,true,&format!("[cdpd] gateway speaks protocol {}, need 2, and it would not stop; using direct connections",fold_string(protocol(pong)?)?))?;
            return incompatible(s);
        }
        return running(s);
    }
    if force {
        log(s,true,&format!("[cdpd] replaced gateway protocol {} → 2; Chrome may ask to allow debugging once more",fold_string(protocol(pong)?)?))?;
    } else {
        log(
            s,
            false,
            &format!(
                "[cdpd] replaced idle gateway {} with {}",
                fold_string(pong.get(c"version")?)?,
                fold_string(s.get(c"shipped")?.get(c"version")?)?
            ),
        )?;
    }
    start(s)
}
fn poll_retire<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let count = s.get(c"count")?.number()?;
    if count >= 30. {
        return retired(s, false);
    }
    s.set(c"count", num(s, count + 1.)?)?;
    then(ping(s)?, s, |s, a| {
        if !a[0].truthy()? {
            retired(s, true)
        } else {
            wait(s, poll_retire)
        }
    })
}
fn decide<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let shipped = a[0];
    s.set(c"shipped", shipped)?;
    let pong = s.get(c"pong")?;
    if !pong.truthy()? {
        return start(s);
    }
    let force = !protocol(pong)?.is_number(2.)?;
    if !force {
        if !shipped.truthy()?
            || !pong.get(c"version")?.truthy()?
            || shipped.get(c"version")?.equals(pong.get(c"version")?)?
        {
            return running(s);
        }
        if pong.get(c"busy")?.truthy()? {
            let out = running(s)?;
            out.set(c"pendingUpgrade", shipped.get(c"version")?)?;
            return Ok(out);
        }
    } else if !s.get(c"state")?.get(c"binaryPresent")?.truthy()? {
        return incompatible(s);
    }
    s.set(c"force", flag(s, force)?)?;
    s.set(c"count", num(s, 0.)?)?;
    then(
        request(
            s.get(c"ports")?,
            fields(
                s,
                &[("op", text(s, "shutdown")?), ("force", flag(s, force)?)],
            )?,
            s,
        )?,
        s,
        |s, a| {
            if !a[0].truthy()? || !a[0].get(c"ok")?.is_true()? {
                retired(s, false)
            } else {
                poll_retire(s, &mut [])
            }
        },
    )
}
fn ensure(s: L<'_>) -> Result<L<'_>> {
    let pending = s.get(c"inflight")?;
    if pending.truthy()? {
        return Ok(pending);
    }
    let result = async_result(s, || {
        let state = inspect(s)?;
        s.set(c"state", state)?;
        if state.get(c"disabled")?.truthy()? {
            return skip(s, "disabled");
        }
        then(ping(s)?, s, |s, a| {
            s.set(c"pong", a[0])?;
            let state = s.get(c"state")?;
            let shipped = if state.get(c"binaryPresent")?.truthy()? {
                let read = s.get(c"readVersion")?;
                if read.undefined()? {
                    version(
                        s.get(c"ports")?,
                        state.get(c"binary")?,
                        fields(s, &[("fileSystem", s.get(c"fs")?)])?,
                    )?
                } else {
                    read.call_plain(&[state.get(c"binary")?])?
                }
            } else {
                null(s)?
            };
            then(shipped, s, decide)
        })
    })?;
    let result = call(
        result,
        c"finally",
        &[function(s, "clearInflight", 0, 0, |s, _| {
            s.set(c"inflight", null(s)?)?;
            undef(s)
        })?],
    )?;
    s.set(c"inflight", result)?;
    Ok(result)
}
fn create<'a>(p: L<'a>, o: L<'a>) -> Result<L<'a>> {
    let o = default_object(o)?;
    let s = fields(p, &[("ports", p)])?;
    for k in [c"env", c"logger", c"fs", c"spawnFn", c"netModule"] {
        s.set(k, opt(o, p, k)?)?;
    }
    s.set(c"readVersion", o.get(c"readVersion")?)?;
    for k in [c"wait", c"startTimeoutMs"] {
        s.set(k, opt(o, p, k)?)?;
    }
    methods(
        s,
        &[
            ("ensure", 0, |s, _| ensure(s)),
            ("inspect", 0, |s, _| inspect(s)),
            ("ping", 0, |s, _| ping(s)),
        ],
    )
}
#[napi]
pub fn cdpd_api(napi_env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&napi_env, ports);
    p.set(c"cache", p.global()?.get(c"Map")?.construct(&[])?)?;
    let api = defaulted_methods(
        p,
        &[
            ("binaryPath", 0, 1, |p, a| binary(p, env(p, a[0])?)),
            ("cdpdPaths", 0, 2, |p, a| paths(p, env(p, a[0])?, a[1])),
            ("socketPath", 0, 1, |p, a| {
                paths(p, env(p, a[0])?, undef(p)?)?.get(c"socket")
            }),
            ("sanitizeUser", 1, 1, |_, a| sanitize(a[0])),
            ("protocolOf", 1, 1, |_, a| protocol(a[0])),
            ("daemonEnv", 0, 1, |p, a| daemon(env(p, a[0])?)),
            ("gatewayDisabled", 0, 1, |p, a| {
                flag(p, disabled(env(p, a[0])?, false)?)
            }),
            ("autostartDisabled", 0, 1, |p, a| {
                flag(p, disabled(env(p, a[0])?, true)?)
            }),
            ("request", 1, 2, |p, a| request(p, a[0], a[1])),
            ("binaryVersion", 1, 2, |p, a| version(p, a[0], a[1])),
            ("createCdpdProvisioner", 0, 1, |p, a| create(p, a[0])),
            ("sharedCdpdProvisioner", 0, 1, |p, a| {
                let f = p.get(c"shared")?;
                let old = f.get(c"instance")?;
                if old.truthy()? {
                    return Ok(old);
                }
                let value = create(p, a[0])?;
                f.set(c"instance", value)?;
                Ok(value)
            }),
        ],
    )?;
    p.set(c"shared", api.get(c"sharedCdpdProvisioner")?)?;
    api.set(c"PROTOCOL_VERSION", num(p, 2.)?)?;
    api.set(c"BIN_NAME", p.get(c"binName")?)?;
    Ok(api.raw())
}
