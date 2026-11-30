//! Compatibility API remains synchronous; production scans use the worker pool.
//! The only host ports are Node home/cwd and the live shared Map registry. They
//! can disappear once startup paths and shared-state ownership move to Rust.
use crate::event_push_ports::util::*;
use multicc_core::skills as domain;
use napi::{
    bindgen_prelude::{AsyncTask, JsValue as _, ToNapiValue},
    ScopedTask,
};
use napi_derive::napi;
use std::{collections::HashSet, path::PathBuf, sync::Arc};
enum Work {
    Skills(PathBuf, Vec<PathBuf>, Arc<domain::BundledSkills>),
    History(PathBuf, HashSet<String>),
}
impl Work {
    fn run(&self) -> multicc_core::js::JsValue {
        match self {
            Self::Skills(home, roots, bundled) => {
                multicc_core::js::from_serde(&domain::installed(home, roots, bundled))
            }
            Self::History(home, linked) => domain::history(home, linked),
        }
    }
}
fn sessions(p: L<'_>) -> Result<L<'_>> {
    list(call(
        p.get(c"state")?.get(c"persistedSessions")?,
        c"values",
        &[],
    )?)
}
fn linked(p: L<'_>) -> Result<HashSet<String>> {
    let mut ids = HashSet::new();
    sessions(p)?.for_each(|v| {
        if or(v.get(c"cli")?, text(p, "claude")?)?.is_string("claude")?
            && v.get(c"cliSessionId")?.truthy()?
        {
            // JS Set membership is strict: non-string IDs never match filenames.
            if v.get(c"cliSessionId")?.kind()? == sys::ValueType::napi_string {
                ids.insert(s(v.get(c"cliSessionId")?)?);
            }
        }
        Ok(())
    })?;
    Ok(ids)
}
fn home(p: L<'_>) -> Result<PathBuf> {
    Ok(PathBuf::from(s(p.get(c"claudeHome")?)?))
}
fn work(p: L<'_>, bundled: Option<Arc<domain::BundledSkills>>) -> Result<Work> {
    let Some(bundled) = bundled else {
        return Ok(Work::History(home(p)?, linked(p)?));
    };
    let mut roots = vec![
        PathBuf::from(s(p.get(c"cwd")?.call_plain(&[])?)?),
        PathBuf::from(s(p.get(c"repo")?)?),
    ];
    list(call(p.get(c"state")?.get(c"directories")?, c"values", &[])?)?.for_each(|v| {
        if v.get(c"path")?.truthy()? {
            roots.push(PathBuf::from(s(v.get(c"path")?)?));
        }
        Ok(())
    })?;
    sessions(p)?.for_each(|v| {
        if v.get(c"worktreePath")?.truthy()? {
            roots.push(PathBuf::from(s(v.get(c"worktreePath")?)?));
        }
        Ok(())
    })?;
    Ok(Work::Skills(
        PathBuf::from(s(p.get(c"homedir")?.call_plain(&[])?)?),
        roots,
        bundled,
    ))
}
fn sorted(v: L<'_>) -> Result<L<'_>> {
    call(
        v,
        c"sort",
        &[function(v, "skillOrder", 2, 2, |_, a| {
            let provider = call(
                a[0].get(c"provider")?,
                c"localeCompare",
                &[a[1].get(c"provider")?],
            )?;
            if provider.truthy()? {
                Ok(provider)
            } else {
                call(a[0].get(c"name")?, c"localeCompare", &[a[1].get(c"name")?])
            }
        })?],
    )
}
fn scan(
    p: L<'_>,
    bundled: Option<Arc<domain::BundledSkills>>,
    asynchronous: bool,
) -> Result<L<'_>> {
    let skills = bundled.is_some();
    let work = work(p, bundled)?;
    if asynchronous {
        let raw = unsafe {
            <AsyncTask<Job> as ToNapiValue>::to_napi_value(p.env(), AsyncTask::new(Job(work)))?
        };
        let value = L::from_raw(p.env(), raw);
        if skills {
            then(value, p, |_, a| sorted(a[0]))
        } else {
            Ok(value)
        }
    } else {
        let v = p.from_value(&work.run())?;
        if skills {
            sorted(v)
        } else {
            Ok(v)
        }
    }
}
struct Job(Work);
impl<'task> ScopedTask<'task> for Job {
    type Output = multicc_core::js::JsValue;
    type JsValue = Unknown<'task>;
    fn compute(&mut self) -> Result<Self::Output> {
        Ok(self.0.run())
    }
    fn resolve(&mut self, env: &'task Env, output: Self::Output) -> Result<Self::JsValue> {
        let raw = unsafe { crate::js_bridge::write_value(env.raw(), &output)? };
        Ok(unsafe { Unknown::from_raw_unchecked(env.raw(), raw) })
    }
}
#[napi]
pub fn skills_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let bundled = Arc::new(domain::BundledSkills::new(
        PathBuf::from(s(p.get(c"repo")?)?).join("skills"),
    ));
    let api = obj(p)?;
    for (name, asynchronous) in [
        ("listInstalledSkills", false),
        ("listInstalledSkillsAsync", true),
    ] {
        let bundled = Arc::clone(&bundled);
        api.define_key(
            text(p, name)?,
            function(p, name, 0, 0, move |p, _| {
                scan(p, Some(Arc::clone(&bundled)), asynchronous)
            })?,
        )?;
    }
    api.spread_from(methods(
        p,
        &[
            ("listClaudeHistory", 0, |p, _| scan(p, None, false)),
            ("listClaudeHistoryAsync", 0, |p, _| scan(p, None, true)),
            ("claudeHistoryFile", 2, |p, a| {
                let path = domain::history_file(&home(p)?, &s(a[0])?, &s(a[1])?);
                match path {
                    Some(v) => text(p, &v.to_string_lossy()),
                    None => null(p),
                }
            }),
            ("removeClaudeHistorySession", 2, |p, a| {
                // Re-read the live linked set immediately before unlink, with no await
                // gap: no session can become linked between protection and deletion.
                let v =
                    domain::remove(&home(p)?, &s(a[0])?, &s(a[1])?, &linked(p)?).map_err(|e| {
                        crate::node_fs_error::throw(p, &e.error, e.syscall, Some(&e.path), None)
                    })?;
                p.from_value(&multicc_core::js::from_serde(&v))
            }),
        ],
    )?)?;
    Ok(api.raw())
}
