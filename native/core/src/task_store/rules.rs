use super::*;
use crate::task_domain::{array, clean, truth};
use sha2::{Digest, Sha256};
pub(super) fn hash(v: &Value) -> String {
    format!("{:x}", Sha256::digest(v.to_string().as_bytes()))
}
pub(super) fn fail(code: &str, message: &str, status: u16) -> String {
    format!(
        "TASK_RULE:{}",
        json!({"code":code,"message":message,"status":status})
    )
}
pub(super) fn conflict(code: &str) -> String {
    fail(code, code, 409)
}
fn client(v: &Value) -> bool {
    text(v).len() <= 160
        && !text(v).is_empty()
        && text(v)
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.:-".contains(&c))
}
fn binding_input(v: &Value) -> Result<Value> {
    let version = v["expectedVersion"]
        .as_u64()
        .filter(|n| *n <= 9007199254740991);
    if version.is_none()
        || !client(&v["clientMsgId"])
        || !v["bindings"].is_array()
        || array(&v["bindings"]).len() > 8
    {
        return Err(conflict("invalid_role_binding"));
    }
    let mut size = 0;
    let mut bindings = vec![];
    for b in array(&v["bindings"]) {
        let name = clean(&b["name"], usize::MAX);
        let prompt = clean(&b["prompt"], usize::MAX);
        if name.is_empty() || text(&b["name"]).encode_utf16().count() > 80 || prompt.is_empty() {
            return Err(conflict("invalid_role_binding"));
        }
        size += name.encode_utf16().count() + prompt.encode_utf16().count();
        bindings.push(json!({"name":name,"prompt":prompt}));
    }
    if size > 40000 {
        return Err(conflict("invalid_role_binding"));
    }
    Ok(json!(bindings))
}

fn employee_bindings(task: &Value, bindings: &Value, input: &Value) -> Result<Value> {
    let role = &task["employeeRoleBinding"];
    let custom: Vec<Value> = array(bindings)
        .iter()
        .filter(|b| {
            // Only the server-owned snapshot may carry a locked employee role.
            !(truth(&b["locked"]) && b["employeeId"].is_string())
                && !(role.is_object()
                    && b["prompt"] == role["prompt"]
                    && (b["name"] == role["name"] || b["name"] == "原有角色"))
        })
        .cloned()
        .collect();
    let normalized = binding_input(
        &json!({"expectedVersion":input["expectedVersion"],"clientMsgId":input["clientMsgId"],"bindings":custom}),
    )?;
    let mut custom = array(&normalized).to_vec();
    if role.is_object() && role["employeeId"] == task["assigneeEmployeeId"] {
        custom.insert(0, role.clone());
    }
    // Reuse the role contract for total limits; restore trusted metadata afterwards.
    binding_input(
        &json!({"expectedVersion":input["expectedVersion"],"clientMsgId":input["clientMsgId"],"bindings":custom}),
    )?;
    Ok(json!(custom))
}
fn public_relation(r: &Value) -> Value {
    // 旧实现是 Number(revision) || 1：数字与数字字符串取原值，其余（含布尔、
    // 空串、NaN、0）一律回落 1。不要收紧成 as_u64，否则 "2"/1.5 会被静默改写。
    let revision = match &r["revision"] {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    };
    let revision = match revision {
        Some(n) if n.is_finite() && n != 0.0 => json!(n),
        _ => json!(1),
    };
    json!({"id":r["id"],"shellId":r["shellId"],"kind":r["kind"],"fromTaskId":r["fromTaskId"],"toTaskId":r["toTaskId"],"fromTitle":null,"toTitle":null,"provenance":r.get("provenance").filter(|v|truth(v)).cloned().unwrap_or(json!("user")),"confirmed":r["confirmed"]!=false,"revision":revision,"createdAt":r["createdAt"],"resolvedAt":r.get("removedAt").filter(|v|truth(v)).cloned().unwrap_or(Value::Null),"createdBy":r.get("createdBy").filter(|v|truth(v)).cloned().unwrap_or(Value::Null)})
}
pub(super) fn task_access(t: &Value, owner: &Value, lifecycle: &Value) -> Value {
    if t.is_null() {
        return json!({"status":"active","readOnly":true,"ownerShellId":null,"sourceSessionId":null,"forkedFromTaskId":null});
    }
    json!({"status":lifecycle.get("status").filter(|v|truth(v)).cloned().unwrap_or(json!("active")),"readOnly":lifecycle["status"]=="archived"||lifecycle["deleting"]==true||if !owner.is_null(){!truth(&owner["standalone"])&&!truth(&t["taskFirst"])}else{t["origin"]!="board"},"ownerShellId":owner.get("id").filter(|v|truth(v)).cloned().unwrap_or(Value::Null),"sourceSessionId":owner.get("sourceSessionId").filter(|v|truth(v)).cloned().unwrap_or(Value::Null),"forkedFromTaskId":t.get("forkedFromTaskId").filter(|v|truth(v)).cloned().unwrap_or(Value::Null)})
}
// 归属规则本体（纯函数）：link 是这张卡的 link 行（没有为 Null）。逐卡与整页批量共用。
fn owner_from(t: &Value, link: &Value, records: &Value, task_first: bool) -> Value {
    if truth(&t["ownerShellId"]) {
        return json!({"shellId":t["ownerShellId"]});
    }
    if !link.is_null() {
        return json!({"shellId":link["shellId"]});
    }
    let sid = if truth(&t["sessionId"]) {
        t["sessionId"].clone()
    } else if truth(&t["chatSessionId"]) {
        t["chatSessionId"].clone()
    } else {
        items(&t["refs"])
            .iter()
            .find(|r| {
                records
                    .get(text(&r["sessionId"]))
                    .is_some_and(|v| !v.is_null())
            })
            .map(|r| r["sessionId"].clone())
            .unwrap_or(Value::Null)
    };
    let record = &records[text(&sid)];
    if record.is_null()
        || record["kind"] != "chat"
        || truth(&record["taskExecutionSlot"])
        || truth(&record["experimentalMode"])
        || ["gateway", "aux"].contains(&text(&record["type"]))
        || (record["type"] == "commander" && !task_first)
    {
        Value::Null
    } else {
        json!({"sessionId":sid})
    }
}
impl TaskStore {
    pub(super) fn directory_task_count(&self, directory: &Value) -> Result<usize> {
        self.directory_task_count_excluding(directory, &HashSet::new())
    }

