//! `/api/employees*` 原生 Rust 路由（路线 B 虚拟员工权威接口，零 Node Express 依赖）：
//!
//! - `GET|HEAD /api/employees` — 列出虚拟员工、全局 epoch、待采纳建议计数与活跃设备锁
//! - `POST     /api/employees` — 创建虚拟员工
//! - `GET|HEAD /api/employees/:id` — 获取单个员工档案、个人记忆摘要、待采纳建议与活跃锁
//! - `PATCH    /api/employees/:id` — 更新员工档案（支持 `expectedVersion` CAS）
//! - `POST     /api/employees/:id/archive` — 软归档员工（保留历史任务引用）
//! - `POST     /api/employees/:id/restore` — 恢复已归档员工
//! - `GET|HEAD /api/employees/:id/memory` — 读取员工第 7 层个人记忆条目
//! - `POST     /api/employees/:id/memory/action` — 增/改/删个人记忆（经 `curated_memory::scan`）
//! - `GET|HEAD /api/employees/:id/suggestions` — 获取结单经验待采纳建议列表
//! - `POST     /api/employees/:id/suggestions` — 写入待采纳建议（幂等）
//! - `POST     /api/employees/:id/suggestions/:sid/accept` — 采纳并写入 `MEMORY.md`
//! - `POST     /api/employees/:id/suggestions/:sid/dismiss` — 忽略建议
//! - `GET|HEAD /api/employees/:id/locks` — 查询员工活跃设备租约锁
//! - `POST     /api/employees/:id/locks/release` — 手动强行释放设备锁

use std::path::{Path, PathBuf};

use axum::body::Body;
use axum::http::{Method, Response};
use multicc_core::curated_memory;
use multicc_core::employee_store::{
    db_path_for, is_valid_employee_id, now_ms, EmployeeError, EmployeeStore,
    EMPLOYEE_MEMORY_CAP_BYTES,
};
use multicc_core::http_gate::{query_string, query_value};
use multicc_core::js::{JsString, JsValue};
use serde_json::{json, Value};

use crate::app::express::{self, RequestCtx};
use crate::app::App;

// Serialize file and database changes for suggestion decisions in this gateway.
static SUGGESTION_DECISION_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    List,
    Create,
    Get,
    Update,
    Archive,
    Restore,
    MemoryGet,
    MemoryAction,
    SuggestionsGet,
    SuggestionsCreate,
    SuggestionAccept,
    SuggestionDismiss,
    LocksGet,
    LocksRelease,
    Options { allow: &'static str },
}

fn segments(path: &str) -> Option<Vec<&str>> {
    let rest = path.strip_prefix("/api/")?;
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    if rest.is_empty() {
        return None;
    }
    Some(rest.split('/').collect())
}

pub fn claim(method: &Method, path: &str) -> Option<Route> {
    let segs = segments(path)?;
    if !segs.first()?.eq_ignore_ascii_case("employees") {
        return None;
    }
    let m = method.as_str();
    match segs.as_slice() {
        [_] => match m {
            "GET" | "HEAD" => Some(Route::List),
            "POST" => Some(Route::Create),
            "OPTIONS" => Some(Route::Options {
                allow: "GET,HEAD,POST",
            }),
            _ => None,
        },
        [_, id] if !id.is_empty() => match m {
            "GET" | "HEAD" => Some(Route::Get),
            "PATCH" => Some(Route::Update),
            "OPTIONS" => Some(Route::Options {
                allow: "GET,HEAD,PATCH",
            }),
            _ => None,
        },
        [_, id, action] if !id.is_empty() => {
            if action.eq_ignore_ascii_case("archive") {
                return match m {
                    "POST" => Some(Route::Archive),
                    "OPTIONS" => Some(Route::Options { allow: "POST" }),
                    _ => None,
                };
            }
            if action.eq_ignore_ascii_case("restore") {
                return match m {
                    "POST" => Some(Route::Restore),
                    "OPTIONS" => Some(Route::Options { allow: "POST" }),
                    _ => None,
                };
            }
            if action.eq_ignore_ascii_case("memory") {
                return match m {
                    "GET" | "HEAD" => Some(Route::MemoryGet),
                    "OPTIONS" => Some(Route::Options { allow: "GET,HEAD" }),
                    _ => None,
                };
            }
            if action.eq_ignore_ascii_case("suggestions") {
                return match m {
                    "GET" | "HEAD" => Some(Route::SuggestionsGet),
                    "POST" => Some(Route::SuggestionsCreate),
                    "OPTIONS" => Some(Route::Options {
                        allow: "GET,HEAD,POST",
                    }),
                    _ => None,
                };
            }
            if action.eq_ignore_ascii_case("locks") {
                return match m {
                    "GET" | "HEAD" => Some(Route::LocksGet),
                    "OPTIONS" => Some(Route::Options { allow: "GET,HEAD" }),
                    _ => None,
                };
            }
            None
        }
        [_, id, sub, tail] if !id.is_empty() => {
            if sub.eq_ignore_ascii_case("memory") && tail.eq_ignore_ascii_case("action") {
                return match m {
                    "POST" => Some(Route::MemoryAction),
                    "OPTIONS" => Some(Route::Options { allow: "POST" }),
                    _ => None,
                };
            }
            if sub.eq_ignore_ascii_case("locks") && tail.eq_ignore_ascii_case("release") {
                return match m {
                    "POST" => Some(Route::LocksRelease),
                    "OPTIONS" => Some(Route::Options { allow: "POST" }),
                    _ => None,
                };
            }
            None
        }
        [_, id, sub, sid, op] if !id.is_empty() && !sid.is_empty() => {
            if sub.eq_ignore_ascii_case("suggestions") {
                if op.eq_ignore_ascii_case("accept") {
                    return match m {
                        "POST" => Some(Route::SuggestionAccept),
                        "OPTIONS" => Some(Route::Options { allow: "POST" }),
                        _ => None,
                    };
                }
                if op.eq_ignore_ascii_case("dismiss") {
                    return match m {
                        "POST" => Some(Route::SuggestionDismiss),
                        "OPTIONS" => Some(Route::Options { allow: "POST" }),
                        _ => None,
                    };
                }
            }
            None
        }
        _ => None,
    }
}

