#![recursion_limit = "256"]

//! Pure-Rust (`--no-node`) integration coverage for the 18 push routes:
//! web-push subscriptions, Bark devices, FCM devices, and plugin channel
//! subscriptions.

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
const VALID_ID: &str = "abcdefghijklmnop"; // 16 chars, within [16,128]
const VALID_BINDING: &str = "mnopqrstuvwxyz01";
const VALID_TOKEN: &str = "ABCDEFGHIJ_KL:mnopqrstuv"; // 24 chars, within [20,4096]

fn unique(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "multicc-gateway-push-routes-{}-{tag}-{nanos}",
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
    fn start_no_node(tag: &str, setup: impl FnOnce(&PathBuf, &PathBuf)) -> Self {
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
        let child = command.spawn().expect("spawn standalone multicc-gateway");
        let mut gateway = Self { dir, port, child };
        let deadline = Instant::now() + Duration::from_secs(15);
        while TcpStream::connect(("127.0.0.1", port)).is_err() {
            if let Ok(Some(status)) = gateway.child.try_wait() {
                panic!(
                    "standalone gateway exited early ({status})\n{}",
                    gateway.log()
                );
            }
            if Instant::now() >= deadline {
                panic!("standalone gateway never bound port\n{}", gateway.log());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        gateway
    }

    fn log(&self) -> String {
        fs::read_to_string(self.dir.join("gateway.log")).unwrap_or_default()
    }

    fn exchange(
        &self,
        method: &str,
        url: &str,
        content_type: Option<&str>,
        body: Option<&[u8]>,
    ) -> Response {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let payload = body.unwrap_or(&[]);
        let mut raw = format!(
            "{method} {url} HTTP/1.1\r\nHost: localhost\r\nX-Access-Token: {TOKEN}\r\nConnection: close\r\n"
        );
        if let Some(ct) = content_type {
            raw.push_str(&format!("Content-Type: {ct}\r\n"));
        }
        if body.is_some() {
            raw.push_str(&format!("Content-Length: {}\r\n", payload.len()));
        }
        raw.push_str("\r\n");
        let mut wire = raw.into_bytes();
        wire.extend_from_slice(payload);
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

    fn get(&self, url: &str) -> Response {
        self.exchange("GET", url, None, None)
    }

    fn options(&self, url: &str) -> Response {
        self.exchange("OPTIONS", url, None, None)
    }

    fn post(&self, url: &str, body: &Value) -> Response {
        let bytes = body.to_string().into_bytes();
        self.exchange("POST", url, Some("application/json"), Some(&bytes))
    }

    fn send(&self, method: &str, url: &str, body: &Value) -> Response {
        let bytes = body.to_string().into_bytes();
        self.exchange(method, url, Some("application/json"), Some(&bytes))
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        common::terminate_gateway_child(&mut self.child);
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn no_node_web_push_subscriptions_validation_and_options() {
    let gateway = Gateway::start_no_node("no-node-web-push", |_, _| {});

    // Missing endpoint rejected with 400.
    let bad = gateway.post("/api/push/subscribe", &json!({}));
    assert_eq!(bad.status, 400, "{}", bad.body);

    let endpoint = "https://push.example.test/sub/1";
    let sub = json!({
        "endpoint": endpoint,
        "keys": { "p256dh": "BEl62iUYgUivxIkv69yViEuiBIa-Ib9-SkvMeAtA3LFgDzkrxZJjSgSnfckjBJuBkr3qBUYIHBQFLXYp5Nksh8U", "auth": "tBHItJI5svbpez7KI4CCXg" }
    });
    let created = gateway.post("/api/push/subscribe", &sub);
    assert_eq!(created.status, 200, "{}", created.body);
    assert_eq!(created.json()["ok"], true);

    let validated = gateway.post("/api/push/validate", &json!({ "endpoint": endpoint }));
    assert_eq!(validated.status, 200, "{}", validated.body);
    assert_eq!(validated.json()["known"], true);

    let missing_ep = gateway.post("/api/push/validate", &json!({}));
    assert_eq!(missing_ep.status, 400);

    let removed = gateway.send(
        "DELETE",
        "/api/push/subscribe",
        &json!({ "endpoint": endpoint }),
    );
    assert_eq!(removed.status, 200, "{}", removed.body);
    assert_eq!(removed.json()["ok"], true);

    let after = gateway.post("/api/push/validate", &json!({ "endpoint": endpoint }));
    assert_eq!(after.status, 200);
    assert_eq!(after.json()["known"], false);

    // Non-JSON /api/push/notify returns 415.
    let non_json = gateway.exchange(
        "POST",
        "/api/push/notify",
        Some("text/plain"),
        Some(b"hello"),
    );
    assert_eq!(non_json.status, 415, "{}", non_json.body);

    // Unconfigured webhook returns 400.
    let no_hook = gateway.post("/api/push/test-webhook", &json!({}));
    assert_eq!(no_hook.status, 400, "{}", no_hook.body);

    // OPTIONS Allow headers match Express registration order.
    assert_eq!(
        gateway.options("/api/push/fcm").header("allow"),
        Some("GET,HEAD,POST,DELETE")
    );
    assert_eq!(
        gateway.options("/api/push/bark-devices").header("allow"),
        Some("GET,HEAD,POST")
    );
    assert_eq!(
        gateway
            .options("/api/push/channel-subscriptions")
            .header("allow"),
        Some("GET,HEAD,PUT,POST")
    );
    assert_eq!(
        gateway.options("/api/push/subscribe").header("allow"),
        Some("POST,DELETE")
    );
}

#[test]
fn no_node_bark_devices_crud_and_test() {
    // Tiny loopback Bark HTTP stub returning `{"code":200}`.
    let bark_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let bark_port = bark_listener.local_addr().unwrap().port();
    let bark_handle = std::thread::spawn(move || {
        if let Ok((mut stream, _)) = bark_listener.accept() {
            let mut buf = [0u8; 2048];
            let _ = stream.read(&mut buf);
            let body = r#"{"code":200,"message":"success"}"#;
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(reply.as_bytes());
        }
    });

    let gateway = Gateway::start_no_node("no-node-bark", |_, _| {});
    let initial = gateway.get("/api/push/bark-devices");
    assert_eq!(initial.status, 200);
    assert_eq!(initial.json(), json!({"devices": []}));

    let bad = gateway.post("/api/push/bark-devices", &json!({"action": "bogus"}));
    assert_eq!(bad.status, 400);
    assert_eq!(bad.json()["error"], "invalid_action");

    let url = format!("http://127.0.0.1:{bark_port}/mykey123");
    let added = gateway.post(
        "/api/push/bark-devices",
        &json!({"action": "add", "name": "My iPhone", "url": url}),
    );
    assert_eq!(added.status, 200, "{}", added.body);
    let added_json = added.json();
    assert_eq!(added_json["ok"], true);
    let device_id = added_json["id"].as_str().unwrap().to_owned();
    assert_eq!(added_json["devices"].as_array().unwrap().len(), 1);
    assert_eq!(added_json["devices"][0]["name"], "My iPhone");
    assert_eq!(added_json["devices"][0]["enabled"], true);

    // Duplicate URL rejected with 409.
    let dup = gateway.post(
        "/api/push/bark-devices",
        &json!({"action": "add", "name": "Other", "url": url}),
    );
    assert_eq!(dup.status, 409);
    assert_eq!(dup.json()["error"], "device_already_added");

    // Rename & toggle.
    let updated = gateway.post(
        "/api/push/bark-devices",
        &json!({"action": "update", "id": device_id, "name": "Work Phone", "enabled": false}),
    );
    assert_eq!(updated.status, 200);
    assert_eq!(updated.json()["devices"][0]["name"], "Work Phone");
    assert_eq!(updated.json()["devices"][0]["enabled"], false);

    // Single-device Bark test reaches our loopback stub.
    let tested = gateway.post(
        "/api/push/bark-devices",
        &json!({"action": "test", "id": device_id}),
    );
    assert_eq!(tested.status, 200, "{}", tested.body);
    assert_eq!(tested.json()["ok"], true);
    assert_eq!(tested.json()["accepted"], 1);

    // Remove device.
    let removed = gateway.post(
        "/api/push/bark-devices",
        &json!({"action": "remove", "id": device_id}),
    );
    assert_eq!(removed.status, 200);
    assert_eq!(removed.json()["devices"], json!([]));

    // Removing again returns 404.
    let missing = gateway.post(
        "/api/push/bark-devices",
        &json!({"action": "remove", "id": device_id}),
    );
    assert_eq!(missing.status, 404);
    assert_eq!(missing.json()["error"], "device_not_found");

    let _ = bark_handle.join();
}

#[test]
fn no_node_fcm_crud_and_honest_unconfigured_test() {
    let gateway = Gateway::start_no_node("no-node-fcm", |_, _| {});
    let status = gateway.get("/api/push/fcm");
    assert_eq!(status.status, 200);
    assert_eq!(
        status.json(),
        json!({"configured": false, "devices": 0, "storageAvailable": true})
    );

    let invalid = gateway.post("/api/push/fcm", &json!({"id": "short"}));
    assert_eq!(invalid.status, 400);
    assert_eq!(invalid.json()["error"], "INVALID_FCM_DEVICE");

    let reg = gateway.post(
        "/api/push/fcm",
        &json!({"id": VALID_ID, "binding": VALID_BINDING, "token": VALID_TOKEN, "locale": "en"}),
    );
    assert_eq!(reg.status, 200, "{}", reg.body);
    assert_eq!(reg.json(), json!({"status": 200, "ok": true}));
    assert!(gateway.dir.join("data/fcm-tokens.json").exists());

    let after = gateway.get("/api/push/fcm");
    assert_eq!(after.status, 200);
    assert_eq!(after.json()["devices"], 1);

    // Test without FCM credentials returns honest 502, never 503 rust_backend_unavailable.
    let test = gateway.post("/api/push/fcm/test", &json!({"id": VALID_ID}));
    assert_eq!(test.status, 502, "{}", test.body);
    assert_eq!(test.json()["ok"], false);
    assert_eq!(test.json()["code"], "fcm_not_configured");

    let rem = gateway.send("DELETE", "/api/push/fcm", &json!({"id": VALID_ID}));
    assert_eq!(rem.status, 200);
    assert_eq!(rem.json(), json!({"status": 200, "ok": true}));

    let empty = gateway.get("/api/push/fcm");
    assert_eq!(empty.status, 200);
    assert_eq!(empty.json()["devices"], 0);
}

#[cfg(unix)]
#[test]
fn no_node_channel_subscriptions_crud_and_resident_deliver_rpc() {
    use std::os::unix::fs::PermissionsExt;

    let gateway = Gateway::start_no_node("no-node-channels", |_dir, data| {
        let plugin_dir = data.join("plugins/mock-chan");
        fs::create_dir_all(&plugin_dir).unwrap();
        let bin = plugin_dir.join("mock-chan");
        let log_file = data.join("mock-chan-deliver.jsonl");
        let script = format!(
            r#"#!/bin/sh
printf '{{"event":"hello","protocol":1,"version":"0.1.0"}}\n'
while IFS= read -r line; do
  id=$(printf '%s\n' "$line" | /usr/bin/sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"type":"targets"'*)
      printf '{{"id":%s,"ok":true,"data":{{"targets":[{{"id":"user_1","name":"Alice"}},{{"id":"user_2","name":"Bob"}}]}}}}\n' "$id"
      ;;
    *'"type":"deliver"'*)
      printf '%s\n' "$line" >> "{}"
      printf '{{"id":%s,"ok":true,"data":{{"deliveryId":"dlv_1"}}}}\n' "$id"
      ;;
    *)
      printf '{{"id":%s,"ok":true,"data":{{}}}}\n' "$id"
      ;;
  esac
done
"#,
            log_file.display()
        );
        fs::write(&bin, script).unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(
            plugin_dir.join("plugin.json"),
            json!({
                "id": "mock-chan",
                "name": "Mock Channel",
                "version": "0.1.0",
                "commands": [{ "name": "ping", "description": "Ping mock channel" }],
                "engine": { "type": "command", "resident": true, "binary": "mock-chan" },
                "channel": { "label": "Mock" }
            })
            .to_string(),
        )
        .unwrap();
    });

    // Wait for resident plugin to become ready via GET /api/channels.
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut ready = false;
    while Instant::now() < deadline {
        let ch = gateway.get("/api/channels");
        if ch.status == 200
            && ch
                .json()
                .get("plugins")
                .and_then(Value::as_array)
                .is_some_and(|list| {
                    list.iter()
                        .any(|p| p["id"] == "mock-chan" && p["ready"] == true)
                })
        {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(ready, "mock resident channel plugin never became ready");

    // Initial GET.
    let initial = gateway.get("/api/push/channel-subscriptions");
    assert_eq!(initial.status, 200);
    assert_eq!(initial.json()["subscriptions"], json!([]));

    // Unknown target on running plugin is rejected.
    let unknown = gateway.post(
        "/api/push/channel-subscriptions",
        &json!({"plugin": "mock-chan", "target": "ghost_target"}),
    );
    assert_eq!(unknown.status, 400, "{}", unknown.body);
    assert_eq!(unknown.json()["code"], "unknownTarget");

    // Upsert valid target.
    let upserted = gateway.post(
        "/api/push/channel-subscriptions",
        &json!({"plugin": "mock-chan", "target": "user_1"}),
    );
    assert_eq!(upserted.status, 200, "{}", upserted.body);
    let subs = upserted.json()["subscriptions"].clone();
    assert_eq!(subs.as_array().unwrap().len(), 1);
    let sub_id = subs[0]["id"].as_str().unwrap().to_owned();
    assert_eq!(subs[0]["categories"], json!(["question", "error"]));

    // Replace with PUT (custom categories + second target).
    let replaced = gateway.send(
        "PUT",
        "/api/push/channel-subscriptions",
        &json!({
            "subscriptions": [
                {"id": sub_id, "plugin": "mock-chan", "target": "user_1", "categories": ["done", "error"], "enabled": true},
                {"plugin": "mock-chan", "target": "user_2", "categories": ["question"], "enabled": false}
            ]
        }),
    );
    assert_eq!(replaced.status, 200, "{}", replaced.body);
    assert_eq!(
        replaced.json()["subscriptions"].as_array().unwrap().len(),
        2
    );
    assert!(gateway.dir.join("data/channel-subscriptions.json").exists());

    // Duplicate (plugin, target) rejected.
    let dup = gateway.send(
        "PUT",
        "/api/push/channel-subscriptions",
        &json!({
            "subscriptions": [
                {"plugin": "mock-chan", "target": "user_1"},
                {"plugin": "mock-chan", "target": "user_1"}
            ]
        }),
    );
    assert_eq!(dup.status, 400);
    assert_eq!(dup.json()["code"], "duplicate");

    // Test channel dispatches `type: "deliver"` RPC to resident plugin.
    let test = gateway.post(
        "/api/push/test-channel",
        &json!({"plugin": "mock-chan", "target": "user_1"}),
    );
    assert_eq!(test.status, 200, "{}", test.body);
    assert_eq!(test.json()["ok"], true);
    assert_eq!(test.json()["receipt"]["deliveryId"], "dlv_1");
    let logged = fs::read_to_string(gateway.dir.join("data/mock-chan-deliver.jsonl")).unwrap();
    assert!(logged.contains("\"type\":\"deliver\""), "logged: {logged}");
    assert!(logged.contains("\"target\":\"user_1\""), "logged: {logged}");

    // Delete subscription by id.
    let deleted = gateway.exchange(
        "DELETE",
        &format!("/api/push/channel-subscriptions/{sub_id}"),
        None,
        None,
    );
    assert_eq!(deleted.status, 200, "{}", deleted.body);
    assert_eq!(deleted.json()["subscriptions"].as_array().unwrap().len(), 1);

    // Deleting missing id returns 404.
    let missing = gateway.exchange(
        "DELETE",
        &format!("/api/push/channel-subscriptions/{sub_id}"),
        None,
        None,
    );
    assert_eq!(missing.status, 404);
    assert_eq!(missing.json()["code"], "notFound");
}
