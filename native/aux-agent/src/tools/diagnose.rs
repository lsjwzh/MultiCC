//! MultiCC & host diagnostic tool (`diagnose`) and scoped repair tool (`autofix`).
use super::{
    edit::apply_exact_edit, redact_secrets, resolve_host_path, truncate_head_tail, ToolContext,
    ToolOutput,
};
use crate::types::ToolSpec;
use multicc_core::{
    chat_history_file, provider_catalog, provider_catalog_snapshot, provider_store,
    public_safety::sanitize_public_text,
};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    fs::{self, File},
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

pub fn spec() -> ToolSpec {
    ToolSpec {
        name: "diagnose",
        description: "Inspect host/MultiCC diagnostics. action: host_env|path_check|session_inspect|provider_check|log_tail|safe_cmd.",
        parameters: json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["host_env", "path_check", "session_inspect", "provider_check", "log_tail", "safe_cmd"]
                },
                "target": {"type": "string"},
                "cmd": {"type": "array", "items": {"type": "string"}},
                "grep": {"type": "string"},
                "lines": {"type": "integer"}
            },
            "required": ["action"]
        }),
    }
}

pub fn autofix_spec() -> ToolSpec {
    ToolSpec {
        name: "autofix",
        description: "Scoped safe session/repo repair. action: edit_file|remove_stale_git_lock|git_abort|kill_orphan_process.",
        parameters: json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["edit_file", "remove_stale_git_lock", "git_abort", "kill_orphan_process"]
                },
                "path": {"type": "string"},
                "old_text": {"type": "string"},
                "new_text": {"type": "string"},
                "replace_all": {"type": "boolean"},
                "operation": {"type": "string", "enum": ["rebase", "merge", "cherry-pick", "worktree-prune"]},
                "pid": {"type": "integer"}
            },
            "required": ["action"]
        }),
    }
}

fn find_in_path(binary: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(binary);
        if candidate.is_file() {
            return Some(candidate);
        }
        if cfg!(windows) {
            let exe = dir.join(format!("{binary}.exe"));
            if exe.is_file() {
                return Some(exe);
            }
        }
    }
    None
}

pub fn detect_package_manager() -> &'static str {
    for (bin, name) in [
        ("brew", "brew"),
        ("apt-get", "apt"),
        ("dnf", "dnf"),
        ("apk", "apk"),
        ("pacman", "pacman"),
        ("winget", "winget"),
    ] {
        if find_in_path(bin).is_some() {
            return name;
        }
    }
    "unknown"
}

