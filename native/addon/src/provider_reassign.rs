//! Bulk reassignment policy and serial live PATCH orchestration. The existing
//! session PATCH owner retains persistence, rollback, stream and broadcast effects.
use crate::event_push_ports::util::*;
use napi_derive::napi;

fn label<'a>(v: L<'a>, fallback: L<'a>) -> Result<L<'a>> {
    let raw = if v.nullish()? {
        text(v, "")?
    } else {
        string(v)?
    };
    let clean = replace(
        replace(raw, r"[\u0000-\u001f\u007f]+", "g", " ")?,
        r"\s+",
        "g",
        " ",
    )?;
    let clean = call(clean, c"trim", &[])?;
    if clean.truthy()? {
        slice(clean, 0., Some(120.))
    } else {
        Ok(fallback)
    }
}
fn and_property<'a>(v: L<'a>, key: &std::ffi::CStr) -> Result<L<'a>> {
    if v.truthy()? {
        v.get(key)
    } else {
        Ok(v)
    }
}
fn model(v: L<'_>) -> Result<L<'_>> {
    if v.kind()? == sys::ValueType::napi_string {
        let trimmed = call(v, c"trim", &[])?;
        if trimmed.truthy()? {
            return Ok(trimmed);
        }
    }
    null(v)
}
fn reason(s: L<'_>) -> Result<Option<&'static str>> {
    if eq(s.get(c"type")?, "aux")? || eq(s.get(c"type")?, "gateway")? {
        return Ok(Some("system_session"));
    }
    let selection = s.get(c"providerSelection")?;
    if selection.truthy()? && eq(selection.get(c"mode")?, "auto")? {
        return Ok(Some("auto_selection"));
    }
    Ok(None)
}
fn skip<'a>(s: L<'a>, id: L<'a>, validate: L<'a>) -> Result<Option<&'static str>> {
    if let Some(r) = reason(s)? {
        return Ok(Some(r));
    }
    let cli = or(s.get(c"cli")?, text(s, "claude")?)?;
    let valid = s.catch(|| validate.call_plain(&[cli, id]))?;
    if let Some(v) = valid {
        if v.truthy()? && v.get(c"ok")?.is_true()? {
            return Ok(None);
        }
    }
    Ok(Some("cli_incompatible"))
}
fn row(s: L<'_>) -> Result<L<'_>> {
    let id = string(or(s.get(c"id")?, text(s, "")?)?)?;
    fields(
        s,
        &[
            ("sessionId", id),
            ("label", label(or(s.get(c"label")?, s.get(c"name")?)?, id)?),
            ("cli", or(s.get(c"cli")?, text(s, "claude")?)?),
        ],
    )
}
// Invoke the original then method directly, including custom thenables. Do not
// Promise.resolve here: synchronous returns and throw timing are public API.
fn chain<'a>(v: L<'a>, p: L<'a>, run: Action) -> Result<L<'a>> {
    call(v, c"then", &[function(p, "settled", 1, 1, run)?])
}
fn settled<'a>(p: L<'a>, result: L<'a>) -> Result<L<'a>> {
    let base = p.get(c"row")?;
    let before = p.get(c"before")?;
    if !result.truthy()? || !result.get(c"status")?.is_number(200.)? {
        let body = if result.truthy()? {
            result.get(c"body")?
        } else {
            result
        };
        let error = if body.truthy()? {
            body.get(c"error")?
        } else {
            body
        };
        return copy(
            base,
            &[
                ("status", text(p, "skipped")?),
                ("reason", text(p, "patch_rejected")?),
                (
                    "detail",
                    p.get(c"sanitize")?
                        .call_plain(&[error, text(p, "session patch rejected")?])?,
                ),
                ("modelBefore", before),
            ],
        )?
        .freeze();
    }
    let body = result.get(c"body")?;
    let applied = if body.truthy()? && object(body)? {
        body
    } else {
        obj(p)?
    };
    let after = model(applied.get(c"model")?)?;
    let deferred = if p.get(c"deps")?.get(c"dryRun")?.truthy()? {
        p.get(c"session")?.get(c"pendingConfiguration")?.truthy()?
    } else {
        applied.get(c"deferred")?.is_true()?
    };
    copy(
        base,
        &[
            ("status", text(p, "switched")?),
            ("deferred", flag(p, deferred)?),
            ("modelBefore", before),
            ("modelAfter", after),
            ("modelReset", flag(p, !before.equals(after)?)?),
        ],
    )?
    .freeze()
}
fn move_one<'a>(p: L<'a>, s: L<'a>) -> Result<L<'a>> {
    let d = p.get(c"deps")?;
    let base = row(s)?;
    if let Some(r) = skip(s, d.get(c"targetProviderId")?, d.get(c"validProviderId")?)? {
        return copy(
            base,
            &[("status", text(p, "skipped")?), ("reason", text(p, r)?)],
        )?
        .freeze();
    }
    let before = model(s.get(c"model")?)?;
    let patch = fields(p, &[("provider", d.get(c"targetProviderId")?)])?;
    let dry = d.get(c"dryRun")?.truthy()?;
    if dry && !callable(d.get(c"previewSessionPatch")?)? {
        return copy(
            base,
            &[
                ("status", text(p, "switched")?),
                (
                    "deferred",
                    flag(p, s.get(c"pendingConfiguration")?.truthy()?)?,
                ),
                ("modelBefore", before),
                ("modelAfter", null(p)?),
                ("modelReset", null(p)?),
            ],
        )?
        .freeze();
    }
    let state = fields(
        p,
        &[
            ("deps", d),
            ("session", s),
            ("row", base),
            ("before", before),
            ("sanitize", p.get(c"sanitize")?),
        ],
    )?;
    let result = call(
        d,
        if dry {
            c"previewSessionPatch"
        } else {
            c"applySessionPatch"
        },
        &[base.get(c"sessionId")?, patch],
    )?;
    if callable(result.optional(c"then")?)? {
        chain(result, state, |p, a| settled(p, a[0]))
    } else {
        settled(state, result)
    }
}
fn advance(p: L<'_>) -> Result<L<'_>> {
    let eligible = p.get(c"eligible")?;
    let results = p.get(c"results")?;
    let mut index = p.get(c"index")?.number()? as u32;
    while index < length(eligible)? {
        let result = move_one(p, eligible.element(index)?)?;
        index += 1;
        p.set(c"index", num(p, index as f64)?)?;
        if callable(result.optional(c"then")?)? {
            return chain(result, p, |p, a| {
                push(p.get(c"results")?, a[0])?;
                advance(p)
            });
        }
        push(results, result)?;
    }
    let mut switched = 0;
    let mut deferred = 0;
    results.for_each(|r| {
        if eq(r.get(c"status")?, "switched")? {
            switched += 1;
            if r.get(c"deferred")?.is_true()? {
                deferred += 1;
            }
        }
        Ok(())
    })?;
    copy(
        p.get(c"base")?,
        &[
            ("target", p.get(c"target")?),
            ("switched", num(p, switched as f64)?),
            ("skipped", num(p, (length(results)? - switched) as f64)?),
            ("deferred", num(p, deferred as f64)?),
            (
                "truncated",
                flag(
                    p,
                    p.get(c"base")?.get(c"total")?.number()? > length(results)? as f64,
                )?,
            ),
            ("results", results),
        ],
    )
}
fn reassign<'a>(h: L<'a>, input: L<'a>) -> Result<L<'a>> {
    let d = or(input, obj(h)?)?;
    let refs = or(d.get(c"references")?, array(h)?)?;
    let sessions = d.get(c"sessions")?;
    let seen = set(h)?;
    let bound = array(h)?;
    refs.for_each(|r| {
        if !r.truthy()? || !eq(r.get(c"kind")?, "main")? {
            return Ok(());
        }
        let id = r.get(c"sessionId")?;
        if !id.truthy()? || has(seen, id)? {
            return Ok(());
        }
        call(seen, c"add", &[id])?;
        let mut found = null(h)?;
        if sessions.instance_of(h.global()?.get(c"Map")?)? {
            found = get(sessions, id)?;
        } else if sessions.is_array()? {
            for i in 0..length(sessions)? {
                let s = sessions.element(i)?;
                if s.truthy()? && s.get(c"id")?.equals(id)? {
                    found = s;
                    break;
                }
            }
        }
        if found.truthy()? {
            push(bound, found)?;
        }
        Ok(())
    })?;
    let source = fields(
        h,
        &[
            ("appType", or(d.get(c"appType")?, null(h)?)?),
            ("id", or(d.get(c"providerId")?, null(h)?)?),
            (
                "name",
                label(
                    and_property(d.get(c"sourceProvider")?, c"name")?,
                    or(d.get(c"providerId")?, text(h, "")?)?,
                )?,
            ),
        ],
    )?;
    let counts = obj(h)?;
    for key in ["auto_candidate", "subagent", "default", "aux"] {
        counts.set_key(text(h, key)?, num(h, 0.)?)?;
    }
    refs.for_each(|r| {
        if r.truthy()? {
            let key = r.get(c"kind")?;
            if own(counts, key)? {
                counts.set_key(key, num(h, counts.get_key(key)?.number()? + 1.)?)?;
            }
        }
        Ok(())
    })?;
    let base = fields(
        h,
        &[
            ("ok", flag(h, true)?),
            ("dryRun", flag(h, d.get(c"dryRun")?.truthy()?)?),
            ("source", source),
            ("total", num(h, length(bound)? as f64)?),
            ("otherReferences", counts),
        ],
    )?;
    let target_id = d.get(c"targetProviderId")?;
    let eligible = slice(bound, 0., Some(200.))?;
    if !target_id.truthy()? {
        let targets = array(h)?;
        let seen = set(h)?;
        or(d.get(c"listProviders")?.call_plain(&[])?, array(h)?)?.for_each(|provider| {
            let id = label(
                if provider.truthy()? {
                    provider.get(c"id")?
                } else {
                    provider
                },
                text(h, "")?,
            )?;
            if !id.truthy()? || id.equals(d.get(c"providerId")?)? || has(seen, id)? {
                return Ok(());
            }
            call(seen, c"add", &[id])?;
            let mut compatible = 0;
            let mut skipped = 0;
            bound.for_each(|s| {
                if skip(s, id, d.get(c"validProviderId")?)?.is_some() {
                    skipped += 1;
                } else {
                    compatible += 1;
                }
                Ok(())
            })?;
            if compatible > 0 {
                push(
                    targets,
                    fields(
                        h,
                        &[
                            ("id", id),
                            ("appType", or(provider.get(c"appType")?, null(h)?)?),
                            ("name", label(provider.get(c"name")?, id)?),
                            (
                                "apiFormat",
                                or(
                                    provider.get(c"apiFormat")?,
                                    or(provider.get(c"protocol")?, null(h)?)?,
                                )?,
                            ),
                            ("compatibleSessions", num(h, compatible as f64)?),
                            ("skippedSessions", num(h, skipped as f64)?),
                        ],
                    )?,
                )?;
            }
            Ok(())
        })?;
        let compare = function(h, "", 2, 2, |h, a| {
            let diff = a[1].get(c"compatibleSessions")?.number()?
                - a[0].get(c"compatibleSessions")?.number()?;
            if diff != 0. {
                num(h, diff)
            } else {
                call(a[0].get(c"name")?, c"localeCompare", &[a[1].get(c"name")?])
            }
        })?;
        call(targets, c"sort", &[compare])?;
        let shown = array(h)?;
        eligible.for_each(|s| {
            let r = reason(s)?;
            push(
                shown,
                copy(
                    row(s)?,
                    &[
                        ("model", model(s.get(c"model")?)?),
                        (
                            "reason",
                            match r {
                                Some(r) => text(h, r)?,
                                None => null(h)?,
                            },
                        ),
                    ],
                )?
                .freeze()?,
            )
        })?;
        return copy(
            base,
            &[
                ("target", null(h)?),
                ("targets", targets),
                ("sessions", shown),
                ("switched", num(h, 0.)?),
                ("skipped", num(h, 0.)?),
                ("deferred", num(h, 0.)?),
                ("truncated", flag(h, length(bound)? > 200)?),
                ("results", array(h)?),
            ],
        );
    }
    let target = d.get(c"targetProvider")?;
    let target = fields(
        h,
        &[
            ("id", target_id),
            ("appType", or(and_property(target, c"appType")?, null(h)?)?),
            ("name", label(and_property(target, c"name")?, target_id)?),
        ],
    )?;
    let ports = fields(
        h,
        &[
            ("dryRun", flag(h, d.get(c"dryRun")?.truthy()?)?),
            ("targetProviderId", target_id),
            ("validProviderId", d.get(c"validProviderId")?),
            ("applySessionPatch", d.get(c"applySessionPatch")?),
            ("previewSessionPatch", d.get(c"previewSessionPatch")?),
        ],
    )?;
    advance(fields(
        h,
        &[
            ("base", base),
            ("target", target),
            ("eligible", eligible),
            ("deps", ports),
            ("results", array(h)?),
            ("index", num(h, 0.)?),
            ("sanitize", h.get(c"sanitize")?),
        ],
    )?)
}
#[napi]
pub fn provider_reassign_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let h = L::new(&env, ports);
    let api = defaulted_methods(
        h,
        &[("reassignProviderSessions", 1, 1, |h, a| reassign(h, a[0]))],
    )?;
    api.set(c"MAX_RESULTS", num(h, 200.)?)?;
    api.set(
        c"REASON",
        fields(
            h,
            &[
                ("SYSTEM_SESSION", text(h, "system_session")?),
                ("AUTO_SELECTION", text(h, "auto_selection")?),
                ("CLI_INCOMPATIBLE", text(h, "cli_incompatible")?),
                ("PATCH_REJECTED", text(h, "patch_rejected")?),
            ],
        )?
        .freeze()?,
    )?;
    Ok(api.raw())
}
