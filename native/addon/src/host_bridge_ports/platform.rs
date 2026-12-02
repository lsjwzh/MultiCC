//! Native replacement for `src/native/platform-ports.js` and Batch 38 host bridge ports.
use super::*;

fn expose_lazy<'a>(p: L<'a>, expose: L<'a>, name: &'static str, run: Action) -> Result<()> {
    expose.call_plain(&[text(p, name)?, function(p, name, 0, 0, run)?])?;
    Ok(())
}

unsafe extern "C" fn codex_oauth_error_ctor(
    env: sys::napi_env,
    info: sys::napi_callback_info,
) -> sys::napi_value {
    run_error_ctor::<2>(env, info, |h, a, proto| {
        let message = a[0];
        let opts = default_object(a[1])?;
        let status = opts.get(c"status")?;
        let status = if status.undefined()? {
            null(h)?
        } else {
            status
        };
        let err = h.global()?.get(c"Error")?.construct(&[message])?;
        call(
            h.global()?.get(c"Object")?,
            c"setPrototypeOf",
            &[err, proto],
        )?;
        err.set(c"name", text(h, "CodexOAuthError")?)?;
        err.set(c"status", status)?;
        Ok(err)
    })
}

unsafe extern "C" fn restart_preflight_error_ctor(
    env: sys::napi_env,
    info: sys::napi_callback_info,
) -> sys::napi_value {
    run_error_ctor::<3>(env, info, |h, a, proto| {
        let code = a[0];
        let message = a[1];
        let cause = a[2];
        let err = if cause.truthy()? {
            let opts = fields(h, &[("cause", cause)])?;
            h.global()?.get(c"Error")?.construct(&[message, opts])?
        } else {
            h.global()?.get(c"Error")?.construct(&[message])?
        };
        call(
            h.global()?.get(c"Object")?,
            c"setPrototypeOf",
            &[err, proto],
        )?;
        err.set(c"name", text(h, "RestartPreflightError")?)?;
        err.set(c"code", code)?;
        Ok(err)
    })
}

unsafe extern "C" fn update_preflight_error_ctor(
    env: sys::napi_env,
    info: sys::napi_callback_info,
) -> sys::napi_value {
    run_error_ctor::<3>(env, info, |h, a, proto| {
        let code = a[0];
        let message = a[1];
        let cause = a[2];
        let err = if cause.truthy()? {
            let opts = fields(h, &[("cause", cause)])?;
            h.global()?.get(c"Error")?.construct(&[message, opts])?
        } else {
            h.global()?.get(c"Error")?.construct(&[message])?
        };
        call(
            h.global()?.get(c"Object")?,
            c"setPrototypeOf",
            &[err, proto],
        )?;
        err.set(c"name", text(h, "UpdatePreflightError")?)?;
        err.set(c"code", code)?;
        Ok(err)
    })
}

