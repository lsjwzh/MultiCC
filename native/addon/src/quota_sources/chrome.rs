use super::*;
fn profiles<'a>(p: L<'a>, platform: L<'a>, e: L<'a>, h: L<'a>) -> Result<L<'a>> {
    let platform = strv(platform)?;
    let out = array(p)?;
    let rows: Vec<Vec<L<'a>>> = if platform == "darwin" {
        let b = path_join(
            p,
            &[h, text(p, "Library")?, text(p, "Application Support")?],
        )?;
        [
            vec!["Google", "Chrome"],
            vec!["Google", "Chrome Beta"],
            vec!["Google", "Chrome Canary"],
            vec!["Chromium"],
            vec!["Microsoft Edge"],
            vec!["BraveSoftware", "Brave-Browser"],
        ]
        .into_iter()
        .map(|x| {
            let mut parts = vec![b];
            for k in x {
                parts.push(text(p, k)?)
            }
            Ok(parts)
        })
        .collect::<Result<_>>()?
    } else if platform == "win32" {
        let b = or(
            e.get(c"LOCALAPPDATA")?,
            path_join(p, &[h, text(p, "AppData")?, text(p, "Local")?])?,
        )?;
        [
            vec!["Google", "Chrome", "User Data"],
            vec!["Chromium", "User Data"],
            vec!["Microsoft", "Edge", "User Data"],
            vec!["BraveSoftware", "Brave-Browser", "User Data"],
        ]
        .into_iter()
        .map(|x| {
            let mut parts = vec![b];
            for k in x {
                parts.push(text(p, k)?)
            }
            Ok(parts)
        })
        .collect::<Result<_>>()?
    } else {
        let b = or(
            e.get(c"XDG_CONFIG_HOME")?,
            path_join(p, &[h, text(p, ".config")?])?,
        )?;
        [
            vec!["google-chrome"],
            vec!["chromium"],
            vec!["microsoft-edge"],
            vec!["BraveSoftware", "Brave-Browser"],
        ]
        .into_iter()
        .map(|x| {
            let mut parts = vec![b];
            for k in x {
                parts.push(text(p, k)?)
            }
            Ok(parts)
        })
        .collect::<Result<_>>()?
    };
    for row in rows {
        push(out, path_join(p, &row)?)?
    }
    Ok(out)
}
fn default_profiles(p: L<'_>) -> Result<L<'_>> {
    profiles(
        p,
        ports(p)?.get(c"process")?.get(c"platform")?,
        env(p)?,
        home(p)?,
    )
}
fn parsed(v: L<'_>) -> Result<L<'_>> {
    let lines = call(
        string(coalesce(v, text(v, "")?)?)?,
        c"split",
        &[text(v, "\n")?],
    )?;
    let port = trim(empty(lines.element(0)?)?)?.explicit_number()?;
    let path = trim(empty(lines.element(1)?)?)?;
    if !port.is_finite()
        || port.fract() != 0.
        || port <= 0.
        || port > 65535.
        || !strv(path)?.starts_with("/devtools/")
    {
        return null(v);
    }
    fields(v, &[("port", num(v, port)?), ("path", path)])
}
fn cookie_matches<'a>(d: L<'a>, site: L<'a>) -> Result<bool> {
    let d = strv(lower(replace(empty(d)?, r"^\.", "", "")?)?)?;
    let site = strv(lower(replace(empty(site)?, r"^\.", "", "")?)?)?;
    Ok(!d.is_empty() && !site.is_empty() && (d == site || d.ends_with(&format!(".{site}"))))
}
fn gateway<'a>(candidate: L<'a>, e: L<'a>) -> Result<bool> {
    let mode = strv(trim(empty(e.get(c"MULTICC_CDP_GATEWAY")?)?)?)?;
    Ok(if mode == "0" {
        false
    } else if mode == "1" {
        true
    } else {
        candidate.optional(c"approvalGated")?.truthy()?
    })
}
fn http_json(p: L<'_>) -> Result<L<'_>> {
    let result = promise(p)?;
    let req = call(
        ports(p)?.get(c"http")?,
        c"get",
        &[
            fields(
                p,
                &[
                    ("host", p.get(c"host")?),
                    ("port", p.get(c"port")?),
                    ("path", text(p, "/json/version")?),
                    ("timeout", p.get(c"connectTimeoutMs")?),
                ],
            )?,
            function(p, "debugResponse", 1, 1, |p, a| {
                let res = a[0];
                p.set(c"response", res)?;
                p.set(c"body", text(p, "")?)?;
                call(res, c"setEncoding", &[text(p, "utf8")?])?;
                on(res, "data", p, |p, a| {
                    p.set(c"body", cat(p, &[p.get(c"body")?, a[0]])?)?;
                    undef(p)
                })?;
                on(res, "end", p, |p, _| {
                    let res = p.get(c"response")?;
                    if !res.get(c"statusCode")?.is_number(200.)? {
                        return settle(
                            p,
                            error_value(p, &format!("HTTP {}", strv(res.get(c"statusCode")?)?))?,
                            true,
                        );
                    }
                    let parsed = p.catch(|| parse(p.get(c"body")?))?;
                    settle(
                        p,
                        parsed.unwrap_or(error_value(p, "non-JSON response")?),
                        parsed.is_none(),
                    )
                })?;
                undef(p)
            })?,
        ],
    )?;
    p.set(c"request", req)?;
    on(req, "timeout", p, |p, _| {
        call(
            p.get(c"request")?,
            c"destroy",
            &[error_value(p, "timeout")?],
        )
    })?;
    on(req, "error", p, |p, a| settle(p, a[0], true))?;
    Ok(result)
}
fn discover_next<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let owner = p.get(c"owner")?;
    let index = p.get(c"index")?.number()? as u32;
    let ports_list = owner.get(c"debugPorts")?;
    let dirs = owner.get(c"profileDirs")?;
    let n = length(ports_list)?;
    if index >= n + length(dirs)? {
        return fields(
            p,
            &[("found", p.get(c"found")?), ("tried", p.get(c"tried")?)],
        );
    }
    p.set(c"index", num(p, index as f64 + 1.)?)?;
    let debug = index < n;
    let value = if debug {
        ports_list.element(index)?
    } else {
        dirs.element(index - n)?
    };
    p.set(c"candidate", value)?;
    p.set(c"debug", flag(p, debug)?)?;
    let job = async_result(p, || {
        if debug {
            let probe = owner.get(c"probeDebugPort")?;
            if callable(probe)? {
                probe.call_plain(&[owner.get(c"host")?, value])
            } else {
                http_json(ctx(
                    p,
                    &[
                        ("host", owner.get(c"host")?),
                        ("port", value),
                        ("connectTimeoutMs", owner.get(c"connectTimeoutMs")?),
                    ],
                )?)
            }
        } else {
            let file = path_join(p, &[value, text(p, "DevToolsActivePort")?])?;
            let reader = owner.get(c"readFile")?;
            if callable(reader)? {
                reader.call_plain(&[file])
            } else {
                call(
                    ports(p)?.get(c"fsAsync")?,
                    c"readFile",
                    &[file, text(p, "utf8")?],
                )
            }
        }
    })?;
    let job = then(job, p, |p, a| {
        let owner = p.get(c"owner")?;
        let value = p.get(c"candidate")?;
        if p.get(c"debug")?.truthy()? {
            let detail = cat(p, &[owner.get(c"host")?, text(p, ":")?, value])?;
            let ws = a[0].optional(c"webSocketDebuggerUrl")?;
            let row = fields(p, &[("source", text(p, "debug-port")?), ("detail", detail)])?;
            if ws.truthy()? {
                row.set(c"wsUrl", ws)?;
                push(p.get(c"found")?, row)?
            } else {
                row.set(c"reason", text(p, "no webSocketDebuggerUrl")?)?;
                push(p.get(c"tried")?, row)?
            }
        } else {
            let parsed = parsed(a[0])?;
            let row = fields(p, &[("source", text(p, "profile")?), ("detail", value)])?;
            if parsed.truthy()? {
                row.set(
                    c"wsUrl",
                    cat(
                        p,
                        &[
                            text(p, "ws://")?,
                            owner.get(c"host")?,
                            text(p, ":")?,
                            parsed.get(c"port")?,
                            parsed.get(c"path")?,
                        ],
                    )?,
                )?;
                let resolved = call(ports(p)?.get(c"path")?, c"resolve", &[value])?;
                row.set(
                    c"approvalGated",
                    flag(p, has(owner.get(c"gated")?, resolved)?)?,
                )?;
                push(p.get(c"found")?, row)?
            } else {
                row.set(c"reason", text(p, "unparsable DevToolsActivePort")?)?;
                push(p.get(c"tried")?, row)?
            }
        }
        discover_next(p, &mut [])
    })?;
    recover(job, p, |p, a| {
        let owner = p.get(c"owner")?;
        let debug = p.get(c"debug")?.truthy()?;
        let row = fields(
            p,
            &[
                (
                    "source",
                    text(p, if debug { "debug-port" } else { "profile" })?,
                ),
                (
                    "detail",
                    if debug {
                        cat(
                            p,
                            &[owner.get(c"host")?, text(p, ":")?, p.get(c"candidate")?],
                        )?
                    } else {
                        p.get(c"candidate")?
                    },
                ),
                (
                    "reason",
                    if debug {
                        a[0].get(c"message")?
                    } else {
                        text(p, "no DevToolsActivePort")?
                    },
                ),
            ],
        )?;
        push(p.get(c"tried")?, row)?;
        discover_next(p, &mut [])
    })
}
fn discover(p: L<'_>) -> Result<L<'_>> {
    let s = ctx(
        p,
        &[
            ("owner", p),
            ("index", num(p, 0.)?),
            ("found", array(p)?),
            ("tried", array(p)?),
        ],
    )?;
    async_result(s, || discover_next(s, &mut []))
}
fn command_settle<'a>(p: L<'a>, id: L<'a>, value: L<'a>, reject: bool) -> Result<()> {
    let pending = p.get(c"pending")?;
    if !has(pending, id)? {
        return Ok(());
    }
    let entry = get(pending, id)?;
    delete(pending, id)?;
    clear_timer(entry, c"timer")?;
    settle(entry, value, reject)?;
    Ok(())
}
fn fail_pending<'a>(p: L<'a>, err: L<'a>) -> Result<()> {
    let items = list(call(p.get(c"pending")?, c"keys", &[])?)?;
    items.for_each(|id| command_settle(p, id, err, true))
}
fn connect_timeout<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    if !p.get(c"opened")?.truthy()? {
        ignore(p, p.get(c"socket")?, c"close", &[])?;
        settle(p, error_value(p, "connect timeout")?, true)?;
    }
    undef(p)
}
fn socket_open<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    p.set(c"opened", flag(p, true)?)?;
    clear_timer(p, c"timer")?;
    let browser = methods(
        p,
        &[
            ("send", 3, |p, a| {
                let id = p.get(c"nextId")?.number()? + 1.;
                p.set(c"nextId", num(p, id)?)?;
                let frame = fields(
                    p,
                    &[
                        ("id", num(p, id)?),
                        ("method", a[0]),
                        ("params", or(a[1], obj(p)?)?),
                    ],
                )?;
                if a[2].truthy()? {
                    frame.set(c"sessionId", a[2])?;
                }
                let entry = ctx(
                    p,
                    &[("socketOwner", p), ("id", num(p, id)?), ("method", a[0])],
                )?;
                let job = promise(entry)?;
                put(p.get(c"pending")?, num(p, id)?, entry)?;
                match call(p.get(c"socket")?, c"send", &[stringify(frame)?]) {
                    Ok(_) => {
                        timer(
                            entry,
                            c"timer",
                            p.get(c"owner")?.get(c"commandTimeoutMs")?,
                            |entry, _| {
                                let p = entry.get(c"socketOwner")?;
                                command_settle(
                                    p,
                                    entry.get(c"id")?,
                                    error_value(
                                        p,
                                        &format!("CDP timeout: {}", strv(entry.get(c"method")?)?),
                                    )?,
                                    true,
                                )?;
                                undef(p)
                            },
                            false,
                        )?;
                    }
                    Err(e) => {
                        let cause = caught_value(p, e)?;
                        delete(p.get(c"pending")?, num(p, id)?)?;
                        settle(entry, cause, true)?;
                    }
                }
                Ok(job)
            }),
            ("on", 1, |p, a| {
                call(p.get(c"listeners")?, c"add", &[a[0]])?;
                function(
                    fields(
                        p,
                        &[("listeners", p.get(c"listeners")?), ("listener", a[0])],
                    )?,
                    "off",
                    0,
                    0,
                    |p, _| call(p.get(c"listeners")?, c"delete", &[p.get(c"listener")?]),
                )
            }),
            ("close", 0, |p, _| {
                ignore(p, p.get(c"socket")?, c"close", &[])?;
                undef(p)
            }),
        ],
    )?;
    let c = p.get(c"candidate")?;
    for key in [c"source", c"detail", c"wsUrl"] {
        browser.set(key, c.get(key)?)?;
    }
    settle(p, browser, false)
}
fn open_socket<'a>(owner: L<'a>, candidate: L<'a>) -> Result<L<'a>> {
    let p = ctx(
        owner,
        &[
            ("owner", owner),
            ("candidate", candidate),
            ("pending", map(owner)?),
            ("listeners", set(owner)?),
            ("nextId", num(owner, 0.)?),
        ],
    )?;
    let job = promise(p)?;
    let open = owner.get(c"openSocket")?;
    let socket = if callable(open)? {
        open.call_plain(&[candidate.get(c"wsUrl")?, candidate])?
    } else if gateway(candidate, owner.get(c"env")?)? {
        call(
            module(p, c"relay")?,
            c"openCdpSocket",
            &[
                candidate.get(c"wsUrl")?,
                fields(p, &[("env", owner.get(c"env")?)])?,
            ],
        )?
    } else {
        ports(p)?.get(c"WebSocket")?.construct(&[
            candidate.get(c"wsUrl")?,
            fields(
                p,
                &[
                    ("perMessageDeflate", flag(p, false)?),
                    ("maxPayload", num(p, 16777216.)?),
                ],
            )?,
        ])?
    };
    p.set(c"socket", socket)?;
    timer(
        p,
        c"timer",
        owner.get(c"connectTimeoutMs")?,
        connect_timeout,
        false,
    )?;
    on(socket, "pending", p, |p, _| {
        if !p.get(c"opened")?.truthy()? {
            clear_timer(p, c"timer")?;
            timer(
                p,
                c"timer",
                p.get(c"owner")?.get(c"approvalTimeoutMs")?,
                connect_timeout,
                false,
            )?;
        }
        undef(p)
    })?;
    on(socket, "message", p, |p, a| {
        let message = p.catch(|| parse(call(a[0], c"toString", &[])?))?;
        let Some(message) = message else {
            return undef(p);
        };
        let id = message.get(c"id")?;
        if id.truthy()? && has(p.get(c"pending")?, id)? {
            let e = message.get(c"error")?;
            let value = if e.truthy()? {
                error_value(p, &strv(or(e.get(c"message")?, text(p, "CDP error")?)?)?)?
            } else {
                message.get(c"result")?
            };
            command_settle(p, id, value, e.truthy()?)?;
        } else {
            p.get(c"listeners")?.for_each(|l| {
                p.catch(|| l.call_plain(&[message]))?;
                Ok(())
            })?;
        }
        undef(p)
    })?;
    on(socket, "error", p, |p, a| {
        clear_timer(p, c"timer")?;
        fail_pending(p, a[0])?;
        if !p.get(c"opened")?.truthy()? {
            ignore(p, p.get(c"socket")?, c"close", &[])?;
            settle(p, a[0], true)?;
        }
        undef(p)
    })?;
    on(socket, "close", p, |p, _| {
        clear_timer(p, c"timer")?;
        fail_pending(p, error_value(p, "CDP socket closed")?)?;
        undef(p)
    })?;
    on(socket, "open", p, socket_open)?;
    Ok(job)
}
fn attach_next<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let found = p.get(c"found")?;
    let i = p.get(c"index")?.number()? as u32;
    if i >= length(found)? {
        let e = ports(p)?.get(c"ChromeUnavailableError")?.construct(&[
            text(p, "no reachable Chrome DevTools endpoint")?,
            p.get(c"tried")?,
        ])?;
        e.set(c"name", text(p, "ChromeUnavailableError")?)?;
        e.set(c"code", text(p, "chrome_unavailable")?)?;
        e.set(c"tried", p.get(c"tried")?)?;
        return Err(e.throw_error());
    }
    let c = found.element(i)?;
    p.set(c"candidate", c)?;
    p.set(c"index", num(p, i as f64 + 1.)?)?;
    p.set(c"browser", null(p)?)?;
    let job = async_result(p, || open_socket(p.get(c"owner")?, c))?;
    let job = then(job, p, |p, a| {
        p.set(c"browser", a[0])?;
        then(
            call(a[0], c"send", &[text(p, "Browser.getVersion")?])?,
            p,
            |p, _| p.get(c"browser"),
        )
    })?;
    recover(job, p, |p, a| {
        let b = p.get(c"browser")?;
        if b.truthy()? {
            call(b, c"close", &[])?;
        }
        let c = p.get(c"candidate")?;
        push(
            p.get(c"tried")?,
            fields(
                p,
                &[
                    ("source", c.get(c"source")?),
                    ("detail", c.get(c"detail")?),
                    ("reason", a[0].get(c"message")?),
                ],
            )?,
        )?;
        attach_next(p, &mut [])
    })
}
fn attach(p: L<'_>) -> Result<L<'_>> {
    then(discover(p)?, p, |p, a| {
        attach_next(
            ctx(
                p,
                &[
                    ("owner", p),
                    ("found", a[0].get(c"found")?),
                    ("tried", a[0].get(c"tried")?),
                    ("index", num(p, 0.)?),
                ],
            )?,
            &mut [],
        )
    })
}
fn page_send<'a>(p: L<'a>, method: &str, params: L<'a>) -> Result<L<'a>> {
    call(
        p.get(c"browser")?,
        c"send",
        &[text(p, method)?, params, p.get(c"sessionId")?],
    )
}
fn wait_poll<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let job = recover(
        async_result(p, || p.get(c"predicate")?.call_plain(&[]))?,
        p,
        |p, _| null(p),
    )?;
    then(job, p, |p, a| {
        if a[0].truthy()? {
            return Ok(a[0]);
        }
        let owner = p.get(c"owner")?;
        if clock(owner)?.number()? >= p.get(c"deadline")?.number()? {
            return null(p);
        }
        then(promise_after(p, p.get(c"interval")?)?, p, wait_poll)
    })
}
fn page<'a>(owner: L<'a>, browser: L<'a>, session: L<'a>) -> Result<L<'a>> {
    let p = ctx(
        owner,
        &[
            ("owner", owner),
            ("browser", browser),
            ("sessionId", session),
            ("responses", array(owner)?),
        ],
    )?;
    let listener = function(p, "responseReceived", 1, 1, |p, a| {
        let m = a[0];
        if !m.get(c"sessionId")?.equals(p.get(c"sessionId")?)?
            || !m.get(c"method")?.is_string("Network.responseReceived")?
        {
            return undef(p);
        }
        let params = m.get(c"params")?;
        let r = params.optional(c"response")?;
        push(
            p.get(c"responses")?,
            fields(
                p,
                &[
                    ("requestId", params.get(c"requestId")?),
                    ("url", or(r.optional(c"url")?, text(p, "")?)?),
                    ("status", r.optional(c"status")?),
                ],
            )?,
        )?;
        undef(p)
    })?;
    let off = call(browser, c"on", &[listener])?;
    let api = defaulted_methods(
        p,
        &[
            ("send", 2, 2, |p, a| {
                call(
                    p.get(c"browser")?,
                    c"send",
                    &[a[0], a[1], p.get(c"sessionId")?],
                )
            }),
            ("enable", 1, 1, |p, a| {
                let jobs = array(p)?;
                a[0].for_each(|d| {
                    push(
                        jobs,
                        page_send(p, &format!("{}.enable", strv(d)?), obj(p)?)?,
                    )
                })?;
                all(jobs)
            }),
            ("navigate", 1, 1, |p, a| {
                page_send(p, "Page.navigate", fields(p, &[("url", a[0])])?)
            }),
            ("evaluate", 1, 2, |p, a| {
                async_result(p, || {
                    let opts = default_object(a[1])?;
                    then(
                        page_send(
                            p,
                            "Runtime.evaluate",
                            fields(
                                p,
                                &[
                                    ("expression", a[0]),
                                    ("returnByValue", flag(p, true)?),
                                    (
                                        "awaitPromise",
                                        with_default(opts.get(c"awaitPromise")?, flag(p, false)?)?,
                                    ),
                                ],
                            )?,
                        )?,
                        p,
                        |p, a| {
                            let r = a[0].optional(c"result")?;
                            if r.truthy()? {
                                r.get(c"value")
                            } else {
                                undef(p)
                            }
                        },
                    )
                })
            }),
            ("responseBody", 1, 1, |p, a| {
                async_result(p, || {
                    then(
                        page_send(
                            p,
                            "Network.getResponseBody",
                            fields(p, &[("requestId", a[0])])?,
                        )?,
                        p,
                        |p, a| {
                            let b = a[0];
                            if !b.truthy()? {
                                return text(p, "");
                            }
                            if b.get(c"base64Encoded")?.truthy()? {
                                call(
                                    call(
                                        ports(p)?.get(c"Buffer")?,
                                        c"from",
                                        &[b.get(c"body")?, text(p, "base64")?],
                                    )?,
                                    c"toString",
                                    &[text(p, "utf8")?],
                                )
                            } else {
                                b.get(c"body")
                            }
                        },
                    )
                })
            }),
            ("findResponse", 1, 1, |p, a| {
                call(p.get(c"responses")?, c"find", &[a[0]])
            }),
            ("waitFor", 1, 2, |p, a| {
                async_result(p, || {
                    let opts = default_object(a[1])?;
                    let owner = p.get(c"owner")?;
                    let budget =
                        with_default(opts.get(c"timeoutMs")?, owner.get(c"commandTimeoutMs")?)?;
                    let state = ctx(
                        p,
                        &[
                            ("owner", owner),
                            ("predicate", a[0]),
                            ("deadline", add_number(clock(owner)?, budget.number()?)?),
                            (
                                "interval",
                                with_default(opts.get(c"intervalMs")?, num(p, 600.)?)?,
                            ),
                        ],
                    )?;
                    async_result(state, || wait_poll(state, &mut []))
                })
            }),
        ],
    )?;
    api.set(c"sessionId", session)?;
    api.set(c"responses", p.get(c"responses")?)?;
    api.set(c"dispose", off)?;
    Ok(api)
}
fn with_page<'a>(p: L<'a>, fn_: L<'a>, opts: L<'a>) -> Result<L<'a>> {
    let opts = default_object(opts)?;
    let browser = with_default(opts.get(c"browser")?, null(p)?)?;
    let state = ctx(
        p,
        &[
            ("owner", p),
            ("fn", fn_),
            (
                "url",
                with_default(opts.get(c"url")?, text(p, "about:blank")?)?,
            ),
            ("owned", flag(p, !browser.truthy()?)?),
        ],
    )?;
    let job = if browser.truthy()? {
        resolved(browser)?
    } else {
        attach(p)?
    };
    then(job, state, |p, a| {
        let b = a[0];
        p.set(c"browser", b)?;
        let job = then(
            invoke(
                b,
                c"send",
                &[
                    text(p, "Target.createTarget")?,
                    fields(
                        p,
                        &[("url", p.get(c"url")?), ("background", flag(p, true)?)],
                    )?,
                ],
            )?,
            p,
            |p, a| {
                let id = a[0].optional(c"targetId")?;
                p.set(c"targetId", id)?;
                if !id.truthy()? {
                    return Err(
                        error_value(p, "Target.createTarget returned no targetId")?.throw_error()
                    );
                }
                then(
                    call(
                        p.get(c"browser")?,
                        c"send",
                        &[
                            text(p, "Target.attachToTarget")?,
                            fields(p, &[("targetId", id), ("flatten", flag(p, true)?)])?,
                        ],
                    )?,
                    p,
                    |p, a| {
                        let id = a[0].optional(c"sessionId")?;
                        if !id.truthy()? {
                            return Err(error_value(
                                p,
                                "Target.attachToTarget returned no sessionId",
                            )?
                            .throw_error());
                        }
                        let page = page(p.get(c"owner")?, p.get(c"browser")?, id)?;
                        p.set(c"page", page)?;
                        p.get(c"fn")?.call_plain(&[page])
                    },
                )
            },
        )?;
        finally(job, p, |p, _| {
            let page = p.get(c"page")?;
            if page.truthy()? {
                call(page, c"dispose", &[])?;
            }
            let id = p.get(c"targetId")?;
            let job = if id.truthy()? {
                recover(
                    invoke(
                        p.get(c"browser")?,
                        c"send",
                        &[
                            text(p, "Target.closeTarget")?,
                            fields(p, &[("targetId", id)])?,
                        ],
                    )?,
                    p,
                    |p, _| undef(p),
                )?
            } else {
                resolved(undef(p)?)?
            };
            then(job, p, |p, _| {
                if p.get(c"owned")?.truthy()? {
                    call(p.get(c"browser")?, c"close", &[])?;
                }
                undef(p)
            })
        })
    })
}
fn create<'a>(p: L<'a>, o: L<'a>) -> Result<L<'a>> {
    let o = default_object(o)?;
    let p = ctx(p, &[])?;
    for (key, value) in [
        (c"host", text(p, "127.0.0.1")?),
        (c"ports", strings(p, &[])?),
        (c"profileDirs", default_profiles(p)?),
        (c"connectTimeoutMs", num(p, 3000.)?),
        (c"commandTimeoutMs", num(p, 15000.)?),
        (c"approvalTimeoutMs", num(p, 60000.)?),
        (c"env", env(p)?),
        (c"gatedProfileDirs", default_profiles(p)?),
    ] {
        if key == c"ports" {
            p.set(
                c"debugPorts",
                with_default(o.get(key)?, array_of(p, &[num(p, 9222.)?])?)?,
            )?
        } else {
            p.set(key, with_default(o.get(key)?, value)?)?
        }
    }
    for key in [c"readFile", c"probeDebugPort", c"openSocket", c"now"] {
        p.set(key, o.get(key)?)?;
    }
    let gated = set(p)?;
    p.get(c"gatedProfileDirs")?.for_each(|d| {
        call(
            gated,
            c"add",
            &[call(ports(p)?.get(c"path")?, c"resolve", &[d])?],
        )?;
        Ok(())
    })?;
    p.set(c"gated", gated)?;
    defaulted_methods(
        p,
        &[
            ("discover", 0, 0, |p, _| discover(p)),
            ("attach", 0, 0, |p, _| async_result(p, || attach(p))),
            ("withPage", 1, 2, |p, a| {
                async_result(p, || with_page(p, a[0], a[1]))
            }),
            ("getCookies", 1, 2, |p, a| {
                async_result(p, || {
                    let opts = default_object(a[1])?;
                    let b = with_default(opts.get(c"browser")?, null(p)?)?;
                    let owner = p;
                    let p = ctx(
                        p,
                        &[
                            ("site", a[0]),
                            ("owner", owner),
                            ("owned", flag(p, !b.truthy()?)?),
                        ],
                    )?;
                    async_result(p, || {
                        then(
                            if b.truthy()? {
                                resolved(b)?
                            } else {
                                attach(p.get(c"owner")?)?
                            },
                            p,
                            |p, a| {
                                let b = a[0];
                                p.set(c"browser", b)?;
                                let job = then(
                                    invoke(b, c"send", &[text(p, "Storage.getCookies")?, obj(p)?])?,
                                    p,
                                    |p, a| {
                                        let all = a[0].optional(c"cookies")?;
                                        let out = array(p)?;
                                        if all.is_array()? {
                                            all.for_each(|c| {
                                                if cookie_matches(
                                                    c.get(c"domain")?,
                                                    p.get(c"site")?,
                                                )? {
                                                    push(out, c)?
                                                }
                                                Ok(())
                                            })?;
                                        }
                                        Ok(out)
                                    },
                                )?;
                                finally(job, p, |p, _| {
                                    if p.get(c"owned")?.truthy()? {
                                        call(p.get(c"browser")?, c"close", &[])?;
                                    }
                                    undef(p)
                                })
                            },
                        )
                    })
                })
            }),
        ],
    )
}
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    let api = defaulted_methods(
        p,
        &[
            ("createChromeCdp", 0, 1, |p, a| create(p, a[0])),
            ("useGateway", 1, 2, |p, a| {
                flag(p, gateway(a[0], with_default(a[1], env(p)?)?)?)
            }),
            ("defaultProfileDirs", 0, 3, |p, a| {
                profiles(
                    p,
                    with_default(a[0], ports(p)?.get(c"process")?.get(c"platform")?)?,
                    with_default(a[1], env(p)?)?,
                    with_default(a[2], home(p)?)?,
                )
            }),
            ("parseDevToolsActivePort", 1, 1, |_, a| parsed(a[0])),
            ("cookieDomainMatches", 2, 2, |p, a| {
                flag(p, cookie_matches(a[0], a[1])?)
            }),
            ("portsFromEnv", 0, 2, |p, a| {
                let e = with_default(a[0], env(p)?)?;
                let values = call(
                    empty(e.get(c"MULTICC_CHROME_CDP_PORTS")?)?,
                    c"split",
                    &[text(p, ",")?],
                )?;
                let values = call(values, c"concat", &[with_default(a[1], array(p)?)?])?;
                let result = array(p)?;
                values.for_each(|v| {
                    let n = trim(string(v)?)?.explicit_number()?;
                    if n.is_finite() && n.fract() == 0. && n > 0. && n <= 65535. {
                        let n = num(p, n)?;
                        if !contains(result, n)? {
                            push(result, n)?
                        }
                    }
                    Ok(())
                })?;
                if length(result)? == 0 {
                    push(result, num(p, 9222.)?)?;
                }
                Ok(result)
            }),
            ("profileDirsFromEnv", 0, 1, |p, a| {
                let e = with_default(a[0], env(p)?)?;
                let extra = call(
                    empty(e.get(c"MULTICC_CHROME_PROFILE_DIRS")?)?,
                    c"split",
                    &[ports(p)?.get(c"path")?.get(c"delimiter")?],
                )?;
                let result = array(p)?;
                extra.for_each(|v| {
                    let v = trim(v)?;
                    if v.truthy()? {
                        push(result, v)?
                    }
                    Ok(())
                })?;
                call(
                    result,
                    c"concat",
                    &[profiles(
                        p,
                        ports(p)?.get(c"process")?.get(c"platform")?,
                        e,
                        home(p)?,
                    )?],
                )
            }),
        ],
    )?;
    api.set(
        c"ChromeUnavailableError",
        ports(p)?.get(c"ChromeUnavailableError")?,
    )?;
    api.set(c"DEFAULT_PORTS", array_of(p, &[num(p, 9222.)?])?)?;
    Ok(api)
}
