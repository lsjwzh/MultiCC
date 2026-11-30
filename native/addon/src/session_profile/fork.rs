use super::*;
use napi::{
    bindgen_prelude::{AsyncTask, ToNapiValue},
    Task,
};
use std::path::{Path, PathBuf};
// Directory traversal runs on the N-API worker pool, never on the Node thread.
pub struct CopyMemory {
    source: PathBuf,
    target: PathBuf,
}
fn copy_memory(source: &Path, target: &Path) -> std::io::Result<()> {
    if source
        .file_name()
        .is_some_and(|n| n.to_string_lossy().starts_with('.'))
    {
        return Ok(());
    }
    let metadata = std::fs::symlink_metadata(source)?;
    #[cfg(unix)]
    if let Ok(existing) = std::fs::symlink_metadata(target) {
        use std::os::unix::fs::MetadataExt;
        if metadata.dev() == existing.dev() && metadata.ino() == existing.ino() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "source and destination must not be the same file",
            ));
        }
    }
    if metadata.is_dir() {
        let existed = target.exists();
        std::fs::create_dir_all(target)?;
        for entry in std::fs::read_dir(source)? {
            let entry = entry?;
            copy_memory(&entry.path(), &target.join(entry.file_name()))?;
        }
        if !existed {
            std::fs::set_permissions(target, metadata.permissions())?;
        }
    } else if metadata.file_type().is_symlink() {
        let link = std::fs::read_link(source)?;
        let link = if link.is_absolute() {
            link
        } else {
            source.parent().unwrap_or(Path::new(".")).join(link)
        };
        if let Ok(meta) = std::fs::symlink_metadata(target) {
            if meta.is_dir() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    "cannot overwrite directory with symlink",
                ));
            }
            std::fs::remove_file(target)?;
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(link, target)?;
        #[cfg(windows)]
        {
            if source.is_dir() {
                std::os::windows::fs::symlink_dir(link, target)?;
            } else {
                std::os::windows::fs::symlink_file(link, target)?;
            }
        }
    } else if metadata.is_file() {
        // cpSync(force=true) replaces an existing file/link rather than writing
        // through a destination symlink or retaining a destination hard link.
        if let Ok(existing) = std::fs::symlink_metadata(target) {
            if existing.is_dir() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    "cannot overwrite directory with file",
                ));
            }
            std::fs::remove_file(target)?;
        }
        std::fs::copy(source, target)?;
    } else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "unsupported memory file type",
        ));
    }
    Ok(())
}
impl Task for CopyMemory {
    type Output = ();
    type JsValue = ();
    fn compute(&mut self) -> Result<()> {
        if !self.source.exists() {
            return Ok(());
        }
        if self.source == self.target || self.target.starts_with(&self.source) {
            return Err(napi::Error::from_reason("cannot copy memory into itself"));
        }
        std::fs::create_dir_all(&self.target)
            .map_err(|e| napi::Error::from_reason(e.to_string()))?;
        if self.source.is_dir() {
            let source = std::fs::canonicalize(&self.source)
                .map_err(|e| napi::Error::from_reason(e.to_string()))?;
            let target = std::fs::canonicalize(&self.target)
                .map_err(|e| napi::Error::from_reason(e.to_string()))?;
            if target.starts_with(source) {
                return Err(napi::Error::from_reason("cannot copy memory into itself"));
            }
        }
        copy_memory(&self.source, &self.target).map_err(|e| napi::Error::from_reason(e.to_string()))
    }
    fn resolve(&mut self, _: Env, _: ()) -> Result<()> {
        Ok(())
    }
}
fn copy_async<'a>(p: L<'a>, source: L<'a>, target: L<'a>) -> Result<L<'a>> {
    let task = AsyncTask::new(CopyMemory {
        source: PathBuf::from(s(source)?),
        target: PathBuf::from(s(target)?),
    });
    let raw = unsafe { <AsyncTask<CopyMemory> as ToNapiValue>::to_napi_value(p.env(), task)? };
    Ok(L::from_raw(p.env(), raw))
}
pub(super) fn run(p: L<'_>) -> Result<L<'_>> {
    let src = get(
        deps(p)?.get(c"persistedSessions")?,
        p.get(c"req")?.get(c"params")?.get(c"id")?,
    )?;
    if !src.truthy()? {
        return bad(p, 404, "session not found");
    }
    if system(src)? {
        return bad(p, 400, "system session cannot be forked");
    }
    let b = or(body(p)?, obj(p)?)?;
    let label = or(trim(b.get(c"label")?)?, null(p)?)?;
    let at = if b.get(c"atMessageId")?.truthy()? {
        string(b.get(c"atMessageId")?)?
    } else {
        null(p)?
    };
    let history = dep(p, c"loadChatHistory", &[src.get(c"id")?])?;
    let mut end = length(history)?;
    if at.truthy()? {
        let mut index = None;
        for i in 0..end {
            let m = history.get_key(num(p, i as f64)?)?;
            if m.truthy()? && m.get(c"id")?.equals(at)? {
                index = Some(i + 1);
                break;
            }
        }
        match index {
            Some(n) => end = n,
            None => return bad(p, 400, "atMessageId not found in history"),
        }
    }
    let sliced = array(p)?;
    for i in 0..end {
        push(sliced, spread(history.get_key(num(p, i as f64)?)?)?)?;
    }
    let config = if b.get(c"configurationSessionId")?.nullish()? {
        src
    } else {
        get(
            deps(p)?.get(c"persistedSessions")?,
            b.get(c"configurationSessionId")?,
        )?
    };
    if !config.truthy()?
        || !config.get(c"dirId")?.equals(src.get(c"dirId")?)?
        || !config.get(c"kind")?.is_string("chat")?
        || system(config)?
    {
        return bad(p, 400, "invalid fork configuration session");
    }
    let cfg = native(
        p,
        c"sessionForkConfiguration",
        &[
            config,
            fields(
                p,
                &[
                    ("validProviderId", deps(p)?.get(c"validProviderId")?),
                    (
                        "validateProviderSelection",
                        ports(p)?.get(c"validateSelection")?,
                    ),
                    ("providers", deps(p)?.get(c"providers")?),
                ],
            )?,
        ],
    )?;
    let dir = get(deps(p)?.get(c"directories")?, src.get(c"dirId")?)?;
    let label = if label.truthy()? {
        label
    } else {
        cat(p, &[title(src)?, text(p, " · fork")?])?
    };
    let input = copy(
        cfg.get(c"configuration")?,
        &[
            ("dir", dir),
            ("kind", text(p, "chat")?),
            ("label", label),
            (
                "cliAccounts",
                port(
                    p,
                    c"retainAccounts",
                    &[config.get(c"cliAccounts")?, p.get(c"accounts")?],
                )?,
            ),
            ("persistence", text(p, "required")?),
            ("persistenceSource", text(p, "http.fork-session-create")?),
        ],
    )?;
    let frame = copy(
        p,
        &[
            ("source", src),
            ("sliced", sliced),
            ("atMessageId", at),
            ("reset", cfg.get(c"reset")?),
            (
                "includeMemory",
                flag(p, !b.get(c"includeMemory")?.equals(flag(p, false)?)?)?,
            ),
        ],
    )?;
    then(dep(p, c"createSessionRecord", &[input])?, frame, created)
}
fn created<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let r = a[0];
    if !r.get(c"ok")?.truthy()? {
        return reply(p, 400, fields(p, &[("error", r.get(c"error")?)])?);
    }
    let src = p.get(c"source")?;
    let sliced = p.get(c"sliced")?;
    let at = p.get(c"atMessageId")?;
    let id = dep(p, c"newChatMsgId", &[])?;
    let content=cat(p,&[text(p,"Forked from session `")?,src.get(c"id")?,text(p,"` (label: ")?,or(src.get(c"label")?,text(p,"—")?)?,text(p,") at message `")?,or(at,text(p,"latest")?)?,text(p,"`. This session continues from that point; prior context above is the replayed transcript, and the source session's distilled memory has been copied into this session's memory folder.")?,text(p,if p.get(c"reset")?.truthy()?{" Unavailable saved provider settings were reset to defaults for this new session."}else{""})?])?;
    let meta = fields(
        p,
        &[
            ("id", id),
            ("role", text(p, "system")?),
            ("content", content),
            ("ts", date_now(p)?),
            (
                "forkedFrom",
                fields(
                    p,
                    &[
                        ("sessionId", src.get(c"id")?),
                        ("atMessageId", or(at, null(p)?)?),
                        (
                            "atTs",
                            if length(sliced)? > 0 {
                                sliced
                                    .get_key(num(p, (length(sliced)? - 1) as f64)?)?
                                    .get(c"ts")?
                            } else {
                                null(p)?
                            },
                        ),
                    ],
                )?,
            ),
        ],
    )?;
    let history = array_of(p, &[meta])?;
    sliced.for_each(|m| {
        let inherited = spread(m)?;
        inherited.delete(c"taskId")?;
        inherited.delete(c"taskName")?;
        inherited.set(c"inherited", flag(p, true)?)?;
        inherited.set(
            c"inheritedFrom",
            fields(
                p,
                &[
                    ("sessionId", src.get(c"id")?),
                    ("messageId", m.get(c"id")?),
                    ("taskId", or(m.get(c"taskId")?, null(p)?)?),
                    ("taskName", or(m.get(c"taskName")?, null(p)?)?),
                ],
            )?,
        )?;
        push(history, inherited)
    })?;
    let p = copy(p, &[("created", r), ("forkMeta", meta)])?;
    then(
        dep(
            p,
            c"mergeHistory",
            &[
                r.get(c"id")?,
                history,
                fields(p, &[("reason", text(p, "fork")?)])?,
            ],
        )?,
        p,
        history_saved,
    )
}
fn history_saved<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    then(
        dep(p, c"getCliSwitchGitSnapshot", &[])?
            .call_plain(&[p.get(c"created")?.get(c"session")?])?,
        p,
        snapshot_ready,
    )
}
fn snapshot_ready<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let src = p.get(c"source")?;
    let r = p.get(c"created")?;
    let v = r.get(c"session")?;
    let checkpoint = dep(
        p,
        c"buildHandoffCheckpoint",
        &[fields(
            p,
            &[
                ("session", src),
                ("fromCli", src.get(c"cli")?),
                ("toCli", v.get(c"cli")?),
                ("history", p.get(c"sliced")?),
                ("git", a[0]),
            ],
        )?],
    )?;
    let p = copy(p, &[("checkpoint", checkpoint)])?;
    call(
        deps(p)?.get(c"sessionPersistence")?,
        c"mutate",
        &[
            text(p, "http.fork-session-finalize")?,
            function(p, "finalizeFork", 0, 0, |p, _| {
                let src = p.get(c"source")?;
                let v = p.get(c"created")?.get(c"session")?;
                let checkpoint = p.get(c"checkpoint")?;
                let bytes = call(ports(p)?.get(c"crypto")?, c"randomBytes", &[num(p, 8.)?])?;
                let id = cat(
                    p,
                    &[
                        text(p, "fork_")?,
                        call(bytes, c"toString", &[text(p, "hex")?])?,
                    ],
                )?;
                v.set(
                    c"pendingCliHandoff",
                    fields(
                        p,
                        &[
                            ("id", id),
                            ("fromCli", src.get(c"cli")?),
                            ("toCli", v.get(c"cli")?),
                            ("createdAt", checkpoint.get(c"createdAt")?),
                            ("status", text(p, "pending")?),
                            ("reusedTarget", flag(p, false)?),
                            ("checkpoint", checkpoint),
                        ],
                    )?,
                )?;
                dep(p, c"rememberActiveCliState", &[v])?;
                undef(p)
            })?,
        ],
    )?;
    let folder = dep(p, c"getFolderMemory", &[])?;
    if p.get(c"includeMemory")?.truthy()? {
        let copied = async_result(p, || {
            copy_async(
                p,
                call(folder, c"sessionDir", &[src])?,
                call(folder, c"sessionDir", &[v])?,
            )
        })?;
        return then(
            recover(copied, p, |p, a| {
                call(
                    p.global()?.get(c"console")?,
                    c"error",
                    &[
                        cat(
                            p,
                            &[
                                text(p, "[multicc/fork] memory copy failed ")?,
                                p.get(c"source")?.get(c"id")?,
                                text(p, "→")?,
                                p.get(c"created")?.get(c"id")?,
                                text(p, ":")?,
                            ],
                        )?,
                        a[0].get(c"message")?,
                    ],
                )?;
                undef(p)
            })?,
            p,
            finish,
        );
    }
    finish(p, &mut [])
}
fn finish<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let src = p.get(c"source")?;
    let r = p.get(c"created")?;
    let v = r.get(c"session")?;
    dep(
        p,
        c"appendEvent",
        &[
            src.get(c"dirId")?,
            text(p, "session_forked")?,
            cat(p, &[title(src)?, text(p, " → ")?, r.get(c"id")?])?,
            r.get(c"id")?,
        ],
    )?;
    p.catch(|| {
        let d = p.get(c"rawDeps")?;
        let b = d.get(c"workspaceBroadcast")?;
        if !b.nullish()? {
            b.call(
                d,
                &[
                    src.get(c"dirId")?,
                    fields(p, &[("type", text(p, "workspace_state")?)])?,
                ],
            )?;
        }
        undef(p)
    })?;
    reply(
        p,
        200,
        fields(
            p,
            &[
                ("ok", flag(p, true)?),
                ("sessionId", r.get(c"id")?),
                (
                    "session",
                    copy(
                        v,
                        &[
                            ("cliStates", dep(p, c"cliStateSummary", &[v])?),
                            ("pendingCliHandoff", dep(p, c"cliHandoffSummary", &[v])?),
                        ],
                    )?,
                ),
                ("forkedFrom", p.get(c"forkMeta")?.get(c"forkedFrom")?),
                (
                    "replayedMessages",
                    num(p, length(p.get(c"sliced")?)? as f64)?,
                ),
            ],
        )?,
    )?;
    undef(p)
}
