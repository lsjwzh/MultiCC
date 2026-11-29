//! Install the host guards before the corresponding Express proxy routes.
use super::*;
use std::ffi::CStr;
pub(super) fn protocols<'a>(p: L<'a>, app: L<'a>, options: L<'a>) -> Result<L<'a>> {
    if !callable(app.optional(c"use")?)? {
        return contract::fail(
            p,
            "an Express-compatible app is required",
            "PROXY_APP_INVALID",
        );
    }
    let cpr = eq(p.get(c"mode")?, "cpr")?;
    let backend = if cpr {
        p.get(c"router")?
    } else {
        p.get(c"legacy")?
    };
    let provider = if cpr {
        let store = p.get(c"store")?;
        call(store.get(c"getProvider")?, c"bind", &[store])?
    } else {
        port::method(p, backend, c"getProvider", "legacy")?
    };
    let auth = port::optional_fn(options.get(c"authorizeProxyRequest")?)?;
    let auth_async = port::optional_fn(options.get(c"authorizeProxyRequestAsync")?)?;
    let reject = port::optional_fn(options.get(c"onRejected")?)?;
    if auth_async.truthy()? && !capability(p, c"rustProtocolProxy")? {
        return contract::fail(
            p,
            "async quota admission requires the Rust proxy",
            "ASYNC_QUOTA_PROXY_UNSUPPORTED",
        );
    }
    let requested = options.get(c"protocols")?;
    let protocols = if requested.nullish()? {
        strings(p, &["claude", "codex"])?
    } else {
        if !requested.is_array()? {
            return contract::fail(p, "protocols must be an array", "PROXY_PROTOCOL_INVALID");
        }
        let names = call(requested, c"map", &[p.global()?.get(c"String")?])?;
        let unique = p.global()?.get(c"Set")?.construct(&[names])?;
        list(unique)?
    };
    for i in 0..length(protocols)? {
        let name = protocols.element(i)?;
        if !eq(name, "claude")? && !eq(name, "codex")? {
            return contract::fail(
                p,
                "protocols may contain only claude and codex",
                "PROXY_PROTOCOL_INVALID",
            );
        }
    }
    let common = fields(p, &[("getProvider", provider)])?;
    let paths = p.get(c"paths")?;
    if paths.truthy()? {
        let cpr_paths = paths.get(c"cprPaths")?;
        common.set(c"paths", cpr_paths)?;
        common.set(c"cprHome", cpr_paths.get(c"home")?)?;
        let capture = cpr_paths.get(c"capturesDir")?;
        if capture.truthy()? {
            common.set(c"captureDir", capture)?;
        }
    }
    for key in [
        c"getPort",
        c"onActivity",
        c"onTransportRotate",
        c"onDelta",
        c"onTransportMetrics",
        c"onRateLimit",
    ] {
        let val = options.get(key)?;
        if callable(val)? {
            common.set(key, val)?;
        }
    }
    let base_url = options.get(c"proxyBaseUrl")?;
    if base_url.truthy()? {
        common.set(c"proxyBaseUrl", string(base_url)?)?;
    }
    if auth.truthy()? {
        common.set(c"captureEnabled", flag(p, false)?)?;
    }
    let observed = options.get(c"onUsageObserved")?;
    common.set(
        c"onUsageEvent",
        if callable(observed)? {
            let state = fields(p, &[("runtime", p), ("listener", observed)])?;
            function(state, "onUsageEvent", 1, 1, |s, a| {
                s.get(c"listener")?
                    .call_plain(&[port::usage(s.get(c"runtime")?, a[0], null(s)?)?])
            })?
        } else {
            undef(p)?
        },
    )?;
    let state = Mount {
        p,
        options,
        app,
        common,
        backend,
        auth,
        auth_async: auth_async.truthy()?,
        auth_async_fn: auth_async,
        reject,
        cpr,
    };
    let mounted = obj(p)?;
    if contains(protocols, text(p, "claude")?)? {
        mounted.set(c"claude", state.claude()?)?;
    }
    if contains(protocols, text(p, "codex")?)? {
        mounted.set(c"codex", state.codex()?)?;
    }
    freeze(mounted)
}

