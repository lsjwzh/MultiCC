//! Native replacement for `src/native/tui-chat-ports.js`.
use super::*;

const EXPERIMENT_MODE: &str = "tui-chat-mirror";
const EXPERIMENT_ENV: &str = "MULTICC_EXPERIMENT_TUI_CHAT";

fn public_error_text(v: L<'_>) -> Result<String> {
    let raw = if v.truthy()? && object(v)? && v.get(c"message")?.truthy()? {
        fold_string(v.get(c"message")?)?
    } else if v.truthy()? {
        fold_string(v)?
    } else {
        "unknown error".to_string()
    };
    Ok(raw
        .split('\n')
        .next()
        .unwrap_or("")
        .chars()
        .take(300)
        .collect())
}

fn is_enabled<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let val = if a[0].undefined()? {
        process(p)?
            .get(c"env")?
            .get(c"MULTICC_EXPERIMENT_TUI_CHAT")?
    } else {
        a[0]
    };
    flag(p, val.is_string("1")? || val.is_string("true")?)
}

fn owns_session<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let rec = a[0];
    flag(
        p,
        rec.truthy()? && rec.get(c"experimentalMode")?.is_string(EXPERIMENT_MODE)?,
    )
}

fn terminal_command<'a>(p: L<'a>, provider: L<'a>, record: L<'a>) -> Result<L<'a>> {
    let base = if provider.truthy()? && callable(provider.get(c"buildTerminalCmd")?)? {
        let copy = fields(p, &[])?;
        copy.spread_from(record)?;
        copy.set(c"cliSessionId", null(p)?)?;
        string(call(provider, c"buildTerminalCmd", &[copy])?)?
    } else {
        text(p, "codex")?
    };
    cat(
        p,
        &[
            base,
            text(
                p,
                " --no-alt-screen --ask-for-approval never --sandbox workspace-write",
            )?,
        ],
    )
}

fn broadcast<'a>(c: L<'a>, payload: L<'a>) -> Result<()> {
    let send = c.get(c"send")?;
    let clients = c.get(c"clients")?;
    let list = call(c.global()?.get(c"Array")?, c"from", &[clients])?;
    list.for_each(|client| {
        send.call_plain(&[client, payload])?;
        Ok(())
    })
}

fn announce_trust<'a>(c: L<'a>, target: Option<L<'a>>) -> Result<()> {
    let question = cat(
        c,
        &[
            text(c, "实验 TUI 首次打开工作树，需要确认是否信任目录：")?,
            c.get(c"cwd")?,
        ],
    )?;
    let payload = fields(
        c,
        &[
            ("type", text(c, "user_input_required")?),
            ("requestId", c.get(c"trustRequestId")?),
            ("question", question),
            ("options", strings(c, &["Yes, continue", "No, quit"])?),
            ("allowMultiple", flag(c, false)?),
        ],
    )?;
    if let Some(t) = target {
        c.get(c"send")?.call_plain(&[t, payload])?;
    } else if !c.get(c"trustAnnounced")?.is_true()? {
        c.set(c"trustAnnounced", flag(c, true)?)?;
        broadcast(c, payload)?;
    }
    Ok(())
}

fn flush_input_queue<'a>(c: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(c, || {
        if c.get(c"stopped")?.is_true()?
            || !c.get(c"ready")?.is_true()?
            || c.get(c"trustPending")?.is_true()?
            || c.get(c"injecting")?.is_true()?
        {
            return undef(c);
        }
        let next = call(c.get(c"history")?, c"nextInput", &[])?;
        if next.nullish()? {
            return undef(c);
        }
        c.set(c"injecting", flag(c, true)?)?;
        let job = then(
            call(
                c.get(c"tmuxApi")?,
                c"tmuxWriteInput",
                &[c.get(c"runtimeId")?, next],
            )?,
            c,
            |c, _| {
                promise(c, |c, cb| {
                    call(c.get(c"timers")?, c"setTimeout", &[cb[0], num(c, 150.0)?])?;
                    undef(c)
                })
            },
        )?;
        let job = then(job, c, |c, _| {
            if c.get(c"stopped")?.is_true()? {
                return undef(c);
            }
            let w = call(
                c.get(c"tmuxApi")?,
                c"tmuxWriteInput",
                &[c.get(c"runtimeId")?, text(c, "\r")?],
            )?;
            then(w, c, |c, _| {
                if c.get(c"stopped")?.is_true()? {
                    return undef(c);
                }
                call(c.get(c"history")?, c"injected", &[])?;
                c.get(c"setSessionStatus")?.call_plain(&[
                    c.get(c"sessionId")?,
                    fields(
                        c,
                        &[("status", text(c, "running")?), ("currentFile", null(c)?)],
                    )?,
                ])?;
                undef(c)
            })
        })?;
        let job = recover(job, c, |c, a| {
            let msg = format!("实验消息注入 TUI 失败：{}", public_error_text(a[0])?);
            broadcast(
                c,
                fields(c, &[("type", text(c, "error")?), ("error", text(c, &msg)?)])?,
            )?;
            undef(c)
        })?;
        finally(job, c, |c, _| {
            c.set(c"injecting", flag(c, false)?)?;
            undef(c)
        })
    })
}

