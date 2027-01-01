//! Login terminal and managed terminal lifecycle helpers for `session_routes::native`.

use std::{
    ffi::{OsStr, OsString},
    future::Future,
    path::{Path, PathBuf},
    sync::Arc,
};

use multicc_core::{
    cli_capability,
    js::{self, JsString, JsValue as V},
    session_records::{iso_timestamp_now, RecordTables},
    task_domain::text,
};
use serde_json::{json, Value};

use crate::app::{directory_list, App};
use crate::cli_bin::TerminalOptions;
use crate::terminal::{TerminalBackend, TerminalSize, TerminalSpec, TerminalStatus};
use crate::ws_chat_native::lifecycle as owner;

use super::{
    blocking, directory_cleanup_reserves_id, fail, refusal, stop_terminal,
    workspace_recovery::recovery_target,
};

fn login_terminal_spec(cli: &str) -> Result<(&'static str, &'static str), String> {
    Ok(match cli {
        "commandcode" => ("commandcode-login", "Command Code 官方账号登录"),
        "codebuddy" => ("codebuddy-login", "WorkBuddy 登录"),
        "claude" => ("claude-auth-login", "Claude 登录"),
        "codex" => ("codex-login", "Codex 登录"),
        _ => return Err("unknown login terminal".into()),
    })
}

#[allow(dead_code)]
// kept: not reachable from the Rust front door yet; wiring lands with the remaining no-node batches
pub(crate) fn login_terminal_flow(cli: &str) -> Result<&'static str, String> {
    login_terminal_spec(cli).map(|(flow, _)| flow)
}

fn login_terminal_matches(row: &V, cli: &str, flow: &str) -> bool {
    row.get("loginFlow") == Some(&V::from(flow))
        && row.get("cli") == Some(&V::from(cli))
        && row.get("kind") == Some(&V::from("terminal"))
        && row.get("taskExecutionSlot") != Some(&V::Bool(true))
}

fn login_terminal_ids(
    tables: &RecordTables,
    cli: &str,
    flow: &str,
) -> Result<Vec<JsString>, String> {
    let canonical = JsString::from(flow);
    if tables
        .sessions
        .get(&canonical)
        .is_some_and(|row| !login_terminal_matches(row, cli, flow))
    {
        return Err(fail(409, "login terminal id is occupied"));
    }
    if directory_cleanup_reserves_id(tables, flow) {
        return Err(fail(409, "session resource cleanup is still pending"));
    }
    let mut ids = vec![canonical.clone()];
    for row in tables
        .sessions
        .values()
        .filter(|row| login_terminal_matches(row, cli, flow))
    {
        if js::truthy_opt(row.get("worktreePath")) {
            return Err(fail(409, "login terminal still owns a worktree"));
        }
        let Some(V::String(id)) = row.get("id") else {
            return Err("invalid login terminal id".into());
        };
        if !id.is_well_formed() {
            return Err("invalid login terminal id".into());
        }
        owner::check_id(&id.to_string_lossy())?;
        if id != &canonical {
            ids.push(id.clone());
        }
    }
    Ok(ids)
}

fn default_login_directory(tables: &RecordTables, cli: &str) -> Result<JsString, String> {
    let selected = tables
        .directories
        .values()
        .find(|row| js::truthy_opt(row.get("path")))
        .or_else(|| {
            if cli == "commandcode" {
                None
            } else {
                tables.directories.values().next()
            }
        });
    match selected.and_then(|row| row.get("id")) {
        Some(V::String(id)) => Ok(id.clone()),
        _ => Err("no directory available".into()),
    }
}

fn login_directory(
    tables: &RecordTables,
    cli: &str,
    dir_id: Option<&JsString>,
) -> Result<JsString, String> {
    let Some(dir_id) = dir_id else {
        return default_login_directory(tables, cli);
    };
    tables
        .directories
        .get(dir_id)
        .ok_or("directory not found")?;
    Ok(dir_id.clone())
}

/// Read under the PTY flow admission lock before asking the terminal owner to
/// stop the old panes. The canonical ID also covers a pane left by a restart.
#[allow(dead_code)]
// kept: not reachable from the Rust front door yet; wiring lands with the remaining no-node batches
pub(crate) async fn login_terminal_stop_ids(app: &App, cli: &str) -> Result<Vec<String>, String> {
    let flow = login_terminal_flow(cli)?;
    let cli = cli.to_owned();
    let records = app.session_records()?;
    blocking(move || {
        records.read(|tables| {
            default_login_directory(tables, &cli)?;
            login_terminal_ids(tables, &cli, flow)
                .map(|ids| ids.iter().map(JsString::to_string_lossy).collect())
        })?
    })
    .await
}

