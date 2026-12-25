//! Minimal formal CLI for `multicc-aux-agent`.
//!
//! Uses MultiCC's existing `aux-config.json` (same provider, OAuth, and egress as
//! gateway Aux) or explicit `AUX_AGENT_*` env overrides for standalone runs.
use multicc_aux_agent::{
    run_agent, AgentConfig, AgentEvent, AgentProfile, AuxSessionBackend, Message,
};
use multicc_cli_relay::aux_transport::{AuxHttpSession, ResolvedAuxTarget};
use serde_json::json;
use std::{
    collections::BTreeMap,
    io::{self, BufRead, Write},
    path::PathBuf,
};
use tokio::sync::{mpsc, watch};

struct CliArgs {
    prompt: Option<String>,
    data_root: Option<PathBuf>,
    cwd: PathBuf,
    profile: AgentProfile,
    max_turns: usize,
    max_tokens: u64,
    token_budget: Option<u64>,
    disable_thinking: bool,
    json_out: bool,
    trace_path: Option<PathBuf>,
    system_prompt: Option<String>,
}

fn usage_text() -> &'static str {
    "Usage: multicc-aux-agent [OPTIONS] [-p <prompt>]\n\
     \n\
     Options:\n\
       -p, --prompt <text>         Run one task non-interactively\n\
       --cwd <dir>                 Working directory (default: current dir)\n\
       --data-root <dir>           MultiCC data root containing aux-config.json\n\
       --profile <coding|readonly|none>  Tool profile (default: coding)\n\
       --max-turns <n>             Max agent turns (default: 12)\n\
       --max-tokens <n>            Max output tokens per turn (default: 4096)\n\
       --token-budget <n>          Hard total token budget (0 = unlimited, default: 48000)\n\
       --system <text>             Optional system prompt\n\
       --disable-thinking          Disable upstream thinking blocks to save tokens\n\
       --trace <file.jsonl>        Append JSONL trajectory log\n\
       --json                      Print JSON result (text + usage + turns)\n\
       -h, --help                  Show this help\n\
     \n\
     Standalone env overrides (when not using aux-config.json):\n\
       AUX_AGENT_WIRE=messages|chat_completions|responses\n\
       AUX_AGENT_URL=<endpoint>  AUX_AGENT_MODEL=<model>  AUX_AGENT_API_KEY=<key>\n"
}

fn parse_args() -> Result<CliArgs, String> {
    let mut cfg = CliArgs {
        prompt: None,
        data_root: std::env::var_os("MULTICC_DATA_DIR").map(PathBuf::from),
        cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        profile: AgentProfile::Coding,
        max_turns: multicc_aux_agent::types::DEFAULT_MAX_TURNS,
        max_tokens: multicc_aux_agent::types::DEFAULT_MAX_TOKENS_PER_TURN,
        token_budget: Some(multicc_aux_agent::types::DEFAULT_MAX_TOTAL_TOKENS),
        disable_thinking: false,
        json_out: false,
        trace_path: None,
        system_prompt: None,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print!("{}", usage_text());
                std::process::exit(0);
            }
            "-p" | "--prompt" => {
                cfg.prompt = Some(args.next().ok_or("--prompt requires a value")?);
            }
            "--cwd" => {
                let v = args.next().ok_or("--cwd requires a value")?;
                cfg.cwd = multicc_aux_agent::tools::resolve_host_path(&cfg.cwd, &v);
            }
            "--data-root" => {
                cfg.data_root = Some(PathBuf::from(
                    args.next().ok_or("--data-root requires a value")?,
                ));
            }
            "--profile" => {
                let v = args.next().ok_or("--profile requires a value")?;
                cfg.profile = AgentProfile::parse(&v);
            }
            "--max-turns" => {
                let v = args.next().ok_or("--max-turns requires a value")?;
                cfg.max_turns = v.parse().map_err(|_| "invalid --max-turns")?;
            }
            "--max-tokens" => {
                let v = args.next().ok_or("--max-tokens requires a value")?;
                cfg.max_tokens = v.parse().map_err(|_| "invalid --max-tokens")?;
            }
            "--token-budget" => {
                let v = args.next().ok_or("--token-budget requires a value")?;
                let n: u64 = v.parse().map_err(|_| "invalid --token-budget")?;
                cfg.token_budget = if n == 0 { None } else { Some(n) };
            }
            "--system" => {
                cfg.system_prompt = Some(args.next().ok_or("--system requires a value")?);
            }
            "--disable-thinking" => cfg.disable_thinking = true,
            "--trace" => {
                cfg.trace_path = Some(PathBuf::from(
                    args.next().ok_or("--trace requires a value")?,
                ));
            }
            "--json" => cfg.json_out = true,
            other if !other.starts_with('-') && cfg.prompt.is_none() => {
                cfg.prompt = Some(other.to_string());
            }
            other => return Err(format!("Unknown argument: {other}")),
        }
    }
    Ok(cfg)
}

