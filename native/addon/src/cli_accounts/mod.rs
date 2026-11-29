//! Per-lane account selection. Credentials are placed only on a child's environment.
mod store;
use crate::event_push_ports::util::*;
use napi_derive::napi;

const KEY_ENV: &str = "MULTICC_OPENCODE_ACCOUNT_KEY";
const PROVIDERS: &[&str] = &["opencode", "opencode-go", "opencodego"];

fn freeze(v: L<'_>) -> Result<L<'_>> {
    call(v.global()?.get(c"Object")?, c"freeze", &[v])
}
fn key_lane(cli: L<'_>) -> Result<bool> {
    Ok(matches!(
        s(or(cli, text(cli, "")?)?)?.as_str(),
        "opencode" | "commandcode"
    ))
}
fn session_lane(cli: L<'_>) -> Result<bool> {
    Ok(key_lane(cli)? || eq(string(cli)?, "agy")?)
}
fn plain(v: L<'_>) -> Result<bool> {
    Ok(object(v)? && !v.is_array()? && !v.nullish()?)
}
fn plain_map(v: L<'_>) -> Result<L<'_>> {
    if plain(v)? {
        Ok(v)
    } else {
        obj(v)
    }
}
fn is_string(v: L<'_>) -> Result<bool> {
    Ok(v.kind()? == sys::ValueType::napi_string)
}
fn invalid<'a>(p: L<'a>, message: &str, code: &str) -> Result<L<'a>> {
    let error = error_value(p, message)?;
    error.set(c"code", text(p, code)?)?;
    Err(error.throw_error())
}
fn remove_key<'a>(v: L<'a>, key: L<'a>) -> Result<()> {
    call(v.global()?.get(c"Reflect")?, c"deleteProperty", &[v, key])?;
    Ok(())
}
fn selected<'a>(record: L<'a>, cli: L<'a>) -> Result<L<'a>> {
    let value = plain_map(record.optional(c"cliAccounts")?)?.get_key(cli)?;
    if is_string(value)? && value.truthy()? {
        Ok(value)
    } else {
        null(record)
    }
}
fn config(raw: L<'_>) -> Result<L<'_>> {
    let existing = raw.catch(|| parse(raw))?.unwrap_or(null(raw)?);
    let out = spread(plain_map(existing)?)?;
    let providers = spread(plain_map(out.get(c"provider")?)?)?;
    for name in PROVIDERS {
        let k = text(raw, name)?;
        let entry = spread(plain_map(providers.get_key(k)?)?)?;
        let options = spread(plain_map(entry.get(c"options")?)?)?;
        options.set(c"apiKey", text(raw, "{env:MULTICC_OPENCODE_ACCOUNT_KEY}")?)?;
        entry.set(c"options", options)?;
        providers.define_key(k, entry)?;
    }
    out.set(c"provider", providers)?;
    stringify(out)
}
fn apply<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let cli = if a[3].undefined()? {
        a[1].optional(c"cli")?
    } else {
        a[3]
    };
    if !key_lane(cli)? {
        return Ok(a[0]);
    }
    let id = selected(a[1], cli)?;
    if !id.truthy()? {
        return Ok(a[0]);
    }
    let key = p
        .catch(|| call(a[2], c"readKey", &[cli, id]))?
        .unwrap_or(null(p)?);
    if !key.truthy()? {
        let name = call(p.get(c"capability")?, c"displayNameOf", &[cli])?;
        return invalid(
            p,
            &format!(
                "所选 {} 账户已不存在或缺少 API Key，请在运行配置里重新选择账户",
                s(name)?
            ),
            "CLI_KEY_ACCOUNT_MISSING",
        );
    }
    let next = spread(a[0])?;
    if eq(cli, "commandcode")? {
        next.set(c"COMMAND_CODE_API_KEY", key)?
    } else {
        next.set(c"MULTICC_OPENCODE_ACCOUNT_KEY", key)?;
        next.set(
            c"OPENCODE_CONFIG_CONTENT",
            config(next.get(c"OPENCODE_CONFIG_CONTENT")?)?,
        )?;
    }
    Ok(next)
}
fn exists<'a>(p: L<'a>, store: L<'a>, opts: L<'a>, cli: L<'a>, id: L<'a>) -> Result<bool> {
    if !is_string(id)? {
        return Ok(false);
    }
    if eq(cli, "agy")? {
        let custom = opts.optional(c"hasAgyAccount")?;
        let check = if custom.undefined()? {
            p.get(c"agy")?.get(c"hasAccount")?
        } else {
            custom
        };
        check.call_plain(&[id])?.truthy()
    } else {
        Ok(key_lane(cli)? && call(store, c"has", &[cli, id])?.truthy()?)
    }
}
fn nonempty(v: L<'_>) -> Result<L<'_>> {
    if length(keys(v)?)? > 0 {
        Ok(v)
    } else {
        null(v)
    }
}
fn patch<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let success = |v| fields(p, &[("ok", flag(p, true)?), ("value", v)]);
    let fail = |reason: &str| fields(p, &[("ok", flag(p, false)?), ("error", text(p, reason)?)]);
    if a[1].equals(null(p)?)? {
        return success(null(p)?);
    }
    if !plain(a[1])? {
        return fail("cliAccounts must be an object of {cli: accountId}");
    }
    let next = spread(plain_map(a[0])?)?;
    let items = entries(a[1])?;
    for i in 0..length(items)? {
        let item = items.element(i)?;
        let cli = item.element(0)?;
        let id = item.element(1)?;
        if !session_lane(cli)? {
            return fail("cliAccounts only supports commandcode, opencode, agy");
        }
        if id.nullish()? || eq(id, "")? {
            remove_key(next, cli)?;
            continue;
        }
        if !exists(p, a[2], default_object(a[3])?, cli, id)? {
            let name = call(p.get(c"capability")?, c"displayNameOf", &[cli])?;
            return fail(&format!("{} 账户不存在", s(name)?));
        }
        next.define_key(cli, id)?;
    }
    success(nonempty(next)?)
}
fn retain<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let kept = obj(p)?;
    let items = entries(plain_map(a[0])?)?;
    for i in 0..length(items)? {
        let item = items.element(i)?;
        let cli = item.element(0)?;
        let id = item.element(1)?;
        if exists(p, a[1], default_object(a[2])?, cli, id)? {
            kept.define_key(cli, id)?
        }
    }
    nonempty(kept)
}
fn release<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let records = list(call(a[0], c"values", &[])?)?;
    let mut changed = 0;
    for i in 0..length(records)? {
        let record = records.element(i)?;
        let map = plain_map(record.optional(c"cliAccounts")?)?;
        if map.get_key(a[1])?.equals(a[2])? {
            let next = spread(map)?;
            remove_key(next, a[1])?;
            if length(keys(next)?)? > 0 {
                record.assign(c"cliAccounts", next)?
            } else {
                record.delete(c"cliAccounts")?
            }
            changed += 1;
        }
    }
    num(p, changed as f64)
}
#[napi]
pub fn cli_key_accounts_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let out = defaulted_methods(
        p,
        &[
            ("createCliKeyAccountStore", 0, 1, |p, a| {
                store::new(p, default_object(a[0])?)
            }),
            ("sharedCliKeyAccountStore", 0, 0, |p, _| {
                let shared = p.get(c"shared")?;
                if shared.truthy()? {
                    return Ok(shared);
                }
                let value = store::new(p, obj(p)?)?;
                p.set(c"shared", value)?;
                Ok(value)
            }),
            ("isKeyAccountCli", 1, 1, |p, a| flag(p, key_lane(a[0])?)),
            ("isSessionAccountCli", 1, 1, |p, a| {
                flag(p, session_lane(a[0])?)
            }),
            ("selectedAccountId", 2, 2, |_, a| selected(a[0], a[1])),
            ("mergeOpenCodeConfig", 1, 1, |_, a| config(a[0])),
            ("applyCliKeyAccountEnv", 3, 4, apply),
            ("mergeCliAccountsPatch", 3, 4, patch),
            ("retainExistingCliAccounts", 2, 3, retain),
            ("releaseCliAccountReferences", 3, 3, release),
        ],
    )?;
    out.set(
        c"KEY_ACCOUNT_CLIS",
        freeze(strings(p, &["commandcode", "opencode"])?)?,
    )?;
    out.set(
        c"SESSION_ACCOUNT_CLIS",
        freeze(strings(p, &["commandcode", "opencode", "agy"])?)?,
    )?;
    out.set(
        c"OPENCODE_ACCOUNT_PROVIDERS",
        freeze(strings(p, PROVIDERS)?)?,
    )?;
    out.set(c"OPENCODE_KEY_ENV", text(p, KEY_ENV)?)?;
    Ok(out.raw())
}
