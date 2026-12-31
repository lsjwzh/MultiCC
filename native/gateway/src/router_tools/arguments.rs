use axum::http::StatusCode;
use multicc_core::js::{js_trim, serde::js_string};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::time::Duration;

use super::{Error, Turn};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DispatchMode {
    OneWay,
    Async,
    Sync,
}

impl DispatchMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OneWay => "none",
            Self::Async => "async",
            Self::Sync => "sync",
        }
    }
}

pub enum Target {
    Existing(String),
    /// Canonical creation input, including `dirId` when supplied. Resolve the
    /// directory and execution session from the trusted owner or paired peer.
    NewTask(Value),
}

pub struct Dispatch {
    pub mode: DispatchMode,
    pub timeout: Option<Duration>,
    pub target: Target,
    pub machine_id: Option<String>,
    pub allow_terminal: bool,
    pub message: String,
    pub retry_key: Option<String>,
}

impl Dispatch {
    pub fn tool(&self) -> &'static str {
        if self.mode == DispatchMode::OneWay {
            "route_task"
        } else {
            "dispatch_master"
        }
    }

    /// `target_key` is the canonical existing target or the canonical creation
    /// input (excluding dirId/clientMsgId for a local creation). The peer owner
    /// uses `machine:target` or `machine:new_task:dirId:title` as before.
    pub fn identity(&self, turn: &Turn, target_key: &str) -> String {
        if let Some(key) = &self.retry_key {
            return format!("router:{}:{key}", self.tool());
        }
        format!(
            "router:{}",
            stable(&[
                self.tool(),
                &turn.session_id,
                &turn.turn_id,
                target_key,
                &self.message
            ])
        )
    }

    pub fn creation_client_id(&self, turn: &Turn, identity: &str) -> String {
        format!(
            "router_{}",
            stable(&[&turn.session_id, self.tool(), identity])
        )
    }

    pub fn local_receipt_id(&self, turn: &Turn, target: &str, identity: &str) -> Option<String> {
        (self.mode == DispatchMode::Async).then(|| {
            format!(
                "op_{}",
                stable(&[
                    "dispatch-slave",
                    self.tool(),
                    &turn.session_id,
                    target,
                    identity
                ])
            )
        })
    }

    pub fn peer_operation_id(
        &self,
        turn: &Turn,
        machine: &str,
        target_key: &str,
        identity: &str,
    ) -> String {
        format!(
            "op_{}",
            stable(&[
                "dispatch-remote",
                self.tool(),
                &turn.session_id,
                machine,
                target_key,
                identity
            ])
        )
    }

    pub fn local_message(&self, turn: &Turn, label: &str, operation_id: Option<&str>) -> String {
        let verb = if self.mode == DispatchMode::OneWay {
            "Dispatched"
        } else {
            "Dispatched (two-way)"
        };
        let mut message = format!(
            "[{verb} by: {label} · {}]\n\n{}",
            turn.session_id, self.message
        );
        match self.mode {
            DispatchMode::Async => {
                if let Some(id) = operation_id {
                    message.push_str(&include_str!("../../../core/src/assets/receipt.txt")
                        .trim_end_matches('\n').replace("{operationId}", id));
                }
            }
            DispatchMode::Sync => message.push_str(concat!(
                "\n---\n[Sync relay] The host is streaming the reasoning/thinking this turn emits explicitly, ",
                "plus safe dialogue progress, straight back to the dispatcher.\n",
                "Just complete the task normally and give your final answer; no receipt tool call is needed."
            )),
            DispatchMode::OneWay => {}
        }
        message
    }
}

pub struct Receipt {
    pub operation_id: String,
    pub result: String,
    pub failed: bool,
}

pub enum ReceiptAction {
    Duplicate(Value),
    Settle {
        payload: Value,
        correct_missing_receipt: bool,
    },
}

impl Receipt {
    /// Evaluate against the current operation inside the durable owner, under
    /// the same fence that applies settlement and produces the result outbox.
    pub fn authorize(&self, turn: &Turn, operation: &Value) -> Result<ReceiptAction, Error> {
        if operation["kind"] != "dispatch" || operation["id"] != self.operation_id.as_str() {
            return Err(Error::new(
                StatusCode::NOT_FOUND,
                "operation_not_found",
                "dispatch operation not found",
            ));
        }
        if operation["spec"]["chatId"] != turn.session_id.as_str() {
            return Err(Error::new(
                StatusCode::FORBIDDEN,
                "dispatch_not_addressed_to_caller",
                "this dispatch was sent to another session",
            ));
        }
        if !matches!(
            operation["spec"]["resultMode"].as_str(),
            Some("async" | "tool")
        ) {
            return Err(Error::new(
                StatusCode::CONFLICT,
                "invalid_result_mode",
                "dispatch_slave is only accepted for an async dispatch",
            ));
        }
        let terminal = operation["status"]
            .as_str()
            .is_some_and(multicc_core::orchestration_store::is_terminal_task_status);
        let correctable = operation["result"]["source"]
            .as_str()
            .is_some_and(multicc_core::orchestration_store::is_correctable_failure_source);
        if terminal && !correctable {
            return Ok(ReceiptAction::Duplicate(json!({
                "ok": operation["status"] == "completed", "accepted": true, "duplicate": true,
                "status": operation["status"], "operation_id": self.operation_id,
            })));
        }
        let mut payload = json!({
            "status": if self.failed { "failed" } else { "completed" },
            "sessionName": turn.session_id, "text": self.result, "source": "dispatch_slave",
        });
        if self.failed {
            payload["error"] = json!(self.result);
        }
        Ok(ReceiptAction::Settle {
            payload,
            correct_missing_receipt: terminal,
        })
    }
}

