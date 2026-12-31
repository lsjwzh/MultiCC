use super::{
    board, busy_queue, mutation_fenced, now, persist, read_board, records, reject, store,
    store_call, text, truth,
};
use crate::app::directory_list::WorktreeRemovalError;
use crate::{
    app::{directory_list, session_routes, App},
    terminal::TerminalStatus,
    ws_chat_native::lifecycle,
};
use multicc_core::{
    chat_history_file, git_binary, js,
    task_domain::{array, num, objects, MAX_TASKS_PER_DIRECTORY},
    task_store::TaskStore,
};
use serde_json::{json, Map, Value};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

pub(super) fn lineage(state: &mut Value, id: &str) -> Result<Vec<Value>, String> {
    Ok(array(
        &board::apply(state, &json!({"action":"taskLineageIds","taskId":id}))?["result"],
    ))
}

fn owns_session(task: &Value, record: &Value) -> bool {
    let sid = &record["id"];
    !sid.is_null()
        && (task["chatSessionId"] == *sid
            || task["sessionId"] == *sid
            || task["routing"]["workerSessionId"] == *sid)
}

fn linked(task: &Value, record: &Value) -> bool {
    owns_session(task, record)
        || (!record["id"].is_null()
            && array(&task["refs"])
                .iter()
                .any(|r| r["sessionId"] == record["id"]))
}

fn history_cites(
    root: &Path,
    record: &Value,
    tasks: &[Value],
    allowed: &[Value],
) -> Result<bool, String> {
    let sid = text(&record["id"]);
    let history = chat_history_file::transcript_path(&root.join("chat_history"), sid);
    let mut used = false;
    chat_history_file::visit_transcript(&history, |row| {
        let task = row.get("taskId").map(js::to_serde).unwrap_or(Value::Null);
        if !task.is_null()
            && !allowed.contains(&task)
            && tasks
                .iter()
                .any(|t| t["id"] == task && t["deleting"] != true)
        {
            used = true;
        }
    })
    .map_err(|err| err.to_string())?;
    Ok(used)
}

#[derive(PartialEq, Eq)]
struct Tree {
    repo: PathBuf,
    path: PathBuf,
    branch: String,
    base: String,
}

impl Tree {
    fn from(row: &Value, directories: &[Value], dir: &Value) -> Result<Option<Self>, String> {
        if !truth(&row["worktreePath"]) {
            return Ok(None);
        }
        let directory = directories
            .iter()
            .find(|d| d["id"] == *dir)
            .ok_or("directory_not_found")?;
        let branch = text(&row["branch"]);
        let base = text(&directory["baseBranch"]);
        if branch.is_empty() || base.is_empty() {
            return Err("task_workspace_unverifiable".into());
        }
        Ok(Some(Self {
            repo: PathBuf::from(text(&directory["path"])),
            path: PathBuf::from(text(&row["worktreePath"])),
            branch: branch.into(),
            base: base.into(),
        }))
    }

    fn repo_missing(&self) -> bool {
        matches!(
            std::fs::symlink_metadata(&self.repo),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound
        ) && matches!(
            std::fs::symlink_metadata(&self.path),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound
        )
    }

