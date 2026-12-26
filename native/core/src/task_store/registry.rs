//! Shared shell registration and cursor updates for the gateway and host.
use super::{
    now,
    rules::{conflict, fail},
    text, Result, TaskStore,
};
use crate::{js, task_shell::chat::source_shell_id};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub(super) fn identifier(id: &str, field: &str) -> Result<()> {
    if id.is_empty()
        || id.len() > 160
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.:-".contains(&byte))
    {
        return Err(fail("invalid_input", &format!("invalid {field}"), 400));
    }
    Ok(())
}

fn truth(value: &Value) -> bool {
    js::serde::truthy(value)
}

fn standalone(record: &Value) -> bool {
    truth(&record["taskBoundTaskId"]) && !truth(&record["workspaceOwnerSessionId"])
}

fn supported(record: &Value, task_first: bool) -> bool {
    record["kind"] == "chat"
        && !truth(&record["taskExecutionSlot"])
        && !matches!(record["type"].as_str(), Some("aux" | "gateway"))
        && (task_first || record["type"] != "commander")
}

fn adopted_id(session: &str) -> String {
    let digest = format!(
        "{:x}",
        Sha256::digest(json!(["adopt", session]).to_string())
    );
    format!("tsk_{}", &digest[..32])
}

fn trim_title(value: &Value) -> String {
    let text = text(value).trim();
    if text.is_empty() {
        return String::new();
    }
    crate::js::JsString::from_rust_str(text)
        .truncate_units(120)
        .to_string_lossy()
}

fn runtime(record: &Value) -> Value {
    let fields = [
        "cli",
        "model",
        "provider",
        "providerSelection",
        "effort",
        "claudeWorkflow",
        "preferSubtasks",
        "agent",
    ];
    Value::Object(
        fields
            .into_iter()
            .filter_map(|key| record.get(key).map(|value| (key.to_owned(), value.clone())))
            .collect(),
    )
}

impl TaskStore {
    /// Read the current execution behind each visible session in one SQLite snapshot.
    pub fn session_list_targets(
        file: &std::path::Path,
        records: &serde_json::Map<String, Value>,
        visible: impl Fn(&Value) -> bool,
    ) -> Result<std::collections::HashMap<String, String>> {
        let targets = std::collections::HashMap::new();
        let Some(targets) = Self::with_pooled_reader(file, |store| {
            let mut targets = std::collections::HashMap::new();
            for (id, source) in records.iter().filter(|(_, row)| visible(row)) {
                let source_id = source_shell_id(id);
                let index = store.get("task-session", id)?;
                let task = store.get("task", text(&index["taskId"]))?;
                let mut shell = Value::Null;
                if !task.is_null() && !truth(&task["adopted"]) {
                    let owner = store.get("shell", text(&task["ownerShellId"]))?;
                    if owner.get("dirId") == source.get("dirId") {
                        shell = owner;
                    }
                }
                if shell.is_null() {
                    shell = store.get("shell", &source_id)?;
                }
                if shell.is_null() {
                    continue;
                }
                let selected = text(&shell["currentTaskId"]);
                let task = store.get("task", selected)?;
                if !selected.is_empty()
                    && (task.is_null()
                        || task.get("dirId") != shell.get("dirId")
                        || store
                            .get("link", &format!("{}:{selected}", text(&shell["id"])))?
                            .is_null())
                {
                    return Err("invalid shell cursor".into());
                }
                let target = if task["ready"] == true {
                    text(&task["sessionId"])
                } else {
                    text(&shell["sourceSessionId"])
                };
                if records.get(target).and_then(|r| r.get("dirId")) != shell.get("dirId") {
                    // A shell whose source session record is gone (e.g. the
                    // record was reclaimed while the shell survived) must not
                    // fail the whole session list; the caller already falls
                    // back to mapping the session to itself.
                    eprintln!(
                        "[multicc-gateway] session list skips shell {} for {id}: source session missing",
                        text(&shell["id"])
                    );
                    continue;
                }
                targets.insert(id.clone(), target.to_owned());
            }
            Ok(targets)
        })?
        else {
            return Ok(targets);
        };
        Ok(targets)
    }

    pub fn shell_record(&self, shell_id: &str) -> Result<Value> {
        identifier(shell_id, "shellId")?;
        let value = self.get("shell", shell_id)?;
        if value.is_null() {
            return Err(fail("shell_not_found", "shell_not_found", 404));
        }
        Ok(value)
    }

