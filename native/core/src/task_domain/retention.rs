use super::host::{Facts, Host};
use super::*;

const INACTIVITY_MS: f64 = 30.0 * 24.0 * 60.0 * 60.0 * 1000.0;

fn inactive_since(facts: &Value, observation: &Value) -> Option<f64> {
    let started = num(&observation["startedAt"]);
    let now = num(&observation["now"]);
    let activity = &facts["retentionActivity"];
    if activity["hasInboundReference"] == true {
        return None;
    }
    let last = [
        started,
        num(&facts["lastInteraction"]),
        num(&facts["completedAt"]),
        num(&activity["visitedAt"]),
        num(&activity["referencedAt"]),
    ]
    .into_iter()
    .fold(0., f64::max);
    (started > 0. && now - last > INACTIVITY_MS).then_some(last)
}

pub fn interaction(t: &Value, record: &Value) -> f64 {
    let refs = array(&t["refs"])
        .into_iter()
        .filter(|r| {
            r["sessionId"] == record["id"]
                && (truth(&r["userMsgId"]) || truth(&r["assistantMsgId"]))
        })
        .collect::<Vec<_>>();
    if refs.is_empty() {
        return 0.0;
    }
    let latest = refs
        .iter()
        .map(|r| num(&r["timestamp"]))
        .fold(0.0, f64::max);
    if latest > 0.0 {
        latest
    } else {
        num(&record["lastWorkTimestamp"])
    }
}
pub fn apply(b: &Value, v: &Value, host: Host) -> Value {
    let mut out = vec![];
    for s in array(&v["shellTasks"]) {
        let t = &b["tasks"][text(&s["id"])];
        let f = &v["facts"][text(&s["id"])];
        if s["dirId"] != v["dirId"]
            || !truth(&s["ready"])
            || array(&v["excludedIds"]).contains(&s["id"])
        {
            continue;
        }
        if t.is_null()
            || f["dirId"] != v["dirId"]
            || truth(&t["deleting"])
            || truth(&t["mergedIntoTaskId"])
            || !(t["status"] == "done"
                || (t["status"] == "archived" && t["archivedFromStatus"] == "done"))
        {
            continue;
        }
        let lineage = array(&f["lineage"]);
        if lineage.len() != 1 || lineage.iter().any(|id| array(&v["pinnedIds"]).contains(id)) {
            continue;
        }
        let r = &f["record"];
        if r.is_null()
            || r["taskBoundTaskId"] != t["id"]
            || r["dirId"] != v["dirId"]
            || truth(&r["workspaceOwnerSessionId"])
        {
            continue;
        }
        if !truth(&f["runState"])
            || ["queued", "running", "waiting", "background"].contains(&text(&f["runState"]))
            || f["busy"] == true
        {
            continue;
        }
        let at = if v["observation"].is_object() {
            let Some(at) = inactive_since(f, &v["observation"]) else {
                continue;
            };
            at
        } else {
            num(&f["lastInteraction"])
        };
        if at > 0.0 {
            out.push(json!({"id":t["id"],"sessionId":r["id"],"at":at}));
        }
    }
    sort_entries(&mut out, host);
    json!(out)
}

/// The one ordering rule for retention candidates: ascending interaction time,
/// ties broken by the host's `localeCompare` order. Shared with
/// [`crate::task_routes::retention_preview`], which re-sorts the host's
/// already-ordered preview rows with the same comparator.
pub fn sort_entries(entries: &mut [Value], host: Host) {
    entries.sort_by(|a, b| {
        num(&a["at"])
            .total_cmp(&num(&b["at"]))
            .then_with(|| host.compare(&a["id"], &b["id"]))
    });
}
pub fn run(v: &Value) -> Value {
    let facts = Facts::of(v);
    apply(&v["board"], v, facts.host())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observation_and_the_latest_use_each_extend_retention() {
        let start = 100_000.;
        let at = |elapsed| json!({"startedAt":start,"now":start + elapsed});
        let mut facts = json!({"completedAt":1});
        assert_eq!(inactive_since(&facts, &at(INACTIVITY_MS)), None);
        assert_eq!(inactive_since(&facts, &at(INACTIVITY_MS + 1.)), Some(start));
        for field in ["visitedAt", "referencedAt"] {
            facts["retentionActivity"] = json!({(field):start + 10.});
            assert_eq!(inactive_since(&facts, &at(INACTIVITY_MS + 1.)), None);
            assert_eq!(
                inactive_since(&facts, &at(INACTIVITY_MS + 11.)),
                Some(start + 10.)
            );
        }
        facts["completedAt"] = json!(start + 100.);
        assert_eq!(inactive_since(&facts, &at(INACTIVITY_MS + 11.)), None);
        assert_eq!(
            inactive_since(&facts, &json!({"now":start + INACTIVITY_MS * 2.})),
            None
        );
    }
}
