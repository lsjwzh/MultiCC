use super::*;

fn quote(v: L<'_>) -> Result<String> {
    Ok(format!("'{}'", s(v)?.replace('\'', "'\"'\"'")))
}
fn cleanup(frame: L<'_>) -> Result<L<'_>> {
    let owner = frame.get(c"state")?;
    let fs = owner.get(c"fs")?.get(c"promises")?;
    let work = invoke(
        fs,
        c"rm",
        &[
            frame.get(c"path")?,
            fields(fs, &[("force", flag(fs, true)?)])?,
        ],
    )?;
    recover(work, frame, |s, _| undef(s))
}
fn submit<'a>(frame: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let owner = frame.get(c"state")?;
    if !owner.get(c"accepting")?.truthy()? {
        return cleanup(frame);
    }
    let spec = frame.get(c"spec")?;
    let host = frame.get(c"host")?;
    let name = s(frame.get(c"name")?)?;
    let provider = s(frame.get(c"provider")?)?;
    let cmd=format!("PROMPT_FILE={}; trap 'rm -f -- \"$PROMPT_FILE\"' EXIT; mkdir -p {}; {} -p \"$(cat \"$PROMPT_FILE\")\" --allowedTools \"Bash,Read,Write,Edit\" --output-format text --max-turns 3 2>&1",quote(frame.get(c"path")?)?,quote(spec.get(c"outputDir")?)?,quote(owner.get(c"claudeCommand")?)?);
    message(
        owner,
        c"log",
        format!("[multicc/skills] queued AI conversion: {name} → {provider}"),
    )?;
    let work = async_result(frame, || {
        let params = fields(
            frame,
            &[
                ("command", text(frame, &cmd)?),
                ("cwd", owner.get(c"cwdForSession")?.call_plain(&[host])?),
                (
                    "label",
                    text(frame, &format!("skillconv-{name}→{provider}"))?,
                ),
                ("daemon", flag(frame, false)?),
                ("intervalSec", num(frame, 10.)?),
                ("maxChecks", num(frame, 360.)?),
                (
                    "injectPrefix",
                    text(frame, &format!("[技能转换完成] {name} → {provider}"))?,
                ),
            ],
        )?;
        owner.get(c"startDetached")?.call_plain(&[fields(
            frame,
            &[
                ("sessionId", host.get(c"id")?),
                ("idempotencyKey", null(frame)?),
                ("spec", params),
            ],
        )?])
    })?;
    let handled = recover(work, frame, |frame, a| {
        let failed = copy(frame, &[("failure", a[0])])?;
        then(cleanup(frame)?, failed, |frame, _| {
            let owner = frame.get(c"state")?;
            let why = safe(owner, frame.get(c"failure")?)?;
            message(
                owner,
                c"warn",
                format!(
                    "[multicc/skills] AI conversion submit failed ({}->{}): {}",
                    s(frame.get(c"name")?)?,
                    s(frame.get(c"provider")?)?,
                    s(why)?
                ),
            )?;
            undef(frame)
        })
    })?;
    then(handled, frame, next)
}
fn next<'a>(frame: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let owner = frame.get(c"state")?;
    let iterator = frame.get(c"iterator")?;
    let step = frame.get(c"next")?;
    while owner.get(c"accepting")?.truthy()? {
        let Some(item) = iterator.iterator_step(step)? else {
            break;
        };
        let name = item.get(c"skillName")?;
        let provider = item.get(c"provider")?;
        let spec = call(
            owner.get(c"skillConverter")?,
            c"buildAiConvertPrompt",
            &[name, provider],
        )?;
        if !spec.truthy()? {
            continue;
        }
        let nonce = call(
            call(owner.get(c"crypto")?, c"randomBytes", &[num(owner, 8.)?])?,
            c"toString",
            &[text(owner, "hex")?],
        )?;
        let path = call(
            owner.get(c"path")?,
            c"join",
            &[
                call(owner.get(c"os")?, c"tmpdir", &[])?,
                cat(
                    owner,
                    &[
                        text(owner, "multicc-skillconv-")?,
                        nonce,
                        text(owner, ".txt")?,
                    ],
                )?,
            ],
        )?;
        frame.set(c"spec", spec)?;
        frame.set(c"name", name)?;
        frame.set(c"provider", provider)?;
        frame.set(c"path", path)?;
        let write = call(
            owner.get(c"fs")?.get(c"promises")?,
            c"writeFile",
            &[
                path,
                spec.get(c"prompt")?,
                fields(
                    owner,
                    &[
                        ("encoding", text(owner, "utf8")?),
                        ("mode", num(owner, 384.)?),
                    ],
                )?,
            ],
        )?;
        return then(write, frame, submit);
    }
    undef(frame)
}
pub(super) fn queue<'a>(owner: L<'a>, batch: L<'a>) -> Result<L<'a>> {
    async_result(owner, || {
        if !owner.get(c"accepting")?.truthy()? {
            return undef(owner);
        }
        let mut host = None;
        let aux = owner.get(c"auxSessionId")?;
        list(call(owner.get(c"persistedSessions")?, c"values", &[])?)?.for_each_while(|r| {
            if !r.get(c"id")?.equals(aux)? && !r.get(c"cli")?.is_string("codex")? {
                host = Some(r);
                return Ok(false);
            }
            Ok(true)
        })?;
        let Some(host) = host else {
            message(owner,c"warn",format!("[multicc/skills] AI skill conversion skipped ({} skill(s)): no claude session to host the detached job",s(batch.get(c"length")?)?))?;
            return undef(owner);
        };
        let (it, n) = batch.iterator()?;
        let frame = fields(
            owner,
            &[
                ("state", owner),
                ("host", host),
                ("iterator", it),
                ("next", n),
            ],
        )?;
        next(frame, &mut [])
    })
}
pub(super) fn subscribe(owner: L<'_>) -> Result<()> {
    let cb = function(owner, "onAiConvertNeeded", 1, 1, |owner, a| {
        if owner.get(c"accepting")?.truthy()? {
            let work = recover(queue(owner, a[0])?, owner, |o, a| {
                let reason = safe(o, a[0])?;
                message(
                    o,
                    c"warn",
                    format!(
                        "[multicc/skills] AI conversion batch failed: {}",
                        s(reason)?
                    ),
                )?;
                undef(o)
            })?;
            let pending = owner.get(c"pending")?;
            let frame = fields(owner, &[("pending", pending)])?;
            let finish = function(frame, "removeTask", 0, 0, |f, _| {
                flag(f, delete(f.get(c"pending")?, f.get(c"task")?)?)
            })?;
            let task = call(work, c"finally", &[finish])?;
            frame.set(c"task", task)?;
            call(pending, c"add", &[task])?;
        }
        undef(owner)
    })?;
    call(owner.get(c"skillConverter")?, c"onAiConvertNeeded", &[cb])?;
    Ok(())
}