fn memory_root_for(package_root: &Path) -> PathBuf {
    if let Some(env_val) = std::env::var_os("MULTICC_MEMORY_ROOT") {
        let s = env_val.to_string_lossy().trim().to_string();
        if !s.is_empty() {
            return PathBuf::from(s);
        }
    }
    package_root.join("memories")
}

fn employee_memory_file(data_root: &Path, emp_id: &str) -> PathBuf {
    memory_root_for(data_root)
        .join("_employees")
        .join(emp_id)
        .join(curated_memory::FILE)
}

fn read_employee_memory_entries(data_root: &Path, emp_id: &str) -> std::io::Result<Value> {
    let file = employee_memory_file(data_root, emp_id);
    let list = curated_memory::entries(&file)?;
    let entries: Vec<String> = list.iter().map(|s| s.to_string_lossy()).collect();
    let chars: usize = entries.iter().map(|s| s.encode_utf16().count()).sum();
    let limit = EMPLOYEE_MEMORY_CAP_BYTES;
    let percent = if limit > 0 {
        ((chars as f64 / limit as f64) * 100.0).floor() as u64
    } else {
        0
    };
    Ok(json!({
        "file": file.to_string_lossy(),
        "entryCount": entries.len(),
        "entries": entries,
        "usage": { "chars": chars, "limit": limit, "percent": percent }
    }))
}

fn memory_read_error() -> (u16, Value) {
    (
        500,
        json!({ "ok": false, "code": "employee_memory_read_error", "error": "无法读取员工记忆" }),
    )
}

fn apply_employee_memory_action(
    data_root: &Path,
    emp_id: &str,
    op: &str,
    content: &str,
    old_text: &str,
) -> (u16, Value) {
    if !matches!(op, "add" | "replace" | "remove") {
        return (
            400,
            json!({ "ok": false, "error": "action 必须是 add、replace 或 remove", "code": "invalid_memory_action" }),
        );
    }
    let file = employee_memory_file(data_root, emp_id);
    if let Some(parent) = file.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            return (
                500,
                json!({ "ok": false, "error": format!("创建员工记忆目录失败：{e}"), "code": "memory_dir_error" }),
            );
        }
    }
    let result = curated_memory::employee_action(
        &file,
        op,
        JsString::from(content),
        JsString::from(old_text),
        JsValue::Number(EMPLOYEE_MEMORY_CAP_BYTES as f64),
    );
    let json_text = multicc_core::js::json_stringify(&result).unwrap_or_else(|| "{}".into());
    let parsed: Value = serde_json::from_str(&json_text).unwrap_or_else(|_| json!({ "ok": false }));
    let ok = parsed.get("ok").and_then(Value::as_bool).unwrap_or(false);
    let status = if ok {
        200
    } else {
        match parsed.get("code").and_then(Value::as_str) {
            Some("employee_memory_busy") => 409,
            Some("employee_memory_lock_error") => 500,
            _ => 400,
        }
    };
    (status, parsed)
}

fn err_response(err: EmployeeError) -> (u16, Value) {
    (
        err.status_code(),
        json!({
            "ok": false,
            "error": err.message(),
            "code": err.error_code(),
        }),
    )
}

