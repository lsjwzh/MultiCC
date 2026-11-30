//! Bind the background-task owner to the host SDK and its single wakeup timer.
use crate::host_api::*;
use napi_derive::napi;

fn arm(s: L<'_>) -> Result<()> {
    let deps = s.get(c"deps")?;
    let timer = s.get(c"timer")?;
    if timer.truthy()? {
        deps.get(c"clearTimer")?.call_plain(&[timer])?;
        s.set(c"timer", null(s)?)?;
    }
    let owner = s.get(c"owner")?;
    let scheduler = s.get(c"scheduler")?;
    call(
        scheduler,
        c"schedule",
        &[owner, deps, s.get(c"wake")?, s.get(c"setHandle")?],
    )?;
    Ok(())
}

fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let input = default_object(a[0])?;
    let deps = fields(p, &[])?;
    for key in [
        c"broadcast",
        c"observeTask",
        c"noteBgResultInjected",
        c"deliverSystem",
        c"readFile",
        c"realpath",
        c"tmpdir",
        c"getuid",
        c"setTimer",
        c"clearTimer",
        c"now",
    ] {
        let value = input.get(key)?;
        if !callable(value)? {
            return Err(p.type_error(&format!(
                "createBackgroundTaskRuntime: {} is required",
                key.to_string_lossy()
            )));
        }
        deps.set(key, value)?;
    }
    for key in [c"fetchTaskOutput", c"stopTask", c"logger"] {
        deps.set(key, input.get(key)?)?;
    }
    let config = pick(
        input,
        &[
            c"progressThrottleMs",
            c"dedupTtlMs",
            c"livenessTtlMs",
            c"mainToolUseCap",
            c"outputCap",
            c"completionWindowMs",
        ],
    )?;
    let file = input.get(c"settledNudgeFile")?;
    config.set(
        c"settledNudgeFile",
        if file.undefined()? {
            p.get(c"defaultLedger")?.call_plain(&[])?
        } else {
            file
        },
    )?;
    let owner = p
        .get(c"native")?
        .get(c"RustBackgroundTasks")?
        .construct(&[config])?;
    let s = fields(p, &[("deps", deps), ("owner", owner), ("timer", null(p)?)])?;
    let rearm = function(s, "arm", 0, 0, |s, _| {
        arm(s)?;
        undef(s)
    })?;
    let scheduler = p.get(c"makePorts")?.call_plain(&[deps, owner, rearm])?;
    s.set(c"scheduler", scheduler)?;
    s.set(c"ports", scheduler.get(c"ports")?)?;
    s.set(
        c"setHandle",
        function(s, "setHandle", 1, 1, |s, a| {
            s.set(c"timer", a[0])?;
            undef(s)
        })?,
    )?;
    s.set(
        c"wake",
        function(s, "wake", 0, 0, |s, _| {
            s.set(c"timer", null(s)?)?;
            call(s.get(c"scheduler")?, c"tick", &[])?;
            arm(s)?;
            undef(s)
        })?,
    )?;
    let api = fields(p, &[])?;
    for (key, name, n, ports, rearm) in [
        (c"handleEvent", "handleEvent", 3, true, true),
        (
            c"recordMainToolUseId",
            "recordMainToolUseId",
            2,
            false,
            false,
        ),
        (
            c"markTaskOutputAwaiting",
            "markTaskOutputAwaiting",
            2,
            true,
            false,
        ),
        (
            c"hasLiveBackgroundTasks",
            "hasLiveBackgroundTasks",
            1,
            true,
            false,
        ),
        (
            c"hasProcessBackgroundTasks",
            "hasProcessBackgroundTasks",
            1,
            true,
            false,
        ),
        (
            c"backgroundSilenceMs",
            "backgroundSilenceMs",
            2,
            true,
            false,
        ),
        (
            c"listActiveBackgroundTasks",
            "listActiveBackgroundTasks",
            1,
            true,
            false,
        ),
        (c"reapSessionShadows", "reapSessionShadows", 2, true, true),
        (c"stopForInsert", "stopForInsert", 1, true, true),
        (c"takeStoppedNote", "takeStoppedNote", 1, false, false),
        (c"stopSession", "stopSession", 1, false, true),
        (c"stopAll", "stopAll", 0, false, true),
    ] {
        api.set(
            key,
            function(s, name, n, n, move |s, args| {
                let mut values = Vec::with_capacity(n + usize::from(ports));
                if ports {
                    values.push(s.get(c"ports")?);
                }
                if key == c"backgroundSilenceMs" && args[1].undefined()? {
                    args[1] = null(s)?;
                }
                values.extend_from_slice(args);
                let result = call(s.get(c"owner")?, key, &values)?;
                if rearm {
                    arm(s)?;
                }
                Ok(result)
            })?,
        )?;
    }
    api.freeze()
}

#[napi]
pub fn background_runtime_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(
        defaulted_methods(p, &[("createBackgroundTaskRuntime", 0, 1, create)])?
            .freeze()?
            .raw(),
    )
}
