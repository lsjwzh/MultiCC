use super::{optional_text, Session};
use crate::app::App;
use crate::cli_relay_bridge::RouterMcpSpec;
use crate::cli_relay_client::LocalRouterConfig;
use multicc_core::{claude_lane::LaunchInput, claude_process::StartInput};
use serde_json::{json, Map, Value};
use std::{ffi::OsString, path::Path};

/// Routing env keys that `~/.claude/settings.json` may define globally (e.g.
/// via ccswitch). Claude Code >=2.1.x applies `~/.claude/settings.json`'s `env`
/// AFTER process env, so every routing key not defined by the active session
/// provider must be explicitly blanked inside `--settings <override_file>` to
/// prevent cross-provider URL/model leaks (such as sending one provider's
/// `--model` to another provider's `ANTHROPIC_BASE_URL`).
pub(super) const CLAUDE_BLANK_WHEN_ABSENT_KEYS: [&str; 12] = [
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_CUSTOM_HEADERS",
    "ANTHROPIC_MODEL",
    "ANTHROPIC_SMALL_FAST_MODEL",
    "ANTHROPIC_DEFAULT_OPUS_MODEL",
    "ANTHROPIC_DEFAULT_SONNET_MODEL",
    "ANTHROPIC_DEFAULT_HAIKU_MODEL",
    "ANTHROPIC_DEFAULT_FABLE_MODEL",
    "ANTHROPIC_FOUNDRY_API_KEY",
    "CLAUDE_CODE_SIMPLE",
];

pub(super) fn claude_settings_override_path(data_root: &Path, session_id: &str) -> String {
    let mut encoded = String::with_capacity(session_id.len().max(7));
    let raw = if session_id.is_empty() {
        "session"
    } else {
        session_id
    };
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    data_root
        .join(".claude-settings-overrides")
        .join(format!("{encoded}.json"))
        .to_string_lossy()
        .into_owned()
}

pub(super) fn apply_claude_settings_override(
    data_root: &Path,
    session_id: &str,
    launch: &mut LaunchInput,
    clear_inherited_anthropic: bool,
) {
    if clear_inherited_anthropic {
        launch.env.retain(|key, _| !key.starts_with("ANTHROPIC_"));
    }
    for key in CLAUDE_BLANK_WHEN_ABSENT_KEYS {
        launch.env.entry(key).or_insert_with(|| json!(""));
    }
    if let Some(vars) = multicc_core::desktop_guard::session_env(data_root) {
        for (key, value) in vars {
            launch.env.insert(
                key.into(),
                Value::String(value.to_string_lossy().into_owned()),
            );
        }
    }
    launch.env.insert(
        multicc_core::session_policy::CLI_NAME_ENV.into(),
        Value::String("claude".into()),
    );
    multicc_core::desktop_guard::apply_claude_hook_settings(data_root, &mut launch.settings);
    launch.settings_path = claude_settings_override_path(data_root, session_id);
}

/// Stable across turns; excludes resume and turn-scoped router/proxy tokens.
/// The digest, never the underlying values, may be retained by the host.
pub(super) fn resident_contract(
    data_root: &Path,
    options: &StartInput,
    provider: Option<&super::provider::Provider>,
) -> String {
    let launch = &options.launch;
    multicc_core::background_hold::spawn_contract(&json!({
        "binary":options.binary,"args":options.binary_args,"cwd":options.cwd,
        "session":launch.session_id,"model":launch.model,"effort":launch.effort,
        "workflow":launch.claude_workflow,"agent":launch.agent,"maxTurns":launch.max_turns,
        "disallowedTools":launch.disallowed_tools,"mcp":launch.mcp_servers,
        "systemPrompt":launch.system_prompt_append,"settings":launch.settings,
        "env":launch.env,"settingsPath":launch.settings_path,
        "desktopGuardHook":multicc_core::desktop_guard::hook_command(data_root),
        "partial":launch.include_partial_messages,"permission":launch.permission_mode,
        "skipPermissions":launch.allow_dangerously_skip_permissions,
        "provider":provider.map(super::provider::Provider::resident_contract)
    }))
}

