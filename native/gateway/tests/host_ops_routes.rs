#![recursion_limit = "256"]

//! Pure-Rust (`--no-node`) integration coverage for the host-and-system-operations
//! route cluster: settings, skill-sync, ops-terminal, update status, doctor runs,
//! and internal execution-slot guards.

mod common;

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
        "multicc-gateway-host-ops-{}-{tag}-{nanos}",
        std::process::id()
    ))
}

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

struct Response {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl Response {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|error| {
            panic!(
                "not JSON ({error}): status={} body={:?}",
                self.status, self.body
            )
        })
    }
}

struct Gateway {
    dir: PathBuf,
    port: u16,
    child: Child,
}

impl Gateway {
    fn start(tag: &str, setup: impl FnOnce(&PathBuf, &PathBuf)) -> Self {
        let dir = unique(tag);
        let data = dir.join("data");
        let home = dir.join("home");
        for path in [&dir, &data, &home] {
            fs::create_dir_all(path).unwrap();
        }
        setup(&dir, &data);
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
        let mut gateway = Self { dir, port, child };
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            if let Ok(Some(status)) = gateway.child.try_wait() {
                panic!("gateway exited early ({status})\n{}", gateway.log());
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
                        return gateway;
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("gateway never became ready\n{}", gateway.log());
    }

    fn log(&self) -> String {
        fs::read_to_string(self.dir.join("gateway.log")).unwrap_or_default()
    }

    fn exchange(&self, method: &str, url: &str, body: Option<&Value>) -> Response {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let bytes = body.map(|v| v.to_string()).unwrap_or_default();
        let mut raw = format!(
            "{method} {url} HTTP/1.1\r\nHost: localhost\r\nX-Access-Token: {TOKEN}\r\nConnection: close\r\n"
        );
        if body.is_some() {
            raw.push_str("Content-Type: application/json\r\n");
            raw.push_str(&format!("Content-Length: {}\r\n", bytes.len()));
        }
        raw.push_str("\r\n");
        raw.push_str(&bytes);
        stream.write_all(raw.as_bytes()).unwrap();
        let mut reply = Vec::new();
        stream.read_to_end(&mut reply).unwrap();
        let split = reply
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .unwrap_or(reply.len());
        let head = String::from_utf8_lossy(&reply[..split]);
        let body_bytes = if split + 4 <= reply.len() {
            &reply[split + 4..]
        } else {
            &[]
        };
        let mut lines = head.lines();
        let status = lines
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|code| code.parse().ok())
            .unwrap_or(0);
        let headers = lines
            .filter_map(|line| {
                let (k, v) = line.split_once(':')?;
                Some((k.trim().to_ascii_lowercase(), v.trim().to_string()))
            })
            .collect();
        Response {
            status,
            headers,
            body: String::from_utf8_lossy(body_bytes).into_owned(),
        }
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        common::terminate_gateway_child(&mut self.child);
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn host_ops_reads_doctor_guards_and_options() {
    let gateway = Gateway::start("host-ops-core", |_dir, data| {
        fs::write(
            data.join("sessions.json"),
            json!([
                {"id": "pub-1", "kind": "chat", "label": "Public"},
                {"id": "slot-1", "kind": "chat", "label": "Internal", "taskExecutionSlot": true}
            ])
            .to_string(),
        )
        .unwrap();
    });

    // Ops env & ops-run status.
    let env = gateway.exchange("GET", "/api/system/ops-env", None);
    assert_eq!(env.status, 200, "{}", env.body);
    assert!(env.json().is_object());

    let run = gateway.exchange("GET", "/api/system/ops-run?from=0", None);
    assert_eq!(run.status, 200, "{}", run.body);
    assert!(run.json().is_object());

    // Skill sync status & update status.
    let skill = gateway.exchange("GET", "/api/skill-sync/status", None);
    assert_eq!(skill.status, 200, "{}", skill.body);
    assert!(skill.json().is_object());

    let update = gateway.exchange("GET", "/api/update/status", None);
    assert_eq!(update.status, 200, "{}", update.body);
    assert!(update.json().is_object());

    // Doctor list for public session succeeds; internal execution slot is 404 (even on OPTIONS).
    let doc_list = gateway.exchange("GET", "/api/sessions/pub-1/doctor", None);
    assert_eq!(doc_list.status, 200, "{}", doc_list.body);
    assert!(doc_list.json()["runs"].is_array());

    let slot_get = gateway.exchange("GET", "/api/sessions/slot-1/doctor", None);
    assert_eq!(slot_get.status, 404, "{}", slot_get.body);

    let slot_opt = gateway.exchange("OPTIONS", "/api/sessions/slot-1/doctor", None);
    assert_eq!(slot_opt.status, 404, "{}", slot_opt.body);

    // Unknown doctor runs return 404.
    let missing_doc = gateway.exchange("GET", "/api/doctor/runs/no-such-run", None);
    assert_eq!(missing_doc.status, 404, "{}", missing_doc.body);
    assert_eq!(missing_doc.json()["error"], "doctor run not found");

    let missing_env_doc = gateway.exchange("GET", "/api/system/env-doctor/no-such-run", None);
    assert_eq!(missing_env_doc.status, 404, "{}", missing_env_doc.body);
    assert_eq!(missing_env_doc.json()["code"], "NOT_FOUND");

    // OPTIONS Allow headers.
    assert_eq!(
        gateway
            .exchange("OPTIONS", "/api/system/ops-run", None)
            .header("allow"),
        Some("GET,HEAD,POST")
    );
    assert_eq!(
        gateway
            .exchange("OPTIONS", "/api/sessions/pub-1/doctor", None)
            .header("allow"),
        Some("POST,GET,HEAD")
    );
}

#[test]
fn standalone_access_token_task_attribution_and_codex_proxy_trace_work_without_node() {
    let dir = unique("standalone-settings");
    let data = dir.join("data");
    let home = dir.join("home");
    let empty_path = dir.join("empty-path");
    for path in [&dir, &data, &home, &empty_path] {
        fs::create_dir_all(path).unwrap();
    }
    let port = free_port();
    let log_path = dir.join("gateway.log");
    let log = fs::File::create(&log_path).unwrap();
    let mut cmd = Command::new(GATEWAY_BIN);
    cmd.arg("serve")
        .arg("--cwd")
        .arg(&dir)
        .env_clear()
        .env("PATH", &empty_path)
        .env("PORT", port.to_string())
        .env("ACCESS_TOKEN", TOKEN)
        .env("HOME", &home)
        .env("TMPDIR", &home)
        .env("MULTICC_DATA_DIR", &data)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(log));
    common::configure_gateway_command(&mut cmd);
    let _child = common::ChildGuard::new(cmd.spawn().expect("spawn standalone multicc-gateway"));

    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }

