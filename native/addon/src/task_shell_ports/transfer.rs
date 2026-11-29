use super::*;

fn transferred<'a>(f: L<'a>, result: L<'a>) -> Result<L<'a>> {
    if !result.get(c"ok")?.truthy()? {
        return Ok(result);
    }
    let d = f.get(c"deps")?;
    if result.get(c"sourceRetained")?.truthy()? {
        let log = d.get(c"log")?;
        let warn = log.get(c"warn")?;
        if !warn.nullish()? {
            warn.call(
                log,
                &[
                    text(f, "workspace_separation_source_retained")?,
                    fields(
                        f,
                        &[
                            ("sourceSessionId", f.get(c"sourceId")?),
                            ("targetSessionId", f.get(c"targetId")?),
                            ("reason", result.get(c"sourceRetained")?.get(c"reason")?),
                            ("count", result.get(c"sourceRetained")?.get(c"count")?),
                        ],
                    )?,
                ],
            )?;
        }
    }
    f.set(c"at", iso(f, d.get(c"now")?.call_plain(&[])?)?)?;
    f.set(c"result", result)?;
    let mutate = function(f, "", 1, 1, |f, a| {
        let result = f.get(c"result")?;
        let moved = call(a[0], c"get", &[f.get(c"target")?.get(c"id")?])?;
        if moved.truthy()? {
            call(
                f.global()?.get(c"Object")?,
                c"assign",
                &[
                    moved,
                    fields(
                        f,
                        &[
                            ("workspaceState", text(f, "awake")?),
                            ("worktreePath", result.get(c"worktreePath")?),
                            ("branch", result.get(c"branch")?),
                            ("hibernatedAt", null(f)?),
                            ("workspaceStateErrorCode", null(f)?),
                            ("lastWorkAt", f.get(c"at")?),
                        ],
                    )?,
                ],
            )?;
        }
        if !result.get(c"sourceRemoved")?.truthy()? {
            return undef(f);
        }
        let origin = call(a[0], c"get", &[f.get(c"source")?.get(c"id")?])?;
        if origin.truthy()? {
            call(
                f.global()?.get(c"Object")?,
                c"assign",
                &[
                    origin,
                    fields(
                        f,
                        &[
                            ("workspaceState", text(f, "hibernated")?),
                            ("hibernatedAt", f.get(c"at")?),
                            ("workspaceStateErrorCode", null(f)?),
                        ],
                    )?,
                ],
            )?;
        }
        undef(f)
    })?;
    call(
        d.get(c"persistence")?,
        c"mutate",
        &[text(f, "workspace.separation-transfer")?, mutate],
    )?;
    let out = fields(
        f,
        &[
            ("ok", flag(f, true)?),
            ("worktreePath", result.get(c"worktreePath")?),
            ("branch", result.get(c"branch")?),
        ],
    )?;
    for key in [c"carried", c"sourceRetained"] {
        let v = result.get(key)?;
        if v.truthy()? {
            out.set(key, v)?;
        }
    }
    Ok(out)
}
fn transfer<'a>(d: L<'a>, input: L<'a>) -> Result<L<'a>> {
    let input = default_object(input)?;
    let sid = input.get(c"sourceSessionId")?;
    let tid = input.get(c"targetSessionId")?;
    let source = call(d.get(c"records")?, c"get", &[sid])?;
    let target = call(d.get(c"records")?, c"get", &[tid])?;
    let dir = if source.truthy()? {
        call(d.get(c"directories")?, c"get", &[source.get(c"dirId")?])?
    } else {
        source
    };
    if !source.truthy()?
        || !target.truthy()?
        || !dir.truthy()?
        || !target.get(c"dirId")?.equals(source.get(c"dirId")?)?
    {
        return fields(
            d,
            &[
                ("ok", flag(d, false)?),
                ("code", text(d, "workspace_transfer_identity_missing")?),
                (
                    "error",
                    text(d, "source and target session must share one directory")?,
                ),
            ],
        );
    }
    if !source.get(c"worktreePath")?.truthy()? || !source.get(c"branch")?.truthy()? {
        return fields(
            d,
            &[
                ("ok", flag(d, false)?),
                ("code", text(d, "workspace_transfer_source_missing")?),
                (
                    "error",
                    text(d, "the source session has no checkout to move")?,
                ),
            ],
        );
    }
    let f = fields(
        d,
        &[
            ("deps", d),
            ("source", source),
            ("target", target),
            ("sourceId", sid),
            ("targetId", tid),
        ],
    )?;
    let options = fields(
        d,
        &[
            ("sessionId", source.get(c"id")?),
            ("baseCommit", default(input.get(c"baseCommit")?, null(d)?)?),
            (
                "source",
                fields(
                    d,
                    &[
                        ("worktreePath", source.get(c"worktreePath")?),
                        ("branch", source.get(c"branch")?),
                    ],
                )?,
            ),
            (
                "target",
                fields(
                    d,
                    &[
                        ("sessionId", target.get(c"id")?),
                        ("worktreePath", target.get(c"worktreePath")?),
                        ("branch", target.get(c"branch")?),
                    ],
                )?,
            ),
        ],
    )?;
    then(
        d.get(c"splitOff")?
            .call_plain(&[dir.get(c"path")?, options])?,
        f,
        transferred,
    )
}
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    fields(
        p,
        &[(
            "createSeparationTransfer",
            function(p, "createSeparationTransfer", 0, 1, |p, a| {
                let options = default_object(a[0])?;
                let d = fields(
                    p,
                    &[
                        ("records", options.get(c"records")?),
                        ("directories", options.get(c"directories")?),
                        ("persistence", options.get(c"persistence")?),
                        ("splitOff", options.get(c"splitOff")?),
                        ("now", options.get(c"now")?),
                        ("log", options.get(c"log")?),
                    ],
                )?;
                d.set(
                    c"splitOff",
                    default(
                        d.get(c"splitOff")?,
                        p.get(c"git")?.get(c"gitWorktreeSplitOff")?,
                    )?,
                )?;
                d.set(
                    c"now",
                    default(d.get(c"now")?, p.global()?.get(c"Date")?.get(c"now")?)?,
                )?;
                d.set(
                    c"log",
                    default(d.get(c"log")?, p.global()?.get(c"console")?)?,
                )?;
                function(d, "transferSeparationWorkspace", 0, 1, |d, a| {
                    async_result(d, || transfer(d, a[0]))
                })
            })?,
        )],
    )
}
