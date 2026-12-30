//! Pure-Rust (`--no-node`) end-to-end integration tests for cross-machine
//! dispatch endpoints and real-time SSE receipt hub
//! (`native/gateway/src/app/cross_machine_dispatch.rs`).

use crate::common;

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

const GATEWAY_BIN: &str = env!("CARGO_BIN_EXE_multicc-gateway");
const TOKEN: &str = "secret-token-cm-1";

fn unique(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "multicc-gateway-cm-{}-{tag}-{nanos}",
        std::process::id()
    ))
}

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

struct Gateway {
    dir: PathBuf,
    data: PathBuf,
    port: u16,
    child: Child,
}

impl Gateway {
    fn start(tag: &str) -> Self {
        let dir = unique(tag);
        let data = dir.join("data");
        let home = dir.join("home");
        for path in [&dir, &data, &home] {
            fs::create_dir_all(path).unwrap();
        }
        let port = free_port();
        let log = fs::File::create(dir.join("gateway.log")).unwrap();
        let mut command = Command::new(GATEWAY_BIN);
        command
            .arg("serve")
            .arg("--no-node")
            .arg("--cwd")
            .arg(&dir)
            .env_clear()
            .env(
                "PATH",
                std::env::var_os("PATH").unwrap_or_else(|| "/usr/local/bin:/usr/bin:/bin".into()),
            )
            .env("HOST", "127.0.0.1")
            .env("PORT", port.to_string())
            .env("ACCESS_TOKEN", TOKEN)
            .env("HOME", &home)
            .env("MULTICC_DATA_DIR", &data)
            .env("MULTICC_LAN_DISCOVERY", "0")
            .env("MULTICC_HIBERNATION_DISABLED", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log));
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
        let child = command.spawn().expect("spawn --no-node multicc-gateway");
        let mut gw = Self {
            dir,
            data,
            port,
            child,
        };
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            if let Ok(Some(status)) = gw.child.try_wait() {
                panic!("gateway exited early ({status})\n{}", gw.log());
            }
            if let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                if stream
                    .write_all(
                        b"GET /readyz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
                    )
                    .is_ok()
                {
                    let mut buf = Vec::new();
                    let _ = stream.read_to_end(&mut buf);
                    if buf.starts_with(b"HTTP/1.1 200") {
                        return gw;
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("gateway never became ready\n{}", gw.log());
    }

    fn log(&self) -> String {
        fs::read_to_string(self.dir.join("gateway.log")).unwrap_or_default()
    }

    fn pair_grant(&self, owner_id: &str, name: &str) -> (String, String) {
        let root = self.data.to_string_lossy().into_owned();
        let reply = multicc_core::machines::local_operation(
            &root,
            "pair",
            &json!({ "ownerId": owner_id, "name": name }),
        );
        assert_eq!(reply["status"], 200, "pair failed: {reply}");
        let grant = reply["data"]["grant"].as_str().unwrap().to_string();
        let grant_id = reply["data"]["grantId"].as_str().unwrap().to_string();
        (grant, grant_id)
    }

    fn request(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> (u16, Value) {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut raw = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\nContent-Length: {}\r\n",
            self.port,
            body.len()
        );
        for (k, v) in headers {
            raw.push_str(&format!("{k}: {v}\r\n"));
        }
        raw.push_str("\r\n");
        raw.push_str(body);
        stream.write_all(raw.as_bytes()).unwrap();
        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).unwrap();
        let text = String::from_utf8_lossy(&buf);
        let (head, body_str) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
        let status: u16 = head
            .lines()
            .next()
            .unwrap_or("")
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let parsed = serde_json::from_str(body_str).unwrap_or_else(|_| json!({ "raw": body_str }));
        (status, parsed)
    }

