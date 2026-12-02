//! Native replacement for `src/chat/turn-engine-ports.js`.
use super::*;

fn has_live_bg<'a>(ctx: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let found = ctx.catch(|| {
        let bg = ctx.get(c"getBackgroundTaskRuntime")?.call_plain(&[])?;
        if bg.nullish()? {
            return flag(ctx, false);
        }
        let f = bg.get(c"hasProcessBackgroundTasks")?;
        if !callable(f)? {
            return flag(ctx, false);
        }
        flag(ctx, f.call(bg, &[a[0]])?.is_true()?)
    })?;
    match found {
        Some(v) => Ok(v),
        None => flag(ctx, true),
    }
}

fn probe_explicit_wait<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let meta = a[0];
    let poll_url = meta.get(c"pollUrl")?;
    if poll_url.truthy()? {
        let job = p.global()?.get(c"fetch")?.call_plain(&[poll_url])?;
        return then(job, p, |_, a| call(a[0], c"text", &[]));
    }
    let st = state(p, &[("meta", meta)])?;
    promise(st, |st, cb| {
        callbacks(st, cb)?;
        let cp = require(st, "child_process")?;
        let meta = st.get(c"meta")?;
        let opts = fields(
            st,
            &[
                ("cwd", meta.get(c"cwd")?),
                ("timeout", num(st, 20000.0)?),
                ("maxBuffer", num(st, 1024.0 * 1024.0)?),
                ("env", process(st)?.get(c"env")?),
            ],
        )?;
        let done = function(st, "", 3, 3, |st, a| {
            let s1 = if a[1].truthy()? { a[1] } else { text(st, "")? };
            let s2 = if a[2].truthy()? { a[2] } else { text(st, "")? };
            st.get(c"resolve")?.call_plain(&[cat(st, &[s1, s2])?])
        })?;
        call(cp, c"exec", &[meta.get(c"pollCmd")?, opts, done])?;
        undef(st)
    })
}

fn close_turn_fn<'a>(ctx: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let cctx = state(
        ctx,
        &[
            ("sctx", ctx),
            ("state", a[0]),
            ("code", a[1]),
            ("signal", a[2]),
        ],
    )?;
    async_result(cctx, || {
        let sctx = cctx.get(c"sctx")?;
        let eng = sctx.get(c"eng")?;
        let st = cctx.get(c"state")?;
        let proc_val = st.get(c"proc")?;
        let runner = st.get(c"runner")?;
        let forward = st.get(c"forward")?;
        let d = eng.get(c"deps")?;
        let b = binding(eng)?;
        let retry_limits = fields(
            eng,
            &[
                (
                    "codexDisconnect",
                    d.get(c"CODEX_STREAM_DISCONNECT_CONTINUE_MAX")?,
                ),
                (
                    "apiNetworkContinue",
                    b.get(c"sessionPolicy")?.get(c"API_NETWORK_CONTINUE_MAX")?,
                ),
            ],
        )?;
        let close_context = fields(
            eng,
            &[
                ("sessionName", sctx.get(c"sessionName")?),
                ("cs", sctx.get(c"cs")?),
                ("persisted", sctx.get(c"persisted")?),
                ("turn", sctx.get(c"turn")?),
                ("runner", runner),
                ("proc", proc_val),
                ("code", cctx.get(c"code")?),
                ("signal", cctx.get(c"signal")?),
                ("isRetry", sctx.get(c"isRetry")?),
                ("promptText", sctx.get(c"promptText")?),
                ("retryLimits", retry_limits),
            ],
        )?;
        let close_ports = fields(
            eng,
            &[
                ("providers", b.get(c"providersHost")?),
                ("provider", sctx.get(c"provider")?),
                (
                    "mark",
                    b.get(c"providerAttemptRuntime")?
                        .get(c"markHostErrorEnvelope")?,
                ),
                ("assignHostProperty", b.get(c"assignHostProperty")?),
                ("attemptRuntime", eng.get(c"attemptRuntime")?),
                ("autoTurn", sctx.get(c"autoTurn")?),
                ("forward", forward),
                ("logger", d.get(c"logger")?),
                ("meaningfulTurnOutput", d.get(c"meaningfulTurnOutput")?),
                ("turnHasSideEffects", d.get(c"turnHasSideEffects")?),
                (
                    "sanitizeApiErrorMessage",
                    b.get(c"chatApi")?.get(c"sanitizeMessage")?,
                ),
                ("evaluateTurnApiError", d.get(c"evaluateTurnApiError")?),
                ("chatBroadcast", d.get(c"chatBroadcast")?),
                ("assistantCheckpointKey", d.get(c"assistantCheckpointKey")?),
                ("prepareInvocation", sctx.get(c"prepareInvocation")?),
                ("spawnChat", sctx.get(c"spawnChat")?),
                ("finishProviderAttempt", eng.get(c"finishProviderAttempt")?),
                ("replay", d.get(c"replay")?),
                ("turnProgressHeartbeat", d.get(c"turnProgressHeartbeat")?),
                ("turnTiming", eng.get(c"turnTiming")?),
                (
                    "turnFinalizationExecutor",
                    eng.get(c"turnFinalizationExecutor")?,
                ),
                (
                    "rememberActiveCliState",
                    b.get(c"cliSwitchState")?.get(c"rememberActiveCliState")?,
                ),
                (
                    "savePersistedSessionsBestEffort",
                    d.get(c"savePersistedSessionsBestEffort")?,
                ),
                (
                    "randomUUID",
                    require(eng, "node:crypto")?.get(c"randomUUID")?,
                ),
                ("isGlm52Session", d.get(c"isGlm52Session")?),
                ("setSessionStatus", d.get(c"setSessionStatus")?),
                (
                    "codexStreamDisconnectContinuePrompt",
                    d.get(c"codexStreamDisconnectContinuePrompt")?,
                ),
                (
                    "apiNetworkContinuePrompt",
                    b.get(c"sessionPolicy")?.get(c"apiNetworkContinuePrompt")?,
                ),
                ("scheduleOwnedRetry", d.get(c"scheduleOwnedRetry")?),
                ("getUnattendedState", eng.get(c"getUnattendedState")?),
            ],
        )?;
        let n = native(eng)?;
        if !call(
            n,
            c"chatObserveProcessExit",
            &[close_ports, close_context, st],
        )?
        .truthy()?
        {
            return undef(eng);
        }
        let commit_arg = fields(
            eng,
            &[
                ("provider", sctx.get(c"provider")?),
                ("sessionName", sctx.get(c"sessionName")?),
                ("cs", sctx.get(c"cs")?),
                ("persisted", sctx.get(c"persisted")?),
                ("turn", sctx.get(c"turn")?),
                ("runner", runner),
                ("forward", forward),
                ("envelope", close_context.get(c"boundaryErrorEnvelope")?),
            ],
        )?;
        cctx.set(c"closePorts", close_ports)?;
        cctx.set(c"closeContext", close_context)?;
        let committed = call(eng.get(c"driver")?, c"commit", &[commit_arg])?;
        then(committed, cctx, |cctx, _| {
            let sctx = cctx.get(c"sctx")?;
            let eng = sctx.get(c"eng")?;
            let cc = cctx.get(c"closeContext")?;
            cc.set(c"stderrBuf", cctx.get(c"state")?.get(c"stderrBuf")?)?;
            let terminal = call(
                native(eng)?,
                c"chatFinishProcessClose",
                &[cctx.get(c"closePorts")?, cc],
            )?;
            if !terminal.truthy()? {
                return undef(eng);
            }
            cctx.set(c"terminal", terminal)?;
            then(terminal.get(c"pending")?, cctx, |cctx, a| {
                let fin = a[0];
                if fin.truthy()? && !fin.get(c"terminalBlocked")?.truthy()? {
                    let sctx = cctx.get(c"sctx")?;
                    let eng = sctx.get(c"eng")?;
                    let term = cctx.get(c"terminal")?;
                    return call(
                        eng.get(c"driver")?,
                        c"handoff",
                        &[
                            sctx.get(c"sessionName")?,
                            sctx.get(c"turn")?,
                            term.get(c"handoff")?,
                            term.get(c"supervised")?,
                        ],
                    );
                }
                undef(cctx)
            })
        })
    })
}

