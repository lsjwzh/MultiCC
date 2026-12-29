//! Unified CLI runner for MultiCC's built-in Rust coding & diagnostic agent.
//!
//! Invoked via:
//! - `multicc-gateway builtin [OPTIONS] [-p <prompt>]` (MultiCC built-in CLI engine)
//! - `./multicc agent [OPTIONS] [-p <prompt>]` / `./multicc doctor [OPTIONS] [-p <prompt>]`
//! - `multicc-aux-agent [OPTIONS] [-p <prompt>]` (standalone Cargo binary)
use crate::{
    diagnose::cli_diagnostic_system_prompt,
    loop_core::{run_agent, AuxSessionBackend},
    session::{load_session_messages, mint_session_id, save_session_messages, validate_session_id},
    tools::resolve_host_path,
    types::{
        AgentConfig, AgentEvent, AgentProfile, Message, DEFAULT_MAX_TOKENS_PER_TURN,
        DEFAULT_MAX_TOTAL_TOKENS, DEFAULT_MAX_TURNS,
    },
};
use multicc_cli_relay::aux_transport::{
    collect_target_secrets, resolve_target, resolve_target_for_provider, AuxHttpSession,
    ResolvedAuxTarget,
};
use serde_json::json;
use std::{
    collections::BTreeMap,
    io::{self, BufRead, Write},
    path::{Path, PathBuf},
};
use tokio::sync::{mpsc, watch};

#[derive(Clone, Copy, PartialEq, Eq)]
enum OutputFormat {
    Text,
    Json,
    StreamJson,
}

struct CliArgs {
    prompt: Option<String>,
    data_root: Option<PathBuf>,
    cwd: PathBuf,
    profile: AgentProfile,
    diagnose_flag: bool,
    provider_id: Option<String>,
    protocol: Option<String>,
    model: Option<String>,
    session_id: Option<String>,
    max_turns: usize,
    max_tokens: u64,
    token_budget: Option<u64>,
    turn_timeout_ms: Option<u64>,
    command_timeout_ms: Option<u64>,
    temperature: Option<f64>,
    disable_thinking: bool,
    output_format: OutputFormat,
    trace_path: Option<PathBuf>,
    system_prompt: Option<String>,
    append_system_prompt: Option<String>,
}

pub fn usage_text() -> &'static str {
    "Usage: multicc agent [OPTIONS] [-p <prompt>]\n\
     \n\
     MultiCC 内置 AI 执行器 (Built-in Rust Coding & Diagnostic Agent)\n\
     \n\
     Options:\n\
       -p, --prompt <text>               Run one task non-interactively\n\
       --diagnose                        Enable MultiCC & host diagnostic mode (`read` + `diagnose`)\n\
       --cwd <dir>                       Working directory (default: current dir)\n\
       --data-root <dir>                 MultiCC data root (default: $MULTICC_DATA_DIR or ~/.multicc)\n\
       --provider <id>                   MultiCC provider ID (default: Aux config)\n\
                                         builtin-opencode-go, builtin-opencode, builtin-commandcode\n\
       --protocol <anthropic|openai>     Optional protocol hint for --provider\n\
       --model <model>                   Override model ID\n\
       --session, --resume <sid>         Resume/persist multi-turn session history\n\
       --profile <coding|readonly|diagnose|diagnose-fix|none>\n\
                                         Tool profile (default: coding)\n\
       --max-turns <n>                   Max agent turns (default: 12; diagnose: 8)\n\
       --max-tokens <n>                  Max output tokens per turn (default: 4096)\n\
       --token-budget <n>                Hard total token budget (0 = unlimited, default: 48000)\n\
       --timeout <ms>                    Per-turn LLM timeout in ms (default: 90000)\n\
       --command-timeout <ms>            Per-command bash timeout in ms (default: 30000)\n\
       --system <text>                   System prompt\n\
       --append-system-prompt <text>     Append to system prompt\n\
       --disable-thinking                Disable upstream thinking blocks to save tokens\n\
       --output-format <text|json|stream-json>\n\
                                         Output format (default: text)\n\
       --json                            Alias for --output-format json\n\
       --trace <file.jsonl>              Append JSONL trajectory log\n\
       -h, --help                        Show this help\n\
     \n\
     Standalone env overrides (when not using MultiCC providers / aux-config.json):\n\
       AUX_AGENT_WIRE=messages|chat_completions|responses\n\
       AUX_AGENT_URL=<endpoint>  AUX_AGENT_MODEL=<model>  AUX_AGENT_API_KEY=<key>\n"
}

