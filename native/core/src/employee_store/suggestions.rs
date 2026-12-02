//! 员工结单经验「待采纳建议」存储（用户拍板 1-A：先写 pending，人工确认后落盘 MEMORY.md）。
use super::{is_valid_employee_id, now_ms, random_hex_16, EmployeeError, EmployeeStore};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub const MAX_SUGGESTION_CHARS: usize = 600;
const MAX_TASK_ID_BYTES: usize = 128;
const MAX_SEGMENT_KEY_BYTES: usize = 256;

// Task IDs are generated as `tsk_<id>`; achievement segments add `@<start>:<index>`.
// Validate before persistence without putting untrusted input into error messages.
pub(super) fn valid_task_id(value: &str) -> bool {
    value.len() <= MAX_TASK_ID_BYTES
        && value
            .strip_prefix("tsk_")
            .is_some_and(|suffix| !suffix.is_empty())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
}

fn valid_segment_key(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_SEGMENT_KEY_BYTES
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-.:@".contains(&byte))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EmployeeMemorySuggestion {
    pub id: String,
    pub employee_id: String,
    pub task_id: String,
    pub segment_key: String,
    pub content: String,
    pub status: String,
    pub created_at: i64,
    pub resolved_at: Option<i64>,
}

impl EmployeeStore {
    pub fn get_suggestion(
        &self,
        employee_id: &str,
        suggestion_id: &str,
    ) -> Result<Option<EmployeeMemorySuggestion>, EmployeeError> {
        self.conn.query_row(
            "SELECT id, employee_id, task_id, segment_key, content, status, created_at, resolved_at
             FROM employee_memory_suggestions WHERE id = ?1 AND employee_id = ?2",
            params![suggestion_id, employee_id], Self::row_to_suggestion,
        ).optional().map_err(|e| EmployeeError::Storage(e.to_string()))
    }

    /// Validate edited text before any memory file is changed.
    pub fn validate_suggestion_content(content: &str) -> Result<&str, EmployeeError> {
        let content = content.trim();
        if !(6..=MAX_SUGGESTION_CHARS).contains(&content.chars().count()) {
            return Err(EmployeeError::InvalidInput(format!(
                "经验建议长度必须为 6 至 {MAX_SUGGESTION_CHARS} 字"
            )));
        }
        if let Some(reason) = crate::curated_memory::scan(content) {
            return Err(EmployeeError::SecurityBlocked(reason));
        }
        Ok(content)
    }
    /// 幂等写入一条结单待采纳经验建议；强制经 `curated_memory::scan` 安全校验。
    pub fn create_suggestion(
        &mut self,
        employee_id: &str,
        task_id: &str,
        segment_key: &str,
        content: &str,
    ) -> Result<EmployeeMemorySuggestion, EmployeeError> {
        if !is_valid_employee_id(employee_id) || self.get(employee_id)?.is_none() {
            return Err(EmployeeError::NotFound(format!(
                "找不到虚拟员工：{employee_id}"
            )));
        }
        let task_trimmed = task_id.trim();
        let seg_trimmed = segment_key.trim();
        if !valid_task_id(task_trimmed) || !valid_segment_key(seg_trimmed) {
            return Err(EmployeeError::InvalidInput(
                "taskId 或 segmentKey 格式无效".into(),
            ));
        }
        let cleaned = content.trim();
        if cleaned.chars().count() < 6 {
            return Err(EmployeeError::InvalidInput("经验建议内容过短".into()));
        }
        if cleaned.chars().count() > MAX_SUGGESTION_CHARS {
            return Err(EmployeeError::InvalidInput(format!(
                "经验建议超出长度上限（最多 {MAX_SUGGESTION_CHARS} 字）"
            )));
        }
        if let Some(reason) = crate::curated_memory::scan(cleaned) {
            return Err(EmployeeError::SecurityBlocked(reason));
        }

        // 幂等检查：相同 (employee_id, segment_key) 返回已有记录
        if let Some(existing) = self
            .conn
            .query_row(
                "SELECT id, employee_id, task_id, segment_key, content, status, created_at, resolved_at
                 FROM employee_memory_suggestions
                 WHERE employee_id = ?1 AND segment_key = ?2",
                params![employee_id, seg_trimmed],
                Self::row_to_suggestion,
            )
            .optional()
            .map_err(|e| EmployeeError::Storage(e.to_string()))?
        {
            return Ok(existing);
        }

        let id = format!("ems_{}", random_hex_16());
        let now = now_ms();
        let inserted = self
            .conn
            .execute(
                "INSERT INTO employee_memory_suggestions(
                    id, employee_id, task_id, segment_key, content, status, created_at, resolved_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, 'pending', ?6, NULL)
                 ON CONFLICT(employee_id, segment_key) DO NOTHING",
                params![&id, employee_id, task_trimmed, seg_trimmed, cleaned, now],
            )
            .map_err(|e| EmployeeError::Storage(e.to_string()))?;
        if inserted == 0 {
            return self.conn.query_row(
                "SELECT id, employee_id, task_id, segment_key, content, status, created_at, resolved_at
                 FROM employee_memory_suggestions WHERE employee_id = ?1 AND segment_key = ?2",
                params![employee_id, seg_trimmed], Self::row_to_suggestion,
            ).map_err(|e| EmployeeError::Storage(e.to_string()));
        }

