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
        let original = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) => {
                return ToolOutput::err(
                    format!("edit read `{}` failed: {e}", path.display()),
                    format!("edit read err {raw_label}"),
                );
            }
        };
        let count = original.matches(&old_owned).count();
        if count == 0 {
            return ToolOutput::err(
                format!("`old_text` not found in `{}`; read the file first.", path.display()),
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
            original.replace(&old_owned, &new_owned)
        } else {
            original.replacen(&old_owned, &new_owned, 1)
        };
        let replaced = if replace_all { count } else { 1 };
        match std::fs::write(&path, &updated) {
            Ok(()) => ToolOutput::ok(
                format!("Edited {} ({replaced} replacement(s), {} bytes)", path.display(), updated.len()),
                format!("edit {raw_label} ({replaced}x)"),
            ),
            Err(e) => ToolOutput::err(
                format!("edit write `{}` failed: {e}", path.display()),
                format!("edit write err {raw_label}"),
            ),
        }
    })
    .await
    .unwrap_or_else(|e| ToolOutput::err(format!("edit task failed: {e}"), "edit panic"))
}