    pub fn select_chat_shell_target(&mut self, facts: &Value) -> Result<Value> {
        self.atomic(|store| {
            let shell_id = text(&facts["shellId"]);
            let mut shell = store.shell_record(shell_id)?;
            let id = text(&facts["taskId"]);
            identifier(id, "taskId")?;
            let standalone = shell
                .get("standalone")
                .map_or_else(|| standalone(&facts["record"]), truth);
            if standalone && truth(&shell["currentTaskId"]) && shell["currentTaskId"] != id {
                return Err(conflict("standalone_task_identity_locked"));
            }
            if store.get("link", &format!("{shell_id}:{id}"))?.is_null() {
                return Err(fail(
                    "task_not_linked",
                    "This task is not part of the conversation",
                    403,
                ));
            }
            let task = store.get("task", id)?;
            if task.is_null() || task.get("dirId") != shell.get("dirId") {
                return Err(fail("task_not_found", "Task not found", 404));
            }
            let indexed = &facts["indexed"];
            if facts["deleted"] == true {
                return Err(conflict("task_deleted"));
            }
            if truth(&indexed["deleting"]) {
                return Err(conflict("task_deleting"));
            }
            if indexed["status"] == "archived" {
                return Err(conflict("task_archived"));
            }
            let version = shell
                .get("cursorVersion")
                .filter(|value| truth(value))
                .cloned()
                .unwrap_or(json!(0));
            let expected = &facts["expectedCursorVersion"];
            if !expected.is_null() && version.as_f64() != Some(js::serde::js_to_number(expected)) {
                return Err(fail(
                    "stale_shell_cursor",
                    "The current task changed; refresh before choosing another one",
                    409,
                ));
            }
            if shell["currentTaskId"] == id {
                return Ok(json!({"ok":true,"taskId":id,"cursorVersion":version,"changed":false}));
            }
            let version = version
                .as_u64()
                .and_then(|n| n.checked_add(1))
                .filter(|n| *n <= 9_007_199_254_740_991)
                .ok_or_else(|| conflict("invalid_shell_cursor"))?;
            shell["currentTaskId"] = json!(id);
            shell["cursorVersion"] = json!(version);
            shell["cursorReceiptId"] = Value::Null;
            store.put("shell", shell_id, &shell)?;
            Ok(json!({"ok":true,"taskId":id,"cursorVersion":version,"changed":true}))
        })
    }