fn mark_ready<'a>(c: L<'a>) -> Result<()> {
    if c.get(c"ready")?.is_true()? {
        return Ok(());
    }
    c.set(c"ready", flag(c, true)?)?;
    c.set(c"trustPending", flag(c, false)?)?;
    broadcast(
        c,
        fields(
            c,
            &[
                ("type", text(c, "system")?),
                (
                    "message",
                    text(c, "🧪 Codex TUI 已就绪，开始投递实验消息。")?,
                ),
            ],
        )?,
    )?;
    let _ = flush_input_queue(c, &mut [])?;
    Ok(())
}

fn poll_readiness<'a>(c: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(c, || {
        let tmux = c.get(c"tmuxApi")?;
        if c.get(c"stopped")?.is_true()?
            || c.get(c"ready")?.is_true()?
            || !callable(tmux.get(c"tmuxCapturePane")?)?
        {
            return undef(c);
        }
        let job = recover(
            call(tmux, c"tmuxCapturePane", &[c.get(c"runtimeId")?])?,
            c,
            |c, _| text(c, "__TUI_CAPTURE_ERR__"),
        )?;
        then(job, c, |c, a| {
            if a[0].is_string("__TUI_CAPTURE_ERR__")? {
                return undef(c);
            }
            if c.get(c"stopped")?.is_true()? || c.get(c"ready")?.is_true()? {
                return undef(c);
            }
            let pane_str = if a[0].truthy()? {
                string(a[0])?
            } else {
                text(c, "")?
            };
            let status = call(
                native(c)?,
                c"tuiPaneStatus",
                &[pane_str, c.get(c"hasRollout")?],
            )?;
            if status.is_string("ready")? {
                mark_ready(c)?;
            } else if status.is_string("trust")? {
                c.set(c"trustPending", flag(c, true)?)?;
                announce_trust(c, None)?;
            }
            undef(c)
        })
    })
}

fn read_rollout<'a>(c: L<'a>, live: bool) -> Result<L<'a>> {
    let ctx = state(c, &[("c", c), ("live", flag(c, live)?)])?;
    async_result(ctx, || {
        let c = ctx.get(c"c")?;
        if c.get(c"stopped")?.is_true()? || c.get(c"reading")?.is_true()? {
            return undef(c);
        }
        c.set(c"reading", flag(c, true)?)?;
        let job = then(
            call(c.get(c"rollout")?, c"read", &[c.get(c"nativeSessionId")?])?,
            ctx,
            |ctx, a| {
                let c = ctx.get(c"c")?;
                let lines = a[0];
                if c.get(c"stopped")?.is_true()? || lines.nullish()? {
                    return undef(c);
                }
                c.set(c"hasRollout", flag(c, true)?)?;
                if !lines.truthy()? {
                    return undef(c);
                }
                let effects = call(c.get(c"history")?, c"consume", &[lines, ctx.get(c"live")?])?;
                effects.for_each(|effect| {
                    let nid = effect.get(c"nativeId")?;
                    if nid.truthy()? && !c.get(c"nativeSessionId")?.truthy()? {
                        c.set(c"nativeSessionId", nid)?;
                        c.get(c"record")?.set(c"cliSessionId", nid)?;
                        c.get(c"saveBestEffort")?
                            .call_plain(&[text(c, "experiment.tui-chat-native-session")?])?;
                    }
                    let st = effect.get(c"status")?;
                    if st.truthy()? {
                        c.get(c"setSessionStatus")?.call_plain(&[
                            c.get(c"sessionId")?,
                            fields(c, &[("status", st), ("currentFile", null(c)?)])?,
                        ])?;
                    }
                    let frame = effect.get(c"frame")?;
                    if frame.truthy()? {
                        broadcast(c, frame)?;
                    }
                    if effect.get(c"flush")?.truthy()? {
                        call(
                            c.get(c"timers")?,
                            c"setTimeout",
                            &[c.get(c"flushFn")?, num(c, 100.0)?],
                        )?;
                    }
                    Ok(())
                })?;
                undef(c)
            },
        )?;
        finally(job, c, |c, _| {
            c.set(c"reading", flag(c, false)?)?;
            undef(c)
        })
    })
}

