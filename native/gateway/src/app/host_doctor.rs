//! Process-local Session Doctor & Environment Doctor powered by `multicc-aux-agent`.
//!
//! Combines fast initial host/session observation snapshots (so simple issues resolve
//! in 1 turn with minimal tokens) with multi-turn `read` + `diagnose` + optional scoped
//! `autofix` tool execution over `AuxHttpSession`.
use super::{aux_transport, App};
use multicc_aux_agent::{
    diagnose::{
        env_doctor_system_prompt, parse_doctor_report, session_doctor_system_prompt,
        DOCTOR_MAX_TOKENS_PER_TURN, DOCTOR_MAX_TOTAL_TOKENS, ENV_DOCTOR_MAX_TURNS,
        SESSION_DOCTOR_AUTOFIX_MAX_TURNS, SESSION_DOCTOR_MAX_TURNS,
    },
    run_agent,
    tools::redact_secrets,
    AgentConfig, AgentEvent, AgentProfile, AuxSessionBackend, Message,
};
use multicc_core::{
    chat_history_file, host_ops_routes::Route, provider_catalog_snapshot::aux_provider,
    public_safety::sanitize_public_text,
};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tokio::{
    sync::{mpsc, oneshot, watch},
    task::JoinHandle,
};

#[derive(Default)]
pub(crate) struct Doctors(Mutex<State>);

#[derive(Default)]
struct State {
    closing: bool,
    runs: VecDeque<Run>,
}

struct Run {
    id: String,
    target: Option<String>,
    dto: Value,
    cancel: Option<oneshot::Sender<()>>,
    worker: Option<JoinHandle<()>>,
}

struct DoctorOutcome {
    report: Value,
    complete: bool,
    turns: usize,
    actions: Vec<Value>,
}

fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn failure(status: u16, code: &str, error: &str) -> Value {
    json!({"ok":false,"status":status,"code":code,"error":error})
}

impl Doctors {
    pub(crate) async fn shutdown(&self) {
        let workers = {
            let mut state = self.0.lock().expect("doctor state");
            state.closing = true;
            state
                .runs
                .iter_mut()
                .filter_map(|run| {
                    if let Some(cancel) = run.cancel.take() {
                        let _ = cancel.send(());
                    }
                    run.worker.take()
                })
                .collect::<Vec<_>>()
        };
        for worker in workers {
            let _ = worker.await;
        }
    }

    pub(super) fn result(&self, route: Route, input: &Value) -> Value {
        let id = input.as_str().unwrap_or_default();
        let mut state = self.0.lock().expect("doctor state");
        if route == Route::SessionDoctorList {
            return json!(state
                .runs
                .iter()
                .rev()
                .filter(|run| run.target.as_deref() == Some(id))
                .take(10)
                .map(|run| &run.dto)
                .collect::<Vec<_>>());
        }
        let is_session = matches!(route, Route::DoctorRun | Route::DoctorCancel);
        let task = state
            .runs
            .iter_mut()
            .find(|run| run.id == id && run.target.is_some() == is_session);
        match route {
            Route::DoctorRun | Route::EnvDoctorRun => {
                task.map(|run| run.dto.clone()).unwrap_or_default()
            }
            Route::DoctorCancel | Route::EnvDoctorCancel => {
                let sent = task.is_some_and(|run| {
                    if let Some(cancel) = run.cancel.take() {
                        let _ = cancel.send(());
                        true
                    } else {
                        run.dto["status"] == "running"
                    }
                });
                json!(sent)
            }
            _ => unreachable!("doctor result route"),
        }
    }

