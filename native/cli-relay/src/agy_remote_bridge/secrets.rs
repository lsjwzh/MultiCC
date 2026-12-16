//! Local-only vault access for SSH host execution. The gateway supplies the
//! authenticated session binding; the remote endpoint never supplies policy.
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use multicc_core::{
    js::JsValue,
    secret_audit,
    secret_policy::{self, Identity},
    vault_store::{valid_name, AuditContext, FileVault, EXCLUDED},
};
use serde_json::{json, Value};

use crate::host_exec::{HostExecSecrets, SecretEnvHook};

#[derive(Clone)]
struct Context {
    root: PathBuf,
    session: String,
    turn: Option<String>,
    identity: Identity,
}

pub(super) fn host_exec_secrets_from_env() -> SecretEnvHook {
    let context = (|| {
        let root = PathBuf::from(std::env::var_os("MULTICC_DATA_ROOT")?);
        if !root.is_absolute() || !root.is_dir() {
            return None;
        }
        let session = std::env::var("MULTICC_SESSION_ID")
            .ok()
            .filter(|v| !v.is_empty())?;
        let identity: Identity =
            serde_json::from_str(&std::env::var("MULTICC_HOST_EXEC_IDENTITY").ok()?).ok()?;
        if !identity.valid {
            return None;
        }
        Some(Context {
            root,
            session,
            turn: std::env::var("MULTICC_TURN_ID")
                .ok()
                .filter(|v| !v.is_empty()),
            identity,
        })
    })();
    Arc::new(move || {
        let context = context.clone();
        Box::pin(async move {
            let context = context.ok_or_else(|| "宿主密钥策略上下文不可用".to_string())?;
            tokio::task::spawn_blocking(move || load_secrets(&context))
                .await
                .map_err(|_| "宿主密钥策略读取失败".to_string())?
        })
    })
}

fn audit(root: &Path, body: Value) -> Result<Value, String> {
    let path = root.join("logs/secret-audit.jsonl");
    let path = path.to_str().ok_or("密钥审计路径无效")?;
    let result = secret_audit::record(path, &body.to_string()).map_err(|_| "密钥审计不可用")?;
    serde_json::from_str(&result).map_err(|_| "密钥审计不可用".to_string())
}

fn load_secrets(ctx: &Context) -> Result<HostExecSecrets, String> {
    let mut event = json!({"operation":"env_inject", "phase":"started", "source":"host_exec", "sessionId":ctx.session, "turnId":ctx.turn, "taskId":ctx.identity.task_id});
    let receipt = audit(&ctx.root, event.clone())?;
    let result = load_secrets_inner(ctx);
    event["phase"] = json!("completed");
    event["callId"] = receipt["callId"].clone();
    event["failed"] = json!(result.is_err());
    if let Ok(snapshot) = &result {
        event["names"] = json!(snapshot
            .allowed
            .iter()
            .map(|(name, _)| name)
            .collect::<Vec<_>>());
    }
    audit(&ctx.root, event)?;
    result
}