fn answer_trust<'a>(c: L<'a>, ws: L<'a>, message: L<'a>) -> Result<L<'a>> {
    let raw = message.get(c"text")?;
    let trimmed = if raw.truthy()? {
        fold_string(raw)?.trim().to_string()
    } else {
        String::new()
    };
    let lower = trimmed.to_ascii_lowercase();
    let approved = matches!(
        lower.as_str(),
        "1" | "y" | "yes" | "yes, continue" | "yes,continue"
    ) || trimmed == "确认"
        || trimmed == "继续"
        || (lower.starts_with("yes,") && lower[4..].trim() == "continue");
    let denied = matches!(lower.as_str(), "2" | "n" | "no" | "no, quit" | "no,quit")
        || trimmed == "取消"
        || trimmed == "退出"
        || (lower.starts_with("no,") && lower[3..].trim() == "quit");
    if !approved && !denied {
        announce_trust(c, Some(ws))?;
        return resolved(undef(c)?);
    }
    let client_msg_id = message.get(c"clientMsgId")?;
    if client_msg_id.truthy()? {
        broadcast(
            c,
            fields(
                c,
                &[
                    ("type", text(c, "session_queue")?),
                    ("event", text(c, "queued")?),
                    ("queued", flag(c, false)?),
                    ("message", text(c, &trimmed)?),
                    ("clientMsgId", client_msg_id),
                    ("items", array(c)?),
                    ("state", text(c, "starting")?),
                ],
            )?,
        )?;
    }
    let ctx = state(c, &[("c", c), ("approved", flag(c, approved)?)])?;
    let job = then(
        call(
            c.get(c"tmuxApi")?,
            c"tmuxWriteInput",
            &[
                c.get(c"runtimeId")?,
                text(c, if approved { "1" } else { "2" })?,
            ],
        )?,
        ctx,
        |ctx, _| {
            let c = ctx.get(c"c")?;
            promise(c, |c, cb| {
                call(c.get(c"timers")?, c"setTimeout", &[cb[0], num(c, 100.0)?])?;
                undef(c)
            })
        },
    )?;
    then(job, ctx, |ctx, _| {
        let c = ctx.get(c"c")?;
        if c.get(c"stopped")?.is_true()? {
            return undef(c);
        }
        let w = call(
            c.get(c"tmuxApi")?,
            c"tmuxWriteInput",
            &[c.get(c"runtimeId")?, text(c, "\r")?],
        )?;
        then(w, ctx, |ctx, _| {
            let c = ctx.get(c"c")?;
            if c.get(c"stopped")?.is_true()? {
                return undef(c);
            }
            c.set(c"trustPending", flag(c, false)?)?;
            c.set(c"trustAnnounced", flag(c, false)?)?;
            if !ctx.get(c"approved")?.is_true()? {
                broadcast(
                    c,
                    fields(
                        c,
                        &[
                            ("type", text(c, "error")?),
                            ("error", text(c, "用户拒绝信任实验工作树，TUI 未启动。")?),
                        ],
                    )?,
                )?;
            }
            undef(c)
        })
    })
}

