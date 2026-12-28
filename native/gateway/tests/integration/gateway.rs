//! End-to-end tests for the pure-Rust `multicc-gateway` front door.

use crate::common;

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

const GATEWAY_BIN: &str = env!("CARGO_BIN_EXE_multicc-gateway");

fn unique(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "multicc-gateway-test-{}-{tag}-{nanos}",
        std::process::id()
    ))
}

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

struct Gateway {
    dir: PathBuf,
    port: u16,
    child: Child,
}

impl Gateway {
    fn start(tag: &str, extra: &[(&str, String)]) -> Self {
        Self::start_with(tag, extra, false)
    }

    /// Like `start`, but our parent holds the gateway's stdin
    /// (`--stdin-lifeline`); drop `child.stdin` to ask it to stop.
    fn start_with(tag: &str, extra: &[(&str, String)], lifeline: bool) -> Self {
        Self::start_files(tag, extra, &[], lifeline)
    }

    /// Like `start_with`, with `files` written into the package directory
    /// (the gateway's cwd) first.
    fn start_files(
        tag: &str,
        extra: &[(&str, String)],
        files: &[(&str, String)],
        lifeline: bool,
    ) -> Self {
        for _ in 0..5 {
            let mut gateway = Self::spawn(tag, extra, files, None, lifeline);
            if gateway.wait_ready_unless_port_taken() {
                return gateway;
            }
        }
        panic!("could not find a free public port for the gateway after 5 attempts");
    }

