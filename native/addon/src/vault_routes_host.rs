use crate::event_push_ports::util::*;
use crate::host_read_routes::{assert_post, object_body, register};
use crate::secrets_vault::meta;
use napi_derive::napi;
const PATH: &str = "/api/__host/secrets-vault";

fn create(vault: L<'_>) -> Result<L<'_>> {
    if !object(vault)? {
        return Err(vault.type_error("[secrets-vault-host] vault is required"));
    }
    function(vault, "handle", 1, 1, handle)
}
fn handle<'a>(vault: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let body = a[0];
    let op = body
        .optional(c"op")?
        .string()?
        .map(|s| s.to_string_lossy())
        .unwrap_or_default();
    let out = fields(vault, &[("ok", flag(vault, true)?)])?;
    let ctx = fields(vault, &[("source", text(vault, "http")?)])?;
    let value = match op.as_str() {
        "redact-memory" => {
            let input = body.optional(c"text")?;
            if input.kind()? != sys::ValueType::napi_string {
                return fields(vault, &[("ok", flag(vault, false)?)]);
            }
            let sanitized = call(vault, c"redactMemoryText", &[input])?;
            if sanitized.kind()? != sys::ValueType::napi_string {
                return fields(vault, &[("ok", flag(vault, false)?)]);
            }
            out.set(c"text", sanitized)?;
            return Ok(out);
        }
        "list" => {
            out.set(c"entries", call(vault, c"list", &[ctx])?)?;
            return Ok(out);
        }
        "upsert" => {
            let input = pick(body, &[c"name", c"value", c"source"])?;
            for key in ["description", "sessionId"] {
                let k = text(body, key)?;
                if own(body, k)? {
                    input.set_key(k, body.get_key(k)?)?;
                }
            }
            ctx.set(c"sessionId", body.get(c"sessionId")?)?;
            call(vault, c"upsert", &[input, ctx])?
        }
        "rename" => call(
            vault,
            c"rename",
            &[body.get(c"name")?, body.get(c"to")?, ctx],
        )?,
        "remove" => call(vault, c"remove", &[body.get(c"name")?, ctx])?,
        "reveal" => {
            if body.get(c"source")?.is_string("routing_test")? {
                ctx.set(c"source", text(vault, "routing_test")?)?;
            }
            call(vault, c"reveal", &[body.get(c"name")?, ctx])?
        }
        _ => return fields(vault, &[("ok", flag(vault, false)?)]),
    };
    let failure = value.optional(c"error")?;
    if failure.truthy()? {
        let reason = if op == "upsert" && failure.is_string("vault is full")? {
            "full"
        } else if op != "upsert" && failure.is_string("entry not found")? {
            "missing"
        } else if op == "rename" && failure.is_string("target name already exists")? {
            "exists"
        } else {
            "error"
        };
        return fields(
            vault,
            &[
                ("ok", flag(vault, false)?),
                ("reason", text(vault, reason)?),
            ],
        );
    }
    match op.as_str() {
        "upsert" | "rename" => {
            out.set(c"entry", meta(value.get(c"entry")?)?)?;
            if op == "upsert" {
                out.set(c"created", flag(vault, value.get(c"created")?.truthy()?)?)?;
            }
        }
        "reveal" => {
            let entry = value.get(c"entry")?;
            out.set(c"name", entry.get(c"name")?)?;
            out.set(c"value", entry.get(c"value")?)?;
        }
        _ => {}
    }
    Ok(out)
}
#[napi]
pub fn vault_routes_host_api(env: Env, is_local: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, is_local);
    let api = defaulted_methods(
        p,
        &[
            ("metaOf", 1, 1, |_, a| meta(a[0])),
            ("createSecretsVaultHost", 1, 1, |_, a| create(a[0])),
            ("mountSecretsVaultHostRoute", 1, 2, |local, a| {
                let app = a[0];
                assert_post(app, "secrets-vault")?;
                let opts = default_object(a[1])?;
                let handler = create(opts.get(c"vault")?)?;
                register(
                    app,
                    PATH,
                    or(opts.get(c"isLocal")?, local)?,
                    function(handler, "vaultRoute", 2, 2, |handle, a| {
                        let body = object_body(a[0])?;
                        match handle.catch(|| send(a[1], None, handle.call_plain(&[body])?))? {
                            Some(value) => Ok(value),
                            None => error(a[1], 500, "host operation failed", false),
                        }
                    })?,
                )
            }),
        ],
    )?;
    api.set(c"HOST_PATH", text(p, PATH)?)?;
    Ok(api.raw())
}