fn create_controller<'a>(p: L<'a>, cfg: L<'a>) -> Result<L<'a>> {
    let sid = cfg.get(c"sessionId")?;
    let record = cfg.get(c"record")?;
    let cwd = cfg.get(c"cwd")?;
    let runtime_id = cat(p, &[sid, text(p, "-tui-mirror")?])?;
    let trust_request_id = cat(p, &[text(p, "tui-trust:")?, sid])?;
    let clients = p.global()?.get(c"Set")?.construct(&[])?;
    let proj_ports = fields(p, &[("crypto", require(p, "node:crypto")?)])?;
    let history = call(native(p)?, c"tuiHistoryApi", &[proj_ports])?;
    let now_val = call(p.global()?.get(c"Date")?, c"now", &[])?.number()?;
    let rollout = native(p)?.get(c"TuiRolloutReader")?.construct(&[
        cfg.get(c"sessionsRoot")?,
        cwd,
        num(p, now_val - 10000.0)?,
    ])?;
    let tmux_api = cfg.get(c"tmuxApi")?;
    let ready_init = !callable(tmux_api.get(c"tmuxCapturePane")?)?;
    let native_sid = fallback(record.get(c"cliSessionId")?, V::Null)?;

    let c = state(
        p,
        &[
            ("sessionId", sid),
            ("record", record),
            ("cwd", cwd),
            ("provider", cfg.get(c"provider")?),
            ("send", cfg.get(c"send")?),
            ("setSessionStatus", cfg.get(c"setSessionStatus")?),
            ("saveBestEffort", cfg.get(c"saveBestEffort")?),
            ("logger", cfg.get(c"logger")?),
            ("timers", cfg.get(c"timers")?),
            ("tmuxApi", tmux_api),
            ("runtimeId", runtime_id),
            ("trustRequestId", trust_request_id),
            ("clients", clients),
            ("history", history),
            ("rollout", rollout),
            ("hasRollout", flag(p, false)?),
            ("reading", flag(p, false)?),
            ("pollTimer", null(p)?),
            ("readinessTimer", null(p)?),
            ("ready", flag(p, ready_init)?),
            ("trustPending", flag(p, false)?),
            ("trustAnnounced", flag(p, false)?),
            ("injecting", flag(p, false)?),
            ("started", flag(p, false)?),
            ("stopped", flag(p, false)?),
            ("nativeSessionId", native_sid),
        ],
    )?;
    c.set(
        c"flushFn",
        function(c, "flushInputQueue", 0, 0, flush_input_queue)?,
    )?;

    let start = function(c, "start", 0, 0, |c, _| {
        async_result(c, || {
            if c.get(c"started")?.is_true()? || c.get(c"stopped")?.is_true()? {
                return undef(c);
            }
            let cwd = c.get(c"cwd")?;
            let fs = require(c, "node:fs")?;
            if !cwd.truthy()? || !call(fs, c"existsSync", &[cwd])?.truthy()? {
                return Err(
                    error_value(c, "experimental session workspace is unavailable")?.throw_error(),
                );
            }
            let has = call(
                c.get(c"tmuxApi")?,
                c"tmuxHasSession",
                &[c.get(c"runtimeId")?],
            )?;
            let step1 = then(has, c, |c, a| {
                if a[0].truthy()? {
                    return undef(c);
                }
                if c.get(c"stopped")?.is_true()? {
                    return undef(c);
                }
                let cmd = terminal_command(c, c.get(c"provider")?, c.get(c"record")?)?;
                call(
                    c.get(c"tmuxApi")?,
                    c"tmuxCreateSession",
                    &[
                        c.get(c"runtimeId")?,
                        c.get(c"cwd")?,
                        num(c, 120.0)?,
                        num(c, 40.0)?,
                        cmd,
                        fields(c, &[])?,
                    ],
                )
            })?;
            let step2 = then(step1, c, |c, _| read_rollout(c, false))?;
            then(step2, c, |c, _| {
                if c.get(c"stopped")?.is_true()? {
                    return undef(c);
                }
                let timers = c.get(c"timers")?;
                let poll_cb = function(c, "", 0, 0, |c, _| {
                    let r = read_rollout(c, true)?;
                    recover(r, c, |c, _| undef(c))
                })?;
                let ready_cb = function(c, "pollReadiness", 0, 0, poll_readiness)?;
                let pt = call(timers, c"setInterval", &[poll_cb, num(c, 250.0)?])?;
                let rt = call(timers, c"setInterval", &[ready_cb, num(c, 300.0)?])?;
                unref(pt)?;
                unref(rt)?;
                c.set(c"pollTimer", pt)?;
                c.set(c"readinessTimer", rt)?;
                let _ = poll_readiness(c, &mut [])?;
                c.set(c"started", flag(c, true)?)?;
                undef(c)
            })
        })
    })?;

    let admit = function(c, "admit", 1, 2, |c, a| {
        async_result(c, || {
            let opts = default_object(a[1])?;
            let admission = call(
                c.get(c"history")?,
                c"admit",
                &[a[0], opts.get(c"clientMsgId")?, c.get(c"ready")?],
            )?;
            let ev = admission.get(c"event")?;
            if ev.truthy()? {
                broadcast(c, ev)?;
                let _ = flush_input_queue(c, &mut [])?;
            }
            admission.get(c"result")
        })
    })?;
    c.set(c"admitFn", admit)?;

    let attach = function(c, "attach", 1, 1, |c, a| {
        let ws = a[0];
        call(c.get(c"clients")?, c"add", &[ws])?;
        ws.set(c"isAlive", flag(c, true)?)?;
        let ws_ctx = state(c, &[("c", c), ("ws", ws)])?;
        call(
            ws,
            c"on",
            &[
                text(c, "pong")?,
                function(ws_ctx, "", 0, 0, |w, _| {
                    w.get(c"ws")?.set(c"isAlive", flag(w, true)?)?;
                    undef(w)
                })?,
            ],
        )?;
        let rec = c.get(c"record")?;
        let send = c.get(c"send")?;
        let init_msg = fields(
            c,
            &[
                ("type", text(c, "system")?),
                ("subtype", text(c, "init")?),
                ("cwd", c.get(c"cwd")?),
                ("session", c.get(c"sessionId")?),
                ("session_id", c.get(c"sessionId")?),
                ("cli", text(c, "codex")?),
                ("is_streaming", call(c.get(c"history")?, c"running", &[])?),
                ("model", fallback(rec.get(c"model")?, V::Null)?),
                ("effectiveModel", fallback(rec.get(c"model")?, V::Null)?),
                ("effort", fallback(rec.get(c"effort")?, V::Null)?),
                ("effectiveEffort", fallback(rec.get(c"effort")?, V::Null)?),
                ("experimentalMode", text(c, EXPERIMENT_MODE)?),
            ],
        )?;
        send.call_plain(&[ws, init_msg])?;
        send.call_plain(&[
            ws,
            fields(
                c,
                &[
                    ("type", text(c, "system")?),
                    (
                        "message",
                        text(
                            c,
                            "🧪 实验会话：Codex TUI 是唯一执行者，Chat 由原生 rollout 事件旁路投影。",
                        )?,
                    ),
                ],
            )?,
        ])?;
        let messages = call(c.get(c"history")?, c"messages", &[])?;
        if messages.get(c"length")?.truthy()? {
            send.call_plain(&[
                ws,
                fields(
                    c,
                    &[
                        ("type", text(c, "chat_history")?),
                        ("messages", messages),
                        ("hasMore", flag(c, false)?),
                    ],
                )?,
            ])?;
        }
        if c.get(c"trustPending")?.is_true()? {
            announce_trust(c, Some(ws))?;
        }
        let on_message = function(ws_ctx, "", 1, 1, |w, a| {
            let c = w.get(c"c")?;
            let ws = w.get(c"ws")?;
            let job = async_result(w, || {
                if c.get(c"stopped")?.is_true()? {
                    return undef(c);
                }
                let raw_str = call(a[0], c"toString", &[])?;
                let message = json_call(c, c"parse", raw_str)?;
                let ty = message.get(c"type")?;
                if ty.is_string("ping")? {
                    return c
                        .get(c"send")?
                        .call_plain(&[ws, fields(c, &[("type", text(c, "pong")?)])?]);
                }
                if ws.get(c"_sharePerm")?.is_string("view")? {
                    return undef(c);
                }
                if ty.is_string("typing")? {
                    return undef(c);
                }
                if ty.is_string("cancel")? {
                    return call(
                        c.get(c"tmuxApi")?,
                        c"tmuxWriteInput",
                        &[c.get(c"runtimeId")?, text(c, "\x03")?],
                    );
                }
                if ty.is_string("clear_history")? {
                    return c.get(c"send")?.call_plain(&[
                        ws,
                        fields(
                            c,
                            &[
                                ("type", text(c, "system")?),
                                (
                                    "message",
                                    text(
                                        c,
                                        "实验会话以原生 TUI rollout 为事实源，暂不支持从 Chat 清空历史。",
                                    )?,
                                ),
                            ],
                        )?,
                    ]);
                }
                if ty.is_string("user_message")? && message.get(c"text")?.truthy()? {
                    if message
                        .get(c"userInputRequestId")?
                        .equals(c.get(c"trustRequestId")?)?
                    {
                        return answer_trust(c, ws, message);
                    }
                    return c.get(c"admitFn")?.call_plain(&[
                        message.get(c"text")?,
                        fields(c, &[("clientMsgId", message.get(c"clientMsgId")?)])?,
                    ]);
                }
                undef(c)
            })?;
            recover(job, w, |w, a| {
                let c = w.get(c"c")?;
                let ws = w.get(c"ws")?;
                let msg = format!("实验消息投递失败：{}", public_error_text(a[0])?);
                c.get(c"send")?.call_plain(&[
                    ws,
                    fields(c, &[("type", text(c, "error")?), ("error", text(c, &msg)?)])?,
                ])?;
                undef(c)
            })
        })?;
        call(ws, c"on", &[text(c, "message")?, on_message])?;
        let detach = function(ws_ctx, "detach", 0, 0, |w, _| {
            call(w.get(c"c")?.get(c"clients")?, c"delete", &[w.get(c"ws")?])
        })?;
        call(ws, c"on", &[text(c, "close")?, detach])?;
        call(ws, c"on", &[text(c, "error")?, detach])?;
        undef(c)
    })?;

    let stop = function(c, "stop", 0, 0, |c, _| {
        c.set(c"stopped", flag(c, true)?)?;
        let timers = c.get(c"timers")?;
        let pt = c.get(c"pollTimer")?;
        if pt.truthy()? {
            call(timers, c"clearInterval", &[pt])?;
        }
        let rt = c.get(c"readinessTimer")?;
        if rt.truthy()? {
            call(timers, c"clearInterval", &[rt])?;
        }
        c.set(c"pollTimer", null(c)?)?;
        c.set(c"readinessTimer", null(c)?)?;
        call(c.get(c"clients")?, c"clear", &[])?;
        undef(c)
    })?;

    let ctrl = fields(
        p,
        &[
            ("start", start),
            ("admit", admit),
            ("attach", attach),
            ("stop", stop),
        ],
    )?;
    call(p.global()?.get(c"Object")?, c"freeze", &[ctrl])
}

