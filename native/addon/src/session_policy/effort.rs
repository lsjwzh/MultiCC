use super::*;
pub(super) fn normalized<'a>(p: L<'a>, v: L<'a>) -> Result<L<'a>> {
    let clean = call(
        call(string(coalesce(v, text(p, "")?)?)?, c"trim", &[])?,
        c"toLowerCase",
        &[],
    )?;
    if !clean.truthy()? {
        null(p)
    } else if call(cap(p)?, c"knownEffort", &[clean])?.truthy()? {
        Ok(clean)
    } else {
        undef(p)
    }
}
pub(super) fn supports<'a>(p: L<'a>, cli: L<'a>, model: L<'a>, level: L<'a>) -> Result<bool> {
    call(cap(p)?, c"supportsEffort", &[cli, model, level])?.truthy()
}
pub(super) fn lane<'a>(p: L<'a>, session: L<'a>, cli: &str) -> Result<L<'a>> {
    let v = session.optional(c"effort")?;
    let model = session.optional(c"model")?;
    let level = if cli == "claude" && eq(v, "ultracode")? {
        call(native(p)?, c"cliLegacyClaudeEffort", &[model])?
    } else {
        normalized(p, v)?
    };
    if level.truthy()? && supports(p, text(p, cli)?, model, level)? {
        Ok(level)
    } else {
        null(p)
    }
}
pub(super) fn codex<'a>(p: L<'a>, session: L<'a>) -> Result<L<'a>> {
    let level = normalized(p, session.optional(c"effort")?)?;
    if !level.truthy()? {
        return null(p);
    }
    let cli = text(
        p,
        if eq(session.optional(c"cli")?, "codex-exp")? {
            "codex-exp"
        } else {
            "codex"
        },
    )?;
    let model = or(
        session.optional(c"effectiveModel")?,
        session.optional(c"model")?,
    )?;
    let model = if model.truthy()? {
        model
    } else {
        model::effective(p, session)?
    };
    call(native(p)?, c"cliCodexReasoningLevel", &[cli, level, model])
}
pub(super) fn config<'a>(v: L<'a>, name: &str) -> Result<L<'a>> {
    if v.truthy()? {
        cat(v, &[text(v, &format!("{name}=\""))?, v, text(v, "\"")?])
    } else {
        null(v)
    }
}
fn fallback<'a>(p: L<'a>, cli: L<'a>, model: L<'a>) -> Result<L<'a>> {
    let level = call(cap(p)?, c"effortOf", &[cli])?.get(c"default")?;
    if level.truthy()? && supports(p, cli, model, level)? {
        Ok(level)
    } else {
        null(p)
    }
}
pub(super) fn claude_default<'a>(p: L<'a>, model: L<'a>) -> Result<L<'a>> {
    let cli = text(p, "claude")?;
    for name in ["settings.local.json", "settings.json"] {
        let value = p.catch(|| {
            let file = path(p, &[homedir(p)?, text(p, ".claude")?, text(p, name)?])?;
            let settings = parse(read(p, file)?)?;
            let level = normalized(
                p,
                or(settings.get(c"effort")?, settings.get(c"thinkingEffort")?)?,
            )?;
            if level.truthy()? && supports(p, cli, model, level)? {
                Ok(level)
            } else {
                null(p)
            }
        })?;
        if let Some(v) = value {
            if v.truthy()? {
                return Ok(v);
            }
        }
    }
    fallback(p, cli, model)
}
fn capture<'a>(v: L<'a>, pattern: &str) -> Result<L<'a>> {
    let found = call(regex(v, pattern, "m")?, c"exec", &[v])?;
    if found.truthy()? {
        found.element(1)
    } else {
        null(v)
    }
}
pub(super) fn codex_default<'a>(p: L<'a>, cli: L<'a>, model: L<'a>) -> Result<L<'a>> {
    let default_home = path(p, &[homedir(p)?, text(p, ".codex")?])?;
    for home in [p.get(c"env")?.get(c"CODEX_HOME")?, default_home] {
        if !home.truthy()? {
            continue;
        }
        let result = p.catch(|| {
            let toml = read(p, path(p, &[home, text(p, "config.toml")?])?)?;
            let level = capture(
                toml,
                r#"^\s*model_reasoning_effort\s*=\s*["']?([A-Za-z0-9_-]+)["']?\s*$"#,
            )?;
            if level.truthy()? {
                let model = if model.truthy()? {
                    model
                } else {
                    capture(toml, r#"^\s*model\s*=\s*["']([^"']+)["']\s*$"#)?
                };
                call(native(p)?, c"cliCodexReasoningLevel", &[cli, level, model])
            } else {
                null(p)
            }
        })?;
        if let Some(v) = result {
            if v.truthy()? {
                return Ok(v);
            }
        }
    }
    fallback(p, cli, model)
}
pub(super) fn effective<'a>(p: L<'a>, session: L<'a>) -> Result<L<'a>> {
    if !session.truthy()? {
        return null(p);
    }
    let cli = or(session.get(c"cli")?, text(p, "claude")?)?;
    let model = session.get(c"model")?;
    if eq(cli, "codex")? || eq(cli, "codex-exp")? {
        let v = codex(p, session)?;
        return if v.truthy()? {
            Ok(v)
        } else {
            codex_default(p, cli, or(session.get(c"effectiveModel")?, model)?)
        };
    }
    let level = normalized(p, session.get(c"effort")?)?;
    if level.truthy()? {
        let m = if model.truthy()? {
            model
        } else if eq(cli, "agy")? {
            model::effective(p, session)?
        } else {
            text(p, "")?
        };
        if supports(p, cli, m, level)? {
            return Ok(level);
        }
    }
    if eq(cli, "claude")? || eq(cli, "claude-exp")? {
        claude_default(p, or(session.get(c"effectiveModel")?, model)?)
    } else {
        null(p)
    }
}
