//! Realm-local constructors and brands for the public error facade.
use super::*;
use crate::{
    host_api::{call, default_object, function},
    host_bridge_ports::errors::{argument, reflect_construct, stateful_class},
    host_methods::{arg, env as handle_env, raw},
};

fn options(value: L<'_>) -> Result<L<'_>> {
    let opts = default_object(value)?;
    if opts.nullish()? {
        return Err(opts.type_error("Cannot destructure null error options"));
    }
    Ok(opts)
}

fn brand<'a>(error: L<'a>, state: L<'a>) -> Result<L<'a>> {
    call(
        error.global()?.get(c"Object")?,
        c"defineProperty",
        &[
            error,
            state.get(c"brand")?,
            fields(error, &[("value", flag(error, true)?)])?,
        ],
    )
}

fn domain<'a>(s: L<'a>, target: L<'a>, a: &[L<'a>]) -> Result<L<'a>> {
    let kind = argument(s, a, 0)?;
    let message = argument(s, a, 1)?;
    let opts = options(argument(s, a, 2)?)?;
    let code = opts.get(c"code")?;
    let public = opts.get(c"publicMessage")?;
    let compatibility = opts.get(c"compatibility")?;
    let cause = opts.get(c"cause")?;
    let message = raw(
        s,
        domain_error_message(handle_env(s), arg(message)?, false)?,
    );
    let error = reflect_construct(s.get(c"base")?, target, &[message])?;
    domain_error_initialize(
        handle_env(s),
        arg(error)?,
        arg(kind)?,
        arg(code)?,
        arg(public)?,
        arg(compatibility)?,
        arg(cause)?,
    )?;
    brand(error, s)
}

fn infrastructure<'a>(s: L<'a>, target: L<'a>, a: &[L<'a>]) -> Result<L<'a>> {
    let message = argument(s, a, 0)?;
    let opts = options(argument(s, a, 1)?)?;
    let code = opts.get(c"code")?;
    let compatibility = opts.get(c"compatibility")?;
    let cause = opts.get(c"cause")?;
    let message = raw(s, domain_error_message(handle_env(s), arg(message)?, true)?);
    let error = reflect_construct(s.get(c"base")?, target, &[message])?;
    infrastructure_error_initialize(
        handle_env(s),
        arg(error)?,
        arg(code)?,
        arg(compatibility)?,
        arg(cause)?,
    )?;
    brand(error, s)
}

fn http<'a>(s: L<'a>, target: L<'a>, a: &[L<'a>]) -> Result<L<'a>> {
    let opts = options(argument(s, a, 0)?)?;
    let status = opts.get(c"status")?;
    let code = opts.get(c"code")?;
    let message = opts.get(c"message")?;
    let compatibility = opts.get(c"compatibility")?;
    let cause = opts.get(c"cause")?;
    let status = http_error_trusted_status(handle_env(s), arg(status)?)?;
    let message = raw(
        s,
        http_error_message(
            handle_env(s),
            status,
            arg(message)?,
            arg(s.get(c"sanitizePublicText")?)?,
        )?,
    );
    let error = reflect_construct(s.get(c"base")?, target, &[message])?;
    http_error_initialize(
        handle_env(s),
        arg(error)?,
        status,
        arg(code)?,
        arg(compatibility)?,
        arg(cause)?,
        arg(s)?,
    )?;
    brand(error, s)?.freeze()
}

fn make_state<'a>(base: L<'a>, name: &str) -> Result<L<'a>> {
    let symbol = base
        .global()?
        .get(c"Symbol")?
        .call_plain(&[text(base, name)?])?;
    fields(base, &[("base", base), ("brand", symbol)])
}

fn is_branded<'a>(state: L<'a>, name: &'static str) -> Result<L<'a>> {
    function(state, name, 1, 1, |p, a| {
        let value = a[0];
        flag(
            p,
            value.truthy()? && value.get_key(p.get(c"brand")?)?.is_true()?,
        )
    })
}

#[napi]
pub fn http_error_classes(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let base = p.global()?.get(c"Error")?;
    let d = make_state(base, "MultiCC.DomainError")?;
    let i = make_state(base, "MultiCC.InfrastructureError")?;
    let h = make_state(base, "MultiCC.HttpError")?;
    for key in [c"safeCode", c"sanitizeCompatibility", c"sanitizePublicText"] {
        h.set(key, p.get(key)?)?;
    }
    Ok(fields(
        p,
        &[
            (
                "DomainError",
                stateful_class(d, base, c"DomainError", 2., domain)?,
            ),
            (
                "InfrastructureError",
                stateful_class(i, base, c"InfrastructureError", 1., infrastructure)?,
            ),
            (
                "HttpError",
                stateful_class(h, base, c"HttpError", 0., http)?,
            ),
            ("isDomainError", is_branded(d, "isDomainError")?),
            (
                "isInfrastructureError",
                is_branded(i, "isInfrastructureError")?,
            ),
            ("isHttpError", is_branded(h, "isHttpError")?),
        ],
    )?
    .raw())
}