fn controller_for<'a>(rt: L<'a>, session_id: L<'a>) -> Result<L<'a>> {
    let ctx = state(rt, &[("rt", rt), ("sessionId", session_id)])?;
    async_result(ctx, || {
        let rt = ctx.get(c"rt")?;
        let sid = ctx.get(c"sessionId")?;
        let record = call(rt.get(c"records")?, c"get", &[sid])?;
        let owns_ok = rt.get(c"enabled")?.is_true()?
            && record.truthy()?
            && record
                .get(c"experimentalMode")?
                .is_string(EXPERIMENT_MODE)?;
        if !record.truthy()? || !owns_ok {
            return null(rt);
        }
        let controllers = rt.get(c"controllers")?;
        let existing = call(controllers, c"get", &[sid])?;
        if existing.truthy()? {
            return existing.get(c"ready");
        }
        let cfg = fields(
            rt,
            &[
                ("sessionId", sid),
                ("record", record),
                ("cwd", rt.get(c"cwdForSession")?.call_plain(&[record])?),
                ("provider", rt.get(c"providerFor")?.call_plain(&[record])?),
                ("sessionsRoot", rt.get(c"sessionsRoot")?),
                ("send", rt.get(c"send")?),
                ("setSessionStatus", rt.get(c"setSessionStatus")?),
                ("saveBestEffort", rt.get(c"saveBestEffort")?),
                ("logger", rt.get(c"logger")?),
                ("timers", rt.get(c"timers")?),
                ("tmuxApi", rt.get(c"tmuxApi")?),
            ],
        )?;
        let controller = create_controller(rt, cfg)?;
        let entry = fields(rt, &[("controller", controller), ("ready", null(rt)?)])?;
        call(controllers, c"set", &[sid, entry])?;
        let ectx = state(
            rt,
            &[
                ("rt", rt),
                ("sid", sid),
                ("entry", entry),
                ("controller", controller),
            ],
        )?;
        let ready = then(resolved(undef(rt)?)?, ectx, |e, _| {
            call(e.get(c"controller")?, c"start", &[])
        })?;
        let ready = then(ready, ectx, |e, _| {
            let cur = call(
                e.get(c"rt")?.get(c"controllers")?,
                c"get",
                &[e.get(c"sid")?],
            )?;
            if cur.equals(e.get(c"entry")?)? {
                e.get(c"controller")
            } else {
                null(e)
            }
        })?;
        entry.set(c"ready", ready)?;
        recover(ready, ectx, |e, a| {
            let controllers = e.get(c"rt")?.get(c"controllers")?;
            if call(controllers, c"get", &[e.get(c"sid")?])?.equals(e.get(c"entry")?)? {
                call(controllers, c"delete", &[e.get(c"sid")?])?;
            }
            call(e.get(c"controller")?, c"stop", &[])?;
            Err(a[0].throw_error())
        })
    })
}