pub fn dispatch_sync(
    data_root: &Path,
    package_root: &Path,
    route: Route,
    path: &str,
    original_url: &str,
    body: &Value,
) -> (u16, Value) {
    let segs = segments(path).unwrap_or_default();
    let emp_id = segs.get(1).copied().unwrap_or("");
    let sug_id = segs.get(3).copied().unwrap_or("");

    let mut store = match EmployeeStore::open(&db_path_for(data_root)) {
        Ok(s) => s,
        Err(e) => return err_response(e),
    };

    match route {
        Route::List => {
            let include_archived = matches!(
                query_string(&query_value(original_url, "includeArchived")).as_str(),
                "1" | "true" | "yes"
            );
            let employees = match store.list(include_archived) {
                Ok(v) => v,
                Err(e) => return err_response(e),
            };
            let epoch = store.epoch().unwrap_or(1);
            let pending = store.pending_suggestion_counts().unwrap_or_default();
            let active_leases = store.list_active_leases(None, now_ms()).unwrap_or_default();
            (
                200,
                json!({
                    "ok": true,
                    "employees": employees,
                    "epoch": epoch,
                    "pendingSuggestions": pending,
                    "activeLeases": active_leases,
                }),
            )
        }
        Route::Create => match store.create(body) {
            Ok(emp) => {
                let epoch = store.epoch().unwrap_or(1);
                (201, json!({ "ok": true, "employee": emp, "epoch": epoch }))
            }
            Err(e) => err_response(e),
        },
        Route::Get => {
            if !is_valid_employee_id(emp_id) {
                return err_response(EmployeeError::NotFound(format!("找不到虚拟员工：{emp_id}")));
            }
            match store.get(emp_id) {
                Ok(Some(emp)) => {
                    let epoch = store.epoch().unwrap_or(1);
                    let memory = match read_employee_memory_entries(package_root, emp_id) {
                        Ok(memory) => memory,
                        Err(_) => return memory_read_error(),
                    };
                    let suggestions = store.list_suggestions(emp_id, None).unwrap_or_default();
                    let active_leases = store
                        .list_active_leases(Some(emp_id), now_ms())
                        .unwrap_or_default();
                    (
                        200,
                        json!({
                            "ok": true,
                            "employee": emp,
                            "epoch": epoch,
                            "memory": memory,
                            "suggestions": suggestions,
                            "activeLeases": active_leases,
                        }),
                    )
                }
                Ok(None) => {
                    err_response(EmployeeError::NotFound(format!("找不到虚拟员工：{emp_id}")))
                }
                Err(e) => err_response(e),
            }
        }
        Route::Update => match store.update(emp_id, body) {
            Ok(emp) => {
                let epoch = store.epoch().unwrap_or(1);
                (200, json!({ "ok": true, "employee": emp, "epoch": epoch }))
            }
            Err(e) => err_response(e),
        },
        Route::Archive => match store.set_archived(emp_id, true) {
            Ok(emp) => {
                let epoch = store.epoch().unwrap_or(1);
                (200, json!({ "ok": true, "employee": emp, "epoch": epoch }))
            }
            Err(e) => err_response(e),
        },
        Route::Restore => match store.set_archived(emp_id, false) {
            Ok(emp) => {
                let epoch = store.epoch().unwrap_or(1);
                (200, json!({ "ok": true, "employee": emp, "epoch": epoch }))
            }
            Err(e) => err_response(e),
        },
        Route::MemoryGet => match store.get(emp_id) {
            Ok(Some(_)) => {
                let memory = match read_employee_memory_entries(package_root, emp_id) {
                    Ok(memory) => memory,
                    Err(_) => return memory_read_error(),
                };
                (
                    200,
                    json!({ "ok": true, "employeeId": emp_id, "memory": memory }),
                )
            }
            Ok(None) => err_response(EmployeeError::NotFound(format!("找不到虚拟员工：{emp_id}"))),
            Err(e) => err_response(e),
        },
        Route::MemoryAction => match store.get(emp_id) {
            Ok(Some(_)) => {
                let op = body.get("action").and_then(Value::as_str).unwrap_or("");
                let content = body.get("content").and_then(Value::as_str).unwrap_or("");
                let old_text = body.get("oldText").and_then(Value::as_str).unwrap_or("");
                apply_employee_memory_action(package_root, emp_id, op, content, old_text)
            }
            Ok(None) => err_response(EmployeeError::NotFound(format!("找不到虚拟员工：{emp_id}"))),
            Err(e) => err_response(e),
        },
        Route::SuggestionsGet => match store.get(emp_id) {
            Ok(Some(_)) => {
                let status_q = query_string(&query_value(original_url, "status"));
                let status_opt = if status_q.is_empty() {
                    None
                } else {
                    Some(status_q.as_str())
                };
                match store.list_suggestions(emp_id, status_opt) {
                    Ok(items) => (200, json!({ "ok": true, "suggestions": items })),
                    Err(e) => err_response(e),
                }
            }
            Ok(None) => err_response(EmployeeError::NotFound(format!("找不到虚拟员工：{emp_id}"))),
            Err(e) => err_response(e),
        },
        Route::SuggestionsCreate => {
            let task_id = body.get("taskId").and_then(Value::as_str).unwrap_or("");
            let segment_key = body.get("segmentKey").and_then(Value::as_str).unwrap_or("");
            let content = body.get("content").and_then(Value::as_str).unwrap_or("");
            match store.create_suggestion(emp_id, task_id, segment_key, content) {
                Ok(suggestion) => (201, json!({ "ok": true, "suggestion": suggestion })),
                Err(e) => err_response(e),
            }
        }
        Route::SuggestionAccept => {
            let _guard = SUGGESTION_DECISION_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let edited = body.get("content").and_then(Value::as_str);
            // 先查存在性与待写入文本，成功落盘 MEMORY.md 后再置 accepted，避免状态与文件不一致
            let existing = match store.get_suggestion(emp_id, sug_id) {
                Ok(item) => item,
                Err(e) => return err_response(e),
            };
            let Some(cur) = existing else {
                return err_response(EmployeeError::NotFound(format!("找不到经验建议：{sug_id}")));
            };
            let text_to_write = edited
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(cur.content.as_str());
            let text_to_write = match EmployeeStore::validate_suggestion_content(text_to_write) {
                Ok(text) => text,
                Err(e) => return err_response(e),
            };
            if cur.status != "pending" {
                return if cur.status == "accepted" && cur.content == text_to_write {
                    (200, json!({ "ok": true, "suggestion": cur }))
                } else {
                    err_response(EmployeeError::AlreadyExists("经验建议已处理".into()))
                };
            }
            let (mem_status, mem_res) =
                apply_employee_memory_action(package_root, emp_id, "add", text_to_write, "");
            if mem_status >= 400 {
                return (mem_status, mem_res);
            }
            match store.resolve_suggestion(emp_id, sug_id, true, Some(text_to_write)) {
                Ok(suggestion) => (
                    200,
                    json!({ "ok": true, "suggestion": suggestion, "memory": mem_res }),
                ),
                Err(e) => err_response(e),
            }
        }
        Route::SuggestionDismiss => {
            let _guard = SUGGESTION_DECISION_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            match store.resolve_suggestion(emp_id, sug_id, false, None) {
                Ok(suggestion) => (200, json!({ "ok": true, "suggestion": suggestion })),
                Err(e) => err_response(e),
            }
        }
        Route::LocksGet => match store.get(emp_id) {
            Ok(Some(_)) => match store.list_active_leases(Some(emp_id), now_ms()) {
                Ok(leases) => (200, json!({ "ok": true, "leases": leases })),
                Err(e) => err_response(e),
            },
            Ok(None) => err_response(EmployeeError::NotFound(format!("找不到虚拟员工：{emp_id}"))),
            Err(e) => err_response(e),
        },
        Route::LocksRelease => match store.get(emp_id) {
            Ok(Some(_)) => {
                let key = body.get("resourceKey").and_then(Value::as_str);
                match store.force_release_for_employee(emp_id, key) {
                    Ok(released) => (200, json!({ "ok": true, "released": released })),
                    Err(e) => err_response(e),
                }
            }
            Ok(None) => err_response(EmployeeError::NotFound(format!("找不到虚拟员工：{emp_id}"))),
            Err(e) => err_response(e),
        },
        Route::Options { .. } => (200, json!({ "ok": true })),
    }
}