pub fn probe_host_privileges() -> Value {
    #[cfg(unix)]
    {
        let uid = unsafe { libc::geteuid() };
        let is_root = uid == 0;
        let user = std::env::var("USER")
            .or_else(|_| std::env::var("LOGNAME"))
            .unwrap_or_default();
        let passwordless_sudo = if is_root {
            true
        } else if find_in_path("sudo").is_some() {
            let mut command = std::process::Command::new("sudo");
            super::remove_provider_env(&mut command);
            command
                .args(["-n", "true"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        } else {
            false
        };
        json!({
            "uid": uid,
            "user": user,
            "isRoot": is_root,
            "passwordlessSudo": passwordless_sudo,
            "packageManager": detect_package_manager(),
        })
    }
    #[cfg(not(unix))]
    {
        let user = std::env::var("USERNAME").unwrap_or_default();
        json!({
            "user": user,
            "isRoot": false,
            "passwordlessSudo": false,
            "packageManager": detect_package_manager(),
        })
    }
}

fn resolve_sys_prog(prog: &str) -> String {
    if prog == "lsof" && find_in_path("lsof").is_none() && Path::new("/usr/sbin/lsof").is_file() {
        return "/usr/sbin/lsof".to_string();
    }
    prog.to_string()
}

fn quick_cmd_stdout(prog: &str, args: &[&str], cwd: Option<&Path>) -> Option<String> {
    let resolved = resolve_sys_prog(prog);
    let mut cmd = std::process::Command::new(resolved);
    super::remove_provider_env(&mut cmd);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(dir) = cwd {
        if dir.is_dir() {
            cmd.current_dir(dir);
        }
    }
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!s.is_empty()).then_some(s)
}

fn inspect_host_env(ctx: &ToolContext) -> Value {
    let mut binaries = serde_json::Map::new();
    for name in [
        "git",
        "claude",
        "codex",
        "opencode",
        "pi",
        "agy",
        "zcode",
        "qoderclicn",
        "kimi",
        "dsh",
        "grok",
        "node",
        "npm",
        "python3",
        "cargo",
        "tailscale",
    ] {
        binaries.insert(name.to_string(), json!(find_in_path(name).is_some()));
    }
    let git_version = quick_cmd_stdout("git", &["--version"], None);
    let git_user = quick_cmd_stdout("git", &["config", "--get", "user.name"], Some(&ctx.cwd));
    let git_email = quick_cmd_stdout("git", &["config", "--get", "user.email"], Some(&ctx.cwd));

    let mut multicc = json!({"dataRootConfigured": ctx.data_root.is_some()});
    if let Some(ref root) = ctx.data_root {
        let aux_cfg = multicc_cli_relay::aux_transport::status_summary(root);
        let sessions_count = provider_store::read(&root.join("sessions.json"))
            .ok()
            .flatten()
            .and_then(|v| v.as_array().map(|a| a.len()))
            .unwrap_or(0);
        let providers_count = provider_store::read(&root.join("providers.json"))
            .ok()
            .flatten()
            .and_then(|v| v.as_array().map(|a| a.len()))
            .unwrap_or(0);
        let server_log_exists = root.join("logs").join("server.log").is_file()
            || ctx.cwd.join("logs").join("server.log").is_file();
        let home = ctx.home_dir.clone().unwrap_or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
                .map(PathBuf::from)
                .unwrap_or_default()
        });
        let cdpd_port_file = home.join(".multicc").join("cdpd").join("active-port");
        multicc = json!({
            "dataRootExists": root.is_dir(),
            "aux": aux_cfg,
            "sessionsCount": sessions_count,
            "providersCount": providers_count,
            "serverLogPresent": server_log_exists,
            "cdpdActivePortPresent": cdpd_port_file.is_file(),
        });
    }

    json!({
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "cwd": ctx.cwd.display().to_string(),
        "account": probe_host_privileges(),
        "binaries": binaries,
        "git": {
            "version": git_version,
            "hasUserName": git_user.is_some(),
            "hasUserEmail": git_email.is_some(),
        },
        "multicc": multicc,
    })
}

fn inspect_path_chain(ctx: &ToolContext, raw_target: &str) -> Value {
    let target = if raw_target.trim().is_empty() {
        ctx.cwd.clone()
    } else {
        resolve_host_path(&ctx.cwd, raw_target)
    };
    let mut chain = Vec::new();
    let mut cur: Option<&Path> = Some(&target);
    let mut depth = 0usize;
    while let Some(p) = cur {
        if depth >= 8 {
            break;
        }
        depth += 1;
        match fs::metadata(p) {
            Ok(meta) => {
                #[cfg(unix)]
                let unix_info = {
                    use std::os::unix::fs::MetadataExt;
                    json!({
                        "mode": format!("{:o}", meta.mode() & 0o7777),
                        "uid": meta.uid(),
                    })
                };
                #[cfg(not(unix))]
                let unix_info = Value::Null;
                let dot_git = p.join(".git");
                let git_lock = if dot_git.is_dir() {
                    dot_git.join("index.lock").exists()
                } else {
                    false
                };
                chain.push(json!({
                    "path": p.display().to_string(),
                    "exists": true,
                    "isDir": meta.is_dir(),
                    "isFile": meta.is_file(),
                    "readOnly": meta.permissions().readonly(),
                    "hasDotGit": dot_git.exists(),
                    "hasGitIndexLock": git_lock,
                    "unix": unix_info,
                }));
            }
            Err(e) => {
                chain.push(json!({
                    "path": p.display().to_string(),
                    "exists": false,
                    "error": e.kind().to_string(),
                }));
            }
        }
        cur = p
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty() && *parent != p);
    }
    json!({
        "target": target.display().to_string(),
        "ancestors": chain,
    })
}

