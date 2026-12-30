use super::*;
fn or(a: &Value, b: &Value) -> Value {
    if truth(a) {
        a.clone()
    } else {
        b.clone()
    }
}
pub fn pending(t: &Value) -> Value {
    let m = &t["attention"];
    if ["completed", "error", "waiting"].contains(&text(&m["kind"]))
        && t["status"] != "archived"
        && num(&m["at"]) > num(&t["seenAt"])
    {
        json!({"kind":m["kind"],"at":num(&m["at"])})
    } else {
        Value::Null
    }
}
pub fn attention(v: &Value) -> Value {
    let mut task = v["task"].clone();
    let action = text(&v["action"]);
    let at = num(&v["at"]);
    let kind = |s: &Value| match text(s) {
        "succeeded" => json!("completed"),
        "error" => json!("error"),
        "waiting" => json!("waiting"),
        _ => Value::Null,
    };
    let changed = match action {
        "kind" => return kind(&v["state"]),
        "pending" => return pending(&task),
        "seen" => {
            if pending(&task).is_null() {
                false
            } else {
                task["seenAt"] = json!(at.max(num(&task["attention"]["at"])));
                true
            }
        }
        "note" => {
            let next = kind(&v["next"]);
            if task.is_null() {
                false
            } else if !next.is_null() && next != kind(&v["previous"]) {
                task["attention"] = json!({"kind":next,"at":at.max(num(&task["seenAt"])+1.0)});
                true
            } else if next.is_null() && task["attention"]["kind"] == "waiting" {
                task.as_object_mut().unwrap().shift_remove("attention");
                true
            } else {
                false
            }
        }
        "normalize" => {
            let src = &v["source"];
            let mark = &src["attention"];
            if ["completed", "error", "waiting"].contains(&text(&mark["kind"]))
                && num(&mark["at"]) > 0.0
            {
                task["attention"] = json!({"kind":mark["kind"],"at":num(&mark["at"])});
            }
            if num(&src["seenAt"]) > 0.0 {
                task["seenAt"] = json!(num(&src["seenAt"]));
            }
            false
        }
        _ => false,
    };
    json!({"task":task,"changed":changed})
}
/// 「这个会话到底有没有真的跑过一轮」只由这几个 taskState 字段作证（见 run_state
/// 的自愈判定）。宿主每轮要为上千张卡裁剪 taskState 投影，裁错一个键就会让规则
/// 看不到物证、把从未受理的轮次报成「执行中」，而且不报错。所以清单只在这里定义
/// 一份，宿主通过 `op: "runStateFactKeys"` 读取，不许两边各抄一份。
pub const RUN_STATE_FACT_KEYS: [&str; 7] = [
    "queueState",
    "classifyState",
    "classifyHistory",
    "classifyUpdatedAt",
    "lastTurnEndedAt",
    "startedAt",
    "endedAt",
];
const RUN_STATE_FRESH_MS: f64 = 60_000.0;

/// A projected running/queued state can change with time alone, even when
/// none of the underlying records change.
pub fn run_state_deadline(t: &Value) -> Option<f64> {
    let stamp = board::claimed_at(t);
    (matches!(text(&t["runState"]), "running" | "queued") && stamp > 0.0)
        .then_some(stamp + RUN_STATE_FRESH_MS)
}

fn positive_finite_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64().filter(|x| x.is_finite() && *x > 0.0),
        Value::String(s) => s
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|x| x.is_finite() && *x > 0.0),
        _ => None,
    }
}

pub(crate) fn executor_session(t: &Value) -> String {
    let sole = board::sole_id(t);
    if !text(&sole).is_empty() {
        return text(&sole).to_string();
    }
    let ids = board::run_ids(t);
    if ids.len() == 1 {
        let id = text(&ids[0]);
        if !id.is_empty() {
            return id.to_string();
        }
    }
    if !text(&t["chatSessionId"]).is_empty() {
        return text(&t["chatSessionId"]).to_string();
    }
    if !text(&t["sessionId"]).is_empty() {
        return text(&t["sessionId"]).to_string();
    }
    String::new()
}

fn normalize_non_error_run_state(v: &Value) -> Option<&'static str> {
    match text(v) {
        "running" => Some("running"),
        "succeeded" | "done" | "completed" => Some("succeeded"),
        "waiting" => Some("waiting"),
        "background" => Some("background"),
        "idle" => Some("idle"),
        _ => None,
    }
}