    pub fn resolve_chat_shell_task(&mut self, facts: &Value) -> Result<Value> {
        self.atomic(|store| {
            let shell_id = text(&facts["shellId"]);
            let mut shell = store.shell_record(shell_id)?;
            let task_id = text(&facts["taskId"]);
            identifier(task_id, "taskId")?;
            let indexed = &facts["indexed"];
            if facts["deleted"] == true {
                return Err(conflict("task_deleted"));
            }
            if truth(&indexed["deleting"]) {
                return Err(conflict("task_deleting"));
            }
            if indexed["status"] == "archived" {
                return Err(conflict("task_archived"));
            }
            if truth(&shell["standalone"])
                && truth(&shell["currentTaskId"])
                && shell["currentTaskId"] != task_id
            {
                return Err(conflict("standalone_task_identity_locked"));
            }
            let source = &facts["source"];
            if source.is_null() {
                return Err(conflict("source_session_missing"));
            }
            let indexed_session = &facts["indexedSession"];
            if !indexed_session.is_null() && indexed_session.get("dirId") != shell.get("dirId") {
                return Err(fail(
                    "project_mismatch",
                    "Tasks must belong to the same project",
                    403,
                ));
            }
            let mut task = store.get("task", task_id)?;
            if !task.is_null() {
                if task.get("dirId") != shell.get("dirId") {
                    return Err(fail(
                        "project_mismatch",
                        "Tasks must belong to the same project",
                        403,
                    ));
                }
                let mut owner = task["ownerShellId"].clone();
                if !truth(&owner) {
                    owner = store.link_by_task(task_id)?["shellId"].clone();
                }
                if truth(&owner) && owner != shell_id {
                    return Err(fail(
                        "task_owner_mismatch",
                        "Open the owning conversation or fork this task",
                        409,
                    ));
                }
                if truth(&indexed["title"]) && task["title"] != indexed["title"] {
                    let next_title = trim_title(&indexed["title"]);
                    if !next_title.is_empty() && task["title"] != next_title {
                        task["title"] = json!(next_title);
                        store.set("task", task_id, &task.to_string())?;
                    }
                }
            } else {
                if store.directory_task_count(&shell["dirId"])? >= super::MAX_TASKS_PER_DIRECTORY {
                    return Err(fail(
                        "task_shell_task_limit",
                        &format!(
                            "Task limit reached ({} tasks/project)",
                            super::MAX_TASKS_PER_DIRECTORY
                        ),
                        429,
                    ));
                }
                let sid = if indexed_session["kind"] == "chat" {
                    text(&indexed_session["id"]).to_owned()
                } else {
                    format!("task-{}", task_id.strip_prefix("tsk_").unwrap_or(task_id))
                };
                let owned = store.chat_task_for_session(&sid)?;
                if !owned.is_null() && owned["id"] != task_id {
                    return Err(conflict("task_identity_mismatch"));
                }
                let title = [
                    trim_title(&indexed["title"]),
                    trim_title(&facts["taskText"]),
                    trim_title(&facts["title"]),
                    task_id.to_owned(),
                ]
                .into_iter()
                .find(|v| !v.is_empty())
                .unwrap_or_else(|| task_id.to_owned());
                let ready = !indexed_session.is_null();
                task = json!({
                    "id": task_id,
                    "dirId": shell["dirId"],
                    "sessionId": sid,
                    "title": title,
                    "ownerShellId": shell_id,
                    "taskFirst": facts["taskFirst"] == true,
                    "parentTaskId": null,
                    "snapshotIds": [],
                    "ready": ready,
                    "adopted": ready,
                    "createdAt": now(),
                    "runtime": runtime(source),
                });
                if shell.get("dirId").is_none() {
                    task.as_object_mut().expect("task").shift_remove("dirId");
                }
                store.set("task", task_id, &task.to_string())?;
            }
            let link_id = format!("{shell_id}:{task_id}");
            store.set(
                "link",
                &link_id,
                &json!({"shellId": shell_id, "taskId": task_id}).to_string(),
            )?;
            let mut owner = task["ownerShellId"].clone();
            if !truth(&owner) {
                owner = store.link_by_task(task_id)?["shellId"].clone();
            }
            if owner != shell_id {
                return Err(fail(
                    "task_owner_mismatch",
                    "Open the owning conversation or fork this task",
                    409,
                ));
            }
            let version = shell
                .get("cursorVersion")
                .filter(|value| truth(value))
                .and_then(Value::as_u64)
                .unwrap_or(0)
                .checked_add(1)
                .filter(|n| *n <= 9_007_199_254_740_991)
                .ok_or_else(|| conflict("invalid_shell_cursor"))?;
            shell["cursorVersion"] = json!(version);
            shell["cursorReceiptId"] = Value::Null;
            shell["currentTaskId"] = json!(task_id);
            shell["defaultTaskId"] = json!(task_id);
            store.put("shell", shell_id, &shell)?;
            Ok(task)
        })
    }

    /// Durable restart point between the SQLite identity and the board projection.
    pub fn first_task_is_indexed(&self, id: &str) -> Result<bool> {
        Ok(self.body("task-first:indexed", id)?.is_some())
    }

    pub fn mark_first_task_indexed(&mut self, id: &str, session: &str) -> Result<()> {
        self.put(
            "task-first:indexed",
            id,
            &json!({"taskId":id,"sessionId":session,"version":1}),
        )
    }

    pub fn adopt_first_task(&mut self, facts: &Value, directory: &Value) -> Result<Value> {
        self.atomic(|store| {
            let session = text(&facts["sessionId"]);
            let bound = text(&facts["record"]["taskBoundTaskId"]);
            if !bound.is_empty()
                && session == format!("task-{}", bound.strip_prefix("tsk_").unwrap_or(bound))
                && store.chat_task_for_session(session)?.is_null()
            {
                return Err(conflict("task_shell_state_unavailable"));
            }
            let shell = store.register_shell_in_tx(facts)?;
            let mut adopt = facts.clone();
            adopt["shellId"] = shell["id"].clone();
            let mut task = store.adopt_shell_in_tx(&adopt)?;
            let id = text(&task["id"]).to_owned();
            let card = &facts["indexed"][&id];
            if facts["deleted"]
                .as_array()
                .is_some_and(|ids| ids.contains(&task["id"]))
                || truth(&card["mergedInto"])
                || truth(&card["mergedIntoTaskId"])
                || (truth(&card["chatSessionId"]) && card["chatSessionId"] != session)
                || (truth(&card["dirId"]) && card["dirId"] != task["dirId"])
                || (truth(&task["dirId"]) && task["dirId"] != directory["id"])
                || (!bound.is_empty() && bound != id)
            {
                return Err(conflict("task_identity_mismatch"));
            }
            if task["taskFirst"] != true {
                task["taskFirst"] = json!(true);
                store.set("task", &id, &task.to_string())?;
            }
            store.snapshot_role(
                &id,
                &json!({"record":facts["record"],"directory":directory}),
            )?;
            Ok(task)
        })
    }

