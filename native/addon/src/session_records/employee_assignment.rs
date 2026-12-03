//! Internal, fail-closed employee assignment projection CAS for sessions.
use super::*;

fn decode(owner: &RustSessionRecords, env: &Env, anchor: L<'_>, value: L<'_>) -> Result<V> {
    let s = owner
        .stringify(env, anchor, value)?
        .ok_or_else(|| napi::Error::from_reason("invalid_employee_assignment"))?;
    js::json_parse(&s.to_string_lossy())
        .map_err(|_| napi::Error::from_reason("invalid_employee_assignment"))
}

fn field<'a>(value: &'a V, key: &str) -> &'a V {
    value.get(key).unwrap_or(&V::Null)
}

fn version(value: &V) -> Option<u64> {
    match value.get("employeeAssignmentVersion") {
        None | Some(V::Null) => Some(0),
        Some(V::Number(n))
            if n.is_finite() && *n >= 0.0 && n.fract() == 0.0 && *n <= 9_007_199_254_740_991.0 =>
        {
            Some(*n as u64)
        }
        _ => None,
    }
}

fn same_non_assignment_fields(before: &V, after: &V) -> bool {
    let (V::Object(before), V::Object(after)) = (before, after) else {
        return false;
    };
    let retained = |key: &JsString| {
        ![
            "assigneeEmployeeId",
            "assigneeSnapshot",
            "employeeAssignmentVersion",
        ]
        .iter()
        .any(|name| key == *name)
    };
    before
        .iter()
        .filter(|(key, _)| retained(key))
        .eq(after.iter().filter(|(key, _)| retained(key)))
}

#[napi]
impl RustSessionRecords {
    /// Returns a detached record from disk, not the mutable in-memory table.
    #[napi]
    pub fn load_employee_assignment_session(
        &self,
        env: Env,
        id: String,
    ) -> Result<sys::napi_value> {
        let anchor = self.values.anchor(&env)?;
        let file = self
            .file
            .borrow()
            .clone()
            .ok_or_else(|| napi::Error::from_reason("session durable file required"))?;
        let loaded = durable_state::load_or_recover_report(&file)
            .map_err(|e| napi::Error::from_reason(format!("session read failed: {}", e.code())))?;
        let found = match loaded.value {
            Some(V::Array(records)) => records
                .into_iter()
                .find(|r| field(r, "id") == &V::string(&id)),
            None => None,
            _ => return Err(napi::Error::from_reason("session data is not an array")),
        };
        Ok(anchor.from_value(&found.unwrap_or(V::Null))?.raw())
    }