/// Scope status lookups before returning any operation information to the caller.
pub fn dispatch_owned_by(turn: &Turn, operation: &Value) -> bool {
    operation["kind"] == "dispatch" && operation["ownerSessionId"] == turn.session_id.as_str()
}

pub enum Call {
    /// Admit durably before any sync observation. NewTask uses the canonical
    /// task-shell owner, existing targets use the current execution mapping.
    Dispatch(Dispatch),
    /// Scope both single lookups and lists to dispatch.ownerSessionId.
    DispatchStatus {
        operation_id: Option<String>,
        target_session_id: Option<String>,
        active_only: bool,
        limit: u32,
    },
    /// Only ownerSessionId can cancel. The owner fences both FIFO removal and
    /// live-turn interruption against current assignment.
    DispatchCancel {
        operation_id: String,
        reason: String,
        cancel_running: bool,
    },
    /// Only spec.chatId can settle an async/tool operation. Permit one late
    /// correction of a server-guessed failure (`CORRECTABLE_FAILURE_SOURCES`);
    /// normal duplicates are no-ops.
    DispatchReceipt(Receipt),
    ListMachines {
        machine_id: Option<String>,
    },
    /// Use session_id and current request/receipt to resolve task-shell scope.
    TaskContext(Value),
    /// Both public and compatibility names reach the same owner method.
    Question(Value),
    DesktopInspect(Value),
    DesktopSnap(Value),
    DesktopAct(Value),
    SecretInput(Value),
    ListSecrets,
    RunWithSecrets(Value),
    HttpWithSecret(Value),
    GenerateImage(Value),
    /// Register with the durable wait owner; async results wake the session.
    RegisterWait(WaitRegistration),
    /// Reads and cancellation must verify source == router-mcp and sessionId.
    ExternalWait {
        wait_id: String,
        cancel: bool,
    },
    /// Scope to the owner and use the exact version when acknowledging.
    DetachedResult {
        operation_id: String,
        acknowledge_version: Option<String>,
    },
}

pub struct WaitRegistration {
    pub callback: bool,
    pub seconds: f64,
    pub reason: String,
    pub retry_key: Option<String>,
}

impl WaitRegistration {
    pub fn registration(&self, turn: &Turn) -> Value {
        let mode = if self.callback { "callback" } else { "delay" };
        let value = multicc_core::js::format_f64(self.seconds);
        let (timeout, delay) = if self.callback {
            (value.as_str(), "")
        } else {
            ("", value.as_str())
        };
        let fingerprint = stable(&[mode, &self.reason, timeout, delay]);
        let suffix = match &self.retry_key {
            Some(key) => stable(&["external-wait", &turn.session_id, key]),
            None => stable(&[
                "external-wait",
                &turn.session_id,
                &turn.turn_id,
                mode,
                &fingerprint,
            ]),
        };
        let mut request = json!({
            "id": format!("wait-router-{suffix}"), "session": turn.session_id, "mode": mode,
            "reason": self.reason, "registrationFingerprint": fingerprint, "source": "router-mcp",
        });
        let timing = if self.callback {
            "timeoutSec"
        } else {
            "delaySec"
        };
        request[timing] = json!(self.seconds);
        if !turn.task_id.is_empty() {
            request["taskId"] = json!(turn.task_id);
        }
        if !turn.origin_dispatch_id.is_empty() {
            request["originDispatchId"] = json!(turn.origin_dispatch_id);
        }
        request
    }
}

impl Call {
    pub(super) fn streaming(&self) -> bool {
        matches!(self, Self::Dispatch(dispatch) if dispatch.mode == DispatchMode::Sync)
    }
}

pub(super) fn invalid(message: impl Into<String>) -> Error {
    Error::new(StatusCode::BAD_REQUEST, "invalid_arguments", message)
}

pub fn stable(parts: &[&str]) -> String {
    let digest = Sha256::digest(parts.join("\0").as_bytes());
    format!("{digest:x}")[..24].to_owned()
}

fn stripped(value: &Value) -> String {
    if value.is_null() {
        return String::new();
    }
    js_trim(&js_string(value)).to_owned()
}

fn field_id(value: &Value, field: &str) -> Result<String, Error> {
    let value = stripped(value);
    if value.is_empty()
        || value.len() > 256
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
    {
        return Err(invalid(format!("{field} is invalid")));
    }
    Ok(value)
}

fn optional_id(value: &Value, field: &str) -> Result<Option<String>, Error> {
    (!value.is_null())
        .then(|| field_id(value, field))
        .transpose()
}

fn retry_key(value: &Value) -> Result<Option<String>, Error> {
    (!stripped(value).is_empty())
        .then(|| field_id(value, "idempotency_key"))
        .transpose()
}

fn clean(value: &Value, field: &str, max: usize) -> Result<String, Error> {
    let value = stripped(value);
    if value.is_empty() {
        return Err(invalid(format!("{field} is required")));
    }
    if value.encode_utf16().count() > max {
        return Err(Error::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "payload_too_large",
            format!("{field} exceeds {max} characters"),
        ));
    }
    Ok(value)
}

fn number(value: &Value) -> f64 {
    multicc_core::js::serde::js_to_number(value)
}

