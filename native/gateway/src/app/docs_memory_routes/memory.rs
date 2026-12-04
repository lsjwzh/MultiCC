use super::{notes, Reply, ReplyError, Route};
use crate::app::App;
use multicc_core::{
    curated_memory::{self, rules::Rules},
    docs_memory_routes::{self as policy, files},
    js::{
        self,
        serde::{js_string, truthy},
        JsString, JsValue,
    },
    memory_browser_scan::{self, Files, NativeFiles, View},
    task_store::TaskStore,
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    time::Instant,
};

fn browser_error(error: files::Error, action: &str) -> ReplyError {
    match error {
        files::Error::Invalid => {
            ReplyError::new(400, "invalid rel (must be a *.md under the memory store)")
        }
        files::Error::Employee => ReplyError {
            status: 403,
            code: None,
            value: json!({"code":"employee_memory_protected","error":"请使用员工专用记忆接口修改员工记忆"}),
        },
        files::Error::MissingParent if action == "read" => ReplyError::new(404, "file not found"),
        files::Error::MissingParent => ReplyError::new(400, "parent folder does not exist"),
        files::Error::Io(error) => io_error(error, action),
    }
}

fn io_error(error: io::Error, action: &str) -> ReplyError {
    if action == "read" && error.kind() == io::ErrorKind::NotFound {
        return ReplyError::new(404, "file not found");
    }
    eprintln!("[multicc/memory] {action}: {error}");
    ReplyError::new(500, format!("memory {action} failed"))
}

fn file_mtime(metadata: &fs::Metadata) -> Value {
    json!(js::date_to_iso_string(
        (notes::mtime(metadata) + 0.5).floor()
    ))
}

pub(super) fn browser(
    app: &App,
    route: Route,
    rel: &str,
    dir: Option<&str>,
    body: &Value,
) -> Reply {
    let root = notes::memory_root(app);
    match route {
        Route::MemGraphGet | Route::MemTreeGet => scan(app, &root, route, dir.unwrap_or("all")),
        Route::MemFileGet => {
            let file =
                files::target(&root, rel, false, false).map_err(|e| browser_error(e, "read"))?;
            let (content, meta) = file.read().map_err(|e| io_error(e, "read"))?;
            Ok((
                200,
                policy::memory_file_dto(
                    rel,
                    &file.absolute.to_string_lossy(),
                    &content,
                    file_mtime(&meta),
                ),
            ))
        }
        Route::MemFilePut => {
            let content = body["content"]
                .as_str()
                .ok_or_else(|| ReplyError::new(400, "content (string) required"))?;
            if js::string::utf16_len(content) > policy::MEMORY_FILE_MAX_CHARS {
                return Err(ReplyError::new(413, "content too long (max 200000 chars)"));
            }
            let rel = body["rel"].as_str().unwrap_or_default();
            if policy::memory_rel_valid(rel) && Path::new(rel).components().count() == 1 {
                files::ensure_scope(&root, Path::new("")).map_err(|e| io_error(e, "write"))?;
            }
            let file =
                files::target(&root, rel, true, false).map_err(|e| browser_error(e, "write"))?;
            let meta = file.write(content).map_err(|e| io_error(e, "write"))?;
            Ok((
                200,
                policy::memory_write_dto(
                    rel,
                    &file.absolute.to_string_lossy(),
                    content,
                    file_mtime(&meta),
                ),
            ))
        }
        Route::MemFileDelete => {
            let from_body = body.get("rel").filter(|value| truthy(value)).map(js_string);
            let rel = from_body.as_deref().unwrap_or(rel);
            match files::target(&root, rel, true, false) {
                Ok(file) => file.delete().map_err(|e| io_error(e, "delete"))?,
                Err(files::Error::MissingParent) => {}
                Err(error) => return Err(browser_error(error, "delete")),
            }
            Ok((200, json!({"ok":true})))
        }
        _ => unreachable!("memory browser route"),
    }
}