fn create_runtime<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let opts = default_object(a[0])?;
    let enabled = opts.get(c"enabled")?.is_true()?;
    let records = opts.get(c"records")?;
    let cwd_for = opts.get(c"cwdForSession")?;
    let provider_for = opts.get(c"providerFor")?;
    let send = opts.get(c"send")?;
    let set_status = opts.get(c"setSessionStatus")?;
    let set_status = if set_status.truthy()? {
        set_status
    } else {
        function(p, "", 0, 0, no_op)?
    };
    let save_best = opts.get(c"saveBestEffort")?;
    let save_best = if save_best.truthy()? {
        save_best
    } else {
        function(p, "", 0, 0, no_op)?
    };
    let logger = opts.get(c"logger")?;
    let logger = if logger.truthy()? {
        logger
    } else {
        p.global()?.get(c"console")?
    };
    let sessions_root = opts.get(c"sessionsRoot")?;
    let sessions_root = if sessions_root.truthy()? {
        sessions_root
    } else {
        let codex_home = process(p)?.get(c"env")?.get(c"CODEX_HOME")?;
        let base = if codex_home.truthy()? {
            codex_home
        } else {
            let home = call(require(p, "node:os")?, c"homedir", &[])?;
            join_path(p, &[home, text(p, ".codex")?])?
        };
        join_path(p, &[base, text(p, "sessions")?])?
    };
    let timers = opts.get(c"timers")?;
    let timers = if timers.truthy()? {
        timers
    } else {
        let g = p.global()?;
        fields(
            p,
            &[
                ("setInterval", g.get(c"setInterval")?),
                ("clearInterval", g.get(c"clearInterval")?),
                ("setTimeout", g.get(c"setTimeout")?),
            ],
        )?
    };
    let tmux_api = opts.get(c"tmux")?;
    let tmux_api = if tmux_api.truthy()? {
        tmux_api
    } else {
        binding(p)?.get(c"tmux")?
    };

    let map_ctor = p.global()?.get(c"Map")?;
    let is_map = records.kind()? == sys::ValueType::napi_object
        && unsafe {
            let mut res = false;
            let status = sys::napi_instanceof(p.env(), records.raw(), map_ctor.raw(), &mut res);
            status == sys::Status::napi_ok && res
        };
    if !is_map {
        return Err(p.type_error("tui chat mirror records Map is required"));
    }
    if !callable(cwd_for)? {
        return Err(p.type_error("tui chat mirror cwdForSession is required"));
    }
    if !callable(provider_for)? {
        return Err(p.type_error("tui chat mirror providerFor is required"));
    }
    if !callable(send)? {
        return Err(p.type_error("tui chat mirror send is required"));
    }

    let rt = state(
        p,
        &[
            ("enabled", flag(p, enabled)?),
            ("records", records),
            ("cwdForSession", cwd_for),
            ("providerFor", provider_for),
            ("send", send),
            ("setSessionStatus", set_status),
            ("saveBestEffort", save_best),
            ("logger", logger),
            ("sessionsRoot", sessions_root),
            ("timers", timers),
            ("tmuxApi", tmux_api),
            ("controllers", map_ctor.construct(&[])?),
        ],
    )?;

    let out = fields(
        p,
        &[
            ("enabled", flag(p, enabled)?),
            ("mode", text(p, EXPERIMENT_MODE)?),
            (
                "owns",
                function(rt, "owns", 1, 1, |rt, a| {
                    flag(
                        rt,
                        rt.get(c"enabled")?.is_true()?
                            && a[0].truthy()?
                            && a[0].get(c"experimentalMode")?.is_string(EXPERIMENT_MODE)?,
                    )
                })?,
            ),
            (
                "admit",
                function(rt, "admit", 2, 3, |rt, a| {
                    let actx = state(
                        rt,
                        &[
                            ("rt", rt),
                            ("sessionId", a[0]),
                            ("text", a[1]),
                            ("options", default_object(a[2])?),
                        ],
                    )?;
                    async_result(actx, || {
                        let rt = actx.get(c"rt")?;
                        let sid = actx.get(c"sessionId")?;
                        let record = call(rt.get(c"records")?, c"get", &[sid])?;
                        let owns_ok = rt.get(c"enabled")?.is_true()?
                            && record.truthy()?
                            && record
                                .get(c"experimentalMode")?
                                .is_string(EXPERIMENT_MODE)?;
                        if !owns_ok {
                            return null(rt);
                        }
                        then(controller_for(rt, sid)?, actx, |actx, a| {
                            let ctrl = a[0];
                            if !ctrl.truthy()? {
                                return null(actx);
                            }
                            let raw = actx.get(c"text")?;
                            let s = if raw.truthy()? {
                                string(raw)?
                            } else {
                                text(actx, "")?
                            };
                            call(ctrl, c"admit", &[s, actx.get(c"options")?])
                        })
                    })
                })?,
            ),
            (
                "handleWs",
                function(rt, "handleWs", 3, 3, |rt, a| {
                    let hctx = state(rt, &[("rt", rt), ("ws", a[0]), ("urlObj", a[2])])?;
                    async_result(hctx, || {
                        let rt = hctx.get(c"rt")?;
                        let ws = hctx.get(c"ws")?;
                        let sid = call(
                            hctx.get(c"urlObj")?.get(c"searchParams")?,
                            c"get",
                            &[text(rt, "session")?],
                        )?;
                        let sid = if sid.truthy()? { sid } else { text(rt, "")? };
                        hctx.set(c"sessionId", sid)?;
                        let record = call(rt.get(c"records")?, c"get", &[sid])?;
                        if !record.truthy()?
                            || !record
                                .get(c"experimentalMode")?
                                .is_string(EXPERIMENT_MODE)?
                        {
                            return flag(rt, false);
                        }
                        if !rt.get(c"enabled")?.is_true()? {
                            rt.get(c"send")?.call_plain(&[
                                ws,
                                fields(
                                    rt,
                                    &[
                                        ("type", text(rt, "error")?),
                                        (
                                            "error",
                                            text(
                                                rt,
                                                &format!(
                                                    "{EXPERIMENT_MODE} is disabled on this server"
                                                ),
                                            )?,
                                        ),
                                    ],
                                )?,
                            ])?;
                            call(ws, c"close", &[])?;
                            return flag(rt, true);
                        }
                        let step = then(controller_for(rt, sid)?, hctx, |h, a| {
                            let ctrl = a[0];
                            if ctrl.truthy()? {
                                call(ctrl, c"attach", &[h.get(c"ws")?])?;
                            } else {
                                call(h.get(c"ws")?, c"close", &[])?;
                            }
                            flag(h, true)
                        })?;
                        recover(step, hctx, |h, a| {
                            let rt = h.get(c"rt")?;
                            let err_str = public_error_text(a[0])?;
                            let logger = rt.get(c"logger")?;
                            if callable(logger.get(c"error")?)? {
                                call(
                                    logger,
                                    c"error",
                                    &[
                                        text(h, "tui_chat_mirror_attach_failed")?,
                                        fields(
                                            h,
                                            &[
                                                ("sessionId", h.get(c"sessionId")?),
                                                ("error", text(h, &err_str)?),
                                            ],
                                        )?,
                                    ],
                                )?;
                            }
                            rt.get(c"send")?.call_plain(&[
                                h.get(c"ws")?,
                                fields(
                                    h,
                                    &[
                                        ("type", text(h, "error")?),
                                        (
                                            "error",
                                            text(h, &format!("实验 TUI 启动失败：{err_str}"))?,
                                        ),
                                    ],
                                )?,
                            ])?;
                            call(h.get(c"ws")?, c"close", &[])?;
                            flag(h, true)
                        })
                    })
                })?,
            ),
            (
                "stop",
                function(rt, "stop", 0, 0, |rt, _| {
                    let controllers = rt.get(c"controllers")?;
                    let vals = call(
                        rt.global()?.get(c"Array")?,
                        c"from",
                        &[call(controllers, c"values", &[])?],
                    )?;
                    vals.for_each(|entry| {
                        call(entry.get(c"controller")?, c"stop", &[])?;
                        Ok(())
                    })?;
                    call(controllers, c"clear", &[])?;
                    undef(rt)
                })?,
            ),
        ],
    )?;
    call(p.global()?.get(c"Object")?, c"freeze", &[out])
}

