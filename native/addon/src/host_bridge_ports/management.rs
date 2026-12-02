//! Native replacement for `src/native/management-ports.js`.
use super::*;

fn expose_lazy<'a>(p: L<'a>, expose: L<'a>, name: &'static str, run: Action) -> Result<()> {
    expose.call_plain(&[text(p, name)?, function(p, name, 0, 0, run)?])?;
    Ok(())
}

fn doctor_tools_run<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let st = state(p, &[("argv", a[0]), ("cwd", a[1])])?;
    promise(st, |st, cb| {
        callbacks(st, cb)?;
        let cp = require(st, "node:child_process")?;
        let argv = st.get(c"argv")?;
        let file = argv.element(0)?;
        let args = call(argv, c"slice", &[num(st, 1.0)?])?;
        let env_obj = fields(st, &[])?;
        env_obj.spread_from(process(st)?.get(c"env")?)?;
        env_obj.set(c"LC_ALL", text(st, "C")?)?;
        env_obj.set(c"GIT_TERMINAL_PROMPT", text(st, "0")?)?;
        let opts = fields(
            st,
            &[
                ("windowsHide", flag(st, true)?),
                ("cwd", st.get(c"cwd")?),
                ("timeout", num(st, 15000.0)?),
                ("maxBuffer", num(st, 2.0 * 1024.0 * 1024.0)?),
                ("env", env_obj),
            ],
        )?;
        let on_done = function(st, "", 3, 3, |st, a| {
            let err = a[0];
            let code = if err.truthy()? {
                let c = err.get(c"code")?;
                if c.nullish()? {
                    num(st, 1.0)?
                } else {
                    c
                }
            } else {
                num(st, 0.0)?
            };
            let stdout = if a[1].truthy()? {
                string(a[1])?
            } else {
                text(st, "")?
            };
            let stderr = if a[2].truthy()? {
                string(a[2])?
            } else {
                text(st, "")?
            };
            st.get(c"resolve")?.call_plain(&[fields(
                st,
                &[("code", code), ("stdout", stdout), ("stderr", stderr)],
            )?])
        })?;
        call(cp, c"execFile", &[file, args, opts, on_done])?;
        undef(st)
    })
}

fn claude_refresh_run<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let opts_in = default_object(a[2])?;
    let st = state(p, &[("file", a[0]), ("args", a[1]), ("opts", opts_in)])?;
    promise(st, |st, cb| {
        callbacks(st, cb)?;
        let cp = require(st, "node:child_process")?;
        let oi = st.get(c"opts")?;
        let opts = fields(
            st,
            &[
                ("cwd", oi.get(c"cwd")?),
                ("env", oi.get(c"env")?),
                ("timeout", oi.get(c"timeoutMs")?),
                ("killSignal", text(st, "SIGKILL")?),
                ("maxBuffer", num(st, 1024.0 * 1024.0)?),
                ("windowsHide", flag(st, true)?),
            ],
        )?;
        let on_done = function(st, "", 3, 3, |st, a| {
            let err = a[0];
            let code = if err.truthy()? {
                let ec = err.get(c"code")?;
                let is_int = call(st.global()?.get(c"Number")?, c"isInteger", &[ec])?.truthy()?;
                if is_int {
                    ec
                } else {
                    num(st, 1.0)?
                }
            } else {
                num(st, 0.0)?
            };
            let stdout = if a[1].truthy()? {
                string(a[1])?
            } else {
                text(st, "")?
            };
            let stderr = if a[2].truthy()? {
                string(a[2])?
            } else {
                text(st, "")?
            };
            let timed_out = err.truthy()? && err.get(c"killed")?.truthy()?;
            let err_msg = if err.truthy()? {
                err.get(c"message")?
            } else {
                null(st)?
            };
            st.get(c"resolve")?.call_plain(&[fields(
                st,
                &[
                    ("code", code),
                    ("stdout", stdout),
                    ("stderr", stderr),
                    ("timedOut", flag(st, timed_out)?),
                    ("error", err_msg),
                ],
            )?])
        })?;
        let child = call(
            cp,
            c"execFile",
            &[st.get(c"file")?, st.get(c"args")?, opts, on_done],
        )?;
        let input = oi.get(c"input")?;
        let stdin = child.get(c"stdin")?;
        if !input.nullish()? && stdin.truthy()? {
            call(stdin, c"end", &[input])?;
        }
        undef(st)
    })
}

fn captured_family<'a>(p: L<'a>, family: &str) -> Result<L<'a>> {
    let ports = fields(
        p,
        &[
            ("addon", native(p)?),
            ("crypto", require(p, "node:crypto")?),
            (
                "isLocal",
                binding(p)?
                    .get(c"requestLocality")?
                    .get(c"isLocalRequest")?,
            ),
            (
                "createCaptureApp",
                function(
                    p,
                    "createCaptureApp",
                    1,
                    1,
                    super::release_history::create_capture_app,
                )?,
            ),
            (
                "mountShareRoutes",
                function(p, "mountShareRoutes", 2, 2, |p, a| {
                    call(
                        binding(p)?.get(c"shareRoutes")?,
                        c"mountShareRoutes",
                        &[a[0], a[1]],
                    )
                })?,
            ),
            ("homedir", require(p, "node:os")?.get(c"homedir")?),
            (
                "readLoginFile",
                function(p, "readLoginFile", 2, 2, |p, a| {
                    let target = join_path(p, &[a[0], text(p, ".commandcode")?, a[1]])?;
                    call(
                        require(p, "node:fs")?,
                        c"readFileSync",
                        &[target, text(p, "utf8")?],
                    )
                })?,
            ),
            (
                "ensureHome",
                function(p, "ensureHome", 1, 1, |p, a| {
                    call(
                        require(p, "node:fs")?,
                        c"mkdirSync",
                        &[
                            a[0],
                            fields(
                                p,
                                &[
                                    ("recursive", flag(p, true)?),
                                    ("mode", num(p, 0o700 as f64)?),
                                ],
                            )?,
                        ],
                    )
                })?,
            ),
        ],
    )?;
    getter(ports, "isKeyAccountCli", p, |p, _| {
        binding(p)?.get(c"cliKeyAccounts")?.get(c"isKeyAccountCli")
    })?;
    getter(ports, "releaseCliAccountReferences", p, |p, _| {
        binding(p)?
            .get(c"cliKeyAccounts")?
            .get(c"releaseCliAccountReferences")
    })?;
    call(native(p)?, c"capturedRoutesApi", &[ports, text(p, family)?])
}