fn inspect_session(ctx: &ToolContext, raw_target: &str) -> Result<Value, String> {
    let root = ctx
        .data_root
        .as_deref()
        .ok_or("MultiCC data_root is not configured for session_inspect")?;
    let sid = if !raw_target.trim().is_empty() {
        raw_target.trim()
    } else if let Some(s) = ctx.session_id.as_deref() {
        s
    } else {
        return Err("session_inspect requires `target` session ID".into());
    };
    let sessions = provider_store::read(&root.join("sessions.json"))
        .ok()
        .flatten()
        .unwrap_or_default();
    let record = sessions
        .as_array()
        .and_then(|arr| arr.iter().find(|r| r["id"].as_str() == Some(sid)))
        .cloned()
        .unwrap_or(Value::Null);
    if record.is_null() {
        return Err(format!("session `{sid}` not found in sessions.json"));
    }

    let worktree = record["worktreePath"].as_str().unwrap_or_default();
    let mut workspace = json!({
        "workspaceState": record["workspaceState"],
        "worktreeConfigured": !worktree.is_empty(),
        "worktreeExists": !worktree.is_empty() && Path::new(worktree).is_dir(),
    });
    let db_path = root.join("task-shells.sqlite");
    if let Some(store) = db_path
        .to_str()
        .and_then(|p| multicc_core::task_store::TaskStore::open(p).ok())
    {
        let binding = store
            .delivery_record("workspace:binding", sid)
            .unwrap_or(Value::Null);
        let ws_id = binding["workspaceId"].as_str().unwrap_or_default();
        if !ws_id.is_empty() {
            let ws_rec = store
                .delivery_record("workspace:record", ws_id)
                .unwrap_or(Value::Null);
            let lease = store
                .delivery_record("workspace:lease", ws_id)
                .unwrap_or(Value::Null);
            workspace["workspaceId"] = json!(ws_id);
            workspace["recordedStatus"] = ws_rec["status"].clone();
            workspace["lease"] = json!({
                "present": !lease.is_null(),
                "phase": lease["phase"],
                "turnId": lease["turnId"],
            });
        }
    }

    let transcript_path = chat_history_file::transcript_path(&root.join("chat_history"), sid);
    let mut tail: VecDeque<Value> = VecDeque::with_capacity(12);
    let mut total_rows = 0usize;
    let _ = chat_history_file::visit_transcript(&transcript_path, |row| {
        total_rows += 1;
        let v = multicc_core::js::to_serde(&row);
        let text_preview: String = v["text"]
            .as_str()
            .or_else(|| v["content"].as_str())
            .or_else(|| v["message"].as_str())
            .or_else(|| v["error"].as_str())
            .unwrap_or("")
            .chars()
            .take(320)
            .collect();
        let entry = json!({
            "role": v["role"],
            "type": v["type"],
            "error": v["error"],
            "apiError": v["apiError"],
            "preview": redact_secrets(&text_preview, &ctx.redactions),
        });
        if tail.len() == 12 {
            tail.pop_front();
        }
        tail.push_back(entry);
    });

    Ok(json!({
        "sessionId": sid,
        "session": {
            "cli": record["cli"],
            "kind": record["kind"],
            "type": record["type"],
            "model": record["model"],
            "providerId": record["providerId"],
            "cwd": record["cwd"],
            "worktreePath": record["worktreePath"],
            "active": record["active"],
            "lastError": record["lastError"],
        },
        "workspace": workspace,
        "transcript": {
            "exists": transcript_path.is_file(),
            "totalEntries": total_rows,
            "recentEntries": Vec::from(tail),
        }
    }))
}

