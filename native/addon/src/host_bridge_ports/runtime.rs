//! Native replacement for `src/native/runtime-ports.js`.
use super::*;

fn expose_lazy<'a>(p: L<'a>, expose: L<'a>, name: &'static str, run: Action) -> Result<()> {
    expose.call_plain(&[text(p, name)?, function(p, name, 0, 0, run)?])?;
    Ok(())
}

unsafe extern "C" fn auto_provider_error_ctor(
    env: sys::napi_env,
    info: sys::napi_callback_info,
) -> sys::napi_value {
    run_error_ctor::<2>(env, info, |h, a, proto| {
        let code = if a[1].undefined()? {
            text(h, "AUTO_PROVIDER_UNAVAILABLE")?
        } else {
            a[1]
        };
        let err = h.global()?.get(c"Error")?.construct(&[a[0]])?;
        call(
            h.global()?.get(c"Object")?,
            c"setPrototypeOf",
            &[err, proto],
        )?;
        err.set(c"name", text(h, "AutoProviderError")?)?;
        err.set(c"code", code)?;
        Ok(err)
    })
}

fn make_auto_provider_error<'a>(p: L<'a>) -> Result<L<'a>> {
    define_error_ctor(p, c"AutoProviderError", 1.0, Some(auto_provider_error_ctor))
}

unsafe extern "C" fn fleet_sharing_error_ctor(
    env: sys::napi_env,
    info: sys::napi_callback_info,
) -> sys::napi_value {
    run_error_ctor::<4>(env, info, |h, a, proto| {
        let code = a[0];
        let message = a[1];
        let status = if a[2].undefined()? {
            num(h, 400.0)?
        } else {
            a[2]
        };
        let metadata = if a[3].undefined()? {
            fields(h, &[])?
        } else {
            a[3]
        };
        let err = h.global()?.get(c"Error")?.construct(&[message])?;
        call(
            h.global()?.get(c"Object")?,
            c"setPrototypeOf",
            &[err, proto],
        )?;
        let env_obj = Env::from_raw(h.env());
        crate::workspace_sharing_host::workspace_sharing_error_init(
            env_obj,
            crate::host_methods::arg(err)?,
            crate::host_methods::arg(code)?,
            crate::host_methods::arg(message)?,
            crate::host_methods::arg(status)?,
            crate::host_methods::arg(metadata)?,
        )?;
        Ok(err)
    })
}

fn make_fleet_sharing_error<'a>(p: L<'a>) -> Result<L<'a>> {
    define_error_ctor(p, c"FleetSharingError", 2.0, Some(fleet_sharing_error_ctor))
}

fn create_delivery_evidence<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let store = a[0];
    let opts = default_object(a[1])?;
    let b = binding(p)?;
    let code_rev = b.get(c"taskShellPorts")?.get(c"codeRevision")?;
    let capture = {
        let c = opts.get(c"capture")?;
        if c.undefined()? {
            code_rev.get(c"captureCodeRevision")?
        } else {
            c
        }
    };
    let now_fn = {
        let f = opts.get(c"now")?;
        if f.undefined()? {
            p.global()?.get(c"Date")?.get(c"now")?
        } else {
            f
        }
    };
    let on_pub = {
        let f = opts.get(c"onIntegrationPublished")?;
        if f.undefined()? {
            null(p)?
        } else {
            f
        }
    };
    let observe_code_rev = code_rev.get(c"observeCodeRevision")?;
    let default_repo_actor = b.get(c"repoActor")?.get(c"defaultRepoActor")?;
    let facts = call(b.get(c"taskFacts")?, c"createTaskFactsRepository", &[store])?;
    let journal = call(
        native(p)?,
        c"deliveryEvidenceJournal",
        &[fields(
            p,
            &[
                ("store", store),
                ("facts", facts),
                ("now", now_fn),
                ("onPublished", on_pub),
                (
                    "digest",
                    function(p, "digest", 1, 1, |p, a| {
                        let h = call(
                            require(p, "node:crypto")?,
                            c"createHash",
                            &[text(p, "sha256")?],
                        )?;
                        let u = call(h, c"update", &[a[0]])?;
                        call(u, c"digest", &[text(p, "hex")?])
                    })?,
                ),
                (
                    "notify",
                    function(p, "notify", 2, 2, |p, a| {
                        let nctx = fields(p, &[("cb", a[0]), ("info", a[1])])?;
                        let job = then(resolved(undef(p)?)?, nctx, |n, _| {
                            n.get(c"cb")?.call_plain(&[n.get(c"info")?])
                        })?;
                        recover(job, p, |p, _| undef(p))
                    })?,
                ),
            ],
        )?],
    )?;

    let ctx = state(
        p,
        &[
            ("journal", journal),
            ("capture", capture),
            ("observeCodeRevision", observe_code_rev),
            ("defaultRepoActor", default_repo_actor),
        ],
    )?;

    let finalize = function(ctx, "finalize", 2, 3, |ctx, a| {
        let fctx = state(
            ctx,
            &[
                ("ctx", ctx),
                ("turnId", a[0]),
                ("result", a[1]),
                ("obs", if a[2].undefined()? { null(ctx)? } else { a[2] }),
            ],
        )?;
        async_result(fctx, || {
            let ctx = fctx.get(c"ctx")?;
            let journal = ctx.get(c"journal")?;
            let plan = call(
                journal,
                c"finalizePlan",
                &[fctx.get(c"turnId")?, fctx.get(c"result")?],
            )?;
            if call(
                ctx.global()?.get(c"Object")?,
                c"hasOwn",
                &[plan, text(ctx, "value")?],
            )?
            .truthy()?
                || call(
                    ctx.global()?.get(c"Reflect")?,
                    c"has",
                    &[plan, text(ctx, "value")?],
                )?
                .truthy()?
            {
                return plan.get(c"value");
            }
            let obs = fctx.get(c"obs")?;
            if obs.truthy()? {
                return call(
                    journal,
                    c"finalize",
                    &[
                        fctx.get(c"turnId")?,
                        fctx.get(c"result")?,
                        obs.get(c"code")?,
                        obs.get(c"error")?,
                    ],
                );
            }
            let cap_job = async_result(ctx, || {
                ctx.get(c"capture")?.call_plain(&[plan.get(c"path")?])
            })?;
            let wrapped = call(
                cap_job,
                c"then",
                &[
                    function(fctx, "", 1, 1, |f, a| {
                        let j = f.get(c"ctx")?.get(c"journal")?;
                        call(
                            j,
                            c"finalize",
                            &[f.get(c"turnId")?, f.get(c"result")?, a[0], null(f)?],
                        )
                    })?,
                    function(fctx, "", 1, 1, |f, a| {
                        let j = f.get(c"ctx")?.get(c"journal")?;
                        let err = call(j, c"observationError", &[a[0]])?;
                        call(
                            j,
                            c"finalize",
                            &[f.get(c"turnId")?, f.get(c"result")?, null(f)?, err],
                        )
                    })?,
                ],
            )?;
            Ok(wrapped)
        })
    })?;

    let hooks = function(ctx, "hooks", 1, 1, |ctx, a| {
        let hctx = state(ctx, &[("ctx", ctx), ("sessionId", a[0])])?;
        let prepared = function(hctx, "prepared", 2, 2, |h, a| {
            let pctx = state(h, &[("h", h), ("input", a[0]), ("execGit", a[1])])?;
            async_result(pctx, || {
                let obs = recover(
                    async_result(pctx, || {
                        pctx.get(c"h")?
                            .get(c"ctx")?
                            .get(c"observeCodeRevision")?
                            .call_plain(&[
                                pctx.get(c"input")?.get(c"worktreePath")?,
                                pctx.get(c"execGit")?,
                            ])
                    })?,
                    pctx,
                    |p, _| null(p),
                )?;
                then(obs, pctx, |p, a| {
                    let h = p.get(c"h")?;
                    call(
                        h.get(c"ctx")?.get(c"journal")?,
                        c"prepared",
                        &[h.get(c"sessionId")?, p.get(c"input")?, a[0]],
                    )?;
                    undef(p)
                })
            })
        })?;
        let published = function(hctx, "published", 2, 2, |h, a| {
            let pctx = state(h, &[("h", h), ("operationId", a[0]), ("execGit", a[1])])?;
            async_result(pctx, || {
                let h = pctx.get(c"h")?;
                let j = h.get(c"ctx")?.get(c"journal")?;
                let entry = call(j, c"journal", &[pctx.get(c"operationId")?])?;
                pctx.set(c"entry", entry)?;
                let args = array(h)?;
                call(
                    args,
                    c"push",
                    &[text(h, "rev-parse")?, entry.get(c"baseRef")?],
                )?;
                let head_job = pctx
                    .get(c"execGit")?
                    .call_plain(&[entry.get(c"dirPath")?, args])?;
                let checked = then(head_job, pctx, |p, a| {
                    let h = p.get(c"h")?;
                    let entry = p.get(c"entry")?;
                    call(
                        h.get(c"ctx")?.get(c"journal")?,
                        c"checkHead",
                        &[a[0], entry.get(c"integrationHead")?],
                    )?;
                    h.get(c"ctx")?
                        .get(c"observeCodeRevision")?
                        .call_plain(&[entry.get(c"dirPath")?, p.get(c"execGit")?])
                })?;
                then(checked, pctx, |p, a| {
                    let h = p.get(c"h")?;
                    call(
                        h.get(c"ctx")?.get(c"journal")?,
                        c"published",
                        &[
                            h.get(c"sessionId")?,
                            p.get(c"operationId")?,
                            p.get(c"entry")?,
                            a[0],
                        ],
                    )
                })
            })
        })?;
        fields(ctx, &[("prepared", prepared), ("published", published)])
    })?;
    ctx.set(c"hooks", hooks)?;

    let recover_fn = function(ctx, "recover", 1, 1, |ctx, a| {
        let rctx = state(
            ctx,
            &[("ctx", ctx), ("sessionId", a[0]), ("outcomes", array(ctx)?)],
        )?;
        async_result(rctx, || {
            let ctx = rctx.get(c"ctx")?;
            let entries = call(ctx.get(c"journal")?, c"pending", &[rctx.get(c"sessionId")?])?;
            let mut chain = resolved(undef(ctx)?)?;
            entries.for_each(|entry| {
                let ectx = state(ctx, &[("rctx", rctx), ("entry", entry)])?;
                chain = then(chain, ectx, |e, _| {
                    let rctx = e.get(c"rctx")?;
                    let ctx = rctx.get(c"ctx")?;
                    let entry = e.get(c"entry")?;
                    let run_cb = function(e, "", 1, 1, |e, a| {
                        let rctx = e.get(c"rctx")?;
                        let ctx = rctx.get(c"ctx")?;
                        let entry = e.get(c"entry")?;
                        let h = ctx.get(c"hooks")?.call_plain(&[rctx.get(c"sessionId")?])?;
                        let job =
                            call(h, c"published", &[entry.get(c"id")?, a[0].get(c"execGit")?])?;
                        recover(job, e, |e, _| {
                            fields(
                                e,
                                &[
                                    ("operationId", e.get(c"entry")?.get(c"id")?),
                                    ("state", text(e, "unverified")?),
                                ],
                            )
                        })
                    })?;
                    let ran = call(
                        ctx.get(c"defaultRepoActor")?,
                        c"run",
                        &[
                            entry.get(c"dirPath")?,
                            text(ctx, "integration-reconcile")?,
                            run_cb,
                        ],
                    )?;
                    then(ran, rctx, |r, a| {
                        call(r.get(c"outcomes")?, c"push", &[a[0]])?;
                        undef(r)
                    })
                })?;
                Ok(())
            })?;
            then(chain, rctx, |r, _| r.get(c"outcomes"))
        })
    })?;

    let verify_baseline = function(ctx, "verifyBaseline", 2, 2, |ctx, a| {
        let vctx = state(ctx, &[("ctx", ctx), ("integration", a[0]), ("cwd", a[1])])?;
        async_result(vctx, || {
            if !vctx.get(c"integration")?.truthy()? {
                return null(vctx);
            }
            let run_cb = function(vctx, "", 1, 1, |v, a| {
                let eg = a[0].get(c"execGit")?;
                let s = state(v, &[("v", v), ("execGit", eg)])?;
                async_result(s, || {
                    let v = s.get(c"v")?;
                    let cwd = v.get(c"cwd")?;
                    let a1 = array(v)?;
                    call(
                        a1,
                        c"push",
                        &[
                            text(v, "rev-parse")?,
                            v.get(c"integration")?.get(c"baseRef")?,
                        ],
                    )?;
                    let head_job = s.get(c"execGit")?.call_plain(&[cwd, a1])?;
                    let dir_job = then(head_job, s, |s, a| {
                        s.set(c"head", a[0])?;
                        let v = s.get(c"v")?;
                        s.get(c"execGit")?.call_plain(&[
                            v.get(c"cwd")?,
                            strings(v, &["rev-parse", "--git-common-dir"])?,
                        ])
                    })?;
                    then(dir_job, s, |s, a| {
                        let v = s.get(c"v")?;
                        let resolved_dir = call(
                            require(v, "node:path")?,
                            c"resolve",
                            &[v.get(c"cwd")?, a[0]],
                        )?;
                        let common =
                            call(require(v, "node:fs")?, c"realpathSync", &[resolved_dir])?;
                        call(
                            v.get(c"ctx")?.get(c"journal")?,
                            c"baseline",
                            &[v.get(c"integration")?, s.get(c"head")?, common],
                        )
                    })
                })
            })?;
            call(
                vctx.get(c"ctx")?.get(c"defaultRepoActor")?,
                c"run",
                &[
                    vctx.get(c"cwd")?,
                    text(vctx, "integration-baseline")?,
                    run_cb,
                ],
            )
        })
    })?;

    fields(
        p,
        &[
            ("begin", journal.get(c"begin")?),
            ("attempt", journal.get(c"attempt")?),
            ("finalize", finalize),
            ("hooks", hooks),
            ("recover", recover_fn),
            ("summary", journal.get(c"summary")?),
            ("verifyBaseline", verify_baseline),
            ("recordWriterBarrier", journal.get(c"recordWriterBarrier")?),
            (
                "recordSeparationApplication",
                journal.get(c"recordSeparationApplication")?,
            ),
            ("deliveryFinalized", journal.get(c"deliveryFinalized")?),
        ],
    )
}