    fn wait_ready_unless_port_taken(&mut self) -> bool {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if self.child.try_wait().unwrap().is_some() {
                let log = self.log();
                if log.contains("cannot bind") || log.contains("EADDRINUSE") {
                    return false;
                }
                panic!("gateway exited before becoming ready\n--- gateway log ---\n{log}");
            }
            if self.probe_readyz() {
                return true;
            }
            if Instant::now() >= deadline {
                panic!(
                    "gateway never became ready\n--- gateway log ---\n{}",
                    self.log()
                );
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn probe_readyz(&self) -> bool {
        let Ok(mut stream) = TcpStream::connect(("127.0.0.1", self.port)) else {
            return false;
        };
        let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
        if stream
            .write_all(b"GET /readyz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .is_err()
        {
            return false;
        }
        let mut buf = [0_u8; 64];
        match stream.read(&mut buf) {
            Ok(n) if n > 0 => String::from_utf8_lossy(&buf[..n]).starts_with("HTTP/1.1 200"),
            _ => false,
        }
    }

    fn start_on(tag: &str, port: u16) -> Self {
        Self::spawn(tag, &[], &[], Some(port), false)
    }

    fn spawn(
        tag: &str,
        extra: &[(&str, String)],
        files: &[(&str, String)],
        port: Option<u16>,
        lifeline: bool,
    ) -> Self {
        let dir = unique(tag);
        fs::create_dir_all(&dir).unwrap();
        for (name, content) in files {
            fs::write(dir.join(name), content).unwrap();
        }
        let port = port.unwrap_or_else(free_port);
        let log = fs::File::create(dir.join("gateway.log")).unwrap();
        let mut command = Command::new(GATEWAY_BIN);
        command
            .arg("serve")
            .arg("--cwd")
            .arg(&dir)
            .arg("--no-node")
            .args(lifeline.then_some("--stdin-lifeline"))
            .env_clear()
            .env(
                "PATH",
                std::env::var_os("PATH").unwrap_or_else(|| "/usr/local/bin:/usr/bin:/bin".into()),
            )
            .env("PORT", port.to_string())
            .stdin(if lifeline {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::null())
            .stderr(Stdio::from(log));
        // Windows needs its system variables even in a cleared environment
        // (Winsock reads SystemRoot); none of them exist elsewhere.
        for key in [
            "HOME",
            "TMPDIR",
            "SystemRoot",
            "SYSTEMROOT",
            "windir",
            "TEMP",
            "TMP",
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
            "PATHEXT",
            "ComSpec",
        ] {
            let value = std::env::var_os(key);
            if let Some(value) = value {
                command.env(key, value);
            }
        }
        for (key, value) in extra {
            command.env(key, value);
        }
        common::configure_gateway_command(&mut command);
        let child = command.spawn().expect("spawn multicc-gateway");
        Gateway { dir, port, child }
    }

    fn log(&self) -> String {
        fs::read_to_string(self.dir.join("gateway.log")).unwrap_or_default()
    }

    fn connect(&self) -> TcpStream {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match TcpStream::connect(("127.0.0.1", self.port)) {
                Ok(stream) => {
                    stream.set_nodelay(true).unwrap();
                    stream
                        .set_read_timeout(Some(Duration::from_secs(30)))
                        .unwrap();
                    stream
                        .set_write_timeout(Some(Duration::from_secs(30)))
                        .unwrap();
                    return stream;
                }
                Err(error) if Instant::now() < deadline => {
                    let _ = error;
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(error) => panic!("cannot connect to gateway: {error}\n{}", self.log()),
            }
        }
    }

    fn wait_exit(&mut self, timeout: Duration) -> Option<ExitStatus> {
        let deadline = Instant::now() + timeout;
        loop {
            match self.child.try_wait().unwrap() {
                Some(status) => return Some(status),
                None if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
                None => return None,
            }
        }
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        common::terminate_gateway_child(&mut self.child);
        let _ = fs::remove_dir_all(&self.dir);
    }
}

// ── HTTP client helpers ─────────────────────────────────────────────────────

struct HttpResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl HttpResponse {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(header, _)| header.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("JSON response body")
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

fn read_until(stream: &mut TcpStream, needle: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut byte = [0_u8; 1];
    while !out.ends_with(needle) {
        match stream.read(&mut byte) {
            Ok(0) => break,
            Ok(_) => out.push(byte[0]),
            Err(error) => panic!("read failed: {error}"),
        }
    }
    out
}

fn read_line(stream: &mut TcpStream) -> Vec<u8> {
    read_until(stream, b"\r\n")
}

/// Reads the status line and headers, leaving the body unread.
fn read_response_head(stream: &mut TcpStream) -> HttpResponse {
    let bytes = read_until(stream, b"\r\n\r\n");
    assert!(
        bytes.ends_with(b"\r\n\r\n"),
        "truncated response head: {:?}",
        String::from_utf8_lossy(&bytes)
    );
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let mut lines = text.split("\r\n");
    let status_line = lines.next().unwrap_or_default().to_string();
    let status = status_line
        .split_whitespace()
        .nth(1)
        .unwrap_or_else(|| panic!("no status code in {status_line:?}"))
        .parse()
        .expect("numeric status");
    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_string(), value.trim().to_string()));
        }
    }
    HttpResponse {
        status,
        headers,
        body: Vec::new(),
    }
}

/// Reads one chunk of a chunked body; `None` after the terminating chunk.
fn read_chunk(stream: &mut TcpStream) -> Option<Vec<u8>> {
    let line = read_line(stream);
    assert!(!line.is_empty(), "connection closed inside a chunked body");
    let text = String::from_utf8_lossy(&line);
    let size = usize::from_str_radix(text.trim().split(';').next().unwrap_or(""), 16)
        .unwrap_or_else(|_| panic!("bad chunk size line: {text:?}"));
    if size == 0 {
        // Discard trailers up to the blank line.
        loop {
            let trailer = read_line(stream);
            if trailer.is_empty() || trailer == b"\r\n" {
                break;
            }
        }
        return None;
    }
    let mut chunk = vec![0_u8; size + 2];
    stream.read_exact(&mut chunk).expect("chunk data");
    chunk.truncate(size);
    Some(chunk)
}

fn read_chunked_body(stream: &mut TcpStream) -> Vec<u8> {
    let mut body = Vec::new();
    while let Some(chunk) = read_chunk(stream) {
        body.extend_from_slice(&chunk);
    }
    body
}

fn read_response(stream: &mut TcpStream) -> HttpResponse {
    let mut response = read_response_head(stream);
    if matches!(response.status, 101 | 204 | 304) {
        return response;
    }
    let chunked = response
        .header("transfer-encoding")
        .map(|value| value.to_ascii_lowercase().contains("chunked"))
        .unwrap_or(false);
    if chunked {
        response.body = read_chunked_body(stream);
        return response;
    }
    if let Some(length) = response
        .header("content-length")
        .and_then(|value| value.parse::<usize>().ok())
    {
        let mut body = vec![0_u8; length];
        stream.read_exact(&mut body).expect("response body");
        response.body = body;
        return response;
    }
    let mut body = Vec::new();
    stream.read_to_end(&mut body).unwrap();
    response.body = body;
    response
}

fn get(path: &str) -> Vec<u8> {
    format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n").into_bytes()
}

fn request(stream: &mut TcpStream, raw: &[u8]) -> HttpResponse {
    stream.write_all(raw).unwrap();
    read_response(stream)
}

// ── lifecycle & transport ───────────────────────────────────────────────────

#[test]
fn the_env_gated_native_route_is_answered_without_node() {
    let gateway = Gateway::start(
        "native",
        &[("MULTICC_GATEWAY_TEST_ROUTES", "1".to_string())],
    );
    let mut client = gateway.connect();
    let response = request(&mut client, &get("/__gateway_test/native"));
    assert_eq!(response.status, 200, "{}", gateway.log());
    assert_eq!(
        response.text(),
        "multicc-gateway: answered by the rust front door\n"
    );
}

#[cfg(unix)]
#[test]
fn sigint_stops_the_front_door_cleanly() {
    let mut gateway = Gateway::start("sigint", &[]);
    // SAFETY: signalling the gateway process we just spawned.
    unsafe {
        libc::kill(gateway.child.id() as libc::pid_t, libc::SIGINT);
    }
    let status = gateway
        .wait_exit(Duration::from_secs(10))
        .expect("the front door did not exit after SIGINT");
    assert_eq!(status.code(), Some(0), "{}", gateway.log());
}

#[test]
fn an_occupied_public_port_makes_the_front_door_exit_nonzero() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut gateway = Gateway::start_on("occupied", port);
    let status = gateway
        .wait_exit(Duration::from_secs(5))
        .expect("the front door should fail fast when the port is taken");
    assert_ne!(status.code(), Some(0), "{}", gateway.log());
    // Supervisors recognise a taken port by Node's errno name.
    assert!(gateway.log().contains("EADDRINUSE"), "{}", gateway.log());
    drop(listener);
}