fn capability(p: L<'_>, key: &CStr) -> Result<bool> {
    Ok(p.get(c"router")?
        .get(c"CAPABILITIES")?
        .optional(key)?
        .kind()?
        == sys::ValueType::napi_string)
}
struct Mount<'a> {
    p: L<'a>,
    options: L<'a>,
    app: L<'a>,
    common: L<'a>,
    backend: L<'a>,
    auth: L<'a>,
    auth_async: bool,
    auth_async_fn: L<'a>,
    reject: L<'a>,
    cpr: bool,
}
impl<'a> Mount<'a> {
    fn prefix(&self, key: &CStr, default: &str) -> Result<L<'a>> {
        let v = string(or(self.options.get(key)?, text(self.p, default)?)?)?;
        cat(
            self.p,
            &[text(self.p, "/")?, replace(v, r"^/+|/+$", "g", "")?],
        )
    }
    fn admission(&self, protocol: &str, prefix: L<'a>) -> Result<Option<L<'a>>> {
        if !self.auth.truthy()? {
            return Ok(None);
        }
        let guard_api = root(self.p)?.get(c"proxyGuard")?;
        let guard = fields(
            self.p,
            &[
                ("protocol", text(self.p, protocol)?),
                ("authorizeProxyRequest", self.auth),
                ("authorizeProxyRequestAsync", self.auth_async_fn),
            ],
        )?;
        if self.reject.truthy()? {
            guard.set(c"onRejected", self.reject)?;
        }
        let data = copy(
            guard,
            &[
                ("app", self.app),
                ("getProvider", self.common.get(c"getProvider")?),
                ("onActivity", self.options.get(c"onActivity")?),
                ("onUsageEvent", self.common.get(c"onUsageEvent")?),
                ("onDelta", self.common.get(c"onDelta")?),
                (
                    "onTransportMetrics",
                    self.common.get(c"onTransportMetrics")?,
                ),
                ("onOutcome", self.options.get(c"onProxyOutcome")?),
            ],
        )?;
        let admission = call(guard_api, c"createProviderProxyAdmission", &[data])?;
        call(
            self.app,
            c"use",
            &[
                prefix,
                call(guard_api, c"createProviderProxyGuard", &[guard])?,
            ],
        )?;
        Ok(Some(admission))
    }
    fn proxy_options(
        &self,
        base: L<'a>,
        admission: Option<L<'a>>,
        key: &CStr,
        overrides: &CStr,
    ) -> Result<L<'a>> {
        let output = spread(base)?;
        if let Some(a) = admission {
            for key in [
                c"getProvider",
                c"onActivity",
                c"onUsageEvent",
                c"onDelta",
                c"onTransportMetrics",
                c"nativeConnectTimeoutMs",
                c"nativeConnectTimedOut",
                c"nativeStreamStarted",
                c"nativeStreamProgress",
                c"nativeStreamTimedOut",
            ] {
                output.set(key, a.get(key)?)?;
            }
            if self.auth_async {
                output.set(c"getProviderAsync", a.get(c"getProviderAsync")?)?;
            }
        }
        let path = self.options.get(key)?;
        if path.truthy()? {
            output.set(key, string(path)?)?;
        }
        merged(self.p, &[output, self.options.get(overrides)?])
    }
    fn mount(&self, key: &CStr, app: L<'a>, opts: L<'a>) -> Result<L<'a>> {
        port::method(
            self.p,
            self.backend,
            key,
            if self.cpr { "router" } else { "legacy" },
        )?
        .call_plain(&[app, opts])
    }
    fn claude(&self) -> Result<L<'a>> {
        let a = if self.auth.truthy()? {
            self.admission("claude", self.prefix(c"claudeProxyPath", "/claude-proxy")?)?
        } else {
            None
        };
        let app = match a {
            Some(a) => a.get(c"app")?,
            None => self.app,
        };
        let opts = self.proxy_options(self.common, a, c"claudeProxyPath", c"claudeProxy")?;
        let ports = root(self.p)?;
        let quota = call(
            ports.get(c"quotaBridge")?,
            c"createClaudeQuotaBridge",
            &[app, opts],
        )?;
        let recovery = call(
            ports.get(c"oauthRecovery")?,
            c"createClaudeOAuthProxyRecovery",
            &[quota.get(c"app")?, quota.get(c"options")?],
        )?;
        self.mount(
            c"mountClaudeProxy",
            recovery.get(c"app")?,
            recovery.get(c"options")?,
        )
    }
    fn trace(&self, trace: L<'a>, marker: &str, key: &CStr, prefix: L<'a>) -> Result<()> {
        if trace.truthy()? {
            let symbol = call(
                self.p.global()?.get(c"Symbol")?,
                c"for",
                &[text(self.p, marker)?],
            )?;
            if !self.app.get_key(symbol)?.truthy()? {
                self.app.set_key(symbol, flag(self.p, true)?)?;
                call(self.app, c"use", &[prefix, trace.get(key)?])?;
            }
        }
        Ok(())
    }
    fn codex(&self) -> Result<L<'a>> {
        let prefix = self.prefix(c"codexProxyPath", "/codex-proxy")?;
        let ports = root(self.p)?;
        let logger = self.p.get(c"logger")?;
        let requested = self.options.get(c"codexProxyTrace")?;
        let trace = if requested.equals(flag(self.p, false)?)? {
            null(self.p)?
        } else if requested.truthy()? {
            requested
        } else {
            let config = obj(self.p)?;
            if logger.truthy()? {
                config.set(c"logger", logger)?;
            }
            call(ports.get(c"codexTrace")?, c"codexProxyTrace", &[config])?
        };
        self.trace(
            trace,
            "multicc.codexProxyTrace.entry",
            c"middleware",
            prefix,
        )?;
        let a = self.admission("codex", prefix)?;
        let app = match a {
            Some(a) => a.get(c"app")?,
            None => self.app,
        };
        let relay = self.options.get(c"codexOfficialRelay")?;
        let native =
            capability(self.p, c"rustOfficialProxy")? && !relay.optional(c"fetch")?.truthy()?;
        if self.auth_async && !native {
            return contract::fail(
                self.p,
                "async quota admission requires the Rust official relay",
                "ASYNC_QUOTA_RELAY_UNSUPPORTED",
            );
        }
        let hooks = if (self.cpr || native) && capability(self.p, c"requestHooks")? {
            call(
                ports.get(c"historyHooks")?,
                c"createCodexHistoryHooks",
                &[fields(self.p, &[("logger", logger)])?],
            )?
        } else {
            null(self.p)?
        };
        if !native {
            let opts = copy(self.common, &[("logger", logger)])?;
            opts.spread_from(relay)?;
            opts.set(
                c"genericHistoryNormalization",
                flag(self.p, !hooks.truthy()?)?,
            )?;
            opts.set(
                c"getProvider",
                match a {
                    Some(a) => a.get(c"getProvider")?,
                    None => self.common.get(c"getProvider")?,
                },
            )?;
            if let Some(a) = a {
                for key in [c"onActivity", c"onUsageEvent", c"onDelta"] {
                    opts.set(key, a.get(key)?)?;
                }
            }
            let path = self.options.get(c"codexProxyPath")?;
            if path.truthy()? {
                opts.set(c"codexProxyPath", string(path)?)?;
            }
            call(
                ports.get(c"officialRelay")?,
                c"mountCodexOfficialRelay",
                &[app, opts],
            )?;
        }
        let base = copy(self.common, &[("codexOfficialRelay", relay)])?;
        base.spread_from(hooks)?;
        let mounted = self.mount(
            c"mountCodexProxy",
            app,
            self.proxy_options(base, a, c"codexProxyPath", c"codexProxy")?,
        )?;
        self.trace(trace, "multicc.codexProxyTrace.exit", c"unmatched", prefix)?;
        Ok(mounted)
    }
}
