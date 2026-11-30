//! Terminal session commands, capture/replay and resize policy. The Node port
//! supplies a net.Socket for the FIFO and V8 Error instances for spawn failures.
use crate::host_api::*;
use napi_derive::napi;
use std::path::{Path, PathBuf};

const PREFIX: &str = "multicc-";
fn name(v: L<'_>) -> Result<String> {
    Ok(format!("{PREFIX}{}", fold_string(v)?))
}
fn execute<'a>(p: L<'a>, program: &str, args: Vec<String>, terminal: bool) -> Result<L<'a>> {
    let args = p.from_value(&V::Array(args.into_iter().map(V::from).collect()))?;
    let run = call(
        p.get(c"native")?,
        c"runTmuxCommand",
        &[text(p, program)?, args, flag(p, terminal)?],
    )?;
    then(run, p, |p, a| {
        let result = a[0];
        if result.get(c"message")?.truthy()? {
            return Err(p.get(c"commandError")?.call_plain(&[result])?.throw_error());
        }
        result.get(c"stdout")
    })
}
fn command<'a>(p: L<'a>, args: Vec<String>) -> Result<L<'a>> {
    execute(p, "tmux", args, false)
}
fn argv(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| s.to_string()).collect()
}
fn boolean<'a>(p: L<'a>, args: Vec<String>) -> Result<L<'a>> {
    call(
        command(p, args)?,
        c"then",
        &[
            function(p, "ok", 0, 0, |p, _| flag(p, true))?,
            function(p, "failed", 0, 0, |p, _| flag(p, false))?,
        ],
    )
}
fn blank_if_failed<'a>(p: L<'a>, v: L<'a>) -> Result<L<'a>> {
    recover(v, p, |p, _| text(p, ""))
}
fn display<'a>(p: L<'a>, id: L<'a>, field: &str) -> Result<L<'a>> {
    then(
        command(p, argv(&["display-message", "-t", &name(id)?, "-p", field]))?,
        p,
        |_, a| call(a[0], c"trim", &[]),
    )
}
fn list<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let output = command(p, argv(&["list-sessions", "-F", "#{session_name}"]))?;
    let parse = then(output, p, |p, a| {
        let clean = fold_string(call(a[0], c"trim", &[])?)?;
        p.from_value(&V::Array(
            clean
                .split('\n')
                .map(|s| s.trim_end_matches('\r'))
                .filter(|s| !s.is_empty())
                .map(V::from)
                .collect(),
        ))
    })?;
    recover(parse, p, |p, _| array(p))
}
fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let mut args = argv(&["new-session", "-d", "-s", &name(a[0])?]);
    let env = p.get(c"mergeEnv")?.call_plain(&[a[5]])?;
    call(p.global()?.get(c"Object")?, c"entries", &[env])?.for_each(|row| {
        let v = row.element(1)?;
        if !v.nullish()? {
            args.push("-e".into());
            args.push(format!(
                "{}={}",
                fold_string(row.element(0)?)?,
                fold_string(v)?
            ));
        }
        Ok(())
    })?;
    args.extend(argv(&[
        "-x",
        &fold_string(a[2])?,
        "-y",
        &fold_string(a[3])?,
        "-c",
        &fold_string(a[1])?,
        &fold_string(a[4])?,
    ]));
    then(execute(p, "tmux", args, true)?, p, |p, _| undef(p))
}
fn resize<'a>(p: L<'a>, id: L<'a>, cols: L<'a>, rows: L<'a>) -> Result<L<'a>> {
    boolean(
        p,
        argv(&[
            "resize-window",
            "-t",
            &name(id)?,
            "-x",
            &fold_string(cols)?,
            "-y",
            &fold_string(rows)?,
        ]),
    )
}
fn max_size<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let session = a[0];
    let mut cols = num(p, 0.)?;
    let mut rows = cols;
    let greater = p.get(c"greater")?;
    session.get(c"clients")?.for_each(|client| {
        let c = client.get(c"_desiredCols")?;
        let r = client.get(c"_desiredRows")?;
        if greater.call_plain(&[c, cols])?.truthy()? {
            cols = c;
        }
        if greater.call_plain(&[r, rows])?.truthy()? {
            rows = r;
        }
        Ok(())
    })?;
    if !cols.truthy()?
        || !rows.truthy()?
        || (cols.equals(session.get(c"appliedCols")?)?
            && rows.equals(session.get(c"appliedRows")?)?)
    {
        return resolved(flag(p, false)?);
    }
    let ctx = fields(p, &[("session", session), ("cols", cols), ("rows", rows)])?;
    then(
        resize(p, session.get(c"id")?, cols, rows)?,
        ctx,
        |ctx, a| {
            if a[0].truthy()? {
                let s = ctx.get(c"session")?;
                s.assign(c"appliedCols", ctx.get(c"cols")?)?;
                s.assign(c"appliedRows", ctx.get(c"rows")?)?;
            }
            Ok(a[0])
        },
    )
}
fn format<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let captured = fold_string(fallback(a[0], "".into())?)?;
    let mut lines: Vec<_> = captured.split('\n').collect();
    if lines.last() == Some(&"") {
        lines.pop();
    }
    if !call(text(p, &lines.concat())?, c"trim", &[])?.truthy()? {
        return text(p, "");
    }
    let mut output = lines.join("\r\n") + "\x1b[0m";
    let cursor = a[1];
    if cursor.truthy()? {
        let [x, y, h] = [
            cursor.get(c"x")?.number_value()?,
            cursor.get(c"y")?.number_value()?,
            cursor.get(c"height")?.number_value()?,
        ];
        if let (Some(x), Some(y), Some(h)) = (x, y, h) {
            if x.is_finite() && y.is_finite() && h.is_finite() {
                let up = (h - 1. - y).max(0.);
                if up != 0. {
                    output += &format!("\x1b[{}A", fold_string(num(p, up)?)?);
                }
                output += &format!("\x1b[{}G", fold_string(num(p, x.max(0.) + 1.)?)?);
            }
        }
    }
    text(p, &output)
}
fn snapshot<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let id = name(a[0])?;
    let pane = command(
        p,
        argv(&["capture-pane", "-t", &id, "-p", "-e", "-S", "-500"]),
    )?;
    let meta = blank_if_failed(
        p,
        display(p, a[0], "#{cursor_x} #{cursor_y} #{pane_height}")?,
    )?;
    let pair = array(p)?;
    pair.set_element(0, pane)?;
    pair.set_element(1, meta)?;
    let both = call(p.global()?.get(c"Promise")?, c"all", &[pair])?;
    let capture = then(both, p, |p, a| {
        let parts: Vec<_> = fold_string(a[0].element(1)?)?
            .split_whitespace()
            .take(3)
            .map(str::to_owned)
            .collect();
        let cursor = fields(p, &[])?;
        for (i, key) in [c"x", c"y", c"height"].into_iter().enumerate() {
            if let Some(v) = parts.get(i) {
                cursor.set(key, num(p, text(p, v)?.number()?)?)?;
            }
        }
        format(p, &mut [a[0].element(0)?, cursor])
    })?;
    blank_if_failed(p, capture)
}
fn fifo_path(p: L<'_>, id: L<'_>) -> Result<PathBuf> {
    Ok(PathBuf::from(fold_string(
        p.get(c"joinPath")?.call_plain(&[
            p.get(c"fifoDir")?,
            text(p, &format!("{}.fifo", fold_string(id)?))?,
        ])?,
    )?))
}
fn stop_capture<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let s = a[0];
    let stream = s.get(c"outputStream")?;
    if stream.truthy()? {
        s.catch(|| call(stream, c"destroy", &[]))?;
        s.assign(c"outputStream", null(s)?)?;
    }
    let fifo = s.get(c"fifoPath")?;
    if !fifo.truthy()? {
        return resolved(undef(s)?);
    }
    let stopped = boolean(p, argv(&["pipe-pane", "-t", &name(s.get(c"id")?)?]))?;
    then(stopped, s, |s, _| {
        let path = fold_string(s.get(c"fifoPath")?)?;
        let _ = std::fs::remove_file(path);
        s.assign(c"fifoPath", null(s)?)?;
        undef(s)
    })
}
fn start_capture<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let path = fifo_path(p, a[0])?;
    let dir = PathBuf::from(fold_string(p.get(c"fifoDir")?)?);
    let ctx = fields(
        p,
        &[
            ("ports", p),
            ("path", text(p, &path.to_string_lossy())?),
            ("id", a[0]),
        ],
    )?;
    // FIFO setup is isolated from the event loop, including mkdir/chmod/open.
    let prep = call(
        p.get(c"native")?,
        c"prepareTmuxFifo",
        &[text(p, &dir.to_string_lossy())?, ctx.get(c"path")?],
    )?;
    then(prep, ctx, |ctx, _| {
        let p = ctx.get(c"ports")?;
        let path = ctx.get(c"path")?;
        let id = ctx.get(c"id")?;
        let redirection = format!("cat > '{}'", fold_string(path)?.replace('\'', "'\\''"));
        let pipe = command(p, argv(&["pipe-pane", "-t", &name(id)?, &redirection]))?;
        let output = then(pipe, ctx, |ctx, _| {
            let p = ctx.get(c"ports")?;
            p.get(c"openSocket")?.call_plain(&[ctx.get(c"path")?])
        })?;
        recover(output, ctx, |ctx, a| {
            let p = ctx.get(c"ports")?;
            let path = fold_string(ctx.get(c"path")?)?;
            let _ = std::fs::remove_file(path);
            let stopped = boolean(p, argv(&["pipe-pane", "-t", &name(ctx.get(c"id")?)?]))?;
            then(stopped, a[0], |reason, _| Err(reason.throw_error()))
        })
    })
}