async fn legacy_redact(host_port_num: u16, content: String) -> Result<String, ()> {
    let answer = crate::host_port::call_with(
        host_port_num,
        "/api/__host/secrets-vault",
        &json!({"op":"redact-memory","text":content}),
        std::time::Duration::from_secs(5),
    )
    .await
    .map_err(|_| ())?;
    if answer["ok"] != true {
        return Err(());
    }
    answer["text"].as_str().map(str::to_owned).ok_or(())
}

async fn redact_memory_text<Fut>(
    redact: &impl Fn(String) -> Fut,
    content: String,
) -> Result<String, (u16, Value)>
where
    Fut: std::future::Future<Output = Result<String, ()>>,
{
    let had_content = !content.trim().is_empty();
    redact(content)
        .await
        .ok()
        .filter(|clean| !had_content || !clean.trim().is_empty())
        .ok_or_else(|| {
            (
                503,
                json!({
                    "ok":false, "code":"memory_redaction_unavailable",
                    "error":"保险箱暂不可用，无法安全写入员工记忆"
                }),
            )
        })
}

async fn prepare_memory_payload_with<Fut>(
    data_root: &Path,
    route: Route,
    request_path: &str,
    body: &Value,
    redact: &impl Fn(String) -> Fut,
) -> Result<Value, (u16, Value)>
where
    Fut: std::future::Future<Output = Result<String, ()>>,
{
    let mut payload = body.clone();
    let needs_redaction = match route {
        Route::MemoryAction => matches!(
            body.get("action").and_then(Value::as_str),
            Some("add" | "replace")
        ),
        Route::SuggestionsCreate | Route::SuggestionAccept => true,
        _ => false,
    };
    if needs_redaction {
        if route == Route::SuggestionsCreate {
            for key in ["taskId", "segmentKey"] {
                if let Some(value) = body.get(key).and_then(Value::as_str) {
                    let clean = redact_memory_text(redact, value.to_owned()).await?;
                    if clean != value {
                        return Err((
                            400,
                            json!({"ok":false, "code":"memory_identifier_contains_secret", "error":"建议标识中包含敏感信息"}),
                        ));
                    }
                }
            }
        }
        let mut content = body
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        // An unedited acceptance still needs the current vault's redaction, including
        // suggestions written before this protection existed.
        if route == Route::SuggestionAccept && content.trim().is_empty() {
            let root = data_root.to_path_buf();
            let path = request_path.to_owned();
            let lookup = tokio::task::spawn_blocking(move || {
                let parts = segments(&path).unwrap_or_default();
                let emp = parts.get(1).copied().unwrap_or("");
                let id = parts.get(3).copied().unwrap_or("");
                EmployeeStore::open(&db_path_for(&root))?
                    .get_suggestion(emp, id)?
                    .ok_or_else(|| EmployeeError::NotFound("找不到经验建议".into()))
            })
            .await;
            content = match lookup {
                Ok(Ok(suggestion)) => suggestion.content,
                Ok(Err(error)) => {
                    return Err(err_response(error));
                }
                Err(_) => {
                    return Err((
                        500,
                        json!({"ok":false, "error":"employee suggestion lookup failed"}),
                    ))
                }
            };
        }
        let clean = redact_memory_text(redact, content).await?;
        if let Some(object) = payload.as_object_mut() {
            object.insert("content".into(), Value::String(clean));
        } else {
            return Err((
                400,
                json!({"ok":false, "error":"request body must be an object"}),
            ));
        }
    }
    Ok(payload)
}