    pub fn register_chat_shell(&mut self, facts: &Value) -> Result<Value> {
        self.atomic(|store| store.register_shell_in_tx(facts))
    }

    fn register_shell_in_tx(&mut self, facts: &Value) -> Result<Value> {
        let id = text(&facts["sessionId"]);
        identifier(id, "sessionId")?;
        let source = &facts["record"];
        let task_first = facts["taskFirst"] == true;
        if !supported(source, task_first) || truth(&source["experimentalMode"]) {
            return Err(fail("unsupported_source", "Use an ordinary chat", 400));
        }
        let owner = self.chat_task_for_session(id)?;
        if !owner.is_null() && !truth(&owner["adopted"]) {
            let mut origin = owner["ownerShellId"].clone();
            if !truth(&origin) {
                origin = self.link_by_task(text(&owner["id"]))?["shellId"].clone();
            }
            let parent = self.get("shell", text(&origin))?;
            if !parent.is_null() && parent.get("dirId") == source.get("dirId") {
                return Ok(parent);
            }
        }
        let shell_id = source_shell_id(id);
        let existing = self.get("shell", &shell_id)?;
        if !existing.is_null() {
            if existing["sourceSessionId"] != id {
                return Err(conflict("shell_identity_mismatch"));
            }
            return Ok(existing);
        }
        let mut shell = json!({"id":shell_id,"sourceSessionId":id,"dirId":source["dirId"],
            "currentTaskId":null,"cursorVersion":0,"standalone":standalone(source),"createdAt":now()});
        if source.get("dirId").is_none() {
            shell.as_object_mut().expect("shell").shift_remove("dirId");
        }
        self.put("shell", &shell_id, &shell)?;
        Ok(shell)
    }

    pub fn adopt_chat_shell(&mut self, facts: &Value) -> Result<Value> {
        self.atomic(|store| store.adopt_shell_in_tx(facts))
    }

    fn adopt_shell_in_tx(&mut self, facts: &Value) -> Result<Value> {
        let shell_id = text(&facts["shellId"]);
        identifier(shell_id, "shellId")?;
        let id = text(&facts["sessionId"]);
        let record = &facts["record"];
        let task_first = facts["taskFirst"] == true;
        let mut shell = self.get("shell", shell_id)?;
        if shell.is_null() {
            return Err(fail("shell_not_found", "shell_not_found", 404));
        }
        if !supported(record, task_first) || record.get("dirId") != shell.get("dirId") {
            return Err(conflict("unsupported_source"));
        }
        let bound = &record["taskBoundTaskId"];
        let mut task = self.chat_task_for_session(id)?;
        let history = &facts["last"];
        let history_id = text(&history["taskId"]);
        let indexed = &facts["indexed"];
        let historical = self.get("task", history_id)?;
        let known = if historical.is_null() {
            &indexed[history_id]
        } else {
            &historical
        };
        let known_session = known
            .get("sessionId")
            .filter(|value| truth(value))
            .unwrap_or(&known["chatSessionId"]);
        let history_id = if truth(known_session) && known_session != id {
            ""
        } else {
            history_id
        };
        let pending = &facts["pending"];
        let signal_task = if !truth(bound) && task.is_null() && !truth(&pending["resolved"]) {
            &pending["taskId"]
        } else {
            &Value::Null
        };
        let task_id = [
            text(&task["id"]),
            text(bound),
            text(signal_task),
            text(&record["taskState"]["userInputSignalTaskId"]),
            history_id,
        ]
        .into_iter()
        .find(|value| !value.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| adopted_id(id));
        let label = crate::js::from_serde(&history["content"]);
        let excerpt = match label {
            crate::js::JsValue::String(label) => label.truncate_units(120).to_string_lossy(),
            _ => String::new(),
        };
        let title = [
            text(&indexed[&task_id]["title"]),
            if history_id.is_empty() {
                ""
            } else {
                text(&history["taskName"])
            },
            text(&record["label"]),
            excerpt.as_str(),
            id,
        ]
        .into_iter()
        .find(|value| !value.is_empty())
        .unwrap_or_default();
        if task.is_null() {
            if !self.get("task", &task_id)?.is_null() {
                return Err(conflict("task_identity_mismatch"));
            }
            task = json!({"id":task_id,"dirId":shell["dirId"],"sessionId":id,"title":title,
                "ownerShellId":shell_id,"taskFirst":task_first,"parentTaskId":null,"snapshotIds":[],
                "ready":true,"adopted":true,"createdAt":now(),"runtime":runtime(record)});
            if shell.get("dirId").is_none() {
                task.as_object_mut().expect("task").shift_remove("dirId");
            }
            self.set("task", &task_id, &task.to_string())?;
        } else if !title.is_empty() && task["title"] != title {
            task["title"] = json!(title);
            self.set("task", &task_id, &task.to_string())?;
        }
        let link = format!("{shell_id}:{task_id}");
        if self.get("link", &link)?.is_null() {
            self.set(
                "link",
                &link,
                &json!({"shellId":shell_id,"taskId":task_id}).to_string(),
            )?;
        }
        if !truth(&shell["currentTaskId"]) {
            shell["currentTaskId"] = json!(task_id);
            shell["defaultTaskId"] = json!(task_id);
            self.put("shell", shell_id, &shell)?;
        }
        Ok(task)
    }

