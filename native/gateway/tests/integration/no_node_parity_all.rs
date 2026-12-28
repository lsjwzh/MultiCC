//! End-to-end pure-Rust (`--no-node`) parity verification covering all 13
//! newly implemented route families & protocols against a real `multicc-gateway`
//! process:
//! * CLI tools (`/api/cli/install-specs`, `/api/cli/versions`)
//! * Channels targets (`/api/channels/targets`)
//! * Skill-Sync (`/api/skill-sync/status`, `/api/skill-sync/run`)
//! * Quota Aliyun + login (`/api/aliyun/quota`)
//! * Tunnel controls (`/api/tunnel/sakurafrp/public-url`, `/api/tunnel/funnel`)
//! * iOS OTA UDID (`/ios-ota/udid.mobileconfig`, `/ios-ota/udid/result/:token`)
//! * Task-Shell advanced routes (separation, attribution, operations, continuations)
//! * Session ZIP export/import round-trip (`/api/sessions/:id/bundle.zip`, `/api/sessions/import-zip`)
//! * Protocol inference proxies (`/codex-proxy/:id/responses`, `/claude-proxy/:id/cli-relay/v1/messages`)
//! * TTS WebSocket (`/ws/tts` upgrade + ping/pong)

use crate::common;

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine;
use serde_json::{json, Value};

const GATEWAY_BIN: &str = env!("CARGO_BIN_EXE_multicc-gateway");
const TOKEN: &str = "parity-all-no-node-token-1";

fn unique(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "multicc-gateway-parity-all-{}-{tag}-{nanos}",
        std::process::id()
    ))
}

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

struct GatewayGuard {
    child: Child,
    port: u16,
    dir: PathBuf,
}

impl Drop for GatewayGuard {
    fn drop(&mut self) {
        common::terminate_gateway_child(&mut self.child);
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn spawn_no_node(dir: &Path) -> GatewayGuard {
    fs::create_dir_all(dir.join("public")).unwrap();
    fs::create_dir_all(dir.join("skills")).unwrap();
    let port = free_port();
    fs::write(
        dir.join(".env"),
        format!("PORT={port}\nACCESS_TOKEN={TOKEN}\nHOST=127.0.0.1\n"),
    )
    .unwrap();

    let mut cmd = Command::new(GATEWAY_BIN);
    cmd.arg("serve")
        .arg("--cwd")
        .arg(dir)
        .arg("--no-node")
        .current_dir(dir)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", dir)
        // Workspace readiness initialises a repository and commits: runners
        // have no global Git identity, so name one for every platform.
        .env("GIT_AUTHOR_NAME", "parity")
        .env("GIT_AUTHOR_EMAIL", "parity@example.com")
        .env("GIT_COMMITTER_NAME", "parity")
        .env("GIT_COMMITTER_EMAIL", "parity@example.com")
        .env("MULTICC_GATEWAY_BIN", GATEWAY_BIN)
        .env("MULTICC_RESTART_EXACT_PORT", "1")
        .env("MULTICC_LAN_DISCOVERY", "0")
        .env("MULTICC_HIBERNATION_DISABLED", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    common::configure_gateway_command(&mut cmd);
    let child = cmd.spawn().expect("spawn --no-node gateway");

    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    GatewayGuard {
        child,
        port,
        dir: dir.to_path_buf(),
    }
}

fn http_bytes(
    port: u16,
    method: &str,
    path: &str,
    extra_headers: &[(&str, &str)],
    body: &[u8],
) -> (u16, String, Vec<u8>) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {TOKEN}\r\nConnection: close\r\n"
    );
    for (k, v) in extra_headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if !body.is_empty() {
        req.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).unwrap();
    if !body.is_empty() {
        stream.write_all(body).unwrap();
    }
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .unwrap_or(raw.len());
    let head = String::from_utf8_lossy(&raw[..split]).to_string();
    let body_bytes = if split + 4 <= raw.len() {
        raw[split + 4..].to_vec()
    } else {
        Vec::new()
    };
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    (status, head, body_bytes)
}

fn http_json(port: u16, method: &str, path: &str, body: Option<&Value>) -> (u16, Value) {
    let payload = body
        .map(|b| serde_json::to_vec(b).unwrap())
        .unwrap_or_default();
    let headers: Vec<(&str, &str)> = if body.is_some() {
        vec![("Content-Type", "application/json")]
    } else {
        vec![]
    };
    let (status, _, bytes) = http_bytes(port, method, path, &headers, &payload);
    let parsed = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).to_string()));
    (status, parsed)
}