    pub(super) fn directory_task_count_excluding(
        &self,
        directory: &Value,
        excluded: &HashSet<&str>,
    ) -> Result<usize> {
        Ok(self
            .rows("task", true)?
            .iter()
            .filter(|(_, id, task)| &task["dirId"] == directory && !excluded.contains(id.as_str()))
            .count())
    }

    fn owner_plan(&mut self, t: &Value, records: &Value, task_first: bool) -> Result<Value> {
        let link = if truth(&t["ownerShellId"]) {
            Value::Null
        } else {
            self.link_by_task(text(&t["id"]))?
        };
        Ok(owner_from(t, &link, records, task_first))
    }
    // 整页批量：link、link 索引与任务壳从按写入读数缓存的内存映射里取，一页只在这三类
    // 真被写过时重读一次。索引缺失或失效的卡回到 link_by_task（写否定缓存/清失效索引）。
    pub fn air_access(&mut self, command: &Value) -> Result<String> {
        if !self.frames.is_empty() {
            return Ok("null".into());
        }
        Ok(self.access_batch(command)?.to_string())
    }
    fn access_batch(&mut self, v: &Value) -> Result<Value> {
        let records = &v["records"];
        let task_first = v["taskFirst"] == true;
        let maps = self.access_maps()?;
        let mut out = vec![];
        for item in items(&v["items"]) {
            let t = &item["task"];
            let link = if truth(&t["ownerShellId"]) {
                Value::Null
            } else {
                match maps.link_for(text(&t["id"])) {
                    Some(link) => link,
                    None => self.link_by_task(text(&t["id"]))?,
                }
            };
            let plan = owner_from(t, &link, records, task_first);
            let owner = if truth(&plan["shellId"]) {
                match maps.shells.get(text(&plan["shellId"])) {
                    Some(shell) if shell.get("standalone").is_some() => {
                        json!({"id":shell["id"],"standalone":shell["standalone"],"sourceSessionId":shell["sourceSessionId"]})
                    }
                    // 壳不在或缺 standalone：宿主走逐卡路径（会建壳/回填）。
                    _ => {
                        out.push(json!({"pending":true}));
                        continue;
                    }
                }
            } else if truth(&plan["sessionId"]) {
                out.push(json!({"pending":true}));
                continue;
            } else {
                Value::Null
            };
            out.push(task_access(t, &owner, &item["lifecycle"]));
        }
        self.access = Some(maps);
        Ok(json!(out))
    }
    fn current_role(&self, id: &str, v: &Value) -> Result<Value> {
        let task = self.get("task", id)?;
        if task.is_null() {
            return Err(conflict("task_not_found"));
        }
        let saved = self.get("task-role:binding", id)?;
        if !saved.is_null() {
            let mut current = saved;
            current["bindings"] = employee_bindings(
                &task,
                &current["bindings"],
                &json!({"expectedVersion":0,"clientMsgId":"current"}),
            )?;
            return Ok(current);
        }
        let prompt = [
            &v["record"]["rolePrompt"],
            &task["runtime"]["rolePrompt"],
            &v["directory"]["rolePrompt"],
        ]
        .into_iter()
        .find(|v| truth(v))
        .cloned()
        .unwrap_or(json!(""));
        let bindings = if truth(&prompt) {
            json!([{"name":"原有角色","prompt":prompt}])
        } else {
            json!([])
        };
        Ok(
            json!({"taskId":id,"version":0,"bindings":employee_bindings(&task, &bindings, &json!({"expectedVersion":0,"clientMsgId":"current"}))?}),
        )
    }
    fn materialize_role(&mut self, value: &Value) -> Result<Value> {
        let id = format!("role_{}", hash(value));
        let mut snapshot = value.clone();
        snapshot["id"] = json!(id);
        snapshot["prompt"] = json!(array(&value["bindings"])
            .iter()
            .map(|b| format!("【{}】\n{}", text(&b["name"]), text(&b["prompt"])))
            .collect::<Vec<_>>()
            .join("\n\n"));
        let old = self.get("task-role:snapshot", &id)?;
        if !old.is_null() && old != snapshot {
            return Err(conflict("role_snapshot_conflict"));
        }
        if old.is_null() {
            self.put("task-role:snapshot", &id, &snapshot)?;
        }
        Ok(json!(id))
    }

