//! Native replacement for `src/native/quota-ports.js`.
use super::*;

unsafe extern "C" fn chrome_unavailable_error_ctor(
    env: sys::napi_env,
    info: sys::napi_callback_info,
) -> sys::napi_value {
    run_error_ctor::<2>(env, info, |h, a, proto| {
        let err = h.global()?.get(c"Error")?.construct(&[a[0]])?;
        call(
            h.global()?.get(c"Object")?,
            c"setPrototypeOf",
            &[err, proto],
        )?;
        crate::quota_sources::quota_initialize_chrome_error(
            Env::from_raw(h.env()),
            crate::host_methods::arg(err)?,
            crate::host_methods::arg(a[1])?,
        )?;
        Ok(err)
    })
}

pub(super) fn build<'a>(p: L<'a>, target_binding: L<'a>) -> Result<L<'a>> {
    let nat = call(target_binding, c"getNative", &[])?;
    let err_cls = define_error_ctor(
        p,
        c"ChromeUnavailableError",
        2.0,
        Some(chrome_unavailable_error_ctor),
    )?;
    let fs_mod = require(p, "node:fs")?;
    let cp_mod = require(p, "node:child_process")?;
    let util_mod = require(p, "node:util")?;
    let exec_file_async = call(util_mod, c"promisify", &[cp_mod.get(c"execFile")?])?;
    let ctx = state(p, &[("tb", target_binding)])?;
    let refresh_codex_auth = function(ctx, "refreshCodexAuth", 1, 1, |ctx, a| {
        call(
            ctx.get(c"tb")?.get(c"usageLimitPoller")?,
            c"runCodexAuthRefresh",
            &[a[0]],
        )
    })?;

    let out = fields(
        p,
        &[
            ("native", nat),
            ("process", process(p)?),
            ("Buffer", p.global()?.get(c"Buffer")?),
            ("fs", fs_mod),
            ("fsAsync", fs_mod.get(c"promises")?),
            ("path", require(p, "node:path")?),
            ("os", require(p, "node:os")?),
            ("http", require(p, "node:http")?),
            ("net", require(p, "node:net")?),
            (
                "EventEmitter",
                require(p, "node:events")?.get(c"EventEmitter")?,
            ),
            ("WebSocket", require(p, "ws")?),
            ("ChromeUnavailableError", err_cls),
            ("spawn", cp_mod.get(c"spawn")?),
            ("execFileAsync", exec_file_async),
            ("readCodexAuth", target_binding.get(c"readCodexAuth")?),
            (
                "requestCodexUsage",
                target_binding.get(c"requestCodexUsage")?,
            ),
            ("refreshCodexAuth", refresh_codex_auth),
        ],
    )?;

    getter(out, "cdpd", ctx, |ctx, _| ctx.get(c"tb")?.get(c"cdpd"))?;
    getter(out, "outboundFetch", ctx, |ctx, _| {
        ctx.get(c"tb")?.get(c"outbound")?.get(c"outboundFetch")
    })?;
    getter(out, "keyHash", ctx, |ctx, _| {
        ctx.get(c"tb")?.get(c"usageLimitPoller")?.get(c"keyHash")
    })?;
    getter(out, "providers", ctx, |ctx, _| {
        ctx.get(c"tb")?.get(c"providersHost")
    })?;
    getter(out, "queue", ctx, |ctx, _| {
        ctx.get(c"tb")?.get(c"claudeUsageQueue")
    })?;
    getter(out, "claudeOAuth", ctx, |ctx, _| {
        ctx.get(c"tb")?.get(c"claudeOfficialOAuth")
    })?;
    getter(out, "cliUsage", ctx, |ctx, _| {
        ctx.get(c"tb")?.get(c"claudeCliUsage")
    })?;
    getter(out, "officialAccounts", ctx, |ctx, _| {
        ctx.get(c"tb")?.get(c"officialAccounts")
    })?;
    getter(out, "accountCredentials", ctx, |ctx, _| {
        ctx.get(c"tb")?.get(c"accountCredentials")
    })?;
    getter(out, "upstreamError", ctx, |ctx, _| {
        ctx.get(c"tb")?.get(c"upstreamError")
    })?;

    Ok(out)
}
