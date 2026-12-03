use crate::{
    host_api::*,
    host_bridge_ports::{errors, run_error_ctor_with_target},
};
use multicc_core::js::JsString;
use napi::bindgen_prelude::ToNapiValue;
use napi_derive::napi;

fn store_error<'a>(
    p: L<'a>,
    target: L<'a>,
    args: &[L<'a>; 2],
    name: &str,
    code: &str,
) -> Result<L<'a>> {
    let meta = with_default(args[1], fields(p, &[])?)?;
    let instance = errors::reflect_construct(p.global()?.get(c"Error")?, target, &[args[0]])?;
    instance.assign(c"name", text(p, name)?)?;
    instance.assign(c"code", text(p, code)?)?;
    call(p.global()?.get(c"Object")?, c"assign", &[instance, meta])?;
    Ok(instance)
}

unsafe extern "C" fn corrupt_ctor(
    env: sys::napi_env,
    info: sys::napi_callback_info,
) -> sys::napi_value {
    run_error_ctor_with_target::<2>(env, info, |p, args, target| {
        store_error(
            p,
            target,
            args,
            "OrchestrationStoreCorruptError",
            "ORCHESTRATION_STORE_CORRUPT",
        )
    })
}

unsafe extern "C" fn sqlite_ctor(
    env: sys::napi_env,
    info: sys::napi_callback_info,
) -> sys::napi_value {
    run_error_ctor_with_target::<2>(env, info, |p, args, target| {
        store_error(
            p,
            target,
            args,
            "OrchestrationSqliteError",
            "ORCHESTRATION_SQLITE_ERROR",
        )
    })
}

#[napi]
pub fn orchestration_corrupt_error_class(env: Env) -> Result<sys::napi_value> {
    let p = L::new(&env, env.get_global()?.into_unknown(&env)?);
    Ok(errors::class(
        p,
        c"OrchestrationStoreCorruptError",
        1.,
        c"Error",
        Some(corrupt_ctor),
    )?
    .raw())
}

#[napi]
pub fn orchestration_sqlite_error_classes(env: Env) -> Result<sys::napi_value> {
    let p = L::new(&env, env.get_global()?.into_unknown(&env)?);
    let base = errors::class(
        p,
        c"OrchestrationSqliteError",
        1.,
        c"Error",
        Some(sqlite_ctor),
    )?;
    let conflict = errors::stateful_class(
        base,
        base,
        c"OrchestrationSqliteConflictError",
        3.,
        |base, target, args| {
            let file = errors::argument(base, args, 0)?;
            let expected = errors::argument(base, args, 1)?;
            let actual = errors::argument(base, args, 2)?;
            let message = JsString::concat(&[
                &"orchestration SQLite revision changed concurrently in ".into(),
                &file.coerce_string()?,
                &" (expected ".into(),
                &expected.coerce_string()?,
                &", found ".into(),
                &actual.coerce_string()?,
                &")".into(),
            ]);
            let meta = fields(
                base,
                &[
                    ("file", file),
                    ("expectedRevision", expected),
                    ("actualRevision", actual),
                ],
            )?;
            let instance = errors::reflect_construct(
                base,
                target,
                &[base.from_value(&V::String(message))?, meta],
            )?;
            instance.assign(c"name", text(base, "OrchestrationSqliteConflictError")?)?;
            instance.assign(c"code", text(base, "ORCHESTRATION_SQLITE_CONFLICT")?)?;
            instance.assign(c"retryable", flag(base, true)?)?;
            Ok(instance)
        },
    )?;
    Ok(fields(
        p,
        &[
            ("OrchestrationSqliteError", base),
            ("OrchestrationSqliteConflictError", conflict),
        ],
    )?
    .raw())
}