fn default_home() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn resolve_data_root(explicit: Option<PathBuf>, home: &std::path::Path) -> PathBuf {
    if let Some(root) = explicit {
        return root;
    }
    let candidate = home.join(".multicc");
    if candidate.is_dir() {
        return candidate;
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn parse_args(raw_args: &[String]) -> Result<Option<CliArgs>, String> {
    let base_cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut cfg = CliArgs {
        prompt: None,
        data_root: std::env::var_os("MULTICC_DATA_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from),
        cwd: base_cwd.clone(),
        profile: AgentProfile::Coding,
        diagnose_flag: false,
        provider_id: std::env::var("MULTICC_AUX_PROVIDER_ID")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty()),
        protocol: std::env::var("MULTICC_AUX_PROTOCOL")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty()),
        model: std::env::var("MULTICC_AUX_MODEL")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty()),
        session_id: None,
        max_turns: DEFAULT_MAX_TURNS,
        max_tokens: DEFAULT_MAX_TOKENS_PER_TURN,
        token_budget: Some(DEFAULT_MAX_TOTAL_TOKENS),
        turn_timeout_ms: None,
        command_timeout_ms: None,
        temperature: None,
        disable_thinking: false,
        output_format: OutputFormat::Text,
        trace_path: None,
        system_prompt: None,
        append_system_prompt: None,
    };
    let mut explicit_turns = false;
    let mut explicit_profile = false;
    let mut iter = raw_args.iter().peekable();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print!("{}", usage_text());
                return Ok(None);
            }
            "-p" | "--prompt" => {
                let val = iter.next().ok_or("--prompt requires a value")?;
                if val.trim().is_empty() {
                    return Err("--prompt must not be empty".into());
                }
                cfg.prompt = Some(val.clone());
            }
            "--diagnose" | "--doctor" => {
                cfg.diagnose_flag = true;
                if !explicit_profile {
                    cfg.profile = AgentProfile::Diagnose;
                }
            }
            "--cwd" => {
                let v = iter.next().ok_or("--cwd requires a value")?;
                cfg.cwd = resolve_host_path(&base_cwd, v);
            }
            "--data-root" => {
                let v = iter.next().ok_or("--data-root requires a value")?;
                cfg.data_root = Some(resolve_host_path(&base_cwd, v));
            }
            "--provider" | "--provider-id" => {
                let v = iter.next().ok_or("--provider requires a value")?.trim();
                if !v.is_empty() {
                    cfg.provider_id = Some(v.to_owned());
                }
            }
            "--protocol" => {
                let v = iter.next().ok_or("--protocol requires a value")?.trim();
                if !v.is_empty() {
                    cfg.protocol = Some(v.to_owned());
                }
            }
            "-m" | "--model" => {
                let v = iter.next().ok_or("--model requires a value")?.trim();
                if !v.is_empty() {
                    cfg.model = Some(v.to_owned());
                }
            }
            "--session" | "--resume" | "--session-id" => {
                let v = iter.next().ok_or("--session requires a value")?;
                let clean =
                    validate_session_id(v).ok_or_else(|| format!("invalid session id `{v}`"))?;
                cfg.session_id = Some(clean);
            }
            "--profile" => {
                let v = iter.next().ok_or("--profile requires a value")?;
                cfg.profile = AgentProfile::try_parse(v)?;
                explicit_profile = true;
            }
            "--max-turns" => {
                let v = iter.next().ok_or("--max-turns requires a value")?;
                cfg.max_turns = v.parse().map_err(|_| "invalid --max-turns")?;
                explicit_turns = true;
            }
            "--max-tokens" => {
                let v = iter.next().ok_or("--max-tokens requires a value")?;
                cfg.max_tokens = v.parse().map_err(|_| "invalid --max-tokens")?;
            }
            "--token-budget" => {
                let v = iter.next().ok_or("--token-budget requires a value")?;
                let n: u64 = v.parse().map_err(|_| "invalid --token-budget")?;
                cfg.token_budget = if n == 0 { None } else { Some(n) };
            }
            "--timeout" => {
                let v = iter.next().ok_or("--timeout requires a value")?;
                cfg.turn_timeout_ms = Some(v.parse().map_err(|_| "invalid --timeout")?);
            }
            "--command-timeout" => {
                let v = iter.next().ok_or("--command-timeout requires a value")?;
                cfg.command_timeout_ms = Some(v.parse().map_err(|_| "invalid --command-timeout")?);
            }
            "--temperature" => {
                let v = iter.next().ok_or("--temperature requires a value")?;
                let t: f64 = v.parse().map_err(|_| "invalid --temperature")?;
                if !t.is_finite() || !(0.0..=2.0).contains(&t) {
                    return Err("--temperature must be between 0.0 and 2.0".into());
                }
                cfg.temperature = Some(t);
            }
            "--system" => {
                cfg.system_prompt = Some(iter.next().ok_or("--system requires a value")?.clone());
            }
            "--append-system-prompt" => {
                cfg.append_system_prompt = Some(
                    iter.next()
                        .ok_or("--append-system-prompt requires a value")?
                        .clone(),
                );
            }
            "--disable-thinking" => cfg.disable_thinking = true,
            "--trace" => {
                let v = iter.next().ok_or("--trace requires a value")?;
                cfg.trace_path = Some(resolve_host_path(&cfg.cwd, v));
            }
            "--json" => cfg.output_format = OutputFormat::Json,
            "--stream-json" => cfg.output_format = OutputFormat::StreamJson,
            "--output-format" => {
                let v = iter.next().ok_or("--output-format requires a value")?;
                cfg.output_format = match v.trim().to_ascii_lowercase().as_str() {
                    "text" => OutputFormat::Text,
                    "json" => OutputFormat::Json,
                    "stream-json" | "stream_json" => OutputFormat::StreamJson,
                    other => return Err(format!("Unsupported --output-format: {other}")),
                };
            }
            "--" => {
                let rest: Vec<String> = iter.cloned().collect();
                if !rest.is_empty() && cfg.prompt.is_none() {
                    let joined = rest.join(" ");
                    if joined.trim().is_empty() {
                        return Err("prompt must not be empty".into());
                    }
                    cfg.prompt = Some(joined);
                }
                break;
            }
            other if !other.starts_with('-') && cfg.prompt.is_none() => {
                if other.trim().is_empty() {
                    return Err("prompt must not be empty".into());
                }
                cfg.prompt = Some(other.to_string());
            }
            other => return Err(format!("Unknown argument: {other}")),
        }
    }
    if cfg.profile.is_diagnostic() && !explicit_turns {
        cfg.max_turns = crate::diagnose::SESSION_DOCTOR_MAX_TURNS;
    }
    Ok(Some(cfg))
}