    pub fn open_chat_shell(&mut self, facts: &Value) -> Result<Value> {
        self.atomic(|store| {
            let session = text(&facts["sessionId"]);
            let bound = text(&facts["record"]["taskBoundTaskId"]);
            if !bound.is_empty()
                && session == format!("task-{}", bound.strip_prefix("tsk_").unwrap_or(bound))
                && store.chat_task_for_session(session)?.is_null()
            {
                return Err(conflict("task_shell_state_unavailable"));
            }
            let shell = store.register_shell_in_tx(facts)?;
            let mut adopt = facts.clone();
            adopt["shellId"] = shell["id"].clone();
            store.adopt_shell_in_tx(&adopt)?;
            store.shell_view_in_tx(text(&shell["id"]), &facts["record"])
        })
    }

    pub fn shell_view(&mut self, shell_id: &str, source: &Value) -> Result<Value> {
        self.atomic(|store| store.shell_view_in_tx(shell_id, source))
    }

    fn shell_view_in_tx(&mut self, shell_id: &str, source: &Value) -> Result<Value> {
        let mut shell = self.shell_record(shell_id)?;
        let mut changed = false;
        if shell.get("standalone").is_none() {
            shell["standalone"] = json!(standalone(source));
            changed = true;
        }
        if !truth(&shell["currentTaskId"]) && truth(&shell["defaultTaskId"]) {
            shell["currentTaskId"] = shell["defaultTaskId"].clone();
            changed = true;
        }
        if changed {
            self.put("shell", shell_id, &shell)?;
        }
        let linked: std::collections::HashSet<_> = self
            .rows("link", false)?
            .into_iter()
            .filter(|(_, _, row)| row["shellId"] == shell_id)
            .filter_map(|(_, _, row)| row["taskId"].as_str().map(str::to_owned))
            .collect();
        let receipts = self.receipts_for_shell(shell_id, 100)?;
        let cache_key = "rows:task";
        self.refresh_cache("task", "rows", cache_key)?;
        let tasks = self.cache[cache_key]
            .rows
            .as_array()
            .ok_or("invalid cached task rows")?;
        let token_savings = receipts
            .iter()
            .rev()
            .find(|receipt| {
                receipt["payload"]["intent"] == "work" && receipt["status"] == "accepted"
            })
            .map_or(Value::Null, |receipt| receipt["contextSavings"].clone());
        let projected_receipts: Vec<_> = receipts
            .iter()
            .map(|receipt| {
                let mut output = serde_json::Map::new();
                for (key, value) in [
                    ("id", receipt.get("id")),
                    ("clientMsgId", receipt["payload"].get("clientMsgId")),
                    ("taskId", receipt.get("taskId")),
                    ("intent", receipt["payload"].get("intent")),
                    ("status", receipt.get("status")),
                    (
                        "error",
                        Some(
                            receipt
                                .get("error")
                                .filter(|v| truth(v))
                                .unwrap_or(&Value::Null),
                        ),
                    ),
                    (
                        "contextSavings",
                        Some(
                            receipt
                                .get("contextSavings")
                                .filter(|v| truth(v))
                                .unwrap_or(&Value::Null),
                        ),
                    ),
                ] {
                    if let Some(value) = value {
                        output.insert(key.into(), value.clone());
                    }
                }
                Value::Object(output)
            })
            .collect();
        let available: Vec<_> = tasks
            .iter()
            .filter(|task| task.get("dirId") == shell.get("dirId"))
            .map(|task| {
                let mut entry = serde_json::Map::new();
                for field in ["id", "title"] {
                    if let Some(value) = task.get(field) {
                        entry.insert(field.into(), value.clone());
                    }
                }
                Value::Object(entry)
            })
            .collect();
        shell["enabled"] = json!(true);
        shell["tasks"] = json!(tasks
            .iter()
            .filter(|task| linked.contains(text(&task["id"])))
            .collect::<Vec<_>>());
        shell["availableTasks"] = json!(available);
        shell["tokenSavings"] = if truth(&token_savings) {
            token_savings
        } else {
            Value::Null
        };
        shell["receipts"] = json!(projected_receipts);
        Ok(shell)
    }

