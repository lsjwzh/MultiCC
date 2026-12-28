//! Pure-Rust (`--no-node`) end-to-end integration tests for the voice subsystem:
//! * `/api/settings/voice` GET/POST (.env persistence + live reload)
//! * `/api/voice/readiness`, `/api/voice/feedback`, `/api/voice/vocab`, `/api/voice/hotwords`
//! * `/api/v1/voice-runtime` runtime detection
//! * `/api/v1/voice-gateway` GET/PUT/DELETE + `__voice_router__` provisioning
//! * `/api/v1/voice-gateway/launch`, `/api/v1/voice-gateway/launch/:launchId`
//! * `/api/v1/voice-gateway/runtime`, `/api/v1/voice-gateway/restart`
//! * `/voice-gateway/web/*` HTTP reverse proxy (prefix strip + Host rewrite + Origin strip)
//! * `/api/voice/stt` (`voice_not_ready` + multipart `model` injection)
//! * `multicc-gateway voice-acp-agent` stdio JSON-RPC `initialize` & `session/new`

#[cfg(unix)]
use crate::common;

// The gateway-backed helpers below are unix-only; keep their imports with them
// so the Windows target (the stdio agent test alone) stays warning-free.
#[cfg(unix)]
use std::fs;
#[cfg(unix)]
use std::io::Read;
use std::io::{BufRead, BufReader, Write};
#[cfg(unix)]
use std::net::{TcpListener, TcpStream};
#[cfg(unix)]
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Child;
use std::process::{Command, Stdio};
#[cfg(unix)]
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

const GATEWAY_BIN: &str = env!("CARGO_BIN_EXE_multicc-gateway");
#[cfg(unix)]
const TOKEN: &str = "voice-no-node-token-1";

#[cfg(unix)]
fn unique(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "multicc-gateway-voice-nonode-{}-{tag}-{nanos}",
        std::process::id()
    ))
}

#[cfg(unix)]
fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

#[cfg(unix)]
struct GatewayGuard {
    child: Child,
    port: u16,
    dir: PathBuf,
}

#[cfg(unix)]
impl Drop for GatewayGuard {
    fn drop(&mut self) {
        common::terminate_gateway_child(&mut self.child);
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[cfg(unix)]
fn spawn_no_node(dir: &Path, voice_runtime_dir: &Path, asr_dir: &Path) -> GatewayGuard {
    fs::create_dir_all(dir.join("public")).unwrap();
    fs::create_dir_all(dir.join("src/voice/frontend-prompt")).unwrap();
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
        .env("MULTICC_VOICE_RUNTIME_DIR", voice_runtime_dir)
        .env("MULTICC_ASR_MODEL_DIR", asr_dir)
        .env("MULTICC_GATEWAY_BIN", GATEWAY_BIN)
        .env("MULTICC_RESTART_EXACT_PORT", "1")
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

#[cfg(unix)]
fn http_json(port: u16, method: &str, path: &str, body: Option<&Value>) -> (u16, Value) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(15)))
        .unwrap();
    let payload = body
        .map(|b| serde_json::to_string(b).unwrap())
        .unwrap_or_default();
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {TOKEN}\r\nConnection: close\r\n"
    );
    if body.is_some() {
        req.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            payload.len()
        ));
    }
    req.push_str("\r\n");
    req.push_str(&payload);
    stream.write_all(req.as_bytes()).unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let text = String::from_utf8_lossy(&raw);
    let (head, body_str) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    let parsed = serde_json::from_str(body_str).unwrap_or(Value::String(body_str.to_string()));
    (status, parsed)
}

#[cfg(unix)]
fn http_raw(port: u16, raw_req: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(15)))
        .unwrap();
    stream.write_all(raw_req.as_bytes()).unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let text = String::from_utf8_lossy(&raw);
    let (head, body_str) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    (status, body_str.to_string())
}