pub(super) fn compose_claude_system_prompt(
    role_prompt: Option<&str>,
    is_system_session: bool,
) -> Option<String> {
    multicc_core::host_prompts::compose_system_prompt(role_prompt, !is_system_session)
}

fn claude_child_env(
    vars: impl IntoIterator<Item = (String, String)>,
    windows: bool,
) -> Map<String, Value> {
    vars.into_iter()
        .filter_map(|(mut key, value)| {
            // Windows exposes the spelling used by the parent (often "Path").
            // Use one canonical key so later per-session overrides replace it.
            if windows {
                key.make_ascii_uppercase();
            }
            let keep = key.starts_with("ANTHROPIC_")
                || key.starts_with("CLAUDE_CODE_")
                || matches!(
                    key.as_str(),
                    "PATH"
                        | "HOME"
                        | "USERPROFILE"
                        | "LANG"
                        | "LC_ALL"
                        | "TMPDIR"
                        | "TMP"
                        | "TEMP"
                        | "SystemRoot"
                        | "SYSTEMROOT"
                        | "ComSpec"
                        | "PATHEXT"
                        | "CLAUDE_CONFIG_DIR"
                        | "HTTPS_PROXY"
                        | "HTTP_PROXY"
                        | "NO_PROXY"
                        | "https_proxy"
                        | "http_proxy"
                        | "no_proxy"
                )
                || (windows
                    && matches!(
                        key.as_str(),
                        "COMSPEC" | "WINDIR" | "APPDATA" | "LOCALAPPDATA"
                    ));
            keep.then_some((key, Value::String(value)))
        })
        .collect()
}

pub(super) fn launch_options(state: &Session) -> StartInput {
    let record = &state.stored.record;
    let is_system_session = matches!(
        super::store::text(record, "type").as_str(),
        "aux" | "gateway"
    );
    let env = claude_child_env(std::env::vars(), cfg!(windows));
    StartInput {
        binary: claude_binary(),
        binary_args: crate::cli_bin::launch_env_args("CLAUDE_ARGS"),
        cwd: Some(state.stored.cwd.to_string_lossy().into_owned()),
        launch: LaunchInput {
            session_id: state.stored.native_id.clone(),
            resume: state.native_started,
            model: optional_text(record, "model"),
            effort: optional_text(record, "effort"),
            claude_workflow: record.get("claudeWorkflow")
                == Some(&multicc_core::js::JsValue::Bool(true)),
            agent: optional_text(record, "agent"),
            system_prompt_append: compose_claude_system_prompt(
                optional_text(record, "rolePrompt").as_deref(),
                is_system_session,
            ),
            env,
            include_partial_messages: true,
            permission_mode: Some("bypassPermissions".into()),
            allow_dangerously_skip_permissions: true,
            disallowed_tools: std::env::var("CLAUDE_CHAT_DISALLOWED_TOOLS")
                .unwrap_or_else(|_| "AskUserQuestion".into())
                .split(',')
                .map(str::trim)
                .filter(|tool| !tool.is_empty())
                .map(str::to_owned)
                .collect(),
            ..Default::default()
        },
        ..Default::default()
    }
}

pub(super) fn configure_router(
    options: &mut StartInput,
    context: &LocalRouterConfig,
) -> Result<(), String> {
    if !context.is_valid() {
        return Err("Invalid Claude turn Router MCP context".into());
    }
    let spec = RouterMcpSpec::native()?;
    let mcp = options
        .launch
        .mcp_servers
        .get_or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or("Invalid Claude MCP server configuration")?;
    mcp.insert("multicc_router".into(), spec.stdio_config());
    options.launch.env.extend(
        context
            .process_env()
            .map(|(key, value)| (key.to_owned(), json!(value))),
    );
    for key in ["NO_PROXY", "no_proxy"] {
        let prior = options
            .launch
            .env
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("");
        options.launch.env.insert(
            key.into(),
            json!(format!("localhost,127.0.0.1,::1,{prior}")),
        );
    }
    Ok(())
}

