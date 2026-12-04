//! Task and shell graph projection from the canonical board and registry.
use super::{board, js_string, num, text, truth};
use crate::js::string::js_trim;
use indexmap::IndexMap;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

fn string(value: &Value, max: usize) -> Value {
    if value.is_null() {
        return Value::Null;
    }
    let value = js_string(value);
    let value = js_trim(&value);
    if value.is_empty() {
        return Value::Null;
    }
    if value.encode_utf16().count() <= max {
        return json!(value);
    }
    let mut cut = String::from_utf16_lossy(&value.encode_utf16().take(max - 1).collect::<Vec<_>>());
    cut.push('…');
    json!(cut)
}

fn props(node: &mut Value, source: &Value, keys: &[(&str, usize)]) {
    for &(key, length) in keys {
        node[key] = string(&source[key], length);
    }
}

fn numeric(value: &Value) -> Value {
    let value = num(value);
    if value != 0. {
        json!(value)
    } else {
        Value::Null
    }
}

pub fn build(
    board_state: &Value,
    registry: &Value,
    sessions: &[Value],
    directories: &[Value],
    dir: &str,
) -> Value {
    let mut tasks = IndexMap::new();
    let mut shells = IndexMap::new();
    let sessions: HashMap<_, _> = sessions.iter().map(|row| (text(&row["id"]), row)).collect();
    let records = |name| registry[name].as_array().map_or(&[][..], Vec::as_slice);
    let deleted = board_state["deletedTaskIds"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    if let Some(board_tasks) = board_state["tasks"].as_object() {
        for (id, task) in board_tasks {
            if !task.is_object() {
                continue;
            }
            let title = string(&task["title"], 160);
            let mut node = json!({"id":id,"kind":"task","sources":["board"],
                "title":if title.is_null() {json!(id)} else {title}});
            props(
                &mut node,
                task,
                &[
                    ("status", 24),
                    ("runState", 24),
                    ("workflowStage", 40),
                    ("origin", 24),
                ],
            );
            node["dirId"] = board::dir(board_state, task);
            props(
                &mut node,
                task,
                &[("mergedInto", 128), ("chatSessionId", 160)],
            );
            node["refCount"] = json!(task["refs"].as_array().map_or(0, Vec::len));
            node["updatedAt"] = numeric(&task["updatedAt"]);
            node["deleted"] = json!(deleted.iter().any(|v| v == id.as_str()));
            node["classifyPending"] =
                json!(board_state["modules"][text(&task["moduleId"])]["source"] == "classify");
            tasks.insert(id.clone(), node);
        }
    }
    for task in records("tasks") {
        let Some(id) = task["id"].as_str() else {
            continue;
        };
        let node = tasks
            .entry(id.to_owned())
            .or_insert_with(|| json!({"id":id,"kind":"task","sources":[]}));
        let title = string(&task["title"], 160);
        if !title.is_null() {
            node["title"] = title;
        } else if node["title"].is_null() {
            node["title"] = json!(id);
        }
        if node["dirId"].is_null() {
            node["dirId"] = string(&task["dirId"], 128);
        }
        props(
            node,
            task,
            &[
                ("sessionId", 160),
                ("parentTaskId", 128),
                ("ownerShellId", 128),
                ("separatedFromTaskId", 128),
                ("forkedFromTaskId", 128),
            ],
        );
        node["independentFromSessionId"] = string(&task["independentFrom"]["sessionId"], 160);
        node["ready"] = json!(task["ready"] == true);
        node["adopted"] = json!(task["adopted"] == true);
        node["createdAt"] = numeric(&task["createdAt"]);
        node["sources"].as_array_mut().unwrap().push(json!("shell"));
    }
    for node in tasks.values_mut() {
        let session = node["chatSessionId"]
            .as_str()
            .or_else(|| node["sessionId"].as_str());
        if let Some(state) = session
            .and_then(|id| sessions.get(id))
            .map(|row| &row["taskState"])
            .filter(|v| truth(v))
        {
            props(
                node,
                state,
                &[("classifyState", 8), ("goal", 160), ("phase", 80)],
            );
        }
        let provisional = node["classifyPending"] == true
            || (node["sources"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == "shell")
                && node["ready"] != true);
        node["provisional"] = json!(provisional);
        node["canonical"] = json!(!provisional);
    }
    for shell in records("shells") {
        let Some(id) = shell["id"].as_str() else {
            continue;
        };
        let title = sessions
            .get(text(&shell["sourceSessionId"]))
            .map(|row| string(&row["label"], 80))
            .unwrap_or_default();
        let title = if title.is_null() {
            json!(format!("壳 {}", id.chars().take(10).collect::<String>()))
        } else {
            title
        };
        let mut node = json!({"id":id,"kind":"shell","title":title});
        props(
            &mut node,
            shell,
            &[
                ("dirId", 128),
                ("sourceSessionId", 160),
                ("currentTaskId", 128),
            ],
        );
        node["archived"] = json!(num(&shell["archivedAt"]) > 0.);
        node["sources"] = json!(["shell"]);
        shells.insert(id.to_owned(), node);
    }

    let mut edges = IndexMap::<(String, String, &str), &str>::new();
    let mut add = |source: &str, target: &str, kind: &'static str, provenance: &'static str| {
        if source != target
            && tasks.contains_key(source)
            && (tasks.contains_key(target) || shells.contains_key(target))
        {
            edges.insert((source.into(), target.into(), kind), provenance);
        }
    };
    for (source, task) in &tasks {
        for (key, kind) in [
            ("parentTaskId", "parent"),
            ("mergedInto", "merged"),
            ("separatedFromTaskId", "split_from"),
            ("forkedFromTaskId", "fork_from"),
        ] {
            add(source, text(&task[key]), kind, "derived");
        }
    }
    let mut groups = HashMap::new();
    for group in super::objects(&board_state["taskGroups"]) {
        let Some(ids) = group["taskIds"].as_array().filter(|ids| !ids.is_empty()) else {
            continue;
        };
        let root = if ids.contains(&group["rootTaskId"]) {
            &group["rootTaskId"]
        } else {
            &ids[0]
        };
        for id in ids.iter().filter_map(Value::as_str) {
            add(text(root), id, "group", "derived");
            groups.insert(id, string(&group["id"], 128));
        }
    }
    for link in records("links") {
        if let Some(target) = link["shellId"]
            .as_str()
            .filter(|id| shells.contains_key(*id))
        {
            add(text(&link["taskId"]), target, "shell-link", "derived");
        }
    }
    for relation in records("relations") {
        if !truth(&relation["removedAt"]) {
            add(
                text(&relation["fromTaskId"]),
                text(&relation["toTaskId"]),
                if relation["kind"] == "group" {
                    "group"
                } else {
                    "related"
                },
                "user",
            );
        }
    }
    for (id, group) in groups {
        if let Some(task) = tasks.get_mut(id) {
            task["groupId"] = group;
        }
    }
    if dir != "all" {
        tasks.retain(|_, task| task["dirId"] == dir);
        shells.retain(|_, shell| shell["dirId"] == dir);
    }
    let linked: HashSet<_> = edges.keys().map(|(_, target, _)| target.clone()).collect();
    shells.retain(|id, _| linked.contains(id));
    let mut counts = IndexMap::<_, usize>::new();
    for task in tasks.values() {
        if let Some(id) = task["dirId"].as_str().filter(|id| !id.is_empty()) {
            *counts.entry(id.to_owned()).or_default() += 1;
        }
    }
    counts.sort_by(|_, left, _, right| right.cmp(left));
    let projects = counts
        .iter()
        .map(|(id, count)| {
            let name = directories
                .iter()
                .find(|d| d["id"] == id.as_str())
                .and_then(|d| d["name"].as_str())
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| id.chars().take(8).collect());
            json!({"dirId":id,"count":count,"name":name})
        })
        .collect::<Vec<_>>();
    let truncated = tasks.len() > 800;
    tasks.truncate(800);
    let mut degree = HashMap::<String, usize>::new();
    let edges = edges
        .into_iter()
        .filter(|((source, target, _), _)| {
            tasks.contains_key(source)
                && (tasks.contains_key(target) || shells.contains_key(target))
        })
        .take(2400)
        .map(|((source, target, kind), provenance)| {
            *degree.entry(source.clone()).or_default() += 1;
            *degree.entry(target.clone()).or_default() += 1;
            json!({"source":source,"target":target,"type":kind,"provenance":provenance})
        })
        .collect::<Vec<_>>();
    let (task_count, shell_count) = (tasks.len(), shells.len());
    let nodes = tasks
        .into_iter()
        .chain(shells)
        .map(|(id, mut node)| {
            node["degree"] = json!(degree.get(&id).copied().unwrap_or_default());
            node
        })
        .collect::<Vec<_>>();
    json!({"nodes":nodes,"edges":edges,"meta":{
        "dirId":dir,"projects":projects,"taskCount":task_count,"shellCount":shell_count,
        "nodeCount":nodes.len(),"edgeCount":edges.len(),"truncated":truncated,"maxNodes":800,
    }})
}
