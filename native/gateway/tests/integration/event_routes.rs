//! Pure-Rust (`--no-node`) integration coverage for the fifteen events &
//! triggers routes: catalog, recent, event-triggers, global event rules,
//! session triggers, test emission, annotation-live, and internal slot guards.

use crate::common;

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

const GATEWAY_BIN: &str = env!("CARGO_BIN_EXE_multicc-gateway");
const TOKEN: &str = "secret-token-1";

fn unique(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "multicc-gateway-events-{}-{tag}-{nanos}",
        std::process::id()
    ))
}

struct Response {
    status: u16,
    headers: Vec<(String, String)>,
    raw_body: Vec<u8>,
}

impl Response {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.raw_body).into_owned()
    }
    fn json(&self) -> Value {
        serde_json::from_str(&self.text()).unwrap_or_else(|error| {
            panic!("not JSON ({error}): {}", self.text());
        })
    }
}

// ── pure-Rust standalone (`--no-node`) CRUD + execution engine ─────────────

struct StandaloneGateway {
    dir: PathBuf,
    data: PathBuf,
    port: u16,
    child: Child,
}

impl StandaloneGateway {
    fn start(
        tag: &str,
        seed_data: impl FnOnce(&std::path::Path),
        extra_env: &[(&str, &str)],
    ) -> Self {
        let dir = unique(tag);
        let data = dir.join("data");
        let home = dir.join("home");
        for path in [&dir, &data, &home] {
            fs::create_dir_all(path).unwrap();
        }
        fs::write(dir.join("server.js"), "").unwrap();
        seed_data(&data);
        let log = fs::File::create(dir.join("gateway.log")).unwrap();
        let mut command = Command::new(GATEWAY_BIN);
        command
            .arg("serve")
            .arg("--cwd")
            .arg(&dir)
            .arg("--no-node")
            .arg("--ephemeral-loopback")
            .env_clear()
            .env(
                "PATH",
                std::env::var_os("PATH").unwrap_or_else(|| "/usr/local/bin:/usr/bin:/bin".into()),
            )
            .env("ACCESS_TOKEN", TOKEN)
            .env("HOME", &home)
            .env("TZ", "UTC")
            .env("MULTICC_DATA_DIR", &data)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log));
        for &(key, value) in extra_env {
            command.env(key, value);
        }
        for key in [
            "TMPDIR",
            "SystemRoot",
            "SYSTEMROOT",
            "windir",
            "TEMP",
            "TMP",
        ] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        common::configure_gateway_command(&mut command);
        let child = command.spawn().expect("spawn standalone multicc-gateway");
        let mut gateway = Self {
            dir,
            data,
            port: 0,
            child,
        };
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let log = gateway.log();
            if let Some(port) = log.lines().find_map(|line| {
                line.split("listening on 127.0.0.1:")
                    .nth(1)?
                    .split_whitespace()
                    .next()?
                    .parse()
                    .ok()
            }) {
                gateway.port = port;
                break;
            }
            assert!(
                gateway.child.try_wait().unwrap().is_none() && Instant::now() < deadline,
                "standalone gateway never logged listening port\n{log}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        while Instant::now() < deadline {
            if let Ok(mut stream) = TcpStream::connect(("127.0.0.1", gateway.port)) {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                if stream
                    .write_all(
                        b"GET /readyz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
                    )
                    .is_ok()
                {
                    let mut reply = Vec::new();
                    let _ = stream.read_to_end(&mut reply);
                    if reply.starts_with(b"HTTP/1.1 200") {
                        return gateway;
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("standalone gateway never became ready\n{}", gateway.log());
    }

    fn log(&self) -> String {
        fs::read_to_string(self.dir.join("gateway.log")).unwrap_or_default()
    }

    fn exchange(
        &self,
        method: &str,
        url: &str,
        body: Option<&str>,
        extra: &[(&str, &str)],
    ) -> Response {
        let mut lines = format!("Authorization: Bearer {TOKEN}\r\n");
        let mut length = None;
        for &(name, value) in extra {
            if name.eq_ignore_ascii_case("content-type") {
                lines.push_str("Content-Type: application/json\r\n");
            } else if name.eq_ignore_ascii_case("content-length") {
                continue;
            } else {
                lines.push_str(&format!("{name}: {value}\r\n"));
            }
        }
        if let Some(body) = body {
            lines.push_str("Content-Type: application/json\r\n");
            length = Some(body.len());
        }
        let request = format!(
            "{method} {url} HTTP/1.1\r\nHost: localhost\r\nX-Request-Id: standalone-req-1\r\n\
             {lines}Content-Length: {}\r\nConnection: close\r\n\r\n",
            length.unwrap_or(0)
        );
        let mut request = request.into_bytes();
        if let Some(body) = body {
            request.extend_from_slice(body.as_bytes());
        }
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).expect("connect gateway");
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        stream.write_all(&request).unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).unwrap();
        let split = raw
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .expect("response headers");
        let head = String::from_utf8_lossy(&raw[..split]);
        let mut lines = head.split("\r\n");
        let status = lines
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|code| code.parse().ok())
            .expect("status line");
        let headers = lines
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_string()))
            .collect();
        Response {
            status,
            headers,
            raw_body: raw[split + 4..].to_vec(),
        }
    }

    fn get(&self, url: &str) -> Response {
        self.exchange("GET", url, None, &[])
    }
    fn options(&self, url: &str) -> Response {
        self.exchange("OPTIONS", url, None, &[])
    }
    fn post(&self, url: &str, body: Option<&str>) -> Response {
        self.exchange("POST", url, body, &[])
    }
    fn put(&self, url: &str, body: Option<&str>) -> Response {
        self.exchange("PUT", url, body, &[])
    }
    fn delete(&self, url: &str) -> Response {
        self.exchange("DELETE", url, None, &[])
    }
}