/// Recreate the router MCP subprocess with this turn's capability. The
/// resident Claude process never receives a new session-wide token.
pub(super) fn resident_router_servers(
    options: &StartInput,
    context: &LocalRouterConfig,
) -> Result<Value, String> {
    if !context.is_valid() {
        return Err("Invalid Claude turn Router MCP context".into());
    }
    let mut servers = options
        .launch
        .mcp_servers
        .clone()
        .unwrap_or_else(|| json!({}));
    let servers = servers
        .as_object_mut()
        .ok_or("Invalid Claude MCP server configuration")?;
    let mut router = RouterMcpSpec::native()?.stdio_config();
    let mut env = Map::new();
    for (key, value) in context.process_env() {
        env.insert(key.to_owned(), json!(value));
    }
    router["env"] = Value::Object(env);
    servers.insert("multicc_router".into(), router);
    Ok(Value::Object(servers.clone()))
}

pub(super) fn artifact_env(
    app: &App,
    session: &str,
    router: Option<&LocalRouterConfig>,
) -> Vec<(&'static str, OsString)> {
    let base_url = router
        .map(|context| context.base_url.clone())
        .unwrap_or_else(|| format!("http://127.0.0.1:{}", app.public_port()));
    let mut env = vec![
        (
            "MULTICC_ARTIFACTS_DIR",
            app.data_root.join("artifacts").into_os_string(),
        ),
        ("MULTICC_BASE_URL", base_url.into()),
        ("MULTICC_SESSION_ID", session.into()),
        (
            "MULTICC_DATA_ROOT",
            std::path::absolute(&app.data_root)
                .unwrap_or_else(|_| app.data_root.clone())
                .into_os_string(),
        ),
    ];
    // The bridge cannot reopen the session-record owner (it is exclusively
    // held by the gateway). Pass only a gateway-derived identity snapshot; the
    // child reloads the employee's current policy before every host command.
    let identity = app
        .session_records()
        .ok()
        .and_then(|owner| {
            owner
                .session(&multicc_core::js::JsString::from(session))
                .ok()
                .flatten()
        })
        .and_then(|record| host_exec_identity(&multicc_core::js::to_serde(&record)))
        .unwrap_or_else(|| json!({"valid": false}));
    env.push(("MULTICC_HOST_EXEC_IDENTITY", identity.to_string().into()));
    if let Ok(binary) = std::env::current_exe() {
        env.push(("MULTICC_GATEWAY_BIN", binary.into_os_string()));
    }
    env
}

fn host_exec_identity(record: &Value) -> Option<Value> {
    multicc_core::secret_policy::Identity::from_record(record)
        .and_then(|identity| serde_json::to_value(identity).ok())
}

#[cfg(test)]
mod host_exec_identity_tests {
    use super::*;

    #[test]
    fn validates_all_session_employee_references() {
        assert_eq!(
            host_exec_identity(&json!({})).unwrap()["employeeId"],
            Value::Null
        );
        let id = "emp_1234567890123456";
        let identity = host_exec_identity(
            &json!({"taskBoundTaskId":"tsk_123", "assigneeEmployeeId":id, "employee":{"id":id}}),
        )
        .unwrap();
        assert_eq!(identity["employeeId"], id);
        assert_eq!(identity["taskId"], "tsk_123");
        assert!(host_exec_identity(
            &json!({"employeeId":id, "assigneeEmployeeId":"emp_0000000000000000"})
        )
        .is_none());
        assert!(host_exec_identity(&json!({"employeeId":"invalid"})).is_none());
        assert!(host_exec_identity(&json!({"taskBoundTaskId":123})).is_none());
    }
}

