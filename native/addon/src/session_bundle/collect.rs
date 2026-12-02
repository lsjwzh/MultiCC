use super::*;
fn skipped<'a>(p: L<'a>, e: L<'a>, key: &str) -> Result<L<'a>> {
    array_of(
        p,
        &[fields(
            p,
            &[(key, text(p, "*")?), ("reason", e.get(c"message")?)],
        )?],
    )
}
fn empty_assets(p: L<'_>) -> Result<L<'_>> {
    fields(
        p,
        &[
            ("files", array(p)?),
            ("skipped", array(p)?),
            ("totalBytes", num(p, 0.)?),
        ],
    )
}
pub(super) fn run(p: L<'_>) -> Result<L<'_>> {
    let s = session(p)?;
    let q = p.get(c"req")?.get(c"query")?;
    let scopes = array(p)?;
    call(
        string(or(q.get(c"scopes")?, text(p, "session,shared,task")?)?)?,
        c"split",
        &[text(p, ",")?],
    )?
    .for_each(|v| {
        let v = call(v, c"trim", &[])?;
        if contains(env(p, c"supportedScopes", &[])?, v)? {
            push(scopes, v)?;
        }
        Ok(())
    })?;
    if length(scopes)? == 0 {
        push(scopes, text(p, "session")?)?;
    }
    let mode = call(
        string(or(
            q.get(c"skillsMode")?,
            text(
                p,
                if q.get(c"skills")?.truthy()? {
                    "explicit"
                } else {
                    "auto"
                },
            )?,
        )?)?,
        c"toLowerCase",
        &[],
    )?;
    let explicit = array(p)?;
    call(
        string(or(q.get(c"skills")?, text(p, "")?)?)?,
        c"split",
        &[text(p, ",")?],
    )?
    .for_each(|v| {
        let v = call(v, c"trim", &[])?;
        if v.truthy()? {
            push(explicit, v)?;
        }
        Ok(())
    })?;
    let context = !q.get(c"context")?.is_string("0")?;
    let folder = dep(p, c"getFolderMemory", &[])?;
    let messages = dep(p, c"loadChatHistory", &[s.get(c"id")?])?;
    let selected = array(p)?;
    scopes.for_each(|v| {
        if context || !v.is_string("session")? {
            push(selected, v)?;
        }
        Ok(())
    })?;
    let frame = copy(
        p,
        &[
            ("collectionMode", mode),
            ("explicitSkills", explicit),
            ("collectionContext", flag(p, context)?),
            ("collectionMessages", messages),
        ],
    )?;
    let memory = async_result(p, || env(p, c"collectMemoryScopes", &[folder, s, selected]))?;
    let memory = recover(memory, p, |p, a| {
        fields(
            p,
            &[(
                "session",
                fields(
                    p,
                    &[
                        ("dir", null(p)?),
                        ("files", obj(p)?),
                        ("skipped", skipped(p, a[0], "name")?),
                    ],
                )?,
            )],
        )
    })?;
    then(memory, frame, memory_ready)
}
fn memory_ready<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let memory = a[0];
    p.set(c"collectionMemory", memory)?;
    p.set(
        c"collectionMemoryFiles",
        spread(memory.get(c"session")?.optional(c"files")?)?,
    )?;
    let assets = if p.get(c"collectionContext")?.truthy()? {
        let job = async_result(p, || {
            env(
                p,
                c"collectMessageAssets",
                &[
                    p.get(c"collectionMessages")?,
                    fields(
                        p,
                        &[("tmpDir", call(ports(p)?.get(c"os")?, c"tmpdir", &[])?)],
                    )?,
                ],
            )
        })?;
        recover(job, p, |p, a| {
            copy(empty_assets(p)?, &[("skipped", skipped(p, a[0], "path")?)])
        })?
    } else {
        empty_assets(p)?
    };
    then(assets, p, assets_ready)
}
fn assets_ready<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    p.set(c"collectionAssets", a[0])?;
    let mode = p.get(c"collectionMode")?;
    let explicit = p.get(c"explicitSkills")?;
    let memory = p.get(c"collectionMemory")?;
    let messages = p.get(c"collectionMessages")?;
    let frame = p;
    if mode.is_string("none")? || !callable(deps(p)?.get(c"listInstalledSkills")?)? {
        return finish_skills(frame, array(p)?);
    }
    if mode.is_string("explicit")? {
        return collect_named(frame, explicit);
    }
    let corpus = env(p, c"detectionCorpus", &[memory, messages])?;
    let frame = copy(frame, &[("skillCorpus", corpus)])?;
    scan_result(dep(p, c"listInstalledSkills", &[])?, frame, |p, a| {
        let detected = env(p, c"detectSkillReferences", &[p.get(c"skillCorpus")?, a[0]])?;
        let explicit = p.get(c"explicitSkills")?;
        let names = if !p.get(c"collectionMode")?.is_string("auto")? && length(explicit)? > 0 {
            let all = call(detected, c"concat", &[explicit])?;
            call(
                list(p.global()?.get(c"Set")?.construct(&[all])?)?,
                c"sort",
                &[],
            )?
        } else {
            detected
        };
        collect_named(p, names)
    })
}
// Preserve synchronous dependency call order while accepting worker Promises.
fn scan_result<'a>(value: L<'a>, p: L<'a>, next: Action) -> Result<L<'a>> {
    if value.truthy()? && callable(value.get(c"then")?)? {
        then(value, p, next)
    } else {
        next(p, &mut [value])
    }
}
fn collect_named<'a>(p: L<'a>, names: L<'a>) -> Result<L<'a>> {
    let frame = copy(p, &[("selectedSkillNames", names)])?;
    scan_result(dep(p, c"listInstalledSkills", &[])?, frame, |p, a| {
        let folders = env(
            p,
            c"collectSkillFolders",
            &[a[0], p.get(c"selectedSkillNames")?],
        )?;
        then(folders, p, |p, a| {
            let skills = array(p)?;
            a[0].for_each(|v| {
                if v.truthy()? && !v.get(c"missing")?.truthy()? {
                    push(skills, v)?;
                }
                Ok(())
            })?;
            finish_skills(p, skills)
        })
    })
}
fn finish_skills<'a>(p: L<'a>, skills: L<'a>) -> Result<L<'a>> {
    let context = p.get(c"collectionContext")?.truthy()?;
    let messages = p.get(c"collectionMessages")?;
    let memory = p.get(c"collectionMemory")?;
    let memory_files = p.get(c"collectionMemoryFiles")?;
    let assets = p.get(c"collectionAssets")?;
    let s = session(p)?;
    let q = p.get(c"req")?.get(c"query")?;
    let p = copy(
        p,
        &[
            ("messages", if context { messages } else { array(p)? }),
            ("includeContext", flag(p, context)?),
            ("memoryScopes", memory),
            ("memoryFiles", memory_files),
            ("assets", assets),
            ("skills", skills),
            ("gitBundleB64", null(p)?),
            ("gitBundleNote", null(p)?),
        ],
    )?;
    if q.get(c"git")?.is_string("0")? {
        p.set(
            c"gitBundleNote",
            text(p, "git payload skipped by request (?git=0)")?,
        )?;
        return context_deps(p);
    }
    let job = async_result(p, || {
        if !s.get(c"worktreePath")?.truthy()?
            || !s.get(c"branch")?.truthy()?
            || !std::path::Path::new(&fold_string(s.get(c"worktreePath")?)?).exists()
        {
            p.set(
                c"gitBundleNote",
                text(p, "no worktree/branch on disk — bundle has no git payload")?,
            )?;
            return undef(p);
        }
        let d = dir(p, s.get(c"dirId")?)?;
        if !d.truthy()? {
            p.set(
                c"gitBundleNote",
                text(p, "directory metadata missing — bundle has no git payload")?,
            )?;
            return undef(p);
        }
        let tmp = files::temp(p, "multicc-bundle-", s.get(c"id")?)?;
        then(
            call(
                ports(p)?.get(c"git")?,
                c"gitExportSessionBundle",
                &[d, s, tmp, num(p, 104857600.)?],
            )?,
            p,
            git_exported,
        )
    })?;
    let job = recover(job, p, |p, a| {
        p.set(
            c"gitBundleNote",
            cat(p, &[text(p, "git bundle failed: ")?, a[0].get(c"message")?])?,
        )?;
        undef(p)
    })?;
    then(job, p, |p, _| context_deps(p))
}
fn git_exported<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let r = a[0];
    if r.get(c"unique")?.equals(num(p, 0.)?)? {
        p.set(
            c"gitBundleNote",
            cat(
                p,
                &[
                    text(p, "no unique commits vs ")?,
                    r.get(c"baseBranch")?,
                    text(
                        p,
                        " (already merged) — target's main has the work; no git payload needed",
                    )?,
                ],
            )?,
        )?;
    } else if r.get(c"tooLarge")?.truthy()? {
        p.set(c"gitBundleNote",text(p,&format!("git bundle too large ({:.1}MB > 100MB cap) — skipped; merge excess back to base first",r.get(c"size")?.number()?/1048576.))?)?;
    } else if r.get(c"bundlePath")?.truthy()? {
        let frame = copy(p, &[("gitResult", r)])?;
        // Preserve shared state while awaiting bytes; the outer continuation
        // owns p, so the read continuation writes through this explicit handle.
        frame.set(c"collection", p)?;
        let read = then(
            files::run(p, files::Work::Read(s(r.get(c"bundlePath")?)?))?,
            frame,
            |p, a| {
                let target = p.get(c"collection")?;
                let r = p.get(c"gitResult")?;
                target.set(c"gitBundleB64", encoded(a[0], "base64")?)?;
                target.set(
                    c"gitBundleNote",
                    cat(
                        p,
                        &[
                            r.get(c"unique")?,
                            text(p, " unique commits, ")?,
                            call(
                                num(p, r.get(c"size")?.number()? / 1024.)?,
                                c"toFixed",
                                &[num(p, 0.)?],
                            )?,
                            text(p, "KB bundle")?,
                        ],
                    )?,
                )?;
                undef(p)
            },
        )?;
        return call(
            read,
            c"finally",
            &[function(frame, "removeExportBundle", 0, 0, |p, _| {
                files::run(
                    p,
                    files::Work::Remove(s(p.get(c"gitResult")?.get(c"bundlePath")?)?),
                )
            })?],
        );
    }
    undef(p)
}
fn context_deps(p: L<'_>) -> Result<L<'_>> {
    let d = dir(p, session(p)?.get(c"dirId")?)?;
    let context = fields(
        p,
        &[
            ("dirName", or(d.optional(c"name")?, null(p)?)?),
            ("dirPath", or(d.optional(c"path")?, null(p)?)?),
            ("baseBranch", or(d.optional(c"baseBranch")?, null(p)?)?),
        ],
    )?;
    let p = copy(p, &[("contextDeps", context)])?;
    then(files::remote(p, d.optional(c"path")?)?, p, |p, a| {
        p.get(c"contextDeps")?.set(c"repoRemote", a[0])?;
        let wt = session(p)?.get(c"worktreePath")?;
        then(
            files::run(
                p,
                files::Work::Docs(if wt.truthy()? { Some(s(wt)?) } else { None }),
            )?,
            p,
            assembled,
        )
    })
}
fn assembled<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let session = session(p)?;
    let context = p.get(c"contextDeps")?;
    context.set(c"projectDocs", a[0])?;
    let has_git = p.get(c"gitBundleB64")?.truthy()?;
    let layers = fields(
        p,
        &[
            ("env", flag(p, true)?),
            ("context", p.get(c"includeContext")?),
            ("code", flag(p, has_git)?),
        ],
    )?;
    let session_meta = fields(
        p,
        &[
            ("id", session.get(c"id")?),
            ("cli", session.get(c"cli")?),
            ("kind", session.get(c"kind")?),
            ("label", session.get(c"label")?),
            ("model", session.get(c"model")?),
            ("effort", session.get(c"effort")?),
            ("agent", or(session.get(c"agent")?, null(p)?)?),
            ("rolePrompt", or(session.get(c"rolePrompt")?, null(p)?)?),
            ("claudeWorkflow", session.get(c"claudeWorkflow")?),
            ("preferSubtasks", session.get(c"preferSubtasks")?),
            ("branch", session.get(c"branch")?),
            ("worktreePath", session.get(c"worktreePath")?),
            ("dirId", session.get(c"dirId")?),
        ],
    )?;
    let exported_at = call(
        p.global()?.get(c"Date")?.construct(&[])?,
        c"toISOString",
        &[],
    )?;
    let value = fields(
        p,
        &[
            ("v", num(p, 2.)?),
            ("exportedAt", exported_at),
            ("sessionMeta", session_meta),
            ("messages", p.get(c"messages")?),
            ("memoryFiles", p.get(c"memoryFiles")?),
            ("gitBundleB64", p.get(c"gitBundleB64")?),
            ("gitBundleNote", p.get(c"gitBundleNote")?),
            ("memoryScopes", p.get(c"memoryScopes")?),
            ("skills", p.get(c"skills")?),
            ("contextDeps", context),
            ("assets", p.get(c"assets")?),
            ("layers", layers),
        ],
    )?;
    let scopes = obj(p)?;
    entries(p.get(c"memoryScopes")?)?.for_each(|pair| {
        let v = pair.get_key(num(p, 1.)?)?;
        scopes.set_key(
            pair.get_key(num(p, 0.)?)?,
            keys(or(v.optional(c"files")?, obj(p)?)?)?.get(c"length")?,
        )
    })?;
    let skills = array(p)?;
    p.get(c"skills")?.for_each(|sk| {
        push(
            skills,
            fields(
                p,
                &[
                    ("name", sk.get(c"name")?),
                    ("files", sk.get(c"files")?.get(c"length")?),
                    ("bytes", sk.get(c"bytes")?),
                    ("truncated", flag(p, sk.get(c"truncated")?.truthy()?)?),
                ],
            )?,
        )
    })?;
    let assets = p.get(c"assets")?;
    let meta = fields(
        p,
        &[
            ("v", num(p, 2.)?),
            ("sessionId", session.get(c"id")?),
            ("label", session.get(c"label")?),
            ("messages", p.get(c"messages")?.get(c"length")?),
            ("hasGitBundle", flag(p, has_git)?),
            ("hasMemory", keys(p.get(c"memoryFiles")?)?.get(c"length")?),
            ("scopes", scopes),
            ("layers", layers),
            ("skills", skills),
            ("repoRemote", context.get(c"repoRemote")?),
            (
                "assets",
                fields(
                    p,
                    &[
                        ("files", assets.get(c"files")?.get(c"length")?),
                        ("bytes", assets.get(c"totalBytes")?),
                        ("skipped", assets.get(c"skipped")?.get(c"length")?),
                        ("truncated", flag(p, assets.get(c"truncated")?.truthy()?)?),
                    ],
                )?,
            ),
            ("note", p.get(c"gitBundleNote")?),
        ],
    )?;
    let p = copy(p, &[("payload", value), ("meta", meta)])?;
    if p.get(c"zip")?.truthy()? {
        archive::encode(p)
    } else {
        then(cipher::encrypt(p, value)?, p, |p, a| {
            event(p, false)?;
            let response = merged(
                p,
                &[
                    fields(p, &[("ok", flag(p, true)?)])?,
                    a[0],
                    fields(p, &[("meta", p.get(c"meta")?)])?,
                ],
            )?;
            call(p.get(c"res")?, c"json", &[response])
        })
    }
}
