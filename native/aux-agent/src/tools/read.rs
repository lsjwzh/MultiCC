use super::{redact_secrets, resolve_host_path, ToolContext, ToolOutput};
use crate::types::ToolSpec;
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    fs::File,
    io::{BufRead, BufReader, Read},
};

const MAX_SCAN_FILE_BYTES: u64 = 64 * 1024 * 1024;

pub fn spec() -> ToolSpec {
    ToolSpec {
        name: "read",
        description: "Read file lines (1-based; negative offset tails end) or list dir.",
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

fn should_redact_file(ctx: &ToolContext, path: &std::path::Path) -> bool {
    if ctx.redact_outputs {
        return true;
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    name == ".env"
        || name.starts_with(".env.")
        || name == "providers.json"
        || name.contains("credential")
}

pub async fn run(ctx: &ToolContext, args: &Value) -> ToolOutput {
    let raw = args["path"].as_str().unwrap_or("").trim();
    if raw.is_empty() {
        return ToolOutput::err("read requires `path`", "read missing path");
    }
    let path = resolve_host_path(&ctx.cwd, raw);
    let raw_offset = args["offset"].as_i64().unwrap_or(1);
    let limit = args["limit"]
        .as_u64()
        .map(|n| n as usize)
        .unwrap_or(ctx.max_read_lines)
        .clamp(1, 1000);
    let dir_page_limit = args["limit"]
        .as_u64()
        .map(|n| (n as usize).clamp(1, 500))
        .unwrap_or(200);
    let max_bytes = ctx.max_read_bytes;
    let raw_label = raw.to_string();
    let redact = should_redact_file(ctx, &path);
    let extra_redactions = ctx.redactions.clone();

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
            let start = (raw_offset.max(1) as usize).saturating_sub(1);
            if total == 0 {
                return ToolOutput::ok("(empty dir)".into(), format!("list {raw_label} (0 entries)"));
            }
            if start >= total {
                return ToolOutput::err(
                    format!("offset {} exceeds directory entry count ({total})", start + 1),
                    format!("list {raw_label} oob"),
                );
            }
            let shown: Vec<String> = entries
                .into_iter()
                .skip(start)
                .take(dir_page_limit)
                .collect();
            let end_entry = start + shown.len();
            let mut out = shown.join("\n");
            if end_entry < total {
                out.push_str(&format!(
                    "\n... [entries {}-{end_entry}/{total}; next offset={}]",
                    start + 1,
                    end_entry + 1
                ));
            }
            return ToolOutput::ok(out, format!("list {raw_label} ({total} entries)"));
        }

        if !meta.is_file() {
            return ToolOutput::err(
                format!(
                    "Special non-regular file `{}` cannot be read directly.",
                    path.display()
                ),
                format!("read special {raw_label}"),
            );
        }

        if meta.len() > MAX_SCAN_FILE_BYTES {
            return ToolOutput::err(
                format!(
                    "File `{}` is too large ({} MB > 64 MB); use `diagnose` (`log_tail`) or `bash` (`tail`/`rg`).",
                    path.display(),
                    meta.len() / (1024 * 1024)
                ),
                format!("read oversized {raw_label}"),
            );
        }

        let mut probe_file = match File::open(&path) {
            Ok(f) => f,
            Err(e) => {
                return ToolOutput::err(
                    format!("read `{}` failed: {e}", path.display()),
                    format!("read err {raw_label}"),
                );
            }
        };
        let mut head = [0u8; 4096];
        let n_head = probe_file.read(&mut head).unwrap_or(0);
        if head[..n_head].contains(&0) {
            return ToolOutput::err(
                format!(
                    "Binary file `{}` ({} bytes); use bash if inspection is needed.",
                    path.display(),
                    meta.len()
                ),
                format!("read binary {raw_label} ({}B)", meta.len()),
            );
        }
        drop(probe_file);

        let file = match File::open(&path) {
            Ok(f) => f,
            Err(e) => {
                return ToolOutput::err(
                    format!("read `{}` failed: {e}", path.display()),
                    format!("read err {raw_label}"),
                );
            }
        };
        let mut reader = BufReader::new(file);
        let mut buf = Vec::new();
        let mut total_lines = 0usize;

        let (offset, selected_lines): (usize, Vec<String>) = if raw_offset < 0 {
            let want = (raw_offset.unsigned_abs() as usize).min(limit).max(1);
            let mut ring: VecDeque<String> = VecDeque::with_capacity(want);
            loop {
                buf.clear();
                match reader.read_until(b'\n', &mut buf) {
                    Ok(0) => break,
                    Ok(_) => {
                        total_lines += 1;
                        let mut s = String::from_utf8_lossy(&buf).into_owned();
                        while s.ends_with('\n') || s.ends_with('\r') {
                            s.pop();
                        }
                        if ring.len() == want {
                            ring.pop_front();
                        }
                        ring.push_back(s);
                    }
                    Err(e) => {
                        return ToolOutput::err(
                            format!("read `{}` failed: {e}", path.display()),
                            format!("read err {raw_label}"),
                        );
                    }
                }
            }
            if total_lines == 0 {
                return ToolOutput::ok("(empty file)".into(), format!("read {raw_label} (empty)"));
            }
            let start_line = total_lines.saturating_sub(ring.len()) + 1;
            (start_line, ring.into_iter().collect())
        } else {
            let start_line = raw_offset.max(1) as usize;
            let mut picked = Vec::new();
            loop {
                buf.clear();
                match reader.read_until(b'\n', &mut buf) {
                    Ok(0) => break,
                    Ok(_) => {
                        total_lines += 1;
                        if total_lines >= start_line && picked.len() < limit {
                            let mut s = String::from_utf8_lossy(&buf).into_owned();
                            while s.ends_with('\n') || s.ends_with('\r') {
                                s.pop();
                            }
                            picked.push(s);
                        }
                    }
                    Err(e) => {
                        return ToolOutput::err(
                            format!("read `{}` failed: {e}", path.display()),
                            format!("read err {raw_label}"),
                        );
                    }
                }
            }
            if total_lines == 0 {
                return ToolOutput::ok("(empty file)".into(), format!("read {raw_label} (empty)"));
            }
            if start_line > total_lines {
                return ToolOutput::err(
                    format!("offset {start_line} exceeds file length ({total_lines} lines)"),
                    format!("read {raw_label} oob"),
                );
            }
            (start_line, picked)
        };

        let end_idx = offset + selected_lines.len() - 1;
        let mut out = String::new();
        let mut last_line = offset;
        let mut truncated_bytes = false;
        for (idx, line) in selected_lines.iter().enumerate() {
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
        if redact {
            out = redact_secrets(&out, &extra_redactions);
        }
        let summary = format!("read {raw_label} L{offset}-{last_line}/{total_lines}");
        ToolOutput::ok(out, summary)
    })
    .await
    .unwrap_or_else(|e| ToolOutput::err(format!("read task failed: {e}"), "read panic"))
}
