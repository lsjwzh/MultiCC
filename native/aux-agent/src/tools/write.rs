use super::{resolve_host_path, ToolContext, ToolOutput};
use crate::types::ToolSpec;
use serde_json::{json, Value};

pub fn spec() -> ToolSpec {
    ToolSpec {
        name: "write",
        description: "Write UTF-8 file (mkdir -p).",
        parameters: json!({
            "type": "object",
            "properties": {
                "path": {"type": "string"},
                "content": {"type": "string"}
            },
            "required": ["path", "content"]
        }),
    }
}

pub async fn run(ctx: &ToolContext, args: &Value) -> ToolOutput {
    let raw = args["path"].as_str().unwrap_or("").trim();
    if raw.is_empty() {
        return ToolOutput::err("write requires `path`", "write missing path");
    }
    let Some(content) = args["content"].as_str() else {
        return ToolOutput::err("write requires string `content`", "write missing content");
    };
    let path = resolve_host_path(&ctx.cwd, raw);
    let content_owned = content.to_string();
    let raw_label = raw.to_string();

    tokio::task::spawn_blocking(move || {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                if let Err(e) = std::fs::create_dir_all(parent) {
                    return ToolOutput::err(
                        format!("create parent `{}` failed: {e}", parent.display()),
                        format!("write mkdir err {raw_label}"),
                    );
                }
            }
        }
        let bytes = content_owned.len();
        let lines = content_owned.lines().count();
        match std::fs::write(&path, &content_owned) {
            Ok(()) => ToolOutput::ok(
                format!("Wrote {} ({bytes} bytes, {lines} lines)", path.display()),
                format!("write {raw_label} ({bytes}B, {lines}L)"),
            ),
            Err(e) => ToolOutput::err(
                format!("write `{}` failed: {e}", path.display()),
                format!("write err {raw_label}"),
            ),
        }
    })
    .await
    .unwrap_or_else(|e| ToolOutput::err(format!("write task failed: {e}"), "write panic"))
}
