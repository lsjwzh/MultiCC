//! Dispatch, queue diagnostics and task retention share one ordered veto list.
use crate::{host_methods::function, route_response::*};
use napi_derive::napi;

fn workspace_occupied<'a>(lookup: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let admission = lookup.call_plain(&[])?;
    if admission.nullish()? || !call(admission, c"occupied", &[id])?.truthy()? {
        return flag(lookup, false);
    }
    let workspace = call(admission, c"identify", &[id])?;
    if workspace.truthy()? && !call(admission, c"hasActiveLease", &[id])?.truthy()? {
        let reason = call(admission, c"capacityReason", &[workspace.get(c"id")?])?;
        if reason.is_string("workspace_execution_capacity")?
            || reason.is_string("workspace_restore_capacity")?
        {
            return Ok(reason);
        }
    }
    flag(lookup, true)
}

#[napi]
pub fn create_dispatch_busy_reasons(env: Env, probes: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(reasons_fn(L::new(&env, probes))?.raw())
}

#[napi]
pub fn create_dispatch_busy_checks(env: Env, probes: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, probes);
    let reasons = reasons_fn(p)?;
    let busy = function(reasons, "dispatchTargetBusy", 1, 1, |reasons, a| {
        let result = reasons.call_plain(a)?;
        flag(reasons, result.get(c"length")?.number()? > 0.0)
    })?;
    Ok(fields(
        p,
        &[
            ("dispatchTargetBusyReasons", reasons),
            ("dispatchTargetBusy", busy),
        ],
    )?
    .raw())
}

fn reasons_fn(probes: L<'_>) -> Result<L<'_>> {
    function(probes, "dispatchTargetBusyReasons", 1, 1, |probes, args| {
        let id = args[0];
        let workspace_admission = probes.get(c"workspaceAdmission")?;
        let reasons = probes.from_value(&V::Array(Vec::new()))?;
        let mut count = 0;
        for (key, busy, failed) in [
            (
                c"occupied",
                "workspace_occupied",
                "workspace_occupied_check_failed",
            ),
            (c"runActive", "run_active", "run_active_check_failed"),
            (c"leased", "repo_lease", "repo_lease_check_failed"),
            (
                c"shellBusy",
                "task_shell_workspace_busy",
                "task_shell_busy_check_failed",
            ),
        ] {
            let outcome = if key == c"occupied" && !workspace_admission.undefined()? {
                workspace_occupied(workspace_admission, id)
            } else {
                probes.get(key)?.call_plain(&[id])
            };
            let reason = match outcome {
                Ok(result)
                    if key == c"occupied"
                        && result.kind()? == sys::ValueType::napi_string
                        && result.truthy()? =>
                {
                    result
                }
                Ok(result) if result.truthy()? => text(probes, busy)?,
                Ok(_) => continue,
                Err(_) => {
                    let cause = probes.exception_value()?;
                    if key == c"occupied" {
                        if let Some(cause) = cause {
                            fallback(cause.optional(c"code")?, V::from(failed))?
                        } else {
                            text(probes, failed)?
                        }
                    } else {
                        text(probes, failed)?
                    }
                }
            };
            reasons.set_element(count, reason)?;
            count += 1;
        }
        // A hint explains an existing veto. Its absence or failure cannot block delivery.
        if count > 0 {
            if let Some(hint) = probes.catch(|| probes.get(c"stuckHint")?.call_plain(&[id]))? {
                if hint.truthy()? {
                    reasons.set_element(count, hint)?;
                }
            }
        }
        Ok(reasons)
    })
}
