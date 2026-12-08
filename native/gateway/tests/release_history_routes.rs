#![recursion_limit = "256"]

//! Pure-Rust (`--no-node`) integration coverage for release-asset, iOS OTA,
//! iOS UDID, root redirect, and chat-history routes.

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
const PKCS7: &str = "application/pkcs7-signature";

fn unique(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "multicc-gateway-release-history-{}-{tag}-{nanos}",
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

    fn exchange(&self, method: &str, url: &str, headers: &[(&str, &str)], body: &[u8]) -> Response {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut raw =
            format!("{method} {url} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n");
        for (name, value) in headers {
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
fn root_redirect_ota_apk_udid_and_auth_exemptions() {
    let gateway = Gateway::start("ota-apk", |_, _| {});
    let authed = [("X-Access-Token", TOKEN)];
    let external_no_auth = [("X-Forwarded-For", EXTERNAL_IP)];

    // Root redirect.
    let root = gateway.exchange("GET", "/", &authed, &[]);
    assert_eq!(root.status, 302, "{}", root.body);
    assert!(root.header("location").is_some());

    // iOS OTA info requires auth from external peer; manifest.plist is public.
    let unauth_ota = gateway.exchange("GET", "/api/ios-ota-info", &external_no_auth, &[]);
    assert!(
        unauth_ota.status == 401 || unauth_ota.status == 403,
        "expected auth refusal, got {}: {}",
        unauth_ota.status,
        unauth_ota.body
    );

    let ota_info = gateway.exchange("GET", "/api/ios-ota-info", &authed, &[]);
    assert_eq!(ota_info.status, 200, "{}", ota_info.body);
    assert!(ota_info.json().is_object());

    let manifest = gateway.exchange("GET", "/ios-ota/manifest.plist", &external_no_auth, &[]);
    assert!(
        manifest.status == 200 || manifest.status == 404,
        "manifest should bypass auth (got {}): {}",
        manifest.status,
        manifest.body
    );

    // APK info and download (absent APK returns 404 with no-store).
    let apk_info = gateway.exchange("GET", "/api/apk-info", &authed, &[]);
    assert_eq!(apk_info.status, 200, "{}", apk_info.body);
    assert!(apk_info.json().is_object());

    let apk_dl = gateway.exchange("GET", "/multicc.apk", &authed, &[]);
    assert!(
        apk_dl.status == 404 || apk_dl.status == 302,
        "unexpected apk status {}: {}",
        apk_dl.status,
        apk_dl.body
    );

    // UDID profile requires auth; callback with Apple content-type and result page are public.
    let unauth_profile =
        gateway.exchange("GET", "/ios-ota/udid.mobileconfig", &external_no_auth, &[]);
    assert_eq!(unauth_profile.status, 302);

    let token = "ab".repeat(32);
    let cb = gateway.exchange(
        "POST",
        &format!("/ios-ota/udid/callback/{token}"),
        &[("X-Forwarded-For", EXTERNAL_IP), ("Content-Type", PKCS7)],
        b"dummy-signed-bytes",
    );
    assert_ne!(
        cb.status, 401,
        "Apple callback must bypass auth: {}",
        cb.body
    );
    assert_ne!(
        cb.status, 302,
        "Apple callback must bypass auth: {}",
        cb.body
    );

    let res_page = gateway.exchange(
        "GET",
        &format!("/ios-ota/udid/result/{token}"),
        &external_no_auth,
        &[],
    );
    assert_ne!(
        res_page.status, 401,
        "UDID result page must bypass auth: {}",
        res_page.body
    );
    assert_ne!(
        res_page.status, 302,
        "UDID result page must bypass auth: {}",
        res_page.body
    );

    // OPTIONS Allow headers.
    assert_eq!(
        gateway
            .exchange("OPTIONS", "/ios-ota/manifest.plist", &external_no_auth, &[])
            .header("allow"),
        Some("GET,HEAD")
    );
    assert_eq!(
        gateway
            .exchange("OPTIONS", "/multicc.apk", &authed, &[])
            .header("allow"),
        Some("GET,HEAD")
    );
}

#[test]
fn chat_history_context_level_message_delete_and_slot_guard() {
    let gateway = Gateway::start("history", |_dir, data| {
        fs::write(
            data.join("sessions.json"),
            json!([
                {"id": "s-pub", "kind": "chat", "cli": "claude", "label": "Public Chat"},
                {"id": "s-slot", "kind": "chat", "cli": "claude", "label": "Slot", "taskExecutionSlot": true}
            ])
            .to_string(),
        )
        .unwrap();
    });
    let authed = [("X-Access-Token", TOKEN)];

    let hist = gateway.exchange("GET", "/api/sessions/s-pub/history", &authed, &[]);
    assert_eq!(hist.status, 200, "{}", hist.body);
    assert!(hist.json()["messages"].is_array());

    let ctx_level = gateway.exchange("GET", "/api/sessions/s-pub/context-level", &authed, &[]);
    assert_eq!(ctx_level.status, 200, "{}", ctx_level.body);
    assert!(ctx_level.json().is_object());

    let missing_hist = gateway.exchange("GET", "/api/sessions/no-such/history", &authed, &[]);
    assert_eq!(missing_hist.status, 404);

    // Internal execution slot is 404 on both GET and OPTIONS.
    let slot_hist = gateway.exchange("GET", "/api/sessions/s-slot/history", &authed, &[]);
    assert_eq!(slot_hist.status, 404);

    let slot_opt = gateway.exchange("OPTIONS", "/api/sessions/s-slot/history", &authed, &[]);
    assert_eq!(slot_opt.status, 404);

    // Delete missing message returns 404.
    let del_msg = gateway.exchange(
        "DELETE",
        "/api/sessions/s-pub/messages/msg-missing",
        &authed,
        &[],
    );
    assert_eq!(del_msg.status, 404, "{}", del_msg.body);

    assert_eq!(
        gateway
            .exchange("OPTIONS", "/api/sessions/s-pub/messages/m1", &authed, &[])
            .header("allow"),
        Some("DELETE")
    );
}
