use super::*;
fn run<'a>(p: L<'a>, cmd: L<'a>, args: L<'a>, timeout: f64) -> Result<L<'a>> {
    then(
        call(
            ports(p)?,
            c"execFileAsync",
            &[
                cmd,
                args,
                fields(
                    p,
                    &[
                        ("windowsHide", flag(p, true)?),
                        ("timeout", num(p, timeout)?),
                        ("maxBuffer", num(p, 16777216.)?),
                    ],
                )?,
            ],
        )?,
        p,
        |_, a| a[0].get(c"stdout"),
    )
}
fn owns<'a>(line: L<'a>, dir: L<'a>) -> Result<bool> {
    if line.kind()? != sys::ValueType::napi_string || !strv(line)?.contains("--user-data-dir=") {
        return Ok(false);
    }
    let escaped = replace(string(dir)?, r"[.*+?^\x24{}()|[\]\\]", "g", r"\$&")?;
    let pattern = format!(r#"--user-data-dir=(["']?){}\1(?:\s|$)"#, strv(escaped)?);
    call(regex(line, &pattern, "")?, c"test", &[line])?.truthy()
}
fn list_pids<'a>(p: L<'a>, dir: L<'a>, platform: L<'a>) -> Result<L<'a>> {
    let win = platform.is_string("win32")?;
    let state = ctx(p, &[("dir", dir), ("win", flag(p, win)?)])?;
    let job = if win {
        run(
            p,
            text(p, "powershell")?,
            strings(
                p,
                &[
                    "-NoProfile",
                    "-Command",
                    r#"@(Get-CimInstance Win32_Process | Where-Object { $_.CommandLine -like '*--user-data-dir*' } | ForEach-Object { "$($_.ProcessId)|$($_.CommandLine)" }) | ConvertTo-Json -Compress"#,
                ],
            )?,
            8000.,
        )?
    } else {
        run(
            p,
            text(p, "ps")?,
            strings(p, &["-A", "-ww", "-o", "pid=,args="])?,
            5000.,
        )?
    };
    then(job, state, |p, a| {
        let out = array(p)?;
        if p.get(c"win")?.truthy()? {
            let value = parse(or(trim(a[0])?, text(p, "[]")?)?)?;
            let values = if value.is_array()? {
                value
            } else {
                array_of(p, &[value])?
            };
            values.for_each(|line| {
                let line = string(line)?;
                let i = call(line, c"indexOf", &[text(p, "|")?])?.number()?;
                if i > 0. && owns(slice(line, i + 1., None)?, p.get(c"dir")?)? {
                    push(out, num(p, slice(line, 0., Some(i))?.number()?)?)?;
                }
                Ok(())
            })?;
        } else {
            let lines = call(a[0], c"split", &[text(p, "\n")?])?;
            lines.for_each(|line| {
                let m = call(regex(p, r"^\s*(\d+)\s+(.+)$", "")?, c"exec", &[line])?;
                if m.truthy()? {
                    let pid = m.element(1)?.number()?;
                    if pid != ports(p)?.get(c"process")?.get(c"pid")?.number()?
                        && owns(m.element(2)?, p.get(c"dir")?)?
                    {
                        push(out, num(p, pid)?)?;
                    }
                }
                Ok(())
            })?;
        }
        Ok(out)
    })
}
fn signal<'a>(p: L<'a>, pid: L<'a>, sig: &str) -> Result<()> {
    p.catch(|| call(ports(p)?.get(c"process")?, c"kill", &[pid, text(p, sig)?]))?;
    Ok(())
}
fn alive<'a>(p: L<'a>, pid: L<'a>) -> Result<bool> {
    let f = p.get(c"pidIsAlive")?;
    if callable(f)? {
        return f.call_plain(&[pid])?.truthy();
    }
    Ok(
        p.catch(|| call(ports(p)?.get(c"process")?, c"kill", &[pid, num(p, 0.)?]))?
            .is_some(),
    )
}
fn remaining(p: L<'_>) -> Result<L<'_>> {
    let out = array(p)?;
    p.get(c"holders")?.for_each(|pid| {
        if alive(p, pid)? {
            push(out, pid)?
        }
        Ok(())
    })?;
    Ok(out)
}
fn holders(p: L<'_>) -> Result<L<'_>> {
    let f = p.get(c"listPids")?;
    async_result(p, || {
        if callable(f)? {
            f.call_plain(&[])
        } else {
            list_pids(
                p,
                p.get(c"dir")?,
                ports(p)?.get(c"process")?.get(c"platform")?,
            )
        }
    })
}
fn wait<'a>(p: L<'a>, ms: L<'a>) -> Result<L<'a>> {
    let f = p.get(c"sleep")?;
    if callable(f)? {
        f.call_plain(&[ms])
    } else {
        promise_after(p, ms)
    }
}
fn profile_finish<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let job = recover(holders(p)?, p, |p, _| array(p))?;
    then(job, p, |p, a| {
        if length(a[0])? > 0 {
            return Err(coded(
                p,
                "profile_busy",
                &format!(
                    "could not free the browser profile: new holders appeared ({})",
                    strv(join(a[0], ",")?)?
                ),
            )?
            .throw_error());
        }
        let jobs = array(p)?;
        for name in ["SingletonLock", "SingletonSocket", "SingletonCookie"] {
            let file = path_join(p, &[p.get(c"dir")?, text(p, name)?])?;
            push(
                jobs,
                recover(
                    invoke(ports(p)?.get(c"fsAsync")?, c"unlink", &[file])?,
                    p,
                    |p, _| undef(p),
                )?,
            )?;
        }
        then(all(jobs)?, p, |p, _| {
            fields(p, &[("killed", p.get(c"holders")?)])
        })
    })
}
fn release_poll<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let live = remaining(p)?;
    if length(live)? == 0 {
        return profile_finish(p, &mut []);
    }
    if clock(p)?.number()? < p.get(c"deadline")?.number()? {
        return then(wait(p, p.get(c"pollIntervalMs")?)?, p, release_poll);
    }
    if !p.get(c"hard")?.truthy()? {
        live.for_each(|pid| signal(p, pid, "SIGKILL"))?;
        p.set(c"hard", flag(p, true)?)?;
        p.set(
            c"deadline",
            add_number(clock(p)?, p.get(c"deadlineMs")?.number()?)?,
        )?;
        return release_poll(p, &mut []);
    }
    Err(coded(
        p,
        "profile_busy",
        &format!(
            "could not free the browser profile: pids {} still hold it",
            strv(join(live, ",")?)?
        ),
    )?
    .throw_error())
}
fn release<'a>(p: L<'a>, dir: L<'a>, opts: L<'a>) -> Result<L<'a>> {
    let opts = default_object(opts)?;
    let p = ctx(p, &[("dir", dir)])?;
    for k in [c"listPids", c"pidIsAlive", c"sleep", c"now"] {
        p.set(k, opts.get(k)?)?;
    }
    for (k, n) in [
        (c"pollIntervalMs", 150.),
        (c"termGraceMs", 2500.),
        (c"deadlineMs", 6000.),
    ] {
        p.set(k, with_default(opts.get(k)?, num(p, n)?)?)?;
    }
    then(recover(holders(p)?, p, |p, _| array(p))?, p, |p, a| {
        p.set(c"holders", a[0])?;
        a[0].for_each(|pid| signal(p, pid, "SIGTERM"))?;
        p.set(
            c"deadline",
            add_number(clock(p)?, p.get(c"termGraceMs")?.number()?)?,
        )?;
        release_poll(p, &mut [])
    })
}
fn binary<'a>(p: L<'a>, platform: L<'a>, e: L<'a>) -> Result<L<'a>> {
    let over = trim(empty(e.get(c"MULTICC_CHROME_BIN")?)?)?;
    let candidates = if over.truthy()? {
        array_of(p, &[over])?
    } else if platform.is_string("darwin")? {
        strings(
            p,
            &[
                "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
                "/Applications/Chromium.app/Contents/MacOS/Chromium",
                "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
                "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
            ],
        )?
    } else if platform.is_string("win32")? {
        let out = array(p)?;
        for base in [
            or(e.get(c"PROGRAMFILES")?, text(p, r"C:\Program Files")?)?,
            or(
                e.get(c"PROGRAMFILES(X86)")?,
                text(p, r"C:\Program Files (x86)")?,
            )?,
            or(e.get(c"LOCALAPPDATA")?, text(p, "")?)?,
        ] {
            push(
                out,
                path_join(
                    p,
                    &[
                        base,
                        text(p, "Google")?,
                        text(p, "Chrome")?,
                        text(p, "Application")?,
                        text(p, "chrome.exe")?,
                    ],
                )?,
            )?;
        }
        out
    } else {
        strings(
            p,
            &[
                "/usr/bin/google-chrome",
                "/usr/bin/google-chrome-stable",
                "/usr/bin/chromium",
                "/usr/bin/chromium-browser",
                "/snap/bin/chromium",
                "/usr/bin/microsoft-edge",
            ],
        )?
    };
    let fs = ports(p)?.get(c"fs")?;
    let mut found = null(p)?;
    candidates.for_each_while(|b| {
        if b.truthy()?
            && p.catch(|| call(fs, c"accessSync", &[b, fs.get(c"constants")?.get(c"X_OK")?]))?
                .is_some()
        {
            found = b;
            return Ok(false);
        }
        Ok(true)
    })?;
    Ok(found)
}
fn profile_dir(p: L<'_>) -> Result<L<'_>> {
    path_join(p, &[data_dir(p)?, text(p, "quota-browser-profile")?])
}
fn stop(p: L<'_>) -> Result<L<'_>> {
    clear_timer(p, c"idleTimer")?;
    let child = p.get(c"child")?;
    if !child.truthy()? {
        return flag(p, false);
    }
    p.set(c"child", null(p)?)?;
    p.set(c"mode", null(p)?)?;
    ignore(p, child, c"kill", &[text(p, "SIGTERM")?])?;
    let timer_owner = ctx(p, &[("proc", child)])?;
    timer(
        timer_owner,
        c"killTimer",
        num(p, 3000.)?,
        |p, _| {
            ignore(p, p.get(c"proc")?, c"kill", &[text(p, "SIGKILL")?])?;
            undef(p)
        },
        true,
    )?;
    flag(p, true)
}
fn arm(p: L<'_>) -> Result<()> {
    clear_timer(p, c"idleTimer")?;
    let ms = p.get(c"idleMs")?;
    if !ms.truthy()? || ms.number()? <= 0. {
        return Ok(());
    }
    timer(
        p,
        c"idleTimer",
        ms,
        |p, _| {
            p.set(c"idleTimer", null(p)?)?;
            if p.get(c"child")?.truthy()?
                && p.get(c"mode")?.is_string("headless")?
                && clock(p)?.number()? - p.get(c"lastUseAt")?.number()?
                    >= p.get(c"idleMs")?.number()?
            {
                stop(p)?;
            }
            undef(p)
        },
        true,
    )
}
fn available(p: L<'_>) -> Result<L<'_>> {
    let job = then(invoke(p.get(c"cdp")?, c"attach", &[])?, p, |p, a| {
        call(a[0], c"close", &[])?;
        flag(p, true)
    })?;
    recover(job, p, |p, _| flag(p, false))
}
fn user_agent(p: L<'_>) -> Result<L<'_>> {
    let b = p.get(c"binary")?;
    if !b.truthy()? {
        return resolved(null(p)?);
    }
    let cache = p.get(c"agentCache")?;
    if has(cache, b)? {
        return resolved(get(cache, b)?);
    }
    let job = recover(run(p, b, strings(p, &["--version"])?, 5000.)?, p, |p, _| {
        text(p, "")
    })?;
    then(job, p, |p, a| {
        let m = call(
            regex(p, r"(\d+)\.\d+\.\d+\.\d+", "")?,
            c"exec",
            &[string(a[0])?],
        )?;
        let agent = if m.truthy()? {
            let platform = strv(ports(p)?.get(c"process")?.get(c"platform")?)?;
            let token = match platform.as_str() {
                "darwin" => "Macintosh; Intel Mac OS X 10_15_7",
                "win32" => "Windows NT 10.0; Win64; x64",
                _ => "X11; Linux x86_64",
            };
            text(p,&format!("Mozilla/5.0 ({token}) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{}.0.0.0 Safari/537.36",strv(m.element(1)?)?))?
        } else {
            null(p)?
        };
        put(p.get(c"agentCache")?, p.get(c"binary")?, agent)?;
        Ok(agent)
    })
}
fn args<'a>(p: L<'a>, headless: bool, extra: L<'a>) -> Result<L<'a>> {
    let out = array(p)?;
    if headless {
        push(out, text(p, "--headless=new")?)?;
    }
    for arg in [
        "--remote-debugging-port=0",
        "--no-first-run",
        "--no-default-browser-check",
        "--disable-background-networking",
        "--disable-sync",
        "--disable-blink-features=AutomationControlled",
    ] {
        if arg == "--no-first-run" {
            push(
                out,
                cat(p, &[text(p, "--user-data-dir=")?, p.get(c"profileDir")?])?,
            )?;
        }
        push(out, text(p, arg)?)?;
    }
    call(out, c"concat", &[extra])
}
fn spawn<'a>(p: L<'a>, argv: L<'a>, visible: bool) -> Result<L<'a>> {
    let f = p.get(c"spawnChrome")?;
    let child = if callable(f)? {
        f.call_plain(&[p.get(c"binary")?, argv])?
    } else {
        call(
            ports(p)?,
            c"spawn",
            &[
                p.get(c"binary")?,
                argv,
                fields(
                    p,
                    &[
                        ("windowsHide", flag(p, true)?),
                        ("stdio", text(p, "ignore")?),
                        ("detached", flag(p, false)?),
                        ("env", env(p)?),
                    ],
                )?,
            ],
        )?
    };
    p.set(c"child", child)?;
    p.set(
        c"mode",
        text(p, if visible { "visible" } else { "headless" })?,
    )?;
    let state = ctx(
        p,
        &[
            ("owner", p),
            ("proc", child),
            ("visible", flag(p, visible)?),
        ],
    )?;
    on(child, "exit", state, |s, _| {
        let p = s.get(c"owner")?;
        if p.get(c"child")?.equals(s.get(c"proc")?)? {
            p.set(c"child", null(p)?)?;
            p.set(c"mode", null(p)?)?;
            if !s.get(c"visible")?.truthy()? {
                clear_timer(p, c"idleTimer")?;
            }
        }
        undef(p)
    })?;
    Ok(child)
}
fn launch_poll<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let p = s.get(c"owner")?;
    let proc = s.get(c"proc")?;
    let visible = s.get(c"visible")?.truthy()?;
    if visible && !proc.get(c"exitCode")?.equals(null(p)?)? {
        p.set(c"child", null(p)?)?;
        p.set(c"mode", null(p)?)?;
        return Err(coded(p,"login_window_failed",&format!("login window exited immediately (code {}); the profile was likely still locked by another Chrome",strv(proc.get(c"exitCode")?)?))?.throw_error());
    }
    then(available(p)?, s, |s, a| {
        let p = s.get(c"owner")?;
        let proc = s.get(c"proc")?;
        let visible = s.get(c"visible")?.truthy()?;
        if a[0].truthy()? {
            if visible {
                return fields(
                    p,
                    &[
                        ("ok", flag(p, true)?),
                        ("reused", flag(p, false)?),
                        ("pid", proc.get(c"pid")?),
                        (
                            "cleared",
                            num(p, length(s.get(c"release")?.get(c"killed")?)? as f64)?,
                        ),
                    ],
                );
            }
            p.set(c"lastUseAt", clock(p)?)?;
            arm(p)?;
            return undef(p);
        }
        if !visible && !proc.get(c"exitCode")?.equals(null(p)?)? {
            p.set(c"child", null(p)?)?;
            p.set(c"mode", null(p)?)?;
            let job = recover(
                list_pids(
                    p,
                    p.get(c"profileDir")?,
                    ports(p)?.get(c"process")?.get(c"platform")?,
                )?,
                p,
                |p, _| array(p),
            )?;
            return then(job, s, |s, a| {
                let p = s.get(c"owner")?;
                let busy = length(a[0])? > 0;
                Err(coded(p,if busy{"profile_busy"}else{"chrome_unavailable"},&if busy{format!("managed Chrome handed the profile off to an existing browser (pids {}) that exposes no DevTools port",strv(join(a[0],",")?)?)}else{format!("managed Chrome exited early (code {})",strv(s.get(c"proc")?.get(c"exitCode")?)?)})?.throw_error())
            });
        }
        if clock(p)?.number()? >= s.get(c"deadline")?.number()? {
            stop(p)?;
            return Err(coded(
                p,
                if visible {
                    "login_window_failed"
                } else {
                    "chrome_unavailable"
                },
                if visible {
                    "login window did not become reachable in time"
                } else {
                    "managed Chrome did not expose DevTools in time"
                },
            )?
            .throw_error());
        }
        then(
            promise_after(p, num(p, if visible { 150. } else { 250. })?)?,
            s,
            launch_poll,
        )
    })
}
fn launch<'a>(p: L<'a>, visible: bool, url: L<'a>) -> Result<L<'a>> {
    if !p.get(c"binary")?.truthy()? {
        return Err(coded(
            p,
            "chrome_unavailable",
            "no Chrome binary found (set MULTICC_CHROME_BIN)",
        )?
        .throw_error());
    }
    if visible && p.get(c"child")?.truthy()? && p.get(c"mode")?.is_string("visible")? {
        return resolved(fields(
            p,
            &[
                ("ok", flag(p, true)?),
                ("reused", flag(p, true)?),
                ("pid", p.get(c"child")?.get(c"pid")?),
            ],
        )?);
    }
    let s = ctx(
        p,
        &[("owner", p), ("visible", flag(p, visible)?), ("url", url)],
    )?;
    let job = if visible {
        stop(p)?;
        let f = p.get(c"releaseProfile")?;
        if callable(f)? {
            f.call_plain(&[p.get(c"profileDir")?])?
        } else {
            release(p, p.get(c"profileDir")?, undef(p)?)?
        }
    } else {
        resolved(null(p)?)?
    };
    let job = then(job, s, |s, a| {
        s.set(c"release", a[0])?;
        let p = s.get(c"owner")?;
        call(
            ports(p)?.get(c"fsAsync")?,
            c"mkdir",
            &[
                p.get(c"profileDir")?,
                fields(p, &[("recursive", flag(p, true)?)])?,
            ],
        )
    })?;
    let job = then(job, s, |s, _| {
        if s.get(c"visible")?.truthy()? {
            null(s)
        } else {
            user_agent(s.get(c"owner")?)
        }
    })?;
    then(job, s, |s, a| {
        let p = s.get(c"owner")?;
        let visible = s.get(c"visible")?.truthy()?;
        let extra = array(p)?;
        if visible {
            push(extra, string(s.get(c"url")?)?)?
        } else {
            if a[0].truthy()? {
                push(extra, cat(p, &[text(p, "--user-agent=")?, a[0]])?)?;
            }
            push(extra, text(p, "about:blank")?)?;
        }
        let proc = spawn(p, args(p, !visible, extra)?, visible)?;
        s.set(c"proc", proc)?;
        s.set(
            c"deadline",
            add_number(
                clock(p)?,
                p.get(if visible {
                    c"visibleReadyMs"
                } else {
                    c"startupTimeoutMs"
                })?
                .number()?,
            )?,
        )?;
        launch_poll(s, &mut [])
    })
}
fn attach_managed(p: L<'_>) -> Result<L<'_>> {
    p.set(c"lastUseAt", clock(p)?)?;
    recover(invoke(p.get(c"cdp")?, c"attach", &[])?, p, |p, _| {
        let mut job = p.get(c"starting")?;
        if !job.truthy()? {
            job = finally(
                async_result(p, || launch(p, false, undef(p)?))?,
                p,
                |p, _| {
                    p.set(c"starting", null(p)?)?;
                    undef(p)
                },
            )?;
            p.set(c"starting", job)?;
        }
        then(job, p, |p, _| call(p.get(c"cdp")?, c"attach", &[]))
    })
}
fn create<'a>(api: L<'a>, o: L<'a>) -> Result<L<'a>> {
    let o = default_object(o)?;
    let p = ctx(api, &[("agentCache", api.get(c"agentCache")?)])?;
    let e = or(o.get(c"env")?, env(p)?)?;
    let platform = with_default(
        o.get(c"platform")?,
        ports(p)?.get(c"process")?.get(c"platform")?,
    )?;
    let bin = if o.get(c"binary")?.undefined()? {
        binary(p, platform, e)?
    } else {
        o.get(c"binary")?
    };
    p.set(c"binary", bin)?;
    p.set(
        c"profileDir",
        with_default(o.get(c"profileDir")?, profile_dir(p)?)?,
    )?;
    let idle = env(p)?.get(c"QUOTA_BROWSER_IDLE_MS")?;
    let idle = num(
        p,
        if idle.nullish()? {
            300000.
        } else {
            idle.explicit_number()?
        },
    )?;
    for (k, v) in [
        (c"idleMs", idle),
        (
            c"startupTimeoutMs",
            env_number(p, c"QUOTA_BROWSER_STARTUP_MS", 12000.)?,
        ),
        (
            c"visibleReadyMs",
            env_number(p, c"QUOTA_BROWSER_VISIBLE_READY_MS", 8000.)?,
        ),
    ] {
        p.set(k, with_default(o.get(k)?, v)?)?;
    }
    for k in [c"now", c"spawnChrome", c"releaseProfile"] {
        p.set(k, o.get(k)?)?;
    }
    p.set(c"lastUseAt", num(p, 0.)?)?;
    p.set(c"child", null(p)?)?;
    p.set(c"mode", null(p)?)?;
    let cdp = call(
        module(p, c"chrome")?,
        c"createChromeCdp",
        &[fields(
            p,
            &[
                ("ports", array(p)?),
                ("profileDirs", array_of(p, &[p.get(c"profileDir")?])?),
                ("connectTimeoutMs", num(p, 2500.)?),
            ],
        )?],
    )?;
    p.set(c"cdp", cdp)?;
    defaulted_methods(
        p,
        &[
            ("attachManaged", 0, 0, |p, _| {
                async_result(p, || attach_managed(p))
            }),
            ("openVisibleLogin", 1, 1, |p, a| {
                async_result(p, || launch(p, true, a[0]))
            }),
            ("stopManaged", 0, 0, |p, _| stop(p)),
            ("touch", 0, 0, |p, _| {
                p.set(c"lastUseAt", clock(p)?)?;
                if p.get(c"child")?.truthy()? && p.get(c"mode")?.is_string("headless")? {
                    arm(p)?;
                }
                undef(p)
            }),
            ("status", 0, 0, |p, _| {
                let out = pick(p, &[c"binary", c"profileDir", c"mode", c"idleMs"])?;
                let child = p.get(c"child")?;
                out.set(c"running", flag(p, child.truthy()?)?)?;
                out.set(
                    c"pid",
                    if child.truthy()? {
                        child.get(c"pid")?
                    } else {
                        null(p)?
                    },
                )?;
                Ok(out)
            }),
            ("getCookies", 2, 2, |p, a| {
                call(p.get(c"cdp")?, c"getCookies", a)
            }),
            ("withPage", 2, 2, |p, a| {
                call(p.get(c"cdp")?, c"withPage", a)
            }),
        ],
    )
}
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    let p = ctx(p, &[("agentCache", map(p)?)])?;
    let api = defaulted_methods(
        p,
        &[
            ("createManagedQuotaBrowser", 0, 1, |p, a| create(p, a[0])),
            ("getManagedQuotaBrowser", 0, 0, |p, _| {
                let old = p.get(c"singleton")?;
                if old.truthy()? {
                    return Ok(old);
                }
                let value = create(p, undef(p)?)?;
                p.set(c"singleton", value)?;
                Ok(value)
            }),
            ("findChromeBinary", 0, 2, |p, a| {
                binary(
                    p,
                    with_default(a[0], ports(p)?.get(c"process")?.get(c"platform")?)?,
                    with_default(a[1], env(p)?)?,
                )
            }),
            ("commandLineOwnsProfile", 2, 2, |p, a| {
                flag(p, owns(a[0], a[1])?)
            }),
            ("listChromeProfilePids", 1, 2, |p, a| {
                async_result(p, || {
                    list_pids(
                        p,
                        a[0],
                        with_default(a[1], ports(p)?.get(c"process")?.get(c"platform")?)?,
                    )
                })
            }),
            ("releaseProfileDir", 1, 2, |p, a| {
                async_result(p, || release(p, a[0], a[1]))
            }),
        ],
    )?;
    api.set(c"PROFILE_DIR", profile_dir(p)?)?;
    Ok(api)
}