    /// Update `title` on an existing `task` record in `task-shells.sqlite`.
    /// Returns `Ok(true)` when the row existed and its title changed.
    pub fn update_task_title(&mut self, task_id: &str, title: &str) -> Result<bool> {
        let task_id = task_id.trim();
        if task_id.is_empty() {
            return Ok(false);
        }
        let next_title = trim_title(&json!(title));
        if next_title.is_empty() {
            return Ok(false);
        }
        self.atomic(|store| {
            let mut task = store.get("task", task_id)?;
            if task.is_null() {
                return Ok(false);
            }
            if task["title"].as_str() == Some(next_title.as_str()) {
                return Ok(false);
            }
            task["title"] = json!(next_title);
            task["updatedAt"] = json!(now());
            store.set("task", task_id, &task.to_string())?;
            Ok(true)
        })
    }

    /// Best-effort title sync into a persisted `task-shells.sqlite` file.
    /// Does not create the database file if none exists yet.
    pub fn sync_task_title_in_file(
        file: &std::path::Path,
        task_id: &str,
        title: &str,
    ) -> Result<bool> {
        if task_id.trim().is_empty() || title.trim().is_empty() {
            return Ok(false);
        }
        if !file.try_exists().map_err(super::err)? {
            return Ok(false);
        }
        let mut store = Self::open(file.to_str().ok_or("invalid task store path")?)?;
        store.update_task_title(task_id, title)
    }
}

#[cfg(test)]
mod resolve_tests {
    use super::*;

    fn seed_shell(store: &mut TaskStore, shell_id: &str, session_id: &str, standalone: bool) {
        store
            .put(
                "shell",
                shell_id,
                &json!({
                    "id": shell_id,
                    "sourceSessionId": session_id,
                    "dirId": "dir-1",
                    "standalone": standalone,
                    "currentTaskId": null,
                    "defaultTaskId": null,
                    "cursorVersion": 3,
                    "cursorReceiptId": "sr_old",
                    "createdAt": 1000
                }),
            )
            .unwrap();
    }

    #[test]
    fn resolve_existing_task_updates_shell_cursor_and_title() {
        let mut store = TaskStore::open(":memory:").unwrap();
        seed_shell(&mut store, "sh_1", "task-abc", true);
        store
            .put(
                "task",
                "tsk_abc",
                &json!({
                    "id": "tsk_abc",
                    "dirId": "dir-1",
                    "sessionId": "task-abc",
                    "title": "Old Title",
                    "ownerShellId": "sh_1",
                    "taskFirst": true,
                    "ready": true
                }),
            )
            .unwrap();

        let task = store
            .resolve_chat_shell_task(&json!({
                "shellId": "sh_1",
                "taskId": "tsk_abc",
                "taskFirst": true,
                "source": {"id": "task-abc", "dirId": "dir-1", "kind": "chat", "cli": "codex-exp"},
                "indexed": {"id": "tsk_abc", "title": "New Title"},
                "indexedSession": null,
                "deleted": false
            }))
            .unwrap();

        assert_eq!(task["id"], "tsk_abc");
        assert_eq!(task["sessionId"], "task-abc");
        assert_eq!(task["title"], "New Title");

        let shell = store.shell_record("sh_1").unwrap();
        assert_eq!(shell["cursorVersion"], 4);
        assert!(shell["cursorReceiptId"].is_null());
        assert_eq!(shell["currentTaskId"], "tsk_abc");
        assert_eq!(shell["defaultTaskId"], "tsk_abc");
        assert!(!store.get("link", "sh_1:tsk_abc").unwrap().is_null());
    }