#[napi]
pub async fn prepare_tmux_fifo(dir: String, file: String) -> Result<()> {
    tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        let path = Path::new(&file);
        let dir = Path::new(&dir);
        std::fs::create_dir_all(dir)?;
        #[cfg(unix)]
        {
            use std::{
                ffi::CString,
                os::unix::{ffi::OsStrExt, fs::PermissionsExt},
            };
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
            let _ = std::fs::remove_file(path);
            let c = CString::new(path.as_os_str().as_bytes())?;
            if unsafe { libc::mkfifo(c.as_ptr(), 0o600) } != 0 {
                return Err(std::io::Error::last_os_error());
            }
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
            Ok(())
        }
        #[cfg(not(unix))]
        {
            let _ = path;
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "mkfifo unavailable",
            ))
        }
    })
    .await
    .map_err(|e| napi::Error::from_reason(e.to_string()))?
    .map_err(|e| napi::Error::from_reason(e.to_string()))
}

#[napi]
pub fn tmux_runtime_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let api = methods(
        p,
        &[
            ("tmuxSessionName", 1, |p, a| text(p, &name(a[0])?)),
            ("tmuxListSessions", 0, list),
            ("tmuxHasSession", 1, |p, a| {
                boolean(p, argv(&["has-session", "-t", &name(a[0])?]))
            }),
            ("tmuxCreateSession", 6, create),
            ("tmuxResize", 3, |p, a| resize(p, a[0], a[1], a[2])),
            ("applyMaxClientSize", 1, max_size),
            ("tmuxKillSession", 1, |p, a| {
                boolean(p, argv(&["kill-session", "-t", &name(a[0])?]))
            }),
            ("tmuxCapturePane", 1, |p, a| {
                blank_if_failed(
                    p,
                    command(
                        p,
                        argv(&["capture-pane", "-t", &name(a[0])?, "-p", "-S", "-500"]),
                    )?,
                )
            }),
            ("formatPaneSnapshot", 2, format),
            ("tmuxCaptureSnapshot", 1, snapshot),
            ("tmuxPaneTty", 1, |p, a| display(p, a[0], "#{pane_tty}")),
            ("tmuxPaneActivity", 1, |p, a| {
                let value = then(display(p, a[0], "#{window_activity}")?, p, |p, a| {
                    let secs = a[0].number()?;
                    if secs > 0. {
                        p.global()?
                            .get(c"Date")?
                            .construct(&[num(p, secs * 1000.)?])
                    } else {
                        null(p)
                    }
                })?;
                recover(value, p, |p, _| null(p))
            }),
            ("tmuxPaneCwd", 1, |p, a| {
                recover(display(p, a[0], "#{pane_current_path}")?, p, |p, _| {
                    p.get(c"homedir")?.call_plain(&[])
                })
            }),
            ("tmuxWriteInput", 2, |p, a| {
                if !a[1].truthy()? {
                    return resolved(flag(p, false)?);
                }
                let r = command(
                    p,
                    argv(&[
                        "send-keys",
                        "-t",
                        &name(a[0])?,
                        "-l",
                        "--",
                        &fold_string(a[1])?,
                    ]),
                )?;
                call(
                    r,
                    c"then",
                    &[
                        function(p, "inputSent", 0, 0, |p, _| flag(p, true))?,
                        function(p, "inputFailed", 1, 1, |p, a| {
                            call(
                                p.global()?.get(c"console")?,
                                c"error",
                                &[
                                    text(p, "[multicc] tmuxWriteInput error:")?,
                                    a[0].get(c"message")?,
                                ],
                            )?;
                            flag(p, false)
                        })?,
                    ],
                )
            }),
            ("fifoPathForSession", 1, |p, a| {
                text(p, &fifo_path(p, a[0])?.to_string_lossy())
            }),
            ("startOutputCapture", 1, start_capture),
            ("stopOutputCapture", 1, stop_capture),
        ],
    )?;
    api.set(c"TMUX_PREFIX", text(p, PREFIX)?)?;
    Ok(api.raw())
}