fn inspect_providers(ctx: &ToolContext, raw_target: &str) -> Result<Value, String> {
    let root = ctx
        .data_root
        .as_deref()
        .ok_or("MultiCC data_root is not configured for provider_check")?;
    let home = ctx.home_dir.clone().unwrap_or_else(|| {
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .or_else(|| std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()))
            .map(PathBuf::from)
            .unwrap_or_default()
    });
    let filter_id = raw_target.trim();
    let rows = provider_catalog::list(root, &home, "")
        .map_err(|()| "failed to read provider catalog".to_string())?;
    let mut items = Vec::new();
    for row in &rows {
        let id = row["id"].as_str().unwrap_or("");
        if !filter_id.is_empty() && id != filter_id {
            continue;
        }
        let summary = provider_catalog_snapshot::summarize(&home, row).unwrap_or(Value::Null);
        let anthropic_ready = provider_catalog_snapshot::aux_provider(root, &home, "anthropic", id)
            .map(|p| p.wire)
            .ok();
        let openai_ready = provider_catalog_snapshot::aux_provider(root, &home, "openai", id)
            .map(|p| p.wire)
            .ok();
        items.push(json!({
            "id": id,
            "name": row["name"],
            "appType": row["appType"],
            "protocol": summary["protocol"],
            "apiFormat": summary["apiFormat"],
            "hasToken": summary["hasToken"],
            "hasBaseUrl": summary["baseUrl"].as_str().is_some_and(|s| !s.is_empty()),
            "hasEgressBinding": row.get("egressBinding").is_some_and(|v| !v.is_null()),
            "anthropicWire": anthropic_ready,
            "openaiWire": openai_ready,
        }));
        if items.len() >= 30 {
            break;
        }
    }
    Ok(json!({
        "auxConfig": multicc_cli_relay::aux_transport::status_summary(root),
        "providers": items,
    }))
}

fn tail_log(
    ctx: &ToolContext,
    raw_target: &str,
    grep: Option<&str>,
    max_lines: usize,
) -> Result<String, String> {
    let candidate = match raw_target.trim() {
        "" | "server" | "server.log" => {
            let mut found = None;
            if let Some(ref root) = ctx.data_root {
                let p = root.join("logs").join("server.log");
                if p.is_file() {
                    found = Some(p);
                }
            }
            if found.is_none() {
                let p = ctx.cwd.join("logs").join("server.log");
                if p.is_file() {
                    found = Some(p);
                }
            }
            found.ok_or("server.log not found under data_root/logs or cwd/logs")?
        }
        "aux" => {
            let root = ctx
                .data_root
                .as_deref()
                .ok_or("data_root not configured for aux log")?;
            chat_history_file::transcript_path(&root.join("chat_history"), "__aux__")
        }
        other => resolve_host_path(&ctx.cwd, other),
    };
    let meta = fs::metadata(&candidate)
        .map_err(|e| format!("open log `{}` failed: {e}", candidate.display()))?;
    if !meta.is_file() {
        return Err(format!("`{}` is not a regular file", candidate.display()));
    }
    let needle = grep
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase());
    let cap = max_lines.clamp(1, 200);
    let file = File::open(&candidate)
        .map_err(|e| format!("open `{}` failed: {e}", candidate.display()))?;
    let mut reader = BufReader::new(file);
    let mut buf = Vec::new();
    let mut ring: VecDeque<String> = VecDeque::with_capacity(cap);
    let mut line_no = 0usize;
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) => break,
            Ok(_) => {
                line_no += 1;
                let mut s = String::from_utf8_lossy(&buf).into_owned();
                while s.ends_with('\n') || s.ends_with('\r') {
                    s.pop();
                }
                if let Some(ref pat) = needle {
                    if !s.to_ascii_lowercase().contains(pat) {
                        continue;
                    }
                }
                if ring.len() == cap {
                    ring.pop_front();
                }
                let clipped: String = s.chars().take(500).collect();
                ring.push_back(format!("L{line_no}: {clipped}"));
            }
            Err(e) => return Err(format!("read `{}` failed: {e}", candidate.display())),
        }
    }
    if ring.is_empty() {
        return Ok(format!("(no matching lines in {})", candidate.display()));
    }
    let joined = Vec::from(ring).join("\n");
    let redacted = redact_secrets(&joined, &ctx.redactions);
    let (clipped, _) = truncate_head_tail(&redacted, 8 * 1024);
    Ok(clipped)
}