    fn inspect(&self, force: bool) -> Result<(), &'static str> {
        let err = "task_workspace_unverifiable";
        let id = self
            .branch
            .strip_prefix("multicc/")
            .filter(|id| {
                !id.is_empty()
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
                    && !id.starts_with('.')
            })
            .ok_or(err)?;
        let repo = match self.repo.canonicalize() {
            Ok(repo) => repo,
            Err(io_err) if io_err.kind() == std::io::ErrorKind::NotFound && self.repo_missing() => {
                let parent = self.path.parent().ok_or(err)?;
                if self.path.file_name() == Some(std::ffi::OsStr::new(id))
                    && parent.file_name() == Some(std::ffi::OsStr::new(".multicc-worktrees"))
                {
                    return Ok(());
                }
                return Err(err);
            }
            Err(_) => return Err(err),
        };
        let expected = repo.join(".multicc-worktrees").join(id);
        let parent = self.path.parent().ok_or(err)?;
        if self.path.file_name() != expected.file_name()
            || parent.file_name() != expected.parent().and_then(Path::file_name)
            || parent
                .parent()
                .ok_or(err)?
                .canonicalize()
                .map_err(|_| err)?
                != repo
        {
            return Err(err);
        }
        if self.path.try_exists().map_err(|_| err)? {
            if self.path.canonicalize().map_err(|_| err)? != expected
                || std::fs::symlink_metadata(&self.path)
                    .map_err(|_| err)?
                    .is_symlink()
            {
                return Err(err);
            }
            let status = git_binary::command_in(&expected)
                .args([
                    "status",
                    "--porcelain",
                    "-z",
                    "--ignored=matching",
                    "--untracked-files=all",
                    "--ignore-submodules=none",
                ])
                .output()
                .map_err(|_| err)?;
            if !status.status.success() {
                return Err(err);
            }
            if status
                .stdout
                .split(|b| *b == 0)
                .any(|row| row.starts_with(b"!! "))
            {
                // The worktree backup covers tracked and untracked files. It
                // cannot preserve ignored files, so deletion must refuse.
                return Err("task_workspace_ignored");
            }
            if !force && !status.stdout.is_empty() {
                return Err("task_workspace_dirty");
            }
        }
        if !force {
            let branch = format!("refs/heads/{}", self.branch);
            let found = git_binary::command_in(&repo)
                .args(["show-ref", "--verify", "--quiet", &branch])
                .status()
                .map_err(|_| err)?;
            if found.success() {
                let range = format!("refs/heads/{}..{branch}", self.base);
                let ahead = git_binary::command_in(&repo)
                    .args(["rev-list", "--count", &range, "--"])
                    .output()
                    .map_err(|_| err)?;
                if !ahead.status.success() {
                    return Err(err);
                }
                if std::str::from_utf8(&ahead.stdout).map_err(|_| err)?.trim() != "0" {
                    return Err("task_workspace_unmerged");
                }
            } else if found.code() != Some(1) {
                return Err(err);
            }
        }
        Ok(())
    }

    async fn remove(self, force: bool) -> Result<(), WorktreeRemovalError> {
        if self.repo_missing() {
            return Ok(());
        }
        directory_list::remove_worktree(&self.repo, &self.path, &self.branch, &self.base, force)
            .await
            .map(|_| ())
    }
}

struct DeletePlan {
    ids: Vec<Value>,
    rollback_ids: Vec<Value>,
    sessions: Vec<Value>,
    trees: Vec<Tree>,
}

fn same_session(left: &Value, right: &Value) -> bool {
    [
        "id",
        "kind",
        "createdAt",
        "taskBoundTaskId",
        "dirId",
        "worktreePath",
        "branch",
        "workspaceOwnerSessionId",
    ]
    .iter()
    .all(|key| left[*key] == right[*key])
}

