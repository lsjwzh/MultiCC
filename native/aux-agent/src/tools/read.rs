use super::{resolve_host_path, ToolContext, ToolOutput};
use crate::types::ToolSpec;
use serde_json::{json, Value};

pub fn spec() -> ToolSpec {
    ToolSpec {
        name: "read",
        description: "Read file lines (1-based) or list dir.",
        parameters: json!({
            "type": "object",
            "properties": {
                "path": {"type": "string"},
                "offset": {"type": "integer"},
                "limit": {"type": "integer"}
            },
            "required": ["path"]
        }),
    }
}

pub async fn run(ctx: &ToolContext, args: &Value) -> ToolOutput {
    let raw = args["path"].as_str().unwrap_or("").trim();
    if raw.is_empty() {
        return ToolOutput::err("read requires `path`", "read missing path");
    }
    let path = resolve_host_path(&ctx.cwd, raw);
    let offset = args["offset"].as_u64().unwrap_or(1).max(1) as usize;
    let limit = args["limit"]
        .as_u64()
        .map(|n| n as usize)
        .unwrap_or(ctx.max_read_lines)
        .clamp(1, 1000);
    let max_bytes = ctx.max_read_bytes;
    let raw_label = raw.to_string();

    tokio::task::spawn_blocking(move || {
        let meta = match std::fs::metadata(&path) {
            Ok(m) => m,
            Err(e) => {
                return ToolOutput::err(
                    format!("read `{}` failed: {e}", path.display()),
                    format!("read err {raw_label}"),
                );
            }
        };
        if meta.is_dir() {
            let mut entries = Vec::new();
            match std::fs::read_dir(&path) {
                Ok(rd) => {
                    for entry in rd.flatten() {
                        let name = entry.file_name().to_string_lossy().to_string();
                        let suffix = entry
                            .file_type()
                            .map(|t| if t.is_dir() { "/" } else { "" })
                            .unwrap_or("");
                        entries.push(format!("{name}{suffix}"));
                    }
                }
                Err(e) => {
                    return ToolOutput::err(
                        format!("list `{}` failed: {e}", path.display()),
                        format!("list err {raw_label}"),
                    );
                }
            }
            entries.sort();
            let total = entries.len();
            let shown: Vec<String> = entries.into_iter().take(200).collect();
            let mut out = shown.join("\n");
            if total > shown.len() {
                out.push_str(&format!("\n... ({total} entries total)"));
            }
            return ToolOutput::ok(out, format!("list {raw_label} ({total} entries)"));
        }

        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) => {
                return ToolOutput::err(
                    format!("read `{}` failed: {e}", path.display()),
                    format!("read err {raw_label}"),
                );
            }
        };
        if bytes.iter().take(4096).any(|b| *b == 0) {
            return ToolOutput::err(
                format!(
                    "Binary file `{}` ({} bytes); use bash if inspection is needed.",
                    path.display(),
                    bytes.len()
                ),
                format!("read binary {raw_label} ({}B)", bytes.len()),
            );
        }
        let text = String::from_utf8_lossy(&bytes);
        let lines: Vec<&str> = text.lines().collect();
        let total_lines = lines.len();
        if total_lines == 0 {
            return ToolOutput::ok("(empty file)".into(), format!("read {raw_label} (empty)"));
        }
        if offset > total_lines {
            return ToolOutput::err(
                format!("offset {offset} exceeds file length ({total_lines} lines)"),
                format!("read {raw_label} oob"),
            );
        }
        let start_idx = offset - 1;
        let end_idx = (start_idx + limit).min(total_lines);
        let mut out = String::new();
        let mut last_line = offset;
        let mut truncated_bytes = false;
        for (idx, line) in lines[start_idx..end_idx].iter().enumerate() {
            let line_no = offset + idx;
            let row = format!("{line_no}: {line}\n");
            if !out.is_empty() && out.len() + row.len() > max_bytes {
                truncated_bytes = true;
                break;
            }
            if row.len() > max_bytes {
                let mut cut = max_bytes.min(row.len());
                while cut > 0 && !row.is_char_boundary(cut) {
                    cut -= 1;
                }
                out.push_str(&row[..cut]);
                out.push_str("...[line truncated]\n");
                last_line = line_no;
                truncated_bytes = true;
                break;
            }
            out.push_str(&row);
            last_line = line_no;
        }
        if truncated_bytes || end_idx < total_lines {
            let next_offset = last_line + 1;
            out.push_str(&format!(
                "[lines {offset}-{last_line}/{total_lines}; next offset={next_offset}]"
            ));
        }
        let summary = format!("read {raw_label} L{offset}-{last_line}/{total_lines}");
        ToolOutput::ok(out, summary)
    })
    .await
    .unwrap_or_else(|e| ToolOutput::err(format!("read task failed: {e}"), "read panic"))
}
