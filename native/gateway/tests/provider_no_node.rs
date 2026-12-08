//! Production gateway assertion with a temporary home and synthetic credentials.
mod common;

use std::{
    fs,
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use reqwest::{Client, Method, RequestBuilder, Response};
use serde_json::{json, Value};

const ACCESS: &str = "fixture-admin-no-node";
const SHARED: &str = "fixture-relay-secret";
const PROVIDER_KEY: &str = "fixture-provider-key";

struct Gateway {
    root: PathBuf,
    child: Child,
    client: Client,
    base: String,
}

impl Gateway {
    async fn start(seed: impl FnOnce(&Path)) -> Self {
        let root = std::env::temp_dir().join(format!(
            "multicc-provider-no-node-{}",
            multicc_core::random_id::random_uuid_v4().expect("test ID"),
        ));
        let home = root.join("home");
        let data = root.join("data");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&data).unwrap();
        fs::write(
            data.join("providers.json"),
            r#"{"providers":[],"version":77}"#,
        )
        .unwrap();
        seed(&root);
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        // Keep the gateway log: a start failure is otherwise undiagnosable.
        let log_path = root.join("gateway.log");
        let log = fs::File::create(&log_path).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_multicc-gateway"));
        command
            .args(["serve", "--cwd"])
            .arg(&root)
            .arg("--no-node")
            .env_clear()
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("MULTICC_DATA_DIR", &data)
            .env("HOST", "127.0.0.1")
            .env("PORT", port.to_string())
            .env("ACCESS_TOKEN", ACCESS)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log));
        // Winsock cannot initialise without SystemRoot on Windows, and the
        // temp directories stay reachable for whatever the gateway spills.
        for key in ["SystemRoot", "SYSTEMROOT", "windir", "TEMP", "TMP"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        common::configure_gateway_command(&mut command);
        let child = command.spawn().expect("start production gateway");
        let mut gateway = Self {
            root,
            child,
            base: format!("http://127.0.0.1:{port}"),
            client: Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(2))
                .build()
                .unwrap(),
        };
        // 30s wall clock: cold starts on a loaded shared runner can exceed 5s,
        // and on Windows a refused loopback connect itself costs ~2s per probe.
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        let mut last = String::new();
        while std::time::Instant::now() < deadline {
            if let Some(status) = gateway.child.try_wait().unwrap() {
                panic!(
                    "production gateway exited before it was healthy ({status})\n{}",
                    gateway.log()
                );
            }
            match gateway.request(Method::GET, "/readyz").send().await {
                Ok(response) if response.status().is_success() => return gateway,
                Ok(response) => last = format!("HTTP {}", response.status()),
                Err(error) => last = error.to_string(),
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!(
            "production gateway did not start (last probe: {last})\n{}",
            gateway.log()
        );
    }

    fn log(&self) -> String {
        fs::read_to_string(self.root.join("gateway.log")).unwrap_or_default()
    }

    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.client
            .request(method, format!("{}{path}", self.base))
            .header("Host", "relay.example")
    }

    fn admin(&self, method: Method, path: &str) -> RequestBuilder {
        self.request(method, path).header("x-access-token", ACCESS)
    }

    async fn admin_json(&self, method: Method, path: &str, status: u16) -> Value {
        json_body(self.admin(method, path).send().await.unwrap(), status).await
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        common::terminate_gateway_child(&mut self.child);
        let _ = fs::remove_dir_all(&self.root);
    }
}

async fn json_body(response: Response, status: u16) -> Value {
    assert_eq!(response.status().as_u16(), status);
    serde_json::from_slice(&response.bytes().await.unwrap()).unwrap()
}