fn spawn_process_turn<'a>(eng: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let context = a[0];
    let launch = a[1];
    let auto_turn = a[2];
    let base = state(
        eng,
        &[
            ("eng", eng),
            ("sessionName", context.get(c"sessionName")?),
            ("cs", context.get(c"cs")?),
            ("persisted", context.get(c"persisted")?),
            ("turn", context.get(c"turn")?),
            ("opts", context.get(c"opts")?),
            ("originDispatchId", context.get(c"originDispatchId")?),
            ("provider", launch.get(c"provider")?),
            ("prepareInvocation", launch.get(c"prepareInvocation")?),
            ("promptText", launch.get(c"promptText")?),
            ("autoTurn", auto_turn),
        ],
    )?;
    let spawn_chat = function(base, "spawnChat", 2, 3, |base, a| {
        let prepared = a[0];
        let is_retry = a[1];
        let api_retry = if a[2].undefined()? {
            num(base, 0.0)?
        } else {
            a[2]
        };
        let eng = base.get(c"eng")?;
        let d = eng.get(c"deps")?;
        let b = binding(eng)?;
        let sctx = state(base, &[])?;
        sctx.spread_from(base)?;
        sctx.set(c"isRetry", is_retry)?;
        let close_turn = function(sctx, "closeTurn", 3, 3, close_turn_fn)?;
        let spawn_ports = fields(
            eng,
            &[
                ("env", process(eng)?.get(c"env")?),
                ("crypto", require(eng, "node:crypto")?),
                ("providers", b.get(c"providersHost")?),
                ("providerRouterRuntime", d.get(c"providerRouterRuntime")?),
                ("getPort", d.get(c"getPort")?),
                (
                    "getClaudeOfficialViaProxy",
                    d.get(c"getClaudeOfficialViaProxy")?,
                ),
                ("attemptRuntime", eng.get(c"attemptRuntime")?),
                (
                    "claudeSettingsExtra",
                    eng.get(c"helpers")?.get(c"claudeSettingsExtra")?,
                ),
                ("assignHostProperty", b.get(c"assignHostProperty")?),
                ("gatewayPath", b.get(c"gatewayPath")?),
                (
                    "rememberActiveCliState",
                    b.get(c"cliSwitchState")?.get(c"rememberActiveCliState")?,
                ),
                (
                    "savePersistedSessionsBestEffort",
                    d.get(c"savePersistedSessionsBestEffort")?,
                ),
                (
                    "createRunnerOwnership",
                    b.get(c"chatApi")?.get(c"createRunnerOwnership")?,
                ),
                (
                    "createAdapterCompletion",
                    b.get(c"cliCompletion")?.get(c"createAdapterCompletion")?,
                ),
                ("getWorkspaceAdmission", d.get(c"getWorkspaceAdmission")?),
                ("getWriterGroup", b.get(c"getWriterGroup")?),
                ("routerToolHost", d.get(c"routerToolHost")?),
                ("spawn", d.get(c"spawn")?),
                ("finishProviderAttempt", eng.get(c"finishProviderAttempt")?),
                ("turnTiming", eng.get(c"turnTiming")?),
                ("managedContext", b.get(c"managedContext")?),
                ("isCurrentTurnRunner", d.get(c"isCurrentTurnRunner")?),
                ("applyAdapterChatEvent", eng.get(c"applyAdapterChatEvent")?),
                ("forwardProviderEvent", eng.get(c"forwardProviderEvent")?),
                (
                    "isKnownHarmlessStderrLine",
                    b.get(c"chatApi")?.get(c"isKnownHarmlessStderrLine")?,
                ),
                (
                    "sanitizeApiErrorMessage",
                    b.get(c"chatApi")?.get(c"sanitizeMessage")?,
                ),
                ("logger", d.get(c"logger")?),
                ("closeTurn", close_turn),
            ],
        )?;
        let spawn_args = fields(
            eng,
            &[
                ("sessionName", base.get(c"sessionName")?),
                ("cs", base.get(c"cs")?),
                ("persisted", base.get(c"persisted")?),
                ("provider", base.get(c"provider")?),
                ("turn", base.get(c"turn")?),
                ("prepared", prepared),
                ("opts", base.get(c"opts")?),
                ("originDispatchId", base.get(c"originDispatchId")?),
                ("isRetry", is_retry),
                ("apiRetryAttempt", api_retry),
            ],
        )?;
        let st = call(
            native(eng)?,
            c"chatSpawnProcess",
            &[spawn_ports, spawn_args],
        )?;
        st.get(c"proc")
    })?;
    base.set(c"spawnChat", spawn_chat)?;
    spawn_chat.call_plain(&[launch.get(c"initialInvocation")?, flag(eng, false)?])
}

fn run_chat_turn_streaming<'a>(eng: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let d = eng.get(c"deps")?;
    let b = binding(eng)?;
    let api_retry = if a[8].undefined()? {
        num(eng, 0.0)?
    } else {
        a[8]
    };
    let ws_opts = if a[9].undefined()? { null(eng)? } else { a[9] };
    let ports_arg = fields(
        eng,
        &[
            ("env", process(eng)?.get(c"env")?),
            ("crypto", require(eng, "node:crypto")?),
            ("providers", b.get(c"providersHost")?),
            ("providerRouterRuntime", d.get(c"providerRouterRuntime")?),
            ("secretsVault", b.get(c"secretsVault")?),
            ("chatStream", b.get(c"chatStream")?),
            ("routerToolHost", d.get(c"routerToolHost")?),
            (
                "claudeSettingsExtra",
                eng.get(c"helpers")?.get(c"claudeSettingsExtra")?,
            ),
            (
                "rememberActiveCliState",
                b.get(c"cliSwitchState")?.get(c"rememberActiveCliState")?,
            ),
            (
                "savePersistedSessionsBestEffort",
                d.get(c"savePersistedSessionsBestEffort")?,
            ),
            ("sessionNotices", eng.get(c"sessionNotices")?),
            (
                "spawnContractOf",
                b.get(c"heldTurnInjection")?.get(c"spawnContractOf")?,
            ),
            ("getWorkspaceAdmission", d.get(c"getWorkspaceAdmission")?),
            ("getPort", d.get(c"getPort")?),
            (
                "getClaudeOfficialViaProxy",
                d.get(c"getClaudeOfficialViaProxy")?,
            ),
            ("getChatHistoryService", d.get(c"getChatHistoryService")?),
            (
                "clearSessionApiErrorState",
                d.get(c"clearSessionApiErrorState")?,
            ),
            ("turnProgressHeartbeat", d.get(c"turnProgressHeartbeat")?),
            ("setSessionStatus", d.get(c"setSessionStatus")?),
            ("chatBroadcast", d.get(c"chatBroadcast")?),
            ("logger", d.get(c"logger")?),
            (
                "buildHandoffCheckpoint",
                b.get(c"cliSwitchState")?.get(c"buildHandoffCheckpoint")?,
            ),
            (
                "renderHandoffPrompt",
                b.get(c"cliSwitchState")?.get(c"renderHandoffPrompt")?,
            ),
            ("viewChatHistory", eng.get(c"viewChatHistory")?),
            (
                "getBackgroundTaskRuntime",
                d.get(c"getBackgroundTaskRuntime")?,
            ),
            (
                "createAdapterCompletion",
                b.get(c"cliCompletion")?.get(c"createAdapterCompletion")?,
            ),
            (
                "createRunnerOwnership",
                b.get(c"chatApi")?.get(c"createRunnerOwnership")?,
            ),
            ("isCurrentTurnRunner", d.get(c"isCurrentTurnRunner")?),
            ("attemptRuntime", eng.get(c"attemptRuntime")?),
            ("turnTiming", eng.get(c"turnTiming")?),
            ("applyAdapterChatEvent", eng.get(c"applyAdapterChatEvent")?),
            ("forwardProviderEvent", eng.get(c"forwardProviderEvent")?),
            ("managedContext", b.get(c"managedContext")?),
            (
                "finalizeCompletionStream",
                b.get(c"adapterCompletion")?
                    .get(c"finalizeCompletionStream")?,
            ),
            ("gatewayPath", b.get(c"gatewayPath")?),
            ("runChatTurnStreaming", eng.get(c"runChatTurnStreaming")?),
            ("meaningfulTurnOutput", d.get(c"meaningfulTurnOutput")?),
            ("turnHasSideEffects", d.get(c"turnHasSideEffects")?),
            ("finalizeStreamingTurn", eng.get(c"finalizeStreamingTurn")?),
            (
                "sanitizeApiErrorMessage",
                b.get(c"chatApi")?.get(c"sanitizeMessage")?,
            ),
            ("getSessionWorkHost", d.get(c"getSessionWorkHost")?),
            ("getChatHistoryRuntime", d.get(c"getChatHistoryRuntime")?),
        ],
    )?;
    let call_arg = fields(
        eng,
        &[
            ("sessionName", a[0]),
            ("cs", a[1]),
            ("persisted", a[2]),
            ("prepared", a[3]),
            ("provider", a[4]),
            ("turn", a[5]),
            ("prepareInvocation", a[6]),
            ("autoTurn", a[7]),
            ("apiRetryAttempt", api_retry),
            ("workspaceOpts", ws_opts),
        ],
    )?;
    call(native(eng)?, c"chatRunStreaming", &[ports_arg, call_arg])
}

