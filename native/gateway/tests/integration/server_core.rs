//! Pure-Rust (`--no-node`) integration coverage for server-core routes:
//! `GET|HEAD /healthz`, `/readyz`, `/metrics`, and
//! `GET|HEAD /api/repo-operations/:operationId`.

use crate::common;

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

const GATEWAY_BIN: &str = env!("CARGO_BIN_EXE_multicc-gateway");
const TOKEN: &str = "secret-token-1";
const EXTERNAL_IP: &str = "203.0.113.9";
const METRICS_CONTENT_TYPE: &str = "text/plain; charset=utf-8; version=0.0.4";

fn unique(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "multicc-gateway-server-core-{}-{tag}-{nanos}",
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

    fn exchange(&self, method: &str, url: &str, headers: &[(&str, &str)]) -> Response {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut raw =
            format!("{method} {url} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n");
        for (name, value) in headers {
            raw.push_str(&format!("{name}: {value}\r\n"));
        }
        raw.push_str("\r\n");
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
fn public_probes_metrics_repo_operations_and_auth_boundaries() {
    let gateway = Gateway::start("core");
    let external_no_auth = [("X-Forwarded-For", EXTERNAL_IP)];
    let external_authed = [("X-Forwarded-For", EXTERNAL_IP), ("X-Access-Token", TOKEN)];

    // Public probes succeed without auth even from an external peer.
    let health = gateway.exchange("GET", "/healthz", &external_no_auth);
    assert_eq!(health.status, 200, "{}", health.body);
    assert_eq!(health.header("cache-control"), Some("no-store"));
    let health_json = health.json();
    assert_eq!(health_json["status"], "ok");
    assert!(health_json["uptimeSeconds"].is_u64());
    assert!(health_json["requestId"].is_string());

    let ready = gateway.exchange("GET", "/readyz", &external_no_auth);
    assert_eq!(ready.status, 200, "{}", ready.body);
    assert_eq!(ready.header("cache-control"), Some("no-store"));
    assert_eq!(ready.json()["status"], "ready");

    let head_health = gateway.exchange("HEAD", "/healthz", &external_no_auth);
    assert_eq!(head_health.status, 200);
    assert!(head_health.body.is_empty());

    // /metrics (non-/api/ path -> 302 login redirect) and /api/repo-operations (401)
    // require authentication from external peers.
    let unauth_metrics = gateway.exchange("GET", "/metrics", &external_no_auth);
    assert_eq!(unauth_metrics.status, 302);

    let metrics = gateway.exchange("GET", "/metrics", &external_authed);
    assert_eq!(metrics.status, 200, "{}", metrics.body);
    assert_eq!(metrics.header("content-type"), Some(METRICS_CONTENT_TYPE));
    assert!(metrics.body.contains("multicc_ready 1"), "{}", metrics.body);
    assert!(
        metrics.body.contains("multicc_ws_clients "),
        "{}",
        metrics.body
    );

    let head_metrics = gateway.exchange("HEAD", "/metrics", &external_authed);
    assert_eq!(head_metrics.status, 200);
    assert!(head_metrics.body.is_empty());

    // Unknown repo operation returns 404; invalid percent-encoding returns 400.
    let unauth_op = gateway.exchange("GET", "/api/repo-operations/op-1", &external_no_auth);
    assert!(
        unauth_op.status == 401 || unauth_op.status == 403,
        "expected auth refusal, got {}: {}",
        unauth_op.status,
        unauth_op.body
    );

    let missing_op = gateway.exchange("GET", "/api/repo-operations/op-missing", &external_authed);
    assert_eq!(missing_op.status, 404, "{}", missing_op.body);
    assert_eq!(missing_op.json()["error"], "operation not found");

    let bad_param = gateway.exchange("GET", "/api/repo-operations/%E0%A4%A", &external_authed);
    assert_eq!(bad_param.status, 400, "{}", bad_param.body);

    // OPTIONS Allow headers.
    for (path, headers) in [
        ("/healthz", &external_no_auth[..]),
        ("/readyz", &external_no_auth[..]),
        ("/metrics", &external_authed[..]),
        ("/api/repo-operations/op-1", &external_authed[..]),
    ] {
        let opt = gateway.exchange("OPTIONS", path, headers);
        assert_eq!(opt.status, 200, "{path}");
        assert_eq!(opt.header("allow"), Some("GET,HEAD"), "{path}");
    }
}
