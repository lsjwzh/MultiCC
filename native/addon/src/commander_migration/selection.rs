use super::*;

fn invalid<'a>(p: L<'a>, code: &str) -> Result<L<'a>> {
    fields(p, &[("valid", flag(p, false)?), ("code", text(p, code)?)])
}
fn stamp(v: L<'_>) -> Result<L<'_>> {
    string(or(v.get(c"createdAt")?, text(v, "")?)?)
}
pub(super) fn validity<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let (dir, dirs, h) = (a[0], a[1], default_object(a[2])?);
    let path = dir.optional(c"path")?;
    if !dir.optional(c"id")?.truthy()? || !path.truthy()? {
        return invalid(p, "commander_directory_invalid");
    }
    let exists = h.get(c"exists")?;
    let home = h.get(c"isHomeOrAbove")?;
    if !callable(exists)?
        || !exists.call_plain(&[path])?.truthy()?
        || !callable(home)?
        || home.call_plain(&[path])?.truthy()?
    {
        return invalid(p, "commander_directory_invalid");
    }
    if !h
        .catch(|| h.get(c"isDirectory")?.call_plain(&[path]))?
        .map(|v| v.truthy())
        .transpose()?
        .unwrap_or(false)
    {
        return invalid(p, "commander_directory_invalid");
    }
    let real = h.get(c"realPathOf")?;
    let physical = real.call_plain(&[path])?;
    let choices = array(p)?;
    call(dirs, c"values", &[])?.for_each(|v| {
        if v.optional(c"id")?.truthy()?
            && v.get(c"path")?.truthy()?
            && real.call_plain(&[v.get(c"path")?])?.equals(physical)?
        {
            push(choices, v)?
        }
        Ok(())
    })?;
    let cmp = function(p, "byCreation", 2, 2, |_, a| {
        let order = compare(stamp(a[0])?, stamp(a[1])?)?;
        if !order.truthy()? {
            compare(string(a[0].get(c"id")?)?, string(a[1].get(c"id")?)?)
        } else {
            Ok(order)
        }
    })?;
    call(choices, c"sort", &[cmp])?;
    let first = choices.element(0)?;
    if first.truthy()? && !first.get(c"id")?.equals(dir.get(c"id")?)? {
        invalid(p, "commander_directory_duplicate")
    } else {
        fields(p, &[("valid", flag(p, true)?)])
    }
}
fn activity(v: L<'_>) -> Result<L<'_>> {
    let mut t = v.get(c"updatedAt")?;
    if !t.truthy()? {
        t = v.get(c"createdAt")?
    }
    string(or(t, text(v, "")?)?)
}
pub(super) fn choose<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let o = default_object(a[0])?;
    let dir = o.get(c"directory")?;
    let supported = array(p)?;
    let input = o.get(c"supportedClis")?;
    if input.is_array()? {
        input.for_each(|v| {
            let id = clean(v)?;
            if id.truthy()? {
                push(supported, id)?
            }
            Ok(())
        })?
    }
    let fleet = array(p)?;
    let records = o.get(c"records")?;
    if records.truthy()? {
        call(records, c"values", &[])?.for_each(|v| {
            if v.truthy()?
                && v.get(c"dirId")?.equals(dir.optional(c"id")?)?
                && v.get(c"kind")?.is_string("chat")?
                && !v.get(c"ephemeral")?.truthy()?
            {
                push(fleet, v)?
            }
            Ok(())
        })?;
    }
    call(
        fleet,
        c"sort",
        &[function(p, "byActivity", 2, 2, |_, a| {
            compare(activity(a[1])?, activity(a[0])?)
        })?],
    )?;
    let candidates = array(p)?;
    let add = |v| -> Result<()> {
        let id = clean(v)?;
        if id.truthy()? && contains(supported, id)? && !contains(candidates, id)? {
            push(candidates, id)?
        }
        Ok(())
    };
    add(dir.optional(c"commanderCli")?)?;
    add(dir.optional(c"defaultCli")?)?;
    add(o.get(c"preset")?.optional(c"defaultCli")?)?;
    fleet.for_each(|v| add(v.get(c"cli")?))?;
    add(text(p, "codex")?)?;
    add(text(p, "claude")?)?;
    supported.for_each(add)?;
    let availability = o.get(c"availability")?;
    let mut chosen = None;
    if !availability.nullish()? {
        candidates.for_each_while(|id| {
            let v = availability.get_key(id)?;
            if v.is_true()? || object(v)? && !v.nullish()? && v.optional(c"available")?.is_true()? {
                chosen = Some(id);
                return Ok(false);
            }
            Ok(true)
        })?;
    }
    let Some(cli) = chosen else {
        return fields(
            p,
            &[
                ("ok", flag(p, false)?),
                ("code", text(p, "commander_cli_unavailable")?),
                ("candidates", candidates),
            ],
        );
    };
    let list_port = o.get(c"listProviders")?;
    let providers = array(p)?;
    if callable(list_port)? {
        let rows = list_port.call_plain(&[cli])?;
        if rows.truthy()? {
            rows.for_each(|v| {
                let id = clean(v.optional(c"id")?)?;
                if id.truthy()? {
                    push(providers, id)?
                }
                Ok(())
            })?
        }
    }
    let defaults = o.get(c"providerDefaults")?;
    let mut provider = if defaults.nullish()? {
        null(p)?
    } else {
        clean(defaults.get_key(cli)?)?
    };
    if !contains(providers, provider)? {
        provider = or(providers.element(0)?, null(p)?)?;
        fleet.for_each_while(|v| {
            if v.get(c"cli")?.equals(cli)? {
                let id = clean(v.get(c"provider")?)?;
                if contains(providers, id)? {
                    provider = id;
                    return Ok(false);
                }
            }
            Ok(true)
        })?;
    }
    fields(
        p,
        &[
            ("ok", flag(p, true)?),
            ("cli", cli),
            ("provider", provider),
            ("model", null(p)?),
        ],
    )
}
