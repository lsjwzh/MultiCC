//! Pure-Rust (`--no-node`) integration coverage for voice REST routes:
//!   POST/OPTIONS          /api/voice/refine
//!   POST/OPTIONS          /api/voice/feedback
//!   POST/OPTIONS          /api/voice/confirm
//!   POST/OPTIONS          /api/voice/progress-summary
//!   GET/HEAD/OPTIONS      /api/voice/vocab
//!   DELETE/OPTIONS        /api/voice/vocab/:term
//!   GET/HEAD/OPTIONS      /api/voice/readiness
//!   GET/HEAD/OPTIONS      /api/voice/hotwords
//!   POST/OPTIONS          /api/voice/hotwords/reject
//!   GET/HEAD/POST/OPTIONS /api/settings/voice
//!   POST/OPTIONS          /api/settings/voice/asr-model
//!   GET/HEAD/OPTIONS      /api/voice/test-sse
use crate::common;

use std::{
    fs,
    net::TcpListener,
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::Duration,
};

use reqwest::{Client, Method, Response};
use serde_json::{json, Value};

const ACCESS: &str = "voice-routes-no-node";

struct Gateway {
    root: PathBuf,
    child: Child,
    client: Client,
    base: String,
}

impl Gateway {
    async fn start() -> Self {
        let root = std::env::temp_dir().join(format!(
            "multicc-voice-routes-{}",
            multicc_core::random_id::random_uuid_v4().expect("test ID"),
        ));
        let home = root.join("home");
        let data = root.join("data");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&data).unwrap();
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
        for key in ["SystemRoot", "SYSTEMROOT", "windir", "TEMP", "TMP"] {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
        common::configure_gateway_command(&mut cmd);
        let child = cmd.spawn().expect("spawn --no-node gateway");
        let mut gateway = Self {
            root,
            child,
            base: format!("http://127.0.0.1:{port}"),
            client: Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(10))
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
async fn voice_settings_vocab_hotwords_readiness_and_validations() {
    let gateway = Gateway::start().await;

    // Settings GET & POST persist natively.
    let get_settings = gateway.send(Method::GET, "/api/settings/voice").await;
    assert_eq!(get_settings.status(), 200);
    let settings_json: Value = get_settings.json().await.unwrap();
    assert!(settings_json.is_object());

    let post_settings = gateway
        .request(Method::POST, "/api/settings/voice")
        .json(&json!({ "voiceInput": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(post_settings.status(), 200);
    assert_eq!(post_settings.json::<Value>().await.unwrap()["ok"], true);

    // ASR model action validation + cancel.
    let bad_asr = gateway
        .request(Method::POST, "/api/settings/voice/asr-model")
        .json(&json!({ "action": "bogus" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_asr.status(), 400);
    assert_eq!(
        bad_asr.json::<Value>().await.unwrap(),
        json!({ "error": "未知操作: bogus" })
    );

    let cancel_asr = gateway
        .request(Method::POST, "/api/settings/voice/asr-model")
        .json(&json!({ "action": "cancel" }))
        .send()
        .await
        .unwrap();
    assert_eq!(cancel_asr.status(), 200);

    // Feedback, vocab read/delete, readiness, hotwords.
    let fb = gateway
        .request(Method::POST, "/api/voice/feedback")
        .json(&json!({
            "raw": "帮我打开 multi cc",
            "final": "帮我打开 MultiCC"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(fb.status(), 200);
    assert_eq!(fb.json::<Value>().await.unwrap(), json!({ "ok": true }));

    let vocab = gateway.send(Method::GET, "/api/voice/vocab").await;
    assert_eq!(vocab.status(), 200);
    let vocab_json: Value = vocab.json().await.unwrap();
    assert!(vocab_json.is_array(), "unexpected vocab: {vocab_json}");

    let del_term = gateway
        .send(Method::DELETE, "/api/voice/vocab/MultiCC")
        .await;
    assert_eq!(del_term.status(), 200);
    assert_eq!(
        gateway
            .send(Method::DELETE, "/api/voice/vocab/%E0%A4%A")
            .await
            .status(),
        400
    );

    let readiness = gateway.send(Method::GET, "/api/voice/readiness").await;
    assert_eq!(readiness.status(), 200);
    assert!(readiness.json::<Value>().await.unwrap().is_object());

    let hotwords = gateway.send(Method::GET, "/api/voice/hotwords").await;
    assert_eq!(hotwords.status(), 200);
    assert!(hotwords.json::<Value>().await.unwrap().is_object());

    let reject_empty = gateway
        .request(Method::POST, "/api/voice/hotwords/reject")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(reject_empty.status(), 400);

    let reject_ok = gateway
        .request(Method::POST, "/api/voice/hotwords/reject")
        .json(&json!({ "term": "demo-reject" }))
        .send()
        .await
        .unwrap();
    assert_eq!(reject_ok.status(), 200);
    assert_eq!(
        reject_ok.json::<Value>().await.unwrap(),
        json!({ "ok": true })
    );

    // Empty-input fast paths on refine / confirm / progress-summary.
    let refine_empty = gateway
        .request(Method::POST, "/api/voice/refine")
        .json(&json!({ "raw": "   " }))
        .send()
        .await
        .unwrap();
    assert_eq!(refine_empty.status(), 200);
    assert_eq!(
        refine_empty.json::<Value>().await.unwrap(),
        json!({ "ok": true, "text": "", "ms": 0 })
    );

    let confirm_empty = gateway
        .request(Method::POST, "/api/voice/confirm")
        .json(&json!({ "text": "  " }))
        .send()
        .await
        .unwrap();
    assert_eq!(confirm_empty.status(), 400);
    assert_eq!(
        confirm_empty.json::<Value>().await.unwrap(),
        json!({ "error": "缺少 text 或 userFeedback" })
    );

    let progress_empty = gateway
        .request(Method::POST, "/api/voice/progress-summary")
        .json(&json!({ "events": [] }))
        .send()
        .await
        .unwrap();
    assert_eq!(progress_empty.status(), 200);
    assert_eq!(progress_empty.json::<Value>().await.unwrap()["summary"], "");
}

#[tokio::test]
async fn voice_test_sse_and_options_allow_lists() {
    let gateway = Gateway::start().await;

    // HEAD returns SSE headers immediately with empty body.
    let head_sse = gateway.send(Method::HEAD, "/api/voice/test-sse").await;
    assert_eq!(head_sse.status(), 200);
    assert_eq!(
        head_sse
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("text/event-stream")
    );
    assert_eq!(
        head_sse
            .headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-cache")
    );
    assert_eq!(
        head_sse
            .headers()
            .get("x-accel-buffering")
            .and_then(|v| v.to_str().ok()),
        Some("no")
    );
    assert!(head_sse.bytes().await.unwrap().is_empty());

    // GET streams 3 timed chunks followed by [DONE].
    let get_sse = gateway.send(Method::GET, "/api/voice/test-sse").await;
    assert_eq!(get_sse.status(), 200);
    let body = get_sse.text().await.unwrap();
    assert!(body.contains("SSE test chunk 1"), "{body}");
    assert!(body.contains("SSE test chunk 3"), "{body}");
    assert!(body.ends_with("data: [DONE]\n\n"), "{body}");

    for (path, allow) in [
        ("/api/voice/refine", "POST"),
        ("/api/voice/feedback", "POST"),
        ("/api/voice/confirm", "POST"),
        ("/api/voice/progress-summary", "POST"),
        ("/api/voice/vocab", "GET,HEAD"),
        ("/api/voice/vocab/demo", "DELETE"),
        ("/api/voice/readiness", "GET,HEAD"),
        ("/api/voice/hotwords", "GET,HEAD"),
        ("/api/voice/hotwords/reject", "POST"),
        ("/api/settings/voice", "GET,HEAD,POST"),
        ("/api/settings/voice/asr-model", "POST"),
        ("/api/voice/test-sse", "GET,HEAD"),
    ] {
        let opts = gateway.send(Method::OPTIONS, path).await;
        assert_eq!(opts.status(), 200, "{path}");
        assert_eq!(
            opts.headers().get("allow").and_then(|v| v.to_str().ok()),
            Some(allow),
            "{path}"
        );
    }

    assert_eq!(
        gateway
            .send(Method::GET, "/api/voice/refine")
            .await
            .status(),
        404
    );
}