        Ok(EmployeeMemorySuggestion {
            id,
            employee_id: employee_id.to_string(),
            task_id: task_trimmed.to_string(),
            segment_key: seg_trimmed.to_string(),
            content: cleaned.to_string(),
            status: "pending".to_string(),
            created_at: now,
            resolved_at: None,
        })
    }

    pub fn list_suggestions(
        &self,
        employee_id: &str,
        status_filter: Option<&str>,
    ) -> Result<Vec<EmployeeMemorySuggestion>, EmployeeError> {
        let mut out = Vec::new();
        if let Some(status) = status_filter.filter(|s| !s.is_empty() && *s != "all") {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT id, employee_id, task_id, segment_key, content, status, created_at, resolved_at
                     FROM employee_memory_suggestions
                     WHERE employee_id = ?1 AND status = ?2
                     ORDER BY created_at DESC, id ASC LIMIT 100",
                )
                .map_err(|e| EmployeeError::Storage(e.to_string()))?;
            let rows = stmt
                .query_map(params![employee_id, status], Self::row_to_suggestion)
                .map_err(|e| EmployeeError::Storage(e.to_string()))?;
            for item in rows {
                out.push(item.map_err(|e| EmployeeError::Storage(e.to_string()))?);
            }
        } else {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT id, employee_id, task_id, segment_key, content, status, created_at, resolved_at
                     FROM employee_memory_suggestions
                     WHERE employee_id = ?1
                     ORDER BY CASE status WHEN 'pending' THEN 0 ELSE 1 END, created_at DESC, id ASC
                     LIMIT 100",
                )
                .map_err(|e| EmployeeError::Storage(e.to_string()))?;
            let rows = stmt
                .query_map(params![employee_id], Self::row_to_suggestion)
                .map_err(|e| EmployeeError::Storage(e.to_string()))?;
            for item in rows {
                out.push(item.map_err(|e| EmployeeError::Storage(e.to_string()))?);
            }
        }
        Ok(out)
    }

    pub fn pending_suggestion_counts(&self) -> Result<HashMap<String, usize>, EmployeeError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT employee_id, COUNT(*) FROM employee_memory_suggestions
                 WHERE status = 'pending' GROUP BY employee_id",
            )
            .map_err(|e| EmployeeError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
            .map_err(|e| EmployeeError::Storage(e.to_string()))?;
        let mut map = HashMap::new();
        for item in rows {
            let (emp_id, cnt) = item.map_err(|e| EmployeeError::Storage(e.to_string()))?;
            map.insert(emp_id, cnt.max(0) as usize);
        }
        Ok(map)
    }

    /// 采纳或忽略一条待确认建议；返回更新后的记录（调用方负责将 `accepted` 写入 MEMORY.md）。
    pub fn resolve_suggestion(
        &mut self,
        employee_id: &str,
        suggestion_id: &str,
        accept: bool,
        edited_content: Option<&str>,
    ) -> Result<EmployeeMemorySuggestion, EmployeeError> {
        let Some(mut cur) = self.get_suggestion(employee_id, suggestion_id)? else {
            return Err(EmployeeError::NotFound(format!(
                "找不到经验建议：{suggestion_id}"
            )));
        };

        let next_content = Self::validate_suggestion_content(
            edited_content
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(&cur.content),
        )?
        .to_string();
        let next_status = if accept { "accepted" } else { "dismissed" };
        if cur.status != "pending" {
            return if cur.status == next_status && cur.content == next_content {
                Ok(cur)
            } else {
                Err(EmployeeError::AlreadyExists("经验建议已处理".into()))
            };
        }
        let now = now_ms();
        let changed = self
            .conn
            .execute(
                "UPDATE employee_memory_suggestions
                 SET content = ?3, status = ?4, resolved_at = ?5
                 WHERE id = ?1 AND employee_id = ?2 AND status = 'pending'",
                params![suggestion_id, employee_id, &next_content, next_status, now],
            )
            .map_err(|e| EmployeeError::Storage(e.to_string()))?;
        if changed != 1 {
            return Err(EmployeeError::AlreadyExists("经验建议已处理".into()));
        }

        cur.content = next_content;
        cur.status = next_status.to_string();
        cur.resolved_at = Some(now);
        Ok(cur)
    }

    fn row_to_suggestion(row: &rusqlite::Row<'_>) -> rusqlite::Result<EmployeeMemorySuggestion> {
        Ok(EmployeeMemorySuggestion {
            id: row.get(0)?,
            employee_id: row.get(1)?,
            task_id: row.get(2)?,
            segment_key: row.get(3)?,
            content: row.get(4)?,
            status: row.get(5)?,
            created_at: row.get(6)?,
            resolved_at: row.get(7)?,
        })
    }
}

