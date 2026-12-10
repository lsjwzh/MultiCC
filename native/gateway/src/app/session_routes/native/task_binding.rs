//! Task-bound session allocation, rebinding, and destruction for `session_routes::native`.

use std::path::Path;

use multicc_core::{
    cli_capability, cli_switch,
    js::{self, JsString, JsValue as V},
    session_records::{iso_timestamp_now, RecordTables},
};
use serde_json::{json, Value};

use crate::app::session_routes::{TaskSessionAllocation, TaskSessionBinding, TaskSessionRequest};
use crate::app::task_shell::task_rule;
use crate::app::App;
use crate::ws_chat_native::lifecycle as owner;

use super::{
    blocking, checkout, cleanup_session_history, directory_cleanup_reserves_id, git,
    initialize_configuration, is_not_found,
};

struct TaskIdentity {
    task_id: String,
    session_id: String,
    dir_id: String,
}

impl TaskIdentity {
    fn checked(binding: TaskSessionBinding<'_>) -> Result<Self, String> {
        let task_id = binding.task_id;
        if task_id.is_empty()
            || task_id.len() > 160
            || !task_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_.:-".contains(&byte))
            || binding.session_id.len() > 160
            || owner::check_id(binding.session_id).is_err()
            || !multicc_core::session_git::valid_dir_id(binding.dir_id)
        {
            return Err(task_rule(
                "invalid_execution_identity",
                400,
                "Invalid task, session or directory ID",
                None,
            ));
        }
        Ok(Self {
            task_id: task_id.to_owned(),
            session_id: binding.session_id.to_owned(),
            dir_id: binding.dir_id.to_owned(),
        })
    }

    fn check_session(&self, record: &Value) -> Result<(), String> {
        if record["id"] != self.session_id
            || record["dirId"] != self.dir_id
            || record["kind"] != "chat"
            || record["taskExecutionSlot"] == true
            || js::serde::truthy(&record["experimentalMode"])
            || matches!(
                record["type"].as_str(),
                Some("aux" | "gateway" | "commander")
            )
        {
            return Err(self.conflict());
        }
        Ok(())
    }

    fn conflict(&self) -> String {
        task_rule(
            "execution_identity_conflict",
            409,
            "Session does not belong to the reserved task and directory",
            None,
        )
    }
}

