//! CommonJS facade over the employee store and its worker-backed methods.
use crate::host_api::*;
use napi_derive::napi;
use std::ffi::CStr;

fn invoke<'a>(
    p: L<'a>,
    method: &CStr,
    args: impl FnOnce() -> Result<Vec<L<'a>>>,
) -> Result<Option<L<'a>>> {
    let addon = p.get(c"addon")?;
    let method = addon.get(method)?;
    if !callable(method)? {
        return Ok(None);
    }
    let mut inputs = vec![p.get(c"dbPath")?.call_plain(&[])?];
    inputs.extend(args()?);
    Ok(Some(method.call(addon, &inputs)?))
}

fn parse<'a>(p: L<'a>, value: L<'a>) -> Result<L<'a>> {
    match p.catch(|| json_call(p, c"parse", value))? {
        Some(parsed) => Ok(parsed),
        None => null(p),
    }
}

fn number<'a>(p: L<'a>, value: L<'a>) -> Result<L<'a>> {
    call(p.global()?, c"Number", &[value])
}

fn count<'a>(p: L<'a>, raw: Option<L<'a>>) -> Result<L<'a>> {
    match raw {
        Some(value) => number(p, fallback(value, V::Number(0.))?),
        None => num(p, 0.),
    }
}

fn clock<'a>(p: L<'a>, value: L<'a>) -> Result<L<'a>> {
    if value.undefined()? {
        call(p.global()?.get(c"Date")?, c"now", &[])
    } else {
        Ok(value)
    }
}

fn get<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    if a[0].kind()? != sys::ValueType::napi_string || !a[0].truthy()? {
        return null(p);
    }
    match invoke(p, c"employeeGet", || Ok(vec![a[0]]))? {
        Some(value) => parse(p, value),
        None => null(p),
    }
}

fn skill_policy<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(p, || {
        let addon = p.get(c"addon")?;
        let method = addon.get(c"employeeSkillPolicyAsync")?;
        let path = p.get(c"dbPath")?.call_plain(&[])?;
        let id = string(a[0])?;
        if !callable(method)? {
            return Err(p.type_error("native.employeeSkillPolicyAsync is not a function"));
        }
        let result = method.call(addon, &[path, id])?;
        then(result, p, |p, a| json_call(p, c"parse", a[0]))
    })
}

fn unavailable_defaults(p: L<'_>) -> Result<L<'_>> {
    fields(
        p,
        &[
            ("ok", flag(p, false)?),
            ("code", text(p, "employee_native_unavailable")?),
            ("status", num(p, 503.)?),
        ],
    )
}

fn parse_defaults<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let parsed = parse(p, a[0])?;
    if parsed.truthy()? {
        Ok(parsed)
    } else {
        unavailable_defaults(p)
    }
}

fn defaults_args<'a>(p: L<'a>, args: &[L<'a>]) -> Result<Vec<L<'a>>> {
    let runtime = if args[1].truthy()? {
        args[1]
    } else {
        fields(p, &[])?
    };
    Ok(vec![string(args[0])?, json_call(p, c"stringify", runtime)?])
}

fn task_defaults<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    match invoke(p, c"employeeTaskDefaults", || defaults_args(p, a))? {
        Some(value) => parse_defaults(p, &mut [value]),
        None => unavailable_defaults(p),
    }
}

fn task_defaults_async<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(p, || {
        match invoke(p, c"employeeTaskDefaultsAsync", || defaults_args(p, a))? {
            Some(value) => then(value, p, parse_defaults),
            None => unavailable_defaults(p),
        }
    })
}

fn heartbeat<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let now = clock(p, a[1])?;
    count(
        p,
        invoke(p, c"employeeHeartbeatLocks", || {
            Ok(vec![string(a[0])?, number(p, now)?])
        })?,
    )
}

fn acquire<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let now = clock(p, a[3])?;
    if !a[2].truthy()? {
        return fields(p, &[("ok", flag(p, true)?), ("leases", array(p)?)]);
    }
    if let Some(value) = invoke(p, c"employeeAcquireLocks", || {
        Ok(vec![
            string(fallback(a[0], V::from(""))?)?,
            string(fallback(a[1], V::from(""))?)?,
            string(a[2])?,
            number(p, now)?,
        ])
    })? {
        let parsed = parse(p, value)?;
        if parsed.truthy()? {
            return Ok(parsed);
        }
    }
    fields(
        p,
        &[
            ("ok", flag(p, false)?),
            ("code", text(p, "employee_native_unavailable")?),
            ("backpressure", flag(p, false)?),
        ],
    )
}

fn release<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let now = clock(p, a[2])?;
    if !a[0].truthy()? {
        return num(p, 0.);
    }
    count(
        p,
        invoke(p, c"employeeReleaseLocks", || {
            Ok(vec![
                string(a[0])?,
                flag(p, a[1].truthy()?)?,
                number(p, now)?,
            ])
        })?,
    )
}

fn recover_locks<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let now = clock(p, a[0])?;
    count(
        p,
        invoke(p, c"employeeRecoverLocks", || {
            Ok(vec![
                number(p, now)?,
                flag(p, a[1].undefined()? || a[1].truthy()?)?,
            ])
        })?,
    )
}

fn suggestion<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let result = invoke(p, c"employeeCreateSuggestion", || {
        a.iter()
            .map(|&arg| string(fallback(arg, V::from(""))?))
            .collect()
    })?;
    let Some(result) = result else {
        return fields(
            p,
            &[("ok", flag(p, false)?), ("code", text(p, "unavailable")?)],
        );
    };
    let parsed = parse(p, result)?;
    if parsed.truthy()? {
        Ok(parsed)
    } else {
        fields(p, &[("ok", flag(p, false)?)])
    }
}

#[napi]
pub fn employee_store_ports(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(defaulted_methods(
        p,
        &[
            ("skillPolicy", 1, 1, skill_policy),
            ("get", 1, 1, get),
            ("epoch", 0, 0, |p, _| {
                count(p, invoke(p, c"employeeEpoch", || Ok(vec![]))?)
            }),
            ("taskDefaults", 2, 2, task_defaults),
            ("taskDefaultsAsync", 2, 2, task_defaults_async),
            ("heartbeatLocks", 1, 2, heartbeat),
            ("acquireLocks", 3, 4, acquire),
            ("releaseLocks", 1, 3, release),
            ("recoverLocks", 0, 2, recover_locks),
            ("createSuggestion", 4, 4, suggestion),
        ],
    )?
    .raw())
}