#[cfg(test)]
mod identifier_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn creation_accepts_production_identifiers_and_rejects_unbounded_metadata() {
        let mut store = EmployeeStore::open_in_memory().unwrap();
        let employee = store.create(&json!({"name": "质检"})).unwrap();
        let content = "交付前检查验收清单";
        let task = "tsk_event_1";
        let key = "tsk_event_1@123:0";
        let created = store
            .create_suggestion(&employee.id, task, key, content)
            .unwrap();
        assert_eq!((&*created.task_id, &*created.segment_key), (task, key));
        assert_eq!(
            store
                .create_suggestion(&employee.id, task, key, content)
                .unwrap()
                .id,
            created.id
        );

        let too_long_task = format!("tsk_{}", "a".repeat(MAX_TASK_ID_BYTES - 3));
        let too_long_segment = "s".repeat(MAX_SEGMENT_KEY_BYTES + 1);
        for (bad_task, bad_key) in [
            ("", key),
            ("tsk_", key),
            ("ordinary text with a secret", key),
            ("tsk_token=secret", key),
            (too_long_task.as_str(), key),
            (task, ""),
            (task, "token=secret"),
            (task, "说明文字"),
            (task, "line\nbreak"),
            (task, too_long_segment.as_str()),
        ] {
            assert!(matches!(
                store.create_suggestion(&employee.id, bad_task, bad_key, content),
                Err(EmployeeError::InvalidInput(_))
            ));
        }
        assert_eq!(store.list_suggestions(&employee.id, None).unwrap().len(), 1);
        let max_task = format!("tsk_{}", "a".repeat(MAX_TASK_ID_BYTES - 4));
        let max_segment = "s".repeat(MAX_SEGMENT_KEY_BYTES);
        let at_limit = store
            .create_suggestion(&employee.id, &max_task, &max_segment, content)
            .unwrap();
        assert_eq!(at_limit.task_id, max_task);
        assert_eq!(at_limit.segment_key, max_segment);
    }
}
