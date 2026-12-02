//! Public Error subclass identities shared across all runtime port factories.
use super::*;
use std::{ffi::c_void, ptr};
const CLASSES: [(&str, f64); 4] = [
    ("ProviderRouterPortError", 2.),
    ("ProviderProxyAdmissionError", 0.),
    ("SecretToolError", 2.),
    ("RouterToolError", 2.),
];
pub(super) fn class(p: L<'_>, kind: usize) -> Result<L<'_>> {
    let owner = ports(p)?;
    let cache = owner.get(c"errorClasses")?;
    let cache = if cache.undefined()? {
        let cache = obj(p)?;
        owner.set(c"errorClasses", cache)?;
        cache
    } else {
        cache
    };
    let (name, length) = CLASSES[kind];
    let key = text(p, name)?;
    let cached = cache.get_key(key)?;
    if !cached.undefined()? {
        return Ok(cached);
    }
    let mut raw = ptr::null_mut();
    napi::check_status!(unsafe {
        sys::napi_create_function(
            p.env(),
            name.as_ptr().cast(),
            name.len() as isize,
            Some(construct),
            (kind + 1) as *mut c_void,
            &mut raw,
        )
    })?;
    let ctor = L::from_raw(p.env(), raw);
    let object = p.global()?.get(c"Object")?;
    call(
        object,
        c"defineProperty",
        &[
            ctor,
            text(p, "length")?,
            fields(p, &[("value", num(p, length)?)])?,
        ],
    )?;
    let prototype = ctor.get(c"prototype")?;
    let error = p.global()?.get(c"Error")?;
    call(
        object,
        c"setPrototypeOf",
        &[prototype, error.get(c"prototype")?],
    )?;
    call(object, c"setPrototypeOf", &[ctor, error])?;
    call(
        object,
        c"defineProperty",
        &[
            ctor,
            text(p, "prototype")?,
            fields(p, &[("value", prototype), ("writable", flag(p, false)?)])?,
        ],
    )?;
    cache.set_key(key, ctor)?;
    Ok(ctor)
}
unsafe extern "C" fn construct(
    env: sys::napi_env,
    info: sys::napi_callback_info,
) -> sys::napi_value {
    let run = || -> Result<sys::napi_value> {
        let mut argc = 3usize;
        let mut args = [ptr::null_mut(); 3];
        let mut data = ptr::null_mut();
        napi::check_status!(unsafe {
            sys::napi_get_cb_info(
                env,
                info,
                &mut argc,
                args.as_mut_ptr(),
                ptr::null_mut(),
                &mut data,
            )
        })?;
        let mut target = ptr::null_mut();
        let mut raw = ptr::null_mut();
        napi::check_status!(unsafe { sys::napi_get_new_target(env, info, &mut target) })?;
        napi::check_status!(unsafe { sys::napi_get_undefined(env, &mut raw) })?;
        let p = L::from_raw(env, raw);
        let kind = data as usize - 1;
        let (name, _) = CLASSES[kind];
        if target.is_null() {
            return Err(p.type_error(&format!(
                "Class constructor {name} cannot be invoked without 'new'"
            )));
        }
        let mut a = [p; 3];
        for i in 0..argc.min(3) {
            a[i] = L::from_raw(env, args[i]);
        }
        let detail = if kind == 1 {
            default_object(a[0])?
        } else {
            undef(p)?
        };
        let message = match kind {
            0 => a[0],
            1 => text(p, "provider route attempt is no longer active")?,
            _ => a[1],
        };
        let instance = call(
            p.global()?.get(c"Reflect")?,
            c"construct",
            &[
                p.global()?.get(c"Error")?,
                array_of(p, &[message])?,
                L::from_raw(env, target),
            ],
        )?;
        instance.assign(c"name", text(p, name)?)?;
        if kind == 0 {
            instance.assign(c"code", or(a[1], text(p, "PROVIDER_ROUTER_PORT_ERROR")?)?)?;
        } else if kind == 1 {
            instance.assign(c"code", text(p, "PROVIDER_PROXY_ADMISSION_REJECTED")?)?;
            for key in [c"providerId", c"sessionId", c"role", c"reason"] {
                if detail.get(key)?.truthy()? {
                    instance.assign(key, detail.get(key)?)?;
                }
            }
        } else {
            instance.assign(c"code", a[0])?;
            instance.assign(c"statusCode", with_default(a[2], num(p, 400.)?)?)?;
            instance.assign(
                if kind == 2 {
                    c"secretToolError"
                } else {
                    c"safe"
                },
                flag(p, true)?,
            )?;
            if kind == 3
                && contains(
                    strings(
                        p,
                        &[
                            "task_identity_mismatch",
                            "task_shell_route_required",
                            "idempotency_conflict",
                            "OPERATION_CONFLICT",
                            "invalid_arguments",
                            "task_deleted",
                            "task_archived",
                        ],
                    )?,
                    a[0],
                )?
            {
                instance.assign(c"retryable", flag(p, false)?)?;
            }
        }
        Ok(instance.raw())
    };
    match run() {
        Ok(value) => value,
        Err(error) => {
            let mut pending = false;
            unsafe {
                sys::napi_is_exception_pending(env, &mut pending);
            }
            if !pending {
                let _ = Env::from_raw(env).throw_error(&error.reason, None);
            }
            ptr::null_mut()
        }
    }
}
