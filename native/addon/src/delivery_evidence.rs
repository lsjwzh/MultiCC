//! Delivery journal transitions operate on the caller's transactional store.
//! The host supplies Git observations and posts notifications after publication.
use crate::event_push_ports::util::*;
use napi_derive::napi;
use std::ffi::CStr;

fn fail<'a>(p: L<'a>, code: &str) -> Result<L<'a>> {
    let err = error_value(p, code)?;
    err.set(c"code", text(p, code)?)?;
    Err(err.throw_error())
}
fn row<'a>(p: L<'a>, collection: &str, id: L<'a>) -> Result<L<'a>> {
    call(p.get(c"store")?, c"get", &[text(p, collection)?, id])
}
fn save<'a>(p: L<'a>, collection: &str, id: L<'a>, value: L<'a>) -> Result<L<'a>> {
    call(p.get(c"store")?, c"set", &[text(p, collection)?, id, value])
}
fn fact<'a>(p: L<'a>, kind: &str, id: L<'a>) -> Result<L<'a>> {
    call(p.get(c"facts")?, c"getFact", &[text(p, kind)?, id])
}
fn append<'a>(p: L<'a>, kind: &str, value: L<'a>) -> Result<L<'a>> {
    call(p.get(c"facts")?, c"appendFact", &[text(p, kind)?, value])
}
fn rows<'a>(p: L<'a>, collection: &str) -> Result<L<'a>> {
    call(p.get(c"store")?, c"list", &[text(p, collection)?])
}
fn last<'a>(
    p: L<'a>,
    collection: &str,
    mut matches: impl FnMut(L<'a>) -> Result<bool>,
) -> Result<L<'a>> {
    let mut found = null(p)?;
    rows(p, collection)?.for_each(|v| {
        if matches(v)? {
            found = v;
        }
        Ok(())
    })?;
    Ok(found)
}
fn same<'a>(left: L<'a>, a: &CStr, right: L<'a>, b: &CStr) -> Result<bool> {
    left.get(a)?.equals(right.get(b)?)
}
fn identifier<'a>(p: L<'a>, prefix: &str, parts: &[L<'a>], limit: usize) -> Result<L<'a>> {
    let digest = p
        .get(c"digest")?
        .call_plain(&[stringify(array_of(p, parts)?)?])?;
    let value = s(digest)?;
    text(p, &format!("{prefix}{}", &value[..limit]))
}
fn tx_inner<'a>(
    p: L<'a>,
    args: &[L<'a>],
    action: for<'b> fn(L<'b>, L<'b>) -> Result<L<'b>>,
) -> Result<L<'a>> {
    let frame = fields(p, &[("owner", p), ("args", array_of(p, args)?)])?;
    let body = function(frame, "journalTransaction", 0, 0, move |f, _| {
        action(f.get(c"owner")?, f.get(c"args")?)
    })?;
    call(p.get(c"store")?, c"transaction", &[body])
}
fn begin<'a>(p: L<'a>, a: L<'a>) -> Result<L<'a>> {
    let input = a.element(0)?;
    let binding = pick(
        input,
        &[
            c"sessionId",
            c"turnId",
            c"taskId",
            c"receiptId",
            c"roleSnapshotId",
            c"workspaceId",
            c"workspacePath",
            c"baseRef",
            c"startCodeRevision",
            c"startHead",
            c"startDirty",
            c"startObservationError",
        ],
    )?;
    for field in [
        c"sessionId",
        c"turnId",
        c"taskId",
        c"workspaceId",
        c"workspacePath",
        c"baseRef",
    ] {
        let v = binding.get(field)?;
        if v.kind()? != sys::ValueType::napi_string || !v.truthy()? {
            return fail(p, "run_identity_required");
        }
    }
    for field in [
        c"receiptId",
        c"roleSnapshotId",
        c"startCodeRevision",
        c"startHead",
        c"startDirty",
        c"startObservationError",
    ] {
        if binding.get(field)?.undefined()? {
            binding.set(field, null(p)?)?
        }
    }
    let turn = binding.get(c"turnId")?;
    let old = row(p, "delivery:run", turn)?;
    if old.truthy()? {
        if !stringify(old.get(c"binding")?)?.equals(stringify(binding)?)? {
            return fail(p, "run_binding_conflict");
        }
        return Ok(old);
    }
    let run = fields(
        p,
        &[
            ("id", turn),
            ("binding", binding),
            ("state", text(p, "running")?),
            ("attemptId", null(p)?),
            ("createdAt", now(p)?),
        ],
    )?;
    save(p, "delivery:run", turn, run)?;
    save(
        p,
        "delivery:latest",
        binding.get(c"sessionId")?,
        fields(p, &[("runId", turn)])?,
    )?;
    Ok(run)
}
fn attempt<'a>(p: L<'a>, a: L<'a>) -> Result<L<'a>> {
    let turn = a.element(0)?;
    let id = a.element(1)?;
    let run = row(p, "delivery:run", turn)?;
    if !run.truthy()? || !run.get(c"state")?.is_string("running")? || !id.truthy()? {
        return fail(p, "run_not_active");
    }
    let old = run.get(c"attemptId")?;
    if old.truthy()? && !old.equals(id)? {
        save(
            p,
            "delivery:attempt",
            identifier(p, "", &[turn, old], 64)?,
            fields(
                p,
                &[
                    ("runId", turn),
                    ("attemptId", old),
                    ("outcome", text(p, "superseded")?),
                ],
            )?,
        )?;
    }
    save(p, "delivery:run", turn, copy(run, &[("attemptId", id)])?)?;
    undef(p)
}
fn correlate<'a>(p: L<'a>, run: L<'a>) -> Result<()> {
    let end = run.get(c"endCodeRevision")?;
    if !end.truthy()? || !run.get(c"repoId")?.truthy()? {
        return Ok(());
    }
    let store = p.get(c"store")?;
    let j = if callable(store.optional(c"deliveryLatestPublishedMerge")?)? {
        call(
            store,
            c"deliveryLatestPublishedMerge",
            &[fields(
                p,
                &[
                    ("sessionId", run.get(c"sessionId")?),
                    ("repoId", run.get(c"repoId")?),
                    ("baseRef", run.get(c"baseRef")?),
                    ("endCodeRevision", end),
                ],
            )?],
        )?
    } else {
        last(p, "delivery:merge", |j| {
            Ok(j.get(c"state")?.is_string("published")?
                && same(j, c"sessionId", run, c"sessionId")?
                && same(j, c"repoId", run, c"repoId")?
                && same(j, c"baseRef", run, c"baseRef")?
                && (end.equals(j.get(c"sourceRevision")?)?
                    || end.equals(j.get(c"publishedRevision")?)?))
        })?
    };
    if j.truthy()? {
        let id = run.get(c"id")?;
        let attempt = run.get(c"attemptId")?;
        let op = j.get(c"id")?;
        let f = fields(
            p,
            &[
                ("id", identifier(p, "integration_", &[id, attempt, op], 64)?),
                ("operationId", op),
                ("runId", id),
                ("attemptId", attempt),
                ("workspaceId", run.get(c"workspaceId")?),
                ("repoId", run.get(c"repoId")?),
                ("coveredCodeRevision", end),
                ("sourceHead", j.get(c"sourceHead")?),
                ("integrationHead", j.get(c"integrationHead")?),
                ("baseRef", j.get(c"baseRef")?),
                ("outcome", text(p, "integrated")?),
                ("verified", flag(p, true)?),
                ("revoked", flag(p, false)?),
            ],
        )?;
        append(p, "integration", f)?;
    }
    Ok(())
}
fn prepared<'a>(p: L<'a>, a: L<'a>) -> Result<L<'a>> {
    let session = a.element(0)?;
    let input = a.element(1)?;
    let code = a.element(2)?;
    if code.truthy()?
        && (code.get(c"dirty")?.truthy()? || !same(code, c"head", input, c"sourceHead")?)
    {
        return fail(p, "merge_source_changed");
    }
    let id = input.get(c"operationId")?;
    let journal = copy(
        input,
        &[
            ("id", id),
            ("sessionId", session),
            ("repoId", or(code.optional(c"repoId")?, null(p)?)?),
            ("sourceRevision", or(code.optional(c"revision")?, null(p)?)?),
            ("publishedRevision", null(p)?),
            ("state", text(p, "prepared")?),
            ("createdAt", now(p)?),
        ],
    )?;
    tx_inner(p, &[id, journal], |p, a| {
        let id = a.element(0)?;
        if row(p, "delivery:merge", id)?.truthy()? {
            return fail(p, "merge_operation_conflict");
        }
        save(p, "delivery:merge", id, a.element(1)?)?;
        undef(p)
    })
}
fn published<'a>(p: L<'a>, a: L<'a>) -> Result<L<'a>> {
    let session = a.element(0)?;
    let op = a.element(1)?;
    let j = a.element(2)?;
    let code = a.element(3)?;
    if code.get(c"dirty")?.truthy()?
        || !same(code, c"head", j, c"integrationHead")?
        || (j.get(c"repoId")?.truthy()? && !same(code, c"repoId", j, c"repoId")?)
    {
        return fail(p, "merge_publication_changed");
    }
    let state = text(p, "published")?;
    let complete = copy(
        j,
        &[
            ("repoId", code.get(c"repoId")?),
            ("publishedRevision", code.get(c"revision")?),
            ("state", state),
            ("publishedAt", now(p)?),
        ],
    )?;
    save(p, "delivery:merge", op, complete)?;
    let latest = row(p, "delivery:latest", session)?;
    let run = if latest.truthy()? {
        fact(p, "run-result", latest.get(c"runId")?)?
    } else {
        null(p)?
    };
    if run.truthy()? {
        correlate(p, run)?
    }
    if callable(p.get(c"onPublished")?)? {
        let info = fields(
            p,
            &[
                ("sessionId", session),
                ("taskId", or(run.optional(c"taskId")?, null(p)?)?),
                ("runId", or(run.optional(c"id")?, null(p)?)?),
                ("attemptId", or(run.optional(c"attemptId")?, null(p)?)?),
                ("operationId", op),
                ("baseRef", j.get(c"baseRef")?),
                ("integrationHead", j.get(c"integrationHead")?),
            ],
        )?;
        p.get(c"notify")?
            .call_plain(&[p.get(c"onPublished")?, info])?;
    }
    fields(p, &[("operationId", op), ("state", state)])
}
fn immutable<'a>(p: L<'a>, kind: &str, identity: L<'a>, ts: &CStr) -> Result<L<'a>> {
    let old = fact(p, kind, identity.get(c"id")?)?;
    if old.truthy()? {
        let mut ok = true;
        keys(identity)?.for_each_while(|key| {
            ok = old.get_key(key)?.equals(identity.get_key(key)?)?;
            Ok(ok)
        })?;
        return if ok {
            Ok(old)
        } else {
            fail(p, "immutable_fact_conflict")
        };
    }
    identity.set(ts, now(p)?)?;
    append(p, kind, identity)
}
fn barrier<'a>(p: L<'a>, i: L<'a>) -> Result<L<'a>> {
    let turn = i.get(c"turnId")?;
    let run = fact(p, "run-result", turn)?;
    if !run.truthy()?
        || !same(run, c"sessionId", i, c"sessionId")?
        || !same(run, c"workspaceId", i, c"workspaceId")?
    {
        return fail(p, "barrier_run_mismatch");
    }
    let sep = with_default(i.get(c"separationId")?, null(p)?)?;
    let code = i.get(c"code")?;
    let rev = code.optional(c"revision")?;
    let end = or(run.get(c"endCodeRevision")?, null(p)?)?;
    if !rev.truthy()?
        || (run.get(c"repoId")?.truthy()? && !same(code, c"repoId", run, c"repoId")?)
        || (!sep.truthy()? && end.truthy()? && !rev.equals(end)?)
    {
        return fail(p, "barrier_code_changed");
    }
    let id = identifier(
        p,
        "barrier_",
        &[turn, sep, i.get(c"leaseId")?, i.get(c"generation")?, rev],
        48,
    )?;
    let value = pick(
        i,
        &[
            c"sessionId",
            c"turnId",
            c"workspaceId",
            c"leaseId",
            c"generation",
        ],
    )?;
    let value = copy(
        value,
        &[
            ("id", id),
            ("separationId", sep),
            ("taskId", run.get(c"taskId")?),
            ("attemptId", run.get(c"attemptId")?),
            ("codeRevision", rev),
            ("head", code.get(c"head")?),
            ("repoId", code.get(c"repoId")?),
            ("dirty", code.get(c"dirty")?),
            ("writersStopped", flag(p, true)?),
            ("runEndRevision", end),
            (
                "revisionDrifted",
                if end.nullish()? {
                    null(p)?
                } else {
                    flag(p, !rev.equals(end)?)?
                },
            ),
        ],
    )?;
    immutable(p, "writer-barrier", value, c"verifiedAt")
}
fn application<'a>(p: L<'a>, i: L<'a>) -> Result<L<'a>> {
    let run = fact(p, "run-result", i.get(c"turnId")?)?;
    let barrier = fact(p, "writer-barrier", i.get(c"barrierId")?)?;
    let target = row(p, "task", i.get(c"targetTaskId")?)?;
    let shell = row(p, "shell", i.get(c"targetShellId")?)?;
    let link = row(
        p,
        "link",
        text(
            p,
            &format!(
                "{}:{}",
                s(i.get(c"targetShellId")?)?,
                s(i.get(c"targetTaskId")?)?
            ),
        )?,
    )?;
    for (v, field, key) in [
        (run, c"sessionId", c"sourceSessionId"),
        (run, c"taskId", c"sourceTaskId"),
        (barrier, c"turnId", c"turnId"),
        (barrier, c"separationId", c"separationId"),
        (target, c"sessionId", c"targetSessionId"),
        (target, c"ownerShellId", c"targetShellId"),
        (target, c"separatedFromTaskId", c"sourceTaskId"),
        (shell, c"sourceSessionId", c"targetSessionId"),
        (shell, c"currentTaskId", c"targetTaskId"),
        (shell, c"defaultTaskId", c"targetTaskId"),
        (link, c"shellId", c"targetShellId"),
        (link, c"taskId", c"targetTaskId"),
    ] {
        if !v.truthy()? || !same(v, field, i, key)? {
            return fail(p, "separation_application_unverified");
        }
    }
    if !target.get(c"ready")?.is_true()? || !shell.get(c"standalone")?.is_true()? {
        return fail(p, "separation_application_unverified");
    }
    let value = pick(
        i,
        &[
            c"separationId",
            c"sourceSessionId",
            c"sourceTaskId",
            c"targetTaskId",
            c"targetSessionId",
            c"targetShellId",
            c"turnId",
            c"barrierId",
        ],
    )?;
    value.set(
        c"id",
        identifier(
            p,
            "application_",
            &[i.get(c"separationId")?, i.get(c"targetTaskId")?],
            48,
        )?,
    )?;
    immutable(p, "separation-application", value, c"appliedAt")
}
fn summary<'a>(p: L<'a>, session: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let id = if id.truthy()? {
        id
    } else {
        row(p, "delivery:latest", session)?.optional(c"runId")?
    };
    let mut out = fields(
        p,
        &[
            ("run", null(p)?),
            ("integration", null(p)?),
            ("barrier", null(p)?),
            ("application", null(p)?),
        ],
    )?;
    if id.truthy()? {
        let run = fact(p, "run-result", id)?;
        if run.truthy()? && run.get(c"sessionId")?.equals(session)? {
            let store = p.get(c"store")?;
            if callable(store.optional(c"deliveryEvidenceSummary")?)? {
                let fast = call(
                    store,
                    c"deliveryEvidenceSummary",
                    &[fields(
                        p,
                        &[("runId", id), ("attemptId", run.get(c"attemptId")?)],
                    )?],
                )?;
                out = fields(
                    p,
                    &[
                        ("run", run),
                        ("integration", fast.get(c"integration")?),
                        ("barrier", fast.get(c"barrier")?),
                        ("application", fast.get(c"application")?),
                    ],
                )?;
            } else {
                out = fields(
                    p,
                    &[
                        ("run", run),
                        (
                            "integration",
                            last(p, "task-first:integration", |i| {
                                Ok(i.get(c"runId")?.equals(id)?
                                    && same(i, c"attemptId", run, c"attemptId")?)
                            })?,
                        ),
                        (
                            "barrier",
                            last(p, "task-first:writer-barrier", |i| {
                                i.get(c"turnId")?.equals(id)
                            })?,
                        ),
                        (
                            "application",
                            last(p, "task-first:separation-application", |i| {
                                i.get(c"turnId")?.equals(id)
                            })?,
                        ),
                    ],
                )?;
            }
        }
    }
    Ok(out)
}
#[napi]
pub fn delivery_evidence_journal(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(defaulted_methods(
        p,
        &[
            ("begin", 1, 1, |p, a| tx_inner(p, a, begin)),
            ("attempt", 2, 2, |p, a| tx_inner(p, a, attempt)),
            ("recordWriterBarrier", 1, 1, |p, a| barrier(p, a[0])),
            ("recordSeparationApplication", 1, 1, |p, a| {
                application(p, a[0])
            }),
            ("summary", 1, 2, |p, a| summary(p, a[0], a[1])),
            ("deliveryFinalized", 1, 1, |p, a| {
                flag(p, fact(p, "run-result", a[0])?.truthy()?)
            }),
            ("finalizePlan", 2, 2, |p, a| {
                let run = row(p, "delivery:run", a[0])?;
                if !run.truthy()? {
                    return fields(p, &[("value", null(p)?)]);
                }
                let old = fact(p, "run-result", a[0])?;
                if old.truthy()? {
                    return fields(p, &[("value", old)]);
                }
                if !same(run, c"attemptId", a[1], c"attemptId")? {
                    return fail(p, "final_attempt_mismatch");
                }
                fields(p, &[("path", run.get(c"binding")?.get(c"workspacePath")?)])
            }),
            ("finalize", 4, 4, |p, a| {
                call(
                    p.get(c"store")?,
                    c"finalizeDelivery",
                    &[fields(
                        p,
                        &[
                            ("turnId", a[0]),
                            ("result", a[1]),
                            ("code", a[2]),
                            ("error", a[3]),
                            ("now", now(p)?),
                        ],
                    )?],
                )
            }),
            ("observationError", 1, 1, |p, a| {
                let message = a[0].get(c"message")?;
                if matches(message, "^code_[a-z_]+$")? {
                    Ok(message)
                } else {
                    text(p, "code_observation_failed")
                }
            }),
            ("prepared", 3, 3, |p, a| prepared(p, array_of(p, a)?)),
            ("journal", 1, 1, |p, a| {
                let j = row(p, "delivery:merge", a[0])?;
                if j.truthy()? {
                    Ok(j)
                } else {
                    fail(p, "merge_journal_missing")
                }
            }),
            ("checkHead", 2, 2, |p, a| {
                if a[0].equals(a[1])? {
                    undef(p)
                } else {
                    fail(p, "merge_publication_changed")
                }
            }),
            ("published", 4, 4, |p, a| tx_inner(p, a, published)),
            ("pending", 1, 1, |p, a| {
                let pending = array(p)?;
                rows(p, "delivery:merge")?.for_each(|j| {
                    if j.get(c"sessionId")?.equals(a[0])?
                        && j.get(c"state")?.is_string("prepared")?
                    {
                        push(pending, j)?
                    }
                    Ok(())
                })?;
                Ok(pending)
            }),
            ("baseline", 3, 3, |p, a| {
                let digest = s(p.get(c"digest")?.call_plain(&[a[2]])?)?;
                let repo = text(p, &format!("repo_{}", &digest[..32]))?;
                let valid = flag(
                    p,
                    a[1].equals(a[0].get(c"integrationHead")?)?
                        && repo.equals(a[0].get(c"repoId")?)?,
                )?;
                fields(
                    p,
                    &[
                        ("receiptId", a[0].get(c"id")?),
                        ("repoId", repo),
                        ("baseRef", a[0].get(c"baseRef")?),
                        ("head", a[1]),
                        ("verified", valid),
                        ("containsIntegration", valid),
                        ("effectValid", valid),
                    ],
                )
            }),
        ],
    )?
    .raw())
}