fn scan(app: &App, root: &Path, route: Route, dir: &str) -> Reply {
    let start = Instant::now();
    let graph = route == Route::MemGraphGet;
    let (view, limit) = if graph {
        (View::Graph, policy::MEM_GRAPH_MAX_NODES)
    } else {
        (View::Tree, policy::MEM_TREE_MAX_FILES)
    };
    let mut data = match memory_browser_scan::scan(
        &mut NativeFiles::new(root),
        root,
        view,
        limit,
        (graph && dir != "all").then_some(dir),
    ) {
        Ok(data) => js::to_serde(&data),
        Err(error) => match error {},
    };
    let (directories, sessions) = app
        .session_records()
        .and_then(|records| {
            records.read(|tables| {
                let directories = index(tables.directories.values());
                let sessions = if graph {
                    HashMap::new()
                } else {
                    index(tables.sessions.values())
                };
                (directories, sessions)
            })
        })
        .map_err(ReplyError::storage)?;
    if let Some(projects) = data["projects"].as_array_mut() {
        projects.retain_mut(|project| {
            let id = project["dirId"].as_str().unwrap_or_default().to_owned();
            let directory = directories.get(&id).unwrap_or(&Value::Null);
            let has_name = truthy(&directory["name"]);
            let field = if graph { "count" } else { "fileCount" };
            if project[field] == 0 && (!graph || !has_name) {
                return false;
            }
            project["name"] = if has_name {
                directory["name"].clone()
            } else {
                json!(id.chars().take(8).collect::<String>())
            };
            if !graph {
                project["dirPath"] = directory["path"].clone();
                if let Some(entries) = project["sessions"].as_array_mut() {
                    for entry in entries {
                        if let Some(record) =
                            entry["sessionId"].as_str().and_then(|id| sessions.get(id))
                        {
                            if truthy(&record["label"]) {
                                entry["label"] = record["label"].clone();
                            }
                            entry["cli"] = record["cli"].clone();
                            entry["live"] = json!(true);
                        }
                    }
                }
            }
            true
        });
        let rank = if graph { "count" } else { "tokens" };
        projects
            .sort_by_key(|project| std::cmp::Reverse(project[rank].as_u64().unwrap_or_default()));
    }
    if graph {
        finish_edge_strengths(&mut data);
    }
    let duration = start.elapsed().as_millis() as i64;
    let value = if graph {
        policy::graph_envelope(dir, &data, duration, limit)
    } else {
        policy::tree_with_duration(data, duration)
    };
    Ok((200, value))
}

// The shared scan encodes counts involving Object.prototype members as
// parts so the compatibility host can finish JS addition. Resolve the same
// built-in names here for the standalone DTO.
fn finish_edge_strengths(data: &mut Value) {
    let Some(indices) = data.get_mut("inheritedEdgeIndices").map(Value::take) else {
        return;
    };
    for index in indices
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_u64)
    {
        let edge = &mut data["edges"][index as usize]["strength"];
        let Some(parts) = edge.as_array() else {
            continue;
        };
        let mut sum = 0;
        let mut text = String::new();
        for part in parts {
            if let Some(number) = part.as_u64() {
                if text.is_empty() {
                    sum += number;
                } else {
                    text.push_str(&number.to_string());
                }
                continue;
            }
            let name = part[0].as_str().unwrap_or_default();
            let count = part[1].as_u64().unwrap_or_default() as usize;
            if text.is_empty() {
                text.push_str(&sum.to_string());
            }
            let name = if name == "constructor" {
                "Object"
            } else {
                name
            };
            text.push_str(&format!("function {name}() {{ [native code] }}"));
            text.push_str(&"1".repeat(count));
        }
        *edge = json!(text);
    }
}

fn index<'a>(rows: impl Iterator<Item = &'a JsValue>) -> HashMap<String, Value> {
    rows.map(js::to_serde)
        .filter_map(|row| Some((row["id"].as_str()?.to_owned(), row)))
        .collect()
}

fn segment(value: &Value) -> Option<&str> {
    value
        .as_str()
        .map(js::js_trim)
        .filter(|value| files::safe_segment(value))
}

struct Scopes {
    root: PathBuf,
    project: PathBuf,
    own: PathBuf,
    shared: PathBuf,
    machine: PathBuf,
    cli: Option<PathBuf>,
    task_id: Option<String>,
    primary: &'static str,
}

