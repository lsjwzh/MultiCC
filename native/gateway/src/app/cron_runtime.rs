use super::{cron_list::Bindings, App};
use chrono::{Datelike, Local, Timelike};
use multicc_core::{
    js::serde::truthy, random_id::random_uuid_v4, recurring::Expression,
    session_records::SessionRecords, state_file,
};
use serde_json::{json, Value};
use std::{path::Path, sync::Arc, time::Duration};
use tokio::sync::{watch, Mutex};

#[derive(Default)]
pub(crate) struct ExecutionLocks(
    Mutex<std::collections::HashMap<String, std::sync::Weak<Execution>>>,
);

#[derive(Default)]
pub(super) struct Execution {
    pub(super) lock: Arc<Mutex<()>>,
    pub(super) cancelled: watch::Sender<()>,
}

impl ExecutionLocks {
    pub(super) async fn for_rule(&self, id: &str) -> Arc<Execution> {
        let mut rules = self.0.lock().await;
        if let Some(lock) = rules.get(id).and_then(std::sync::Weak::upgrade) {
            return lock;
        }
        rules.retain(|_, lock| lock.strong_count() > 0);
        let lock = Arc::new(Execution::default());
        rules.insert(id.to_owned(), Arc::downgrade(&lock));
        lock
    }
}

fn rules(root: &Path, package: &Path) -> Result<Vec<Value>, String> {
    let path = root.join("scheduled_tasks.json");
    let file = if path.try_exists().map_err(|e| e.to_string())? {
        path
    } else {
        package.join("plugins/cron/scheduled_tasks.json")
    };
    match std::fs::read(file) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| "invalid schedule store".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(e.to_string()),
    }
}
fn save(root: &Path, tasks: &[Value]) -> Result<(), String> {
    state_file::write_json_atomic(&root.join("scheduled_tasks.json"), &json!(tasks))
        .map_err(|e| e.to_string())
}
// Recognize the legacy minute key on upgrades. New keys distinguish dates and
// local times that have the same unpadded digits, including DST repeats.
fn schedule_key(task: &Value, now: &chrono::DateTime<Local>) -> Option<String> {
    let expression = Expression::parse(task["cron"].as_str()?)?;
    if !truthy(&task["enabled"]) || !expression.at(now) {
        return None;
    }
    let minute = format!("m{}", now.timestamp().div_euclid(60));
    let legacy = format!(
        "{}{}{}{}{}",
        now.year(),
        now.month0(),
        now.day(),
        now.hour(),
        now.minute()
    );
    (task["_tickKey"] != minute && task["_tickKey"] != legacy).then_some(minute)
}

