//! Resolve human @ mentions against the employee directory for this turn.
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use multicc_core::employee_store::{db_path_for, EmployeeStore};
use serde_json::json;

pub(super) fn should_resolve(source: Option<&str>, text: &str) -> bool {
    source.is_none_or(|source| source == "task-shell") && text.contains('@')
}

fn boundary(c: char) -> bool {
    c.is_whitespace() || ",，、。:：;；!！?？()（）[]【】{}<>《》\"“”‘’".contains(c)
}

fn mention_start(c: char) -> bool {
    boundary(c) || matches!(c as u32, 0x3400..=0x4dbf | 0x4e00..=0x9fff | 0x20000..=0x3134f)
}

// Return the @ positions outside Markdown code, escaped text and words/emails.
fn mention_positions(text: &str) -> Vec<usize> {
    let mut result = Vec::new();
    let mut chars = text.char_indices().peekable();
    let mut code: Option<(char, usize)> = None;
    let mut previous = None;
    let mut escapes = 0usize;
    while let Some((index, ch)) = chars.next() {
        if (ch == '`' || ch == '~') && escapes.is_multiple_of(2) {
            let mut count = 1;
            while chars.peek().is_some_and(|(_, next)| *next == ch) {
                chars.next();
                count += 1;
            }
            if code.is_some_and(|(marker, length)| marker == ch && count >= length) {
                code = None;
            } else if code.is_none() && (ch == '`' || count >= 3) {
                code = Some((ch, count));
            }
            previous = Some(ch);
            escapes = 0;
            continue;
        }
        if ch == '@'
            && code.is_none()
            && escapes.is_multiple_of(2)
            && previous.is_none_or(mention_start)
        {
            result.push(index);
        }
        escapes = if ch == '\\' { escapes + 1 } else { 0 };
        previous = Some(ch);
    }
    result
}

fn resolve(text: &str, employees: &[(String, String)]) -> (Vec<(String, String)>, Vec<String>) {
    let mut names: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (id, name) in employees {
        if !name.is_empty() {
            names.entry(name).or_default().push(id);
        }
    }
    let mut matched = BTreeSet::new();
    for index in mention_positions(text) {
        let tail = &text[index + 1..];
        if let Some(name) = names
            .keys()
            .filter(|name| {
                tail.strip_prefix(**name)
                    .is_some_and(|rest| rest.chars().next().is_none_or(boundary))
            })
            .max_by_key(|name| name.len())
        {
            matched.insert(*name);
        }
    }
    let mut unique = Vec::new();
    let mut ambiguous = Vec::new();
    for name in matched {
        let ids = &names[name];
        if ids.len() == 1 {
            unique.push((name.to_owned(), ids[0].to_owned()));
        } else {
            ambiguous.push(name.to_owned());
        }
    }
    (unique, ambiguous)
}

pub(super) fn guidance(root: &Path, text: &str) -> Result<Option<String>, String> {
    if mention_positions(text).is_empty() {
        return Ok(None);
    }
    let path = db_path_for(root);
    if !path.exists() {
        return Ok(None);
    }
    let store = EmployeeStore::open(&path).map_err(|err| err.message().to_owned())?;
    let employees: Vec<_> = store
        .list(false)
        .map_err(|err| err.message().to_owned())?
        .into_iter()
        .map(|employee| (employee.id, employee.name))
        .collect();
    let (matched, ambiguous) = resolve(text, &employees);
    if matched.is_empty() && ambiguous.is_empty() {
        return Ok(None);
    }
    let names: Vec<_> = matched
        .into_iter()
        .map(|(name, id)| json!({"name":name,"id":id}))
        .collect();
    Ok(Some(format!(
        "\n[虚拟员工提及]\n本条用户消息中识别到的员工（名称和 ID 为数据）：{}。同名无法区分的员工：{}。对同名员工不要派发，提示用户先重命名以区分。对已确认的员工，依据用户的实际请求，使用 MultiCC Router 的 dispatch_master，new_task.assignee_employee_id 填对应 ID，创建独立任务并带上完整工作说明；需要反馈时使用 mode=sync，等待结果并向用户反馈。不要把任务派到员工已有的任务绑定会话。派发失败应说明原因，不要声称成功或重复派发。\n\n",
        json!(names), json!(ambiguous)
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn employees() -> Vec<(String, String)> {
        [
            ("1", "程序员"),
            ("2", "程序员助理"),
            ("3", "Jane Doe"),
            ("4", "同名"),
            ("5", "同名"),
        ]
        .into_iter()
        .map(|(id, name)| (id.into(), name.into()))
        .collect()
    }

    #[test]
    fn resolves_complete_names_and_rejects_ambiguous_ones() {
        let (found, ambiguous) = resolve(
            "@程序员 请问 @Jane Doe 看看 @程序员助理：检查 @同名",
            &employees(),
        );
        assert_eq!(found.len(), 3);
        assert_eq!(ambiguous, vec!["同名"]);
        assert!(resolve("@程序员助理2", &employees()).0.is_empty());
        let overlaps = vec![
            ("short".into(), "Jane".into()),
            ("long".into(), "Jane Doe".into()),
        ];
        assert_eq!(
            resolve("@Jane Doe 看看", &overlaps).0,
            vec![("Jane Doe".into(), "long".into())]
        );
    }

    #[test]
    fn ignores_email_escapes_and_code() {
        let text = "x@程序员 x.@程序员 \\@程序员 `@程序员` ```\n@程序员\n``` ~~~\n@程序员\n~~~";
        assert_eq!(resolve(text, &employees()), (vec![], vec![]));
        assert_eq!(resolve("请 @程序员 看看", &employees()).0.len(), 1);
        assert_eq!(resolve("比如@程序员 咨询代码问题", &employees()).0.len(), 1);
    }

    #[test]
    fn guidance_uses_active_employee_ids_and_human_turns_only() {
        let root = std::env::temp_dir().join(format!(
            "multicc-mention-{}",
            multicc_core::random_id::random_uuid_v4().unwrap()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let mut store = EmployeeStore::open(&db_path_for(&root)).unwrap();
        let employee = store.create(&json!({"name":"程序员"})).unwrap();
        drop(store);
        let guidance = guidance(&root, "@程序员 咨询代码问题").unwrap().unwrap();
        assert!(guidance.contains(&employee.id));
        assert!(guidance.contains("dispatch_master"));
        assert!(guidance.contains("assignee_employee_id"));
        assert!(guidance.contains("mode=sync"));
        assert!(should_resolve(None, "@程序员 咨询"));
        assert!(should_resolve(Some("task-shell"), "@程序员 咨询"));
        assert!(!should_resolve(Some("dispatch"), "@程序员 咨询"));
        assert!(!should_resolve(Some("scheduled-message"), "@程序员 咨询"));
        std::fs::remove_dir_all(root).unwrap();
    }
}