fn load_secrets_inner(ctx: &Context) -> Result<HostExecSecrets, String> {
    let allowed =
        secret_policy::allowed(&ctx.root, &ctx.session, &ctx.identity).map_err(str::to_owned)?;
    let vault = FileVault::new(&ctx.root);
    let audit = AuditContext {
        source: "host_exec",
        session_id: Some(&ctx.session),
        turn_id: ctx.turn.as_deref(),
        task_id: ctx.identity.task_id.as_deref(),
    };
    let JsValue::Array(entries) = vault.list(audit).map_err(|_| "密钥保险箱不可用")? else {
        return Err("密钥保险箱不可用".into());
    };
    let mut permitted = Vec::new();
    let mut denied = Vec::new();
    for entry in entries {
        let Some(JsValue::String(name)) = entry.get("name") else {
            return Err("密钥保险箱不可用".into());
        };
        let name = name.to_string_lossy();
        if !valid_name(&name) || EXCLUDED.iter().any(|prefix| name.starts_with(prefix)) {
            continue;
        }
        if allowed.as_ref().is_some_and(|list| !list.contains(&name)) {
            denied.push(name);
        } else {
            permitted.push(name);
        }
    }
    let resolved = vault
        .resolve(audit, &permitted)
        .map_err(|_| "密钥保险箱不可用")?;
    Ok(HostExecSecrets {
        allowed: resolved
            .into_iter()
            .map(|(k, v)| (k, v.to_string_lossy()))
            .collect(),
        denied,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use multicc_core::employee_store::{db_path_for, EmployeeStore};
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SERIAL: AtomicUsize = AtomicUsize::new(0);

    fn context() -> Context {
        let root = std::env::temp_dir().join(format!(
            "multicc-host-secrets-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&root).unwrap();
        Context {
            root,
            session: "task-test".into(),
            turn: Some("turn-test".into()),
            identity: Identity {
                valid: true,
                employee_id: None,
                task_id: None,
            },
        }
    }

    #[test]
    fn vault_policy_filters_and_reloads_employee() {
        let mut ctx = context();
        std::fs::write(
            ctx.root.join("secrets.json"),
            json!([
                {"name":"APP_KEY","value":"example-alpha"},
                {"name":"OTHER_KEY","value":"example-beta"},
                {"name":"OPENAI_API_KEY","value":"example-provider"},
                {"name":"legacy-name","value":"example-legacy"}
            ])
            .to_string(),
        )
        .unwrap();
        let all = load_secrets(&ctx).unwrap();
        assert_eq!(all.allowed.len(), 2);
        assert!(all.denied.is_empty());
        let mut store = EmployeeStore::open(&db_path_for(&ctx.root)).unwrap();
        let employee = store.create(&json!({"name":"tester", "secretsPolicy":"allowlist", "allowedSecrets":["APP_KEY"]})).unwrap();
        ctx.identity.employee_id = Some(employee.id.clone());
        let restricted = load_secrets(&ctx).unwrap();
        assert_eq!(
            restricted
                .allowed
                .iter()
                .map(|(name, _)| name.as_str())
                .collect::<Vec<_>>(),
            vec!["APP_KEY"]
        );
        assert_eq!(restricted.denied, vec!["OTHER_KEY"]);
        store
            .update(&employee.id, &json!({"allowedSecrets":[]}))
            .unwrap();
        let revoked = load_secrets(&ctx).unwrap();
        assert!(revoked.allowed.is_empty());
        assert_eq!(revoked.denied.len(), 2);
        store.set_archived(&employee.id, true).unwrap();
        assert!(load_secrets(&ctx).is_err());
        drop(store);
        ctx.identity.employee_id = Some("emp_0000000000000000".into());
        assert!(load_secrets(&ctx).is_err());
        let audit = std::fs::read_to_string(ctx.root.join("logs/secret-audit.jsonl")).unwrap();
        assert!(audit.contains("\"operation\":\"env_inject\""));
        assert!(!audit.contains("example-alpha"));
        std::fs::remove_dir_all(ctx.root).unwrap();
    }

    #[test]
    fn empty_vault_succeeds_and_audit_failure_closes_access() {
        let ctx = context();
        let snapshot = load_secrets(&ctx).unwrap();
        assert!(snapshot.allowed.is_empty() && snapshot.denied.is_empty());
        std::fs::remove_dir_all(ctx.root.join("logs")).unwrap();
        std::fs::write(ctx.root.join("logs"), "not a directory").unwrap();
        assert!(load_secrets(&ctx).is_err());
        std::fs::remove_dir_all(ctx.root).unwrap();
    }

    #[test]
    fn bound_task_must_match_authoritative_employee_and_session() {
        let mut ctx = context();
        ctx.identity.task_id = Some("tsk_test".into());
        assert!(load_secrets(&ctx).is_err());
        let path = ctx.root.join("task-shells.sqlite");
        let mut store = multicc_core::task_store::TaskStore::open(path.to_str().unwrap()).unwrap();
        let set_task = |store: &mut multicc_core::task_store::TaskStore,
                        session: &str,
                        employee: Value| {
            let task = json!({"id":"tsk_test", "sessionId":session, "assigneeEmployeeId":employee});
            store
                .run(
                    &json!({"op":"set", "kind":"task", "id":"tsk_test", "body":task.to_string()})
                        .to_string(),
                )
                .unwrap();
        };
        set_task(&mut store, &ctx.session, json!("emp_1234567890123456"));
        assert!(load_secrets(&ctx).is_err());
        set_task(&mut store, "other-session", Value::Null);
        assert!(load_secrets(&ctx).is_err());
        set_task(&mut store, &ctx.session, Value::Null);
        assert!(load_secrets(&ctx).is_ok());
        drop(store);
        std::fs::remove_dir_all(ctx.root).unwrap();
    }
}