    pub(super) async fn start(&self, app: &Arc<App>, route: Route, input: Value) -> Value {
        let session = route == Route::SessionDoctorStart;
        let target = if session {
            input["sessionId"].as_str().map(str::to_owned)
        } else {
            None
        };
        let failure_text = input["error"].as_str().unwrap_or_default().trim();
        if !session && failure_text.is_empty() {
            return failure(400, "INVALID", "error text required");
        }
        let record = if let Some(id) = target.as_deref() {
            match crate::ws_chat_native::lifecycle::read_record(app, id).await {
                Ok(record) if !record.is_null() && record["taskExecutionSlot"] != true => {
                    Some(record)
                }
                Ok(_) => return failure(404, "NOT_FOUND", "session not found"),
                Err(_) => return failure(500, "INTERNAL", "could not read sessions"),
            }
        } else {
            None
        };
        let root = app.data_root.clone();
        let home = app.home_dir.clone();
        let prepared = tokio::task::spawn_blocking(move || {
            let cfg = aux_transport::config(&root);
            cfg["protocol"]
                .as_str()
                .zip(cfg["providerId"].as_str())
                .is_some_and(|(protocol, provider)| {
                    aux_provider(&root, &home, protocol, provider).is_ok()
                })
        })
        .await;
        let available = match prepared {
            Ok(available) => available,
            Err(_) => return failure(500, "INTERNAL", "could not initialize diagnosis"),
        };

        let mut state = self.0.lock().expect("doctor state");
        if state.closing {
            return failure(503, "SERVER_SHUTTING_DOWN", "server is shutting down");
        }
        if let Some(run) = state
            .runs
            .iter()
            .find(|run| run.target == target && run.dto["status"] == "running")
        {
            return json!({"ok":true,"runId":run.id,"reused":true});
        }
        if !available {
            return failure(503, "AUX_UNAVAILABLE", "未配置可用的 Aux Provider");
        }
        let mut entropy = [0; 6];
        if getrandom::fill(&mut entropy).is_err() {
            return failure(500, "INTERNAL", "could not reserve diagnostic run");
        }
        let prefix = if session { "doc" } else { "env" };
        let hex = entropy
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let id = format!("{prefix}_{hex}");
        let mut dto = json!({"id":id,"status":"running","startedAt":now(),"finishedAt":null});
        if session {
            dto["sessionId"] = json!(target);
            dto["autofix"] = json!(input["autofix"] == true);
            dto["events"] = json!([]);
            dto["actions"] = json!([]);
        } else {
            dto["steps"] = json!([]);
        }
        dto["turns"] = json!(0);
        dto["report"] = Value::Null;
        dto["error"] = Value::Null;
        let (cancel, cancelled) = oneshot::channel();
        let worker = tokio::spawn(diagnose(app.clone(), id.clone(), input, record, cancelled));
        state.runs.push_back(Run {
            id: id.clone(),
            target,
            dto,
            cancel: Some(cancel),
            worker: Some(worker),
        });
        let limit = if session { 50 } else { 10 };
        while state
            .runs
            .iter()
            .filter(|run| run.target.is_some() == session)
            .count()
            > limit
        {
            if let Some(index) = state
                .runs
                .iter()
                .position(|run| run.target.is_some() == session && run.dto["status"] != "running")
            {
                state.runs.remove(index);
            } else {
                break;
            }
        }
        json!({"ok":true,"runId":id})
    }

    fn update(&self, id: &str, edit: impl FnOnce(&mut Run)) {
        let mut state = self.0.lock().expect("doctor state");
        if let Some(run) = state.runs.iter_mut().find(|run| run.id == id) {
            edit(run);
        }
    }

    fn step(&self, id: &str, name: &str) {
        self.update(id, |run| {
            let (field, event) = if run.target.is_some() {
                ("events", json!({"type":"tool","name":name,"at":now()}))
            } else {
                ("steps", json!({"name":name,"at":now()}))
            };
            if let Some(events) = run.dto[field].as_array_mut() {
                events.push(event);
            }
        });
    }
}

async fn diagnose(
    app: Arc<App>,
    id: String,
    input: Value,
    record: Option<Value>,
    mut cancelled: oneshot::Receiver<()>,
) {
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let outcome = tokio::select! {
        biased;
        _ = &mut cancelled => {
            let _ = cancel_tx.send(true);
            None
        }
        answer = collect_and_report(&app, &id, &input, record, cancel_rx) => Some(answer),
    };
    app.host_doctors.update(&id, |run| {
        run.cancel = None;
        run.dto["finishedAt"] = json!(now());
        match outcome {
            None => run.dto["status"] = json!("cancelled"),
            Some(Err(error)) if error == "cancelled" => run.dto["status"] = json!("cancelled"),
            Some(Err(error)) => {
                run.dto["status"] = json!("error");
                run.dto["error"] =
                    json!(sanitize_public_text(Some(&error), "doctor request failed"));
            }
            Some(Ok(done)) => {
                run.dto["status"] = json!(if done.complete { "done" } else { "incomplete" });
                run.dto["turns"] = json!(done.turns.max(1));
                if run.target.is_some() {
                    run.dto["actions"] = json!(done.actions);
                }
                run.dto["report"] = done.report;
                if run.target.is_some() && run.dto["report"]["fixed"] != true {
                    run.dto["issue"] = issue(&run.dto, &app.home_dir);
                }
            }
        }
    });
}