#[tokio::test]
async fn no_node_persists_provider_and_checks_scoped_relay_lifecycle() {
    let gateway = Gateway::start(|_| {}).await;
    let config = json!({"appType":"claude","name":"Fixture","model":"fixture-model",
        "baseUrl":"http://127.0.0.1:9","authToken":PROVIDER_KEY});
    let send_create = |request: RequestBuilder| {
        request
            .header("content-type", "application/json")
            .body(config.to_string())
    };
    let denied = send_create(gateway.request(Method::POST, "/api/providers"))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), reqwest::StatusCode::FORBIDDEN);
    let row = json_body(
        send_create(gateway.admin(Method::POST, "/api/providers"))
            .send()
            .await
            .unwrap(),
        200,
    )
    .await;
    let provider_id = row["id"].as_str().expect("created provider ID");
    let store = fs::read_to_string(gateway.root.join("data/providers.json")).unwrap();
    let store: Value = serde_json::from_str(&store).unwrap();
    assert_eq!(store["version"], 77);
    assert_eq!(store["providers"][0]["id"], provider_id);
    let catalog = gateway
        .admin(Method::GET, "/api/providers?appType=claude")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(catalog.contains(provider_id));
    assert!(!catalog.contains(PROVIDER_KEY));

    let response = gateway
        .admin(
            Method::POST,
            &format!("/api/providers/claude/{provider_id}/relay-share"),
        )
        .header("content-type", "application/json")
        .body(json!({"publicBaseUrl":"http://relay.example","token":SHARED}).to_string())
        .send()
        .await
        .unwrap();
    let share = json_body(response, 200).await;
    let share_id = share["share"]["id"].as_str().unwrap();
    let code = share["code"]
        .as_str()
        .unwrap()
        .strip_prefix("mcrelay1.")
        .unwrap();
    let code: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(code).unwrap()).unwrap();
    let credential = code["authToken"].as_str().unwrap();
    let wrong_scope = gateway
        .request(Method::GET, "/claude-proxy/other/remote/models")
        .bearer_auth(credential)
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_scope.status(), reqwest::StatusCode::FOUND);
    let models = format!("/claude-proxy/{provider_id}/remote/models");
    let response = gateway
        .request(Method::GET, &models)
        .bearer_auth(credential)
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_body(response, 200).await["models"],
        json!(["fixture-model"])
    );

    let path = format!("/api/provider-relay-shares/{share_id}");
    let response = gateway.admin(Method::DELETE, &path).send().await.unwrap();
    let revoked = json_body(response, 200).await;
    assert_eq!(revoked["share"]["accessCount"], 1);
    assert!(!revoked.to_string().contains(SHARED));
    let response = gateway
        .request(Method::GET, &models)
        .bearer_auth(credential)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::FOUND);
    let response = gateway
        .admin(Method::GET, &format!("{path}/code"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::GONE);
}

#[tokio::test]
async fn no_node_force_delete_detaches_active_and_saved_cli_routes() {
    let gateway = Gateway::start(|root| {
        fs::write(root.join("data/providers.json"), json!([
            {"appType":"claude","id":"old","name":"Old route"},
            {"appType":"claude","id":"saved-only","name":"Saved route"}
        ]).to_string()).unwrap();
        fs::write(root.join("data/sessions.json"), json!([
            {"id":"main","kind":"chat","cli":"claude","provider":"old","model":"main-model"},
            {"id":"switched","kind":"chat","cli":"codex","provider":"codex-official","model":"active-model",
             "cliStates":{
                 "claude":{"provider":"old","model":"old-model","cliSessionId":"saved-chat","effort":"high",
                           "subagent":{"providerId":"saved-only","model":"sub-model"}},
                 "opencode":{"provider":"saved-only","providerSelection":{"mode":"auto","candidates":[
                     {"providerId":"saved-only"},{"providerId":"other","model":"kept-model"}]}}
             }}
        ]).to_string()).unwrap();
    }).await;

    for (provider, kinds) in [
        ("old", vec!["main", "cli_state"]),
        ("saved-only", vec!["cli_state", "cli_state"]),
    ] {
        let path = format!("/api/providers/claude/{provider}");
        let conflict = gateway.admin_json(Method::DELETE, &path, 409).await;
        assert_eq!(conflict["forceable"], true);
        assert_eq!(
            conflict["references"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["kind"].as_str().unwrap())
                .collect::<Vec<_>>(),
            kinds
        );
        let deleted = gateway
            .admin_json(Method::DELETE, &format!("{path}?force=1"), 200)
            .await;
        assert_eq!(deleted["ok"], true);
        assert_eq!(deleted["forced"], true);
        assert_eq!(deleted["detached"].as_array().unwrap().len(), 2);
    }
    let main = gateway
        .admin_json(Method::GET, "/api/sessions/main", 200)
        .await;
    assert_eq!(main["provider"], Value::Null);
    // The session GET summarizes saved CLI profiles and omits resume IDs.
    let stored: Value =
        serde_json::from_slice(&fs::read(gateway.root.join("data/sessions.json")).unwrap())
            .unwrap();
    let rows = stored.get("data").unwrap_or(&stored).as_array().unwrap();
    let switched = rows.iter().find(|r| r["id"] == "switched").unwrap();
    assert_eq!(switched["cli"], "codex");
    assert_eq!(switched["model"], "active-model");
    assert_eq!(switched["provider"], "codex-official");
    assert_eq!(
        switched["cliStates"]["claude"],
        json!({
            "provider":null,"model":null,"subagent":null,"cliSessionId":"saved-chat","effort":"high"
        })
    );
    assert_eq!(
        switched["cliStates"]["opencode"],
        json!({
            "provider":"other","model":"kept-model","providerSelection":null
        })
    );
}

