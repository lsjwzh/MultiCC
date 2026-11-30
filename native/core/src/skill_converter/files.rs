//! Provider documents and reverse-import candidates. Symlinks are excluded
//! from discovery because they are installed links back to the canonical store.
use super::{openai_yaml, parse};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::{fs, io, path::Path, sync::LazyLock};

fn read(path: &Path) -> io::Result<String> {
    Ok(String::from_utf8_lossy(&fs::read(path)?).into_owned())
}

fn read_skill(dir: &Path) -> io::Result<Option<String>> {
    let path = dir.join("SKILL.md");
    if !path.exists() {
        return Ok(None);
    }
    read(&path).map(Some)
}

fn basename(dir: &Path) -> String {
    dir.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

pub fn mechanical(dir: &Path, provider: &str) -> io::Result<Option<Map<String, Value>>> {
    let Some(text) = read_skill(dir)? else {
        return Ok(None);
    };
    let mut files = Map::new();
    let doc = parse(&text);
    let skill = match provider {
        "claude" | "agy" => text,
        "codex" => doc.normalize(|key| matches!(key, "name" | "description")),
        "hermes" => doc.hermes(&basename(dir)),
        _ => return Ok(None),
    };
    files.insert("SKILL.md".into(), Value::String(skill));
    if provider == "codex" {
        files.insert(
            "agents/openai.yaml".into(),
            openai_yaml(doc.field("name"), doc.field("description")).into(),
        );
    }
    Ok(Some(files))
}

pub fn codex_to_canonical(dir: &Path) -> io::Result<Option<Value>> {
    let Some(text) = read_skill(dir)? else {
        return Ok(None);
    };
    let doc = parse(&text);
    if doc.field("name").is_empty() {
        return Ok(None);
    }
    static DISPLAY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?m)^display_name:\s*"?(.+?)"?\s*$"#).expect("display_name regex")
    });
    let display = read(&dir.join("agents/openai.yaml"))
        .ok()
        .and_then(|file| DISPLAY.captures(&file).map(|caps| caps[1].to_owned()));
    Ok(Some(
        json!({ "name": doc.field("name"), "description": doc.field("description"), "body": doc.body, "displayName": display }),
    ))
}

pub fn hermes_to_canonical(dir: &Path) -> io::Result<Option<Value>> {
    let Some(text) = read_skill(dir)? else {
        return Ok(None);
    };
    let doc = parse(&text);
    let fallback = basename(dir);
    let name = if doc.field("name").is_empty() {
        &fallback
    } else {
        doc.field("name")
    };
    let description = doc.field("description");
    Ok(Some(
        json!({ "name": name, "description": description, "body": doc.body,
        "canonicalText": doc.canonical(name, description) }),
    ))
}

fn subdirectories(dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<_> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|t| t.is_dir()))
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| !name.starts_with('.'))
        .collect();
    names.sort();
    names
}

pub fn category_skills(agents: &Path, category: &Path) -> Vec<Value> {
    let category_name = basename(category);
    let description = read(&category.join("DESCRIPTION.md"))
        .ok()
        .map(|text| parse(&text).field("description").to_owned())
        .unwrap_or_default();
    let mut skills = Vec::new();
    for entry in subdirectories(category) {
        let Ok(Some(text)) = read_skill(&category.join(&entry)) else {
            continue;
        };
        let doc = parse(&text);
        let short = if doc.field("name").is_empty() {
            &entry
        } else {
            doc.field("name")
        };
        // A subskill will eventually become a single directory in the canonical store.
        if !skill_name(short) || agents.join(short).join("SKILL.md").exists() {
            continue;
        }
        let name = format!("{category_name}-{short}");
        let fallback = format!("{description} — {short}");
        let desc = if doc.field("description").is_empty() {
            &fallback
        } else {
            doc.field("description")
        };
        skills.push(json!({"name":name,"description":desc,"body":doc.body,
            "canonicalText":doc.canonical(&name,desc),"originCategory":category_name}));
    }
    skills
}

fn skill_name(name: &str) -> bool {
    let path = Path::new(name);
    path.file_name().and_then(|v| v.to_str()) == Some(name)
}

pub fn discover(agents: &Path, provider: &str, provider_dir: &Path) -> Vec<Value> {
    let mut rows = Vec::new();
    for name in subdirectories(provider_dir) {
        if matches!(name.as_str(), "multicc-trigger" | "multicc-artifact")
            || agents.join(&name).join("SKILL.md").exists()
        {
            continue;
        }
        let source = provider_dir.join(&name);
        if provider == "hermes" && !source.join("SKILL.md").exists() {
            if source.join("DESCRIPTION.md").exists() {
                for sub in category_skills(agents, &source) {
                    let Some(canonical) = sub["name"].as_str() else {
                        continue;
                    };
                    if !agents.join(canonical).join("SKILL.md").exists() {
                        rows.push(json!({"providerName":provider,"skillName":canonical,"sourceDir":source,
                            "isHermesSub":true,"categoryName":name,"canonicalText":sub["canonicalText"],"canonicalName":canonical}));
                    }
                }
            }
            continue;
        }
        rows.push(json!({"providerName":provider,"skillName":name,"sourceDir":source}));
    }
    rows
}

pub fn save_import(agents: &Path, skill: &str, provider: &str, text: &str) -> io::Result<()> {
    if !skill_name(skill) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid skill name",
        ));
    }
    let dest = agents.join(skill);
    fs::create_dir_all(&dest)?;
    fs::write(dest.join(".imported-from"), provider)?;
    fs::write(dest.join("SKILL.md"), text)
}

pub fn import(
    agents: &Path,
    provider: &str,
    skill: &str,
    source: &Path,
) -> io::Result<Option<Value>> {
    if !skill_name(skill) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid skill name",
        ));
    }
    if agents.join(skill).join("SKILL.md").exists() {
        return Ok(None);
    }
    let Some(text) = read_skill(source)? else {
        return Ok(None);
    };
    let doc = parse(&text);
    let parsed = doc.field("name");
    let name = if !parsed.is_empty() {
        parsed
    } else {
        match provider {
            "codex" => return Ok(None),
            "hermes" => source
                .file_name()
                .and_then(|v| v.to_str())
                .unwrap_or_default(),
            _ => skill,
        }
    };
    let rendered = match provider {
        "claude" | "agy" => text.as_str().to_owned(),
        "codex" | "hermes" => doc.canonical(name, doc.field("description")),
        _ => return Ok(None),
    };
    if name.is_empty() || rendered.is_empty() {
        return Ok(None);
    }
    save_import(agents, skill, provider, &rendered)?;
    Ok(Some(json!({"imported":true,"name":name})))
}
