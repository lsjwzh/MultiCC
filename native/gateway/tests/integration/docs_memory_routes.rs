//! Pure-Rust (`--no-node`) integration coverage for the sixteen docs / memory /
//! memo / directory-events routes.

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
        "multicc-gateway-docs-memory-{}-{tag}-{nanos}",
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
fn docs_registry_crud_and_options() {
    let gateway = Gateway::start("docs", |_, _| {});

    let list0 = gateway.exchange("GET", "/api/docs-registry", None);
    assert_eq!(list0.status, 200, "{}", list0.body);
    assert_eq!(list0.json(), json!([]));

    // Register a doc entry.
    let created = gateway.exchange(
        "POST",
        "/api/docs-registry",
        Some(&json!({
            "kind": "doc",
            "title": "Design Spec",
            "url": "https://example.com/spec"
        })),
    );
    assert_eq!(created.status, 201, "{}", created.body);
    let created_json = created.json();
    let id = created_json["id"].as_str().expect("entry id").to_string();
    assert_eq!(created_json["title"], "Design Spec");

    // Patch title.
    let patched = gateway.exchange(
        "PATCH",
        &format!("/api/docs-registry/{id}"),
        Some(&json!({ "title": "Updated Spec" })),
    );
    assert_eq!(patched.status, 200, "{}", patched.body);
    assert_eq!(patched.json()["title"], "Updated Spec");

    // List reflects update.
    let list1 = gateway.exchange("GET", "/api/docs-registry", None);
    assert_eq!(list1.status, 200);
    assert_eq!(list1.json().as_array().unwrap().len(), 1);
    assert_eq!(list1.json()[0]["title"], "Updated Spec");

    // Log on missing entry returns 404.
    let missing_log = gateway.exchange("GET", "/api/docs-registry/missing-id/log", None);
    assert_eq!(missing_log.status, 404);

    // Delete entry.
    let deleted = gateway.exchange("DELETE", &format!("/api/docs-registry/{id}"), None);
    assert_eq!(deleted.status, 200, "{}", deleted.body);
    assert_eq!(deleted.json()["ok"], true);

    let list2 = gateway.exchange("GET", "/api/docs-registry", None);
    assert_eq!(list2.status, 200);
    assert_eq!(list2.json(), json!([]));

    // OPTIONS Allow headers.
    assert_eq!(
        gateway
            .exchange("OPTIONS", "/api/docs-registry", None)
            .header("allow"),
        Some("GET,HEAD,POST")
    );
    assert_eq!(
        gateway
            .exchange("OPTIONS", "/api/docs-registry/d1", None)
            .header("allow"),
        Some("PATCH,DELETE")
    );
}

#[test]
fn memory_browser_memo_and_directory_events() {
    let gateway = Gateway::start("memory-memo", |dir, data| {
        let project = dir.join("proj");
        fs::create_dir_all(&project).unwrap();
        fs::write(
            data.join("directories.json"),
            json!([{
                "id": "dir-1",
                "name": "proj",
                "path": project.to_string_lossy()
            }])
            .to_string(),
        )
        .unwrap();
    });

    // Memory tree & graph work natively.
    let tree = gateway.exchange("GET", "/api/memory/tree", None);
    assert_eq!(tree.status, 200, "{}", tree.body);
    assert!(tree.json().is_object());

    let graph = gateway.exchange("GET", "/api/memory/graph", None);
    assert_eq!(graph.status, 200, "{}", graph.body);
    assert!(graph.json()["nodes"].is_array());

    // Invalid rel rejected with 400.
    let bad_rel = gateway.exchange("GET", "/api/memory/file?rel=../escape.md", None);
    assert_eq!(bad_rel.status, 400, "{}", bad_rel.body);

    // PUT -> GET -> HEAD -> DELETE memory file.
    let put = gateway.exchange(
        "PUT",
        "/api/memory/file",
        Some(&json!({ "rel": "notes.md", "content": "# Hello Memory\n" })),
    );
    assert_eq!(put.status, 200, "{}", put.body);

    let got = gateway.exchange("GET", "/api/memory/file?rel=notes.md", None);
    assert_eq!(got.status, 200, "{}", got.body);
    assert_eq!(got.json()["content"], "# Hello Memory\n");

    let head = gateway.exchange("HEAD", "/api/memory/file?rel=notes.md", None);
    assert_eq!(head.status, 200);
    assert!(head.body.is_empty());

    let del = gateway.exchange(
        "DELETE",
        "/api/memory/file?rel=notes.md",
        Some(&json!({ "rel": "notes.md" })),
    );
    assert_eq!(del.status, 200, "{}", del.body);

    // Directory memo GET -> PUT -> GET and directory events GET.
    let memo0 = gateway.exchange("GET", "/api/directories/dir-1/memo", None);
    assert_eq!(memo0.status, 200, "{}", memo0.body);

    let memo_put = gateway.exchange(
        "PUT",
        "/api/directories/dir-1/memo",
        Some(&json!({ "text": "remember to test" })),
    );
    assert_eq!(memo_put.status, 200, "{}", memo_put.body);

    let memo1 = gateway.exchange("GET", "/api/directories/dir-1/memo", None);
    assert_eq!(memo1.status, 200, "{}", memo1.body);
    assert_eq!(memo1.json()["text"], "remember to test");

    let missing_memo = gateway.exchange("GET", "/api/directories/no-such-dir/memo", None);
    assert_eq!(missing_memo.status, 404);

    let events = gateway.exchange("GET", "/api/directories/dir-1/events", None);
    assert_eq!(events.status, 200, "{}", events.body);
    assert!(events.json()["events"].is_array());

    // OPTIONS Allow headers.
    assert_eq!(
        gateway
            .exchange("OPTIONS", "/api/memory/file", None)
            .header("allow"),
        Some("GET,HEAD,PUT,DELETE")
    );
    assert_eq!(
        gateway
            .exchange("OPTIONS", "/api/directories/dir-1/memo", None)
            .header("allow"),
        Some("GET,HEAD,PUT")
    );
    assert_eq!(
        gateway
            .exchange("OPTIONS", "/api/directories/dir-1/events", None)
            .header("allow"),
        Some("GET,HEAD")
    );
}