fn default_home() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

async fn connect_session(data_root: Option<PathBuf>) -> Result<AuxHttpSession, String> {
    if let (Ok(url), Ok(model)) = (
        std::env::var("AUX_AGENT_URL"),
        std::env::var("AUX_AGENT_MODEL"),
    ) {
        let wire = std::env::var("AUX_AGENT_WIRE").unwrap_or_else(|_| "chat_completions".into());
        let protocol = if wire == "messages" {
            "anthropic"
        } else {
            "openai"
        }
        .to_string();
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

    let home = default_home();
    let root = data_root.unwrap_or_else(|| {
        let candidate = home.join(".multicc");
        if candidate.join("aux-config.json").exists() {
            candidate
        } else {
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
        }
    });
    AuxHttpSession::connect_from_config(root, home).await
}

#[tokio::main]
async fn main() {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: {e}\n\n{}", usage_text());
            std::process::exit(2);
        }
    };
    let session = match connect_session(args.data_root.clone()).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
    };
    let backend = AuxSessionBackend::new(session);
    let mut agent_cfg = AgentConfig {
        cwd: args.cwd.clone(),
        profile: args.profile,
        system_prompt: args.system_prompt.clone(),
        max_turns: args.max_turns,
        max_tokens_per_turn: args.max_tokens,
        max_total_tokens: args.token_budget,
        disable_thinking: args.disable_thinking,
        trace_path: args.trace_path.clone(),
        ..AgentConfig::default()
    };

    let (cancel_tx, cancel_rx) = watch::channel(false);
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            let _ = cancel_tx.send(true);
        }
    });

    if let Some(prompt) = args.prompt {
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let json_out = args.json_out;
        let printer = tokio::spawn(async move {
            while let Some(ev) = ev_rx.recv().await {
                if !json_out {
                    match ev {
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
                    }
                }
            }
        });
        let res = run_agent(
            &backend,
            vec![Message::User { text: prompt }],
            &agent_cfg,
            Some(cancel_rx),
            Some(ev_tx),
        )
        .await;
        let _ = printer.await;
        match res {
            Ok(out) => {
                if args.json_out {
                    println!(
                        "{}",
                        json!({
                            "ok": true,
                            "text": out.text,
                            "turns": out.turns,
                            "toolCalls": out.tool_calls,
                            "stopReason": out.stop_reason,
                            "usage": out.usage.to_json(),
                        })
                    );
                } else {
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
            Err(e) => {
                if args.json_out {
                    println!("{}", json!({"ok": false, "error": e}));
                } else {
                    eprintln!("error: {e}");
                }
                std::process::exit(1);
            }
        }
        return;
    }

    // Minimal interactive REPL mode
    eprintln!(
        "multicc-aux-agent | model={} wire={} profile={} cwd={}",
        backend.session().target().model,
        backend.session().target().wire,
        agent_cfg.profile.as_str(),
        agent_cfg.cwd.display()
    );
    eprintln!("Commands: /clear  /profile <coding|readonly|none>  /exit");
    let mut history: Vec<Message> = Vec::new();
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
        if let Some(rest) = trimmed.strip_prefix("/profile ") {
            agent_cfg.profile = AgentProfile::parse(rest);
            eprintln!("[profile={}]", agent_cfg.profile.as_str());
            continue;
        }

        history.push(Message::User {
            text: trimmed.to_string(),
        });
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let printer = tokio::spawn(async move {
            while let Some(ev) = ev_rx.recv().await {
                if let AgentEvent::ToolStart { turn, summary, .. } = ev {
                    eprintln!("[t{turn}] > {summary}");
                }
            }
        });
        let res = run_agent(&backend, history.clone(), &agent_cfg, None, Some(ev_tx)).await;
        let _ = printer.await;
        match res {
            Ok(out) => {
                history = out.messages;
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
}