    fn open_sse(&self, grant: &str) -> BufReader<TcpStream> {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let req = format!(
            "GET /api/cross-machine/receipts/stream HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAccept: text/event-stream\r\nx-multicc-machine-grant: {grant}\r\n\r\n",
            self.port
        );
        stream.write_all(req.as_bytes()).unwrap();
        let mut reader = BufReader::new(stream);
        let mut status_line = String::new();
        reader.read_line(&mut status_line).unwrap();
        assert!(
            status_line.contains("200"),
            "expected SSE 200, got: {status_line}"
        );
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if line == "\r\n" || line == "\n" || line.is_empty() {
                break;
            }
        }
        reader
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        common::terminate_gateway_child(&mut self.child);
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn cross_machine_gateway_enforces_grant_multihop_targets_sse_and_internal_cap() {
    let gw = Gateway::start("e2e");
    let (grant_a, _grant_a_id) = gw.pair_grant("machine_master_a", "MacBook-A");

    // 1. Access token without x-multicc-machine-grant must be rejected (403 machine_grant_required).
    let (st, body) = gw.request(
        "GET",
        "/api/cross-machine/targets",
        &[("x-access-token", TOKEN)],
        "",
    );
    assert_eq!(st, 403);
    assert_eq!(body["code"], "machine_grant_required");

    // 2. Multi-hop machine_id must be rejected at the front door (400 cross_machine_multihop_denied).
    let (st, body) = gw.request(
        "POST",
        "/api/cross-machine/dispatches",
        &[
            ("x-multicc-machine-grant", &grant_a),
            ("Content-Type", "application/json"),
        ],
        &json!({
            "machine_id": "machine_hop_2",
            "operationId": "op_hop",
            "idempotencyKey": "k1",
            "mode": "async",
            "targetSessionId": "task-1",
            "message": "hello"
        })
        .to_string(),
    );
    assert_eq!(st, 400);
    assert_eq!(body["code"], "cross_machine_multihop_denied");

    // 3. Valid grant succeeds on native targets discovery.
    let (st, body) = gw.request(
        "GET",
        "/api/cross-machine/targets",
        &[("x-multicc-machine-grant", &grant_a)],
        "",
    );
    assert_eq!(st, 200, "{body}");
    assert_eq!(body["ok"], true);
    assert!(body["directories"].is_array());
    assert!(body["sessions"].is_array());

    // 4. Missing dispatch status / cancel / ack return clean native 404/400 (never 503).
    let (st, body) = gw.request(
        "GET",
        "/api/cross-machine/dispatches/op_missing_1",
        &[("x-multicc-machine-grant", &grant_a)],
        "",
    );
    assert_eq!(st, 404, "{body}");

    let (st, body) = gw.request(
        "POST",
        "/api/cross-machine/receipts/ack",
        &[
            ("x-multicc-machine-grant", &grant_a),
            ("Content-Type", "application/json"),
        ],
        &json!({ "operationId": "op_missing_1", "settle": 1 }).to_string(),
    );
    assert!(st == 200 || st == 404, "unexpected ack status {st}: {body}");

    // 5. SSE stream opens cleanly with valid grant.
    let _sse_a = gw.open_sse(&grant_a);

    // 6. Internal event endpoint rejects invalid capability and non-local peer.
    let (st, body) = gw.request(
        "POST",
        "/api/__gateway/cross-machine/event",
        &[
            ("x-multicc-gateway-capability", "wrong-cap"),
            ("Content-Type", "application/json"),
        ],
        &json!({
            "masterMachineId": "machine_master_a",
            "event": "receipt",
            "payload": { "operationId": "op_live_1" }
        })
        .to_string(),
    );
    assert_eq!(st, 403);
    assert_eq!(body["code"], "invalid_capability");

    let (st, body) = gw.request(
        "POST",
        "/api/__gateway/cross-machine/event",
        &[
            ("X-Forwarded-For", "203.0.113.9"),
            ("x-multicc-gateway-capability", "any"),
            ("Content-Type", "application/json"),
        ],
        &json!({
            "masterMachineId": "machine_master_a",
            "event": "receipt",
            "payload": { "operationId": "op_live_1" }
        })
        .to_string(),
    );
    assert_eq!(st, 403);
    assert_eq!(body["code"], "local_only");
}

#[test]
fn cross_machine_session_queue_rescue_endpoints() {
    let gw = Gateway::start("queue-rescue");
    let (grant_a, _grant_a_id) = gw.pair_grant("machine_master_q", "MacBook-Q");

    // 1. The rescue endpoints require the machine grant like every other
    //    cross-machine route (access token alone is not enough).
    let (st, body) = gw.request(
        "GET",
        "/api/cross-machine/session-queue/task-sync-1",
        &[("x-access-token", TOKEN)],
        "",
    );
    assert_eq!(st, 403);
    assert_eq!(body["code"], "machine_grant_required");

    // 2. Queue state is readable with the grant, even for a session the
    //    scheduler has never seen (initial empty schedule).
    let (st, body) = gw.request(
        "GET",
        "/api/cross-machine/session-queue/task-sync-1",
        &[("x-multicc-machine-grant", &grant_a)],
        "",
    );
    assert_eq!(st, 200, "{body}");
    assert_eq!(body["ok"], true);
    assert!(body["queue"].is_object(), "{body}");

    // 3. Actions enforce the same confirmation contract as the local
    //    /api/sessions/:id/queue/action endpoint.
    let (st, body) = gw.request(
        "POST",
        "/api/cross-machine/session-queue/task-sync-1/action",
        &[
            ("x-multicc-machine-grant", &grant_a),
            ("Content-Type", "application/json"),
        ],
        &json!({"action":"insert_queued","entryId":"w1"}).to_string(),
    );
    assert_eq!(st, 409, "{body}");
    assert_eq!(body["code"], "confirmation_required");

    // 4. Unknown actions are rejected exactly like the local endpoint.
    let (st, body) = gw.request(
        "POST",
        "/api/cross-machine/session-queue/task-sync-1/action",
        &[
            ("x-multicc-machine-grant", &grant_a),
            ("Content-Type", "application/json"),
        ],
        &json!({"action":"bogus","confirm":true}).to_string(),
    );
    assert_eq!(st, 400, "{body}");

    // 5. Malformed session ids never match the grant's route claim, so the
    //    front door rejects them before any handler runs.
    let (st, _body) = gw.request(
        "GET",
        "/api/cross-machine/session-queue/bad%20id",
        &[("x-multicc-machine-grant", &grant_a)],
        "",
    );
    assert_eq!(st, 403);
}
