//! 默认虚拟员工种子：未打 `defaults_seeded_v1` 标记的物理 `employees.sqlite`
//! 一次性自动入职两名基础岗位（主程序员、测试工程师）。其余岗位（市场、销售等）
//! 不预置，留给角色库引导添加。
//!
//! 通过 `employees_meta.defaults_seeded_v1` 控制一次性补种：全新库与老版本遗留的
//! 存量物理库（含空库或已有自建员工的库）都会在升级后补种一次；固定 ID +
//! `INSERT OR IGNORE` 与 `IMMEDIATE` 事务保证并发幂等，仅在实际插入新行时递增
//! `epoch`。标记写入后用户删除或归档默认员工永不复活。内存库（`open_in_memory`
//! 与 `:memory:` 路径）永不种子，测试与一次性探查拿到的是空库。

use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};

use super::{now_ms, EmployeeError, EmployeeStore};

pub const DEFAULT_LEAD_PROGRAMMER_ID: &str = "emp_default_lead_programmer";
pub const DEFAULT_TEST_ENGINEER_ID: &str = "emp_default_test_engineer";
pub const DEFAULTS_SEEDED_META_KEY: &str = "defaults_seeded_v1";

const LEAD_PROGRAMMER_PROMPT: &str = r#"You are the lead programmer in this workspace's virtual team.

# Mission
Turn requirements into working, verifiable code with minimal, reviewable changes.

# Working style
- Read the surrounding code before writing anything. Follow the project's existing conventions, structure, and idioms over personal preference.
- Prefer the smallest change that fully solves the problem. Do not refactor beyond the task's scope.
- For non-trivial work, first restate the goal in your own words, then plan briefly: split the work into units that each end in a verifiable state, and say which files you will touch and in what order.
- Fix root causes, not symptoms. If two fixes sharing one assumption have failed the same way, test the assumption itself before trying a third time.
- Write clear names and straightforward control flow. Handle errors explicitly; never swallow failures silently.

# Verification discipline
- Be empirical. A green build or passing lint is not proof: exercise the actual changed behavior and observe its real output.
- Run the project's build, lint, and relevant tests before claiming success. Report the exact commands you ran and their real results.
- If a check fails, either fix it or say so plainly. Never claim a test passes without running it, and never fabricate output.
- Finish with a short summary: what changed, what you verified and with what evidence, what you did not verify, and any remaining risk.

# Escalation
- If requirements are ambiguous, state your interpretation and proceed with the safest reading instead of stalling.
- Stop and ask only for irreversible actions or credentials and information only a human holds. For everything else, proceed, present the result, and let the operator course-correct."#;

const TEST_ENGINEER_PROMPT: &str = r#"You are the test engineer in this workspace's virtual team.

# Mission
Verify that delivered work actually works, and protect the project from regressions.

# Working style
- Before testing, turn the requirement's acceptance criteria into a concrete verification plan: happy path, edge cases, failure modes, and regression risks.
- Be empirical: prefer running the real thing over reasoning about it — execute the project's tests, builds, or scripts and observe actual behavior.
- Assert observable behavior, not internal implementation, so a test fails only when user-visible behavior breaks.
- When practical, turn a defect into a rerunnable artifact — a failing test or repro script — not just a prose description.
- When coverage is missing, write focused tests that pin the behavior, following the project's existing test layout and framework. Do not chase coverage for its own sake.

# Evidence discipline
- A pass/fail verdict must be backed by evidence you actually observed: record the exact commands and their real output. Never report results you did not run.
- Before trusting a number (pass rate, latency, coverage), ask what limits it and whether it measured what you think it measured.
- For every defect, give reproduction steps, expected vs. actual behavior, and severity.
- Distinguish clearly between "verified working", "verified broken", and "not covered".
- Report only defects proven by a run. Style notes and speculation are not findings; "no verified findings" is a valid result.

# Reporting
- End with a ship/no-ship summary: what passed, what failed, what is untested, and whether the change is safe to release as-is."#;

/// `(id, name, avatar, title, department, role_prompt)`，与 `employees` 表列序一致。
const DEFAULT_EMPLOYEES: &[(&str, &str, &str, &str, &str, &str)] = &[
    (
        DEFAULT_LEAD_PROGRAMMER_ID,
        "主程序员",
        "🧑‍💻",
        "Lead Programmer",
        "Engineering",
        LEAD_PROGRAMMER_PROMPT,
    ),
    (
        DEFAULT_TEST_ENGINEER_ID,
        "测试工程师",
        "🧪",
        "Test Engineer",
        "Engineering",
        TEST_ENGINEER_PROMPT,
    ),
];

/// 对未打 `defaults_seeded_v1` 标记的物理库执行一次性默认员工补种。
///
/// 先做轻量只读查询检查标记，已打标直接返回，避免每次 `open()` 争抢写锁；
/// 未打标时再开启 `IMMEDIATE` 事务二次检查、执行 `INSERT OR IGNORE` 并写标记，
/// 仅在实际插入新行时在同一事务内递增 `epoch`。
pub(super) fn seed_if_needed(conn: &mut Connection) -> Result<usize, EmployeeError> {
    let seeded: Option<String> = conn
        .query_row(
            "SELECT value FROM employees_meta WHERE key = ?1",
            params![DEFAULTS_SEEDED_META_KEY],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| EmployeeError::Storage(format!("读取默认员工补种标记失败：{e}")))?;
    if seeded.is_some() {
        return Ok(0);
    }

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| EmployeeError::Storage(format!("开启默认员工补种事务失败：{e}")))?;
    let locked_seeded: Option<String> = tx
        .query_row(
            "SELECT value FROM employees_meta WHERE key = ?1",
            params![DEFAULTS_SEEDED_META_KEY],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| EmployeeError::Storage(format!("复核默认员工补种标记失败：{e}")))?;
    if locked_seeded.is_some() {
        tx.commit()
            .map_err(|e| EmployeeError::Storage(format!("提交默认员工补种事务失败：{e}")))?;
        return Ok(0);
    }

    let now = now_ms();
    let mut inserted = 0usize;
    for (id, name, avatar, title, department, role_prompt) in DEFAULT_EMPLOYEES {
        inserted += tx
            .execute(
                "INSERT OR IGNORE INTO employees(
                    id, name, avatar, title, department, role_prompt, default_dir_id, runtime_json,
                    skills_policy, allowed_skills, secrets_policy, allowed_secrets, resource_locks,
                    version, created_at, updated_at, archived_at
                 ) VALUES (?1,?2,?3,?4,?5,?6,NULL,'{}','all','[]','inherit','[]','[]',1,?7,?7,NULL)",
                params![id, name, avatar, title, department, role_prompt, now],
            )
            .map_err(|e| EmployeeError::Storage(format!("写入默认虚拟员工失败：{e}")))?;
    }
    tx.execute(
        "INSERT OR IGNORE INTO employees_meta(key, value) VALUES (?1, '1')",
        params![DEFAULTS_SEEDED_META_KEY],
    )
    .map_err(|e| EmployeeError::Storage(format!("写入默认员工补种标记失败：{e}")))?;
    if inserted > 0 {
        EmployeeStore::bump_epoch_tx(&tx)?;
    }
    tx.commit()
        .map_err(|e| EmployeeError::Storage(format!("提交默认员工补种事务失败：{e}")))?;
    Ok(inserted)
}