pub(super) fn relay_options(
    options: &StartInput,
    prompt: &str,
) -> crate::claude_relay_client::ClaudeCliRelayTurnOptions {
    let launch = &options.launch;
    crate::claude_relay_client::ClaudeCliRelayTurnOptions {
        model: launch.model.clone(),
        effort: launch.effort.clone(),
        session_id: (!launch.session_id.is_empty()).then(|| launch.session_id.clone()),
        resume: launch.resume,
        system_prompt_append: launch.system_prompt_append.clone(),
        prompt: prompt.to_owned(),
    }
}

pub(super) async fn prepare_history(app: &App, options: &StartInput) {
    let home = app.home_dir.clone();
    let session = options.launch.session_id.clone();
    let _ = tokio::task::spawn_blocking(move || {
        multicc_core::claude_adapter::sanitize_history(&home, &session)
    })
    .await;
}

fn claude_binary() -> String {
    crate::cli_bin::resolve_claude_bin_string()
}

pub(super) async fn init_facts(
    app: &App,
    record: &multicc_core::js::JsValue,
    effective_model: Option<&str>,
) -> (Option<String>, Value) {
    let effort = optional_text(record, "effort");
    let model = effective_model.map(str::to_owned);
    let claude = super::store::is_claude(record);
    let codex = super::store::is_codex(record);
    let cli = optional_text(record, "cli").unwrap_or_else(|| "claude".into());
    let home = app.home_dir.clone();
    tokio::task::spawn_blocking(move || {
        let effort = if claude {
            let allowed = |s: &String| {
                multicc_core::cli_capability::supports_effort(
                    &cli,
                    model.as_deref().unwrap_or(""),
                    s,
                )
            };
            effort
                .filter(allowed)
                .or_else(|| {
                    ["settings.local.json", "settings.json"]
                        .iter()
                        .find_map(|name| {
                            let raw =
                                std::fs::read_to_string(home.join(".claude").join(name)).ok()?;
                            let settings = serde_json::from_str::<Value>(&raw).ok()?;
                            settings["effort"]
                                .as_str()
                                .or_else(|| settings["thinkingEffort"].as_str())
                                .map(str::trim)
                                .filter(|value| !value.is_empty())
                                .map(str::to_ascii_lowercase)
                                .filter(allowed)
                        })
                })
                .or_else(|| {
                    multicc_core::cli_capability::effort_of(&cli)
                        .map(|s| s.default)
                        .filter(allowed)
                })
        } else if codex {
            codex_effort(
                &multicc_core::cli_capability::name_of(&cli),
                &home,
                effort.as_deref(),
                model.as_deref(),
            )
        } else {
            let allowed = |s: &String| {
                multicc_core::cli_capability::supports_effort(
                    &cli,
                    model.as_deref().unwrap_or(""),
                    s,
                )
            };
            effort
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(allowed)
                .or_else(|| {
                    multicc_core::cli_capability::effort_of(&cli)
                        .map(|s| s.default)
                        .filter(|s| !s.is_empty())
                        .filter(allowed)
                })
        };
        let probe = |canonical: &str| -> bool {
            if canonical == "claude" {
                available(Path::new(&claude_binary()))
            } else if canonical == "codex" {
                available(Path::new(&super::codex::binary()))
            } else if canonical == "agy" {
                available(Path::new(&crate::cli_bin::resolve_agy_bin_string()))
                    || multicc_core::agy_accounts::has_remote_account(&home)
            } else {
                crate::cli_bin::resolve_cli_bin(canonical)
                    .map(|bin| crate::cli_bin::is_resolved_runnable(&bin))
                    .unwrap_or(false)
            }
        };
        // The run-config panel needs every lane's install state, not just this
        // session's own: it offers switching, and an absent key reads as "not
        // installed" there.
        let availability = availability_for(&cli, &probe);
        (effort, availability)
    })
    .await
    .unwrap_or_default()
}

