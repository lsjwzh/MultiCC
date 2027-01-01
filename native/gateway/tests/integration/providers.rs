//! Pure-Rust (`--no-node`) integration coverage for provider, relay-share,
//! provider-defaults, balance, speedtest, probe, reassign, and local CLI sync routes.

use crate::common;

use std::{
    fs,
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};

use reqwest::{Client, Method, Response};
use serde_json::{json, Value};

const ACCESS: &str = "providers-no-node";

struct Gateway {
    root: PathBuf,
    child: Child,
    client: Client,
    base: String,
}

impl Gateway {
    async fn start(seed: impl FnOnce(&Path, &Path)) -> Self {
        let root = std::env::temp_dir().join(format!(
            "multicc-providers-{}",
            multicc_core::random_id::random_uuid_v4().expect("test ID"),
        ));
        let home = root.join("home");
        let data = root.join("data");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&data).unwrap();
        seed(&root, &data);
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

    async fn send_json(&self, method: Method, path: &str, body: &Value) -> Response {
        self.request(method, path).json(body).send().await.unwrap()
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        common::terminate_gateway_child(&mut self.child);
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[tokio::test]
async fn local_login_switches_gate_picker_defaults_and_agy_without_deleting_accounts() {
    let gateway = Gateway::start(|_, data| {
        fs::write(
            data.join("provider-defaults.json"),
            r#"{"codex":"codex-official"}"#,
        )
        .unwrap();
    })
    .await;
    for (path, body) in [
        (
            "/api/providers/claude/claude-official-0123456789abcdef",
            json!({"disabled":true}),
        ),
        (
            "/api/providers/codex/claude-official",
            json!({"disabled":true}),
        ),
        (
            "/api/providers/claude/claude-official",
            json!({"disabled":"true"}),
        ),
        (
            "/api/providers/claude/claude-official",
            json!({"disabled":true,"name":"oops"}),
        ),
    ] {
        assert_eq!(
            gateway.send_json(Method::PATCH, path, &body).await.status(),
            400
        );
    }
    let terminal = "/api/providers/codex/codex-official";
    let agy = "/api/providers/agy/agy-native%3Aagy";
    for disabled in [true, false] {
        for path in [terminal, agy] {
            let response = gateway
                .send_json(Method::PATCH, path, &json!({"disabled":disabled}))
                .await;
            assert_eq!(
                response.status(),
                200,
                "{path}: {}",
                response.text().await.unwrap()
            );
        }
        for path in ["/api/providers", "/api/providers?cli=codex"] {
            let catalog: Value = gateway.send(Method::GET, path).await.json().await.unwrap();
            assert_eq!(
                catalog["providers"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|p| p["id"] == "codex-official"),
                !disabled,
                "{catalog}"
            );
            assert_eq!(catalog["defaults"]["codex"].is_null(), disabled);
            assert_eq!(catalog["agyRequiresAccount"] == true, disabled);
            if path == "/api/providers" && disabled {
                assert_eq!(catalog["disabledProviders"][0]["id"], "codex-official");
                assert_eq!(catalog["defaults"]["claude"], "claude-official");
            }
        }
        let saved: Value = gateway
            .send(Method::GET, "/api/provider-defaults")
            .await
            .json()
            .await
            .unwrap();
        assert_eq!(saved["codex"].is_null(), disabled);
        let defaults = gateway
            .send_json(
                Method::PUT,
                "/api/provider-defaults",
                &json!({"codex":"codex-official"}),
            )
            .await;
        assert_eq!(defaults.status(), if disabled { 400 } else { 200 });
        let accounts: Value = gateway
            .send(Method::GET, "/api/agy/accounts")
            .await
            .json()
            .await
            .unwrap();
        assert_eq!(
            accounts["local"]["disabled"] == true,
            disabled,
            "{accounts}"
        );
        if disabled {
            assert_eq!(
                gateway
                    .send_json(Method::POST, "/api/agy/accounts/deactivate", &json!({}))
                    .await
                    .status(),
                409
            );
        }
    }
}

#[tokio::test]
async fn providers_crud_v1_stats_defaults_and_relay_shares() {
    let gateway = Gateway::start(|_, _| {}).await;

    // Create a custom Claude provider.
    let created = gateway
        .send_json(
            Method::POST,
            "/api/providers",
            &json!({
                "appType": "claude",
                "name": "Custom Relay",
                "settingsConfig": {
                    "env": {
                        "ANTHROPIC_BASE_URL": "https://relay.example/api",
                        "ANTHROPIC_AUTH_TOKEN": "sk-test-provider-secret",
                        "ANTHROPIC_MODEL": "claude-sonnet-4-5"
                    }
                }
            }),
        )
        .await;
    assert_eq!(created.status(), 200);
    let created_json: Value = created.json().await.unwrap();
    assert_eq!(created_json["ok"], true, "{created_json}");
    let provider_id = created_json["id"]
        .as_str()
        .or_else(|| created_json["provider"]["id"].as_str())
        .expect("provider id")
        .to_owned();

    // GET /api/providers and /api/v1/providers include the new provider without leaking secrets.
    let catalog = gateway
        .send(Method::GET, "/api/providers?appType=claude")
        .await;
    assert_eq!(catalog.status(), 200);
    let catalog_text = catalog.text().await.unwrap();
    assert!(
        !catalog_text.contains("sk-test-provider-secret"),
        "{catalog_text}"
    );
    assert!(catalog_text.contains(&provider_id), "{catalog_text}");

    let v1 = gateway
        .send(Method::GET, "/api/v1/providers?appType=claude")
        .await;
    assert_eq!(v1.status(), 200);
    let v1_json: Value = v1.json().await.unwrap();
    assert!(v1_json["providers"].is_array());
    assert!(v1_json["count"].as_u64().unwrap() >= 1);
    assert!(v1_json["requestId"].is_string());

    let stats = gateway.send(Method::GET, "/api/providers/stats").await;
    assert_eq!(stats.status(), 200);
    assert!(stats.json::<Value>().await.unwrap().is_array());

    // PATCH updates provider name.
    let patched = gateway
        .send_json(
            Method::PATCH,
            &format!("/api/providers/claude/{provider_id}"),
            &json!({ "name": "Renamed Relay" }),
        )
        .await;
    assert_eq!(patched.status(), 200);
    assert_eq!(patched.json::<Value>().await.unwrap()["ok"], true);
    let after_patch = gateway
        .send(Method::GET, "/api/providers?appType=claude")
        .await
        .text()
        .await
        .unwrap();
    assert!(after_patch.contains("Renamed Relay"), "{after_patch}");

    // Provider defaults GET/PUT.
    let defs_get = gateway.send(Method::GET, "/api/provider-defaults").await;
    assert_eq!(defs_get.status(), 200);
    let defs_put = gateway
        .send_json(
            Method::PUT,
            "/api/provider-defaults",
            &json!({ "claude": provider_id }),
        )
        .await;
    assert_eq!(defs_put.status(), 200);
    assert_eq!(
        defs_put.json::<Value>().await.unwrap()["defaults"]["claude"],
        provider_id
    );

    // Relay share create, list, copy code, and revoke.
    let share = gateway
        .send_json(
            Method::POST,
            &format!("/api/providers/claude/{provider_id}/relay-share"),
            &json!({
                "publicBaseUrl": "https://share.example",
                "token": "providers-test-relay-share-token-0123456789"
            }),
        )
        .await;
    let share_status = share.status();
    let share_text = share.text().await.unwrap();
    assert_eq!(share_status, 200, "{share_text}");
    let share_json: Value = serde_json::from_str(&share_text).unwrap();
    assert_eq!(share_json["ok"], true);
    let share_id = share_json["share"]["id"].as_str().unwrap().to_owned();
    assert!(share_json["code"].as_str().is_some_and(|c| !c.is_empty()));

    let shares = gateway
        .send(Method::GET, "/api/provider-relay-shares")
        .await;
    assert_eq!(shares.status(), 200);
    let shares_json: Value = shares.json().await.unwrap();
    assert!(shares_json["shares"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["id"] == share_id));

    let code = gateway
        .send(
            Method::GET,
            &format!("/api/provider-relay-shares/{share_id}/code"),
        )
        .await;
    assert_eq!(code.status(), 200);
    assert!(code.json::<Value>().await.unwrap()["code"].is_string());

    let revoked = gateway
        .send(
            Method::DELETE,
            &format!("/api/provider-relay-shares/{share_id}"),
        )
        .await;
    assert_eq!(revoked.status(), 200);

    // Reassign dryRun and Delete.
    let dry_reassign = gateway
        .send_json(
            Method::POST,
            &format!("/api/providers/claude/{provider_id}/reassign-sessions"),
            &json!({ "targetProviderId": "claude-official", "dryRun": true }),
        )
        .await;
    assert_eq!(dry_reassign.status(), 200);

    // Clear default first, then delete the custom provider.
    assert_eq!(
        gateway
            .send_json(
                Method::PUT,
                "/api/provider-defaults",
                &json!({ "claude": null })
            )
            .await
            .status(),
        200
    );
    let deleted = gateway
        .send(
            Method::DELETE,
            &format!("/api/providers/claude/{provider_id}"),
        )
        .await;
    assert_eq!(deleted.status(), 200);
    assert_eq!(deleted.json::<Value>().await.unwrap()["ok"], true);

    // Built-in official provider cannot be deleted.
    let official_del = gateway
        .send(Method::DELETE, "/api/providers/claude/claude-official")
        .await;
    assert_eq!(official_del.status(), 400);
}

#[tokio::test]
async fn providers_validation_speedtest_404_relay_denial_head_and_options() {
    let gateway = Gateway::start(|_, _| {}).await;

    // Malformed percent-encoding returns 400.
    let bad_param = gateway
        .send(Method::DELETE, "/api/providers/claude/%E0%A4%A")
        .await;
    assert_eq!(bad_param.status(), 400);

    // Speedtest and probe on unknown provider return 404.
    let unknown_speed = gateway
        .send_json(
            Method::POST,
            "/api/providers/claude/does-not-exist/speedtest",
            &json!({}),
        )
        .await;
    assert_eq!(unknown_speed.status(), 404);

    let unknown_probe = gateway
        .send_json(
            Method::POST,
            "/api/providers/claude/does-not-exist/probe",
            &json!({}),
        )
        .await;
    assert_eq!(unknown_probe.status(), 404);

    // Relay balance request with an invalid mcr1 credential is denied before lookup.
    let denied = gateway
        .client
        .post(format!("{}/codex-proxy/work/quota", gateway.base))
        .bearer_auth("mcr1.bogus.secret")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert!(
        matches!(denied.status().as_u16(), 401 | 403),
        "unexpected relay status {}",
        denied.status()
    );

    // OPTIONS Allow lists.
    for (path, expected_allow) in [
        ("/api/providers", "GET,HEAD,POST"),
        ("/api/providers/stats", "GET,HEAD"),
        ("/api/providers/claude/work-1", "PATCH,DELETE"),
        ("/api/providers/claude/work-1/speedtest", "POST"),
        ("/api/providers/claude/work-1/probe", "POST"),
        ("/api/providers/claude/work-1/reassign-sessions", "POST"),
        ("/api/provider-defaults", "GET,HEAD,PUT"),
        ("/api/v1/providers", "GET,HEAD"),
        ("/api/providers/local-cli", "GET,HEAD"),
        ("/api/providers/claude/work-1/sync-local", "POST"),
    ] {
        let opt = gateway.send(Method::OPTIONS, path).await;
        assert_eq!(opt.status(), 200, "OPTIONS {path}");
        assert_eq!(
            opt.headers().get("allow").and_then(|v| v.to_str().ok()),
            Some(expected_allow),
            "OPTIONS {path}"
        );
    }

    // HEAD matches GET with empty body.
    for path in [
        "/api/providers",
        "/api/providers/stats",
        "/api/v1/providers",
    ] {
        let head = gateway.send(Method::HEAD, path).await;
        assert_eq!(head.status(), 200, "HEAD {path}");
        assert_eq!(head.bytes().await.unwrap().len(), 0, "HEAD {path}");
    }
}

// ── local terminal sync ─────────────────────────────────────────────────────

fn write_local_sync_fixture(root: &Path, data: &Path, claude_settings: &str, codex_config: &str) {
    fs::create_dir_all(data).unwrap();
    fs::write(
        data.join("providers.json"),
        json!([
            {
                "id": "claude-work",
                "appType": "claude",
                "name": "Work",
                "source": "local",
                "apiFormat": "anthropic",
                "settingsConfig": { "env": {
                    "ANTHROPIC_BASE_URL": "https://relay.example/api",
                    "ANTHROPIC_AUTH_TOKEN": "sk-claude-secret",
                    "ANTHROPIC_MODEL": "claude-sonnet-5"
                }}
            },
            {
                "id": "claude-account",
                "appType": "claude",
                "name": "Claude 账号 · me",
                "source": "local",
                "settingsConfig": { "env": {} }
            },
            {
                "id": "codex-work",
                "appType": "codex",
                "name": "Codex Work",
                "apiFormat": "openai_responses",
                "settingsConfig": {
                    "auth": { "OPENAI_API_KEY": "sk-codex-secret" },
                    "config": "model_provider = \"custom\"\nmodel = \"deepseek-v4-pro\"\n\n[model_providers.custom]\nname = \"DeepSeek\"\nbase_url = \"https://api.deepseek.com\"\nwire_api = \"responses\"\nrequires_openai_auth = true\n"
                }
            }
        ])
        .to_string(),
    )
    .unwrap();
    let home = root.join("home");
    fs::create_dir_all(home.join(".claude")).unwrap();
    fs::write(home.join(".claude").join("settings.json"), claude_settings).unwrap();
    fs::create_dir_all(home.join(".codex")).unwrap();
    fs::write(home.join(".codex").join("config.toml"), codex_config).unwrap();
    fs::write(
        home.join(".codex").join("auth.json"),
        r#"{"tokens":{"access_token":"chatgpt-oauth"}}"#,
    )
    .unwrap();
}

#[tokio::test]
async fn local_cli_sync_writes_both_configs_with_backups_and_never_leaks_secrets() {
    let gateway = Gateway::start(|root, data| {
        write_local_sync_fixture(
            root,
            data,
            r#"{"theme":"dark","env":{"ANTHROPIC_BASE_URL":"https://unmatched.example","KEEP":"1"}}"#,
            "# user comment\nmodel = \"user-model\"\n\n[projects.\"/work\"]\ntrust_level = \"trusted\"\n",
        );
    })
    .await;

    let before = gateway.send(Method::GET, "/api/providers/local-cli").await;
    assert_eq!(before.status(), 200);
    let before_text = before.text().await.unwrap();
    assert!(!before_text.contains("secret"), "{before_text}");
    let body: Value = serde_json::from_str(&before_text).unwrap();
    assert_eq!(body["claude"]["state"], "unknown");
    assert!(body["claude"]["providerId"].is_null());
    assert_eq!(body["codex"]["state"], "official");
    assert_eq!(body["codex"]["providerId"], "codex-official");
    assert_eq!(
        body["claude"]["configPath"].as_str().unwrap(),
        gateway
            .root
            .join("home")
            .join(".claude")
            .join("settings.json")
            .to_string_lossy()
    );

    let synced = gateway
        .send_json(
            Method::POST,
            "/api/providers/claude/claude-work/sync-local",
            &json!({}),
        )
        .await;
    assert_eq!(synced.status(), 200);
    let result: Value = synced.json().await.unwrap();
    assert_eq!(result["ok"], true);
    assert_eq!(result["appType"], "claude");
    assert_eq!(result["providerId"], "claude-work");
    assert_eq!(result["changed"], true);
    let file = PathBuf::from(result["files"][0].as_str().unwrap());
    assert_eq!(file, gateway.root.join("home/.claude/settings.json"));
    let backup = PathBuf::from(result["backupDir"].as_str().unwrap());
    assert!(backup.is_dir());
    assert!(backup.join("settings.json").is_file());
    assert!(backup.join("manifest.json").is_file());
    let written: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(written["theme"], "dark");
    assert_eq!(written["env"]["KEEP"], "1");
    assert_eq!(
        written["env"]["ANTHROPIC_BASE_URL"],
        "https://relay.example/api"
    );
    assert_eq!(written["env"]["ANTHROPIC_AUTH_TOKEN"], "sk-claude-secret");

    let after: Value = gateway
        .send(Method::GET, "/api/providers/local-cli")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(after["claude"]["state"], "provider");
    assert_eq!(after["claude"]["providerId"], "claude-work");
    assert_eq!(after["claude"]["baseUrl"], "https://relay.example/api");
    assert!(!after.to_string().contains("sk-claude-secret"));

    let codex = gateway
        .send_json(
            Method::POST,
            "/api/providers/codex/codex-work/sync-local",
            &json!({}),
        )
        .await;
    assert_eq!(codex.status(), 200);
    let codex_file = gateway.root.join("home/.codex/config.toml");
    let text = fs::read_to_string(&codex_file).unwrap();
    assert!(text.contains("# user comment"));
    assert!(text.contains("[projects.\"/work\"]"));
    assert!(text.contains("model_provider = \"multicc_sync\""));
    assert!(text.contains("[model_providers.multicc_sync]"));
    assert!(text.contains("requires_openai_auth = false"));
    assert!(text.contains("experimental_bearer_token = \"sk-codex-secret\""));
    assert_eq!(
        fs::read_to_string(gateway.root.join("home/.codex/auth.json")).unwrap(),
        r#"{"tokens":{"access_token":"chatgpt-oauth"}}"#
    );
    let codex_state: Value = gateway
        .send(Method::GET, "/api/providers/local-cli")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(codex_state["codex"]["state"], "provider");
    assert_eq!(codex_state["codex"]["providerId"], "codex-work");

    let official = gateway
        .send_json(
            Method::POST,
            "/api/providers/codex/codex-official/sync-local",
            &json!({}),
        )
        .await;
    assert_eq!(official.status(), 200);
    let restored = fs::read_to_string(&codex_file).unwrap();
    assert!(restored.contains("# user comment"));
    assert!(!restored.contains("multicc_sync"));
    assert!(restored.contains("model = \"user-model\""));
    assert_eq!(
        gateway
            .send(Method::GET, "/api/providers/local-cli")
            .await
            .json::<Value>()
            .await
            .unwrap()["codex"]["state"],
        "official"
    );

    let back = gateway
        .send_json(
            Method::POST,
            "/api/providers/claude/claude-official/sync-local",
            &json!({}),
        )
        .await;
    assert_eq!(back.status(), 200);
    let stripped: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(stripped["theme"], "dark");
    assert_eq!(stripped["env"]["KEEP"], "1");
    assert!(stripped["env"].get("ANTHROPIC_BASE_URL").is_none());
    assert!(stripped["env"].get("ANTHROPIC_AUTH_TOKEN").is_none());
}

#[tokio::test]
async fn local_cli_sync_rejects_oauth_lines_unknown_ids_and_bad_json() {
    let gateway = Gateway::start(|root, data| {
        write_local_sync_fixture(root, data, "{}", "");
    })
    .await;

    let oauth = gateway
        .send_json(
            Method::POST,
            "/api/providers/claude/claude-account/sync-local",
            &json!({}),
        )
        .await;
    assert_eq!(oauth.status(), 422);
    let oauth_json: Value = oauth.json().await.unwrap();
    assert_eq!(oauth_json["code"], "PROVIDER_UNSUPPORTED");
    assert!(oauth_json["error"].as_str().unwrap().contains("OAuth"));

    let unknown = gateway
        .send_json(
            Method::POST,
            "/api/providers/claude/nope/sync-local",
            &json!({}),
        )
        .await;
    assert_eq!(unknown.status(), 404);
    assert_eq!(
        unknown.json::<Value>().await.unwrap()["code"],
        "PROVIDER_NOT_FOUND"
    );

    let wrong_type = gateway
        .send_json(
            Method::POST,
            "/api/providers/opencode/claude-work/sync-local",
            &json!({}),
        )
        .await;
    assert_eq!(wrong_type.status(), 404);

    fs::write(gateway.root.join("home/.claude/settings.json"), "{broken").unwrap();
    let invalid = gateway
        .send_json(
            Method::POST,
            "/api/providers/claude/claude-work/sync-local",
            &json!({}),
        )
        .await;
    assert_eq!(invalid.status(), 409);
    assert_eq!(
        invalid.json::<Value>().await.unwrap()["code"],
        "LOCAL_CONFIG_INVALID"
    );
    assert_eq!(
        fs::read_to_string(gateway.root.join("home/.claude/settings.json")).unwrap(),
        "{broken"
    );
}

#[tokio::test]
async fn per_provider_quota_guard_persists_for_custom_and_official_providers() {
    let gateway = Gateway::start(|_, _| {}).await;

    // 1. Custom provider can be created with its own quotaGuard and updated/cleared later.
    let created = gateway
        .send_json(
            Method::POST,
            "/api/providers",
            &json!({
                "appType": "claude",
                "name": "Guarded Relay",
                "baseUrl": "https://relay.example.test",
                "authToken": "sk-test-123",
                "quotaGuard": {
                    "enabled": true,
                    "fiveHourPercent": 85,
                    "weeklyPercent": 90,
                    "monthlyPercent": 95
                }
            }),
        )
        .await;
    assert_eq!(created.status(), 200);
    let created_json: Value = created.json().await.unwrap();
    let custom_id = created_json["provider"]["id"]
        .as_str()
        .or_else(|| created_json["id"].as_str())
        .expect("created provider id")
        .to_owned();

    // 2. Official provider accepts per-provider quotaGuard (e.g. disabling or custom thresholds)
    //    without touching OAuth-managed identity fields.
    let official_patch = gateway
        .send_json(
            Method::PATCH,
            "/api/providers/claude/claude-official",
            &json!({
                "quotaGuard": {
                    "enabled": false,
                    "fiveHourPercent": 80,
                    "weeklyPercent": 85,
                    "monthlyPercent": 90
                }
            }),
        )
        .await;
    assert_eq!(official_patch.status(), 200);

    // 3. Invalid threshold is rejected with 400.
    let invalid = gateway
        .send_json(
            Method::PATCH,
            "/api/providers/claude/claude-official",
            &json!({
                "quotaGuard": { "enabled": true, "fiveHourPercent": 150 }
            }),
        )
        .await;
    assert_eq!(invalid.status(), 400);

    // 4. GET /api/providers surfaces per-provider quotaGuard on both entries.
    let listed: Value = gateway
        .send(Method::GET, "/api/providers")
        .await
        .json()
        .await
        .unwrap();
    let providers = listed["providers"].as_array().expect("providers array");
    let custom = providers
        .iter()
        .find(|p| p["id"] == custom_id)
        .expect("custom provider in catalog");
    assert_eq!(
        custom["quotaGuard"],
        json!({
            "enabled": true,
            "fiveHourPercent": 85,
            "weeklyPercent": 90,
            "monthlyPercent": 95
        })
    );
    let official = providers
        .iter()
        .find(|p| p["id"] == "claude-official")
        .expect("claude-official in catalog");
    assert_eq!(
        official["quotaGuard"],
        json!({
            "enabled": false,
            "fiveHourPercent": 80,
            "weeklyPercent": 85,
            "monthlyPercent": 90
        })
    );

    // 5. Clearing with null removes the override on official provider.
    let cleared = gateway
        .send_json(
            Method::PATCH,
            "/api/providers/claude/claude-official",
            &json!({ "quotaGuard": null }),
        )
        .await;
    assert_eq!(cleared.status(), 200);
    let after_clear: Value = gateway
        .send(Method::GET, "/api/providers")
        .await
        .json()
        .await
        .unwrap();
    let official_after = after_clear["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "claude-official")
        .unwrap();
    assert!(official_after["quotaGuard"].is_null());
}

#[tokio::test]
async fn local_cli_sync_supports_local_proxy_and_opencode_zcode_kimi() {
    let gateway = Gateway::start(|root, data| {
        write_local_sync_fixture(root, data, "{}", "");
    })
    .await;

    // 1. OAuth account synced to Claude terminal via MultiCC local proxy
    let via_proxy = gateway
        .send_json(
            Method::POST,
            "/api/providers/claude/claude-account/sync-local",
            &json!({ "targetCli": "claude", "viaLocalProxy": true }),
        )
        .await;
    assert_eq!(via_proxy.status(), 200);
    let proxy_json: Value = via_proxy.json().await.unwrap();
    assert_eq!(proxy_json["mode"], "local_proxy");
    assert_eq!(proxy_json["targetCli"], "claude");

    // 2. Sync Claude provider to OpenCode, Codex provider to ZCode, Claude provider to Kimi
    for (path, target_cli) in [
        ("/api/providers/claude/claude-work/sync-local", "opencode"),
        ("/api/providers/codex/codex-work/sync-local", "zcode"),
        ("/api/providers/claude/claude-work/sync-local", "kimi"),
    ] {
        let resp = gateway
            .send_json(Method::POST, path, &json!({ "targetCli": target_cli }))
            .await;
        assert_eq!(resp.status(), 200, "sync {target_cli} failed");
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["targetCli"], target_cli);
        assert_eq!(body["mode"], "direct");
    }

    let state: Value = gateway
        .send(Method::GET, "/api/providers/local-cli")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(state["claude"]["providerId"], "claude-account");
    assert_eq!(state["claude"]["mode"], "local_proxy");
    assert_eq!(state["opencode"]["providerId"], "claude-work");
    assert_eq!(state["zcode"]["providerId"], "codex-work");
    assert_eq!(state["kimi"]["providerId"], "claude-work");
}

async fn spawn_mock_asr_upstream(expected: usize) -> (u16, tokio::task::JoinHandle<Vec<String>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut requests = Vec::new();
        for _ in 0..expected {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            let header_end = loop {
                let n = stream.read(&mut buf).await.unwrap();
                if n == 0 {
                    break raw.len();
                }
                raw.extend_from_slice(&buf[..n]);
                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    break pos + 4;
                }
            };
            let headers = String::from_utf8_lossy(&raw[..header_end]).to_ascii_lowercase();
            let content_length = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .and_then(|value| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            while raw.len() < header_end + content_length {
                let n = stream.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
            }
            requests.push(String::from_utf8_lossy(&raw).to_string());
            let body = r#"{"text":"hello from mock line"}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(response.as_bytes()).await.unwrap();
        }
        requests
    });
    (port, handle)
}

