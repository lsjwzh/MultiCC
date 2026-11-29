use super::*;
pub(super) fn safe<'a>(p: L<'a>, provider: L<'a>, app: L<'a>, id: L<'a>) -> Result<L<'a>> {
    if !provider.truthy()? {
        return null(p);
    }
    let aliases = obj(p)?;
    let table = provider.get(c"aliasMap")?;
    if object(table)? && !table.is_array()? {
        let pairs = entries(table)?;
        for i in 0..length(pairs)? {
            let pair = pairs.element(i)?;
            let entry = pair.element(1)?;
            if entry.nullish()? {
                continue;
            }
            let (model, name) = if object(entry)? && !entry.is_array()? {
                (
                    string(coalesce(entry.get(c"model")?, text(p, "")?)?)?,
                    string(coalesce(entry.get(c"name")?, text(p, "")?)?)?,
                )
            } else {
                (string(entry)?, text(p, "")?)
            };
            aliases.set_key(
                pair.element(0)?,
                freeze(fields(p, &[("model", model), ("name", name)])?)?,
            )?;
        }
    }
    let model_options = provider.get(c"modelOptions")?;
    let models = if model_options.is_array()? {
        model_options
    } else {
        let value = provider.get(c"models")?;
        if value.is_array()? {
            value
        } else if value.truthy()? {
            array_of(p, &[value])?
        } else {
            array(p)?
        }
    };
    let id = or(provider.get(c"id")?, or(id, text(p, "")?)?)?;
    let url = or(
        provider.get(c"baseUrl")?,
        or(provider.get(c"url")?, null(p)?)?,
    )?;
    let str_fn = p.global()?.get(c"String")?;
    let clis = provider.get(c"compatibleClis")?;
    let clis = if clis.is_array()? {
        call(clis, c"map", &[str_fn])?
    } else {
        array(p)?
    };
    let mut token = false;
    for key in [c"hasToken", c"tokenMask", c"authToken", c"apiKey"] {
        if provider.get(key)?.truthy()? {
            token = true;
            break;
        }
    }
    let out = fields(
        p,
        &[
            ("id", string(id)?),
            (
                "appType",
                string(or(provider.get(c"appType")?, or(app, text(p, "")?)?)?)?,
            ),
            ("name", string(or(provider.get(c"name")?, id)?)?),
            (
                "baseUrl",
                if url.nullish()? {
                    null(p)?
                } else {
                    diagnostics::scrub(p, url, set(p)?)?
                },
            ),
            ("modelOptions", freeze(call(models, c"map", &[str_fn])?)?),
            ("aliasMap", freeze(aliases)?),
            ("compatibleClis", freeze(clis)?),
            ("aliasOnly", flag(p, provider.get(c"aliasOnly")?.truthy()?)?),
            (
                "isOfficial",
                flag(p, provider.get(c"isOfficial")?.truthy()?)?,
            ),
            ("hasToken", flag(p, token)?),
        ],
    )?;
    for key in [c"source", c"model", c"protocol", c"apiFormat", c"wireApi"] {
        let v = provider.get(key)?;
        out.set(key, if v.nullish()? { null(p)? } else { string(v)? })?;
    }
    freeze(out)
}