pub(super) fn install<'a>(p: L<'a>, expose: L<'a>) -> Result<L<'a>> {
    let codex_err = define_error_ctor(p, c"CodexOAuthError", 1.0, Some(codex_oauth_error_ctor))?;
    let restart_err = define_error_ctor(
        p,
        c"RestartPreflightError",
        3.0,
        Some(restart_preflight_error_ctor),
    )?;
    let update_err = define_error_ctor(
        p,
        c"UpdatePreflightError",
        3.0,
        Some(update_preflight_error_ctor),
    )?;
    let st = state(
        p,
        &[
            ("CodexOAuthError", codex_err),
            ("RestartPreflightError", restart_err),
            ("UpdatePreflightError", update_err),
        ],
    )?;

    expose_lazy(st, expose, "priceTable", |p, _| {
        let path_mod = require(p, "node:path")?;
        let os_mod = require(p, "node:os")?;
        let seed_path = join_path(
            p,
            &[
                ports(p)?.get(c"rootDir")?,
                text(p, "src")?,
                text(p, "pricing")?,
                text(p, "seed-prices.json")?,
            ],
        )?;
        call(
            native(p)?,
            c"priceTableApi",
            &[fields(
                p,
                &[
                    ("path", path_mod),
                    ("homedir", os_mod.get(c"homedir")?),
                    ("process", process(p)?),
                    ("seedPath", seed_path),
                ],
            )?],
        )
    })?;

    expose_lazy(st, expose, "cliUpstreamVersion", |p, _| {
        let trust_roots = function(p, "trustRoots", 0, 0, |p, _| {
            let tls = require(p, "node:tls")?;
            let get_ca = tls.get(c"getCACertificates")?;
            if callable(get_ca)? {
                call(tls, c"getCACertificates", &[text(p, "default")?])
            } else {
                tls.get(c"rootCertificates")
            }
        })?;
        call(
            native(p)?,
            c"cliUpstreamHostApi",
            &[fields(
                p,
                &[
                    ("native", native(p)?),
                    ("capability", binding(p)?.get(c"cliCapability")?),
                    ("path", require(p, "node:path")?),
                    ("os", require(p, "node:os")?),
                    ("process", process(p)?),
                    ("trustRoots", trust_roots),
                ],
            )?],
        )
    })?;

    expose_lazy(st, expose, "egressFetch", |p, _| {
        let arg = fields(
            p,
            &[
                ("http", require(p, "node:http")?),
                ("https", require(p, "node:https")?),
                ("ProxyAgent", require(p, "proxy-agent")?.get(c"ProxyAgent")?),
                ("Buffer", p.global()?.get(c"Buffer")?),
            ],
        )?;
        getter(arg, "claudeEgress", p, |p, _| {
            binding(p)?.get(c"claudeEgress")
        })?;
        call(native(p)?, c"egressFetchHostApi", &[arg])
    })?;

    expose_lazy(st, expose, "codexOfficialOAuth", |p, _| {
        call(
            native(p)?,
            c"codexOfficialOauthApi",
            &[fields(
                p,
                &[
                    ("http", require(p, "node:http")?),
                    ("crypto", require(p, "node:crypto")?),
                    ("Buffer", p.global()?.get(c"Buffer")?),
                    ("CodexOAuthError", p.get(c"CodexOAuthError")?),
                ],
            )?],
        )
    })?;

    expose_lazy(st, expose, "windowsStandaloneUpdate", |p, _| {
        let worker_source = join_path(
            p,
            &[
                ports(p)?.get(c"rootDir")?,
                text(p, "src")?,
                text(p, "windows-standalone-update.ps1")?,
            ],
        )?;
        call(
            native(p)?,
            c"windowsUpdateHostApi",
            &[fields(
                p,
                &[
                    ("fs", require(p, "node:fs")?),
                    ("path", require(p, "node:path")?),
                    ("os", require(p, "node:os")?),
                    ("process", process(p)?),
                    ("spawn", require(p, "node:child_process")?.get(c"spawn")?),
                    ("workerSource", worker_source),
                ],
            )?],
        )
    })?;

    expose_lazy(st, expose, "serverRestart", |p, _| {
        let read_env = function(p, "readEnvFile", 0, 0, |p, _| {
            call(binding(p)?.get(c"hostEnv")?, c"readEnvFile", &[])
        })?;
        call(
            native(p)?,
            c"serverRestartHostApi",
            &[fields(
                p,
                &[
                    ("fs", require(p, "node:fs")?),
                    ("path", require(p, "node:path")?),
                    ("crypto", require(p, "node:crypto")?),
                    ("process", process(p)?),
                    ("spawn", require(p, "node:child_process")?.get(c"spawn")?),
                    ("net", require(p, "node:net")?),
                    ("RestartPreflightError", p.get(c"RestartPreflightError")?),
                    ("readEnvFile", read_env),
                ],
            )?],
        )
    })?;

    expose_lazy(st, expose, "updateRunner", |p, _| {
        let arg = fields(
            p,
            &[
                ("fs", require(p, "node:fs")?),
                ("path", require(p, "node:path")?),
                ("process", process(p)?),
                ("UpdatePreflightError", p.get(c"UpdatePreflightError")?),
            ],
        )?;
        getter(arg, "getChildProxyEnv", p, |p, _| {
            binding(p)?.get(c"outbound")?.get(c"getChildProxyEnv")
        })?;
        getter(arg, "startWindowsStandaloneUpdate", p, |p, _| {
            binding(p)?
                .get(c"windowsStandaloneUpdate")?
                .get(c"startWindowsStandaloneUpdate")
        })?;
        call(native(p)?, c"updateRunnerHostApi", &[arg])
    })?;

    expose_lazy(st, expose, "shareRoutes", |p, _| {
        let sanitize = call(binding(p)?, c"getPublicSafety", &[])?.get(c"sanitizePublicText")?;
        call(
            native(p)?,
            c"shareRoutesHostApi",
            &[fields(p, &[("sanitizePublicText", sanitize)])?],
        )
    })?;

    expose_lazy(st, expose, "sessionGitHost", |p, _| {
        let arg = fields(p, &[("path", require(p, "node:path")?)])?;
        getter(arg, "isLocalRequest", p, |p, _| {
            binding(p)?.get(c"requestLocality")?.get(c"isLocalRequest")
        })?;
        call(native(p)?, c"sessionGitHostApi", &[arg])
    })?;

    expose_lazy(st, expose, "environmentDoctor", |p, _| {
        let b = binding(p)?;
        call(
            native(p)?,
            c"environmentDoctorApi",
            &[fields(
                p,
                &[
                    ("fs", require(p, "node:fs")?),
                    ("path", require(p, "node:path")?),
                    ("os", require(p, "node:os")?),
                    ("crypto", require(p, "node:crypto")?),
                    ("process", process(p)?),
                    (
                        "execFile",
                        require(p, "node:child_process")?.get(c"execFile")?,
                    ),
                    ("redact", b.get(c"doctorTools")?.get(c"redact")?),
                    ("runToolLoop", b.get(c"doctorLlmLoop")?.get(c"runToolLoop")?),
                ],
            )?],
        )
    })?;

    // Batch 38 additional modules exposed through the same lazy host bundle.
    expose_lazy(st, expose, "createQuotaPorts", |p, _| {
        function(p, "createQuotaPorts", 1, 1, |p, a| {
            let target = if a[0].undefined()? { binding(p)? } else { a[0] };
            super::quota::build(p, target)
        })
    })?;
    expose_lazy(st, expose, "workspaceInventory", |p, _| {
        super::misc::workspace_inventory(p)
    })?;
    expose_lazy(st, expose, "historyBacktest", |p, _| {
        super::misc::history_backtest(p)
    })?;
    expose_lazy(st, expose, "macosAgentBuild", |p, _| {
        super::misc::macos_agent_build(p)
    })?;
    expose_lazy(st, expose, "hostBattery", |p, _| {
        super::misc::host_battery(p)
    })?;
    expose_lazy(st, expose, "iosOta", |p, _| super::misc::ios_ota(p))?;
    expose_lazy(st, expose, "gitQueue", |p, _| super::misc::git_queue(p))?;
    expose_lazy(st, expose, "errorPresenter", |p, _| {
        super::misc::error_presenter(p)
    })?;
    expose_lazy(st, expose, "uploadMiddleware", |p, _| {
        super::misc::upload_middleware(p)
    })?;
    expose_lazy(st, expose, "chatErrorPersistence", |p, _| {
        super::misc::chat_error_persistence(p)
    })?;
    expose_lazy(st, expose, "macosUnlockPassword", |p, _| {
        super::misc::macos_unlock_password(p)
    })?;
    expose_lazy(st, expose, "macosUnlockProbe", |p, _| {
        super::misc::macos_unlock_probe(p)
    })?;
    expose_lazy(st, expose, "fcmTransport", |p, _| {
        super::misc::fcm_transport(p)
    })?;
    expose_lazy(st, expose, "arkQuotaHost", |p, _| {
        super::misc::ark_quota_host(p)
    })?;
    expose_lazy(st, expose, "runtimeHomesJanitor", |p, _| {
        super::misc::runtime_homes_janitor(p)
    })?;
    expose_lazy(st, expose, "taskFacts", |p, _| super::misc::task_facts(p))?;
    expose_lazy(st, expose, "worktreeOrphanScan", |p, _| {
        super::misc::worktree_orphan_scan(p)
    })?;
    expose_lazy(st, expose, "tunnelSakurafrp", |p, _| {
        super::misc::tunnel_sakurafrp(p)
    })?;
    expose_lazy(st, expose, "wsNativeQueue", |p, _| {
        super::misc::ws_native_queue(p)
    })?;

    undef(p)
}