fn normalize_override_endpoint(url: &str, wire: &str) -> String {
    let trimmed = url.trim().trim_end_matches('/');
    match wire {
        "messages" => {
            if trimmed.contains("/v1/messages") {
                trimmed.to_string()
            } else if trimmed.ends_with("/v1") {
                format!("{trimmed}/messages")
            } else {
                format!("{trimmed}/v1/messages")
            }
        }
        "responses" => {
            if trimmed.ends_with("/responses") {
                trimmed.to_string()
            } else {
                format!("{trimmed}/responses")
            }
        }
        _ => {
            if trimmed.ends_with("/chat/completions") {
                trimmed.to_string()
            } else {
                format!("{trimmed}/chat/completions")
            }
        }
    }
}

async fn connect_session(
    args: &CliArgs,
    data_root: &Path,
    home: &Path,
) -> Result<AuxHttpSession, String> {
    if let (Ok(raw_url), Ok(env_model)) = (
        std::env::var("AUX_AGENT_URL"),
        std::env::var("AUX_AGENT_MODEL"),
    ) {
        if args.provider_id.is_none() && !raw_url.trim().is_empty() && !env_model.trim().is_empty()
        {
            let wire =
                std::env::var("AUX_AGENT_WIRE").unwrap_or_else(|_| "chat_completions".into());
            let protocol = if wire == "messages" {
                "anthropic"
            } else {
                "openai"
            }
            .to_string();
            let model = args.model.clone().unwrap_or(env_model);
            let url = normalize_override_endpoint(&raw_url, &wire);
            let mut headers = BTreeMap::new();
            if let Ok(key) = std::env::var("AUX_AGENT_API_KEY") {
                if !key.trim().is_empty() {
                    if wire == "messages" {
                        headers.insert("x-api-key".into(), key);
                        headers.insert("anthropic-version".into(), "2023-06-01".into());
                    } else {
                        headers.insert("authorization".into(), format!("Bearer {key}"));
                    }
                }
            }
            let target = ResolvedAuxTarget {
                protocol,
                wire,
                model,
                official: false,
                codex_official: false,
                url,
                headers,
                binding: None,
                allowed_ips: Vec::new(),
            };
            return AuxHttpSession::connect(target).await;
        }
    }

    let root = data_root.to_path_buf();
    let home_c = home.to_path_buf();
    let provider_id = args.provider_id.clone();
    let protocol = args.protocol.clone();
    let model = args.model.clone();

    let mut target = tokio::task::spawn_blocking(move || {
        if let Some(pid) = provider_id.as_deref() {
            resolve_target_for_provider(&root, &home_c, pid, protocol.as_deref(), model.as_deref())
        } else {
            resolve_target(&root, &home_c)
        }
    })
    .await
    .map_err(|_| "Aux transport unavailable".to_string())??;

    if let Some(id) = args.provider_id.as_deref() {
        let session = args.session_id.clone().unwrap_or_else(mint_session_id);
        multicc_cli_relay::builtin_routes::set_session(&mut target, id, &session);
    } else {
        if let Some(ref m) = args.model {
            if !m.trim().is_empty() {
                target.model = m.trim().to_string();
            }
        }
    }
    AuxHttpSession::connect(target).await
}

