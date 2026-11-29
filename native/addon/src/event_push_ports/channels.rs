//! Plugin subscription ownership, validation and asynchronous delivery receipts.
use super::{errors, util::*};
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    let out = defaulted_methods(p, &[("createChannelSubscriptions", 0, 1, create)])?;
    out.set(
        c"ChannelSubscriptionError",
        root(p)?.get(c"errors")?.get(c"ChannelSubscriptionError")?,
    )?;
    out.set(c"MAX_SUBSCRIPTIONS", num(p, 50.)?)?;
    Ok(out)
}
pub(super) fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let d = default_object(a[0])?;
    let file = d.get(c"file")?;
    let clock = with_default(d.get(c"now")?, p.global()?.get(c"Date")?.get(c"now")?)?;
    let make_id = or(
        d.get(c"idFactory")?,
        function(p, "", 0, 0, |p, _| {
            cat(
                p,
                &[
                    text(p, "chs_")?,
                    call(
                        call(root(p)?.get(c"crypto")?, c"randomBytes", &[num(p, 5.)?])?,
                        c"toString",
                        &[text(p, "hex")?],
                    )?,
                ],
            )
        })?,
    )?;
    let logger = with_default(d.get(c"logger")?, p.global()?.get(c"console")?)?;
    let check = with_default(d.get(c"checkTarget")?, registry(p)?.get(c"checkTarget")?)?;
    let deliver = with_default(d.get(c"deliver")?, registry(p)?.get(c"deliver")?)?;
    if !file.truthy()? {
        return Err(p.type_error("[channel-subscriptions] file is required"));
    }
    let state = fields(
        p,
        &[
            ("ports", root(p)?),
            ("file", file),
            ("now", clock),
            ("makeId", make_id),
            ("logger", logger),
            ("checkTarget", check),
            ("deliver", deliver),
            ("list", array(p)?),
            ("loadFailed", flag(p, false)?),
        ],
    )?;
    load(state, &mut [])?;
    let stop = call(
        registry(state)?,
        c"addUsageSource",
        &[function(state, "", 0, 0, usage)?],
    )?;
    let out = methods(
        state,
        &[
            ("list", 0, view),
            ("replace", 1, replace_all),
            ("upsert", 1, upsert),
            ("remove", 1, remove),
            ("hasEnabled", 0, enabled),
            ("dispatch", 1, dispatch),
            ("test", 1, test),
            ("reload", 0, load),
        ],
    )?;
    out.set(c"stop", stop)?;
    Ok(out)
}
fn ids<'a>(p: L<'a>, plugin: L<'a>, target: L<'a>) -> Result<bool> {
    Ok(
        call(registry(p)?.get(c"PLUGIN_ID")?, c"test", &[plugin])?.truthy()?
            && call(registry(p)?.get(c"TARGET_ID")?, c"test", &[target])?.truthy()?,
    )
}
fn categories<'a>(p: L<'a>, value: L<'a>) -> Result<L<'a>> {
    let allowed = registry(p)?.get(c"CATEGORIES")?;
    let out = array(p)?;
    if value.nullish()? {
        for i in 0..length(allowed)? {
            let c = allowed.element(i)?;
            if contains(registry(p)?.get(c"DEFAULT_CATEGORIES")?, c)? {
                push(out, c)?;
            }
        }
        return Ok(out);
    }
    if !value.is_array()? {
        return Err(errors::channel(
            p,
            "invalid",
            "categories must be a list",
            400.,
        )?);
    }
    for i in 0..length(allowed)? {
        let c = allowed.element(i)?;
        if contains(value, c)? {
            push(out, c)?;
        }
    }
    for i in 0..length(value)? {
        if !contains(allowed, value.element(i)?)? {
            return Err(errors::failure(
                p,
                "ChannelSubscriptionError",
                &[
                    text(p, "invalid")?,
                    cat(
                        p,
                        &[text(p, "categories must be among ")?, join(allowed, ", ")?],
                    )?,
                ],
            )?);
        }
    }
    Ok(out)
}
fn load<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let loaded = (|| {
        let raw = read_json(p, p.get(c"file")?)?;
        let data = if raw.truthy()? {
            raw.get(c"subscriptions")?
        } else {
            raw
        };
        let data = if data.is_array()? { data } else { array(p)? };
        let filtered = array(p)?;
        for i in 0..length(data)? {
            let item = data.element(i)?;
            if item.truthy()?
                && ids(
                    p,
                    string(item.get(c"plugin")?)?,
                    string(item.get(c"target")?)?,
                )?
                && item.get(c"id")?.kind()? == sys::ValueType::napi_string
            {
                push(filtered, item)?;
            }
        }
        let next = array(p)?;
        let allowed = registry(p)?.get(c"CATEGORIES")?;
        for i in 0..length(filtered)? {
            let item = filtered.element(i)?;
            let picked = array(p)?;
            for j in 0..length(allowed)? {
                let c = allowed.element(j)?;
                if item.get(c"categories")?.is_array()? && contains(item.get(c"categories")?, c)? {
                    push(picked, c)?;
                }
            }
            push(
                next,
                fields(
                    p,
                    &[
                        ("id", item.get(c"id")?),
                        ("plugin", item.get(c"plugin")?),
                        ("target", item.get(c"target")?),
                        ("categories", picked),
                        ("enabled", flag(p, !item.get(c"enabled")?.is_false()?)?),
                        ("createdAt", or(item.get(c"createdAt")?, null(p)?)?),
                        ("updatedAt", or(item.get(c"updatedAt")?, null(p)?)?),
                    ],
                )?,
            )?;
        }
        p.set(c"list", next)
    })();
    if let Err(error) = loaded {
        let e = caught_value(p, error)?;
        if e.truthy()? && eq(e.get(c"code")?, "ENOENT")? {
            p.set(c"list", array(p)?)?;
            return undef(p);
        }
        p.set(c"loadFailed", flag(p, true)?)?;
        p.set(c"list", array(p)?)?;
        p.catch(|| {
            call(
                p.get(c"logger")?,
                c"warn",
                &[
                    text(p, "[multicc/push] channel subscriptions unreadable")?,
                    if e.truthy()? { e.get(c"message")? } else { e },
                ],
            )
        })?;
    }
    undef(p)
}
fn save<'a>(p: L<'a>, next: L<'a>) -> Result<()> {
    if p.get(c"loadFailed")?.truthy()? {
        return Err(errors::channel(
            p,
            "unreadable",
            "插件渠道订阅文件读不了，先修好或删掉它",
            500.,
        )?);
    }
    root(p)?.get(c"writeJson")?.call_plain(&[
        p.get(c"file")?,
        fields(p, &[("version", num(p, 1.)?), ("subscriptions", next)])?,
    ])?;
    p.set(c"list", next)
}
fn view<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let out = array(p)?;
    let items = p.get(c"list")?;
    for i in 0..length(items)? {
        let item = items.element(i)?;
        push(
            out,
            copy(item, &[("categories", list(item.get(c"categories")?)?)])?,
        )?;
    }
    Ok(out)
}
fn validate<'a>(p: L<'a>, raw: L<'a>, previous: L<'a>) -> Result<L<'a>> {
    if !raw.truthy()? || !object(raw)? {
        return Err(errors::channel(
            p,
            "invalid",
            "subscription must be an object",
            400.,
        )?);
    }
    let plugin = string(or(raw.get(c"plugin")?, text(p, "")?)?)?;
    let target = string(or(raw.get(c"target")?, text(p, "")?)?)?;
    if !ids(p, plugin, target)? {
        return Err(errors::channel(
            p,
            "invalid",
            "invalid plugin or target",
            400.,
        )?);
    }
    let picked = categories(p, raw.get(c"categories")?)?;
    let enabled = !raw.get(c"enabled")?.is_false()?;
    let same = previous.truthy()?
        && previous.get(c"plugin")?.equals(plugin)?
        && previous.get(c"target")?.equals(target)?;
    if !same {
        let problem = p.get(c"checkTarget")?.call_plain(&[plugin, target])?;
        if problem.truthy()? {
            let code = match s(problem)?.as_str() {
                "unknown channel plugin" => "unknownPlugin",
                "unknown channel target" => "unknownTarget",
                "channel plugin not running" => "pluginDown",
                _ => "invalid",
            };
            return Err(errors::failure(
                p,
                "ChannelSubscriptionError",
                &[text(p, code)?, problem],
            )?);
        }
    }
    let at = iso(now(p)?)?;
    fields(
        p,
        &[
            (
                "id",
                if previous.truthy()? {
                    previous.get(c"id")?
                } else {
                    p.get(c"makeId")?.call_plain(&[])?
                },
            ),
            ("plugin", plugin),
            ("target", target),
            ("categories", picked),
            ("enabled", flag(p, enabled)?),
            (
                "createdAt",
                if previous.truthy()? {
                    previous.get(c"createdAt")?
                } else {
                    at
                },
            ),
            ("updatedAt", at),
        ],
    )
}
fn by_id<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let items = p.get(c"list")?;
    for i in 0..length(items)? {
        let item = items.element(i)?;
        if item.get(c"id")?.equals(id)? {
            return Ok(item);
        }
    }
    undef(p)
}
fn replace_all<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let items = a[0];
    if !items.is_array()? || length(items)? > 50 {
        return Err(errors::channel(
            p,
            "invalid",
            "subscriptions must be a list of at most 50",
            400.,
        )?);
    }
    let seen = set(p)?;
    let next = array(p)?;
    for i in 0..length(items)? {
        let raw = items.element(i)?;
        let previous = if raw.truthy()? && raw.get(c"id")?.truthy()? {
            by_id(p, raw.get(c"id")?)?
        } else {
            null(p)?
        };
        let row = validate(p, raw, previous)?;
        let key = cat(
            p,
            &[row.get(c"plugin")?, text(p, "\n")?, row.get(c"target")?],
        )?;
        if has(seen, key)? {
            return Err(errors::channel(
                p,
                "duplicate",
                "同一个接收人只能有一条订阅",
                400.,
            )?);
        }
        call(seen, c"add", &[key])?;
        push(next, row)?;
    }
    save(p, next)?;
    view(p, &mut [])
}
fn upsert<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let raw = a[0];
    let items = p.get(c"list")?;
    let mut previous = null(p)?;
    if raw.truthy()? {
        for i in 0..length(items)? {
            let item = items.element(i)?;
            if item.get(c"plugin")?.equals(raw.get(c"plugin")?)?
                && item.get(c"target")?.equals(raw.get(c"target")?)?
            {
                previous = item;
                break;
            }
        }
    }
    if !previous.truthy()? && length(items)? >= 50 {
        return Err(errors::channel(
            p,
            "invalid",
            "at most 50 subscriptions",
            400.,
        )?);
    }
    let row = validate(p, merged(p, &[or(previous, obj(p)?)?, raw])?, previous)?;
    let next = array(p)?;
    for i in 0..length(items)? {
        let item = items.element(i)?;
        push(
            next,
            if previous.truthy()? && item.get(c"id")?.equals(previous.get(c"id")?)? {
                row
            } else {
                item
            },
        )?;
    }
    if !previous.truthy()? {
        push(next, row)?;
    }
    save(p, next)?;
    view(p, &mut [])
}
fn remove<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let items = p.get(c"list")?;
    let next = array(p)?;
    for i in 0..length(items)? {
        let item = items.element(i)?;
        if !item.get(c"id")?.equals(a[0])? {
            push(next, item)?;
        }
    }
    if length(items)? == length(next)? {
        return Err(errors::channel(p, "notFound", "没有这条订阅", 404.)?);
    }
    save(p, next)?;
    view(p, &mut [])
}
fn enabled<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let items = p.get(c"list")?;
    for i in 0..length(items)? {
        let item = items.element(i)?;
        if item.get(c"enabled")?.truthy()? && length(item.get(c"categories")?)? > 0 {
            return flag(p, true);
        }
    }
    flag(p, false)
}
fn usage<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let out = array(p)?;
    let items = p.get(c"list")?;
    for i in 0..length(items)? {
        let item = items.element(i)?;
        if item.get(c"enabled")?.truthy()? {
            push(
                out,
                fields(
                    p,
                    &[
                        ("plugin", item.get(c"plugin")?),
                        ("target", item.get(c"target")?),
                        ("kind", text(p, "push")?),
                        ("source", item.get(c"id")?),
                    ],
                )?,
            )?;
        }
    }
    Ok(out)
}
fn dispatch<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(p, || {
        let session = a[0].get(c"sessionId")?;
        let category = a[0].get(c"category")?;
        let summary = a[0].get(c"summary")?;
        let occurred = a[0].get(c"occurredAt")?;
        let wanted = array(p)?;
        let items = p.get(c"list")?;
        for i in 0..length(items)? {
            let item = items.element(i)?;
            if item.get(c"enabled")?.truthy()? && contains(item.get(c"categories")?, category)? {
                push(wanted, item)?;
            }
        }
        let pending = array(p)?;
        for i in 0..length(wanted)? {
            let item = wanted.element(i)?;
            let f = fields(p, &[("owner", p), ("item", item)])?;
            let sent = async_result(f, || {
                let payload = call(
                    registry(p)?,
                    c"delivery",
                    &[fields(
                        p,
                        &[
                            ("target", item.get(c"target")?),
                            ("source", cat(p, &[text(p, "push:")?, item.get(c"id")?])?),
                            ("sessionId", session),
                            ("category", category),
                            ("summary", summary),
                            ("occurredAt", occurred),
                        ],
                    )?],
                )?;
                p.get(c"deliver")?
                    .call_plain(&[item.get(c"plugin")?, payload])
            })?;
            push(
                pending,
                then(sent, f, |f, a| {
                    let p = f.get(c"owner")?;
                    let item = f.get(c"item")?;
                    let result = a[0];
                    if !result.truthy()? || !result.get(c"ok")?.truthy()? {
                        p.catch(|| {
                            call(
                                p.get(c"logger")?,
                                c"warn",
                                &[cat(
                                    p,
                                    &[
                                        text(p, "[multicc/push] plugin channel ")?,
                                        item.get(c"plugin")?,
                                        text(p, " refused delivery: ")?,
                                        if result.truthy()? {
                                            result.get(c"error")?
                                        } else {
                                            result
                                        },
                                    ],
                                )?],
                            )
                        })?;
                    }
                    merged(
                        p,
                        &[
                            fields(p, &[("subscription", item.get(c"id")?)])?,
                            or(result, fields(p, &[("ok", flag(p, false)?)])?)?,
                        ],
                    )
                })?,
            )?;
        }
        all(pending)
    })
}
fn test<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(p, || {
        let plugin = a[0].get(c"plugin")?;
        let target = a[0].get(c"target")?;
        if !ids(
            p,
            string(or(plugin, text(p, "")?)?)?,
            string(or(target, text(p, "")?)?)?,
        )? {
            return Err(errors::channel(
                p,
                "invalid",
                "invalid plugin or target",
                400.,
            )?);
        }
        let payload = call(
            registry(p)?,
            c"delivery",
            &[fields(
                p,
                &[
                    ("target", target),
                    ("source", text(p, "push:test")?),
                    ("sessionId", text(p, "")?),
                    ("category", text(p, "test")?),
                    ("summary", text(p, "MultiCC 推送设置里的测试消息")?),
                ],
            )?],
        )?;
        then(
            p.get(c"deliver")?.call_plain(&[plugin, payload])?,
            p,
            |p, a| {
                let result = a[0];
                if !result.truthy()? || !result.get(c"ok")?.truthy()? {
                    let down = result.truthy()? && result.get(c"down")?.truthy()?;
                    let message = or(
                        if result.truthy()? {
                            result.get(c"error")?
                        } else {
                            result
                        },
                        text(p, "delivery failed")?,
                    )?;
                    return Err(errors::failure(
                        p,
                        "ChannelSubscriptionError",
                        &[
                            text(p, if down { "pluginDown" } else { "refused" })?,
                            message,
                            num(p, if down { 503. } else { 400. })?,
                        ],
                    )?);
                }
                fields(
                    p,
                    &[
                        ("ok", flag(p, true)?),
                        ("receipt", or(result.get(c"receipt")?, null(p)?)?),
                    ],
                )
            },
        )
    })
}