#[derive(Clone)]
enum Reason {
    Manual,
    Schedule(chrono::DateTime<Local>),
    Recover,
}
struct Claim {
    task: Value,
    dir: Value,
    error: Option<String>,
    interrupted: bool,
}
fn claim(
    app: &App,
    owner: &SessionRecords,
    id: &str,
    reason: &Reason,
) -> Result<Option<Claim>, String> {
    let mut tasks = rules(&app.data_root, &app.package_root)?;
    let Some(t) = tasks.iter_mut().find(|t| t["id"] == id) else {
        return Ok(None);
    };
    let recovering = t["_pendingFire"].is_object();
    if !recovering {
        let (reason, key) = match reason {
            Reason::Manual => ("manual", random_uuid_v4().map_err(|e| e.to_string())?),
            Reason::Schedule(now) => {
                let Some(key) = schedule_key(t, now) else {
                    return Ok(None);
                };
                t["_tickKey"] = json!(key);
                ("schedule", key)
            }
            _ => return Ok(None),
        };
        t["_pendingFire"] =
            json!({"reason":reason,"key":key,"at":chrono::Utc::now().timestamp_millis()});
    }
    let dir = match t["dirId"].as_str() {
        Some(id) => owner
            .directory(&id.into())?
            .map(|v| multicc_core::js::to_serde(&v))
            .unwrap_or_default(),
        None => Value::Null,
    };
    let error = if dir.is_null() {
        Some("目标目录不存在".into())
    } else if t["kind"] != "script" {
        Bindings::open(&app.data_root, &app.home_dir, owner)?
            .bind(t, Some(&dir))
            .err()
    } else {
        None
    };
    let claim = Claim {
        task: t.clone(),
        dir,
        error,
        interrupted: recovering && t["kind"] == "script",
    };
    save(&app.data_root, &tasks)?;
    Ok(Some(claim))
}
fn prefix(text: &str, limit: usize) -> String {
    String::from_utf16_lossy(&text.encode_utf16().take(limit).collect::<Vec<_>>())
}
async fn execute(app: &Arc<App>, claim: &Claim, cancel: &mut watch::Receiver<()>) -> Value {
    let t = &claim.task;
    if let Some(e) = &claim.error {
        return json!({"ok":false,"error":e});
    }
    if claim.interrupted {
        return json!({"ok":false,"error":"脚本执行期间服务中断","exitCode":null});
    }
    if t["kind"] == "script" {
        let Some(dir) = claim.dir["path"].as_str().filter(|p| !p.is_empty()) else {
            return json!({"ok":false,"error":"目标目录不存在"});
        };
        let Some((code, out, timed)) = super::cron_script::execute(
            t["command"].as_str().unwrap_or_default(),
            Path::new(dir),
            t["scriptTimeoutMs"]
                .as_u64()
                .filter(|n| *n > 0)
                .unwrap_or(120000),
            cancel,
        )
        .await
        else {
            return json!({"ok":false,"error":"脚本已取消","exitCode":null});
        };
        let mut error = if timed {
            "脚本超时".into()
        } else {
            format!("脚本退出码 {code}")
        };
        if !out.is_empty() {
            error.push('：');
            error.push_str(&prefix(&out, 120));
        }
        return json!({"ok":code==0,"error":(code!=0).then_some(error),"exitCode":code,"output":out});
    }
    let run = &t["_pendingFire"];
    let id = format!(
        "cron-run:{}:{}:{}",
        t["id"].as_str().unwrap_or(""),
        run["reason"].as_str().unwrap_or(""),
        run["key"].as_str().unwrap_or("")
    );
    let client: String = id
        .chars()
        .take(160)
        .map(|c| {
            if c.is_ascii_alphanumeric() || "_.:-".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    let Some(task) = t["taskId"].as_str().filter(|id| !id.is_empty()) else {
        return json!({"ok":false,"error":"目标任务不存在"});
    };
    let body = json!({"text":t["prompt"],"clientMsgId":client,"intent":"work"});
    match crate::ws_chat_native::shell_system_delivery(app, task, body, "cron").await {
        Ok(v) => v,
        Err(e) => {
            let detail = e
                .strip_prefix("TASK_RULE:")
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                .unwrap_or_default();
            json!({"ok":false,"error":detail["message"].as_str().unwrap_or(&e)})
        }
    }
}
fn finish(app: &App, claim: &Claim, result: Value) -> Result<Value, String> {
    let mut tasks = rules(&app.data_root, &app.package_root)?;
    let t = tasks
        .iter_mut()
        .find(|t| t["id"] == claim.task["id"])
        .ok_or("schedule missing")?;
    if t["_pendingFire"] != claim.task["_pendingFire"] {
        return Err("schedule claim changed".into());
    }
    let run = t
        .as_object_mut()
        .ok_or("invalid schedule")?
        .shift_remove("_pendingFire")
        .ok_or("missing schedule claim")?;
    let ok = result["ok"] == true;
    let error = result["error"]
        .as_str()
        .unwrap_or(if ok { "" } else { "任务执行失败" });
    let status = if !ok {
        "error"
    } else if result["decision"] == "queued" {
        "queued"
    } else {
        "ok"
    };
    let session = result
        .get("sessionId")
        .filter(|v| truthy(v))
        .unwrap_or(&t["taskSessionId"])
        .clone();
    let mut row = json!({"at":run["at"],"reason":run["reason"],"status":status,"decision":result["decision"],
        "taskId":t["taskId"],"sessionId":session,"receiptId":result["receiptId"],"error":prefix(error,200)});
    if t["kind"] == "script" {
        t["lastExitCode"] = result["exitCode"].clone();
        t["lastOutput"] = json!(result["output"].as_str().unwrap_or(""));
        if !t["lastExitCode"].is_null() {
            row["exitCode"] = t["lastExitCode"].clone();
        }
        if truthy(&t["lastOutput"]) {
            row["output"] = json!(prefix(t["lastOutput"].as_str().unwrap_or_default(), 2000));
        }
    } else if ok {
        t["lastReceiptId"] = result["receiptId"].clone();
        t["lastDecision"] = json!(result["decision"].as_str().unwrap_or("continue"));
    } else if claim.error.is_some() {
        t["taskBindingError"] = json!(error);
        if t["taskBindingBrokenAt"].is_null() {
            t["taskBindingBrokenAt"] = run["at"].clone();
        }
    }
    if !session.is_null() {
        t["taskSessionId"] = session.clone();
        t["lastSessionId"] = session.clone();
    }
    t["lastStatus"] = json!(status);
    t["lastRunAt"] = run["at"].clone();
    t["lastError"] = json!(error);
    t["runCount"] = json!(t["runCount"].as_u64().unwrap_or_default() + 1);
    let mut rows = t["runs"].as_array().cloned().unwrap_or_default();
    rows.push(row);
    rows.drain(..rows.len().saturating_sub(20));
    t["runs"] = json!(rows);
    let body = json!({"ok":ok,"taskId":t["taskId"],"sessionId":session,"receiptId":result["receiptId"],"decision":result["decision"],
        "exitCode":t["lastExitCode"],"error":(!ok).then_some(error)});
    save(&app.data_root, &tasks)?;
    Ok(body)
}
async fn fire(
    app: &Arc<App>,
    records: &Arc<SessionRecords>,
    id: String,
    reason: Reason,
    cancelled: &mut watch::Receiver<()>,
) -> Result<Option<Value>, String> {
    let claim = {
        let _lock = app.cron_lock.lock().await;
        let _tasks = app.task_shell_write.lock().await;
        let records = records.clone();
        let owner = app.clone();
        tokio::task::spawn_blocking(move || claim(&owner, &records, &id, &reason))
            .await
            .map_err(|e| e.to_string())??
    };
    let Some(claim) = claim else { return Ok(None) };
    let result = execute(app, &claim, cancelled).await;
    let _lock = app.cron_lock.lock().await;
    let owner = app.clone();
    tokio::task::spawn_blocking(move || finish(&owner, &claim, result))
        .await
        .map_err(|e| e.to_string())?
        .map(Some)
}
pub(super) async fn manual(
    app: &Arc<App>,
    records: &Arc<SessionRecords>,
    id: String,
) -> Result<(u16, Value), String> {
    let app = app.clone();
    let records = records.clone();
    tokio::spawn(async move {
        let execution = app.cron_execution.for_rule(&id).await;
        let mut cancelled = execution.cancelled.subscribe();
        let _execution = execution.lock.lock().await;
        fire(&app, &records, id.clone(), Reason::Recover, &mut cancelled).await?;
        fire(&app, &records, id, Reason::Manual, &mut cancelled).await
    })
    .await
    .map_err(|e| e.to_string())?
    .map(|v| {
        v.map(|r| (200, r))
            .unwrap_or_else(|| (404, json!({"error":"task not found"})))
    })
}
fn format_cron_storage_error(id: &str, err: &str) -> String {
    format!("[multicc-gateway] cron storage unavailable (task={id}): {err}")
}

pub(crate) async fn run(app: Arc<App>, records: Arc<SessionRecords>) {
    let mut workers = tokio::task::JoinSet::new();
    let mut ticks = tokio::time::interval(Duration::from_secs(30));
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut recovery = true;
    let mut supervision = tokio::time::interval(Duration::from_secs(1));
    supervision.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        let changed = records.changed();
        let idle = records.no_supervised_sessions();
        tokio::select! {
            _ = ticks.tick() => (),
            _ = changed, if idle => continue,
            _ = supervision.tick(), if !idle => {
                let execution = app.cron_execution.for_rule("\0unattended-sweep").await;
                if let Ok(guard) = execution.lock.clone().try_lock_owned() {
                    let (owner, records) = (app.clone(), records.clone());
                    workers.spawn(async move {
                        let _execution = execution;
                        let _guard = guard;
                        if let Err(err) = super::unattended_runtime::sweep(owner, records).await {
                            eprintln!("[multicc-gateway] unattended state unavailable: {err}");
                        }
                    });
                }
                continue;
            }
            Some(_) = workers.join_next(), if !workers.is_empty() => continue,
        }
        let owner = app.clone();
        let now = Local::now();
        let jobs = tokio::task::spawn_blocking(move || {
            Ok::<_, String>(
                rules(&owner.data_root, &owner.package_root)?
                    .into_iter()
                    .filter_map(|t| {
                        let id = t["id"].as_str()?.to_owned();
                        if t["_pendingFire"].is_object() {
                            return Some((id, Reason::Recover));
                        }
                        (!recovery && schedule_key(&t, &now).is_some())
                            .then_some((id, Reason::Schedule(now)))
                    })
                    .collect::<Vec<_>>(),
            )
        })
        .await;
        match jobs {
            Ok(Ok(jobs)) => {
                for (id, reason) in jobs {
                    let execution = app.cron_execution.for_rule(&id).await;
                    let mut cancelled = execution.cancelled.subscribe();
                    let Ok(guard) = execution.lock.clone().try_lock_owned() else {
                        continue;
                    };
                    let owner = app.clone();
                    let records = records.clone();
                    workers.spawn(async move {
                        let _execution = execution;
                        let _guard = guard;
                        if let Err(err) =
                            fire(&owner, &records, id.clone(), reason, &mut cancelled).await
                        {
                            eprintln!("{}", format_cron_storage_error(&id, &err));
                        }
                    });
                }
            }
            Ok(Err(err)) => {
                eprintln!("[multicc-gateway] cron storage unavailable (list): {err}");
            }
            Err(err) => {
                eprintln!("[multicc-gateway] cron tick task failed: {err}");
            }
        }
        recovery = false;
    }
}

#[cfg(test)]
mod tests {
    use super::format_cron_storage_error;

    #[test]
    fn cron_storage_error_preserves_prefix_task_and_cause() {
        let line = format_cron_storage_error(
            "cron_6wznsg7j951q",
            "Write: No space left on device (os error 28)",
        );
        assert!(line.contains("cron storage unavailable"));
        assert!(line.contains("task=cron_6wznsg7j951q"));
        assert!(line.contains("No space left on device (os error 28)"));
    }
}
