//! Terminal turn state machine. Delayed evidence is fenced by record identity and stop token.
use crate::host_api::*;
use napi_derive::napi;
use std::ffi::CStr;
fn get<'a>(s: L<'a>, id: L<'a>) -> Result<L<'a>> {
    call(s.get(c"records")?, c"get", &[id])
}
fn own<'a>(s: L<'a>, key: &CStr) -> Result<L<'a>> {
    s.get(c"api")?.get(c"OWNERSHIP")?.get(key)
}
fn has<'a>(set: L<'a>, v: L<'a>) -> Result<bool> {
    call(set, c"has", &[v])?.truthy()
}
fn set_bool(r: L<'_>, k: &CStr, b: bool) -> Result<()> {
    r.set(k, flag(r, b)?)
}
fn increment(r: L<'_>, k: &CStr) -> Result<f64> {
    let n = r.get(k)?.number()? + 1.;
    r.set(k, num(r, n)?)?;
    Ok(n)
}
fn blank<'a>(s: L<'a>, id: L<'a>, epoch: L<'a>) -> Result<L<'a>> {
    let r = fields(
        s,
        &[
            ("sessionId", id),
            ("epoch", epoch),
            ("seen", array(s)?),
            ("seenSet", s.global()?.get(c"Set")?.construct(&[])?),
        ],
    )?;
    for k in [
        c"cli",
        c"cliSessionId",
        c"cliPid",
        c"ownership",
        c"turnId",
        c"boundary",
        c"stop",
        c"promptHead",
        c"state",
        c"evidence",
        c"lastTransitionId",
    ] {
        r.set(k, null(s)?)?;
    }
    for k in [c"turnSeq", c"lastEventAt", c"transitionSeq", c"stopToken"] {
        r.set(k, num(s, 0.)?)?;
    }
    for k in [c"pendingUserInput", c"backgroundPending", c"needsReview"] {
        set_bool(r, k, false)?;
    }
    Ok(r)
}
fn compute<'a>(s: L<'a>, r: L<'a>) -> Result<L<'a>> {
    if !r.get(c"turnId")?.truthy()? {
        return fields(
            s,
            &[("state", null(s)?), ("evidence", text(s, "no_turn_yet")?)],
        );
    }
    if r.get(c"stop")?.truthy()? {
        return fields(
            s,
            &[
                ("state", text(s, "P")?),
                ("evidence", text(s, "stop_unconfirmed")?),
            ],
        );
    }
    let boundary = r.get(c"boundary")?;
    let boundary = if boundary.truthy()? {
        boundary
    } else if r.get(c"ownership")?.equals(own(s, c"ENDED")?)? {
        text(s, "unknown-interruption")?
    } else {
        undef(s)?
    };
    call(
        s.get(c"api")?,
        c"resolveTurnState",
        &[fields(
            s,
            &[
                (
                    "liveness",
                    call(s.get(c"api")?, c"projectLiveness", &[r.get(c"ownership")?])?,
                ),
                ("boundary", boundary),
                ("pendingUserInput", r.get(c"pendingUserInput")?),
                ("backgroundPending", r.get(c"backgroundPending")?),
            ],
        )?],
    )
}
fn reason<'a>(s: L<'a>, r: L<'a>) -> Result<L<'a>> {
    if call(s.get(c"api")?, c"isAbnormalLetter", &[r.get(c"state")?])?.truthy()? {
        fallback(r.get(c"boundary")?, "unknown-interruption".into())
    } else {
        null(s)
    }
}
fn publish<'a>(s: L<'a>, r: L<'a>) -> Result<L<'a>> {
    let next = compute(s, r)?;
    r.set(c"evidence", next.get(c"evidence")?)?;
    if next.get(c"state")?.equals(r.get(c"state")?)? {
        return null(s);
    }
    let from = r.get(c"state")?;
    let to = next.get(c"state")?;
    r.set(c"state", to)?;
    if !to.truthy()? {
        return null(s);
    }
    let seq = increment(r, c"transitionSeq")?;
    let id = call(
        s.get(c"api")?,
        c"transitionId",
        &[fields(
            s,
            &[
                ("sessionId", r.get(c"sessionId")?),
                ("epoch", r.get(c"epoch")?),
                ("turnId", r.get(c"turnId")?),
                ("seq", num(s, seq)?),
                ("state", to),
            ],
        )?],
    )?;
    r.set(c"lastTransitionId", id)?;
    let why = reason(s, r)?;
    let silent = call(s.get(c"api")?, c"isProcessingLetter", &[to])?.truthy()?
        || has(s.get(c"api")?.get(c"SILENT_E_REASONS")?, why)?;
    let transition = fields(
        s,
        &[
            ("transitionId", id),
            ("sessionId", r.get(c"sessionId")?),
            ("epoch", r.get(c"epoch")?),
            ("turnId", r.get(c"turnId")?),
            ("from", from),
            ("to", to),
            ("evidence", next.get(c"evidence")?),
            ("reason", why),
            ("silent", flag(s, silent)?),
            ("at", now(s)?),
        ],
    )?;
    if let Err(e) = call(s, c"onTransition", &[transition]) {
        let e = s.exception_value()?.unwrap_or(error_value(s, &e.reason)?);
        let logger = s.get(c"logger")?;
        if callable(logger.optional(c"warn")?)? {
            call(
                logger,
                c"warn",
                &[text(
                    s,
                    &format!(
                        "[turn-ledger] onTransition failed: {}",
                        fold_string(e.get(c"message")?)?
                    ),
                )?],
            )?;
        }
    }
    Ok(transition)
}
fn schedule<'a>(s: L<'a>, r: L<'a>, ms: L<'a>) -> Result<()> {
    let f = fields(s, &[("state", s), ("record", r)])?;
    call(
        s,
        c"schedule",
        &[
            function(f, "confirm", 0, 0, |f, _| {
                confirm(f.get(c"state")?, f.get(c"record")?)?;
                undef(f)
            })?,
            ms,
        ],
    )?;
    Ok(())
}
fn confirm<'a>(s: L<'a>, r: L<'a>) -> Result<()> {
    let stop = r.get(c"stop")?;
    if !stop.truthy()? {
        return Ok(());
    }
    let f = fields(
        s,
        &[
            ("state", s),
            ("record", r),
            ("stop", stop),
            ("token", stop.get(c"token")?),
        ],
    )?;
    let p = then(undef(s)?, f, |f, _| {
        let r = f.get(c"record")?;
        let stop = f.get(c"stop")?;
        call(
            f.get(c"state")?,
            c"confirmTurnEnd",
            &[fields(
                f,
                &[
                    ("cli", r.get(c"cli")?),
                    ("turnId", stop.get(c"turnId")?),
                    ("cliSessionId", r.get(c"cliSessionId")?),
                    ("transcriptPath", stop.get(c"transcriptPath")?),
                    ("at", stop.get(c"at")?),
                ],
            )?],
        )
    })?;
    let p = recover(p, f, |f, _| text(f, "pending"))?;
    then(p, f, |f, a| {
        let s = f.get(c"state")?;
        let r = f.get(c"record")?;
        if !get(s, r.get(c"sessionId")?)?.equals(r)? {
            return undef(f);
        }
        let stop = r.get(c"stop")?;
        if !stop.truthy()? || !stop.get(c"token")?.equals(f.get(c"token")?)? {
            return undef(f);
        }
        let ended = r.get(c"ownership")?.equals(own(s, c"ENDED")?)?;
        let verdict = a[0];
        if verdict.is_string("confirmed")? {
            r.set(c"stop", null(r)?)?;
            r.set(c"boundary", text(r, "completed")?)?;
            set_bool(
                r,
                c"backgroundPending",
                stop.get(c"backgroundTasks")?.number()? > 0.,
            )?;
            r.set(
                c"ownership",
                own(s, if ended { c"ENDED" } else { c"YIELDING" })?,
            )?;
        } else if verdict.is_string("continued")? {
            r.set(c"stop", null(r)?)?;
            r.set(
                c"ownership",
                own(s, if ended { c"ENDED" } else { c"RUNNING" })?,
            )?;
        } else if verdict.is_string("interrupted")? {
            r.set(c"stop", null(r)?)?;
            r.set(c"boundary", text(r, "interrupted")?)?;
            r.set(
                c"ownership",
                own(s, if ended { c"ENDED" } else { c"YIELDING" })?,
            )?;
        } else {
            let attempts = increment(stop, c"attempts")?;
            let delays = s.get(c"confirmDelaysMs")?;
            if attempts < delays.get(c"length")?.number()? {
                schedule(s, r, delays.element(attempts as u32)?)?;
            }
            return undef(f);
        }
        publish(s, r)?;
        undef(f)
    })?;
    Ok(())
}
fn waiting<'a>(s: L<'a>, r: L<'a>) -> Result<()> {
    if r.get(c"turnId")?.truthy()? && !r.get(c"ownership")?.equals(own(s, c"ENDED")?)? {
        r.set(c"ownership", own(s, c"YIELDING")?)?;
        set_bool(r, c"pendingUserInput", true)?;
    }
    Ok(())
}
fn apply<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let e = a[0];
    let sid = e.optional(c"sessionId")?;
    if !e.truthy()? || !sid.truthy()? {
        return text(s, "invalid");
    }
    let mut r = get(s, sid)?;
    if !r.truthy()? {
        r = blank(s, sid, e.get(c"epoch")?)?;
        call(s.get(c"records")?, c"set", &[sid, r])?;
    }
    if has(r.get(c"seenSet")?, e.get(c"eventId")?)? {
        return text(s, "duplicate");
    }
    if e.get(c"epoch")?.number()? < r.get(c"epoch")?.number()? {
        return text(s, "stale_epoch");
    }
    if e.get(c"epoch")?.number()? > r.get(c"epoch")?.number()? {
        let head = r.get(c"promptHead")?;
        r = blank(s, sid, e.get(c"epoch")?)?;
        r.set(c"promptHead", head)?;
        call(s.get(c"records")?, c"set", &[sid, r])?;
    }
    call(r.get(c"seen")?, c"push", &[e.get(c"eventId")?])?;
    call(r.get(c"seenSet")?, c"add", &[e.get(c"eventId")?])?;
    if r.get(c"seen")?.get(c"length")?.number()? > 256. {
        call(
            r.get(c"seenSet")?,
            c"delete",
            &[call(r.get(c"seen")?, c"shift", &[])?],
        )?;
    }
    r.set(c"lastEventAt", e.get(c"ts")?)?;
    set_bool(r, c"needsReview", false)?;
    for k in [c"cli", c"cliSessionId", c"cliPid"] {
        let v = e.get(k)?;
        if v.truthy()? {
            r.set(k, v)?;
        }
    }
    let same = !e.get(c"turnId")?.truthy()?
        || !r.get(c"turnId")?.truthy()?
        || e.get(c"turnId")?.equals(r.get(c"turnId")?)?;
    let event = e.get(c"event")?;
    if event.kind()? != sys::ValueType::napi_string {
        return text(s, "ignored");
    }
    let name = fold_string(event)?;
    if matches!(
        name.as_str(),
        "PreToolUse" | "PermissionRequest" | "PostToolUse" | "Stop" | "StopFailure" | "Interrupt"
    ) && !same
    {
        return text(s, "stale_turn");
    }
    match name.as_str() {
        "SessionStart" => {
            if !r.get(c"ownership")?.truthy()? || r.get(c"ownership")?.equals(own(s, c"ENDED")?)? {
                r.set(c"ownership", own(s, c"YIELDING")?)?;
            }
        }
        "UserPromptSubmit" => {
            let seq = increment(r, c"turnSeq")?;
            let tid = e.get(c"turnId")?;
            r.set(
                c"turnId",
                if tid.truthy()? {
                    tid
                } else {
                    text(
                        s,
                        &format!("host-{}-{}", fold_string(r.get(c"epoch")?)?, seq),
                    )?
                },
            )?;
            r.set(c"stop", null(r)?)?;
            r.set(c"ownership", own(s, c"RUNNING")?)?;
            r.set(c"boundary", null(r)?)?;
            set_bool(r, c"pendingUserInput", false)?;
            set_bool(r, c"backgroundPending", false)?;
            if e.get(c"promptHead")?.truthy()? {
                r.set(c"promptHead", e.get(c"promptHead")?)?;
            }
        }
        "PreToolUse" => {
            if has(s.get(c"questions")?, e.get(c"toolName")?)? {
                waiting(s, r)?;
            }
        }
        "PermissionRequest" => waiting(s, r)?,
        "Notification" => {
            if e.get(c"notificationType")?.is_string("permission_prompt")?
                || e.get(c"notificationType")?
                    .is_string("elicitation_dialog")?
            {
                waiting(s, r)?;
            }
        }
        "PostToolUse" => {
            if r.get(c"pendingUserInput")?.truthy()?
                && r.get(c"ownership")?.equals(own(s, c"YIELDING")?)?
                && !r.get(c"stop")?.truthy()?
            {
                set_bool(r, c"pendingUserInput", false)?;
                r.set(c"ownership", own(s, c"RUNNING")?)?;
            }
        }
        "Stop" => {
            if !r.get(c"turnId")?.truthy()? {
                return text(s, "no_turn");
            }
            let token = increment(r, c"stopToken")?;
            r.set(
                c"stop",
                fields(
                    s,
                    &[
                        ("token", num(s, token)?),
                        ("turnId", r.get(c"turnId")?),
                        ("at", e.get(c"ts")?),
                        ("attempts", num(s, 0.)?),
                        ("transcriptPath", e.get(c"transcriptPath")?),
                        (
                            "backgroundTasks",
                            fallback(e.get(c"backgroundTasks")?, V::Number(0.))?,
                        ),
                    ],
                )?,
            )?;
            set_bool(r, c"pendingUserInput", false)?;
            if !r.get(c"ownership")?.equals(own(s, c"ENDED")?)? {
                r.set(c"ownership", own(s, c"RUNNING")?)?;
            }
            publish(s, r)?;
            schedule(s, r, s.get(c"confirmDelaysMs")?.element(0)?)?;
            return text(s, "stop_candidate");
        }
        "StopFailure" | "Interrupt" => {
            r.set(c"stop", null(r)?)?;
            r.set(
                c"boundary",
                text(
                    s,
                    if name == "StopFailure" {
                        "api-error"
                    } else {
                        "interrupted"
                    },
                )?,
            )?;
            r.set(c"ownership", own(s, c"YIELDING")?)?;
            set_bool(r, c"pendingUserInput", false)?;
        }
        "SessionEnd" => {
            if r.get(c"stop")?.truthy()? {
                r.set(c"ownership", own(s, c"ENDED")?)?;
                schedule(s, r, num(s, 0.)?)?;
            } else {
                if r.get(c"ownership")?.equals(own(s, c"RUNNING")?)? {
                    r.set(c"boundary", text(s, "unknown-interruption")?)?;
                }
                r.set(c"ownership", own(s, c"ENDED")?)?;
                set_bool(r, c"pendingUserInput", false)?;
            }
        }
        _ => return text(s, "ignored"),
    }
    publish(s, r)?;
    text(s, "applied")
}
fn snapshot<'a>(s: L<'a>, a: &mut [L<'a>], raw: bool) -> Result<L<'a>> {
    let r = get(s, a[0])?;
    if !r.truthy()? {
        return null(s);
    }
    let out = fields(s, &[])?;
    for k in [
        c"sessionId",
        c"epoch",
        c"cli",
        c"cliSessionId",
        c"cliPid",
        c"ownership",
    ] {
        out.set(k, r.get(k)?)?;
    }
    if !raw {
        out.set(
            c"liveness",
            call(s.get(c"api")?, c"projectLiveness", &[r.get(c"ownership")?])?,
        )?;
    }
    for k in [c"turnId", c"state", c"evidence"] {
        out.set(k, r.get(k)?)?;
    }
    if !raw {
        out.set(c"reason", reason(s, r)?)?;
    }
    for k in [c"boundary", c"pendingUserInput", c"backgroundPending"] {
        out.set(k, r.get(k)?)?;
    }
    out.set(c"stopPending", flag(s, r.get(c"stop")?.truthy()?)?)?;
    for k in [c"promptHead", c"needsReview"] {
        out.set(k, r.get(k)?)?;
    }
    out.set(
        c"lastEventAt",
        if raw {
            r.get(c"lastEventAt")?
        } else {
            fallback(r.get(c"lastEventAt")?, V::Null)?
        },
    )?;
    out.set(c"lastTransitionId", r.get(c"lastTransitionId")?)?;
    Ok(out)
}
fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let d = default_object(a[0])?;
    let s = spread(d)?;
    s.set(c"api", p)?;
    s.set(c"records", p.global()?.get(c"Map")?.construct(&[])?)?;
    s.set(c"questions", p.get(c"questions")?)?;
    for (k, v) in [
        (c"now", p.global()?.get(c"Date")?.get(c"now")?),
        (c"confirmDelaysMs", p.get(c"delays")?),
        (c"stallMs", num(p, 600000.)?),
        (c"logger", null(p)?),
        (
            c"confirmTurnEnd",
            function(p, "pending", 0, 0, |p, _| resolved(text(p, "pending")?))?,
        ),
        (c"onTransition", function(p, "noop", 0, 0, |p, _| undef(p))?),
        (
            c"schedule",
            function(p, "schedule", 2, 2, |p, a| {
                let t = call(p.global()?, c"setTimeout", a)?;
                if callable(t.get(c"unref")?)? {
                    call(t, c"unref", &[])?;
                }
                Ok(t)
            })?,
        ),
    ] {
        s.set(k, with_default(d.get(k)?, v)?)?;
    }
    methods(
        s,
        &[
            ("apply", 1, apply),
            ("tick", 0, |s, _| {
                let t = now(s)?.number()?;
                call(s.get(c"records")?, c"values", &[])?.for_each(|r| {
                    if call(s.get(c"api")?, c"isProcessingLetter", &[r.get(c"state")?])?.truthy()?
                        && r.get(c"lastEventAt")?.truthy()?
                        && t - r.get(c"lastEventAt")?.number()? > s.get(c"stallMs")?.number()?
                    {
                        set_bool(r, c"needsReview", true)?;
                    }
                    Ok(())
                })?;
                undef(s)
            }),
            ("snapshot", 1, |s, a| snapshot(s, a, false)),
            ("record", 1, |s, a| snapshot(s, a, true)),
            ("ownership", 1, |s, a| {
                call(
                    s.get(c"api")?,
                    c"projectLiveness",
                    &[get(s, a[0])?.optional(c"ownership")?],
                )
            }),
            ("forget", 1, |s, a| call(s.get(c"records")?, c"delete", a)),
            ("sessions", 0, |s, _| {
                call(
                    s.global()?.get(c"Array")?,
                    c"from",
                    &[call(s.get(c"records")?, c"keys", &[])?],
                )
            }),
        ],
    )
}
#[napi]
pub fn turn_ledger_owner_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let names = array(p)?;
    for name in ["AskUserQuestion", "ExitPlanMode", "request_user_input"] {
        call(names, c"push", &[text(p, name)?])?;
    }
    let questions = p.global()?.get(c"Set")?.construct(&[names])?;
    p.set(c"questions", questions)?;
    let delays = array(p)?;
    for n in [200., 1000., 3000., 10000.] {
        call(delays, c"push", &[num(p, n)?])?;
    }
    p.set(c"delays", delays)?;
    let out = defaulted_methods(p, &[("createTurnLedger", 0, 1, create)])?;
    out.set(c"QUESTION_TOOLS", questions)?;
    out.set(c"DEFAULT_CONFIRM_DELAYS_MS", delays)?;
    Ok(out.raw())
}
