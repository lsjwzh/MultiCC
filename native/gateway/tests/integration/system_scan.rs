//! Pure-Rust (`--no-node`) integration coverage for:
//!   GET/HEAD/OPTIONS /api/server-info
//!   GET/HEAD/OPTIONS /api/version-check
//!   GET/HEAD/OPTIONS /api/debug/codex-proxy-trace
//!   GET/HEAD/OPTIONS /api/scan/history
//!   GET/HEAD/OPTIONS /api/scan/status
//!   POST/OPTIONS     /api/scan/run
use crate::common;

use std::{
    fs,
    io::{Read, Write},
    net::{Shutdown, TcpListener},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use reqwest::{Client, Method, Response};
use serde_json::{json, Value};

const ACCESS: &str = "system-scan-no-node";

struct StubReleases {
    url: String,
    stop: Arc<AtomicBool>,
    hits: Arc<AtomicUsize>,
    thread: Option<JoinHandle<()>>,
}

impl StubReleases {
    fn start(status: &str, body: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let hits = Arc::new(AtomicUsize::new(0));
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let stop_bg = Arc::clone(&stop);
        let hits_bg = Arc::clone(&hits);
        let thread = thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        // On macOS/BSD, sockets accepted from a nonblocking listener inherit
                        // O_NONBLOCK; switch back to blocking so read() waits for the request
                        // headers instead of returning WouldBlock and closing with TCP RST.
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                        let mut req = Vec::with_capacity(512);
                        let mut buf = [0u8; 1024];
                        while req.len() < 8192 {
                            match stream.read(&mut buf) {
                                Ok(0) => break,
                                Ok(n) => {
                                    req.extend_from_slice(&buf[..n]);
                                    if req.windows(4).any(|w| w == b"\r\n\r\n") {
                                        break;
                                    }
                                }
                                Err(_) => break,
                            }
                        }
                        hits_bg.fetch_add(1, Ordering::Relaxed);
                        let _ = stream.write_all(response.as_bytes());
                        let _ = stream.flush();
                        let _ = stream.shutdown(Shutdown::Write);
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            url: format!("http://127.0.0.1:{port}/releases/latest"),
            stop,
            hits,
            thread: Some(thread),
        }
    }

    fn hits(&self) -> usize {
        self.hits.load(Ordering::Relaxed)
    }
}

