use super::{resolve_host_path, ToolContext, ToolOutput};
use crate::types::ToolSpec;
use serde_json::{json, Value};

pub fn spec() -> ToolSpec {
    ToolSpec {
        name: "edit",
        description: "Exact text replace in file.",
        parameters: json!({
            "type": "object",
            "properties": {
                "path": {"type": "string"},
                "old_text": {"type": "string"},
                "new_text": {"type": "string"},
                "replace_all": {"type": "boolean"}
            },
            "required": ["path", "old_text", "new_text"]
        }),
    }
}

pub async fn run(ctx: &ToolContext, args: &Value) -> ToolOutput {
    let raw = args["path"].as_str().unwrap_or("").trim();
    if raw.is_empty() {
        return ToolOutput::err("edit requires `path`", "edit missing path");
    }
    let Some(old_text) = args["old_text"].as_str() else {
        return ToolOutput::err("edit requires string `old_text`", "edit missing old_text");
    };
    if old_text.is_empty() {
        return ToolOutput::err("`old_text` must be non-empty", "edit empty old_text");
    }
    let Some(new_text) = args["new_text"].as_str() else {
        return ToolOutput::err("edit requires string `new_text`", "edit missing new_text");
    };
    let replace_all = args["replace_all"].as_bool().unwrap_or(false);
    let path = resolve_host_path(&ctx.cwd, raw);
    let old_owned = old_text.to_string();
    let new_owned = new_text.to_string();
    let raw_label = raw.to_string();

    tokio::task::spawn_blocking(move || {
        apply_exact_edit(&path, &raw_label, &old_owned, &new_owned, replace_all)
    })
    .await
    .unwrap_or_else(|e| ToolOutput::err(format!("edit task failed: {e}"), "edit panic"))
}

pub(crate) fn apply_exact_edit(
    path: &std::path::Path,
    raw_label: &str,
    old_text: &str,
    new_text: &str,
    replace_all: bool,
) -> ToolOutput {
    let original = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => {
            return ToolOutput::err(
                format!("edit read `{}` failed: {e}", path.display()),
                format!("edit read err {raw_label}"),
            );
        }
    };
    let (needle, replacement) = if original.contains(old_text) {
        (old_text.to_string(), new_text.to_string())
    } else if original.contains("\r\n") && !old_text.contains("\r\n") && old_text.contains('\n') {
        let crlf_old = old_text.replace('\n', "\r\n");
        let crlf_new = new_text.replace("\r\n", "\n").replace('\n', "\r\n");
        (crlf_old, crlf_new)
    } else {
        (old_text.to_string(), new_text.to_string())
    };

    let count = original.matches(&needle).count();
    if count == 0 {
        return ToolOutput::err(
            format!(
                "`old_text` not found in `{}`; read the file first.",
                path.display()
            ),
            format!("edit miss {raw_label}"),
        );
    }
    if count > 1 && !replace_all {
        return ToolOutput::err(
            format!(
                "`old_text` matched {count} times in `{}`; add surrounding context or set replace_all=true.",
                path.display()
            ),
            format!("edit ambiguous {raw_label} ({count} matches)"),
        );
    }
    let updated = if replace_all {
        original.replace(&needle, &replacement)
    } else {
        original.replacen(&needle, &replacement, 1)
    };
    let replaced = if replace_all { count } else { 1 };
    match std::fs::write(path, &updated) {
        Ok(()) => ToolOutput::ok(
            format!(
                "Edited {} ({replaced} replacement(s), {} bytes)",
                path.display(),
                updated.len()
            ),
            format!("edit {raw_label} ({replaced}x)"),
        ),
        Err(e) => ToolOutput::err(
            format!("edit write `{}` failed: {e}", path.display()),
            format!("edit write err {raw_label}"),
        ),
    }
}