impl Drop for StandaloneGateway {
    fn drop(&mut self) {
        common::terminate_gateway_child(&mut self.child);
        let _ = fs::remove_dir_all(&self.dir);
    }
}

type CapturedHttpRequest = (String, Vec<(String, String)>, String);

fn spawn_mock_http_server(
    response_body: &'static str,
) -> (u16, std::sync::mpsc::Receiver<CapturedHttpRequest>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock server");
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            let mut header_end = None;
            let mut content_len = 0usize;
            loop {
                match stream.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        buf.extend_from_slice(&chunk[..n]);
                        if header_end.is_none() {
                            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                header_end = Some(pos);
                                let head = String::from_utf8_lossy(&buf[..pos]);
                                for line in head.lines().skip(1) {
                                    if let Some((k, v)) = line.split_once(':') {
                                        if k.trim().eq_ignore_ascii_case("content-length") {
                                            content_len = v.trim().parse().unwrap_or(0);
                                        }
                                    }
                                }
                            }
                        }
                        if let Some(pos) = header_end {
                            if buf.len() >= pos + 4 + content_len {
                                break;
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
            if let Some(pos) = header_end {
                let head = String::from_utf8_lossy(&buf[..pos]).into_owned();
                let mut lines = head.split("\r\n");
                let request_line = lines.next().unwrap_or("").to_string();
                let headers = lines
                    .filter_map(|line| line.split_once(':'))
                    .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
                    .collect::<Vec<_>>();
                let body =
                    String::from_utf8_lossy(&buf[pos + 4..pos + 4 + content_len]).into_owned();
                let _ = tx.send((request_line, headers, body));
            }
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                response_body.len(),
                response_body
            );
            let _ = stream.write_all(reply.as_bytes());
        }
    });
    (port, rx)
}

