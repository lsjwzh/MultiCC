//! Live scope-directory ports are resolved before async native file collection/restoration.
use crate::{chat_file_work as work, host_api::*};
use multicc_core::handoff_env as model;
use napi_derive::napi;
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    sync::{atomic::AtomicU64, Arc},
};
fn value<'a>(p: L<'a>, v: Value) -> Result<L<'a>> {
    p.from_value(&multicc_core::js::from_serde(&v))
}
fn limits(s: L<'_>) -> Result<model::Limits> {
    let o = s.get(c"options")?;
    let mut limit = model::Limits::default();
    for (k, target) in [
        (c"maxFileBytes", &mut limit.file),
        (c"maxSkillBytes", &mut limit.skill),
        (c"maxAssetFileBytes", &mut limit.asset_file),
        (c"maxAssetTotalBytes", &mut limit.asset_total),
    ] {
        let v = o.get(k)?;
        if v.truthy()? {
            *target = v.number()?.max(0.) as u64;
        }
    }
    if o.get(c"maxSkills")?.truthy()? {
        limit.skills = o.get(c"maxSkills")?.number()?.max(0.) as usize;
    }
    limit.builtin = fold_string(fallback(o.get(c"builtinRuleText")?, "".into())?)?;
    Ok(limit)
}
fn scope<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let folder = a[0];
    let record = a[1];
    let name = a[2];
    if name.kind()? != sys::ValueType::napi_string {
        return null(s);
    }
    match fold_string(name)?.as_str() {
        "session" => call(folder, c"sessionDir", &[record]),
        "shared" => call(folder, c"sharedDir", &[record.get(c"dirId")?]),
        "task" => {
            let id = record.get(c"taskBoundTaskId")?;
            let id = if id.truthy()? {
                id
            } else {
                record.get(c"taskState")?.optional(c"taskId")?
            };
            if id.truthy()? {
                call(folder, c"taskDir", &[record.get(c"dirId")?, id])
            } else {
                null(s)
            }
        }
        "cli" => call(folder, c"cliDir", &[record.get(c"cli")?]),
        "machine" => call(folder, c"machineDir", &[]),
        _ => null(s),
    }
}
fn tmp(o: L<'_>) -> Result<PathBuf> {
    let tmp = o.optional(c"tmpDir")?;
    Ok(if tmp.truthy()? {
        PathBuf::from(fold_string(tmp)?)
    } else {
        std::env::temp_dir()
    })
}
fn collect<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let scopes = array(s)?;
    let source = a[2];
    if source.truthy()? {
        source.for_each(|name| {
            call(
                scopes,
                c"push",
                &[fields(
                    s,
                    &[("scope", name), ("dir", scope(s, &mut [a[0], a[1], name])?)],
                )?],
            )?;
            Ok(())
        })?;
    }
    let scopes = work::data(scopes)?;
    let limits = limits(s)?;
    work::run(s, move || Ok(model::collect_scopes(&scopes, &limits)))
}
fn restore_memory<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let scopes = a[0];
    let o = default_object(a[1])?;
    let folder = o.get(c"folderMemory")?;
    let targets = fields(s, &[])?;
    let keys = call(
        s.global()?.get(c"Object")?,
        c"keys",
        &[if scopes.truthy()? {
            scopes
        } else {
            fields(s, &[])?
        }],
    )?;
    keys.for_each(|key| {
        let name = fold_string(key)?;
        if name == "session" {
            return Ok(());
        }
        let (dir, prefix) = match name.as_str() {
            "machine" => (
                if folder.truthy()? {
                    call(folder, c"machineDir", &[])?
                } else {
                    null(s)?
                },
                String::new(),
            ),
            "cli" => (
                if folder.truthy()? && o.get(c"cli")?.truthy()? {
                    call(folder, c"cliDir", &[o.get(c"cli")?])?
                } else {
                    null(s)?
                },
                String::new(),
            ),
            "shared" => (o.get(c"sharedDir")?, String::new()),
            _ => (o.get(c"sessionDir")?, format!("{name}-")),
        };
        targets.define_key(
            key,
            fields(s, &[("dir", dir), ("prefix", text(s, &prefix)?)])?,
        )?;
        Ok(())
    })?;
    let scopes = work::data(scopes)?;
    let targets = work::data(targets)?;
    let provenance = work::data(o.get(c"provenance")?)?;
    work::run(s, move || {
        Ok(model::restore_memory(&scopes, &targets, &provenance))
    })
}
fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let o = if a[0].truthy()? {
        a[0]
    } else {
        fields(p, &[])?
    };
    let s = fields(p, &[("options", o)])?;
    let api = defaulted_methods(
        s,
        &[
            ("supportedScopes", 0, 0, |s, _| {
                value(s, json!(["session", "shared", "task", "cli", "machine"]))
            }),
            ("scopeDirFor", 3, 3, scope),
            ("collectMemoryScopes", 3, 3, collect),
            ("readScopeFiles", 1, 1, |s, a| {
                let path = PathBuf::from(fold_string(a[0])?);
                let l = limits(s)?;
                work::run(s, move || Ok(model::read_scope(&path, &l)))
            }),
            ("detectionCorpus", 2, 2, |s, a| {
                text(
                    s,
                    &model::corpus(&work::data(a[0])?, &work::data(a[1])?, &limits(s)?),
                )
            }),
            ("detectSkillReferences", 2, 2, |s, a| {
                value(
                    s,
                    model::detect(
                        &fold_string(fallback(a[0], "".into())?)?,
                        &work::data(a[1])?,
                    ),
                )
            }),
            ("matchableSkillName", 1, 1, |s, a| {
                value(s, json!(model::skill_name(&work::data(a[0])?)))
            }),
            ("safeRelativePath", 1, 1, |s, a| {
                value(s, json!(model::safe_relative(&work::data(a[0])?)))
            }),
            ("safeMemoryFileName", 1, 1, |s, a| {
                value(s, json!(model::safe_memory(&work::data(a[0])?)))
            }),
            ("collectSkillFolder", 1, 1, |s, a| {
                let path = PathBuf::from(fold_string(a[0])?);
                let l = limits(s)?;
                work::run(s, move || Ok(model::collect_skill(&path, &l)))
            }),
            ("collectSkillFolders", 2, 2, |s, a| {
                let installed = work::data(a[0])?;
                let names = work::data(a[1])?;
                let l = limits(s)?;
                work::run(s, move || Ok(model::collect_skills(&installed, &names, &l)))
            }),
            ("restoreSkillFolders", 2, 2, |s, a| {
                let skills = work::data(a[0])?;
                let path = PathBuf::from(fold_string(a[1])?);
                let l = limits(s)?;
                work::run(s, move || Ok(model::restore_skills(&skills, &path, &l)))
            }),
            ("restoreMemoryScopes", 1, 2, restore_memory),
            ("normalizeRepoRemote", 1, 1, |s, a| {
                value(s, json!(model::remote(&work::data(a[0])?)))
            }),
            ("sameRepository", 2, 2, |s, a| {
                value(
                    s,
                    model::same_repository(&work::data(a[0])?, &work::data(a[1])?),
                )
            }),
            ("extractAssetPaths", 2, 2, |s, a| {
                let tmp = if a[1].truthy()? {
                    PathBuf::from(fold_string(a[1])?)
                } else {
                    std::env::temp_dir()
                };
                value(s, json!(model::extract_assets(&work::data(a[0])?, &tmp)))
            }),
            ("collectMessageAssets", 1, 2, |s, a| {
                let messages = work::data(a[0])?;
                let tmp = tmp(default_object(a[1])?)?;
                let l = limits(s)?;
                work::run(s, move || Ok(model::collect_assets(&messages, &tmp, &l)))
            }),
            ("rewriteAssetPaths", 2, 2, |s, a| {
                text(s, &model::rewrite(&fold_string(a[0])?, &work::data(a[1])?))
            }),
            ("renderHandoffDoc", 1, 1, |s, a| {
                text(s, &model::render(&work::data(a[0])?))
            }),
        ],
    )?;
    let counter = Arc::new(AtomicU64::new(0));
    api.set(
        c"restoreMessageAssets",
        function(s, "restoreMessageAssets", 1, 2, move |s, a| {
            let assets = work::data(a[0])?;
            let tmp = tmp(default_object(a[1])?)?;
            let counter = counter.clone();
            let now = call(s.global()?.get(c"Date")?, c"now", &[])?
                .number()?
                .max(0.) as u64;
            work::run(s, move || {
                Ok(model::restore_assets(&assets, &tmp, &counter, now))
            })
        })?,
    )?;
    api.freeze()
}
#[napi]
pub fn handoff_env_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let out = defaulted_methods(p, &[("createHandoffEnvService", 1, 1, create)])?;
    for (key, n) in [
        ("DEFAULT_MAX_FILE_BYTES", 512 * 1024),
        ("DEFAULT_MAX_SKILL_BYTES", 2 * 1024 * 1024),
        ("DEFAULT_MAX_SKILLS", 20),
        ("DEFAULT_MAX_ASSET_FILE_BYTES", 5 * 1024 * 1024),
        ("DEFAULT_MAX_ASSET_TOTAL_BYTES", 20 * 1024 * 1024),
    ] {
        out.define_key(text(p, key)?, num(p, n as f64)?)?;
    }
    Ok(out.raw())
}