#[cfg(unix)]
fn current_platform_key_and_sha() -> (&'static str, &'static str) {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => (
            "darwin-arm64",
            "372331b969779ab5d15b949884fc6eaf88d5afe87bde8ba881d6400b9100ffc4",
        ),
        ("macos", "x86_64") => (
            "darwin-x64",
            "ffd5ee293467927f3ee731a553eb88fd1f48cf74eebc2d74a6babe4af228673b",
        ),
        ("linux", "aarch64") => (
            "linux-arm64",
            "73afc234d558c24919875f51c2d1ea002a2ada4ea6f83601a383869fefa64eed",
        ),
        _ => (
            "linux-x64",
            "44836872d9aec49f1e6b52a9a922872db9a2b02d235a616a5681b6a85fec8d89",
        ),
    }
}

#[cfg(unix)]
fn install_fake_qwen_runtime(runtime_dir: &Path) {
    use std::os::unix::fs::PermissionsExt;

    let (platform, sha256) = current_platform_key_and_sha();
    let dir_name = format!("qwen-1.1.1-node-24.15.0-{platform}");
    let base = runtime_dir.join("versions").join(&dir_name);
    let node_bin = base.join("node/bin/node");
    let pkg_root = base.join("app/node_modules/qwen-audio-agent");
    fs::create_dir_all(node_bin.parent().unwrap()).unwrap();
    fs::create_dir_all(pkg_root.join("cli/bin")).unwrap();
    fs::create_dir_all(pkg_root.join("server/src")).unwrap();

    // Fake "node" binary: Python HTTP server answering `/api/health` and echoing Host/Origin/path.
    let fake_node = r#"#!/usr/bin/env python3
import http.server, json, os, sys

port = int(os.environ.get("PORT", "32100"))
host = os.environ.get("HOST", "127.0.0.1")

class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args): pass
    def do_GET(self):
        if self.path == "/api/health":
            body = json.dumps({
                "voiceConfigured": bool(os.environ.get("QWEN_AUDIO_REALTIME_API_KEY")),
                "realtimeModel": os.environ.get("QWEN_AUDIO_REALTIME_MODEL"),
                "backend": {"ok": True},
            }).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
        else:
            body = json.dumps({
                "path": self.path,
                "host": self.headers.get("Host"),
                "origin": self.headers.get("Origin"),
                "referer": self.headers.get("Referer"),
                "acpCommand": os.environ.get("ACP_COMMAND"),
                "acpArgs": os.environ.get("ACP_ARGS"),
            }).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

http.server.HTTPServer((host, port), Handler).serve_forever()
"#;
    fs::write(&node_bin, fake_node).unwrap();
    let mut perms = fs::metadata(&node_bin).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&node_bin, perms).unwrap();

    fs::write(
        pkg_root.join("package.json"),
        r#"{"name":"qwen-audio-agent","version":"1.1.1"}"#,
    )
    .unwrap();
    fs::write(pkg_root.join("cli/bin/qwenaudio.mjs"), "// fake cli\n").unwrap();
    fs::write(pkg_root.join("server/src/index.mjs"), "// fake server\n").unwrap();

    let active = json!({
        "schemaVersion": 1,
        "directory": dir_name,
        "package": {
            "name": "qwen-audio-agent",
            "version": "1.1.1",
            "integrity": "sha512-GTerCeO+XoHLWt+uMMnh3GOjnvxJgKVgEHzylE0UnUs2VovhH8mT5sAu9nV3hzoLOrythvBXziPomiNslRE2bg==",
        },
        "node": {
            "version": "24.15.0",
            "sha256": sha256,
        },
        "installedAt": "2026-12-06T00:00:00.000Z",
    });
    fs::write(
        runtime_dir.join("active.json"),
        serde_json::to_string_pretty(&active).unwrap(),
    )
    .unwrap();
}

