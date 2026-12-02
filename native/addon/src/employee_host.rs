//! N-API 薄桥：向迁移期宿主暴露 `multicc_core::employee_store`（所有规则与事务都在 Rust）。
mod facade;
use multicc_core::employee_store::{
    build_skill_allowlist_hint, leases::AcquireOutcome, EmployeeStore,
};
use napi_derive::napi;
use serde_json::json;
use std::path::Path;

/// Resolve the launch policy off the Node event loop. The caller treats the
/// result as a per-turn snapshot and rejects a changed assignment before use.
#[napi]
pub async fn employee_skill_policy_async(db_path: String, id: String) -> napi::Result<String> {
    tokio::task::spawn_blocking(move || {
        let path = Path::new(&db_path);
        if !path.is_file() {
            return Err(napi::Error::from_reason("employee skill policy store is unavailable"));
        }
        let employee = EmployeeStore::open(path)
            .and_then(|store| store.get(&id))
            .map_err(|e| napi::Error::from_reason(e.message()))?
            .ok_or_else(|| napi::Error::from_reason("employee skill policy is unavailable"))?;
        let hint = build_skill_allowlist_hint(&employee);
        let allowed = if employee.skills_policy == "allowlist" {
            json!(employee.allowed_skills)
        } else {
            serde_json::Value::Null
        };
        Ok(json!({"employeeId": employee.id, "key": format!("{}:{}", employee.id, employee.version), "allowedSkills": allowed, "skillHint": hint}).to_string())
    }).await.map_err(|e| napi::Error::from_reason(format!("employee skill policy worker failed: {e}")))?
}

#[napi]
pub fn employee_get(db_path: String, id: String) -> String {
    let path = Path::new(&db_path);
    if !path.exists() {
        return "null".to_string();
    }
    let Ok(store) = EmployeeStore::open(path) else {
        return "null".to_string();
    };
    match store.get(&id) {
        Ok(Some(emp)) => {
            let hint = build_skill_allowlist_hint(&emp);
            let snapshot = emp.snapshot();
            json!({
                "employee": emp,
                "snapshot": snapshot,
                "skillHint": hint,
            })
            .to_string()
        }
        _ => "null".to_string(),
    }
}

#[napi]
pub fn employee_epoch(db_path: String) -> f64 {
    let path = Path::new(&db_path);
    if !path.exists() {
        return 0.0;
    }
    EmployeeStore::open(path)
        .and_then(|store| store.epoch())
        .map(|v| v as f64)
        .unwrap_or(0.0)
}

#[napi]
pub fn employee_task_defaults(
    db_path: String,
    employee_id: String,
    runtime_json: String,
) -> String {
    let result = (|| {
        let store = EmployeeStore::open(Path::new(&db_path))?;
        let employee = store.get(&employee_id)?.ok_or_else(|| {
            multicc_core::employee_store::EmployeeError::NotFound(format!(
                "找不到虚拟员工：{employee_id}"
            ))
        })?;
        let runtime = serde_json::from_str(&runtime_json).unwrap_or(json!({}));
        multicc_core::employee_store::task_policy::task_defaults(&employee, &runtime)
    })();
    match result {
        Ok(value) => value.to_string(),
        Err(error) => json!({"ok":false,"code":error.error_code(),"error":error.message(),"status":error.status_code()}).to_string(),
    }
}

#[napi]
pub async fn employee_task_defaults_async(
    db_path: String,
    employee_id: String,
    runtime_json: String,
) -> napi::Result<String> {
    tokio::task::spawn_blocking(move || employee_task_defaults(db_path, employee_id, runtime_json))
        .await
        .map_err(|e| napi::Error::from_reason(format!("employee task defaults worker failed: {e}")))
}

#[napi]
pub fn employee_heartbeat_locks(db_path: String, task_id: String, now_ms: f64) -> f64 {
    let path = Path::new(&db_path);
    if !path.exists() {
        return 0.0;
    }
    EmployeeStore::open(path)
        .and_then(|mut store| store.heartbeat_locks(&task_id, now_ms as i64))
        .map(|n| n as f64)
        .unwrap_or(0.0)
}

#[napi]
pub fn employee_acquire_locks(
    db_path: String,
    task_id: String,
    session_id: String,
    employee_id: String,
    now_ms: f64,
) -> String {
    let path = Path::new(&db_path);
    if !path.exists() {
        return json!({ "ok": false, "code": "employee_store_unavailable", "error": "员工数据库不可用" }).to_string();
    }
    let mut store = match EmployeeStore::open(path) {
        Ok(s) => s,
        Err(e) => {
            return json!({ "ok": false, "error": e.message(), "code": e.error_code() }).to_string()
        }
    };
    let emp = match store.get(&employee_id) {
        Ok(Some(e)) => e,
        Ok(None) => {
            return json!({ "ok": false, "code": "employee_not_found", "error": "员工档案不存在" })
                .to_string()
        }
        Err(e) => {
            return json!({ "ok": false, "error": e.message(), "code": e.error_code() }).to_string()
        }
    };
    match store.acquire_locks(
        &task_id,
        &session_id,
        &employee_id,
        &emp.resource_locks,
        now_ms as i64,
    ) {
        Ok(AcquireOutcome::Acquired(leases)) => json!({ "ok": true, "leases": leases }).to_string(),
        Ok(AcquireOutcome::Conflict(conflict)) => json!({
            "ok": false,
            "code": "employee_resource_busy",
            "backpressure": true,
            "conflict": conflict,
        })
        .to_string(),
        Err(e) => json!({ "ok": false, "error": e.message(), "code": e.error_code() }).to_string(),
    }
}

#[napi]
pub fn employee_release_locks(
    db_path: String,
    task_id: String,
    is_waiting_user: bool,
    now_ms: f64,
) -> f64 {
    let path = Path::new(&db_path);
    if !path.exists() {
        return 0.0;
    }
    EmployeeStore::open(path)
        .and_then(|mut store| {
            store.release_locks_for_task(&task_id, is_waiting_user, now_ms as i64)
        })
        .map(|n| n as f64)
        .unwrap_or(0.0)
}

#[napi]
pub fn employee_recover_locks(db_path: String, now_ms: f64, drop_non_waiting: bool) -> f64 {
    let path = Path::new(&db_path);
    if !path.exists() {
        return 0.0;
    }
    EmployeeStore::open(path)
        .and_then(|mut store| store.recover_stale_leases(now_ms as i64, drop_non_waiting))
        .map(|n| n as f64)
        .unwrap_or(0.0)
}

#[napi]
pub fn employee_create_suggestion(
    db_path: String,
    employee_id: String,
    task_id: String,
    segment_key: String,
    content: String,
) -> String {
    let path = Path::new(&db_path);
    let mut store = match EmployeeStore::open(path) {
        Ok(s) => s,
        Err(e) => {
            return json!({ "ok": false, "error": e.message(), "code": e.error_code() }).to_string()
        }
    };
    match store.create_suggestion(&employee_id, &task_id, &segment_key, &content) {
        Ok(s) => json!({ "ok": true, "suggestion": s }).to_string(),
        Err(e) => json!({ "ok": false, "error": e.message(), "code": e.error_code() }).to_string(),
    }
}
