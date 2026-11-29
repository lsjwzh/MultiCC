//! Per-mount account state shared by the two official OAuth managers.
mod login;
mod management;
mod quota;
use crate::event_push_ports::util::*;
use napi_derive::napi;

fn deps(p: L<'_>) -> Result<L<'_>> {
    p.get(c"deps")
}
fn provider(p: L<'_>) -> Result<L<'_>> {
    deps(p)?.get(c"providers")
}
fn family(p: L<'_>) -> Result<L<'_>> {
    p.get(c"family")
}
fn codex(p: L<'_>) -> Result<bool> {
    family(p)?.is_string("codex")
}
fn accounts(p: L<'_>) -> Result<L<'_>> {
    deps(p)?.get(c"accounts")
}
fn unified(p: L<'_>) -> Result<bool> {
    p.get(c"unified")?.is_true()
}
fn active(p: L<'_>) -> Result<L<'_>> {
    if unified(p)? {
        call(provider(p)?, c"getOfficialAccountSelection", &[family(p)?])
    } else {
        null(p)
    }
}
fn provider_id<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    call(root(p)?, c"accountProviderId", &[family(p)?, id])
}
fn rows(p: L<'_>) -> Result<L<'_>> {
    call(
        accounts(p)?,
        if codex(p)? {
            c"listCodexAccounts"
        } else {
            c"listClaudeAccounts"
        },
        &[],
    )
}
fn by_id<'a>(rows: L<'a>, id: L<'a>) -> Result<L<'a>> {
    for i in 0..length(rows)? {
        let row = rows.element(i)?;
        if row.get(c"id")?.equals(id)? {
            return Ok(row);
        }
    }
    null(rows)
}
fn lookup_provider<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let list = call(provider(p)?, c"listProviders", &[family(p)?])?;
    for i in 0..length(list)? {
        let row = call(
            provider(p)?,
            c"getProvider",
            &[family(p)?, list.element(i)?.get(c"id")?],
        )?;
        if call(root(p)?, c"officialAccountIdFromProvider", &[row])?.equals(id)? {
            return Ok(row);
        }
    }
    null(p)
}
fn ok(p: L<'_>) -> Result<L<'_>> {
    fields(p, &[("ok", flag(p, true)?)])
}
fn req_id(req: L<'_>) -> Result<L<'_>> {
    string(fallback(req.get(c"params")?.get(c"id")?, "".into())?)
}
fn not_found(res: L<'_>) -> Result<L<'_>> {
    error(res, 404, "account not found", true)
}
fn notify<'a>(p: L<'a>, level: &std::ffi::CStr, event: &str, data: L<'a>) -> Result<()> {
    let logger = deps(p)?.get(c"logger")?;
    if logger.truthy()? {
        call(
            logger,
            level,
            &[
                text(p, &format!("{}_account_{event}", s(family(p)?)?))?,
                data,
            ],
        )?;
    }
    Ok(())
}
fn mount<'a>(ports: L<'a>, app: L<'a>, deps: L<'a>, name: &str) -> Result<L<'a>> {
    if !callable(app.optional(c"get")?)? {
        return Err(app.type_error(&format!(
            "[{name}-accounts] Express-compatible app is required"
        )));
    }
    for key in ["accounts", "providers", "credentials"] {
        if key == "credentials" && name == "codex" {
            continue;
        }
        if deps.nullish()? || deps.get_key(text(deps, key)?)?.nullish()? {
            return Err(deps.type_error(&format!("[{name}-accounts] deps.{key} is required")));
        }
    }
    let family = text(ports, name)?;
    if name == "claude" {
        call(ports, c"registerReader", &[family, deps])?;
    }
    let providers = deps.get(c"providers")?;
    let unified = callable(providers.get(c"getOfficialAccountSelection")?)?
        && !call(providers, c"getOfficialAccountSelection", &[family])?.equals(null(ports)?)?;
    let oauth = call(ports, c"oauth", &[family])?;
    let mut egress = deps.get(c"egressFetchForAccount")?;
    if !callable(egress)? {
        egress = call(
            ports,
            c"createEgress",
            &[fields(
                ports,
                &[
                    ("providers", providers),
                    ("appType", family),
                    ("providerIdForAccount", ports.get(c"accountProviderId")?),
                    ("logger", deps.get(c"logger")?),
                ],
            )?],
        )?;
    }
    let listener = callable_default(
        deps.get(c"waitForCallback")?,
        oauth.get(if name == "codex" {
            c"openCallback"
        } else {
            c"waitForCallback"
        })?,
    )?;
    let state = fields(
        ports,
        &[
            ("ports", ports),
            ("family", family),
            ("deps", deps),
            ("unified", flag(ports, unified)?),
            ("oauth", oauth),
            ("egress", egress),
            ("listener", listener),
            ("states", map(ports)?),
            ("pending", null(ports)?),
            ("fetch", or(deps.get(c"fetch")?, ports.get(c"fetch")?)?),
        ],
    )?;
    let operations: &[(&std::ffi::CStr, &str, Action)] = &[
        (c"post", "/:id/activate", management::activate),
        (c"get", "", management::list_accounts),
        (c"post", "", management::create),
        (c"get", "/:id/login-status", login::status_route),
        (c"post", "/:id/login-callback", login::callback),
        (c"post", "/:id/relogin", login::relogin),
        (c"delete", "/:id", management::remove),
    ];
    for &(verb, suffix, handler) in operations {
        call(
            app,
            verb,
            &[
                text(app, &format!("/api/{name}/accounts{suffix}"))?,
                function(state, "accountRoute", 2, 2, handler)?,
            ],
        )?;
    }
    if name == "claude" {
        call(
            app,
            c"get",
            &[
                text(app, "/api/claude/accounts/:id/quota")?,
                function(state, "accountQuota", 2, 2, quota::route)?,
            ],
        )?;
    }
    undef(app)
}
#[napi]
pub fn official_account_routes_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(methods(
        L::new(&env, ports),
        &[
            ("mountCodexAccountRoutes", 2, |p, a| {
                mount(p, a[0], a[1], "codex")
            }),
            ("mountClaudeAccountRoutes", 2, |p, a| {
                mount(p, a[0], a[1], "claude")
            }),
        ],
    )?
    .raw())
}
