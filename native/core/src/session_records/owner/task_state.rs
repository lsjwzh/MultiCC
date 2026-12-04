use super::{put, RecordTable, V};
use crate::{
    js::{self, JsString},
    session_records::{keep_history_entry, should_stamp_classify_updated_at, task_state_defaults},
};

#[derive(Clone, Debug, PartialEq)]
pub struct TaskStateChange {
    pub previous: V,
    pub next: V,
    pub directory: Option<V>,
}

impl RecordTable {
    pub fn task_state(&self, id: &JsString) -> Option<V> {
        self.get(id).map(merged_state)
    }

    /// The domain can send notifications using the returned values after the
    /// owner has accepted the update.
    pub fn patch_task_state(
        &mut self,
        id: &JsString,
        patch: &V,
        now_ms: f64,
    ) -> Result<Option<TaskStateChange>, String> {
        let Some(record) = self.get_mut(id) else {
            return Ok(None);
        };
        let V::Object(patch_fields) = patch else {
            return Err("TASK_STATE_PATCH_INVALID: expected an object".into());
        };
        let previous = merged_state(record);
        let mut next = previous.clone();
        let V::Object(next_fields) = &mut next else {
            unreachable!("merged task state is an object");
        };
        for (key, value) in patch_fields {
            put(next_fields, key.clone(), value.clone());
        }
        if should_stamp_classify_updated_at(
            patch.get("classifyState").is_some(),
            patch.get("classifyState") != previous.get("classifyState"),
            patch.get("classifyUpdatedAt").is_some(),
        ) {
            put(next_fields, "classifyUpdatedAt", V::Number(now_ms));
        }
        let directory = record
            .get("dirId")
            .filter(|value| js::truthy(value))
            .cloned();
        assign_state(record, next.clone());
        Ok(Some(TaskStateChange {
            previous,
            next,
            directory,
        }))
    }

    /// Prune and stage history without changing the classify stamp. The caller
    /// can put the history update and the classify patch in one mutation.
    pub fn append_classify_history(&mut self, id: &JsString, entry: V, cutoff: f64) -> bool {
        let Some(record) = self.get_mut(id) else {
            return false;
        };
        let mut state = match record.get("taskState") {
            Some(V::Object(fields)) => fields.clone(),
            _ => Vec::new(),
        };
        let mut kept = Vec::new();
        if let Some(V::Array(history)) = record
            .get("taskState")
            .and_then(|value| value.get("classifyHistory"))
        {
            kept.extend(
                history
                    .iter()
                    .filter(|item| keep_history_entry(item.get("at").map(js::js_to_number), cutoff))
                    .cloned(),
            );
        }
        kept.push(entry);
        put(&mut state, "classifyHistory", V::Array(kept));
        assign_state(record, V::Object(state));
        true
    }

    pub fn reset_task_state(&mut self, id: &JsString) -> bool {
        let Some(record) = self.get_mut(id) else {
            return false;
        };
        assign_state(record, V::Object(Vec::new()));
        true
    }
}

fn merged_state(record: &V) -> V {
    let V::Object(mut fields) = task_state_defaults() else {
        unreachable!("task state defaults are an object");
    };
    if let Some(V::Object(overrides)) = record.get("taskState") {
        for (key, value) in overrides {
            put(&mut fields, key.clone(), value.clone());
        }
    }
    V::Object(fields)
}

fn assign_state(record: &mut V, state: V) {
    if let V::Object(fields) = record {
        put(fields, "taskState", state);
    }
}
