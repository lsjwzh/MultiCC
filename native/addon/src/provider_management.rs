//! Compose the provider and subagent host routes around the same defaults owner.
use crate::event_push_ports::util::*;
use napi_derive::napi;

fn check(deps: L<'_>) -> Result<L<'_>> {
    if deps.nullish()? || !object(deps)? {
        return Err(deps.type_error("provider route dependencies are required"));
    }
    for name in [c"findProviderReferences", c"getAuxConfig", c"getPort"] {
        if !callable(deps.get(name)?)? {
            return Err(deps.type_error(&format!(
                "provider route dependency missing: {}",
                name.to_string_lossy()
            )));
        }
    }
    let missing = "provider route runtime dependencies are required";
    for name in [
        c"providers",
        c"providerRouterRuntime",
        c"persistedSessions",
        c"providerRelayShares",
    ] {
        if !deps.get(name)?.truthy()? {
            return Err(deps.type_error(missing));
        }
    }
    for name in [
        c"create",
        c"list",
        c"getCredential",
        c"revoke",
        c"revokeProvider",
    ] {
        if !callable(deps.get(c"providerRelayShares")?.get(name)?)? {
            return Err(deps.type_error(missing));
        }
    }
    if !deps.get(c"providerDefaultsFile")?.truthy()? || !deps.get(c"claudeCmd")?.truthy()? {
        return Err(deps.type_error("provider route host values are required"));
    }
    Ok(deps)
}

fn sanitize<'a>(ports: L<'a>, cause: L<'a>, fallback: L<'a>) -> Result<L<'a>> {
    let message = if cause.truthy()? {
        cause.get(c"message")?
    } else {
        cause
    };
    ports.get(c"sanitize")?.call_plain(&[message, fallback])
}

fn valid<'a>(state: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    let deps = state.get(c"deps")?;
    let ports = root(state)?;
    let native = if callable(deps.get(c"getNative")?)? {
        call(deps, c"getNative", &[])?
    } else {
        ports.get(c"native")?
    };
    let result = call(
        native,
        c"providerValidateId",
        &[
            deps,
            args[0],
            args[1],
            ports.get(c"vendorClis")?,
            ports.get(c"suffix")?,
            ports.get(c"prefix")?,
        ],
    )?;
    if result.truthy()? && result.get(c"ok")?.is_true()? && result.get(c"value")?.undefined()? {
        fields(
            state,
            &[("ok", flag(state, true)?), ("value", null(state)?)],
        )
    } else {
        Ok(result)
    }
}

fn persist<'a>(state: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    let value = with_default(args[0], state.get(c"view")?)?;
    call(state.get(c"owner")?, c"commit", &[value])?;
    undef(state)
}

fn save<'a>(state: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    if let Err(failure) = call(state.get(c"owner")?, c"persist", &[]) {
        let cause = caught_value(state, failure)?;
        let message = sanitize(root(state)?, cause, text(state, "save failed")?)?;
        call(
            state.get(c"logger")?,
            c"error",
            &[
                text(state, "[multicc] save provider-defaults failed:")?,
                message,
            ],
        )?;
        return flag(state, false);
    }
    flag(state, true)
}

fn locality<'a>(deps: L<'a>, opts: L<'a>) -> Result<()> {
    let local = deps.get(c"isLocalRequest")?;
    if callable(local)? {
        opts.set(c"isLocal", local)?;
    }
    Ok(())
}