pub(in crate::app::session_routes) async fn open_login_terminal(
    app: &App,
    cli: &str,
) -> Result<Value, String> {
    let (flow, label) = login_terminal_spec(cli)?;
    let (record, reused) = login_record(app, cli, flow, label, None, None).await?;
    Ok(json!({"ok":true,"sessionId":record["id"],"reused":reused}))
}

pub(in crate::app::session_routes) async fn open_codebuddy_login_terminal(
    app: &App,
    label: &str,
    login_env: Option<Value>,
) -> Result<Value, String> {
    let (record, reused) =
        login_record(app, "codebuddy", "codebuddy-login", label, None, login_env).await?;
    Ok(json!({
        "ok": true,
        "sessionId": record["id"],
        "reused": reused,
        "url": format!("/?id={}", text(&record["id"])),
    }))
}

pub(super) async fn vendor_terminal(app: &App, id: &str) -> Result<Value, String> {
    let record = owner::read_record(app, id).await?;
    if record.is_null() {
        return Err("session not found".into());
    }
    let cli = text(&record["cli"]);
    if !matches!(cli, "commandcode" | "codebuddy" | "qoder" | "agy") {
        return Err(fail(
            400,
            &format!("cli {cli} does not use vendor terminal login"),
        ));
    }
    let family = cli_capability::family_of(cli).ok_or("missing CLI family")?;
    let (mut terminal, _) = login_record(
        app,
        cli,
        &format!("{cli}-login"),
        &format!("{} 登录", family.name),
        Some(text(&record["dirId"])),
        None,
    )
    .await?;
    terminal["url"] = json!(format!("/?id={}", text(&terminal["id"])));
    Ok(terminal)
}

async fn login_record(
    app: &App,
    cli: &str,
    flow: &str,
    label: &str,
    dir_id: Option<&str>,
    login_env: Option<Value>,
) -> Result<(Value, bool), String> {
    let flow = flow.to_owned();
    let cli = cli.to_owned();
    let label = label.to_owned();
    let dir_id = dir_id.map(JsString::from);
    let cwd = app.home_dir.join(".multicc/login-workspaces").join(&flow);
    let records = app.session_records()?;
    let (read_cli, read_flow, read_dir) = (cli.clone(), flow.clone(), dir_id.clone());
    let (ids, directory) = blocking(move || {
        records.read(|tables| {
            Ok((
                login_terminal_ids(tables, &read_cli, &read_flow)?,
                login_directory(tables, &read_cli, read_dir.as_ref())?,
            ))
        })?
    })
    .await?;
    for prior in &ids {
        stop_terminal(app, &prior.to_string_lossy()).await?;
    }
    owner::write_records(app, move |records| {
        let key = JsString::from(flow.as_str());
        owner::transact_sessions(records, "http.login-terminal", &ids, |tables| {
            if login_terminal_ids(tables, &cli, &flow)? != ids
                || login_directory(tables, &cli, dir_id.as_ref())? != directory
            {
                return Err("SESSION_REVISION_CONFLICT".into());
            }
            let directory = js::to_serde(&V::String(directory.clone()));
            let existing = tables.sessions.get(&key).map(js::to_serde);
            std::fs::create_dir_all(&cwd).map_err(|e| e.to_string())?;
            for old in ids.iter().filter(|id| *id != &key) {
                tables.sessions.remove(old);
            }
            let expected_env = login_env.clone().unwrap_or(Value::Null);
            if let Some(record) = existing.filter(|row| {
                row["dirId"] == directory
                    && row["cwd"] == json!(cwd)
                    && row["provider"].is_null()
                    && row.get("loginEnv").cloned().unwrap_or(Value::Null) == expected_env
            }) {
                return Ok((record, true));
            }
            let now = iso_timestamp_now();
            let mut record = json!({"id":flow,"dirId":directory,"cli":cli,"kind":"terminal","label":label,
                "loginFlow":flow,"cwd":cwd,"cliSessionId":null,"provider":null,"streaming":false,
                "worktreePath":null,"branch":null,"createdAt":now,"lastWorkAt":now,"workspaceState":"awake",
                "autoCommit":false,"autoContinue":true});
            if let Some(env_map) = login_env.filter(|v| v.is_object()) {
                record["loginEnv"] = env_map;
            }
            tables.sessions.insert(js::from_serde(&record))?;
            Ok((record, false))
        })
    }).await
}