fn validate_safe_cmd(argv: &[String]) -> Result<(), String> {
    let Some(prog) = argv.first().map(|s| s.trim()) else {
        return Err("`cmd` requires a non-empty argv array".into());
    };
    if prog.contains('/') || prog.contains('\\') {
        return Err("`safe_cmd` program name must not contain path separators".into());
    }
    let sub = argv.get(1).map(|s| s.as_str()).unwrap_or("");
    match prog {
        "git" => match sub {
            "status" | "log" | "diff" | "branch" | "rev-parse" | "remote" | "show" => Ok(()),
            "worktree" | "stash" if argv.get(2).map(String::as_str) == Some("list") => Ok(()),
            "config"
                if matches!(
                    argv.get(2).map(String::as_str),
                    Some("--get" | "--get-all" | "--list" | "-l")
                ) =>
            {
                Ok(())
            }
            _ => Err(format!(
                "git subcommand `{sub}` is not allowlisted in read-only safe_cmd"
            )),
        },
        "ps" | "pgrep" | "lsof" | "df" | "uname" | "id" | "whoami" | "which" | "stat" | "ls" => {
            Ok(())
        }
        "tailscale" if matches!(sub, "status" | "netcheck" | "version") => Ok(()),
        other => Err(format!(
            "program `{other}` is not allowlisted in read-only safe_cmd"
        )),
    }
}

async fn run_safe_cmd(
    ctx: &ToolContext,
    argv: &[String],
    target_cwd: Option<&str>,
    grep: Option<&str>,
) -> Result<String, String> {
    validate_safe_cmd(argv)?;
    let dir = target_cwd
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| resolve_host_path(&ctx.cwd, s))
        .unwrap_or_else(|| ctx.cwd.clone());
    let resolved_prog = resolve_sys_prog(&argv[0]);
    let mut cmd = tokio::process::Command::new(&resolved_prog);
    super::remove_provider_env(cmd.as_std_mut());
    cmd.args(&argv[1..])
        .current_dir(&dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(8), cmd.output())
        .await
        .map_err(|_| format!("safe_cmd `{}` timed out after 8s", argv[0]))?
        .map_err(|e| format!("safe_cmd `{}` failed: {e}", argv[0]))?;
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    let err_s = String::from_utf8_lossy(&out.stderr);
    if !err_s.trim().is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str("[stderr]\n");
        text.push_str(&err_s);
    }
    if let Some(pat) = grep.map(str::trim).filter(|s| !s.is_empty()) {
        let lower = pat.to_ascii_lowercase();
        text = text
            .lines()
            .filter(|line| line.to_ascii_lowercase().contains(&lower))
            .collect::<Vec<_>>()
            .join("\n");
    }
    let redacted = redact_secrets(text.trim_end(), &ctx.redactions);
    let (clipped, _) = truncate_head_tail(&redacted, 6 * 1024);
    let code = out.status.code().unwrap_or(-1);
    Ok(if clipped.is_empty() {
        format!("exit={code}")
    } else {
        format!("exit={code}\n{clipped}")
    })
}

