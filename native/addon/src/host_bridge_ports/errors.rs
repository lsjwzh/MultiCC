//! Error subclasses exported by the runtime facades.
use super::*;

fn class<'a>(
    p: L<'a>,
    name: &'static CStr,
    length: f64,
    base: &CStr,
    callback: sys::napi_callback,
) -> Result<L<'a>> {
    let ctor = define_error_subclass(p, name, length, base, callback)?;
    call(
        p.global()?.get(c"Object")?,
        c"defineProperty",
        &[
            ctor,
            text(p, "prototype")?,
            fields(p, &[("writable", flag(p, false)?)])?,
        ],
    )?;
    Ok(ctor)
}

fn construct<'a>(
    p: L<'a>,
    base: &CStr,
    name: &str,
    message: L<'a>,
    new_target: L<'a>,
) -> Result<L<'a>> {
    let global = p.global()?;
    let args = array(p)?;
    args.set_element(0, message)?;
    let error = call(
        global.get(c"Reflect")?,
        c"construct",
        &[global.get(base)?, args, new_target],
    )?;
    error.assign(c"name", text(p, name)?)?;
    Ok(error)
}

pub(crate) fn provider_attempt(p: L<'_>) -> Result<L<'_>> {
    class(
        p,
        c"ProviderAttemptError",
        2.,
        c"Error",
        Some(provider_attempt_ctor),
    )
}

unsafe extern "C" fn provider_attempt_ctor(
    env: sys::napi_env,
    info: sys::napi_callback_info,
) -> sys::napi_value {
    run_error_ctor_with_target::<2>(env, info, |p, a, target| {
        let error = construct(p, c"Error", "ProviderAttemptError", a[0], target)?;
        error.assign(
            c"code",
            fallback(a[1], V::from("PROVIDER_ATTEMPT_INVALID"))?,
        )?;
        Ok(error)
    })
}

pub(crate) fn turn_request(p: L<'_>) -> Result<L<'_>> {
    class(
        p,
        c"TurnRequestError",
        2.,
        c"TypeError",
        Some(turn_request_ctor),
    )
}

unsafe extern "C" fn turn_request_ctor(
    env: sys::napi_env,
    info: sys::napi_callback_info,
) -> sys::napi_value {
    run_error_ctor_with_target::<2>(env, info, |p, a, target| {
        let error = construct(p, c"TypeError", "TurnRequestError", a[1], target)?;
        error.assign(c"code", a[0])?;
        Ok(error)
    })
}

pub(crate) fn outbox_conflict(p: L<'_>) -> Result<L<'_>> {
    class(
        p,
        c"OutboxConflictError",
        1.,
        c"Error",
        Some(outbox_conflict_ctor),
    )
}

unsafe extern "C" fn outbox_conflict_ctor(
    env: sys::napi_env,
    info: sys::napi_callback_info,
) -> sys::napi_value {
    run_error_ctor_with_target::<1>(env, info, |p, a, target| {
        let message = cat(
            p,
            &[
                text(p, "outbox item ")?,
                a[0],
                text(p, " already exists with different content")?,
            ],
        )?;
        let error = construct(p, c"Error", "OutboxConflictError", message, target)?;
        error.assign(c"code", text(p, "OUTBOX_PAYLOAD_CONFLICT")?)?;
        error.assign(c"statusCode", num(p, 409.)?)?;
        error.assign(c"outboxId", a[0])?;
        Ok(error)
    })
}