async fn collect_and_report(
    app: &Arc<App>,
    id: &str,
    input: &Value,
    record: Option<Value>,
    cancel_rx: watch::Receiver<bool>,
) -> Result<DoctorOutcome, String> {
    let reported = if record.is_some() {
        &input["note"]
    } else {
        &input["error"]
    };
    let reported = sanitize_public_text(reported.as_str(), "unspecified issue");
    let mut facts = json!({
        "platform": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "backend": "rust",
        "version": env!("CARGO_PKG_VERSION"),
    });
    let session = record.is_some();
    let autofix = session && input["autofix"] == true;
    let package_root = app
        .public_dir
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| app.data_root.clone());

    let mut diag_cwd = package_root.clone();
    let mut allowed_edit_roots: Vec<PathBuf> = Vec::new();
    let mut session_id_opt: Option<String> = None;
    let mut can_run_sudo_here = false;

    if let Some(record) = record {
        app.host_doctors.step(id, "session_info");
        facts["session"] = json!({
            "cli": record["cli"],
            "kind": record["kind"],
            "type": record["type"],
            "model": record["model"],
            "providerId": record["providerId"],
            "workspaceState": record["workspaceState"],
        });
        let session_id = input["sessionId"].as_str().unwrap_or_default().to_owned();
        session_id_opt = Some(session_id.clone());

        if let Some(wt) = record["worktreePath"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let wt_path = PathBuf::from(wt);
            if wt_path.is_dir() {
                diag_cwd = wt_path.clone();
                if autofix {
                    allowed_edit_roots.push(wt_path);
                }
            }
        } else if let Some(cwd_raw) = record["cwd"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let p = PathBuf::from(cwd_raw);
            if p.is_dir() {
                diag_cwd = p.clone();
            }
        }
        if autofix && package_root.is_dir() {
            allowed_edit_roots.push(package_root.clone());
        }

        let ws_root = app.data_root.clone();
        let ws_session = session_id.clone();
        let ws_record = record.clone();
        facts["workspace"] =
            tokio::task::spawn_blocking(move || workspace_facts(&ws_root, &ws_session, &ws_record))
                .await
                .map_err(|_| "could not inspect workspace state")?;

        app.host_doctors.step(id, "chat_tail");
        let root = app.data_root.clone();
        facts["transcript"] =
            tokio::task::spawn_blocking(move || transcript_facts(&root, &session_id))
                .await
                .map_err(|_| "could not inspect transcript")?;
    } else {
        app.host_doctors.step(id, "get_env_snapshot");
        let (commands, account) = tokio::task::spawn_blocking(|| {
            (
                command_facts(),
                multicc_aux_agent::tools::diagnose::probe_host_privileges(),
            )
        })
        .await
        .map_err(|_| "could not inspect PATH")?;
        can_run_sudo_here = account["isRoot"] == true || account["passwordlessSudo"] == true;
        facts["commands"] = commands;
        facts["account"] = account;

        if let Some(path) = input["path"]
            .as_str()
            .map(str::trim)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
        {
            app.host_doctors.step(id, "inspect_path");
            if path.is_dir() {
                diag_cwd = path.clone();
            } else if let Some(parent) = path.parent().filter(|p| p.is_dir()) {
                diag_cwd = parent.to_path_buf();
            }
            facts["target"] = match tokio::fs::metadata(&path).await {
                Ok(metadata) => {
                    json!({
                        "exists": true,
                        "directory": metadata.is_dir(),
                        "readOnly": metadata.permissions().readonly(),
                    })
                }
                Err(err) => json!({"exists": false, "error": err.kind().to_string()}),
            };
        }
        if let Some(fix) = input["fix"].as_str().filter(|s| !s.is_empty()) {
            facts["repairCode"] = json!(sanitize_public_text(Some(fix), "unavailable"));
        }
        if let Some(recent) = input["recent"].as_array() {
            facts["recentExitCodes"] = json!(recent
                .iter()
                .take(3)
                .filter_map(|step| step["exitCode"].as_i64())
                .collect::<Vec<_>>());
        }
    }

    let language = if !session && input["lang"] == "en" {
        "English"
    } else {
        "Simplified Chinese"
    };
    let system = if session {
        session_doctor_system_prompt(language, autofix)
    } else {
        env_doctor_system_prompt(language)
    };
    let prompt = json!({"reportedIssue": reported, "observations": facts}).to_string();

    app.host_doctors.step(id, "analyze");

    let aux_session = aux_transport::AuxHttpSession::connect_from_config(
        app.data_root.clone(),
        app.home_dir.clone(),
    )
    .await?;
    let secrets = aux_transport::collect_target_secrets(aux_session.target());
    let backend = AuxSessionBackend::new(aux_session);

    let profile = if autofix {
        AgentProfile::DiagnoseFix
    } else {
        AgentProfile::Diagnose
    };
    let max_turns = if !session {
        ENV_DOCTOR_MAX_TURNS
    } else if autofix {
        SESSION_DOCTOR_AUTOFIX_MAX_TURNS
    } else {
        SESSION_DOCTOR_MAX_TURNS
    };

    let cfg = AgentConfig {
        cwd: diag_cwd,
        profile,
        system_prompt: Some(system),
        max_turns,
        max_tokens_per_turn: DOCTOR_MAX_TOKENS_PER_TURN,
        max_total_tokens: Some(DOCTOR_MAX_TOTAL_TOKENS),
        turn_timeout_ms: 90_000,
        command_timeout_ms: 15_000,
        disable_thinking: false,
        temperature: None,
        compact_after_turns: 1,
        compact_threshold_chars: 500,
        trace_path: None,
        data_root: Some(app.data_root.clone()),
        home_dir: Some(app.home_dir.clone()),
        package_root: Some(package_root),
        session_id: session_id_opt,
        allowed_edit_roots,
        redactions: secrets.clone(),
    };

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let app_for_events = app.clone();
    let run_id_for_events = id.to_owned();
    let forwarder = tokio::spawn(async move {
        while let Some(ev) = ev_rx.recv().await {
            if let AgentEvent::ToolStart {
                name, arguments, ..
            } = ev
            {
                let step_name = match name.as_str() {
                    "diagnose" => arguments["action"]
                        .as_str()
                        .map(|a| format!("diagnose:{a}"))
                        .unwrap_or(name),
                    "autofix" => arguments["action"]
                        .as_str()
                        .map(|a| format!("autofix:{a}"))
                        .unwrap_or(name),
                    _ => name,
                };
                app_for_events
                    .host_doctors
                    .step(&run_id_for_events, &step_name);
            }
        }
    });

    let out = run_agent(
        &backend,
        vec![Message::User { text: prompt }],
        &cfg,
        Some(cancel_rx),
        Some(ev_tx),
    )
    .await?;
    let _ = forwarder.await;

    let autofix_applied = !out.actions.is_empty();
    let (report, complete) = parse_doctor_report(
        &out.text,
        session,
        autofix_applied,
        can_run_sudo_here,
        &secrets,
    );
    let actions = out
        .actions
        .iter()
        .map(|a| a.to_json())
        .collect::<Vec<Value>>();

    Ok(DoctorOutcome {
        report,
        complete,
        turns: out.turns,
        actions,
    })
}

