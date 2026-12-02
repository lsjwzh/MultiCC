//! Native host bridge ports replacing the Batch 37 JS port modules:
//! - `src/native/ios-udid-ports.js`
//! - `src/native/release-history-ports.js`
//! - `plugins/bridges/telegram-client-adapter.js`
//! - `src/native/tui-chat-ports.js`
//! - `src/native/management-ports.js`
//! - `src/native/runtime-ports.js`
//! - `src/chat/turn-engine-ports.js`
pub(crate) mod errors;
mod ios_udid;
mod leaf_hosts;
mod management;
mod misc;
mod platform;
mod quota;
mod release_history;
mod runtime;
mod sqlite;
mod telegram;
mod tui_chat;
mod turn_engine;

use crate::event_push_ports::util::*;
use napi_derive::napi;
use std::ffi::CStr;

fn ports(p: L<'_>) -> Result<L<'_>> {
    p.get(c"ports")
}
fn binding(p: L<'_>) -> Result<L<'_>> {
    ports(p)?.get(c"binding")
}
fn native(p: L<'_>) -> Result<L<'_>> {
    ports(p)?.get(c"native")
}
fn process(p: L<'_>) -> Result<L<'_>> {
    ports(p)?.get(c"process")
}
fn require<'a>(p: L<'a>, name: &str) -> Result<L<'a>> {
    ports(p)?.get(c"require")?.call_plain(&[text(p, name)?])
}
fn state<'a>(p: L<'a>, pairs: &[(&str, L<'a>)]) -> Result<L<'a>> {
    let value = fields(p, pairs)?;
    value.set(c"ports", ports(p)?)?;
    Ok(value)
}
fn promise(p: L<'_>, executor: Action) -> Result<L<'_>> {
    p.global()?
        .get(c"Promise")?
        .construct(&[function(p, "", 2, 2, executor)?])
}
fn callbacks<'a>(p: L<'a>, a: &[L<'a>]) -> Result<()> {
    p.set(c"resolve", a[0])?;
    p.set(c"reject", a[1])?;
    Ok(())
}
fn no_op<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    undef(p)
}
fn timer<'a>(p: L<'a>, action: Action, delay: L<'a>) -> Result<L<'a>> {
    p.global()?
        .get(c"setTimeout")?
        .call_plain(&[function(p, "", 0, 0, action)?, delay])
}
fn clear_timer<'a>(p: L<'a>, key: &CStr) -> Result<()> {
    p.global()?
        .get(c"clearTimeout")?
        .call_plain(&[p.get(key)?])?;
    Ok(())
}
fn optional_call<'a>(receiver: L<'a>, key: &CStr, a: &[L<'a>]) -> Result<L<'a>> {
    if receiver.nullish()? {
        return undef(receiver);
    }
    let f = receiver.get(key)?;
    if f.nullish()? {
        undef(receiver)
    } else {
        f.call(receiver, a)
    }
}
fn unref(v: L<'_>) -> Result<()> {
    if !v.nullish()? {
        optional_call(v, c"unref", &[])?;
    }
    Ok(())
}
fn join_path<'a>(p: L<'a>, parts: &[L<'a>]) -> Result<L<'a>> {
    call(require(p, "node:path")?, c"join", parts)
}
fn finally<'a>(job: L<'a>, owner: L<'a>, action: Action) -> Result<L<'a>> {
    call(job, c"finally", &[function(owner, "", 0, 0, action)?])
}
fn getter<'a>(
    target: L<'a>,
    name: &'static str,
    owner: L<'a>,
    action: impl for<'b> Fn(L<'b>, &mut [L<'b>]) -> Result<L<'b>> + 'static,
) -> Result<()> {
    call(
        target.global()?.get(c"Object")?,
        c"defineProperty",
        &[
            target,
            text(target, name)?,
            fields(
                target,
                &[
                    ("get", function(owner, name, 0, 0, action)?),
                    ("enumerable", flag(target, true)?),
                    ("configurable", flag(target, true)?),
                ],
            )?,
        ],
    )?;
    Ok(())
}
fn numeric_left_add<'a>(left: L<'a>, other: L<'a>) -> Result<L<'a>> {
    if left.kind()? == sys::ValueType::napi_string || other.kind()? == sys::ValueType::napi_string {
        cat(left, &[left, other])
    } else {
        num(left, left.number()? + other.number()?)
    }
}

fn define_error_ctor<'a>(
    p: L<'a>,
    name: &'static CStr,
    length: f64,
    cb: sys::napi_callback,
) -> Result<L<'a>> {
    define_error_subclass(p, name, length, c"Error", cb)
}

fn define_error_subclass<'a>(
    p: L<'a>,
    name: &'static CStr,
    length: f64,
    base: &CStr,
    cb: sys::napi_callback,
) -> Result<L<'a>> {
    let env_raw = p.env();
    let mut raw_fn = std::ptr::null_mut();
    napi::check_status!(unsafe {
        sys::napi_create_function(
            env_raw,
            name.as_ptr(),
            name.to_bytes().len() as isize,
            cb,
            std::ptr::null_mut(),
            &mut raw_fn,
        )
    })?;
    let ctor = L::from_raw(env_raw, raw_fn);
    let obj_ctor = p.global()?.get(c"Object")?;
    let err_ctor = p.global()?.get(base)?;
    call(
        obj_ctor,
        c"defineProperty",
        &[
            ctor,
            text(p, "length")?,
            fields(
                p,
                &[
                    ("value", num(p, length)?),
                    ("writable", flag(p, false)?),
                    ("enumerable", flag(p, false)?),
                    ("configurable", flag(p, true)?),
                ],
            )?,
        ],
    )?;
    configure_class_base(ctor, err_ctor)?;
    Ok(ctor)
}

fn configure_class_base<'a>(ctor: L<'a>, base: L<'a>) -> Result<()> {
    let p = ctor;
    let obj_ctor = p.global()?.get(c"Object")?;
    let proto = ctor.get(c"prototype")?;
    call(
        obj_ctor,
        c"setPrototypeOf",
        &[proto, base.get(c"prototype")?],
    )?;
    call(obj_ctor, c"setPrototypeOf", &[ctor, base])?;
    call(
        obj_ctor,
        c"defineProperty",
        &[
            proto,
            text(p, "constructor")?,
            fields(
                p,
                &[
                    ("value", ctor),
                    ("writable", flag(p, true)?),
                    ("enumerable", flag(p, false)?),
                    ("configurable", flag(p, true)?),
                ],
            )?,
        ],
    )?;
    Ok(())
}

