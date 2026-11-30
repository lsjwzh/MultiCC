//! The converter has one debounce queue per instance. The compatibility host
//! supplies its home directory and Node's cross-platform recursive copier.
mod format;
mod queue;
mod storage;

use crate::event_push_ports::util::*;
use multicc_core::skill_converter::files;
use napi_derive::napi;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

fn js_text(v: L<'_>) -> Result<String> {
    v.string()?
        .map(|s| s.to_string_lossy())
        .ok_or_else(|| v.type_error("expected a string"))
}
fn path(v: L<'_>) -> Result<PathBuf> {
    Ok(PathBuf::from(js_text(v)?))
}
fn as_path<'a>(p: L<'a>, value: &Path) -> Result<L<'a>> {
    text(p, &value.to_string_lossy())
}
fn json_value<'a>(p: L<'a>, value: Value) -> Result<L<'a>> {
    parse(text(p, &value.to_string())?)
}
fn io<T>(result: std::io::Result<T>) -> Result<T> {
    result.map_err(|error| napi::Error::from_reason(error.to_string()))
}
fn name(v: L<'_>) -> Result<String> {
    let value = js_text(v)?;
    if Path::new(&value).file_name().and_then(|n| n.to_str()) != Some(&value) {
        return Err(v.type_error("expected a directory name"));
    }
    Ok(value)
}
fn cache_dir(state: L<'_>, skill: L<'_>, provider: L<'_>) -> Result<PathBuf> {
    Ok(path(state.get(c"agents")?)?
        .join(name(skill)?)
        .join(".converted")
        .join(name(provider)?))
}