fn prepare(
    app: &App,
    req: &Value,
    live: &HashSet<String>,
    paused_plan: Option<&DeletePlan>,
) -> Result<Result<DeletePlan, Value>, String> {
    let root = &app.data_root;
    let mut state = read_board(root)?;
    let input = text(&req["taskId"]);
    let task = board::resolve(&state, input);
    if req["groupMember"] == true && !state["tasks"][input].is_null() && task["id"] != input {
        return Ok(Err(reject(409, "task_group_lineage")));
    }
    if task.is_null() {
        if array(&state["deletedTaskIds"]).iter().any(|id| id == input) {
            return Ok(Err(json!({"ok":true,"deleted":true})));
        }
        return Ok(Err(reject(404, "task_not_found")));
    }
    let expected = req["body"]
        .get("expectedRevision")
        .filter(|v| !v.is_null())
        .unwrap_or(&req["body"]["revision"]);
    let check = board::apply(
        &mut state,
        &json!({"action":"lifecycleValidate","task":task,"expectedRevision":expected}),
    )?;
    if check["result"]["ok"] != true {
        return Ok(Err(reject(409, "revision_conflict")));
    }
    let ids = lineage(&mut state, text(&task["id"]))?;
    // Single-task deletion follows merges. A group confirmation does not
    // authorize deleting hidden merged tasks from another group.
    if req["groupMember"] == true && ids.iter().any(|id| id != input) {
        return Ok(Err(reject(409, "task_group_lineage")));
    }
    let (rows, dirs) = records(app)?;
    let all = objects(&state["tasks"]).cloned().collect::<Vec<_>>();
    let members = all
        .iter()
        .filter(|task| ids.contains(&task["id"]))
        .collect::<Vec<_>>();
    let others = all
        .iter()
        .filter(|task| !ids.contains(&task["id"]))
        .cloned()
        .collect::<Vec<_>>();
    let sessions = rows
        .iter()
        .filter(|record| ids.contains(&record["taskBoundTaskId"]))
        .cloned()
        .collect::<Vec<_>>();
    let mut trees = Vec::new();
    let mut paths = HashSet::new();
    for member in &members {
        if busy_queue(root, member, live, "当前任务仍在执行")?.is_some()
            || rows
                .iter()
                .any(|record| linked(member, record) && live.contains(text(&record["id"])))
        {
            return Ok(Err(reject(409, "task_busy")));
        }
    }
    let mut db = store(root)?;
    for member in &members {
        if mutation_fenced(&mut db, member)? {
            return Ok(Err(reject(409, "task_busy")));
        }
    }
    let links = store_call(&mut db, json!({"op":"list","kind":"task"}))?;
    for record in &sessions {
        let sid = text(&record["id"]);
        lifecycle::check_id(sid)?;
        if rows.iter().any(|row| {
            row["workspaceOwnerSessionId"] == record["id"] && !ids.contains(&row["taskBoundTaskId"])
        }) {
            return Ok(Err(reject(409, "shell_workspace_referenced")));
        }
        let outside = others.iter().chain(
            links
                .as_array()
                .into_iter()
                .flatten()
                .filter(|task| !ids.contains(&task["id"])),
        );
        for task in outside {
            if owns_session(task, record) {
                return Ok(Err(reject(409, "task_session_shared")));
            }
            if req["body"]["force"] != true
                && (linked(task, record)
                    || array(&task["historySessionIds"]).contains(&record["id"]))
            {
                return Ok(Err(reject(409, "TASK_HISTORY_REFERENCED")));
            }
        }
        if req["body"]["force"] != true && history_cites(root, record, &all, &ids)? {
            return Ok(Err(reject(409, "TASK_HISTORY_REFERENCED")));
        }
        if live.contains(sid)
            || matches!(
                text(&record["runState"]),
                "queued" | "running" | "waiting" | "background"
            )
        {
            return Ok(Err(reject(409, "task_busy")));
        }
    }
    for (row, dir) in sessions
        .iter()
        .filter(|r| !truth(&r["workspaceOwnerSessionId"]))
        .map(|r| (r, r["dirId"].clone()))
        .chain(members.iter().map(|task| (*task, board::dir(&state, task))))
    {
        let path = text(&row["worktreePath"]);
        if path.is_empty() || !paths.insert(git_binary::strip_windows_verbatim(Path::new(path))) {
            continue;
        }
        if others.iter().any(|task| {
            directory_list::same_worktree_path(&task["worktreePath"], &row["worktreePath"])
        }) || rows.iter().any(|record| {
            directory_list::same_worktree_path(&record["worktreePath"], &row["worktreePath"])
                && !ids.contains(&record["taskBoundTaskId"])
        }) {
            return Ok(Err(reject(409, "shell_workspace_referenced")));
        }
        match Tree::from(row, &dirs, &dir) {
            Ok(Some(tree)) => {
                if let Err(code) = tree.inspect(req["body"]["force"] == true) {
                    return Ok(Err(reject(409, code)));
                }
                trees.push(tree);
            }
            Ok(None) => {}
            Err(_) => return Ok(Err(reject(409, "task_workspace_unverifiable"))),
        }
    }
    // A retry may already be protecting a partially deleted lineage.
    let rollback_ids = members
        .iter()
        .filter(|task| task["deleting"] != true)
        .map(|task| task["id"].clone())
        .collect();
    if let Some(previous) = paused_plan {
        if ids != previous.ids
            || trees != previous.trees
            || sessions.len() != previous.sessions.len()
            || !sessions.iter().all(|record| {
                previous
                    .sessions
                    .iter()
                    .any(|paused| same_session(record, paused))
            })
        {
            return Ok(Err(reject(409, "task_delete_plan_changed")));
        }
        board::apply(
            &mut state,
            &json!({"action":"lifecycle","operation":"barrier","ids":ids}),
        )?;
        persist(root, &mut state)?;
    }
    Ok(Ok(DeletePlan {
        ids,
        rollback_ids,
        sessions,
        trees,
    }))
}

