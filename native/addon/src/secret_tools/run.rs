use super::*;

const EXCLUDED: &[&str] = &["ANTHROPIC_", "CLAUDE_", "OPENAI_", "CODEX_", "MULTICC_"];

pub(super) fn execute<'a>(state: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(state, || {
        let p = state.get(c"tools")?;
        let args = default_object(state.get(c"args")?)?;
        reject_unknown(p, args, &["secrets", "command", "timeout_seconds"])?;
        let requested = args.get(c"secrets")?;
        if !requested.is_array()? || !(1..=16).contains(&length(requested)?) {
            return invalid(p, "secrets must be an array of 1-16 entry names");
        }
        let names = list(p.global()?.get(c"Set")?.construct(&[requested])?)?;
        names.for_each(|name| {
            if name.kind()? != sys::ValueType::napi_string || !matches(name,r"^[A-Za-z_][A-Za-z0-9_]{0,63}$")? {
                return invalid(p,"each secret name must be a valid env var identifier ([A-Za-z_][A-Za-z0-9_]*, max 64); rename legacy entries in the vault first");
            }
            Ok(())
        })?;
        let command = args.get(c"command")?;
        if command.kind()? != sys::ValueType::napi_string
            || !call(command, c"trim", &[])?.truthy()?
            || length(command)? > 16384
        {
            return invalid(
                p,
                "command must be a non-empty string up to 16384 characters",
            );
        }
        let seconds = timeout(p, args, 120., 600)?;
        let resolve = p.get(c"config")?.get(c"resolveSessionCwd")?;
        let cwd = if resolve.undefined()? {
            null(p)?
        } else {
            resolve.call_plain(&[state.get(c"context")?.optional(c"sessionId")?])?
        };
        if !cwd.truthy()? || !root(p)?.get(c"exists")?.call_plain(&[cwd])?.truthy()? {
            return tool_error(
                p,
                "cwd_unavailable",
                "the session working directory could not be resolved",
                409,
            );
        }
        let secrets = resolve_entries(p, names)?;
        let redactor = redaction::redactor(p, secrets)?;
        let base = port(p, c"baseEnv")?.call_plain(&[])?;
        let env = obj(p)?;
        entries(base)?.for_each(|pair| {
            let key = pair.element(0)?;
            let k = s(key)?;
            let value = pair.element(1)?;
            if !value.nullish()? && !EXCLUDED.iter().any(|prefix| k.starts_with(prefix)) {
                env.define_key(key, value)?;
            }
            Ok(())
        })?;
        secrets.for_each(|entry| env.define_key(entry.get(c"name")?, entry.get(c"value")?))?;
        let out = redaction::collector(p, num(p, COLLECT_CAP)?)?;
        let err = redaction::collector(p, num(p, COLLECT_CAP)?)?;
        let plan = fields(
            p,
            &[
                ("command", command),
                ("cwd", cwd),
                ("env", env),
                ("timeout", num(p, 1000. * seconds)?),
                ("signal", state.get(c"options")?.optional(c"signal")?),
                ("out", out),
                ("err", err),
            ],
        )?;
        let done = fields(
            p,
            &[
                ("tools", p),
                ("names", names),
                ("out", out),
                ("err", err),
                ("redactor", redactor),
            ],
        )?;
        let spawn = with_default(
            p.get(c"config")?.get(c"spawnImpl")?,
            root(p)?.get(c"spawn")?,
        )?;
        let work = async_result(p, || {
            root(p)?.get(c"runCommand")?.call_plain(&[spawn, plan])
        })?;
        call(
            work,
            c"then",
            &[
                function(done, "commandCompleted", 1, 1, completed)?,
                function(done, "commandFailed", 1, 1, failed)?,
            ],
        )
    })
}
fn failed<'a>(done: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let reason = call(
        done.get(c"redactor")?,
        c"redact",
        &[a[0].optional(c"message")?],
    )?;
    tool_error(done.get(c"tools")?, "spawn_failed", &s(reason)?, 500)
}
fn completed<'a>(done: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let output = a[0];
    let redact = done.get(c"redactor")?;
    let (out, out_cut) = redaction::finish(done.get(c"out")?, redact, 128 * 1024)?;
    let (err, err_cut) = redaction::finish(done.get(c"err")?, redact, 128 * 1024)?;
    output.set(c"ok", flag(done, true)?)?;
    output.set(c"stdout", out)?;
    output.set(c"stderr", err)?;
    output.set(
        c"truncated",
        fields(done, &[("stdout", out_cut), ("stderr", err_cut)])?,
    )?;
    output.set(c"secrets_used", done.get(c"names")?)?;
    output.set(
        c"note",
        text(
            done,
            "Secret values are replaced by [REDACTED:NAME]. Redaction is exact-match only.",
        )?,
    )?;
    Ok(output)
}