fn create_writer_escalation<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let opts = default_object(a[0])?;
    let sp = binding(p)?.get(c"serverProcesses")?;
    let table = with_default(opts.get(c"table")?, sp.get(c"processTable")?)?;
    let log = with_default(opts.get(c"log")?, function(p, "", 0, 0, no_op)?)?;
    let term_grace = with_default(opts.get(c"termGraceMs")?, num(p, 1500.0)?)?;
    let kill_grace = with_default(opts.get(c"killGraceMs")?, num(p, 1500.0)?)?;
    let sig_in = opts.get(c"signal")?;
    let send_ctx = state(p, &[("log", log)])?;
    let default_send = function(send_ctx, "send", 2, 2, |sc, a| {
        let record = a[0];
        let name = a[1];
        let res = call(process(sc)?, c"kill", &[record.get(c"pid")?, name]);
        match res {
            Ok(_) => flag(sc, true),
            Err(err) => {
                if let Some(ex) = sc.exception_value()? {
                    let code = ex.get(c"code")?;
                    if code.is_string("ESRCH")? {
                        return flag(sc, false);
                    }
                    if !code.is_string("EPERM")? {
                        return Err(ex.throw_error());
                    }
                    sc.get(c"log")?.call_plain(&[
                        text(sc, "writer_signal_denied")?,
                        fields(
                            sc,
                            &[
                                ("pid", record.get(c"pid")?),
                                ("signal", name),
                                ("code", code),
                            ],
                        )?,
                    ])?;
                    return flag(sc, false);
                }
                Err(err)
            }
        }
    })?;
    let signal = if sig_in.truthy()? {
        sig_in
    } else {
        default_send
    };
    call(
        native(p)?,
        c"writerEscalation",
        &[fields(
            p,
            &[
                ("pid", process(p)?.get(c"pid")?),
                ("sameProcess", sp.get(c"sameProcess")?),
                ("protectedAncestors", sp.get(c"protectedAncestors")?),
                ("descendants", sp.get(c"descendants")?),
                ("table", table),
                ("log", log),
                ("termGraceMs", term_grace),
                ("killGraceMs", kill_grace),
                ("signal", signal),
                (
                    "add",
                    function(p, "add", 2, 2, |_, a| numeric_left_add(a[0], a[1]))?,
                ),
            ],
        )?],
    )
}

fn create_machine_runtime<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let options = a[0];
    let st = state(p, &[("options", options), ("owner", undef(p)?)])?;

    let current = function(st, "current", 0, 0, |st, _| {
        if !st.get(c"owner")?.truthy()? {
            let found = st.catch(|| {
                let get_native = ports(st)?.get(c"getNative")?;
                let n = get_native.call_plain(&[])?;
                call(
                    n,
                    c"machineRuntimeOwner",
                    &[st.get(c"options")?, get_native],
                )
            })?;
            if let Some(owner) = found {
                st.set(c"owner", owner)?;
            }
        }
        st.get(c"owner")
    })?;
    st.set(c"current", current)?;

    let unavailable = function(st, "unavailable", 0, 0, |st, _| {
        fields(
            st,
            &[
                ("status", num(st, 503.0)?),
                (
                    "data",
                    fields(
                        st,
                        &[
                            ("code", text(st, "machine_native_unavailable")?),
                            (
                                "error",
                                text(st, "多电脑组件尚未就绪，请更新后手动重启服务")?,
                            ),
                        ],
                    )?,
                ),
            ],
        )
    })?;
    st.set(c"unavailable", unavailable)?;

    let close_revoked = function(st, "closeRevoked", 0, 0, |st, _| {
        let rt = st.get(c"current")?.call_plain(&[])?;
        if rt.truthy()? {
            return call(rt, c"closeRevoked", &[]);
        }
        let wss = optional_call(st.get(c"options")?, c"getWss", &[])?;
        let clients = if wss.nullish()? {
            undef(st)?
        } else {
            wss.get(c"clients")?
        };
        if clients.truthy()? {
            let arr = call(st.global()?.get(c"Array")?, c"from", &[clients])?;
            arr.for_each(|ws| {
                if ws.get(c"_machineGrantId")?.truthy()? {
                    call(
                        ws,
                        c"close",
                        &[num(st, 4003.0)?, text(st, "电脑授权已撤销")?],
                    )?;
                }
                Ok(())
            })?;
        }
        undef(st)
    })?;
    st.set(c"closeRevoked", close_revoked)?;

    fn make_handler<'a>(st: L<'a>, op: &'static str) -> Result<L<'a>> {
        let hctx = state(st, &[("st", st), ("op", text(st, op)?)])?;
        function(hctx, "handler", 2, 2, |h, a| {
            let rctx = state(h, &[("h", h), ("req", a[0]), ("res", a[1])])?;
            async_result(rctx, || {
                let h = rctx.get(c"h")?;
                let st = h.get(c"st")?;
                let op = h.get(c"op")?;
                let req = rctx.get(c"req")?;
                let res = rctx.get(c"res")?;
                let rt = st.get(c"current")?.call_plain(&[])?;
                if rt.truthy()? {
                    return call(rt, c"handle", &[op, req, res]);
                }
                if op.is_string("pair")? {
                    let ok = call(
                        st.get(c"options")?.get(c"authSecurity")?,
                        c"verifyAccessToken",
                        &[req.get(c"headers")?.get(c"x-access-token")?],
                    )?;
                    if !ok.truthy()? {
                        let s = call(res, c"status", &[num(st, 403.0)?])?;
                        return call(
                            s,
                            c"json",
                            &[fields(
                                st,
                                &[(
                                    "error",
                                    text(st, "目标电脑访问密码不正确，或尚未设置访问密码")?,
                                )],
                            )?],
                        );
                    }
                }
                if op.is_string("disconnect")? && !req.get(c"machineGrantId")?.truthy()? {
                    let s = call(res, c"status", &[num(st, 403.0)?])?;
                    return call(
                        s,
                        c"json",
                        &[fields(st, &[("error", text(st, "缺少电脑授权")?)])?],
                    );
                }
                if op.is_string("pair")? || op.is_string("disconnect")? || op.is_string("revoke")? {
                    st.get(c"closeRevoked")?.call_plain(&[])?;
                }
                let accept = req.get(c"headers")?.get(c"accept")?;
                let is_sse = op.is_string("proxy")?
                    && req.get(c"method")?.is_string("GET")?
                    && accept.truthy()?
                    && call(accept, c"includes", &[text(st, "text/event-stream")?])?.truthy()?;
                let body = if is_sse {
                    fields(st, &[("error", text(st, "电脑实时连接不可用")?)])?
                } else {
                    st.get(c"unavailable")?.call_plain(&[])?.get(c"data")?
                };
                let r1 = call(
                    res,
                    c"set",
                    &[text(st, "Cache-Control")?, text(st, "no-store")?],
                )?;
                let r2 = call(r1, c"status", &[num(st, 503.0)?])?;
                call(r2, c"json", &[body])
            })
        })
    }

    let mount_proxy = function(st, "mountProxy", 2, 2, |st, a| {
        let app = a[0];
        let express = a[1];
        let guard = function(st, "", 3, 3, |st, a| {
            let site = a[0].get(c"headers")?.get(c"sec-fetch-site")?;
            let lower = if site.truthy()? {
                fold_string(site)?.to_ascii_lowercase()
            } else {
                String::new()
            };
            if lower == "cross-site" {
                let s = call(a[1], c"status", &[num(st, 403.0)?])?;
                return call(
                    s,
                    c"json",
                    &[fields(
                        st,
                        &[
                            ("ok", flag(st, false)?),
                            ("code", text(st, "machine_cross_site_denied")?),
                            ("error", text(st, "不允许从其他网站访问多电脑接口")?),
                        ],
                    )?],
                );
            }
            a[2].call_plain(&[])
        })?;
        call(app, c"use", &[text(st, "/api/machines")?, guard])?;
        let raw_mw = call(
            express,
            c"raw",
            &[fields(
                st,
                &[
                    ("type", function(st, "type", 0, 0, |st, _| flag(st, true))?),
                    ("limit", text(st, "48mb")?),
                ],
            )?],
        )?;
        call(
            app,
            c"use",
            &[
                text(st, "/api/machines/:machineId/proxy")?,
                raw_mw,
                make_handler(st, "proxy")?,
            ],
        )?;
        undef(st)
    })?;

    let mount_routes = function(st, "mountRoutes", 2, 2, |st, a| {
        let app = a[0];
        let express = a[1];
        let json_mw = call(
            express,
            c"json",
            &[fields(st, &[("limit", text(st, "16kb")?)])?],
        )?;
        let routes: [(&std::ffi::CStr, &str, &'static str, bool); 10] = [
            (c"get", "", "list", true),
            (c"get", "/self", "self", true),
            (c"get", "/grants", "grants", true),
            (c"post", "/pair", "pair", true),
            (c"delete", "/connection", "disconnect", false),
            (c"delete", "/grants/:grantId", "revoke", false),
            (c"post", "", "add", true),
            (c"patch", "/:machineId", "rename", true),
            (c"delete", "/:machineId", "remove", true),
            (c"post", "/:machineId/ws-ticket", "websocket", true),
        ];
        for (method, suffix, op, with_json) in routes {
            let full = text(st, &format!("/api/machines{suffix}"))?;
            let h = make_handler(st, op)?;
            if with_json {
                call(app, method, &[full, json_mw, h])?;
            } else {
                call(app, method, &[full, h])?;
            }
        }
        undef(st)
    })?;
    st.set(c"mountProxy", mount_proxy)?;
    st.set(c"mountRoutes", mount_routes)?;

    fields(
        p,
        &[
            (
                "operate",
                function(st, "operate", 2, 2, |st, a| {
                    let octx = state(st, &[("st", st), ("op", a[0]), ("input", a[1])])?;
                    async_result(octx, || {
                        let st = octx.get(c"st")?;
                        let rt = st.get(c"current")?.call_plain(&[])?;
                        if rt.truthy()? {
                            let res =
                                call(rt, c"operate", &[octx.get(c"op")?, octx.get(c"input")?])?;
                            if !res.nullish()? {
                                return Ok(res);
                            }
                        }
                        st.get(c"unavailable")?.call_plain(&[])
                    })
                })?,
            ),
            (
                "authorize",
                function(st, "authorize", 1, 1, |st, a| {
                    let rt = st.get(c"current")?.call_plain(&[])?;
                    if rt.truthy()? {
                        let r = call(rt, c"authorize", &[a[0]])?;
                        if !r.nullish()? {
                            return Ok(r);
                        }
                    }
                    flag(st, false)
                })?,
            ),
            (
                "active",
                function(st, "active", 1, 1, |st, a| {
                    let rt = st.get(c"current")?.call_plain(&[])?;
                    if rt.truthy()? {
                        let r = call(rt, c"active", &[a[0]])?;
                        if !r.nullish()? {
                            return Ok(r);
                        }
                    }
                    flag(st, false)
                })?,
            ),
            ("closeRevoked", close_revoked),
            ("mountProxy", mount_proxy),
            ("mountRoutes", mount_routes),
            (
                "mount",
                function(st, "mount", 2, 2, |st, a| {
                    st.get(c"mountProxy")?.call_plain(&[a[0], a[1]])?;
                    st.get(c"mountRoutes")?.call_plain(&[a[0], a[1]])?;
                    undef(st)
                })?,
            ),
        ],
    )
}