fn finalize_streaming_turn<'a>(eng: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let fctx = state(
        eng,
        &[
            ("eng", eng),
            ("sessionName", a[0]),
            ("cs", a[1]),
            ("persisted", a[2]),
            ("seq", a[3]),
            ("turn", a[4]),
            ("runner", a[5]),
            ("provider", a[7]),
            ("prepareInvocation", a[8]),
            ("autoTurn", a[9]),
        ],
    )?;
    async_result(fctx, || {
        let eng = fctx.get(c"eng")?;
        let sf = eng.get(c"streamFinish")?;
        let start_arg = fields(
            eng,
            &[
                ("sessionName", fctx.get(c"sessionName")?),
                ("cs", fctx.get(c"cs")?),
                ("persisted", fctx.get(c"persisted")?),
                ("seq", fctx.get(c"seq")?),
                ("turn", fctx.get(c"turn")?),
                ("runner", fctx.get(c"runner")?),
                ("provider", fctx.get(c"provider")?),
                ("prepareInvocation", fctx.get(c"prepareInvocation")?),
                ("autoTurn", fctx.get(c"autoTurn")?),
            ],
        )?;
        let context = call(sf, c"start", &[start_arg])?;
        if !context.truthy()? {
            return undef(eng);
        }
        fctx.set(c"context", context)?;
        let commit_arg = fields(
            eng,
            &[
                ("provider", fctx.get(c"provider")?),
                ("sessionName", fctx.get(c"sessionName")?),
                ("cs", fctx.get(c"cs")?),
                ("persisted", fctx.get(c"persisted")?),
                ("turn", fctx.get(c"turn")?),
                ("runner", fctx.get(c"runner")?),
                ("forward", context.get(c"forward")?),
                ("envelope", context.get(c"envelope")?),
            ],
        )?;
        let committed = call(eng.get(c"driver")?, c"commit", &[commit_arg])?;
        then(committed, fctx, |fctx, _| {
            let eng = fctx.get(c"eng")?;
            let sf = eng.get(c"streamFinish")?;
            let context = fctx.get(c"context")?;
            let execution = call(sf, c"execute", &[context])?;
            if !execution.truthy()? {
                return undef(eng);
            }
            then(execution.get(c"pending")?, fctx, |fctx, a| {
                let eng = fctx.get(c"eng")?;
                let handoff = call(
                    eng.get(c"streamFinish")?,
                    c"handoff",
                    &[fctx.get(c"context")?, a[0]],
                )?;
                if handoff.truthy()? {
                    handoff.get(c"pending")
                } else {
                    undef(eng)
                }
            })
        })
    })
}

fn handle_chat_ws<'a>(eng: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let wctx = state(
        eng,
        &[("eng", eng), ("ws", a[0]), ("req", a[1]), ("urlObj", a[2])],
    )?;
    async_result(wctx, || {
        let eng = wctx.get(c"eng")?;
        let d = eng.get(c"deps")?;
        let b = binding(eng)?;
        let ws = wctx.get(c"ws")?;
        let socket_ports = eng.get(c"socketPorts")?;
        let connection = call(
            native(eng)?,
            c"chatOpenSocket",
            &[socket_ports, ws, wctx.get(c"req")?, wctx.get(c"urlObj")?],
        )?;
        if connection.get(c"closed")?.truthy()? {
            return connection.get(c"result");
        }
        let session_name = connection.get(c"sessionName")?;
        let shell_id = connection.get(c"shellId")?;
        let persisted = connection.get(c"persisted")?;
        let cs = connection.get(c"cs")?;
        wctx.set(c"connection", connection)?;
        wctx.set(c"sessionName", session_name)?;
        wctx.set(c"shellId", shell_id)?;
        wctx.set(c"persisted", persisted)?;
        wctx.set(c"cs", cs)?;

        let conn_id = ws.get(c"_multiccConnId")?;
        let is_int = call(eng.global()?.get(c"Number")?, c"isInteger", &[conn_id])?.truthy()?;
        if is_int {
            call(d.get(c"replay")?, c"join", &[session_name, conn_id])?;
        }
        let stop_shell_watch = if shell_id.truthy()? {
            let emit_fn = function(wctx, "", 1, 1, |w, a| {
                w.get(c"eng")?
                    .get(c"deps")?
                    .get(c"sendWs")?
                    .call_plain(&[w.get(c"ws")?, a[0]])
            })?;
            call(
                d.get(c"taskContextHost")?,
                c"watchTaskShellChat",
                &[shell_id, session_name, emit_fn],
            )?
        } else {
            shell_id
        };
        wctx.set(c"stopShellWatch", stop_shell_watch)?;
        let cleanup = function(wctx, "cleanup", 0, 0, |w, _| {
            let stop = w.get(c"stopShellWatch")?;
            if stop.truthy()? {
                stop.call_plain(&[])?;
            }
            let ws = w.get(c"ws")?;
            let cid = ws.get(c"_multiccConnId")?;
            if call(w.global()?.get(c"Number")?, c"isInteger", &[cid])?.truthy()? {
                call(
                    w.get(c"eng")?.get(c"deps")?.get(c"replay")?,
                    c"leave",
                    &[w.get(c"sessionName")?, cid],
                )?;
            }
            undef(w)
        })?;
        let gate_job = call(
            b.get(c"chatHostCoordinator")?,
            c"prepareQuestionReplay",
            &[fields(
                eng,
                &[
                    ("ws", ws),
                    ("input", d.get(c"userInputSignalHost")?),
                    ("sessionId", session_name),
                    ("persisted", persisted),
                    ("sendWs", d.get(c"sendWs")?),
                    ("cleanup", cleanup),
                ],
            )?],
        )?;
        then(gate_job, wctx, |w, a| {
            let replay_gate = a[0];
            if !replay_gate.truthy()? {
                return undef(w);
            }
            w.set(c"replayGate", replay_gate)?;
            let eng = w.get(c"eng")?;
            let ws = w.get(c"ws")?;
            call(
                native(eng)?,
                c"chatReplaySocket",
                &[
                    eng.get(c"socketPorts")?,
                    ws,
                    w.get(c"connection")?,
                    replay_gate,
                    w.get(c"urlObj")?,
                ],
            )?;
            let work_replay = recover(
                async_result(w, || {
                    let emit_fn = function(w, "", 1, 1, |w, a| {
                        w.get(c"eng")?
                            .get(c"deps")?
                            .get(c"sendWs")?
                            .call_plain(&[w.get(c"ws")?, a[0]])
                    })?;
                    let host = w
                        .get(c"eng")?
                        .get(c"deps")?
                        .get(c"getSessionWorkHost")?
                        .call_plain(&[])?;
                    call(host, c"replayState", &[w.get(c"sessionName")?, emit_fn])
                })?,
                w,
                |w, _| undef(w),
            )?;
            then(work_replay, w, |w, _| {
                let eng = w.get(c"eng")?;
                let ws = w.get(c"ws")?;
                call(
                    native(eng)?,
                    c"chatReplayUnattended",
                    &[eng.get(c"socketPorts")?, ws, w.get(c"sessionName")?],
                )?;
                ws.set(c"isAlive", flag(eng, true)?)?;
                call(
                    ws,
                    c"on",
                    &[
                        text(eng, "pong")?,
                        function(w, "", 0, 0, |w, _| {
                            w.get(c"ws")?.set(c"isAlive", flag(w, true)?)?;
                            undef(w)
                        })?,
                    ],
                )?;
                let on_msg = function(w, "", 1, 1, |w, a| {
                    let job = async_result(w, || {
                        let eng = w.get(c"eng")?;
                        let raw_str = call(a[0], c"toString", &[])?;
                        let msg = json_call(eng, c"parse", raw_str)?;
                        call(
                            native(eng)?,
                            c"chatHandleSocketMessage",
                            &[
                                eng.get(c"socketPorts")?,
                                w.get(c"ws")?,
                                w.get(c"sessionName")?,
                                w.get(c"shellId")?,
                                w.get(c"persisted")?,
                                w.get(c"cs")?,
                                msg,
                            ],
                        )
                    })?;
                    recover(job, w, |w, a| {
                        call(
                            w.global()?.get(c"console")?,
                            c"error",
                            &[
                                text(w, "[multicc/chat] Bad message:")?,
                                a[0].optional(c"message")?,
                            ],
                        )?;
                        undef(w)
                    })
                })?;
                call(ws, c"on", &[text(eng, "message")?, on_msg])?;
                call(w.get(c"replayGate")?, c"finish", &[])?;
                undef(w)
            })
        })
    })
}