async fn terminal_restart_record(app: &App, id: &str) -> Result<Value, String> {
    owner::check_id(id)?;
    let record = owner::read_record(app, id).await?;
    if record.is_null() || record.get("taskExecutionSlot") == Some(&Value::Bool(true)) {
        return Err("Session not found".into());
    }
    if record["kind"] != "terminal" {
        return Err(fail(400, "restart only applies to terminal sessions"));
    }
    if !record["loginFlow"].is_string()
        && matches!(
            record["workspaceState"].as_str(),
            Some("hibernated" | "hibernating" | "thawing")
        )
    {
        return Err("workspace restoration required".into());
    }
    Ok(record)
}

fn check_direct_account(record: &Value) -> Result<(), String> {
    let cli = text(&record["cli"]);
    if record["provider"]
        .as_str()
        .is_some_and(|provider| !matches!(provider, "" | "_default_"))
        || !record["providerSelection"].is_null()
        || js::serde::truthy(&record["cliAccounts"][cli])
    {
        return Err(refusal(
            409,
            json!({
                "code":"terminal_account_route_unavailable",
                "error":"The configured terminal provider or account needs a resolved launch environment",
            }),
        ));
    }
    Ok(())
}

fn terminal_env(record: &Value, root: &Path) -> Vec<(OsString, Option<OsString>)> {
    if record["cli"] != "builtin" || record["loginFlow"].is_string() {
        return vec![];
    }
    let mut env = vec![("MULTICC_DATA_DIR".into(), Some(root.as_os_str().to_owned()))];
    for key in [
        "MULTICC_AUX_PROVIDER_ID",
        "MULTICC_AUX_MODEL",
        "MULTICC_AUX_PROTOCOL",
        "AUX_AGENT_URL",
        "AUX_AGENT_MODEL",
        "AUX_AGENT_WIRE",
        "AUX_AGENT_API_KEY",
    ] {
        env.push((key.into(), None));
    }
    env
}

pub(super) fn terminal_restart_spec(record: &Value, root: &Path) -> Result<TerminalSpec, String> {
    let flow = record["loginFlow"].as_str();
    if flow.is_none() && record["cli"] != "builtin" {
        check_direct_account(record)?;
    }
    let command = super::super::terminal_command_for_session(record, TerminalOptions::default())?;
    let mut env = terminal_env(record, root);
    if let Some(login_env) = record.get("loginEnv").filter(|value| !value.is_null()) {
        let values = login_env
            .as_object()
            .ok_or("invalid login terminal environment")?;
        for (key, value) in values {
            let value = match value {
                Value::Null => None,
                Value::String(value) => Some(OsString::from(value.as_str())),
                _ => return Err("invalid login terminal environment value".into()),
            };
            env.push((OsString::from(key.as_str()), value));
        }
    }
    if flow == Some("commandcode-login") {
        let key = OsStr::new("COMMAND_CODE_API_KEY");
        env.retain(|(name, _)| name.as_os_str() != key);
        env.push((key.to_owned(), Some(OsString::new())));
    }
    Ok(TerminalSpec {
        program: command.executable,
        args: command.args,
        cwd: None,
        env,
        size: TerminalSize::default(),
        backend: if cfg!(unix) {
            TerminalBackend::Tmux
        } else {
            TerminalBackend::Direct
        },
    })
}

pub(super) fn reset_terminal_thread(row: &mut Value) -> Result<(), String> {
    row["cliSessionId"] = Value::Null;
    row.as_object_mut()
        .ok_or("invalid session record")?
        .remove("_streamSessionId");
    row["workspaceState"] = json!("awake");
    Ok(())
}

async fn reset_terminal(app: &App, id: &str, record: Value) -> Result<Value, String> {
    let cwd = if record["loginFlow"].is_string() {
        let path = app.home_dir.join(".multicc/login-workspaces").join(id);
        let create = path.clone();
        blocking(move || std::fs::create_dir_all(create).map_err(|e| e.to_string())).await?;
        path
    } else {
        let target = recovery_target(app, id, &record).await?;
        if target.shared_owner.is_some() {
            return Err("workspace_identity_conflict".into());
        }
        directory_list::validate_worktree(&target.repo, &target.path, &target.branch).await?;
        target.path
    };
    stop_terminal(app, id).await?;
    let cursor = cwd.clone();
    owner::change_record(app, id, move |row, busy| {
        if busy || *row != record {
            return Err("SESSION_REVISION_CONFLICT".into());
        }
        reset_terminal_thread(row)?;
        if row["loginFlow"].is_string() {
            row["cwd"] = json!(cursor);
        } else {
            row["worktreePath"] = json!(cursor);
            row["branch"] = json!(format!("multicc/{}", text(&row["id"])));
        }
        Ok(())
    })
    .await
}

