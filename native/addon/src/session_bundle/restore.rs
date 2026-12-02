use super::*;
fn meta(p: L<'_>) -> Result<L<'_>> {
    payload(p)?.get(c"sessionMeta")
}
fn folder(p: L<'_>) -> Result<L<'_>> {
    p.get(c"folderMemory")
}
fn session_dir(p: L<'_>) -> Result<L<'_>> {
    call(folder(p)?, c"sessionDir", &[session(p)?])
}
pub(super) fn run(p: L<'_>) -> Result<L<'_>> {
    let p = copy(
        p,
        &[
            ("folderMemory", dep(p, c"getFolderMemory", &[])?),
            ("session", null(p)?),
            ("mode", text(p, "env")?),
        ],
    )?;
    if !p.get(c"envOnly")?.truthy()? {
        let target = p.get(c"targetSessionId")?;
        if target.truthy()? {
            let existing = get(deps(p)?.get(c"persistedSessions")?, string(target)?)?;
            if !existing.truthy()? {
                return bad(p, 404, "target session not found");
            }
            if system(existing)? {
                return bad(p, 400, "system session cannot receive an import");
            }
            p.set(c"session", existing)?;
            p.set(c"mode", text(p, "merge")?)?;
        } else {
            let d = p.get(c"dir")?;
            if !d.truthy()? {
                return bad(p, 404, "target directory not found");
            }
            let m = meta(p)?;
            let label = if p.get(c"labelOverride")?.truthy()? {
                p.get(c"labelOverride")?
            } else if m.get(c"label")?.truthy()? {
                cat(p, &[m.get(c"label")?, text(p, " · imported")?])?
            } else {
                null(p)?
            };
            let provider = p.get(c"targetProviderId")?;
            let input = copy(
                pick(m, &[c"cli", c"model", c"effort", c"agent", c"rolePrompt"])?,
                &[
                    ("dir", d),
                    ("kind", text(p, "chat")?),
                    ("label", label),
                    (
                        "provider",
                        if provider.undefined()? {
                            provider
                        } else {
                            or(provider, text(p, "")?)?
                        },
                    ),
                    ("persistence", text(p, "required")?),
                    ("persistenceSource", text(p, "http.bundle-import-create")?),
                ],
            )?;
            for key in [c"claudeWorkflow", c"preferSubtasks"] {
                if !m.get(key)?.undefined()? {
                    input.set(key, m.get(key)?)?;
                }
            }
            return then(dep(p, c"createSessionRecord", &[input])?, p, |p, a| {
                if !a[0].get(c"ok")?.truthy()? {
                    return reply(p, 400, fields(p, &[("error", a[0].get(c"error")?)])?);
                }
                p.set(c"session", a[0].get(c"session")?)?;
                p.set(c"mode", text(p, "create")?)?;
                apply(p)
            });
        }
    }
    apply(p)
}
fn apply(p: L<'_>) -> Result<L<'_>> {
    let target = if session(p)?.truthy()? {
        or(dir(p, session(p)?.get(c"dirId")?)?, p.get(c"dir")?)?
    } else {
        p.get(c"dir")?
    };
    let p = copy(
        p,
        &[
            ("targetDir", target),
            ("memoryScopeReport", null(p)?),
            ("skillResults", array(p)?),
            ("memoryFilesRestored", num(p, 0.)?),
            ("assetMapping", array(p)?),
            ("messagesRestored", num(p, 0.)?),
            ("gitRestored", flag(p, false)?),
            ("gitNote", null(p)?),
        ],
    )?;
    recover(async_result(p, || environment(p))?, p, |p, a| {
        reply(
            p,
            500,
            fields(
                p,
                &[
                    (
                        "error",
                        cat(p, &[text(p, "import failed: ")?, a[0].get(c"message")?])?,
                    ),
                    (
                        "sessionId",
                        if session(p)?.truthy()? {
                            session(p)?.get(c"id")?
                        } else {
                            null(p)?
                        },
                    ),
                ],
            )?,
        )
    })
}
fn environment(p: L<'_>) -> Result<L<'_>> {
    let v = payload(p)?;
    let m = meta(p)?;
    let target = p.get(c"targetDir")?;
    let scopes = v.get(c"memoryScopes")?;
    if scopes.truthy()? && object(scopes)? {
        let report = async_result(p, || {
            env(
                p,
                c"restoreMemoryScopes",
                &[
                    scopes,
                    fields(
                        p,
                        &[
                            ("folderMemory", folder(p)?),
                            ("cli", m.get(c"cli")?),
                            (
                                "sessionDir",
                                if session(p)?.truthy()? {
                                    session_dir(p)?
                                } else {
                                    null(p)?
                                },
                            ),
                            (
                                "sharedDir",
                                if target.truthy()? {
                                    call(folder(p)?, c"sharedDir", &[target.get(c"id")?])?
                                } else {
                                    null(p)?
                                },
                            ),
                            (
                                "provenance",
                                fields(
                                    p,
                                    &[
                                        ("sessionId", m.get(c"id")?),
                                        ("label", m.get(c"label")?),
                                        ("cli", m.get(c"cli")?),
                                        ("exportedAt", v.get(c"exportedAt")?),
                                    ],
                                )?,
                            ),
                        ],
                    )?,
                ],
            )
        })?;
        let report = recover(report, p, |p, a| {
            fields(
                p,
                &[(
                    "error",
                    cat(
                        p,
                        &[
                            text(p, "memory scope restore failed: ")?,
                            a[0].get(c"message")?,
                        ],
                    )?,
                )],
            )
        })?;
        return then(report, p, |p, a| {
            p.set(c"memoryScopeReport", a[0])?;
            skills(p)
        });
    }
    skills(p)
}
fn skills(p: L<'_>) -> Result<L<'_>> {
    let v = payload(p)?;
    let skills = v.get(c"skills")?;
    if skills.is_array()? && length(skills)? > 0 {
        let restored = env(
            p,
            c"restoreSkillFolders",
            &[skills, p.get(c"agentsSkillsDir")?],
        )?;
        return then(restored, p, |p, a| {
            p.set(c"skillResults", a[0])?;
            attempt(p, || {
                let sync = if callable(deps(p)?.get(c"getSkillSyncRuntime")?)? {
                    dep(p, c"getSkillSyncRuntime", &[])?
                } else {
                    null(p)?
                };
                if sync.truthy()? && callable(sync.get(c"runNow")?)? {
                    call(sync, c"runNow", &[])?;
                }
                undef(p)
            })?;
            legacy_memory(p)
        });
    }
    legacy_memory(p)
}
fn legacy_memory(p: L<'_>) -> Result<L<'_>> {
    let v = payload(p)?;
    let memory = v.get(c"memoryFiles")?;
    if session(p)?.truthy()? && memory.truthy()? && object(memory)? {
        // Directory creation precedes inspecting content, just as the old
        // incremental writer did. Each write is awaited before the next one;
        // failure leaves exactly the already-written prefix on disk.
        let root = session_dir(p)?;
        return then(
            files::memory(p, root, vec![])?,
            copy(
                p,
                &[
                    ("memoryRoot", root),
                    ("memoryEntries", entries(memory)?),
                    ("memoryIndex", num(p, 0.)?),
                ],
            )?,
            memory_next,
        );
    }
    history(p)
}
fn memory_next<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let entries = p.get(c"memoryEntries")?;
    let mut i = p.get(c"memoryIndex")?.number()? as u32;
    while i < length(entries)? {
        let pair = entries.get_key(num(p, i as f64)?)?;
        i += 1;
        p.set(c"memoryIndex", num(p, i as f64)?)?;
        let safe = replace(
            string(pair.get_key(num(p, 0.)?)?)?,
            "[^A-Za-z0-9._-]",
            "g",
            "_",
        )?;
        let name = s(safe)?;
        if name.is_empty() || name.starts_with('.') {
            continue;
        }
        let content = pair.get_key(num(p, 1.)?)?;
        let root = p.get(c"memoryRoot")?;
        let write = if content.kind()? == sys::ValueType::napi_string {
            let bytes = files::bytes(buf(p, content, "utf8")?)?;
            let path = std::path::PathBuf::from(s(root)?).join(name);
            files::run(p, files::Work::Write(path, bytes))?
        } else {
            // JSON cannot carry a typed array. Let the filesystem SDK report
            // its original data-type error before opening the destination.
            let path = call(ports(p)?.get(c"path")?, c"join", &[root, safe])?;
            ports(p)?
                .get(c"writeLegacyFile")?
                .call_plain(&[path, content])?
        };
        return then(write, p, |p, _| {
            p.set(
                c"memoryFilesRestored",
                num(p, p.get(c"memoryFilesRestored")?.number()? + 1.)?,
            )?;
            memory_next(p, &mut [])
        });
    }
    history(p)
}
fn history(p: L<'_>) -> Result<L<'_>> {
    if !session(p)?.truthy()? {
        return code(p);
    }
    let v = payload(p)?;
    let assets = v.get(c"assets")?;
    if assets.truthy()? && assets.get(c"files")?.is_array()? && length(assets.get(c"files")?)? > 0 {
        let restored = async_result(p, || {
            env(
                p,
                c"restoreMessageAssets",
                &[
                    assets,
                    fields(
                        p,
                        &[("tmpDir", call(ports(p)?.get(c"os")?, c"tmpdir", &[])?)],
                    )?,
                ],
            )
        })?;
        let restored = recover(restored, p, |p, _| array(p))?;
        return then(restored, p, |p, a| {
            p.set(c"assetMapping", a[0])?;
            messages(p)
        });
    }
    messages(p)
}
fn messages(p: L<'_>) -> Result<L<'_>> {
    let v = payload(p)?;
    let messages = v.get(c"messages")?;
    if messages.is_array()? && length(messages)? > 0 {
        let merge = p.get(c"mode")?.is_string("merge")?;
        let imported = array(p)?;
        messages.for_each(|m| {
            if !m.truthy()? || !object(m)? {
                return push(imported, m);
            }
            let clean = spread(m)?;
            for k in [
                c"taskId",
                c"taskName",
                c"taskShortCode",
                c"taskStart",
                c"taskSource",
                c"taskText",
                c"auxRunId",
            ] {
                clean.delete(k)?;
            }
            if clean.get(c"role")?.is_string("assistant")? && !clean.get(c"_interim")?.truthy()? {
                clean.set(c"_handoffArchive", flag(p, true)?)?;
            }
            if length(p.get(c"assetMapping")?)? > 0
                && clean.get(c"content")?.kind()? == sys::ValueType::napi_string
            {
                clean.set(
                    c"content",
                    env(
                        p,
                        c"rewriteAssetPaths",
                        &[clean.get(c"content")?, p.get(c"assetMapping")?],
                    )?,
                )?;
            }
            if merge {
                clean.delete(c"id")?;
            }
            push(imported, clean)
        })?;
        let pending = dep(
            p,
            if merge {
                c"mergeHistory"
            } else {
                c"replaceHistory"
            },
            &[
                session(p)?.get(c"id")?,
                imported,
                fields(
                    p,
                    &[(
                        "reason",
                        text(
                            p,
                            if merge {
                                "bundle-import-merge"
                            } else {
                                "bundle-import-replace"
                            },
                        )?,
                    )],
                )?,
            ],
        )?;
        return then(
            pending,
            copy(p, &[("importedCount", imported.get(c"length")?)])?,
            |p, _| {
                p.set(c"messagesRestored", p.get(c"importedCount")?)?;
                code(p)
            },
        );
    }
    code(p)
}
fn code(p: L<'_>) -> Result<L<'_>> {
    if !session(p)?.truthy()? {
        p.set(
            c"gitNote",
            text(
                p,
                "environment-only import — the code layer was not applied",
            )?,
        )?;
        return manifest(p);
    }
    let v = payload(p)?;
    if !v.get(c"gitBundleB64")?.truthy()? {
        p.set(
            c"gitNote",
            or(
                v.get(c"gitBundleNote")?,
                text(p, "no git payload in bundle")?,
            )?,
        )?;
        return manifest(p);
    }
    then(
        files::remote(p, p.get(c"targetDir")?.optional(c"path")?)?,
        p,
        remote_ready,
    )
}
fn remote_ready<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let source = payload(p)?.get(c"contextDeps")?.optional(c"repoRemote")?;
    if env(p, c"sameRepository", &[source, a[0]])?.equals(flag(p, false)?)? {
        p.set(
            c"gitNote",
            cat(
                p,
                &[
                    text(p, "skipped: this directory is a different repository (")?,
                    or(
                        env(p, c"normalizeRepoRemote", &[source])?,
                        text(p, "source")?,
                    )?,
                    text(p, " → ")?,
                    or(env(p, c"normalizeRepoRemote", &[a[0]])?, text(p, "target")?)?,
                    text(
                        p,
                        ") — the code layer only replays onto the repository it came from",
                    )?,
                ],
            )?,
        )?;
        return manifest(p);
    }
    let receiving = session(p)?;
    if !receiving.get(c"worktreePath")?.truthy()? || !receiving.get(c"branch")?.truthy()? {
        p.set(
            c"gitNote",
            text(
                p,
                "target session has no worktree/branch — the code layer was not applied",
            )?,
        )?;
        return manifest(p);
    }
    let tmp = files::temp(p, "multicc-import-", receiving.get(c"id")?)?;
    let p = copy(p, &[("tmpBundle", tmp)])?;
    let job = async_result(p, || {
        then(
            files::run(
                p,
                files::Work::Write(
                    s(tmp)?.into(),
                    files::bytes(buf(p, payload(p)?.get(c"gitBundleB64")?, "base64")?)?,
                ),
            )?,
            p,
            |p, _| {
                let meta = meta(p)?;
                let branch = or(
                    meta.get(c"branch")?,
                    cat(p, &[text(p, "multicc/")?, meta.get(c"id")?])?,
                )?;
                then(
                    call(
                        ports(p)?.get(c"git")?,
                        c"gitImportSessionBundle",
                        &[
                            p.get(c"targetDir")?,
                            session(p)?,
                            p.get(c"tmpBundle")?,
                            branch,
                        ],
                    )?,
                    p,
                    |p, a| {
                        let r = a[0];
                        p.set(c"gitRestored", flag(p, r.get(c"restored")?.truthy()?)?)?;
                        if !r.get(c"ok")?.truthy()? {
                            p.set(
                                c"gitNote",
                                cat(
                                    p,
                                    &[
                                        text(p, "git restore failed: ")?,
                                        or(r.get(c"error")?, text(p, "unknown error")?)?,
                                    ],
                                )?,
                            )?;
                        } else if !r.get(c"restored")?.truthy()? {
                            p.set(
                                c"gitNote",
                                or(r.get(c"note")?, text(p, "bundle contained no new commits")?)?,
                            )?;
                        }
                        undef(p)
                    },
                )
            },
        )
    })?;
    let job = recover(job, p, |p, a| {
        p.set(
            c"gitNote",
            cat(
                p,
                &[text(p, "git restore failed: ")?, a[0].get(c"message")?],
            )?,
        )?;
        undef(p)
    })?;
    then(job, p, |p, _| {
        let removed = async_result(p, || {
            files::run(p, files::Work::Remove(s(p.get(c"tmpBundle")?)?))
        })?;
        then(recover(removed, p, |p, _| undef(p))?, p, |p, _| manifest(p))
    })
}
fn manifest(p: L<'_>) -> Result<L<'_>> {
    if !session(p)?.truthy()? {
        return finish(p);
    }
    let write = async_result(p, || {
        let doc = env(
            p,
            c"renderHandoffDoc",
            &[fields(
                p,
                &[
                    ("payload", payload(p)?),
                    ("memoryReport", p.get(c"memoryScopeReport")?),
                    ("skillResults", p.get(c"skillResults")?),
                    ("assetMapping", p.get(c"assetMapping")?),
                    ("gitNote", p.get(c"gitNote")?),
                ],
            )?],
        )?;
        files::memory(
            p,
            session_dir(p)?,
            vec![("HANDOFF.md".into(), s(doc)?.into_bytes())],
        )
    })?;
    then(recover(write, p, |p, _| undef(p))?, p, |p, _| finish(p))
}
fn finish(p: L<'_>) -> Result<L<'_>> {
    let session = session(p)?;
    let has = session.truthy()?;
    let target = p.get(c"targetDir")?;
    if target.truthy()? {
        dep(
            p,
            c"appendEvent",
            &[
                target.get(c"id")?,
                text(p, "session_imported")?,
                if has {
                    cat(
                        p,
                        &[
                            session.get(c"id")?,
                            text(p, " ← bundle (")?,
                            p.get(c"mode")?,
                            text(p, ")")?,
                        ],
                    )?
                } else {
                    text(p, "bundle ← environment only")?
                },
                if has { session.get(c"id")? } else { null(p)? },
            ],
        )?;
    }
    let body = fields(
        p,
        &[
            ("ok", flag(p, true)?),
            ("mode", p.get(c"mode")?),
            (
                "sessionId",
                if has { session.get(c"id")? } else { null(p)? },
            ),
            (
                "restored",
                fields(
                    p,
                    &[
                        ("messages", p.get(c"messagesRestored")?),
                        ("memoryFiles", p.get(c"memoryFilesRestored")?),
                        ("memoryScopes", p.get(c"memoryScopeReport")?),
                        ("skills", p.get(c"skillResults")?),
                        (
                            "assets",
                            fields(p, &[("restored", p.get(c"assetMapping")?.get(c"length")?)])?,
                        ),
                        ("gitRestored", p.get(c"gitRestored")?),
                        ("gitNote", p.get(c"gitNote")?),
                    ],
                )?,
            ),
        ],
    )?;
    if has {
        body.set(c"session", session)?;
    }
    reply(p, 200, body)
}