#[allow(dead_code)]
// kept: not reachable from the Rust front door yet; wiring lands with the remaining no-node batches
pub(in crate::app::session_routes) async fn allocate_task_session(
    app: &App,
    request: TaskSessionRequest<'_>,
) -> Result<TaskSessionAllocation, String> {
    let identity = TaskIdentity::checked(request.binding)?;
    if identity.session_id
        != format!(
            "task-{}",
            identity
                .task_id
                .strip_prefix("tsk_")
                .unwrap_or(&identity.task_id)
        )
    {
        return Err(identity.conflict());
    }
    let title = js::js_trim(request.title).to_owned();
    if title.is_empty() || title.encode_utf16().count() > 120 || !request.runtime.is_object() {
        return Err(task_rule(
            "invalid_configuration",
            400,
            "A title and runtime configuration are required",
            None,
        ));
    }
    if request.workspace_base_commit.is_some_and(|commit| {
        !matches!(commit.len(), 40 | 64) || !commit.bytes().all(|byte| byte.is_ascii_hexdigit())
    }) {
        return Err(task_rule(
            "invalid_configuration",
            400,
            "Invalid workspace base commit",
            None,
        ));
    }
    if request
        .workspace_owner_session_id
        .is_some_and(|id| owner::check_id(id).is_err() || id == identity.session_id)
    {
        return Err(task_rule(
            "invalid_execution_identity",
            400,
            "Invalid workspace owner session ID",
            None,
        ));
    }
    let workspace_owner = request.workspace_owner_session_id.map(str::to_owned);
    let base_commit = request.workspace_base_commit.map(str::to_owned);
    let assignee = request.assignee_employee_id.map(str::to_owned);
    let assignee_snapshot = request.assignee_snapshot.cloned();
    let root = app.data_root.clone();
    let home = app.home_dir.clone();
    let mut runtime = request.runtime.clone();
    runtime
        .as_object_mut()
        .ok_or("invalid task runtime")?
        .remove("label");
    owner::write_records(app, move |records| {
        owner::transact_session(records, "task-shell.allocate-session", &identity.session_id, |tables| {
            let dir = tables.directories.get(&JsString::from(identity.dir_id.as_str()))
                .map(js::to_serde).ok_or_else(|| task_rule("directory_missing", 404, "Task directory not found", None))?;
            let key = JsString::from(identity.session_id.as_str());
            if let Some(row) = tables.sessions.get(&key) {
                let record = js::to_serde(row);
                identity.check_session(&record)?;
                if record["taskBoundTaskId"] != identity.task_id
                    || record["workspaceOwnerSessionId"].as_str() != workspace_owner.as_deref()
                {
                    return Err(identity.conflict());
                }
                let baseline = task_workspace_baseline(&dir, &record)?;
                return Ok(TaskSessionAllocation { record, baseline, reused: true });
            }
            if directory_cleanup_reserves_id(tables, &identity.session_id) {
                return Err(task_rule("session_cleanup_pending", 409, "Session resource cleanup is still pending", None));
            }
            if tables.sessions.values().any(|row| row.get("taskBoundTaskId") == Some(&V::from(identity.task_id.as_str()))) {
                return Err(identity.conflict());
            }
            let cli = runtime["cli"].as_str().filter(|cli| !cli.is_empty()).unwrap_or("claude");
            if !cli_switch::SUPPORTED_CHAT_CLIS.contains(&cli) {
                return Err(task_rule("invalid_configuration", 400, "Unsupported CLI", None));
            }
            let live_cli = cli_capability::name_of(cli);
            let cli = live_cli.as_str();
            let (_, path, branch, _) = checkout(&dir, &identity.session_id)?;
            let shared = match workspace_owner.as_deref() {
                Some(owner_id) => {
                    let source = tables.sessions.get(&JsString::from(owner_id)).map(js::to_serde)
                        .ok_or_else(|| task_rule("shell_workspace_unavailable", 409, "Workspace owner session not found", None))?;
                    if source["dirId"] != identity.dir_id || source["kind"] != "chat"
                        || source["taskExecutionSlot"] == true || js::serde::truthy(&source["workspaceOwnerSessionId"])
                        || !matches!(source["workspaceState"].as_str(), None | Some("awake"))
                    {
                        return Err(task_rule("shell_workspace_unavailable", 409, "Shared workspace is unavailable", None));
                    }
                    let baseline = task_workspace_baseline(&dir, &source)?.ok_or_else(|| {
                        task_rule("shell_workspace_unavailable", 409, "Shared workspace is unavailable", None)
                    })?;
                    Some((source, baseline))
                }
                None => None,
            };
            let now = iso_timestamp_now();
            let mut record = json!({"id":identity.session_id,"dirId":identity.dir_id,"taskBoundTaskId":identity.task_id,
                "kind":"chat","cli":cli,"cliSessionId":null,"label":null,"model":null,"provider":null,"providerSelection":null,
                "effort":null,"agent":null,"streaming":cli_capability::is_resident(cli),"autoContinue":true,
                "createdAt":now,"lastWorkAt":now,"workspaceBaseCommit":base_commit,
                "workspaceOwnerSessionId":workspace_owner,"workspaceState":if shared.is_some() { "awake" } else { "planned" },
                "worktreePath":path,"branch":branch});
            let baseline = shared.map(|(source, baseline)| {
                record["worktreePath"] = source["worktreePath"].clone();
                record["branch"] = source["branch"].clone();
                baseline
            });
            if let Some(assignee) = &assignee {
                record["assigneeEmployeeId"] = json!(assignee);
                record["assigneeSnapshot"] = json!(assignee_snapshot);
            }
            initialize_configuration(&root, &home, &mut record, &runtime)?;
            record["label"] = json!(title);
            tables.sessions.insert(js::from_serde(&record))?;
            Ok(TaskSessionAllocation { record, baseline, reused: false })
        })
    })
    .await.map_err(task_session_error)
}