fn purge_registry(db: &mut TaskStore, ids: &[Value]) -> Result<(), String> {
    let frame = store_call(db, json!({"op":"begin"}))?;
    let changed = (|| -> Result<(), String> {
        let old = store_call(db, json!({"op":"list","kind":"task"}))?;
        let mut unused = HashSet::new();
        for task in old
            .as_array()
            .into_iter()
            .flatten()
            .filter(|t| ids.contains(&t["id"]))
        {
            unused.extend(
                array(&task["snapshotIds"])
                    .into_iter()
                    .filter_map(|id| id.as_str().map(str::to_owned)),
            );
        }
        store_call(
            db,
            json!({"op":"purgeTaskRefs","kinds":["task","link","claim","receipt","answer","fork",
            "task-separation","context-ledger","context-source"],"ids":ids}),
        )?;
        let remaining = store_call(db, json!({"op":"list","kind":"task"}))?;
        let remaining = remaining.as_array().map_or(&[][..], Vec::as_slice);
        for task in remaining {
            for id in array(&task["snapshotIds"]) {
                unused.remove(text(&id));
            }
        }
        for id in unused {
            store_call(db, json!({"op":"remove","kind":"snapshot","id":id}))?;
        }
        for mut shell in array(&store_call(db, json!({"op":"list","kind":"shell"}))?) {
            let owned = ids.contains(&shell["defaultTaskId"]);
            if owned
                && shell["standalone"] == true
                && !remaining
                    .iter()
                    .any(|task| task["ownerShellId"] == shell["id"])
            {
                store_call(db, json!({"op":"remove","kind":"shell","id":shell["id"]}))?;
            } else if owned || ids.contains(&shell["currentTaskId"]) {
                for key in ["defaultTaskId", "currentTaskId"] {
                    if ids.contains(&shell[key]) {
                        shell[key] = Value::Null;
                    }
                }
                shell["cursorVersion"] = json!(num(&shell["cursorVersion"]) + 1.);
                store_call(
                    db,
                    json!({"op":"set","kind":"shell","id":shell["id"],"body":shell.to_string()}),
                )?;
            }
        }
        Ok(())
    })();
    if changed.is_ok() {
        store_call(db, json!({"op":"commit","frame":frame}))?;
    } else {
        store_call(db, json!({"op":"rollback","frame":frame}))?;
    }
    changed
}

pub(crate) async fn delete_group_member(app: &Arc<App>, id: &str) -> Result<Value, String> {
    delete_paused(app, json!({"taskId":id, "groupMember":true})).await
}

pub(in crate::app::task_routes) async fn delete(
    app: &Arc<App>,
    request: Value,
) -> Result<Value, String> {
    let app = app.clone();
    tokio::spawn(async move { delete_paused(&app, request).await })
        .await
        .map_err(|error| error.to_string())?
}