#[cfg(test)]
async fn prepare_memory_payload(
    data_root: &Path,
    route: Route,
    request_path: &str,
    body: &Value,
    host_port_num: u16,
) -> Result<Value, (u16, Value)> {
    prepare_memory_payload_with(data_root, route, request_path, body, &|text| {
        legacy_redact(host_port_num, text)
    })
    .await
}

async fn notify_employee_change(host_port_num: u16) {
    if host_port_num != 0 {
        // The read model also reconciles periodically if the host is unavailable.
        let _ = crate::host_port::call_with(
            host_port_num,
            "/api/__host/air",
            &json!({"op":"employees-changed"}),
            std::time::Duration::from_secs(2),
        )
        .await;
    }
}

pub async fn handle(
    app: &std::sync::Arc<App>,
    route: Route,
    ctx: &RequestCtx,
    body: &Value,
    host_port_num: u16,
) -> Response<Body> {
    if !app.node_enabled {
        return handle_local(
            app,
            route,
            ctx,
            body,
            |text| {
                let vault = app.auth.local_vault();
                async move {
                    let vault = vault.ok_or(())?;
                    tokio::task::spawn_blocking(move || {
                        vault
                            .redact_memory_text(multicc_core::js::JsString::from_rust_str(&text))
                            .map(|redacted| redacted.to_string_lossy())
                            .map_err(|_| ())
                    })
                    .await
                    .map_err(|_| ())?
                }
            },
            || async {
                if let Err(error) = super::air_routes::native::refresh_after_write(app).await {
                    eprintln!(
                        "[multicc-gateway] could not refresh Air after employee write: {error}"
                    );
                }
            },
        )
        .await;
    }
    handle_local(
        app,
        route,
        ctx,
        body,
        |text| legacy_redact(host_port_num, text),
        || notify_employee_change(host_port_num),
    )
    .await
}