#[test]
#[cfg(unix)]
fn voice_settings_runtime_launch_proxy_and_stt_work_in_no_node_mode() {
    let dir = unique("full");
    let runtime_dir = dir.join("voice-runtime");
    let asr_dir = dir.join("asr-models");
    install_fake_qwen_runtime(&runtime_dir);

    let gw = spawn_no_node(&dir, &runtime_dir, &asr_dir);

    // 1. Settings GET & readiness work (no 503!).
    let (status, settings) = http_json(gw.port, "GET", "/api/settings/voice", None);
    assert_eq!(status, 200, "settings GET failed: {settings}");
    assert_eq!(settings["qwenAudio"]["hasApiKey"], false);
    assert_eq!(settings["qwenAudio"]["runtime"]["installed"], true);

    let (status, readiness) = http_json(gw.port, "GET", "/api/voice/readiness", None);
    assert_eq!(status, 200, "readiness failed: {readiness}");
    assert_eq!(readiness["ready"], false);

    // 2. STT without API key returns 503 with lowercase `voice_not_ready` + `readiness`.
    let (status, stt_body) = http_raw(
        gw.port,
        &format!(
            "POST /api/voice/stt HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: multipart/form-data; boundary=xyz\r\nContent-Length: 10\r\nConnection: close\r\n\r\n--xyz--\r\n",
            gw.port
        ),
    );
    assert_eq!(status, 503, "stt missing key status: {stt_body}");
    let stt_json: Value = serde_json::from_str(&stt_body).unwrap();
    assert_eq!(stt_json["code"], "voice_not_ready");
    assert!(stt_json["readiness"].is_object());

    // 3. Settings POST persists Qwen API key & reflects immediately on GET.
    let (status, save_res) = http_json(
        gw.port,
        "POST",
        "/api/settings/voice",
        Some(&json!({
            "qwenAudio": {
                "apiKey": "sk-test-dashscope-1234567890",
                "model": "qwen-audio-3.0-realtime-plus",
                "voice": "longanqian",
            }
        })),
    );
    assert_eq!(status, 200, "settings POST failed: {save_res}");
    assert_eq!(save_res["ok"], true);

    let (status, settings_after) = http_json(gw.port, "GET", "/api/settings/voice", None);
    assert_eq!(status, 200);
    assert_eq!(settings_after["qwenAudio"]["hasApiKey"], true);

    // 4. Voice words routes (feedback, vocab, hotwords) all work natively.
    let (status, _) = http_json(
        gw.port,
        "POST",
        "/api/voice/feedback",
        Some(&json!({ "raw": "测式", "refined": "测试", "userFinal": "测试通过" })),
    );
    assert_eq!(status, 200);
    let (status, vocab) = http_json(gw.port, "GET", "/api/voice/vocab", None);
    assert_eq!(status, 200);
    assert!(vocab.is_array());
    let (status, hw) = http_json(gw.port, "GET", "/api/voice/hotwords", None);
    assert_eq!(status, 200);
    assert_eq!(hw["enabled"], true);
    let (status, rej) = http_json(
        gw.port,
        "POST",
        "/api/voice/hotwords/reject",
        Some(&json!({ "term": "noise" })),
    );
    assert_eq!(status, 200);
    assert_eq!(rej["ok"], true);

    // 5. Runtime GET shows installed Qwen runtime.
    let (status, rt) = http_json(gw.port, "GET", "/api/v1/voice-runtime", None);
    assert_eq!(status, 200, "voice-runtime failed: {rt}");
    assert_eq!(rt["runtime"]["installed"], true);
    assert_eq!(rt["runtime"]["state"], "ready");

    // 6. Global gateway GET -> PUT (enable) -> Launch -> Resolve -> Proxy!
    let (status, gw_before) = http_json(gw.port, "GET", "/api/v1/voice-gateway", None);
    assert_eq!(status, 200);
    assert_eq!(gw_before["gateway"]["configured"], false);

    let (status, gw_put) = http_json(
        gw.port,
        "PUT",
        "/api/v1/voice-gateway",
        Some(&json!({ "enabled": true, "provider": "qwen-audio-agent" })),
    );
    assert_eq!(status, 201, "PUT /api/v1/voice-gateway failed: {gw_put}");
    assert_eq!(gw_put["gateway"]["enabled"], true);

    let (status, launched) = http_json(
        gw.port,
        "POST",
        "/api/v1/voice-gateway/launch",
        Some(&json!({})),
    );
    assert_eq!(status, 200, "launch failed: {launched}");
    let launch_url = launched["launch"]["url"].as_str().unwrap().to_string();
    let launch_id = launch_url
        .strip_prefix("/voice-gateway/web/?session=")
        .expect("launch url should start with /voice-gateway/web/?session=")
        .to_string();

    let (status, resolved) = http_json(
        gw.port,
        "GET",
        &format!("/api/v1/voice-gateway/launch/{launch_id}"),
        None,
    );
    assert_eq!(status, 200, "launch resolve failed: {resolved}");
    assert_eq!(resolved["context"]["targetSessionId"], "__voice_router__");

    // 7. Reverse proxy `/voice-gateway/web/?session=...` strips prefix, rewrites Host, strips Origin/Referer.
    let (status, proxy_body) = http_raw(
        gw.port,
        &format!(
            "GET {launch_url} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {TOKEN}\r\nOrigin: https://evil.example\r\nReferer: https://evil.example/page\r\nConnection: close\r\n\r\n",
            gw.port
        ),
    );
    assert_eq!(status, 200, "voice web proxy failed: {proxy_body}");
    let proxied: Value = serde_json::from_str(&proxy_body).unwrap();
    assert!(proxied["path"].as_str().unwrap().starts_with("/?"));
    assert!(proxied["host"].as_str().unwrap().starts_with("127.0.0.1:"));
    assert!(proxied["origin"].is_null());
    assert!(proxied["referer"].is_null());
    assert_eq!(proxied["acpArgs"], r#"["voice-acp-agent"]"#);

    // 8. Global runtime status reports running and omits raw `url`.
    let (status, rt_status) = http_json(gw.port, "GET", "/api/v1/voice-gateway/runtime", None);
    assert_eq!(status, 200);
    assert_eq!(rt_status["runtime"]["state"], "running");
    assert!(rt_status["runtime"].get("url").is_none());

    // 9. Disable gateway stops child and proxy returns 503 voice_gateway_not_running.
    let (status, _) = http_json(
        gw.port,
        "PUT",
        "/api/v1/voice-gateway",
        Some(&json!({ "enabled": false })),
    );
    assert_eq!(status, 200);
    let (status, stopped_proxy) = http_raw(
        gw.port,
        &format!(
            "GET /voice-gateway/web/ HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {TOKEN}\r\nConnection: close\r\n\r\n",
            gw.port
        ),
    );
    assert_eq!(status, 503, "stopped proxy expected 503: {stopped_proxy}");
    let stopped_json: Value = serde_json::from_str(&stopped_proxy).unwrap();
    assert_eq!(stopped_json["error"], "voice_gateway_not_running");
}

#[test]
fn voice_acp_agent_answers_initialize_and_session_new() {
    let mut child = Command::new(GATEWAY_BIN)
        .arg("voice-acp-agent")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn voice-acp-agent");

    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);

    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": 1 }
        })
    )
    .unwrap();
    stdin.flush().unwrap();

    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let init_resp: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(init_resp["id"], 1);
    assert_eq!(init_resp["result"]["protocolVersion"], 1);
    assert_eq!(
        init_resp["result"]["agentInfo"]["name"],
        "multicc-voice-gateway"
    );

    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/new",
            "params": {}
        })
    )
    .unwrap();
    stdin.flush().unwrap();

    line.clear();
    reader.read_line(&mut line).unwrap();
    let sess_resp: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(sess_resp["id"], 2);
    assert!(sess_resp["result"]["sessionId"]
        .as_str()
        .unwrap()
        .starts_with("voice-acp-"));

    drop(stdin);
    let _ = child.wait();
}