#[tokio::test]
async fn codex_voice_setting_rejects_custom_and_allows_borrowed_codex_lines() {
    let (upstream_port, upstream) = spawn_mock_asr_upstream(1).await;
    let gateway = Gateway::start(|_, _| {}).await;

    let created = gateway
        .send_json(
            Method::POST,
            "/api/providers",
            &json!({
                "appType": "codex",
                "name": "Mock Codex Line",
                "baseUrl": format!("http://127.0.0.1:{upstream_port}/v1"),
                "authToken": "sk-mock-codex-line",
                "model": "gpt-5"
            }),
        )
        .await;
    assert_eq!(created.status(), 200);
    let created_json: Value = created.json().await.unwrap();
    let provider_id = created_json["id"]
        .as_str()
        .or_else(|| created_json["provider"]["id"].as_str())
        .expect("provider id")
        .to_owned();

    // The provider catalog exposes this Codex line for the voice setting picker.
    let catalog = gateway
        .send(Method::GET, "/api/providers?appType=codex")
        .await;
    assert_eq!(catalog.status(), 200);
    let catalog_json: Value = catalog.json().await.unwrap();
    assert!(
        catalog_json["providers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == provider_id && p["isOfficial"] != true && p["virtual"].is_null()),
        "{catalog_json}"
    );

    // Selecting a custom/API-key line persists the choice, but voice STT
    // refuses it and asks the user to switch to OAuth or an official relay.
    let saved = gateway
        .send_json(
            Method::POST,
            "/api/settings/voice",
            &json!({"asr": {
                "provider": "codex",
                "codexAccountId": format!("provider:{provider_id}")
            }}),
        )
        .await;
    assert_eq!(saved.status(), 200);
    let settings: Value = gateway
        .send(Method::GET, "/api/settings/voice")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        settings["asr"]["codexAccountId"],
        json!(format!("provider:{provider_id}"))
    );
    assert_eq!(
        settings["asr"]["status"]["codex"]["ready"], false,
        "{settings}"
    );
    assert_eq!(settings["asr"]["status"]["codex"]["kind"], "provider");
    assert_eq!(
        settings["asr"]["status"]["codex"]["reason"],
        "provider_requires_chatgpt_oauth"
    );

    let boundary = "----multicc-voice-stt-test";
    let multipart = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\nContent-Type: audio/wav\r\n\r\nRIFFDATA\r\n--{boundary}--\r\n"
    );
    let stt = gateway
        .client
        .post(format!("{}/api/voice/stt", gateway.base))
        .header("x-access-token", ACCESS)
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(multipart)
        .send()
        .await
        .unwrap();
    let stt_status = stt.status();
    let stt_text = stt.text().await.unwrap();
    assert_eq!(stt_status, 400, "{stt_text}");
    let stt_json: Value = serde_json::from_str(&stt_text).unwrap();
    assert_eq!(stt_json["code"], "codex_transcribe_requires_chatgpt_oauth");

    // Creating a relay share and invoking the host voice relay endpoint yields the same
    // transcription using only the share credential (no access token).
    let share = gateway
        .send_json(
            Method::POST,
            &format!("/api/providers/codex/{provider_id}/relay-share"),
            &json!({
                "publicBaseUrl": "https://share.example",
                "token": "providers-test-voice-share-0123456789"
            }),
        )
        .await;
    assert_eq!(share.status(), 200);
    let share_json: Value = share.json().await.unwrap();
    let code = share_json["code"].as_str().expect("share code");
    let encoded = code.strip_prefix("mcrelay1.").expect("relay prefix");
    use base64::Engine as _;
    let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(encoded)
        .expect("share payload");
    let payload: Value = serde_json::from_slice(&decoded).unwrap();
    let auth_token = payload["authToken"].as_str().expect("share token");
    assert!(auth_token.starts_with("mcr1."));

    let relay = gateway
        .client
        .post(format!(
            "{}/codex-proxy/{provider_id}/voice/transcribe",
            gateway.base
        ))
        .bearer_auth(auth_token)
        .header("content-type", "audio/wav")
        .body("RIFFDATA")
        .send()
        .await
        .unwrap();
    let relay_status = relay.status();
    let relay_text = relay.text().await.unwrap();
    assert_eq!(relay_status, 200, "{relay_text}");
    let relay_json: Value = serde_json::from_str(&relay_text).unwrap();
    assert_eq!(relay_json["text"], "hello from mock line");

    let upstream_requests = upstream.await.unwrap();
    assert_eq!(upstream_requests.len(), 1);
    for raw in &upstream_requests {
        let lower = raw.to_ascii_lowercase();
        assert!(
            raw.starts_with("POST /v1/audio/transcriptions HTTP/1.1\r\n"),
            "{raw}"
        );
        assert!(lower.contains("authorization: bearer sk-mock-codex-line"));
        assert!(raw.contains("name=\"model\""));
        assert!(raw.contains("name=\"file\"; filename=\"audio.wav\""));
        assert!(raw.contains("RIFFDATA"));
    }

    // A bogus share credential is denied before reaching the upstream.
    let denied = gateway
        .client
        .post(format!(
            "{}/codex-proxy/{provider_id}/voice/transcribe",
            gateway.base
        ))
        .bearer_auth("mcr1.bogus.secret")
        .header("content-type", "audio/wav")
        .body("RIFFDATA")
        .send()
        .await
        .unwrap();
    assert!(matches!(denied.status().as_u16(), 401 | 403));
}
