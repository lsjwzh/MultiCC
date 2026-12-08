#![recursion_limit = "256"]

//! Pure-Rust (`--no-node`) integration coverage for sharing, machines, and
//! workspaces routes.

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
const EXTERNAL_IP: &str = "203.0.113.9";

fn unique(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "multicc-gateway-share-machines-{}-{tag}-{nanos}",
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

    fn exchange(
        &self,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<&str>,
    ) -> Response {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let payload = body.unwrap_or("");
        let mut raw =
            format!("{method} {url} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n");
        for (name, value) in headers {
            raw.push_str(&format!("{name}: {value}\r\n"));
        }
        if body.is_some() {
            raw.push_str("Content-Type: application/json\r\n");
            raw.push_str(&format!("Content-Length: {}\r\n", payload.len()));
        }
        raw.push_str("\r\n");
        raw.push_str(payload);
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
fn machines_reads_cross_site_guard_limit_and_options() {
    let gateway = Gateway::start("machines", |_, _| {});
    let authed = [("X-Access-Token", TOKEN)];

    let list = gateway.exchange("GET", "/api/machines", &authed, None);
    assert_eq!(list.status, 200, "{}", list.body);
    assert_eq!(list.header("cache-control"), Some("no-store"));
    assert!(list.json()["machines"].is_array());

    let self_info = gateway.exchange("GET", "/api/machines/self", &authed, None);
    assert_eq!(self_info.status, 200, "{}", self_info.body);
    assert!(self_info.json()["id"].is_string());

    let grants = gateway.exchange("GET", "/api/machines/grants", &authed, None);
    assert_eq!(grants.status, 200, "{}", grants.body);
    assert!(grants.json()["grants"].is_array());

    // Cross-site refusal on /api/machines.
    let cross = gateway.exchange(
        "GET",
        "/api/machines",
        &[("X-Access-Token", TOKEN), ("Sec-Fetch-Site", "cross-site")],
        None,
    );
    assert_eq!(cross.status, 403, "{}", cross.body);
    assert_eq!(cross.json()["code"], "machine_cross_site_denied");

    // 16KB body limit on machines routes.
    let big = format!(r#"{{"name":"{}"}}"#, "x".repeat(20 * 1024));
    let too_large = gateway.exchange("POST", "/api/machines", &authed, Some(&big));
    assert_eq!(too_large.status, 413, "{}", too_large.body);

    // OPTIONS Allow headers.
    assert_eq!(
        gateway
            .exchange("OPTIONS", "/api/machines/connection", &authed, None)
            .header("allow"),
        Some("DELETE,PATCH")
    );
}

#[test]
fn share_lifecycle_public_bypass_and_execution_slot_guard() {
    let gateway = Gateway::start("shares", |dir, data| {
        let public = dir.join("public");
        fs::create_dir_all(&public).unwrap();
        fs::write(
            public.join("chat.html"),
            "<!doctype html><html>share</html>",
        )
        .unwrap();
        fs::write(
            data.join("sessions.json"),
            json!([
                {"id": "s-share", "kind": "chat", "cli": "claude", "label": "Shared Session"},
                {"id": "s-slot", "kind": "chat", "cli": "claude", "label": "Internal", "taskExecutionSlot": true}
            ])
            .to_string(),
        )
        .unwrap();
    });
    let authed = [("X-Access-Token", TOKEN)];
    let external_no_auth = [("X-Forwarded-For", EXTERNAL_IP)];

    // Internal execution slot is 404.
    let slot = gateway.exchange("GET", "/api/sessions/s-slot/shares", &authed, None);
    assert_eq!(slot.status, 404, "{}", slot.body);

    // Create a share for s-share.
    let created = gateway.exchange(
        "POST",
        "/api/sessions/s-share/share",
        &authed,
        Some(&json!({}).to_string()),
    );
    assert_eq!(created.status, 200, "{}", created.body);
    let share_token = created.json()["token"]
        .as_str()
        .expect("share token")
        .to_string();

    // List shares.
    let listed = gateway.exchange("GET", "/api/sessions/s-share/shares", &authed, None);
    assert_eq!(listed.status, 200, "{}", listed.body);
    assert_eq!(listed.json()["shares"].as_array().unwrap().len(), 1);

    // Public share page & entry bypass auth from external peer.
    let page = gateway.exchange(
        "GET",
        &format!("/share/{share_token}"),
        &external_no_auth,
        None,
    );
    assert_eq!(page.status, 200, "{}", page.body);
    assert!(page.body.contains("share"));

    let entry = gateway.exchange(
        "GET",
        &format!("/api/share/{share_token}/entry"),
        &external_no_auth,
        None,
    );
    assert_eq!(entry.status, 200, "{}", entry.body);

    // Revoke share.
    let revoked = gateway.exchange(
        "DELETE",
        &format!("/api/sessions/s-share/share/{share_token}"),
        &authed,
        None,
    );
    assert_eq!(revoked.status, 200, "{}", revoked.body);

    let after = gateway.exchange("GET", "/api/sessions/s-share/shares", &authed, None);
    assert_eq!(after.status, 200);
    assert_eq!(after.json()["shares"], json!([]));
}

#[test]
fn standalone_workspaces_overview_and_sweep_work_without_node() {
    let dir = unique("standalone-workspaces");
    let data = dir.join("data");
    let home = dir.join("home");
    let empty_path = dir.join("empty-path");
    for path in [&dir, &data, &home, &empty_path] {
        fs::create_dir_all(path).unwrap();
    }
    let port = free_port();
    let log = fs::File::create(dir.join("gateway.log")).unwrap();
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

    let request = |method: &str, path: &str, body: Option<&Value>| -> (u16, Value) {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect gateway");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let bytes = body.map(|v| v.to_string()).unwrap_or_default();
        let mut raw = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Access-Token: {TOKEN}\r\nConnection: close\r\n"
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
        let (head, body_text) = response.split_once("\r\n\r\n").unwrap_or((&response, ""));
        let status = head
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|code| code.parse::<u16>().ok())
            .unwrap_or(0);
        let parsed: Value = serde_json::from_str(body_text).unwrap_or_else(|e| {
            panic!("expected JSON ({e}), status={status}, body={body_text:?}");
        });
        (status, parsed)
    };

    let (status, overview) = request("GET", "/api/workspaces/overview", None);
    assert_eq!(status, 200, "overview: {overview}");
    assert_eq!(overview["totals"]["awake"], json!(0));
    assert_eq!(overview["totals"]["hibernated"], json!(0));
    assert!(overview["directories"].is_array());
    assert!(overview["removedIgnoredAudit"].is_array());

    let (sweep_status, swept) = request("POST", "/api/workspaces/sweep", Some(&json!({})));
    assert_eq!(sweep_status, 200, "sweep: {swept}");
    assert_eq!(swept["ok"], json!(true));
    assert_eq!(swept["sweep"]["ok"], json!(true));
    assert_eq!(swept["orphans"], Value::Null);

    let (orphan_status, swept_orphans) =
        request("POST", "/api/workspaces/sweep?orphans=1", Some(&json!({})));
    assert_eq!(orphan_status, 200, "sweep orphans: {swept_orphans}");
    assert!(swept_orphans["orphans"].is_object());

    drop(_child);
    let _ = fs::remove_dir_all(&dir);
}
