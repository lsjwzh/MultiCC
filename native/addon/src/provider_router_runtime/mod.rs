//! The runtime chooses the owner of each launch before any CLI home is materialized.
mod admission;
mod admission_request;
mod contract;
mod diagnostics;
mod embedding;
mod guard;
mod launch;
mod mount;
mod oauth_recovery;
mod oauth_response;
mod port;
mod stall;
mod summary;

use crate::event_push_ports::util::*;
use napi_derive::napi;

fn freeze(value: L<'_>) -> Result<L<'_>> {
    call(value.global()?.get(c"Object")?, c"freeze", &[value])
}

#[napi]
pub fn provider_router_runtime_api(
    env: napi::Env,
    ports: napi::bindgen_prelude::Unknown<'_>,
) -> Result<sys::napi_value> {
    let ports = L::new(&env, ports);
    let api = defaulted_methods(
        ports,
        &[
            ("createHostEmbeddingPaths", 0, 1, |p, a| {
                embedding::paths(p, default_object(a[0])?)
            }),
            ("createProviderRouterRuntime", 0, 1, |p, a| {
                create(p, default_object(a[0])?)
            }),
            ("resolveMode", 0, 1, |p, a| {
                let env = if a[0].undefined()? {
                    p.get(c"process")?.get(c"env")?
                } else {
                    a[0]
                };
                env_mode(env)
            }),
            ("resolveRouterVersion", 2, 2, |p, a| version(p, a[0], a[1])),
        ],
    )?;
    api.set(c"DEFAULT_MODE", text(ports, "legacy")?)?;
    Ok(api.raw())
}

fn normalized(value: L<'_>) -> Result<L<'_>> {
    call(call(string(value)?, c"trim", &[])?, c"toLowerCase", &[])
}
fn env_mode(env: L<'_>) -> Result<L<'_>> {
    normalized(or(
        env.get(c"MULTICC_PROVIDER_ROUTER_MODE")?,
        text(env, "legacy")?,
    )?)
}
fn version<'a>(ports: L<'a>, router: L<'a>, explicit: L<'a>) -> Result<L<'a>> {
    if router.truthy()? {
        let version = router.get(c"API_VERSION")?;
        if version.truthy()? {
            return string(version);
        }
    }
    if explicit.truthy()? {
        return string(explicit);
    }
    let found =
        ports.catch(|| string(or(call(ports, c"packageVersion", &[])?, text(ports, "")?)?))?;
    match found {
        Some(v) => Ok(v),
        None => text(ports, ""),
    }
}
fn port_error<'a>(port: L<'a>, message: &str, code: &str) -> Result<L<'a>> {
    let error = port
        .get(c"ProviderRouterPortError")?
        .construct(&[text(port, message)?, text(port, code)?])?;
    Err(error.throw_error())
}
fn create<'a>(ports: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let configured = options.get(c"env")?;
    let env = if configured.truthy()? {
        configured
    } else {
        ports.get(c"process")?.get(c"env")?
    };
    let requested = options.get(c"mode")?;
    let mode = if requested.truthy()? {
        normalized(requested)?
    } else {
        env_mode(env)?
    };
    let port_api = ports.get(c"routerPort")?;
    if !contains(port_api.get(c"PORT_MODES")?, mode)? {
        return port_error(
            port_api,
            "mode must be legacy, shadow, or cpr",
            "PROVIDER_ROUTER_MODE_INVALID",
        );
    }
    let providers = options.get(c"providers")?;
    if !providers.truthy()? {
        return Err(error_value(ports, "providers implementation is required")?.throw_error());
    }
    let injected = options.get(c"router")?;
    let router = if injected.truthy()? {
        injected
    } else {
        call(
            ports.get(c"rustCpr")?,
            c"createRustCprRouter",
            &[
                call(ports, c"loadRouter", &[])?,
                fields(ports, &[("env", env)])?,
            ],
        )?
    };
    let package = version(ports, router, options.get(c"routerPackageVersion")?)?;
    if !eq(mode, "legacy")? && s(package)?.starts_with("0.") {
        return port_error(
            port_api,
            &format!(
                "CPR {} is compatibility-only and may run only in legacy mode",
                s(package)?
            ),
            "CPR_LEGACY_ONLY",
        );
    }
    let selected = options.get(c"keyAccounts")?;
    let accounts = if selected.truthy()? {
        selected
    } else {
        methods(ports, &[("readKey", 0, |p, _| null(p))])?
    };
    let adapters = ports.get(c"adapters")?;
    let store = call(adapters, c"createProviderStoreAdapter", &[providers])?;
    let legacy = call(
        adapters,
        c"createLegacyProviderRouterAdapter",
        &[fields(
            ports,
            &[
                ("providers", providers),
                ("router", router),
                ("now", options.get(c"now")?),
            ],
        )?],
    )?;
    let paths = embedding::paths(ports, options)?;
    let backend = if eq(mode, "shadow")? {
        call(port_api, c"validateRouterContract", &[router])?;
        call(
            adapters,
            c"createReadOnlyShadowRouter",
            &[fields(
                ports,
                &[
                    ("router", router),
                    ("providerStore", store),
                    ("codexHomesDir", paths.get(c"codexHomesDir")?),
                ],
            )?],
        )?
    } else {
        router
    };
    let port = call(
        port_api,
        c"createProviderRouterPort",
        &[fields(
            ports,
            &[
                ("mode", mode),
                ("legacy", legacy),
                ("router", backend),
                ("providerStore", store),
                ("embeddingPaths", paths),
                ("onShadowDiff", options.get(c"onShadowDiff")?),
                ("logger", options.get(c"logger")?),
            ],
        )?],
    )?;
    let child_proxy = options.get(c"childProxyEnv")?;
    let child_proxy = if child_proxy.truthy()? {
        child_proxy
    } else {
        ports.get(c"globalProxy")?.get(c"latestChildProxyEnv")?
    };
    let state = fields(
        ports,
        &[
            ("ports", ports),
            ("port", port),
            ("providers", providers),
            ("accounts", accounts),
            ("mode", mode),
            ("legacy", legacy),
            ("router", router),
            ("childProxyEnv", child_proxy),
        ],
    )?;
    let out = defaulted_methods(
        state,
        &[
            ("createBinding", 1, 2, |s, a| {
                launch::binding(s, a[0], default_object(a[1])?)
            }),
            ("resolveSpawnEnv", 2, 2, |s, a| {
                launch::spawn_env(s, a[0], a[1])
            }),
            ("buildChildEnv", 2, 4, |s, a| {
                launch::child_env(s, a[0], a[1], default_object(a[2])?, a[3])
            }),
            ("routerSupports", 1, 1, |s, a| {
                let caps = s.get(c"router")?.get(c"CAPABILITIES")?;
                flag(s, caps.truthy()? && caps.get_key(a[0])?.truthy()?)
            }),
        ],
    )?;
    for (name, key) in [
        (c"apiVersion", c"apiVersion"),
        (c"mode", c"mode"),
        (c"routerApiVersion", c"routerApiVersion"),
        (c"routerCapabilities", c"routerCapabilities"),
        (c"resolveSessionWireModel", c"resolveWireModel"),
        (c"getProviderSummary", c"providerSummary"),
        (c"normalizeUsageObserved", c"normalizeUsage"),
        (c"mountProtocolProxies", c"mountProtocolProxies"),
    ] {
        out.set(name, port.get(key)?)?;
    }
    out.set(c"proxyBackend", text(ports, "rust")?)?;
    out.set(c"embeddingPaths", paths)?;
    freeze(out)
}