#[allow(dead_code)]
// kept: not reachable from the Rust front door yet; wiring lands with the remaining no-node batches
pub(in crate::app::session_routes) async fn prepare_terminal_restart(
    app: &App,
    id: &str,
) -> Result<Value, String> {
    let record = terminal_restart_record(app, id).await?;
    reset_terminal(app, id, record).await
}

#[allow(dead_code)]
// kept: not reachable from the Rust front door yet; wiring lands with the remaining no-node batches
pub(in crate::app::session_routes) async fn restart_terminal<F>(
    app: &App,
    id: &str,
    build: impl FnOnce(Value) -> F,
) -> Result<Value, String>
where
    F: Future<Output = Result<TerminalSpec, String>>,
{
    let record = terminal_restart_record(app, id).await?;
    let mut fresh = record.clone();
    reset_terminal_thread(&mut fresh)?;
    let spec = build(fresh).await?;
    let record = reset_terminal(app, id, record).await?;
    let cwd = if record["loginFlow"].is_string() {
        &record["cwd"]
    } else {
        &record["worktreePath"]
    };
    let cwd = cwd.as_str().ok_or("missing terminal working directory")?;
    start_terminal_at(app, id, spec, Path::new(cwd)).await?;
    Ok(json!({"ok":true,"cwd":cwd}))
}

pub(super) async fn start_terminal_at(
    app: &App,
    id: &str,
    mut spec: TerminalSpec,
    cwd: &Path,
) -> Result<(), String> {
    spec.cwd = Some(cwd.to_owned());
    app.terminals.start(id, spec).await.map_err(|error| {
        eprintln!("[multicc-gateway] could not start terminal {id}: {error}");
        fail(500, "failed to start terminal session")
    })?;
    Ok(())
}

fn resolve_executable_path(program: &OsStr) -> Result<PathBuf, String> {
    let direct = Path::new(program);
    if direct.is_absolute() {
        return direct
            .canonicalize()
            .map_err(|e| format!("terminal executable unavailable: {e}"));
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(program);
            if candidate.is_file() {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    if candidate
                        .metadata()
                        .map(|m| m.permissions().mode() & 0o111 != 0)
                        .unwrap_or(false)
                    {
                        return candidate
                            .canonicalize()
                            .map_err(|e| format!("terminal executable unavailable: {e}"));
                    }
                }
                #[cfg(not(unix))]
                return candidate
                    .canonicalize()
                    .map_err(|e| format!("terminal executable unavailable: {e}"));
            }
        }
    }
    Err(format!(
        "terminal executable not found in PATH: {}",
        program.to_string_lossy()
    ))
}

const CLAUDE_TERMINAL_BLANK_WHEN_ABSENT_KEYS: [&str; 12] = [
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

fn read_claude_base_settings(app: &App) -> (PathBuf, Option<Value>) {
    let home = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| app.home_dir.join(".claude"));
    let _ = std::fs::create_dir_all(&home);
    let path = home.join("settings.json");
    let base = std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .filter(|v| v.is_object());
    (home, base)
}

fn apply_claude_terminal_provider_settings(
    base: Option<Value>,
    providers_path: &Path,
    record: &Value,
) -> Option<Value> {
    let provider_id = record["provider"]
        .as_str()
        .map(str::trim)
        .filter(|p| !p.is_empty() && *p != "_default_")?;
    let matched = multicc_core::provider_store::read(providers_path)
        .ok()
        .flatten()
        .and_then(|v| v.as_array().cloned())
        .and_then(|list| {
            list.into_iter().find(|p| {
                p["id"].as_str() == Some(provider_id) && p["appType"].as_str() == Some("claude")
            })
        });
    let provider_env = matched
        .as_ref()
        .and_then(|p| p["settingsConfig"]["env"].as_object());
    let is_official = matches!(provider_id, "claude-official" | "default")
        || provider_id.starts_with("claude-official-")
        || matched
            .as_ref()
            .is_some_and(|_| provider_env.is_none_or(|env| env.is_empty()));
    if !is_official && provider_env.is_none() {
        return base;
    }
    let mut settings = base
        .filter(|v| v.is_object())
        .unwrap_or_else(|| json!({}));
    let env_obj = settings
        .as_object_mut()?
        .entry("env")
        .or_insert_with(|| json!({}));
    if !env_obj.is_object() {
        *env_obj = json!({});
    }
    let env_map = env_obj.as_object_mut()?;
    env_map.retain(|key, _| !key.starts_with("ANTHROPIC_"));
    if let Some(custom_env) = provider_env.filter(|_| !is_official) {
        for (key, value) in custom_env {
            if let Some(text) = value.as_str() {
                env_map.insert(key.clone(), json!(text));
            }
        }
    }
    for key in CLAUDE_TERMINAL_BLANK_WHEN_ABSENT_KEYS {
        env_map.entry(key).or_insert_with(|| json!(""));
    }
    Some(settings)
}

