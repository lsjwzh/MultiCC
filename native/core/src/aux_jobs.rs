//! The standalone service's durable Aux queue. A claim commits before any
//! network I/O. An interrupted upstream request has an unknown outcome and is
//! never sent twice. Its caller can retrieve the terminal result by task ID.
use crate::{api_error_policy, chat_history_file, js};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{collections::VecDeque, path::Path};

type Result<T> = std::result::Result<T, String>;
pub const PAYLOAD_CONFLICT: &str = "task ID already used for another payload";
fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
fn invalid(e: impl std::fmt::Display) -> String {
    e.to_string()
}
fn decode(s: String) -> Result<Value> {
    serde_json::from_str(&s).map_err(invalid)
}
fn initial_health() -> Value {
    json!({"consecutiveFails":0,"unhealthy":false,"retryable":true,"category":null,
           "action":null,"retryAt":null,"lastFailAt":null,"lastFailMsg":"","sinceAt":null})
}
pub struct Queue {
    db: Connection,
    pool: i64,
}
impl Queue {
    pub fn open(root: &Path) -> Result<Self> {
        let path = root.join("aux-jobs.sqlite");
        let mut opts = std::fs::OpenOptions::new();
        opts.create(true).write(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        opts.open(&path).map_err(invalid)?;
        let db = Connection::open(path).map_err(invalid)?;
        db.busy_timeout(std::time::Duration::from_millis(5000))
            .map_err(invalid)?;
        db.set_prepared_statement_cache_capacity(64);
        db.execute_batch(
            "PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA temp_store = MEMORY;
            CREATE TABLE IF NOT EXISTS jobs(
            seq INTEGER PRIMARY KEY, id TEXT UNIQUE NOT NULL, payload TEXT NOT NULL,
            lane TEXT NOT NULL, serial_key TEXT NOT NULL, interactive INTEGER NOT NULL,
            state TEXT NOT NULL, ts INTEGER NOT NULL, started INTEGER, ended INTEGER,
            cancelled INTEGER NOT NULL DEFAULT 0, ok INTEGER, answer TEXT, transport TEXT);
            CREATE INDEX IF NOT EXISTS aux_state ON jobs(state,interactive DESC,seq);
            CREATE INDEX IF NOT EXISTS aux_history ON jobs(ended,seq);
            CREATE INDEX IF NOT EXISTS aux_done_ok_ended ON jobs(state,ok,ended);
            CREATE INDEX IF NOT EXISTS aux_serial_done ON jobs(state,serial_key,ended DESC,seq DESC);
            CREATE TABLE IF NOT EXISTS stats(id INTEGER PRIMARY KEY,health TEXT NOT NULL);",
        )
        .map_err(invalid)?;
        db.execute(
            "INSERT OR IGNORE INTO stats VALUES(1,?)",
            [initial_health().to_string()],
        )
        .map_err(invalid)?;
        db.execute("UPDATE jobs SET state='done',ended=?,ok=0,answer=CASE WHEN cancelled=1 THEN 'cancelled' ELSE 'Aux request interrupted by service restart' END WHERE state='running'",[now()]).map_err(invalid)?;
        let pool = std::env::var("MULTICC_AUX_CONCURRENCY")
            .or_else(|_| std::env::var("AUX_CONCURRENCY"))
            .ok()
            .and_then(|s| crate::session_git::parse_int10(&s))
            .unwrap_or(5)
            .clamp(1, 16);
        Ok(Self {
            db,
            pool: pool as i64,
        })
    }
    pub fn queue_depth(&self) -> Result<i64> {
        self.db
            .query_row("SELECT count(*) FROM jobs WHERE state='queued'", [], |r| {
                r.get(0)
            })
            .map_err(invalid)
    }
    pub fn contains(&self, id: &str) -> Result<bool> {
        self.db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM jobs WHERE id=?)",
                [id],
                |row| row.get(0),
            )
            .map_err(invalid)
    }
    pub fn enqueue(&self, id: &str, job: &Value, interactive: bool) -> Result<bool> {
        let lane = if matches!(
            job["type"].as_str(),
            Some("memory_distill" | "memory_review")
        ) {
            "serial"
        } else {
            "pool"
        };
        let meta = &job["meta"];
        let key = ["sessionName", "sid", "sessionId"]
            .into_iter()
            .find_map(|k| meta[k].as_str().filter(|s| !s.is_empty()))
            .unwrap_or("");
        let inserted = self
            .db
            .execute(
                "INSERT INTO jobs(id,payload,lane,serial_key,interactive,state,ts)
            VALUES(?,?,?,?,?,'queued',?) ON CONFLICT(id) DO NOTHING",
                params![id, job.to_string(), lane, key, interactive, now()],
            )
            .map_err(invalid)?;
        let original: String = self
            .db
            .query_row("SELECT payload FROM jobs WHERE id=?", [id], |r| r.get(0))
            .map_err(invalid)?;
        if decode(original)? != *job {
            return Err(PAYLOAD_CONFLICT.into());
        }
        Ok(inserted > 0)
    }
    pub fn claim(&mut self) -> Result<Option<(String, Value)>> {
        let tx = self.db.transaction().map_err(invalid)?;
        let next=tx.query_row("SELECT q.id,q.payload FROM jobs q WHERE q.state='queued'
            AND (SELECT count(*) FROM jobs r WHERE r.state='running' AND r.lane=q.lane)
                < CASE WHEN q.lane='serial' THEN 1 ELSE ? END
            AND (q.serial_key='' OR NOT EXISTS (SELECT 1 FROM jobs r WHERE r.serial_key=q.serial_key AND
                (r.state='running' OR (r.state='queued' AND r.seq<q.seq))))
            ORDER BY q.interactive DESC,q.seq LIMIT 1",[self.pool],
            |r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).optional().map_err(invalid)?;
        let Some((id, payload)) = next else {
            return Ok(None);
        };
        let job = decode(payload)?;
        tx.execute(
            "UPDATE jobs SET state='running',started=? WHERE id=?",
            params![now(), id],
        )
        .map_err(invalid)?;
        tx.commit().map_err(invalid)?;
        Ok(Some((id, job)))
    }
    pub fn cancel(&self, id: &str) -> Result<bool> {
        let updated = self
            .db
            .execute(
                "UPDATE jobs SET cancelled=1,ended=?,ok=0,answer='cancelled',state='done'
             WHERE id=? AND state IN ('queued','running')",
                params![now(), id],
            )
            .map_err(invalid)?;
        Ok(updated > 0)
    }
    pub fn finish(
        &mut self,
        id: &str,
        transport: &Value,
        outcome: &std::result::Result<String, String>,
    ) -> Result<bool> {
        let tx = self.db.transaction().map_err(invalid)?;
        let at = now();
        let (ok, msg) = match outcome {
            Ok(s) => (true, s),
            Err(s) => (false, s),
        };
        let cancelled: Option<bool> = tx
            .query_row(
                "SELECT cancelled FROM jobs WHERE id=? AND state='running'",
                [id],
                |r| r.get(0),
            )
            .optional()
            .map_err(invalid)?;
        let Some(cancelled) = cancelled else {
            return Ok(false);
        };
        let mut transport = transport.clone();
        if !cancelled {
            let mut h = decode(
                tx.query_row("SELECT health FROM stats WHERE id=1", [], |r| r.get(0))
                    .map_err(invalid)?,
            )?;
            if ok {
                let mut reset = initial_health();
                reset["lastFailAt"] = h["lastFailAt"].clone();
                reset["lastFailMsg"] = h["lastFailMsg"].clone();
                h = reset;
            } else {
                let provider = if transport["protocol"] == "openai" {
                    "aux-openai"
                } else {
                    "aux-anthropic"
                };
                let raw = js::from_serde(&json!({"message":msg}));
                let ctx = js::from_serde(
                    &json!({"source":"aux_http","provider":provider,"phase":"before_first_token","partialOutput":false,"sideEffects":false,"idempotencyKey":format!("aux:{id}")}),
                );
                let d = api_error_policy::decide(
                    &raw,
                    &ctx,
                    &api_error_policy::NormalizeDeps {
                        source: "aux_http".into(),
                        provider: provider.into(),
                        upstream: js::JsValue::Null,
                        failure: js::JsValue::Null,
                        rejection: js::JsValue::Null,
                        now: at as f64,
                        known: false,
                    },
                    &|_| f64::NAN,
                    &mut || 0.0,
                );
                let d = js::to_serde(&d);
                let mut e = d["error"].clone();
                e["action"] = d["action"].clone();
                transport["apiError"] = json!({"category":e["category"],"code":e["code"],"httpStatus":e["httpStatus"],"provider":e["provider"],"retryable":e["retryable"],"retryAfterMs":e["retryAfterMs"],"action":e["action"]});
                let fails = h["consecutiveFails"].as_i64().unwrap_or(0) + 1;
                h["consecutiveFails"] = fails.into();
                h["category"] = e["category"].clone();
                h["action"] = e["action"].clone();
                h["retryAt"] = d["retryAt"].clone();
                h["retryable"] = (e["action"] == "retry"
                    || (e["action"] == "wait_reset" && !d["retryAt"].is_null()))
                .into();
                h["lastFailAt"] = at.into();
                h["lastFailMsg"] = msg.chars().take(200).collect::<String>().into();
                if (e["action"] != "retry" || fails >= 3) && h["unhealthy"] != true {
                    h["unhealthy"] = true.into();
                    h["sinceAt"] = at.into();
                }
            }
            tx.execute("UPDATE stats SET health=? WHERE id=1", [h.to_string()])
                .map_err(invalid)?;
        }
        tx.execute(
            "UPDATE jobs SET state='done',ended=?,ok=?,answer=?,transport=? WHERE id=?",
            params![at, ok, msg, transport.to_string(), id],
        )
        .map_err(invalid)?;
        tx.commit().map_err(invalid)?;
        Ok(true)
    }
    pub fn result(&self, id: &str) -> Result<Option<Value>> {
        self.db
            .query_row(
                "SELECT ok,cancelled,answer,transport FROM jobs WHERE id=? AND state='done'",
                [id],
                |r| {
                    let msg: String = r.get(2)?;
                    let transport_raw: Option<String> = r.get(3)?;
                    let mut out = if r.get::<_, bool>(1)? {
                        json!({"ok":false,"error":"cancelled","taskId":id})
                    } else if r.get::<_, bool>(0)? {
                        json!({"ok":true,"result":msg,"taskId":id})
                    } else {
                        json!({"ok":false,"error":msg,"taskId":id})
                    };
                    if let Some(raw) = transport_raw {
                        if let Ok(t) = serde_json::from_str::<Value>(&raw) {
                            if t["agent"].is_object() {
                                out["agent"] = t["agent"].clone();
                            }
                        }
                    }
                    Ok(out)
                },
            )
            .optional()
            .map_err(invalid)
    }
    pub fn status(&self) -> Result<Value> {
        let mut stmt=self.db.prepare("SELECT id,json_extract(payload,'$.type'),lane FROM jobs WHERE state='running' ORDER BY started,seq").map_err(invalid)?;
        let running=stmt.query_map([],|r|Ok(json!({"id":r.get::<_,String>(0)?,"type":r.get::<_,String>(1)?,"lane":r.get::<_,String>(2)?}))).map_err(invalid)?.collect::<rusqlite::Result<Vec<_>>>().map_err(invalid)?;
        let mut lanes = json!({});
        let mut queued = 0;
        for (lane, n) in [("serial", 1), ("pool", self.pool)] {
            let depth: i64 = self
                .db
                .query_row(
                    "SELECT count(*) FROM jobs WHERE state='queued' AND lane=?",
                    [lane],
                    |r| r.get(0),
                )
                .map_err(invalid)?;
            queued += depth;
            lanes[lane] = json!({"concurrency":n,"active":running.iter().filter(|r|r["lane"]==lane).count(),"queueDepth":depth});
        }
        let (processed, last): (i64, Option<i64>) = self
            .db
            .query_row(
                "SELECT count(*),max(ended) FROM jobs WHERE state='done' AND ok=1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(invalid)?;
        let health = decode(
            self.db
                .query_row("SELECT health FROM stats WHERE id=1", [], |r| r.get(0))
                .map_err(invalid)?,
        )?;
        Ok(
            json!({"processing":!running.is_empty(),"queueDepth":queued,"currentTask":running.first(),"active":running.len(),"capacity":self.pool+1,"concurrency":self.pool,"running":running,"lanes":lanes,"totalProcessed":processed,"lastTaskTime":last,"health":health}),
        )
    }
    pub fn session_runs(&self, session: &str) -> Result<Vec<Value>> {
        let mut statement = self
            .db
            .prepare(
                "SELECT id,payload,started,ended,transport,answer,ok,cancelled FROM (
             SELECT * FROM jobs WHERE state='done' AND serial_key=? AND started IS NOT NULL
             ORDER BY ended DESC,seq DESC LIMIT 200) ORDER BY ended,seq",
            )
            .map_err(invalid)?;
        let mut rows = statement.query([session]).map_err(invalid)?;
        let mut runs = Vec::new();
        while let Some(row) = rows.next().map_err(invalid)? {
            let id: String = row.get(0).map_err(invalid)?;
            let job = decode(row.get(1).map_err(invalid)?)?;
            let transport = decode(
                row.get::<_, Option<String>>(4)
                    .map_err(invalid)?
                    .unwrap_or_else(|| "{}".into()),
            )?;
            let started: i64 = row.get(2).map_err(invalid)?;
            let ended: i64 = row.get(3).map_err(invalid)?;
            let answer: String = row.get(5).map_err(invalid)?;
            let ok: bool = row.get(6).map_err(invalid)?;
            let cancelled: bool = row.get(7).map_err(invalid)?;
            let clip = |text: &str| {
                String::from_utf16_lossy(&text.encode_utf16().take(20000).collect::<Vec<_>>())
            };
            let parsed = if ok && job["type"] == "unattended_verdict" {
                crate::unattended::parse_verdict(&answer)
                    .ok()
                    .and_then(|reply| serde_json::from_str::<Value>(&reply).ok())
                    .map(|reply| reply["verdict"].clone())
                    .unwrap_or_default()
            } else if ok && job["type"] == "intent_classify" {
                crate::turn_classify::parse_output(&answer, "D", None)
                    .map(|verdict| verdict.to_json())
                    .unwrap_or(Value::Null)
            } else if ok && job["type"] == "task_tag" {
                crate::task_domain::classification::parse(&json!(answer), false)
            } else {
                Value::Null
            };
            let mut run_dto = json!({
                "runId": id, "at": ended, "kind": job["type"], "sessionId": session,
                "source":job["meta"]["source"], "turnId":job["meta"]["turnId"],
                "taskId":job["meta"]["taskId"], "priorTaskId":job["meta"]["priorTaskId"],
                "anchorMessageId":job["meta"]["anchorMessageId"],
                "observedAnchorMessageId":job["meta"]["observedAnchorMessageId"],
                "model":transport["model"], "latencyMs":ended.saturating_sub(started),
                "systemPrompt":clip(job["systemPrompt"].as_str().unwrap_or_default()),
                "prompt":clip(job["prompt"].as_str().unwrap_or_default()),
                "rawText":if ok {clip(&answer)} else {String::new()}, "parsed":parsed,
                "error":(!ok).then(|| clip(&answer)), "cancelled":cancelled,
                "superseded":false, "supersededReason":null
            });
            if transport["agent"].is_object() {
                run_dto["agent"] = transport["agent"].clone();
            }
            runs.push(run_dto);
        }
        Ok(runs)
    }
    pub fn history(&self, root: &Path, limit: i64) -> Result<Value> {
        let cap = if limit < 0 {
            usize::MAX
        } else {
            limit as usize
        };
        let mut rows = VecDeque::new();
        let mut push = |v: Value| {
            rows.push_back(v);
            if rows.len() > cap {
                rows.pop_front();
            }
        };
        let path = chat_history_file::transcript_path(&root.join("chat_history"), "__aux__");
        chat_history_file::visit_transcript(&path, |row| push(js::to_serde(&row)))
            .map_err(invalid)?;
        let mut stmt=self.db.prepare("SELECT * FROM (SELECT id,payload,started,ended,transport,answer,ok,cancelled,ts,seq FROM jobs WHERE state='done' AND started IS NOT NULL ORDER BY ended DESC,seq DESC LIMIT ?) ORDER BY ended,seq").map_err(invalid)?;
        let mut query = stmt
            .query([if limit < 0 { -1 } else { (limit + 1) / 2 }])
            .map_err(invalid)?;
        while let Some(r) = query.next().map_err(invalid)? {
            let id: String = r.get(0).map_err(invalid)?;
            let job = decode(r.get(1).map_err(invalid)?)?;
            let start: i64 = r.get(2).map_err(invalid)?;
            let end: i64 = r.get(3).map_err(invalid)?;
            let meta = decode(
                r.get::<_, Option<String>>(4)
                    .map_err(invalid)?
                    .unwrap_or_else(|| "{}".into()),
            )?;
            let msg: String = r.get(5).map_err(invalid)?;
            let ok: bool = r.get(6).map_err(invalid)?;
            let ts: i64 = r.get(8).map_err(invalid)?;
            let common = json!({"taskId":id,"protocol":meta["protocol"],"wireApi":meta["wireApi"],"transport":"directHttp"});
            let mut user = common.clone();
            user["role"] = "user".into();
            user["content"] = job["prompt"].clone();
            user["ts"] = ts.into();
            user["taskType"] = job["type"].clone();
            user["meta"] = job["meta"].clone();
            push(user);
            let mut assistant = common;
            assistant["role"] = "assistant".into();
            assistant["ts"] = end.into();
            assistant["durationMs"] = (end - start).into();
            assistant["cancelled"] = r.get::<_, bool>(7).map_err(invalid)?.into();
            assistant["enqueuedAt"] = ts.into();
            assistant["startedAt"] = start.into();
            assistant["queueMs"] = (start - ts).into();
            assistant["content"] = if ok {
                msg
            } else {
                assistant["error"] = true.into();
                format!("[ERROR] {msg}")
            }
            .into();
            if let Some(e) = meta.get("apiError") {
                assistant["apiError"] = e.clone();
            }
            if meta["agent"].is_object() {
                assistant["agent"] = meta["agent"].clone();
            }
            push(assistant);
        }
        if limit < 0 {
            rows.drain(..rows.len().min(limit.unsigned_abs() as usize));
        }
        Ok(json!(rows))
    }

    /// Reclaim space from historical completed jobs in bounded batches:
    /// - Phase A strips heavy `prompt`/`systemPrompt` from done jobs older than
    ///   the newest `keep_full_payload_rows`, preserving `type`, `meta`, and `"[pruned]"`.
    /// - Phase B deletes done jobs older than `max_age_ms` beyond the newest
    ///   `keep_total_rows`.
    ///
    /// Returns `(stripped_payloads, deleted_rows)`.
    pub fn prune_done(
        &mut self,
        keep_full_payload_rows: i64,
        keep_total_rows: i64,
        max_age_ms: i64,
        batch_size: i64,
    ) -> Result<(usize, usize)> {
        let keep_full = keep_full_payload_rows.max(0);
        let keep_total = keep_total_rows.max(keep_full);
        let batch = batch_size.max(1);
        let mut stripped = 0usize;
        let mut deleted = 0usize;

        let full_cutoff: Option<i64> = self
            .db
            .query_row(
                "SELECT seq FROM jobs WHERE state='done' ORDER BY seq DESC LIMIT 1 OFFSET ?",
                [keep_full],
                |r| r.get(0),
            )
            .optional()
            .map_err(invalid)?;

        if let Some(cutoff_seq) = full_cutoff {
            let candidates: Vec<(i64, String)> = {
                let mut stmt = self
                    .db
                    .prepare(
                        "SELECT seq, payload FROM jobs
                         WHERE state='done' AND seq <= ? AND length(payload) > 512
                         ORDER BY seq ASC LIMIT ?",
                    )
                    .map_err(invalid)?;
                let rows = stmt
                    .query_map(params![cutoff_seq, batch], |r| Ok((r.get(0)?, r.get(1)?)))
                    .map_err(invalid)?
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(invalid)?;
                rows
            };
            if !candidates.is_empty() {
                let tx = self.db.transaction().map_err(invalid)?;
                for (seq, raw) in candidates {
                    let Ok(mut job) = serde_json::from_str::<Value>(&raw) else {
                        continue;
                    };
                    let Some(obj) = job.as_object_mut() else {
                        continue;
                    };
                    let had_heavy = obj.contains_key("systemPrompt")
                        || obj
                            .get("prompt")
                            .and_then(Value::as_str)
                            .is_some_and(|s| s != "[pruned]");
                    if !had_heavy {
                        continue;
                    }
                    obj.remove("systemPrompt");
                    obj.insert("prompt".into(), json!("[pruned]"));
                    let compact = job.to_string();
                    tx.execute(
                        "UPDATE jobs SET payload=? WHERE seq=?",
                        params![compact, seq],
                    )
                    .map_err(invalid)?;
                    stripped += 1;
                }
                tx.commit().map_err(invalid)?;
            }
        }

        let total_cutoff: Option<i64> = self
            .db
            .query_row(
                "SELECT seq FROM jobs WHERE state='done' ORDER BY seq DESC LIMIT 1 OFFSET ?",
                [keep_total],
                |r| r.get(0),
            )
            .optional()
            .map_err(invalid)?;

        if let Some(cutoff_seq) = total_cutoff {
            let expire_before = now().saturating_sub(max_age_ms.max(0));
            let tx = self.db.transaction().map_err(invalid)?;
            deleted = tx
                .execute(
                    "DELETE FROM jobs WHERE seq IN (
                        SELECT seq FROM jobs
                        WHERE state='done' AND seq <= ? AND ended IS NOT NULL AND ended < ?
                        ORDER BY seq ASC LIMIT ?
                    )",
                    params![cutoff_seq, expire_before, batch],
                )
                .map_err(invalid)?;
            tx.commit().map_err(invalid)?;
        }

        if stripped > 0 || deleted > 0 {
            let _ = self.db.execute_batch("PRAGMA optimize;");
        }
        Ok((stripped, deleted))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "multicc-aux-jobs-{tag}-{}-{}",
            std::process::id(),
            now()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn queue_depth_indexes_and_prune_done_work() {
        let dir = temp_dir("prune");
        let mut q = Queue::open(&dir).unwrap();
        assert_eq!(q.queue_depth().unwrap(), 0);

        let big_prompt = "x".repeat(800);
        for i in 0..6 {
            let id = format!("job_{i}");
            let job = json!({
                "type": "intent_classify",
                "prompt": big_prompt,
                "systemPrompt": "secret system",
                "meta": {"sessionId": "sess_1", "turnId": format!("t_{i}")}
            });
            assert!(q.enqueue(&id, &job, false).unwrap());
        }
        assert_eq!(q.queue_depth().unwrap(), 6);

        let transport = json!({});
        let outcome = Ok("ok".to_owned());
        while let Some((id, _)) = q.claim().unwrap() {
            assert!(q.finish(&id, &transport, &outcome).unwrap());
        }
        assert_eq!(q.queue_depth().unwrap(), 0);

        // Backdate oldest 2 rows so Phase B can delete them.
        let ancient = now() - 20 * 86_400_000;
        q.db.execute(
            "UPDATE jobs SET ended=? WHERE id IN ('job_0','job_1')",
            [ancient],
        )
        .unwrap();

        let runs = q.session_runs("sess_1").unwrap();
        assert_eq!(runs.len(), 6);

        // Verify covering index is used for status count.
        let plan: String = q
            .db
            .query_row(
                "EXPLAIN QUERY PLAN SELECT count(*),max(ended) FROM jobs WHERE state='done' AND ok=1",
                [],
                |r| r.get(3),
            )
            .unwrap();
        assert!(
            plan.contains("aux_done_ok_ended"),
            "expected aux_done_ok_ended in plan, got: {plan}"
        );

        let (stripped, deleted) = q.prune_done(2, 4, 14 * 86_400_000, 100).unwrap();
        assert_eq!(stripped, 4);
        assert_eq!(deleted, 2);

        // Newest 2 retain full prompt, middle 2 keep metadata with "[pruned]".
        let p_old: String =
            q.db.query_row("SELECT payload FROM jobs WHERE id='job_2'", [], |r| {
                r.get(0)
            })
            .unwrap();
        let v_old: Value = serde_json::from_str(&p_old).unwrap();
        assert_eq!(v_old["prompt"], "[pruned]");
        assert!(v_old.get("systemPrompt").is_none());
        assert_eq!(v_old["meta"]["sessionId"], "sess_1");

        let p_new: String =
            q.db.query_row("SELECT payload FROM jobs WHERE id='job_5'", [], |r| {
                r.get(0)
            })
            .unwrap();
        let v_new: Value = serde_json::from_str(&p_new).unwrap();
        assert_eq!(v_new["prompt"], big_prompt);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
