//! Only collection enumeration propagates. A vanished child is skipped locally.
use crate::route_response::*;
use multicc_core::runtime_home_retention::{self, COLLECTIONS};
use napi::{
    bindgen_prelude::{AsyncTask, ToNapiValue},
    Task,
};
use napi_derive::napi;

pub struct SweepHomes {
    root: String,
    cutoff: f64,
}

impl Task for SweepHomes {
    type Output = u32;
    type JsValue = u32;

    fn compute(&mut self) -> Result<u32> {
        runtime_home_retention::sweep(self.root.as_ref(), self.cutoff)
            .map_err(|error| napi::Error::from_reason(error.to_string()))
    }

    fn resolve(&mut self, _: Env, removed: u32) -> Result<u32> {
        Ok(removed)
    }
}

pub(crate) fn sweep_async(root: L<'_>, cutoff: f64) -> Result<L<'_>> {
    let task = AsyncTask::new(SweepHomes {
        root: root.coerce_string()?.to_string_lossy(),
        cutoff,
    });
    let promise = unsafe { AsyncTask::to_napi_value(root.env(), task) }?;
    Ok(L::from_raw(root.env(), promise))
}

pub(crate) fn bounded_root<'a>(path: L<'a>, raw: L<'a>) -> Result<L<'a>> {
    let err = || raw.type_error("runtime homes janitor requires a bounded absolute root");
    if !call(path, c"isAbsolute", &[raw])?.truthy()? {
        return Err(err());
    }
    let root = call(path, c"resolve", &[raw])?;
    if root.equals(call(path, c"parse", &[root])?.get(c"root")?)? {
        return Err(err());
    }
    Ok(root)
}

#[napi]
pub fn host_start_runtime_home_sweep(
    env: Env,
    sweep: Unknown<'_>,
    set_interval: Unknown<'_>,
    track_timer: Unknown<'_>,
) -> Result<sys::napi_value> {
    let sweep = L::new(&env, sweep);
    sweep.call_plain(&[])?;
    let timer = L::new(&env, set_interval).call_plain(&[sweep, num(sweep, 6. * 3600. * 1000.)?])?;
    L::new(&env, track_timer).call_plain(&[timer])?;
    Ok(sweep.raw())
}

fn directory(p: L<'_>, path: L<'_>) -> Result<bool> {
    let stat = call(p, c"stat", &[path])?;
    Ok(!call(stat, c"isSymbolicLink", &[])?.truthy()?
        && call(stat, c"isDirectory", &[])?.truthy()?)
}
fn newest<'a>(p: L<'a>, home: L<'a>) -> Result<L<'a>> {
    let mut newest = num(p, 0.)?;
    p.catch(|| {
        newest = call(p, c"stat", &[home])?.get(c"mtimeMs")?;
        call(p, c"list", &[home])?.for_each(|name| {
            p.catch(|| {
                let child = call(p, c"join", &[home, name])?;
                let m = call(p, c"stat", &[child])?.get(c"mtimeMs")?;
                if call(p, c"newer", &[m, newest])?.truthy()? {
                    newest = m;
                }
                Ok(())
            })?;
            Ok(())
        })
    })?;
    Ok(newest)
}
#[napi]
pub fn runtime_home_ttl(days: f64) -> f64 {
    if days.is_finite() && days > 0. {
        days * 24. * 3600. * 1000.
    } else {
        0.
    }
}
#[napi]
pub fn sweep_runtime_homes(
    env: Env,
    ports: Unknown<'_>,
    root: Unknown<'_>,
    names: Unknown<'_>,
    cutoff: f64,
) -> Result<u32> {
    let p = L::new(&env, ports);
    let root = L::new(&env, root);
    let cutoff = num(p, cutoff)?;
    let mut removed = 0;
    L::new(&env, names).for_each(|name| {
        let dir = call(p, c"join", &[root, name])?;
        if p.catch(|| directory(p, dir))? != Some(true) {
            return Ok(());
        }
        call(p, c"list", &[dir])?.for_each(|entry| {
            let home = call(p, c"join", &[dir, entry])?;
            p.catch(|| {
                if directory(p, home)?
                    && !call(p, c"recent", &[newest(p, home)?, cutoff])?.truthy()?
                {
                    call(p, c"remove", &[home])?;
                    removed += 1;
                }
                Ok(())
            })?;
            Ok(())
        })
    })?;
    Ok(removed)
}

#[napi]
pub fn runtime_home_sweeper(
    env: Env,
    ports: Unknown<'_>,
    raw: Unknown<'_>,
    ttl: Unknown<'_>,
) -> Result<sys::napi_value> {
    use crate::host_methods::{arg, env as host_env, function};
    let p = L::new(&env, ports);
    let path = p.get(c"path")?;
    let raw = L::new(&env, raw);
    let root = bounded_root(path, raw)?;
    let ttl = runtime_home_ttl(L::new(&env, ttl).explicit_number()?);
    let names = V::Array(COLLECTIONS.into_iter().map(V::from).collect());
    let owner = fields(
        p,
        &[
            ("ports", p),
            ("root", root),
            ("names", p.from_value(&names)?),
        ],
    )?;
    Ok(function(owner, "sweep", 0, 0, move |ctx, _| {
        if ttl <= 0. {
            return num(ctx, 0.);
        }
        let p = ctx.get(c"ports")?;
        let root = ctx.get(c"root")?;
        let removed = sweep_runtime_homes(
            host_env(p),
            arg(p)?,
            arg(root)?,
            arg(ctx.get(c"names")?)?,
            call(p, c"now", &[])?.explicit_number()? - ttl,
        )?;
        if removed > 0 {
            let msg = multicc_core::js::JsString::concat(&[
                &format!(
                    "[multicc/runtime-homes] cleaned up {removed} stale CLI session home(s) under "
                )
                .as_str()
                .into(),
                &root.coerce_string()?,
            ]);
            call(p, c"log", &[p.from_value(&V::String(msg))?])?;
        }
        num(p, removed as f64)
    })?
    .raw())
}
