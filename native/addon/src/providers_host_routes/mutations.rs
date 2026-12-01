use super::*;
pub(super) fn delete(s: L<'_>) -> Result<L<'_>> {
    // These normalizations precede the legacy try boundary.
    s.set(c"appType", param(s, c"appType")?)?;
    s.set(c"providerId", param(s, c"id")?)?;
    let r = body(s)?.get(c"references")?;
    let r = if r.is_array()? {
        body(s)?.get(c"references")?
    } else {
        array(s)?
    };
    s.set(c"references", r)?;
    guarded_async(s, "provider delete failed", || {
        s.set(c"detached", array(s)?)?;
        if !r.get(c"length")?.truthy()? {
            return delete_record(s);
        }
        let options = fields(
            s,
            &[
                ("providerId", s.get(c"providerId")?),
                ("references", r),
                ("sessions", deps(s)?.get(c"persistedSessions")?),
                ("applySessionPatch", deps(s)?.get(c"applySessionPatch")?),
                (
                    "clearDefault",
                    function(s, "clearDefault", 1, 1, |s, a| {
                        let defaults = deps(s)?.get(c"providerDefaults")?;
                        if defaults.get_key(a[0])?.equals(s.get(c"providerId")?)? {
                            defaults.set_key(a[0], null(s)?)?;
                            call(deps(s)?, c"saveProviderDefaults", &[])?;
                        }
                        undef(s)
                    })?,
                ),
                ("clearAuxProvider", deps(s)?.get(c"clearAuxProvider")?),
                (
                    "currentReferences",
                    function(s, "currentReferences", 0, 0, |s, _| {
                        refs_for(s, s.get(c"appType")?, s.get(c"providerId")?)
                    })?,
                ),
            ],
        )?;
        then(
            call(ports(s)?, c"detachProviderReferences", &[options])?,
            s,
            |s, a| {
                let result = a[0];
                if result.get(c"failed")?.get(c"length")?.truthy()? {
                    return ok(
                        s,
                        &[
                            ("deleteOk", flag(s, false)?),
                            ("detached", result.get(c"detached")?),
                            ("failed", result.get(c"failed")?),
                        ],
                    );
                }
                s.set(c"detached", result.get(c"detached")?)?;
                let logger = s.get(c"logger")?;
                let warn = logger.get(c"warn")?;
                if !warn.nullish()? {
                    let message = call(
                        text(s, "[multicc] force-deleting provider ")?,
                        c"concat",
                        &[
                            s.get(c"appType")?,
                            text(s, "/")?,
                            s.get(c"providerId")?,
                            text(s, ": detached ")?,
                            s.get(c"detached")?.get(c"length")?,
                            text(s, " reference(s)")?,
                        ],
                    )?;
                    warn.call(logger, &[message])?;
                }
                delete_record(s)
            },
        )
    })
}
fn delete_record(s: L<'_>) -> Result<L<'_>> {
    let deleted = call(
        providers(s)?,
        c"deleteProvider",
        &[s.get(c"appType")?, s.get(c"providerId")?],
    )?;
    s.set(c"deleteOk", flag(s, deleted.truthy()?)?)?;
    if deleted.truthy()? {
        then(
            call(
                deps(s)?.get(c"providerRelayShares")?,
                c"revokeProvider",
                &[s.get(c"appType")?, s.get(c"providerId")?],
            )?,
            s,
            |s, _| deleted_result(s),
        )
    } else {
        deleted_result(s)
    }
}
fn deleted_result(s: L<'_>) -> Result<L<'_>> {
    ok(
        s,
        &[
            ("deleteOk", s.get(c"deleteOk")?),
            ("detached", s.get(c"detached")?),
            ("failed", array(s)?),
        ],
    )
}
pub(super) fn reassign(s: L<'_>) -> Result<L<'_>> {
    let app = param(s, c"appType")?;
    let id = param(s, c"id")?;
    let target_id = target(s)?;
    let dry = body(s)?.get(c"dryRun")?;
    let dry = dry.is_true()? || dry.is_string("1")? || dry.is_string("true")?;
    let source = call(providers(s)?, c"getProvider", &[app, id])?;
    if !source.truthy()? {
        return failure(s, text(s, "provider not found")?);
    }
    let mut target_provider = null(s)?;
    if target_id.truthy()? {
        target_provider = call(providers(s)?, c"getProvider", &[undef(s)?, target_id])?;
        if !target_provider.truthy()? {
            return failure(s, text(s, "target provider not found")?);
        }
    }
    if !callable(deps(s)?.get(c"applySessionPatch")?)? {
        return failure(s, text(s, "session patch runtime unavailable")?);
    }
    guarded_async(s, "provider reassignment failed", || {
        let options = fields(
            s,
            &[
                ("appType", app),
                ("providerId", id),
                ("sourceProvider", source),
                ("targetProviderId", target_id),
                ("targetProvider", target_provider),
                ("dryRun", flag(s, dry)?),
                ("sessions", deps(s)?.get(c"persistedSessions")?),
                ("references", refs(s)?),
                (
                    "listProviders",
                    function(s, "listProviders", 0, 0, |s, _| {
                        call(providers(s)?, c"listProviders", &[])
                    })?,
                ),
                ("validProviderId", deps(s)?.get(c"validProviderId")?),
                ("applySessionPatch", deps(s)?.get(c"applySessionPatch")?),
                ("previewSessionPatch", deps(s)?.get(c"previewSessionPatch")?),
            ],
        )?;
        then(
            call(ports(s)?, c"reassignProviderSessions", &[options])?,
            s,
            |s, a| ok(s, &[("result", a[0])]),
        )
    })
}
pub(super) fn share_create(s: L<'_>) -> Result<L<'_>> {
    let app = param(s, c"appType")?;
    let id = param(s, c"id")?;
    recover(
        async_result(s, || {
            let b = body(s)?;
            let options = fields(
                s,
                &[
                    ("appType", app),
                    ("providerId", id),
                    ("providerName", b.get(c"providerName")?),
                    ("publicBaseUrl", param(s, c"publicBaseUrl")?),
                    ("relayBaseUrl", param(s, c"relayBaseUrl")?),
                    ("mode", param(s, c"mode")?),
                    ("token", b.get(c"token")?),
                    ("label", b.get(c"label")?),
                ],
            )?;
            then(
                call(deps(s)?.get(c"providerRelayShares")?, c"create", &[options])?,
                s,
                |s, a| {
                    ok(
                        s,
                        &[
                            ("share", a[0].get(c"share")?),
                            ("credential", a[0].get(c"credential")?),
                        ],
                    )
                },
            )
        })?,
        s,
        |s, a| {
            if a[0].truthy()? && a[0].get(c"code")?.is_string("RELAY_TOKEN_INVALID")? {
                return fields(
                    s,
                    &[
                        ("ok", flag(s, false)?),
                        ("code", text(s, "RELAY_TOKEN_INVALID")?),
                        (
                            "error",
                            fields(
                                s,
                                &[(
                                    "message",
                                    text(s, "共享凭据必须为 8–128 位无空格 ASCII 字符")?,
                                )],
                            )?,
                        ),
                    ],
                );
            }
            failure(
                s,
                public_error(ports(s)?, a[0], text(s, "relay share create failed")?)?,
            )
        },
    )
}