fn create_chat_turn_engine<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let deps = a[0];
    let replay = deps.get(c"replay")?;
    let mut replay_ok = replay.truthy()?;
    if replay_ok {
        for key in [
            c"push",
            c"clear",
            c"size",
            c"burst",
            c"join",
            c"leave",
            c"clientsOf",
        ] {
            if !callable(replay.get(key)?)? {
                replay_ok = false;
                break;
            }
        }
    }
    if !replay_ok {
        return Err(
            p.type_error("[chat-turn-engine] deps.replay (native chat replay hub) is required")
        );
    }

    let b = binding(p)?;
    let n = native(p)?;
    let helpers = p.get(c"helpers")?;
    let turn_progress = call(b, c"getTurnProgress", &[])?;
    let session_notices = call(
        call(b, c"getSessionNotices", &[])?,
        c"createSessionNotices",
        &[fields(
            p,
            &[
                ("appendChatMessage", deps.get(c"appendChatMessage")?),
                ("chatBroadcast", deps.get(c"chatBroadcast")?),
                ("logger", deps.get(c"logger")?),
            ],
        )?],
    )?;
    let turn_timing = {
        let inj = deps.get(c"turnTiming")?;
        if inj.truthy()? {
            inj
        } else {
            call(turn_progress, c"createTurnTimingRecorder", &[])?
        }
    };
    let turn_timeline = {
        let inj = deps.get(c"turnTimeline")?;
        if inj.truthy()? {
            inj
        } else {
            call(turn_progress, c"createTurnTimelinePort", &[])?
        }
    };
    let attempt_runtime = {
        let inj = deps.get(c"providerAttemptRuntime")?;
        if inj.truthy()? {
            inj
        } else {
            call(
                b.get(c"providerAttemptRuntime")?,
                c"createProviderAttemptRuntime",
                &[],
            )?
        }
    };
    let delivery_probe = {
        let inj = deps.get(c"deliveryProbeRegistry")?;
        if inj.truthy()? {
            inj
        } else {
            call(
                turn_progress,
                c"createDeliveryProbeRegistry",
                &[fields(p, &[("maxIdentities", num(p, 64.0)?)])?],
            )?
        }
    };
    let get_unattended_state = {
        let f = deps.get(c"getUnattendedState")?;
        if f.undefined()? {
            function(p, "", 0, 0, |p, _| null(p))?
        } else {
            f
        }
    };
    let get_unattended_host = {
        let f = deps.get(c"getUnattendedHost")?;
        if f.undefined()? {
            function(p, "", 0, 0, |p, _| null(p))?
        } else {
            f
        }
    };
    let view_chat_history = {
        let f = deps.get(c"viewChatHistory")?;
        if f.undefined()? {
            deps.get(c"loadChatHistory")?
        } else {
            f
        }
    };
    let turn_event_journal = {
        let v = deps.get(c"turnEventJournal")?;
        if v.undefined()? {
            null(p)?
        } else {
            v
        }
    };

    let eng = state(
        p,
        &[
            ("deps", deps),
            ("helpers", helpers),
            ("sessionNotices", session_notices),
            ("turnTiming", turn_timing),
            ("turnTimeline", turn_timeline),
            ("attemptRuntime", attempt_runtime),
            ("getUnattendedState", get_unattended_state),
            ("getUnattendedHost", get_unattended_host),
            ("viewChatHistory", view_chat_history),
            ("turnEventJournal", turn_event_journal),
        ],
    )?;

    let bg_ctx = fields(
        p,
        &[(
            "getBackgroundTaskRuntime",
            deps.get(c"getBackgroundTaskRuntime")?,
        )],
    )?;
    let has_bg_fn = function(bg_ctx, "hasLiveBackgroundTasks", 1, 1, has_live_bg)?;

    let auto_provider_runtime = {
        let inj = deps.get(c"autoProviderRuntime")?;
        if inj.truthy()? {
            inj
        } else {
            let emit = call(
                b.get(c"autoRouteNotes")?,
                c"createAutoRouteNotes",
                &[fields(
                    p,
                    &[
                        ("broadcast", deps.get(c"chatBroadcast")?),
                        ("append", deps.get(c"appendChatMessage")?),
                        ("records", deps.get(c"persistedSessions")?),
                        ("save", deps.get(c"savePersistedSessionsBestEffort")?),
                    ],
                )?],
            )?;
            call(
                b.get(c"autoProviderRuntime")?,
                c"createAutoProviderRuntime",
                &[fields(
                    p,
                    &[
                        ("providers", b.get(c"providersHost")?),
                        ("providerLimitCache", deps.get(c"providerLimitCache")?),
                        ("quotaGuard", deps.get(c"quotaGuard")?),
                        ("logger", deps.get(c"logger")?),
                        ("isCliAvailable", deps.get(c"isCliAvailable")?),
                        ("emit", emit),
                        ("hasLiveBackgroundTasks", has_bg_fn),
                        ("getAuxQueue", deps.get(c"getAuxQueue")?),
                    ],
                )?],
            )?
        }
    };
    eng.set(c"autoProviderRuntime", auto_provider_runtime)?;

    let admit_chat_work = function(eng, "admitChatWork", 2, 3, |eng, a| {
        let opts = if a[2].undefined()? {
            fields(eng, &[])?
        } else {
            a[2]
        };
        call(eng.get(c"driver")?, c"admit", &[a[0], a[1], opts])
    })?;
    let run_chat_turn = function(eng, "runChatTurn", 2, 3, |eng, a| {
        let opts = if a[2].undefined()? {
            fields(eng, &[])?
        } else {
            a[2]
        };
        call(eng.get(c"driver")?, c"run", &[a[0], a[1], opts])
    })?;
    let schedule_auto_handoff = function(eng, "scheduleAutoProviderHandoff", 0, 8, |eng, a| {
        let mut end = a.len();
        while end > 0 && a[end - 1].undefined()? {
            end -= 1;
        }
        call(eng.get(c"driver")?, c"handoff", &a[..end])
    })?;
    eng.set(c"admitChatWork", admit_chat_work)?;
    eng.set(c"runChatTurn", run_chat_turn)?;
    eng.set(c"scheduleAutoProviderHandoff", schedule_auto_handoff)?;

    let auto_provider_handoff = {
        let inj = deps.get(c"autoProviderHandoff")?;
        if inj.truthy()? {
            inj
        } else {
            call(
                b,
                c"createAutoProviderHandoff",
                &[fields(
                    p,
                    &[
                        (
                            "inject",
                            function(eng, "inject", 4, 4, |eng, a| {
                                let msg = cat(eng, &[text(eng, "🔇")?, a[1]])?;
                                eng.get(c"admitChatWork")?.call_plain(&[a[0], msg, a[3]])
                            })?,
                        ),
                        ("hasLiveBackgroundTasks", has_bg_fn),
                        ("logger", deps.get(c"logger")?),
                    ],
                )?],
            )?
        }
    };

    let services = call(
        n,
        c"chatTurnServices",
        &[fields(
            p,
            &[
                ("persistedSessions", deps.get(c"persistedSessions")?),
                ("providerLimitCache", deps.get(c"providerLimitCache")?),
                ("autoProviderRuntime", auto_provider_runtime),
                ("providers", b.get(c"providersHost")?),
                ("autoProviderHandoff", auto_provider_handoff),
                ("getUnattendedHost", get_unattended_host),
                ("chatBroadcast", deps.get(c"chatBroadcast")?),
                ("attemptRuntime", attempt_runtime),
                ("logger", deps.get(c"logger")?),
                (
                    "tagProviderAttemptEvent",
                    b.get(c"providerAttemptRuntime")?
                        .get(c"tagProviderAttemptEvent")?,
                ),
                ("turnProgressHeartbeat", deps.get(c"turnProgressHeartbeat")?),
                ("replay", replay),
                ("turnTiming", turn_timing),
                ("taskContextHost", deps.get(c"taskContextHost")?),
                ("chatStream", b.get(c"chatStream")?),
                ("cwdForSession", deps.get(c"cwdForSession")?),
                ("getTranscriptPruning", b.get(c"getTranscriptPruning")?),
                ("appendEvent", deps.get(c"appendEvent")?),
                ("markPlanContextReset", deps.get(c"markPlanContextReset")?),
                ("chatSessions", deps.get(c"chatSessions")?),
                ("getChatHistoryService", deps.get(c"getChatHistoryService")?),
                ("viewChatHistory", view_chat_history),
                ("deliveryClassForItem", b.get(c"deliveryClassForItem")?),
                ("runChatTurn", run_chat_turn),
                ("GATEWAY_ID", deps.get(c"GATEWAY_ID")?),
                ("appendChatMessage", deps.get(c"appendChatMessage")?),
                ("pushToGateway", deps.get(c"pushToGateway")?),
            ],
        )?],
    )?;
    eng.set(
        c"forwardProviderEvent",
        services.get(c"forwardProviderEvent")?,
    )?;
    eng.set(
        c"finishProviderAttempt",
        services.get(c"finishProviderAttempt")?,
    )?;
    eng.set(c"turnTimingsField", services.get(c"turnTimingsField")?)?;
    eng.set(c"contextTraceFor", services.get(c"contextTraceFor")?)?;

    let providers_host = b.get(c"providersHost")?;
    let codex_rollout_guard = {
        let inj = deps.get(c"codexRolloutGuard")?;
        if inj.truthy()? {
            inj
        } else {
            call(
                b.get(c"codexRolloutGuard")?,
                c"createCodexRolloutGuard",
                &[fields(
                    p,
                    &[
                        ("logger", deps.get(c"logger")?),
                        (
                            "codexSessionHomeFor",
                            providers_host.get(c"codexSessionHome")?,
                        ),
                        (
                            "prepareCodexSessionHome",
                            providers_host.get(c"prepareCodexSessionHome")?,
                        ),
                    ],
                )?],
            )?
        }
    };
    let native_session_guard = {
        let inj = deps.get(c"nativeSessionGuard")?;
        if inj.truthy()? {
            inj
        } else {
            call(
                b.get(c"nativeSessionGuard")?,
                c"createNativeSessionGuard",
                &[fields(
                    p,
                    &[
                        ("logger", deps.get(c"logger")?),
                        (
                            "zcodeSessionHomeFor",
                            function(p, "zcodeSessionHomeFor", 1, 1, |p, a| {
                                call(
                                    binding(p)?.get(c"providersHost")?,
                                    c"zcodeSessionHome",
                                    &[fields(p, &[("id", a[0])])?],
                                )
                            })?,
                        ),
                        (
                            "kimiSessionHomeFor",
                            function(p, "kimiSessionHomeFor", 1, 1, |p, a| {
                                call(
                                    binding(p)?.get(c"providersHost")?,
                                    c"kimiSessionHome",
                                    &[fields(p, &[("id", a[0])])?],
                                )
                            })?,
                        ),
                    ],
                )?],
            )?
        }
    };
    let opencode_context_guard = {
        let inj = deps.get(c"opencodeContextGuard")?;
        if inj.truthy()? {
            inj
        } else {
            call(
                b.get(c"opencodeContext")?,
                c"createOpencodeContextGuard",
                &[fields(p, &[("logger", deps.get(c"logger")?)])?],
            )?
        }
    };

    let sweep_ctx = fields(
        p,
        &[
            ("codex", codex_rollout_guard),
            ("nativeGuard", native_session_guard),
        ],
    )?;
    let sweep_timer = timer(
        sweep_ctx,
        |sc, _| {
            let _ = sc.catch(|| {
                let f = fields(sc, &[("force", flag(sc, true)?)])?;
                call(sc.get(c"codex")?, c"sweepExpiredArchives", &[f])?;
                call(sc.get(c"nativeGuard")?, c"sweepExpiredArchives", &[f])
            })?;
            undef(sc)
        },
        num(p, 10000.0)?,
    )?;
    unref(sweep_timer)?;

    let native_chat_event_ports = fields(
        p,
        &[
            (
                "isCurrent",
                function(eng, "isCurrent", 3, 3, |eng, a| {
                    eng.get(c"deps")?
                        .get(c"isCurrentTurnRunner")?
                        .call_plain(&[a[0], a[1], a[2]])
                })?,
            ),
            (
                "scrub",
                function(eng, "scrub", 2, 2, |eng, a| {
                    call(
                        eng.get(c"attemptRuntime")?,
                        c"scrubAttemptStructure",
                        &[a[0], a[1]],
                    )
                })?,
            ),
            (
                "touchActivity",
                function(eng, "touchActivity", 2, 2, |eng, a| {
                    call(
                        eng.get(c"deps")?.get(c"turnProgressHeartbeat")?,
                        c"touchActivity",
                        &[a[0], a[1]],
                    )
                })?,
            ),
            (
                "observeClaude",
                function(eng, "observeClaude", 3, 3, |eng, a| {
                    call(
                        eng.get(c"turnTimeline")?,
                        c"observeClaude",
                        &[a[2], a[0], a[1]],
                    )
                })?,
            ),
            (
                "observeAdapter",
                function(eng, "observeAdapter", 3, 3, |eng, a| {
                    call(
                        eng.get(c"turnTimeline")?,
                        c"observeAdapter",
                        &[a[2], a[0], a[1]],
                    )
                })?,
            ),
            (
                "decodeEvent",
                function(eng, "decodeEvent", 2, 2, |_, a| {
                    call(a[0], c"decodeEvent", &[a[1]])
                })?,
            ),
            (
                "rememberActiveCliState",
                function(eng, "rememberActiveCliState", 1, 1, |eng, a| {
                    call(
                        binding(eng)?.get(c"cliSwitchState")?,
                        c"rememberActiveCliState",
                        &[a[0]],
                    )
                })?,
            ),
            (
                "savePersistedSessions",
                function(eng, "savePersistedSessions", 1, 1, |eng, a| {
                    eng.get(c"deps")?
                        .get(c"savePersistedSessionsBestEffort")?
                        .call_plain(&[a[0]])
                })?,
            ),
            (
                "finishProviderAttempt",
                function(eng, "finishProviderAttempt", 3, 3, |eng, a| {
                    eng.get(c"finishProviderAttempt")?
                        .call_plain(&[a[0], a[1], a[2]])
                })?,
            ),
            (
                "recordUserInput",
                function(eng, "recordUserInput", 3, 3, |eng, a| {
                    let d = eng.get(c"deps")?;
                    let b = binding(eng)?;
                    let fb = function(eng, "forwardFallback", 5, 5, |eng, a| {
                        let id = a[0];
                        let cs = a[1];
                        let turn = a[2];
                        let runner = a[3];
                        let txt = a[4];
                        let fctx = state(
                            eng,
                            &[
                                ("eng", eng),
                                ("id", id),
                                ("cs", cs),
                                ("turn", turn),
                                ("runner", runner),
                            ],
                        )?;
                        let fwd = function(fctx, "", 1, 1, |f, a| {
                            f.get(c"eng")?.get(c"forwardProviderEvent")?.call_plain(&[
                                f.get(c"id")?,
                                f.get(c"cs")?,
                                f.get(c"turn")?,
                                f.get(c"runner")?,
                                a[0],
                            ])
                        })?;
                        let pers =
                            call(eng.get(c"deps")?.get(c"persistedSessions")?, c"get", &[id])?;
                        call(
                            native(eng)?,
                            c"chatApplyAdapterDecodedEvent",
                            &[
                                fields(eng, &[("name", cs.get(c"cli")?)])?,
                                cs,
                                pers,
                                id,
                                fields(
                                    eng,
                                    &[("type", text(eng, "assistant_text")?), ("text", txt)],
                                )?,
                                fwd,
                                turn,
                                runner,
                                eng.get(c"nativeChatEventPorts")?,
                            ],
                        )
                    })?;
                    call(
                        b.get(c"chatHostCoordinator")?,
                        c"recordAdapterQuestion",
                        &[fields(
                            eng,
                            &[
                                ("evt", a[0]),
                                ("sessionId", a[1]),
                                ("turnId", a[2]),
                                ("work", d.get(c"getSessionWorkHost")?.call_plain(&[])?),
                                ("recordAdapterUserInput", d.get(c"recordAdapterUserInput")?),
                                ("chatSessions", d.get(c"chatSessions")?),
                                ("isCurrentTurnRunner", d.get(c"isCurrentTurnRunner")?),
                                ("logger", d.get(c"logger")?),
                                ("forwardFallback", fb),
                            ],
                        )?],
                    )
                })?,
            ),
            (
                "consoleWarn",
                function(p, "consoleWarn", 0, 8, |p, a| {
                    let mut end = a.len();
                    while end > 0 && a[end - 1].undefined()? {
                        end -= 1;
                    }
                    call(p.global()?.get(c"console")?, c"warn", &a[..end])
                })?,
            ),
            (
                "consoleLog",
                function(p, "consoleLog", 0, 8, |p, a| {
                    let mut end = a.len();
                    while end > 0 && a[end - 1].undefined()? {
                        end -= 1;
                    }
                    call(p.global()?.get(c"console")?, c"log", &a[..end])
                })?,
            ),
            (
                "noteReportedModel",
                function(eng, "noteReportedModel", 2, 2, |eng, a| {
                    eng.get(c"deps")?
                        .get(c"noteReportedModel")?
                        .call_plain(&[a[0], a[1]])
                })?,
            ),
            (
                "updatePhase",
                function(eng, "updatePhase", 4, 4, |eng, a| {
                    call(
                        eng.get(c"deps")?.get(c"turnProgressHeartbeat")?,
                        c"updatePhase",
                        &[a[0], a[1], a[2], a[3]],
                    )
                })?,
            ),
            (
                "setSessionStatus",
                function(eng, "setSessionStatus", 2, 2, |eng, a| {
                    eng.get(c"deps")?
                        .get(c"setSessionStatus")?
                        .call_plain(&[a[0], a[1]])
                })?,
            ),
            (
                "scheduleIncrementalSave",
                function(eng, "scheduleIncrementalSave", 2, 2, |eng, a| {
                    eng.get(c"deps")?
                        .get(c"scheduleIncrementalSave")?
                        .call_plain(&[a[0], a[1]])
                })?,
            ),
            (
                "backgroundRecordToolUseId",
                function(eng, "backgroundRecordToolUseId", 2, 2, |eng, a| {
                    let bg = eng
                        .get(c"deps")?
                        .get(c"getBackgroundTaskRuntime")?
                        .call_plain(&[])?;
                    call(bg, c"recordMainToolUseId", &[a[0], a[1]])
                })?,
            ),
            (
                "backgroundMarkTaskOutputAwaiting",
                function(eng, "backgroundMarkTaskOutputAwaiting", 2, 2, |eng, a| {
                    let bg = eng
                        .get(c"deps")?
                        .get(c"getBackgroundTaskRuntime")?
                        .call_plain(&[])?;
                    call(bg, c"markTaskOutputAwaiting", &[a[0], a[1]])
                })?,
            ),
            (
                "clearIncrementalSave",
                function(eng, "clearIncrementalSave", 1, 1, |eng, a| {
                    let hr = eng
                        .get(c"deps")?
                        .get(c"getChatHistoryRuntime")?
                        .call_plain(&[])?;
                    call(hr, c"clearIncrementalSave", &[a[0]])
                })?,
            ),
            (
                "contextTrace",
                function(eng, "contextTrace", 2, 2, |eng, a| {
                    eng.get(c"contextTraceFor")?.call_plain(&[a[0], a[1]])
                })?,
            ),
            (
                "isMapped",
                function(eng, "isMapped", 2, 2, |eng, a| {
                    let map = eng.get(c"deps")?.get(c"chatSessions")?;
                    if map.nullish()? {
                        return flag(eng, false);
                    }
                    flag(eng, call(map, c"get", &[a[0]])?.equals(a[1])?)
                })?,
            ),
            (
                "appendHeldAnswer",
                function(eng, "appendHeldAnswer", 6, 6, |eng, a| {
                    eng.get(c"requestHeldAnswerAppend")?
                        .call_plain(&[a[0], a[1], a[2], a[3], a[4], a[5]])
                })?,
            ),
            (
                "requestFinalPersist",
                function(eng, "requestFinalPersist", 9, 9, |eng, a| {
                    eng.get(c"requestFinalPersist")?
                        .call_plain(&[a[0], a[1], a[2], a[3], a[4], a[5], a[6], a[7], a[8]])
                })?,
            ),
            (
                "recordDurableUsage",
                function(eng, "recordDurableUsage", 4, 4, |eng, a| {
                    eng.get(c"deps")?
                        .get(c"recordDurableTurnUsage")?
                        .call_plain(&[a[0], a[1], a[2], fields(eng, &[])?, a[3]])
                })?,
            ),
            (
                "proxyFailure",
                function(eng, "proxyFailure", 1, 1, |eng, a| {
                    optional_call(eng.get(c"attemptRuntime")?, c"proxyFailure", &[a[0]])
                })?,
            ),
            (
                "onTurnComplete",
                function(eng, "onTurnComplete", 1, 1, |eng, a| {
                    call(
                        eng.get(c"deps")?.get(c"usageLimitPoller")?,
                        c"onTurnComplete",
                        &[a[0]],
                    )
                })?,
            ),
            (
                "modelAttribution",
                function(eng, "modelAttribution", 3, 3, |eng, a| {
                    eng.get(c"deps")?
                        .get(c"modelAttributionField")?
                        .call_plain(&[a[0], a[1], a[2]])
                })?,
            ),
            (
                "timelineField",
                function(eng, "timelineField", 2, 2, |eng, a| {
                    call(eng.get(c"turnTimeline")?, c"field", &[a[1], a[0]])
                })?,
            ),
            (
                "turnTimings",
                function(eng, "turnTimings", 2, 2, |eng, a| {
                    eng.get(c"turnTimingsField")?.call_plain(&[a[0], a[1]])
                })?,
            ),
            (
                "markHostEnvelope",
                function(eng, "markHostEnvelope", 1, 1, |eng, a| {
                    call(
                        binding(eng)?.get(c"providerAttemptRuntime")?,
                        c"markHostErrorEnvelope",
                        &[a[0]],
                    )
                })?,
            ),
            ("logger", deps.get(c"logger")?),
        ],
    )?;
    eng.set(c"nativeChatEventPorts", native_chat_event_ports)?;

    let persist = call(
        n,
        c"chatPersistCompletions",
        &[
            native_chat_event_ports,
            deps.get(c"persistFinalAssistantResult")?,
            deps.get(c"appendChatMessage")?,
        ],
    )?;
    eng.set(c"requestFinalPersist", persist.get(c"requestFinalPersist")?)?;
    eng.set(
        c"requestHeldAnswerAppend",
        persist.get(c"requestHeldAnswerAppend")?,
    )?;
    let await_pending_final_persist = persist.get(c"awaitPendingFinalPersist")?;

    let apply_claude_event = function(eng, "applyClaudeChatEvent", 6, 7, |eng, a| {
        let pname = if a[6].undefined()? {
            text(eng, "claude")?
        } else {
            a[6]
        };
        call(
            native(eng)?,
            c"chatApplyClaudeEvent",
            &[
                a[0],
                a[1],
                a[2],
                a[3],
                a[4],
                a[5],
                pname,
                eng.get(c"nativeChatEventPorts")?,
            ],
        )
    })?;
    let apply_adapter_event = function(eng, "applyAdapterChatEvent", 8, 8, |eng, a| {
        call(
            native(eng)?,
            c"chatApplyAdapterEvent",
            &[
                a[0],
                a[1],
                a[2],
                a[3],
                a[4],
                a[5],
                a[6],
                a[7],
                eng.get(c"nativeChatEventPorts")?,
            ],
        )
    })?;
    eng.set(c"applyClaudeChatEvent", apply_claude_event)?;
    eng.set(c"applyAdapterChatEvent", apply_adapter_event)?;

    let work_admission = call(
        n,
        c"chatWorkAdmission",
        &[fields(
            p,
            &[
                ("taskContextHost", deps.get(c"taskContextHost")?),
                ("persistedSessions", deps.get(c"persistedSessions")?),
                ("getSessionWorkHost", deps.get(c"getSessionWorkHost")?),
                (
                    "getExperimentalTuiChatRuntime",
                    deps.get(c"getExperimentalTuiChatRuntime")?,
                ),
                ("getSessionHibernation", deps.get(c"getSessionHibernation")?),
                ("getWorkspaceAdmission", deps.get(c"getWorkspaceAdmission")?),
                ("logger", deps.get(c"logger")?),
                ("chatBroadcast", deps.get(c"chatBroadcast")?),
            ],
        )?],
    )?;

    let run_streaming_fn = function(eng, "runChatTurnStreaming", 8, 10, run_chat_turn_streaming)?;
    let spawn_process_fn = function(eng, "spawnProcessTurn", 3, 3, spawn_process_turn)?;
    let finalize_streaming_fn = function(
        eng,
        "finalizeStreamingTurn",
        10,
        10,
        finalize_streaming_turn,
    )?;
    eng.set(c"runChatTurnStreaming", run_streaming_fn)?;
    eng.set(c"finalizeStreamingTurn", finalize_streaming_fn)?;

    let restore_live_fn = function(eng, "restoreLiveChatSession", 4, 4, |eng, a| {
        call(
            native(eng)?,
            c"chatRestoreLiveSession",
            &[eng.get(c"socketPorts")?, a[0], a[1], a[2], a[3]],
        )
    })?;

    let chat_api = b.get(c"chatApi")?;
    let cli_switch_state = b.get(c"cliSwitchState")?;
    let execution = call(
        n,
        c"chatTurnExecution",
        &[fields(
            p,
            &[
                ("deps", deps),
                ("taskContextHost", deps.get(c"taskContextHost")?),
                ("persistedSessions", deps.get(c"persistedSessions")?),
                ("getSessionHibernation", deps.get(c"getSessionHibernation")?),
                ("providers", providers_host),
                (
                    "checkEgressIpAllowed",
                    b.get(c"egressIpPolicy")?.get(c"checkEgressIpAllowed")?,
                ),
                ("logger", deps.get(c"logger")?),
                ("chatBroadcast", deps.get(c"chatBroadcast")?),
                ("runnerDeliveryHandoff", delivery_probe.get(c"lookup")?),
                ("getWorkspaceAdmission", deps.get(c"getWorkspaceAdmission")?),
                (
                    "getExperimentalTuiChatRuntime",
                    deps.get(c"getExperimentalTuiChatRuntime")?,
                ),
                ("chatSessions", deps.get(c"chatSessions")?),
                ("viewChatHistory", view_chat_history),
                ("codexRolloutGuard", codex_rollout_guard),
                (
                    "enforceCodexRolloutForTurn",
                    b.get(c"codexRolloutGuard")?
                        .get(c"enforceCodexRolloutForTurn")?,
                ),
                ("nativeSessionGuard", native_session_guard),
                ("opencodeContextGuard", opencode_context_guard),
                (
                    "enforceOpencodeContextForTurn",
                    b.get(c"opencodeContext")?
                        .get(c"enforceOpencodeContextForTurn")?,
                ),
                (
                    "rememberActiveCliState",
                    cli_switch_state.get(c"rememberActiveCliState")?,
                ),
                (
                    "savePersistedSessionsBestEffort",
                    deps.get(c"savePersistedSessionsBestEffort")?,
                ),
                ("appendEvent", deps.get(c"appendEvent")?),
                (
                    "normalizeTurnRequest",
                    chat_api.get(c"normalizeTurnRequest")?,
                ),
                ("TurnRequestError", chat_api.get(c"TurnRequestError")?),
                (
                    "hasNativeHistory",
                    function(p, "hasNativeHistory", 2, 2, |p, a| {
                        call(native(p)?, c"claudeExpHasNativeHistory", &[a[0], a[1]])
                    })?,
                ),
                ("getChatHistoryService", deps.get(c"getChatHistoryService")?),
                (
                    "taskIdForShortCode",
                    b.get(c"taskDomainHost")?.get(c"taskIdForShortCode")?,
                ),
                ("getTaskState", deps.get(c"getTaskState")?),
                ("bindTurnTask", chat_api.get(c"bindTurnTask")?),
                ("ensureCurrentTask", deps.get(c"ensureCurrentTask")?),
                ("runClassifyNow", deps.get(c"runClassifyNow")?),
                ("waitInjector", b.get(c"waitInjector")?),
                ("randomUUID", require(p, "node:crypto")?.get(c"randomUUID")?),
                ("restoreLiveChatSession", restore_live_fn),
                ("cwdForSession", deps.get(c"cwdForSession")?),
                ("cancelClassify", deps.get(c"cancelClassify")?),
                ("apiErrorHost", deps.get(c"apiErrorHost")?),
                ("setTaskState", deps.get(c"setTaskState")?),
                ("appendChatMessage", deps.get(c"appendChatMessage")?),
                (
                    "createDurableMessageProof",
                    chat_api.get(c"createDurableMessageProof")?,
                ),
                ("setSessionStatus", deps.get(c"setSessionStatus")?),
                ("userInputSignalHost", deps.get(c"userInputSignalHost")?),
                (
                    "chatTurnPreparationRuntime",
                    deps.get(c"chatTurnPreparationRuntime")?,
                ),
                ("turnTimeline", turn_timeline),
                ("replay", replay),
                ("pruneTranscript", services.get(c"pruneTranscript")?),
                ("turnProgressHeartbeat", deps.get(c"turnProgressHeartbeat")?),
                ("resetRoleTokenUsage", deps.get(c"resetRoleTokenUsage")?),
                ("emitRunningNotify", deps.get(c"emitRunningNotify")?),
                (
                    "isResidentSession",
                    b.get(c"cliCapability")?.get(c"isResidentSession")?,
                ),
                ("isResident", b.get(c"cliCapability")?.get(c"isResident")?),
                ("chatStream", b.get(c"chatStream")?),
                ("providerRouterRuntime", deps.get(c"providerRouterRuntime")?),
                (
                    "getClaudeOfficialViaProxy",
                    deps.get(c"getClaudeOfficialViaProxy")?,
                ),
                ("isShuttingDown", deps.get(c"isShuttingDown")?),
                (
                    "getBackgroundTaskRuntime",
                    deps.get(c"getBackgroundTaskRuntime")?,
                ),
                ("recordDeliveryProbe", delivery_probe.get(c"record")?),
                (
                    "issueTurnId",
                    function(p, "issueTurnId", 0, 0, |p, _| {
                        let bytes =
                            call(require(p, "node:crypto")?, c"randomBytes", &[num(p, 12.0)?])?;
                        let hex = call(bytes, c"toString", &[text(p, "hex")?])?;
                        cat(p, &[text(p, "turn_")?, hex])
                    })?,
                ),
                ("createTurnLifecycle", chat_api.get(c"createTurnLifecycle")?),
                ("turnTiming", turn_timing),
                ("getSessionWorkHost", deps.get(c"getSessionWorkHost")?),
                ("attemptRuntime", attempt_runtime),
                ("providerFor", deps.get(c"providerFor")?),
                ("managedContext", b.get(c"managedContext")?),
                ("folderMemory", deps.get(c"folderMemory")?),
                ("process", process(p)?),
                ("MULTICC_IMG_HINT", deps.get(c"MULTICC_IMG_HINT")?),
                (
                    "buildSubagentProviderHint",
                    call(b, c"getHostPrompts", &[])?.get(c"buildSubagentProviderHint")?,
                ),
                (
                    "renderHandoffPrompt",
                    cli_switch_state.get(c"renderHandoffPrompt")?,
                ),
                ("buildGatewayPrompt", deps.get(c"buildGatewayPrompt")?),
                (
                    "buildDispatchContextPrompt",
                    deps.get(c"buildDispatchContextPrompt")?,
                ),
                ("buildPlanPrompt", deps.get(c"buildPlanPrompt")?),
                ("pendingNotesFor", deps.get(c"pendingNotesFor")?),
                ("saveNotes", deps.get(c"saveNotes")?),
                ("workspaceBroadcast", deps.get(c"workspaceBroadcast")?),
                ("normalizeEffort", deps.get(c"normalizeEffort")?),
                ("cliEffortLevel", deps.get(c"cliEffortLevel")?),
                (
                    "createProviderInvocationFactory",
                    b.get(c"providerInvocation")?
                        .get(c"createProviderInvocationFactory")?,
                ),
                ("effectiveSessionModel", deps.get(c"effectiveSessionModel")?),
                ("providerLimitCache", deps.get(c"providerLimitCache")?),
                ("autoProviderRuntime", auto_provider_runtime),
                (
                    "bindTurnUsageAttribution",
                    chat_api.get(c"bindTurnUsageAttribution")?,
                ),
                ("evaluateSpawnGuard", chat_api.get(c"evaluateSpawnGuard")?),
                ("runChatTurnStreaming", run_streaming_fn),
                ("spawnProcessTurn", spawn_process_fn),
                (
                    "employeeSkillPolicy",
                    function(p, "employeeSkillPolicy", 1, 1, |p, a| {
                        call(binding(p)?.get(c"employeeStore")?, c"skillPolicy", &[a[0]])
                    })?,
                ),
            ],
        )?],
    )?;

    let stream_ports = fields(
        p,
        &[
            ("applyClaudeChatEvent", apply_claude_event),
            ("awaitPendingFinalPersist", await_pending_final_persist),
            ("attemptRuntime", attempt_runtime),
            ("recordApiSuccess", deps.get(c"recordApiSuccess")?),
            (
                "clearSessionApiErrorState",
                deps.get(c"clearSessionApiErrorState")?,
            ),
            ("codexUsageHost", deps.get(c"codexUsageHost")?),
            ("contextTraceFor", services.get(c"contextTraceFor")?),
            ("turnHasSideEffects", deps.get(c"turnHasSideEffects")?),
            ("meaningfulTurnOutput", deps.get(c"meaningfulTurnOutput")?),
            ("evaluateTurnApiError", deps.get(c"evaluateTurnApiError")?),
            ("chatBroadcast", deps.get(c"chatBroadcast")?),
            (
                "assistantCheckpointKey",
                deps.get(c"assistantCheckpointKey")?,
            ),
            ("isCurrentTurnRunner", deps.get(c"isCurrentTurnRunner")?),
            (
                "mark",
                b.get(c"providerAttemptRuntime")?
                    .get(c"markHostErrorEnvelope")?,
            ),
            (
                "forwardProviderEvent",
                services.get(c"forwardProviderEvent")?,
            ),
            (
                "finishProviderAttempt",
                services.get(c"finishProviderAttempt")?,
            ),
            ("turnProgressHeartbeat", deps.get(c"turnProgressHeartbeat")?),
            ("runChatTurnStreaming", run_streaming_fn),
            ("scheduleOwnedRetry", deps.get(c"scheduleOwnedRetry")?),
            ("getUnattendedState", get_unattended_state),
            ("scheduleAutoProviderHandoff", schedule_auto_handoff),
            ("logger", deps.get(c"logger")?),
            ("userInputSignalHost", deps.get(c"userInputSignalHost")?),
            ("managedContext", b.get(c"managedContext")?),
            ("getWorkspaceAdmission", deps.get(c"getWorkspaceAdmission")?),
            (
                "persistFinalAssistantResult",
                deps.get(c"persistFinalAssistantResult")?,
            ),
            ("turnTimingsField", services.get(c"turnTimingsField")?),
            (
                "recordDurableTurnUsage",
                deps.get(c"recordDurableTurnUsage")?,
            ),
            ("turnTimeline", turn_timeline),
            ("cancelClassify", deps.get(c"cancelClassify")?),
            ("replay", replay),
            ("getChatHistoryRuntime", deps.get(c"getChatHistoryRuntime")?),
            ("setSessionStatus", deps.get(c"setSessionStatus")?),
            ("getSessionWorkHost", deps.get(c"getSessionWorkHost")?),
            ("getSessionGitRuntime", deps.get(c"getSessionGitRuntime")?),
            ("classifyTurnEnd", deps.get(c"classifyTurnEnd")?),
            ("waitInjector", b.get(c"waitInjector")?),
            ("emitTurnOutcome", deps.get(c"emitTurnOutcome")?),
            ("runDurablePostTurn", deps.get(c"runDurablePostTurn")?),
        ],
    )?;
    let stream_finish = call(n, c"chatStreamFinishApi", &[stream_ports])?;
    let turn_finalization_executor = call(
        chat_api,
        c"createTurnFinalizationExecutor",
        &[stream_finish.get(c"executorPorts")?],
    )?;
    stream_ports.set(c"executor", turn_finalization_executor)?;
    eng.set(c"streamFinish", stream_finish)?;
    eng.set(c"turnFinalizationExecutor", turn_finalization_executor)?;
    let driver = call(
        n,
        c"chatTurnDriver",
        &[work_admission, execution, services, stream_finish],
    )?;
    eng.set(c"driver", driver)?;

    let socket_ports = fields(
        p,
        &[
            ("chatSessions", deps.get(c"chatSessions")?),
            ("replay", replay),
            ("taskContextHost", deps.get(c"taskContextHost")?),
            ("persistedSessions", deps.get(c"persistedSessions")?),
            ("sendWs", deps.get(c"sendWs")?),
            ("getTaskState", deps.get(c"getTaskState")?),
            ("taskStateSeed", b.get(c"taskStateSeed")?),
            ("cancelClassify", deps.get(c"cancelClassify")?),
            ("getChatHistoryRuntime", deps.get(c"getChatHistoryRuntime")?),
            ("getSessionWorkHost", deps.get(c"getSessionWorkHost")?),
            ("handleGatewayControl", deps.get(c"handleGatewayControl")?),
            ("providerTokenWindows", deps.get(c"providerTokenWindows")?),
            ("providers", providers_host),
            ("attemptRuntime", attempt_runtime),
            ("autoProviderRuntime", auto_provider_runtime),
            (
                "providerAttemptFields",
                b.get(c"providerAttemptRuntime")?
                    .get(c"providerAttemptFields")?,
            ),
            ("invalidSessions", deps.get(c"invalidSessions")?),
            (
                "getExperimentalTuiChatRuntime",
                deps.get(c"getExperimentalTuiChatRuntime")?,
            ),
            ("cwdForSession", deps.get(c"cwdForSession")?),
            ("randomUUID", require(p, "node:crypto")?.get(c"randomUUID")?),
            (
                "savePersistedSessionsBestEffort",
                deps.get(c"savePersistedSessionsBestEffort")?,
            ),
            ("viewChatHistory", view_chat_history),
            (
                "buildReplayMessages",
                b.get(c"chatHistoryRuntime")?.get(c"buildReplayMessages")?,
            ),
            (
                "fitHistoryFrame",
                b.get(c"historyFrame")?.get(c"fitHistoryFrame")?,
            ),
            ("getTokenUsage", deps.get(c"getTokenUsage")?),
            ("historyPage", deps.get(c"CHAT_HISTORY_PAGE")?),
            (
                "summarizeHistoryUsage",
                b.get(c"codexUsage")?.get(c"summarizeHistoryUsage")?,
            ),
            (
                "getBackgroundTaskRuntime",
                deps.get(c"getBackgroundTaskRuntime")?,
            ),
            ("turnEventJournal", turn_event_journal),
            (
                "deriveOpenTasks",
                call(b, c"getTurnEventReplay", &[])?.get(c"deriveOpenTasks")?,
            ),
            ("effectiveSessionModel", deps.get(c"effectiveSessionModel")?),
            (
                "effectiveSessionEffort",
                deps.get(c"effectiveSessionEffort")?,
            ),
            (
                "providerSelectionDto",
                b.get(c"autoProviderConfig")?.get(c"providerSelectionDto")?,
            ),
            ("cliStateSummary", cli_switch_state.get(c"stateSummary")?),
            (
                "cliAvailabilitySummary",
                deps.get(c"cliAvailabilitySummary")?,
            ),
            (
                "cliHandoffSummary",
                b.get(c"cliSwitch")?.get(c"cliHandoffSummary")?,
            ),
            ("getUnattendedState", get_unattended_state),
            ("chatBroadcast", deps.get(c"chatBroadcast")?),
            (
                "awaitSocketEffect",
                function(p, "awaitSocketEffect", 3, 3, |p, a| {
                    let actx = fields(p, &[("finish", a[1]), ("fail", a[2])])?;
                    let job = async_result(p, || a[0].call_plain(&[]))?;
                    let ok = then(job, actx, |c, a| c.get(c"finish")?.call_plain(&[a[0]]))?;
                    if a[2].truthy()? {
                        recover(ok, actx, |c, a| c.get(c"fail")?.call_plain(&[a[0]]))
                    } else {
                        Ok(ok)
                    }
                })?,
            ),
        ],
    )?;
    eng.set(c"socketPorts", socket_ports)?;

    let prepare_queued = call(
        b.get(c"admissionProgress")?,
        c"createQueuedTurnPreparation",
        &[fields(
            p,
            &[
                (
                    "prepareRouting",
                    services.get(c"prepareAutoProviderAdmission")?,
                ),
                ("getPendingMemory", deps.get(c"getPendingMemoryDistill")?),
                ("broadcast", deps.get(c"chatBroadcast")?),
            ],
        )?],
    )?;

    fields(
        p,
        &[
            ("applyClaudeChatEvent", apply_claude_event),
            ("applyAdapterChatEvent", apply_adapter_event),
            ("admitChatWork", admit_chat_work),
            ("runChatTurn", run_chat_turn),
            (
                "orchestrationChatBusy",
                services.get(c"orchestrationChatBusy")?,
            ),
            (
                "persistedOrchestrationDelivery",
                services.get(c"persistedOrchestrationDelivery")?,
            ),
            (
                "probeExplicitWait",
                function(p, "probeExplicitWait", 1, 1, probe_explicit_wait)?,
            ),
            (
                "recoverDispatchOperation",
                services.get(c"recoverDispatchOperation")?,
            ),
            (
                "deliverOrchestrationOutbox",
                function(eng, "deliverOrchestrationOutbox", 1, 1, |eng, a| {
                    call(eng.get(c"driver")?, c"deliver", &[a[0]])
                })?,
            ),
            ("runnerDeliveryHandoff", delivery_probe.get(c"lookup")?),
            ("runChatTurnStreaming", run_streaming_fn),
            ("finalizeStreamingTurn", finalize_streaming_fn),
            (
                "handleChatWs",
                function(eng, "handleChatWs", 3, 3, handle_chat_ws)?,
            ),
            (
                "prepareAutoProviderAdmission",
                services.get(c"prepareAutoProviderAdmission")?,
            ),
            ("autoProviderRuntime", auto_provider_runtime),
            ("prepareQueuedTurn", prepare_queued),
        ],
    )
}

