//! 虚拟员工权威仓储（路线 B）：独立 `employees.sqlite`，保存员工档案、
//! 全局缓存失效 epoch、待采纳经验建议与持久设备租约互斥锁。
pub mod defaults;
pub mod distill;
pub mod distill_jobs;
pub mod leases;
pub mod suggestions;
pub mod task_policy;
#[cfg(test)]
mod tests;

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub use leases::{LeaseConflict, ResourceLease};
pub use suggestions::EmployeeMemorySuggestion;

pub const FILE_NAME: &str = "employees.sqlite";
// v4 adds durable, fenced distillation segments.
pub const SCHEMA_VERSION: i64 = 4;

pub const MAX_NAME_UTF16: usize = 40;
pub const MAX_AVATAR_UTF16: usize = 16;
pub const MAX_TITLE_UTF16: usize = 80;
pub const MAX_DEPT_UTF16: usize = 60;
pub const MAX_ROLE_PROMPT_UTF16: usize = 32_000;
pub const MAX_SKILLS: usize = 128;
pub const MAX_SECRETS: usize = 128;
pub const MAX_RESOURCE_LOCKS: usize = 16;
pub const DEFAULT_LOCK_TTL_MINUTES: u32 = 30;
pub const MAX_LOCK_TTL_MINUTES: u32 = 1_440;
pub const EMPLOYEE_MEMORY_CAP_BYTES: usize = 65_536;
pub const EMPLOYEE_MEMORY_SNAPSHOT_CHARS: usize = 2_500;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmployeeError {
    InvalidInput(String),
    NotFound(String),
    VersionConflict { expected: i64, actual: i64 },
    AlreadyExists(String),
    SecurityBlocked(String),
    AssignmentBusy,
    AssignmentFenceMismatch,
    Storage(String),
}

impl EmployeeError {
    pub fn status_code(&self) -> u16 {
        match self {
            Self::InvalidInput(_) => 400,
            Self::NotFound(_) => 404,
            Self::VersionConflict { .. }
            | Self::AlreadyExists(_)
            | Self::AssignmentBusy
            | Self::AssignmentFenceMismatch => 409,
            Self::SecurityBlocked(_) => 422,
            Self::Storage(_) => 500,
        }
    }