fn mount_ws_connection_router<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let wss = a[0];
    let deps = a[1];
    let b = binding(p)?;
    let n = native(p)?;
    let host = {
        let h = deps.get(c"wsHost")?;
        if h.truthy()? {
            h
        } else {
            call(b.get(c"wsHost")?, c"createWsHost", &[])?
        }
    };
    let registry = p.global()?.get(c"Map")?.construct(&[])?;
    let tctx = state(p, &[("deps", deps), ("host", host), ("registry", registry)])?;
    let now_fn = function(p, "now", 0, 0, |p, _| {
        call(p.global()?.get(c"Date")?, c"now", &[])
    })?;
    let transport = fields(
        p,
        &[
            (
                "ping",
                function(p, "ping", 1, 1, |_, a| call(a[0], c"ping", &[]))?,
            ),
            (
                "terminate",
                function(p, "terminate", 1, 1, |_, a| call(a[0], c"terminate", &[]))?,
            ),
            (
                "close",
                function(p, "close", 3, 3, |_, a| call(a[0], c"close", &[a[1], a[2]]))?,
            ),
            (
                "schedule",
                function(tctx, "schedule", 2, 2, |tctx, a| {
                    let sctx = state(tctx, &[("tctx", tctx), ("id", a[0])])?;
                    let h = timer(
                        sctx,
                        |s, _| {
                            let tc = s.get(c"tctx")?;
                            let id = s.get(c"id")?;
                            let port = call(tc.get(c"registry")?, c"get", &[id])?;
                            if port.truthy()? {
                                let _ = s.catch(|| {
                                    call(tc.get(c"host")?, c"flushClient", &[id, port])
                                })?;
                            }
                            undef(s)
                        },
                        a[1],
                    )?;
                    unref(h)?;
                    Ok(h)
                })?,
            ),
            (
                "cancelSchedule",
                function(p, "cancelSchedule", 1, 1, |p, a| {
                    p.global()?.get(c"clearTimeout")?.call_plain(&[a[0]])
                })?,
            ),
            (
                "metric",
                function(tctx, "metric", 3, 3, |tctx, a| {
                    let _ = tctx.catch(|| {
                        let m = tctx.get(c"deps")?.get(c"metrics")?;
                        let key = if a[2].is_string("set")? {
                            c"set"
                        } else {
                            c"inc"
                        };
                        call(m, key, &[a[0], a[1]])
                    })?;
                    undef(tctx)
                })?,
            ),
            (
                "backpressureLog",
                function(tctx, "backpressureLog", 3, 3, |tctx, a| {
                    let _ = tctx.catch(|| {
                        let merged = fields(tctx, &[])?;
                        merged.spread_from(a[2])?;
                        merged.set(c"correlationId", a[0].get(c"_correlationId")?)?;
                        call(tctx.get(c"deps")?.get(c"logger")?, c"warn", &[a[1], merged])
                    })?;
                    undef(tctx)
                })?,
            ),
            (
                "connPort",
                function(tctx, "connPort", 1, 1, |tctx, a| {
                    call(tctx.get(c"registry")?, c"get", &[a[0]])
                })?,
            ),
            (
                "heartbeatTimeout",
                function(tctx, "heartbeatTimeout", 3, 3, |tctx, a| {
                    let _ = tctx.catch(|| {
                        let merged = fields(tctx, &[])?;
                        merged.spread_from(a[0])?;
                        merged.set(c"correlationId", a[1].get(c"_correlationId")?)?;
                        merged.set(c"missedPongs", a[2])?;
                        call(
                            tctx.get(c"deps")?.get(c"logger")?,
                            c"warn",
                            &[text(tctx, "ws_pong_timeout")?, merged],
                        )
                    })?;
                    undef(tctx)
                })?,
            ),
            ("now", now_fn),
        ],
    )?;
    call(host, c"bindPorts", &[transport])?;

    let router_ports = fields(
        p,
        &[
            ("now", now_fn),
            ("uuid", require(p, "node:crypto")?.get(c"randomUUID")?),
            ("assign", b.get(c"assignHostProperty")?),
            (
                "identify",
                function(p, "identify", 2, 2, |p, a| {
                    call(
                        p.global()?.get(c"Object")?,
                        c"defineProperty",
                        &[
                            a[0],
                            text(p, "_multiccConnId")?,
                            fields(p, &[("value", a[1]), ("configurable", flag(p, true)?)])?,
                        ],
                    )
                })?,
            ),
        ],
    )?;
    let router = fields(
        p,
        &[
            ("deps", deps),
            ("native", n),
            ("host", host),
            ("transport", transport),
            ("registry", registry),
            ("ports", router_ports),
        ],
    )?;

    let rctx = state(p, &[("router", router)])?;
    call(
        wss,
        c"on",
        &[
            text(p, "connection")?,
            function(rctx, "", 2, 2, |r, a| {
                let cctx = state(
                    r,
                    &[("router", r.get(c"router")?), ("ws", a[0]), ("req", a[1])],
                )?;
                async_result(cctx, || {
                    let router = cctx.get(c"router")?;
                    let req = cctx.get(c"req")?;
                    let url = cctx
                        .global()?
                        .get(c"URL")?
                        .construct(&[req.get(c"url")?, text(cctx, "http://localhost")?])?;
                    call(
                        router.get(c"native")?,
                        c"wsRouterConnection",
                        &[router, cctx.get(c"ws")?, req, url],
                    )
                })
            })?,
        ],
    )?;

    let ping_interval = p.global()?.get(c"setInterval")?.call_plain(&[
        function(rctx, "", 0, 0, |r, _| {
            let router = r.get(c"router")?;
            let tick_res = call(router.get(c"host")?, c"tick", &[router.get(c"transport")?]);
            if tick_res.is_err() {
                if let Some(err) = r.exception_value()? {
                    let msg = if err.truthy()? && object(err)? && err.get(c"message")?.truthy()? {
                        string(err.get(c"message")?)?
                    } else {
                        string(err)?
                    };
                    let _ = r.catch(|| {
                        call(
                            router.get(c"deps")?.get(c"logger")?,
                            c"warn",
                            &[
                                text(r, "ws_heartbeat_tick_failed")?,
                                fields(r, &[("error", msg)])?,
                            ],
                        )
                    })?;
                }
            }
            optional_call(
                router.get(c"deps")?.get(c"workspaceRuntime")?,
                c"tickHeartbeat",
                &[],
            )?;
            undef(r)
        })?,
        num(p, 30_000.0)?,
    ])?;

    let bridge = call(
        b.get(c"gatewayChild")?,
        c"startChatBridge",
        &[fields(
            p,
            &[("wss", wss), ("logger", deps.get(c"logger")?)],
        )?],
    )?;
    let close_ctx = state(
        p,
        &[
            ("bridge", bridge),
            ("interval", ping_interval),
            ("host", host),
            ("transport", transport),
            ("registry", registry),
        ],
    )?;
    call(
        wss,
        c"on",
        &[
            text(p, "close")?,
            function(close_ctx, "", 0, 0, |c, _| {
                let br = c.get(c"bridge")?;
                if br.truthy()? {
                    call(br, c"stop", &[])?;
                }
                c.global()?
                    .get(c"clearInterval")?
                    .call_plain(&[c.get(c"interval")?])?;
                let _ = c.catch(|| call(c.get(c"host")?, c"close", &[c.get(c"transport")?]))?;
                call(c.get(c"registry")?, c"clear", &[])?;
                undef(c)
            })?,
        ],
    )?;

    fields(p, &[("wsPingInterval", ping_interval)])
}

fn create_log_housekeeping<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let deps = default_object(a[0])?;
    let logs_dir = deps.get(c"logsDir")?;
    if !logs_dir.truthy()? || logs_dir.kind()? != sys::ValueType::napi_string {
        return Err(p.type_error("[log-housekeeping] logsDir is required"));
    }
    let now_fn = {
        let f = deps.get(c"now")?;
        if callable(f)? {
            f
        } else {
            p.global()?.get(c"Date")?.get(c"now")?
        }
    };
    let logger = {
        let l = deps.get(c"logger")?;
        if l.truthy()? {
            l
        } else {
            p.global()?.get(c"console")?
        }
    };
    let n = native(p)?;
    let num_ctor = p.global()?.get(c"Number")?;
    let retain_in = num_ctor.call_plain(&[deps.get(c"retainDays")?])?;
    let tail_in = num_ctor.call_plain(&[deps.get(c"keepTailBytes")?])?;
    let pair = call(n, c"logHousekeepingOptions", &[retain_in, tail_in])?;
    let retain = pair.element(0)?;
    let tail = pair.element(1)?;
    let active_in = deps.get(c"activeFiles")?;
    let active_src = if active_in.truthy()? {
        active_in
    } else {
        p.get(c"defaultActive")?
    };
    let active_files = p.global()?.get(c"Set")?.construct(&[active_src])?;

    let ctx = state(
        p,
        &[
            ("logsDir", logs_dir),
            ("now", now_fn),
            ("logger", logger),
            ("retain", retain),
            ("tail", tail),
            ("activeFiles", active_files),
        ],
    )?;
    let run_once = function(ctx, "runOnce", 0, 0, |ctx, _| {
        async_result(ctx, || {
            let at = ctx.get(c"now")?.call_plain(&[])?;
            let at_num = ctx.global()?.get(c"Number")?.call_plain(&[at])?;
            let active_arr = call(
                ctx.global()?.get(c"Array")?,
                c"from",
                &[ctx.get(c"activeFiles")?],
            )?;
            let filtered = array(ctx)?;
            active_arr.for_each(|v| {
                if v.kind()? == sys::ValueType::napi_string {
                    call(filtered, c"push", &[v])?;
                }
                Ok(())
            })?;
            let swept = call(
                native(ctx)?,
                c"logHousekeepingSweep",
                &[
                    ctx.get(c"logsDir")?,
                    ctx.get(c"retain")?,
                    ctx.get(c"tail")?,
                    at_num,
                    filtered,
                ],
            )?;
            then(swept, ctx, |ctx, a| {
                let result = json_call(ctx, c"parse", a[0])?;
                let err_obj = result.get(c"error")?;
                if err_obj.truthy()? {
                    let err = ctx
                        .global()?
                        .get(c"Error")?
                        .construct(&[err_obj.get(c"message")?])?;
                    let keys = call(ctx.global()?.get(c"Object")?, c"keys", &[err_obj])?;
                    keys.for_each(|k| {
                        if !k.is_string("message")? {
                            err.set_key(k, err_obj.get_key(k)?)?;
                        }
                        Ok(())
                    })?;
                    return Err(err.throw_error());
                }
                let info = result.get(c"info")?;
                let summary = result.get(c"summary")?;
                if info.truthy()? {
                    info.set(c"truncated", summary.get(c"truncated")?)?;
                    if !call(
                        ctx.global()?.get(c"Object")?,
                        c"hasOwn",
                        &[info, text(ctx, "errors")?],
                    )?
                    .truthy()?
                    {
                        info.set(c"errors", undef(ctx)?)?;
                    }
                    optional_call(
                        ctx.get(c"logger")?,
                        c"info",
                        &[text(ctx, "log_housekeeping")?, info],
                    )?;
                }
                Ok(summary)
            })
        })
    })?;
    let out = fields(
        p,
        &[("runOnce", run_once), ("ACTIVE_LOG_FILES", active_files)],
    )?;
    call(p.global()?.get(c"Object")?, c"freeze", &[out])
}