impl Scopes {
    fn new(app: &App, record: &Value) -> Result<Self, ReplyError> {
        let dir = segment(&record["dirId"])
            .ok_or_else(|| ReplyError::new(400, "invalid directory id"))?;
        let id =
            segment(&record["id"]).ok_or_else(|| ReplyError::new(400, "invalid session id"))?;
        let cli = segment(&record["cli"]);
        let task_id = segment(&record["taskState"]["taskId"])
            .or_else(|| segment(&record["taskBoundTaskId"]))
            .map(str::to_owned);
        let task_id = match task_id {
            Some(id) => Some(id),
            None => TaskStore::document_session_task(&app.data_root.join("task-shells.sqlite"), id)
                .map_err(ReplyError::storage)?
                .filter(|id| files::safe_segment(id)),
        };
        let project = PathBuf::from(dir);
        Ok(Self {
            root: notes::memory_root(app),
            own: project.join("sessions").join(id),
            shared: project.join("_shared"),
            machine: PathBuf::from("_machine"),
            cli: cli.map(|cli| Path::new("_cli").join(cli)),
            project,
            task_id,
            primary: if matches!(cli, Some("codex" | "codex-exp")) {
                "AGENTS.md"
            } else {
                "CLAUDE.md"
            },
        })
    }

    fn task(&self) -> Option<PathBuf> {
        self.task_id
            .as_ref()
            .map(|id| self.project.join("tasks").join(id))
    }

    fn listing(&self, dir: Option<&Path>, primary: bool) -> Value {
        let files = dir
            .map(|dir| memory_files(&self.root, dir))
            .unwrap_or_default();
        let mut entry = json!({"dir":dir.map(|dir| self.root.join(dir))});
        if primary {
            entry["primary"] = json!(self.primary);
        }
        entry["files"] = json!(files);
        entry
    }

    fn ensure(&self, app: &App, record: &Value) -> Result<(), ReplyError> {
        let task = self.task();
        for dir in [
            Some(self.own.as_path()),
            Some(self.shared.as_path()),
            Some(self.machine.as_path()),
            self.cli.as_deref(),
            task.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            files::ensure_scope(&self.root, dir).map_err(ReplyError::storage)?;
        }
        if let Ok(rules) = Rules::load(&app.package_root.join("skills")) {
            if let Err(error) = rules.seed(&self.root.join(&self.shared)) {
                eprintln!("[multicc/memory] shared seed: {error}");
            }
        }
        let label = if truthy(&record["label"]) {
            &record["label"]
        } else {
            &record["id"]
        };
        let label = js_string(label);
        let primary = format!("# 本会话私有记忆\n\n> 「{label}」会话专属的长期记忆，只有本会话读得到。\n> 把值得长期记住的东西写进本文件夹的 .md（决定 / 踩过的坑 / 进行中的任务 / 用户偏好）。\n> 想让本项目所有会话都看到的，写到公共记忆文件夹（见注入提示里的路径）。\n\n（暂无内容）\n");
        let readme = "# 公共记忆（本项目所有会话共享）\n\n> 这里的内容会在本目录下原生 CLI 会话启动/重建时进入上下文快照。放跨会话复用的项目知识、约定、稳定事实。\n> 一事一文件、精炼；临时/私有的东西请写进各自会话的私有记忆文件夹，不要放这里。\n";
        seed_file(&self.root, &self.own.join(self.primary), &primary)?;
        seed_file(&self.root, &self.shared.join("README.md"), readme)?;
        let legacy = legacy_entries(record);
        if !legacy.is_empty() {
            let lines = legacy
                .iter()
                .map(|row| {
                    format!(
                        "- [{}] {}",
                        js_string(&row["type"]),
                        js_string(&row["text"])
                    )
                })
                .collect::<Vec<_>>();
            let body = format!("# 自动提炼记忆（辅助 AI 从周期复盘或被清理的历史中提炼；本文件会被自动覆盖，想长期保留请另写 .md）\n\n{}\n", lines.join("\n"));
            seed_file(&self.root, &self.own.join("_auto.md"), &body)?;
        }
        Ok(())
    }
}