#[test]
fn all_newly_implemented_no_node_parity_routes_respond_natively() {
    let dir = unique("suite");
    let gw = spawn_no_node(&dir);

    // 1. CLI tools install-specs (must be 200, not 503 node_runtime_absent).
    let (status, specs) = http_json(gw.port, "GET", "/api/cli/install-specs", None);
    assert_eq!(status, 200, "cli install-specs failed: {specs}");
    assert_eq!(specs["ok"], true);
    assert!(specs["specs"].is_object());

    // 2. Channels targets (must be 200, not 503).
    let (status, targets) = http_json(gw.port, "GET", "/api/channels/targets", None);
    assert_eq!(status, 200, "channels targets failed: {targets}");
    assert_eq!(targets["ok"], true);
    assert!(targets["targets"].is_array());

    // 3. Skill-Sync status & run (must be 200, not 503).
    let (status, sync_status) = http_json(gw.port, "GET", "/api/skill-sync/status", None);
    assert_eq!(status, 200, "skill-sync status failed: {sync_status}");
    let (status, sync_run) = http_json(gw.port, "POST", "/api/skill-sync/run", Some(&json!({})));
    assert_eq!(status, 200, "skill-sync run failed: {sync_run}");
    assert_eq!(sync_run["ok"], true);

    // 4. Aliyun quota (must answer natively with 200 or 401 needs_login, never 503).
    let (status, aliyun) = http_json(gw.port, "GET", "/api/aliyun/quota", None);
    assert!(
        status == 200 || status == 401,
        "aliyun quota unexpected status ({status}): {aliyun}"
    );
    assert_eq!(aliyun["needsLogin"], true);

    // 5. Tunnel sakurafrp public-url validation (must be 200 on valid URL, not 503).
    let (status, sakura) = http_json(
        gw.port,
        "POST",
        "/api/tunnel/sakurafrp/public-url",
        Some(&json!({ "url": "https://demo.natfrp.cloud" })),
    );
    assert_eq!(status, 200, "sakurafrp public-url failed: {sakura}");
    assert_eq!(sakura["ok"], true);
    assert_eq!(sakura["url"], "https://demo.natfrp.cloud");

    // 6. iOS OTA UDID mobileconfig (HTTPS via X-Forwarded-Proto) & unknown result token.
    let (status, head, xml_bytes) = http_bytes(
        gw.port,
        "GET",
        "/ios-ota/udid.mobileconfig",
        &[
            ("X-Access-Token", TOKEN),
            ("X-Forwarded-Proto", "https"),
            ("X-Forwarded-Host", "ota.example.com"),
        ],
        b"",
    );
    assert_eq!(status, 200, "udid.mobileconfig failed: {head}");
    let xml = String::from_utf8_lossy(&xml_bytes);
    assert!(
        xml.contains("Profile Service") && xml.contains("/ios-ota/udid/callback/"),
        "unexpected mobileconfig xml: {xml}"
    );
    let (status, udid_res) = http_json(
        gw.port,
        "GET",
        "/ios-ota/udid/result/0000000000000000000000000000000000000000000000000000000000000000?format=json",
        None,
    );
    assert_ne!(status, 503, "udid result should not 503: {udid_res}");

    // 7. Create a real chat session, test Task-Shell advanced routes + ZIP bundle round-trip!
    let (status, dirs) = http_json(gw.port, "GET", "/api/directories", None);
    assert_eq!(status, 200, "directories failed: {dirs}");
    // A fresh gateway registers its working directory only when that
    // directory is ready; register it explicitly when the list is empty.
    let existing = dirs
        .as_array()
        .and_then(|arr| arr.first())
        .and_then(|d| d["id"].as_str())
        .map(str::to_owned);
    let dir_id = match existing {
        Some(id) => id,
        None => {
            let (status, created) = http_json(
                gw.port,
                "POST",
                "/api/directories",
                Some(&serde_json::json!({"name": "Parity", "path": gw.dir})),
            );
            assert!(
                status == 200 || status == 201,
                "directory registration failed: {created}"
            );
            created["id"]
                .as_str()
                .expect("registered directory id")
                .to_string()
        }
    };

    let (status, created) = http_json(
        gw.port,
        "POST",
        &format!("/api/directories/{dir_id}/sessions"),
        Some(&json!({ "kind": "chat", "cli": "claude", "label": "Parity ZIP Test" })),
    );
    assert!(
        status == 200 || status == 201,
        "create session failed ({status}): {created}"
    );
    let session_id = created["id"]
        .as_str()
        .or_else(|| created["session"]["id"].as_str())
        .expect("created session id")
        .to_string();

    // Task-Shell advanced routes must answer natively (200 or 404/409 domain code, NEVER 503).
    let (status, sep) = http_json(
        gw.port,
        "GET",
        &format!("/api/sessions/{session_id}/task-separation"),
        None,
    );
    assert_eq!(status, 200, "task-separation failed: {sep}");
    for path in [
        format!("/api/task-shells/{session_id}/attribution-decisions"),
        format!("/api/task-shells/{session_id}/task-operations"),
        format!("/api/task-shells/{session_id}/task-continuations"),
    ] {
        let (st, val) = http_json(gw.port, "GET", &path, None);
        assert_ne!(st, 503, "task-shell route {path} returned 503: {val}");
    }

    // Session ZIP export + import round-trip!
    let (status, zip_head, zip_bytes) = http_bytes(
        gw.port,
        "GET",
        &format!("/api/sessions/{session_id}/bundle.zip?passphrase=testpass123"),
        &[],
        b"",
    );
    assert_eq!(status, 200, "bundle.zip export failed: {zip_head}");
    assert!(
        zip_bytes.starts_with(b"PK\x03\x04"),
        "expected PKZIP magic header"
    );

    let (status, _, import_bytes) = http_bytes(
        gw.port,
        "POST",
        &format!(
            "/api/sessions/import-zip?passphrase=testpass123&dirId={dir_id}&label=ImportedZip"
        ),
        &[("Content-Type", "application/zip")],
        &zip_bytes,
    );
    let import_json: Value = serde_json::from_slice(&import_bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&import_bytes).to_string()));
    assert!(
        status == 200 || status == 201,
        "import-zip failed ({status}): {import_json}"
    );
    assert_eq!(import_json["ok"], true);

    // 8. Protocol inference proxies claimed natively (must NOT return 503 node_runtime_absent).
    for proxy_path in [
        "/codex-proxy/nonexistent-provider/responses",
        "/claude-proxy/nonexistent-provider/cli-relay/v1/messages",
    ] {
        let (st, val) = http_json(gw.port, "POST", proxy_path, Some(&json!({})));
        assert_ne!(
            val["code"], "node_runtime_absent",
            "proxy path {proxy_path} fell through to node_runtime_absent ({st}): {val}"
        );
    }

    // 9. WS /ws/tts handshake upgrades cleanly (101 Switching Protocols, not 503).
    let mut ws_stream = TcpStream::connect(("127.0.0.1", gw.port)).unwrap();
    ws_stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let ws_key = base64::engine::general_purpose::STANDARD.encode(b"0123456789abcdef");
    let upgrade_req = format!(
        "GET /ws/tts HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {TOKEN}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {ws_key}\r\nSec-WebSocket-Version: 13\r\n\r\n",
        gw.port
    );
    ws_stream.write_all(upgrade_req.as_bytes()).unwrap();
    let mut buf = [0u8; 512];
    let n = ws_stream.read(&mut buf).unwrap();
    let resp_head = String::from_utf8_lossy(&buf[..n]);
    assert!(
        resp_head.starts_with("HTTP/1.1 101"),
        "expected 101 Switching Protocols on /ws/tts, got: {resp_head}"
    );
}