    pub fn error_code(&self) -> &'static str {
        match self {
            Self::InvalidInput(_) => "invalid_employee_input",
            Self::NotFound(_) => "employee_not_found",
            Self::VersionConflict { .. } => "employee_version_conflict",
            Self::AlreadyExists(_) => "employee_already_exists",
            Self::SecurityBlocked(_) => "memory_security_blocked",
            Self::AssignmentBusy => "employee_assignment_busy",
            Self::AssignmentFenceMismatch => "employee_assignment_fence_mismatch",
            Self::Storage(_) => "employee_store_error",
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::InvalidInput(m)
            | Self::NotFound(m)
            | Self::AlreadyExists(m)
            | Self::SecurityBlocked(m)
            | Self::Storage(m) => m.clone(),
            Self::VersionConflict { expected, actual } => {
                format!("员工档案版本冲突：期望 v{expected}，当前为 v{actual}，请刷新后重试")
            }
            Self::AssignmentBusy => "任务正在改派或仍持有设备锁".into(),
            Self::AssignmentFenceMismatch => "员工改派栅栏不匹配".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ResourceLockSpec {
    pub key: String,
    #[serde(default)]
    pub hold_on_waiting: bool,
    #[serde(default = "default_lock_ttl")]
    pub ttl_minutes: u32,
}

fn default_lock_ttl() -> u32 {
    DEFAULT_LOCK_TTL_MINUTES
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EmployeeSnapshot {
    pub id: String,
    pub name: String,
    pub avatar: String,
    pub title: String,
    #[serde(default)]
    pub archived: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EmployeeRecord {
    pub id: String,
    pub name: String,
    pub avatar: String,
    pub title: String,
    pub department: String,
    pub role_prompt: String,
    pub default_dir_id: Option<String>,
    pub runtime: Value,
    pub skills_policy: String,
    pub allowed_skills: Vec<String>,
    pub secrets_policy: String,
    pub allowed_secrets: Vec<String>,
    pub resource_locks: Vec<ResourceLockSpec>,
    pub version: i64,
    pub created_at: i64,
    pub updated_at: i64,
    pub archived_at: Option<i64>,
}

impl EmployeeRecord {
    pub fn snapshot(&self) -> EmployeeSnapshot {
        EmployeeSnapshot {
            id: self.id.clone(),
            name: self.name.clone(),
            avatar: self.avatar.clone(),
            title: self.title.clone(),
            archived: self.archived_at.is_some(),
        }
    }
}

pub struct EmployeeStore {
    pub(crate) conn: Connection,
}

pub fn db_path_for(data_root: &Path) -> PathBuf {
    data_root.join(FILE_NAME)
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn random_hex_16() -> String {
    use sha2::{Digest, Sha256};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let pid = std::process::id();
    let seq = NEXT_ID_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut hasher = Sha256::new();
    hasher.update(nanos.to_le_bytes());
    hasher.update(pid.to_le_bytes());
    hasher.update(seq.to_le_bytes());
    let digest = hasher.finalize();
    hex_prefix(&digest, 8)
}

static NEXT_ID_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn hex_prefix(bytes: &[u8], byte_len: usize) -> String {
    let mut out = String::with_capacity(byte_len * 2);
    for b in bytes.iter().take(byte_len) {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub fn is_valid_employee_id(id: &str) -> bool {
    let Some(rest) = id.strip_prefix("emp_") else {
        return false;
    };
    !rest.is_empty()
        && rest.len() <= 48
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn normalize_policy(
    raw: Option<&str>,
    allowed: &[&str],
    default: &str,
    field: &str,
) -> Result<String, EmployeeError> {
    let val = raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default);
    if allowed.contains(&val) {
        Ok(val.to_string())
    } else {
        Err(EmployeeError::InvalidInput(format!(
            "{field} 取值无效：{val}"
        )))
    }
}

fn normalize_skills(val: Option<&Value>) -> Result<Vec<String>, EmployeeError> {
    let Some(v) = val else { return Ok(Vec::new()) };
    let Some(arr) = v.as_array() else {
        return Err(EmployeeError::InvalidInput(
            "allowedSkills 必须是字符串数组".into(),
        ));
    };
    if arr.len() > MAX_SKILLS {
        return Err(EmployeeError::InvalidInput(format!(
            "allowedSkills 最多 {MAX_SKILLS} 项"
        )));
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for item in arr {
        let Some(s) = item.as_str() else {
            return Err(EmployeeError::InvalidInput(
                "allowedSkills 元素必须是字符串".into(),
            ));
        };
        let trimmed = s.trim();
        if trimmed.is_empty() || trimmed.len() > 120 {
            return Err(EmployeeError::InvalidInput("技能名称为空或过长".into()));
        }
        if trimmed.contains('/') || trimmed.contains('\\') || trimmed.contains("..") {
            return Err(EmployeeError::InvalidInput(format!(
                "技能名称包含非法路径字符：{trimmed}"
            )));
        }
        if seen.insert(trimmed.to_string()) {
            out.push(trimmed.to_string());
        }
    }
    Ok(out)
}

fn is_valid_secret_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    if !(bytes[0].is_ascii_alphabetic() || bytes[0] == b'_') {
        return false;
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'_')
    {
        return false;
    }
    !crate::vault_store::EXCLUDED
        .iter()
        .any(|prefix| name.starts_with(prefix))
}

fn normalize_secrets(val: Option<&Value>) -> Result<Vec<String>, EmployeeError> {
    let Some(v) = val else { return Ok(Vec::new()) };
    let Some(arr) = v.as_array() else {
        return Err(EmployeeError::InvalidInput(
            "allowedSecrets 必须是字符串数组".into(),
        ));
    };
    if arr.len() > MAX_SECRETS {
        return Err(EmployeeError::InvalidInput(format!(
            "allowedSecrets 最多 {MAX_SECRETS} 项"
        )));
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for item in arr {
        let Some(s) = item.as_str() else {
            return Err(EmployeeError::InvalidInput(
                "allowedSecrets 元素必须是字符串".into(),
            ));
        };
        let trimmed = s.trim();
        if !is_valid_secret_name(trimmed) {
            return Err(EmployeeError::InvalidInput(format!(
                "密钥名称非法或属于保留前缀：{trimmed}"
            )));
        }
        if seen.insert(trimmed.to_string()) {
            out.push(trimmed.to_string());
        }
    }
    Ok(out)
}

pub fn is_valid_lock_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 80
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'.' | b'_' | b'-' | b'/'))
}

fn normalize_resource_locks(val: Option<&Value>) -> Result<Vec<ResourceLockSpec>, EmployeeError> {
    let Some(v) = val else { return Ok(Vec::new()) };
    let Some(arr) = v.as_array() else {
        return Err(EmployeeError::InvalidInput(
            "resourceLocks 必须是数组".into(),
        ));
    };
    if arr.len() > MAX_RESOURCE_LOCKS {
        return Err(EmployeeError::InvalidInput(format!(
            "resourceLocks 最多 {MAX_RESOURCE_LOCKS} 项"
        )));
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for item in arr {
        let spec = if let Some(s) = item.as_str() {
            ResourceLockSpec {
                key: s.trim().to_string(),
                hold_on_waiting: false,
                ttl_minutes: DEFAULT_LOCK_TTL_MINUTES,
            }
        } else if let Some(obj) = item.as_object() {
            let key = obj
                .get("key")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            let hold_on_waiting = obj
                .get("holdOnWaiting")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let ttl_raw = obj
                .get("ttlMinutes")
                .and_then(Value::as_u64)
                .unwrap_or(DEFAULT_LOCK_TTL_MINUTES as u64);
            let ttl_minutes = ttl_raw.clamp(1, MAX_LOCK_TTL_MINUTES as u64) as u32;
            ResourceLockSpec {
                key,
                hold_on_waiting,
                ttl_minutes,
            }
        } else {
            return Err(EmployeeError::InvalidInput(
                "resourceLocks 元素格式无效".into(),
            ));
        };
        if !is_valid_lock_key(&spec.key) {
            return Err(EmployeeError::InvalidInput(format!(
                "设备锁标识非法：{}",
                spec.key
            )));
        }
        if seen.insert(spec.key.clone()) {
            out.push(spec);
        }
    }
    out.sort_by(|a, b| a.key.cmp(&b.key));
    Ok(out)
}

fn normalize_runtime(val: Option<&Value>) -> Result<Value, EmployeeError> {
    let Some(v) = val else { return Ok(json!({})) };
    let Some(obj) = v.as_object() else {
        return Err(EmployeeError::InvalidInput("runtime 必须是对象".into()));
    };
    let mut clean = serde_json::Map::new();
    for key in [
        "cli",
        "provider",
        "providerSelection",
        "model",
        "effort",
        "subagent",
        "claudeWorkflow",
        "preferSubtasks",
        "unattendedDefault",
        "unattendedMaxMinutes",
    ] {
        if let Some(value) = obj.get(key) {
            if !value.is_null() {
                clean.insert(key.to_string(), value.clone());
            }
        }
    }
    Ok(Value::Object(clean))
}

fn validate_text_field(
    raw: &str,
    max_utf16: usize,
    allow_empty: bool,
    label: &str,
) -> Result<String, EmployeeError> {
    let trimmed = raw.trim();
    if !allow_empty && trimmed.is_empty() {
        return Err(EmployeeError::InvalidInput(format!("{label} 不能为空")));
    }
    if utf16_len(trimmed) > max_utf16 {
        return Err(EmployeeError::InvalidInput(format!(
            "{label} 超出长度上限（最多 {max_utf16} 字符）"
        )));
    }
    Ok(trimmed.to_string())
}

/// 为所有 CLI 生成技能白名单托管提示词（Phase 1 全 CLI 统一降噪约束）。
pub fn build_skill_allowlist_hint(emp: &EmployeeRecord) -> Option<String> {
    if emp.skills_policy != "allowlist" {
        return None;
    }
    if emp.allowed_skills.is_empty() {
        return Some(format!(
            "[虚拟员工技能范围 · {}]\n当前岗位未授权外部技能，请仅使用基础文件、终端与内置协作工具完成任务，不要主动调用其他技能。",
            emp.name
        ));
    }
    Some(format!(
        "[虚拟员工技能范围 · {}]\n当前岗位仅授权优先使用以下技能：{}。请聚焦此技能列表执行任务，不要越界加载或调用未列入的技能。",
        emp.name,
        emp.allowed_skills.join(", ")
    ))
}

impl EmployeeStore {
    pub fn open(path: &Path) -> Result<Self, EmployeeError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| EmployeeError::Storage(format!("创建数据目录失败：{e}")))?;
            }
        }
        // 只有全新物理库才入职默认员工；复用同一文件（重启、复查、归档后重开）
        // 不再种子，避免用户删除的默认员工被复活。`:memory:` 路径视同内存库，不种。
        let fresh_file = !path.exists() && path.as_os_str() != std::ffi::OsStr::new(":memory:");
        let conn = Connection::open(path)
            .map_err(|e| EmployeeError::Storage(format!("打开 employees.sqlite 失败：{e}")))?;
        let store = Self::init_conn(conn)?;
        if fresh_file {
            defaults::seed(&store.conn)?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        Ok(store)
    }

    pub fn open_in_memory() -> Result<Self, EmployeeError> {
        let conn = Connection::open_in_memory()
            .map_err(|e| EmployeeError::Storage(format!("打开内存库失败：{e}")))?;
        Self::init_conn(conn)
    }

    fn init_conn(mut conn: Connection) -> Result<Self, EmployeeError> {
        conn.busy_timeout(Duration::from_millis(5_000))
            .map_err(|e| EmployeeError::Storage(e.to_string()))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = FULL;
             PRAGMA foreign_keys = ON;",
        )
        .map_err(|e| EmployeeError::Storage(e.to_string()))?;
        let current_ver: i64 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .map_err(|e| EmployeeError::Storage(e.to_string()))?;
        if current_ver > SCHEMA_VERSION {
            return Err(EmployeeError::Storage(format!(
                "employees.sqlite schema 版本过新（v{current_ver} > v{SCHEMA_VERSION}）"
            )));
        }
        if current_ver == SCHEMA_VERSION {
            return Ok(Self { conn });
        }
        // Migrations serialize with old writers and are committed as a unit.
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| EmployeeError::Storage(e.to_string()))?;
        let locked_ver: i64 = tx
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .map_err(|e| EmployeeError::Storage(e.to_string()))?;
        if locked_ver > SCHEMA_VERSION {
            return Err(EmployeeError::Storage(format!(
                "employees.sqlite schema 版本过新（v{locked_ver} > v{SCHEMA_VERSION}）"
            )));
        }
        if locked_ver == SCHEMA_VERSION {
            tx.commit()
                .map_err(|e| EmployeeError::Storage(e.to_string()))?;
            return Ok(Self { conn });
        }
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS employees (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                avatar TEXT NOT NULL DEFAULT '👤',
                title TEXT NOT NULL DEFAULT '',
                department TEXT NOT NULL DEFAULT '',
                role_prompt TEXT NOT NULL DEFAULT '',
                default_dir_id TEXT,
                runtime_json TEXT NOT NULL DEFAULT '{}',
                skills_policy TEXT NOT NULL DEFAULT 'all',
                allowed_skills TEXT NOT NULL DEFAULT '[]',
                secrets_policy TEXT NOT NULL DEFAULT 'inherit',
                allowed_secrets TEXT NOT NULL DEFAULT '[]',
                resource_locks TEXT NOT NULL DEFAULT '[]',
                version INTEGER NOT NULL DEFAULT 1,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                archived_at INTEGER
            );
            CREATE TABLE IF NOT EXISTS employees_meta (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            INSERT OR IGNORE INTO employees_meta(key, value) VALUES ('epoch', '1');
            CREATE TABLE IF NOT EXISTS employee_memory_suggestions (
                id TEXT PRIMARY KEY,
                employee_id TEXT NOT NULL,
                task_id TEXT NOT NULL,
                segment_key TEXT NOT NULL,
                content TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'pending',
                created_at INTEGER NOT NULL,
                resolved_at INTEGER,
                UNIQUE(employee_id, segment_key)
            );
            CREATE INDEX IF NOT EXISTS idx_ems_emp_status
                ON employee_memory_suggestions(employee_id, status, created_at DESC);
            CREATE TABLE IF NOT EXISTS employee_resource_leases (
                resource_key TEXT PRIMARY KEY,
                task_id TEXT NOT NULL,
                session_id TEXT NOT NULL,
                employee_id TEXT NOT NULL,
                hold_on_waiting INTEGER NOT NULL DEFAULT 0,
                ttl_ms INTEGER NOT NULL,
                acquired_at INTEGER NOT NULL,
                expires_at INTEGER NOT NULL,
                heartbeat_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS employee_assignment_barriers (
                task_id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                token TEXT NOT NULL,
                created_at INTEGER NOT NULL
            );",
        )
        .map_err(|e| EmployeeError::Storage(e.to_string()))?;
        // Existing leases may still be held by an older process which cannot
        // renew after migration. Keep them indefinitely until manually released.
        // The old name remains readable, but all old INSERT/UPDATE/DELETE fail
        // on the view even when an older process opened its connection earlier.
        if locked_ver < 3 {
            tx.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_erl_task ON employee_resource_leases(task_id);
             CREATE INDEX IF NOT EXISTS idx_erl_emp ON employee_resource_leases(employee_id);
             ALTER TABLE employee_resource_leases RENAME TO employee_resource_leases_v3;
             ALTER TABLE employee_resource_leases_v3 ADD COLUMN owner_token TEXT NOT NULL DEFAULT '';
             UPDATE employee_resource_leases_v3
                SET owner_token = 'migrated', expires_at = 253402300799999;
             CREATE VIEW employee_resource_leases AS SELECT resource_key, task_id, session_id,
                employee_id, hold_on_waiting, ttl_ms, acquired_at, expires_at, heartbeat_at
                FROM employee_resource_leases_v3;",
        ).map_err(|e| EmployeeError::Storage(e.to_string()))?;
        }
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS employee_distill_segments (
                id TEXT PRIMARY KEY,
                employee_id TEXT NOT NULL,
                task_id TEXT NOT NULL,
                segment_key TEXT NOT NULL,
                goal TEXT NOT NULL,
                conclusion TEXT NOT NULL,
                state TEXT NOT NULL CHECK(state IN ('pending', 'leased', 'completed')),
                attempts INTEGER NOT NULL DEFAULT 0,
                available_at INTEGER NOT NULL,
                lease_token TEXT,
                lease_until INTEGER,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                UNIQUE(employee_id, task_id, segment_key)
            );
            CREATE INDEX IF NOT EXISTS idx_employee_distill_ready
                ON employee_distill_segments(state, available_at, lease_until);",
        )
        .map_err(|e| EmployeeError::Storage(e.to_string()))?;
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)
            .map_err(|e| EmployeeError::Storage(e.to_string()))?;
        tx.commit()
            .map_err(|e| EmployeeError::Storage(e.to_string()))?;
        Ok(Self { conn })
    }

    pub fn epoch(&self) -> Result<u64, EmployeeError> {
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM employees_meta WHERE key = 'epoch'",
                [],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| EmployeeError::Storage(e.to_string()))?;
        Ok(raw.and_then(|s| s.parse::<u64>().ok()).unwrap_or(1))
    }

    pub(crate) fn bump_epoch_tx(tx: &rusqlite::Transaction<'_>) -> Result<u64, EmployeeError> {
        let cur: u64 = tx
            .query_row(
                "SELECT value FROM employees_meta WHERE key = 'epoch'",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(|e| EmployeeError::Storage(e.to_string()))?
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(1);
        let next = cur.saturating_add(1);
        tx.execute(
            "INSERT INTO employees_meta(key, value) VALUES ('epoch', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![next.to_string()],
        )
        .map_err(|e| EmployeeError::Storage(e.to_string()))?;
        Ok(next)
    }

    fn row_to_employee(row: &rusqlite::Row<'_>) -> rusqlite::Result<EmployeeRecord> {
        let runtime_str: String = row.get(7)?;
        let skills_str: String = row.get(9)?;
        let secrets_str: String = row.get(11)?;
        let locks_str: String = row.get(12)?;
        Ok(EmployeeRecord {
            id: row.get(0)?,
            name: row.get(1)?,
            avatar: row.get(2)?,
            title: row.get(3)?,
            department: row.get(4)?,
            role_prompt: row.get(5)?,
            default_dir_id: row.get(6)?,
            runtime: serde_json::from_str(&runtime_str).unwrap_or_else(|_| json!({})),
            skills_policy: row.get(8)?,
            allowed_skills: serde_json::from_str(&skills_str).unwrap_or_default(),
            secrets_policy: row.get(10)?,
            allowed_secrets: serde_json::from_str(&secrets_str).unwrap_or_default(),
            resource_locks: serde_json::from_str(&locks_str).unwrap_or_default(),
            version: row.get(13)?,
            created_at: row.get(14)?,
            updated_at: row.get(15)?,
            archived_at: row.get(16)?,
        })
    }

    pub fn list(&self, include_archived: bool) -> Result<Vec<EmployeeRecord>, EmployeeError> {
        let sql = if include_archived {
            "SELECT id,name,avatar,title,department,role_prompt,default_dir_id,runtime_json,
                    skills_policy,allowed_skills,secrets_policy,allowed_secrets,resource_locks,
                    version,created_at,updated_at,archived_at
             FROM employees ORDER BY archived_at IS NOT NULL ASC, updated_at DESC, id ASC"
        } else {
            "SELECT id,name,avatar,title,department,role_prompt,default_dir_id,runtime_json,
                    skills_policy,allowed_skills,secrets_policy,allowed_secrets,resource_locks,
                    version,created_at,updated_at,archived_at
             FROM employees WHERE archived_at IS NULL ORDER BY updated_at DESC, id ASC"
        };
        let mut stmt = self
            .conn
            .prepare(sql)
            .map_err(|e| EmployeeError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map([], Self::row_to_employee)
            .map_err(|e| EmployeeError::Storage(e.to_string()))?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item.map_err(|e| EmployeeError::Storage(e.to_string()))?);
        }
        Ok(out)
    }

    pub fn get(&self, id: &str) -> Result<Option<EmployeeRecord>, EmployeeError> {
        if !is_valid_employee_id(id) {
            return Ok(None);
        }
        self.conn
            .query_row(
                "SELECT id,name,avatar,title,department,role_prompt,default_dir_id,runtime_json,
                        skills_policy,allowed_skills,secrets_policy,allowed_secrets,resource_locks,
                        version,created_at,updated_at,archived_at
                 FROM employees WHERE id = ?1",
                params![id],
                Self::row_to_employee,
            )
            .optional()
            .map_err(|e| EmployeeError::Storage(e.to_string()))
    }

    pub fn create(&mut self, body: &Value) -> Result<EmployeeRecord, EmployeeError> {
        let Some(obj) = body.as_object() else {
            return Err(EmployeeError::InvalidInput("请求体必须是 JSON 对象".into()));
        };
        let id = match obj.get("id").and_then(Value::as_str).map(str::trim) {
            Some(custom) if !custom.is_empty() => {
                if !is_valid_employee_id(custom) {
                    return Err(EmployeeError::InvalidInput(
                        "员工 ID 必须以 emp_ 开头且仅包含字母、数字、下划线或短横线".into(),
                    ));
                }
                custom.to_string()
            }
            _ => format!("emp_{}", random_hex_16()),
        };
        let name = validate_text_field(
            obj.get("name").and_then(Value::as_str).unwrap_or(""),
            MAX_NAME_UTF16,
            false,
            "员工名称",
        )?;
        let avatar_raw = obj
            .get("avatar")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("👤");
        let avatar = validate_text_field(avatar_raw, MAX_AVATAR_UTF16, false, "头像")?;
        let title = validate_text_field(
            obj.get("title").and_then(Value::as_str).unwrap_or(""),
            MAX_TITLE_UTF16,
            true,
            "岗位头衔",
        )?;
        let department = validate_text_field(
            obj.get("department").and_then(Value::as_str).unwrap_or(""),
            MAX_DEPT_UTF16,
            true,
            "部门",
        )?;
        let role_prompt = validate_text_field(
            obj.get("rolePrompt").and_then(Value::as_str).unwrap_or(""),
            MAX_ROLE_PROMPT_UTF16,
            true,
            "岗位人设",
        )?;
        let default_dir_id = obj
            .get("defaultDirId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let runtime = normalize_runtime(obj.get("runtime"))?;
        let skills_policy = normalize_policy(
            obj.get("skillsPolicy").and_then(Value::as_str),
            &["all", "allowlist"],
            "all",
            "skillsPolicy",
        )?;
        let allowed_skills = normalize_skills(obj.get("allowedSkills"))?;
        let secrets_policy = normalize_policy(
            obj.get("secretsPolicy").and_then(Value::as_str),
            &["inherit", "allowlist"],
            "inherit",
            "secretsPolicy",
        )?;
        let allowed_secrets = normalize_secrets(obj.get("allowedSecrets"))?;
        let resource_locks = normalize_resource_locks(obj.get("resourceLocks"))?;

        let now = now_ms();
        let tx = self
            .conn
            .transaction()
            .map_err(|e| EmployeeError::Storage(e.to_string()))?;
        let exists: Option<i64> = tx
            .query_row("SELECT 1 FROM employees WHERE id = ?1", params![&id], |r| {
                r.get(0)
            })
            .optional()
            .map_err(|e| EmployeeError::Storage(e.to_string()))?;
        if exists.is_some() {
            return Err(EmployeeError::AlreadyExists(format!(
                "员工 ID 已存在：{id}"
            )));
        }
        tx.execute(
            "INSERT INTO employees(
                id, name, avatar, title, department, role_prompt, default_dir_id, runtime_json,
                skills_policy, allowed_skills, secrets_policy, allowed_secrets, resource_locks,
                version, created_at, updated_at, archived_at
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,1,?14,?14,NULL)",
            params![
                &id,
                &name,
                &avatar,
                &title,
                &department,
                &role_prompt,
                &default_dir_id,
                serde_json::to_string(&runtime).unwrap_or_else(|_| "{}".into()),
                &skills_policy,
                serde_json::to_string(&allowed_skills).unwrap_or_else(|_| "[]".into()),
                &secrets_policy,
                serde_json::to_string(&allowed_secrets).unwrap_or_else(|_| "[]".into()),
                serde_json::to_string(&resource_locks).unwrap_or_else(|_| "[]".into()),
                now,
            ],
        )
        .map_err(|e| EmployeeError::Storage(e.to_string()))?;
        Self::bump_epoch_tx(&tx)?;
        tx.commit()
            .map_err(|e| EmployeeError::Storage(e.to_string()))?;

        Ok(EmployeeRecord {
            id,
            name,
            avatar,
            title,
            department,
            role_prompt,
            default_dir_id,
            runtime,
            skills_policy,
            allowed_skills,
            secrets_policy,
            allowed_secrets,
            resource_locks,
            version: 1,
            created_at: now,
            updated_at: now,
            archived_at: None,
        })
    }

    pub fn update(&mut self, id: &str, body: &Value) -> Result<EmployeeRecord, EmployeeError> {
        let Some(obj) = body.as_object() else {
            return Err(EmployeeError::InvalidInput("请求体必须是 JSON 对象".into()));
        };
        let Some(mut cur) = self.get(id)? else {
            return Err(EmployeeError::NotFound(format!("找不到虚拟员工：{id}")));
        };
        if let Some(expected) = obj.get("expectedVersion").and_then(Value::as_i64) {
            if expected != cur.version {
                return Err(EmployeeError::VersionConflict {
                    expected,
                    actual: cur.version,
                });
            }
        }
        if let Some(v) = obj.get("name").and_then(Value::as_str) {
            cur.name = validate_text_field(v, MAX_NAME_UTF16, false, "员工名称")?;
        }
        if let Some(v) = obj.get("avatar").and_then(Value::as_str) {
            let trimmed = v.trim();
            cur.avatar = validate_text_field(
                if trimmed.is_empty() { "👤" } else { trimmed },
                MAX_AVATAR_UTF16,
                false,
                "头像",
            )?;
        }
        if let Some(v) = obj.get("title").and_then(Value::as_str) {
            cur.title = validate_text_field(v, MAX_TITLE_UTF16, true, "岗位头衔")?;
        }
        if let Some(v) = obj.get("department").and_then(Value::as_str) {
            cur.department = validate_text_field(v, MAX_DEPT_UTF16, true, "部门")?;
        }
        if let Some(v) = obj.get("rolePrompt").and_then(Value::as_str) {
            cur.role_prompt = validate_text_field(v, MAX_ROLE_PROMPT_UTF16, true, "岗位人设")?;
        }
        if obj.contains_key("defaultDirId") {
            cur.default_dir_id = obj
                .get("defaultDirId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
        }
        if obj.contains_key("runtime") {
            cur.runtime = normalize_runtime(obj.get("runtime"))?;
        }
        if obj.contains_key("skillsPolicy") {
            cur.skills_policy = normalize_policy(
                obj.get("skillsPolicy").and_then(Value::as_str),
                &["all", "allowlist"],
                "all",
                "skillsPolicy",
            )?;
        }
        if obj.contains_key("allowedSkills") {
            cur.allowed_skills = normalize_skills(obj.get("allowedSkills"))?;
        }
        if obj.contains_key("secretsPolicy") {
            cur.secrets_policy = normalize_policy(
                obj.get("secretsPolicy").and_then(Value::as_str),
                &["inherit", "allowlist"],
                "inherit",
                "secretsPolicy",
            )?;
        }
        if obj.contains_key("allowedSecrets") {
            cur.allowed_secrets = normalize_secrets(obj.get("allowedSecrets"))?;
        }
        if obj.contains_key("resourceLocks") {
            cur.resource_locks = normalize_resource_locks(obj.get("resourceLocks"))?;
        }

        let now = now_ms();
        let next_ver = cur.version + 1;
        let tx = self
            .conn
            .transaction()
            .map_err(|e| EmployeeError::Storage(e.to_string()))?;
        let changed = tx
            .execute(
                "UPDATE employees SET
                    name=?2, avatar=?3, title=?4, department=?5, role_prompt=?6,
                    default_dir_id=?7, runtime_json=?8, skills_policy=?9, allowed_skills=?10,
                    secrets_policy=?11, allowed_secrets=?12, resource_locks=?13,
                    version=?14, updated_at=?15
                 WHERE id=?1 AND version=?16",
                params![
                    &cur.id,
                    &cur.name,
                    &cur.avatar,
                    &cur.title,
                    &cur.department,
                    &cur.role_prompt,
                    &cur.default_dir_id,
                    serde_json::to_string(&cur.runtime).unwrap_or_else(|_| "{}".into()),
                    &cur.skills_policy,
                    serde_json::to_string(&cur.allowed_skills).unwrap_or_else(|_| "[]".into()),
                    &cur.secrets_policy,
                    serde_json::to_string(&cur.allowed_secrets).unwrap_or_else(|_| "[]".into()),
                    serde_json::to_string(&cur.resource_locks).unwrap_or_else(|_| "[]".into()),
                    next_ver,
                    now,
                    cur.version,
                ],
            )
            .map_err(|e| EmployeeError::Storage(e.to_string()))?;
        if changed == 0 {
            return Err(EmployeeError::VersionConflict {
                expected: cur.version,
                actual: cur.version + 1,
            });
        }
        Self::bump_epoch_tx(&tx)?;
        tx.commit()
            .map_err(|e| EmployeeError::Storage(e.to_string()))?;

        cur.version = next_ver;
        cur.updated_at = now;
        Ok(cur)
    }

    pub fn set_archived(
        &mut self,
        id: &str,
        archived: bool,
    ) -> Result<EmployeeRecord, EmployeeError> {
        let Some(mut cur) = self.get(id)? else {
            return Err(EmployeeError::NotFound(format!("找不到虚拟员工：{id}")));
        };
        let now = now_ms();
        let next_archived = if archived { Some(now) } else { None };
        let next_ver = cur.version + 1;
        let tx = self
            .conn
            .transaction()
            .map_err(|e| EmployeeError::Storage(e.to_string()))?;
        tx.execute(
            "UPDATE employees SET archived_at=?2, version=?3, updated_at=?4 WHERE id=?1",
            params![&cur.id, next_archived, next_ver, now],
        )
        .map_err(|e| EmployeeError::Storage(e.to_string()))?;
        Self::bump_epoch_tx(&tx)?;
        tx.commit()
            .map_err(|e| EmployeeError::Storage(e.to_string()))?;
        cur.archived_at = next_archived;
        cur.version = next_ver;
        cur.updated_at = now;
        Ok(cur)
    }
}