#[tokio::test]
async fn no_node_force_delete_preserves_pending_and_virtual_references() {
    let gateway = Gateway::start(|root| {
        let routes = json!([
            {"appType":"claude","id":"old","name":"In a pool"},
            {"appType":"claude","id":"pool","name":"Pool","virtual":{"members":[{"id":"old"}]}},
            {"appType":"claude","id":"pending","name":"Pending switch"}
        ]);
        fs::write(root.join("data/providers.json"), routes.to_string()).unwrap();
        let rows = json!([{"id":"switched","kind":"chat","cli":"codex",
            "pendingConfiguration":{"cli":"codex","profile":{"model":"next-model"}},
            "cliStates":{"claude":{"provider":"pending","model":"saved-model"}}}]);
        fs::write(root.join("data/sessions.json"), rows.to_string()).unwrap();
    })
    .await;
    let blocked = gateway
        .admin_json(Method::DELETE, "/api/providers/claude/old?force=1", 409)
        .await;
    assert_eq!(blocked["forceable"], false);
    assert_eq!(blocked["references"][0]["kind"], "virtual_member");
    let busy = gateway
        .admin_json(Method::DELETE, "/api/providers/claude/pending?force=1", 409)
        .await;
    assert_eq!(busy["code"], "PROVIDER_DETACH_FAILED");
    assert_eq!(busy["references"][0]["kind"], "cli_state");
    assert_eq!(busy["references"][0]["cli"], "claude");
    assert_eq!(
        busy["references"][0]["error"],
        "session configuration is active or pending"
    );
    let row = gateway
        .admin_json(Method::GET, "/api/sessions/switched", 200)
        .await;
    assert_eq!(row["cliStates"]["claude"]["provider"], "pending");
}