    pub(super) fn snapshot_role(&mut self, task: &str, facts: &Value) -> Result<Value> {
        let role = self.current_role(task, facts)?;
        if self.get("task-role:binding", task)?.is_null() {
            self.put("task-role:binding", task, &role)?;
        }
        self.materialize_role(&role)
    }

    pub(super) fn verified_role(&self, id: &str, task: &str) -> Result<Value> {
        let snapshot = self.get("task-role:snapshot", id)?;
        let value = json!({"taskId":snapshot["taskId"],"version":snapshot["version"],"bindings":snapshot["bindings"]});
        if (!task.is_empty() && snapshot["taskId"] != task)
            || snapshot["id"] != format!("role_{}", hash(&value))
        {
            return Ok(Value::Null);
        }
        Ok(snapshot)
    }

    /// Read-only access + role lookup for the `/api/air/tasks/:id/open` fast path.
    /// Returns `Ok(None)` if the task needs a durable shell write (`pending`).
    #[allow(clippy::too_many_arguments)]
    pub fn read_open_access_and_roles(
        &self,
        task_id: &str,
        entry: &Value,
        lifecycle: &Value,
        access_records: &Value,
        record: &Value,
        directory: &Value,
        has_shell_task: bool,
    ) -> Result<Option<(Value, Value)>> {
        let mut links = HashMap::new();
        let mut index = HashMap::new();
        let mut shells = HashMap::new();
        let indexed = self.get("link-task", task_id)?;
        if !indexed.is_null() {
            let link_id = text(&indexed["linkId"]);
            if !link_id.is_empty() {
                let link = self.get("link", link_id)?;
                if !link.is_null() {
                    let shell_id = text(&link["shellId"]);
                    if !shell_id.is_empty() {
                        let shell = self.get("shell", shell_id)?;
                        if !shell.is_null() {
                            shells.insert(shell_id.to_owned(), shell);
                        }
                    }
                    links.insert(link_id.to_owned(), link);
                }
            }
            index.insert(task_id.to_owned(), indexed);
        }
        let owner_shell_id = text(&entry["ownerShellId"]);
        if !owner_shell_id.is_empty() && !shells.contains_key(owner_shell_id) {
            let shell = self.get("shell", owner_shell_id)?;
            if !shell.is_null() {
                shells.insert(owner_shell_id.to_owned(), shell);
            }
        }
        let maps = AccessMaps {
            epoch: String::new(),
            links,
            index,
            shells,
        };
        let access = match (maps.link_for(task_id), maps.shells.get(owner_shell_id)) {
            (Some(link), _) => {
                let shell = if !link.is_null() {
                    maps.shells.get(text(&link["shellId"]))
                } else {
                    None
                };
                if let Some(shell) = shell.filter(|_| !link.is_null()) {
                    task_access(entry, shell, lifecycle)
                } else if link.is_null() && owner_shell_id.is_empty() {
                    task_access(entry, &Value::Null, lifecycle)
                } else {
                    return Ok(None);
                }
            }
            (None, _) => return Ok(None),
        };
        if access["pending"] == true {
            return Ok(None);
        }
        let _ = access_records;
        let roles = if has_shell_task {
            self.current_role(
                task_id,
                &json!({"taskId": task_id, "record": record, "directory": directory}),
            )?
        } else {
            json!({"taskId": task_id, "version": 0, "bindings": []})
        };
        Ok(Some((access, roles)))
    }