async fn delete_paused(app: &Arc<App>, request: Value) -> Result<Value, String> {
    let live = super::busy_sessions(app).await?;
    let force = request["body"]["force"] == true;
    let state = app.clone();
    let initial = request.clone();
    let plan = tokio::task::spawn_blocking(move || prepare(&state, &initial, &live, None))
        .await
        .map_err(|err| err.to_string())??;
    let plan = match plan {
        Ok(plan) => plan,
        Err(response) => return Ok(response),
    };
    let _terminal_mutation = if plan
        .sessions
        .iter()
        .any(|record| record["kind"] == "terminal")
    {
        Some(app.session_routes_write.lock().await)
    } else {
        None
    };
    let mut paused = std::collections::HashMap::new();
    let mut lock_order: Vec<_> = plan.sessions.iter().collect();
    lock_order.sort_unstable_by_key(|record| text(&record["id"]));
    for record in lock_order {
        let id = text(&record["id"]);
        if record["kind"] == "terminal"
            && matches!(
                app.terminals.status(id),
                Some(TerminalStatus::Running { .. })
            )
        {
            return Ok(reject(409, "task_busy"));
        }
        let (pause, _) =
            match lifecycle::pause_and_wait(app, id, lifecycle::PausePolicy::Idle).await {
                Ok(result) => result,
                Err(error) if error == "session is still active" => {
                    return Ok(reject(409, "task_busy"))
                }
                Err(error) if error == "session not found" => {
                    return Ok(reject(409, "task_delete_plan_changed"))
                }
                Err(error) => return Err(error),
            };
        paused.insert(id.to_owned(), pause);
    }
    let live = super::busy_sessions(app).await?;
    let state = app.clone();
    let plan =
        match tokio::task::spawn_blocking(move || prepare(&state, &request, &live, Some(&plan)))
            .await
            .map_err(|error| error.to_string())??
        {
            Ok(plan) => plan,
            Err(response) => return Ok(response),
        };
    for (removed, tree) in plan.trees.into_iter().enumerate() {
        if let Err(error) = tree.remove(force).await {
            let (reason, before_removal) = match &error {
                WorktreeRemovalError::Dirty => ("task_workspace_dirty", true),
                WorktreeRemovalError::Unmerged => ("task_workspace_unmerged", true),
                WorktreeRemovalError::Backup(_) => ("task_workspace_backup_failed", true),
                WorktreeRemovalError::Preflight(_) => ("task_workspace_unverifiable", true),
                WorktreeRemovalError::Incomplete(_) => ("task_workspace_unverifiable", false),
            };
            eprintln!("[multicc/task-delete] {reason}: {}", error.into_message());
            if removed == 0 && before_removal && !plan.rollback_ids.is_empty() {
                let root = app.data_root.clone();
                let ids = plan.rollback_ids;
                tokio::task::spawn_blocking(move || {
                    let mut board = read_board(&root)?;
                    board::apply(
                        &mut board,
                        &json!({"action":"lifecycle","operation":"rollback","ids":ids}),
                    )?;
                    persist(&root, &mut board)
                })
                .await
                .map_err(|err| err.to_string())??;
            }
            return Ok(reject(409, reason));
        }
    }
    for record in &plan.sessions {
        let sid = text(&record["id"]);
        let pause = paused.get(sid).ok_or("task_delete_plan_changed")?;
        let expected = record.clone();
        let ids = plan.ids.clone();
        let root = app.data_root.clone();
        session_routes::destroy_task_session(app, sid, pause, move |latest, tables| {
            let current = read_board(&root)?;
            let remaining = objects(&current["tasks"])
                .filter(|task| !ids.contains(&task["id"]))
                .cloned()
                .collect::<Vec<_>>();
            let path = &latest["worktreePath"];
            if !same_session(latest, &expected)
                || remaining.iter().any(|task| {
                    owns_session(task, latest)
                        || (!force && linked(task, latest))
                        || (truth(path)
                            && directory_list::same_worktree_path(&task["worktreePath"], path))
                })
                || tables.sessions.values().map(js::to_serde).any(|row| {
                    row["id"] != latest["id"]
                        && !ids.contains(&row["taskBoundTaskId"])
                        && (row["workspaceOwnerSessionId"] == latest["id"]
                            || (truth(path)
                                && directory_list::same_worktree_path(&row["worktreePath"], path)))
                })
                || (!force && history_cites(&root, latest, &remaining, &ids)?)
            {
                return Err("TASK_HISTORY_REFERENCED".into());
            }
            Ok(())
        })
        .await?;
    }
    let root = app.data_root.clone();
    tokio::task::spawn_blocking(move || {
        let mut db = store(&root)?;
        purge_registry(&mut db, &plan.ids)?;
        let mut board = read_board(&root)?;
        board::apply(
            &mut board,
            &json!({"action":"lifecycle","operation":"delete","ids":plan.ids,"now":now()}),
        )?;
        persist(&root, &mut board)?;
        Ok(json!({"ok":true,"deleted":true,"taskIds":plan.ids}))
    })
    .await
    .map_err(|err| err.to_string())?
}