pub async fn run(ctx: &ToolContext, args: &Value) -> ToolOutput {
    let action = args["action"].as_str().unwrap_or("").trim();
    let target = args["target"].as_str().unwrap_or("").trim().to_string();
    let grep = args["grep"].as_str().map(str::to_owned);
    let lines = args["lines"].as_u64().unwrap_or(60) as usize;

    match action {
        "host_env" => {
            let ctx_c = ctx.clone();
            match tokio::task::spawn_blocking(move || inspect_host_env(&ctx_c)).await {
                Ok(v) => ToolOutput::ok(v.to_string(), "diagnose:host_env".into()),
                Err(e) => ToolOutput::err(format!("host_env failed: {e}"), "diagnose:host_env err"),
            }
        }
        "path_check" => {
            let ctx_c = ctx.clone();
            let tgt = target.clone();
            match tokio::task::spawn_blocking(move || inspect_path_chain(&ctx_c, &tgt)).await {
                Ok(v) => ToolOutput::ok(v.to_string(), format!("diagnose:path_check {target}")),
                Err(e) => {
                    ToolOutput::err(format!("path_check failed: {e}"), "diagnose:path_check err")
                }
            }
        }
        "session_inspect" => {
            let ctx_c = ctx.clone();
            let tgt = target.clone();
            match tokio::task::spawn_blocking(move || inspect_session(&ctx_c, &tgt)).await {
                Ok(Ok(v)) => {
                    ToolOutput::ok(v.to_string(), format!("diagnose:session_inspect {target}"))
                }
                Ok(Err(e)) => ToolOutput::err(e, "diagnose:session_inspect err"),
                Err(e) => ToolOutput::err(e.to_string(), "diagnose:session_inspect panic"),
            }
        }
        "provider_check" => {
            let ctx_c = ctx.clone();
            let tgt = target.clone();
            match tokio::task::spawn_blocking(move || inspect_providers(&ctx_c, &tgt)).await {
                Ok(Ok(v)) => ToolOutput::ok(v.to_string(), "diagnose:provider_check".into()),
                Ok(Err(e)) => ToolOutput::err(e, "diagnose:provider_check err"),
                Err(e) => ToolOutput::err(e.to_string(), "diagnose:provider_check panic"),
            }
        }
        "log_tail" => {
            let ctx_c = ctx.clone();
            let tgt = target.clone();
            match tokio::task::spawn_blocking(move || {
                tail_log(&ctx_c, &tgt, grep.as_deref(), lines)
            })
            .await
            {
                Ok(Ok(s)) => ToolOutput::ok(s, format!("diagnose:log_tail {target}")),
                Ok(Err(e)) => ToolOutput::err(e, "diagnose:log_tail err"),
                Err(e) => ToolOutput::err(e.to_string(), "diagnose:log_tail panic"),
            }
        }
        "safe_cmd" => {
            let argv: Vec<String> = args["cmd"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            let label = argv.join(" ");
            let short: String = label.chars().take(50).collect();
            let target_opt = (!target.is_empty()).then_some(target.as_str());
            match run_safe_cmd(ctx, &argv, target_opt, grep.as_deref()).await {
                Ok(out) => ToolOutput::ok(out, format!("diagnose:safe_cmd `{short}`")),
                Err(e) => ToolOutput::err(e, format!("diagnose:safe_cmd denied `{short}`")),
            }
        }
        other => ToolOutput::err(
            format!("unknown diagnose action `{other}`"),
            format!("diagnose unknown {other}"),
        ),
    }
}

fn canonical_or_parent(path: &Path) -> Option<PathBuf> {
    if let Ok(c) = path.canonicalize() {
        return Some(c);
    }
    let parent = path.parent()?;
    let file_name = path.file_name()?;
    Some(parent.canonicalize().ok()?.join(file_name))
}

fn validate_autofix_target(
    ctx: &ToolContext,
    raw: &str,
    allow_git_lock: bool,
) -> Result<PathBuf, String> {
    if ctx.allowed_edit_roots.is_empty() {
        return Err("autofix has no allowed_edit_roots configured for this diagnostic run".into());
    }
    let resolved = if raw.trim().is_empty() {
        ctx.cwd.clone()
    } else {
        resolve_host_path(&ctx.cwd, raw)
    };
    let canon = canonical_or_parent(&resolved)
        .ok_or_else(|| format!("target path `{}` does not exist", resolved.display()))?;

    let mut inside_allowed = false;
    for root in &ctx.allowed_edit_roots {
        if let Ok(canon_root) = root.canonicalize() {
            if canon.starts_with(&canon_root) {
                inside_allowed = true;
                break;
            }
        }
    }
    if !inside_allowed {
        return Err(format!(
            "autofix denied: `{}` is outside allowed diagnostic roots",
            canon.display()
        ));
    }

    if let Some(ref data_root) = ctx.data_root {
        if let Ok(canon_data) = data_root.canonicalize() {
            // Only allow if data_root is NOT a prefix, or if data_root happens to be a parent of a worktree
            // in which case we already matched the narrower allowed_edit_root — still block direct data_root state files.
            for protected in [
                "sessions.json",
                "providers.json",
                "aux-config.json",
                "chat_history",
                "task-shells.sqlite",
                "background-jobs",
            ] {
                if canon.starts_with(canon_data.join(protected)) {
                    return Err(format!(
                        "autofix denied: MultiCC runtime data `{protected}` is protected"
                    ));
                }
            }
        }
    }

    for comp in canon.components() {
        let name = comp.as_os_str().to_string_lossy();
        if (name == ".git" && !allow_git_lock) || name == "node_modules" || name == "target" {
            return Err(format!(
                "autofix denied: protected component `{name}` in `{}`",
                canon.display()
            ));
        }
    }
    let file_name = canon
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if file_name == ".env"
        || file_name.starts_with(".env.")
        || file_name.contains("credential")
        || file_name.ends_with(".pem")
        || file_name.ends_with(".key")
    {
        return Err(format!("autofix denied: sensitive file `{file_name}`"));
    }
    Ok(canon)
}

fn resolve_git_index_lock(repo_dir: &Path) -> Option<PathBuf> {
    let dot_git = repo_dir.join(".git");
    if dot_git.is_dir() {
        return Some(dot_git.join("index.lock"));
    }
    if dot_git.is_file() {
        let content = fs::read_to_string(&dot_git).ok()?;
        let gitdir_raw = content.trim().strip_prefix("gitdir:")?.trim();
        let gitdir = if Path::new(gitdir_raw).is_absolute() {
            PathBuf::from(gitdir_raw)
        } else {
            repo_dir.join(gitdir_raw)
        };
        return Some(gitdir.join("index.lock"));
    }
    None
}

pub async fn run_autofix(ctx: &ToolContext, args: &Value) -> ToolOutput {
    let action = args["action"].as_str().unwrap_or("").trim();
    match action {
        "edit_file" => {
            let raw_path = args["path"].as_str().unwrap_or("").trim();
            if raw_path.is_empty() {
                return ToolOutput::err(
                    "autofix edit_file requires `path`",
                    "autofix missing path",
                );
            }
            let Some(old_text) = args["old_text"].as_str().filter(|s| !s.is_empty()) else {
                return ToolOutput::err(
                    "autofix edit_file requires non-empty `old_text`",
                    "autofix missing old_text",
                );
            };
            let Some(new_text) = args["new_text"].as_str() else {
                return ToolOutput::err(
                    "autofix edit_file requires `new_text`",
                    "autofix missing new_text",
                );
            };
            let replace_all = args["replace_all"].as_bool().unwrap_or(false);
            let checked_path = match validate_autofix_target(ctx, raw_path, false) {
                Ok(p) => p,
                Err(e) => return ToolOutput::err(e, "autofix edit denied"),
            };
            let label = sanitize_public_text(Some(raw_path), "file");
            let old_owned = old_text.to_string();
            let new_owned = new_text.to_string();
            let path_for_edit = checked_path.clone();
            let label_c = label.clone();
            let out = tokio::task::spawn_blocking(move || {
                apply_exact_edit(
                    &path_for_edit,
                    &label_c,
                    &old_owned,
                    &new_owned,
                    replace_all,
                )
            })
            .await
            .unwrap_or_else(|e| ToolOutput::err(e.to_string(), "autofix edit panic"));
            if !out.is_error {
                ctx.record_action("edit_file", format!("Edited {label}"));
            }
            out
        }
        "remove_stale_git_lock" => {
            let raw_path = args["path"].as_str().unwrap_or("");
            let repo_dir = match validate_autofix_target(ctx, raw_path, true) {
                Ok(p) => p,
                Err(e) => return ToolOutput::err(e, "autofix lock denied"),
            };
            let Some(lock_path) = resolve_git_index_lock(&repo_dir) else {
                return ToolOutput::err(
                    format!("No `.git` found in `{}`", repo_dir.display()),
                    "autofix no .git",
                );
            };
            if !lock_path.exists() {
                return ToolOutput::ok(
                    "No stale index.lock present.".into(),
                    "autofix index.lock absent".into(),
                );
            }
            // Verify no live git process has cwd in this repo before removing index.lock.
            if let Some(active) =
                quick_cmd_stdout("lsof", &[lock_path.to_str().unwrap_or("")], None)
            {
                if !active.trim().is_empty() {
                    return ToolOutput::err(
                        "index.lock is currently held by an active process; refusing to remove",
                        "autofix lock active",
                    );
                }
            }
            match fs::remove_file(&lock_path) {
                Ok(()) => {
                    let detail = format!("Removed stale {}", lock_path.display());
                    ctx.record_action("remove_stale_git_lock", &detail);
                    ToolOutput::ok(detail, "autofix removed index.lock".into())
                }
                Err(e) => ToolOutput::err(
                    format!("remove `{}` failed: {e}", lock_path.display()),
                    "autofix rm lock err",
                ),
            }
        }
        "git_abort" => {
            let raw_path = args["path"].as_str().unwrap_or("");
            let repo_dir = match validate_autofix_target(ctx, raw_path, false) {
                Ok(p) => p,
                Err(e) => return ToolOutput::err(e, "autofix git_abort denied"),
            };
            let op = args["operation"].as_str().unwrap_or("");
            let git_args: &[&str] = match op {
                "rebase" => &["rebase", "--abort"],
                "merge" => &["merge", "--abort"],
                "cherry-pick" => &["cherry-pick", "--abort"],
                "worktree-prune" => &["worktree", "prune"],
                other => {
                    return ToolOutput::err(
                        format!("unsupported git_abort operation `{other}`"),
                        "autofix bad git op",
                    )
                }
            };
            let mut command = tokio::process::Command::new("git");
            super::remove_provider_env(command.as_std_mut());
            let out = command
                .args(git_args)
                .current_dir(&repo_dir)
                .stdin(Stdio::null())
                .output()
                .await;
            match out {
                Ok(o) if o.status.success() => {
                    let detail = format!("git {} in {}", git_args.join(" "), repo_dir.display());
                    ctx.record_action("git_abort", &detail);
                    ToolOutput::ok(detail, format!("autofix git {op}"))
                }
                Ok(o) => ToolOutput::err(
                    format!(
                        "git {} failed (exit={:?}): {}",
                        git_args.join(" "),
                        o.status.code(),
                        String::from_utf8_lossy(&o.stderr).trim()
                    ),
                    format!("autofix git {op} err"),
                ),
                Err(e) => {
                    ToolOutput::err(format!("spawn git failed: {e}"), "autofix git spawn err")
                }
            }
        }
        "kill_orphan_process" => {
            #[cfg(unix)]
            {
                let Some(pid) = args["pid"]
                    .as_u64()
                    .filter(|p| *p > 1 && *p <= i32::MAX as u64)
                else {
                    return ToolOutput::err("valid `pid` (> 1) required", "autofix bad pid");
                };
                if pid as u32 == std::process::id() {
                    return ToolOutput::err("cannot kill current process", "autofix self pid");
                }
                if ctx.allowed_edit_roots.is_empty() {
                    return ToolOutput::err(
                        "no allowed worktree root configured for kill_orphan_process",
                        "autofix kill denied",
                    );
                }
                let pid_str = pid.to_string();
                let proc_cwd = std::fs::read_link(format!("/proc/{pid}/cwd"))
                    .ok()
                    .or_else(|| {
                        quick_cmd_stdout("lsof", &["-a", "-d", "cwd", "-Fn", "-p", &pid_str], None)
                            .and_then(|out| {
                                out.lines()
                                    .find_map(|l| l.strip_prefix('n'))
                                    .map(PathBuf::from)
                            })
                    });
                let Some(proc_cwd) = proc_cwd.and_then(|p| p.canonicalize().ok()) else {
                    return ToolOutput::err(
                        format!("could not verify cwd of PID {pid}"),
                        "autofix pid cwd unknown",
                    );
                };
                let allowed = ctx.allowed_edit_roots.iter().any(|r| {
                    r.canonicalize()
                        .ok()
                        .is_some_and(|cr| proc_cwd.starts_with(&cr))
                });
                if !allowed {
                    return ToolOutput::err(
                        format!(
                            "PID {pid} cwd `{}` is outside target session worktree",
                            proc_cwd.display()
                        ),
                        "autofix pid outside worktree",
                    );
                }
                let rc = unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
                if rc == 0 {
                    let detail = format!("Sent SIGTERM to orphan PID {pid}");
                    ctx.record_action("kill_orphan_process", &detail);
                    ToolOutput::ok(detail, format!("autofix killed {pid}"))
                } else {
                    ToolOutput::err(format!("SIGTERM PID {pid} failed"), "autofix kill failed")
                }
            }
            #[cfg(not(unix))]
            {
                ToolOutput::err(
                    "kill_orphan_process is only supported on Unix hosts",
                    "autofix unsupported os",
                )
            }
        }
        other => ToolOutput::err(
            format!("unknown autofix action `{other}`"),
            "autofix unknown action",
        ),
    }
}