fn bg_make_ports<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let deps = a[0];
    let owner = a[1];
    let arm = a[2];
    let fetch_out = {
        let f = deps.get(c"fetchTaskOutput")?;
        if callable(f)? {
            f
        } else {
            flag(p, false)?
        }
    };
    let stop_task = {
        let f = deps.get(c"stopTask")?;
        if callable(f)? {
            f
        } else {
            flag(p, false)?
        }
    };
    let logger = {
        let l = deps.get(c"logger")?;
        if l.truthy()? {
            l
        } else {
            fields(p, &[])?
        }
    };
    let redact = binding(p)?
        .get(c"observability")?
        .get(c"redactProviderRouteCapability")?;
    let ctx = state(
        p,
        &[
            ("deps", deps),
            ("owner", owner),
            ("arm", arm),
            ("fetchTaskOutput", fetch_out),
            ("stopTaskById", stop_task),
            ("logger", logger),
            ("redact", redact),
        ],
    )?;

    let log_fn = function(ctx, "log", 3, 3, |ctx, a| {
        let logger = ctx.get(c"logger")?;
        if !logger.truthy()? {
            return undef(ctx);
        }
        let sink = logger.get_key(a[0])?;
        if !callable(sink)? {
            return undef(ctx);
        }
        let err = a[2];
        let mut suffix = String::new();
        if err.truthy()? {
            let raw_code = err.optional(c"code")?;
            if raw_code.truthy()? {
                let s = fold_string(raw_code)?;
                if !s.is_empty()
                    && s.len() <= 64
                    && s.bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
                {
                    suffix = format!(" [{s}]");
                }
            }
        }
        let full = cat(ctx, &[a[1], text(ctx, &suffix)?])?;
        let _ = ctx.catch(|| sink.call(logger, &[full]))?;
        undef(ctx)
    })?;
    ctx.set(c"log", log_fn)?;

    let observe = function(ctx, "observe", 2, 2, |ctx, a| {
        let lctx = fields(ctx, &[("log", ctx.get(c"log")?), ("label", a[1])])?;
        let res = ctx.get(c"deps")?.get(c"observeTask")?.call_plain(&[a[0]]);
        match res {
            Ok(v) => {
                let _ = recover(resolved(v)?, lctx, |l, a| {
                    let msg = cat(l, &[l.get(c"label")?, text(l, " failed")?])?;
                    l.get(c"log")?.call_plain(&[text(l, "warn")?, msg, a[0]])
                })?;
            }
            Err(_) => {
                if let Some(ex) = ctx.exception_value()? {
                    let msg = cat(ctx, &[a[1], text(ctx, " failed")?])?;
                    ctx.get(c"log")?
                        .call_plain(&[text(ctx, "warn")?, msg, ex])?;
                }
            }
        }
        undef(ctx)
    })?;

    let deliver_completed = function(ctx, "deliverCompleted", 3, 3, |ctx, a| {
        let res = ctx
            .get(c"deps")?
            .get(c"deliverSystem")?
            .call_plain(&[a[0], a[1], a[2]]);
        if res.is_err() {
            if let Some(ex) = ctx.exception_value()? {
                ctx.get(c"log")?.call_plain(&[
                    text(ctx, "warn")?,
                    text(ctx, "background task completion injection failed")?,
                    ex,
                ])?;
            }
        }
        undef(ctx)
    })?;

    let request_enrich = function(ctx, "requestEnrich", 4, 4, |ctx, a| {
        let fetch_out = ctx.get(c"fetchTaskOutput")?;
        if !fetch_out.truthy()? || !a[1].truthy()? || a[3].truthy()? {
            return undef(ctx);
        }
        let ectx = state(
            ctx,
            &[
                ("ctx", ctx),
                ("sessionName", a[0]),
                ("taskId", string(a[1])?),
                ("token", a[2]),
            ],
        )?;
        let step1 = then(resolved(undef(ctx)?)?, ectx, |e, _| {
            e.get(c"ctx")?
                .get(c"fetchTaskOutput")?
                .call_plain(&[e.get(c"sessionName")?, e.get(c"taskId")?])
        })?;
        let step2 = then(step1, ectx, |e, a| {
            let res = a[0];
            let ctx = e.get(c"ctx")?;
            if !res.truthy()? || res.get(c"output")?.kind()? != sys::ValueType::napi_string {
                return undef(e);
            }
            let txt = ctx.get(c"redact")?.call_plain(&[res.get(c"output")?])?;
            if fold_string(txt)?.trim().is_empty() {
                return undef(e);
            }
            call(
                ctx.get(c"owner")?,
                c"applyControlOutput",
                &[
                    e.get(c"token")?,
                    txt,
                    flag(e, res.get(c"truncated")?.truthy()?)?,
                ],
            )?;
            ctx.get(c"arm")?.call_plain(&[])?;
            undef(e)
        })?;
        let _ = recover(step2, ctx, |c, _| undef(c))?;
        undef(ctx)
    })?;

    let request_stop_task = function(ctx, "requestStopTask", 2, 2, |ctx, a| {
        let stop = ctx.get(c"stopTaskById")?;
        if !stop.truthy()? {
            return undef(ctx);
        }
        let job = resolved(stop.call_plain(&[a[0], a[1]])?)?;
        let _ = recover(job, ctx, |c, _| undef(c))?;
        undef(ctx)
    })?;

    let ports_obj = fields(
        p,
        &[
            (
                "now",
                function(ctx, "now", 0, 0, |ctx, _| {
                    let v = ctx.get(c"deps")?.get(c"now")?.call_plain(&[])?;
                    ctx.global()?.get(c"Number")?.call_plain(&[v])
                })?,
            ),
            (
                "broadcast",
                function(ctx, "broadcast", 2, 2, |ctx, a| {
                    ctx.get(c"deps")?
                        .get(c"broadcast")?
                        .call_plain(&[a[0], a[1]])
                })?,
            ),
            ("observe", observe),
            (
                "noteBgResultInjected",
                function(ctx, "noteBgResultInjected", 1, 1, |ctx, a| {
                    ctx.get(c"deps")?
                        .get(c"noteBgResultInjected")?
                        .call_plain(&[a[0]])
                })?,
            ),
            ("deliverSystem", deliver_completed),
            (
                "logWarn",
                function(ctx, "logWarn", 2, 2, |ctx, a| {
                    ctx.get(c"log")?
                        .call_plain(&[text(ctx, "warn")?, a[0], a[1]])
                })?,
            ),
            (
                "safeText",
                binding(p)?.get(c"codexBackground")?.get(c"safeText")?,
            ),
            ("readFile", deps.get(c"readFile")?),
            (
                "redactEvent",
                function(ctx, "redactEvent", 1, 1, |ctx, a| {
                    ctx.get(c"redact")?.call_plain(&[a[0]])
                })?,
            ),
            (
                "redactText",
                function(ctx, "redactText", 1, 1, |ctx, a| {
                    ctx.get(c"redact")?.call_plain(&[a[0]])
                })?,
            ),
            (
                "tmpdir",
                function(ctx, "tmpdir", 0, 0, |ctx, _| {
                    ctx.get(c"deps")?.get(c"tmpdir")?.call_plain(&[])
                })?,
            ),
            (
                "realpath",
                function(ctx, "realpath", 1, 1, |ctx, a| {
                    ctx.get(c"deps")?.get(c"realpath")?.call_plain(&[a[0]])
                })?,
            ),
            (
                "getuid",
                function(ctx, "getuid", 0, 0, |ctx, _| {
                    ctx.get(c"deps")?.get(c"getuid")?.call_plain(&[])
                })?,
            ),
            ("requestEnrich", request_enrich),
            ("requestStopTask", request_stop_task),
        ],
    )?;
    ctx.set(c"portsObj", ports_obj)?;

    fields(
        p,
        &[
            ("ports", ports_obj),
            (
                "tick",
                function(ctx, "tick", 0, 0, |ctx, _| {
                    if call(ctx.get(c"owner")?, c"tick", &[ctx.get(c"portsObj")?]).is_err() {
                        if let Some(ex) = ctx.exception_value()? {
                            ctx.get(c"log")?.call_plain(&[
                                text(ctx, "warn")?,
                                text(ctx, "background task timer failed")?,
                                ex,
                            ])?;
                        }
                    }
                    undef(ctx)
                })?,
            ),
            (
                "schedule",
                function(ctx, "schedule", 4, 4, |ctx, a| {
                    let due = match call(a[0], c"nextDue", &[]) {
                        Ok(v) => v,
                        Err(_) => {
                            if let Some(ex) = ctx.exception_value()? {
                                ctx.get(c"log")?.call_plain(&[
                                    text(ctx, "warn")?,
                                    text(ctx, "background task timer failed")?,
                                    ex,
                                ])?;
                            }
                            return undef(ctx);
                        }
                    };
                    if !call(ctx.global()?.get(c"Number")?, c"isFinite", &[due])?.truthy()? {
                        return undef(ctx);
                    }
                    let now_val = ctx.get(c"deps")?.get(c"now")?.call_plain(&[])?.number()?;
                    let delay = (due.number()? - now_val).max(0.0);
                    let handle = ctx
                        .get(c"deps")?
                        .get(c"setTimer")?
                        .call_plain(&[a[2], num(ctx, delay)?])?;
                    a[3].call_plain(&[handle])?;
                    unref(handle)?;
                    undef(ctx)
                })?,
            ),
        ],
    )
}

