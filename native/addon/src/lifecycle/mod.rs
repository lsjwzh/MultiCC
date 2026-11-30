//! Shutdown and DNS-SD lifecycles for the Node host. Timers, promises and mutable
//! session objects stay in their original isolate while Rust owns sequencing.
use crate::host_api::*;
use napi_derive::napi;
use std::ffi::CStr;

mod close;
mod discovery;
mod host;
mod partial;
mod shutdown;

fn noop<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    undef(s)
}
fn date_now(s: L<'_>) -> Result<f64> {
    call(s.global()?.get(c"Date")?, c"now", &[])?.number()
}
fn promise<'a>(s: L<'a>, key: &CStr, value: L<'a>) -> Result<L<'a>> {
    call(s.global()?.get(c"Promise")?, key, &[value])
}
fn timer<'a>(s: L<'a>, key: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    s.global()?.get(key)?.call_plain(args)
}
fn report<'a>(logger: L<'a>, key: &CStr, message: &str) -> Result<L<'a>> {
    call(logger, key, &[text(logger, message)?])
}
fn error_message(error: L<'_>) -> Result<String> {
    fold_string(if error.truthy()? {
        error.get(c"message")?
    } else {
        error
    })
}
fn list<'a>(s: L<'a>, values: &[L<'a>]) -> Result<L<'a>> {
    let group = array(s)?;
    for (i, value) in values.iter().enumerate() {
        group.set_element(i as u32, *value)?;
    }
    Ok(group)
}
fn race_timeout<'a>(work: L<'a>, ms: f64) -> Result<L<'a>> {
    let state = fields(work, &[("ms", num(work, ms)?)])?;
    let executor = function(state, "", 2, 2, |s, a| {
        let t = timer(
            s,
            c"setTimeout",
            &[a[0], s.get(c"ms")?, text(s, "timeout")?],
        )?;
        s.set(c"timer", t)?;
        undef(s)
    })?;
    let timeout = work.global()?.get(c"Promise")?.construct(&[executor])?;
    let race = promise(work, c"race", list(work, &[work, timeout])?)?;
    call(
        race,
        c"finally",
        &[function(state, "", 0, 0, |s, _| {
            timer(s, c"clearTimeout", &[s.get(c"timer")?])
        })?],
    )
}
#[napi]
pub fn lifecycle_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let api = defaulted_methods(
        p,
        &[
            ("createHostLifecycle", 1, 1, host::create),
            ("createShutdownCoordinator", 0, 1, shutdown::create),
            ("createLanDiscoveryRuntime", 0, 1, discovery::create),
            ("eligibilityFailure", 0, 1, discovery::eligibility),
            ("instanceName", 1, 1, discovery::instance_name),
            ("serviceOptions", 2, 2, discovery::service_options),
        ],
    )?;
    for (name, ms) in [
        (c"SHUTDOWN_GRACE_MS", 60000.),
        (c"DEFAULT_GRACE_MS", 60000.),
        (c"DEFAULT_TOTAL_BUDGET_MS", 70000.),
        (c"FINAL_FLUSH_RESERVE_MS", 10000.),
        (c"CLOSER_RESERVE_MS", 5000.),
    ] {
        api.set(name, num(p, ms)?)?;
    }
    api.set(c"SERVICE_TYPE", text(p, "multicc")?)?;
    api.set(c"SERVICE_PROTOCOL", text(p, "tcp")?)?;
    api.set(c"SERVICE_TXT", discovery::txt(p)?.freeze()?)?;
    Ok(api.raw())
}
