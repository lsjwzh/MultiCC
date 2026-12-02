//! Lazy provider/CLI composition. SDK objects stay in their owning isolate.
use super::*;
mod session;
mod streams;
fn bound<'a>(p: L<'a>, key: &CStr) -> Result<L<'a>> {
    binding(p)?.get(key)
}
fn dependencies<'a>(p: L<'a>, input: L<'a>, pairs: &[(&str, &'static CStr)]) -> Result<()> {
    for &(name, key) in pairs {
        getter(input, name, p, move |p, _| bound(p, key))?;
    }
    Ok(())
}
pub(super) fn api<'a>(p: L<'a>, key: &str) -> Result<L<'a>> {
    let input = obj(p)?;
    let name = match key {
        "rustCpr" => {
            input.spread_from(super::cpr::api(p)?)?;
            input.set(c"process", process(p)?)?;
            input.set(c"native", native(p)?)?;
            dependencies(
                p,
                input,
                &[
                    ("virtualProvider", c"virtualProvider"),
                    ("codexRelay", c"codexOfficialRelay"),
                    ("claudeUsage", c"claudeCliUsage"),
                ],
            )?;
            c"cprHostApi"
        }
        "providerRouterRuntime" => {
            input.set(c"path", require(p, "node:path")?)?;
            input.set(c"process", process(p)?)?;
            dependencies(
                p,
                input,
                &[
                    ("routerPort", c"providerRouterPort"),
                    ("rustCpr", c"rustCpr"),
                    ("keyAccountApi", c"cliKeyAccounts"),
                    ("adapters", c"providerRouterAdapter"),
                    ("providerBinding", c"providerBinding"),
                ],
            )?;
            getter(input, "vendorNativeSet", p, |p, _| {
                bound(p, c"nativeVendor")?.get(c"VENDOR_NATIVE_SET")
            })?;
            dependencies(
                p,
                input,
                &[
                    ("agyAccounts", c"agyAccounts"),
                    ("proxyPolicy", c"proxyPolicy"),
                    ("globalProxy", c"globalProxy"),
                ],
            )?;
            input.set(
                c"loadRouter",
                function(p, "loadRouter", 0, 0, |p, _| {
                    require(p, "cli-provider-router")
                })?,
            )?;
            input.set(
                c"packageVersion",
                function(p, "packageVersion", 0, 0, |p, _| {
                    require(p, "cli-provider-router/package.json")?.get(c"version")
                })?,
            )?;
            c"providerRouterRuntimeApi"
        }
        "providerRouterPort" => {
            input.set(c"path", require(p, "node:path")?)?;
            input.set(c"crypto", require(p, "node:crypto")?)?;
            input.set(c"PortError", errors::class(p, 0)?)?;
            dependencies(
                p,
                input,
                &[
                    ("providerBinding", c"providerBinding"),
                    ("usageObserved", c"usageObserved"),
                    ("proxyGuard", c"providerProxyGuard"),
                    ("oauthRecovery", c"providerOAuthRecovery"),
                    ("codexTrace", c"codexProxyTrace"),
                    ("officialRelay", c"codexOfficialRelay"),
                    ("historyHooks", c"codexHistoryHooks"),
                    ("quotaBridge", c"claudeQuotaBridge"),
                ],
            )?;
            c"providerRouterPortApi"
        }
        "providerOAuthRecovery" => {
            input.set(
                c"AsyncLocalStorage",
                require(p, "node:async_hooks")?.get(c"AsyncLocalStorage")?,
            )?;
            input.set(c"Buffer", p.global()?.get(c"Buffer")?)?;
            input.set(
                c"responseStream",
                function(p, "responseStream", 3, 3, streams::response)?,
            )?;
            input.set(
                c"requestStream",
                function(p, "requestStream", 3, 3, streams::request)?,
            )?;
            c"providerOauthRecoveryApi"
        }
        "providerProxyGuard" => {
            input.set(c"AdmissionError", errors::class(p, 1)?)?;
            input.set(
                c"AsyncLocalStorage",
                require(p, "node:async_hooks")?.get(c"AsyncLocalStorage")?,
            )?;
            dependencies(
                p,
                input,
                &[
                    ("connectWatch", c"modelConnectWatch"),
                    ("trace", c"codexProxyTrace"),
                    ("outcome", c"proxyOutcome"),
                    ("stallWatch", c"providerStallWatch"),
                ],
            )?;
            c"providerProxyGuardApi"
        }
        "providerStallWatch" => {
            input.set(c"native", native(p)?)?;
            input.set(c"Buffer", p.global()?.get(c"Buffer")?)?;
            input.set(
                c"performance",
                require(p, "node:perf_hooks")?.get(c"performance")?,
            )?;
            dependencies(p, input, &[("outcome", c"proxyOutcome")])?;
            input.set(
                c"createModelStreamProgress",
                bound(p, c"createModelStreamProgress")?,
            )?;
            input.set(
                c"observeResponse",
                function(p, "observeResponse", 4, 4, streams::observe)?,
            )?;
            input.set(
                c"processStopper",
                function(p, "processStopper", 1, 1, streams::stopper)?,
            )?;
            c"providerStallWatchApi"
        }
        "cliKeyAccounts" => {
            for (key, module) in [
                (c"path", "node:path"),
                (c"fs", "node:fs"),
                (c"crypto", "node:crypto"),
            ] {
                input.set(key, require(p, module)?)?;
            }
            for (key, source) in [
                (c"official", c"officialAccounts"),
                (c"security", c"runtimeSecurity"),
                (c"capability", c"cliCapability"),
                (c"agy", c"agyAccounts"),
            ] {
                input.set(key, bound(p, source)?)?;
            }
            c"cliKeyAccountsApi"
        }
        "sessionProbe" => return session::probe_api(p),
        "cliTools" => {
            input.set(c"addon", native(p)?)?;
            input.set(c"binding", binding(p)?)?;
            input.set(c"capability", bound(p, c"cliCapability")?)?;
            for (key, module) in [
                (c"path", "node:path"),
                (c"fs", "node:fs"),
                (c"os", "node:os"),
            ] {
                input.set(key, require(p, module)?)?;
            }
            input.set(c"process", process(p)?)?;
            input.set(c"crypto", require(p, "node:crypto")?)?;
            input.set(c"childProcess", require(p, "node:child_process")?)?;
            input.set(c"upstream", bound(p, c"cliUpstreamVersion")?)?;
            input.set(
                c"envFile",
                join_path(
                    p,
                    &[
                        ports(p)?.get(c"moduleDir")?,
                        text(p, "..")?,
                        text(p, "..")?,
                        text(p, ".env")?,
                    ],
                )?,
            )?;
            input.set(
                c"versionTimeout",
                num(
                    p,
                    or(
                        process(p)?.get(c"env")?.get(c"CLI_VERSION_TIMEOUT_MS")?,
                        num(p, 8000.)?,
                    )?
                    .number()?,
                )?,
            )?;
            input.set(
                c"declaredEngine",
                function(p, "declaredEngine", 0, 0, |p, _| {
                    let deps = require(p, "../../package.json")?.get(c"dependencies")?;
                    if deps.nullish()? {
                        undef(p)
                    } else {
                        deps.get_key(text(p, "@anthropic-ai/claude-agent-sdk")?)
                    }
                })?,
            )?;
            c"cliToolsHostApi"
        }
        "cliSwitchHost" => return factory(p, c"cliSwitchHostApi", binding(p)?),
        "cliSwitch" => {
            input.set(c"native", native(p)?)?;
            input.set(c"capability", bound(p, c"cliCapability")?)?;
            input.set(
                c"installSpecs",
                bound(p, c"cliTools")?.get(c"OFFICIAL_INSTALL_SPECS")?,
            )?;
            input.set(
                c"mountHost",
                bound(p, c"cliSwitchHost")?.get(c"createSwitchHost")?,
            )?;
            input.set(
                c"handoffId",
                function(p, "handoffId", 0, 0, |p, _| {
                    cat(
                        p,
                        &[
                            text(p, "handoff_")?,
                            call(
                                call(require(p, "node:crypto")?, c"randomBytes", &[num(p, 8.)?])?,
                                c"toString",
                                &[text(p, "hex")?],
                            )?,
                        ],
                    )
                })?,
            )?;
            input.set(
                c"appendNotice",
                function(p, "appendNotice", 5, 5, session::append_notice)?,
            )?;
            c"cliSwitchPortsApi"
        }
        "sessionPolicy" => {
            input.set(c"fs", require(p, "node:fs")?)?;
            input.set(c"path", require(p, "node:path")?)?;
            input.set(c"process", process(p)?)?;
            input.set(c"homedir", require(p, "node:os")?.get(c"homedir")?)?;
            input.set(
                c"pollCodexSessionId",
                function(p, "pollCodexSessionId", 3, 3, session::poll)?,
            )?;
            input.set(c"native", native(p)?)?;
            input.set(c"capability", bound(p, c"cliCapability")?)?;
            input.set(c"claudeModels", bound(p, c"claudeModels")?)?;
            input.set(
                c"readTail",
                function(p, "readTail", 3, 3, session::read_tail)?,
            )?;
            c"sessionPolicyApi"
        }
        _ => return Err(napi::Error::from_reason("unknown provider port")),
    };
    factory(p, name, input)
}