#[tokio::test]
async fn no_node_session_routes_accept_named_codex_account() {
    const CODEX_ACCOUNT: &str = "0123456789abcdef";
    let gateway = Gateway::start(|root| {
        let codex = root
            .join("home/.multicc/official-accounts/codex")
            .join(CODEX_ACCOUNT);
        fs::create_dir_all(&codex).unwrap();
        fs::write(codex.join("account.json"), r#"{"label":"main"}"#).unwrap();
        fs::write(
            codex.join("auth.json"),
            r#"{"tokens":{"access_token":"fixture-codex-oauth"}}"#,
        )
        .unwrap();
        let repo = root.join("repo");
        fs::create_dir(&repo).unwrap();
        fs::write(
            root.join("data/directories.json"),
            json!([{"id":"fixture","name":"Fixture","path":repo,"baseBranch":"main"}]).to_string(),
        )
        .unwrap();
        fs::write(
            root.join("data/sessions.json"),
            json!([
                {"id":"codex-session","kind":"chat","cli":"codex","provider":"codex-official"},
                {"id":"claude-session","kind":"chat","cli":"claude","provider":"claude-official"}
            ])
            .to_string(),
        )
        .unwrap();
    })
    .await;

    let provider = format!("codex-official-{CODEX_ACCOUNT}");
    let catalog = gateway
        .admin(Method::GET, "/api/providers?cli=codex&poll=1")
        .send()
        .await
        .unwrap();
    assert!(json_body(catalog, 200).await["providers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["id"] == provider));

    let saved = gateway
        .admin(Method::PATCH, "/api/sessions/codex-session")
        .json(&json!({"provider":provider,"model":"gpt-6.2-sol","effort":"xhigh"}))
        .send()
        .await
        .unwrap();
    assert_eq!(json_body(saved, 200).await["provider"], provider);

    for (path, invalid) in [
        (
            "/api/sessions/codex-session",
            "codex-official-0000000000000000",
        ),
        ("/api/sessions/claude-session", provider.as_str()),
    ] {
        let rejected = gateway
            .admin(Method::PATCH, path)
            .json(&json!({"provider":invalid}))
            .send()
            .await
            .unwrap();
        assert_eq!(json_body(rejected, 400).await["error"], "invalid provider");
    }

    let created = gateway
        .admin(Method::POST, "/api/directories/fixture/sessions")
        .json(&json!({"kind":"chat","cli":"codex","provider":provider,"model":"gpt-6.2-sol"}))
        .send()
        .await
        .unwrap();
    assert_eq!(json_body(created, 200).await["provider"], provider);

    let store = fs::read_to_string(gateway.root.join("data/providers.json")).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&store).unwrap()["providers"],
        json!([])
    );
}

#[tokio::test]
async fn no_node_session_routes_and_subagent_defaults_accept_named_claude_account() {
    const CLAUDE_ACCOUNT: &str = "c36444b021720d0c";
    const CODEX_ACCOUNT: &str = "0123456789abcdef";
    let gateway = Gateway::start(|root| {
        let claude_dir = root.join("home/.multicc/official-accounts/claude");
        fs::create_dir_all(&claude_dir).unwrap();
        fs::write(
            claude_dir.join(format!("{CLAUDE_ACCOUNT}.json")),
            r#"{"label":"work","access_token":"fixture-claude-oauth"}"#,
        )
        .unwrap();
        let codex = root
            .join("home/.multicc/official-accounts/codex")
            .join(CODEX_ACCOUNT);
        fs::create_dir_all(&codex).unwrap();
        fs::write(codex.join("account.json"), r#"{"label":"main"}"#).unwrap();
        fs::write(
            codex.join("auth.json"),
            r#"{"tokens":{"access_token":"fixture-codex-oauth","account_id":"fixture-acct"}}"#,
        )
        .unwrap();
        let repo = root.join("repo");
        fs::create_dir(&repo).unwrap();
        fs::write(
            root.join("data/directories.json"),
            json!([{"id":"fixture","name":"Fixture","path":repo,"baseBranch":"main"}]).to_string(),
        )
        .unwrap();
        fs::write(
            root.join("data/sessions.json"),
            json!([
                {"id":"claude-session","kind":"chat","cli":"claude","provider":"claude-official"},
                {"id":"codex-session","kind":"chat","cli":"codex","provider":"codex-official"}
            ])
            .to_string(),
        )
        .unwrap();
    })
    .await;

    let claude_provider = format!("claude-official-{CLAUDE_ACCOUNT}");
    let codex_provider = format!("codex-official-{CODEX_ACCOUNT}");

    let catalog = gateway
        .admin(Method::GET, "/api/providers?cli=claude&poll=1")
        .send()
        .await
        .unwrap();
    assert!(json_body(catalog, 200).await["providers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["id"] == claude_provider));

    let saved = gateway
        .admin(Method::PATCH, "/api/sessions/claude-session")
        .json(&json!({"provider":claude_provider,"model":"sonnet"}))
        .send()
        .await
        .unwrap();
    assert_eq!(json_body(saved, 200).await["provider"], claude_provider);

    for (path, invalid) in [
        (
            "/api/sessions/claude-session",
            "claude-official-0000000000000000",
        ),
        ("/api/sessions/codex-session", claude_provider.as_str()),
    ] {
        let rejected = gateway
            .admin(Method::PATCH, path)
            .json(&json!({"provider":invalid}))
            .send()
            .await
            .unwrap();
        assert_eq!(json_body(rejected, 400).await["error"], "invalid provider");
    }

    let created = gateway
        .admin(Method::POST, "/api/directories/fixture/sessions")
        .json(&json!({"kind":"chat","cli":"claude","provider":claude_provider,"model":"sonnet"}))
        .send()
        .await
        .unwrap();
    assert_eq!(json_body(created, 200).await["provider"], claude_provider);

    // Subagent defaults sync should also accept named Claude and Codex official accounts.
    let synced_claude = gateway
        .admin(Method::POST, "/api/subagent-defaults/sync")
        .json(&json!({
            "cli": "claude",
            "subagent": { "providerId": claude_provider, "model": "haiku" },
            "dryRun": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(json_body(synced_claude, 200).await["ok"], true);

    // Named Codex official account is recognized as valid+official (rejected as provider_not_proxyable, not invalid_provider).
    let synced_codex = gateway
        .admin(Method::POST, "/api/subagent-defaults/sync")
        .json(&json!({
            "cli": "codex",
            "subagent": { "providerId": codex_provider, "model": "gpt-6.2-sol" },
            "dryRun": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_body(synced_codex, 400).await["code"],
        "provider_not_proxyable"
    );

    let bad_sync = gateway
        .admin(Method::POST, "/api/subagent-defaults/sync")
        .json(&json!({
            "cli": "claude",
            "subagent": { "providerId": "claude-official-0000000000000000", "model": "haiku" },
            "dryRun": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_sync.status(), reqwest::StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn no_node_multi_account_clis_codebuddy_key_accounts_vendor_byok_and_gemini_removed() {
    let gateway = Gateway::start(|root| {
        let repo = root.join("repo");
        fs::create_dir(&repo).unwrap();
        fs::write(
            root.join("data/directories.json"),
            json!([{"id":"fixture","name":"Fixture","path":repo,"baseBranch":"main"}]).to_string(),
        )
        .unwrap();
        fs::write(
            root.join("data/providers.json"),
            json!({
                "providers": [{
                    "id": "prov-anth",
                    "appType": "claude",
                    "name": "Anthropic BYOK",
                    "settingsConfig": {
                        "env": {
                            "ANTHROPIC_BASE_URL": "https://byok.example.invalid/anthropic",
                            "ANTHROPIC_AUTH_TOKEN": "sk-byok-secret-1234",
                            "ANTHROPIC_MODEL": "claude-sonnet-4-5"
                        }
                    }
                }],
                "version": 77
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            root.join("data/sessions.json"),
            json!([
                {"id":"cc-sess","kind":"chat","cli":"commandcode"},
                {"id":"oc-sess","kind":"chat","cli":"opencode"},
                {"id":"dsh-sess","kind":"chat","cli":"dsh"},
                {"id":"cb-sess","kind":"chat","cli":"codebuddy","cliSessionId":"old-cb-thread"}
            ])
            .to_string(),
        )
        .unwrap();
    })
    .await;

    // 1) commandcode & opencode key accounts can be created, bound to sessions, and cleanly deleted.
    for (cli, sid) in [("commandcode", "cc-sess"), ("opencode", "oc-sess")] {
        let created = gateway
            .admin(Method::POST, &format!("/api/cli-accounts/{cli}"))
            .json(&json!({"label": format!("{cli}-acct"), "apiKey": "sk-cli-key-12345678"}))
            .send()
            .await
            .unwrap();
        let acct_id = json_body(created, 201).await["account"]["id"]
            .as_str()
            .unwrap()
            .to_owned();

        let patched = gateway
            .admin(Method::PATCH, &format!("/api/sessions/{sid}"))
            .json(&json!({"cliAccounts": { cli: acct_id }}))
            .send()
            .await
            .unwrap();
        assert_eq!(json_body(patched, 200).await["cliAccounts"][cli], acct_id);

        let deleted = gateway
            .admin(
                Method::DELETE,
                &format!("/api/cli-accounts/{cli}/{acct_id}"),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(json_body(deleted, 200).await["releasedSessions"], 1);
    }

    // 2) Cross-pool BYOK & opencode-native:* are accepted on vendor CLIs.
    let dsh_patch = gateway
        .admin(Method::PATCH, "/api/sessions/dsh-sess")
        .json(&json!({"provider": "prov-anth"}))
        .send()
        .await
        .unwrap();
    assert_eq!(json_body(dsh_patch, 200).await["provider"], "prov-anth");

    let oc_native = gateway
        .admin(Method::PATCH, "/api/sessions/oc-sess")
        .json(&json!({"provider": "opencode-native:opencode-go"}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_body(oc_native, 200).await["provider"],
        "opencode-native:opencode-go"
    );

    // 3) WorkBuddy (codebuddy) multi-account: OAuth + API Key + isolated login terminal + delete release.
    let cb_oauth = gateway
        .admin(Method::POST, "/api/codebuddy/accounts")
        .json(&json!({"label": "工作号"}))
        .send()
        .await
        .unwrap();
    let cb_oauth_body = json_body(cb_oauth, 201).await;
    let cb_oauth_id = cb_oauth_body["account"]["id"].as_str().unwrap().to_owned();
    assert_eq!(cb_oauth_body["account"]["authType"], "oauth");

    let cb_key = gateway
        .admin(Method::POST, "/api/codebuddy/accounts")
        .json(&json!({"label": "企业号", "apiKey": "cb-enterprise-key-9999"}))
        .send()
        .await
        .unwrap();
    let cb_key_body = json_body(cb_key, 201).await;
    let cb_key_id = cb_key_body["account"]["id"].as_str().unwrap().to_owned();
    assert_eq!(cb_key_body["account"]["authType"], "api_key");
    assert_eq!(cb_key_body["account"]["keyHint"], "…9999");
    assert!(cb_key_body["account"].get("apiKey").is_none());

    // Binding codebuddy account clears old cliSessionId to prevent cross-account transcript collision.
    let cb_patch = gateway
        .admin(Method::PATCH, "/api/sessions/cb-sess")
        .json(&json!({"cliAccounts": {"codebuddy": cb_oauth_id}}))
        .send()
        .await
        .unwrap();
    let cb_patched = json_body(cb_patch, 200).await;
    assert_eq!(cb_patched["cliAccounts"]["codebuddy"], cb_oauth_id);
    assert!(cb_patched["cliSessionId"].is_null());

    // Opening isolated login terminal for the OAuth account succeeds.
    let cb_login = gateway
        .admin(
            Method::POST,
            &format!("/api/codebuddy/accounts/{cb_oauth_id}/login"),
        )
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_body(cb_login, 200).await["sessionId"],
        "codebuddy-login"
    );

    // Deleting the bound codebuddy account releases the session reference cleanly.
    let cb_del = gateway
        .admin(
            Method::DELETE,
            &format!("/api/codebuddy/accounts/{cb_oauth_id}"),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(json_body(cb_del, 200).await["releasedSessions"], 1);
    assert_ne!(cb_oauth_id, cb_key_id);

    // 4) Removed gemini CLI is rejected on session creation.
    let gemini_create = gateway
        .admin(Method::POST, "/api/directories/fixture/sessions")
        .json(&json!({"kind": "chat", "cli": "gemini"}))
        .send()
        .await
        .unwrap();
    assert_eq!(gemini_create.status(), reqwest::StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn no_node_session_patch_reports_why_a_provider_selection_is_rejected() {
    let gateway = Gateway::start(|root| {
        fs::write(
            root.join("data/sessions.json"),
            json!([{"id":"s","kind":"chat","cli":"claude","provider":"claude-official"}])
                .to_string(),
        )
        .unwrap();
    })
    .await;

    // 非智能池超 12 条上限：400 必须带上具体原因，而不是一句光秃秃的
    // "invalid provider selection"。
    let oversized: Vec<Value> = (1..=13)
        .map(|i| json!({"providerId":format!("line-{i}"),"cli":"claude"}))
        .collect();
    let rejected = gateway
        .admin(Method::PATCH, "/api/sessions/s")
        .json(&json!({"providerSelection":{
            "version":1,"mode":"auto","candidates":oversized
        }}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_body(rejected, 400).await["error"],
        "Auto Provider requires 2-12 candidates"
    );

    // 智能池不设上限（2026-12-08 起）：官方「全局智能」预设在装满线路的机器上
    // 会收进 57 条候选，必须能正常落盘。
    let wide: Vec<Value> = (1..=57)
        .map(|i| {
            json!({"providerId":format!("line-{i}"),"cli":"claude","autoModel":true,"effort":"auto"})
        })
        .collect();
    let saved_wide = gateway
        .admin(Method::PATCH, "/api/sessions/s")
        .json(&json!({"providerSelection":{
            "version":1,"mode":"auto","candidates":wide,
            "routing":{"version":1,"provider":"smart","tiering":"intelligence"}
        }}))
        .send()
        .await
        .unwrap();
    assert_eq!(saved_wide.status(), reqwest::StatusCode::OK);

    // 超过 priority 上限（100）也不拒：按池内顺序截断取前 100，调用方拿着
    // 截断前条数填的 maxAttempts（120）一并容忍。
    let over: Vec<Value> = (1..=120)
        .map(|i| {
            json!({"providerId":format!("line-{i}"),"cli":"claude","autoModel":true,"effort":"auto"})
        })
        .collect();
    let truncated = gateway
        .admin(Method::PATCH, "/api/sessions/s")
        .json(&json!({"providerSelection":{
            "version":1,"mode":"auto","candidates":over,"maxAttempts":120,
            "routing":{"version":1,"provider":"smart","tiering":"intelligence"}
        }}))
        .send()
        .await
        .unwrap();
    assert_eq!(truncated.status(), reqwest::StatusCode::OK);
    let stored: Value =
        serde_json::from_str(&fs::read_to_string(gateway.root.join("data/sessions.json")).unwrap())
            .unwrap();
    let rows = stored.get("data").unwrap_or(&stored).as_array().unwrap();
    let session = rows.iter().find(|r| r["id"] == "s").unwrap();
    assert_eq!(
        session["providerSelection"]["candidates"]
            .as_array()
            .unwrap()
            .len(),
        100
    );
    assert_eq!(session["providerSelection"]["maxAttempts"], json!(100));

    // 合法的智能池正常落盘。
    let saved = gateway
        .admin(Method::PATCH, "/api/sessions/s")
        .json(&json!({"providerSelection":{
            "version":1,"mode":"auto",
            "candidates":[
                {"providerId":"line-1","cli":"claude","autoModel":true,"effort":"auto"},
                {"providerId":"line-2","cli":"claude","autoModel":true,"effort":"auto"}
            ],
            "routing":{"version":1,"provider":"smart","tiering":"intelligence"}
        }}))
        .send()
        .await
        .unwrap();
    assert_eq!(saved.status(), reqwest::StatusCode::OK);
    let stored: Value =
        serde_json::from_str(&fs::read_to_string(gateway.root.join("data/sessions.json")).unwrap())
            .unwrap();
    let rows = stored.get("data").unwrap_or(&stored).as_array().unwrap();
    let session = rows.iter().find(|r| r["id"] == "s").unwrap();
    assert_eq!(
        session["providerSelection"]["candidates"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}