pub(super) fn install<'a>(p: L<'a>, expose: L<'a>) -> Result<L<'a>> {
    let b = binding(p)?;

    expose_lazy(p, expose, "serverProcesses", |p, _| {
        call(
            native(p)?,
            c"serverProcessesApi",
            &[fields(p, &[("process", process(p)?)])?],
        )
    })?;
    expose_lazy(p, expose, "handoffEnv", |p, _| {
        call(native(p)?, c"handoffEnvApi", &[fields(p, &[])?])
    })?;
    expose_lazy(p, expose, "autoProviderRouting", |p, _| {
        let b = binding(p)?;
        let arg = fields(
            p,
            &[
                ("native", native(p)?),
                ("vault", b.get(c"secretsVault")?),
                ("secretAudit", b.get(c"secretAudit")?),
            ],
        )?;
        arg.spread_from(b.get(c"autoProviderConfig")?)?;
        arg.set(
            c"createJevClient",
            b.get(c"jevClient")?.get(c"createJevClient")?,
        )?;
        call(native(p)?, c"autoProviderRoutingHostApi", &[arg])
    })?;
    expose_lazy(p, expose, "turnLedgerOwner", |p, _| {
        let b = binding(p)?;
        let arg = fields(p, &[])?;
        arg.spread_from(call(b, c"getTurnLedgerContract", &[])?)?;
        arg.spread_from(call(b, c"getTurnState", &[])?)?;
        arg.spread_from(b.get(c"classifyVocab")?)?;
        call(native(p)?, c"turnLedgerOwnerApi", &[arg])
    })?;
    expose_lazy(p, expose, "turnHookInstaller", |p, _| {
        let script = join_path(
            p,
            &[
                ports(p)?.get(c"rootDir")?,
                text(p, "scripts")?,
                text(p, "multicc-turn-hook.js")?,
            ],
        )?;
        let arg = fields(
            p,
            &[
                ("path", require(p, "node:path")?),
                ("process", process(p)?),
                ("homedir", require(p, "node:os")?.get(c"homedir")?),
                ("spawn", require(p, "node:child_process")?.get(c"spawn")?),
                ("scriptSource", script),
            ],
        )?;
        call(native(p)?, c"turnHookInstallerApi", &[arg])
    })?;
    expose_lazy(p, expose, "taskGoal", |p, _| {
        call(
            native(p)?,
            c"taskGoalApi",
            &[binding(p)?.get(c"classifyVocab")?],
        )
    })?;
    expose_lazy(p, expose, "sessionAdminRoute", |p, _| {
        let b = binding(p)?;
        let arg = fields(
            p,
            &[
                ("GOAL_STATES", b.get(c"classifyVocab")?.get(c"GOAL_STATES")?),
                (
                    "providerSelectionDto",
                    b.get(c"autoProviderConfig")?.get(c"providerSelectionDto")?,
                ),
                (
                    "isLocal",
                    b.get(c"requestLocality")?.get(c"isLocalRequest")?,
                ),
            ],
        )?;
        call(native(p)?, c"sessionAdminRouteApi", &[arg])
    })?;
    expose_lazy(p, expose, "streamRouter", |p, _| {
        call(
            native(p)?,
            c"streamRouterApi",
            &[binding(p)?.get(c"workspaceResidency")?],
        )
    })?;
    expose_lazy(p, expose, "claudeSdkStream", |p, _| {
        let b = binding(p)?;
        let n = native(p)?;
        let arg = fields(
            p,
            &[
                ("RustClaudeLane", n.get(c"RustClaudeLane")?),
                ("randomUUID", require(p, "node:crypto")?.get(c"randomUUID")?),
                ("writerGroup", call(b, c"getWriterGroup", &[])?),
            ],
        )?;
        arg.spread_from(b.get(c"cliResultCompletion")?)?;
        arg.spread_from(b.get(c"claudeSdkRoute")?)?;
        arg.spread_from(b.get(c"claudeSdkConfig")?)?;
        arg.set(c"envDigest", b.get(c"secretsVault")?.get(c"envDigest")?)?;
        arg.spread_from(call(b, c"getMonitorAdmission", &[])?)?;
        arg.spread_from(b.get(c"backgroundHold")?)?;
        arg.spread_from(b.get(c"missingResumeRecovery")?)?;
        arg.set(
            c"bundledClaudeCodeBinary",
            b.get(c"cliCapability")?.get(c"bundledClaudeCodeBinary")?,
        )?;
        call(n, c"claudeSdkStreamApi", &[arg])
    })?;
    expose_lazy(p, expose, "codexAppStream", |p, _| {
        let b = binding(p)?;
        let n = native(p)?;
        let closer = call(
            call(b, c"getProcessCloser", &[])?,
            c"createProcessCloser",
            &[fields(
                p,
                &[
                    ("timeoutMs", num(p, 2500.0)?),
                    ("code", text(p, "CODEX_APP_STREAM_CLOSE_TIMEOUT")?),
                ],
            )?],
        )?;
        let arg = fields(
            p,
            &[
                ("spawn", require(p, "node:child_process")?.get(c"spawn")?),
                ("process", process(p)?),
                ("writerGroup", call(b, c"getWriterGroup", &[])?),
                ("closer", closer),
            ],
        )?;
        arg.spread_from(b.get(c"codexResidentRoute")?)?;
        arg.set(c"envDigest", b.get(c"secretsVault")?.get(c"envDigest")?)?;
        arg.set(c"agy", call(n, c"agyResidentProtocol", &[])?)?;
        call(n, c"codexAppStreamApi", &[arg])
    })?;
    expose_lazy(p, expose, "hostWrite", |p, _| {
        let arg = fields(
            p,
            &[
                ("addon", native(p)?),
                ("power", binding(p)?.get(c"hostPower")?),
            ],
        )?;
        call(native(p)?, c"hostWriteRoutesApi", &[arg])
    })?;

    b.set(
        c"createDeliveryEvidence",
        function(p, "createDeliveryEvidence", 1, 2, create_delivery_evidence)?,
    )?;
    b.set(
        c"createWriterEscalation",
        function(p, "createWriterEscalation", 0, 1, create_writer_escalation)?,
    )?;

    expose_lazy(p, expose, "workspaceRegistry", |p, _| {
        call(
            native(p)?,
            c"workspaceRegistryApi",
            &[fields(p, &[("crypto", require(p, "node:crypto")?)])?],
        )
    })?;
    expose_lazy(p, expose, "workspaceAdmission", |p, _| {
        let b = binding(p)?;
        let employee_paths = call(
            b.get(c"appPaths")?,
            c"createPaths",
            &[fields(
                p,
                &[(
                    "dataDir",
                    process(p)?.get(c"env")?.get(c"MULTICC_DATA_DIR")?,
                )],
            )?],
        )?;
        let tsp = b.get(c"taskShellPorts")?;
        let exec = call(
            require(p, "node:util")?,
            c"promisify",
            &[require(p, "node:child_process")?.get(c"execFile")?],
        )?;
        let arg = fields(
            p,
            &[
                ("employeesDbFile", employee_paths.get(c"employeesDbFile")?),
                ("native", native(p)?),
                ("fs", require(p, "node:fs")?),
                ("path", require(p, "node:path")?),
                ("crypto", require(p, "node:crypto")?),
                ("exec", exec),
                (
                    "createTaskShellStore",
                    tsp.get(c"store")?.get(c"createTaskShellStore")?,
                ),
                (
                    "createWorkspaceRegistry",
                    b.get(c"workspaceRegistry")?
                        .get(c"createWorkspaceRegistry")?,
                ),
                ("createDeliveryEvidence", b.get(c"createDeliveryEvidence")?),
                ("createWriterEscalation", b.get(c"createWriterEscalation")?),
                (
                    "worktreeSubdir",
                    b.get(c"gitService")?.get(c"WORKTREE_SUBDIR")?,
                ),
                (
                    "captureCodeRevision",
                    tsp.get(c"codeRevision")?.get(c"captureCodeRevision")?,
                ),
                (
                    "prepareRoleContext",
                    tsp.get(c"roles")?.get(c"prepareRoleContext")?,
                ),
                ("repoActor", b.get(c"repoActor")?.get(c"defaultRepoActor")?),
                ("getWriterGroup", b.get(c"getWriterGroup")?),
            ],
        )?;
        call(native(p)?, c"workspaceAdmissionApi", &[arg])
    })?;

    expose_lazy(p, expose, "admissionProgress", |p, _| {
        call(
            native(p)?,
            c"admissionProgress",
            &[fields(
                p,
                &[(
                    "sanitize",
                    binding(p)?
                        .get(c"apiErrorPolicy")?
                        .get(c"sanitizeMessage")?,
                )],
            )?],
        )
    })?;
    expose_lazy(p, expose, "autoRouteNotes", |p, _| {
        call(
            native(p)?,
            c"autoRouteNotes",
            &[fields(
                p,
                &[(
                    "selectionKey",
                    binding(p)?
                        .get(c"autoProviderConfig")?
                        .get(c"selectionKey")?,
                )],
            )?],
        )
    })?;
    expose_lazy(p, expose, "autoProviderRuntime", |p, _| {
        let err_cls = make_auto_provider_error(p)?;
        let b = binding(p)?;
        let catalog = call(b, c"getNativeOpenCodeCatalog", &[])?;
        let n = native(p)?;
        let arg = fields(
            p,
            &[
                ("AutoProviderError", err_cls),
                (
                    "RustAutoProviderRuntime",
                    n.get(c"RustAutoProviderRuntime")?,
                ),
                ("retryNotBefore", n.get(c"autoProviderRetryNotBefore")?),
            ],
        )?;
        arg.spread_from(b.get(c"autoProviderConfig")?)?;
        arg.set(c"nativePrefix", catalog.get(c"NATIVE_OPENCODE_PREFIX")?)?;
        arg.set(c"nativeOpenCodeId", catalog.get(c"nativeOpenCodeId")?)?;
        arg.set(
            c"syntheticNativeOpenCodeProvider",
            catalog.get(c"syntheticNativeOpenCodeProvider")?,
        )?;
        arg.set(
            c"vendorSet",
            b.get(c"nativeVendor")?.get(c"VENDOR_NATIVE_SET")?,
        )?;
        arg.set(
            c"syntheticVendorProvider",
            b.get(c"nativeVendor")?.get(c"syntheticVendorProvider")?,
        )?;
        arg.set(
            c"peekOpenCodeModels",
            b.get(c"openCodeModels")?.get(c"peekOpenCodeModels")?,
        )?;
        arg.set(
            c"staleDefault",
            b.get(c"providerLimitCache")?.get(c"STALE_MS_DEFAULT")?,
        )?;
        arg.set(
            c"limitState",
            call(b, c"getAutoProviderPolicy", &[])?.get(c"limitState")?,
        )?;
        arg.spread_from(call(b, c"getAutoProviderPricing", &[])?)?;
        arg.set(
            c"sharedPriceTable",
            function(p, "sharedPriceTable", 0, 0, |p, _| {
                call(binding(p)?.get(c"priceTable")?, c"sharedPriceTable", &[])
            })?,
        )?;
        arg.set(
            c"createRouting",
            b.get(c"autoProviderRouting")?
                .get(c"createAutoProviderRouting")?,
        )?;
        arg.set(
            c"createRoutingAdmissionPhase",
            b.get(c"admissionProgress")?
                .get(c"createRoutingAdmissionPhase")?,
        )?;
        let create_fn = call(n, c"autoProviderHost", &[arg])?;
        fields(
            p,
            &[
                ("createAutoProviderRuntime", create_fn),
                ("AutoProviderError", err_cls),
            ],
        )
    })?;

    let create_wait_injector = function(p, "createWaitInjector", 0, 0, |p, _| {
        let arg = fields(
            p,
            &[
                ("process", process(p)?),
                (
                    "prefix",
                    binding(p)?.get(c"SESSION_DELIVERY_SYSTEM_PREFIX")?,
                ),
                (
                    "add",
                    function(p, "add", 2, 2, |_, a| numeric_left_add(a[0], a[1]))?,
                ),
                (
                    "randomHex",
                    function(p, "randomHex", 1, 1, |p, a| {
                        let bytes = call(require(p, "node:crypto")?, c"randomBytes", &[a[0]])?;
                        call(bytes, c"toString", &[text(p, "hex")?])
                    })?,
                ),
            ],
        )?;
        call(native(p)?, c"waitInjectorOwner", &[arg])
    })?;
    b.set(c"createWaitInjector", create_wait_injector)?;
    expose.call_plain(&[text(p, "waitInjector")?, create_wait_injector])?;

    expose_lazy(p, expose, "chatStream", |p, _| {
        let b = binding(p)?;
        let n = native(p)?;
        let closer = call(
            call(b, c"getProcessCloser", &[])?,
            c"createProcessCloser",
            &[fields(
                p,
                &[
                    ("timeoutMs", num(p, 2500.0)?),
                    ("code", text(p, "CHAT_STREAM_CLOSE_TIMEOUT")?),
                ],
            )?],
        )?;
        let lane = call(
            n,
            c"legacyStreamOwner",
            &[fields(
                p,
                &[
                    ("spawn", require(p, "node:child_process")?.get(c"spawn")?),
                    ("process", process(p)?),
                    ("randomUUID", require(p, "node:crypto")?.get(c"randomUUID")?),
                    ("writerGroup", call(b, c"getWriterGroup", &[])?),
                    ("closer", closer),
                    (
                        "isMainResult",
                        b.get(c"cliResultCompletion")?.get(c"isMainResult")?,
                    ),
                    (
                        "isMonitorHandoffResult",
                        call(b, c"getMonitorAdmission", &[])?.get(c"isMonitorHandoffResult")?,
                    ),
                    (
                        "createMonitorControl",
                        call(b, c"getMonitorControl", &[])?.get(c"createMonitorControl")?,
                    ),
                    (
                        "createBackgroundHold",
                        b.get(c"backgroundHold")?.get(c"createBackgroundHold")?,
                    ),
                    (
                        "decideMissingResume",
                        b.get(c"missingResumeRecovery")?
                            .get(c"decideMissingResume")?,
                    ),
                    ("envDigest", b.get(c"secretsVault")?.get(c"envDigest")?),
                ],
            )?],
        )?;
        call(
            b.get(c"streamRouter")?,
            c"createStreamRouter",
            &[
                lane,
                call(b.get(c"claudeSdkStream")?, c"createSdkStream", &[])?,
                call(b.get(c"codexAppStream")?, c"createCodexAppStream", &[])?,
            ],
        )
    })?;

    expose_lazy(p, expose, "proxyBroadcast", |p, _| {
        let b = binding(p)?;
        let arg = fields(p, &[])?;
        arg.spread_from(call(b, c"getQuotaBarView", &[])?)?;
        arg.spread_from(b.get(c"claudeBarState")?)?;
        arg.set(
            c"redactProviderRouteCapability",
            b.get(c"observability")?
                .get(c"redactProviderRouteCapability")?,
        )?;
        call(native(p)?, c"proxyBroadcastApi", &[arg])
    })?;

    expose_lazy(p, expose, "directoryHost", |p, _| {
        let b = binding(p)?;
        let sym = p
            .global()?
            .get(c"Symbol")?
            .call_plain(&[text(p, "unknown")?])?;
        let arg = fields(
            p,
            &[
                ("native", native(p)?),
                ("stateStore", b.get(c"stateStore")?),
                ("path", require(p, "node:path")?),
                ("uuid", require(p, "node:crypto")?.get(c"randomUUID")?),
                (
                    "sessionId",
                    function(p, "sessionId", 1, 1, |_, a| a[0].get(c"id"))?,
                ),
                (
                    "createFsDirectoryRepository",
                    b.get(c"createFsDirectoryRepository")?,
                ),
                (
                    "isLocal",
                    b.get(c"requestLocality")?.get(c"isLocalRequest")?,
                ),
                ("quickCommitMessage", b.get(c"quickCommitMessage")?),
                ("unknown", sym),
            ],
        )?;
        call(native(p)?, c"directoryHostApi", &[arg])
    })?;

    expose_lazy(p, expose, "directories", |p, _| {
        let b = binding(p)?;
        let arg = fields(
            p,
            &[
                ("native", native(p)?),
                ("state", b.get(c"stateContainer")?),
                ("git", b.get(c"gitService")?),
                ("safety", b.get(c"pathSafety")?),
                ("path", require(p, "node:path")?),
                ("process", process(p)?),
            ],
        )?;
        call(native(p)?, c"directoryHelpersApi", &[arg])
    })?;

    expose_lazy(p, expose, "tmux", |p, _| {
        let os_mod = require(p, "node:os")?;
        let fifo_dir = join_path(
            p,
            &[call(os_mod, c"tmpdir", &[])?, text(p, "multicc-fifos")?],
        )?;
        let arg = fields(
            p,
            &[
                ("native", native(p)?),
                (
                    "mergeEnv",
                    binding(p)?
                        .get(c"proxyPolicy")?
                        .get(c"mergeLoopbackNoProxy")?,
                ),
                (
                    "homedir",
                    function(p, "homedir", 0, 0, |p, _| {
                        call(require(p, "node:os")?, c"homedir", &[])
                    })?,
                ),
                ("fifoDir", fifo_dir),
                ("joinPath", require(p, "node:path")?.get(c"join")?),
                (
                    "greater",
                    function(p, "greater", 2, 2, |p, a| {
                        flag(p, a[0].number()? > a[1].number()?)
                    })?,
                ),
                (
                    "commandError",
                    function(p, "commandError", 1, 1, |p, a| {
                        let r = a[0];
                        let err = p
                            .global()?
                            .get(c"Error")?
                            .construct(&[r.get(c"message")?])?;
                        let code = {
                            let c = r.get(c"code")?;
                            if !c.nullish()? {
                                c
                            } else {
                                let s = r.get(c"status")?;
                                if !s.nullish()? {
                                    s
                                } else {
                                    null(p)?
                                }
                            }
                        };
                        let sig = {
                            let s = r.get(c"signal")?;
                            if !s.nullish()? {
                                s
                            } else {
                                null(p)?
                            }
                        };
                        err.set(c"code", code)?;
                        err.set(c"signal", sig)?;
                        err.set(c"killed", r.get(c"killed")?)?;
                        err.set(c"path", r.get(c"path")?)?;
                        err.set(c"spawnargs", r.get(c"spawnargs")?)?;
                        err.set(c"stdout", r.get(c"stdout")?)?;
                        err.set(c"stderr", r.get(c"stderr")?)?;
                        Ok(err)
                    })?,
                ),
                (
                    "openSocket",
                    function(p, "openSocket", 1, 1, |p, a| {
                        let octx = state(p, &[("fifoPath", a[0])])?;
                        let fd_job = promise(octx, |o, cb| {
                            callbacks(o, cb)?;
                            let fs = require(o, "node:fs")?;
                            let constants = fs.get(c"constants")?;
                            let flags = (constants.get(c"O_RDWR")?.number()? as i64)
                                | (constants.get(c"O_NONBLOCK")?.number()? as i64);
                            let on_open = function(o, "", 2, 2, |o, a| {
                                if a[0].truthy()? {
                                    o.get(c"reject")?.call_plain(&[a[0]])
                                } else {
                                    o.get(c"resolve")?.call_plain(&[a[1]])
                                }
                            })?;
                            call(
                                fs,
                                c"open",
                                &[o.get(c"fifoPath")?, num(o, flags as f64)?, on_open],
                            )?;
                            undef(o)
                        })?;
                        then(fd_job, octx, |o, a| {
                            let fd = a[0];
                            let sock_ctor = require(o, "node:net")?.get(c"Socket")?;
                            let opts = fields(
                                o,
                                &[
                                    ("fd", fd),
                                    ("readable", flag(o, true)?),
                                    ("writable", flag(o, false)?),
                                ],
                            )?;
                            match sock_ctor.construct(&[opts]) {
                                Ok(stream) => fields(
                                    o,
                                    &[("stream", stream), ("fifoPath", o.get(c"fifoPath")?)],
                                ),
                                Err(err) => {
                                    let ex = o.exception_value()?;
                                    let _ = call(
                                        require(o, "node:fs")?,
                                        c"close",
                                        &[fd, function(o, "", 0, 0, no_op)?],
                                    );
                                    if let Some(e) = ex {
                                        Err(e.throw_error())
                                    } else {
                                        Err(err)
                                    }
                                }
                            }
                        })
                    })?,
                ),
            ],
        )?;
        call(native(p)?, c"tmuxRuntimeApi", &[arg])
    })?;

    expose_lazy(p, expose, "machines", |p, _| {
        fields(
            p,
            &[(
                "createMachineRuntime",
                function(p, "createMachineRuntime", 1, 1, create_machine_runtime)?,
            )],
        )
    })?;

    expose_lazy(p, expose, "turnLedgerRuntime", |p, _| {
        let b = binding(p)?;
        let arg = fields(
            p,
            &[
                ("native", native(p)?),
                (
                    "createLedger",
                    b.get(c"turnLedgerOwner")?.get(c"createTurnLedger")?,
                ),
                (
                    "createInstaller",
                    b.get(c"turnHookInstaller")?.get(c"createHookInstaller")?,
                ),
                (
                    "normalize",
                    call(b, c"getTurnLedgerContract", &[])?.get(c"normalizeEnvelope")?,
                ),
                (
                    "supportsEffort",
                    b.get(c"cliCapability")?.get(c"supportsEffort")?,
                ),
                (
                    "now",
                    function(p, "now", 0, 0, |p, _| {
                        call(p.global()?.get(c"Date")?, c"now", &[])
                    })?,
                ),
                ("node", process(p)?.get(c"execPath")?),
                (
                    "increment",
                    function(p, "increment", 1, 1, |p, a| num(p, a[0].number()? + 1.0))?,
                ),
                (
                    "codexHome",
                    function(p, "codexHome", 0, 0, |p, _| {
                        let ch = process(p)?.get(c"env")?.get(c"CODEX_HOME")?;
                        if ch.truthy()? {
                            return Ok(ch);
                        }
                        let home = call(require(p, "node:os")?, c"homedir", &[])?;
                        join_path(p, &[home, text(p, ".codex")?])
                    })?,
                ),
                (
                    "watch",
                    function(p, "watch", 3, 3, |p, a| {
                        let wctx = state(
                            p,
                            &[
                                ("sweep", a[2]),
                                ("debounce", undef(p)?),
                                ("watcher", undef(p)?),
                            ],
                        )?;
                        let _ = wctx.catch(|| {
                            let fs = require(wctx, "node:fs")?;
                            let cb = function(wctx, "", 0, 0, |w, _| {
                                if w.get(c"debounce")?.truthy()? {
                                    return undef(w);
                                }
                                let d = timer(
                                    w,
                                    |w, _| {
                                        w.set(c"debounce", null(w)?)?;
                                        w.get(c"sweep")?.call_plain(&[flag(w, true)?])
                                    },
                                    num(w, 25.0)?,
                                )?;
                                unref(d)?;
                                w.set(c"debounce", d)?;
                                undef(w)
                            })?;
                            let watcher = call(
                                fs,
                                c"watch",
                                &[a[0], fields(wctx, &[("recursive", flag(wctx, true)?)])?, cb],
                            )?;
                            call(
                                watcher,
                                c"on",
                                &[text(wctx, "error")?, function(wctx, "", 0, 0, no_op)?],
                            )?;
                            unref(watcher)?;
                            wctx.set(c"watcher", watcher)?;
                            undef(wctx)
                        })?;
                        let iv = p.global()?.get(c"setInterval")?.call_plain(&[a[2], a[1]])?;
                        unref(iv)?;
                        wctx.set(c"timer", iv)?;
                        function(wctx, "", 0, 0, |w, _| {
                            let _ = w.catch(|| optional_call(w.get(c"watcher")?, c"close", &[]))?;
                            w.global()?
                                .get(c"clearInterval")?
                                .call_plain(&[w.get(c"timer")?])?;
                            clear_timer(w, c"debounce")?;
                            undef(w)
                        })
                    })?,
                ),
            ],
        )?;
        call(native(p)?, c"turnLedgerRuntimeApi", &[arg])
    })?;

    expose_lazy(p, expose, "serverCoreHost", |p, _| {
        let b = binding(p)?;
        let arg = fields(
            p,
            &[
                (
                    "isLocal",
                    b.get(c"requestLocality")?.get(c"isLocalRequest")?,
                ),
                (
                    "chatSessionsOwner",
                    b.get(c"chatSessions")?.get(c"chatSessionsOwner")?,
                ),
                (
                    "uptime",
                    function(p, "uptime", 0, 0, |p, _| call(process(p)?, c"uptime", &[]))?,
                ),
                (
                    "add",
                    function(p, "add", 2, 2, |_, a| numeric_left_add(a[0], a[1]))?,
                ),
            ],
        )?;
        call(native(p)?, c"serverCoreHostApi", &[arg])
    })?;

    expose_lazy(p, expose, "wsConnectionRouter", |p, _| {
        fields(
            p,
            &[(
                "mountWsConnectionRouter",
                function(
                    p,
                    "mountWsConnectionRouter",
                    2,
                    2,
                    mount_ws_connection_router,
                )?,
            )],
        )
    })?;

    expose_lazy(p, expose, "fleetSharing", |p, _| {
        let err_cls = make_fleet_sharing_error(p)?;
        let arg = fields(
            p,
            &[
                ("native", native(p)?),
                ("FleetSharingError", err_cls),
                (
                    "connect",
                    binding(p)?
                        .get(c"gatewayChild")?
                        .get(c"connectWorkspaceControl")?,
                ),
            ],
        )?;
        call(native(p)?, c"workspaceSharingHostApi", &[arg])
    })?;

    expose_lazy(p, expose, "sessionAdmin", |p, _| {
        let b = binding(p)?;
        let sq = b.get(c"sessionQueries")?;
        let arg = fields(p, &[])?;
        arg.spread_from(b.get(c"sessionAdminRoute")?)?;
        arg.spread_from(b.get(c"taskGoal")?)?;
        arg.set(
            c"createSessionQueryService",
            sq.get(c"query")?.get(c"createSessionQueryService")?,
        )?;
        arg.set(
            c"createWorkspaceService",
            sq.get(c"workspace")?.get(c"createWorkspaceService")?,
        )?;
        arg.set(
            c"classifyDisplay",
            b.get(c"classifyVocab")?.get(c"classifyDisplay")?,
        )?;
        arg.set(
            c"taskShortCode",
            b.get(c"taskDomainHost")?.get(c"taskShortCode")?,
        )?;
        arg.set(c"auxVerdictStaleness", b.get(c"auxVerdictStaleness")?)?;
        arg.set(
            c"mountUnattendedRoutes",
            b.get(c"orchestrationRoutesHost")?
                .get(c"mountUnattendedRoutes")?,
        )?;
        call(native(p)?, c"sessionAdminHostApi", &[arg])
    })?;

    expose_lazy(p, expose, "dispatchTargeting", |p, _| {
        let b = binding(p)?;
        let n = native(p)?;
        let arg = fields(
            p,
            &[
                (
                    "dispatchIsTerminalGateway",
                    n.get(c"dispatchIsTerminalGateway")?,
                ),
                (
                    "sanitizePublicText",
                    call(b, c"getSessionDto", &[])?.get(c"sanitizePublicText")?,
                ),
                (
                    "labelWithCode",
                    b.get(c"taskDomainHost")?.get(c"labelWithCode")?,
                ),
                ("nameOf", b.get(c"cliCapability")?.get(c"nameOf")?),
            ],
        )?;
        call(n, c"dispatchTargetingApi", &[arg])
    })?;

    expose_lazy(p, expose, "gatewayHost", |p, _| {
        let b = binding(p)?;
        let dt = b.get(c"dispatchTargeting")?;
        let arg = fields(
            p,
            &[
                ("bus", b.get(c"eventBus")?),
                ("nameOf", b.get(c"cliCapability")?.get(c"nameOf")?),
                (
                    "sanitizeVoiceSpeech",
                    b.get(c"voiceSpeech")?.get(c"sanitizeVoiceSpeech")?,
                ),
                ("recentTasksFor", dt.get(c"recentTasksFor")?),
                ("routingStateFor", dt.get(c"routingStateFor")?),
            ],
        )?;
        call(native(p)?, c"gatewayHostApi", &[arg])
    })?;

    let active_files = call(
        p.global()?.get(c"Object")?,
        c"freeze",
        &[strings(p, &["multicc.log", "multicc-error.log"])?],
    )?;
    let log_ctx = state(p, &[("defaultActive", active_files)])?;
    b.set(
        c"createLogHousekeeping",
        function(
            log_ctx,
            "createLogHousekeeping",
            0,
            1,
            create_log_housekeeping,
        )?,
    )?;
    b.set(c"LOG_HOUSEKEEPING_ACTIVE_FILES", active_files)?;
    b.set(c"LOG_HOUSEKEEPING_INTERVAL_MS", num(p, 3_600_000.0)?)?;
    b.set(c"DEFAULT_LOG_RETAIN_DAYS", num(p, 3.0)?)?;
    b.set(
        c"DEFAULT_LOG_KEEP_TAIL_BYTES",
        num(p, 5.0 * 1024.0 * 1024.0)?,
    )?;

    expose_lazy(p, expose, "workspaceRuntime", |p, _| {
        let b = binding(p)?;
        let n = native(p)?;
        let arg = fields(
            p,
            &[
                ("native", n),
                (
                    "createWsEnvelope",
                    call(b, c"getApiContract", &[])?.get(c"createWsEnvelope")?,
                ),
                (
                    "socketPorts",
                    function(p, "socketPorts", 3, 3, |p, a| {
                        let sockets = a[0];
                        let options = a[1];
                        let prepare_frame = a[2];
                        let metrics = fallback(options.get(c"metrics")?, V::Null)?;
                        let logger = fallback(options.get(c"logger")?, V::Null)?;
                        let bp = call(native(p)?, c"wsBackpressureLimits", &[])?;
                        let sctx = state(
                            p,
                            &[
                                ("sockets", sockets),
                                ("metrics", metrics),
                                ("logger", logger),
                                ("retryMs", bp.get(c"retryMs")?),
                            ],
                        )?;
                        let sp = fields(
                            p,
                            &[
                                ("prepare", prepare_frame),
                                (
                                    "sendFrame",
                                    function(sctx, "sendFrame", 3, 3, |s, a| {
                                        let fctx = fields(
                                            s,
                                            &[
                                                ("sockets", s.get(c"sockets")?),
                                                ("id", a[2]),
                                                ("sp", s.get(c"sp")?),
                                            ],
                                        )?;
                                        let cb = function(fctx, "", 1, 1, |f, a| {
                                            let err = if a[0].truthy()? { a[0] } else { null(f)? };
                                            let _ = f.catch(|| {
                                                call(
                                                    f.get(c"sockets")?,
                                                    c"backpressureResult",
                                                    &[f.get(c"id")?, err, f.get(c"sp")?],
                                                )
                                            })?;
                                            undef(f)
                                        })?;
                                        if call(a[0], c"send", &[a[1], undef(s)?, cb]).is_err() {
                                            if let Some(ex) = s.exception_value()? {
                                                let _ = s.catch(|| {
                                                    call(
                                                        s.get(c"sockets")?,
                                                        c"backpressureResult",
                                                        &[a[2], ex, s.get(c"sp")?],
                                                    )
                                                })?;
                                            }
                                        }
                                        undef(s)
                                    })?,
                                ),
                                (
                                    "schedule",
                                    function(sctx, "schedule", 1, 1, |s, a| {
                                        let tctx = fields(
                                            s,
                                            &[
                                                ("sockets", s.get(c"sockets")?),
                                                ("id", a[0]),
                                                ("sp", s.get(c"sp")?),
                                            ],
                                        )?;
                                        let h = timer(
                                            tctx,
                                            |t, _| {
                                                let _ = t.catch(|| {
                                                    call(
                                                        t.get(c"sockets")?,
                                                        c"flushClient",
                                                        &[t.get(c"id")?, t.get(c"sp")?],
                                                    )
                                                })?;
                                                undef(t)
                                            },
                                            s.get(c"retryMs")?,
                                        )?;
                                        unref(h)?;
                                        Ok(h)
                                    })?,
                                ),
                                (
                                    "cancelSchedule",
                                    function(p, "cancelSchedule", 1, 1, |p, a| {
                                        p.global()?.get(c"clearTimeout")?.call_plain(&[a[0]])
                                    })?,
                                ),
                                (
                                    "disconnect",
                                    function(p, "disconnect", 1, 1, |p, a| {
                                        if call(
                                            a[0],
                                            c"close",
                                            &[
                                                num(p, 1013.0)?,
                                                text(p, "slow client; reconnect to resync")?,
                                            ],
                                        )
                                        .is_err()
                                        {
                                            let _ = p.exception_value()?;
                                            let _ = p.catch(|| call(a[0], c"terminate", &[]))?;
                                        }
                                        undef(p)
                                    })?,
                                ),
                                (
                                    "metric",
                                    function(sctx, "metric", 3, 3, |s, a| {
                                        let m = s.get(c"metrics")?;
                                        if !m.truthy()? {
                                            return undef(s);
                                        }
                                        let key = if a[2].is_string("set")? {
                                            c"set"
                                        } else {
                                            c"inc"
                                        };
                                        call(m, key, &[a[0], a[1]])
                                    })?,
                                ),
                                (
                                    "backpressureLog",
                                    function(sctx, "backpressureLog", 4, 4, |s, a| {
                                        let l = s.get(c"logger")?;
                                        if !l.truthy()? {
                                            return undef(s);
                                        }
                                        let ba =
                                            fallback(a[0].get(c"bufferedAmount")?, V::Number(0.0))?;
                                        optional_call(
                                            l,
                                            c"warn",
                                            &[
                                                text(s, "ws_backpressure_disconnect")?,
                                                fields(
                                                    s,
                                                    &[
                                                        ("reason", a[1]),
                                                        ("queueBytes", a[2]),
                                                        ("queueMessages", a[3]),
                                                        ("bufferedAmount", ba),
                                                        (
                                                            "correlationId",
                                                            a[0].get(c"_correlationId")?,
                                                        ),
                                                    ],
                                                )?,
                                            ],
                                        )
                                    })?,
                                ),
                                (
                                    "heartbeatTimeout",
                                    function(sctx, "heartbeatTimeout", 3, 3, |s, a| {
                                        let l = s.get(c"logger")?;
                                        if !l.truthy()? {
                                            return undef(s);
                                        }
                                        let merged = fields(s, &[])?;
                                        merged.spread_from(a[0])?;
                                        merged
                                            .set(c"correlationId", a[1].get(c"_correlationId")?)?;
                                        merged.set(c"missedPongs", a[2])?;
                                        optional_call(
                                            l,
                                            c"warn",
                                            &[text(s, "ws_pong_timeout")?, merged],
                                        )
                                    })?,
                                ),
                                (
                                    "ping",
                                    function(p, "ping", 1, 1, |_, a| call(a[0], c"ping", &[]))?,
                                ),
                                (
                                    "terminate",
                                    function(p, "terminate", 1, 1, |_, a| {
                                        call(a[0], c"terminate", &[])
                                    })?,
                                ),
                                (
                                    "close",
                                    function(p, "close", 1, 1, |_, a| call(a[0], c"close", &[]))?,
                                ),
                            ],
                        )?;
                        sctx.set(c"sp", sp)?;
                        Ok(sp)
                    })?,
                ),
            ],
        )?;
        call(n, c"workspaceRuntimeApi", &[arg])
    })?;

    expose_lazy(p, expose, "backgroundTaskRuntime", |p, _| {
        let arg = fields(
            p,
            &[
                ("native", native(p)?),
                (
                    "defaultLedger",
                    function(p, "defaultLedger", 0, 0, |p, _| {
                        let paths = call(
                            binding(p)?.get(c"appPaths")?,
                            c"createPaths",
                            &[fields(
                                p,
                                &[(
                                    "dataDir",
                                    process(p)?.get(c"env")?.get(c"MULTICC_DATA_DIR")?,
                                )],
                            )?],
                        )?;
                        paths.get(c"backgroundNudgeFile")
                    })?,
                ),
                ("makePorts", function(p, "makePorts", 3, 3, bg_make_ports)?),
            ],
        )?;
        call(native(p)?, c"backgroundRuntimeApi", &[arg])
    })?;

    expose_lazy(p, expose, "turnEventJournal", |p, _| {
        let api = call(
            native(p)?,
            c"turnEventJournalApi",
            &[fields(
                p,
                &[
                    ("native", native(p)?),
                    ("fs", require(p, "node:fs")?),
                    ("path", require(p, "node:path")?),
                ],
            )?],
        )?;
        let create_fn = api.get(c"createTurnEventJournal")?;
        let jctx = state(p, &[("create", create_fn), ("shared", undef(p)?)])?;
        let shared_fn = function(jctx, "sharedTurnEventJournal", 1, 1, |j, a| {
            if !j.get(c"shared")?.truthy()? {
                let base = if a[0].truthy()? && a[0].get(c"chatHistoryDir")?.truthy()? {
                    a[0].get(c"chatHistoryDir")?
                } else {
                    let cwd = call(process(j)?, c"cwd", &[])?;
                    join_path(j, &[cwd, text(j, "chat_history")?])?
                };
                let bctx = state(j, &[("base", base)])?;
                let dir_fn = function(bctx, "dir", 0, 0, |b, _| {
                    join_path(b, &[b.get(c"base")?, text(b, "turn-events")?])
                })?;
                let inst = j
                    .get(c"create")?
                    .call_plain(&[fields(j, &[("dir", dir_fn)])?])?;
                crate::turn_event_journal::start_maintenance(
                    j,
                    native(j)?,
                    dir_fn.call_plain(&[])?,
                )?;
                j.set(c"shared", inst)?;
            }
            j.get(c"shared")
        })?;
        let out = fields(
            p,
            &[
                ("createTurnEventJournal", create_fn),
                ("sharedTurnEventJournal", shared_fn),
            ],
        )?;
        call(p.global()?.get(c"Object")?, c"freeze", &[out])
    })?;

    b.set(
        c"taskContextHost",
        fields(
            p,
            &[(
                "createTaskContextHost",
                function(p, "createTaskContextHost", 1, 1, |p, a| {
                    let b = binding(p)?;
                    let tc_ports = fields(
                        p,
                        &[
                            ("native", native(p)?),
                            ("prefix", b.get(c"SESSION_DELIVERY_SYSTEM_PREFIX")?),
                            (
                                "scope",
                                function(p, "scope", 1, 1, |p, a| {
                                    call(
                                        binding(p)?.get(c"providerAttemptRuntime")?,
                                        c"scopeHostProviderEvent",
                                        &[a[0]],
                                    )
                                })?,
                            ),
                            (
                                "tag",
                                function(p, "tag", 0, 0, |p, _| {
                                    call(
                                        binding(p)?.get(c"unattendedHost")?.get(c"kernel")?,
                                        c"tag",
                                        &[],
                                    )
                                })?,
                            ),
                            (
                                "shellPorts",
                                function(p, "shellPorts", 1, 2, |p, a| {
                                    let api = a[0];
                                    let get_shells = if a[1].undefined()? {
                                        function(p, "", 0, 0, |p, _| null(p))?
                                    } else {
                                        a[1]
                                    };
                                    let s = fields(p, &[("get", get_shells)])?;
                                    let opt_var =
                                        |api: L<'_>,
                                         name: &'static str,
                                         key: &'static std::ffi::CStr|
                                         -> Result<()> {
                                            api.define_key(
                                                text(api, name)?,
                                                function(s, name, 0, 8, move |s, a| {
                                                    let sh = s.get(c"get")?.call_plain(&[])?;
                                                    if sh.nullish()? {
                                                        return undef(s);
                                                    }
                                                    let mut end = a.len();
                                                    while end > 0 && a[end - 1].undefined()? {
                                                        end -= 1;
                                                    }
                                                    call(sh, key, &a[..end])
                                                })?,
                                            )
                                        };
                                    opt_var(api, "guardAdmission", c"guardAdmission")?;
                                    api.set(
                                        c"ownsTaskShell",
                                        function(s, "ownsTaskShell", 1, 1, |s, a| {
                                            let sh = s.get(c"get")?.call_plain(&[])?;
                                            if sh.nullish()? {
                                                undef(s)
                                            } else {
                                                call(sh, c"owns", &[a[0]])
                                            }
                                        })?,
                                    )?;
                                    api.set(
                                        c"requiresTaskShell",
                                        function(s, "requiresTaskShell", 1, 1, |s, a| {
                                            let sh = s.get(c"get")?.call_plain(&[])?;
                                            if sh.nullish()? {
                                                undef(s)
                                            } else {
                                                call(sh, c"accepts", &[a[0]])
                                            }
                                        })?,
                                    )?;
                                    api.set(
                                        c"dispatchTaskShell",
                                        function(s, "dispatchTaskShell", 0, 8, |s, a| {
                                            let sh = s.get(c"get")?.call_plain(&[])?;
                                            let mut end = a.len();
                                            while end > 0 && a[end - 1].undefined()? {
                                                end -= 1;
                                            }
                                            call(sh, c"dispatchFromSession", &a[..end])
                                        })?,
                                    )?;
                                    api.set(
                                        c"sendTaskShellInput",
                                        function(s, "sendTaskShellInput", 3, 3, |s, a| {
                                            call(
                                                s.get(c"get")?.call_plain(&[])?,
                                                c"sendClientInput",
                                                &[a[0], a[1], a[2]],
                                            )
                                        })?,
                                    )?;
                                    api.set(
                                        c"taskShellChatScope",
                                        function(s, "taskShellChatScope", 2, 2, |s, a| {
                                            call(
                                                s.get(c"get")?.call_plain(&[])?,
                                                c"chatScope",
                                                &[a[0], a[1]],
                                            )
                                        })?,
                                    )?;
                                    api.set(
                                        c"taskShellChatHistory",
                                        function(s, "taskShellChatHistory", 2, 2, |s, a| {
                                            call(
                                                s.get(c"get")?.call_plain(&[])?,
                                                c"chatHistory",
                                                &[a[0], a[1]],
                                            )
                                        })?,
                                    )?;
                                    api.set(
                                        c"clearTaskShellHistory",
                                        function(s, "clearTaskShellHistory", 4, 4, |s, a| {
                                            call(
                                                s.get(c"get")?.call_plain(&[])?,
                                                c"clearChatHistory",
                                                &[a[0], a[1], a[2], a[3]],
                                            )
                                        })?,
                                    )?;
                                    api.set(
                                        c"watchTaskShellChat",
                                        function(s, "watchTaskShellChat", 3, 3, |s, a| {
                                            call(
                                                s.get(c"get")?.call_plain(&[])?,
                                                c"watchChatHistory",
                                                &[a[0], a[1], a[2]],
                                            )
                                        })?,
                                    )?;
                                    api.set(
                                        c"taskShellContextSeed",
                                        function(s, "taskShellContextSeed", 3, 3, |s, a| {
                                            let sh = s.get(c"get")?.call_plain(&[])?;
                                            if sh.nullish()? {
                                                return Ok(a[1]);
                                            }
                                            let r = call(sh, c"contextSeed", &[a[0], a[1], a[2]])?;
                                            if r.nullish()? {
                                                Ok(a[1])
                                            } else {
                                                Ok(r)
                                            }
                                        })?,
                                    )?;
                                    api.set(
                                        c"prepareTaskContext",
                                        function(s, "prepareTaskContext", 2, 2, |s, a| {
                                            let sh = s.get(c"get")?.call_plain(&[])?;
                                            if sh.nullish()? {
                                                undef(s)
                                            } else {
                                                call(sh, c"prepareContext", &[a[0], a[1]])
                                            }
                                        })?,
                                    )?;
                                    opt_var(api, "taskContextSent", c"contextSent")?;
                                    opt_var(api, "taskContextComplete", c"contextComplete")?;
                                    api.set(
                                        c"taskShellRecentTasks",
                                        function(s, "taskShellRecentTasks", 2, 2, |s, a| {
                                            let sh = s.get(c"get")?.call_plain(&[])?;
                                            if !sh.nullish()? {
                                                let r = call(sh, c"recentTasks", &[a[0], a[1]])?;
                                                if r.truthy()? {
                                                    return Ok(r);
                                                }
                                            }
                                            array(s)
                                        })?,
                                    )?;
                                    api.set(
                                        c"taskShellContextTrace",
                                        function(s, "taskShellContextTrace", 3, 3, |s, a| {
                                            if !a[1].truthy()? {
                                                return null(s);
                                            }
                                            let sh = s.get(c"get")?.call_plain(&[])?;
                                            if !sh.nullish()? {
                                                let r =
                                                    call(sh, c"contextTrace", &[a[0], a[1], a[2]])?;
                                                if r.truthy()? {
                                                    return Ok(r);
                                                }
                                            }
                                            null(s)
                                        })?,
                                    )?;
                                    for (name, key) in [
                                        ("proposeTaskSeparation", c"proposeSeparation"),
                                        ("proposeTaskShellAttribution", c"proposeAttribution"),
                                        ("settleTaskShellAttribution", c"settleAttribution"),
                                    ] {
                                        api.define_key(
                                            text(api, name)?,
                                            function(s, name, 3, 3, move |s, a| {
                                                let sh = s.get(c"get")?.call_plain(&[])?;
                                                if !sh.nullish()? {
                                                    let r = call(sh, key, &[a[0], a[1], a[2]])?;
                                                    if r.truthy()? {
                                                        return Ok(r);
                                                    }
                                                }
                                                null(s)
                                            })?,
                                        )?;
                                    }
                                    undef(p)
                                })?,
                            ),
                        ],
                    )?;
                    let api = call(native(p)?, c"taskContextHostApi", &[tc_ports])?;
                    call(api, c"createTaskContextHost", &[a[0]])
                })?,
            )],
        )?,
    )?;

    expose_lazy(p, expose, "unattendedRuntime", |p, _| {
        let unattended = binding(p)?.get(c"unattendedHost")?;
        let uctx = state(p, &[("unattended", unattended)])?;
        let arg = fields(
            p,
            &[
                ("kernel", unattended.get(c"kernel")?),
                (
                    "connect",
                    function(uctx, "connect", 2, 2, |u, a| {
                        let d = a[0];
                        let s = a[1];
                        let is_run_active = with_default(
                            d.get(c"isRunActive")?,
                            function(u, "", 0, 0, |u, _| flag(u, false))?,
                        )?;
                        let has_queued = with_default(
                            d.get(c"hasQueuedDeliveries")?,
                            function(u, "", 0, 0, |u, _| flag(u, false))?,
                        )?;
                        let get_retry = with_default(
                            d.get(c"getRetryNotBefore")?,
                            function(u, "", 0, 0, |u, _| null(u))?,
                        )?;
                        let get_ts = with_default(
                            d.get(c"getTaskState")?,
                            function(u, "", 0, 0, |u, _| fields(u, &[]))?,
                        )?;
                        let get_sched = with_default(
                            d.get(c"getSchedulerStatus")?,
                            function(u, "", 0, 0, |u, _| null(u))?,
                        )?;
                        let list_ids = with_default(
                            d.get(c"listSessionIds")?,
                            function(d, "", 0, 0, |d, _| {
                                call(
                                    d.global()?.get(c"Array")?,
                                    c"from",
                                    &[call(d.get(c"persistedSessions")?, c"keys", &[])?],
                                )
                            })?,
                        )?;
                        let c = fields(
                            u,
                            &[
                                ("d", d),
                                ("isRunActive", is_run_active),
                                ("hasQueuedDeliveries", has_queued),
                                ("getRetryNotBefore", get_retry),
                                ("getTaskState", get_ts),
                                ("getSchedulerStatus", get_sched),
                                ("listSessionIds", list_ids),
                            ],
                        )?;
                        let withdraw = {
                            let f = d.get(c"withdrawQueued")?;
                            if callable(f)? {
                                f
                            } else {
                                null(u)?
                            }
                        };
                        let append_msg = if d.get(c"appendMessage")?.truthy()? {
                            function(c, "appendMessage", 2, 2, |c, a| {
                                c.get(c"d")?
                                    .get(c"appendMessage")?
                                    .call_plain(&[a[0], a[1]])
                            })?
                        } else {
                            null(u)?
                        };
                        let host_opts = fields(
                            u,
                            &[
                                ("getRecord", s.get(c"getRecord")?),
                                ("persistState", s.get(c"persistState")?),
                                (
                                    "getHistory",
                                    function(c, "getHistory", 1, 1, |c, a| {
                                        c.get(c"d")?.get(c"loadHistory")?.call_plain(&[a[0]])
                                    })?,
                                ),
                                ("setTaskState", d.get(c"setTaskState")?),
                                (
                                    "getPendingQuestion",
                                    function(c, "getPendingQuestion", 1, 1, |c, a| {
                                        let uis = c.get(c"d")?.get(c"userInputSignalHost")?;
                                        if callable(uis.get(c"pendingAsync")?)? {
                                            call(uis, c"pendingAsync", &[a[0]])
                                        } else {
                                            call(uis, c"pending", &[a[0]])
                                        }
                                    })?,
                                ),
                                ("getAuxQueue", d.get(c"getAuxQueue")?),
                                (
                                    "deliver",
                                    function(c, "deliver", 0, 8, |c, a| {
                                        let mut end = a.len();
                                        while end > 0 && a[end - 1].undefined()? {
                                            end -= 1;
                                        }
                                        call(
                                            c.get(c"d")?.get(c"taskContextHost")?,
                                            c"deliverSessionMessage",
                                            &a[..end],
                                        )
                                    })?,
                                ),
                                (
                                    "inject",
                                    function(c, "inject", 3, 3, |c, a| {
                                        let d = c.get(c"d")?;
                                        let di = d.get(c"deliverInjection")?;
                                        if callable(di)? {
                                            return di.call_plain(&[a[0], a[1], a[2]]);
                                        }
                                        let opts = fields(c, &[])?;
                                        if a[2].truthy()? && object(a[2])? {
                                            opts.spread_from(a[2])?;
                                        }
                                        opts.set(c"unattendedSystem", flag(c, true)?)?;
                                        call(
                                            d.get(c"waitInjector")?,
                                            c"injectSystemMsg",
                                            &[a[0], a[1], num(c, 0.0)?, opts],
                                        )
                                    })?,
                                ),
                                ("withdrawQueued", withdraw),
                                (
                                    "notify",
                                    function(c, "notify", 0, 8, |c, a| {
                                        let mut end = a.len();
                                        while end > 0 && a[end - 1].undefined()? {
                                            end -= 1;
                                        }
                                        c.get(c"d")?.get(c"triggerPush")?.call_plain(&a[..end])
                                    })?,
                                ),
                                (
                                    "broadcast",
                                    function(c, "broadcast", 0, 8, |c, a| {
                                        let mut end = a.len();
                                        while end > 0 && a[end - 1].undefined()? {
                                            end -= 1;
                                        }
                                        c.get(c"d")?.get(c"chatBroadcast")?.call_plain(&a[..end])
                                    })?,
                                ),
                                ("appendMessage", append_msg),
                                (
                                    "hasQueuedDeliveries",
                                    function(c, "hasQueuedDeliveries", 1, 1, |c, a| {
                                        c.get(c"hasQueuedDeliveries")?.call_plain(&[a[0]])
                                    })?,
                                ),
                                (
                                    "isRunActive",
                                    function(c, "isRunActive", 1, 1, |c, a| {
                                        flag(
                                            c,
                                            c.get(c"isRunActive")?
                                                .call_plain(&[a[0]])?
                                                .is_true()?,
                                        )
                                    })?,
                                ),
                                (
                                    "getRetryNotBefore",
                                    function(c, "getRetryNotBefore", 1, 1, |c, a| {
                                        c.get(c"getRetryNotBefore")?.call_plain(&[a[0]])
                                    })?,
                                ),
                                (
                                    "getTaskState",
                                    function(c, "getTaskState", 1, 1, |c, a| {
                                        c.get(c"getTaskState")?.call_plain(&[a[0]])
                                    })?,
                                ),
                                (
                                    "getSchedulerStatus",
                                    function(c, "getSchedulerStatus", 1, 1, |c, a| {
                                        c.get(c"getSchedulerStatus")?.call_plain(&[a[0]])
                                    })?,
                                ),
                                (
                                    "listSessionIds",
                                    function(c, "listSessionIds", 0, 0, |c, _| {
                                        c.get(c"listSessionIds")?.call_plain(&[])
                                    })?,
                                ),
                                (
                                    "log",
                                    function(c, "log", 1, 1, |c, a| {
                                        let l = c.get(c"d")?.get(c"logger")?;
                                        let r = if l.truthy()? && callable(l.get(c"log")?)? {
                                            call(l, c"log", &[a[0]])?
                                        } else {
                                            undef(c)?
                                        };
                                        if r.truthy()? {
                                            Ok(r)
                                        } else {
                                            call(c.global()?.get(c"console")?, c"log", &[a[0]])
                                        }
                                    })?,
                                ),
                            ],
                        )?;
                        call(u.get(c"unattended")?, c"createUnattendedHost", &[host_opts])
                    })?,
                ),
            ],
        )?;
        call(native(p)?, c"unattendedRuntimeApi", &[arg])
    })?;

    undef(p)
}