fn hex_exact(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn dispatch(tool: &str, args: &Value) -> Result<Call, Error> {
    let mode = if tool == "route_task" {
        DispatchMode::OneWay
    } else {
        match args["mode"].as_str() {
            Some("async") => DispatchMode::Async,
            Some("sync") => DispatchMode::Sync,
            _ => return Err(invalid("mode must be sync or async")),
        }
    };
    let timeout = match (mode, &args["timeout_seconds"]) {
        (DispatchMode::Sync, Value::Null) => Some(Duration::from_secs(3600)),
        (DispatchMode::Sync, supplied) => {
            let seconds = number(supplied);
            if !seconds.is_finite() || seconds <= 0.0 {
                return Err(invalid("timeout_seconds must be positive"));
            }
            Some(Duration::from_millis(
                (seconds * 1000.0).round().clamp(1000.0, 21_600_000.0) as u64,
            ))
        }
        (DispatchMode::Async, supplied) if !supplied.is_null() => {
            return Err(invalid("timeout_seconds is only valid when mode is sync"))
        }
        _ => None,
    };
    let machine_id = optional_id(&args["machine_id"], "machine_id")?;
    let allow_terminal = args["allow_terminal"] == true;
    let message = clean(&args["message"], "message", 256 * 1024)?;
    let target = match (&args["target_session_id"], &args["new_task"]) {
        (target, Value::Null) if !target.is_null() => {
            Target::Existing(field_id(target, "target_session_id")?)
        }
        (Value::Null, Value::Object(task)) if !allow_terminal => {
            let mut create =
                json!({"title": clean(&args["new_task"]["title"], "new_task.title", 120)?});
            for key in task.keys() {
                if ![
                    "title",
                    "dir_id",
                    "cli",
                    "model",
                    "provider",
                    "provider_selection",
                    "effort",
                    "assignee_employee_id",
                ]
                .contains(&key.as_str())
                {
                    return Err(invalid(format!("{key} is not accepted by this tool")));
                }
            }
            if let Some(dir) = optional_id(&args["new_task"]["dir_id"], "new_task.dir_id")? {
                if machine_id.is_none() {
                    return Err(invalid("dir_id is not accepted by this tool"));
                }
                create["dirId"] = json!(dir);
            }
            // Keep the legacy serialization order in the implicit retry hash.
            for key in ["cli", "model", "provider", "effort"] {
                let value = &args["new_task"][key];
                if !value.is_null() {
                    create[key] = json!(clean(value, &format!("new_task.{key}"), 256)?);
                }
            }
            // Appended after the legacy keys so existing retry hashes are
            // unchanged for callers that never pass a routing policy.
            let selection = &args["new_task"]["provider_selection"];
            if !selection.is_null() {
                if !args["new_task"]["provider"].is_null() {
                    return Err(invalid(
                        "new_task.provider_selection and new_task.provider are exclusive",
                    ));
                }
                create["providerSelection"] =
                    json!(clean(selection, "new_task.provider_selection", 256)?);
            }
            if let Some(id) = optional_id(
                &args["new_task"]["assignee_employee_id"],
                "new_task.assignee_employee_id",
            )? {
                create["assigneeEmployeeId"] = json!(id);
            }
            Target::NewTask(create)
        }
        (Value::Null, Value::Null) => {
            return Err(invalid(
                "Provide exactly one of target_session_id or new_task",
            ))
        }
        (Value::Null, _) => return Err(invalid("new_task must be a chat task configuration")),
        _ => {
            return Err(invalid(
                "Provide exactly one of target_session_id or new_task",
            ))
        }
    };
    Ok(Call::Dispatch(Dispatch {
        mode,
        timeout,
        target,
        machine_id,
        allow_terminal,
        message,
        retry_key: retry_key(&args["idempotency_key"])?,
    }))
}

fn external_wait(args: &Value) -> Result<Call, Error> {
    let (callback, field, unused, minimum, default) = match args["mode"].as_str() {
        Some("callback") => (true, "timeout_seconds", "delay_seconds", 10.0, Some(1800.0)),
        Some("delay") => (false, "delay_seconds", "timeout_seconds", 1.0, None),
        _ => return Err(invalid("mode must be callback or delay")),
    };
    let reason = clean(&args["reason"], "reason", 4096)?;
    if !args[unused].is_null() {
        return Err(invalid(format!(
            "{unused} is valid only for {} mode",
            if callback { "delay" } else { "callback" }
        )));
    }
    let value = &args[field];
    let seconds = if value.is_null() || value == "" {
        default.ok_or_else(|| invalid(format!("{field} is required")))?
    } else {
        number(value)
    };
    if !(minimum..=604_800.0).contains(&seconds) {
        return Err(invalid(format!(
            "{field} must be between {minimum} and 604800"
        )));
    }
    Ok(Call::RegisterWait(WaitRegistration {
        callback,
        seconds,
        reason,
        retry_key: retry_key(&args["idempotency_key"])?,
    }))
}

fn task_context(args: Value) -> Result<Call, Error> {
    for field in ["task_id", "before", "message_id"] {
        if let Some(value) = args.get(field) {
            if !value.as_str().is_some_and(|text| {
                (1..=400).contains(&text.len())
                    && text
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
            }) {
                return Err(invalid(format!("invalid {field}")));
            }
        }
    }
    if args.get("limit").is_some_and(|value| {
        !value
            .as_f64()
            .is_some_and(|n| n.fract() == 0.0 && (1.0..=50.0).contains(&n))
    }) || args.get("offset").is_some_and(|value| {
        args.get("message_id").is_none()
            || !value
                .as_f64()
                .is_some_and(|n| n.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(&n))
    }) {
        return Err(invalid("invalid pagination"));
    }
    Ok(Call::TaskContext(args))
}

fn secret_input(turn: &Turn, args: Value) -> Result<Call, Error> {
    let name = stripped(&args["name"]);
    let mut bytes = name.bytes();
    if name.len() > 64
        || !bytes
            .next()
            .is_some_and(|b| b == b'_' || b.is_ascii_alphabetic())
        || !bytes.all(|b| b == b'_' || b.is_ascii_alphanumeric())
    {
        return Err(invalid(
            "name must be a valid env var identifier ([A-Za-z_][A-Za-z0-9_]*) and 1-64 characters",
        ));
    }
    let question = clean(&args["question"], "question", 16_384)?;
    let reason = if stripped(&args["reason"]).is_empty() {
        String::new()
    } else {
        clean(&args["reason"], "reason", 4096)?
    };
    let id = stable(&[
        &turn.session_id,
        &turn.turn_id,
        "secret",
        &name,
        &question,
        &reason,
    ]);
    Ok(Call::SecretInput(json!({
        "requestId": format!("usrq-{id}"), "sessionId": turn.session_id, "turnId": turn.turn_id,
        "question": question, "reason": reason, "options": [], "allowMultiple": false,
        "inputType": "secret", "secretName": name,
    })))
}

pub(super) fn map(turn: &Turn, tool: &str, schema: &Value, args: Value) -> Result<Call, Error> {
    let object = args
        .as_object()
        .ok_or_else(|| invalid("tool arguments must be an object"))?;
    for key in object.keys() {
        if schema["properties"].get(key).is_none() {
            return Err(invalid(format!("{key} is not accepted by this tool")));
        }
    }
    Ok(match tool {
        "route_task" | "dispatch_master" => return dispatch(tool, &args),
        "dispatch_status" => {
            let limit = if args["limit"].is_null() {
                20.0
            } else {
                number(&args["limit"])
            };
            if limit.fract() != 0.0 || !(1.0..=100.0).contains(&limit) {
                return Err(invalid("limit must be an integer from 1 through 100"));
            }
            Call::DispatchStatus {
                operation_id: (!stripped(&args["operation_id"]).is_empty())
                    .then(|| field_id(&args["operation_id"], "operation_id"))
                    .transpose()?,
                target_session_id: optional_id(&args["target_session_id"], "target_session_id")?,
                active_only: args["active_only"] != false,
                limit: limit as u32,
            }
        }
        "dispatch_cancel" => Call::DispatchCancel {
            operation_id: field_id(&args["operation_id"], "operation_id")?,
            reason: if stripped(&args["reason"]).is_empty() {
                "cancelled by dispatcher".into()
            } else {
                clean(&args["reason"], "reason", 500)?
            },
            cancel_running: args["cancel_running"] == true,
        },
        "dispatch_slave" => {
            let operation_id = field_id(&args["operation_id"], "operation_id")?;
            let failed = match &args["status"] {
                Value::Null => false,
                v if v == "completed" => false,
                v if v == "failed" => true,
                _ => return Err(invalid("status must be completed or failed")),
            };
            Call::DispatchReceipt(Receipt {
                operation_id,
                result: clean(&args["result"], "result", 512 * 1024)?,
                failed,
            })
        }
        "list_machines" => Call::ListMachines {
            machine_id: optional_id(&args["machine_id"], "machine_id")?,
        },
        "get_task_context" => return task_context(args),
        "wait_for_user_answer" | "request_user_input" => {
            let signal = multicc_core::session_question::tool_signal(
                &turn.session_id,
                &turn.turn_id,
                &multicc_core::js::from_serde(&args),
            )
            .map_err(|error| {
                let value = multicc_core::js::to_serde(&error);
                let status = value["status"]
                    .as_u64()
                    .and_then(|n| u16::try_from(n).ok())
                    .and_then(|n| StatusCode::from_u16(n).ok())
                    .unwrap_or(StatusCode::BAD_REQUEST);
                Error::new(
                    status,
                    value["code"].as_str().unwrap_or("invalid_arguments"),
                    value["message"].as_str().unwrap_or("Invalid question"),
                )
            })?;
            Call::Question(multicc_core::js::to_serde(&signal))
        }
        "request_secret_input" => return secret_input(turn, args),
        "list_secrets" => Call::ListSecrets,
        "desktop_inspect" => {
            let action = clean(&args["action"], "action", 32)?;
            if !matches!(action.as_str(), "status" | "displays" | "windows" | "see") {
                return Err(invalid("action must be status, displays, windows, or see"));
            }
            let mut req = json!({ "op": action });
            if let Some(raw_app) = args.get("app").filter(|v| !v.is_null()) {
                let app = raw_app
                    .as_str()
                    .ok_or_else(|| invalid("app must be a string"))?;
                let trimmed = app.trim();
                if trimmed.chars().count() > 256 {
                    return Err(invalid("app must be <= 256 characters"));
                }
                if !trimmed.is_empty() {
                    req["app"] = json!(trimmed);
                }
            }
            if let Some(raw_on_screen) = args.get("on_screen_only").filter(|v| !v.is_null()) {
                let on_screen = raw_on_screen
                    .as_bool()
                    .ok_or_else(|| invalid("on_screen_only must be a boolean"))?;
                req["onScreenOnly"] = json!(on_screen);
            }
            if let Some(raw_limit) = args.get("limit").filter(|v| !v.is_null()) {
                let limit = raw_limit
                    .as_u64()
                    .filter(|&n| (1..=300).contains(&n))
                    .ok_or_else(|| invalid("limit must be an integer between 1 and 300"))?;
                req["limit"] = json!(limit);
            }
            if let Some(raw_compact) = args.get("compact").filter(|v| !v.is_null()) {
                let compact = raw_compact
                    .as_bool()
                    .ok_or_else(|| invalid("compact must be a boolean"))?;
                req["_compact"] = json!(compact);
            }
            Call::DesktopInspect(req)
        }
        "desktop_snap" => {
            let mut req = json!({ "op": "snap" });
            if args.get("path").is_some_and(|v| !v.is_null()) {
                return Err(invalid(
                    "arbitrary path is not allowed; omit or pass a safe basename via filename",
                ));
            }
            let explicit_format = match args.get("format").filter(|v| !v.is_null()) {
                Some(raw_fmt) => {
                    let fmt = raw_fmt
                        .as_str()
                        .ok_or_else(|| invalid("format must be 'png' or 'jpeg'"))?;
                    if !matches!(fmt, "png" | "jpeg") {
                        return Err(invalid("format must be 'png' or 'jpeg'"));
                    }
                    Some(fmt)
                }
                None => None,
            };
            let mut inferred_format: Option<&str> = None;
            if let Some(raw_name) = args.get("filename").filter(|v| !v.is_null()) {
                let name = raw_name
                    .as_str()
                    .ok_or_else(|| invalid("filename must be a string"))?
                    .trim();
                if !name.is_empty() {
                    let valid_chars = name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
                    let lower_name = name.to_ascii_lowercase();
                    let ext_fmt = if lower_name.ends_with(".png") {
                        Some("png")
                    } else if lower_name.ends_with(".jpg") || lower_name.ends_with(".jpeg") {
                        Some("jpeg")
                    } else {
                        None
                    };
                    if name.len() > 120
                        || !valid_chars
                        || name.starts_with('.')
                        || name.contains("..")
                        || ext_fmt.is_none()
                    {
                        return Err(invalid(
                            "filename must be a safe .png, .jpg, or .jpeg basename ([A-Za-z0-9._-], no '..' or slashes)",
                        ));
                    }
                    if let (Some(exp), Some(inf)) = (explicit_format, ext_fmt) {
                        if exp != inf {
                            return Err(invalid("filename extension does not match format"));
                        }
                    }
                    inferred_format = ext_fmt;
                    req["filename"] = json!(name);
                }
            }
            req["format"] = json!(explicit_format.or(inferred_format).unwrap_or("png"));
            if let Some(raw_q) = args.get("quality").filter(|v| !v.is_null()) {
                let q = raw_q
                    .as_u64()
                    .filter(|&n| (30..=95).contains(&n))
                    .ok_or_else(|| invalid("quality must be an integer between 30 and 95"))?;
                req["quality"] = json!(q);
            }
            if let Some(raw_scale) = args.get("scale").filter(|v| !v.is_null()) {
                let sc = raw_scale
                    .as_str()
                    .filter(|&s| matches!(s, "logical" | "native"))
                    .ok_or_else(|| invalid("scale must be 'logical' or 'native'"))?;
                req["scale"] = json!(sc);
            } else {
                req["scale"] = json!("logical");
            }
            let has_app = args.get("app").is_some_and(|v| !v.is_null());
            let has_rect = args.get("rect").is_some_and(|v| !v.is_null());
            if has_app && has_rect {
                return Err(invalid("app and rect are mutually exclusive"));
            }
            if let Some(raw_app) = args.get("app").filter(|v| !v.is_null()) {
                let app = raw_app
                    .as_str()
                    .ok_or_else(|| invalid("app must be a string"))?
                    .trim();
                if app.is_empty() || app.chars().count() > 256 {
                    return Err(invalid("app must be a non-empty string <= 256 characters"));
                }
                req["app"] = json!(app);
            }
            let has_did = args.get("display_id").is_some_and(|v| !v.is_null());
            let has_idx = args.get("display_index").is_some_and(|v| !v.is_null());
            if has_did && has_idx {
                return Err(invalid(
                    "display_id and display_index are mutually exclusive",
                ));
            }
            if let Some(raw_did) = args.get("display_id").filter(|v| !v.is_null()) {
                let did = raw_did
                    .as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .filter(|&n| n >= 1)
                    .ok_or_else(|| {
                        invalid("display_id must be an integer between 1 and 4294967295")
                    })?;
                req["displayId"] = json!(did);
            }
            if let Some(raw_idx) = args.get("display_index").filter(|v| !v.is_null()) {
                let idx = raw_idx
                    .as_u64()
                    .filter(|&n| (1..=16).contains(&n))
                    .ok_or_else(|| invalid("display_index must be an integer between 1 and 16"))?;
                req["displayIndex"] = json!(idx);
            }
            if let Some(rect) = args.get("rect").filter(|v| !v.is_null()) {
                let arr = rect
                    .as_array()
                    .filter(|a| a.len() == 4 && a.iter().all(Value::is_i64))
                    .ok_or_else(|| invalid("rect must be [x, y, width, height] integers"))?;
                let x = arr[0].as_i64().unwrap_or(0);
                let y = arr[1].as_i64().unwrap_or(0);
                let w = arr[2].as_i64().unwrap_or(0);
                let h = arr[3].as_i64().unwrap_or(0);
                if !(-32768..=32768).contains(&x) || !(-32768..=32768).contains(&y) {
                    return Err(invalid("rect x/y must be within [-32768, 32768]"));
                }
                if !(1..=16384).contains(&w) || !(1..=16384).contains(&h) {
                    return Err(invalid("rect width and height must be between 1 and 16384"));
                }
                req["rect"] = Value::Array(arr.clone());
            }
            Call::DesktopSnap(req)
        }
        "desktop_act" => {
            let mut compiled_steps: Vec<Value> = Vec::new();
            if let Some(raw_intent) = args.get("intent").filter(|v| !v.is_null()) {
                let intent = raw_intent
                    .as_str()
                    .ok_or_else(|| invalid("intent must be a string"))?
                    .trim();
                if intent.chars().count() > 120 {
                    return Err(invalid("intent must be <= 120 characters"));
                }
                if !intent.is_empty() {
                    let parsed = multicc_core::desktop_fast::parse_instant_intent(intent)
                        .ok_or_else(|| {
                            invalid(
                                "intent is not a recognized instant desktop command; pass script or steps instead",
                            )
                        })?;
                    compiled_steps.extend(parsed);
                }
            }
            if let Some(raw_script) = args.get("script").filter(|v| !v.is_null()) {
                let script = raw_script
                    .as_str()
                    .ok_or_else(|| invalid("script must be a string"))?;
                if script.len() > 16_384 {
                    return Err(invalid("script must be <= 16384 bytes"));
                }
                if !script.trim().is_empty() {
                    let parsed = multicc_core::desktop_fast::compile_action_script(script)
                        .map_err(invalid)?;
                    compiled_steps.extend(parsed);
                }
            }
            if let Some(raw_steps) = args.get("steps").filter(|v| !v.is_null()) {
                let arr = raw_steps
                    .as_array()
                    .filter(|a| !a.is_empty() && a.len() <= 200)
                    .ok_or_else(|| invalid("steps must be a non-empty array of 1..=200 objects"))?;
                for item in arr {
                    let obj = item
                        .as_object()
                        .ok_or_else(|| invalid("each step in steps must be a JSON object"))?;
                    let op = obj
                        .get("op")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && s.len() <= 32)
                        .ok_or_else(|| invalid("each step in steps requires a non-empty 'op'"))?;
                    if op == "batch" {
                        return Err(invalid("nested batch step is not allowed"));
                    }
                    compiled_steps.push(item.clone());
                }
            }
            if compiled_steps.is_empty()
                || compiled_steps.len() > multicc_core::desktop_fast::MAX_SCRIPT_STEPS
            {
                return Err(invalid(
                    "desktop_act requires 1..=200 actionable steps via intent, script, or steps",
                ));
            }
            let mut spec = json!({
                "steps": compiled_steps,
                "settleMs": 120,
                "settleTimeoutMs": 1200,
                "observeAfter": "see",
                "observeLimit": 60,
                "stopOnError": true,
                "yieldOnMouseMove": true,
            });
            if let Some(raw_app) = args.get("app").filter(|v| !v.is_null()) {
                let app = raw_app
                    .as_str()
                    .ok_or_else(|| invalid("app must be a string"))?
                    .trim();
                if app.chars().count() > 256 {
                    return Err(invalid("app must be <= 256 characters"));
                }
                if !app.is_empty() {
                    spec["app"] = json!(multicc_core::desktop_fast::normalize_app_alias(app));
                }
            }
            if let Some(raw_settle) = args.get("settle_ms").filter(|v| !v.is_null()) {
                let n = raw_settle
                    .as_u64()
                    .filter(|&v| v <= 2_000)
                    .ok_or_else(|| invalid("settle_ms must be an integer between 0 and 2000"))?;
                spec["settleMs"] = json!(n);
            }
            if let Some(raw_timeout) = args.get("settle_timeout_ms").filter(|v| !v.is_null()) {
                let n = raw_timeout
                    .as_u64()
                    .filter(|&v| (50..=10_000).contains(&v))
                    .ok_or_else(|| {
                        invalid("settle_timeout_ms must be an integer between 50 and 10000")
                    })?;
                spec["settleTimeoutMs"] = json!(n);
            }
            if let Some(raw_obs) = args.get("observe_after").filter(|v| !v.is_null()) {
                let obs = raw_obs
                    .as_str()
                    .filter(|&s| matches!(s, "see" | "windows" | "none"))
                    .ok_or_else(|| invalid("observe_after must be 'see', 'windows', or 'none'"))?;
                spec["observeAfter"] = json!(obs);
            }
            if let Some(raw_lim) = args.get("observe_limit").filter(|v| !v.is_null()) {
                let lim = raw_lim
                    .as_u64()
                    .filter(|&v| (1..=200).contains(&v))
                    .ok_or_else(|| invalid("observe_limit must be an integer between 1 and 200"))?;
                spec["observeLimit"] = json!(lim);
            }
            if let Some(raw_stop) = args.get("stop_on_error").filter(|v| !v.is_null()) {
                let b = raw_stop
                    .as_bool()
                    .ok_or_else(|| invalid("stop_on_error must be a boolean"))?;
                spec["stopOnError"] = json!(b);
            }
            if let Some(raw_yield) = args.get("yield_on_mouse_move").filter(|v| !v.is_null()) {
                let b = raw_yield
                    .as_bool()
                    .ok_or_else(|| invalid("yield_on_mouse_move must be a boolean"))?;
                spec["yieldOnMouseMove"] = json!(b);
            }
            Call::DesktopAct(spec)
        }
        "run_with_secrets" => Call::RunWithSecrets(args),
        "http_request_with_secret" => Call::HttpWithSecret(args),
        "generate_image" => {
            let prompt = clean(&args["prompt"], "prompt", 16_384)?;
            let paths = if args["reference_image_paths"].is_null() {
                json!([])
            } else {
                args["reference_image_paths"].clone()
            };
            if !paths.as_array().is_some_and(|items| {
                items.len() <= 4
                    && items
                        .iter()
                        .all(|p| p.as_str().is_some_and(|s| s.encode_utf16().count() <= 1024))
            }) {
                return Err(invalid("reference_image_paths is invalid"));
            }
            Call::GenerateImage(json!({"prompt": prompt, "referenceImagePaths": paths}))
        }
        "wait_for_external_result" => return external_wait(&args),
        "get_external_wait" | "cancel_external_wait" => {
            let wait_id = field_id(&args["wait_id"], "wait_id")?;
            if !wait_id
                .strip_prefix("wait-router-")
                .is_some_and(|id| hex_exact(id, 24))
            {
                return Err(Error::new(
                    StatusCode::NOT_FOUND,
                    "external_wait_not_found",
                    format!("external wait {wait_id} was not found for this session"),
                ));
            }
            Call::ExternalWait {
                wait_id,
                cancel: tool == "cancel_external_wait",
            }
        }
        "detached_result" => {
            if !args["operation_id"].is_string() {
                return Err(invalid("operation_id must be a string"));
            }
            let operation_id = field_id(&args["operation_id"], "operation_id")?;
            let acknowledge_version = args
                .get("acknowledge_version")
                .map(|value| {
                    value
                        .as_str()
                        .filter(|id| hex_exact(id, 64))
                        .map(str::to_owned)
                        .ok_or_else(|| {
                            invalid("acknowledge_version must be the returned result_version")
                        })
                })
                .transpose()?;
            Call::DetachedResult {
                operation_id,
                acknowledge_version,
            }
        }
        _ => {
            return Err(Error::new(
                StatusCode::NOT_FOUND,
                "unknown_tool",
                "unknown router tool",
            ))
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `Error` carries no `Debug`, so unwrap helpers are spelled out here.
    fn spec(task: Value) -> Value {
        let args = json!({"mode":"async","message":"a self-contained task","new_task":task});
        match dispatch("dispatch_master", &args) {
            Ok(Call::Dispatch(Dispatch {
                target: Target::NewTask(spec),
                ..
            })) => spec,
            Ok(_) => panic!("expected a new-task dispatch"),
            Err(error) => panic!("unexpected rejection: {}", error.message),
        }
    }

    fn rejection(task: Value) -> (StatusCode, String) {
        let args = json!({"mode":"async","message":"a self-contained task","new_task":task});
        match dispatch("dispatch_master", &args) {
            Ok(_) => panic!("expected a rejection"),
            Err(error) => (error.status, error.message),
        }
    }

    #[test]
    fn new_task_accepts_a_routing_policy_but_never_with_a_pinned_line() {
        // A policy is the Master's handle for retrying a task that just failed
        // on one provider; it lands on the canonical camelCase spec key.
        let smart = spec(json!({"title":"Retry under smart routing",
            "provider_selection":"smart"}));
        assert_eq!(smart["providerSelection"], "smart");
        assert!(smart["provider"].is_null());

        let preset = spec(json!({"title":"Named preset",
            "provider_selection":"official:global-smart"}));
        assert_eq!(preset["providerSelection"], "official:global-smart");

        // Pinning one line and asking for a pool are contradictory.
        let (status, message) = rejection(json!({"title":"Both","provider":"line-1",
            "provider_selection":"smart"}));
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(message.contains("exclusive"), "{message}");

        // Unlisted keys are still refused (the camelCase spelling included).
        let (status, _) = rejection(json!({"title":"Nope","providerSelection":"smart"}));
        assert_eq!(status, StatusCode::BAD_REQUEST);

        // The legacy keys keep working and add no policy of their own.
        let legacy = spec(json!({"title":"Pinned","cli":"codex","model":"gpt-5",
            "provider":"line-1","effort":"high"}));
        assert_eq!(legacy["cli"], "codex");
        assert_eq!(legacy["model"], "gpt-5");
        assert_eq!(legacy["provider"], "line-1");
        assert_eq!(legacy["effort"], "high");
        assert!(legacy["providerSelection"].is_null());
    }

    #[test]
    fn new_task_passes_employee_identity_to_creation() {
        let task =
            spec(json!({"title":"Ask engineer", "assignee_employee_id":"emp_1234567890123456"}));
        assert_eq!(task["assigneeEmployeeId"], "emp_1234567890123456");
        assert_eq!(
            rejection(json!({"title":"x", "assigneeEmployeeId":"emp_123"})).0,
            StatusCode::BAD_REQUEST
        );
    }

    #[test]
    fn desktop_inspect_and_desktop_snap_validate_arguments_strictly() {
        let turn = Turn {
            session_id: "task-desktop-test".into(),
            turn_id: "turn-1".into(),
            origin_dispatch_id: String::new(),
            request_id: "req-1".into(),
            task_id: String::new(),
            user_text: String::new(),
            task_start: false,
            image_bridge: false,
            desktop_access: true,
        };

        let catalog = multicc_core::router_mcp_catalog::catalog_for(true, true);
        let schema_of = |name: &str| {
            catalog["tools"]
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["name"] == name)
                .map(|t| &t["inputSchema"])
                .unwrap_or_else(|| panic!("missing tool {name} in catalog"))
                .clone()
        };
        let inspect_schema = schema_of("desktop_inspect");
        let snap_schema = schema_of("desktop_snap");

        // Verify desktop_snap is marked readOnlyHint: false.
        let snap_tool = catalog["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == "desktop_snap")
            .unwrap();
        assert_eq!(snap_tool["annotations"]["readOnlyHint"], false);

        // Valid desktop_inspect windows query.
        match map(
            &turn,
            "desktop_inspect",
            &inspect_schema,
            json!({"action": "windows", "app": "Google Chrome", "on_screen_only": true, "limit": 20}),
        ) {
            Ok(Call::DesktopInspect(req)) => {
                assert_eq!(req["op"], "windows");
                assert_eq!(req["app"], "Google Chrome");
                assert_eq!(req["onScreenOnly"], true);
                assert_eq!(req["limit"], 20);
            }
            Ok(_) => panic!("expected Call::DesktopInspect"),
            Err(e) => panic!("unexpected error: {}", e.message),
        }

        // Valid desktop_inspect see query (compact low-token mode).
        match map(
            &turn,
            "desktop_inspect",
            &inspect_schema,
            json!({"action": "see", "app": "Feishu", "limit": 50, "compact": true}),
        ) {
            Ok(Call::DesktopInspect(req)) => {
                assert_eq!(req["op"], "see");
                assert_eq!(req["app"], "Feishu");
                assert_eq!(req["limit"], 50);
                assert_eq!(req["_compact"], true);
            }
            Ok(_) => panic!("expected Call::DesktopInspect"),
            Err(e) => panic!("unexpected error: {}", e.message),
        }

        // Invalid action rejected.
        let err = map(
            &turn,
            "desktop_inspect",
            &inspect_schema,
            json!({"action": "exec"}),
        )
        .err()
        .expect("invalid action must fail");
        assert_eq!(err.status, StatusCode::BAD_REQUEST);

        // Valid desktop_snap with safe filename, display_index and rect.
        match map(
            &turn,
            "desktop_snap",
            &snap_schema,
            json!({"filename": "shot_1.png", "display_index": 2, "rect": [10, 20, 400, 300]}),
        ) {
            Ok(Call::DesktopSnap(req)) => {
                assert_eq!(req["op"], "snap");
                assert_eq!(req["filename"], "shot_1.png");
                assert_eq!(req["format"], "png");
                assert_eq!(req["scale"], "logical");
                assert_eq!(req["displayIndex"], 2);
                assert_eq!(req["rect"], json!([10, 20, 400, 300]));
            }
            Ok(_) => panic!("expected Call::DesktopSnap"),
            Err(e) => panic!("unexpected error: {}", e.message),
        }

        // Valid low-token JPEG window-cropped desktop_snap.
        match map(
            &turn,
            "desktop_snap",
            &snap_schema,
            json!({"filename": "shot_2.jpg", "format": "jpeg", "quality": 75, "app": "Feishu"}),
        ) {
            Ok(Call::DesktopSnap(req)) => {
                assert_eq!(req["format"], "jpeg");
                assert_eq!(req["quality"], 75);
                assert_eq!(req["scale"], "logical");
                assert_eq!(req["app"], "Feishu");
            }
            Ok(_) => panic!("expected Call::DesktopSnap"),
            Err(e) => panic!("unexpected error: {}", e.message),
        }

        // Default desktop_snap (empty args) accepted with logical scale.
        assert!(matches!(
            map(&turn, "desktop_snap", &snap_schema, json!({})),
            Ok(Call::DesktopSnap(_))
        ));

        // Arbitrary path, traversal, unsupported/mismatched extension, mutually
        // exclusive args, u32 overflow, and out-of-bounds rect all rejected.
        for bad in [
            json!({"path": "/tmp/shot.png"}),
            json!({"filename": "../etc/a.png"}),
            json!({"filename": "/tmp/a.png"}),
            json!({"filename": ".hidden.png"}),
            json!({"filename": "shot.bmp"}),
            json!({"filename": "shot.jpg", "format": "png"}),
            json!({"app": "Feishu", "rect": [0, 0, 100, 100]}),
            json!({"display_id": 1, "display_index": 1}),
            json!({"display_id": 5_000_000_000u64}),
            json!({"display_id": 0}),
            json!({"rect": [0, 0, 0, 100]}),
            json!({"rect": [0, 0, 20000, 100]}),
            json!({"display_index": 0}),
        ] {
            let err = map(&turn, "desktop_snap", &snap_schema, bad.clone())
                .err()
                .unwrap_or_else(|| panic!("expected rejection for {bad}"));
            assert_eq!(err.status, StatusCode::BAD_REQUEST);
        }

        // desktop_act validates & compiles instant intents, multiline scripts, and steps.
        let act_schema = schema_of("desktop_act");
        let act_tool = catalog["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == "desktop_act")
            .unwrap();
        assert_eq!(act_tool["annotations"]["readOnlyHint"], false);

        match map(
            &turn,
            "desktop_act",
            &act_schema,
            json!({
                "script": "activate \"飞书\"\nclick-text \"搜索\"\ntype \"周报\"\npress return",
                "settle_ms": 150,
                "observe_after": "see",
                "observe_limit": 40
            }),
        ) {
            Ok(Call::DesktopAct(spec)) => {
                let steps = spec["steps"].as_array().unwrap();
                assert_eq!(steps.len(), 4);
                assert_eq!(steps[0]["op"], "activate");
                assert_eq!(steps[0]["app"], "Feishu");
                assert_eq!(steps[1]["query"], "搜索");
                assert_eq!(steps[2]["text"], "周报");
                assert_eq!(steps[3]["keys"], "return");
                assert_eq!(spec["settleMs"], 150);
                assert_eq!(spec["observeAfter"], "see");
                assert_eq!(spec["observeLimit"], 40);
            }
            Ok(_) => panic!("expected Call::DesktopAct"),
            Err(e) => panic!("unexpected error: {}", e.message),
        }

        match map(
            &turn,
            "desktop_act",
            &act_schema,
            json!({"intent": "向下滚动", "observe_after": "none"}),
        ) {
            Ok(Call::DesktopAct(spec)) => {
                let steps = spec["steps"].as_array().unwrap();
                assert_eq!(steps.len(), 1);
                assert_eq!(steps[0]["op"], "scroll");
                assert_eq!(steps[0]["amount"], -6);
                assert_eq!(spec["observeAfter"], "none");
            }
            Ok(_) => panic!("expected Call::DesktopAct"),
            Err(e) => panic!("unexpected error: {}", e.message),
        }

        for bad_act in [
            json!({}),
            json!({"intent": "帮我分析一下财报并生成PPT"}),
            json!({"script": "click 10"}),
            json!({"steps": [{"op": "batch"}]}),
        ] {
            let err = map(&turn, "desktop_act", &act_schema, bad_act.clone())
                .err()
                .unwrap_or_else(|| panic!("expected rejection for {bad_act}"));
            assert_eq!(err.status, StatusCode::BAD_REQUEST);
        }
    }
}