fn prepare_claude_terminal_settings(app: &App, record: &Value) -> (PathBuf, Option<Value>) {
    let (home, base) = read_claude_base_settings(app);
    let providers_path = app.data_root.join("providers.json");
    let merged = apply_claude_terminal_provider_settings(base.clone(), &providers_path, record)
        .or(base);
    (home, merged)
}

fn prepare_codex_terminal_home(
    app: &App,
    id: &str,
    record: &Value,
    now_ms: u64,
) -> Result<(PathBuf, Option<PathBuf>), String> {
    let provider_id = record["provider"]
        .as_str()
        .map(str::trim)
        .filter(|p| !p.is_empty() && *p != "_default_");
    let account_id = record["cliAccounts"]["codex"]
        .as_str()
        .map(str::trim)
        .filter(|a| !a.is_empty());
    let managed = provider_id.is_some()
        || account_id.is_some()
        || record["managedCodexHome"] == true
        || record["useManagedCodexHome"] == true;
    if !managed {
        let home = std::env::var_os("CODEX_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| app.home_dir.join(".codex"));
        std::fs::create_dir_all(&home).map_err(|e| e.to_string())?;
        return Ok((home, None));
    }
    let managed_root = app.data_root.join("codex-terminal-homes");
    std::fs::create_dir_all(&managed_root).map_err(|e| e.to_string())?;
    let managed_home = managed_root.join(format!("{id}-{now_ms}"));
    std::fs::create_dir_all(&managed_home).map_err(|e| e.to_string())?;
    if let Some(pid) = provider_id {
        let providers_path = app.data_root.join("providers.json");
        if let Ok(Some(Value::Array(list))) = multicc_core::provider_store::read(&providers_path) {
            if let Some(provider) = list
                .iter()
                .find(|p| p["id"].as_str() == Some(pid) && p["appType"].as_str() == Some("codex"))
            {
                if let Some(cfg) = provider["settingsConfig"]["config"].as_str() {
                    let _ = std::fs::write(managed_home.join("config.toml"), cfg);
                }
                if let Some(auth) = provider["settingsConfig"]["auth"].as_object() {
                    let _ = multicc_core::state_file::write_json_atomic(
                        &managed_home.join("auth.json"),
                        &Value::Object(auth.clone()),
                    );
                }
            }
        }
    }
    Ok((managed_home, Some(managed_root)))
}

fn spawn_terminal_exit_watcher(
    app: Arc<App>,
    id: String,
    epoch: u64,
    handle: crate::terminal::TerminalHandle,
) {
    tokio::spawn(async move {
        let exit = handle.wait().await;
        if crate::terminal::is_tmux_detach_exit(&exit) {
            return;
        }
        if exit.requested && app.terminals.has_tmux_session(&id).await {
            return;
        }
        let root = app.data_root.clone();
        let sid = id.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let now = multicc_core::auth_runtime::now_ms().max(0.0) as u64;
            let _ = multicc_core::turn_hook::runtime::exited(&root, &sid, epoch, now);
        })
        .await;
    });
}