fn command_facts() -> Value {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut found = json!({});
    for name in ["git", "node", "npm", "python3", "claude", "codex"] {
        found[name] = json!(std::env::split_paths(&path).any(|dir| {
            dir.join(name).is_file() || (cfg!(windows) && dir.join(format!("{name}.exe")).is_file())
        }));
    }
    found
}

fn issue(run: &Value, home: &Path) -> Value {
    let default_repo = "lsjwzh/MultiCC";
    let configured = std::env::var("MULTICC_DOCTOR_ISSUE_REPO").ok();
    let repo = configured
        .as_deref()
        .filter(|name| {
            let Some((owner, repo)) = name.split_once('/') else {
                return false;
            };
            [owner, repo].iter().all(|part| {
                !part.is_empty()
                    && *part != "."
                    && *part != ".."
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            })
        })
        .unwrap_or(default_repo);
    let redact = |text: &str| {
        let home = home.to_string_lossy();
        if home.is_empty() || home == "/" {
            text.to_owned()
        } else {
            text.replace(home.as_ref(), "~")
        }
    };
    let report = &run["report"];
    let summary = redact(report["summary"].as_str().unwrap_or_default());
    let cause = redact(report["rootCause"].as_str().unwrap_or_default());
    let title = multicc_core::js::utf16_prefix(&format!("[会话医生] {summary}"), 120);
    let mut body = format!("## 现象\n{summary}\n\n## 根因（会话医生判断）\n{cause}");
    for (field, heading) in [("evidence", "证据"), ("nextSteps", "待处理")] {
        if let Some(items) = report[field].as_array().filter(|v| !v.is_empty()) {
            body.push_str(&format!("\n\n## {heading}"));
            for item in items.iter().filter_map(Value::as_str) {
                body.push_str(&format!("\n- {}", redact(item)));
            }
        }
    }
    body.push_str(&format!(
        "\n\n## 环境\n- MultiCC Rust: {} / {} / {}\n",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH
    ));
    let truncated = body.encode_utf16().count() > 5500;
    let url_body = multicc_core::js::utf16_prefix(&body, 5500);
    let mut url = url::Url::parse(&format!("https://github.com/{repo}/issues/new"))
        .expect("validated repository path");
    url.query_pairs_mut()
        .append_pair("title", &title)
        .append_pair("body", &url_body)
        .append_pair("labels", "session-doctor");
    json!({"repo":repo,"title":title,"body":body,"url":url.as_str(),"truncated":truncated})
}

