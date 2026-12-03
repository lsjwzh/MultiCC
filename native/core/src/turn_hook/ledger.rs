//! The terminal owner's persisted projection of ordered hook records.
use crate::{js::JsString, turn_end_evidence, turn_ledger_contract, turn_state};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
};

const STOP_DELAYS_MS: [u64; 4] = [200, 1000, 3000, 10000];
const STALL_MS: u64 = 600_000;
const RECENT_EVENTS: usize = 256;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Hook {
    v: u64,
    pub event_id: String,
    pub session_id: String,
    pub epoch: u64,
    pub cli: String,
    pub event: String,
    pub ts: u64,
    cli_session_id: Option<String>,
    cli_pid: Option<u32>,
    turn_id: Option<String>,
    transcript_path: Option<PathBuf>,
    background_tasks: Option<u64>,
    prompt_head: Option<String>,
    tool_name: Option<String>,
    notification_type: Option<String>,
}

impl Hook {
    pub fn parse(raw: &str, spool_session: &str) -> Option<Self> {
        let value: Self = crate::json_lenient::from_str(raw).ok()?;
        (value.v == 1
            && value.ts > 0
            && value.session_id == spool_session
            && turn_ledger_contract::valid_id(&value.event_id)
            && turn_ledger_contract::HOOK_EVENTS.contains(&value.event.as_str()))
        .then_some(value)
    }
}

#[derive(Deserialize, Serialize)]
struct Stop {
    at: u64,
    attempts: usize,
    transcript_path: Option<PathBuf>,
    background_tasks: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Record {
    #[serde(flatten)]
    view: Value,
    turn_seq: u64,
    transition_seq: u64,
    recent_events: VecDeque<String>,
    stop: Option<Stop>,
}

impl Record {
    pub fn new(session: &str, epoch: u64, cli: &str) -> Self {
        Self {
            view: json!({
                "sessionId":session,"epoch":epoch,"cli":cli,"pendingUserInput":false,
                "backgroundPending":false,"stopPending":false,"needsReview":false
            }),
            turn_seq: 0,
            transition_seq: 0,
            recent_events: VecDeque::new(),
            stop: None,
        }
    }

    pub fn snapshot(&self) -> Value {
        turn_ledger_contract::snapshot(Some(&self.view))
    }

    fn publish(&mut self) {
        self.view["stopPending"] = json!(self.stop.is_some());
        let projected = if self.view["turnId"].is_null() {
            json!({"state":null,"evidence":"no_turn_yet"})
        } else if self.stop.is_some() {
            json!({"state":"P","evidence":"stop_unconfirmed"})
        } else {
            let (state, reason) = turn_ledger_contract::liveness(self.view["ownership"].as_str());
            turn_state::resolve(&json!({
                "liveness":{"state":state,"reason":reason},
                "boundary":self.view["boundary"],
                "pendingUserInput":self.view["pendingUserInput"],
                "backgroundPending":self.view["backgroundPending"]
            }))
        };
        self.view["evidence"] = projected["evidence"].clone();
        if self.view["state"] == projected["state"] {
            return;
        }
        self.view["state"] = projected["state"].clone();
        if let Some(state) = projected["state"].as_str() {
            self.transition_seq = self.transition_seq.saturating_add(1);
            self.view["lastTransitionId"] = json!(format!(
                "{}:{}:{}:{}:{state}",
                self.view["sessionId"].as_str().unwrap_or_default(),
                self.view["epoch"].as_u64().unwrap_or_default(),
                self.view["turnId"].as_str().unwrap_or_default(),
                self.transition_seq
            ));
        }
    }

    fn wait_for_user(&mut self) {
        if !self.view["turnId"].is_null() && self.view["ownership"] != "ended" {
            self.view["ownership"] = json!("yielding");
            self.view["pendingUserInput"] = json!(true);
        }
    }

