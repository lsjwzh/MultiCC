//! Late auxiliary results are fenced by runtime, monitor identity and input generation.
use super::{runtime, runtime_text, util::*};
pub(super) fn current(f: L<'_>, key: &std::ffi::CStr) -> Result<bool> {
    let p = f.get(c"state")?;
    let m = f.get(c"monitor")?;
    Ok(f.get(c"generation")?.equals(p.get(c"generation")?)?
        && get(p.get(c"monitors")?, f.get(c"sid")?)?.equals(m)?
        && f.get(key)?.equals(m.get(key)?)?)
}
pub(super) fn run<'a>(p: L<'a>, sid: L<'a>, tail: L<'a>, m: L<'a>) -> Result<()> {
    if p.get(c"stopped")?.truthy()?
        || !get(p.get(c"monitors")?, sid)?.equals(m)?
        || m.get(c"classifyPending")?.truthy()?
    {
        return Ok(());
    }
    let record = get(p.get(c"persistedSessions")?, sid)?;
    if record.truthy()?
        && call(
            root(p)?.get(c"classifyVocab")?,
            c"isSettledLetter",
            &[p.get(c"getTaskState")?
                .call_plain(&[record])?
                .get(c"classifyState")?],
        )?
        .truthy()?
    {
        return Ok(());
    }
    let queue = match p.get(c"getAuxQueue")?.call_plain(&[]) {
        Ok(q) => q,
        Err(e) => {
            runtime::warn(p, "aux queue unavailable", caught_value(p, e)?)?;
            return Ok(());
        }
    };
    if !queue.truthy()? || !callable(queue.get(c"enqueue")?)? {
        runtime::warn(
            p,
            "aux queue unavailable",
            error_value(p, "missing enqueue")?,
        )?;
        return Ok(());
    }
    m.set(c"classifyPending", flag(p, true)?)?;
    let frame = fields(
        p,
        &[
            ("state", p),
            ("monitor", m),
            ("sid", sid),
            ("generation", p.get(c"generation")?),
            (
                "classifyGeneration",
                runtime::increment(m, c"classifyGeneration")?,
            ),
            ("queue", queue),
            ("tail", slice(runtime_text::redact(tail)?, -2000., None)?),
        ],
    )?;
    let pending = then(undef(p)?, frame, |f, _| {
        let p = f.get(c"state")?;
        call(
            f.get(c"queue")?,
            c"enqueue",
            &[fields(
                p,
                &[
                    ("type", text(p, "intent_classify")?),
                    (
                        "prompt",
                        cat(
                            p,
                            &[
                                root(p)?.get(c"classifyPrompt")?,
                                text(p, "\n")?,
                                f.get(c"tail")?,
                            ],
                        )?,
                    ),
                    ("meta", fields(p, &[("sessionId", f.get(c"sid")?)])?),
                ],
            )?],
        )
    })?;
    let handled = then(pending, frame, |f, a| {
        let p = f.get(c"state")?;
        let m = f.get(c"monitor")?;
        if p.get(c"stopped")?.truthy()? || !current(f, c"classifyGeneration")? {
            return undef(p);
        }
        m.set(c"classifyPending", flag(p, false)?)?;
        if !a[0].truthy()? || a[0].get(c"cancelled")?.truthy()? {
            return undef(p);
        }
        let parsed = p
            .get(c"parseClassifyResult")?
            .call_plain(&[a[0].get(c"text")?])?;
        let sid = f.get(c"sid")?;
        p.get(c"dispatchStateAction")?.call_plain(&[
            parsed,
            fields(
                p,
                &[
                    ("sessionName", sid),
                    ("sessionId", sid),
                    ("cs", get(p.get(c"chatSessions")?, sid)?),
                    ("isTerminal", flag(p, true)?),
                ],
            )?,
        ])?;
        p.catch(|| {
            call(
                p.get(c"logger")?,
                c"log",
                &[cat(
                    p,
                    &[
                        text(p, "[multicc/aux] Terminal classify for ")?,
                        sid,
                        text(p, ": ")?,
                        parsed.get(c"state")?,
                    ],
                )?],
            )
        })?;
        undef(p)
    })?;
    recover(handled, frame, |f, a| {
        if current(f, c"classifyGeneration")? {
            f.get(c"monitor")?
                .set(c"classifyPending", flag(f, false)?)?;
        }
        runtime::warn(f.get(c"state")?, "terminal classify failed", a[0])?;
        undef(f)
    })?;
    Ok(())
}