pub(crate) fn healed_error_run_state(t: &Value, facts: &Value) -> Option<Value> {
    if text(&t["runState"]) != "error" {
        return None;
    }
    let executor = executor_session(t);
    if executor.is_empty() {
        return None;
    }
    let fact = &facts[&executor];
    let next = normalize_non_error_run_state(&fact["runState"])?;
    let fact_at = positive_finite_f64(&fact["runStateAt"])?;
    let claimed = board::claimed_at(t);
    if claimed == 0.0 || fact_at > claimed {
        Some(json!(next))
    } else {
        None
    }
}

pub(crate) fn newer_error_run_state(t: &Value, facts: &Value) -> Option<Value> {
    if text(&t["runState"]) == "error" {
        return None;
    }
    let executor = executor_session(t);
    if executor.is_empty() {
        return None;
    }
    let fact = &facts[&executor];
    if text(&fact["runState"]) != "error" {
        return None;
    }
    if text(&t["runState"]).is_empty() {
        return Some(json!("error"));
    }
    let fact_at = positive_finite_f64(&fact["runStateAt"])?;
    let claimed = board::claimed_at(t);
    if claimed == 0.0 || fact_at > claimed {
        Some(json!("error"))
    } else {
        None
    }
}

pub fn run_state(t: &Value, facts: &Value, now: f64) -> Value {
    if let Some(healed) = healed_error_run_state(t, facts) {
        return healed;
    }
    if let Some(err) = newer_error_run_state(t, facts) {
        return err;
    }
    if run_state_deadline(t).is_none_or(|deadline| now <= deadline) {
        return t["runState"].clone();
    }
    let ids = board::run_ids(t)
        .into_iter()
        .map(|v| text(&v).to_string())
        .collect::<Vec<_>>();
    let has_turn = ids.iter().any(|id| {
        let state = &facts[id]["taskState"];
        RUN_STATE_FACT_KEYS.iter().any(|k| {
            let v = &state[k];
            if let Some(a) = v.as_array() {
                !a.is_empty()
            } else {
                !v.is_null() && v != ""
            }
        })
    });
    if !has_turn {
        return json!("idle");
    }
    let executor_value = board::sole_id(t);
    let executor = text(&executor_value);
    let state = &facts[executor]["runState"];
    if !executor.is_empty() && truth(state) && state != "running" && state != "queued" {
        if state == "done" || state == "completed" {
            json!("succeeded")
        } else {
            state.clone()
        }
    } else {
        t["runState"].clone()
    }
}
pub fn base(v: &Value) -> Value {
    let t = &v["task"];
    let r = &v["record"];
    let session = or(&t["chatSessionId"], &or(&t["sessionId"], &Value::Null));
    let workspace = &v["workspace"];
    let lease = &v["lease"];
    let residency = or(
        &workspace["residency"],
        &json!(if r["workspaceState"] == "planned" || r.is_null() {
            "planned"
        } else {
            "retained"
        }),
    );
    let resource = json!({"id":or(&workspace["id"],&Value::Null),"residency":residency,"lease":or(&lease["state"],&json!("idle")),"capacityReason":null,"reason":or(&lease["reason"],&Value::Null),"pins":or(&workspace["pins"],&json!([])),"path":or(&workspace["path"],&or(&r["worktreePath"],&Value::Null)),"branch":or(&workspace["branch"],&or(&r["branch"],&Value::Null))});
    let persisted = num(&v["lastMessageAt"]);
    let last = if persisted > 0.0 {
        persisted
    } else {
        let refs = array(&t["refs"]);
        let last = refs.iter().map(|v| num(&v["ts"])).fold(0.0, f64::max);
        // 旧链是数字回退 Number(createdAt) || Number(updatedAt)：先数值化再选，
        // 不能用真值 or()（ISO 字符串 createdAt 真值为真、数值为 0 会吞掉 updatedAt）。
        if last != 0.0 {
            last
        } else {
            let created = num(&t["createdAt"]);
            if created != 0.0 {
                created
            } else {
                num(&t["updatedAt"])
            }
        }
    };
    let mut card = json!({"id":t["id"],"title":t["title"],"status":t["status"],"recordType":or(&t["recordType"],&Value::Null),"workflowStage":or(&t["workflowStage"],&Value::Null),"lastMessageAt":last,"sessionId":session});
    if let Some(topic) = t["aiTopic"].as_str() {
        card["aiTopic"] = json!(topic);
    }
    if let Some(dir) = v.get("dirId") {
        card["dirId"] = dir.clone();
    }
    if let Some(at) = t
        .get("updatedAt")
        .filter(|v| truth(v))
        .or_else(|| t.get("createdAt"))
    {
        card["updatedAt"] = at.clone();
    }
    if let Some(access) = v["access"].as_object() {
        for (k, value) in access {
            card[k] = value.clone();
        }
    }
    card["providerName"] = if truth(&r["provider"]) {
        or(&v["providerName"], &r["provider"])
    } else {
        Value::Null
    };
    card["runState"] = Value::Null;
    card["goalState"] = if ["achieved", "interact"].contains(&text(&r["taskState"]["goalState"])) {
        r["taskState"]["goalState"].clone()
    } else {
        Value::Null
    };
    card["resource"] = resource;
    card["worktreeChanges"] = Value::Null;
    card["attention"] = pending(t);
    if !text(&t["assigneeEmployeeId"]).is_empty() {
        card["assigneeEmployeeId"] = t["assigneeEmployeeId"].clone();
        let snap = if v["assignee"].is_object() {
            v["assignee"].clone()
        } else if t["assigneeSnapshot"].is_object() {
            t["assigneeSnapshot"].clone()
        } else {
            Value::Null
        };
        if !snap.is_null() {
            card["assignee"] = snap;
        }
    }
    let capacity = if workspace.is_object() && lease.is_null() {
        let mut c = json!({"id":workspace["id"]});
        for k in ["residency", "dirId"] {
            if let Some(v) = workspace.get(k) {
                c[k] = v.clone();
            }
        }
        c
    } else {
        Value::Null
    };
    json!({"card":card,"capacityOf":capacity})
}
pub fn overlay(v: &Value) -> Value {
    overlay_parts(
        &v["task"],
        &v["card"],
        &v["facts"],
        num(&v["now"]),
        &v["merge"],
        &v["capacityReason"],
    )
}
pub fn overlay_parts(
    task: &Value,
    base: &Value,
    facts: &Value,
    now: f64,
    merge: &Value,
    capacity_reason: &Value,
) -> Value {
    let mut card = base.clone();
    // 旧实现恒写 runState（底稿占位 null，覆盖层写实时值）；键缺失会让
    // 依赖键存在的客户端与缓存签名比对产生分叉，这里恢复恒存在。
    card["runState"] = run_state(task, facts, now);
    if text(&card["runState"]) != "error" && text(&card["attention"]["kind"]) == "error" {
        let executor = {
            let from_task = executor_session(task);
            if !from_task.is_empty() {
                from_task
            } else {
                text(&card["sessionId"]).to_string()
            }
        };
        if !executor.is_empty() {
            if let Some(fact_at) = positive_finite_f64(&facts[&executor]["runStateAt"]) {
                let attention_at = positive_finite_f64(&card["attention"]["at"]).unwrap_or(0.0);
                if fact_at > attention_at {
                    card["attention"] = Value::Null;
                }
            }
        }
    }
    let m = merge;
    card["worktreeChanges"] = if !m.is_null()
        && m["reason"] != "loading"
        && (m["worktreeMissing"] != true || m["reason"] == "hibernated")
    {
        let raw = js_string(&m["ahead"]);
        let digits = super::normalize::re(r"^[+-]?\d+")
            .find(raw.trim())
            .map(|m| m.as_str())
            .unwrap_or("0");
        let n = digits.parse::<f64>().unwrap_or(0.0);
        let ahead = if n.is_finite() { n.max(0.0) } else { 0.0 };
        json!({"dirty":m["dirty"]==true,"ahead":ahead})
    } else {
        Value::Null
    };
    if !capacity_reason.is_null() {
        card["resource"]["capacityReason"] = capacity_reason.clone();
    }
    card
}
pub fn sort(cards: &mut [Value]) {
    cards.sort_by(|a, b| {
        num(&b["lastMessageAt"])
            .partial_cmp(&num(&a["lastMessageAt"]))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                num(&b["updatedAt"])
                    .partial_cmp(&num(&a["updatedAt"]))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_run_state_heals_only_when_executor_fact_is_newer_and_non_error() {
        let task = json!({
            "id": "t1",
            "chatSessionId": "s1",
            "refs": [{"sessionId": "s1"}],
            "runState": "error",
            "runStateAt": 1000
        });

        // Legacy facts without runStateAt: must NOT override.
        assert_eq!(
            run_state(&task, &json!({"s1": {"runState": "succeeded"}}), 5000.0),
            json!("error")
        );

        // Equal or older runStateAt: must NOT override.
        assert_eq!(
            run_state(
                &task,
                &json!({"s1": {"runState": "succeeded", "runStateAt": 1000}}),
                5000.0
            ),
            json!("error")
        );

        // Newer non-error runState (including "done"/"completed" normalization): heals!
        for (raw, expected) in [
            ("running", "running"),
            ("succeeded", "succeeded"),
            ("done", "succeeded"),
            ("completed", "succeeded"),
            ("waiting", "waiting"),
            ("background", "background"),
            ("idle", "idle"),
        ] {
            assert_eq!(
                run_state(
                    &task,
                    &json!({"s1": {"runState": raw, "runStateAt": 1001}}),
                    1005.0
                ),
                json!(expected),
                "raw={raw}"
            );
        }

        // Newer error or queued does not heal error.
        assert_eq!(
            run_state(
                &task,
                &json!({"s1": {"runState": "error", "runStateAt": 2000}}),
                5000.0
            ),
            json!("error")
        );
        assert_eq!(
            run_state(
                &task,
                &json!({"s1": {"runState": "queued", "runStateAt": 2000}}),
                5000.0
            ),
            json!("error")
        );

        // Task with claimed_at == 0.0 heals whenever fact has finite positive runStateAt.
        let unstamped = json!({
            "id": "t2",
            "chatSessionId": "s1",
            "runState": "error"
        });
        assert_eq!(
            run_state(
                &unstamped,
                &json!({"s1": {"runState": "succeeded", "runStateAt": 500}}),
                1000.0
            ),
            json!("succeeded")
        );
    }

    #[test]
    fn overlay_parts_clears_stale_error_attention_when_healed_with_newer_fact() {
        let task = json!({
            "id": "t1",
            "chatSessionId": "s1",
            "refs": [{"sessionId": "s1"}],
            "runState": "error",
            "runStateAt": 1000,
            "attention": {"kind": "error", "at": 1000}
        });
        let base_card =
            base(&json!({"task": task, "record": null, "workspace": null, "lease": null}))["card"]
                .clone();
        assert_eq!(
            base_card["attention"],
            json!({"kind": "error", "at": 1000.0})
        );

        // Newer succeeded fact heals runState AND clears stale error attention.
        let healed = overlay_parts(
            &task,
            &base_card,
            &json!({"s1": {"runState": "succeeded", "runStateAt": 1500}}),
            2000.0,
            &Value::Null,
            &Value::Null,
        );
        assert_eq!(healed["runState"], json!("succeeded"));
        assert_eq!(healed["attention"], Value::Null);

        // Without runStateAt, error runState and attention stay intact.
        let untouched = overlay_parts(
            &task,
            &base_card,
            &json!({"s1": {"runState": "succeeded"}}),
            2000.0,
            &Value::Null,
            &Value::Null,
        );
        assert_eq!(untouched["runState"], json!("error"));
        assert_eq!(
            untouched["attention"],
            json!({"kind": "error", "at": 1000.0})
        );

        // Equal runStateAt == attention.at does not clear error attention (even if task.runState is already succeeded).
        let mut succeeded_task = task.clone();
        succeeded_task["runState"] = json!("succeeded");
        let equal_ts = overlay_parts(
            &succeeded_task,
            &base_card,
            &json!({"s1": {"runState": "succeeded", "runStateAt": 1000}}),
            2000.0,
            &Value::Null,
            &Value::Null,
        );
        assert_eq!(equal_ts["runState"], json!("succeeded"));
        assert_eq!(
            equal_ts["attention"],
            json!({"kind": "error", "at": 1000.0})
        );

        // Missing attention.at defaults to 0.0 and is cleared by any finite positive runStateAt.
        let mut no_at_card = base_card.clone();
        no_at_card["attention"] = json!({"kind": "error"});
        let cleared_no_at = overlay_parts(
            &succeeded_task,
            &no_at_card,
            &json!({"s1": {"runState": "succeeded", "runStateAt": 10}}),
            2000.0,
            &Value::Null,
            &Value::Null,
        );
        assert_eq!(cleared_no_at["attention"], Value::Null);

        // Non-error attention (e.g. completed) is NOT cleared even when runStateAt is newer.
        let mut completed_card = base_card.clone();
        completed_card["attention"] = json!({"kind": "completed", "at": 1000.0});
        let kept = overlay_parts(
            &task,
            &completed_card,
            &json!({"s1": {"runState": "succeeded", "runStateAt": 1500}}),
            2000.0,
            &Value::Null,
            &Value::Null,
        );
        assert_eq!(kept["runState"], json!("succeeded"));
        assert_eq!(
            kept["attention"],
            json!({"kind": "completed", "at": 1000.0})
        );
    }

    #[test]
    fn executor_session_prefers_worker_session_over_commander_chat_session() {
        let routed = json!({
            "id": "t-routed",
            "chatSessionId": "commander",
            "routing": {
                "mode": "commander",
                "targetSessionId": "worker-1",
                "workerSessionId": "worker-1"
            },
            "runState": "error",
            "runStateAt": 1000
        });
        assert_eq!(executor_session(&routed), "worker-1");
        assert_eq!(
            run_state(
                &routed,
                &json!({
                    "commander": {"runState": "error", "runStateAt": 2000},
                    "worker-1": {"runState": "waiting", "runStateAt": 1500}
                }),
                3000.0
            ),
            json!("waiting")
        );
    }

    #[test]
    fn newer_error_fact_overrides_stale_non_error_board_run_state() {
        let running_task = json!({
            "id": "t-stale-run",
            "chatSessionId": "s1",
            "runState": "running",
            "runStateAt": 1000
        });
        assert_eq!(
            run_state(
                &running_task,
                &json!({"s1": {"runState": "error", "runStateAt": 1500}}),
                1005.0
            ),
            json!("error")
        );
        // Older error fact does not override a newer running turn.
        assert_eq!(
            run_state(
                &running_task,
                &json!({"s1": {"runState": "error", "runStateAt": 900}}),
                1005.0
            ),
            json!("running")
        );
        // Missing board runState inherits executor error even without runStateAt.
        let unstamped = json!({
            "id": "t-empty",
            "chatSessionId": "s1"
        });
        assert_eq!(
            run_state(&unstamped, &json!({"s1": {"runState": "error"}}), 2000.0),
            json!("error")
        );
    }

    #[test]
    fn base_prefers_persisted_last_message_at_and_falls_back_cleanly() {
        let task = json!({
            "id": "tsk_1",
            "title": "Test",
            "status": "active",
            "chatSessionId": "s1",
            "createdAt": 1000,
            "updatedAt": 1200,
            "refs": [{"sessionId": "s1", "ts": 1500}]
        });
        let with_persisted = base(&json!({
            "task": task,
            "record": {},
            "dirId": "d1",
            "lastMessageAt": 2500
        }));
        assert_eq!(with_persisted["card"]["lastMessageAt"], json!(2500.0));

        // Persisted transcript timestamp also overrides stale/polluted refs[].ts.
        let overrides_polluted = base(&json!({
            "task": task,
            "record": {},
            "dirId": "d1",
            "lastMessageAt": 1400
        }));
        assert_eq!(overrides_polluted["card"]["lastMessageAt"], json!(1400.0));

        // Without persisted messages, fall back to refs[].ts -> createdAt -> updatedAt.
        let fallback_ref = base(&json!({
            "task": task,
            "record": {},
            "dirId": "d1"
        }));
        assert_eq!(fallback_ref["card"]["lastMessageAt"], json!(1500.0));
    }

    #[test]
    fn overlay_parts_projects_worktree_changes_for_active_and_hibernated_merges() {
        let task = json!({"id": "t1", "chatSessionId": "s1", "status": "active"});
        let base_card =
            base(&json!({"task": task, "record": {}, "workspace": null, "lease": null}))["card"]
                .clone();

        let ahead_card = overlay_parts(
            &task,
            &base_card,
            &json!({}),
            1000.0,
            &json!({"dirty": false, "ahead": 1, "behind": 4, "mergeReady": true}),
            &Value::Null,
        );
        assert_eq!(
            ahead_card["worktreeChanges"],
            json!({"dirty": false, "ahead": 1.0})
        );

        let dirty_and_ahead = overlay_parts(
            &task,
            &base_card,
            &json!({}),
            1000.0,
            &json!({"dirty": true, "ahead": 2}),
            &Value::Null,
        );
        assert_eq!(
            dirty_and_ahead["worktreeChanges"],
            json!({"dirty": true, "ahead": 2.0})
        );

        let loading = overlay_parts(
            &task,
            &base_card,
            &json!({}),
            1000.0,
            &json!({"reason": "loading", "dirty": false, "ahead": 0}),
            &Value::Null,
        );
        assert_eq!(loading["worktreeChanges"], Value::Null);

        let missing = overlay_parts(
            &task,
            &base_card,
            &json!({}),
            1000.0,
            &json!({"worktreeMissing": true, "dirty": false, "ahead": 2}),
            &Value::Null,
        );
        assert_eq!(missing["worktreeChanges"], Value::Null);

        let hibernated = overlay_parts(
            &task,
            &base_card,
            &json!({}),
            1000.0,
            &json!({"worktreeMissing": true, "reason": "hibernated", "dirty": false, "ahead": 2}),
            &Value::Null,
        );
        assert_eq!(
            hibernated["worktreeChanges"],
            json!({"dirty": false, "ahead": 2.0})
        );
    }
}