    /// Compare the employee projection and the entire persisted table before
    /// atomically saving. This is internal plumbing, not a reassignment API.
    #[napi]
    pub fn compare_and_set_employee_assignment_session(
        &self,
        env: Env,
        id: String,
        before: Unknown<'_>,
        after: Unknown<'_>,
    ) -> Result<sys::napi_value> {
        self.values.drain(&env)?;
        let anchor = self.values.anchor(&env)?;
        let out = |status: &str| self.result(anchor, status).map(|v| v.raw());
        if self.persistence.borrow().retry.mutating {
            return out("session_cas_conflict");
        }
        if self.port(|ports| ports.store_save.clone()).is_some() {
            return out("session_cas_unsupported_store");
        }
        let file = match self.file.borrow().clone() {
            Some(file) => file,
            None => return out("session_cas_unsupported_store"),
        };
        let before_value = L::new(&env, before);
        let after_value = L::new(&env, after);
        let expected = decode(self, &env, anchor, before_value)?;
        let desired = decode(self, &env, anchor, after_value)?;
        if field(&expected, "id") != &V::string(&id)
            || field(&desired, "id") != &V::string(&id)
            || field(&expected, "taskBoundTaskId") == &V::Null
            || field(&expected, "taskBoundTaskId") != field(&desired, "taskBoundTaskId")
            || !same_non_assignment_fields(&expected, &desired)
            || version(&expected).and_then(|n| n.checked_add(1)) != version(&desired)
            || [
                "assigneeEmployeeId",
                "assigneeSnapshot",
                "employeeAssignmentVersion",
            ]
            .iter()
            .any(|k| desired.get(k).is_none())
        {
            return out("invalid_employee_assignment");
        }
        let key = JsString::from_rust_str(&id);
        let value = self.table.borrow().get(&key);
        let Some(value) = value else {
            return out("session_cas_conflict");
        };
        let mut record = self.read(&env, anchor, &value)?;
        let live = decode(self, &env, anchor, record)?;
        let disk = durable_state::load_or_recover_report(&file)
            .map_err(|e| napi::Error::from_reason(format!("session read failed: {}", e.code())))?
            .value;
        let disk_record = match disk.as_ref() {
            Some(V::Array(items)) => items.iter().find(|r| field(r, "id") == &V::string(&id)),
            _ => None,
        };
        if live == desired && disk_record.is_some_and(|r| r == &desired) {
            return out("replayed");
        }
        if live != expected || !disk_record.is_some_and(|r| r == &expected) {
            return out("session_cas_conflict");
        }
        let snapshot = self
            .take_snapshot(&env, anchor)
            .map_err(|_| napi::Error::from_reason("session snapshot failed"))?;
        let before_table = decode(self, &env, anchor, self.records_array(&env, anchor)?)?;
        {
            let mut persistence = self.persistence.borrow_mut();
            persistence.retry.mutating = true;
            persistence.snapshot_dirty = persistence.retry.dirty;
            persistence.tx = None;
            persistence.snapshot = Some(snapshot);
        }
        let prepared = (|| -> Result<String> {
            // 调用方有时把 before 本身放进 records。保留它作为不可变的
            // CAS 基线，避免成功写入时连带改变下一次重放使用的参数。
            if record.equals(before_value)? {
                record = anchor.from_value(&live)?;
                let detached = self.values.capture(&env, record)?;
                self.table.borrow_mut().set(key.clone(), detached);
            }
            for key in [
                c"assigneeEmployeeId",
                c"assigneeSnapshot",
                c"employeeAssignmentVersion",
            ] {
                // 目标快照也必须脱离入参，避免调用方事后修改快照而
                // 绕过持久化直接改变内存中的员工身份。
                let name = key.to_str().expect("static property");
                record.set(key, anchor.from_value(field(&desired, name))?)?;
            }
            Ok(self
                .stringify(&env, anchor, self.records_array(&env, anchor)?)?
                .ok_or_else(|| napi::Error::from_reason("session stringify failed"))?
                .to_string_lossy())
        })();
        let after_table = match prepared {
            Ok(value) => value,
            Err(error) => {
                let _ = anchor.exception_value()?;
                self.rollback_internal(&env, anchor)?;
                return Err(error);
            }
        };
        let marker = match self.marker_failure(anchor) {
            Ok(marker) => marker,
            Err(error) => {
                let _ = anchor.exception_value()?;
                self.rollback_internal(&env, anchor)?;
                return Err(error);
            }
        };
        let saved = match marker {
            Some(_) => Err("STATE_WRITE_FAILED".to_string()),
            None => durable_state::compare_and_save_sessions(&file, &before_table, &after_table),
        };
        if let Err(error) = saved {
            if error == "SESSION_COMMIT_UNCERTAIN_AFTER" {
                // The replacement is visible, but its directory durability is
                // unknown. Keep the corresponding in-memory image and make
                // the caller retain its fence/journal for reconciliation.
                self.finish_commit(&env, anchor)?;
                return out("session_commit_uncertain_after");
            }
            self.rollback_internal(&env, anchor)?;
            return out(if error == "SESSION_COMMIT_UNCERTAIN_CONFLICT" {
                "session_commit_uncertain_conflict"
            } else if error.starts_with("SESSION_REVISION_CONFLICT")
                || error.starts_with("STATE_WRITE_CONFLICT")
            {
                "session_cas_conflict"
            } else {
                "persistence_failed"
            });
        }
        self.finish_commit(&env, anchor)?;
        out("ok")
    }
}