/// Use the live vault owner for exact-secret redaction and the AIR owner for
/// change notification. A vault failure rejects memory writes before any I/O.
pub async fn handle_local<Redacted, Notification>(
    app: &App,
    route: Route,
    ctx: &RequestCtx,
    body: &Value,
    redact: impl Fn(String) -> Redacted,
    employees_changed: impl FnOnce() -> Notification,
) -> Response<Body>
where
    Redacted: std::future::Future<Output = Result<String, ()>>,
    Notification: std::future::Future<Output = ()>,
{
    if let Route::Options { allow } = route {
        return express::send(
            ctx,
            200,
            "text/html; charset=utf-8",
            allow.as_bytes().to_vec(),
            &[("Allow", allow)],
        );
    }
    let payload =
        match prepare_memory_payload_with(&app.data_root, route, &ctx.path, body, &redact).await {
            Ok(payload) => payload,
            Err((status, value)) => {
                return express::json(ctx, status, &value, &[("Cache-Control", "no-store")])
            }
        };
    let data_root = app.data_root.clone();
    let package_root = app.package_root.clone();
    let path = ctx.path.clone();
    let original_url = ctx.original_url.clone();
    let answered = tokio::task::spawn_blocking(move || {
        dispatch_sync(
            &data_root,
            &package_root,
            route,
            &path,
            &original_url,
            &payload,
        )
    })
    .await;
    match answered {
        Ok((status, value)) => {
            if (200..300).contains(&status)
                && matches!(
                    route,
                    Route::Create | Route::Update | Route::Archive | Route::Restore
                )
            {
                employees_changed().await;
            }
            express::json(ctx, status, &value, &[("Cache-Control", "no-store")])
        }
        Err(_) => express::error(ctx, 500, "employee route panicked"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn employee_changes_notify_the_air_host_after_success() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let host = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            loop {
                let mut chunk = [0; 2048];
                let n = stream.read(&mut chunk).await.unwrap();
                assert_ne!(n, 0);
                request.extend_from_slice(&chunk[..n]);
                if request
                    .windows(b"employees-changed".len())
                    .any(|w| w == b"employees-changed")
                {
                    break;
                }
            }
            assert!(String::from_utf8_lossy(&request).contains("/api/__host/air"));
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\n\r\n{\"ok\":true}").await.unwrap();
        });
        notify_employee_change(port).await;
        host.await.unwrap();
        notify_employee_change(0).await;
    }

    async fn redaction_host() -> u16 {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut bytes = Vec::new();
                let (offset, length) = loop {
                    let mut chunk = [0; 4096];
                    let n = stream.read(&mut chunk).await.unwrap();
                    assert!(n > 0);
                    bytes.extend_from_slice(&chunk[..n]);
                    if let Some(pos) = bytes.windows(4).position(|v| v == b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&bytes[..pos]);
                        let length = headers
                            .lines()
                            .find_map(|line| {
                                let (key, value) = line.split_once(':')?;
                                key.eq_ignore_ascii_case("content-length")
                                    .then(|| value.trim().parse::<usize>().unwrap())
                            })
                            .unwrap();
                        if bytes.len() >= pos + 4 + length {
                            break (pos + 4, length);
                        }
                    }
                };
                let request: Value =
                    serde_json::from_slice(&bytes[offset..offset + length]).unwrap();
                assert_eq!(request["op"], "redact-memory");
                let text = request["text"]
                    .as_str()
                    .unwrap()
                    .replace("test-private-secret", "[REDACTED]");
                let response = json!({"ok":true, "text":text}).to_string();
                let header = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", response.len());
                stream.write_all(header.as_bytes()).await.unwrap();
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        });
        port
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "multicc-emp-route-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn route_claim_matches_all_employee_endpoints() {
        assert_eq!(claim(&Method::GET, "/api/employees"), Some(Route::List));
        assert_eq!(claim(&Method::POST, "/api/employees"), Some(Route::Create));
        assert_eq!(
            claim(&Method::GET, "/api/employees/emp_a1"),
            Some(Route::Get)
        );
        assert_eq!(
            claim(&Method::PATCH, "/api/employees/emp_a1"),
            Some(Route::Update)
        );
        assert_eq!(
            claim(&Method::POST, "/api/employees/emp_a1/archive"),
            Some(Route::Archive)
        );
        assert_eq!(
            claim(&Method::POST, "/api/employees/emp_a1/restore"),
            Some(Route::Restore)
        );
        assert_eq!(
            claim(&Method::GET, "/api/employees/emp_a1/memory"),
            Some(Route::MemoryGet)
        );
        assert_eq!(
            claim(&Method::POST, "/api/employees/emp_a1/memory/action"),
            Some(Route::MemoryAction)
        );
        assert_eq!(
            claim(&Method::GET, "/api/employees/emp_a1/suggestions"),
            Some(Route::SuggestionsGet)
        );
        assert_eq!(
            claim(
                &Method::POST,
                "/api/employees/emp_a1/suggestions/ems_1/accept"
            ),
            Some(Route::SuggestionAccept)
        );
        assert_eq!(
            claim(
                &Method::POST,
                "/api/employees/emp_a1/suggestions/ems_1/dismiss"
            ),
            Some(Route::SuggestionDismiss)
        );
        assert_eq!(
            claim(&Method::GET, "/api/employees/emp_a1/locks"),
            Some(Route::LocksGet)
        );
        assert_eq!(
            claim(&Method::POST, "/api/employees/emp_a1/locks/release"),
            Some(Route::LocksRelease)
        );
    }

    #[test]
    fn end_to_end_create_suggestion_accept_writes_employee_memory_file() {
        let root = temp_dir("e2e");
        // 创建员工
        let (st, created) = dispatch_sync(
            &root,
            &root,
            Route::Create,
            "/api/employees",
            "/api/employees",
            &json!({ "name": "阿琳", "avatar": "📱", "title": "TikTok专员" }),
        );
        assert_eq!(st, 201);
        let emp_id = created["employee"]["id"].as_str().unwrap().to_string();

        // 写入待采纳建议
        let (st_s, sug) = dispatch_sync(
            &root,
            &root,
            Route::SuggestionsCreate,
            &format!("/api/employees/{emp_id}/suggestions"),
            &format!("/api/employees/{emp_id}/suggestions"),
            &json!({ "taskId": "tsk_1", "segmentKey": "seg_1", "content": "[规则] 每发15条私信停顿60秒" }),
        );
        assert_eq!(st_s, 201);
        let sid = sug["suggestion"]["id"].as_str().unwrap().to_string();

        // 采纳建议 -> 自动落盘 memories/_employees/<id>/MEMORY.md
        let (st_a, acc) = dispatch_sync(
            &root,
            &root,
            Route::SuggestionAccept,
            &format!("/api/employees/{emp_id}/suggestions/{sid}/accept"),
            &format!("/api/employees/{emp_id}/suggestions/{sid}/accept"),
            &json!({}),
        );
        assert_eq!(st_a, 200);
        assert_eq!(acc["suggestion"]["status"], "accepted");

        // 读回记忆确认已持久落盘
        let (st_m, mem) = dispatch_sync(
            &root,
            &root,
            Route::MemoryGet,
            &format!("/api/employees/{emp_id}/memory"),
            &format!("/api/employees/{emp_id}/memory"),
            &json!({}),
        );
        assert_eq!(st_m, 200);
        assert_eq!(mem["memory"]["entryCount"], 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn suggestion_retries_and_invalid_edits_do_not_change_memory() {
        let root = temp_dir("suggestion-decisions");
        let (_, created) = dispatch_sync(
            &root,
            &root,
            Route::Create,
            "/api/employees",
            "/api/employees",
            &json!({"name":"质检"}),
        );
        let id = created["employee"]["id"].as_str().unwrap();
        let base = format!("/api/employees/{id}/suggestions");
        let (_, created) = dispatch_sync(
            &root,
            &root,
            Route::SuggestionsCreate,
            &base,
            &base,
            &json!({"taskId":"tsk_a", "segmentKey":"segment-a", "content":"交付前核对验收清单"}),
        );
        let suggestion = created["suggestion"]["id"].as_str().unwrap();
        let path = format!("{base}/{suggestion}/accept");
        assert_eq!(
            dispatch_sync(
                &root,
                &root,
                Route::SuggestionAccept,
                &path,
                &path,
                &json!({"content":"甲".repeat(601)})
            )
            .0,
            400
        );
        assert!(curated_memory::entries(&employee_memory_file(&root, id))
            .unwrap()
            .is_empty());
        assert_eq!(
            dispatch_sync(
                &root,
                &root,
                Route::SuggestionAccept,
                &path,
                &path,
                &json!({})
            )
            .0,
            200
        );
        assert_eq!(
            dispatch_sync(
                &root,
                &root,
                Route::SuggestionAccept,
                &path,
                &path,
                &json!({})
            )
            .0,
            200
        );
        assert_eq!(
            dispatch_sync(
                &root,
                &root,
                Route::SuggestionAccept,
                &path,
                &path,
                &json!({"content":"另一条不同的复用经验"})
            )
            .0,
            409
        );
        assert_eq!(
            dispatch_sync(
                &root,
                &root,
                Route::SuggestionDismiss,
                &path,
                &path,
                &json!({})
            )
            .0,
            409
        );
        assert_eq!(
            curated_memory::entries(&employee_memory_file(&root, id))
                .unwrap()
                .len(),
            1
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn memory_defaults_to_package_root_even_with_separate_data_root() {
        let root = temp_dir("memory-root");
        let data = root.join("data");
        let package = root.join("package");
        std::fs::create_dir_all(&data).unwrap();
        let (_, created) = dispatch_sync(
            &data,
            &package,
            Route::Create,
            "/api/employees",
            "/api/employees",
            &json!({"name":"质检"}),
        );
        let id = created["employee"]["id"].as_str().unwrap();
        let path = format!("/api/employees/{id}/memory/action");
        assert_eq!(
            dispatch_sync(
                &data,
                &package,
                Route::MemoryAction,
                &path,
                &path,
                &json!({"action":"add", "content":"完成前核对交付清单"})
            )
            .0,
            200
        );
        assert!(employee_memory_file(&package, id).exists());
        assert!(!employee_memory_file(&data, id).exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn memory_reads_report_io_errors_instead_of_returning_empty_entries() {
        let root = temp_dir("memory-read-error");
        let (_, created) = dispatch_sync(
            &root,
            &root,
            Route::Create,
            "/api/employees",
            "/api/employees",
            &json!({"name":"质检"}),
        );
        let id = created["employee"]["id"].as_str().unwrap();
        let base = format!("/api/employees/{id}");
        let memory = format!("{base}/memory");
        // A missing file is an empty memory, but a directory at the file path is an I/O error.
        let (status, value) =
            dispatch_sync(&root, &root, Route::MemoryGet, &memory, &memory, &json!({}));
        assert_eq!(status, 200);
        assert_eq!(value["memory"]["entryCount"], 0);
        std::fs::create_dir_all(employee_memory_file(&root, id)).unwrap();
        for (route, path) in [(Route::MemoryGet, &memory), (Route::Get, &base)] {
            let (status, value) = dispatch_sync(&root, &root, route, path, path, &json!({}));
            assert_eq!(status, 500);
            assert_eq!(value["code"], "employee_memory_read_error");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn employee_memory_write_rejects_unsafe_lock_file() {
        let root = temp_dir("memory-lock-error");
        let (_, created) = dispatch_sync(
            &root,
            &root,
            Route::Create,
            "/api/employees",
            "/api/employees",
            &json!({"name":"质检"}),
        );
        let id = created["employee"]["id"].as_str().unwrap();
        let file = employee_memory_file(&root, id);
        let dir = file.parent().unwrap();
        std::fs::create_dir_all(dir).unwrap();
        std::os::unix::fs::symlink(dir.join("missing"), dir.join(".employee-memory.lock")).unwrap();
        let path = format!("/api/employees/{id}/memory/action");
        let (status, value) = dispatch_sync(
            &root,
            &root,
            Route::MemoryAction,
            &path,
            &path,
            &json!({"action":"add", "content":"完成前核对交付清单"}),
        );
        assert_eq!(status, 500);
        assert_eq!(value["code"], "employee_memory_lock_error");
        assert!(!file.exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn manual_writes_redact_and_fail_closed_when_vault_is_unavailable() {
        let root = temp_dir("manual-redaction");
        let (_, created) = dispatch_sync(
            &root,
            &root,
            Route::Create,
            "/api/employees",
            "/api/employees",
            &json!({"name":"质检"}),
        );
        let employee = created["employee"]["id"].as_str().unwrap();
        let memory_path = format!("/api/employees/{employee}/memory/action");
        let body = json!({"action":"add", "content":"交付前检查 test-private-secret 配置"});
        let err = prepare_memory_payload(&root, Route::MemoryAction, &memory_path, &body, 0)
            .await
            .unwrap_err();
        assert_eq!(err.0, 503);
        assert!(!employee_memory_file(&root, employee).exists());
        let payload = prepare_memory_payload(
            &root,
            Route::MemoryAction,
            &memory_path,
            &body,
            redaction_host().await,
        )
        .await
        .unwrap();
        assert_eq!(
            dispatch_sync(
                &root,
                &root,
                Route::MemoryAction,
                &memory_path,
                &memory_path,
                &payload
            )
            .0,
            200
        );
        let file = std::fs::read_to_string(employee_memory_file(&root, employee)).unwrap();
        assert!(!file.contains("test-private-secret"));
        assert!(file.contains("[REDACTED]"));

        let suggestions = format!("/api/employees/{employee}/suggestions");
        let body = json!({"taskId":"tsk_a", "segmentKey":"seg-a", "content":"检查 test-private-secret 配置再交付"});
        let payload = prepare_memory_payload(
            &root,
            Route::SuggestionsCreate,
            &suggestions,
            &body,
            redaction_host().await,
        )
        .await
        .unwrap();
        let (_, suggestion) = dispatch_sync(
            &root,
            &root,
            Route::SuggestionsCreate,
            &suggestions,
            &suggestions,
            &payload,
        );
        assert!(!suggestion.to_string().contains("test-private-secret"));

        for field in ["taskId", "segmentKey"] {
            let mut body =
                json!({"taskId":"tsk_a", "segmentKey":"seg-a", "content":"检查配置再交付"});
            body[field] = "test-private-secret".into();
            let err = prepare_memory_payload(
                &root,
                Route::SuggestionsCreate,
                &suggestions,
                &body,
                redaction_host().await,
            )
            .await
            .unwrap_err();
            assert_eq!(err.0, 400);
            assert_eq!(err.1["code"], "memory_identifier_contains_secret");
            assert!(!err.1.to_string().contains("test-private-secret"));
        }
        let body = json!({"taskId":"tsk_a", "segmentKey":"seg-safe", "content":"检查配置再交付"});
        assert_eq!(
            prepare_memory_payload(&root, Route::SuggestionsCreate, &suggestions, &body, 0)
                .await
                .unwrap_err()
                .0,
            503
        );
        let (_, listed) = dispatch_sync(
            &root,
            &root,
            Route::SuggestionsGet,
            &suggestions,
            &suggestions,
            &json!({}),
        );
        assert_eq!(listed["suggestions"].as_array().unwrap().len(), 1);

        // A legacy suggestion created before redaction was introduced is sanitized at acceptance.
        let (_, legacy) = dispatch_sync(
            &root,
            &root,
            Route::SuggestionsCreate,
            &suggestions,
            &suggestions,
            &json!({"taskId":"tsk_a", "segmentKey":"legacy", "content":"检查 test-private-secret 后再执行"}),
        );
        let id = legacy["suggestion"]["id"].as_str().unwrap();
        let accept = format!("{suggestions}/{id}/accept");
        assert_eq!(
            prepare_memory_payload(&root, Route::SuggestionAccept, &accept, &json!({}), 0)
                .await
                .unwrap_err()
                .0,
            503
        );
        let payload = prepare_memory_payload(
            &root,
            Route::SuggestionAccept,
            &accept,
            &json!({}),
            redaction_host().await,
        )
        .await
        .unwrap();
        assert_eq!(
            dispatch_sync(
                &root,
                &root,
                Route::SuggestionAccept,
                &accept,
                &accept,
                &payload
            )
            .0,
            200
        );
        let file = std::fs::read_to_string(employee_memory_file(&root, employee)).unwrap();
        assert!(!file.contains("test-private-secret"));
        let _ = std::fs::remove_dir_all(root);
    }
}