fn run_error_ctor<const N: usize>(
    env: sys::napi_env,
    info: sys::napi_callback_info,
    init: impl for<'a> FnOnce(L<'a>, &[L<'a>; N], L<'a>) -> Result<L<'a>>,
) -> sys::napi_value {
    run_error_ctor_with_target::<N>(env, info, |anchor, args, target| {
        init(anchor, args, target.get(c"prototype")?)
    })
}

pub(crate) fn run_error_ctor_with_target<const N: usize>(
    env: sys::napi_env,
    info: sys::napi_callback_info,
    init: impl for<'a> FnOnce(L<'a>, &[L<'a>; N], L<'a>) -> Result<L<'a>>,
) -> sys::napi_value {
    let exec = || -> Result<sys::napi_value> {
        let mut argc = N;
        let mut raw_args = [std::ptr::null_mut(); N];
        napi::check_status!(unsafe {
            sys::napi_get_cb_info(
                env,
                info,
                &mut argc,
                raw_args.as_mut_ptr(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        })?;
        let mut undef_raw = std::ptr::null_mut();
        napi::check_status!(unsafe { sys::napi_get_undefined(env, &mut undef_raw) })?;
        let mut args = [L::from_raw(env, undef_raw); N];
        for i in 0..argc.min(N) {
            args[i] = L::from_raw(env, raw_args[i]);
        }
        let mut new_target_raw = std::ptr::null_mut();
        napi::check_status!(unsafe { sys::napi_get_new_target(env, info, &mut new_target_raw) })?;
        let anchor = L::from_raw(env, undef_raw);
        if new_target_raw.is_null() {
            return Err(anchor.type_error("Class constructor cannot be invoked without 'new'"));
        }
        Ok(init(anchor, &args, L::from_raw(env, new_target_raw))?.raw())
    };
    match exec() {
        Ok(v) => v,
        Err(err) => {
            let mut pending = false;
            let _ = unsafe { sys::napi_is_exception_pending(env, &mut pending) };
            if !pending {
                let msg = std::ffi::CString::new(err.reason.as_str()).unwrap_or_default();
                let _ = unsafe { sys::napi_throw_error(env, std::ptr::null(), msg.as_ptr()) };
            }
            std::ptr::null_mut()
        }
    }
}

fn anchor<'a>(env: &'a Env, ports_arg: Unknown<'a>) -> Result<L<'a>> {
    let p = L::new(env, ports_arg);
    fields(p, &[("ports", p)])
}

#[napi]
pub fn host_ios_udid_ports(env: Env, ports_arg: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(ios_udid::create(anchor(&env, ports_arg)?)?.raw())
}

#[napi]
pub fn host_release_history_ports(env: Env, ports_arg: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(release_history::create(anchor(&env, ports_arg)?)?.raw())
}

#[napi]
pub fn host_telegram_client_adapter(env: Env, ports_arg: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(telegram::create(anchor(&env, ports_arg)?)?.raw())
}

#[napi]
pub fn host_tui_chat_ports(env: Env, ports_arg: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(tui_chat::create(anchor(&env, ports_arg)?)?.raw())
}

#[napi]
pub fn host_chat_turn_engine(env: Env, ports_arg: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(turn_engine::create(anchor(&env, ports_arg)?)?.raw())
}

#[napi]
pub fn host_install_management_ports(
    env: Env,
    ports_arg: Unknown<'_>,
    expose: Unknown<'_>,
) -> Result<sys::napi_value> {
    Ok(management::install(anchor(&env, ports_arg)?, L::new(&env, expose))?.raw())
}

#[napi]
pub fn host_install_runtime_ports(
    env: Env,
    ports_arg: Unknown<'_>,
    expose: Unknown<'_>,
) -> Result<sys::napi_value> {
    Ok(runtime::install(anchor(&env, ports_arg)?, L::new(&env, expose))?.raw())
}

#[napi]
pub fn host_install_platform_ports(
    env: Env,
    ports_arg: Unknown<'_>,
    expose: Unknown<'_>,
) -> Result<sys::napi_value> {
    Ok(platform::install(anchor(&env, ports_arg)?, L::new(&env, expose))?.raw())
}

#[napi]
pub fn host_sqlite_driver(env: Env, ports_arg: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(sqlite::create(anchor(&env, ports_arg)?)?.raw())
}
