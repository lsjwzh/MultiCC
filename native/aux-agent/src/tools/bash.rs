use super::{resolve_host_path, truncate_head_tail, ToolContext, ToolOutput};
use crate::types::ToolSpec;
use serde_json::{json, Value};
use std::{process::Stdio, time::Duration};
use tokio::io::AsyncReadExt;

pub fn spec() -> ToolSpec {
    ToolSpec {
        name: "bash",
        description: "Run host shell command.",
        parameters: json!({
            "type": "object",
            "properties": {
                "command": {"type": "string"},
                "cwd": {"type": "string"},
                "timeout_ms": {"type": "integer"}
            },
            "required": ["command"]
        }),
    }
}

pub async fn run(ctx: &ToolContext, args: &Value) -> ToolOutput {
    let command = args["command"].as_str().unwrap_or("").trim();
    if command.is_empty() {
        return ToolOutput::err("bash requires `command`", "bash missing command");
    }
    let cwd = args["cwd"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| resolve_host_path(&ctx.cwd, s))
        .unwrap_or_else(|| ctx.cwd.clone());
    let timeout_ms = args["timeout_ms"]
        .as_u64()
        .filter(|n| *n > 0)
        .unwrap_or(ctx.command_timeout_ms)
        .clamp(500, 120_000);

    let short_cmd: String = command.chars().take(60).collect();

    #[cfg(unix)]
    let mut cmd = {
        let mut c = tokio::process::Command::new("/bin/sh");
        c.arg("-c").arg(command);
        c.process_group(0);
        c
    };
    #[cfg(windows)]
    let mut cmd = {
        let mut c = tokio::process::Command::new("cmd");
        c.arg("/C").arg(command);
        c
    };

    cmd.current_dir(&cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return ToolOutput::err(
                format!("spawn `{short_cmd}` failed in `{}`: {e}", cwd.display()),
                format!("bash spawn err `{short_cmd}`"),
            );
        }
    };

    let pid = child.id();
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();

    let read_out = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(ref mut s) = stdout {
            let _ = s.take(512 * 1024).read_to_end(&mut buf).await;
        }
        buf
    });
    let read_err = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(ref mut s) = stderr {
            let _ = s.take(512 * 1024).read_to_end(&mut buf).await;
        }
        buf
    });

    let wait_res = tokio::time::timeout(Duration::from_millis(timeout_ms), child.wait()).await;
    let (timed_out, status_code) = match wait_res {
        Ok(Ok(status)) => (false, status.code().unwrap_or(-1)),
        Ok(Err(e)) => {
            return ToolOutput::err(
                format!("wait `{short_cmd}` failed: {e}"),
                format!("bash wait err `{short_cmd}`"),
            );
        }
        Err(_) => {
            #[cfg(unix)]
            if let Some(raw_pid) = pid {
                unsafe {
                    libc::kill(-(raw_pid as libc::pid_t), libc::SIGKILL);
                }
            }
            let _ = child.kill().await;
            let _ = child.wait().await;
            (true, -1)
        }
    };

    let out_bytes = read_out.await.unwrap_or_default();
    let err_bytes = read_err.await.unwrap_or_default();
    let out_text = String::from_utf8_lossy(&out_bytes);
    let err_text = String::from_utf8_lossy(&err_bytes);

    let mut combined = String::new();
    if !out_text.is_empty() {
        combined.push_str(&out_text);
    }
    if !err_text.is_empty() {
        if !combined.is_empty() && !combined.ends_with('\n') {
            combined.push('\n');
        }
        combined.push_str("[stderr]\n");
        combined.push_str(&err_text);
    }
    let (clipped, _) = truncate_head_tail(combined.trim_end(), ctx.max_bash_bytes);

    if timed_out {
        let msg = if clipped.is_empty() {
            format!("Command timed out after {timeout_ms}ms")
        } else {
            format!("Command timed out after {timeout_ms}ms\n{clipped}")
        };
        return ToolOutput::err(msg, format!("bash timeout `{short_cmd}`"));
    }

    let body = if clipped.is_empty() {
        format!("exit={status_code}")
    } else {
        format!("exit={status_code}\n{clipped}")
    };
    let summary = format!("bash `{short_cmd}` exit={status_code} ({}B)", body.len());
    if status_code == 0 {
        ToolOutput::ok(body, summary)
    } else {
        ToolOutput::err(body, summary)
    }
}