async fn launch_managed_terminal(
    app: &Arc<App>,
    id: &str,
    record: &Value,
    cwd: &Path,
) -> Result<crate::terminal::TerminalHandle, String> {
    if record["loginFlow"].is_string() {
        let mut spec = terminal_restart_spec(record, &app.data_root)?;
        spec.cwd = Some(cwd.to_owned());
        return app.terminals.start(id, spec).await.map_err(|error| {
            eprintln!("[multicc-gateway] could not start login terminal {id}: {error}");
            fail(500, "failed to start terminal session")
        });
    }

    let cli = text(&record["cli"]);
    let base_command =
        super::super::terminal_command_for_session(record, TerminalOptions::default())?;
    let mut env = terminal_env(record, &app.data_root);
    let backend = if cfg!(unix) && resolve_executable_path(OsStr::new("tmux")).is_ok() {
        TerminalBackend::Tmux
    } else {
        TerminalBackend::Direct
    };

    // The hook runtime verifies POSIX executable identities and permissions.
    // A direct ConPTY session has no hook epoch or tmux lease.
    if cfg!(unix) && matches!(cli, "claude" | "codex") {
        let now_ms = multicc_core::auth_runtime::now_ms().max(0.0) as u64;
        let data_root = app.data_root.clone();
        let hook_bin = app.data_root.join("turn-hooks/bin");
        let gateway_exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let cwd_buf = cwd.to_owned();
        let sid = id.to_owned();
        let cli_owned = cli.to_owned();
        let raw_exec = base_command.executable.clone();
        let record_clone = record.clone();
        let app_clone = Arc::clone(app);

        let (prepared, cli_home, managed_root) = blocking(move || {
            let abs_exec = resolve_executable_path(&raw_exec)?;
            let _ = std::fs::create_dir_all(&hook_bin);
            let (cli_home, managed_root, claude_base) = if cli_owned == "codex" {
                let (home, mroot) =
                    prepare_codex_terminal_home(&app_clone, &sid, &record_clone, now_ms)?;
                (Some(home), mroot, None)
            } else {
                let (home, base) = prepare_claude_terminal_settings(&app_clone, &record_clone);
                (Some(home), None, base)
            };
            let ultracode = record_clone["effort"].as_str() == Some("ultracode")
                || record_clone["claudeWorkflow"] == true;
            let prepared = multicc_core::turn_hook::runtime::prepare(
                &data_root,
                multicc_core::turn_hook::runtime::TerminalLaunch {
                    session: &sid,
                    cli: &cli_owned,
                    cwd: &cwd_buf,
                    executable: &abs_exec,
                    cli_home: cli_home.as_deref(),
                    managed_codex_root: managed_root.as_deref(),
                    claude_base_settings: claude_base.as_ref(),
                    hook_bin: &hook_bin,
                    gateway: &gateway_exe,
                    ultracode,
                },
                now_ms,
            )?;
            Ok((prepared, cli_home, managed_root))
        })
        .await?;

        let opts = TerminalOptions {
            executable: Some(prepared.executable.as_os_str()),
            claude_settings: prepared.claude_settings.as_deref().map(Path::as_os_str),
            codex_configs: &prepared.codex_configs,
            ..Default::default()
        };
        let command = super::super::terminal_command_for_session(record, opts)?;

        env.extend(prepared.env);
        if cli == "codex" {
            if let Some(home) = &cli_home {
                env.push(("CODEX_HOME".into(), Some(home.as_os_str().to_owned())));
            }
        }
        let spec = TerminalSpec {
            program: command.executable,
            args: command.args,
            cwd: Some(cwd.to_owned()),
            env,
            size: TerminalSize::default(),
            backend,
        };
        let epoch = prepared.epoch;
        match app.terminals.start(id, spec).await {
            Ok(handle) => {
                let root = app.data_root.clone();
                let sid = id.to_owned();
                let cwd_canon = cwd.canonicalize().unwrap_or_else(|_| cwd.to_owned());
                let mroot = managed_root.clone();
                let mhome = cli_home.clone();
                blocking(move || {
                    let _ = multicc_core::turn_hook::runtime::started(&root, &sid, epoch)?;
                    if let (Some(managed_root), Some(managed_home)) = (mroot, mhome) {
                        let lease = crate::app::turn_ledger::CodexLease {
                            epoch,
                            cwd: cwd_canon,
                            managed_root: managed_root.canonicalize().unwrap_or(managed_root),
                            managed_home: managed_home.canonicalize().unwrap_or(managed_home),
                        };
                        let _ = crate::app::turn_ledger::save_codex_lease(&root, &sid, &lease);
                    } else {
                        let _ = crate::app::turn_ledger::clear_codex_lease(&root, &sid);
                    }
                    Ok(())
                })
                .await?;
                spawn_terminal_exit_watcher(Arc::clone(app), id.to_owned(), epoch, handle.clone());
                return Ok(handle);
            }
            Err(error) => {
                let root = app.data_root.clone();
                let sid = id.to_owned();
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = multicc_core::turn_hook::runtime::aborted(&root, &sid, epoch);
                })
                .await;
                eprintln!("[multicc-gateway] could not start terminal {id}: {error}");
                return Err(fail(500, "failed to start terminal session"));
            }
        }
    }

    if cli == "codex" {
        // Account isolation is independent of the POSIX hook runtime.
        let app = Arc::clone(app);
        let sid = id.to_owned();
        let record = record.clone();
        let (home, _) = blocking(move || {
            let now = multicc_core::auth_runtime::now_ms().max(0.0) as u64;
            let prepared = prepare_codex_terminal_home(&app, &sid, &record, now)?;
            if prepared.1.is_none() {
                check_direct_account(&record)?;
            }
            Ok(prepared)
        })
        .await?;
        env.push(("CODEX_HOME".into(), Some(home.into_os_string())));
    } else if cli == "claude" {
        check_direct_account(record)?;
    }
    let spec = TerminalSpec {
        program: base_command.executable,
        args: base_command.args,
        cwd: Some(cwd.to_owned()),
        env,
        size: TerminalSize::default(),
        backend,
    };
    app.terminals.start(id, spec).await.map_err(|error| {
        eprintln!("[multicc-gateway] could not start terminal {id}: {error}");
        fail(500, "failed to start terminal session")
    })
}