#[allow(dead_code)]
// kept: not reachable from the Rust front door yet; wiring lands with the remaining no-node batches
fn task_workspace_baseline(dir: &Value, record: &Value) -> Result<Option<Value>, String> {
    if !matches!(record["workspaceState"].as_str(), None | Some("awake")) {
        return Ok(None);
    }
    let unavailable = || {
        task_rule(
            "shell_workspace_unavailable",
            409,
            "Workspace checkout is unavailable",
            None,
        )
    };
    let path = record["worktreePath"]
        .as_str()
        .map(Path::new)
        .filter(|path| path.is_dir())
        .ok_or_else(unavailable)?;
    let branch = record["branch"]
        .as_str()
        .filter(|branch| !branch.is_empty())
        .ok_or_else(unavailable)?;
    let root = dir["path"]
        .as_str()
        .map(Path::new)
        .ok_or_else(unavailable)?;
    let common = |cwd: &Path| {
        git(cwd, &["rev-parse", "--git-common-dir"])
            .ok()
            .and_then(|path| cwd.join(path).canonicalize().ok())
    };
    let common_dir = common(root).ok_or_else(unavailable)?;
    let branch_ref = format!("refs/heads/{branch}");
    if common(path).as_ref() != Some(&common_dir)
        || git(path, &["symbolic-ref", "--quiet", "HEAD"])
            .ok()
            .as_deref()
            != Some(branch_ref.as_str())
    {
        return Err(unavailable());
    }
    let commit = git(path, &["rev-parse", "--verify", "HEAD"]).map_err(|_| unavailable())?;
    Ok(Some(
        json!({"commit":commit,"branch":branch,"baseBranch":dir["baseBranch"],"worktreePath":path}),
    ))
}

pub(in crate::app::session_routes) async fn change_task_binding(
    app: &App,
    binding: TaskSessionBinding<'_>,
    attach: bool,
) -> Result<bool, String> {
    let identity = TaskIdentity::checked(binding)?;
    let session = identity.session_id.clone();
    let result = owner::change_task_link(app, &session, move |tables, row| {
        identity.check_session(row)?;
        let bound = row["taskBoundTaskId"].as_str().filter(|id| !id.is_empty());
        if bound.is_some_and(|id| id != identity.task_id) {
            return Err(identity.conflict());
        }
        if attach {
            if tables
                .directories
                .get(&JsString::from(identity.dir_id.as_str()))
                .is_none()
            {
                return Err(task_rule(
                    "directory_missing",
                    404,
                    "Task directory not found",
                    None,
                ));
            }
            if bound.is_some() {
                return Ok(false);
            }
            if tables.sessions.values().any(|record| {
                record.get("taskBoundTaskId") == Some(&V::from(identity.task_id.as_str()))
            }) {
                return Err(identity.conflict());
            }
            row["taskBoundTaskId"] = json!(identity.task_id);
            return Ok(true);
        }
        if bound.is_none() {
            return Ok(false);
        }
        if js::serde::truthy(&row["workspaceOwnerSessionId"]) || row["workspaceState"] == "planned"
        {
            return Err(task_rule(
                "task_execution_workspace_required",
                409,
                "Restore an independent workspace or destroy this execution session",
                None,
            ));
        }
        let fields = row.as_object_mut().ok_or("invalid session record")?;
        fields.remove("taskBoundTaskId");
        if fields
            .get("taskState")
            .is_some_and(|state| state["taskId"] == identity.task_id)
        {
            fields.insert(
                "taskState".into(),
                js::to_serde(&multicc_core::session_records::task_state_defaults()),
            );
        }
        Ok(true)
    })
    .await;
    match result {
        Err(error) if !attach && is_not_found(&error) => Ok(false),
        other => other.map_err(task_session_error),
    }
}

