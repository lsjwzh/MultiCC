//! Route selection and per-launch account overlays for terminal and chat children.
use super::*;
use std::ffi::CStr;
fn override_field<'a>(
    overrides: L<'a>,
    key: &CStr,
    session: L<'a>,
    fallback: &CStr,
) -> Result<L<'a>> {
    let value = overrides.get(key)?;
    if value.undefined()? {
        session.get(fallback)
    } else {
        Ok(value)
    }
}
pub(super) fn binding<'a>(state: L<'a>, session: L<'a>, overrides: L<'a>) -> Result<L<'a>> {
    let value = if object(session)? {
        session
    } else {
        obj(state)?
    };
    let ports = root(state)?;
    let cli = overrides.get(c"cli")?;
    let cli = if cli.truthy()? {
        cli
    } else {
        or(value.get(c"cli")?, text(state, "claude")?)?
    };
    let requested = override_field(overrides, c"providerId", value, c"provider")?;
    let providers = state.get(c"providers")?;
    let login = value.get(c"loginFlow")?.truthy()?;
    let provider = if !login && callable(providers.get(c"normalizeOfficialProviderId")?)? {
        let family = if eq(cli, "codex-exp")? {
            text(state, "codex")?
        } else if eq(cli, "claude-exp")? {
            text(state, "claude")?
        } else {
            cli
        };
        call(
            providers,
            c"normalizeOfficialProviderId",
            &[family, requested],
        )?
    } else {
        requested
    };
    let account = overrides.get(c"accountId")?;
    let account = if !account.undefined()? {
        account
    } else if login {
        null(state)?
    } else {
        call(
            ports.get(c"keyAccountApi")?,
            c"selectedAccountId",
            &[value, cli],
        )?
    };
    let mut id = overrides.get(c"sessionId")?;
    if !id.truthy()? {
        id = value.get(c"id")?;
    }
    if !id.truthy()? {
        id = value.get(c"sessionId")?;
    }
    let input = fields(
        state,
        &[
            ("sessionId", id),
            ("cli", cli),
            ("providerId", provider),
            (
                "model",
                override_field(overrides, c"model", value, c"model")?,
            ),
            (
                "roleKind",
                or(overrides.get(c"roleKind")?, text(state, "main")?)?,
            ),
        ],
    )?;
    if account.truthy()? {
        input.set(c"accountId", account)?;
    }
    for key in [c"agentRole", c"routeName"] {
        let v = overrides.get(key)?;
        if v.truthy()? {
            input.set(key, v)?;
        }
    }
    call(state.get(c"port")?, c"createBinding", &[input])
}
fn codex(cli: L<'_>) -> Result<bool> {
    Ok(eq(cli, "codex")? || eq(cli, "codex-exp")?)
}
fn legacy_route(state: L<'_>, binding: L<'_>, child: bool) -> Result<bool> {
    let ports = root(state)?;
    let cli = binding.get(c"cli")?;
    let provider = binding.get(c"providerId")?;
    let vendor = !provider.truthy()? && has(ports.get(c"vendorNativeSet")?, cli)?;
    let mode = state.get(c"mode")?;
    if (child && eq(mode, "shadow")?) || eq(cli, "pi")? || vendor {
        return Ok(true);
    }
    if !eq(mode, "cpr")? || !codex(cli)? || !provider.truthy()? {
        return Ok(false);
    }
    let providers = state.get(c"providers")?;
    let record = call(
        providers,
        c"getProvider",
        &[text(state, "codex")?, provider],
    )?;
    Ok(callable(providers.get(c"isOfficialCodexOAuthProvider")?)?
        && call(providers, c"isOfficialCodexOAuthProvider", &[record])?.truthy()?)
}
fn environment<'a>(
    state: L<'a>,
    mut result: L<'a>,
    session: L<'a>,
    binding: L<'a>,
) -> Result<L<'a>> {
    if !result.truthy()? {
        return Ok(result);
    }
    let ports = root(state)?;
    let cli = binding.get(c"cli")?;
    if eq(cli, "agy")? {
        let pin = call(
            ports.get(c"agyAccounts")?,
            c"accountEnv",
            &[undef(state)?, binding.get(c"accountId")?],
        )?;
        if pin.truthy()? {
            let env = merged(state, &[result.get(c"env")?, pin])?;
            result = copy(result, &[("env", env)])?;
        }
    }
    let accounts = ports.get(c"keyAccountApi")?;
    if call(accounts, c"selectedAccountId", &[session, cli])?.truthy()? {
        let env = call(
            accounts,
            c"applyCliKeyAccountEnv",
            &[
                or(result.get(c"env")?, obj(state)?)?,
                session,
                state.get(c"accounts")?,
                cli,
            ],
        )?;
        result = copy(result, &[("env", env)])?;
    }
    let mut env = result.get(c"env")?;
    if !env.truthy()? {
        return Ok(result);
    }
    let proxy = ports.get(c"proxyPolicy")?;
    if codex(cli)? && !call(proxy, c"hasProxyEnv", &[env])?.truthy()? {
        let snapshot = state.get(c"childProxyEnv")?.call_plain(&[])?;
        if snapshot.truthy()? {
            env = spread(env)?;
            for (upper, lower) in [
                (c"HTTP_PROXY", c"http_proxy"),
                (c"HTTPS_PROXY", c"https_proxy"),
                (c"NO_PROXY", c"no_proxy"),
            ] {
                let value = or(snapshot.get(upper)?, text(state, "")?)?;
                env.set(lower, value)?;
                env.set(upper, value)?;
            }
        }
    }
    let merged = call(proxy, c"ensureLoopbackNoProxyEnv", &[env])?;
    if merged.equals(env)? {
        Ok(result)
    } else {
        copy(result, &[("env", merged)])
    }
}
pub(super) fn spawn_env<'a>(state: L<'a>, session: L<'a>, overrides: L<'a>) -> Result<L<'a>> {
    let binding = binding(state, session, default_object(overrides)?)?;
    let result = if legacy_route(state, binding, false)? {
        let view = call(
            root(state)?.get(c"providerBinding")?,
            c"toLegacyProviderView",
            &[binding],
        )?;
        call(state.get(c"legacy")?, c"resolveSpawnEnv", &[view])?
    } else {
        call(state.get(c"port")?, c"resolveSpawn", &[binding])?
    };
    environment(state, result, session, binding)
}
pub(super) fn child_env<'a>(
    state: L<'a>,
    base: L<'a>,
    session: L<'a>,
    extra: L<'a>,
    overrides: L<'a>,
) -> Result<L<'a>> {
    let binding = binding(state, session, default_object(overrides)?)?;
    let (router, input) = if legacy_route(state, binding, true)? {
        (
            state.get(c"legacy")?,
            call(
                root(state)?.get(c"providerBinding")?,
                c"toLegacyProviderView",
                &[binding],
            )?,
        )
    } else {
        (state.get(c"port")?, binding)
    };
    let result = call(router, c"buildChildEnv", &[base, input, extra])?;
    environment(state, result, session, binding)
}
