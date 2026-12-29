use super::{redact_secrets, resolve_host_path, truncate_head_tail, ToolContext, ToolOutput};
use crate::types::ToolSpec;
use serde_json::{json, Value};
use std::{collections::VecDeque, process::Stdio, time::Duration};
use tokio::io::{AsyncRead, AsyncReadExt};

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

/// RAII guard that kills the entire spawned Unix process group (`-pgid`) on
/// timeout, early error, or async cancellation drop so no grandchild leaks.
struct ProcessGroupGuard {
    #[cfg(unix)]
    pgid: Option<u32>,
}

impl ProcessGroupGuard {
    #[cfg(unix)]
    fn new(pid: Option<u32>) -> Self {
        Self { pgid: pid }
    }
    #[cfg(not(unix))]
    fn new(_pid: Option<u32>) -> Self {
        Self {}
    }

    fn disarm(&mut self) {
        #[cfg(unix)]
        {
            self.pgid = None;
        }
    }

    fn kill_now(&mut self) {
        #[cfg(unix)]
        if let Some(raw_pid) = self.pgid.take() {
            unsafe {
                libc::kill(-(raw_pid as libc::pid_t), libc::SIGKILL);
            }
        }
    }
}

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        self.kill_now();
    }
}

/// Drains `reader` all the way to EOF without early close (preventing SIGPIPE
/// in verbose commands) while keeping only bounded head + rolling tail bytes.
async fn drain_bounded<R: AsyncRead + Unpin>(
    mut reader: R,
    head_cap: usize,
    tail_cap: usize,
) -> Vec<u8> {
    let mut head = Vec::with_capacity(head_cap.min(8192));
    let mut tail: VecDeque<u8> = VecDeque::with_capacity(tail_cap.min(16384));
    let mut omitted = 0usize;
    let mut chunk = [0u8; 4096];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                for &b in &chunk[..n] {
                    if head.len() < head_cap {
                        head.push(b);
                    } else if tail_cap == 0 {
                        omitted += 1;
                    } else {
                        if tail.len() == tail_cap {
                            tail.pop_front();
                            omitted += 1;
                        }
                        tail.push_back(b);
                    }
                }
            }
        }
    }
    if omitted > 0 {
        let marker = format!("\n... [{omitted} bytes omitted from stream] ...\n");
        head.extend_from_slice(marker.as_bytes());
    }
    head.extend(tail);
    head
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

    let policy_decision = multicc_core::session_policy::evaluate_command(command);
    multicc_core::session_policy::record_decision_from_env(
        "aux_agent_bash",
        command,
        &policy_decision,
        ctx.data_root.as_deref(),
        ctx.session_id.as_deref(),
        Some("builtin"),
    );
    let effective_command: std::borrow::Cow<'_, str> = match policy_decision {
        multicc_core::session_policy::PolicyDecision::Allow => std::borrow::Cow::Borrowed(command),
        multicc_core::session_policy::PolicyDecision::Rewrite {
            command: rewritten, ..
        } => std::borrow::Cow::Owned(rewritten),
        multicc_core::session_policy::PolicyDecision::Deny { reason, .. } => {
            return ToolOutput::err(reason, format!("bash blocked `{short_cmd}`"));
        }
    };

    #[cfg(unix)]
    let mut cmd = {
        let shell = if std::path::Path::new("/bin/bash").is_file() {
            "/bin/bash"
        } else {
            "/bin/sh"
        };
        let mut c = if multicc_core::session_policy::should_sandbox_leaf_command(
            effective_command.as_ref(),
        ) {
            let mut sb = tokio::process::Command::new("/usr/bin/sandbox-exec");
            sb.args([
                "-p",
                multicc_core::session_policy::SEATBELT_PROFILE,
                shell,
                "-c",
                effective_command.as_ref(),
            ]);
            sb
        } else {
            let mut sh = tokio::process::Command::new(shell);
            sh.arg("-c").arg(effective_command.as_ref());
            sh
        };
        c.process_group(0);
        c
    };
    #[cfg(windows)]
    let mut cmd = {
        use std::os::windows::process::CommandExt;
        let mut c = tokio::process::Command::new("cmd.exe");
        c.args(["/D", "/S", "/C"]);
        c.as_std_mut()
            .raw_arg(format!("\"{}\"", effective_command.as_ref()));
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        c
    };

    super::remove_provider_env(cmd.as_std_mut());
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

    let mut pg_guard = ProcessGroupGuard::new(child.id());
    let head_cap = (ctx.max_bash_bytes / 2).max(2048);
    let tail_cap = ctx.max_bash_bytes.max(4096);
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let mut read_out = tokio::spawn(async move {
        match stdout {
            Some(s) => drain_bounded(s, head_cap, tail_cap).await,
            None => Vec::new(),
        }
    });
    let mut read_err = tokio::spawn(async move {
        match stderr {
            Some(s) => drain_bounded(s, head_cap, tail_cap).await,
            None => Vec::new(),
        }
    });

    let wait_res = tokio::time::timeout(Duration::from_millis(timeout_ms), child.wait()).await;
    let (timed_out, status_code) = match wait_res {
        Ok(Ok(status)) => {
            pg_guard.disarm();
            (false, status.code().unwrap_or(-1))
        }
        Ok(Err(e)) => {
            pg_guard.kill_now();
            read_out.abort();
            read_err.abort();
            return ToolOutput::err(
                format!("wait `{short_cmd}` failed: {e}"),
                format!("bash wait err `{short_cmd}`"),
            );
        }
        Err(_) => {
            pg_guard.kill_now();
            let _ = child.kill().await;
            let _ = child.wait().await;
            (true, -1)
        }
    };

    // Never hang indefinitely if a backgrounded descendant inherited stdout/stderr.
    let out_bytes = match tokio::time::timeout(Duration::from_millis(300), &mut read_out).await {
        Ok(Ok(buf)) => buf,
        _ => {
            read_out.abort();
            Vec::new()
        }
    };
    let err_bytes = match tokio::time::timeout(Duration::from_millis(300), &mut read_err).await {
        Ok(Ok(buf)) => buf,
        _ => {
            read_err.abort();
            Vec::new()
        }
    };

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
    let (mut clipped, _) = truncate_head_tail(combined.trim_end(), ctx.max_bash_bytes);
    if ctx.redact_outputs {
        clipped = redact_secrets(&clipped, &ctx.redactions);
    }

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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn test_ctx() -> ToolContext {
        ToolContext::new(std::env::temp_dir(), 10_000)
    }

    #[tokio::test]
    async fn bash_denies_osascript_before_spawning_shell() {
        let out = run(&test_ctx(), &json!({"command": "osascript -e 'return 1'"})).await;
        assert!(out.is_error, "expected deny, got: {}", out.content);
        assert!(
            out.content.contains("desktop guard") && out.content.contains("osascript"),
            "unexpected output: {}",
            out.content
        );
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn bash_seatbelt_is_opt_in_and_preserves_normal_commands() {
        let out = run(&test_ctx(), &json!({"command": "echo hello"})).await;
        assert!(
            !out.is_error,
            "normal command should succeed: {}",
            out.content
        );
        assert!(out.content.contains("hello"));
        // Seatbelt defaults to off unless MULTICC_SESSION_SANDBOX=1 so setuid
        // commands like /bin/ps and nested sandboxes are not broken.
        if std::env::var(multicc_core::session_policy::SANDBOX_ENV).is_err() {
            assert!(!multicc_core::session_policy::should_sandbox_leaf_command(
                "echo hi"
            ));
        }
    }
}