/// Complete the task owner's prepared deletion while the session is paused.
/// The task owner keeps its deletion barrier until this operation settles.
pub(crate) async fn destroy_task_session(
    app: &App,
    id: &str,
    pause: &owner::PausedSession,
    validate: impl FnOnce(&Value, &RecordTables) -> Result<(), String> + Send + 'static,
) -> Result<(), String> {
    let root = app.data_root.clone();
    let session = id.to_owned();
    owner::remove(
        app,
        id,
        pause,
        None,
        move |row, tables| validate(row, tables),
        move |(), _| async move {
            blocking(move || {
                cleanup_session_history(&root, &session)?;
                multicc_core::task_domain::message_search::remove(&root, &session)
            })
            .await
        },
    )
    .await
}

fn task_session_error(error: String) -> String {
    if error.starts_with("TASK_RULE:") {
        return error;
    }
    if is_not_found(&error) {
        return task_rule(
            if error == "directory not found" {
                "directory_missing"
            } else {
                "session_not_found"
            },
            404,
            &error,
            None,
        );
    }
    if error == "session is still active" {
        return task_rule("task_busy", 409, &error, None);
    }
    if error.starts_with("SESSION_COMMIT_UNCERTAIN") {
        return task_rule(
            "session_commit_uncertain",
            500,
            "Could not confirm the session commit",
            None,
        );
    }
    if error.starts_with("SESSION_REVISION_CONFLICT") || error.starts_with("STATE_WRITE_CONFLICT") {
        return task_rule(
            "session_revision_conflict",
            409,
            "Session changed concurrently",
            None,
        );
    }
    if let Some((status, body)) = error
        .strip_prefix("HTTP:")
        .and_then(|wire| wire.split_once(':'))
        .and_then(|(status, raw)| {
            Some((
                status.parse::<u16>().ok()?,
                serde_json::from_str::<Value>(raw).ok()?,
            ))
        })
    {
        let code = body["code"].as_str().unwrap_or(if status == 409 {
            "execution_conflict"
        } else {
            "invalid_configuration"
        });
        let message = body["error"].as_str().unwrap_or(code);
        return task_rule(code, status, message, Some(body.clone()));
    }
    eprintln!("[multicc-gateway] task execution session operation failed: {error}");
    task_rule(
        "session_operation_failed",
        500,
        "Task session operation failed",
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_identity_validation_rejects_bad_ids_and_accepts_valid_bindings() {
        let ok = TaskIdentity::checked(TaskSessionBinding {
            task_id: "tsk_abc-1.2:3",
            session_id: "sess_1",
            dir_id: "dir_1",
        });
        assert!(ok.is_ok());

        let bad_task = TaskIdentity::checked(TaskSessionBinding {
            task_id: "bad/id",
            session_id: "sess_1",
            dir_id: "dir_1",
        });
        assert!(bad_task.is_err());

        let bad_dir = TaskIdentity::checked(TaskSessionBinding {
            task_id: "tsk_1",
            session_id: "sess_1",
            dir_id: "",
        });
        assert!(bad_dir.is_err());
    }

    #[test]
    fn task_session_error_maps_not_found_and_active_to_expected_http_codes() {
        let parse_rule = |raw: String| -> Value {
            serde_json::from_str(
                raw.strip_prefix("TASK_RULE:")
                    .unwrap_or_else(|| panic!("expected TASK_RULE prefix: {raw}")),
            )
            .unwrap()
        };
        let not_found = parse_rule(task_session_error("session not found".into()));
        assert_eq!(not_found["status"], 404);
        assert_eq!(not_found["code"], "session_not_found");

        let active = parse_rule(task_session_error("session is still active".into()));
        assert_eq!(active["status"], 409);

        let conflict = parse_rule(task_session_error("SESSION_REVISION_CONFLICT: boom".into()));
        assert_eq!(conflict["status"], 409);
    }
}
