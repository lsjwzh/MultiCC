use super::*;
use std::fs;
use std::path::Component;
#[cfg(unix)]
use std::{io::Read, os::unix::fs::PermissionsExt};

fn copy_recursive<'a>(state: L<'a>, from: &Path, to: &Path) -> Result<L<'a>> {
    call(
        root(state)?,
        c"cpSync",
        &[
            as_path(state, from)?,
            as_path(state, to)?,
            fields(state, &[("recursive", flag(state, true)?)])?,
        ],
    )
}

#[cfg(unix)]
fn helper_modes(dir: &Path, bin: bool) -> std::io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if !path.is_file() {
            continue;
        }
        let mut prefix = [0u8; 2];
        if bin || (fs::File::open(&path)?.read(&mut prefix)? == 2 && &prefix == b"#!") {
            fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
        }
    }
    Ok(())
}
#[cfg(not(unix))]
fn helper_modes(_: &Path, _: bool) -> std::io::Result<()> {
    Ok(())
}

pub(super) fn write<'a>(state: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    let cache = cache_dir(state, args[0], args[1])?;
    let source = path(state.get(c"agents")?)?.join(name(args[0])?);
    io(fs::create_dir_all(&cache))?;
    let input = args[2];
    let mut main = None;
    entries(input)?.for_each(|pair| {
        let name = js_text(pair.get(c"0")?)?;
        let rel = Path::new(&name);
        if !rel
            .components()
            .all(|part| matches!(part, Component::CurDir | Component::Normal(_)))
        {
            return Err(state.type_error("invalid converted file path"));
        }
        let target = cache.join(rel);
        if let Some(dir) = target.parent() {
            io(fs::create_dir_all(dir))?;
        }
        let value = pair.get(c"1")?;
        if name == "SKILL.md" {
            main = Some(value);
        } else {
            call(
                root(state)?,
                c"writeFileSync",
                &[as_path(state, &target)?, value, text(state, "utf8")?],
            )?;
        }
        Ok(())
    })?;
    for name in ["bin", "scripts", "lib"] {
        let src = source.join(name);
        if !src.exists() {
            continue;
        }
        let dst = cache.join(name);
        let copied =
            copy_recursive(state, &src, &dst).and_then(|_| io(helper_modes(&dst, name == "bin")));
        if let Err(error) = copied {
            let why = caught_value(state, error)?;
            call(
                state.global()?.get(c"console")?,
                c"warn",
                &[text(
                    state,
                    &format!(
                        "[multicc/skills] copyBinHelpers {} -> {}: {}",
                        src.display(),
                        dst.display(),
                        s(why.get(c"message")?)?
                    ),
                )?],
            )?;
        }
    }
    let references = source.join("references");
    if references.exists() {
        copy_recursive(state, &references, &cache.join("references"))?;
    }
    io(fs::write(cache.join(".converter-version"), "1"))?;
    // Presence of SKILL.md marks a completed conversion for getLinkTarget.
    if let Some(value) = main {
        call(
            root(state)?,
            c"writeFileSync",
            &[
                as_path(state, &cache.join("SKILL.md"))?,
                value,
                text(state, "utf8")?,
            ],
        )?;
    }
    undef(state)
}

pub(super) fn prompt<'a>(state: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    let skill = name(args[0])?;
    let provider = name(args[1])?;
    let dir = cache_dir(state, args[0], args[1])?;
    let output = dir.to_string_lossy();
    let src = path(state.get(c"agents")?)?.join(&skill).join("SKILL.md");
    let markdown = if src.exists() {
        String::from_utf8_lossy(&io(fs::read(src))?).into_owned()
    } else {
        "(no SKILL.md)".to_owned()
    };
    let instructions = match provider.as_str() {
        "codex" => CODEX.replace("{output}", &output),
        "hermes" => HERMES.replace("{output}", &output),
        _ => {
            let descr = state
                .get(c"providers")?
                .get_key(args[1])?
                .get(c"description")?;
            format!(
                "Convert the skill for {}. Write to {output}/SKILL.md.",
                s(descr)?
            )
        }
    };
    fields(
        state,
        &[
            (
                "prompt",
                text(
                    state,
                    &format!("{instructions}\n\n--- SOURCE SKILL ({skill}) ---\n{markdown}"),
                )?,
            ),
            ("outputDir", as_path(state, &dir)?),
            ("skillName", args[0]),
            ("provider", args[1]),
        ],
    )
}

const CODEX: &str = r#"Convert this skill for OpenAI Codex. Rules:
1. Frontmatter MUST contain ONLY "name" and "description". Strip all other fields.
2. Make the description informative — it's the ONLY trigger Codex uses.
3. If the body references tools unavailable in Codex, note alternatives or adapt.
4. Generate a valid agents/openai.yaml: display_name, short_description, default_prompt.
5. Write SKILL.md → {output}/SKILL.md
6. Write agents/openai.yaml → {output}/agents/openai.yaml
7. Output "CONVERTED" on success."#;

const HERMES: &str = r#"Convert this skill for Hermes Agent (Nous Research, Python-based). Rules:
1. Frontmatter: name, description, display_name, version, metadata.hermes.tags.
2. Derive a human-readable display_name from the skill name.
3. Add 2-4 relevant metadata.hermes.tags.
4. Hermes uses Python — adapt shell commands to Python alternatives where possible.
5. Write SKILL.md → {output}/SKILL.md
6. Output "CONVERTED" on success."#;
