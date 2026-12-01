//! Host callback composition around the native rollout archive/size guard.
use crate::event_push_ports::util::*;
use napi_derive::napi;

fn replay<'a>(f: L<'a>, envelope: L<'a>) -> Result<L<'a>> {
    let logger = f.get(c"logger")?;
    envelope.get(c"logs")?.for_each(|log| {
        f.catch(|| {
            logger
                .get_key(log.get(c"level")?)?
                .call(logger, &[log.get(c"name")?, log.get(c"fields")?])
        })?;
        Ok(())
    })?;
    envelope.get(c"result")?.freeze()
}
fn prepare<'a>(f: L<'a>, rec: L<'a>) -> Result<L<'a>> {
    if !rec.get(c"provider")?.truthy()? || !rec.get(c"id")?.truthy()? {
        return null(f);
    }
    let migrate = f.get(c"prepareCodexSessionHome")?;
    if callable(migrate)? {
        let m = migrate.call_plain(&[fields(
            f,
            &[
                ("logicalSessionId", rec.get(c"id")?),
                ("nativeSessionId", rec.get(c"cliSessionId")?),
            ],
        )?])?;
        let dir = m.optional(c"sessionsDir")?;
        if dir.truthy()? {
            return fields(f, &[("sessionsDir", dir)]);
        }
    }
    let home = f.get(c"codexSessionHomeFor")?;
    if callable(home)? {
        fields(
            f,
            &[("codexHome", home.call_plain(&[string(rec.get(c"id")?)?])?)],
        )
    } else {
        null(f)
    }
}
fn enforce<'a>(f: L<'a>, rec: L<'a>, opts: L<'a>) -> Result<L<'a>> {
    let cli = rec.optional(c"cli")?;
    if !(cli.is_string("codex")? || cli.is_string("codex-exp")?)
        || !rec.get(c"cliSessionId")?.truthy()?
    {
        return fields(f, &[("action", text(f, "skipped")?)])?.freeze();
    }
    let force = flag(f, default_object(opts)?.get(c"force")?.is_true()?)?;
    let prepared = match prepare(f, rec) {
        Ok(v) => v,
        Err(e) => {
            let err = caught_value(f, e)?;
            fields(
                f,
                &[
                    (
                        "errorCode",
                        string(or(err.optional(c"code")?, text(f, "")?)?)?,
                    ),
                    ("errorMessage", string(or(err.optional(c"message")?, err)?)?),
                ],
            )?
        }
    };
    replay(
        f,
        call(
            f.get(c"handle")?,
            c"enforce",
            &[
                pick(rec, &[c"cli", c"cliSessionId", c"provider", c"id"])?,
                force,
                prepared,
            ],
        )?,
    )
}
fn create<'a>(h: L<'a>, deps: L<'a>) -> Result<L<'a>> {
    let d = default_object(deps)?;
    let home = d.get(c"homeDir")?;
    let env = h.get(c"env")?;
    let opts = fields(
        h,
        &[
            (
                "homeDir",
                if home.truthy()? {
                    home
                } else {
                    h.get(c"homedir")?.call_plain(&[])?
                },
            ),
            ("codexHomesDir", or(d.get(c"codexHomesDir")?, null(h)?)?),
            (
                "codexSessionHomesDir",
                or(d.get(c"codexSessionHomesDir")?, null(h)?)?,
            ),
            (
                "maxBytes",
                with_default(
                    d.get(c"maxBytes")?,
                    env.get(c"MULTICC_CODEX_ROLLOUT_MAX_BYTES")?,
                )?,
            ),
            (
                "archiveTtlDays",
                with_default(
                    d.get(c"archiveTtlDays")?,
                    env.get(c"MULTICC_CODEX_ROLLOUT_ARCHIVE_TTL_DAYS")?,
                )?,
            ),
        ],
    )?;
    let handle = h
        .get(c"addon")?
        .get(c"RustCodexRolloutGuard")?
        .construct(&[opts])?;
    let f = pick(d, &[c"codexSessionHomeFor", c"prepareCodexSessionHome"])?;
    f.set(c"handle", handle)?;
    f.set(
        c"logger",
        or(d.get(c"logger")?, h.global()?.get(c"console")?)?,
    )?;
    let api = defaulted_methods(
        f,
        &[
            ("enforce", 1, 2, |f, a| enforce(f, a[0], a[1])),
            ("sweepExpiredArchives", 0, 1, |f, a| {
                let handle = f.get(c"handle")?;
                if handle.get(c"archiveTtlMs")?.number()? <= 0. {
                    return replay(f, call(handle, c"sweep", &[flag(f, true)?, num(f, 0.)?])?);
                }
                let opts = default_object(a[0])?;
                let ms = opts.get(c"nowMs")?;
                let now = if ms.undefined()? {
                    ms
                } else {
                    num(f, ms.explicit_number()?)?
                };
                replay(
                    f,
                    call(
                        handle,
                        c"sweep",
                        &[flag(f, opts.get(c"force")?.is_true()?)?, now],
                    )?,
                )
            }),
        ],
    )?;
    api.set(c"maxBytes", handle.get(c"maxBytes")?)?;
    api.set(c"archiveTtlMs", handle.get(c"archiveTtlMs")?)?;
    api.freeze()
}
fn for_turn(d: L<'_>) -> Result<L<'_>> {
    let rec = d.get(c"persisted")?;
    let session = d.get(c"sessionName")?;
    let logger = d.get(c"logger")?;
    let verdict = call(d.get(c"guard")?, c"enforce", &[rec])?;
    let action = verdict.get(c"action")?;
    let notify = |event| d.get(c"chatBroadcast")?.call_plain(&[session, event]);
    if action.is_string("blocked")? {
        let code = verdict.get(c"code")?;
        call(
            logger,
            c"error",
            &[
                text(d, "codex_rollout_guard_blocked")?,
                fields(d, &[("sessionId", session), ("code", code)])?,
            ],
        )?;
        notify(fields(d,&[("type",text(d,"error")?),("code",code),("error",text(d,"Codex 原生会话历史无法唯一定位；为避免恢复到错误上下文，本轮已阻止。请检查重复的 rollout 文件。")?)])?)?;
    } else if action.is_string("not_found")? {
        rec.set(c"cliSessionId", null(d)?)?;
        rec.set(c"_streamSessionId", null(d)?)?;
        d.get(c"rememberActiveCliState")?.call_plain(&[rec])?;
        d.get(c"savePersistedSessionsBestEffort")?
            .call_plain(&[text(d, "runtime.codex-history-missing")?])?;
        call(
            logger,
            c"warn",
            &[
                text(d, "codex_rollout_missing_recovered")?,
                fields(d, &[("sessionId", session)])?,
            ],
        )?;
        notify(fields(
            d,
            &[
                ("type", text(d, "system")?),
                ("subtype", text(d, "warning")?),
                (
                    "message",
                    text(
                        d,
                        "Codex 原生历史文件已缺失，已自动新建会话上下文并继续本条消息。",
                    )?,
                ),
            ],
        )?)?;
    } else if action.is_string("archived")? {
        rec.set(c"cliSessionId", null(d)?)?;
        d.get(c"savePersistedSessionsBestEffort")?.call_plain(&[])?;
        let name = text(d, "codex_rollout_archived")?;
        let files = array(d)?;
        verdict
            .get(c"archived")?
            .for_each(|file| push(files, pick(file, &[c"file", c"sizeBytes", c"archivedTo"])?))?;
        let max = verdict.get(c"maxBytes")?;
        call(
            logger,
            c"warn",
            &[
                name,
                fields(
                    d,
                    &[
                        ("sessionId", session),
                        ("archivedCliSessionId", verdict.get(c"cliSessionId")?),
                        ("maxBytes", max),
                        ("archived", files),
                    ],
                )?,
            ],
        )?;
        let mb = num(d, max.explicit_number()? / 1048576.)?;
        let fixed = s(call(mb, c"toFixed", &[num(d, 0.)?])?)?;
        d.get(c"appendEvent")?.call_plain(&[
            rec.get(c"dirId")?,
            name,
            text(
                d,
                &format!("codex rollout 超过 {fixed}MB 已归档，本轮将重建上下文"),
            )?,
            session,
        ])?;
        let rounded = s(call(d.global()?.get(c"Math")?, c"round", &[mb])?)?;
        notify(fields(d,&[("type",text(d,"system")?),("subtype",text(d,"rollout_archived")?),
            ("message",text(d,&format!("Codex 原生会话历史过大（rollout > {rounded}MB），已归档并重建上下文；旧历史文件保留在归档目录，未删除。"))?)])?)?;
    }
    Ok(verdict)
}
#[napi]
pub fn codex_rollout_host(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let api = defaulted_methods(
        p,
        &[
            ("createCodexRolloutGuard", 0, 1, |p, a| create(p, a[0])),
            ("enforceCodexRolloutForTurn", 1, 1, |_, a| for_turn(a[0])),
        ],
    )?;
    let defaults = call(p.get(c"addon")?, c"codexRolloutGuardDefaults", &[])?;
    for (key, member) in [
        (c"DEFAULT_MAX_ROLLOUT_BYTES", c"maxBytes"),
        (c"ARCHIVE_DIRNAME", c"archiveDirname"),
        (c"DEFAULT_ARCHIVE_TTL_DAYS", c"archiveTtlDays"),
    ] {
        api.set(key, defaults.get(member)?)?
    }
    Ok(api.raw())
}