fn workspace_facts(root: &Path, id: &str, record: &Value) -> Value {
    let declared = record["worktreePath"].as_str().unwrap_or_default();
    if declared.is_empty() {
        return json!({
            "workspaceState": record["workspaceState"],
            "worktreeConfigured": false,
        });
    }
    let declared_path = Path::new(declared);
    let worktree_exists = declared_path.is_dir();
    let canonical = declared_path
        .canonicalize()
        .ok()
        .map(|path| path.to_string_lossy().into_owned());
    let db = root.join("task-shells.sqlite");
    let store = db
        .to_str()
        .and_then(|path| multicc_core::task_store::TaskStore::open(path).ok());
    let Some(store) = store else {
        return json!({
            "workspaceState": record["workspaceState"],
            "worktreeConfigured": true,
            "worktreeExists": worktree_exists,
            "storeAvailable": false,
        });
    };
    let binding = store
        .delivery_record("workspace:binding", id)
        .unwrap_or(Value::Null);
    let workspace_id = binding["workspaceId"].as_str().unwrap_or_default();
    let ws = if workspace_id.is_empty() {
        Value::Null
    } else {
        store
            .delivery_record("workspace:record", workspace_id)
            .unwrap_or(Value::Null)
    };
    let lease = if workspace_id.is_empty() {
        Value::Null
    } else {
        store
            .delivery_record("workspace:lease", workspace_id)
            .unwrap_or(Value::Null)
    };
    let recorded_path = ws["path"].as_str();
    let path_matches_canonical = canonical
        .as_deref()
        .zip(recorded_path)
        .map(|(canon, rec)| canon == rec);
    let path_matches_case_insensitive = canonical
        .as_deref()
        .zip(recorded_path)
        .map(|(canon, rec)| canon.eq_ignore_ascii_case(rec));
    json!({
        "workspaceState": record["workspaceState"],
        "worktreeConfigured": true,
        "worktreeExists": worktree_exists,
        "storeAvailable": true,
        "bindingExists": !binding.is_null(),
        "recordExists": !ws.is_null(),
        "residency": ws["residency"],
        "dirMatches": !ws.is_null() && ws["dirId"] == record["dirId"],
        "pathMatchesCanonical": path_matches_canonical,
        "pathMatchesCaseInsensitive": path_matches_case_insensitive,
        "leaseState": lease["state"],
    })
}

fn transcript_facts(root: &Path, id: &str) -> Value {
    if chat_history_file::safe_stem(id.encode_utf16()) != id {
        return json!({"available":false});
    }
    let path = chat_history_file::transcript_path(&root.join("chat_history"), id);
    let Ok(meta) = std::fs::metadata(&path) else {
        return json!({"available":false});
    };
    if !meta.is_file() || meta.len() > 4 * 1024 * 1024 {
        return json!({"available":true,"bytes":meta.len()});
    }
    match chat_history_file::read_transcript(&path) {
        Ok(rows) => {
            let tail = rows
                .iter()
                .rev()
                .take(8)
                .map(|row| {
                    let projected = multicc_core::js::serde::to_serde(row);
                    let preview: String = projected["text"]
                        .as_str()
                        .or_else(|| projected["content"].as_str())
                        .or_else(|| projected["message"].as_str())
                        .unwrap_or("")
                        .chars()
                        .take(240)
                        .collect();
                    json!({
                        "role": projected["role"],
                        "type": projected["type"],
                        "partial": projected["partial"] == true,
                        "error": multicc_core::js::serde::truthy(&projected["error"]),
                        "preview": redact_secrets(&preview, &[]),
                    })
                })
                .collect::<Vec<_>>();
            json!({"available":true,"messages":rows.len(),"lastRowsNewestFirst":tail})
        }
        Err(_) => json!({"available":true,"readError":true}),
    }
}