    #[test]
    fn resolve_creates_missing_task_and_enforces_ownership_and_lifecycle_guards() {
        let mut store = TaskStore::open(":memory:").unwrap();
        seed_shell(&mut store, "sh_1", "sess-1", false);
        seed_shell(&mut store, "sh_2", "sess-2", false);
        let source = json!({"id": "sess-1", "dirId": "dir-1", "kind": "chat", "cli": "claude"});

        let created = store
            .resolve_chat_shell_task(&json!({
                "shellId": "sh_1",
                "taskId": "tsk_new1",
                "taskText": "Run hourly sync",
                "taskFirst": true,
                "source": source,
                "indexed": null,
                "indexedSession": null,
                "deleted": false
            }))
            .unwrap();
        assert_eq!(created["sessionId"], "task-new1");
        assert_eq!(created["title"], "Run hourly sync");
        assert_eq!(created["ownerShellId"], "sh_1");
        assert_eq!(created["ready"], false);

        // Another shell cannot hijack ownership of an already-owned task
        let err = store
            .resolve_chat_shell_task(&json!({
                "shellId": "sh_2",
                "taskId": "tsk_new1",
                "taskFirst": true,
                "source": {"id": "sess-2", "dirId": "dir-1", "kind": "chat"},
                "indexed": null,
                "indexedSession": null,
                "deleted": false
            }))
            .unwrap_err();
        assert!(err.contains("task_owner_mismatch"), "unexpected err: {err}");

        // Archived and deleted tasks are rejected
        let archived = store
            .resolve_chat_shell_task(&json!({
                "shellId": "sh_1",
                "taskId": "tsk_new1",
                "taskFirst": true,
                "source": source,
                "indexed": {"status": "archived"},
                "indexedSession": null,
                "deleted": false
            }))
            .unwrap_err();
        assert!(archived.contains("task_archived"));

        let deleted = store
            .resolve_chat_shell_task(&json!({
                "shellId": "sh_1",
                "taskId": "tsk_new1",
                "taskFirst": true,
                "source": source,
                "indexed": null,
                "indexedSession": null,
                "deleted": true
            }))
            .unwrap_err();
        assert!(deleted.contains("task_deleted"));
    }

    #[test]
    fn update_task_title_syncs_shell_store_row_and_skips_missing_or_unchanged() {
        let dir = std::env::temp_dir().join(format!(
            "multicc-task-title-sync-{}",
            crate::random_id::random_uuid_v4().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db_file = dir.join("task-shells.sqlite");

        // Non-existent db file is a no-op and does not create the file.
        assert!(!TaskStore::sync_task_title_in_file(&db_file, "tsk_1", "新标题").unwrap());
        assert!(!db_file.exists());

        let mut store = TaskStore::open(db_file.to_str().unwrap()).unwrap();
        store
            .put(
                "task",
                "tsk_1",
                &json!({
                    "id": "tsk_1",
                    "dirId": "dir-1",
                    "sessionId": "sess-1",
                    "title": "待命名任务",
                    "ownerShellId": "sh_1",
                    "taskFirst": true,
                    "ready": true
                }),
            )
            .unwrap();
        drop(store);

        assert!(TaskStore::sync_task_title_in_file(&db_file, "tsk_1", "重构订单导出接口").unwrap());
        // Repeating the same title is idempotent and returns false.
        assert!(
            !TaskStore::sync_task_title_in_file(&db_file, "tsk_1", "重构订单导出接口").unwrap()
        );
        // Missing task ID returns false without error.
        assert!(!TaskStore::sync_task_title_in_file(&db_file, "tsk_missing", "任意标题").unwrap());

        let reopened = TaskStore::open(db_file.to_str().unwrap()).unwrap();
        let row = reopened.get("task", "tsk_1").unwrap();
        assert_eq!(row["title"], "重构订单导出接口");
        assert!(row["updatedAt"].as_u64().is_some_and(|n| n > 0));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