    let request = |method: &str, path: &str, token: &str, body: Option<&Value>| -> Response {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect gateway");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let bytes = body.map(|v| v.to_string()).unwrap_or_default();
        let mut raw = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Access-Token: {token}\r\nConnection: close\r\n"
        );
        if body.is_some() {
            raw.push_str("Content-Type: application/json\r\n");
            raw.push_str(&format!("Content-Length: {}\r\n", bytes.len()));
        }
        raw.push_str("\r\n");
        raw.push_str(&bytes);
        stream.write_all(raw.as_bytes()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        let (head, body) = response.split_once("\r\n\r\n").unwrap_or((&response, ""));
        let mut lines = head.lines();
        let status = lines
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|code| code.parse::<u16>().ok())
            .unwrap_or(0);
        let headers = lines
            .filter_map(|line| {
                let (k, v) = line.split_once(':')?;
                Some((k.trim().to_ascii_lowercase(), v.trim().to_owned()))
            })
            .collect();
        Response {
            status,
            headers,
            body: body.to_owned(),
        }
    };

    // 1. GET /api/debug/codex-proxy-trace (no 503!)
    let trace = request("GET", "/api/debug/codex-proxy-trace?limit=10", TOKEN, None);
    assert_eq!(trace.status, 200, "trace body: {}", trace.body);
    assert!(trace.json()["entries"].is_array());

    // 2. GET & POST /api/settings/task-attribution
    let initial_attr = request("GET", "/api/settings/task-attribution", TOKEN, None);
    assert_eq!(initial_attr.status, 200);
    assert_eq!(initial_attr.json()["mode"], json!("suggest"));

    let bad_attr = request(
        "POST",
        "/api/settings/task-attribution",
        TOKEN,
        Some(&json!({ "mode": "bogus" })),
    );
    assert_eq!(bad_attr.status, 400);

    let set_attr = request(
        "POST",
        "/api/settings/task-attribution",
        TOKEN,
        Some(&json!({ "mode": "auto" })),
    );
    assert_eq!(set_attr.status, 200, "attr body: {}", set_attr.body);
    assert_eq!(set_attr.json()["ok"], json!(true));
    assert_eq!(set_attr.json()["mode"], json!("auto"));
    assert!(data.join("task-attribution.json").is_file());

    let updated_attr = request("GET", "/api/settings/task-attribution", TOKEN, None);
    assert_eq!(updated_attr.status, 200);
    assert_eq!(updated_attr.json()["mode"], json!("auto"));

    // 3. POST /api/settings/access-token + verify rotation in app.auth & .env
    let masked_bad = request(
        "POST",
        "/api/settings/access-token",
        TOKEN,
        Some(&json!({ "token": "****en-1" })),
    );
    assert_eq!(masked_bad.status, 400);

    let rotate = request(
        "POST",
        "/api/settings/access-token",
        TOKEN,
        Some(&json!({ "token": "rotated-token-99" })),
    );
    assert_eq!(rotate.status, 200, "rotate body: {}", rotate.body);
    assert_eq!(rotate.json(), json!({ "ok": true, "hasToken": true }));

    let env_text = fs::read_to_string(dir.join(".env")).unwrap();
    assert!(env_text.contains("ACCESS_TOKEN=rotated-token-99"));

    let token_info = request(
        "GET",
        "/api/settings/access-token",
        "rotated-token-99",
        None,
    );
    assert_eq!(token_info.status, 200);
    assert_eq!(token_info.json()["hasToken"], json!(true));
    assert_eq!(token_info.json()["masked"], json!("****n-99"));

    drop(_child);
    let _ = fs::remove_dir_all(&dir);
}
