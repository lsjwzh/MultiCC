//! Pure-Rust (`--no-node`) integration coverage for plugin UI files, channel
//! status/targets, channel recheck, and plugin management endpoints.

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
const EXTERNAL_IP: &str = "203.0.113.9";

fn unique(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "multicc-gateway-plugins-{}-{tag}-{nanos}",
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
    bytes: Vec<u8>,
}

impl Response {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn body(&self) -> String {
        String::from_utf8_lossy(&self.bytes).into_owned()
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.bytes).unwrap_or_else(|error| {
            panic!(
                "not JSON ({error}): status={} body={:?}",
                self.status,
                self.body()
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
        // An existing empty directory list avoids first-run Git setup in the isolated HOME.
        fs::write(data.join("directories.json"), b"[]").unwrap();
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
        let child = command.spawn().expect("spawn standalone multicc-gateway");
        let mut gateway = Self { dir, port, child };
        let deadline = Instant::now() + Duration::from_secs(if cfg!(windows) { 30 } else { 15 });
        while Instant::now() < deadline {
            if let Ok(Some(status)) = gateway.child.try_wait() {
                panic!("standalone gateway exited ({status})\n{}", gateway.log());
            }
            if let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                if stream
                    .write_all(
                        b"GET /readyz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
                    )
                    .is_ok()
                {
                    let mut reply = Vec::new();
                    let _ = stream.read_to_end(&mut reply);
                    if reply.starts_with(b"HTTP/1.1 200") {
                        return gateway;
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("standalone gateway never became ready\n{}", gateway.log());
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
            reply[split + 4..].to_vec()
        } else {
            Vec::new()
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
            bytes: body_bytes,
        }
    }

    fn post_json(&self, url: &str, headers: &[(&str, &str)], body: &str) -> Response {
        let mut all = headers.to_vec();
        all.push(("Content-Type", "application/json"));
        self.exchange("POST", url, &all, body.as_bytes())
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        common::terminate_gateway_child(&mut self.child);
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn local() -> Vec<(&'static str, &'static str)> {
    vec![("X-Access-Token", TOKEN)]
}

fn external() -> Vec<(&'static str, &'static str)> {
    vec![("X-Forwarded-For", EXTERNAL_IP), ("X-Access-Token", TOKEN)]
}

#[cfg(unix)]
#[test]
fn web2api_balance_uses_resident_quota_and_replays_the_cached_windows() {
    use std::os::unix::fs::PermissionsExt;

    let gateway = Gateway::start("web2api", |_, data| {
        let dir = data.join("plugins/gemini-web2api");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("plugin.json"),
            json!({
                "id":"gemini-web2api","name":"Gemini Web2API","version":"0.3.4",
                "engine":{"type":"command","resident":true,"binary":"fixture"},
                "commands":["quota"]
            })
            .to_string(),
        )
        .unwrap();
        let script = dir.join("fixture");
        fs::write(&script, r#"#!/bin/sh
echo '{"event":"hello","version":"0.3.4"}'
while IFS= read -r request; do
  case "$request" in
    *sk-fixture*) exit 1 ;;
    *'"command":"quota"'*) ;;
    *) continue ;;
  esac
  id=$(printf '%s' "$request" | sed -E 's/.*"id":([0-9]+).*/\1/')
  printf '{"id":%s,"ok":true,"data":{"buckets":[{"window":"5h","used_percent":12},{"window":"weekly","used_percent":64}]}}\n' "$id"
done
"#).unwrap();
        fs::set_permissions(script, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(data.join("providers.json"), json!([{
            "id":"local-line","appType":"codex","name":"Local","apiFormat":"openai_responses",
            "settingsConfig":{"auth":{"OPENAI_API_KEY":"sk-fixture"},
                "config":"model = \"gemini-4-neon\"\nmodel_provider = \"custom\"\n[model_providers.custom]\nbase_url = \"http://127.0.0.1:3000/services/gemini-web2api/v1\"\nwire_api = \"responses\"\n"}
        }]).to_string()).unwrap();
    });
    let path = "/api/providers/codex/local-line/balance";
    let deadline = Instant::now() + Duration::from_secs(5);
    let result = loop {
        let result = gateway.exchange("GET", path, &local(), &[]).json();
        if result["ok"] == true || Instant::now() >= deadline {
            break result;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(result["ok"], true, "{result}\n{}", gateway.log());
    assert_eq!(result["dto"]["provider"], "gemini-web2api");
    let cached = gateway
        .exchange("GET", &format!("{path}?cached=1"), &local(), &[])
        .json();
    assert_eq!(cached["cached"], true);
    for view in [&result, &result["snapshot"], &cached] {
        let text = view["bar"]["text"].as_str().unwrap();
        assert!(
            text.contains("5h 88%") && text.contains("1wk 36%"),
            "{view}"
        );
        assert_eq!(view["dto"]["kind"], "window");
    }
}

#[test]
fn no_node_channels_recheck_reads_native_session_states() {
    let gateway = Gateway::start("no-node-recheck", |_dir, data| {
        fs::write(
            data.join("sessions.json"),
            json!([
                {"id": "s-err", "kind": "chat", "label": "E", "taskState": {"classifyState": "E"}},
                {"id": "s-wait", "kind": "chat", "label": "W", "taskState": {"classifyState": "W"}},
                {"id": "s-done", "kind": "chat", "label": "D", "taskState": {"classifyState": "D"}},
                {"id": "s-bg", "kind": "chat", "label": "B", "taskState": {"classifyState": "B"}}
            ])
            .to_string(),
        )
        .unwrap();
    });

    // Remote client is refused with 403.
    let remote = gateway.post_json(
        "/api/channels/recheck",
        &external(),
        &json!({"items": [{"sessionId": "s-err", "category": "error"}]}).to_string(),
    );
    assert_eq!(remote.status, 403, "{}", remote.body());

    // Local client checks native session states without Node.
    let reply = gateway.post_json(
        "/api/channels/recheck",
        &local(),
        &json!({
            "items": [
                {"sessionId": "s-err", "category": "error"},
                {"sessionId": "s-done", "category": "error"},
                {"sessionId": "s-wait", "category": "question"},
                {"sessionId": "s-done", "category": "question"},
                {"sessionId": "s-bg", "category": "background"},
                {"sessionId": "s-err", "category": "done"},
                {"sessionId": "s-missing", "category": "error"}
            ]
        })
        .to_string(),
    );
    assert_eq!(reply.status, 200, "{}", reply.body());
    let items = reply.json()["items"].as_array().unwrap().clone();
    assert_eq!(items.len(), 7);
    assert_eq!(items[0]["active"], true);
    assert_eq!(items[1]["active"], false);
    assert_eq!(items[2]["active"], true);
    assert_eq!(items[3]["active"], true);
    assert_eq!(items[4]["active"], true);
    assert_eq!(items[5]["active"], true);
    assert_eq!(items[6]["active"], false);
}

#[test]
fn no_node_plugin_ui_files_channels_and_options() {
    let gateway = Gateway::start("no-node-files", |_dir, data| {
        let ui_dir = data.join("plugins/demo-ui/ui");
        fs::create_dir_all(&ui_dir).unwrap();
        fs::write(ui_dir.join("panel.js"), "console.log('demo');\n").unwrap();
        fs::write(ui_dir.join("secret.txt"), "internal").unwrap();
        fs::write(
            data.join("plugins/demo-ui/plugin.json"),
            json!({
                "id": "demo-ui",
                "name": "Demo UI",
                "version": "1.0.0",
                "ui": "ui/panel.js",
                "engine": { "type": "command", "binary": "demo-bin" },
                "commands": [{ "name": "hello", "description": "Hello" }]
            })
            .to_string(),
        )
        .unwrap();
    });

    // Static JS asset is public (no token needed even from external peer).
    let js = gateway.exchange(
        "GET",
        "/plugins/demo-ui/ui/panel.js",
        &[("X-Forwarded-For", EXTERNAL_IP)],
        &[],
    );
    assert_eq!(js.status, 200, "{}", js.body());
    assert!(js.body().contains("console.log('demo')"));

    // Non-public file extension requires auth from external peer.
    let unauth_txt = gateway.exchange(
        "GET",
        "/plugins/demo-ui/ui/secret.txt",
        &[("X-Forwarded-For", EXTERNAL_IP)],
        &[],
    );
    assert_eq!(unauth_txt.status, 302);

    let authed_txt = gateway.exchange("GET", "/plugins/demo-ui/ui/secret.txt", &external(), &[]);
    assert_eq!(authed_txt.status, 200, "{}", authed_txt.body());
    assert_eq!(authed_txt.body(), "internal");

    // Path traversal is blocked.
    let traversal = gateway.exchange("GET", "/plugins/demo-ui/..%2Fplugin.json", &local(), &[]);
    assert!(
        traversal.status == 400 || traversal.status == 403 || traversal.status == 404,
        "unexpected traversal status {}: {}",
        traversal.status,
        traversal.body()
    );

    // Missing plugin returns 404.
    let missing = gateway.exchange("GET", "/plugins/no-such-plugin/panel.js", &local(), &[]);
    assert_eq!(missing.status, 404);

    // Channels listing & targets work natively.
    let channels = gateway.exchange("GET", "/api/channels", &local(), &[]);
    assert_eq!(channels.status, 200, "{}", channels.body());
    assert!(channels.json()["plugins"].is_array());

    let targets = gateway.exchange("GET", "/api/channels/targets", &local(), &[]);
    assert_eq!(targets.status, 200, "{}", targets.body());
    assert!(targets.json()["channels"].is_array());

    // Plugin list endpoint works natively.
    let plugins = gateway.exchange("GET", "/api/plugins", &local(), &[]);
    assert_eq!(plugins.status, 200, "{}", plugins.body());
    assert!(plugins.json()["plugins"].is_array());

    // OPTIONS Allow headers.
    let opt_ch = gateway.exchange("OPTIONS", "/api/channels", &local(), &[]);
    assert_eq!(opt_ch.status, 200);
    assert_eq!(opt_ch.header("allow"), Some("GET,HEAD"));

    let opt_recheck = gateway.exchange("OPTIONS", "/api/channels/recheck", &local(), &[]);
    assert_eq!(opt_recheck.status, 200);
    assert_eq!(opt_recheck.header("allow"), Some("POST"));
}
