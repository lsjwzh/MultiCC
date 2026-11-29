//! Transform the top-level SKILL.md fields used by Claude, Codex and Hermes.
//! Unknown and nested fields stay in the original Claude document. The two
//! restricted formats are rendered from the ordered top-level scalar fields.
use crate::js::string::{is_js_whitespace_char, js_trim, utf16_prefix};
use indexmap::IndexMap;

pub mod files;

#[derive(Debug, PartialEq)]
pub struct Document {
    pub fields: IndexMap<String, String>,
    pub raw: String,
    pub body: String,
}

pub fn parse(text: &str) -> Document {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut fields = IndexMap::new();
    let Some(rest) = normalized.strip_prefix("---\n") else {
        return Document {
            fields,
            raw: String::new(),
            body: text.to_owned(),
        };
    };
    let Some((raw, body)) = rest.split_once("\n---") else {
        return Document {
            fields,
            raw: String::new(),
            body: normalized,
        };
    };
    for line in raw.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim_end_matches(is_js_whitespace_char);
        let mut bytes = key.bytes();
        if !bytes
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
            || !bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            || key == "__proto__"
            || value.contains(['\u{2028}', '\u{2029}'])
        {
            continue;
        }
        let value = js_trim(value);
        let quoted = (value.starts_with('"') && value.ends_with('"'))
            || (value.starts_with('\'') && value.ends_with('\''));
        let value = if quoted {
            value.get(1..value.len().saturating_sub(1)).unwrap_or("")
        } else {
            value
        };
        fields.insert(key.to_owned(), value.to_owned());
    }
    Document {
        fields,
        raw: raw.to_owned(),
        body: body.trim_start_matches('\n').to_owned(),
    }
}

pub fn append_field(out: &mut String, key: &str, value: &str, is_string: bool) {
    out.push_str(key);
    out.push_str(": ");
    if is_string && value.contains([':', '#', '"', '\'']) {
        out.push('"');
        out.push_str(&value.replace('"', "\\\""));
        out.push('"');
    } else {
        out.push_str(value);
    }
    out.push('\n');
}

fn render<'a>(values: impl IntoIterator<Item = (&'a str, &'a str)>, body: &str) -> String {
    let mut output = String::from("---\n");
    for (key, value) in values {
        append_field(&mut output, key, value, true);
    }
    output.push_str("---\n\n");
    output.push_str(body);
    output
}

fn title(name: &str) -> String {
    name.split('-')
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                // JS charAt(0) addresses a UTF-16 code unit, so a supplementary
                // character at the beginning of a word is not case-converted.
                Some(first) if first.len_utf16() == 1 => {
                    format!("{}{}", first.to_uppercase(), chars.as_str())
                }
                _ => word.to_owned(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

impl Document {
    pub fn field(&self, key: &str) -> &str {
        self.fields.get(key).map(String::as_str).unwrap_or_default()
    }

    pub fn normalize(&self, keep: impl Fn(&str) -> bool) -> String {
        render(
            self.fields
                .iter()
                .filter(|(k, _)| keep(k))
                .map(|(k, v)| (k.as_str(), v.as_str())),
            &self.body,
        )
    }

    pub fn hermes(&self, skill_name: &str) -> String {
        let name = self.field("name");
        let display = if name.is_empty() {
            skill_name.to_owned()
        } else {
            title(name)
        };
        let version = self.field("version");
        render(
            [
                ("name", if name.is_empty() { skill_name } else { name }),
                ("description", self.field("description")),
                (
                    "version",
                    if version.is_empty() { "1.0.0" } else { version },
                ),
                ("display_name", &display),
            ],
            &self.body,
        )
    }

    pub fn canonical(&self, name: &str, description: &str) -> String {
        render([("name", name), ("description", description)], &self.body)
    }
}

pub fn yaml_titles(name: &str) -> (String, String) {
    let display = if name.is_empty() {
        "Skill".to_owned()
    } else {
        title(name)
    };
    let prompt = if name.is_empty() { "skill" } else { name }.replace('"', "\\\"");
    (display, format!("Use the {prompt} skill when needed."))
}

pub fn openai_yaml(name: &str, description: &str) -> String {
    let (display, prompt) = yaml_titles(name);
    let short = utf16_prefix(description, 120).replace('"', "\\\"");
    format!("display_name: \"{display}\"\nshort_description: \"{short}\"\ndefault_prompt: \"{prompt}\"\n")
}