/// Install state for every chat lane, keyed by lane id (aliases included).
fn availability_table(probe: &dyn Fn(&str) -> bool) -> Map<String, Value> {
    let mut table = Map::new();
    for lane in multicc_core::cli_switch::SUPPORTED_CHAT_CLIS {
        let canonical = multicc_core::cli_capability::name_of(lane);
        table.insert(lane.to_string(), json!({"available": probe(&canonical)}));
    }
    table
}

/// `availability_table` plus a key for a lane id the table does not know, so a
/// record persisted under an unlisted spelling still gets its own answer.
fn availability_for(cli: &str, probe: &dyn Fn(&str) -> bool) -> Value {
    let mut table = availability_table(probe);
    if !table.contains_key(cli) {
        let canonical = multicc_core::cli_capability::name_of(cli);
        table.insert(cli.to_string(), json!({"available": probe(&canonical)}));
    }
    Value::Object(table)
}

pub(super) fn codex_effort(
    cli: &str,
    home: &Path,
    effort: Option<&str>,
    model: Option<&str>,
) -> Option<String> {
    use multicc_core::codex_provider_home::{home_reasoning_level, reasoning_level};
    effort
        .and_then(|effort| reasoning_level(cli, effort, model))
        .or_else(|| {
            std::env::var_os("CODEX_HOME")
                .filter(|path| !path.is_empty())
                .and_then(|path| home_reasoning_level(cli, Path::new(&path), model))
        })
        .or_else(|| home_reasoning_level(cli, &home.join(".codex"), model))
        .or_else(|| multicc_core::cli_capability::effort_of(cli).map(|spec| spec.default))
        .filter(|v| {
            !v.is_empty()
                && multicc_core::cli_capability::supports_effort(cli, model.unwrap_or(""), v)
        })
}

fn available(path: &Path) -> bool {
    crate::cli_bin::is_resolved_runnable(path.as_os_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_claude_child_keeps_mixed_case_path_without_gateway_secrets() {
        let vars = [
            ("Path", r"C:\tools;D:\git"),
            ("ComSpec", "cmd.exe"),
            ("SystemRoot", r"C:\Windows"),
            ("Access_Token", "private"),
            ("http_proxy", "proxy"),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned()));
        let env = claude_child_env(vars.clone(), true);
        assert_eq!(env["PATH"], r"C:\tools;D:\git");
        assert_eq!(env["COMSPEC"], "cmd.exe");
        assert_eq!(env["SYSTEMROOT"], r"C:\Windows");
        assert_eq!(env["HTTP_PROXY"], "proxy");
        assert_eq!(env.len(), 4);
        let unix = claude_child_env(vars, false);
        assert!(!unix.contains_key("Path"));
        assert_eq!(unix["http_proxy"], "proxy");
    }

    #[test]
    fn availability_covers_every_chat_lane() {
        let table = availability_for("claude", &|canonical| canonical == "claude");
        for lane in multicc_core::cli_switch::SUPPORTED_CHAT_CLIS {
            assert!(
                table[lane]["available"].is_boolean(),
                "lane {lane} is missing from the availability table"
            );
        }
        assert_eq!(table["claude"]["available"], json!(true));
        assert_eq!(table["codex"]["available"], json!(false));
        assert_eq!(table["opencode"]["available"], json!(false));
    }

    #[test]
    fn retired_spelling_shares_the_live_lane_state() {
        let table = availability_for("claude", &|canonical| canonical == "codex");
        assert_eq!(table["codex"]["available"], json!(true));
        assert_eq!(table["codex-exp"]["available"], table["codex"]["available"]);
        assert_eq!(table["claude-exp"]["available"], json!(false));
    }

    #[test]
    fn unlisted_lane_still_answers_for_its_own_record() {
        let table = availability_for("acme", &|canonical| canonical == "acme");
        assert_eq!(table["acme"]["available"], json!(true));
        assert!(table["claude"]["available"].is_boolean());
    }
}
