//! Workspace admission and execution permits use the same records and writer
//! fence as stopped-delivery finalization.
use super::{err, items, text, Result, TaskStore};
use crate::{js::serde::truthy, random_id};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const RECORD: &str = "workspace:record";
const LEASE: &str = "workspace:lease";
const OPERATION: &str = "workspace:operation";
const RECORDS: &str = "rows:workspace:record";
const LEASES: &str = "rows:workspace:lease";

fn active(lease: &Value) -> bool {
    matches!(
        text(&lease["state"]),
        "reserved" | "materializing" | "starting" | "running" | "parked" | "uncertain"
    )
}

/// Lease identity is immutable for one workspace execution. Late cleanup
/// paths use this predicate before mutating durable state.
fn same_lease(lease: &Value, writer: &Value) -> bool {
    lease["id"] == writer["leaseId"]
        && lease["sessionId"] == writer["sessionId"]
        && lease["generation"] == writer["generation"]
}

fn budget(input: &Value, key: &str) -> Result<usize> {
    input[key]
        .as_u64()
        .filter(|n| (1..=9_007_199_254_740_991).contains(n))
        .map(|n| usize::try_from(n).unwrap_or(usize::MAX))
        .ok_or_else(|| "positive workspace budgets required".into())
}

fn same_physical_path(existing: &str, target: &str) -> bool {
    if existing == target {
        return true;
    }
    if existing.is_empty() || target.is_empty() {
        return false;
    }
    match (
        std::fs::canonicalize(existing),
        std::fs::canonicalize(target),
    ) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

impl TaskStore {
    /// Commit the current run while retaining its live session writer and
    /// workspace lease. Unlike stopped finalization, this does NOT create a
    /// writer barrier: integration remains unavailable until process exit is
    /// proved. The caller must first establish protocol-level quiescence.
    pub fn park_chat_writer(&mut self, writer: &Value, now: i64, completion: &Value) -> Result<()> {
        self.atomic(|store| {
            let workspace = text(&writer["workspaceId"]);
            let id = text(&writer["writerId"]);
            let lease = store.get(LEASE, workspace)?;
            if workspace.is_empty()
                || id.is_empty()
                || text(&writer["writerKind"]) != "session"
                || lease["id"] != writer["leaseId"]
                || lease["sessionId"] != writer["sessionId"]
                || lease["epoch"] != writer["epoch"]
                || lease["generation"] != writer["generation"]
                || lease["state"] != "running"
            {
                return Err("workspace_lease_stale".into());
            }
            let registry = store.writer_lease_list(writer)?;
            if registry["leaseId"] != writer["leaseId"]
                || registry["sessionId"] != writer["sessionId"]
                || registry["generation"] != writer["generation"]
            {
                return Err("writer_lease_stale".into());
            }
            let writers = registry["writers"]
                .as_object()
                .ok_or("writer_lease_invalid")?;
            let own = writers.get(id).ok_or("writer_lease_stale")?;
            if own["state"] != "active"
                || own["kind"] != "session"
                || own["pid"].as_u64().is_none_or(|pid| pid <= 1)
            {
                return Err("writer_lease_stale".into());
            }
            if writers
                .iter()
                .any(|(other, item)| other != id && item["state"] != "released")
            {
                return Err("workspace_writer_active".into());
            }
            let turn = text(&completion["turnId"]);
            if turn.is_empty() {
                return Err("run_identity_required".into());
            }
            let run = store.get("delivery:run", turn)?;
            if run["binding"]["sessionId"] != writer["sessionId"]
                || run["binding"]["workspaceId"] != writer["workspaceId"]
                || run["attemptId"] != completion["result"]["attemptId"]
                || run["state"] != "running"
            {
                return Err("run_identity_required".into());
            }
            let mut activity = writer.clone();
            activity["writerKind"] = json!("session");
            store.writer_fence_activity(&activity)?;
            // The caller's completion carries no clock (the gateway builds it
            // from the turn end), so the run result's `finishedAt` must come
            // from this transaction's `now`, as `finish_chat_writer` does.
            let mut finalize = completion.clone();
            finalize["now"] = json!(now);
            store.finalize_delivery(&finalize)?;
            let mut update = writer.clone();
            update["now"] = json!(now);
            update["state"] = json!("parked");
            update["fields"] =
                json!({"materializing":false,"reason":"resident_idle","lastParkedTurnId":turn});
            store.workspace_transition(&update)?;
            Ok(())
        })
    }

    /// Re-enter a parked session without dropping or replacing its process
    /// lease. Capacity and receipt admission are rechecked in one transaction.
    pub fn resume_parked_chat_writer(
        &mut self,
        writer: &Value,
        pid: i32,
        now: i64,
        run: &Value,
        budgets: &Value,
    ) -> Result<()> {
        self.atomic(|store| {
            let workspace = text(&writer["workspaceId"]);
            let lease = store.get(LEASE, workspace)?;
            if lease["id"] != writer["leaseId"]
                || lease["sessionId"] != writer["sessionId"]
                || lease["epoch"] != writer["epoch"]
                || lease["generation"] != writer["generation"]
                || lease["state"] != "parked"
            {
                return Err("workspace_lease_stale".into());
            }
            store.refresh_cache(LEASE, "rows", LEASES)?;
            let running = items(&store.cache[LEASES].rows)
                .iter()
                .filter(|lease| active(lease) && lease["state"] != "parked")
                .count();
            if running >= budget(budgets, "executionLimit")? {
                return Err("workspace_execution_capacity".into());
            }
            store.start_chat_writer(writer, pid, now, run)
        })
    }

    pub fn reserve_chat_materialization(&mut self, input: &Value) -> Result<Value> {
        self.atomic(|store| {
            let session = text(&input["sessionId"]);
            let path = text(&input["path"]);
            if session.is_empty()
                || path.is_empty()
                || text(&input["dirId"]).is_empty()
                || text(&input["branch"]).is_empty()
            {
                return Err("workspace_identity_missing".into());
            }
            let hash = format!("{:x}", Sha256::digest(path.as_bytes()));
            let id = format!("ws_{}", &hash[..32]);
            let bound = store.get("workspace:binding", session)?;
            if !bound.is_null() && bound["workspaceId"] != id {
                return Err("workspace_binding_conflict".into());
            }
            let existing = store.get(RECORD, &id)?;
            if existing.is_null() {
                store.put(
                    RECORD,
                    &id,
                    &json!({"id":id,"ownerId":session,"dirId":input["dirId"],
                    "path":path,"branch":input["branch"],"baseRef":input["baseRef"],
                    "residency":"planned","version":1,"pins":[],"createdAt":input["now"]}),
                )?;
            } else if ["dirId", "path", "branch"]
                .iter()
                .any(|key| existing[key] != input[key])
                || existing["ownerId"] != session
                || !matches!(text(&existing["residency"]), "planned" | "resident")
            {
                return Err("workspace_identity_conflict".into());
            }
            store.put(
                "workspace:binding",
                session,
                &json!({"sessionId":session,"workspaceId":id}),
            )?;
            let mut request = input.clone();
            request["workspaceId"] = json!(id);
            let lease = store.workspace_acquire(&request)?;
            request["leaseId"] = lease["id"].clone();
            request["state"] = json!("materializing");
            store.workspace_transition(&request)?;
            Ok(lease)
        })
    }

    pub fn activate_chat_materialization(&mut self, lease: &Value, input: &Value) -> Result<Value> {
        self.atomic(|store| {
            let id = text(&lease["workspaceId"]);
            let mut workspace = store.get(RECORD, id)?;
            let mut update = lease.clone();
            update["leaseId"] = lease["id"].clone();
            update["state"] = json!("starting");
            update["now"] = input["now"].clone();
            update["fields"] = json!({"materializing":false});
            store.workspace_transition(&update)?;
            workspace["residency"] = json!("resident");
            workspace["head"] = input["head"].clone();
            workspace["commonDir"] = input["commonDir"].clone();
            workspace["version"] =
                json!(workspace["version"].as_u64().unwrap_or(0).saturating_add(1));
            store.put(RECORD, id, &workspace)?;
            store.acquire_chat_writer_for_lease(&workspace, lease)
        })
    }

    pub fn resident_chat_workspace(&self, input: &Value) -> Result<Value> {
        let session = text(&input["sessionId"]);
        let binding = self.get("workspace:binding", session)?;
        let workspace = self.get(RECORD, text(&binding["workspaceId"]))?;
        if workspace.is_null()
            || binding["sessionId"] != session
            || workspace["id"] != binding["workspaceId"]
            || workspace["residency"] != "resident"
            || workspace["path"] != input["path"]
            || workspace["dirId"] != input["dirId"]
        {
            return Err("workspace_admission_required".into());
        }
        Ok(workspace)
    }

    /// Ensure an existing awake chat workspace is admitted and aligned in
    /// `task-shells.sqlite` (equivalent to the legacy Node `identify()` path).
    /// Covers upgrades from pre-admission stores, `hibernated` vs `awake`
    /// residency drift, and macOS case/symlink path differences against
    /// `std::fs::canonicalize()`, while refusing to mutate fenced, active, or
    /// foreign-owned workspaces.
    pub fn ensure_resident_chat_workspace(&mut self, input: &Value) -> Result<Value> {
        if let Ok(workspace) = self.resident_chat_workspace(input) {
            return Ok(workspace);
        }
        self.atomic(|store| store.ensure_resident_chat_workspace_in_tx(input))
    }

    fn workspace_is_quiescent(&mut self, session: &str, workspace_id: &str) -> Result<bool> {
        if !self.get("task-employee:session-fence", session)?.is_null()
            || !self
                .get("task-employee:workspace-fence", workspace_id)?
                .is_null()
        {
            return Ok(false);
        }
        if active(&self.get(LEASE, workspace_id)?) {
            return Ok(false);
        }
        match self.ensure_no_writer_leases(workspace_id) {
            Ok(()) => Ok(true),
            Err(code) if code == "workspace_writer_active" => Ok(false),
            Err(error) => Err(error),
        }
    }

    fn ensure_resident_chat_workspace_in_tx(&mut self, input: &Value) -> Result<Value> {
        if let Ok(workspace) = self.resident_chat_workspace(input) {
            return Ok(workspace);
        }
        let session = text(&input["sessionId"]);
        let dir_id = text(&input["dirId"]);
        let path = text(&input["path"]);
        if session.is_empty() || dir_id.is_empty() || path.is_empty() {
            return Err("workspace_admission_required".into());
        }
        if !self.get("task-employee:session-fence", session)?.is_null() {
            return Err("workspace_busy".into());
        }
        let owner_id = {
            let raw = text(&input["ownerId"]);
            if raw.is_empty() {
                session
            } else {
                raw
            }
        };
        let branch = {
            let raw = text(&input["branch"]);
            if raw.is_empty() {
                format!("multicc/{owner_id}")
            } else {
                raw.to_owned()
            }
        };
        let base_ref = {
            let raw = text(&input["baseRef"]);
            if raw.is_empty() {
                "main"
            } else {
                raw
            }
        };
        let now_ms = input["now"].as_i64().unwrap_or(0);

        let binding = self.get("workspace:binding", session)?;
        let bound_id = text(&binding["workspaceId"]).to_owned();
        if !bound_id.is_empty() {
            let mut bound = self.get(RECORD, &bound_id)?;
            if !bound.is_null() {
                if bound["ownerId"] != owner_id {
                    return Err("workspace_admission_required".into());
                }
                if bound["dirId"] == dir_id {
                    let old_path = text(&bound["path"]).to_owned();
                    let matches_target = same_physical_path(&old_path, path)
                        || (!branch.is_empty() && bound["branch"] == branch);
                    if !matches_target {
                        return Err("workspace_admission_required".into());
                    }
                    if !self.workspace_is_quiescent(session, &bound_id)? {
                        return Err("workspace_busy".into());
                    }
                    bound["path"] = json!(path);
                    bound["residency"] = json!("resident");
                    bound["version"] =
                        json!(bound["version"].as_u64().unwrap_or(0).saturating_add(1));
                    self.put(RECORD, &bound_id, &bound)?;
                    if binding["sessionId"] != session {
                        self.put(
                            "workspace:binding",
                            session,
                            &json!({"sessionId":session,"workspaceId":bound_id}),
                        )?;
                    }
                    return Ok(bound);
                }
                // Legitimate directory move: only re-point when the previous workspace is quiescent.
                if !self.workspace_is_quiescent(session, &bound_id)? {
                    return Err("workspace_busy".into());
                }
            }
        }

        let hash = format!("{:x}", Sha256::digest(path.as_bytes()));
        let id = format!("ws_{}", &hash[..32]);
        let mut existing = self.get(RECORD, &id)?;
        let workspace = if existing.is_null() {
            let created = json!({
                "id": id,
                "ownerId": owner_id,
                "dirId": dir_id,
                "path": path,
                "branch": branch,
                "baseRef": base_ref,
                "residency": "resident",
                "version": 1,
                "pins": ["legacy_resident_retained"],
                "createdAt": now_ms,
            });
            self.put(RECORD, &id, &created)?;
            created
        } else {
            if existing["ownerId"] != owner_id
                || existing["dirId"] != dir_id
                || !same_physical_path(text(&existing["path"]), path)
            {
                return Err("workspace_admission_required".into());
            }
            if existing["residency"] != "resident" || existing["path"] != path {
                if !self.workspace_is_quiescent(session, &id)? {
                    return Err("workspace_busy".into());
                }
                existing["path"] = json!(path);
                existing["residency"] = json!("resident");
                existing["version"] =
                    json!(existing["version"].as_u64().unwrap_or(0).saturating_add(1));
                self.put(RECORD, &id, &existing)?;
            }
            existing
        };
        self.put(
            "workspace:binding",
            session,
            &json!({"sessionId":session,"workspaceId":id}),
        )?;
        Ok(workspace)
    }

    pub fn acquire_chat_writer(&mut self, input: &Value) -> Result<Value> {
        self.atomic(|store| {
            let workspace = store.ensure_resident_chat_workspace_in_tx(input)?;
            let mut request = input.clone();
            request["workspaceId"] = workspace["id"].clone();
            let lease = store.workspace_acquire(&request)?;
            let writer = store.acquire_chat_writer_for_lease(&workspace, &lease)?;
            request["leaseId"] = lease["id"].clone();
            request["state"] = json!("starting");
            store.workspace_transition(&request)?;
            Ok(writer)
        })
    }

    fn acquire_chat_writer_for_lease(&mut self, workspace: &Value, lease: &Value) -> Result<Value> {
        let writer = json!({
            "workspaceId":workspace["id"],"leaseId":lease["id"],"sessionId":lease["sessionId"],
            "epoch":lease["epoch"],"generation":lease["generation"],
            "writerId":random_id::random_uuid_v4().map_err(err)?,"writerKind":"session"
        });
        self.writer_lease_acquire(&writer)?;
        Ok(writer)
    }

    pub fn finish_chat_writer(
        &mut self,
        writer: &Value,
        stopped: bool,
        now: i64,
        completion: Option<&Value>,
    ) -> Result<()> {
        self.atomic(|store| {
            // A writer can outlive the host cleanup that stopped it.  In that
            // case a late child-exit callback carries the old lease identity
            // after the workspace has already been released or reassigned.
            // Treat that callback as an idempotent completion.  It must never
            // be allowed to mutate the newer lease, and it must not turn a
            // successful stop into `writer_lease_stale`.
            let workspace = text(&writer["workspaceId"]);
            let current = store.get(LEASE, workspace)?;
            if !same_lease(&current, writer) || !active(&current) {
                return Ok(());
            }
            let mut update = writer.clone();
            update["now"] = json!(now);
            if stopped {
                store.writer_lease_release(writer)?;
                if let Some(completion) = completion {
                    let turn = text(&completion["turnId"]);
                    let run = store.get("delivery:run", turn)?;
                    if !run.is_null() {
                        let mut finalize = completion.clone();
                        for key in ["sessionId", "workspaceId", "leaseId", "epoch", "generation"] {
                            finalize[key] = writer[key].clone();
                        }
                        finalize["writerFenceVersion"] = store.writer_fence_snapshot(writer)?;
                        finalize["now"] = json!(now);
                        store.finalize_stopped_delivery(&finalize)?;
                    }
                }
                update["state"] = json!("released");
                update["fields"] = json!({"materializing":false,"reason":"chat_worker_stopped"});
            } else {
                update["state"] = json!("uncertain");
                update["fields"] = json!({"reason":"writer_stop_unverified"});
            }
            store.workspace_transition(&update)?;
            Ok(())
        })
    }

    pub fn start_chat_writer(
        &mut self,
        writer: &Value,
        pid: i32,
        now: i64,
        run: &Value,
    ) -> Result<()> {
        let pid = u32::try_from(pid)
            .ok()
            .filter(|pid| *pid > 1)
            .ok_or("writer_lease_identity_required")?;
        self.start_bound_chat_writer(writer, Some(pid), now, run)
    }

    pub fn start_remote_chat_writer(
        &mut self,
        writer: &Value,
        now: i64,
        run: &Value,
    ) -> Result<()> {
        self.start_bound_chat_writer(writer, None, now, run)
    }

    pub fn restart_chat_writer(
        &mut self,
        writer: &Value,
        pid: i32,
        now: i64,
        run: &Value,
    ) -> Result<()> {
        let pid = u32::try_from(pid)
            .ok()
            .filter(|pid| *pid > 1)
            .ok_or("writer_lease_identity_required")?;
        self.restart_bound_chat_writer(writer, Some(pid), now, run)
    }

    pub fn restart_remote_chat_writer(
        &mut self,
        writer: &Value,
        now: i64,
        run: &Value,
    ) -> Result<()> {
        self.restart_bound_chat_writer(writer, None, now, run)
    }

    /// Rebind an active running turn's child process and attempt id in place
    /// during an in-turn retry/failover respawn without releasing the workspace
    /// lease.
    pub fn restart_bound_chat_writer(
        &mut self,
        writer: &Value,
        pid: Option<u32>,
        now: i64,
        run: &Value,
    ) -> Result<()> {
        if let Some(pid) = pid {
            if pid <= 1 {
                return Err("writer_lease_identity_required".into());
            }
        }
        self.atomic(|store| {
            let workspace = text(&writer["workspaceId"]);
            let session = text(&writer["sessionId"]);
            let lease = store.get(LEASE, workspace)?;
            if workspace.is_empty()
                || session.is_empty()
                || lease.is_null()
                || lease["id"] != writer["leaseId"]
                || lease["sessionId"] != writer["sessionId"]
                || lease["epoch"] != writer["epoch"]
                || lease["generation"] != writer["generation"]
                || lease["state"] != "running"
            {
                return Err("workspace_lease_stale".into());
            }
            let turn = text(&run["turnId"]);
            let attempt = text(&run["attemptId"]);
            if turn.is_empty() || attempt.is_empty() {
                return Err("run_identity_required".into());
            }
            let mut existing_run = store.get("delivery:run", turn)?;
            let receipt_ok = text(&run["receiptId"]).is_empty()
                || existing_run["binding"]["receiptId"] == run["receiptId"];
            let task_ok = text(&run["taskId"]).is_empty()
                || existing_run["binding"]["taskId"] == run["taskId"];
            if existing_run.is_null()
                || existing_run["state"] != "running"
                || existing_run["binding"]["sessionId"] != session
                || existing_run["binding"]["workspaceId"] != workspace
                || !receipt_ok
                || !task_ok
            {
                return Err("run_identity_required".into());
            }
            let mut update = writer.clone();
            if let Some(pid) = pid {
                update["pid"] = json!(pid);
                store.writer_lease_replace_pid(&update)?;
            } else {
                store.writer_lease_clear_pid(&update)?;
            }
            update["state"] = json!("running");
            update["now"] = json!(now);
            update["fields"] = json!({"pid":pid,"lastParkedTurnId":null});
            store.workspace_transition(&update)?;
            existing_run["attemptId"] = json!(attempt);
            existing_run["updatedAt"] = json!(now);
            store.put("delivery:run", turn, &existing_run)?;
            store.put("delivery:latest", session, &json!({"runId":turn}))?;
            Ok(())
        })
    }

    fn start_bound_chat_writer(
        &mut self,
        writer: &Value,
        pid: Option<u32>,
        now: i64,
        run: &Value,
    ) -> Result<()> {
        self.atomic(|store| {
            let mut update = writer.clone();
            if let Some(pid) = pid {
                update["pid"] = json!(pid);
                store.writer_lease_annotate_pid(&update)?;
            }
            update["state"] = json!("running");
            update["now"] = json!(now);
            update["fields"] = json!({"pid":pid,"lastParkedTurnId":null});
            store.workspace_transition(&update)?;
            let turn = text(&run["turnId"]);
            let attempt = text(&run["attemptId"]);
            let session = text(&writer["sessionId"]);
            let receipt_id = text(&run["receiptId"]);
            let receipt = store.get("receipt", receipt_id)?;
            if turn.is_empty() || attempt.is_empty()
                || receipt["status"] != "accepted" || receipt["nativeAdmission"] != true
                || receipt["result"]["sessionId"] != session
                || receipt["taskId"] != run["taskId"]
                || !store.get("delivery:run", turn)?.is_null()
            {
                return Err("run_identity_required".into());
            }
            let workspace = store.get(RECORD, text(&writer["workspaceId"]))?;
            let binding = json!({"sessionId":session,"turnId":turn,"taskId":receipt["taskId"],
                "receiptId":receipt_id,"roleSnapshotId":receipt["roleSnapshotId"],"workspaceId":workspace["id"],
                "workspacePath":workspace["path"],"baseRef":workspace["baseRef"].as_str().unwrap_or("main"),
                "startCodeRevision":null,"startHead":null,"startDirty":null,"startObservationError":null});
            store.put("delivery:run", turn, &json!({"id":turn,"binding":binding,
                "state":"running","attemptId":attempt,"createdAt":now}))?;
            store.put("delivery:latest", session, &json!({"runId":turn}))?;
            Ok(())
        })
    }

    /// Call after the chat owner proves that its own writer stopped. A
    /// previous recovery can have released the workspace before the daemon
    /// persisted the corresponding session-work transition.
    pub fn recover_stopped_chat_writer(&mut self, writer: &Value, now: i64) -> Result<()> {
        self.recover_stopped_chat_writer_with_completion(writer, now, None)
    }

    pub fn recover_stopped_chat_writer_with_completion(
        &mut self,
        writer: &Value,
        now: i64,
        completion: Option<&Value>,
    ) -> Result<()> {
        self.atomic(|store| {
            let workspace = text(&writer["workspaceId"]);
            let mut current = store.get(LEASE, workspace)?;
            if !same_lease(&current, writer) {
                // Recovery callbacks may arrive after the host has already
                // released or reassigned this workspace. There is no state
                // left for this callback to repair.
                return Ok(());
            }
            if current["state"] == "released" {
                return Ok(());
            }
            let mut recovered = writer.clone();
            recovered["epoch"] = current["epoch"].take();
            store.finish_chat_writer(&recovered, true, now, completion)
        })
    }

    pub fn workspace_available(&mut self, input: &Value) -> Result<Option<&'static str>> {
        let workspace_id = text(&input["workspaceId"]);
        let workspace = self.get(RECORD, workspace_id)?;
        if workspace.is_null() {
            return Ok(Some("workspace_not_found"));
        }
        match self.ensure_no_writer_leases(workspace_id) {
            Err(code) if code == "workspace_writer_active" => return Ok(Some("workspace_busy")),
            result => result?,
        }
        if active(&self.get(LEASE, workspace_id)?) {
            return Ok(Some("workspace_busy"));
        }
        self.refresh_cache(LEASE, "rows", LEASES)?;
        let current = items(&self.cache[LEASES].rows).iter().filter(|v| active(v));
        if current
            .clone()
            .filter(|lease| lease["state"] != "parked")
            .count()
            >= budget(input, "executionLimit")?
        {
            return Ok(Some("workspace_execution_capacity"));
        }
        if workspace["residency"] == "resident" {
            return Ok(None);
        }
        let materializing = current.filter(|lease| truthy(&lease["materializing"]));
        if materializing.clone().count() >= budget(input, "restoreLimit")? {
            return Ok(Some("workspace_restore_capacity"));
        }
        let mut restoring_here = 0;
        for lease in materializing {
            let restoring = self.get(RECORD, text(&lease["workspaceId"]))?;
            if !restoring.is_null() && restoring["dirId"] == workspace["dirId"] {
                restoring_here += 1;
            }
        }
        self.refresh_cache(RECORD, "rows", RECORDS)?;
        let resident_here = items(&self.cache[RECORDS].rows)
            .iter()
            .filter(|row| {
                row["dirId"] == workspace["dirId"]
                    && matches!(text(&row["residency"]), "resident" | "retained")
            })
            .count();
        if resident_here + restoring_here >= budget(input, "residentLimit")? {
            return Ok(Some("workspace_resident_capacity"));
        }
        Ok(None)
    }

    pub fn workspace_acquire(&mut self, input: &Value) -> Result<Value> {
        self.workspace_acquire_inner(input, None)
    }

    /// 仅改派恢复路径可提供已验证的 session 栅栏令牌。
    pub(super) fn workspace_acquire_inner(
        &mut self,
        input: &Value,
        recovery_token: Option<&str>,
    ) -> Result<Value> {
        let workspace = text(&input["workspaceId"]);
        let session = text(&input["sessionId"]);
        let request = text(&input["requestId"]);
        if request.is_empty() {
            return Err("workspace_request_required".into());
        }
        if session.is_empty() || text(&input["epoch"]).is_empty() || !input["now"].is_number() {
            return Err("workspace_identity_missing".into());
        }
        self.atomic(|store| {
            let fence = store.get("task-employee:session-fence", session)?;
            let workspace_fence = store.get("task-employee:workspace-fence", workspace)?;
            if !fence.is_null() || !workspace_fence.is_null() {
                if fence.is_null() || workspace_fence.is_null() || fence != workspace_fence
                    || recovery_token.is_none() || recovery_token != fence["token"].as_str() {
                    return Err("workspace_busy".into());
                }
            } else if recovery_token.is_some() {
                return Err("employee_assignment_fence_missing".into());
            }
            let hash = format!("{:x}", Sha256::digest(format!("{session}\0{request}").as_bytes()));
            let operation_id = &hash[..32];
            let previous = store.get(OPERATION, operation_id)?;
            if !previous.is_null() && previous["state"] != "released" {
                return Err("workspace_launch_unresolved".into());
            }
            if let Some(code) = store.workspace_available(input)? {
                return Err(code.into());
            }
            let generation = previous["generation"]
                .as_u64()
                .unwrap_or(0)
                .checked_add(1)
                .filter(|n| *n <= 9_007_199_254_740_991)
                .ok_or("workspace_generation_exhausted")?;
            let materializing = store.get(RECORD, workspace)?["residency"] != "resident";
            let lease = json!({
                "id":random_id::random_uuid_v4().map_err(err)?,"workspaceId":workspace,
                "sessionId":session,"requestId":request,"operationId":operation_id,"epoch":input["epoch"],
                "state":"reserved","generation":generation,"pid":null,"materializing":materializing,
                "acquiredAt":input["now"]
            });
            store.put(LEASE, workspace, &lease)?;
            store.put(OPERATION, operation_id, &lease)?;
            Ok(lease)
        })
    }

    pub fn workspace_transition(&mut self, input: &Value) -> Result<Value> {
        let workspace = text(&input["workspaceId"]);
        self.atomic(|store| {
            let mut current = store.get(LEASE, workspace)?;
            if current.is_null()
                || current["id"] != input["leaseId"]
                || current["epoch"] != input["epoch"]
            {
                return Err("workspace_lease_stale".into());
            }
            if !active(&current) {
                if input["state"] == "released" {
                    // Releasing the same lease twice is a terminal idempotent
                    // transition. Identity was checked above, so this cannot
                    // affect a replacement lease.
                    return Ok(current);
                }
                return Err("workspace_lease_released".into());
            }
            if input["state"] == "released" {
                store.ensure_no_writer_leases(workspace)?;
            }
            if let Some(fields) = input["fields"].as_object() {
                current
                    .as_object_mut()
                    .ok_or("workspace_lease_stale")?
                    .extend(fields.clone());
            }
            current["state"] = input["state"].clone();
            current["updatedAt"] = input["now"].clone();
            store.put(LEASE, workspace, &current)?;
            store.put(OPERATION, text(&current["operationId"]), &current)?;
            Ok(current)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup_active_writer(store: &mut TaskStore) -> (Value, Value) {
        let session = "sess-1";
        let task = "tsk_1";
        let receipt = "rcpt_1";
        store
            .put(
                "receipt",
                receipt,
                &json!({
                    "id": receipt,
                    "taskId": task,
                    "roleSnapshotId": "role_1",
                    "status": "accepted",
                    "nativeAdmission": true,
                    "result": { "sessionId": session }
                }),
            )
            .unwrap();
        let lease = store
            .reserve_chat_materialization(&json!({
                "sessionId": session,
                "dirId": "dir-1",
                "path": "/tmp/ws-restart-test",
                "branch": "task/restart",
                "baseRef": "main",
                "requestId": "req-1",
                "epoch": "epoch-1",
                "now": 1000,
                "executionLimit": 8,
                "restoreLimit": 8,
                "residentLimit": 8
            }))
            .unwrap();
        let writer = store
            .activate_chat_materialization(
                &lease,
                &json!({
                    "now": 1001,
                    "head": "abc123",
                    "commonDir": "/tmp/.git"
                }),
            )
            .unwrap();
        let run = json!({
            "turnId": "turn_1",
            "attemptId": "attempt_1",
            "receiptId": receipt,
            "taskId": task
        });
        (writer, run)
    }

    #[test]
    fn restart_bound_chat_writer_replaces_pid_and_attempt_and_allows_park() {
        let mut store = TaskStore::open(":memory:").unwrap();
        let (writer, run1) = setup_active_writer(&mut store);
        let workspace = text(&writer["workspaceId"]).to_owned();
        let writer_id = text(&writer["writerId"]).to_owned();

        // 1. Initial start_bound_chat_writer via start_chat_writer.
        store.start_chat_writer(&writer, 1001, 1010, &run1).unwrap();
        let fence_after_start = store.get("workspace:writer-fence", &workspace).unwrap()["version"]
            .as_u64()
            .unwrap();
        assert_eq!(
            store.get("workspace:lease", &workspace).unwrap()["pid"],
            1001
        );
        assert_eq!(
            store.get("workspace:writer-leases", &workspace).unwrap()["writers"][&writer_id]["pid"],
            1001
        );
        assert_eq!(
            store.get("delivery:run", "turn_1").unwrap()["attemptId"],
            "attempt_1"
        );

        // 2. Non-restart strict checks remain intact.
        let mut bad_annotate = writer.clone();
        bad_annotate["pid"] = json!(2002);
        assert_eq!(
            store.writer_lease_annotate_pid(&bad_annotate).unwrap_err(),
            "writer_lease_stale"
        );
        let run2 = json!({
            "turnId": "turn_1",
            "attemptId": "attempt_2",
            "receiptId": "rcpt_1",
            "taskId": "tsk_1"
        });
        assert_eq!(
            store
                .start_chat_writer(&writer, 2002, 1015, &run2)
                .unwrap_err(),
            "writer_lease_stale"
        );
        assert_eq!(
            store
                .start_chat_writer(&writer, 1001, 1015, &run2)
                .unwrap_err(),
            "run_identity_required"
        );

        // 3. In-turn restart rejects mismatched lease/generation/session or missing/non-running turn.
        let mut wrong_lease = writer.clone();
        wrong_lease["leaseId"] = json!("wrong-lease");
        assert_eq!(
            store
                .restart_bound_chat_writer(&wrong_lease, Some(2002), 1020, &run2)
                .unwrap_err(),
            "workspace_lease_stale"
        );
        let wrong_turn = json!({
            "turnId": "turn_missing",
            "attemptId": "attempt_2",
            "receiptId": "rcpt_1",
            "taskId": "tsk_1"
        });
        assert_eq!(
            store
                .restart_bound_chat_writer(&writer, Some(2002), 1020, &wrong_turn)
                .unwrap_err(),
            "run_identity_required"
        );

        // 4. Valid in-turn restart replaces pid, bumps writerFenceVersion, updates lease pid & delivery:run attemptId.
        store
            .restart_bound_chat_writer(&writer, Some(2002), 1020, &run2)
            .unwrap();
        let fence_after_restart = store.get("workspace:writer-fence", &workspace).unwrap()
            ["version"]
            .as_u64()
            .unwrap();
        assert!(fence_after_restart > fence_after_start);
        assert_eq!(
            store.get("workspace:lease", &workspace).unwrap()["pid"],
            2002
        );
        assert_eq!(
            store.get("workspace:writer-leases", &workspace).unwrap()["writers"][&writer_id]["pid"],
            2002
        );
        assert_eq!(
            store.get("delivery:run", "turn_1").unwrap()["attemptId"],
            "attempt_2"
        );

        // 5. park_chat_writer with attempt_1 fails, and with attempt_2 succeeds.
        let completion_stale = json!({
            "turnId": "turn_1",
            "result": {
                "attemptId": "attempt_1",
                "outcome": "succeeded",
                "resultDurable": true,
                "usageDurable": true,
                "pendingInput": false
            },
            "code": {
                "repoId": "repo-1",
                "head": "abc123",
                "revision": "rev-1",
                "dirty": false
            },
            "error": null
        });
        assert_eq!(
            store
                .park_chat_writer(&writer, 1030, &completion_stale)
                .unwrap_err(),
            "run_identity_required"
        );
        let mut completion_ok = completion_stale;
        completion_ok["result"]["attemptId"] = json!("attempt_2");
        store
            .park_chat_writer(&writer, 1030, &completion_ok)
            .unwrap();
        assert_eq!(
            store.get("workspace:lease", &workspace).unwrap()["state"],
            "parked"
        );
        assert_eq!(
            store.get("delivery:run", "turn_1").unwrap()["state"],
            "finalized"
        );
        assert_eq!(
            store.get("task-first:run-result", "turn_1").unwrap()["attemptId"],
            "attempt_2"
        );
        // The gateway's completion has no clock; the parked run still needs one.
        assert_eq!(
            store.get("task-first:run-result", "turn_1").unwrap()["finishedAt"],
            1030
        );

        // 6. Restarting a finalized (non-running) turn is rejected.
        assert_eq!(
            store
                .restart_bound_chat_writer(&writer, Some(3003), 1040, &run2)
                .unwrap_err(),
            "workspace_lease_stale"
        );
    }

    #[test]
    fn ensure_resident_chat_workspace_admits_missing_and_heals_residency_and_case_drift() {
        let mut store = TaskStore::open(":memory:").unwrap();

        // 1. Legacy/upgraded session missing workspace:binding and workspace:record.
        let admitted = store
            .ensure_resident_chat_workspace(&json!({
                "sessionId": "task-legacy",
                "ownerId": "task-legacy",
                "dirId": "dir-1",
                "path": "/Users/demo/Project/.multicc-worktrees/task-legacy",
                "branch": "multicc/task-legacy",
                "baseRef": "main",
                "now": 1000,
            }))
            .unwrap();
        assert_eq!(admitted["residency"], "resident");
        assert_eq!(admitted["ownerId"], "task-legacy");
        assert_eq!(
            store.get("workspace:binding", "task-legacy").unwrap()["workspaceId"],
            admitted["id"]
        );

        // 2. Hibernated record whose worktree is awake on disk heals to resident in place,
        //    preserving the existing workspaceId.
        let ws_id = admitted["id"].as_str().unwrap().to_owned();
        let mut drifted = admitted.clone();
        drifted["residency"] = json!("hibernated");
        drifted["path"] = json!("/Users/demo/project/.multicc-worktrees/task-legacy");
        store.put(RECORD, &ws_id, &drifted).unwrap();

        let healed = store
            .ensure_resident_chat_workspace(&json!({
                "sessionId": "task-legacy",
                "ownerId": "task-legacy",
                "dirId": "dir-1",
                "path": "/Users/demo/Project/.multicc-worktrees/task-legacy",
                "branch": "multicc/task-legacy",
                "baseRef": "main",
                "now": 2000,
            }))
            .unwrap();
        assert_eq!(healed["id"], ws_id);
        assert_eq!(healed["residency"], "resident");
        assert_eq!(
            healed["path"],
            "/Users/demo/Project/.multicc-worktrees/task-legacy"
        );
        assert!(healed["version"].as_u64().unwrap() > drifted["version"].as_u64().unwrap());

        // 3. Real symlink / case drift on the filesystem aligns without losing workspaceId.
        let temp_root = std::env::temp_dir().join(format!(
            "multicc-ws-permit-test-{}",
            random_id::random_uuid_v4().unwrap()
        ));
        let real_dir = temp_root.join("MyProject");
        std::fs::create_dir_all(&real_dir).unwrap();
        let canonical = std::fs::canonicalize(&real_dir).unwrap();
        #[cfg(unix)]
        let link_dir = {
            let link_dir = temp_root.join("alias_project");
            std::os::unix::fs::symlink(&real_dir, &link_dir).unwrap();
            link_dir
        };
        #[cfg(not(unix))]
        let link_dir = real_dir.clone();

        store
            .put(
                RECORD,
                "ws_symlink_legacy",
                &json!({
                    "id": "ws_symlink_legacy",
                    "ownerId": "task-link",
                    "dirId": "dir-2",
                    "path": link_dir.to_string_lossy(),
                    "branch": "multicc/task-link",
                    "baseRef": "main",
                    "residency": "resident",
                    "version": 1,
                    "pins": [],
                    "createdAt": 1000,
                }),
            )
            .unwrap();
        store
            .put(
                "workspace:binding",
                "task-link",
                &json!({"sessionId": "task-link", "workspaceId": "ws_symlink_legacy"}),
            )
            .unwrap();

        let aligned = store
            .ensure_resident_chat_workspace(&json!({
                "sessionId": "task-link",
                "ownerId": "task-link",
                "dirId": "dir-2",
                "path": canonical.to_string_lossy(),
                "branch": "multicc/other-branch",
                "baseRef": "main",
                "now": 3000,
            }))
            .unwrap();
        assert_eq!(aligned["id"], "ws_symlink_legacy");
        assert_eq!(aligned["path"], canonical.to_string_lossy().as_ref());

        // 4. Active lease blocks mutation (fail closed with workspace_busy).
        let mut active_drifted = aligned.clone();
        active_drifted["residency"] = json!("hibernated");
        store
            .put(RECORD, "ws_symlink_legacy", &active_drifted)
            .unwrap();
        store
            .put(
                LEASE,
                "ws_symlink_legacy",
                &json!({
                    "id": "lease-1",
                    "workspaceId": "ws_symlink_legacy",
                    "sessionId": "task-link",
                    "state": "running",
                    "epoch": "e1",
                    "generation": 1
                }),
            )
            .unwrap();
        assert_eq!(
            store
                .ensure_resident_chat_workspace(&json!({
                    "sessionId": "task-link",
                    "ownerId": "task-link",
                    "dirId": "dir-2",
                    "path": canonical.to_string_lossy(),
                    "branch": "multicc/task-link",
                    "now": 4000,
                }))
                .unwrap_err(),
            "workspace_busy"
        );

        // 5. Foreign owner cannot hijack another session's workspace record.
        assert_eq!(
            store
                .ensure_resident_chat_workspace(&json!({
                    "sessionId": "task-foreign",
                    "ownerId": "task-foreign",
                    "dirId": "dir-1",
                    "path": "/Users/demo/Project/.multicc-worktrees/task-legacy",
                    "branch": "multicc/task-foreign",
                    "now": 5000,
                }))
                .unwrap_err(),
            "workspace_admission_required"
        );
        let _ = std::fs::remove_dir_all(&temp_root);
    }
}
