//! Pure-Rust (`--no-node`) integration coverage for the secrets vault routes:
//!
//!   GET/HEAD/OPTIONS  /api/secrets
//!   POST/OPTIONS      /api/secrets
//!   POST/OPTIONS      /api/secrets/:name/rename
//!   DELETE/OPTIONS    /api/secrets/:name
//!   GET/HEAD/OPTIONS  /api/secrets/:name/value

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

const ACCESS: &str = "secrets-vault-no-node";
const NAME_RULE: &str = "name must be a valid env var identifier ([A-Za-z_][A-Za-z0-9_]*, 1-64 chars) so it can be injected as $NAME";

struct Gateway {
    root: PathBuf,
    child: Child,
    client: Client,
    base: String,
}

impl Gateway {
    async fn start() -> Self {
        let root = std::env::temp_dir().join(format!(
            "multicc-secrets-vault-{}",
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
        let log = fs::File::create(root.join("gateway.log")).unwrap();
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

    async fn post_json(&self, path: &str, body: &Value) -> Response {
        self.request(Method::POST, path)
            .json(body)
            .send()
            .await
            .unwrap()
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        common::terminate_gateway_child(&mut self.child);
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[tokio::test]
async fn secrets_vault_crud_rename_reveal_and_delete() {
    let gateway = Gateway::start().await;

    let initial = gateway.send(Method::GET, "/api/secrets").await;
    assert_eq!(initial.status(), 200);
    assert_eq!(
        initial
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("application/json; charset=utf-8")
    );
    assert_eq!(initial.json::<Value>().await.unwrap(), json!([]));

    // Create returns 201 and never includes the secret value in metadata.
    let created = gateway
        .post_json(
            "/api/secrets",
            &json!({
                "name": " API_KEY ",
                "value": "s3cret-value-1",
                "source": "agent",
                "description": "  primary token  ",
                "sessionId": "sess-1",
            }),
        )
        .await;
    assert_eq!(created.status(), 201);
    let created_text = created.text().await.unwrap();
    assert!(!created_text.contains("s3cret-value-1"), "{created_text}");
    let created_json: Value = serde_json::from_str(&created_text).unwrap();
    assert_eq!(created_json["ok"], true);
    assert_eq!(created_json["entry"]["name"], "API_KEY");
    assert_eq!(created_json["entry"]["source"], "agent");
    assert_eq!(created_json["entry"]["description"], "primary token");

    // Update returns 200 and rotates the secret value.
    let updated = gateway
        .post_json(
            "/api/secrets",
            &json!({ "name": "API_KEY", "value": "rotated-value-2" }),
        )
        .await;
    assert_eq!(updated.status(), 200);
    assert_eq!(
        updated.json::<Value>().await.unwrap()["entry"]["source"],
        "user"
    );

    // List returns metadata only.
    let listed = gateway.send(Method::GET, "/api/secrets").await;
    assert_eq!(listed.status(), 200);
    let listed_text = listed.text().await.unwrap();
    assert!(!listed_text.contains("rotated-value-2"), "{listed_text}");
    let listed_json: Value = serde_json::from_str(&listed_text).unwrap();
    assert_eq!(listed_json.as_array().unwrap().len(), 1);
    assert_eq!(listed_json[0]["name"], "API_KEY");

    // Reveal returns the secret value; percent-encoded and trailing-slash variants work.
    let revealed = gateway
        .send(Method::GET, "/api/secrets/%20API_KEY%20/value/")
        .await;
    assert_eq!(revealed.status(), 200);
    assert_eq!(
        revealed.json::<Value>().await.unwrap(),
        json!({ "ok": true, "name": "API_KEY", "value": "rotated-value-2" })
    );

    let missing_reveal = gateway
        .send(Method::GET, "/api/secrets/NO_SUCH/value")
        .await;
    assert_eq!(missing_reveal.status(), 404);
    assert_eq!(
        missing_reveal.json::<Value>().await.unwrap(),
        json!({ "error": "entry not found" })
    );

    // Create a second secret to test rename conflict (409).
    let second = gateway
        .post_json(
            "/api/secrets",
            &json!({ "name": "SECOND_KEY", "value": "second-secret" }),
        )
        .await;
    assert_eq!(second.status(), 201);

    let conflict = gateway
        .post_json(
            "/api/secrets/API_KEY/rename",
            &json!({ "to": "SECOND_KEY" }),
        )
        .await;
    assert_eq!(conflict.status(), 409);
    assert_eq!(
        conflict.json::<Value>().await.unwrap(),
        json!({ "error": "target name already exists" })
    );

    // Rename to a valid new name moves the secret.
    let renamed = gateway
        .post_json(
            "/api/secrets/API_KEY/rename/",
            &json!({ "to": " RENAMED_KEY " }),
        )
        .await;
    assert_eq!(renamed.status(), 200);
    assert_eq!(
        renamed.json::<Value>().await.unwrap()["entry"]["name"],
        "RENAMED_KEY"
    );
    assert_eq!(
        gateway
            .send(Method::GET, "/api/secrets/API_KEY/value")
            .await
            .status(),
        404
    );
    let revealed_after = gateway
        .send(Method::GET, "/api/secrets/RENAMED_KEY/value")
        .await;
    assert_eq!(revealed_after.status(), 200);
    assert_eq!(
        revealed_after.json::<Value>().await.unwrap()["value"],
        "rotated-value-2"
    );

    // Delete succeeds once, then 404.
    let deleted = gateway
        .send(Method::DELETE, "/api/secrets/RENAMED_KEY/")
        .await;
    assert_eq!(deleted.status(), 200);
    assert_eq!(
        deleted.json::<Value>().await.unwrap(),
        json!({ "ok": true })
    );
    let deleted_again = gateway
        .send(Method::DELETE, "/api/secrets/RENAMED_KEY")
        .await;
    assert_eq!(deleted_again.status(), 404);
}

#[tokio::test]
async fn secrets_vault_validation_head_and_options() {
    let gateway = Gateway::start().await;

    for bad_name in [json!(""), json!("9BAD"), json!("has-dash"), json!(123)] {
        let resp = gateway
            .post_json("/api/secrets", &json!({ "name": bad_name, "value": "ok" }))
            .await;
        assert_eq!(resp.status(), 400);
        assert_eq!(
            resp.json::<Value>().await.unwrap(),
            json!({ "error": NAME_RULE })
        );
    }

    for bad_value in [json!(""), json!(null), json!(42), json!("a".repeat(65_537))] {
        let resp = gateway
            .post_json(
                "/api/secrets",
                &json!({ "name": "VALID_KEY", "value": bad_value }),
            )
            .await;
        assert_eq!(resp.status(), 400);
        assert!(resp.json::<Value>().await.unwrap()["error"]
            .as_str()
            .unwrap()
            .contains("value is required"));
    }

    let bad_rename = gateway
        .post_json(
            "/api/secrets/VALID_KEY/rename",
            &json!({ "to": "bad-target" }),
        )
        .await;
    assert_eq!(bad_rename.status(), 400);
    assert_eq!(
        bad_rename.json::<Value>().await.unwrap(),
        json!({ "error": NAME_RULE })
    );

    let missing_rename = gateway
        .post_json(
            "/api/secrets/MISSING_KEY/rename",
            &json!({ "to": "NEW_KEY" }),
        )
        .await;
    assert_eq!(missing_rename.status(), 404);

    // OPTIONS Allow lists match Express exactly.
    for (path, expected_allow) in [
        ("/api/secrets", "GET,HEAD,POST"),
        ("/api/secrets/FOO", "DELETE"),
        ("/api/secrets/FOO/rename", "POST"),
        ("/api/secrets/FOO/value", "GET,HEAD"),
    ] {
        let resp = gateway.send(Method::OPTIONS, path).await;
        assert_eq!(resp.status(), 200, "OPTIONS {path}");
        assert_eq!(
            resp.headers().get("allow").and_then(|v| v.to_str().ok()),
            Some(expected_allow),
            "OPTIONS {path}"
        );
        assert_eq!(resp.text().await.unwrap(), expected_allow);
    }

    // Seed one secret and verify HEAD matches GET without a body.
    assert_eq!(
        gateway
            .post_json(
                "/api/secrets",
                &json!({ "name": "HEAD_KEY", "value": "head-val" }),
            )
            .await
            .status(),
        201
    );
    for path in ["/api/secrets", "/api/secrets/HEAD_KEY/value"] {
        let get = gateway.send(Method::GET, path).await;
        let head = gateway.send(Method::HEAD, path).await;
        assert_eq!(head.status(), get.status(), "HEAD {path}");
        assert_eq!(
            head.headers().get("content-type"),
            get.headers().get("content-type"),
            "HEAD {path}"
        );
        assert_eq!(head.bytes().await.unwrap().len(), 0, "HEAD {path}");
    }
}