#[test]
fn closing_its_stdin_stops_the_front_door() {
    let mut gateway = Gateway::start_with("stdin-lifeline", &[], true);
    drop(gateway.child.stdin.take());
    let status = gateway
        .wait_exit(Duration::from_secs(10))
        .expect("the front door did not stop after its stdin closed");
    assert_eq!(status.code(), Some(0), "{}", gateway.log());
    assert!(
        gateway.log().contains("stdin closed by our parent"),
        "{}",
        gateway.log()
    );
}

#[test]
fn without_the_flag_a_closed_stdin_changes_nothing() {
    // `nohup` and launchd hand us an stdin that reads EOF at once.
    let mut gateway = Gateway::start("no-lifeline", &[]);
    assert!(
        gateway.wait_exit(Duration::from_millis(600)).is_none(),
        "{}",
        gateway.log()
    );
    let mut client = gateway.connect();
    let response = request(&mut client, &get("/readyz"));
    assert_eq!(response.status, 200, "{}", gateway.log());
}

#[test]
fn a_forged_client_proxy_line_is_rejected_by_the_http_parser() {
    let gateway = Gateway::start("forged", &[]);
    let mut client = gateway.connect();
    let forged = b"PROXY TCP4 9.9.9.9 8.8.8.8 1111 2222\r\nGET / HTTP/1.1\r\nHost: test\r\n\r\n";
    client.write_all(forged).unwrap();
    // hyper's HTTP parser rejects the request line; the connection is answered
    // with 400 or simply closed.
    let mut probe = [0_u8; 1];
    match client.read(&mut probe) {
        Ok(0) => {}
        Ok(_) => {
            let mut head = vec![probe[0]];
            head.extend(read_until(&mut client, b"\r\n\r\n"));
            let text = String::from_utf8_lossy(&head);
            assert!(
                text.starts_with("HTTP/1.1 400"),
                "unexpected answer to a forged PROXY line: {text}"
            );
        }
        Err(_) => {}
    }
}

#[test]
fn the_version_line_carries_the_protocol_version() {
    let output = Command::new(GATEWAY_BIN).arg("--version").output().unwrap();
    assert!(output.status.success());
    let line = String::from_utf8_lossy(&output.stdout);
    assert!(
        line.starts_with("multicc-gateway 15 "),
        "unexpected --version output: {line:?}"
    );
}

// ── native routes (§8) ──────────────────────────────────────────────────────

