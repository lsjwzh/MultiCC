//! Native Error subclasses shared by factories and HTTP compatibility callers.
use super::util::*;
use std::{ffi::c_void, ptr};

pub(super) fn classes(p: L<'_>) -> Result<L<'_>> {
    let out = obj(p)?;
    for (kind, name, length) in [
        (1, "BusinessPushRequestError", 3.),
        (2, "BarkDeviceError", 1.),
        (3, "ChannelSubscriptionError", 2.),
    ] {
        let mut handle = ptr::null_mut();
        napi::check_status!(unsafe {
            sys::napi_create_function(
                p.env(),
                name.as_ptr().cast(),
                name.len() as isize,
                Some(construct),
                kind as *mut c_void,
                &mut handle,
            )
        })?;
        let ctor = L::from_raw(p.env(), handle);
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
        out.set_key(text(p, name)?, ctor)?;
    }
    Ok(out)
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
        let kind = data as usize;
        let name = match kind {
            1 => "BusinessPushRequestError",
            2 => "BarkDeviceError",
            _ => "ChannelSubscriptionError",
        };
        if target.is_null() {
            return Err(p.type_error(&format!(
                "Class constructor {name} cannot be invoked without 'new'"
            )));
        }
        let mut a = [p; 3];
        for i in 0..argc.min(3) {
            a[i] = L::from_raw(env, args[i]);
        }
        let message = match kind {
            1 => or(a[2], a[0])?,
            2 => a[0],
            _ => or(a[1], a[0])?,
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
        if kind == 1 {
            instance.set(c"name", text(p, name)?)?;
        }
        instance.set(c"code", a[0])?;
        if kind == 1 {
            instance.set(c"field", or(a[1], undef(p)?)?)?;
            instance.set(
                c"statusCode",
                num(
                    p,
                    if eq(a[0], "IDEMPOTENCY_KEY_REUSE")? {
                        409.
                    } else {
                        400.
                    },
                )?,
            )?;
        } else {
            instance.set(
                c"status",
                with_default(if kind == 2 { a[1] } else { a[2] }, num(p, 400.)?)?,
            )?;
        }
        Ok(instance.raw())
    };
    match run() {
        Ok(v) => v,
        Err(error) => {
            let e = Env::from_raw(env);
            let mut pending = false;
            unsafe {
                sys::napi_is_exception_pending(env, &mut pending);
            }
            if !pending {
                let _ = e.throw_error(&error.reason, None);
            }
            ptr::null_mut()
        }
    }
}

pub(super) fn failure<'a>(p: L<'a>, class: &str, args: &[L<'a>]) -> Result<napi::Error> {
    Ok(root(p)?
        .get(c"errors")?
        .get_key(text(p, class)?)?
        .construct(args)?
        .throw_error())
}
pub(super) fn bark(p: L<'_>, code: &str, status: f64) -> Result<napi::Error> {
    failure(p, "BarkDeviceError", &[text(p, code)?, num(p, status)?])
}
pub(super) fn channel(p: L<'_>, code: &str, message: &str, status: f64) -> Result<napi::Error> {
    failure(
        p,
        "ChannelSubscriptionError",
        &[text(p, code)?, text(p, message)?, num(p, status)?],
    )
}
pub(super) fn business(p: L<'_>, code: &str, field: Option<&str>) -> Result<napi::Error> {
    failure(
        p,
        "BusinessPushRequestError",
        &[
            text(p, code)?,
            if let Some(f) = field {
                text(p, f)?
            } else {
                undef(p)?
            },
        ],
    )
}