fn mount<'a>(state: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    let app = args[0];
    for name in [c"get", c"post", c"patch", c"delete", c"put"] {
        if !app.truthy()? || !callable(app.get(name)?)? {
            return Err(state.type_error(&format!(
                "Express app.{} is required",
                name.to_string_lossy()
            )));
        }
    }
    let deps = state.get(c"deps")?;
    let view = state.get(c"view")?;
    let validate = state.get(c"validate")?;
    let opts = fields(
        state,
        &[
            ("providerDefaults", view),
            ("defaultsOwner", state.get(c"owner")?),
            ("saveProviderDefaults", state.get(c"save")?),
            ("validProviderId", validate),
        ],
    )?;
    for key in [
        c"providers",
        c"providerRouterRuntime",
        c"findProviderReferences",
        c"getAuxConfig",
        c"persistedSessions",
        c"applySessionPatch",
        c"previewSessionPatch",
        c"clearAuxProvider",
        c"providerRelayShares",
        c"getPort",
        c"claudeCmd",
        c"relayModelCatalogRuntime",
        c"codexAccountModelCatalogRuntime",
        c"providerLimitCache",
        c"limitRecorder",
        c"limitCacheStaleMs",
    ] {
        opts.set(key, deps.get(key)?)?;
    }
    opts.set(c"now", state.get(c"now")?)?;
    opts.set(c"logger", state.get(c"logger")?)?;
    locality(deps, opts)?;
    let ports = root(state)?;
    ports.get(c"mountProviders")?.call_plain(&[app, opts])?;
    let sub = fields(
        state,
        &[
            ("providerDefaults", view),
            ("sessions", deps.get(c"persistedSessions")?),
            ("validProviderId", validate),
            ("providers", deps.get(c"providers")?),
            ("applySessionPatch", deps.get(c"applySessionPatch")?),
            ("previewSessionPatch", deps.get(c"previewSessionPatch")?),
            ("persistDefaults", state.get(c"persist")?),
        ],
    )?;
    locality(deps, sub)?;
    ports.get(c"mountSubagent")?.call_plain(&[app, sub])?;
    undef(state)
}

fn create<'a>(ports: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    let deps = check(args[0])?;
    let now = deps.get(c"now")?;
    let clock = if callable(now)? {
        now
    } else {
        ports.global()?.get(c"Date")?.get(c"now")?
    };
    let logger = or(deps.get(c"logger")?, ports.global()?.get(c"console")?)?;
    let defaults = ports.get(c"defaults")?;
    let injected = deps.get(c"providerDefaultsOwner")?;
    let owner = if injected.truthy()? {
        injected
    } else {
        call(
            defaults,
            c"getProviderDefaultsOwner",
            &[deps.get(c"providerDefaultsFile")?],
        )?
    };
    let view = call(defaults, c"providerDefaultsView", &[owner])?;
    let providers = deps.get(c"providers")?;
    if callable(providers.get(c"normalizeOfficialProviderId")?)? {
        for cli in ["claude", "codex"] {
            let key = text(ports, cli)?;
            let previous = call(owner, c"get", &[key])?;
            let current = call(providers, c"normalizeOfficialProviderId", &[key, previous])?;
            call(owner, c"set", &[key, current])?;
        }
    }
    let state = fields(
        ports,
        &[
            ("ports", ports),
            ("deps", deps),
            ("owner", owner),
            ("view", view),
            ("logger", logger),
            ("now", clock),
        ],
    )?;
    let validate = function(state, "validProviderId", 2, 2, valid)?;
    state.set(c"validate", validate)?;
    state.set(
        c"save",
        function(state, "saveProviderDefaults", 0, 0, save)?,
    )?;
    state.set(
        c"persist",
        function(state, "persistProviderDefaults", 0, 1, persist)?,
    )?;
    let out = fields(
        state,
        &[
            ("providerDefaults", view),
            ("validProviderId", validate),
            (
                "mountManagementRoutes",
                function(state, "mountManagementRoutes", 1, 1, mount)?,
            ),
        ],
    )?;
    call(ports.global()?.get(c"Object")?, c"freeze", &[out])
}

#[napi]
pub fn provider_management_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let api = methods(
        p,
        &[
            ("assertProviderRouteDeps", 1, |_, a| check(a[0])),
            ("createProviderRoutes", 1, create),
            ("mountProviderRoutes", 2, |p, a| {
                let routes = create(p, &mut [a[1]])?;
                call(routes, c"mountManagementRoutes", &[a[0]])?;
                Ok(routes)
            }),
            ("publicError", 2, |p, a| sanitize(p, a[0], a[1])),
        ],
    )?;
    let default_ids = fields(p, &[("claude", null(p)?), ("codex", null(p)?)])?;
    api.set(
        c"DEFAULT_PROVIDER_IDS",
        call(p.global()?.get(c"Object")?, c"freeze", &[default_ids])?,
    )?;
    Ok(api.raw())
}
