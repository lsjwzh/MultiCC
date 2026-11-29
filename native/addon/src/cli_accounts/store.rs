use super::*;

fn lane<'a>(p: L<'a>, cli: L<'a>) -> Result<L<'a>> {
    if !key_lane(cli)? {
        return invalid(
            p,
            &format!("不支持的 CLI：{}", s(cli)?),
            "CLI_KEY_ACCOUNT_CLI_UNSUPPORTED",
        );
    }
    call(root(p)?.get(c"path")?, c"join", &[p.get(c"base")?, cli])
}
fn file<'a>(p: L<'a>, cli: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let id = string(or(id, text(p, "")?)?)?;
    if !call(
        root(p)?.get(c"official")?.get(c"ACCOUNT_ID_PATTERN")?,
        c"test",
        &[id],
    )?
    .truthy()?
    {
        return invalid(p, "账户 id 无效", "CLI_KEY_ACCOUNT_ID_INVALID");
    }
    let filename = cat(p, &[id, text(p, ".json")?])?;
    call(root(p)?.get(c"path")?, c"join", &[lane(p, cli)?, filename])
}
fn data<'a>(p: L<'a>, cli: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let value = p
        .catch(|| read_json(p, file(p, cli, id)?))?
        .unwrap_or(null(p)?);
    if plain(value)? {
        Ok(value)
    } else {
        null(p)
    }
}
fn trimmed(v: L<'_>) -> Result<L<'_>> {
    call(string(coalesce(v, text(v, "")?)?)?, c"trim", &[])
}
fn label(v: L<'_>) -> Result<L<'_>> {
    let cleaned = replace(
        string(coalesce(v, text(v, "")?)?)?,
        r"[\u0000-\u001f\u007f]",
        "g",
        "",
    )?;
    slice(call(cleaned, c"trim", &[])?, 0., Some(64.))
}
fn valid(v: L<'_>) -> Result<bool> {
    let key = s(v)?;
    Ok((8..=512).contains(&key.len()) && key.bytes().all(|b| (0x21..=0x7e).contains(&b)))
}
fn normalize(v: L<'_>) -> Result<L<'_>> {
    let key = trimmed(v)?;
    if valid(key)? {
        Ok(key)
    } else {
        invalid(
            v,
            "API Key 格式无效（8–512 个可见字符，不能含空格）",
            "CLI_KEY_ACCOUNT_INVALID",
        )
    }
}
fn describe<'a>(id: L<'a>, v: L<'a>) -> Result<L<'a>> {
    let key = v.get(c"apiKey")?;
    let hint = if is_string(key)? && length(key)? >= 12 {
        cat(v, &[text(v, "…")?, slice(key, -4., None)?])?
    } else {
        text(v, "")?
    };
    let name = v.get(c"label")?;
    let timestamp = |v: L<'a>| or(num(v, v.number()?)?, null(v)?);
    fields(
        v,
        &[
            ("id", string(id)?),
            ("label", if is_string(name)? { name } else { text(v, "")? }),
            ("keyHint", hint),
            ("createdAt", timestamp(v.get(c"createdAt")?)?),
            ("updatedAt", timestamp(v.get(c"updatedAt")?)?),
        ],
    )
}
fn get_record<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let value = data(p, a[0], a[1])?;
    if value.nullish()? {
        null(p)
    } else {
        describe(a[1], value)
    }
}
fn listing<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let path = lane(p, a[0])?;
    let entries = p.catch(|| {
        call(
            root(p)?.get(c"fs")?,
            c"readdirSync",
            &[path, fields(p, &[("withFileTypes", flag(p, true)?)])?],
        )
    })?;
    let out = array(p)?;
    if let Some(entries) = entries {
        for i in 0..length(entries)? {
            let e = entries.element(i)?;
            if !call(e, c"isFile", &[])?.truthy()? {
                continue;
            }
            let name = e.get(c"name")?;
            if !s(name)?.ends_with(".json") {
                continue;
            }
            let id = slice(name, 0., Some(-5.))?;
            let value = data(p, a[0], id)?;
            if !value.nullish()? {
                push(out, describe(id, value)?)?
            }
        }
    }
    let order = function(p, "", 2, 2, |p, a| {
        num(
            p,
            a[0].get(c"createdAt")?.number()? - a[1].get(c"createdAt")?.number()?,
        )
    })?;
    call(out, c"sort", &[order])
}
fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let dir = lane(p, a[0])?;
    let input = default_object(a[1])?;
    let key = normalize(input.get(c"apiKey")?)?;
    let random = call(root(p)?.get(c"crypto")?, c"randomBytes", &[num(p, 8.)?])?;
    let id = call(random, c"toString", &[text(p, "hex")?])?;
    let at = date_now(p)?;
    let v = fields(
        p,
        &[
            ("apiKey", key),
            ("label", label(input.get(c"label")?)?),
            ("createdAt", at),
            ("updatedAt", at),
        ],
    )?;
    let security = root(p)?.get(c"security")?;
    call(security, c"ensurePrivateDir", &[dir])?;
    call(security, c"atomicWriteJson", &[file(p, a[0], id)?, v])?;
    describe(id, v)
}
fn update<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let v = data(p, a[0], a[1])?;
    if v.nullish()? {
        return null(p);
    }
    let patch = default_object(a[2])?;
    v.set(c"updatedAt", date_now(p)?)?;
    let name = patch.get(c"label")?;
    let key = patch.get(c"apiKey")?;
    if !name.undefined()? {
        v.set(c"label", label(name)?)?
    }
    if !key.undefined()? && !eq(key, "")? {
        v.set(c"apiKey", normalize(key)?)?
    }
    call(
        root(p)?.get(c"security")?,
        c"atomicWriteJson",
        &[file(p, a[0], a[1])?, v],
    )?;
    describe(a[1], v)
}
pub(super) fn new<'a>(ports: L<'a>, opts: L<'a>) -> Result<L<'a>> {
    let dir = with_default(
        opts.get(c"root")?,
        ports.get(c"official")?.get(c"DEFAULT_ROOT")?,
    )?;
    let base = call(
        ports.get(c"path")?,
        c"resolve",
        &[dir, text(ports, "cli-keys")?],
    )?;
    let p = fields(ports, &[("ports", ports), ("base", base)])?;
    let out = defaulted_methods(
        p,
        &[
            ("list", 1, 1, listing),
            ("get", 2, 2, get_record),
            ("has", 2, 2, |p, a| flag(p, !get_record(p, a)?.nullish()?)),
            ("create", 1, 2, create),
            ("update", 2, 3, update),
            ("remove", 2, 2, |p, a| {
                let f = file(p, a[0], a[1])?;
                let fs = root(p)?.get(c"fs")?;
                if !call(fs, c"existsSync", &[f])?.truthy()? {
                    return flag(p, false);
                }
                call(
                    fs,
                    c"rmSync",
                    &[f, fields(p, &[("force", flag(p, true)?)])?],
                )?;
                flag(p, true)
            }),
            ("readKey", 2, 2, |p, a| {
                let v = data(p, a[0], a[1])?.optional(c"apiKey")?;
                if !is_string(v)? {
                    return null(p);
                }
                let key = trimmed(v)?;
                if valid(key)? {
                    Ok(key)
                } else {
                    null(p)
                }
            }),
        ],
    )?;
    out.set(c"root", base)?;
    freeze(out)
}