fn quota_ports<'a>(p: L<'a>) -> Result<L<'a>> {
    let b = binding(p)?;
    let shared_price_table = call(b.get(c"priceTable")?, c"sharedPriceTable", &[])?;
    let qs = b.get(c"quotaSources")?;
    let opencode = qs.get(c"opencode")?;
    let qoder = qs.get(c"qoder")?;
    let codex = qs.get(c"codex")?;
    let kimi = qs.get(c"kimi")?;
    let claude = qs.get(c"claude")?;
    let aliyun = qs.get(c"aliyun")?;
    let managed = qs.get(c"managed")?;
    let ark = call(b, c"getArkQuotaHost", &[])?;
    let queue = b.get(c"claudeUsageQueue")?;
    let bar_state = b.get(c"claudeBarState")?;
    let login_url = fields(
        p,
        &[
            ("opencode", opencode.get(c"OPENCODE_AUTH_URL")?),
            ("qoder", qoder.get(c"LOGIN_PAGE_URL")?),
            ("kimi", kimi.get(c"KIMI_SUBSCRIPTION_URL")?),
            ("claude", claude.get(c"CLAUDE_USAGE_URL")?),
            ("aliyun", aliyun.get(c"ALIYUN_CONSOLE_URL")?),
        ],
    )?;
    let mctx = fields(p, &[("managed", managed)])?;
    fields(
        p,
        &[
            ("priceTable", shared_price_table),
            ("fetchOpenCodeUsage", opencode.get(c"fetchOpenCodeUsage")?),
            ("fetchQoderUsage", qoder.get(c"fetchQoderUsage")?),
            ("fetchCodexUsage", codex.get(c"fetchCodexUsage")?),
            ("fetchArkUsage", ark.get(c"fetchArkUsage")?),
            ("fetchKimiUsage", kimi.get(c"fetchKimiUsage")?),
            ("fetchAliyunUsage", aliyun.get(c"fetchAliyunUsage")?),
            ("loginUrl", login_url),
            (
                "openLogin",
                function(mctx, "openLogin", 1, 1, |m, a| {
                    let browser = call(m.get(c"managed")?, c"getManagedQuotaBrowser", &[])?;
                    call(browser, c"openVisibleLogin", &[a[0]])
                })?,
            ),
            ("resolveAccountAuthFile", null(p)?),
            ("resolveArkcliBin", ark.get(c"resolveArkcliBin")?),
            ("installArkcli", ark.get(c"installArkcli")?),
            ("spawn", require(p, "node:child_process")?.get(c"spawn")?),
            ("loadSavedCookies", qoder.get(c"loadSavedCookies")?),
            ("rememberKimiBalance", kimi.get(c"rememberKimiBalance")?),
            ("lastKimiBalance", kimi.get(c"lastKimiBalance")?),
            ("claudeUsageKey", queue.get(c"claudeUsageKey")?),
            ("readClaudeUsage", queue.get(c"readClaudeUsage")?),
            ("enqueueClaudeUsage", queue.get(c"enqueueClaudeUsage")?),
            ("readClaudeLive", bar_state.get(c"readClaudeLive")?),
            ("codexFetch", undef(p)?),
            ("arkUsageDeps", fields(p, &[])?),
            ("kimiUsageDeps", fields(p, &[])?),
            ("aliyunUsageDeps", fields(p, &[])?),
            ("recordVendor", null(p)?),
            ("recordClaude", null(p)?),
            ("quotaBarCache", null(p)?),
            (
                "now",
                function(p, "now", 0, 0, |p, _| {
                    call(p.global()?.get(c"Date")?, c"now", &[])
                })?,
            ),
        ],
    )
}