pub(in crate::app::task_routes) fn preview(
    app: &App,
    dir: &str,
    live: &HashSet<String>,
) -> Result<Value, String> {
    let root = &app.data_root;
    let mut state = read_board(root)?;
    let (records, dirs) = records(app)?;
    if !dirs.iter().any(|d| d["id"] == dir) {
        return Ok(super::reply(
            404,
            json!({"ok":false,"code":"directory_not_found"}),
        ));
    }
    let mut store = store(root)?;
    let shell = store_call(&mut store, json!({"op":"list","kind":"task"}))?;
    let inactive_ids = inactive_capacity_ids(&state);
    let inactive_set: HashSet<&str> = inactive_ids.iter().filter_map(Value::as_str).collect();
    let count = shell
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| s["dirId"] == dir && !inactive_set.contains(text(&s["id"])))
        .count();
    let pins = crate::app::air_routes::native::pins(root, &state, &shell);
    let pins_set: HashSet<&str> = pins.iter().map(String::as_str).collect();
    let records_by_id: HashMap<&str, &Value> = records
        .iter()
        .filter_map(|r| {
            let sid = text(&r["id"]);
            (!sid.is_empty()).then_some((sid, r))
        })
        .collect();
    let mut facts = Map::new();
    for task in shell
        .as_array()
        .into_iter()
        .flatten()
        .filter(|s| s["dirId"] == dir && s["ready"] == true)
    {
        let id = text(&task["id"]);
        let item = state["tasks"][id].clone();
        if item.is_null()
            || board::dir(&state, &item) != dir
            || truth(&item["deleting"])
            || truth(&item["mergedIntoTaskId"])
            || !(item["status"] == "done"
                || (item["status"] == "archived" && item["archivedFromStatus"] == "done"))
        {
            continue;
        }
        let sid = text(&task["sessionId"]);
        let Some(&record) = (!sid.is_empty()).then(|| records_by_id.get(sid)).flatten() else {
            continue;
        };
        if record["taskBoundTaskId"] != item["id"]
            || record["dirId"] != dir
            || truth(&record["workspaceOwnerSessionId"])
        {
            continue;
        }
        let run = if truth(&record["runState"]) {
            record["runState"].clone()
        } else if truth(&record["taskState"]["runState"]) {
            record["taskState"]["runState"].clone()
        } else {
            json!("idle")
        };
        if live.contains(sid)
            || !truth(&run)
            || matches!(text(&run), "queued" | "running" | "waiting" | "background")
        {
            continue;
        }
        let line = lineage(&mut state, id)?;
        if line.len() != 1 || line.iter().any(|entry| pins_set.contains(text(entry))) {
            continue;
        }
        let mut projected = item.clone();
        if let Some(refs) = projected["refs"].as_array_mut() {
            for r in refs {
                r["timestamp"] = json!(stamp(&r["ts"]));
            }
        }
        let mut activity_record = record.clone();
        activity_record["lastWorkTimestamp"] = json!(stamp(&record["lastWorkAt"]));
        let activity =
            multicc_core::task_domain::retention::interaction(&projected, &activity_record);
        if activity <= 0.0 {
            continue;
        }
        let others = objects(&state["tasks"])
            .filter(|t| !line.contains(&t["id"]))
            .cloned()
            .collect::<Vec<_>>();
        if others.iter().any(|t| linked(t, record)) || history_cites(root, record, &others, &line)?
        {
            continue;
        }
        if Tree::from(record, &dirs, &record["dirId"])
            .and_then(|tree| tree.map_or(Ok(()), |tree| tree.inspect(false).map_err(str::to_owned)))
            .is_err()
        {
            continue;
        }
        facts.insert(
            id.into(),
            json!({"dirId":board::dir(&state,&item),"lineage":line,"record":record,
            "runState":run,"busy":false,"lastInteraction":activity}),
        );
    }
    let order = multicc_core::task_domain::host::Order::for_board(&state);
    let hosts = multicc_core::task_domain::host::Facts {
        order,
        ..Default::default()
    };
    let entries = multicc_core::task_domain::retention::apply(
        &state,
        &json!({"dirId":dir,
        "shellTasks":shell,"facts":facts,"pinnedIds":pins}),
        hosts.host(),
    );
    let answer = entries
        .as_array()
        .into_iter()
        .flatten()
        .take(100)
        .map(|v| {
            json!({
                "id":v["id"],"title":state["tasks"][text(&v["id"])]["title"],"lastInteractionAt":v["at"],
            })
        })
        .collect::<Vec<_>>();
    Ok(super::reply(
        200,
        json!({"ok":true,"limit":MAX_TASKS_PER_DIRECTORY,"count":count,"maxBatch":100,"tasks":answer}),
    ))
}

