//! multicc-gateway: Rust front door. `serve` owns the public port, spawns the
//! Node server on a loopback internal port and forwards each connection with a
//! PROXY v1 header. See docs/gateway.md.

mod artifact_cli;
mod turn_hook;

use multicc_gateway::router_mcp;

fn usage() {
    println!(
        "usage:
  multicc-gateway serve --cwd <dir> [--no-node] [--stdin-lifeline] [--ephemeral-loopback]
  multicc-gateway router-mcp
  multicc-gateway artifact <page|file|list|rm> [args...]
  multicc-gateway mbrowser <command> [args...]
  multicc-gateway agent [options] [-p <prompt>]
  multicc-gateway doctor [options] [-p <prompt>]
  multicc-gateway --version

Pure-Rust MultiCC server. Reads .env from --cwd (or MULTICC_ENV_FILE) and binds
the port selected by the network bind policy. --no-node is accepted for
compatibility and is the default production mode.
--stdin-lifeline makes EOF on stdin stop the server the way SIGINT does.
--ephemeral-loopback binds 127.0.0.1 on an OS-assigned port for isolated local
launches; the listening log reports the actual port."
    );
}

fn main() {
    #[cfg(windows)]
    {
        use multicc_gateway::cli_bin::{is_batch_script, TERMINAL_BATCH_COMMAND};
        let mut args = std::env::args_os().skip(1);
        if args.next().is_some_and(|arg| arg == TERMINAL_BATCH_COMMAND) {
            let Some(script) = args.next().filter(|path| is_batch_script(path)) else {
                eprintln!("expected a terminal .cmd or .bat script");
                std::process::exit(2);
            };
            match std::process::Command::new(script).args(args).status() {
                Ok(status) => std::process::exit(status.code().unwrap_or(1)),
                Err(error) => {
                    eprintln!("could not start terminal script: {error}");
                    std::process::exit(1);
                }
            }
        }
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some(multicc_core::turn_hook::COMMAND) {
        turn_hook::run();
        return;
    }
    if args.first().map(String::as_str) == Some(multicc_core::desktop_guard::HOOK_COMMAND) {
        use std::io::Read as _;
        let mut input = String::new();
        let read_ok = std::io::stdin().read_to_string(&mut input).is_ok();
        if args.get(1).map(String::as_str) == Some(multicc_core::desktop_guard::AGY_HOOK_MODE) {
            let output = if read_ok {
                multicc_core::desktop_guard::evaluate_agy_pre_tool_use(&input)
            } else {
                "{}".to_owned()
            };
            println!("{output}");
        } else if read_ok {
            if let Some(decision) = multicc_core::desktop_guard::evaluate_pre_tool_use(&input) {
                println!("{decision}");
            }
        }
        return;
    }
    if args.first().map(String::as_str) == Some(multicc_core::acp_bridge::MODEL_ERROR_COMMAND) {
        let lane = args.get(1).map(String::as_str).unwrap_or("");
        let model = args.get(2).map(String::as_str).unwrap_or("");
        let suggestion = args.get(3).map(String::as_str).unwrap_or("");
        let event =
            multicc_core::acp_bridge::blocked_model_event(model, suggestion, lane == "legacy");
        if let Some(line) = multicc_core::js::json_stringify(&event) {
            println!("{line}");
        }
        return;
    }
    if args.first().map(String::as_str) == Some(multicc_core::acp_bridge::BRIDGE_COMMAND) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        std::process::exit(runtime.block_on(multicc_gateway::acp_bridge::serve(&args[1..])));
    }
    if args.first().map(String::as_str) == Some("voice-acp-agent") {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("tokio runtime");
        std::process::exit(runtime.block_on(multicc_gateway::voice_acp_agent::serve(&args[1..])));
    }
    #[cfg(unix)]
    if args.first().map(String::as_str) == Some("agy-stream-guard") {
        std::process::exit(multicc_gateway::agy_resident::watch(args.get(1)));
    }
    if args.first().map(String::as_str) == Some("agy-stream-bridge") {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        std::process::exit(runtime.block_on(multicc_gateway::agy_resident::serve(&args[1..])));
    }
    if args.first().map(String::as_str) == Some("codex-app-bridge") {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        std::process::exit(runtime.block_on(multicc_gateway::codex_bridge::serve(&args[1..])));
    }
    if args.first().map(String::as_str) == Some("claude-sdk-bridge") {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        std::process::exit(runtime.block_on(multicc_gateway::claude_sdk_bridge::serve(&args[1..])));
    }
    if args.first().map(String::as_str) == Some("zcode-bridge") {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        std::process::exit(runtime.block_on(multicc_gateway::zcode_bridge::serve(&args[1..])));
    }
    if args.first().map(String::as_str) == Some("zcode-terminal") {
        std::process::exit(multicc_gateway::zcode_terminal::run(&args[1..]));
    }
    if args.first().map(String::as_str) == Some("agy-remote-bridge") {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("tokio runtime");
        std::process::exit(runtime.block_on(multicc_gateway::agy_remote_bridge::serve(&args[1..])));
    }
    if args.first().map(String::as_str) == Some("claude-remote-bridge") {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("tokio runtime");
        std::process::exit(
            runtime.block_on(multicc_gateway::claude_relay_client::serve(&args[1..])),
        );
    }
    if args.first().map(String::as_str) == Some("codex-remote-bridge") {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("tokio runtime");
        std::process::exit(
            runtime.block_on(multicc_gateway::codex_relay_client::serve(&args[1..])),
        );
    }
    if args.first().map(String::as_str) == Some("agy-egress-exec") {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        std::process::exit(runtime.block_on(
            multicc_gateway::egress_runtime::serve_local_egress_exec(&args[1..]),
        ));
    }
    if args.first().map(String::as_str) == Some("agy-host-exec") {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        std::process::exit(
            runtime.block_on(multicc_gateway::egress_runtime::serve_host_exec(&args[1..])),
        );
    }
    if args.first().map(String::as_str) == Some("host-exec-mcp") {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        std::process::exit(runtime.block_on(multicc_gateway::host_exec::serve_mcp_stdio()));
    }
    if args.first().map(String::as_str) == Some(router_mcp::COMMAND) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        std::process::exit(runtime.block_on(router_mcp::serve()));
    }
    if args.first().map(String::as_str) == Some("mcp-relay-proxy") {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        std::process::exit(
            runtime
                .block_on(multicc_gateway::cli_relay_mcp_tunnel::serve_mcp_relay_proxy(&args[1..])),
        );
    }
    if args.first().map(String::as_str) == Some("artifact") {
        std::process::exit(artifact_cli::run(&args[1..]));
    }
    if matches!(
        args.first().map(String::as_str),
        Some("builtin" | "agent" | "aux-agent" | "doctor" | "diagnose")
    ) {
        let mut agent_args: Vec<String> = Vec::with_capacity(args.len());
        if matches!(
            args.first().map(String::as_str),
            Some("doctor" | "diagnose")
        ) {
            agent_args.push("--diagnose".to_string());
        }
        agent_args.extend_from_slice(&args[1..]);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("tokio runtime");
        std::process::exit(runtime.block_on(multicc_aux_agent::cli::run_cli(&agent_args)));
    }
    if args.first().map(String::as_str) == Some(multicc_mbrowser::CLI_COMMAND) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        std::process::exit(runtime.block_on(multicc_mbrowser::run_cli(&args[1..])));
    }
    if args.first().map(String::as_str) == Some(multicc_mbrowser::DAEMON_COMMAND) {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("tokio runtime");
        std::process::exit(runtime.block_on(multicc_mbrowser::run_daemon(&args[1..])));
    }
    if args.iter().any(|arg| arg == "--version") {
        println!("{}", multicc_gateway::version_line());
        return;
    }
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        usage();
        return;
    }
    match args.first().map(String::as_str) {
        // Private database-owner protocol. This mode opens no HTTP listener
        // and exits with its host's stdin; it never launches a Node child.
        Some("orchestration-owner") if args.len() == 1 => {
            multicc_core::writer_group::close_inherited_guard_fd();
            let stdin = std::io::stdin();
            let stdout = std::io::stdout();
            if multicc_core::orchestration_owner::serve(stdin.lock(), stdout.lock(), u64::MAX)
                .is_err()
            {
                eprintln!("[orchestration-owner] transport failed");
                std::process::exit(1);
            }
        }
        Some("serve") => {
            multicc_core::writer_group::close_inherited_guard_fd();
            if std::env::var_os("MULTICC_GATEWAY_BIN")
                .filter(|value| !value.is_empty())
                .is_none()
            {
                if let Ok(binary) = std::env::current_exe() {
                    std::env::set_var("MULTICC_GATEWAY_BIN", binary);
                }
            }
            let options = match multicc_gateway::args::parse(&args[1..]) {
                Ok(options) => options,
                Err(message) => {
                    eprintln!("[multicc-gateway] {message}");
                    std::process::exit(2);
                }
            };
            let mut builder = tokio::runtime::Builder::new_multi_thread();
            // File, database and process operations already run on the
            // separate blocking pool. Limit idle stacks on high-core Macs,
            // preserving the operator's explicit Tokio worker setting.
            #[cfg(target_os = "macos")]
            if std::env::var_os("TOKIO_WORKER_THREADS").is_none() {
                if let Ok(cores) = std::thread::available_parallelism() {
                    builder.worker_threads(cores.get().min(4));
                }
            }
            // Cap blocking threads well below Tokio's default (512) so bursty
            // spawn_blocking traffic cannot exhaust macOS default NOFILE (256).
            builder.max_blocking_threads(64);
            let runtime = builder.enable_all().build().expect("tokio runtime");
            let code = runtime.block_on(multicc_gateway::daemon::serve(options));
            std::process::exit(code);
        }
        Some("help") | None => {
            usage();
            std::process::exit(if args.is_empty() { 2 } else { 0 });
        }
        Some(_) => {
            usage();
            std::process::exit(2);
        }
    }
}
