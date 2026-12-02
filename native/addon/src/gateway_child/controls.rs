//! Gateway capabilities captured before the addon was loaded.
use crate::host_api::*;
use napi_derive::napi;

fn raise_sigint<'a>(process: L<'a>, platform: L<'a>) -> Result<L<'a>> {
    let signal = text(process, "SIGINT")?;
    if platform.is_string("win32")? {
        call(process, c"emit", &[signal, signal])?;
    } else {
        call(process, c"kill", &[process.get(c"pid")?, signal])?;
    }
    undef(process)
}

#[napi]
pub fn gateway_child_raise_sigint(
    env: Env,
    process: Unknown<'_>,
    platform: Unknown<'_>,
) -> Result<()> {
    raise_sigint(L::new(&env, process), L::new(&env, platform))?;
    Ok(())
}

#[napi]
pub fn gateway_child_watch_lifeline(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let process = p.get(c"process")?;
    let signal = p.get(c"signal")?;
    let signal = if signal.undefined()? {
        function(process, "raiseSigint", 0, 0, |process, _| {
            raise_sigint(process, process.get(c"platform")?)
        })?
    } else {
        signal
    };
    let has_handler = p.get(c"hasHandler")?;
    let has_handler = if has_handler.undefined()? {
        function(process, "hasSigintHandler", 0, 0, |process, _| {
            flag(
                process,
                call(process, c"listenerCount", &[text(process, "SIGINT")?])?.number()? > 0.,
            )
        })?
    } else {
        has_handler
    };
    let options = fields(
        p,
        &[
            ("logger", p.get(c"logger")?),
            ("signal", signal),
            ("hasHandler", has_handler),
            ("retryMs", with_default(p.get(c"retryMs")?, num(p, 1000.)?)?),
        ],
    )?;
    Ok(call(
        p.get(c"controls")?,
        c"watchLifeline",
        &[p.get(c"stdin")?, options],
    )?
    .raw())
}

#[napi]
pub fn gateway_child_control_ports(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(defaulted_methods(
        p,
        &[
            ("connectAuth", 1, 1, |p, a| {
                let auth = p.get(c"auth")?;
                call(
                    a[0],
                    c"connectGateway",
                    &[auth.get(c"port")?, auth.get(c"capability")?],
                )?;
                auth.assign(c"capability", text(p, "")?)?;
                undef(p)
            }),
            ("connectWorkspace", 3, 4, |p, a| {
                let source = p.get(c"source")?;
                let port = source.get(c"port")?;
                let capability = source.get(c"capability")?;
                if a[3].truthy()? {
                    call(
                        a[3],
                        c"connectWorkspaceGateway",
                        &[a[0], port, capability, a[1], a[2]],
                    )?;
                } else {
                    call(a[0], c"connectGateway", &[port, capability, a[1], a[2]])?;
                }
                source.assign(c"capability", text(p, "")?)?;
                undef(p)
            }),
            ("notifyCrossMachineEvent", 1, 2, |p, a| {
                let port = if a[1].truthy()? {
                    a[1]
                } else {
                    fallback(p.get(c"publicPort")?, V::Number(0.))?
                };
                let port = call(p.global()?, c"Number", &[port])?;
                let capability = p.get(c"crossMachineCapability")?;
                if !port.truthy()?
                    || !capability.truthy()?
                    || !a[0].optional(c"masterMachineId")?.truthy()?
                {
                    return resolved(flag(p, false)?);
                }
                let event = if a[0].kind()? == sys::ValueType::napi_string {
                    a[0]
                } else {
                    json_call(p, c"stringify", a[0])?
                };
                p.get(c"notify")?.call_plain(&[port, capability, event])
            }),
            ("watchLifeline", 2, 2, |p, a| {
                let lost = p.get(c"createLifeline")?.call_plain(&[a[1]])?;
                for event in ["end", "close", "error"] {
                    call(a[0], c"on", &[text(p, event)?, lost])?;
                }
                call(a[0], c"resume", &[])?;
                flag(p, true)
            }),
        ],
    )?
    .raw())
}