fn import_all<'a>(state: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let agents = path(state.get(c"agents")?)?;
    let providers = state.get(c"providers")?;
    let mut imported = Vec::new();
    for provider in ["claude", "codex", "hermes", "agy"] {
        let dir = path(providers.get_key(text(state, provider)?)?.get(c"dir")?)?;
        for candidate in files::discover(&agents, provider, &dir) {
            let skill = candidate["skillName"].as_str().unwrap_or_default();
            if let Some(markdown) = candidate["canonicalText"].as_str() {
                io(files::save_import(&agents, skill, provider, markdown))?;
                imported.push(json!({"name":skill,"provider":provider}));
            } else if let Some(result) = io(files::import(
                &agents,
                provider,
                skill,
                Path::new(candidate["sourceDir"].as_str().unwrap_or_default()),
            ))? {
                imported.push(json!({"name":result["name"],"provider":provider}));
            }
        }
    }
    if !imported.is_empty() {
        let details = imported
            .iter()
            .map(|r| {
                format!(
                    "{}←{}",
                    r["name"].as_str().unwrap_or_default(),
                    r["provider"].as_str().unwrap_or_default()
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        call(
            state.global()?.get(c"console")?,
            c"log",
            &[
                text(
                    state,
                    &format!(
                        "[multicc/skills] reverse-imported {} skill(s):",
                        imported.len()
                    ),
                )?,
                text(state, &details)?,
            ],
        )?;
    }
    json_value(state, Value::Array(imported))
}

fn ensure<'a>(state: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    let skill = args[0];
    let dir = path(state.get(c"agents")?)?.join(name(skill)?);
    let mechanical = array(state)?;
    let queued = array(state)?;
    if dir.join("SKILL.md").exists() {
        let providers = keys(state.get(c"providers")?)?;
        providers.for_each(|provider| {
            let id = js_text(provider)?;
            if id == "claude"
                || id == "agy"
                || cache_dir(state, skill, provider)?.join("SKILL.md").exists()
            {
                return Ok(());
            }
            if let Some(files) = io(files::mechanical(&dir, &id))? {
                storage::write(
                    state,
                    &mut [skill, provider, json_value(state, Value::Object(files))?],
                )?;
                push(mechanical, provider)?;
            }
            queue::request(state, &mut [skill, provider])?;
            push(queued, provider)
        })?;
    }
    fields(state, &[("mechanical", mechanical), ("queuedAi", queued)])
}

#[napi]
pub fn skill_converter_api(
    env: Env,
    home: String,
    copy_helpers: Unknown<'_>,
) -> Result<sys::napi_value> {
    let ports = L::new(&env, copy_helpers);
    let home = Path::new(&home);
    let agents = as_path(ports, &home.join(".agents/skills"))?;
    let providers = json_value(
        ports,
        json!({
            "claude":{"dir":home.join(".claude/skills"),"allowedFields":null,"extraFiles":[],"description":"Claude Code"},
            "codex":{"dir":home.join(".codex/skills"),"extraFiles":["agents/openai.yaml"],"description":"OpenAI Codex"},
            "hermes":{"dir":home.join(".hermes/skills"),"requiredFields":["name","description"],
              "recommendedFields":["display_name","version"],"extraFiles":[],"description":"Hermes Agent"},
            "agy":{"dir":home.join(".gemini/config/skills"),"allowedFields":null,"extraFiles":[],"description":"Antigravity (agy)"}
        }),
    )?;
    let allowed = ports
        .global()?
        .get(c"Set")?
        .construct(&[strings(ports, &["name", "description"])?])?;
    providers.get(c"codex")?.set(c"allowedFields", allowed)?;
    let state = fields(
        ports,
        &[
            ("agents", agents),
            ("providers", providers),
            ("ports", ports),
            ("queue", array(ports)?),
            ("timer", null(ports)?),
            ("callback", null(ports)?),
        ],
    )?;
    let api = methods(
        state,
        &[
            ("parseFrontmatter", 1, format::parse_frontmatter),
            ("serializeFrontmatter", 1, format::serialize_frontmatter),
            ("normalizeFrontmatter", 2, format::normalize_frontmatter),
            ("toHermesStandalone", 2, format::hermes),
            ("generateOpenaiYaml", 1, format::yaml),
            ("mechanicalConvert", 2, |p, a| {
                match io(files::mechanical(&path(a[0])?, &js_text(a[1])?))? {
                    Some(files) => json_value(p, json!({"files":files})),
                    None => null(p),
                }
            }),
            ("ensureSkillConverted", 1, ensure),
            ("buildAiConvertPrompt", 2, storage::prompt),
            ("convertedCachePath", 2, |p, a| {
                as_path(p, &cache_dir(p, a[0], a[1])?)
            }),
            ("isConverted", 2, |p, a| {
                flag(p, cache_dir(p, a[0], a[1])?.join("SKILL.md").exists())
            }),
            ("writeConvertedCache", 3, storage::write),
            ("getLinkTarget", 2, |p, a| {
                let cached = cache_dir(p, a[0], a[1])?;
                if !a[1].is_string("claude")?
                    && !a[1].is_string("agy")?
                    && cached.join("SKILL.md").exists()
                {
                    return as_path(p, &cached);
                }
                let dir = path(p.get(c"agents")?)?.join(name(a[0])?);
                if dir.join("SKILL.md").exists() {
                    as_path(p, &dir)
                } else {
                    null(p)
                }
            }),
            ("onAiConvertNeeded", 1, |p, a| {
                p.set(c"callback", a[0])?;
                undef(p)
            }),
            ("requestAiConvert", 2, queue::request),
            ("stop", 0, queue::stop),
            ("conversionStatus", 1, |p, a| {
                let out = obj(p)?;
                keys(p.get(c"providers")?)?.for_each(|id| {
                    let status = if id.is_string("claude")? || id.is_string("agy")? {
                        "native"
                    } else if cache_dir(p, a[0], id)?.join("SKILL.md").exists() {
                        "converted"
                    } else if queue::contains(p, a[0], id)? {
                        "queued"
                    } else {
                        "pending"
                    };
                    out.set_key(id, text(p, status)?)
                })?;
                Ok(out)
            }),
            ("getAiQueueStatus", 0, queue::status),
            ("codexToCanonical", 1, |p, a| {
                json_value(
                    p,
                    io(files::codex_to_canonical(&path(a[0])?))?.unwrap_or(Value::Null),
                )
            }),
            ("hermesSKillToCanonical", 1, |p, a| {
                json_value(
                    p,
                    io(files::hermes_to_canonical(&path(a[0])?))?.unwrap_or(Value::Null),
                )
            }),
            ("hermesCategorySubSkills", 1, |p, a| {
                json_value(
                    p,
                    Value::Array(files::category_skills(
                        &path(p.get(c"agents")?)?,
                        &path(a[0])?,
                    )),
                )
            }),
            ("importFromProvider", 3, |p, a| {
                json_value(
                    p,
                    io(files::import(
                        &path(p.get(c"agents")?)?,
                        &js_text(a[0])?,
                        &name(a[1])?,
                        &path(a[2])?,
                    ))?
                    .unwrap_or(Value::Null),
                )
            }),
            ("discoverProviderSkills", 1, |p, a| {
                let prov = p.get(c"providers")?.get_key(a[0])?;
                if !prov.truthy()? {
                    return array(p);
                }
                json_value(
                    p,
                    Value::Array(files::discover(
                        &path(p.get(c"agents")?)?,
                        &js_text(a[0])?,
                        &path(prov.get(c"dir")?)?,
                    )),
                )
            }),
            ("importAllProviderSkills", 0, import_all),
        ],
    )?;
    api.set(c"PROVIDERS", providers)?;
    api.set(c"AGENTS_ROOT", agents)?;
    api.set(c"CONVERTED_DIR", text(ports, ".converted")?)?;
    Ok(api.raw())
}
