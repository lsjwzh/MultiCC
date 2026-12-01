use super::{err, Result, TaskStore};
use serde_json::{json, Value};

impl TaskStore {
    pub(super) fn retention_activity(&self, id: &str) -> Result<Value> {
        let mut activity = self.get("retention-activity", id)?;
        let referenced: bool = self
            .db()?
            .prepare_cached(
                "SELECT EXISTS(
                SELECT 1 FROM shell_records AS edge
                JOIN shell_records AS source
                    ON source.kind = 'task' AND source.id = json_extract(edge.body, '$.fromTaskId')
                WHERE edge.kind = 'relation' AND json_extract(edge.body, '$.toTaskId') = ?1
            )",
            )
            .map_err(err)?
            .query_row([id], |row| row.get(0))
            .map_err(err)?;
        if referenced {
            activity["hasInboundReference"] = json!(true);
        }
        Ok(activity)
    }

    pub(super) fn retention_start(&mut self, at: u64) -> Result<u64> {
        let stored = self.get("retention-policy", "inactivity")?;
        if let Some(started) = stored["observedSince"].as_u64().filter(|value| *value > 0) {
            return Ok(started);
        }
        self.atomic(|store| {
            let stored = store.get("retention-policy", "inactivity")?;
            if let Some(started) = stored["observedSince"].as_u64().filter(|value| *value > 0) {
                return Ok(started);
            }
            store.put(
                "retention-policy",
                "inactivity",
                &json!({"observedSince": at}),
            )?;
            Ok(at)
        })
    }

    pub(super) fn touch_retention(&mut self, id: &str, field: &str, at: u64) -> Result<()> {
        if id.is_empty() || self.body("task", id)?.is_none() {
            return Ok(());
        }
        let mut activity = self.get("retention-activity", id)?;
        if activity[field].as_u64().unwrap_or_default() >= at {
            return Ok(());
        }
        activity[field] = json!(at);
        self.put("retention-activity", id, &activity)
    }

    pub(super) fn touch_context_sources(
        &mut self,
        task: &str,
        sources: &[Value],
        at: u64,
    ) -> Result<()> {
        for source in sources {
            if let Some(id) = source["taskId"].as_str().filter(|id| *id != task) {
                self.touch_retention(id, "referencedAt", at)?;
            }
        }
        Ok(())
    }

    pub(super) fn touch_imports(&mut self, id: &str, before: &Value, after: &Value) -> Result<()> {
        let at = super::now();
        for key in ["snapshotIds", "handoffSnapshotIds"] {
            let old = super::items(&before[key]);
            for hash in super::items(&after[key])
                .iter()
                .filter(|hash| !old.contains(hash))
            {
                let snapshot = self.get("snapshot", super::text(hash))?;
                self.touch_context_sources(id, std::slice::from_ref(&snapshot), at)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observation_start_and_activity_survive_reopen_and_time_rollback() {
        let dir = std::env::temp_dir().join(format!(
            "multicc-task-retention-{}-{}",
            std::process::id(),
            super::super::now()
        ));
        let file = dir.join("tasks.sqlite");
        let path = file.to_str().unwrap();
        let mut store = TaskStore::open(path).unwrap();
        store
            .put("task", "source", &json!({"id":"source"}))
            .unwrap();
        assert_eq!(store.retention_start(100).unwrap(), 100);
        store.touch_retention("source", "visitedAt", 200).unwrap();
        store.touch_retention("source", "visitedAt", 150).unwrap();
        let sources = [json!({"taskId":"source"}), json!({"taskId":"missing"})];
        store
            .touch_context_sources("consumer", &sources, 300)
            .unwrap();
        drop(store);

        let mut store = TaskStore::open(path).unwrap();
        assert_eq!(store.retention_start(400).unwrap(), 100);
        assert_eq!(
            store.get("retention-activity", "source").unwrap(),
            json!({
                "visitedAt": 200,
                "referencedAt": 300
            })
        );
        assert!(store
            .get("retention-activity", "missing")
            .unwrap()
            .is_null());
        store
            .put("task", "consumer", &json!({"id":"consumer"}))
            .unwrap();
        store
            .put(
                "relation",
                "link",
                &json!({"fromTaskId":"consumer","toTaskId":"source"}),
            )
            .unwrap();
        assert_eq!(
            store.retention_activity("source").unwrap()["hasInboundReference"],
            true
        );
        store.remove_row("task", "consumer").unwrap();
        assert!(store.retention_activity("source").unwrap()["hasInboundReference"].is_null());
        store.remove_row("task", "source").unwrap();
        assert!(store.get("retention-activity", "source").unwrap().is_null());
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