fn seed_file(root: &Path, rel: &Path, text: &str) -> Result<(), ReplyError> {
    if !root.join(rel).exists() {
        let target = files::target(root, &slash_rel(rel), true, true)
            .map_err(|error| browser_error(error, "write"))?;
        target
            .write(text)
            .map_err(|error| io_error(error, "write"))?;
    }
    Ok(())
}

fn slash_rel(path: &Path) -> String {
    path.components()
        .map(|part| part.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn memory_files(root: &Path, rel: &Path) -> Vec<Value> {
    let source = NativeFiles::new(root);
    let path = root.join(rel);
    let mut names = source.names(&path);
    names.retain(|name| name.to_ascii_lowercase().ends_with(".md"));
    names.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    names
        .into_iter()
        .filter_map(|name| {
            let file = files::target(root, &slash_rel(&rel.join(&name)), false, true).ok()?;
            let content = file.read().map(|(content, _)| content).unwrap_or_default();
            Some(json!({"name":name,"content":content}))
        })
        .collect()
}

fn legacy_entries(record: &Value) -> Vec<Value> {
    match &record["memory"] {
        Value::Array(rows) => rows
            .iter()
            .filter(|row| {
                row["text"]
                    .as_str()
                    .is_some_and(|text| !js::js_trim(text).is_empty())
            })
            .cloned()
            .collect(),
        Value::String(text) if !js::js_trim(text).is_empty() => {
            vec![json!({"type":"fact","text":js::js_trim(text),"ts":0})]
        }
        _ => vec![],
    }
}

pub(super) fn session(
    app: &App,
    route: multicc_core::session_routes::Route,
    record: &Value,
    body: &Value,
) -> Reply {
    use multicc_core::session_routes::Route::*;
    let scopes = Scopes::new(app, record)?;
    if route == MemoryActionPost && matches!(record["type"].as_str(), Some("aux" | "gateway")) {
        return Err(ReplyError::new(
            400,
            "system sessions do not have curated memory",
        ));
    }
    match route {
        MemoryGet => {
            scopes.ensure(app, record)?;
            let mut task = scopes.listing(scopes.task().as_deref(), false);
            task["taskId"] = json!(scopes.task_id);
            Ok((
                200,
                json!({
                    "own":scopes.listing(Some(&scopes.own), true),
                    "shared":scopes.listing(Some(&scopes.shared), false),
                    "machine":scopes.listing(Some(&scopes.machine), false),
                    "cli":scopes.listing(scopes.cli.as_deref(), false),
                    "task":task, "legacy":legacy_entries(record),
                }),
            ))
        }
        MemoryActionPost => {
            scopes.ensure(app, record)?;
            curate(app, &scopes, record, body)
        }
        MemoryPut | MemoryDelete => {
            let put = route == MemoryPut;
            let name = policy::trimmed_text(body.get("name"));
            if name.len() <= 3
                || !name.to_ascii_lowercase().ends_with(".md")
                || name.contains("..")
                || !name.chars().all(|c| {
                    c.is_ascii_alphanumeric() || "_.- ".contains(c) || ('一'..='龥').contains(&c)
                })
            {
                let message = if put {
                    "invalid file name (must be a plain *.md name)"
                } else {
                    "invalid file name"
                };
                return Err(ReplyError::new(400, message));
            }
            let dir = if body["scope"] == "shared" {
                &scopes.shared
            } else {
                &scopes.own
            };
            let rel = slash_rel(&dir.join(name));
            if put {
                let content = if body["content"].is_null() {
                    String::new()
                } else {
                    js_string(&body["content"])
                };
                if js::string::utf16_len(&content) > 40_000 {
                    return Err(ReplyError::new(400, "content too long (max 40000)"));
                }
                if let Some(threat) = curated_memory::scan(&content) {
                    return Err(ReplyError::new(
                        400,
                        format!("memory write blocked: {threat}"),
                    ));
                }
                scopes.ensure(app, record)?;
                let file = files::target(&scopes.root, &rel, true, true)
                    .map_err(|e| browser_error(e, "write"))?;
                file.write(&content).map_err(|e| io_error(e, "write"))?;
            } else if scopes.root.is_dir() {
                match files::target(&scopes.root, &rel, true, true) {
                    Ok(file) => file.delete().map_err(|e| io_error(e, "delete"))?,
                    Err(files::Error::MissingParent) => {}
                    Err(error) => return Err(browser_error(error, "delete")),
                }
            }
            Ok((
                200,
                json!({"ok":true,"files":memory_files(&scopes.root, dir)}),
            ))
        }
        _ => unreachable!("session memory route"),
    }
}

fn curate(app: &App, scopes: &Scopes, record: &Value, body: &Value) -> Reply {
    let scope = policy::trimmed_text(body.get("scope")).to_lowercase();
    let scope = if scope.is_empty() {
        "own"
    } else {
        scope.as_str()
    };
    let (dir, label, limit) = match scope {
        "own" => (scopes.own.clone(), "私有", 131072),
        "shared" => (scopes.shared.clone(), "公共", 131072),
        "machine" => (scopes.machine.clone(), "机器全局", 32768),
        "cli" => (
            scopes.cli.clone().ok_or_else(|| {
                ReplyError::new(400, "scope cli resolves to no directory on this session")
            })?,
            "CLI",
            32768,
        ),
        "task" => {
            let id = segment(&body["taskId"])
                .or(scopes.task_id.as_deref())
                .ok_or_else(|| {
                    ReplyError::new(
                        400,
                        "task scope requires a current bound task or an explicit taskId",
                    )
                })?;
            (scopes.project.join("tasks").join(id), "任务", 65536)
        }
        "skill" => {
            let id = segment(&body["skill"]).ok_or_else(|| {
                ReplyError::new(
                    400,
                    "skill scope requires a skill name (safe word characters only)",
                )
            })?;
            (scopes.project.join("skills").join(id), "技能", 32768)
        }
        "employee" => {
            let id = segment(&record["assigneeEmployeeId"])
                .filter(|id| segment(&body["employeeId"]).is_none_or(|asked| asked == *id))
                .ok_or_else(|| {
                    ReplyError::new(
                        400,
                        "employee scope requires the employee assigned to this session",
                    )
                })?;
            (Path::new("_employees").join(id), "员工", 65536)
        }
        _ => {
            return Err(ReplyError::new(
                400,
                "invalid scope (must be one of own/shared/machine/cli/task/skill/employee)",
            ))
        }
    };
    let action = policy::trimmed_text(body.get("action")).to_lowercase();
    if !matches!(action.as_str(), "add" | "replace" | "remove") {
        return Ok((
            400,
            js::to_serde(&curated_memory::error(
                "action must be add, replace, or remove",
            )),
        ));
    }
    let content = if scope == "employee" && action != "remove" {
        let text = body["content"]
            .as_str()
            .ok_or_else(|| ReplyError::new(400, "员工记忆内容必须是字符串"))?;
        let unavailable = || ReplyError::new(503, "保险箱暂不可用，无法安全写入员工记忆");
        app.auth
            .local_vault()
            .ok_or_else(unavailable)?
            .redact_memory_text(JsString::from_rust_str(text))
            .map_err(|_| unavailable())?
    } else {
        JsString::from_rust_str(&policy::body_text(body.get("content")))
    };
    let absolute = files::ensure_scope(&scopes.root, &dir).map_err(ReplyError::storage)?;
    // The curated owner serializes read-modify-write and protects the employee
    // lock. Reject aliases before passing it a pathname.
    let _ = files::target(
        &scopes.root,
        &slash_rel(&dir.join(curated_memory::FILE)),
        true,
        true,
    )
    .map_err(|error| browser_error(error, "write"))?;
    let old_text = JsString::from_rust_str(&policy::body_text(body.get("oldText")));
    let apply = if scope == "employee" {
        curated_memory::employee_action
    } else {
        curated_memory::action
    };
    let result = js::to_serde(&apply(
        &absolute.join(curated_memory::FILE),
        &action,
        content,
        old_text,
        JsValue::Number(limit as f64),
    ));
    let status = if result["ok"] == true {
        notes::append_event(
            &app.workspace_stream,
            &app.data_root,
            record,
            "memory_updated",
            format!("{label}记忆：{}", js_string(&result["message"])),
        );
        200
    } else {
        match result["code"].as_str() {
            Some("employee_memory_busy") => 409,
            Some("employee_memory_lock_error") => 500,
            _ => 400,
        }
    };
    Ok((status, result))
}