fn api(method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> Vec<u8> {
    let mut raw = format!("{method} {path} HTTP/1.1\r\n");
    for (name, value) in headers {
        raw.push_str(&format!("{name}: {value}\r\n"));
    }
    if !body.is_empty() || method == "PUT" || method == "POST" {
        raw.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    raw.push_str("\r\n");
    raw.push_str(body);
    raw.into_bytes()
}

const LOCAL: (&str, &str) = ("Host", "localhost");
const JSON_TYPE: (&str, &str) = ("Content-Type", "application/json");

fn preset_json(id: &str, saved_at: i64) -> String {
    format!(
        r#"{{"id":"{id}","name":"{id}","protocol":"anthropic","savedAt":{saved_at},"candidates":[{{"providerId":"a","model":"m"}},{{"providerId":"b","model":"m"}}]}}"#
    )
}

fn presets_body(ids: &[(&str, i64)]) -> String {
    let list: Vec<String> = ids.iter().map(|(id, at)| preset_json(id, *at)).collect();
    format!(r#"{{"presets":[{}]}}"#, list.join(","))
}

fn preset_ids(response: &HttpResponse) -> Vec<String> {
    response.json()["presets"]
        .as_array()
        .expect("presets array")
        .iter()
        .map(|preset| preset["id"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn run_config_presets_are_answered_by_the_front_door_alone() {
    let gateway = Gateway::start("presets", &[]);
    let mut client = gateway.connect();
    let empty = request(
        &mut client,
        &api("GET", "/api/run-config/presets", &[LOCAL], ""),
    );
    assert_eq!(empty.status, 200, "{}\n{}", empty.text(), gateway.log());
    assert_eq!(preset_ids(&empty), ["official:global-smart"]);
    assert_eq!(
        empty.header("content-type"),
        Some("application/json; charset=utf-8")
    );
    assert_eq!(empty.header("vary"), Some("Accept-Encoding"));
    assert_eq!(empty.header("x-multicc-api-version"), Some("v1"));
    assert_eq!(empty.header("x-multicc-request-id").map(str::len), Some(8));
    assert!(empty.header("etag").unwrap().starts_with("W/\""));

    let body = presets_body(&[("one", 1)]);
    let put = request(
        &mut client,
        &api("PUT", "/api/run-config/presets", &[LOCAL, JSON_TYPE], &body),
    );
    assert_eq!(put.status, 200, "{}", put.text());
    assert_eq!(preset_ids(&put), ["official:global-smart", "one"]);
    let file = gateway.dir.join("run-config-presets.json");
    let written = fs::read_to_string(&file).unwrap();
    assert!(
        written.starts_with("{\n  \"version\": 1,\n  \"presets\": [\n    {\n"),
        "{written}"
    );
    assert!(!written.contains("official:global-smart"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    let listed = request(
        &mut client,
        &api("GET", "/api/run-config/presets/", &[LOCAL], ""),
    );
    assert_eq!(preset_ids(&listed), ["official:global-smart", "one"]);
    let etag = listed.header("etag").unwrap().to_string();
    let cached = request(
        &mut client,
        &api(
            "GET",
            "/api/run-config/presets",
            &[LOCAL, ("If-None-Match", &etag)],
            "",
        ),
    );
    assert_eq!(cached.status, 304);
    assert_eq!(cached.header("content-type"), None);

    let merged = request(
        &mut client,
        &api(
            "POST",
            "/api/run-config/presets/merge",
            &[LOCAL, JSON_TYPE],
            &presets_body(&[("two", 2)]),
        ),
    );
    assert_eq!(merged.status, 200, "{}", merged.text());
    assert_eq!(preset_ids(&merged), ["official:global-smart", "two", "one"]);

    let options = request(
        &mut client,
        &api("OPTIONS", "/api/run-config/presets", &[LOCAL], ""),
    );
    assert_eq!(options.status, 200);
    assert_eq!(options.header("allow"), Some("GET,HEAD,PUT"));
    assert_eq!(options.text(), "GET,HEAD,PUT");
}

#[test]
fn run_config_presets_refuse_bad_bodies_like_express_did() {
    let gateway = Gateway::start("presets-bad", &[]);
    let mut client = gateway.connect();
    let not_json = request(
        &mut client,
        &api(
            "PUT",
            "/api/run-config/presets",
            &[LOCAL, ("Content-Type", "text/plain")],
            "{}",
        ),
    );
    assert_eq!(not_json.status, 400);
    assert_eq!(
        not_json.text(),
        r#"{"error":"presets 必须是数组","code":"invalid_presets"}"#
    );
    let too_many: Vec<(String, i64)> = (0..101).map(|i| (format!("p{i}"), i)).collect();
    let too_many: Vec<(&str, i64)> = too_many.iter().map(|(id, at)| (id.as_str(), *at)).collect();
    let refused = request(
        &mut client,
        &api(
            "PUT",
            "/api/run-config/presets",
            &[LOCAL, JSON_TYPE],
            &presets_body(&too_many),
        ),
    );
    assert_eq!(refused.status, 400);
    assert_eq!(refused.json()["error"], "presets 最多 100 条");
    for broken in ["{\"presets\":", "\"text\""] {
        let malformed = request(
            &mut client,
            &api(
                "PUT",
                "/api/run-config/presets",
                &[LOCAL, JSON_TYPE],
                broken,
            ),
        );
        assert_eq!(malformed.status, 400, "{broken}");
        let body = malformed.json();
        assert_eq!(body["ok"], false);
        assert_eq!(body["error"], "request_error");
        assert_eq!(body["code"], "request_error");
        assert_eq!(body["apiVersion"], "v1");
        assert_eq!(
            body["requestId"].as_str(),
            malformed.header("x-multicc-request-id")
        );
    }
    assert!(!gateway.dir.join("run-config-presets.json").exists());
}

#[test]
fn the_native_auth_gate_refuses_like_the_node_one() {
    let gateway = Gateway::start(
        "presets-auth",
        &[("ACCESS_TOKEN", "secret-token-1".to_string())],
    );
    let mut client = gateway.connect();
    let remote_host = ("Host", "box.example.com");
    let refused = request(
        &mut client,
        &api("GET", "/api/run-config/presets", &[remote_host], ""),
    );
    assert_eq!(refused.status, 403);
    let body = refused.json();
    assert_eq!(body["code"], "AUTH_REQUIRED");
    assert_eq!(body["error"], "Forbidden: not authenticated");
    assert_eq!(body["action"], "login");

    let html = request(
        &mut client,
        &api(
            "GET",
            "/api/run-config/presets?x=1",
            &[remote_host, ("Accept", "text/html,*/*;q=0.8")],
            "",
        ),
    );
    assert_eq!(html.status, 302);
    let location = "/login?redirect=%2Fapi%2Frun-config%2Fpresets%3Fx%3D1";
    assert_eq!(html.header("location"), Some(location));
    assert_eq!(
        html.text(),
        format!("<p>Found. Redirecting to {location}</p>")
    );

    let token = request(
        &mut client,
        &api(
            "GET",
            "/api/run-config/presets",
            &[remote_host, ("X-Access-Token", "secret-token-1")],
            "",
        ),
    );
    assert_eq!(token.status, 200, "{}", token.text());
    // A loopback peer with a local Host needs no credential.
    let local = request(
        &mut client,
        &api("GET", "/api/run-config/presets", &[LOCAL], ""),
    );
    assert_eq!(local.status, 200);
    // A forwarding header makes even a loopback peer remote.
    let forwarded = request(
        &mut client,
        &api(
            "GET",
            "/api/run-config/presets",
            &[LOCAL, ("X-Forwarded-For", "1.2.3.4")],
            "",
        ),
    );
    assert_eq!(forwarded.status, 403);
}

#[test]
fn live_token_rotation_applies_via_settings_endpoint_not_env_file_guessing() {
    let gateway = Gateway::start_files(
        "presets-token",
        &[],
        &[(".env", "ACCESS_TOKEN=old-token-1\n".to_string())],
        false,
    );
    let mut client = gateway.connect();
    let remote = |token: &str| {
        api(
            "GET",
            "/api/run-config/presets",
            &[("Host", "box.example.com"), ("X-Access-Token", token)],
            "",
        )
    };
    assert_eq!(request(&mut client, &remote("old-token-1")).status, 200);
    // Writing `.env` on disk alone does not mutate live auth state.
    fs::write(gateway.dir.join(".env"), "ACCESS_TOKEN=new-token-2\n").unwrap();
    assert_eq!(request(&mut client, &remote("old-token-1")).status, 200);
    // Rotating via the native settings endpoint updates live auth immediately.
    let rotated = request(
        &mut client,
        &api(
            "POST",
            "/api/settings/access-token",
            &[LOCAL, JSON_TYPE],
            r#"{"token":"new-token-2"}"#,
        ),
    );
    assert_eq!(
        rotated.status,
        200,
        "body {:?}\n{}",
        rotated.text(),
        gateway.log()
    );
    assert_eq!(request(&mut client, &remote("old-token-1")).status, 403);
    assert_eq!(request(&mut client, &remote("new-token-2")).status, 200);
}

#[test]
fn a_large_preset_list_is_gzipped_for_clients_that_accept_it() {
    let gateway = Gateway::start("presets-gzip", &[]);
    let mut client = gateway.connect();
    let ids: Vec<(String, i64)> = (0..20)
        .map(|i| (format!("preset-{i:02}"), 100 + i))
        .collect();
    let ids: Vec<(&str, i64)> = ids.iter().map(|(id, at)| (id.as_str(), *at)).collect();
    let put = request(
        &mut client,
        &api(
            "PUT",
            "/api/run-config/presets",
            &[LOCAL, JSON_TYPE],
            &presets_body(&ids),
        ),
    );
    assert_eq!(put.status, 200, "{}", put.text());
    let plain = put.body.clone();
    assert!(plain.len() >= 1024, "{}", plain.len());
    let gzipped = request(
        &mut client,
        &api(
            "GET",
            "/api/run-config/presets",
            &[LOCAL, ("Accept-Encoding", "gzip, deflate, br")],
            "",
        ),
    );
    assert_eq!(gzipped.header("content-encoding"), Some("gzip"));
    let mut decoded = Vec::new();
    flate2::read::GzDecoder::new(&gzipped.body[..])
        .read_to_end(&mut decoded)
        .unwrap();
    assert_eq!(decoded, plain);
}

#[test]
fn other_methods_on_a_native_path_answer_404() {
    let gateway = Gateway::start("presets-other", &[]);
    let mut client = gateway.connect();
    let response = request(
        &mut client,
        &api("POST", "/api/run-config/presets", &[LOCAL], ""),
    );
    assert_eq!(response.status, 404, "{}", gateway.log());
    assert_eq!(response.json()["code"], "not_found");
}

// ── the download link (§9) ──────────────────────────────────────────────────

/// `encodeURIComponent`.
fn enc(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn get_path(client: &mut TcpStream, path: &str, extra: &[(&str, &str)]) -> HttpResponse {
    let mut headers = vec![LOCAL];
    headers.extend_from_slice(extra);
    let url = format!("/api/download?path={}", enc(path));
    request(client, &api("GET", &url, &headers, ""))
}

// Ported from the Express sendFile/download contract tests.
#[test]
fn downloads_are_answered_by_the_front_door_like_express() {
    let gateway = Gateway::start("download", &[]);
    let home = gateway.dir.join("home");
    fs::create_dir_all(&home).unwrap();
    let file = home.join("file.txt");
    fs::write(&file, "data").unwrap();
    let file = file.to_str().unwrap().to_string();
    let mut client = gateway.connect();

    let r = request(&mut client, &api("GET", "/api/download", &[LOCAL], ""));
    assert_eq!(
        (r.status, r.text().as_str()),
        (400, r#"{"error":"path required"}"#)
    );
    let r = get_path(&mut client, home.to_str().unwrap(), &[]);
    assert_eq!(
        (r.status, r.text().as_str()),
        (400, r#"{"error":"不能下载目录"}"#)
    );
    let r = get_path(&mut client, &format!("{}/missing", home.display()), &[]);
    assert_eq!(
        (r.status, r.text().as_str()),
        (404, r#"{"error":"文件不存在"}"#)
    );

    // inline=1 → res.sendFile; otherwise res.download.
    let url = format!("/api/download?path={}&inline=1", enc(&file));
    let inline = request(&mut client, &api("GET", &url, &[LOCAL], ""));
    assert_eq!(
        (inline.status, inline.text().as_str()),
        (200, "data"),
        "{}",
        gateway.log()
    );
    assert_eq!(
        inline.header("content-type"),
        Some("text/plain; charset=UTF-8")
    );
    assert_eq!(inline.header("accept-ranges"), Some("bytes"));
    assert_eq!(inline.header("cache-control"), Some("public, max-age=0"));
    assert_eq!(inline.header("content-length"), Some("4"));
    assert!(inline.header("last-modified").unwrap().ends_with(" GMT"));
    assert!(inline.header("content-disposition").is_none());
    let etag = inline.header("etag").unwrap().to_string();
    assert!(etag.starts_with("W/\"4-"), "{etag}");
    let attached = get_path(&mut client, &file, &[]);
    assert_eq!(
        attached.header("content-disposition"),
        Some("attachment; filename=\"file.txt\"")
    );

    // Conditional and range requests (send's rules; golden-tested in core).
    let not_modified = get_path(&mut client, &file, &[("If-None-Match", &etag)]);
    assert_eq!(not_modified.status, 304);
    assert!(not_modified.header("content-type").is_none());
    let partial = get_path(&mut client, &file, &[("Range", "bytes=1-2")]);
    assert_eq!((partial.status, partial.text().as_str()), (206, "at"));
    assert_eq!(partial.header("content-range"), Some("bytes 1-2/4"));
    // 416 goes through safeErrorHandler, which keeps send's headers.
    let unsatisfiable = get_path(&mut client, &file, &[("Range", "bytes=9-")]);
    assert_eq!(unsatisfiable.status, 416);
    assert_eq!(unsatisfiable.header("content-range"), Some("bytes */4"));
    assert_eq!(
        unsatisfiable.header("content-type"),
        Some("text/plain; charset=utf-8")
    );
    assert_eq!(unsatisfiable.header("etag"), Some(etag.as_str()));
    assert_eq!(unsatisfiable.json()["code"], "request_error");
    let mut head_client = gateway.connect();
    head_client
        .write_all(&api(
            "HEAD",
            &format!("/api/download?path={}", enc(&file)),
            &[LOCAL],
            "",
        ))
        .unwrap();
    let head = read_response_head(&mut head_client);
    assert_eq!(
        (head.status, head.header("content-length")),
        (200, Some("4"))
    );

    // A repeated path is an array to qs: the handler's `.trim()` throws.
    let url = format!("/api/download?path={0}&path={0}", enc(&file));
    let twice = request(&mut client, &api("GET", &url, &[LOCAL], ""));
    assert_eq!(
        (twice.status, twice.json()["error"].as_str()),
        (500, Some("internal_error"))
    );

    // The legacy dotfile rule: a file name starting with '.' is a 404.
    let hidden = home.join(".hidden");
    fs::write(&hidden, "x").unwrap();
    let r = get_path(&mut client, hidden.to_str().unwrap(), &[]);
    assert_eq!(
        (r.status, r.json()["error"].as_str()),
        (404, Some("request_error"))
    );

    // Non-latin1 names get the latin1 fallback plus filename*.
    let cjk = home.join("中文 名.png");
    fs::write(&cjk, "png").unwrap();
    let r = get_path(&mut client, cjk.to_str().unwrap(), &[]);
    assert_eq!(r.header("content-type"), Some("image/png"));
    assert_eq!(
        r.header("content-disposition"),
        Some("attachment; filename=\"?? ?.png\"; filename*=UTF-8''%E4%B8%AD%E6%96%87%20%E5%90%8D.png")
    );
}

#[test]
fn percent_encoded_download_paths_are_retried_once_decoded() {
    let gateway = Gateway::start("download-decode", &[]);
    let home = gateway.dir.join("home");
    fs::create_dir_all(&home).unwrap();
    let name = "社媒触达 照片墙.png";
    fs::write(home.join(name), "png").unwrap();
    let mut client = gateway.connect();
    let encoded = format!("{}/{}", home.display(), enc(name));
    let r = get_path(&mut client, &encoded, &[]);
    assert_eq!(
        (r.status, r.text().as_str()),
        (200, "png"),
        "{}",
        gateway.log()
    );

    // A name that literally contains %XX is served as-is, never decoded.
    fs::write(home.join("a%20b.png"), "x").unwrap();
    fs::write(home.join("a b.png"), "y").unwrap();
    let r = get_path(&mut client, &format!("{}/a%20b.png", home.display()), &[]);
    assert_eq!(r.text(), "x");
    // Malformed escapes and still-missing targets stay a plain 404.
    let r = get_path(&mut client, &format!("{}/100%.png", home.display()), &[]);
    assert_eq!(r.status, 404);
    let r = get_path(
        &mut client,
        &format!("{}/%E7%A4%BE.png", home.display()),
        &[],
    );
    assert_eq!(r.status, 404);
}

#[test]
fn download_chat_source_references_open_the_referenced_file() {
    let gateway = Gateway::start("download-source", &[]);
    let mut client = gateway.connect();
    let file = gateway.dir.join("host_prompts.rs");
    fs::write(&file, "source").unwrap();
    let file = file.to_str().unwrap();
    for suffix in [":115", ":115:8"] {
        let r = get_path(&mut client, &format!("{file}{suffix}"), &[]);
        assert_eq!((r.status, r.text().as_str()), (200, "source"));
        assert_eq!(
            r.header("content-disposition"),
            Some("attachment; filename=\"host_prompts.rs\"")
        );
    }
    for suffix in [":", ":L115", ":115:bad"] {
        assert_eq!(
            get_path(&mut client, &format!("{file}{suffix}"), &[]).status,
            404
        );
    }
    let name = "中文 名.rs";
    fs::write(gateway.dir.join(name), "decoded").unwrap();
    let encoded = format!("{}/{}:15", gateway.dir.display(), enc(name));
    assert_eq!(get_path(&mut client, &encoded, &[]).text(), "decoded");

    #[cfg(unix)]
    {
        fs::write(gateway.dir.join(format!("{name}:15")), "literal").unwrap();
        assert_eq!(get_path(&mut client, &encoded, &[]).text(), "literal");
    }
}

#[test]
fn a_download_ticket_opens_one_file_for_a_remote_client() {
    let token = "secret-token-1";
    let gateway = Gateway::start("ticket", &[("ACCESS_TOKEN", token.to_string())]);
    let home = gateway.dir.join("home");
    fs::create_dir_all(&home).unwrap();
    let file = home.join("a b.txt");
    fs::write(&file, "ticketed").unwrap();
    let file = file.to_str().unwrap().to_string();
    let remote = ("Host", "box.example.com");
    let mut client = gateway.connect();

    let r = request(
        &mut client,
        &api(
            "GET",
            &format!("/api/download?path={}", enc(&file)),
            &[remote],
            "",
        ),
    );
    assert_eq!(r.status, 403, "{}", gateway.log());
    let body = format!(
        r#"{{"path":{},"inline":true}}"#,
        serde_json::to_string(&file).unwrap()
    );
    let r = request(
        &mut client,
        &api(
            "POST",
            "/api/auth/download-ticket",
            &[remote, JSON_TYPE],
            &body,
        ),
    );
    assert_eq!(r.status, 403, "issuing needs the normal auth");

    let issued = request(
        &mut client,
        &api(
            "POST",
            "/api/auth/download-ticket",
            &[remote, JSON_TYPE, ("X-Access-Token", token)],
            &body,
        ),
    );
    assert_eq!(issued.status, 200, "{}", issued.text());
    assert_eq!(issued.header("cache-control"), Some("no-store"));
    let issued = issued.json();
    let ticket = issued["ticket"].as_str().unwrap().to_string();
    assert_eq!(ticket.len(), 32);
    let target = issued["target"].as_str().unwrap().to_string();
    let expected_query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("path", &file)
        .append_pair("inline", "1")
        .finish();
    assert_eq!(target, format!("/api/download?{expected_query}"));
    assert!(issued["expiresAt"].as_i64().unwrap() > 0);

    let url = format!("{target}&download_ticket={ticket}");
    for _ in 0..2 {
        let r = request(&mut client, &api("GET", &url, &[remote], ""));
        assert_eq!(
            (r.status, r.text().as_str()),
            (200, "ticketed"),
            "reusable within its TTL"
        );
    }
    let other = format!(
        "/api/download?path={}&download_ticket={ticket}",
        enc("/etc/hosts")
    );
    assert_eq!(
        request(&mut client, &api("GET", &other, &[remote], "")).status,
        403
    );
    let mut head_client = gateway.connect();
    head_client
        .write_all(&api("HEAD", &url, &[remote], ""))
        .unwrap();
    assert_eq!(
        read_response_head(&mut head_client).status,
        403,
        "HEAD never uses a ticket"
    );

    let authed = [remote, JSON_TYPE, ("X-Access-Token", token)];
    let reference = format!("{file}:115");
    let issued = request(
        &mut client,
        &api(
            "POST",
            "/api/auth/download-ticket",
            &authed,
            &serde_json::json!({ "path": reference }).to_string(),
        ),
    )
    .json();
    let url = format!(
        "{}&download_ticket={}",
        issued["target"].as_str().unwrap(),
        issued["ticket"].as_str().unwrap()
    );
    assert_eq!(
        request(&mut client, &api("GET", &url, &[remote], "")).status,
        404
    );

    let r = request(
        &mut client,
        &api("POST", "/api/auth/download-ticket", &authed, "{}"),
    );
    assert_eq!(
        (r.status, r.text().as_str()),
        (400, r#"{"error":"invalid download target"}"#)
    );
    let big = format!(r#"{{"path":"{}"}}"#, "x".repeat(5000));
    let r = request(
        &mut client,
        &api("POST", "/api/auth/download-ticket", &authed, &big),
    );
    assert_eq!(r.status, 413, "the route's own 4kb parser");
}

#[test]
fn upload_temp_files_are_counted_and_cleaned_by_the_front_door() {
    let tmp = unique("uploads-tmp");
    fs::create_dir_all(tmp.join("multicc_dir")).unwrap();
    fs::write(tmp.join("multicc_two"), "12345").unwrap();
    fs::write(tmp.join("multicc_one"), "123").unwrap();
    fs::write(tmp.join("foreign"), "ignored").unwrap();
    // os.tmpdir() uses TEMP on Windows and TMPDIR on Unix, dropping one
    // trailing platform separator.
    let with_separator = format!("{}{}", tmp.display(), std::path::MAIN_SEPARATOR);
    let gateway = Gateway::start(
        "uploads",
        &[
            ("TMPDIR", with_separator.clone()),
            ("TEMP", with_separator.clone()),
            ("TMP", with_separator),
        ],
    );
    let mut client = gateway.connect();
    let stats = request(&mut client, &api("GET", "/api/uploads/stats", &[LOCAL], ""));
    assert_eq!(stats.status, 200, "{}", gateway.log());
    let stats = stats.json();
    assert_eq!(stats["count"], 2);
    assert_eq!(stats["totalSize"], 8);
    assert_eq!(stats["dir"], tmp.to_str().unwrap());
    let names: Vec<_> = stats["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file["name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        names,
        ["multicc_one", "multicc_two"],
        "readdir order is strcmp order"
    );
    assert!(stats["files"][0]["mtime"].as_str().unwrap().ends_with('Z'));

    let r = request(
        &mut client,
        &api("DELETE", "/api/uploads/cleanup", &[LOCAL], ""),
    );
    assert_eq!(r.text(), r#"{"deleted":2,"freed":8}"#);
    assert!(tmp.join("foreign").exists() && tmp.join("multicc_dir").exists());
    let r = request(
        &mut client,
        &api("OPTIONS", "/api/uploads/cleanup", &[LOCAL], ""),
    );
    assert_eq!(
        (r.header("allow"), r.text().as_str()),
        (Some("DELETE"), "DELETE")
    );
    let _ = fs::remove_dir_all(tmp);
}

#[test]
fn quota_guard_settings_keep_auth_http_and_matching_contracts() {
    let gateway = Gateway::start("quota-http", &[("ACCESS_TOKEN", "quota-token".into())]);
    let route = "/api/settings/quota-guard";
    let mut client = gateway.connect();
    let refused = request(
        &mut client,
        &api("GET", route, &[("Host", "outside.example")], ""),
    );
    assert_eq!(refused.status, 403);
    assert_eq!(refused.json()["code"], "AUTH_REQUIRED");
    let authorized = [
        ("Host", "outside.example"),
        ("X-Access-Token", "quota-token"),
    ];
    let saved = request(
        &mut client,
        &api("GET", "/api/Settings/Quota-Guard/", &authorized, ""),
    );
    assert_eq!(saved.status, 200);
    assert_eq!(saved.json()["config"]["weeklyPercent"], 98);
    client
        .write_all(&api("HEAD", route, &authorized, ""))
        .unwrap();
    let head = read_response_head(&mut client);
    assert_eq!(head.status, 200);
    assert_eq!(head.header("etag"), saved.header("etag"));
    assert_eq!(
        head.header("content-length"),
        saved.header("content-length")
    );
    let options = request(&mut client, &api("OPTIONS", route, &authorized, ""));
    assert_eq!(options.text(), "GET,HEAD,PUT");
    assert_eq!(options.header("allow"), Some("GET,HEAD,PUT"));
    let invalid = request(&mut client, &api("PUT", route, &[LOCAL, JSON_TYPE], "{bad"));
    assert_eq!(invalid.status, 400);
    assert!(!gateway.dir.join("quota-guard.json").exists());
    // Unsupported methods answer JSON 404 in pure-Rust mode.
    let unsupported = request(&mut client, &api("POST", route, &[LOCAL], ""));
    assert_eq!(unsupported.status, 404);
    assert_eq!(unsupported.json()["code"], "not_found");
}