    pub fn event(&mut self, record: Hook) -> bool {
        if self.recent_events.contains(&record.event_id) {
            return false;
        }
        self.recent_events.push_back(record.event_id);
        if self.recent_events.len() > RECENT_EVENTS {
            self.recent_events.pop_front();
        }
        // Late callbacks may describe an earlier turn. They cannot overwrite
        // activity, PID or native session identity of the replacement turn.
        if matches!(
            record.event.as_str(),
            "PreToolUse"
                | "PermissionRequest"
                | "PostToolUse"
                | "Stop"
                | "StopFailure"
                | "Interrupt"
        ) && record
            .turn_id
            .as_deref()
            .zip(self.view["turnId"].as_str())
            .is_some_and(|(previous, current)| previous != current)
        {
            return true;
        }

        self.view["lastEventAt"] = json!(record.ts);
        self.view["needsReview"] = json!(false);
        if let Some(id) = record
            .cli_session_id
            .filter(|id| turn_ledger_contract::valid_id(id))
        {
            self.view["cliSessionId"] = json!(id);
        }
        if let Some(pid) = record.cli_pid.filter(|pid| *pid > 1) {
            self.view["cliPid"] = json!(pid);
        }
        match record.event.as_str() {
            "SessionStart" => {
                if self.view["ownership"].is_null() || self.view["ownership"] == "ended" {
                    self.view["ownership"] = json!("yielding");
                }
            }
            "UserPromptSubmit" => {
                self.turn_seq = self.turn_seq.saturating_add(1);
                let turn = record
                    .turn_id
                    .filter(|id| !id.is_empty())
                    .unwrap_or_else(|| format!("host-{}-{}", record.epoch, self.turn_seq));
                self.view["turnId"] = json!(turn);
                self.stop = None;
                self.view["ownership"] = json!("running");
                self.view["boundary"] = Value::Null;
                self.view["pendingUserInput"] = json!(false);
                self.view["backgroundPending"] = json!(false);
                if let Some(head) = record.prompt_head.filter(|head| !head.is_empty()) {
                    let head = JsString::from(head.as_str())
                        .truncate_units(120)
                        .to_string_lossy();
                    self.view["promptHead"] = json!(head);
                }
            }
            "PermissionRequest" => self.wait_for_user(),
            "Notification"
                if matches!(
                    record.notification_type.as_deref(),
                    Some("permission_prompt" | "elicitation_dialog")
                ) =>
            {
                self.wait_for_user()
            }
            "PreToolUse"
                if matches!(
                    record.tool_name.as_deref(),
                    Some("AskUserQuestion" | "ExitPlanMode" | "request_user_input")
                ) =>
            {
                self.wait_for_user()
            }
            "PostToolUse"
                if self.stop.is_none()
                    && self.view["pendingUserInput"] == true
                    && self.view["ownership"] == "yielding" =>
            {
                self.view["pendingUserInput"] = json!(false);
                self.view["ownership"] = json!("running");
            }
            "Stop" if !self.view["turnId"].is_null() => {
                self.stop = Some(Stop {
                    at: record.ts,
                    attempts: 0,
                    transcript_path: record.transcript_path,
                    background_tasks: record.background_tasks.unwrap_or_default(),
                });
                self.view["pendingUserInput"] = json!(false);
                if self.view["ownership"] != "ended" {
                    self.view["ownership"] = json!("running");
                }
            }
            "StopFailure" | "Interrupt" => {
                self.stop = None;
                self.view["boundary"] = json!(if record.event == "StopFailure" {
                    "api-error"
                } else {
                    "interrupted"
                });
                self.view["ownership"] = json!("yielding");
                self.view["pendingUserInput"] = json!(false);
            }
            "SessionEnd" => self.end(),
            _ => {}
        }
        self.publish();
        true
    }

    pub fn end(&mut self) {
        if self.stop.is_none() {
            if self.view["ownership"] == "running" {
                self.view["boundary"] = json!("unknown-interruption");
            }
            self.view["pendingUserInput"] = json!(false);
        }
        self.view["ownership"] = json!("ended");
        self.publish();
    }

    pub fn tick(&mut self, now: u64, cli_home: Option<&Path>) -> bool {
        let Some(stop) = self.stop.as_mut() else {
            let stalled = self.view["state"] == "P"
                && self.view["needsReview"] != true
                && self.view["lastEventAt"]
                    .as_u64()
                    .is_some_and(|at| now.saturating_sub(at) > STALL_MS);
            if stalled {
                self.view["needsReview"] = json!(true);
            }
            return stalled;
        };
        let Some(delay) = STOP_DELAYS_MS.get(stop.attempts) else {
            return false;
        };
        let next_at = stop.at.saturating_add(*delay);
        if now < next_at && !(self.view["ownership"] == "ended" && stop.attempts == 0) {
            return false;
        }
        let cli = self.view["cli"].as_str().unwrap_or_default();
        let turn = self.view["turnId"].as_str().map(JsString::from);
        let verified = cli_home
            .zip(stop.transcript_path.as_deref())
            .and_then(|(home, path)| transcript_path(cli, home, path));
        let verdict = verified.as_deref().map_or("pending", |path| {
            turn_end_evidence::confirm(cli, turn.as_ref(), path)
        });
        let ended = self.view["ownership"] == "ended";
        match verdict {
            "confirmed" => {
                self.view["boundary"] = json!("completed");
                self.view["backgroundPending"] = json!(stop.background_tasks > 0);
            }
            "interrupted" => self.view["boundary"] = json!("interrupted"),
            "continued" => {}
            _ => {
                stop.attempts += 1;
                return true;
            }
        }
        self.stop = None;
        if !ended {
            self.view["ownership"] = json!(if verdict == "continued" {
                "running"
            } else {
                "yielding"
            });
        }
        self.publish();
        true
    }
}

fn transcript_path(cli: &str, home: &Path, path: &Path) -> Option<PathBuf> {
    let directories: &[&str] = match cli {
        "claude" => &["projects"],
        "codex" => &["sessions", "archived_sessions"],
        _ => return None,
    };
    let path = path.canonicalize().ok()?;
    (path.extension().is_some_and(|ext| ext == "jsonl")
        && directories
            .iter()
            .any(|dir| path.starts_with(home.join(dir))))
    .then_some(path)
}