fn emit_stream_line(frame: &serde_json::Value) {
    println!("{frame}");
    let _ = io::stdout().flush();
}

pub async fn run_cli(raw_args: &[String]) -> i32 {
    let mut args = match parse_args(raw_args) {
        Ok(Some(a)) => a,
        Ok(None) => return 0,
        Err(e) => {
            eprintln!("error: {e}\n\n{}", usage_text());
            return 2;
        }
    };

    if args.session_id.is_none()
        && args.prompt.is_some()
        && args.output_format == OutputFormat::StreamJson
    {
        args.session_id = Some(mint_session_id());
    }
    let home = default_home();
    let data_root = resolve_data_root(args.data_root.clone(), &home);

    let session = match connect_session(&args, &data_root, &home).await {
        Ok(s) => s,
        Err(e) => {
            match args.output_format {
                OutputFormat::StreamJson => {
                    emit_stream_line(&json!({"type": "error", "message": e}));
                }
                OutputFormat::Json => {
                    println!("{}", json!({"ok": false, "error": e}));
                }
                OutputFormat::Text => {
                    eprintln!("error: {e}");
                }
            }
            return 1;
        }
    };

    let redactions = collect_target_secrets(session.target());
    let backend = AuxSessionBackend::new(session);

    let base_sys = args.system_prompt.clone().or_else(|| {
        if args.profile.is_diagnostic() || args.diagnose_flag {
            Some(cli_diagnostic_system_prompt().to_string())
        } else {
            None
        }
    });
    let combined_system = match (base_sys, args.append_system_prompt.as_deref()) {
        (Some(s), Some(app)) if !app.trim().is_empty() => Some(format!("{s}\n\n{}", app.trim())),
        (None, Some(app)) if !app.trim().is_empty() => Some(app.trim().to_string()),
        (other, _) => other,
    };

    let mut agent_cfg = AgentConfig {
        cwd: args.cwd.clone(),
        profile: args.profile,
        system_prompt: combined_system,
        max_turns: args.max_turns,
        max_tokens_per_turn: args.max_tokens,
        max_total_tokens: args.token_budget,
        disable_thinking: args.disable_thinking,
        temperature: args.temperature,
        trace_path: args.trace_path.clone(),
        data_root: Some(data_root.clone()),
        home_dir: Some(home),
        redactions,
        ..AgentConfig::default()
    };
    if let Some(t) = args.turn_timeout_ms {
        agent_cfg.turn_timeout_ms = t.max(1000);
    }
    if let Some(ct) = args.command_timeout_ms {
        agent_cfg.command_timeout_ms = ct.clamp(500, 120_000);
    }

    if let Some(prompt) = args.prompt {
        let active_sid = args.session_id.clone();
        let mut messages = if let Some(ref sid) = active_sid {
            load_session_messages(&data_root, sid).unwrap_or_default()
        } else {
            Vec::new()
        };
        messages.push(Message::User { text: prompt });

        if args.output_format == OutputFormat::StreamJson {
            if let Some(ref sid) = active_sid {
                emit_stream_line(&json!({"type": "session_started", "sessionId": sid}));
            }
        }

        let (cancel_tx, cancel_rx) = watch::channel(false);
        let sig_task = tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                let _ = cancel_tx.send(true);
            }
        });

        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let format = args.output_format;
        let printer = tokio::spawn(async move {
            while let Some(ev) = ev_rx.recv().await {
                match format {
                    OutputFormat::Text => match ev {
                        AgentEvent::ToolStart { turn, summary, .. } => {
                            eprintln!("[t{turn}] > {summary}");
                        }
                        AgentEvent::ToolEnd {
                            name,
                            is_error,
                            chars,
                            duration_ms,
                            ..
                        } => {
                            let tag = if is_error { "ERR" } else { "ok" };
                            eprintln!("      [{tag}] {name} ({chars}B, {duration_ms}ms)");
                        }
                        _ => {}
                    },
                    OutputFormat::StreamJson => match ev {
                        AgentEvent::ToolStart {
                            id,
                            name,
                            arguments,
                            ..
                        } => {
                            emit_stream_line(&json!({
                                "type": "tool_update",
                                "id": id,
                                "name": name,
                                "input": arguments,
                                "completed": false,
                            }));
                        }
                        AgentEvent::ToolEnd {
                            id,
                            name,
                            is_error,
                            preview,
                            ..
                        } => {
                            emit_stream_line(&json!({
                                "type": "tool_update",
                                "id": id,
                                "name": name,
                                "completed": true,
                                "content": preview,
                                "isError": is_error,
                            }));
                        }
                        _ => {}
                    },
                    OutputFormat::Json => {}
                }
            }
        });

        let wire_kind = backend.session().target().wire.clone();
        let model_name = backend.session().target().model.clone();
        let res = run_agent(&backend, messages, &agent_cfg, Some(cancel_rx), Some(ev_tx)).await;
        sig_task.abort();
        let _ = printer.await;

        match res {
            Ok(out) => {
                if let Some(ref sid) = active_sid {
                    let _ = save_session_messages(&data_root, sid, &model_name, &out.messages);
                }
                match args.output_format {
                    OutputFormat::StreamJson => {
                        if !out.text.is_empty() {
                            emit_stream_line(&json!({
                                "type": "assistant_text",
                                "text": out.text,
                            }));
                        }
                        // For OpenAI wires (`chat_completions`, `responses`), `input_tokens`
                        // already includes `cached_tokens`, so subtract `cache_read_tokens`
                        // before `completion_outcome` sums `input + cache_read + cache_creation + output`.
                        let uncached_input = if wire_kind == "messages" {
                            out.usage.input_tokens
                        } else {
                            out.usage
                                .input_tokens
                                .saturating_sub(out.usage.cache_read_tokens)
                        };
                        emit_stream_line(&json!({
                            "type": "complete",
                            "usage": {
                                "input_tokens": uncached_input,
                                "output_tokens": out.usage.output_tokens,
                                "cache_read_input_tokens": out.usage.cache_read_tokens,
                                "cache_creation_input_tokens": out.usage.cache_creation_tokens,
                            },
                            "cost": serde_json::Value::Null,
                        }));
                    }
                    OutputFormat::Json => {
                        println!(
                            "{}",
                            json!({
                                "ok": true,
                                "sessionId": active_sid,
                                "text": out.text,
                                "turns": out.turns,
                                "toolCalls": out.tool_calls,
                                "stopReason": out.stop_reason,
                                "usage": out.usage.to_json(),
                            })
                        );
                    }
                    OutputFormat::Text => {
                        println!("{}", out.text);
                        eprintln!(
                            "[done: {} | turns={} tools={} tokens={}+{}={}]",
                            out.stop_reason,
                            out.turns,
                            out.tool_calls,
                            out.usage.input_tokens,
                            out.usage.output_tokens,
                            out.usage.total()
                        );
                    }
                }
                return 0;
            }
            Err(e) => {
                match args.output_format {
                    OutputFormat::StreamJson => {
                        emit_stream_line(&json!({"type": "error", "message": e}));
                    }
                    OutputFormat::Json => {
                        println!("{}", json!({"ok": false, "error": e}));
                    }
                    OutputFormat::Text => {
                        eprintln!("error: {e}");
                    }
                }
                return 1;
            }
        }
    }

    // Minimal interactive REPL mode (used by terminal lane & local CLI users)
    let active_sid = args.session_id.clone();
    let mut history: Vec<Message> = if let Some(ref sid) = active_sid {
        load_session_messages(&data_root, sid).unwrap_or_default()
    } else {
        Vec::new()
    };

    eprintln!(
        "内置 AI 执行器 (MultiCC Built-in Agent) | model={} wire={} profile={} cwd={}",
        backend.session().target().model,
        backend.session().target().wire,
        agent_cfg.profile.as_str(),
        agent_cfg.cwd.display()
    );
    eprintln!("Commands: /diagnose  /clear  /profile <coding|readonly|diagnose|none>  /exit");
    let stdin = io::stdin();
    loop {
        eprint!("\n> ");
        let _ = io::stderr().flush();
        let mut line = String::new();
        match stdin.lock().read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) => {
                eprintln!("stdin error: {e}");
                break;
            }
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed == "/exit" || trimmed == "/quit" {
            break;
        }
        if trimmed == "/clear" {
            history.clear();
            eprintln!("[history cleared]");
            continue;
        }
        if trimmed == "/diagnose" {
            agent_cfg.profile = AgentProfile::Diagnose;
            agent_cfg.system_prompt = Some(cli_diagnostic_system_prompt().to_string());
            eprintln!("[profile=diagnose (MultiCC & host diagnostics enabled)]");
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("/profile ") {
            match AgentProfile::try_parse(rest) {
                Ok(p) => {
                    agent_cfg.profile = p;
                    eprintln!("[profile={}]", agent_cfg.profile.as_str());
                }
                Err(err) => eprintln!("error: {err}"),
            }
            continue;
        }

        history.push(Message::User {
            text: trimmed.to_string(),
        });

        let (cancel_tx, cancel_rx) = watch::channel(false);
        let sig_guard = tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                let _ = cancel_tx.send(true);
            }
        });

        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let printer = tokio::spawn(async move {
            while let Some(ev) = ev_rx.recv().await {
                if let AgentEvent::ToolStart { turn, summary, .. } = ev {
                    eprintln!("[t{turn}] > {summary}");
                }
            }
        });
        let res = run_agent(
            &backend,
            history.clone(),
            &agent_cfg,
            Some(cancel_rx),
            Some(ev_tx),
        )
        .await;
        sig_guard.abort();
        let _ = printer.await;
        match res {
            Ok(out) => {
                history = out.messages;
                if let Some(ref sid) = active_sid {
                    let _ = save_session_messages(
                        &data_root,
                        sid,
                        &backend.session().target().model,
                        &history,
                    );
                }
                println!("{}", out.text);
                eprintln!(
                    "[turns={} tools={} tokens={}]",
                    out.turns,
                    out.tool_calls,
                    out.usage.total()
                );
            }
            Err(e) => {
                history.pop();
                eprintln!("error: {e}");
            }
        }
    }
    0
}

pub async fn run_from_env() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    run_cli(&args).await
}