/// Tasks that are archived, done, or already deleted are historical records and
/// do not consume the per-directory active task capacity limit.
pub(crate) fn inactive_capacity_ids(board: &Value) -> Vec<Value> {
    let mut ids = Vec::new();
    let mut seen = HashSet::new();
    if let Some(tasks) = board["tasks"].as_object() {
        for (id, task) in tasks {
            if matches!(text(&task["status"]), "archived" | "done") && seen.insert(id.as_str()) {
                ids.push(json!(id));
            }
        }
    }
    if let Some(deleted) = board["deletedTaskIds"].as_array() {
        for id in deleted {
            if let Some(key) = id.as_str() {
                if board["tasks"][key].is_null() && seen.insert(key) {
                    ids.push(json!(key));
                }
            }
        }
    }
    ids
}

fn at_capacity(root: &Path, dir: &str) -> Result<bool, String> {
    let board = read_board(root)?;
    let excluded = inactive_capacity_ids(&board);
    let mut db = store(root)?;
    Ok(store_call(
        &mut db,
        json!({"op":"rule","action":"directoryCapacity","dirId":dir,"excludedTaskIds":excluded}),
    )? == true)
}

fn reclaim_deleted_ghosts(app: &App, dir: &str) -> Result<bool, String> {
    let root = &app.data_root;
    let board = read_board(root)?;
    let excluded = inactive_capacity_ids(&board);
    let mut db = store(root)?;
    if store_call(
        &mut db,
        json!({"op":"rule","action":"directoryCapacity","dirId":dir,"excludedTaskIds":excluded}),
    )? != true
    {
        return Ok(true);
    }
    let (records, _) = records(app)?;
    let deleted: HashSet<&str> = board["deletedTaskIds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let session_ids: HashSet<&str> = records.iter().filter_map(|r| r["id"].as_str()).collect();
    let bound_tasks: HashSet<&str> = records
        .iter()
        .filter_map(|r| r["taskBoundTaskId"].as_str())
        .collect();
    let shell = store_call(&mut db, json!({"op":"list","kind":"task"}))?;
    let ghosts: Vec<Value> = shell
        .as_array()
        .into_iter()
        .flatten()
        .filter(|task| {
            let id = text(&task["id"]);
            let sid = text(&task["sessionId"]);
            task["dirId"] == dir
                && !id.is_empty()
                && deleted.contains(id)
                && board["tasks"][id].is_null()
                && !bound_tasks.contains(id)
                && (sid.is_empty() || !session_ids.contains(sid))
        })
        .map(|task| task["id"].clone())
        .collect();
    if !ghosts.is_empty() {
        purge_registry(&mut db, &ghosts)?;
    }
    Ok(store_call(
        &mut db,
        json!({"op":"rule","action":"directoryCapacity","dirId":dir,"excludedTaskIds":excluded}),
    )? != true)
}

/// Ensure the directory has at least one active task slot available before
/// admitting a new task: first reclaim already-deleted SQLite ghost rows, then
/// run non-destructive 30-day inactive auto-archive (moving stale hibernated
/// active tasks to `archived` so full history is preserved), and finally fall
/// back to safe eviction of the oldest eligible completed task (`force: false`).
/// Returns `Ok(true)` if a slot is now available.
pub(crate) async fn ensure_task_slot(app: &Arc<App>, dir: &str) -> Result<bool, String> {
    static EVICT_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    let _guard = EVICT_LOCK
        .get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await;
    let state = app.clone();
    let dir_owned = dir.to_owned();
    if tokio::task::spawn_blocking(move || reclaim_deleted_ghosts(&state, &dir_owned))
        .await
        .map_err(|e| e.to_string())??
    {
        return Ok(true);
    }
    if let Ok(archived) = crate::app::air_routes::native::run_archive_inactive(app).await {
        if archived > 0 {
            let root = app.data_root.clone();
            let dir_owned = dir.to_owned();
            if !tokio::task::spawn_blocking(move || at_capacity(&root, &dir_owned))
                .await
                .map_err(|e| e.to_string())??
            {
                return Ok(true);
            }
        }
    }
    let live = super::busy_sessions(app).await?;
    let state = app.clone();
    let dir_owned = dir.to_owned();
    let initial = tokio::task::spawn_blocking(move || preview(&state, &dir_owned, &live))
        .await
        .map_err(|e| e.to_string())??;
    let candidates = initial["reply"]["body"]["tasks"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    for candidate in candidates {
        let root = app.data_root.clone();
        let dir_owned = dir.to_owned();
        if !tokio::task::spawn_blocking(move || at_capacity(&root, &dir_owned))
            .await
            .map_err(|e| e.to_string())??
        {
            return Ok(true);
        }
        let id = candidate["id"].clone();
        if !id.is_string() {
            continue;
        }
        match delete(app, json!({"taskId":id,"body":{}})).await {
            Ok(result) if result["deleted"] == true => {
                let root = app.data_root.clone();
                let dir_owned = dir.to_owned();
                if !tokio::task::spawn_blocking(move || at_capacity(&root, &dir_owned))
                    .await
                    .map_err(|e| e.to_string())??
                {
                    return Ok(true);
                }
                break;
            }
            Ok(_) => continue,
            Err(error) => {
                eprintln!("[multicc/retention] auto-evict {}: {error}", text(&id));
                continue;
            }
        }
    }
    let root = app.data_root.clone();
    let dir_owned = dir.to_owned();
    Ok(
        !tokio::task::spawn_blocking(move || at_capacity(&root, &dir_owned))
            .await
            .map_err(|e| e.to_string())??,
    )
}

fn stamp(value: &Value) -> f64 {
    value
        .as_f64()
        .or_else(|| {
            chrono::DateTime::parse_from_rfc3339(text(value))
                .ok()
                .map(|at| at.timestamp_millis() as f64)
        })
        .unwrap_or_default()
}

pub(in crate::app::task_routes) async fn retention(
    app: &Arc<App>,
    dir: String,
    selection: Option<Value>,
) -> Result<Value, String> {
    let preview = |app: &Arc<App>, dir: String| {
        let app = Arc::clone(app);
        async move {
            let live = super::busy_sessions(&app).await?;
            tokio::task::spawn_blocking(move || self::preview(&app, &dir, &live))
                .await
                .map_err(|e| e.to_string())?
        }
    };
    let initial = preview(app, dir.clone()).await?;
    let options = &initial["reply"]["body"];
    if options["ok"] != true {
        return Ok(initial);
    }
    let Some(ids) = selection else {
        return Ok(initial);
    };
    let mut distinct = HashSet::new();
    let Some(ids) = ids.as_array().filter(|ids| {
        (1..=100).contains(&ids.len())
            && ids.iter().all(|id| {
                id.as_str()
                    .is_some_and(|id| !id.is_empty() && distinct.insert(id.to_owned()))
            })
    }) else {
        return Ok(super::reply(
            400,
            json!({"ok":false,"code":"invalid_selection"}),
        ));
    };
    let mut deleted = Vec::new();
    let mut skipped = Vec::new();
    for id in ids {
        let current = preview(app, dir.clone()).await?;
        let eligible = current["reply"]["body"]["tasks"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|task| task["id"] == *id);
        if !eligible {
            skipped.push(json!({"id":id,"reason":"no_longer_eligible"}));
            continue;
        }
        match delete(app, json!({"taskId":id,"body":{}})).await {
            Ok(result) if result["deleted"] == true => deleted.push(id),
            Ok(result) => skipped.push(json!({"id":id,"reason":result["reply"]["body"]["error"]})),
            Err(error) => {
                eprintln!("[multicc/retention] {error}");
                skipped.push(json!({"id":id,"reason":"delete_failed"}));
            }
        }
    }
    let after = preview(app, dir).await?;
    let count = &after["reply"]["body"]["count"];
    Ok(multicc_core::task_routes::retention_delete(
        &json!(deleted),
        &json!(skipped),
        count,
        &json!(MAX_TASKS_PER_DIRECTORY),
    ))
}
