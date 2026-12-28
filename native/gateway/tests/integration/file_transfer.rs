//! Pure-Rust (`--no-node`) integration coverage for `GET|HEAD|OPTIONS /api/files`
//! and `POST|OPTIONS /api/upload`.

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

fn unique(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "multicc-gateway-file-transfer-{}-{tag}-{nanos}",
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
        let tmp = dir.join("tmp");
        for path in [&dir, &data, &home, &tmp] {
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
            .env("USERPROFILE", &home)
            .env("TMPDIR", &tmp)
            .env("TEMP", &tmp)
            .env("TMP", &tmp)
            .env("MULTICC_DATA_DIR", &data)
            .env("MULTICC_LAN_DISCOVERY", "0")
            .env("MULTICC_HIBERNATION_DISABLED", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log));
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

    fn exchange(&self, method: &str, url: &str, head: &[(&str, &str)], body: &[u8]) -> Response {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut raw = format!(
            "{method} {url} HTTP/1.1\r\nHost: localhost\r\nX-Access-Token: {TOKEN}\r\nConnection: close\r\n"
        );
        for (name, value) in head {
            raw.push_str(&format!("{name}: {value}\r\n"));
        }
        if !body.is_empty() {
            raw.push_str(&format!("Content-Length: {}\r\n", body.len()));
        }
        raw.push_str("\r\n");
        let mut wire = raw.into_bytes();
        wire.extend_from_slice(body);
        stream.write_all(&wire).unwrap();
        let mut reply = Vec::new();
        stream.read_to_end(&mut reply).unwrap();
        let split = reply
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .unwrap_or(reply.len());
        let head_str = String::from_utf8_lossy(&reply[..split]);
        let body_bytes = if split + 4 <= reply.len() {
            &reply[split + 4..]
        } else {
            &[]
        };
        let mut lines = head_str.lines();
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

    fn get(&self, url: &str) -> Response {
        self.exchange("GET", url, &[], &[])
    }

    fn head(&self, url: &str) -> Response {
        self.exchange("HEAD", url, &[], &[])
    }

    fn options(&self, url: &str) -> Response {
        self.exchange("OPTIONS", url, &[], &[])
    }

    fn post_file(&self, filename: &str, mime: &str, data: &[u8], boundary: &str) -> Response {
        let mut body = Vec::new();
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: {mime}\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(data);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let content_type = format!("multipart/form-data; boundary={boundary}");
        self.exchange(
            "POST",
            "/api/upload",
            &[("Content-Type", content_type.as_str())],
            &body,
        )
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        common::terminate_gateway_child(&mut self.child);
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn encode_query(path: &str) -> String {
    let mut out = String::new();
    for b in path.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(b as char);
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[test]
fn files_lists_directory_entries_parent_head_and_errors() {
    let gateway = Gateway::start("files");
    let sample = gateway.dir.join("workspace");
    fs::create_dir_all(sample.join("sub")).unwrap();
    fs::write(sample.join("hello.txt"), "hello world").unwrap();

    let url = format!(
        "/api/files?path={}",
        encode_query(&sample.to_string_lossy())
    );
    let listed = gateway.get(&url);
    assert_eq!(listed.status, 200, "{}", listed.body);
    let body = listed.json();
    assert_eq!(body["path"], sample.to_string_lossy().as_ref());
    assert_eq!(body["parent"], gateway.dir.to_string_lossy().as_ref());
    let items = body["files"].as_array().expect("files array");
    assert!(items
        .iter()
        .any(|item| item["name"] == "sub" && item["isDir"] == true));
    assert!(items
        .iter()
        .any(|item| item["name"] == "hello.txt" && item["isDir"] == false));

    let head = gateway.head(&url);
    assert_eq!(head.status, 200);
    assert!(head.body.is_empty());

    let opt = gateway.options("/api/files");
    assert_eq!(opt.status, 200);
    assert_eq!(opt.header("allow"), Some("GET,HEAD"));

    // Non-existent path returns 400.
    let missing = gateway.get(&format!(
        "/api/files?path={}",
        encode_query(&gateway.dir.join("does-not-exist").to_string_lossy())
    ));
    assert_eq!(missing.status, 400, "{}", missing.body);

    // Repeated array query triggers the Express handler type error (500).
    let repeated = gateway.get("/api/files?path=a&path=b");
    assert_eq!(repeated.status, 500, "{}", repeated.body);
}

#[test]
fn upload_stores_file_validates_missing_part_and_options() {
    let gateway = Gateway::start("upload");

    let opt = gateway.options("/api/upload");
    assert_eq!(opt.status, 200);
    assert_eq!(opt.header("allow"), Some("POST"));

    let uploaded = gateway.post_file("report.txt", "text/plain", b"hello upload", "bound123");
    assert_eq!(uploaded.status, 200, "{}", uploaded.body);
    let body = uploaded.json();
    assert_eq!(body["name"], "report.txt");
    let saved_path = PathBuf::from(body["path"].as_str().expect("saved path"));
    assert_eq!(fs::read(&saved_path).unwrap(), b"hello upload");

    // Non-multipart POST returns 400 (no file uploaded).
    let empty = gateway.exchange(
        "POST",
        "/api/upload",
        &[("Content-Type", "application/json")],
        b"{}",
    );
    assert_eq!(empty.status, 400, "{}", empty.body);
    assert!(empty.json()["error"].is_string());
}