pub(super) fn install<'a>(p: L<'a>, expose: L<'a>) -> Result<L<'a>> {
    let b = binding(p)?;

    expose_lazy(p, expose, "quotaSources", |p, _| {
        let qp = require(p, "./quota-ports")?.call_plain(&[binding(p)?])?;
        call(native(p)?, c"quotaSourcesApi", &[qp])
    })?;

    expose_lazy(p, expose, "opsTerminal", |p, _| {
        let b = binding(p)?;
        let ops = call(
            b.get(c"runtimeBridgePorts")?,
            c"make",
            &[text(p, "opsProcess")?],
        )?;
        let arg = fields(p, &[])?;
        arg.spread_from(ops)?;
        arg.set(c"platform", process(p)?.get(c"platform")?)?;
        arg.set(c"log", p.global()?.get(c"console")?)?;
        getter(arg, "now", p, |p, _| p.global()?.get(c"Date")?.get(c"now"))?;
        arg.set(c"runGit", ops.get(c"execGitFile")?)?;
        arg.set(c"refreshEnv", b.get(c"windowsEnv")?.get(c"refresh")?)?;
        arg.set(
            c"findGit",
            function(p, "findGit", 0, 0, |p, _| {
                let is_win = process(p)?.get(c"platform")?.is_string("win32")?;
                let b = binding(p)?;
                if is_win {
                    call(
                        b.get(c"windowsEnv")?,
                        c"augmentPath",
                        &[process(p)?.get(c"env")?],
                    )?;
                }
                call(
                    b.get(c"cliCommands")?,
                    c"findExecutableOnPath",
                    &[
                        text(p, "git")?,
                        fields(p, &[("isWindows", flag(p, is_win)?)])?,
                    ],
                )
            })?,
        )?;
        call(native(p)?, c"opsTerminalApi", &[arg])
    })?;

    expose_lazy(p, expose, "macosPrivacy", |p, _| {
        let b = binding(p)?;
        let arg = fields(
            p,
            &[
                ("platform", process(p)?.get(c"platform")?),
                ("run", require(p, "node:child_process")?.get(c"execFile")?),
                ("log", p.global()?.get(c"console")?),
                (
                    "permissionTargets",
                    b.get(c"directories")?.get(c"macPermissionTargets")?,
                ),
                (
                    "delay",
                    function(p, "delay", 1, 1, |p, a| {
                        let dctx = state(p, &[("ms", a[0])])?;
                        promise(dctx, |d, cb| {
                            d.global()?
                                .get(c"setTimeout")?
                                .call_plain(&[cb[0], d.get(c"ms")?])?;
                            undef(d)
                        })
                    })?,
                ),
                ("realpath", require(p, "node:fs")?.get(c"realpathSync")?),
                ("resolve", require(p, "node:path")?.get(c"resolve")?),
                (
                    "provision",
                    function(p, "provision", 1, 1, |p, a| {
                        let opts = fields(
                            p,
                            &[("rootDir", ports(p)?.get(c"rootDir")?), ("logger", a[0])],
                        )?;
                        call(
                            binding(p)?.get(c"macosAgentProvision")?,
                            c"sharedMacosAgentProvisioner",
                            &[opts],
                        )
                    })?,
                ),
            ],
        )?;
        // runtime-write-inventory anchor: MULTICC_AGENT_BIN || join(homedir(), '.multicc', 'bin', 'multicc-agent')
        getter(arg, "agentBin", p, |p, _| {
            let env_bin = process(p)?.get(c"env")?.get(c"MULTICC_AGENT_BIN")?;
            if env_bin.truthy()? {
                return Ok(env_bin);
            }
            let home = call(require(p, "node:os")?, c"homedir", &[])?;
            join_path(
                p,
                &[
                    home,
                    text(p, ".multicc")?,
                    text(p, "bin")?,
                    text(p, "multicc-agent")?,
                ],
            )
        })?;
        getter(arg, "uid", p, |p, _| {
            optional_call(process(p)?, c"getuid", &[])
        })?;
        call(native(p)?, c"macosPrivacyApi", &[arg])
    })?;

    expose_lazy(p, expose, "developerTools", |p, _| {
        let b = binding(p)?;
        let cp = require(p, "node:child_process")?;
        let g = p.global()?;
        let arg = fields(
            p,
            &[
                ("platform", process(p)?.get(c"platform")?),
                ("run", cp.get(c"execFile")?),
                ("spawnProcess", cp.get(c"spawn")?),
                ("log", g.get(c"console")?),
                ("portableGit", b.get(c"portableGit")?),
                ("refreshEnv", b.get(c"windowsEnv")?.get(c"refresh")?),
                (
                    "childEnv",
                    function(p, "childEnv", 0, 0, |p, _| {
                        call(
                            binding(p)?.get(c"outbound")?,
                            c"getChildProxyEnv",
                            &[process(p)?.get(c"env")?],
                        )
                    })?,
                ),
                (
                    "findExecutable",
                    b.get(c"cliCommands")?.get(c"findExecutableOnPath")?,
                ),
                ("setTimeout", g.get(c"setTimeout")?),
                ("clearTimeout", g.get(c"clearTimeout")?),
            ],
        )?;
        call(native(p)?, c"developerToolsApi", &[arg])
    })?;

    expose_lazy(p, expose, "subagentDefaultsHost", |p, _| {
        let b = binding(p)?;
        let arg = fields(
            p,
            &[
                ("native", native(p)?),
                ("assign", b.get(c"assignHostProperty")?),
                (
                    "sanitize",
                    call(b, c"getPublicSafety", &[])?.get(c"sanitizePublicText")?,
                ),
                (
                    "isLocal",
                    b.get(c"requestLocality")?.get(c"isLocalRequest")?,
                ),
            ],
        )?;
        call(native(p)?, c"subagentDefaultsHostApi", &[arg])
    })?;

    expose_lazy(p, expose, "providerForceDetach", |p, _| {
        let arg = fields(
            p,
            &[("desiredSession", binding(p)?.get(c"pendingDesiredSession")?)],
        )?;
        call(native(p)?, c"providerForceDetachApi", &[arg])
    })?;

    expose_lazy(p, expose, "providerReassign", |p, _| {
        let arg = fields(
            p,
            &[(
                "sanitize",
                call(binding(p)?, c"getPublicSafety", &[])?.get(c"sanitizePublicText")?,
            )],
        )?;
        call(native(p)?, c"providerReassignApi", &[arg])
    })?;

    expose_lazy(p, expose, "providersHostRoutes", |p, _| {
        let b = binding(p)?;
        let arg = fields(
            p,
            &[
                ("native", native(p)?),
                ("binding", b),
                ("safety", call(b, c"getPublicSafety", &[])?),
                ("quota", call(b, c"getQuotaBarView", &[])?),
                (
                    "detachProviderReferences",
                    b.get(c"providerForceDetach")?
                        .get(c"detachProviderReferences")?,
                ),
                (
                    "reassignProviderSessions",
                    b.get(c"providerReassign")?
                        .get(c"reassignProviderSessions")?,
                ),
            ],
        )?;
        call(native(p)?, c"providersHostRoutesApi", &[arg])
    })?;

    expose_lazy(p, expose, "doctorTools", |p, _| {
        let arg = fields(
            p,
            &[
                ("fs", require(p, "node:fs")?),
                ("path", require(p, "node:path")?),
                ("process", process(p)?),
                ("run", function(p, "run", 2, 2, doctor_tools_run)?),
            ],
        )?;
        call(native(p)?, c"doctorToolsApi", &[arg])
    })?;

    expose_lazy(p, expose, "doctorLlmLoop", |p, _| {
        let b = binding(p)?;
        let dp = call(
            b.get(c"runtimeBridgePorts")?,
            c"make",
            &[text(p, "doctorPost")?],
        )?;
        let arg = fields(
            p,
            &[
                ("createPost", dp.get(c"createPost")?),
                (
                    "parseResponsesStream",
                    b.get(c"auxHttp")?.get(c"parseResponsesStream")?,
                ),
            ],
        )?;
        call(native(p)?, c"doctorLlmLoopApi", &[arg])
    })?;

    expose_lazy(p, expose, "doctorService", |p, _| {
        let b = binding(p)?;
        let arg = fields(
            p,
            &[
                ("process", process(p)?),
                ("homedir", require(p, "node:os")?.get(c"homedir")?),
                ("join", require(p, "node:path")?.get(c"join")?),
                (
                    "randomBytes",
                    require(p, "node:crypto")?.get(c"randomBytes")?,
                ),
                (
                    "createTools",
                    b.get(c"doctorTools")?.get(c"createDoctorTools")?,
                ),
                ("redact", b.get(c"doctorTools")?.get(c"redact")?),
                ("loop", b.get(c"doctorLlmLoop")?.get(c"runToolLoop")?),
                (
                    "createEnvironment",
                    b.get(c"environmentDoctor")?
                        .get(c"createEnvironmentDoctor")?,
                ),
                ("httpTarget", native(p)?.get(c"doctorHttpTarget")?),
                (
                    "probe",
                    function(p, "probe", 0, 0, |p, _| {
                        let ot = binding(p)?.get(c"opsTerminal")?;
                        call(
                            ot,
                            c"probeEnv",
                            &[ot.get(c"execShell")?, process(p)?.get(c"platform")?],
                        )
                    })?,
                ),
                (
                    "version",
                    function(p, "version", 0, 0, |p, _| {
                        let found =
                            p.catch(|| require(p, "../../package.json")?.get(c"version"))?;
                        match found {
                            Some(v) => Ok(v),
                            None => text(p, "?"),
                        }
                    })?,
                ),
            ],
        )?;
        call(native(p)?, c"doctorServiceApi", &[arg])
    })?;

    expose_lazy(p, expose, "taskRoutesHost", |p, _| {
        let b = binding(p)?;
        let arg = fields(
            p,
            &[
                (
                    "isLocal",
                    b.get(c"requestLocality")?.get(c"isLocalRequest")?,
                ),
                (
                    "responseStatus",
                    b.get(c"taskPlanningRoutes")?.get(c"responseStatus")?,
                ),
            ],
        )?;
        call(native(p)?, c"taskRoutesHostApi", &[arg])
    })?;

    expose_lazy(p, expose, "taskGraphRoutes", |p, _| {
        let b = binding(p)?;
        let arg = fields(
            p,
            &[
                ("taskDirId", b.get(c"taskBoardCore")?.get(c"taskDirId")?),
                (
                    "sanitizePublicText",
                    call(b, c"getPublicSafety", &[])?.get(c"sanitizePublicText")?,
                ),
            ],
        )?;
        call(native(p)?, c"taskGraphRoutesApi", &[arg])
    })?;

    expose_lazy(p, expose, "taskOrchestration", |p, _| {
        let g = p.global()?;
        let arg = fields(
            p,
            &[
                ("binding", binding(p)?),
                ("setTimeout", g.get(c"setTimeout")?),
                ("clearTimeout", g.get(c"clearTimeout")?),
                ("setInterval", g.get(c"setInterval")?),
                ("clearInterval", g.get(c"clearInterval")?),
                ("queueMicrotask", g.get(c"queueMicrotask")?),
                ("Buffer", g.get(c"Buffer")?),
                ("randomUUID", require(p, "node:crypto")?.get(c"randomUUID")?),
            ],
        )?;
        call(native(p)?, c"taskOrchestrationApi", &[arg])
    })?;

    expose_lazy(p, expose, "sessionQueries", |p, _| {
        let arg = fields(
            p,
            &[
                ("addon", native(p)?),
                ("dto", call(binding(p)?, c"getSessionDto", &[])?),
            ],
        )?;
        call(native(p)?, c"sessionQueriesApi", &[arg])
    })?;

    expose_lazy(p, expose, "unattendedHost", |p, _| {
        let g = p.global()?;
        let arg = fields(
            p,
            &[
                ("addon", native(p)?),
                ("setTimeout", g.get(c"setTimeout")?),
                ("clearTimeout", g.get(c"clearTimeout")?),
                ("setImmediate", g.get(c"setImmediate")?),
            ],
        )?;
        call(native(p)?, c"unattendedAdapterApi", &[arg])
    })?;

    expose_lazy(p, expose, "taskShellHost", |p, _| {
        let b = binding(p)?;
        let shell = b.get(c"taskShellPorts")?;
        let to = b.get(c"taskOrchestration")?;
        let runtime = to.get(c"runtime")?;
        let g = p.global()?;
        let exec_file = call(
            require(p, "node:util")?,
            c"promisify",
            &[require(p, "node:child_process")?.get(c"execFile")?],
        )?;
        let arg = fields(
            p,
            &[
                ("createRuntime", runtime.get(c"createTaskShellRuntime")?),
                ("failure", runtime.get(c"failure")?),
                ("cleanError", runtime.get(c"cleanError")?),
                (
                    "createStore",
                    shell.get(c"store")?.get(c"createTaskShellStore")?,
                ),
                ("createCandidates", b.get(c"createCandidateStore")?),
                (
                    "createWorkspace",
                    shell.get(c"workspace")?.get(c"createShellWorkspaceHost")?,
                ),
                (
                    "createTransfer",
                    shell.get(c"transfer")?.get(c"createSeparationTransfer")?,
                ),
                (
                    "createSettings",
                    b.get(c"taskDomainHost")?
                        .get(c"createAttributionSettingsFromEnv")?,
                ),
                (
                    "createOperations",
                    to.get(c"operations")?.get(c"createTaskOperations")?,
                ),
                (
                    "createDecisions",
                    to.get(c"decisions")?.get(c"createAttributionDecisions")?,
                ),
                (
                    "snapshotHistory",
                    b.get(c"taskShellContext")?.get(c"snapshotHistory")?,
                ),
                ("taskDirId", b.get(c"taskBoardCore")?.get(c"taskDirId")?),
                ("resolveTask", b.get(c"taskBoardCore")?.get(c"resolveTask")?),
                (
                    "taskDomainAsync",
                    b.get(c"taskDomainHost")?.get(c"taskDomainAsync")?,
                ),
                (
                    "isTerminalLetter",
                    b.get(c"classifyVocab")?.get(c"isTerminalLetter")?,
                ),
                (
                    "rollback",
                    b.get(c"gitService")?.get(c"gitWorktreeRollbackCreate")?,
                ),
                ("execFile", exec_file),
                ("uuid", require(p, "node:crypto")?.get(c"randomUUID")?),
                (
                    "collectIndex",
                    shell.get(c"index")?.get(c"collectTaskIndex")?,
                ),
                (
                    "clearHistory",
                    shell.get(c"history")?.get(c"clearShellHistory")?,
                ),
                (
                    "historyPage",
                    shell.get(c"history")?.get(c"shellHistoryPage")?,
                ),
                (
                    "watchHistory",
                    shell.get(c"history")?.get(c"watchShellHistory")?,
                ),
                (
                    "createArtifactsMemo",
                    shell.get(c"artifacts")?.get(c"createArtifactsMemo")?,
                ),
                (
                    "collectArtifacts",
                    shell.get(c"artifacts")?.get(c"collectTaskArtifacts")?,
                ),
                (
                    "artifactFileExists",
                    shell.get(c"artifacts")?.get(c"artifactFileExists")?,
                ),
                (
                    "listDocs",
                    function(p, "listDocs", 0, 0, |p, _| {
                        call(binding(p)?.get(c"docsRegistry")?, c"list", &[])
                    })?,
                ),
                (
                    "isLocal",
                    b.get(c"requestLocality")?.get(c"isLocalRequest")?,
                ),
                ("setTimeout", g.get(c"setTimeout")?),
                ("clearTimeout", g.get(c"clearTimeout")?),
                ("setInterval", g.get(c"setInterval")?),
                ("clearInterval", g.get(c"clearInterval")?),
            ],
        )?;
        call(native(p)?, c"taskShellOwnerApi", &[arg])
    })?;

    expose_lazy(p, expose, "taskGraphContext", |p, _| {
        let b = binding(p)?;
        let cs = call(b, c"getContextSelection", &[])?;
        let arg = fields(
            p,
            &[
                ("hash", b.get(c"taskShellContext")?.get(c"hash")?),
                (
                    "estimateTokens",
                    b.get(c"taskShellContext")?.get(c"estimateTokens")?,
                ),
                ("relevance", cs.get(c"relevance")?),
                ("selectContext", cs.get(c"selectContext")?),
                ("rank", native(p)?.get(c"rankTaskContextCandidates")?),
                (
                    "relatedTaskGroup",
                    b.get(c"taskBoardCore")?.get(c"relatedTaskGroup")?,
                ),
            ],
        )?;
        call(native(p)?, c"taskGraphContextApi", &[arg])
    })?;

    expose_lazy(p, expose, "taskLifecycleHost", |p, _| {
        let b = binding(p)?;
        let arg = fields(
            p,
            &[
                ("git", b.get(c"gitService")?),
                (
                    "isOpenRunState",
                    b.get(c"classifyVocab")?.get(c"isOpenRunState")?,
                ),
                ("taskDirId", b.get(c"taskBoardCore")?.get(c"taskDirId")?),
            ],
        )?;
        call(native(p)?, c"taskLifecycleApi", &[arg])
    })?;

    expose_lazy(p, expose, "detached", |p, _| {
        let b = binding(p)?;
        let proc_val = process(p)?;
        let paths = call(
            b.get(c"appPaths")?,
            c"createPaths",
            &[fields(
                p,
                &[("dataDir", proc_val.get(c"env")?.get(c"MULTICC_DATA_DIR")?)],
            )?],
        )?;
        let kill_fn = call(proc_val.get(c"kill")?, c"bind", &[proc_val])?;
        let arg = fields(
            p,
            &[
                ("fs", require(p, "node:fs")?),
                ("path", require(p, "node:path")?),
                ("process", proc_val),
                ("crypto", require(p, "node:crypto")?),
                ("homedir", require(p, "node:os")?.get(c"homedir")?),
                ("spawn", require(p, "node:child_process")?.get(c"spawn")?),
                ("kill", kill_fn),
                ("defaultRoot", paths.get(c"detachedDir")?),
            ],
        )?;
        call(native(p)?, c"detachedApi", &[arg])
    })?;

    b.set(
        c"createSessionShareStore",
        function(p, "createSessionShareStore", 0, 1, |p, a| {
            let opts = default_object(a[0])?;
            let dd = opts.get(c"dataDir")?;
            let data_dir = if dd.undefined()? {
                process(p)?.get(c"env")?.get(c"MULTICC_DATA_DIR")?
            } else {
                dd
            };
            let b = binding(p)?;
            let paths = call(
                b.get(c"appPaths")?,
                c"createPaths",
                &[fields(p, &[("dataDir", data_dir)])?],
            )?;
            let arg = fields(
                p,
                &[
                    ("file", paths.get(c"sharesFile")?),
                    ("write", b.get(c"runtimeSecurity")?.get(c"atomicWriteJson")?),
                    (
                        "equal",
                        b.get(c"authSecurity")?.get(c"timingSafeEqualText")?,
                    ),
                    ("crypto", require(p, "node:crypto")?),
                ],
            )?;
            call(native(p)?, c"sessionShareApi", &[arg])
        })?,
    )?;
    expose_lazy(p, expose, "share", |p, _| {
        call(binding(p)?, c"createSessionShareStore", &[])
    })?;

    expose_lazy(p, expose, "claudeAccountsRefresh", |p, _| {
        let b = binding(p)?;
        let g = p.global()?;
        let arg = fields(
            p,
            &[
                ("process", process(p)?),
                ("path", require(p, "node:path")?),
                ("fs", require(p, "node:fs")?.get(c"promises")?),
                (
                    "username",
                    function(p, "username", 0, 0, |p, _| {
                        call(require(p, "node:os")?, c"userInfo", &[])?.get(c"username")
                    })?,
                ),
                ("now", g.get(c"Date")?.get(c"now")?),
                ("random", g.get(c"Math")?.get(c"random")?),
                ("security", b.get(c"runtimeSecurity")?),
                (
                    "parseCredentials",
                    b.get(c"claudeCliUsage")?.get(c"parseCredentials")?,
                ),
                ("isCliCopy", b.get(c"officialAccounts")?.get(c"isCliCopy")?),
                ("planExpired", b.get(c"planClaudeExpiredRefresh")?),
                (
                    "createRefresher",
                    b.get(c"claudeOAuthRefresh")?
                        .get(c"createClaudeOAuthRefresher")?,
                ),
                (
                    "maxProbes",
                    b.get(c"claudeOAuthRefresh")?
                        .get(c"DEFAULT_MAX_PROBES_PER_WINDOW")?,
                ),
                ("run", function(p, "run", 2, 3, claude_refresh_run)?),
            ],
        )?;
        call(native(p)?, c"claudeAccountRefreshApi", &[arg])
    })?;

    expose_lazy(p, expose, "officialCliLogin", |p, _| {
        let b = binding(p)?;
        let arg = fields(
            p,
            &[
                ("process", process(p)?),
                ("path", require(p, "node:path")?),
                ("homedir", require(p, "node:os")?.get(c"homedir")?),
                (
                    "readFile",
                    function(p, "readFile", 1, 1, |p, a| {
                        call(
                            require(p, "node:fs")?,
                            c"readFileSync",
                            &[a[0], text(p, "utf8")?],
                        )
                    })?,
                ),
                ("fetch", b.get(c"outbound")?.get(c"outboundFetch")?),
                (
                    "readClaude",
                    function(p, "readClaude", 0, 0, |p, _| {
                        call(
                            binding(p)?.get(c"claudeCliUsage")?,
                            c"readCliCredentials",
                            &[],
                        )
                    })?,
                ),
            ],
        )?;
        getter(arg, "fetchProfile", p, |p, _| {
            binding(p)?
                .get(c"claudeOfficialOAuth")?
                .get(c"fetchProfile")
        })?;
        call(native(p)?, c"officialCliLoginApi", &[arg])
    })?;

    expose_lazy(p, expose, "claudeOAuthRoutes", |p, _| {
        call(
            native(p)?,
            c"claudeOauthRoutesApi",
            &[fields(p, &[("addon", native(p)?)])?],
        )
    })?;

    expose_lazy(p, expose, "cliAuthRoutes", |p, _| {
        let arg = fields(
            p,
            &[
                (
                    "auth",
                    function(p, "auth", 1, 1, |p, a| {
                        if a[0].is_string("kimi")? {
                            binding(p)?.get(c"kimiAuth")
                        } else {
                            binding(p)?.get(c"zcodeAuth")
                        }
                    })?,
                ),
                (
                    "getBrowser",
                    function(p, "getBrowser", 0, 0, |p, _| {
                        call(
                            binding(p)?.get(c"quotaSources")?.get(c"managed")?,
                            c"getManagedQuotaBrowser",
                            &[],
                        )
                    })?,
                ),
            ],
        )?;
        call(native(p)?, c"cliAuthRoutesApi", &[arg])
    })?;

    expose_lazy(p, expose, "accountRoutesHost", |p, _| {
        captured_family(p, "account-routes")
    })?;

    expose_lazy(p, expose, "sessionGitRuntime", |p, _| {
        let arg = fields(
            p,
            &[
                ("addon", native(p)?),
                ("join", require(p, "node:path")?.get(c"join")?),
                (
                    "mountHost",
                    function(p, "mountHost", 2, 2, |p, a| {
                        call(
                            binding(p)?.get(c"sessionGitHost")?,
                            c"mountSessionGitHostRoute",
                            &[a[0], a[1]],
                        )
                    })?,
                ),
            ],
        )?;
        call(native(p)?, c"sessionGitRuntimeApi", &[arg])
    })?;

    expose_lazy(p, expose, "sessionRoutesHost", |p, _| {
        captured_family(p, "session-routes")
    })?;

    expose_lazy(p, expose, "shareMachinesHost", |p, _| {
        captured_family(p, "share-machines")
    })?;

    expose_lazy(p, expose, "officialAccountRoutes", |p, _| {
        let b = binding(p)?;
        let egress = b.get(c"egressFetch")?;
        let arg = fields(
            p,
            &[
                (
                    "oauth",
                    function(p, "oauth", 1, 1, |p, a| {
                        if a[0].is_string("codex")? {
                            binding(p)?.get(c"codexOfficialOAuth")
                        } else {
                            binding(p)?.get(c"claudeOfficialOAuth")
                        }
                    })?,
                ),
                ("createEgress", egress.get(c"createAccountEgressFetch")?),
                ("parseBinding", egress.get(c"parseEgressBinding")?),
                (
                    "registerReader",
                    b.get(c"accountReader")?
                        .get(c"registerAccountSubscriptionReader")?,
                ),
                (
                    "accountProviderId",
                    b.get(c"officialCatalog")?.get(c"accountProviderId")?,
                ),
                (
                    "officialAccountIdFromProvider",
                    b.get(c"officialAccounts")?
                        .get(c"officialAccountIdFromProvider")?,
                ),
                ("fetch", b.get(c"outbound")?.get(c"outboundFetch")?),
                (
                    "modelCatalog",
                    function(p, "modelCatalog", 0, 0, |p, _| {
                        binding(p)?
                            .get(c"codexModelCatalog")?
                            .get(c"defaultRuntime")
                    })?,
                ),
            ],
        )?;
        call(native(p)?, c"officialAccountRoutesApi", &[arg])
    })?;

    expose_lazy(p, expose, "accountCredentials", |p, _| {
        let b = binding(p)?;
        let arg = fields(
            p,
            &[
                (
                    "credential",
                    b.get(c"providerCredentials")?.get(c"credential")?,
                ),
                (
                    "readCli",
                    function(p, "readCli", 1, 1, |p, a| {
                        call(
                            binding(p)?.get(c"claudeCliUsage")?,
                            c"readCliCredentials",
                            &[a[0]],
                        )
                    })?,
                ),
                (
                    "withTimeout",
                    function(p, "withTimeout", 2, 2, |p, a| {
                        let tctx = state(p, &[("ms", a[1]), ("timer", undef(p)?)])?;
                        let deadline = promise(tctx, |t, cb| {
                            t.set(c"reject", cb[1])?;
                            let h = timer(
                                t,
                                |t, _| {
                                    let msg = cat(
                                        t,
                                        &[
                                            text(t, "delegated refresh timed out after ")?,
                                            t.get(c"ms")?,
                                            text(t, "ms")?,
                                        ],
                                    )?;
                                    let err = t.global()?.get(c"Error")?.construct(&[msg])?;
                                    t.get(c"reject")?.call_plain(&[err])
                                },
                                t.get(c"ms")?,
                            )?;
                            t.set(c"timer", h)?;
                            undef(t)
                        })?;
                        let pair = array(p)?;
                        call(pair, c"push", &[a[0], deadline])?;
                        let raced = call(p.global()?.get(c"Promise")?, c"race", &[pair])?;
                        finally(raced, tctx, |t, _| {
                            clear_timer(t, c"timer")?;
                            undef(t)
                        })
                    })?,
                ),
            ],
        )?;
        call(native(p)?, c"accountCredentialReaderApi", &[arg])
    })?;

    expose_lazy(p, expose, "orchestrationRoutesHost", |p, _| {
        let b = binding(p)?;
        let arg = fields(
            p,
            &[
                ("addon", native(p)?),
                (
                    "isLocal",
                    b.get(c"requestLocality")?.get(c"isLocalRequest")?,
                ),
                (
                    "getLimits",
                    function(p, "getLimits", 0, 0, |p, _| {
                        binding(p)?
                            .get(c"unattendedHost")?
                            .get(c"kernel")?
                            .get(c"LIMITS")
                    })?,
                ),
            ],
        )?;
        call(native(p)?, c"orchestrationHostApi", &[arg])
    })?;

    expose_lazy(p, expose, "serverRestartRoute", |p, _| {
        let g = p.global()?;
        let arg = fields(
            p,
            &[
                ("process", process(p)?),
                ("console", g.get(c"console")?),
                (
                    "setTimeout",
                    function(p, "setTimeout", 0, 8, |p, a| {
                        let fn_val = p.global()?.get(c"setTimeout")?;
                        let mut end = a.len();
                        while end > 0 && a[end - 1].undefined()? {
                            end -= 1;
                        }
                        fn_val.call_plain(&a[..end])
                    })?,
                ),
                (
                    "setImmediate",
                    function(p, "setImmediate", 0, 8, |p, a| {
                        let fn_val = p.global()?.get(c"setImmediate")?;
                        let mut end = a.len();
                        while end > 0 && a[end - 1].undefined()? {
                            end -= 1;
                        }
                        fn_val.call_plain(&a[..end])
                    })?,
                ),
                (
                    "scheduleRestart",
                    binding(p)?
                        .get(c"serverRestart")?
                        .get(c"scheduleRustRestart")?,
                ),
            ],
        )?;
        call(native(p)?, c"serverRestartRouteApi", &[arg])
    })?;

    expose_lazy(p, expose, "updateRoute", |p, _| {
        let b = binding(p)?;
        let arg = fields(
            p,
            &[
                ("process", process(p)?),
                ("console", p.global()?.get(c"console")?),
            ],
        )?;
        arg.spread_from(b.get(c"updateRunner")?)?;
        arg.set(
            c"resolveVersionInfo",
            b.get(c"releaseHistoryHost")?.get(c"resolveVersionInfo")?,
        )?;
        call(native(p)?, c"updateRouteApi", &[arg])
    })?;

    expose_lazy(p, expose, "authRuntime", |p, _| {
        let arg = fields(
            p,
            &[
                ("getNative", ports(p)?.get(c"getNative")?),
                (
                    "isGatewayChild",
                    binding(p)?.get(c"gatewayChild")?.get(c"isGatewayChild")?,
                ),
            ],
        )?;
        call(native(p)?, c"authRuntimeApi", &[arg])
    })?;

    expose_lazy(p, expose, "skills", |p, _| {
        let os_mod = require(p, "node:os")?;
        let homedir_fn = os_mod.get(c"homedir")?;
        let home = homedir_fn.call_plain(&[])?;
        let claude_home = join_path(p, &[home, text(p, ".claude")?])?;
        let arg = fields(
            p,
            &[
                ("state", binding(p)?.get(c"stateContainer")?),
                ("homedir", homedir_fn),
                (
                    "cwd",
                    function(p, "cwd", 0, 0, |p, _| call(process(p)?, c"cwd", &[]))?,
                ),
                ("repo", ports(p)?.get(c"rootDir")?),
                ("claudeHome", claude_home),
            ],
        )?;
        call(native(p)?, c"skillsApi", &[arg])
    })?;

    expose_lazy(p, expose, "opencodeContext", |p, _| {
        let arg = fields(
            p,
            &[
                ("env", process(p)?.get(c"env")?),
                ("homedir", require(p, "node:os")?.get(c"homedir")?),
                ("join", require(p, "node:path")?.get(c"join")?),
                ("getNative", ports(p)?.get(c"getNative")?),
                (
                    "checkpointId",
                    function(p, "checkpointId", 0, 0, |p, _| {
                        let bytes =
                            call(require(p, "node:crypto")?, c"randomBytes", &[num(p, 8.0)?])?;
                        let hex = call(bytes, c"toString", &[text(p, "hex")?])?;
                        cat(p, &[text(p, "checkpoint_")?, hex])
                    })?,
                ),
            ],
        )?;
        getter(arg, "cliSwitchState", p, |p, _| {
            binding(p)?.get(c"cliSwitchState")
        })?;
        call(native(p)?, c"opencodeContextHost", &[arg])
    })?;

    expose_lazy(p, expose, "chatHistoryRuntime", |p, _| {
        let b = binding(p)?;
        let g = p.global()?;
        let arg = fields(
            p,
            &[
                ("native", native(p)?),
                ("serviceApi", b.get(c"chatHistoryService")?),
                (
                    "sanitizePublicText",
                    call(b, c"getPublicSafety", &[])?.get(c"sanitizePublicText")?,
                ),
                (
                    "defaultCheckpoint",
                    b.get(c"cliSwitchState")?.get(c"buildHandoffCheckpoint")?,
                ),
                (
                    "randomBytes",
                    require(p, "node:crypto")?.get(c"randomBytes")?,
                ),
                ("setImmediate", g.get(c"setImmediate")?),
                ("setTimeout", g.get(c"setTimeout")?),
                ("clearTimeout", g.get(c"clearTimeout")?),
                (
                    "pruning",
                    function(p, "pruning", 0, 0, |p, _| {
                        call(binding(p)?, c"getTranscriptPruning", &[])
                    })?,
                ),
                (
                    "createReader",
                    function(p, "createReader", 1, 1, |p, a| {
                        call(
                            binding(p)?.get(c"opencodeContext")?,
                            c"createOpencodeContextReader",
                            &[a[0]],
                        )
                    })?,
                ),
            ],
        )?;
        call(native(p)?, c"chatHistoryRuntimeApi", &[arg])
    })?;

    expose_lazy(p, expose, "agentResources", |p, _| {
        call(native(p)?, c"agentResourcesApi", &[fields(p, &[])?])
    })?;

    expose_lazy(p, expose, "vaultRoutesHost", |p, _| {
        call(
            native(p)?,
            c"vaultRoutesHostApi",
            &[binding(p)?
                .get(c"requestLocality")?
                .get(c"isLocalRequest")?],
        )
    })?;

    expose_lazy(p, expose, "sessionBundleRoutes", |p, _| {
        let b = binding(p)?;
        let g = p.global()?;
        let write_legacy = call(
            require(p, "node:util")?,
            c"promisify",
            &[require(p, "node:fs")?.get(c"writeFile")?],
        )?;
        let arg = fields(
            p,
            &[
                ("addon", native(p)?),
                ("raw", require(p, "express")?.get(c"raw")?),
                ("Buffer", g.get(c"Buffer")?),
                ("crypto", require(p, "node:crypto")?),
                ("path", require(p, "node:path")?),
                ("os", require(p, "node:os")?),
                ("writeLegacyFile", write_legacy),
                ("git", b.get(c"gitService")?),
                (
                    "createHandoffEnvService",
                    b.get(c"handoffEnv")?.get(c"createHandoffEnvService")?,
                ),
                (
                    "builtinRuleText",
                    b.get(c"builtinMemoryRules")?.get(c"DOCS_REGISTRY_RULE")?,
                ),
            ],
        )?;
        call(native(p)?, c"sessionBundleApi", &[arg])
    })?;

    expose_lazy(p, expose, "nativeSessionGuard", |p, _| {
        let arg = fields(
            p,
            &[
                ("addon", native(p)?),
                ("env", process(p)?.get(c"env")?),
                ("homedir", require(p, "node:os")?.get(c"homedir")?),
            ],
        )?;
        call(native(p)?, c"nativeSessionGuardHost", &[arg])
    })?;

    expose_lazy(p, expose, "codexRolloutGuard", |p, _| {
        let arg = fields(
            p,
            &[
                ("addon", native(p)?),
                ("env", process(p)?.get(c"env")?),
                ("homedir", require(p, "node:os")?.get(c"homedir")?),
            ],
        )?;
        call(native(p)?, c"codexRolloutHost", &[arg])
    })?;

    expose_lazy(p, expose, "sessionLifecycle", |p, _| {
        let g = p.global()?;
        let arg = fields(
            p,
            &[
                ("addon", native(p)?),
                ("console", g.get(c"console")?),
                ("clearInterval", g.get(c"clearInterval")?),
                (
                    "createGuard",
                    binding(p)?
                        .get(c"codexRolloutGuard")?
                        .get(c"createCodexRolloutGuard")?,
                ),
            ],
        )?;
        call(native(p)?, c"sessionLifecycleApi", &[arg])
    })?;

    expose_lazy(p, expose, "sessionProfileRoutes", |p, _| {
        let b = binding(p)?;
        let apc = b.get(c"autoProviderConfig")?;
        let cka = b.get(c"cliKeyAccounts")?;
        let nv = b.get(c"nativeVendor")?;
        let oc = call(b, c"getNativeOpenCodeCatalog", &[])?;
        let arg = fields(
            p,
            &[
                ("addon", native(p)?),
                ("assign", b.get(c"assignHostProperty")?),
                ("crypto", require(p, "node:crypto")?),
                ("nameOf", b.get(c"cliCapability")?.get(c"nameOf")?),
                (
                    "normalizeMemory",
                    b.get(c"memoryRuntime")?.get(c"normalizeManualMemory")?,
                ),
                (
                    "taskShortCode",
                    b.get(c"taskDomainHost")?.get(c"taskShortCode")?,
                ),
                ("isGoalState", b.get(c"classifyVocab")?.get(c"isGoalState")?),
                ("staleness", b.get(c"auxVerdictStaleness")?),
                ("selectionKey", apc.get(c"selectionKey")?),
                ("selectionDto", apc.get(c"providerSelectionDto")?),
                ("validateSelection", apc.get(c"validateProviderSelection")?),
                ("primaryCandidate", apc.get(c"primaryProviderCandidate")?),
                ("mergeAccounts", cka.get(c"mergeCliAccountsPatch")?),
                ("releaseAccounts", cka.get(c"releaseCliAccountReferences")?),
                ("retainAccounts", cka.get(c"retainExistingCliAccounts")?),
                ("sharedStore", cka.get(c"sharedCliKeyAccountStore")?),
                ("vendorOf", nv.get(c"nativeVendorOf")?),
                ("vendorName", nv.get(c"nativeVendorName")?),
                ("openCodeId", oc.get(c"nativeOpenCodeId")?),
                ("openCodeName", oc.get(c"nativeOpenCodeName")?),
            ],
        )?;
        call(native(p)?, c"sessionProfileApi", &[arg])
    })?;

    expose_lazy(p, expose, "sessionCreateRoutes", |p, _| {
        let b = binding(p)?;
        let cka = b.get(c"cliKeyAccounts")?;
        let arg = fields(
            p,
            &[
                ("uuid", require(p, "node:crypto")?.get(c"randomUUID")?),
                (
                    "vendor",
                    call(b, c"getVendorLogin", &[])?.get(c"vendorLoginForCli")?,
                ),
                ("mergeAccounts", cka.get(c"mergeCliAccountsPatch")?),
                ("sharedStore", cka.get(c"sharedCliKeyAccountStore")?),
            ],
        )?;
        call(native(p)?, c"sessionCreateRoutesApi", &[arg])
    })?;

    expose_lazy(p, expose, "balanceRoutesHost", |p, _| {
        let b = binding(p)?;
        let n = native(p)?;
        let arg = fields(
            p,
            &[
                (
                    "isLocal",
                    b.get(c"requestLocality")?.get(c"isLocalRequest")?,
                ),
                ("outboundFetch", b.get(c"outbound")?.get(c"outboundFetch")?),
                ("url", n.get(c"providerBalanceUrl")?),
                ("path", n.get(c"providerBalancePath")?),
                ("codexAuth", b.get(c"readCodexAuth")?),
                (
                    "peek",
                    function(p, "peek", 1, 1, |p, a| {
                        let b = binding(p)?;
                        let accounts = call(
                            b.get(c"officialAccounts")?,
                            c"createOfficialAccountStore",
                            &[],
                        )?;
                        let svc = call(
                            b.get(c"accountCredentials")?,
                            c"createClaudeAccountCredentialService",
                            &[fields(p, &[("accounts", accounts)])?],
                        )?;
                        call(svc, c"peekAccountToken", &[a[0]])
                    })?,
                ),
                (
                    "cliAuth",
                    function(p, "cliAuth", 0, 0, |p, _| {
                        call(
                            binding(p)?.get(c"claudeCliUsage")?,
                            c"readCliCredentials",
                            &[],
                        )
                    })?,
                ),
                (
                    "refresh",
                    function(p, "refresh", 1, 1, |p, a| {
                        call(
                            binding(p)?.get(c"usageLimitPoller")?,
                            c"runCodexAuthRefresh",
                            &[a[0]],
                        )
                    })?,
                ),
                ("snapshot", b.get(c"providerLimitSnapshot")?),
                (
                    "sanitize",
                    call(b, c"getPublicSafety", &[])?.get(c"sanitizePublicText")?,
                ),
                (
                    "checkEgress",
                    function(p, "checkEgress", 1, 1, |p, a| {
                        call(
                            binding(p)?.get(c"egressIpPolicy")?,
                            c"checkEgressIpAllowed",
                            &[a[0]],
                        )
                    })?,
                ),
            ],
        )?;
        getter(arg, "virtualProvider", p, |p, _| {
            binding(p)?.get(c"virtualProvider")
        })?;
        call(n, c"balanceRoutesHostApi", &[arg])
    })?;

    expose_lazy(p, expose, "quotaRoutesHost", |p, _| {
        let arg = fields(
            p,
            &[
                (
                    "isLocal",
                    binding(p)?
                        .get(c"requestLocality")?
                        .get(c"isLocalRequest")?,
                ),
                (
                    "defaultDeps",
                    function(p, "defaultDeps", 0, 0, |p, _| quota_ports(p))?,
                ),
            ],
        )?;
        call(native(p)?, c"quotaRoutesHostApi", &[arg])
    })?;

    undef(p)
}