impl Drop for StubReleases {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Gateway {
    root: PathBuf,
    port: u16,
    child: Child,
    client: Client,
    base: String,
}

impl Gateway {
    async fn start(seed: impl FnOnce(&Path), releases_url: Option<&str>) -> Self {
        let root = std::env::temp_dir().join(format!(
            "multicc-system-scan-{}",
            multicc_core::random_id::random_uuid_v4().expect("test ID"),
        ));
        let home = root.join("home");
        let data = root.join("data");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&data).unwrap();
        seed(&root);
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let log_path = root.join("gateway.log");
        let log = fs::File::create(&log_path).unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_multicc-gateway"));
        cmd.args(["serve", "--cwd"])
            .arg(&root)
            .arg("--no-node")
            .env_clear()
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("MULTICC_DATA_DIR", &data)
            .env("HOST", "127.0.0.1")
            .env("PORT", port.to_string())
            .env("ACCESS_TOKEN", ACCESS)
            .env("MULTICC_LAN_DISCOVERY", "0")
            .env("MULTICC_HIBERNATION_DISABLED", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log));
        if let Some(url) = releases_url {
            cmd.env("MULTICC_VERSION_CHECK_RELEASES_URL", url);
        }
        for key in ["SystemRoot", "SYSTEMROOT", "windir", "TEMP", "TMP"] {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
        common::configure_gateway_command(&mut cmd);
        let child = cmd.spawn().expect("spawn --no-node gateway");
        let mut gateway = Self {
            root,
            port,
            child,
            base: format!("http://127.0.0.1:{port}"),
            client: Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(5))
                .build()
                .unwrap(),
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while std::time::Instant::now() < deadline {
            if let Some(status) = gateway.child.try_wait().unwrap() {
                panic!("gateway exited early ({status})\n{}", gateway.log());
            }
            if gateway
                .request(Method::GET, "/readyz")
                .send()
                .await
                .is_ok_and(|r| r.status().is_success())
            {
                return gateway;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("gateway did not become ready\n{}", gateway.log());
    }

    fn log(&self) -> String {
        fs::read_to_string(self.root.join("gateway.log")).unwrap_or_default()
    }

    fn request(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        self.client
            .request(method, format!("{}{path}", self.base))
            .header("x-access-token", ACCESS)
    }

    async fn send(&self, method: Method, path: &str) -> Response {
        self.request(method, path).send().await.unwrap()
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        common::terminate_gateway_child(&mut self.child);
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[tokio::test]
async fn server_info_proxy_trace_and_scan_routes_answer_natively() {
    let gateway = Gateway::start(
        |root| {
            fs::write(root.join("package.json"), r#"{"version":"2.9.0"}"#).unwrap();
        },
        None,
    )
    .await;

    let info = gateway.send(Method::GET, "/api/server-info").await;
    assert_eq!(info.status(), 200);
    let info_json: Value = info.json().await.unwrap();
    assert_eq!(info_json["port"], gateway.port);
    assert_eq!(info_json["bindHost"], "127.0.0.1");
    assert_eq!(info_json["authRequired"], true);
    assert_eq!(info_json["version"], "2.9.0");
    assert!(info_json["uptimeMs"].is_number());
    assert!(info_json["startedAt"].is_string());

    let trace = gateway
        .send(Method::GET, "/api/debug/codex-proxy-trace?limit=50")
        .await;
    assert_eq!(trace.status(), 200);
    let trace_json: Value = trace.json().await.unwrap();
    assert_eq!(trace_json, json!({ "entries": [] }));

    let history = gateway
        .send(Method::GET, "/api/scan/history?limit=10")
        .await;
    assert_eq!(history.status(), 200);
    let hist_json: Value = history.json().await.unwrap();
    assert_eq!(hist_json, json!({ "seq": 0, "kept": 0, "passes": [] }));

    let status = gateway.send(Method::GET, "/api/scan/status").await;
    assert_eq!(status.status(), 200);
    let status_json: Value = status.json().await.unwrap();
    assert_eq!(status_json["running"], false);

    // Reject relative scan path with 400.
    let bad_run = gateway
        .request(Method::POST, "/api/scan/run")
        .json(&json!({ "path": "relative/path" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_run.status(), 400);
}

#[tokio::test]
async fn version_check_reports_update_current_error_and_missing_metadata() {
    let newer = StubReleases::start("200 OK", r#"{"tag_name":"v3.1.0"}"#);
    let gateway = Gateway::start(
        |root| {
            fs::write(root.join("package.json"), r#"{"version":"2.9.0"}"#).unwrap();
            fs::write(root.join(".multicc_channel"), "# channel: stable\n").unwrap();
        },
        Some(&newer.url),
    )
    .await;

    let resp = gateway.send(Method::GET, "/api/version-check").await;
    assert_eq!(resp.status(), 200);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["current"], "2.9.0");
    assert_eq!(body["channel"], "stable");
    assert_eq!(body["latest"], "v3.1.0");
    assert_eq!(body["latestVersion"], "3.1.0");
    assert_eq!(body["updateAvailable"], true);
    assert_eq!(body["apiError"], false);
    assert_eq!(newer.hits(), 1);

    let current = StubReleases::start("200 OK", r#"{"tag_name":"v2.9.0"}"#);
    let same = Gateway::start(
        |root| {
            fs::write(root.join("package.json"), r#"{"version":"2.9.0"}"#).unwrap();
        },
        Some(&current.url),
    )
    .await;
    let body: Value = same
        .send(Method::GET, "/api/version-check")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(body["updateAvailable"], false);
    assert_eq!(body["latest"], "v2.9.0");

    let broken = StubReleases::start("500 Internal Server Error", "not-json");
    let err_gw = Gateway::start(
        |root| {
            fs::write(root.join("package.json"), r#"{"version":"2.9.0"}"#).unwrap();
        },
        Some(&broken.url),
    )
    .await;
    let body: Value = err_gw
        .send(Method::GET, "/api/version-check")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(body["apiError"], true);
    assert_eq!(body["latest"], Value::Null);
    assert_eq!(body["updateAvailable"], false);

    // Missing package.json falls back to frozen default DTO without hitting releases URL.
    let no_meta = Gateway::start(|_| {}, Some(&newer.url)).await;
    let body: Value = no_meta
        .send(Method::GET, "/api/version-check")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(body["current"], "0.0.0");
    assert_eq!(body["apiError"], true);
}

#[tokio::test]
async fn options_head_and_claim_boundaries() {
    let gateway = Gateway::start(
        |root| {
            fs::write(root.join("package.json"), r#"{"version":"2.9.0"}"#).unwrap();
        },
        None,
    )
    .await;

    for path in [
        "/api/server-info",
        "/api/version-check",
        "/api/debug/codex-proxy-trace",
        "/api/scan/history",
        "/api/scan/status",
    ] {
        let opts = gateway.send(Method::OPTIONS, path).await;
        assert_eq!(opts.status(), 200, "{path}");
        assert_eq!(
            opts.headers().get("allow").and_then(|v| v.to_str().ok()),
            Some("GET,HEAD"),
            "{path}"
        );
    }

    let head = gateway.send(Method::HEAD, "/api/scan/history").await;
    assert_eq!(head.status(), 200);
    assert!(head.bytes().await.unwrap().is_empty());

    assert_eq!(
        gateway
            .send(Method::POST, "/api/server-info")
            .await
            .status(),
        404
    );
    assert_eq!(
        gateway
            .send(Method::GET, "/api/scan/history/extra")
            .await
            .status(),
        404
    );
}