#[test]
fn standalone_global_rules_crud_and_persistence() {
    let gw = StandaloneGateway::start("standalone-rules-crud", |_| {}, &[]);

    let initial = gw.get("/api/event-rules");
    assert_eq!(initial.status, 200, "{}", initial.text());
    assert_eq!(initial.json(), json!({ "rules": [] }));

    let invalid = gw.post("/api/event-rules", Some("{}"));
    assert_eq!(invalid.status, 400);
    assert_eq!(
        invalid.json(),
        json!({ "error": "on requires 1-10 event patterns" })
    );

    let created = gw.post(
        "/api/event-rules",
        Some(r#"{"name":"notify-achieved","on":["task.achieved"],"action":{"kind":"notify","message":"done"}}"#),
    );
    assert_eq!(created.status, 200, "{}", created.text());
    let rule = created.json();
    let id = rule["id"].as_str().expect("generated id").to_string();
    let created_at = rule["createdAt"].as_str().expect("createdAt").to_string();
    assert_eq!(rule["scope"], json!("global"));
    assert_eq!(rule["name"], json!("notify-achieved"));
    assert_eq!(rule["enabled"], json!(true));

    // Verify atomic persistence on disk (`event_rules.json`).
    let on_disk: Value =
        serde_json::from_str(&fs::read_to_string(gw.data.join("event_rules.json")).unwrap())
            .unwrap();
    assert_eq!(on_disk["version"], json!(1));
    assert_eq!(on_disk["rules"].as_array().unwrap().len(), 1);
    assert_eq!(on_disk["rules"][0]["id"], json!(id));

    let listed = gw.get("/api/event-rules");
    assert_eq!(listed.status, 200);
    assert_eq!(listed.json()["rules"].as_array().unwrap().len(), 1);

    let all = gw.get("/api/event-triggers");
    assert_eq!(all.status, 200, "{}", all.text());
    assert_eq!(all.json()["items"].as_array().unwrap().len(), 1);
    assert_eq!(all.json()["items"][0]["scope"], json!("global"));
    assert_eq!(all.json()["items"][0]["rule"]["id"], json!(id));

    let updated = gw.put(
        &format!("/api/event-rules/{id}"),
        Some(r#"{"name":"renamed","enabled":false}"#),
    );
    assert_eq!(updated.status, 200, "{}", updated.text());
    assert_eq!(updated.json()["name"], json!("renamed"));
    assert_eq!(updated.json()["enabled"], json!(false));
    assert_eq!(updated.json()["createdAt"], json!(created_at));

    let missing_put = gw.put("/api/event-rules/missing-id", Some(r#"{"name":"x"}"#));
    assert_eq!(missing_put.status, 404);
    assert_eq!(missing_put.json(), json!({ "error": "not found" }));

    let deleted = gw.delete(&format!("/api/event-rules/{id}"));
    assert_eq!(deleted.status, 200, "{}", deleted.text());
    assert_eq!(deleted.json(), json!({ "ok": true }));

    let deleted_again = gw.delete(&format!("/api/event-rules/{id}"));
    assert_eq!(deleted_again.status, 404);
    assert_eq!(deleted_again.json(), json!({ "error": "not found" }));
}

#[test]
fn standalone_session_triggers_crud_options_and_internal_slot_guard() {
    let gw = StandaloneGateway::start(
        "standalone-session-triggers",
        |data| {
            let work = data.join("work");
            fs::create_dir_all(&work).unwrap();
            fs::write(
                data.join("directories.json"),
                json!([{
                    "id": "d1",
                    "name": "work",
                    "path": work.to_string_lossy(),
                }])
                .to_string(),
            )
            .unwrap();
            fs::write(
                data.join("sessions.json"),
                json!([
                    {
                        "id": "s1",
                        "dirId": "d1",
                        "label": "Main Chat",
                        "kind": "chat",
                        "cli": "claude",
                        "cwd": work.to_string_lossy(),
                        "createdAt": "2026-01-01T00:00:00.000Z"
                    },
                    {
                        "id": "slot-1",
                        "dirId": "d1",
                        "label": "Hidden Slot",
                        "kind": "chat",
                        "cli": "claude",
                        "cwd": work.to_string_lossy(),
                        "taskExecutionSlot": true,
                        "createdAt": "2026-01-01T00:00:00.000Z"
                    }
                ])
                .to_string(),
            )
            .unwrap();
        },
        &[],
    );

    // OPTIONS on public session & internal slot guard (must never 503).
    let opt_public = gw.options("/api/sessions/s1/triggers");
    assert_eq!(opt_public.status, 200, "{}", opt_public.text());
    assert_eq!(opt_public.header("allow"), Some("GET,HEAD,POST"));

    for url in [
        "/api/sessions/slot-1/triggers",
        "/api/sessions/slot-1/triggers/t1",
        "/api/sessions/slot-1/triggers/t1/test",
    ] {
        let opt_internal = gw.options(url);
        assert_eq!(
            opt_internal.status,
            404,
            "OPTIONS {url}: {}",
            opt_internal.text()
        );
        assert_eq!(opt_internal.json(), json!({ "error": "session not found" }));
    }

    let get_internal = gw.get("/api/sessions/slot-1/triggers");
    assert_eq!(get_internal.status, 404);
    assert_eq!(get_internal.json(), json!({ "error": "session not found" }));

    let initial = gw.get("/api/sessions/s1/triggers");
    assert_eq!(initial.status, 200, "{}", initial.text());
    assert_eq!(initial.json(), json!({ "triggers": [] }));

    // Create post-turn trigger.
    let created_pt = gw.post(
        "/api/sessions/s1/triggers",
        Some(r#"{"type":"post-turn","prompt":"check status"}"#),
    );
    assert_eq!(created_pt.status, 200, "{}", created_pt.text());
    let pt_id = created_pt.json()["id"].as_str().unwrap().to_string();

    // Schedule trigger validates cron natively.
    let bad_cron = gw.post(
        "/api/sessions/s1/triggers",
        Some(r#"{"type":"schedule","cron":"not-a-cron"}"#),
    );
    assert_eq!(bad_cron.status, 400);
    assert_eq!(
        bad_cron.json(),
        json!({ "error": "invalid cron expression" })
    );

    let good_cron = gw.post(
        "/api/sessions/s1/triggers",
        Some(r#"{"type":"schedule","cron":"0 9 * * *","prompt":"morning"}"#),
    );
    assert_eq!(good_cron.status, 200, "{}", good_cron.text());

    // Create session event trigger and verify it appears in GET /api/event-triggers.
    let created_ev = gw.post(
        "/api/sessions/s1/triggers",
        Some(r#"{"type":"event","on":["task.achieved"],"action":{"kind":"notify","message":"session done"}}"#),
    );
    assert_eq!(created_ev.status, 200, "{}", created_ev.text());
    let ev_id = created_ev.json()["id"].as_str().unwrap().to_string();

    let all = gw.get("/api/event-triggers");
    assert_eq!(all.status, 200);
    let items = all.json()["items"].as_array().unwrap().clone();
    assert!(
        items.iter().any(|item| item["scope"] == json!("session")
            && item["sessionId"] == json!("s1")
            && item["rule"]["id"] == json!(ev_id)),
        "{items:?}"
    );

    // Update post-turn trigger.
    let updated = gw.put(
        &format!("/api/sessions/s1/triggers/{pt_id}"),
        Some(r#"{"prompt":"updated prompt","enabled":false}"#),
    );
    assert_eq!(updated.status, 200, "{}", updated.text());
    assert_eq!(updated.json()["prompt"], json!("updated prompt"));
    assert_eq!(updated.json()["enabled"], json!(false));

    // Manual test refuses event triggers, accepts post-turn triggers.
    let test_ev = gw.post(&format!("/api/sessions/s1/triggers/{ev_id}/test"), None);
    assert_eq!(test_ev.status, 400);
    assert_eq!(
        test_ev.json(),
        json!({ "error": "use POST /api/events/test for event rules" })
    );

    let test_pt = gw.post(&format!("/api/sessions/s1/triggers/{pt_id}/test"), None);
    assert_eq!(test_pt.status, 200, "{}", test_pt.text());
    assert_eq!(test_pt.json(), json!({ "ok": true }));

    // Delete trigger.
    let deleted = gw.delete(&format!("/api/sessions/s1/triggers/{pt_id}"));
    assert_eq!(deleted.status, 200, "{}", deleted.text());
    assert_eq!(deleted.json(), json!({ "ok": true }));

    let missing = gw.delete(&format!("/api/sessions/s1/triggers/{pt_id}"));
    assert_eq!(missing.status, 404);
    assert_eq!(missing.json(), json!({ "error": "trigger not found" }));
}

#[test]
fn standalone_annotation_live_get_and_relay() {
    let (mock_port, rx) =
        spawn_mock_http_server(r#"{"ok":true,"refresh":true,"text":"relayed ok"}"#);
    let gw = StandaloneGateway::start(
        "standalone-annotation-live",
        |data| {
            fs::write(
                data.join("annotation-live.json"),
                json!([{
                    "match": { "session": "^s1$", "src": "demo-shot" },
                    "url": format!("http://127.0.0.1:{mock_port}/annotation")
                }])
                .to_string(),
            )
            .unwrap();
        },
        &[],
    );

    let cfg = gw.get("/api/annotation-live");
    assert_eq!(cfg.status, 200, "{}", cfg.text());
    assert_eq!(cfg.json()["targets"].as_array().unwrap().len(), 1);

    let miss = gw.post(
        "/api/annotation-live",
        Some(r#"{"sessionId":"other","src":"demo-shot.png","kind":"point"}"#),
    );
    assert_eq!(miss.status, 200, "{}", miss.text());
    assert_eq!(
        miss.json(),
        json!({ "ok": true, "relayed": 0, "results": [] })
    );

    let hit = gw.post(
        "/api/annotation-live",
        Some(r#"{"sessionId":"s1","src":"demo-shot.png","width":800,"height":600,"kind":"point","a":{"x":10,"y":20}}"#),
    );
    assert_eq!(hit.status, 200, "{}", hit.text());
    assert_eq!(
        hit.json(),
        json!({
            "ok": true,
            "relayed": 1,
            "results": [{ "ok": true, "refresh": true, "text": "relayed ok" }]
        })
    );
    let (req_line, _, body) = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("mock received relay");
    assert!(req_line.starts_with("POST /annotation "), "{req_line}");
    let body_json: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body_json["sessionId"], json!("s1"));
    assert_eq!(body_json["width"], json!(800));
}

#[test]
fn standalone_event_engine_executes_webhook_and_records_runs() {
    let (mock_port, rx) = spawn_mock_http_server(r#"{"received":true}"#);
    let gw = StandaloneGateway::start(
        "standalone-engine-e2e",
        |_| {},
        &[("MULTICC_EVENT_WEBHOOK_ALLOW_PRIVATE", "1")],
    );

    // Rule 1: webhook on `task.achieved` with `once: true`.
    let webhook_rule = gw.post(
        "/api/event-rules",
        Some(
            &json!({
                "name": "achieve-hook",
                "on": ["task.achieved"],
                "once": true,
                "action": {
                    "kind": "webhook",
                    "url": format!("http://127.0.0.1:{mock_port}/hook")
                }
            })
            .to_string(),
        ),
    );
    assert_eq!(webhook_rule.status, 200, "{}", webhook_rule.text());
    let webhook_rule_id = webhook_rule.json()["id"].as_str().unwrap().to_string();

    // Rule 2: notify on `task.done` alias (expands to task.achieved + task.needs_interaction).
    let notify_rule = gw.post(
        "/api/event-rules",
        Some(
            &json!({
                "name": "done-notify",
                "on": ["task.done"],
                "action": { "kind": "notify", "message": "all done" }
            })
            .to_string(),
        ),
    );
    assert_eq!(notify_rule.status, 200, "{}", notify_rule.text());
    let notify_rule_id = notify_rule.json()["id"].as_str().unwrap().to_string();

    // Emit manual test event `task.achieved`.
    let emit = gw.post(
        "/api/events/test",
        Some(r#"{"type":"task.achieved","goal":"ship rust engine","goalState":"achieved"}"#),
    );
    assert_eq!(emit.status, 200, "{}", emit.text());
    let event_id = emit.json()["eventId"].as_str().unwrap().to_string();

    // Verify local mock webhook server actually received the HTTP POST!
    let (req_line, headers, body) = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("webhook POST received");
    assert!(req_line.starts_with("POST /hook "), "{req_line}");
    let header_val = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    };
    assert_eq!(header_val("x-multicc-event"), Some("task.achieved"));
    assert_eq!(header_val("x-multicc-event-id"), Some(event_id.as_str()));
    assert!(header_val("x-multicc-timestamp").is_some());
    let hook_body: Value = serde_json::from_str(&body).expect("webhook JSON body");
    assert_eq!(hook_body["type"], json!("task.achieved"));
    assert_eq!(hook_body["eventId"], json!(event_id));
    assert_eq!(hook_body["data"]["goal"], json!("ship rust engine"));

    // Poll `GET /api/events/recent` until both runs are recorded.
    let deadline = Instant::now() + Duration::from_secs(10);
    let recent = loop {
        let resp = gw.get("/api/events/recent");
        assert_eq!(resp.status, 200, "{}", resp.text());
        let body = resp.json();
        let runs = body["runs"].as_array().unwrap();
        let has_hook = runs
            .iter()
            .any(|r| r["ruleId"] == json!(webhook_rule_id) && r["ok"] == json!(true));
        let has_notify = runs
            .iter()
            .any(|r| r["ruleId"] == json!(notify_rule_id) && r["ok"] == json!(true));
        if has_hook && has_notify {
            break body;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for runs: {body}"
        );
        std::thread::sleep(Duration::from_millis(30));
    };

    let runs = recent["runs"].as_array().unwrap();
    let hook_run = runs
        .iter()
        .find(|r| r["ruleId"] == json!(webhook_rule_id))
        .unwrap();
    assert_eq!(hook_run["eventId"], json!(event_id));
    assert_eq!(hook_run["type"], json!("webhook"));
    assert_eq!(hook_run["status"], json!("ok"));
    assert!(hook_run["runId"].as_str().is_some());
    assert!(hook_run["durationMs"].as_u64().is_some());
    assert_eq!(hook_run["error"], Value::Null);

    // Verify `once: true` rule auto-disabled after firing.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let rules = gw.get("/api/event-rules").json();
        let stored = rules["rules"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == json!(webhook_rule_id))
            .unwrap();
        if stored["enabled"] == json!(false) && stored["firedAt"].as_i64().is_some() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "once rule did not disable: {stored}"
        );
        std::thread::sleep(Duration::from_millis(30));
    }
}

#[test]
fn standalone_event_engine_blocks_private_webhook_by_default() {
    let gw = StandaloneGateway::start("standalone-ssrf-block", |_| {}, &[]);

    let created = gw.post(
        "/api/event-rules",
        Some(r#"{"name":"ssrf","on":["task.achieved"],"action":{"kind":"webhook","url":"http://127.0.0.1:9/blocked"}}"#),
    );
    assert_eq!(created.status, 200, "{}", created.text());
    let rule_id = created.json()["id"].as_str().unwrap().to_string();

    let emit = gw.post("/api/events/test", Some(r#"{"type":"task.achieved"}"#));
    assert_eq!(emit.status, 200, "{}", emit.text());

    let deadline = Instant::now() + Duration::from_secs(10);
    let run = loop {
        let body = gw.get("/api/events/recent").json();
        if let Some(found) = body["runs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["ruleId"] == json!(rule_id))
            .cloned()
        {
            break found;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for blocked webhook run: {body}"
        );
        std::thread::sleep(Duration::from_millis(30));
    };
    assert_eq!(run["ok"], json!(false));
    assert_eq!(run["status"], json!("error"));
    assert_eq!(run["error"], json!("private address blocked"));
}

#[test]
fn standalone_events_catalog_recent_triggers_and_options() {
    let gw = StandaloneGateway::start("standalone-catalog-options", |_| {}, &[]);

    let catalog = gw.get("/api/events/catalog");
    assert_eq!(catalog.status, 200, "{}", catalog.text());
    assert!(catalog.json()["events"].is_array());

    let triggers = gw.get("/api/event-triggers");
    assert_eq!(triggers.status, 200, "{}", triggers.text());
    assert!(triggers.json()["items"].is_array());

    let bad_event = gw.post("/api/events/test", Some(r#"{"type":"unknown.event"}"#));
    assert_eq!(bad_event.status, 400, "{}", bad_event.text());

    assert_eq!(
        gw.options("/api/events/catalog").header("allow"),
        Some("GET,HEAD")
    );
    assert_eq!(
        gw.options("/api/event-rules").header("allow"),
        Some("GET,HEAD,POST")
    );
    assert_eq!(
        gw.options("/api/event-rules/r1").header("allow"),
        Some("PUT,DELETE")
    );
    assert_eq!(
        gw.options("/api/annotation-live").header("allow"),
        Some("GET,HEAD,POST")
    );
}