pub(super) fn create<'a>(p: L<'a>) -> Result<L<'a>> {
    let b = binding(p)?;
    let n = native(p)?;
    let helpers = call(
        n,
        c"chatTurnEventHelpers",
        &[fields(
            p,
            &[
                ("providers", b.get(c"providersHost")?),
                (
                    "markHostErrorEnvelope",
                    b.get(c"providerAttemptRuntime")?
                        .get(c"markHostErrorEnvelope")?,
                ),
                (
                    "redactProviderRouteCapability",
                    b.get(c"observability")?
                        .get(c"redactProviderRouteCapability")?,
                ),
            ],
        )?],
    )?;
    let tp = call(b, c"getTurnProgress", &[])?;
    let ctx = state(p, &[("helpers", helpers)])?;
    fields(
        p,
        &[
            (
                "adapterReasoningProgressEvent",
                helpers.get(c"adapterReasoningProgressEvent")?,
            ),
            (
                "appendAdapterAssistantText",
                helpers.get(c"appendAdapterAssistantText")?,
            ),
            ("claudeSettingsExtra", helpers.get(c"claudeSettingsExtra")?),
            (
                "closeOpenThinkingTool",
                helpers.get(c"closeOpenThinkingTool")?,
            ),
            (
                "createChatTurnEngine",
                function(ctx, "createChatTurnEngine", 1, 1, create_chat_turn_engine)?,
            ),
            (
                "createDeliveryProbeRegistry",
                tp.get(c"createDeliveryProbeRegistry")?,
            ),
            (
                "deliverAfterPendingMemory",
                b.get(c"admissionProgress")?
                    .get(c"deliverAfterPendingMemory")?,
            ),
            ("deriveCloseTurnFacts", n.get(c"chatDeriveCloseTurnFacts")?),
            (
                "markReplaySafeAssistantEnvelope",
                helpers.get(c"markReplaySafeAssistantEnvelope")?,
            ),
            (
                "reconcileBoundaryErrorEnvelope",
                helpers.get(c"reconcileBoundaryErrorEnvelope")?,
            ),
            (
                "normalizeClaudeAssistantSnapshot",
                helpers.get(c"normalizeClaudeAssistantSnapshot")?,
            ),
            (
                "normalizeClaudeToolResultContent",
                helpers.get(c"normalizeClaudeToolResultContent")?,
            ),
            (
                "recoverDispatchFromHistory",
                n.get(c"chatRecoverDispatchFromHistory")?,
            ),
            (
                "shouldReexecutePersistedDelivery",
                tp.get(c"shouldReexecutePersistedDelivery")?,
            ),
        ],
    )
}