pub(super) fn create<'a>(p: L<'a>) -> Result<L<'a>> {
    let proj_ports = fields(p, &[("crypto", require(p, "node:crypto")?)])?;
    let ctx = state(p, &[("projPorts", proj_ports)])?;
    fields(
        p,
        &[
            ("EXPERIMENT_ENV", text(p, EXPERIMENT_ENV)?),
            ("EXPERIMENT_MODE", text(p, EXPERIMENT_MODE)?),
            (
                "createTuiChatMirrorRuntime",
                function(p, "createTuiChatMirrorRuntime", 0, 1, create_runtime)?,
            ),
            (
                "findRolloutFile",
                function(p, "findRolloutFile", 1, 1, |p, a| {
                    let o = a[0];
                    let root = o.get(c"sessionsRoot")?;
                    let cwd = o.get(c"cwd")?;
                    let since = o.get(c"sinceMs")?;
                    call(
                        native(p)?,
                        c"tuiFind",
                        &[
                            if root.truthy()? { root } else { text(p, "")? },
                            if cwd.truthy()? { cwd } else { text(p, "")? },
                            o.get(c"nativeSessionId")?,
                            if since.nullish()? {
                                num(p, 0.0)?
                            } else {
                                since
                            },
                        ],
                    )
                })?,
            ),
            ("isEnabled", function(p, "isEnabled", 0, 1, is_enabled)?),
            (
                "ownsSession",
                function(p, "ownsSession", 1, 1, owns_session)?,
            ),
            (
                "projectRecord",
                function(ctx, "projectRecord", 2, 2, |ctx, a| {
                    call(
                        native(ctx)?,
                        c"tuiProject",
                        &[ctx.get(c"projPorts")?, a[0], a[1]],
                    )
                })?,
            ),
            ("readFirstLine", native(p)?.get(c"tuiFirstLine")?),
            (
                "validateExperimentalSession",
                native(p)?.get(c"tuiValidate")?,
            ),
        ],
    )
}
