//! Vault operation validation and response projection. Process handles and
//! WHATWG response readers are provided by the Node compatibility host.
mod http;
mod redaction;
mod run;

use crate::event_push_ports::util::*;
use napi_derive::napi;
use std::ffi::CStr;

const COLLECT_CAP: f64 = 2. * 1024. * 1024.;
const PLACEHOLDER: &str = r"\{\{secret:([A-Za-z_][A-Za-z0-9_]{0,63})\}\}";

fn tool_error<T>(p: L<'_>, code: &str, message: &str, status: u32) -> Result<T> {
    Err(root(p)?
        .get(c"SecretToolError")?
        .construct(&[text(p, code)?, text(p, message)?, num(p, status.into())?])?
        .throw_error())
}
fn invalid<T>(p: L<'_>, message: &str) -> Result<T> {
    tool_error(p, "invalid_arguments", message, 400)
}
fn reject_unknown(p: L<'_>, args: L<'_>, allowed: &[&str]) -> Result<()> {
    keys(args)?.for_each(|key| {
        let key = s(key)?;
        if !allowed.contains(&key.as_str()) {
            return invalid(p, &format!("{key} is not accepted by this tool"));
        }
        Ok(())
    })
}
fn timeout(p: L<'_>, args: L<'_>, default: f64, max: u32) -> Result<f64> {
    let v = args.get(c"timeout_seconds")?;
    if v.undefined()? {
        return Ok(default);
    }
    if let Some(seconds) = v.number_value()? {
        if seconds.fract() == 0. && (1. ..=f64::from(max)).contains(&seconds) {
            return Ok(seconds);
        }
    }
    invalid(
        p,
        &format!("timeout_seconds must be an integer in 1..{max}"),
    )
}
fn port<'a>(p: L<'a>, key: &CStr) -> Result<L<'a>> {
    with_default(p.get(c"config")?.get(key)?, root(p)?.get(key)?)
}
fn resolve_entries<'a>(p: L<'a>, names: L<'a>) -> Result<L<'a>> {
    let entries = array(p)?;
    let mut missing = Vec::new();
    names.for_each(|name| {
        let resolved = call(p.get(c"config")?.get(c"vault")?, c"reveal", &[name])?;
        let value = resolved.optional(c"entry")?.optional(c"value")?;
        if value.kind()? == sys::ValueType::napi_string && value.truthy()? {
            push(entries, fields(p, &[("name", name), ("value", value)])?)?;
        } else {
            missing.push(s(name)?);
        }
        Ok(())
    })?;
    if missing.is_empty() {
        Ok(entries)
    } else {
        tool_error(
            p,
            "unknown_secret",
            &format!(
                "vault has no usable entry named: {}. Call list_secrets for the available names.",
                missing.join(", ")
            ),
            404,
        )
    }
}
fn audited<'a>(p: L<'a>, a: &mut [L<'a>], http: bool) -> Result<L<'a>> {
    async_result(p, || {
        let ctx = fields(p, &[("source", text(p, "mcp")?)])?;
        ctx.spread_from(a[0])?;
        let state = fields(
            p,
            &[
                ("tools", p),
                ("context", a[0]),
                ("args", a[1]),
                ("options", a[2]),
            ],
        )?;
        let (name, names, run): (_, _, Action) = if http {
            (
                "http_request_with_secret",
                http::names_for_http(a[1])?,
                http::execute,
            )
        } else {
            ("run_with_secrets", a[1].optional(c"secrets")?, run::execute)
        };
        call(
            root(p)?.get(c"audit")?,
            c"call",
            &[
                text(p, name)?,
                ctx,
                names,
                function(state, "perform", 0, 0, run)?,
            ],
        )
    })
}
fn create<'a>(ports: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let cfg = default_object(a[0])?;
    if !callable(cfg.get(c"vault")?.optional(c"reveal")?)? {
        return Err(ports.type_error("[secret-tools] vault with reveal() is required"));
    }
    let p = fields(ports, &[("ports", ports), ("config", cfg)])?;
    defaulted_methods(
        p,
        &[
            ("namesForHttp", 1, 1, |_, a| http::names_for_http(a[0])),
            ("runWithSecrets", 3, 3, |p, a| audited(p, a, false)),
            ("httpRequestWithSecret", 3, 3, |p, a| audited(p, a, true)),
        ],
    )
}
#[napi]
pub fn secret_tools_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let api = defaulted_methods(
        p,
        &[
            ("createSecretTools", 0, 1, create),
            ("createRedactor", 1, 1, |p, a| redaction::redactor(p, a[0])),
            ("createCollector", 1, 1, |p, a| {
                redaction::collector(p, a[0])
            }),
        ],
    )?;
    api.set(c"SecretToolError", p.get(c"SecretToolError")?)?;
    api.set(c"PLACEHOLDER_RE", regex(p, PLACEHOLDER, "g")?)?;
    Ok(api.raw())
}