pub(in crate::app::session_routes) async fn restart_managed_terminal(
    app: &Arc<App>,
    id: &str,
) -> Result<Value, String> {
    let record = terminal_restart_record(app, id).await?;
    let record = reset_terminal(app, id, record).await?;
    let cwd = if record["loginFlow"].is_string() {
        &record["cwd"]
    } else {
        &record["worktreePath"]
    };
    let cwd = cwd.as_str().ok_or("missing terminal working directory")?;
    let _handle = launch_managed_terminal(app, id, &record, Path::new(cwd)).await?;
    Ok(json!({"ok":true,"cwd":cwd}))
}

pub(in crate::app::session_routes) async fn attach_or_start_terminal(
    app: &Arc<App>,
    id: &str,
) -> Result<(crate::terminal::TerminalHandle, String), String> {
    owner::check_id(id)?;
    let record = owner::read_record(app, id).await?;
    if record.is_null() || record.get("taskExecutionSlot") == Some(&Value::Bool(true)) {
        return Err(fail(404, "Session not found"));
    }
    if record["kind"] != "terminal" {
        return Err(fail(400, "session is not a terminal"));
    }
    let cli = text(&record["cli"]).to_owned();
    if let Some(handle) = app
        .terminals
        .get(id)
        .filter(|h| matches!(h.status(), TerminalStatus::Running { .. }))
    {
        return Ok((handle, cli));
    }
    if app.terminals.has_tmux_session(id).await {
        let handle = app
            .terminals
            .attach_tmux(id, TerminalSize::default())
            .await
            .map_err(|error| {
                eprintln!("[multicc-gateway] could not reattach terminal {id}: {error}");
                fail(500, "failed to attach terminal session")
            })?;
        let root = app.data_root.clone();
        let sid = id.to_owned();
        let existing_epoch = tokio::task::spawn_blocking(move || {
            multicc_core::turn_hook::runtime::view(&root, &sid)
                .ok()
                .and_then(|v| v.launch["epoch"].as_u64())
        })
        .await
        .ok()
        .flatten();
        if let Some(epoch) = existing_epoch {
            spawn_terminal_exit_watcher(Arc::clone(app), id.to_owned(), epoch, handle.clone());
        }
        return Ok((handle, cli));
    }
    let cwd = if record["loginFlow"].is_string() {
        record["cwd"].as_str()
    } else {
        record["worktreePath"]
            .as_str()
            .or_else(|| record["cwd"].as_str())
    };
    let cwd = cwd
        .filter(|c| !c.is_empty())
        .ok_or_else(|| fail(400, "missing terminal working directory"))?;
    let handle = launch_managed_terminal(app, id, &record, Path::new(cwd)).await?;
    Ok((handle, cli))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_terminal_keeps_fixed_source_and_data_root() {
        let mut record = json!({"cli":"builtin","provider":"builtin-commandcode","model":"deepseek/test","cliSessionId":"abc"});
        let cmd = super::super::super::terminal_command_for_session(
            &record,
            TerminalOptions {
                executable: Some(OsStr::new("multicc")),
                ..Default::default()
            },
        )
        .unwrap();
        for (flag, value) in [
            ("--provider", "builtin-commandcode"),
            ("--model", "deepseek/test"),
            ("--session", "abc"),
        ] {
            assert!(cmd
                .args
                .windows(2)
                .any(|pair| pair[0] == flag && pair[1] == value));
        }
        let env = terminal_env(&record, Path::new("root"));
        assert!(env.contains(&("MULTICC_DATA_DIR".into(), Some("root".into()))));
        assert!(env.contains(&("MULTICC_AUX_PROVIDER_ID".into(), None)));
        record["providerSelection"] = json!({"mode":"auto"});
        assert!(terminal_restart_spec(&record, Path::new("root")).is_err());
    }

    #[test]
    fn direct_terminal_never_falls_back_to_an_unselected_account() {
        assert!(check_direct_account(&json!({"cli":"claude","provider":"_default_"})).is_ok());
        for record in [
            json!({"cli":"claude","provider":"custom"}),
            json!({"cli":"claude","cliAccounts":{"claude":"personal"}}),
            json!({"cli":"codex","providerSelection":{"id":"custom"}}),
        ] {
            assert!(check_direct_account(&record)
                .unwrap_err()
                .contains("terminal_account_route_unavailable"));
        }
    }

    #[test]
    fn login_terminal_spec_and_flow_cover_supported_clis() {
        assert_eq!(
            login_terminal_spec("claude").unwrap().0,
            "claude-auth-login"
        );
        assert_eq!(login_terminal_spec("codex").unwrap().0, "codex-login");
        assert_eq!(
            login_terminal_spec("codebuddy").unwrap().0,
            "codebuddy-login"
        );
        assert_eq!(
            login_terminal_spec("commandcode").unwrap().0,
            "commandcode-login"
        );
        assert!(login_terminal_spec("unknown").is_err());
        assert_eq!(login_terminal_flow("claude").unwrap(), "claude-auth-login");
    }

    #[test]
    fn claude_terminal_provider_settings_overlays_custom_and_blanks_stale_keys() {
        let dir = std::env::temp_dir().join(format!(
            "multicc-claude-term-provider-{}-{}",
            std::process::id(),
            multicc_core::auth_runtime::now_ms() as u64
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let providers_path = dir.join("providers.json");
        std::fs::write(
            &providers_path,
            serde_json::to_string_pretty(&json!([
                {
                    "id": "zhipu-glm",
                    "appType": "claude",
                    "name": "Zhipu GLM",
                    "settingsConfig": {
                        "env": {
                            "ANTHROPIC_BASE_URL": "https://open.bigmodel.cn/api/anthropic",
                            "ANTHROPIC_AUTH_TOKEN": "sk-glm-new",
                            "ANTHROPIC_MODEL": "glm-5.4",
                            "ANTHROPIC_DEFAULT_OPUS_MODEL": "glm-5.4"
                        }
                    }
                },
                {
                    "id": "claude-official",
                    "appType": "claude",
                    "name": "Claude Official",
                    "settingsConfig": { "env": {} }
                }
            ]))
            .unwrap(),
        )
        .unwrap();

        let base = Some(json!({
            "permissions": { "allow": ["Read"] },
            "env": {
                "ANTHROPIC_BASE_URL": "https://stale.example/anthropic",
                "ANTHROPIC_AUTH_TOKEN": "sk-stale",
                "ANTHROPIC_DEFAULT_FABLE_MODEL": "stale-fable",
                "CUSTOM_KEEP": "yes"
            }
        }));

        // 1. Custom provider replaces stale ANTHROPIC_* keys, keeps non-ANTHROPIC env & permissions,
        //    and blanks absent routing keys so ~/.claude/settings.json cannot bleed through.
        let custom = apply_claude_terminal_provider_settings(
            base.clone(),
            &providers_path,
            &json!({"cli": "claude", "provider": "zhipu-glm"}),
        )
        .unwrap();
        assert_eq!(custom["permissions"]["allow"], json!(["Read"]));
        assert_eq!(custom["env"]["CUSTOM_KEEP"], json!("yes"));
        assert_eq!(
            custom["env"]["ANTHROPIC_BASE_URL"],
            json!("https://open.bigmodel.cn/api/anthropic")
        );
        assert_eq!(custom["env"]["ANTHROPIC_AUTH_TOKEN"], json!("sk-glm-new"));
        assert_eq!(custom["env"]["ANTHROPIC_MODEL"], json!("glm-5.4"));
        assert_eq!(custom["env"]["ANTHROPIC_DEFAULT_FABLE_MODEL"], json!(""));
        assert_eq!(custom["env"]["ANTHROPIC_API_KEY"], json!(""));

        // 2. Official provider clears third-party ANTHROPIC_* overrides and blanks routing keys.
        let official = apply_claude_terminal_provider_settings(
            base.clone(),
            &providers_path,
            &json!({"cli": "claude", "provider": "claude-official"}),
        )
        .unwrap();
        assert_eq!(official["env"]["CUSTOM_KEEP"], json!("yes"));
        assert_eq!(official["env"]["ANTHROPIC_BASE_URL"], json!(""));
        assert_eq!(official["env"]["ANTHROPIC_AUTH_TOKEN"], json!(""));
        assert_eq!(official["env"]["ANTHROPIC_MODEL"], json!(""));

        // 3. Default / absent provider leaves base settings untouched.
        assert!(apply_claude_terminal_provider_settings(
            base,
            &providers_path,
            &json!({"cli": "claude", "provider": "_default_"}),
        )
        .is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