    pub(super) fn rule(&mut self, v: &Value) -> Result<Value> {
        let action = text(&v["action"]);
        let id = text(&v["taskId"]);
        let input = &v["input"];
        match action {
            "reserveReceipt" => self.reserve_receipt(v),
            "settleReceipt" => self.settle_receipt(v),
            "deliveryStep" => self.delivery_step(v),
            "ownerPlan" => self.owner_plan(&v["task"], &v["records"], v["taskFirst"] == true),
            "taskAccess" => Ok(task_access(&v["task"], &v["owner"], &v["lifecycle"])),
            // 一次算出整页卡片的权限：读投影只读不写。需要补写任务壳（新建或回填
            // standalone）的卡标成 pending，由宿主走原来的逐卡路径处理。
            // 一次算出整页卡片的权限：读投影不建壳。需要补写任务壳（新建或回填
            // standalone）的卡标成 pending，由宿主走原来的逐卡路径处理。
            "accessBatch" => self.access_batch(v),
            "roleValidate" => binding_input(input),
            "roleCurrent" => self.current_role(id, v),
            "roleUpdate" => {
                binding_input(input)?;
                let task = self.get("task", id)?;
                let bindings = employee_bindings(&task, &input["bindings"], input)?;
                self.atomic(|s|{
                let change=hash(&json!([id,input["clientMsgId"]]));let fingerprint=hash(&json!([input["expectedVersion"],bindings]));let old=s.get("task-role:change",&change)?;
                if !old.is_null(){if old["fingerprint"]!=fingerprint{return Err(conflict("idempotency_conflict"));}return Ok(old["result"].clone());}
                let previous=s.current_role(id,v)?;if previous["version"]!=input["expectedVersion"]{return Err(conflict("role_version_conflict"));}
                let result=json!({"taskId":id,"version":previous["version"].as_u64().unwrap_or(0)+1,"bindings":bindings});s.put("task-role:binding",id,&result)?;s.put("task-role:change",&change,&json!({"id":change,"fingerprint":fingerprint,"previous":previous,"result":result,"createdAt":v["now"]}))?;Ok(result)
            })
            }
            "roleSnapshot" => self.atomic(|s| s.snapshot_role(id, v)),
            "roleMaterialize" => self.atomic(|s| s.materialize_role(&v["value"])),
            "roleVerify" => self.verified_role(text(&v["id"]), id),
            "roleInherit" => self.atomic(|s| {
                let source = s.current_role(text(&v["sourceTaskId"]), v)?;
                let task = s.get("task", id)?;
                let bindings = employee_bindings(
                    &task,
                    &source["bindings"],
                    &json!({"expectedVersion":0,"clientMsgId":"inherit"}),
                )?;
                let value = json!({"taskId":id,"version":source["version"],"bindings":bindings});
                let old = s.get("task-role:binding", id)?;
                if !old.is_null() && old != value {
                    return Err(conflict("role_binding_conflict"));
                }
                if old.is_null() {
                    s.put("task-role:binding", id, &value)?;
                }
                Ok(value)
            }),
            "assignEmployee" => self.atomic(|s| s.assign_employee(id, v)),
            "directoryCount" | "directoryCapacity" => {
                let excluded: HashSet<&str> = v["excludedTaskIds"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                let count = self.directory_task_count_excluding(&v["dirId"], &excluded)?;
                Ok(if action == "directoryCount" {
                    json!(count)
                } else {
                    json!(count >= MAX_TASKS_PER_DIRECTORY)
                })
            }
            "relationList" => {
                let mut rows = self
                    .rows("relation", true)?
                    .into_iter()
                    .map(|(_, _, v)| v)
                    .filter(|r| r["shellId"] == v["shellId"])
                    .collect::<Vec<_>>();
                rows.sort_by(|a, b| {
                    crate::task_domain::num(&b["createdAt"])
                        .total_cmp(&crate::task_domain::num(&a["createdAt"]))
                });
                Ok(json!(rows.iter().map(public_relation).collect::<Vec<_>>()))
            }
            "relationCreate" | "relationRemove" => self.atomic(|s| s.change_relation(v)),
            _ => Err("invalid_task_store_rule".into()),
        }
    }
    fn change_relation(&mut self, v: &Value) -> Result<Value> {
        let input = &v["input"];
        if !client(&input["clientMsgId"]) {
            return Err(fail("invalid_input", "invalid clientMsgId", 400));
        }
        let shell_id = text(&v["shellId"]);
        let operation = format!(
            "rop_{}",
            &hash(&json!([shell_id, input["clientMsgId"]]))[..32]
        );
        if v["action"] == "relationRemove" {
            let id = text(&input["relationId"]);
            let record = self.get("relation", id)?;
            if record.is_null() || record["shellId"] != shell_id {
                let replay = self.get("relation-op", &operation)?;
                if replay["status"] == "removed"
                    && replay["relationId"] == id
                    && truth(&replay["relation"])
                {
                    return Ok(
                        json!({"ok":true,"relation":public_relation(&replay["relation"]),"removed":true,"replayed":true}),
                    );
                }
                return Err(fail("relation_not_found", "Relation not found", 404));
            }
            self.remove("relation", id)?;
            self.put("relation-op",&operation,&json!({"id":operation,"shellId":shell_id,"clientMsgId":input["clientMsgId"],"relationId":record["id"],"status":"removed","fingerprint":record["id"],"relation":record,"removedAt":v["now"],"createdAt":v["now"]}))?;
            return Ok(json!({"ok":true,"relation":public_relation(&record),"removed":true}));
        }
        let shell = self.get("shell", shell_id)?;
        if shell.is_null() {
            return Err(fail("task_shell_not_found", "Task shell not found", 404));
        }
        let kind = if truth(&input["kind"]) {
            text(&input["kind"])
        } else {
            "related"
        };
        if !super::RELATION_KINDS.contains(&kind) {
            return Err(fail(
                "invalid_input",
                "kind must be one of related, group",
                400,
            ));
        }
        let mut tasks = vec![];
        for label in ["fromTaskId", "toTaskId"] {
            let id = clean(&input[label], usize::MAX);
            if id.is_empty() || id.encode_utf16().count() > 200 {
                return Err(fail("invalid_input", &format!("{label} is required"), 400));
            }
            let task = self.get("task", &id)?;
            if task.is_null() {
                return Err(fail("task_not_found", &format!("{label} not found"), 404));
            }
            tasks.push(task);
        }
        let from = &tasks[0];
        let to = &tasks[1];
        if from["id"] == to["id"] {
            return Err(fail(
                "invalid_input",
                "A task cannot be related to itself",
                400,
            ));
        }
        if from["dirId"] != to["dirId"] || from["dirId"] != shell["dirId"] {
            return Err(fail(
                "project_mismatch",
                "Relations must stay inside one project",
                403,
            ));
        }
        for (task, label) in [(from, "fromTaskId"), (to, "toTaskId")] {
            if self
                .get("link", &format!("{}:{}", shell_id, text(&task["id"])))?
                .is_null()
            {
                return Err(fail(
                    "task_not_linked",
                    &format!("{label} is not part of this conversation"),
                    403,
                ));
            }
        }
        let id = format!(
            "rel_{}",
            &hash(&json!([shell_id, from["id"], to["id"], kind]))[..32]
        );
        let old = self.get("relation-op", &operation)?;
        if truth(&old["fingerprint"]) && old["fingerprint"] != id {
            return Err(fail(
                "idempotency_conflict",
                "This operation id was used for a different relation",
                409,
            ));
        }
        let current = self.get("relation", &id)?;
        if !current.is_null() {
            return Ok(json!({"ok":true,"relation":public_relation(&current),"created":false}));
        }
        let record = json!({"id":id,"shellId":shell_id,"kind":kind,"fromTaskId":from["id"],"toTaskId":to["id"],"provenance":"user","confirmed":true,"revision":1,"createdBy":input["clientMsgId"],"createdAt":v["now"]});
        self.put("relation", &id, &record)?;
        self.touch_retention(text(&to["id"]), "referencedAt", super::now())?;
        self.put("relation-op",&operation,&json!({"id":operation,"shellId":shell_id,"clientMsgId":input["clientMsgId"],"relationId":id,"status":"applied","fingerprint":id,"createdAt":v["now"]}))?;
        Ok(json!({"ok":true,"relation":public_relation(&record),"created":true}))
    }

    fn assign_employee(&mut self, id: &str, v: &Value) -> Result<Value> {
        let input = &v["input"];
        let mut task = self.get("task", id)?;
        if task.is_null() || task["id"] != id {
            return Err(fail("task_not_found", "Task not found", 404));
        }
        if task["status"] == "archived" || task["deleting"] == true {
            return Err(conflict("task_not_writable"));
        }
        let session_id = text(&task["sessionId"]).to_string();
        if task["taskFirst"] != true
            || session_id.is_empty()
            || v["record"]["id"] != session_id
            || v["record"]["taskBoundTaskId"] != id
        {
            return Err(conflict("employee_assignment_session_mismatch"));
        }
        let receipt_ids = self.ids_where(
            "SELECT id FROM shell_records WHERE kind='receipt' AND task_ref=?1",
            &[&id],
        )?;
        for receipt_id in receipt_ids {
            let receipt = self.get("receipt", &receipt_id)?;
            match text(&receipt["status"]) {
                "failed" | "rejected" => {}
                "accepted" if receipt["decision"] != "queued" => {}
                _ => return Err(conflict("employee_assignment_receipt_pending")),
            }
        }
        let current_version = match task.get("employeeAssignmentVersion") {
            None | Some(Value::Null) => 0,
            Some(val) => val
                .as_u64()
                .filter(|n| *n < 9_007_199_254_740_991)
                .ok_or_else(|| conflict("invalid_employee_assignment_version"))?,
        };
        if let Some(expected) = input.get("expectedVersion").filter(|val| !val.is_null()) {
            let Some(expected_u64) = expected.as_u64() else {
                return Err(conflict("invalid_employee_assignment_version"));
            };
            if expected_u64 != current_version {
                return Err(conflict("employee_assignment_version_conflict"));
            }
        }
        let target_id = input
            .get("assigneeEmployeeId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let previous_role = self.current_role(id, v)?;
        let next_version = current_version + 1;
        if let Some(emp_id) = target_id {
            if !crate::employee_store::is_valid_employee_id(&emp_id) {
                return Err(fail("invalid_employee_input", "无效的员工 ID", 400));
            }
            task["assigneeEmployeeId"] = json!(emp_id);
            task["assigneeSnapshot"] = input
                .get("assigneeSnapshot")
                .cloned()
                .unwrap_or(Value::Null);
            task["employeeRoleBinding"] = input
                .get("employeeRoleBinding")
                .cloned()
                .unwrap_or(Value::Null);
        } else {
            task["assigneeEmployeeId"] = Value::Null;
            task["assigneeSnapshot"] = Value::Null;
            task["employeeRoleBinding"] = Value::Null;
        }
        task["employeeAssignmentVersion"] = json!(next_version);
        self.put("task", id, &task)?;

        let bindings = employee_bindings(
            &task,
            &previous_role["bindings"],
            &json!({"expectedVersion": previous_role["version"], "clientMsgId": "assign-employee"}),
        )?;
        let role = json!({
            "taskId": id,
            "version": previous_role["version"].as_u64().unwrap_or(0) + 1,
            "bindings": bindings,
        });
        self.put("task-role:binding", id, &role)?;
        Ok(json!({
            "task": task,
            "roleBindings": role,
            "employeeAssignmentVersion": next_version,
        }))
    }
}

#[cfg(test)]
mod assign_employee_tests {
    use super::*;

    fn seed_task(store: &mut TaskStore) {
        store
            .put(
                "task",
                "tsk_1",
                &json!({"id":"tsk_1","sessionId":"task-1","taskFirst":true,"title":"任务","runtime":{}}),
            )
            .unwrap();
    }

    #[test]
    fn assign_reassign_and_unassign_updates_task_and_role_atomically() {
        let mut store = TaskStore::open(":memory:").unwrap();
        seed_task(&mut store);
        let record = json!({"id":"task-1","taskBoundTaskId":"tsk_1","rolePrompt":"岗位 SOP"});
        let dir = json!({});

        // Assign employee whose rolePrompt matches existing rolePrompt -> deduplicates 原有角色
        let res = store
            .rule(&json!({
                "action": "assignEmployee",
                "taskId": "tsk_1",
                "record": record,
                "directory": dir,
                "input": {
                    "assigneeEmployeeId": "emp_1234567890123456",
                    "assigneeSnapshot": {"id":"emp_1234567890123456","name":"主程序员","avatar":"👨‍💻"},
                    "employeeRoleBinding": {"name":"主程序员","prompt":"岗位 SOP","employeeId":"emp_1234567890123456","locked":true}
                }
            }))
            .unwrap();
        assert_eq!(res["employeeAssignmentVersion"], 1);
        assert_eq!(res["task"]["assigneeEmployeeId"], "emp_1234567890123456");
        assert_eq!(res["roleBindings"]["version"], 1);
        assert_eq!(res["roleBindings"]["bindings"].as_array().unwrap().len(), 1);
        assert_eq!(res["roleBindings"]["bindings"][0]["name"], "主程序员");
        assert_eq!(res["roleBindings"]["bindings"][0]["locked"], true);

        // Version conflict is rejected
        let err = store
            .rule(&json!({
                "action": "assignEmployee",
                "taskId": "tsk_1",
                "record": record,
                "directory": dir,
                "input": {"assigneeEmployeeId": null, "expectedVersion": 0}
            }))
            .unwrap_err();
        assert!(err.contains("employee_assignment_version_conflict"));

        // Unassign clears employee and bumps both versions
        let unassigned = store
            .rule(&json!({
                "action": "assignEmployee",
                "taskId": "tsk_1",
                "record": record,
                "directory": dir,
                "input": {"assigneeEmployeeId": null, "expectedVersion": 1}
            }))
            .unwrap();
        assert_eq!(unassigned["employeeAssignmentVersion"], 2);
        assert!(unassigned["task"]["assigneeEmployeeId"].is_null());
        assert_eq!(unassigned["roleBindings"]["version"], 2);
        assert_eq!(
            unassigned["roleBindings"]["bindings"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
    }

    #[test]
    fn assign_employee_rejects_pending_receipt_and_mismatched_session() {
        let mut store = TaskStore::open(":memory:").unwrap();
        seed_task(&mut store);
        let dir = json!({});
        let bad_record = json!({"id":"task-1","taskBoundTaskId":"tsk_other"});
        assert!(store
            .rule(&json!({
                "action": "assignEmployee",
                "taskId": "tsk_1",
                "record": bad_record,
                "directory": dir,
                "input": {"assigneeEmployeeId": null}
            }))
            .unwrap_err()
            .contains("employee_assignment_session_mismatch"));

        let record = json!({"id":"task-1","taskBoundTaskId":"tsk_1"});
        store
            .put(
                "receipt",
                "rcpt_1",
                &json!({"id":"rcpt_1","taskId":"tsk_1","status":"delivering","decision":"continue"}),
            )
            .unwrap();
        assert!(store
            .rule(&json!({
                "action": "assignEmployee",
                "taskId": "tsk_1",
                "record": record,
                "directory": dir,
                "input": {"assigneeEmployeeId": null}
            }))
            .unwrap_err()
            .contains("employee_assignment_receipt_pending"));
    }
}
