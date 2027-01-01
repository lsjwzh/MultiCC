use super::*;

#[test]
fn stream_idle_timeout_ms_per_provider_record() {
    // 缺失回默认 90 秒。
    assert_eq!(stream_idle_timeout_ms_of(&json!({"id": "x"})), 90_000);
    assert_eq!(
        stream_idle_timeout_ms_of(&json!({"settingsConfig": {}})),
        90_000
    );
    // 对象形态放宽到 240 秒（Web2API 线路）。
    assert_eq!(
        stream_idle_timeout_ms_of(&json!({"settingsConfig": {"streamIdleTimeoutMs": 240000}})),
        240_000
    );
    // JSON 字符串形态同样认。
    assert_eq!(
        stream_idle_timeout_ms_of(&json!({"settingsConfig": "{\"streamIdleTimeoutMs\":240000}"})),
        240_000
    );
    // 钳制到 10 秒–600 秒；0 和负数回默认。
    assert_eq!(
        stream_idle_timeout_ms_of(&json!({"settingsConfig": {"streamIdleTimeoutMs": 1000}})),
        10_000
    );
    assert_eq!(
        stream_idle_timeout_ms_of(&json!({"settingsConfig": {"streamIdleTimeoutMs": 99999999}})),
        600_000
    );
    assert_eq!(
        stream_idle_timeout_ms_of(&json!({"settingsConfig": {"streamIdleTimeoutMs": 0}})),
        90_000
    );
    assert_eq!(
        stream_idle_timeout_ms_of(&json!({"settingsConfig": {"streamIdleTimeoutMs": -5}})),
        90_000
    );
}

#[test]
fn native_line_target_carries_the_auto_candidate_model() {
    let record = js::from_serde(&json!({
        "id": "task-cc",
        "cli": "commandcode",
        "model": null,
        "providerSelection": {
            "version": 1,
            "mode": "auto",
            "candidates": [
                {"providerId":"claude-provider","model":"fable","cli":"claude-exp","enabled":true},
                {"providerId":"commandcode-native:commandcode","model":"deepseek/deepseek-v4.1-flash","cli":"commandcode","enabled":true},
                {"providerId":"commandcode-native:commandcode","model":"ignored","cli":"commandcode","enabled":false}
            ]
        }
    }));
    assert_eq!(
        Provider::native_line_target(&record, "commandcode"),
        Some((
            "commandcode-native:commandcode".to_owned(),
            Some("deepseek/deepseek-v4.1-flash".to_owned()),
        ))
    );
}

#[test]
fn native_line_target_prefers_the_candidate_model_in_auto_mode() {
    // The retired implementation used `candidate.model || provider.model`:
    // a stale session model must not override what the pool selected.
    let stale = js::from_serde(&json!({
        "cli": "commandcode",
        "model": "stale/old-model",
        "providerSelection": {"mode":"auto","candidates":[
            {"providerId":"commandcode-native:commandcode","model":"deepseek/deepseek-v4.1-flash","cli":"commandcode","enabled":true}
        ]}
    }));
    assert_eq!(
        Provider::native_line_target(&stale, "commandcode").map(|(_, model)| model),
        Some(Some("deepseek/deepseek-v4.1-flash".to_owned()))
    );
    // A candidate without a model falls back to the session model.
    let bare = js::from_serde(&json!({
        "cli": "commandcode",
        "model": "deepseek/deepseek-v4.1-flash-fast",
        "providerSelection": {"mode":"auto","candidates":[
            {"providerId":"commandcode-native:commandcode","cli":"commandcode","enabled":true}
        ]}
    }));
    assert_eq!(
        Provider::native_line_target(&bare, "commandcode").map(|(_, model)| model),
        Some(Some("deepseek/deepseek-v4.1-flash-fast".to_owned()))
    );
    // A pinned native line uses the session model.
    let pinned = js::from_serde(&json!({
        "cli": "commandcode",
        "provider": "commandcode-native:commandcode",
        "model": "deepseek/deepseek-v4.1-flash"
    }));
    assert_eq!(
        Provider::native_line_target(&pinned, "commandcode"),
        Some((
            "commandcode-native:commandcode".to_owned(),
            Some("deepseek/deepseek-v4.1-flash".to_owned()),
        ))
    );
}

#[tokio::test]
async fn load_vendor_carries_the_native_candidate_model() {
    let dir = std::env::temp_dir().join(format!("multicc-native-line-{}", auth_runtime::now_ms()));
    std::fs::create_dir_all(&dir).unwrap();
    let record = js::from_serde(&json!({
        "id": "task-cc",
        "cli": "commandcode",
        "model": null,
        "providerSelection": {
            "mode": "auto",
            "candidates": [
                {"providerId":"commandcode-native:commandcode","model":"deepseek/deepseek-v4.1-flash","cli":"commandcode","enabled":true}
            ]
        }
    }));
    let provider = Provider::load_vendor(&dir, &dir, &record)
        .await
        .unwrap()
        .expect("native provider");
    assert_eq!(provider.id, "commandcode-native:commandcode");
    assert_eq!(
        provider.model.as_deref(),
        Some("deepseek/deepseek-v4.1-flash")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn native_line_target_ignores_fixed_byok_and_other_cli_candidates() {
    let fixed = js::from_serde(&json!({
        "cli": "commandcode",
        "provider": "some-byok-id",
        "providerSelection": {"mode":"auto","candidates":[]}
    }));
    assert!(Provider::native_line_target(&fixed, "commandcode").is_none());
    let foreign = js::from_serde(&json!({
        "cli": "commandcode",
        "model": null,
        "providerSelection": {"mode":"auto","candidates":[
            {"providerId":"claude-a","model":"fable","cli":"claude-exp","enabled":true}
        ]}
    }));
    assert!(Provider::native_line_target(&foreign, "commandcode").is_none());
}

#[tokio::test]
async fn load_codex_exp_resolves_codex_provider_and_name() {
    let dir = std::env::temp_dir().join(format!(
        "multicc-codex-provider-test-{}",
        auth_runtime::now_ms()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
            dir.join("providers.json"),
            json!([
                {
                    "id": "prov-codex-1",
                    "appType": "codex",
                    "apiFormat": "openai_responses",
                    "name": "Codex 账号 · 测试",
                    "settingsConfig": {
                        "auth": { "OPENAI_API_KEY": "sk-test-123" },
                        "config": "model = \"gpt-6.2-sol\"\nmodel_provider = \"custom\"\n[model_providers.custom]\nname = \"custom\"\nbase_url = \"https://example.com/codex-proxy/a\"\nenv_key = \"OPENAI_API_KEY\"\nwire_api = \"responses\"\n"
                    }
                }
            ])
            .to_string(),
        )
        .unwrap();

    let record = js::from_serde(&json!({
        "id": "task-1",
        "cli": "codex-exp",
        "model": "gpt-6.2-sol",
        "provider": "prov-codex-1"
    }));
    let loaded = Provider::load_codex(&dir, &dir, &record)
        .await
        .unwrap()
        .expect("codex provider");
    assert_eq!(loaded.id, "prov-codex-1");
    assert_eq!(loaded.name, "Codex 账号 · 测试");
    assert_eq!(loaded.protocol, "codex");
    assert_eq!(
        resolve_provider_name(&dir, "prov-codex-1").as_deref(),
        Some("Codex 账号 · 测试")
    );
    assert_eq!(
        resolve_provider_name(&dir, "codex-official").as_deref(),
        Some("同 Codex 终端")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn load_codex_resolves_named_official_accounts_without_stored_providers() {
    let dir = std::env::temp_dir().join(random_id::prefixed_id("multicc-codex-account").unwrap());
    let main_id = "0123456789abcdef";
    let sub_id = "fedcba9876543210";
    for (id, label) in [(main_id, "main"), (sub_id, "worker")] {
        let auth_file = multicc_core::account_subscription::codex_auth_file(&dir, id);
        let account_dir = auth_file.parent().unwrap();
        std::fs::create_dir_all(account_dir).unwrap();
        std::fs::write(
            account_dir.join("account.json"),
            json!({"label": label}).to_string(),
        )
        .unwrap();
        std::fs::write(
            auth_file,
            json!({"tokens": {
                "access_token": format!("fixture-token-{label}"),
                "account_id": format!("fixture-account-{label}")
            }})
            .to_string(),
        )
        .unwrap();
    }
    let main = format!("codex-official-{main_id}");
    let worker = format!("codex-official-{sub_id}");
    let fixed = js::from_serde(&json!({
        "cli": "codex",
        "provider": main,
        "model": "gpt-6.2-sol",
        "subagent": {"providerId": worker, "model": "gpt-6.2-sol"}
    }));
    let loaded = Provider::load_codex(&dir, &dir, &fixed)
        .await
        .unwrap()
        .expect("named official Codex account");
    assert_eq!(loaded.id, main);
    assert_eq!(loaded.name, "Codex 账号 · main");
    let credential = loaded.codex_credential.as_ref().unwrap();
    assert_eq!(credential["accessToken"], "fixture-token-main");
    assert_eq!(credential["accountId"], "fixture-account-main");
    let subagent = loaded.subagent.as_ref().unwrap();
    assert_eq!(subagent.id, worker);
    let credential = subagent.codex_credential.as_ref().unwrap();
    assert_eq!(credential["accessToken"], "fixture-token-worker");
    assert_eq!(credential["accountId"], "fixture-account-worker");

    let auto = js::from_serde(&json!({
        "cli": "codex",
        "providerSelection": {"mode": "auto", "candidates": [
            {"providerId": "codex-official-0000000000000000", "cli": "codex"},
            {"providerId": main, "model": "gpt-6.2-sol", "cli": "codex"}
        ]}
    }));
    let loaded = Provider::load_codex(&dir, &dir, &auto)
        .await
        .unwrap()
        .expect("existing Auto Provider candidate");
    assert_eq!(loaded.id, main);
    assert_eq!(loaded.model.as_deref(), Some("gpt-6.2-sol"));

    let alias = js::from_serde(&json!({"cli": "codex", "provider": "codex-official"}));
    assert!(Provider::load_codex(&dir, &dir, &alias)
        .await
        .unwrap()
        .is_none());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn selection_accepts_mixed_cli_auto_preset_and_filters_to_claude_candidates() {
    let record = js::from_serde(&json!({
        "id": "task-auto",
        "cli": "claude",
        "providerSelection": {
            "version": 1,
            "mode": "auto",
            "protocol": "anthropic",
            "cliSwitch": true,
            "maxAttempts": 16,
            "sticky": true,
            "routing": { "provider": "smart", "tiering": "intelligence" },
            "candidates": [
                { "providerId": "claude-a", "cli": "claude", "priority": 1, "autoModel": true },
                { "providerId": "codex-official", "cli": "codex-exp", "priority": 2, "autoModel": true },
                { "providerId": "opencode-native:opencode", "cli": "opencode", "priority": 3, "autoModel": true },
                { "providerId": "claude-b", "cli": "claude-exp", "priority": 4, "autoModel": true }
            ]
        }
    }));
    let normalized = selection(&record)
        .expect("mixed-cli auto selection should succeed")
        .expect("some selection");
    let ids: Vec<&str> = normalized["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["providerId"].as_str())
        .collect();
    assert_eq!(ids, vec!["claude-a", "claude-b"]);
    assert_eq!(normalized["routing"]["provider"], "smart");
}

#[tokio::test]
async fn claude_and_codex_proxies_dispatch_subagent_requests_to_separate_provider() {
    use axum::{extract::State as AxumState, http::HeaderMap, routing::post};
    use std::sync::Mutex;

    type Log = Arc<Mutex<Vec<(String, String, Value)>>>;

    async fn record_handler(
        AxumState((tag, log)): AxumState<(String, Log)>,
        headers: HeaderMap,
        body: Bytes,
    ) -> Response {
        let auth = headers
            .get("authorization")
            .or_else(|| headers.get("x-api-key"))
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        log.lock().unwrap().push((tag.clone(), auth, parsed));
        (
            StatusCode::OK,
            [("content-type", "application/json")],
            json!({"ok": true, "upstream": tag}).to_string(),
        )
            .into_response()
    }

    async fn spawn_mock(tag: &str, log: Log) -> (String, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .route("/v1/messages", post(record_handler))
            .route("/responses", post(record_handler))
            .with_state((tag.to_owned(), log));
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (addr, handle)
    }

    let log: Log = Arc::new(Mutex::new(Vec::new()));
    let (main_claude_url, _h1) = spawn_mock("main-claude", log.clone()).await;
    let (sub_claude_url, _h2) = spawn_mock("sub-claude", log.clone()).await;
    let (main_codex_url, _h3) = spawn_mock("main-codex", log.clone()).await;
    let (sub_codex_url, _h4) = spawn_mock("sub-codex", log.clone()).await;

    let dir = std::env::temp_dir().join(format!(
        "multicc-subagent-proxy-test-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
            dir.join("providers.json"),
            json!([
                {
                    "id": "claude-main",
                    "appType": "claude",
                    "apiFormat": "anthropic",
                    "name": "Main Claude",
                    "settingsConfig": {
                        "env": {
                            "ANTHROPIC_BASE_URL": main_claude_url,
                            "ANTHROPIC_AUTH_TOKEN": "sk-main-claude",
                            "ANTHROPIC_MODEL": "claude-main-model"
                        }
                    }
                },
                {
                    "id": "claude-sub",
                    "appType": "claude",
                    "apiFormat": "anthropic",
                    "name": "Sub Claude",
                    "settingsConfig": {
                        "env": {
                            "ANTHROPIC_BASE_URL": sub_claude_url,
                            "ANTHROPIC_AUTH_TOKEN": "sk-sub-claude",
                            "ANTHROPIC_DEFAULT_OPUS_MODEL": "glm-sub-opus"
                        }
                    }
                },
                {
                    "id": "codex-main",
                    "appType": "codex",
                    "apiFormat": "openai_responses",
                    "name": "Main Codex",
                    "settingsConfig": {
                        "auth": { "OPENAI_API_KEY": "sk-main-codex" },
                        "config": format!("model = \"gpt-main\"\nmodel_provider = \"custom\"\n[model_providers.custom]\nname = \"custom\"\nbase_url = \"{main_codex_url}\"\nenv_key = \"OPENAI_API_KEY\"\nwire_api = \"responses\"\n")
                    }
                },
                {
                    "id": "codex-sub",
                    "appType": "codex",
                    "apiFormat": "openai_responses",
                    "name": "Sub Codex",
                    "settingsConfig": {
                        "auth": { "OPENAI_API_KEY": "sk-sub-codex" },
                        "config": format!("model = \"gpt-sub\"\nmodel_provider = \"custom\"\n[model_providers.custom]\nname = \"custom\"\nbase_url = \"{sub_codex_url}\"\nenv_key = \"OPENAI_API_KEY\"\nwire_api = \"responses\"\n")
                    }
                }
            ])
            .to_string(),
        )
        .unwrap();

    let client = reqwest::Client::new();

    // 1) Claude main + separate subagent provider
    let claude_record = js::from_serde(&json!({
        "id": "sess-c",
        "cli": "claude",
        "provider": "claude-main",
        "model": "claude-main-model",
        "subagent": { "providerId": "claude-sub", "model": "opus" }
    }));
    let mut claude_provider = Provider::load_fixed(&dir, &dir, &claude_record)
        .await
        .unwrap()
        .unwrap();
    claude_provider.subagent = Provider::load_claude_subagent(&dir, &dir, &claude_record).await;
    assert_eq!(
        claude_provider.subagent.as_ref().map(|s| s.model.as_str()),
        Some("glm-sub-opus")
    );
    let mut launch = LaunchInput::default();
    let _claude_proxy = claude_provider.open(&mut launch, "sess-c").await.unwrap();
    assert_eq!(
        launch.env["CLAUDE_CODE_SUBAGENT_MODEL"],
        json!("cpr:claude-sub:glm-sub-opus")
    );
    let base_url = launch.env["ANTHROPIC_BASE_URL"]
        .as_str()
        .unwrap()
        .to_owned();
    let token = launch.env["ANTHROPIC_AUTH_TOKEN"]
        .as_str()
        .unwrap()
        .to_owned();

    let r1 = client
        .post(format!("{base_url}/v1/messages"))
        .header("x-api-key", &token)
        .json(&json!({"model": "claude-main-model", "messages": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), 200);
    let r2 = client
        .post(format!("{base_url}/v1/messages"))
        .header("x-api-key", &token)
        .json(&json!({"model": "cpr:claude-sub:glm-sub-opus", "messages": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), 200);

    // 2) Codex main + separate subagent provider
    let codex_record = js::from_serde(&json!({
        "id": "sess-x",
        "cli": "codex-exp",
        "provider": "codex-main",
        "model": "gpt-main",
        "subagent": { "providerId": "codex-sub", "model": "gpt-sub" }
    }));
    let codex_provider = Provider::load_codex(&dir, &dir, &codex_record)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        codex_provider.subagent.as_ref().map(|s| s.id.as_str()),
        Some("codex-sub")
    );
    let (_codex_proxy, endpoint, codex_token) = codex_provider.start_proxy("sess-x").await.unwrap();

    let r3 = client
        .post(format!("{endpoint}/responses"))
        .header("authorization", format!("Bearer {codex_token}"))
        .json(&json!({"model": "gpt-main", "input": "hi"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r3.status(), 200);
    let r4 = client
        .post(format!("{endpoint}/sub/responses"))
        .header("authorization", format!("Bearer {codex_token}"))
        .json(&json!({"model": "gpt-sub", "input": "explore"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r4.status(), 200);

    let calls = log.lock().unwrap().clone();
    assert_eq!(calls.len(), 4);
    assert_eq!(calls[0].0, "main-claude");
    assert!(calls[0].1.contains("sk-main-claude"));
    assert_eq!(calls[0].2["model"], "claude-main-model");

    assert_eq!(calls[1].0, "sub-claude");
    assert!(calls[1].1.contains("sk-sub-claude"));
    assert_eq!(calls[1].2["model"], "glm-sub-opus");

    assert_eq!(calls[2].0, "main-codex");
    assert!(calls[2].1.contains("sk-main-codex"));
    assert_eq!(calls[2].2["model"], "gpt-main");

    assert_eq!(calls[3].0, "sub-codex");
    assert!(calls[3].1.contains("sk-sub-codex"));
    assert_eq!(calls[3].2["model"], "gpt-sub");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn claude_open_sets_settings_override_path_and_blanks_absent_routing_keys() {
    let dir = std::env::temp_dir().join(format!(
        "multicc-provider-settings-override-{}",
        random_id::random_uuid_v4().unwrap()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let providers = json!([
        {
            "id": "deepseek-flash",
            "appType": "claude",
            "name": "DeepSeek Flash",
            "settingsConfig": {
                "env": {
                    "ANTHROPIC_BASE_URL": "https://api.deepseek.com/anthropic",
                    "ANTHROPIC_AUTH_TOKEN": "sk-deepseek-secret",
                    "ANTHROPIC_MODEL": "deepseek-flash",
                    "ANTHROPIC_DEFAULT_OPUS_MODEL": "deepseek-v4-flash"
                }
            }
        }
    ]);
    std::fs::write(dir.join("providers.json"), providers.to_string()).unwrap();

    let record = js::from_serde(&json!({
        "id": "task-settings-check",
        "cli": "claude",
        "provider": "deepseek-flash"
    }));
    let provider = Provider::load_fixed(&dir, &dir, &record)
        .await
        .unwrap()
        .unwrap();
    let mut launch = LaunchInput::default();
    launch.env.insert(
        "ANTHROPIC_DEFAULT_HAIKU_MODEL".into(),
        json!("stale-zhipu-haiku"),
    );
    let _proxy = provider
        .open(&mut launch, "task-settings-check")
        .await
        .unwrap();

    assert!(
            !launch.settings_path.is_empty(),
            "Claude provider open must populate settings_path so --settings overrides ~/.claude/settings.json"
        );
    assert!(launch.settings_path.contains(".claude-settings-overrides"));
    assert_eq!(launch.env["ANTHROPIC_MODEL"], json!("deepseek-flash"));
    assert_eq!(
        launch.env["ANTHROPIC_DEFAULT_OPUS_MODEL"],
        json!("deepseek-v4-flash")
    );
    // Keys not defined by this provider must be explicitly blanked to ""
    assert_eq!(launch.env["ANTHROPIC_DEFAULT_HAIKU_MODEL"], json!(""));
    assert_eq!(launch.env["ANTHROPIC_DEFAULT_SONNET_MODEL"], json!(""));
    assert_eq!(launch.env["ANTHROPIC_DEFAULT_FABLE_MODEL"], json!(""));
    assert_eq!(launch.env["ANTHROPIC_API_KEY"], json!(""));
    assert_eq!(launch.env["ANTHROPIC_CUSTOM_HEADERS"], json!(""));
    assert_eq!(launch.env["CLAUDE_CODE_SIMPLE"], json!(""));
    assert!(launch.env["ANTHROPIC_BASE_URL"]
        .as_str()
        .unwrap()
        .starts_with("http://127.0.0.1:"));
    // The desktop guard only installs POSIX sh stubs, so the override PATH and
    // login-shell ZDOTDIR/BASH_ENV are populated on Unix alone; on Windows they stay unset.
    #[cfg(unix)]
    {
        let guard_bin = multicc_core::desktop_guard::bin_dir(&dir);
        let guard_zdotdir = multicc_core::desktop_guard::zdotdir(&dir);
        assert!(launch.env["PATH"]
            .as_str()
            .unwrap()
            .starts_with(guard_bin.to_str().unwrap()));
        assert_eq!(launch.env["ZDOTDIR"].as_str(), guard_zdotdir.to_str());
        assert_eq!(
            launch.env[multicc_core::desktop_guard::GUARD_BIN_ENV].as_str(),
            guard_bin.to_str()
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn proxy_forward_records_http_400_1211_as_model_unsupported_and_preserves_body() {
    let dir = std::env::temp_dir().join(format!(
        "multicc-provider-400-1211-{}",
        random_id::random_uuid_v4().unwrap()
    ));
    std::fs::create_dir_all(&dir).unwrap();

    let err_payload = json!({
        "error": {
            "code": "1211",
            "message": "[1211][模型不存在，请检查模型代码。][req-test-1211]"
        }
    });
    let err_payload_clone = err_payload.clone();
    let mock_app = Router::new().fallback(move || {
        let body = err_payload_clone.clone();
        async move { (StatusCode::BAD_REQUEST, axum::Json(body)) }
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let _mock_server = tokio::spawn(async move {
        let _ = axum::serve(listener, mock_app).await;
    });

    let providers = json!([
        {
            "id": "zhipu-glm",
            "appType": "claude",
            "name": "Zhipu GLM",
            "settingsConfig": {
                "env": {
                    "ANTHROPIC_BASE_URL": format!("http://{addr}"),
                    "ANTHROPIC_AUTH_TOKEN": "sk-zhipu-secret",
                    "ANTHROPIC_MODEL": "glm-5.4"
                }
            }
        }
    ]);
    std::fs::write(dir.join("providers.json"), providers.to_string()).unwrap();

    let record = js::from_serde(&json!({
        "id": "sess-400",
        "cli": "claude",
        "provider": "zhipu-glm"
    }));
    let provider = Provider::load_fixed(&dir, &dir, &record)
        .await
        .unwrap()
        .unwrap();
    let mut launch = LaunchInput::default();
    let proxy = provider.open(&mut launch, "sess-400").await.unwrap();
    let fault_flag = proxy.fault_recorded_flag();
    let base_url = launch.env["ANTHROPIC_BASE_URL"]
        .as_str()
        .unwrap()
        .to_owned();
    let token = launch.env["ANTHROPIC_AUTH_TOKEN"]
        .as_str()
        .unwrap()
        .to_owned();

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base_url}/v1/messages"))
        .header("x-api-key", &token)
        .json(&json!({"model": "glm-5.4", "messages": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body, err_payload);
    assert!(fault_flag.load(Ordering::Acquire));

    let now = auth_runtime::now_ms();
    let bad_model_health = multicc_core::route_health::evaluate_route(
        Some(&dir),
        "claude",
        "zhipu-glm",
        Some("glm-5.4"),
        now,
    );
    assert_eq!(bad_model_health.state, "cooling_down");
    assert_eq!(
        bad_model_health.fault_kind,
        Some(multicc_core::route_health::FaultKind::ModelUnsupported)
    );

    let other_model_health = multicc_core::route_health::evaluate_route(
        Some(&dir),
        "claude",
        "zhipu-glm",
        Some("glm-5.3"),
        now,
    );
    assert_eq!(other_model_health.state, "healthy");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn choose_with_attempted_skips_failed_provider_even_within_sticky_window() {
    let dir = std::env::temp_dir().join(format!(
        "multicc-provider-attempted-{}",
        random_id::random_uuid_v4().unwrap()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let providers = json!([
        {
            "id": "prov-a",
            "appType": "claude",
            "name": "Provider A",
            "settingsConfig": {
                "env": {
                    "ANTHROPIC_BASE_URL": "https://a.example/anthropic",
                    "ANTHROPIC_AUTH_TOKEN": "sk-a",
                    "ANTHROPIC_MODEL": "model-a"
                }
            }
        },
        {
            "id": "prov-b",
            "appType": "claude",
            "name": "Provider B",
            "settingsConfig": {
                "env": {
                    "ANTHROPIC_BASE_URL": "https://b.example/anthropic",
                    "ANTHROPIC_AUTH_TOKEN": "sk-b",
                    "ANTHROPIC_MODEL": "model-b"
                }
            }
        }
    ]);
    std::fs::write(dir.join("providers.json"), providers.to_string()).unwrap();

    let sel = json!({
        "version": 1,
        "mode": "auto",
        "protocol": "anthropic",
        "sticky": true,
        "candidates": [
            {"providerId": "prov-a", "cli": "claude", "priority": 1, "enabled": true},
            {"providerId": "prov-b", "cli": "claude", "priority": 2, "enabled": true}
        ],
        "routing": {
            "version": 1,
            "provider": "smart",
            "tiering": "intelligence",
            "reevalIntervalMs": 86400000
        }
    });
    let now = auth_runtime::now_ms();
    let sel_key = multicc_core::auto_provider_selection_key::key_of(&sel);
    let record = json!({
        "id": "sess-auto",
        "cli": "claude",
        "providerSelection": sel,
        "lastPromptText": "hello",
        "autoProviderLastRoute": {
            "providerId": "prov-a",
            "model": "model-a",
            "selectionKey": sel_key,
            "lastActiveAt": now
        }
    });
    let normalized_sel = selection(&js::from_serde(&record)).unwrap().unwrap();

    // First attempt respects sticky 24h cache -> prov-a
    let first = choose(&dir, &dir, &record, &normalized_sel, None, &[])
        .unwrap()
        .unwrap();
    assert_eq!(first.id, "prov-a");

    // Second attempt excludes prov-a -> switches to prov-b despite 24h sticky cache
    let second = choose(
        &dir,
        &dir,
        &record,
        &normalized_sel,
        None,
        &["prov-a".to_string()],
    )
    .unwrap()
    .unwrap();
    assert_eq!(second.id, "prov-b");

    // Exhausted pool returns AUTO_PROVIDER_POOL_EXHAUSTED
    let exhausted = choose(
        &dir,
        &dir,
        &record,
        &normalized_sel,
        None,
        &["prov-a".to_string(), "prov-b".to_string()],
    );
    assert_eq!(
        exhausted.err().as_deref(),
        Some("AUTO_PROVIDER_POOL_EXHAUSTED")
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn load_vendor_with_attempted_fails_over_between_opencode_lines_and_cross_cli() {
    let dir = std::env::temp_dir().join(format!(
        "multicc-opencode-failover-{}",
        multicc_core::random_id::random_uuid_v4().unwrap()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let record = js::from_serde(&json!({
        "id": "task-oc",
        "cli": "opencode",
        "model": null,
        "providerSelection": {
            "version": 1,
            "mode": "auto",
            "cliSwitch": "failover",
            "maxAttempts": 4,
            "candidates": [
                {
                    "providerId": "opencode-native:opencode-go",
                    "model": "opencode-go/kimi-k2.5",
                    "cli": "opencode",
                    "priority": 1,
                    "enabled": true
                },
                {
                    "providerId": "opencode-native:opencode",
                    "model": "opencode/big-pickle",
                    "cli": "opencode",
                    "priority": 2,
                    "enabled": true
                },
                {
                    "providerId": "claude-backup",
                    "model": "sonnet",
                    "cli": "claude",
                    "priority": 3,
                    "enabled": true
                }
            ]
        }
    }));

    // Attempt 1 picks priority 1 OpenCode native line.
    let first = Provider::load_vendor_with_attempted(&dir, &dir, &record, &[])
        .await
        .unwrap()
        .expect("first opencode line");
    assert_eq!(first.id, "opencode-native:opencode-go");
    assert_eq!(first.model.as_deref(), Some("opencode-go/kimi-k2.5"));

    // Attempt 2 skips opencode-go and picks opencode-native:opencode.
    let second = Provider::load_vendor_with_attempted(
        &dir,
        &dir,
        &record,
        &["opencode-native:opencode-go".to_string()],
    )
    .await
    .unwrap()
    .expect("second opencode line");
    assert_eq!(second.id, "opencode-native:opencode");
    assert_eq!(second.model.as_deref(), Some("opencode/big-pickle"));

    // Once all OpenCode lines are attempted, same-CLI pool returns exhausted...
    let exhausted = Provider::load_vendor_with_attempted(
        &dir,
        &dir,
        &record,
        &[
            "opencode-native:opencode-go".to_string(),
            "opencode-native:opencode".to_string(),
        ],
    )
    .await;
    assert_eq!(
        exhausted.err().as_deref(),
        Some("AUTO_PROVIDER_POOL_EXHAUSTED")
    );

    // ...and cross-CLI selector picks claude-backup.
    let cross = next_cross_cli_candidate(
        &dir,
        &dir,
        &record,
        &[
            "opencode-native:opencode-go".to_string(),
            "opencode-native:opencode".to_string(),
        ],
        &["opencode".to_string()],
    );
    assert_eq!(
        cross,
        Some((
            "claude".to_string(),
            "claude-backup".to_string(),
            Some("sonnet".to_string())
        ))
    );

    // When cliSwitch is absent/false, cross-CLI failover is disabled.
    let no_switch = js::from_serde(&json!({
        "id": "task-oc-no-switch",
        "cli": "opencode",
        "providerSelection": {
            "version": 1,
            "mode": "auto",
            "candidates": [
                { "providerId": "opencode-native:opencode-go", "cli": "opencode", "priority": 1 },
                { "providerId": "claude-backup", "cli": "claude", "priority": 2 }
            ]
        }
    }));
    assert!(next_cross_cli_candidate(
        &dir,
        &dir,
        &no_switch,
        &["opencode-native:opencode-go".to_string()],
        &["opencode".to_string()],
    )
    .is_none());

    // Turn-start preemption stays on OpenCode while at least one OpenCode line is healthy...
    assert!(should_preempt_cross_cli(&dir, &dir, &record).is_none());

    // ...and preempts to Claude once all OpenCode candidates are in route_health cooldown.
    let now = auth_runtime::now_ms();
    for (pid, model) in [
        ("opencode-native:opencode-go", "opencode-go/kimi-k2.5"),
        ("opencode-native:opencode", "opencode/big-pickle"),
    ] {
        multicc_core::route_health::record_failure(
            Some(&dir),
            &multicc_core::route_health::FaultReport {
                cli: "opencode".into(),
                provider_id: pid.into(),
                model: Some(model.into()),
                category: Some("provider_transient".into()),
                message: Some("[prefill_cap_refused] the cell is at capacity".into()),
                ..Default::default()
            },
            now,
        );
    }
    assert_eq!(
        should_preempt_cross_cli(&dir, &dir, &record).as_deref(),
        Some("claude")
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn disabled_local_logins_skip_saved_routes_and_keep_agy_pins() {
    let dir = std::env::temp_dir().join(random_id::prefixed_id("disabled-logins").unwrap());
    std::fs::create_dir_all(&dir).unwrap();
    for (vendor, id) in [
        ("claude", "claude-official"),
        ("codex", "codex-official"),
        ("agy", "agy-native:agy"),
    ] {
        LocalLogins::set_disabled(&dir, vendor, id, true).unwrap();
    }
    let mut raw = json!({"cli":"codex","provider":"codex-official","providerSelection":{
    "mode":"auto","cliSwitch":"failover","candidates":[
        {"cli":"codex","providerId":"codex-official"},
        {"cli":"agy","providerId":"agy-native:agy"},
        {"cli":"claude","providerId":"claude-official"},
        {"cli":"claude","providerId":"other"}
    ]}});
    let record = js::from_serde(&raw);
    let mut selected = selection(&record).unwrap().unwrap();
    let logins = LocalLogins::read(&dir).unwrap();
    filter_terminal_candidates(&mut selected, &logins).unwrap();
    assert_eq!(selected["candidates"][0]["enabled"], false);
    assert_eq!(selected["candidates"][1]["enabled"], true);
    selected["candidates"].as_array_mut().unwrap().truncate(1);
    assert!(filter_terminal_candidates(&mut selected, &logins).is_err());
    assert!(Provider::load_codex(&dir, &dir, &record).await.is_err());
    assert_eq!(
        should_preempt_cross_cli(&dir, &dir, &record).as_deref(),
        Some("claude")
    );
    assert_eq!(
        next_cross_cli_candidate(&dir, &dir, &record, &[], &[])
            .unwrap()
            .1,
        "other"
    );
    let empty = js::from_serde(&json!({"cli":"claude"}));
    assert!(Provider::load_fixed(&dir, &dir, &empty).await.is_err());
    raw["cli"] = json!("agy");
    let unpinned = js::from_serde(&raw);
    assert!(Provider::load_vendor(&dir, &dir, &unpinned).await.is_err());
    let id = "0123456789abcdef";
    use multicc_core::agy_accounts;
    std::fs::create_dir_all(agy_accounts::account_home(&dir, id).unwrap()).unwrap();
    std::fs::write(agy_accounts::meta_file(&dir, id).unwrap(), "{}").unwrap();
    raw["cliAccounts"] = json!({"agy":id});
    assert!(Provider::load_vendor(&dir, &dir, &js::from_serde(&raw))
        .await
        .unwrap()
        .is_some());
    agy_accounts::set_active(&dir, Some(id)).unwrap();
    assert!(Provider::load_vendor(&dir, &dir, &unpinned)
        .await
        .unwrap()
        .is_some());
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn load_claude_resolves_named_official_accounts_and_heals_legacy_records() {
    let dir = std::env::temp_dir().join(random_id::prefixed_id("multicc-claude-account").unwrap());
    let work_id = "0123456789abcdef";
    let personal_id = "fedcba9876543210";
    for (id, label) in [(work_id, "work"), (personal_id, "personal")] {
        let file = multicc_core::account_subscription::claude_account_file(&dir, id);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(
            file,
            json!({
                "label": label,
                "access_token": format!("oauth-token-{label}"),
            })
            .to_string(),
        )
        .unwrap();
    }
    let work = format!("claude-official-{work_id}");
    let personal = format!("claude-official-{personal_id}");

    // Reproduce legacy providers.json containing empty-env official records alongside real BYOK.
    std::fs::write(
            dir.join("providers.json"),
            json!({
                "providers": [
                    {"id": "claude-official", "appType": "claude", "name": "Claude Official", "settingsConfig": {"env": {}}},
                    {"id": "default", "appType": "claude", "name": "default", "settingsConfig": {"env": {}}},
                    {"id": work, "appType": "claude", "settingsConfig": {"env": {}}},
                    {
                        "id": "byok-real",
                        "appType": "claude",
                        "name": "Real BYOK",
                        "settingsConfig": {
                            "env": {
                                "ANTHROPIC_BASE_URL": "https://example.invalid/anthropic",
                                "ANTHROPIC_AUTH_TOKEN": "sk-byok-real",
                                "ANTHROPIC_MODEL": "claude-sonnet-4-5"
                            }
                        }
                    }
                ]
            })
            .to_string(),
        )
        .unwrap();

    // 1) Legacy empty-env claude-official and default auto-heal to native CLI route (Ok(None)).
    for legacy_id in ["claude-official", "default"] {
        let rec =
            js::from_serde(&json!({"cli": "claude", "provider": legacy_id, "model": "sonnet"}));
        assert!(
            Provider::load_fixed(&dir, &dir, &rec)
                .await
                .unwrap()
                .is_none(),
            "{legacy_id} should resolve cleanly to native CLI route"
        );
        assert!(is_legacy_claude_official(&dir, legacy_id));
    }

    // 2) Real BYOK provider stays intact and is not misclassified as legacy official.
    let byok_rec = js::from_serde(&json!({"cli": "claude", "provider": "byok-real"}));
    let byok = Provider::load_fixed(&dir, &dir, &byok_rec)
        .await
        .unwrap()
        .expect("byok provider");
    assert_eq!(byok.id, "byok-real");
    assert!(byok.claude_official_token.is_none());
    assert!(!is_legacy_claude_official(&dir, "byok-real"));

    // 3) Named Claude accounts resolve both when shadowed by stale providers.json row and when absent from providers.json.
    let work_rec = js::from_serde(&json!({"cli": "claude", "provider": work, "model": "opus"}));
    let work_loaded = Provider::load_fixed(&dir, &dir, &work_rec)
        .await
        .unwrap()
        .expect("work official account");
    assert_eq!(work_loaded.id, work);
    assert_eq!(work_loaded.name, "Claude 账号 · work");
    assert_eq!(work_loaded.model.as_deref(), Some("opus"));
    assert_eq!(
        work_loaded.claude_official_token.as_deref(),
        Some("oauth-token-work")
    );
    assert!(work_loaded
        .secrets()
        .iter()
        .any(|s| s.to_string_lossy() == "oauth-token-work"));

    let personal_rec =
        js::from_serde(&json!({"cli": "claude", "provider": personal, "model": "sonnet"}));
    let personal_loaded = Provider::load_fixed(&dir, &dir, &personal_rec)
        .await
        .unwrap()
        .expect("personal official account");
    assert_eq!(personal_loaded.id, personal);
    assert_eq!(personal_loaded.name, "Claude 账号 · personal");
    assert_eq!(
        personal_loaded.claude_official_token.as_deref(),
        Some("oauth-token-personal")
    );
    assert_eq!(
        resolve_provider_name_in(&dir, &dir, &personal).as_deref(),
        Some("Claude 账号 · personal")
    );

    // 4) Non-existent named Claude account must fail instead of falling back to global CLI login.
    let missing_rec =
        js::from_serde(&json!({"cli": "claude", "provider": "claude-official-0000000000000000"}));
    assert_eq!(
        Provider::load_fixed(&dir, &dir, &missing_rec)
            .await
            .err()
            .as_deref(),
        Some("provider_not_found")
    );

    // 5) Auto pool can route and fail over between two named Claude official accounts.
    let auto_record = json!({
        "id": "sess-auto-official",
        "cli": "claude",
        "providerSelection": {
            "version": 1,
            "mode": "auto",
            "candidates": [
                {"providerId": work, "cli": "claude", "model": "sonnet", "priority": 1},
                {"providerId": personal, "cli": "claude", "model": "haiku", "priority": 2}
            ]
        }
    });
    let sel = selection(&js::from_serde(&auto_record)).unwrap().unwrap();
    let first = choose(&dir, &dir, &auto_record, &sel, None, &[])
        .unwrap()
        .expect("first official account");
    assert_eq!(first.id, work);
    assert_eq!(
        first.claude_official_token.as_deref(),
        Some("oauth-token-work")
    );
    let second = choose(
        &dir,
        &dir,
        &auto_record,
        &sel,
        None,
        std::slice::from_ref(&work),
    )
    .unwrap()
    .expect("failover to second official account");
    assert_eq!(second.id, personal);
    assert_eq!(
        second.claude_official_token.as_deref(),
        Some("oauth-token-personal")
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn claude_official_proxies_isolate_concurrent_named_accounts_and_subagent() {
    use axum::{extract::State as AxumState, http::HeaderMap, routing::post};
    use std::sync::Mutex;

    type CallLog = Arc<Mutex<Vec<(String, String, Option<String>, Value)>>>;

    async fn upstream_handler(
        AxumState(log): AxumState<CallLog>,
        headers: HeaderMap,
        body: Bytes,
    ) -> Response {
        let auth = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let beta = headers
            .get("anthropic-beta")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let api_key = headers
            .get("x-api-key")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        log.lock().unwrap().push((auth, beta, api_key, parsed));
        (
            StatusCode::OK,
            [("content-type", "application/json")],
            json!({"id": "msg_ok", "type": "message"}).to_string(),
        )
            .into_response()
    }

    let log: CallLog = Arc::new(Mutex::new(Vec::new()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let upstream = Router::new()
        .route("/v1/messages", post(upstream_handler))
        .with_state(Arc::clone(&log));
    let _server = tokio::spawn(async move {
        let _ = axum::serve(listener, upstream).await;
    });

    let dir =
        std::env::temp_dir().join(random_id::prefixed_id("multicc-claude-official-proxy").unwrap());
    let id_a = "1111111111111111";
    let id_b = "2222222222222222";
    for (id, label) in [(id_a, "acct-a"), (id_b, "acct-b")] {
        let file = multicc_core::account_subscription::claude_account_file(&dir, id);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(
            file,
            json!({"label": label, "access_token": format!("secret-oauth-{label}")}).to_string(),
        )
        .unwrap();
    }
    let prov_a = format!("claude-official-{id_a}");
    let prov_b = format!("claude-official-{id_b}");

    let rec_a = js::from_serde(&json!({
        "id": "sess-a",
        "cli": "claude",
        "provider": prov_a,
        "model": "sonnet",
        "subagent": {"providerId": prov_b, "model": "haiku"}
    }));
    let rec_b = js::from_serde(&json!({
        "id": "sess-b",
        "cli": "claude",
        "provider": prov_b,
        "model": "opus"
    }));

    let mut loaded_a = Provider::load_fixed(&dir, &dir, &rec_a)
        .await
        .unwrap()
        .expect("account A");
    loaded_a.subagent = Provider::load_claude_subagent(&dir, &dir, &rec_a).await;
    loaded_a.official_base_url = Some(format!("http://{addr}"));
    let mut loaded_b = Provider::load_fixed(&dir, &dir, &rec_b)
        .await
        .unwrap()
        .expect("account B");
    loaded_b.official_base_url = Some(format!("http://{addr}"));

    let mut launch_a = LaunchInput::default();
    let mut launch_b = LaunchInput::default();
    let _proxy_a = loaded_a.open(&mut launch_a, "sess-a").await.unwrap();
    let _proxy_b = loaded_b.open(&mut launch_b, "sess-b").await.unwrap();

    // Child processes never receive real OAuth tokens.
    assert_eq!(launch_a.env["CLAUDE_CODE_OAUTH_TOKEN"], json!(""));
    assert_eq!(launch_b.env["CLAUDE_CODE_OAUTH_TOKEN"], json!(""));
    assert_ne!(
        launch_a.env["ANTHROPIC_BASE_URL"],
        launch_b.env["ANTHROPIC_BASE_URL"]
    );

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let url_a = launch_a.env["ANTHROPIC_BASE_URL"]
        .as_str()
        .unwrap()
        .to_owned();
    let cap_a = launch_a.env["ANTHROPIC_AUTH_TOKEN"]
        .as_str()
        .unwrap()
        .to_owned();
    let url_b = launch_b.env["ANTHROPIC_BASE_URL"]
        .as_str()
        .unwrap()
        .to_owned();
    let cap_b = launch_b.env["ANTHROPIC_AUTH_TOKEN"]
        .as_str()
        .unwrap()
        .to_owned();

    // Send main A, subagent A->B, and main B requests concurrently against the isolated proxies.
    let r_a = client
        .post(format!("{url_a}/v1/messages"))
        .header("authorization", format!("Bearer {cap_a}"))
        .json(&json!({"model": "claude-sonnet-4-6", "messages": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(r_a.status(), 200);

    let r_sub = client
        .post(format!("{url_a}/v1/messages"))
        .header("authorization", format!("Bearer {cap_a}"))
        .json(&json!({"model": format!("cpr:{prov_b}:haiku"), "messages": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(r_sub.status(), 200);

    let r_b = client
        .post(format!("{url_b}/v1/messages"))
        .header("authorization", format!("Bearer {cap_b}"))
        .json(&json!({"model": "claude-opus-4-6", "messages": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(r_b.status(), 200);

    let calls = log.lock().unwrap().clone();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0].0, "Bearer secret-oauth-acct-a");
    assert!(calls[0].1.contains("oauth-2025-04-20"));
    assert!(calls[0].2.is_none());
    assert_eq!(calls[0].3["model"], "claude-sonnet-4-6");

    assert_eq!(calls[1].0, "Bearer secret-oauth-acct-b");
    assert!(calls[1].1.contains("oauth-2025-04-20"));
    assert!(calls[1].2.is_none());
    assert_eq!(calls[1].3["model"], "haiku");

    assert_eq!(calls[2].0, "Bearer secret-oauth-acct-b");
    assert!(calls[2].1.contains("oauth-2025-04-20"));
    assert!(calls[2].2.is_none());
    assert_eq!(calls[2].3["model"], "claude-opus-4-6");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn collect_provider_models_reads_relay_and_settings_model_catalogs() {
    let raw = json!({
        "id": "relay-claude-1",
        "appType": "claude",
        "apiFormat": "anthropic",
        "name": "Claude 借道共享",
        "settingsConfig": {
            "env": {
                "ANTHROPIC_BASE_URL": "https://relay.example.com/v1",
                "ANTHROPIC_API_KEY": "sk-test",
                "ANTHROPIC_MODEL": "claude-opus-5[1m]"
            },
            "modelCatalog": {
                "models": [
                    {"model": "claude-opus-5[1m]"},
                    {"model": "claude-opus-5-5"},
                    {"model": "claude-sonnet-5-5"},
                    {"model": "claude-haiku-5-5"}
                ]
            }
        },
        "relayModelCatalog": {
            "version": 1,
            "preferredModel": "claude-opus-5[1m]",
            "models": [
                "claude-opus-5[1m]",
                "claude-opus-5-5",
                "claude-sonnet-5-5",
                "claude-fable-5-2",
                "claude-haiku-5-5"
            ]
        }
    });
    let provider = Provider::configured(
        raw,
        "relay-claude-1".to_string(),
        Some("claude-opus-5-5".to_string()),
        Path::new("/tmp"),
    )
    .expect("configured relay provider");
    // 显式指定目录内的 claude-opus-5-5 不应被静默打回成 ANTHROPIC_MODEL (claude-opus-5[1m])
    assert_eq!(provider.model.as_deref(), Some("claude-opus-5-5"));
    let collected = collect_provider_models(&provider);
    assert!(collected.contains(&"claude-opus-5-5".to_string()));
    assert!(collected.contains(&"claude-sonnet-5-5".to_string()));
    assert!(collected.contains(&"claude-fable-5-2".to_string()));
    assert!(collected.contains(&"claude-haiku-5-5".to_string()));
}

#[test]
fn cross_cli_pool_builder_exposes_claude_codex_and_agy_with_models_and_skips_attempted() {
    let dir = std::env::temp_dir().join(format!(
        "multicc-provider-cross-cli-{}",
        random_id::random_uuid_v4().unwrap()
    ));
    let root = dir.join("data");
    let home = dir.join("home");
    std::fs::create_dir_all(&root).unwrap();
    let agy_root = multicc_core::agy_accounts::account_root(&home);
    std::fs::create_dir_all(agy_root.join("model-cache")).unwrap();
    std::fs::write(agy_root.join("active.json"), r#"{"id":"008c8b7ced2cdeb9"}"#).unwrap();
    std::fs::write(
        agy_root.join("008c8b7ced2cdeb9.json"),
        serde_json::to_string(&json!({
            "id": "008c8b7ced2cdeb9",
            "kind": "remote",
            "label": "panwenye007 · SSH 借用",
            "remote": {
                "transport": "ssh",
                "sshTarget": "pan@example.com",
                "sshPort": 22
            }
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        agy_root.join("model-cache/008c8b7ced2cdeb9.json"),
        serde_json::to_string(&json!({
            "fetched": 1797235136,
            "models": {
                "gemini-4-neon-high": "Gemini 4 Neon (High)",
                "claude-opus-5-5-high": "Claude Opus 5.5 (High)"
            }
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        root.join("providers.json"),
        serde_json::to_string(&json!([
            {
                "id": "claude-borrow-1",
                "appType": "claude",
                "apiFormat": "anthropic",
                "name": "Claude 账号 · demo · 远程共享",
                "settingsConfig": {
                    "env": {
                        "ANTHROPIC_BASE_URL": "https://relay.example.com/v1",
                        "ANTHROPIC_API_KEY": "sk-test",
                        "ANTHROPIC_MODEL": "claude-opus-5[1m]"
                    },
                    "modelCatalog": {
                        "models": [{"model": "claude-opus-5-5"}, {"model": "claude-sonnet-5-5"}]
                    }
                }
            },
            {
                "id": "codex-borrow-1",
                "appType": "codex",
                "apiFormat": "openai_responses",
                "name": "Codex 账号 · panwenye007 · 远程共享",
                "settingsConfig": {
                    "modelCatalog": {
                        "models": [{"model": "gpt-6.3-astra"}, {"model": "gpt-6.2-astra"}]
                    }
                }
            }
        ]))
        .unwrap(),
    )
    .unwrap();
    let selection = json!({
        "mode": "auto",
        "cliSwitch": "routing",
        "routing": {
            "provider": "smart",
            "tiering": "intelligence",
            "customRules": "优先使用claude借道账号的opus5.5，其次使用agy的借道 neon，最后codex借道的6.3astra"
        },
        "candidates": [
            {"providerId": "claude-borrow-1", "cli": "claude", "enabled": true, "autoModel": true, "priority": 1},
            {"providerId": "agy-native:agy", "cli": "agy", "enabled": true, "autoModel": true, "priority": 2},
            {"providerId": "codex-borrow-1", "cli": "codex", "model": "gemini-4-carbon", "enabled": true, "autoModel": true, "priority": 3}
        ]
    });
    let record_json = json!({"id": "s1", "cli": "claude", "providerSelection": selection});
    let logins = LocalLogins::read(&root).unwrap();
    let (_, all_cands) = build_smart_candidates_for_pool(
        &root,
        &home,
        &record_json,
        &selection,
        &logins,
        "claude",
        true,
        &[],
        &[],
    );
    assert_eq!(all_cands.len(), 3);
    let agy = all_cands
        .iter()
        .find(|c| c.cli == "agy")
        .expect("agy candidate");
    assert!(agy.provider_name.contains("SSH 借用"));
    assert!(agy.model_options.iter().any(|m| m == "gemini-4-neon-high"));
    let codex = all_cands
        .iter()
        .find(|c| c.cli == "codex")
        .expect("codex candidate");
    assert!(codex.model_options.iter().any(|m| m == "gpt-6.3-astra"));
    assert_eq!(codex.model.as_deref(), Some("gpt-6.3-astra"));

    // failover 时剔除已失败的 claude-borrow-1，仍保留 agy 与 codex 供 Aux 按次优先级选择
    let (_, after_fail) = build_smart_candidates_for_pool(
        &root,
        &home,
        &record_json,
        &selection,
        &logins,
        "claude",
        true,
        &["claude-borrow-1".to_string()],
        &[],
    );
    assert_eq!(after_fail.len(), 2);
    assert!(after_fail
        .iter()
        .all(|c| c.provider_id != "claude-borrow-1"));
    assert!(after_fail.iter().any(|c| c.cli == "agy"));
    assert!(after_fail.iter().any(|c| c.cli == "codex"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn official_global_smart_merges_server_override_and_codex_for_stale_mobile_record() {
    let dir = std::env::temp_dir().join(format!("multicc-official-merge-{}", std::process::id()));
    let root = dir.join("data");
    let home = dir.join("home");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&home).unwrap();

    std::fs::write(
            root.join("run-config-presets.json"),
            serde_json::to_vec(&json!({
                "version": 1,
                "presets": [],
                "officialOverride": {
                    "customRules": "优先使用claude借道账号的opus5.5，其次使用agy的借道 neon，最后codex借道的6.3astra",
                    "smartPreference": "quota_saver",
                    "excludedProviders": ["claude:p-excluded"],
                    "savedAt": 1797232886707i64
                }
            }))
            .unwrap(),
        )
        .unwrap();
    std::fs::write(
        root.join("providers.json"),
        serde_json::to_vec(&json!([
            {
                "id": "p-claude-borrow",
                "appType": "claude",
                "name": "Claude 账号 · test · 远程共享",
                "settingsConfig": {
                    "env": { "ANTHROPIC_MODEL": "claude-opus-5[1m]" },
                    "modelCatalog": { "models": ["claude-opus-5-5", "claude-sonnet-5-5"] }
                }
            },
            {
                "id": "p-excluded",
                "appType": "claude",
                "name": "Excluded Claude",
                "settingsConfig": { "env": { "ANTHROPIC_MODEL": "claude-sonnet-5-5" } }
            },
            {
                "id": "p-codex-borrow",
                "appType": "codex",
                "name": "Codex 账号 · lsjwzh · 远程共享",
                "settingsConfig": {
                    "modelCatalog": { "models": ["gpt-6.3-astra", "gpt-6.2-sol"] }
                }
            }
        ]))
        .unwrap(),
    )
    .unwrap();

    // Stale mobile-created record: missing customRules, preference, cliSwitch, and codex lines.
    let record_v = js::from_serde(&json!({
        "id": "task-mobile-1",
        "cli": "claude",
        "providerSelection": {
            "version": 1,
            "mode": "auto",
            "presetId": "official:global-smart",
            "candidates": [
                { "providerId": "p-claude-borrow", "cli": "claude", "priority": 1, "enabled": true, "autoModel": true, "model": null },
                { "providerId": "p-excluded", "cli": "claude", "priority": 2, "enabled": true, "autoModel": true, "model": null }
            ],
            "routing": {
                "version": 1,
                "provider": "smart",
                "apiKeyName": "vercel-api-key",
                "onUnknown": "strong",
                "tiering": "intelligence",
                "tiers": [],
                "escalation": {}
            }
        }
    }));

    assert!(Provider::uses_cross_cli_smart_routing(&record_v));
    let effective = effective_smart_selection(&root, &home, &record_v)
        .expect("effective official:global-smart selection");
    assert_eq!(effective["cliSwitch"], "routing");
    assert_eq!(
        effective["routing"]["customRules"],
        "优先使用claude借道账号的opus5.5，其次使用agy的借道 neon，最后codex借道的6.3astra"
    );
    assert_eq!(effective["routing"]["preference"], "quota_saver");
    assert!(effective["routing"].get("apiKeyName").is_none());

    let logins = LocalLogins::read(&root).unwrap();
    let mut record_json = js::to_serde(&record_v);
    record_json["providerSelection"] = effective.clone();
    let (_, smart_cands) = build_smart_candidates_for_pool(
        &root,
        &home,
        &record_json,
        &effective,
        &logins,
        "claude",
        true,
        &[],
        &[],
    );
    assert!(
        smart_cands.iter().all(|c| c.provider_id != "p-excluded"),
        "excluded provider must be filtered out"
    );
    let codex = smart_cands
        .iter()
        .find(|c| c.cli == "codex" && c.provider_id == "p-codex-borrow")
        .expect("missing codex provider must be backfilled from server catalog");
    assert!(codex.model_options.iter().any(|m| m == "gpt-6.3-astra"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn remembered_route_on_failure_preserves_smart_tier_without_sticking_failed_provider() {
    let dir = std::env::temp_dir().join(format!(
        "multicc-failed-tier-anchor-{}",
        random_id::random_uuid_v4().unwrap()
    ));
    let root = dir.join("root");
    let home = dir.join("home");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&home).unwrap();

    let record = js::from_serde(&json!({
        "cli": "claude",
        "providerSelection": {
            "version": 1,
            "mode": "auto",
            "protocol": "anthropic",
            "candidates": [
                { "providerId": "p-a", "cli": "claude", "priority": 1, "enabled": true }
            ],
            "routing": { "provider": "smart", "tiering": "intelligence" }
        },
        "autoProviderLastRoute": {
            "cli": "claude",
            "providerId": "p-old-simple",
            "providerName": "Zhipu GLM",
            "model": "glm-5.4",
            "tier": "simple",
            "decidedAt": 1000.0,
            "lastActiveAt": 1000.0
        }
    }));
    let mut failed_route = super::super::route::Route::new_attempt(
        "epoch-1",
        "turn-1",
        "attempt-1",
        1,
        1,
        &record,
        None,
    );
    failed_route.smart_tier = Some("complex".to_owned());
    let persisted = remembered_route_on_failure(&root, &home, &record, &failed_route, &V::Null)
        .expect("failed complex smart turn must preserve tier anchor");
    let persisted_json = js::to_serde(&persisted);
    assert_eq!(persisted_json["tier"], json!("complex"));
    assert!(persisted_json["providerId"].is_null());
    assert!(persisted_json["model"].is_null());
    assert!(persisted_json["decidedAt"].is_null());
    assert!(persisted_json["lastActiveAt"].is_null());
    assert_eq!(
        last_route_tier(&json!({ "autoProviderLastRoute": persisted_json })),
        Some(multicc_core::smart_routing::TaskTier::Complex)
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// A finished turn is written once and read back whole: line, model, effort,
/// tier and outcome, and on failure the error, while the failed line is still
/// not made sticky.
#[test]
fn previous_turn_round_trips_through_the_session_record() {
    use multicc_core::smart_routing::{PreviousTurn, PreviousTurnError, TaskTier};
    let dir = std::env::temp_dir().join(format!(
        "multicc-previous-turn-{}",
        random_id::random_uuid_v4().unwrap()
    ));
    let root = dir.join("root");
    let home = dir.join("home");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    let record = js::from_serde(&json!({
        "cli": "claude",
        "providerSelection": {
            "version": 1,
            "mode": "auto",
            "protocol": "anthropic",
            "candidates": [
                { "providerId": "p-glm", "cli": "claude", "priority": 1, "enabled": true }
            ],
            "routing": { "provider": "smart", "tiering": "intelligence" }
        }
    }));
    let mut route = super::super::route::Route::new_attempt("e", "t", "a", 1, 1, &record, None);
    multicc_core::quota_guard::set(&mut route.scope, "cli", V::from("claude"));
    multicc_core::quota_guard::set(&mut route.scope, "providerId", V::from("p-glm"));
    route.provider_name = V::from("Zhipu");
    route.model = V::from("glm-5.4");
    route.effort = Some("high".to_owned());
    route.smart_tier = Some("standard".to_owned());
    let read_back = |persisted: V| {
        last_route_turn(&json!({ "autoProviderLastRoute": js::to_serde(&persisted) }))
            .expect("a previous turn")
    };
    let ran = PreviousTurn {
        cli: Some("claude".to_owned()),
        provider_id: Some("p-glm".to_owned()),
        provider_name: Some("Zhipu".to_owned()),
        model: Some("glm-5.4".to_owned()),
        effort: Some("high".to_owned()),
        tier: Some(TaskTier::Standard),
        ..Default::default()
    };

    let ok = remembered_route(&root, &home, &record, &route).expect("success route");
    assert_eq!(read_back(ok), ran);

    let api_error = js::from_serde(&json!({
        "category": "quota_exhausted",
        "httpStatus": 402,
        "rootCause": "余额不足",
    }));
    let failed = remembered_route_on_failure(&root, &home, &record, &route, &api_error)
        .expect("failure route");
    assert!(
        js::to_serde(&failed)["providerId"].is_null(),
        "failed line is not sticky"
    );
    assert_eq!(
        read_back(failed),
        PreviousTurn {
            failed: true,
            error: Some(PreviousTurnError {
                category: Some("quota_exhausted".to_owned()),
                http_status: Some(402),
                summary: Some("余额不足".to_owned()),
            }),
            ..ran.clone()
        }
    );

    // A record written before `lastTurn` existed still yields its model.
    let legacy = last_route_turn(&json!({ "autoProviderLastRoute": {
        "cli": "claude", "providerId": "p-glm", "model": "glm-5.4", "tier": "simple"
    }}))
    .expect("legacy record");
    assert_eq!(legacy.model(), Some("glm-5.4"));
    assert!(!legacy.failed);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn proxy_forward_hot_switches_on_429_rewrites_model_and_sticks_to_healthy_line() {
    use std::sync::atomic::AtomicUsize;

    let dir = std::env::temp_dir().join(format!(
        "multicc-proxy-429-hotswitch-{}",
        random_id::random_uuid_v4().unwrap()
    ));
    std::fs::create_dir_all(&dir).unwrap();

    let hits_a = Arc::new(AtomicUsize::new(0));
    let hits_a_srv = Arc::clone(&hits_a);
    let mock_a = Router::new().fallback(move || {
        let hits = Arc::clone(&hits_a_srv);
        async move {
            hits.fetch_add(1, Ordering::SeqCst);
            (
                StatusCode::TOO_MANY_REQUESTS,
                axum::Json(json!({
                    "type": "error",
                    "error": {
                        "type": "rate_limit_error",
                        "message": "This request would exceed your account's rate limit."
                    }
                })),
            )
        }
    });
    let listener_a = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr_a = listener_a.local_addr().unwrap();
    let srv_a = tokio::spawn(async move {
        let _ = axum::serve(listener_a, mock_a).await;
    });

    let hits_b = Arc::new(AtomicUsize::new(0));
    let hits_b_srv = Arc::clone(&hits_b);
    let seen_models_b = Arc::new(tokio::sync::Mutex::new(Vec::<String>::new()));
    let seen_models_b_srv = Arc::clone(&seen_models_b);
    let mock_b = Router::new().fallback(move |req: Request| {
        let hits = Arc::clone(&hits_b_srv);
        let seen = Arc::clone(&seen_models_b_srv);
        async move {
            hits.fetch_add(1, Ordering::SeqCst);
            let bytes = to_bytes(req.into_body(), MAX_REQUEST).await.unwrap();
            let payload: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            if let Some(m) = payload["model"].as_str() {
                seen.lock().await.push(m.to_owned());
            }
            (
                StatusCode::OK,
                axum::Json(json!({
                    "id": "msg_b_ok",
                    "type": "message",
                    "role": "assistant",
                    "content": [{ "type": "text", "text": "recovered on B" }]
                })),
            )
        }
    });
    let listener_b = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr_b = listener_b.local_addr().unwrap();
    let srv_b = tokio::spawn(async move {
        let _ = axum::serve(listener_b, mock_b).await;
    });

    let make_provider = |id: &str, name: &str, addr: std::net::SocketAddr, model: &str| {
        Provider::configured(
            json!({
                "id": id,
                "name": name,
                "appType": "claude",
                "apiFormat": "anthropic",
                "settingsConfig": {
                    "env": {
                        "ANTHROPIC_BASE_URL": format!("http://{addr}"),
                        "ANTHROPIC_AUTH_TOKEN": format!("tok-{id}"),
                        "ANTHROPIC_MODEL": model
                    }
                }
            }),
            id.to_owned(),
            Some(model.to_owned()),
            &dir,
        )
        .unwrap()
    };

    let provider_a = make_provider("p-a", "Provider A", addr_a, "claude-opus-5-5");
    let provider_b = make_provider("p-b", "Provider B", addr_b, "claude-opus-5[1m]");

    let (proxy, endpoint, token) = provider_a.start_proxy("sess-429").await.unwrap();
    proxy.set_static_failover_candidates(vec![provider_b]).await;

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let url = format!("{endpoint}/{token}/v1/messages");
    let req_body = json!({
        "model": "claude-opus-5-5",
        "max_tokens": 64,
        "messages": [{ "role": "user", "content": "continue work" }]
    });

    // Request 1 hits A -> 429 -> seamlessly fails over to B (model suffix stripped)
    let resp1 = client.post(&url).json(&req_body).send().await.unwrap();
    assert_eq!(resp1.status(), StatusCode::OK);
    let body1: Value = resp1.json().await.unwrap();
    assert_eq!(body1["id"], json!("msg_b_ok"));
    assert_eq!(hits_a.load(Ordering::SeqCst), 1);
    assert_eq!(hits_b.load(Ordering::SeqCst), 1);

    // Request 2 in the same turn goes straight to B (also mapping model to B's model)
    let resp2 = client.post(&url).json(&req_body).send().await.unwrap();
    assert_eq!(resp2.status(), StatusCode::OK);
    assert_eq!(hits_a.load(Ordering::SeqCst), 1);
    assert_eq!(hits_b.load(Ordering::SeqCst), 2);
    assert_eq!(
        *seen_models_b.lock().await,
        vec!["claude-opus-5".to_owned(), "claude-opus-5".to_owned()]
    );

    drop(proxy);
    srv_a.abort();
    srv_b.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn proxy_forward_strips_foreign_thinking_blocks_after_hotswitch_and_does_not_failover_request_side_400(
) {
    use std::sync::atomic::AtomicUsize;

    let dir = std::env::temp_dir().join(format!(
        "multicc-proxy-thinking-strip-{}",
        random_id::random_uuid_v4().unwrap()
    ));
    std::fs::create_dir_all(&dir).unwrap();

    let mock_a = Router::new().fallback(|| async {
        (
            StatusCode::TOO_MANY_REQUESTS,
            axum::Json(json!({ "error": { "message": "rate limit exceeded" } })),
        )
    });
    let listener_a = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr_a = listener_a.local_addr().unwrap();
    let srv_a = tokio::spawn(async move {
        let _ = axum::serve(listener_a, mock_a).await;
    });

    let calls_b = Arc::new(AtomicUsize::new(0));
    let calls_b_srv = Arc::clone(&calls_b);
    let mock_b = Router::new().fallback(move |req: Request| {
            let calls = Arc::clone(&calls_b_srv);
            async move {
                let n = calls.fetch_add(1, Ordering::SeqCst);
                let bytes = to_bytes(req.into_body(), MAX_REQUEST).await.unwrap();
                let payload: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                let has_thinking = payload.get("thinking").is_some()
                    || payload["messages"].as_array().is_some_and(|msgs| {
                        msgs.iter().any(|m| {
                            m["content"].as_array().is_some_and(|blocks| {
                                blocks.iter().any(|b| b["type"] == "thinking")
                            })
                        })
                    });
                if n == 0 && has_thinking {
                    return (
                        StatusCode::BAD_REQUEST,
                        axum::Json(json!({
                            "error": {
                                "type": "invalid_request_error",
                                "message": "Invalid signature in thinking block"
                            }
                        })),
                    );
                }
                assert!(
                    !has_thinking,
                    "retry after thinking-signature 400 must strip thinking blocks and top-level thinking"
                );
                (
                    StatusCode::OK,
                    axum::Json(json!({ "id": "msg_b_no_thinking_ok" })),
                )
            }
        });
    let listener_b = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr_b = listener_b.local_addr().unwrap();
    let srv_b = tokio::spawn(async move {
        let _ = axum::serve(listener_b, mock_b).await;
    });

    let make_provider = |id: &str, addr: std::net::SocketAddr, model: &str| {
        Provider::configured(
            json!({
                "id": id,
                "name": id,
                "appType": "claude",
                "apiFormat": "anthropic",
                "settingsConfig": {
                    "env": {
                        "ANTHROPIC_BASE_URL": format!("http://{addr}"),
                        "ANTHROPIC_AUTH_TOKEN": format!("tok-{id}"),
                        "ANTHROPIC_MODEL": model
                    }
                }
            }),
            id.to_owned(),
            Some(model.to_owned()),
            &dir,
        )
        .unwrap()
    };

    let provider_a = make_provider("p-a", addr_a, "claude-opus-5-5");
    let provider_b = make_provider("p-b", addr_b, "claude-opus-5");
    let (proxy, endpoint, token) = provider_a.start_proxy("sess-think").await.unwrap();
    proxy
        .set_static_failover_candidates(vec![provider_b.clone()])
        .await;

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let resp = client
        .post(format!("{endpoint}/{token}/v1/messages"))
        .json(&json!({
            "model": "claude-opus-5-5",
            "thinking": { "type": "enabled", "budget_tokens": 4096 },
            "messages": [
                { "role": "user", "content": "analyze" },
                { "role": "assistant", "content": [
                    { "type": "thinking", "thinking": "hmm", "signature": "sig-from-a" },
                    { "type": "text", "text": "step 1 done" }
                ]},
                { "role": "user", "content": "tool result" }
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["id"], json!("msg_b_no_thinking_ok"));
    assert_eq!(calls_b.load(Ordering::SeqCst), 2);

    // Verify non-failoverable request-side 400 (prompt too long) does NOT fail over
    let mock_c = Router::new().fallback(|| async {
        (
            StatusCode::BAD_REQUEST,
            axum::Json(json!({
                "error": { "type": "invalid_request_error", "message": "prompt is too long" }
            })),
        )
    });
    let listener_c = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr_c = listener_c.local_addr().unwrap();
    let srv_c = tokio::spawn(async move {
        let _ = axum::serve(listener_c, mock_c).await;
    });
    let provider_c = make_provider("p-c", addr_c, "claude-opus-5-5");
    let (proxy_c, ep_c, tok_c) = provider_c.start_proxy("sess-400").await.unwrap();
    proxy_c
        .set_static_failover_candidates(vec![provider_b])
        .await;
    let resp_c = client
        .post(format!("{ep_c}/{tok_c}/v1/messages"))
        .json(&json!({ "model": "claude-opus-5-5", "messages": [] }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp_c.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        calls_b.load(Ordering::SeqCst),
        2,
        "prompt-too-long 400 must not fail over to provider B"
    );

    drop(proxy);
    drop(proxy_c);
    srv_a.abort();
    srv_b.abort();
    srv_c.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn codex_proxy_prunes_oversized_tool_images_and_retries_upstream_413() {
    let dir = std::env::temp_dir().join(format!(
        "multicc-codex-prune-proxy-{}",
        random_id::prefixed_id("t").unwrap()
    ));
    std::fs::create_dir_all(&dir).unwrap();

    let seen_bodies: Arc<tokio::sync::Mutex<Vec<Value>>> =
        Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let seen_clone = Arc::clone(&seen_bodies);
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls_clone = Arc::clone(&calls);

    // Mock upstream accepts request #1 (oversized -> pre-pruned by local proxy),
    // then rejects request #2 with 413 if it still contains tool images, and
    // accepts request #3 (the aggressive-prune retry).
    let mock = Router::new().fallback(move |req: Request| {
        let seen = Arc::clone(&seen_clone);
        let calls = Arc::clone(&calls_clone);
        async move {
            let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
            let bytes = to_bytes(req.into_body(), MAX_REQUEST).await.unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            seen.lock().await.push(body.clone());
            if n == 2 {
                return (
                    StatusCode::PAYLOAD_TOO_LARGE,
                    axum::Json(json!({"error": {"message": "upstream limit"}})),
                )
                    .into_response();
            }
            (
                StatusCode::OK,
                axum::Json(json!({"id": format!("resp_{n}"), "bytes": bytes.len()})),
            )
                .into_response()
        }
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, mock).await;
    });

    let provider = Provider::configured_codex(
            json!({
                "id": "codex-test",
                "name": "Codex Test",
                "appType": "codex",
                "settingsConfig": {
                    "auth": { "OPENAI_API_KEY": "sk-test" },
                    "config": format!(
                        "model = \"gpt-5.4\"\nmodel_provider = \"custom\"\n[model_providers.custom]\nname = \"custom\"\nbase_url = \"http://{addr}\"\nenv_key = \"OPENAI_API_KEY\"\nwire_api = \"responses\"\n"
                    )
                }
            }),
            "codex-test".to_owned(),
            Some("gpt-5.4".to_owned()),
            &dir,
            &dir,
        )
        .unwrap();

    let (proxy, endpoint, token) = provider.start_proxy("sess-codex-prune").await.unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    // 1) >14 MiB Codex payload (4 x 4 MiB tool images + 1 user image) -> local proxy prunes oldest tool images.
    let big_img = format!("data:image/png;base64,{}", "A".repeat(4 * 1024 * 1024));
    let user_img = format!("data:image/png;base64,{}", "U".repeat(128 * 1024));
    let resp1 = client
            .post(format!("{endpoint}/responses"))
            .header("authorization", format!("Bearer {token}"))
            .json(&json!({
                "model": "gpt-5.4",
                "input": [
                    {
                        "type": "message",
                        "role": "user",
                        "content": [
                            {"type": "input_text", "text": "check this"},
                            {"type": "input_image", "image_url": user_img}
                        ]
                    },
                    {"type": "custom_tool_call_output", "call_id": "c1", "output": [{"type": "input_text", "text": "t1"}, {"type": "input_image", "image_url": big_img}]},
                    {"type": "custom_tool_call_output", "call_id": "c2", "output": [{"type": "input_text", "text": "t2"}, {"type": "input_image", "image_url": big_img}]},
                    {"type": "custom_tool_call_output", "call_id": "c3", "output": [{"type": "input_text", "text": "t3"}, {"type": "input_image", "image_url": big_img}]},
                    {"type": "custom_tool_call_output", "call_id": "c4", "output": [{"type": "input_text", "text": "t4"}, {"type": "input_image", "image_url": big_img}]}
                ]
            }))
            .send()
            .await
            .unwrap();
    assert_eq!(resp1.status(), StatusCode::OK);
    let first_seen = seen_bodies.lock().await[0].clone();
    // User image kept, oldest tool images pruned, latest tool image kept.
    assert_eq!(first_seen["input"][0]["content"][1]["type"], "input_image");
    assert_eq!(first_seen["input"][1]["output"][1]["type"], "input_text");
    assert_eq!(first_seen["input"][2]["output"][1]["type"], "input_text");
    assert_eq!(first_seen["input"][3]["output"][1]["type"], "input_text");
    assert_eq!(first_seen["input"][4]["output"][1]["type"], "input_image");

    // 2) Sub-threshold payload rejected by upstream with 413 -> proxy aggressively prunes and retries once.
    let med_img = format!("data:image/png;base64,{}", "M".repeat(256 * 1024));
    let resp2 = client
            .post(format!("{endpoint}/responses"))
            .header("authorization", format!("Bearer {token}"))
            .json(&json!({
                "model": "gpt-5.4",
                "input": [
                    {"type": "custom_tool_call_output", "call_id": "m1", "output": [{"type": "input_text", "text": "old"}, {"type": "input_image", "image_url": med_img}]},
                    {"type": "custom_tool_call_output", "call_id": "m2", "output": [{"type": "input_text", "text": "new"}, {"type": "input_image", "image_url": med_img}]}
                ]
            }))
            .send()
            .await
            .unwrap();
    assert_eq!(resp2.status(), StatusCode::OK);
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    let retried = seen_bodies.lock().await[2].clone();
    assert_eq!(retried["input"][0]["output"][1]["type"], "input_text");
    assert_eq!(retried["input"][1]["output"][1]["type"], "input_image");

    // 3) Unprunable >24 MiB pure-text payload -> structured 413 JSON (not empty Unknown error).
    let huge_text = "T".repeat(25 * 1024 * 1024);
    let resp3 = client
            .post(format!("{endpoint}/responses"))
            .header("authorization", format!("Bearer {token}"))
            .json(&json!({
                "model": "gpt-5.4",
                "input": [
                    {"type": "message", "role": "user", "content": [{"type": "input_text", "text": huge_text}]}
                ]
            }))
            .send()
            .await
            .unwrap();
    assert_eq!(resp3.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let err_json: Value = resp3.json().await.unwrap();
    assert_eq!(err_json["code"], "PAYLOAD_TOO_LARGE");
    assert!(err_json["error"]["message"]
        .as_str()
        .unwrap_or("")
        .contains("请求体过大"));

    drop(proxy);
    srv.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn resolved_proxy_codex_compaction_model_and_error_annotation() {
    let pre_turn_downshift = json!({
        "model": "gpt-6.2-sol",
        "client_metadata": {
            "x-codex-turn-metadata": "{\"request_kind\":\"compaction\",\"compaction\":{\"trigger\":\"auto\",\"reason\":\"model_downshift\",\"phase\":\"pre_turn\"}}"
        }
    });
    let meta = parse_codex_compaction_meta(&pre_turn_downshift).expect("compaction meta");
    assert_eq!(meta.phase.as_deref(), Some("pre_turn"));
    assert_eq!(meta.reason.as_deref(), Some("model_downshift"));
    assert_eq!(meta.trigger.as_deref(), Some("auto"));

    // Compaction request remaps stale gpt-6.2-sol to active turn model (including custom models).
    assert_eq!(
        resolved_proxy_codex_compaction_model("gpt-6.2-sol", Some("gemini-4-neon"), Some(&meta)),
        Some("gemini-4-neon".to_owned())
    );
    assert_eq!(
        resolved_proxy_codex_compaction_model(
            "gpt-6.2-sol",
            Some("my-brand-new-custom-model"),
            Some(&meta),
        ),
        Some("my-brand-new-custom-model".to_owned())
    );
    // Compaction already using the active target model stays unchanged.
    assert_eq!(
        resolved_proxy_codex_compaction_model("gemini-4-neon", Some("gemini-4-neon"), Some(&meta)),
        None
    );

    // Normal (non-compaction) requests are NEVER catalog-gated or rewritten.
    assert!(parse_codex_compaction_meta(&json!({"model": "brand-new-custom-model"})).is_none());
    assert_eq!(
        resolved_proxy_codex_compaction_model(
            "brand-new-custom-model",
            Some("gemini-4-neon"),
            None,
        ),
        None
    );

    // Upstream JSON errors during compaction clearly expose the pre_turn compaction stage.
    let annotated = annotate_codex_compaction_error_body(
        r#"{"error":{"message":"context window exceeded"}}"#,
        &meta,
        "gemini-4-neon",
        Some("gpt-6.2-sol"),
    );
    let parsed: Value = serde_json::from_str(&annotated).unwrap();
    let msg = parsed["error"]["message"].as_str().unwrap();
    assert!(msg.contains("Codex 预压缩阶段"));
    assert!(msg.contains("pre_turn"));
    assert!(msg.contains("model_downshift"));
    assert!(msg.contains("模型: gemini-4-neon，原请求: gpt-6.2-sol"));
    assert!(msg.ends_with("context window exceeded"));
}

#[tokio::test]
async fn codex_proxy_fixes_compaction_model_allows_custom_models_and_exposes_compaction_errors() {
    let dir = std::env::temp_dir().join(format!(
        "multicc-codex-model-remap-{}",
        random_id::prefixed_id("t").unwrap()
    ));
    std::fs::create_dir_all(&dir).unwrap();

    let seen_bodies: Arc<tokio::sync::Mutex<Vec<Value>>> =
        Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let seen_clone = Arc::clone(&seen_bodies);

    let mock = Router::new().fallback(move |req: Request| {
        let seen = Arc::clone(&seen_clone);
        async move {
            let bytes = to_bytes(req.into_body(), MAX_REQUEST).await.unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            let model = body["model"].as_str().unwrap_or("");
            seen.lock().await.push(body.clone());
            if body["input"][0]["content"][0]["text"].as_str() == Some("trigger-compact-error") {
                return (
                    StatusCode::BAD_REQUEST,
                    axum::Json(json!({"error": {"message": "upstream compaction rejected"}})),
                )
                    .into_response();
            }
            if model == "gpt-6.2-sol" {
                return (
                    StatusCode::BAD_REQUEST,
                    axum::Json(json!({"error": {"message": format!("unknown model: {model}")}})),
                )
                    .into_response();
            }
            (
                StatusCode::OK,
                axum::Json(json!({"id": "resp_ok", "model": model})),
            )
                .into_response()
        }
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, mock).await;
    });

    let gemini_provider = json!({
        "id": "gemini-web2api",
        "name": "Gemini 4 Ultra · 本机 Web2API",
        "appType": "codex",
        "settingsConfig": {
            "auth": { "OPENAI_API_KEY": "sk-gemini" },
            "config": format!(
                "model = \"gemini-4-neon\"\nmodel_provider = \"custom\"\n[model_providers.custom]\nname = \"custom\"\nbase_url = \"http://{addr}\"\nenv_key = \"OPENAI_API_KEY\"\nwire_api = \"responses\"\n"
            ),
            "modelCatalog": {
                "models": [
                    { "model": "gemini-4-neon" },
                    { "model": "gemini-4-carbon" }
                ]
            }
        }
    });

    let mut provider = Provider::configured_codex(
        gemini_provider.clone(),
        "gemini-web2api".to_owned(),
        Some("gemini-4-carbon".to_owned()),
        &dir,
        &dir,
    )
    .unwrap();
    provider.subagent = Some(Box::new(SubagentTarget {
        id: "gemini-sub".to_owned(),
        name: "Gemini Sub".to_owned(),
        model: "gemini-4-neon".to_owned(),
        provider: gemini_provider,
        env: Value::Null,
        codex_credential: None,
        claude_official_token: None,
    }));

    let (proxy, endpoint, token) = provider.start_proxy("sess-codex-remap").await.unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    // 1) Main /responses receives stale gpt-6.2-sol from Codex model_downshift pre_turn compaction.
    let resp1 = client
        .post(format!("{endpoint}/responses"))
        .header("authorization", format!("Bearer {token}"))
        .json(&json!({
            "model": "gpt-6.2-sol",
            "reasoning": { "effort": "high", "context": "all_turns" },
            "client_metadata": {
                "x-codex-turn-metadata": "{\"request_kind\":\"compaction\",\"compaction\":{\"trigger\":\"auto\",\"reason\":\"model_downshift\",\"phase\":\"pre_turn\"}}"
            },
            "input": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": "compact"}]}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp1.status(), StatusCode::OK);

    // 2) Subagent /sub/responses compaction also remaps leaked gpt-6.2-sol to subagent's model.
    let resp2 = client
        .post(format!("{endpoint}/sub/responses"))
        .header("authorization", format!("Bearer {token}"))
        .json(&json!({
            "model": "gpt-6.2-sol",
            "reasoning": { "effort": "medium", "context": "all_turns" },
            "client_metadata": {
                "x-codex-turn-metadata": "{\"request_kind\":\"compaction\",\"compaction\":{\"trigger\":\"auto\",\"reason\":\"model_downshift\",\"phase\":\"pre_turn\"}}"
            },
            "input": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": "sub"}]}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp2.status(), StatusCode::OK);

    // 3) Normal (non-compaction) request with a brand-new custom model NOT in modelCatalog passes through untouched.
    let resp3 = client
        .post(format!("{endpoint}/responses"))
        .header("authorization", format!("Bearer {token}"))
        .json(&json!({
            "model": "gemini-5-experimental-preview",
            "reasoning": { "effort": "high", "summary": "auto" },
            "input": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp3.status(), StatusCode::OK);

    // 4) If upstream still fails during pre_turn compaction, error body clearly surfaces the compaction stage.
    let resp4 = client
        .post(format!("{endpoint}/responses"))
        .header("authorization", format!("Bearer {token}"))
        .json(&json!({
            "model": "gpt-6.2-sol",
            "client_metadata": {
                "x-codex-turn-metadata": "{\"request_kind\":\"compaction\",\"compaction\":{\"trigger\":\"auto\",\"reason\":\"model_downshift\",\"phase\":\"pre_turn\"}}"
            },
            "input": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": "trigger-compact-error"}]}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp4.status(), StatusCode::BAD_REQUEST);
    let err4: Value = resp4.json().await.unwrap();
    let err4_msg = err4["error"]["message"].as_str().unwrap_or("");
    assert!(err4_msg.contains("Codex 预压缩阶段"));
    assert!(err4_msg.contains("pre_turn"));
    assert!(err4_msg.contains("model_downshift"));
    assert!(err4_msg.contains("模型: gemini-4-carbon，原请求: gpt-6.2-sol"));
    assert!(err4_msg.contains("upstream compaction rejected"));

    let seen = seen_bodies.lock().await.clone();
    assert_eq!(seen.len(), 4);
    assert_eq!(seen[0]["model"], "gemini-4-carbon");
    assert_eq!(seen[0]["reasoning"]["effort"], "high");
    assert!(seen[0]["reasoning"].get("context").is_none());

    assert_eq!(seen[1]["model"], "gemini-4-neon");
    assert_eq!(seen[1]["reasoning"]["effort"], "medium");
    assert!(seen[1]["reasoning"].get("context").is_none());

    assert_eq!(seen[2]["model"], "gemini-5-experimental-preview");
    assert_eq!(seen[2]["reasoning"]["summary"], "auto");

    assert_eq!(seen[3]["model"], "gemini-4-carbon");

    drop(proxy);
    srv.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn make_native_codex_official_preserves_model_effort_and_passthrough_flag() {
    let dir = std::env::temp_dir();
    let mut provider = Provider::make_native_codex_official(
        &dir,
        Some("gpt-5.4".to_string()),
        Some("high".to_string()),
    );
    provider.smart_route = Some(SmartRouteMeta {
        tier: Some("complex".to_string()),
        preferred_tier: None,
        routing: json!({ "source": "smart", "tier": "complex" }),
    });
    assert!(provider.is_native_codex_official());
    assert!(!provider.is_native_claude_official());
    assert_eq!(provider.protocol, "codex");
    assert_eq!(provider.id, "codex-official");
    assert_eq!(provider.name, "Codex Official");
    assert_eq!(provider.model.as_deref(), Some("gpt-5.4"));
    assert_eq!(provider.effort(), Some("high"));
    assert!(provider.cli_relay(3000).is_none());
    let (payload, _) = provider
        .auto_route_payload("selected", None)
        .expect("codex-official smart route should emit auto_route payload");
    assert_eq!(payload["protocol"], "openai_responses");
    assert_eq!(payload["providerId"], "codex-official");
    assert_eq!(payload["model"], "gpt-5.4");

    let mut claude_native = Provider::make_native_claude_official(
        &dir,
        "claude-official".to_string(),
        "Claude Official".to_string(),
        Some("claude-opus-5-5".to_string()),
        Some("high".to_string()),
    );
    claude_native.smart_route = Some(SmartRouteMeta {
        tier: Some("frontier".to_string()),
        preferred_tier: None,
        routing: json!({ "source": "smart", "tier": "frontier" }),
    });
    assert!(claude_native.is_native_claude_official());
    assert!(!claude_native.is_native_codex_official());
    assert_eq!(claude_native.protocol, "claude");
    let (claude_payload, _) = claude_native
        .auto_route_payload("selected", None)
        .expect("claude-official smart route should emit auto_route payload");
    assert_eq!(claude_payload["protocol"], "anthropic");
    assert_eq!(claude_payload["providerId"], "claude-official");
    assert_eq!(claude_payload["model"], "claude-opus-5-5");
    assert_eq!(claude_payload["effort"], "high");
}

#[test]
fn agy_per_account_quota_cache_steers_smart_routing_and_reuse_checks() {
    let dir = std::env::temp_dir().join(format!(
        "multicc-agy-per-account-quota-{}",
        random_id::random_uuid_v4().unwrap()
    ));
    let home = dir.join("home");
    let root = dir.join("data");
    std::fs::create_dir_all(&root).unwrap();
    let agy_root = multicc_core::agy_accounts::account_root(&home);
    std::fs::create_dir_all(agy_root.join("model-cache")).unwrap();
    std::fs::create_dir_all(agy_root.join("quota-cache")).unwrap();
    std::fs::write(agy_root.join("active.json"), r#"{"id":"008c8b7ced2cdeb9"}"#).unwrap();
    std::fs::write(
        agy_root.join("008c8b7ced2cdeb9.json"),
        serde_json::to_string(&json!({
            "id": "008c8b7ced2cdeb9",
            "kind": "remote",
            "label": "shared-a",
            "remote": { "transport": "ssh", "sshTarget": "a@example.com", "sshPort": 22 }
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        agy_root.join("119d9c8dfe3defa0.json"),
        serde_json::to_string(&json!({
            "id": "119d9c8dfe3defa0",
            "kind": "remote",
            "label": "shared-b",
            "remote": { "transport": "ssh", "sshTarget": "b@example.com", "sshPort": 22 }
        }))
        .unwrap(),
    )
    .unwrap();
    for acct in ["008c8b7ced2cdeb9", "119d9c8dfe3defa0"] {
        std::fs::write(
            agy_root.join(format!("model-cache/{acct}.json")),
            serde_json::to_string(&json!({
                "fetched": 1797235136,
                "models": {
                    "gemini-4-neon-high": "Gemini 4 Neon (High)",
                    "claude-opus-5-5-high": "Claude Opus 5.5 (High)"
                }
            }))
            .unwrap(),
        )
        .unwrap();
    }

    let now = auth_runtime::now_ms();
    // Active account A: Claude/GPT exhausted (0%), Gemini healthy (85%).
    std::fs::write(
        agy_root.join("quota-cache/008c8b7ced2cdeb9.json"),
        serde_json::to_string(&json!({
            "fetchedAt": now - 5_000.0,
            "status": "ok",
            "summary": {
                "groups": [
                    { "name": "Claude and GPT models", "buckets": [{ "window": "5h", "remaining_fraction": 0.0, "resetMs": now + 3_600_000.0 }] },
                    { "name": "Gemini Models", "buckets": [{ "window": "5h", "remaining_fraction": 0.85, "resetMs": now + 3_600_000.0 }] }
                ]
            }
        }))
        .unwrap(),
    )
    .unwrap();
    // Pinned account B: both buckets exhausted.
    std::fs::write(
        agy_root.join("quota-cache/119d9c8dfe3defa0.json"),
        serde_json::to_string(&json!({
            "fetchedAt": now - 5_000.0,
            "status": "ok",
            "summary": {
                "groups": [
                    { "name": "Claude and GPT models", "buckets": [{ "window": "5h", "remaining_fraction": 0.0, "resetMs": now + 3_600_000.0 }] },
                    { "name": "Gemini Models", "buckets": [{ "window": "5h", "remaining_fraction": 0.0, "resetMs": now + 3_600_000.0 }] }
                ]
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let selection = json!({
        "mode": "auto",
        "cliSwitch": "routing",
        "routing": { "provider": "smart", "tiering": "intelligence" },
        "candidates": [
            {"providerId": "agy-native:agy", "cli": "agy", "enabled": true, "autoModel": true, "priority": 1}
        ]
    });
    let active_record = json!({"id": "s1", "cli": "agy", "providerSelection": selection});
    let pinned_record = json!({
        "id": "s2",
        "cli": "agy",
        "cliAccounts": { "agy": "119d9c8dfe3defa0" },
        "providerSelection": selection
    });
    let logins = LocalLogins::read(&root).unwrap();

    // 1) Active account A: smart routing loads A's per-bucket quota and steers around exhausted Claude bucket to Gemini.
    let (_, cands) = build_smart_candidates_for_pool(
        &root,
        &home,
        &active_record,
        &selection,
        &logins,
        "agy",
        true,
        &[],
        &[],
    );
    assert_eq!(cands.len(), 1);
    assert!(
        cands[0]
            .limit_entry
            .as_ref()
            .and_then(|e| e.pointer("/summary/groups"))
            .is_some(),
        "AGY smart candidate must receive per-account summary.groups"
    );
    let decision = multicc_core::smart_routing::select_best(
        &multicc_core::smart_routing::SmartSelectRequest {
            home_cli: "agy".to_string(),
            now_ms: now,
            stale_after_ms: 5.0 * 60_000.0,
            task: multicc_core::smart_routing::TaskEvalInput {
                text: "分析复杂架构问题并给出迁移方案".to_string(),
                ..Default::default()
            },
            candidates: cands,
            attempted_provider_ids: vec![],
            sticky_cli: None,
            sticky_provider_id: None,
            sticky: true,
            prefer_max_quota: true,
            allow_auto_effort: true,
            allow_cross_cli: true,
            background_active: false,
            preference: multicc_core::smart_routing::SmartPreference::Balanced,
            sticky_hysteresis: multicc_core::smart_routing::DEFAULT_STICKY_HYSTERESIS,
            cross_cli_penalty: multicc_core::smart_routing::DEFAULT_CROSS_CLI_PENALTY,
        },
    );
    assert_eq!(
        decision.chosen.as_ref().and_then(|c| c.model.as_deref()),
        Some("gemini-4-neon-high"),
        "exhausted Claude bucket must leave Gemini bucket selectable"
    );

    // 2) Cache-lock reuse & exhaustion checks respect per-bucket model & per-session pinned account.
    let empty_db = Value::Null;
    assert!(
        is_candidate_unfit_for_reuse(
            &empty_db,
            &home,
            &active_record,
            "agy",
            "agy-native:agy",
            Some("claude-opus-5-5-high"),
            now,
        ),
        "cache-locked Claude model on AGY must be unfit for reuse when Claude bucket is 0%"
    );
    assert!(
        !is_candidate_unfit_for_reuse(
            &empty_db,
            &home,
            &active_record,
            "agy",
            "agy-native:agy",
            Some("gemini-4-neon-high"),
            now,
        ),
        "cache-locked Gemini model on AGY stays reusable when Gemini bucket is 85%"
    );
    assert!(
        !is_candidate_exhausted(
            &empty_db,
            &home,
            &active_record,
            "agy",
            "agy-native:agy",
            None,
            now,
        ),
        "unpinned autoModel AGY line is not exhausted while Gemini bucket still has quota"
    );
    assert!(
        is_candidate_exhausted(
            &empty_db,
            &home,
            &pinned_record,
            "agy",
            "agy-native:agy",
            None,
            now,
        ),
        "session pinned to exhausted AGY account B must be marked exhausted"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn claude_pool_sticky_survives_allow_cross_trust_flag_change() {
    let legacy_sel = json!({
        "version": 1,
        "mode": "auto",
        "protocol": "anthropic",
        "candidates": [{"providerId": "p1", "enabled": true}],
        "maxAttempts": 2,
        "sticky": true,
        "preferMaxQuota": true,
        "allowCrossTrust": false
    });
    let current_sel = json!({
        "version": 1,
        "mode": "auto",
        "protocol": "anthropic",
        "candidates": [{"providerId": "p1", "enabled": true}],
        "maxAttempts": 2,
        "sticky": true,
        "preferMaxQuota": true,
        "allowCrossTrust": true
    });
    let record = json!({
        "providerSelection": current_sel,
        "autoProviderLastRoute": {
            "providerId": "p1",
            "selectionKey": multicc_core::auto_provider_selection_key::key_of(&legacy_sel)
        }
    });
    assert_eq!(claude_pool_sticky(&record, &current_sel), Some("p1"));
}

/// The lanes that used to be a nameless "(默认)" row in the candidate table now
/// carry the model ids their launchers take, and their billing where known.
#[test]
fn other_lanes_offer_real_models_billing_and_stored_quota() {
    use multicc_core::smart_routing::{
        build_aux_candidate_specs, build_aux_eval_prompt, LinePolicy,
    };

    let root = std::env::temp_dir().join(format!(
        "multicc-other-lanes-{}",
        multicc_core::random_id::random_uuid_v4().unwrap()
    ));
    let home = root.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let write = |rel: &str, body: &str| {
        let file = home.join(rel);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, body).unwrap();
    };
    write(
        ".multicc/catalogs/builtin-go.json",
        r#"{"chat_completions":["kimi-k3","glm-5.3"],"messages":[],"responses":[]}"#,
    );
    write(
        ".multicc/catalogs/builtin-zen.json",
        r#"{"chat_completions":["big-pickle"],"messages":[],"responses":[]}"#,
    );
    write(
        ".commandcode/cache/model-catalog/v1/catalog.json",
        r#"{"body":{"data":[
            {"id":"claude-opus-5-6","minimumPlan":"individual-provider"},
            {"id":"zai-org/GLM-5.3","minimumPlan":"individual-go"},
            {"id":"deepseek/deepseek-v4.1-flash","minimumPlan":"individual-go"},
            {"id":"tencent/hy3-paid","minimumPlan":"individual-go"}
        ]}}"#,
    );
    multicc_core::lane_models::save_listing(
        &root,
        "codebuddy",
        &[
            json!("hy4.1-flash"),
            json!("hy4.1-flash-paid"),
            json!("minimax-m4"),
        ],
        auth_runtime::now_ms() as f64,
    );

    // The DeepSeek key's balance, recorded the way provider balance refresh records it.
    let balance_dto = json!({
        "kind": "balance", "provider": "deepseek", "available": true,
        "total": 12.21, "currency": "CNY", "fetchedAt": auth_runtime::now_ms()
    });
    let args_in = json!({ "now": auth_runtime::now_ms(), "dto": balance_dto });
    let stage =
        multicc_core::limit_cache_recorder::request("dtoPrepare", &js::from_serde(&args_in));
    let mut args = args_in;
    args["stage"] = js::to_serde(&stage);
    let db = root.join("provider-limit-cache.db");
    let mut store =
        multicc_core::provider_limit_store::Store::open(&db, None, auth_runtime::now_ms() as f64)
            .map(|(s, _)| s)
            .unwrap();
    store
        .record_derived(
            "claude",
            "deepseek-key",
            "dtoFinish",
            &js::from_serde(&args),
            auth_runtime::now_ms() as f64,
        )
        .unwrap();
    drop(store);
    std::fs::write(
        root.join("providers.json"),
        json!([{
            "id": "deepseek-key", "appType": "claude", "apiFormat": "anthropic",
            "name": "DeepSeek Flash",
            "settingsConfig": { "env": {
                "ANTHROPIC_BASE_URL": "https://api.deepseek.com",
                "ANTHROPIC_AUTH_TOKEN": "sk-test",
                "ANTHROPIC_MODEL": "deepseek-flash"
            } }
        }])
        .to_string(),
    )
    .unwrap();

    let selection = json!({
        "mode": "auto", "cliSwitch": "routing",
        "routing": { "provider": "smart", "tiering": "intelligence" },
        "candidates": [
            {"providerId": "opencode-native:opencode-go", "cli": "opencode", "autoModel": true, "enabled": true, "priority": 1},
            {"providerId": "opencode-native:opencode", "cli": "opencode", "autoModel": true, "enabled": true, "priority": 2},
            {"providerId": "commandcode-native:commandcode", "cli": "commandcode", "autoModel": true, "enabled": true, "priority": 3},
            {"providerId": "codebuddy-native:codebuddy", "cli": "codebuddy", "autoModel": true, "enabled": true, "priority": 4},
            {"providerId": "dsh-native:dsh", "cli": "dsh", "autoModel": true, "enabled": true, "priority": 5},
            {"providerId": "pi-native:pi", "cli": "pi", "autoModel": true, "enabled": true, "priority": 6},
            {"providerId": "deepseek-key", "cli": "claude", "model": "deepseek-flash", "autoModel": true, "enabled": true, "priority": 7}
        ]
    });
    let record = json!({"id": "s-models", "cli": "claude", "providerSelection": selection});
    let logins = LocalLogins::read(&root).unwrap();
    let (_, cands) = build_smart_candidates_for_pool(
        &root,
        &home,
        &record,
        &selection,
        &logins,
        "claude",
        true,
        &[],
        &[],
    );
    let models_of = |pid: &str| -> Vec<String> {
        cands
            .iter()
            .find(|c| c.provider_id == pid)
            .unwrap_or_else(|| panic!("{pid} in pool"))
            .model_options
            .clone()
    };
    assert_eq!(
        models_of("opencode-native:opencode-go"),
        ["opencode-go/kimi-k3", "opencode-go/glm-5.3"]
    );
    assert_eq!(
        models_of("opencode-native:opencode"),
        ["opencode/big-pickle"]
    );
    assert_eq!(
        models_of("commandcode-native:commandcode"),
        ["zai-org/GLM-5.3", "deepseek/deepseek-v4.1-flash"]
    );
    assert_eq!(
        models_of("codebuddy-native:codebuddy"),
        ["hy4.1-flash", "minimax-m4"]
    );
    assert_eq!(
        models_of("dsh-native:dsh"),
        ["deepseek-v4-flash", "deepseek-v4-pro"]
    );
    assert!(models_of("pi-native:pi").is_empty());

    let specs = build_aux_candidate_specs(
        &cands,
        &LinePolicy {
            home_cli: "claude".to_string(),
            allow_cross_cli: true,
            background_active: false,
            attempted_provider_ids: Vec::new(),
        },
        auth_runtime::now_ms() as f64,
        5.0 * 60_000.0,
        true,
    );
    let (_, user) = build_aux_eval_prompt(&multicc_core::smart_routing::TaskEvalInput {
        text: "写一个函数".to_string(),
        candidate_catalog: specs,
        ..Default::default()
    });
    let line_for = |pid_name: &str| -> String {
        user.lines()
            .find(|line| line.contains(&format!("name={pid_name} ")))
            .unwrap_or_else(|| panic!("line for {pid_name} in:\n{user}"))
            .to_string()
    };
    assert!(line_for("OpenCode Go").contains("计费=套餐"), "{user}");
    assert!(
        line_for("OpenCode Go").contains("opencode-go/kimi-k3(分"),
        "{user}"
    );
    assert!(!line_for("OpenCode Go").contains("(默认)"), "{user}");
    assert!(line_for("OpenCode Zen").contains("计费=按量"), "{user}");
    assert!(
        line_for("OpenCode Zen").contains("opencode/big-pickle(分"),
        "{user}"
    );
    assert!(line_for("Command Code").contains("计费=套餐"), "{user}");
    assert!(
        line_for("Command Code").contains("zai-org/GLM-5.3(分"),
        "{user}"
    );
    assert!(
        !line_for("Command Code").contains("claude-opus-5-6"),
        "{user}"
    );
    assert!(line_for("WorkBuddy").contains("计费=套餐"), "{user}");
    assert!(line_for("WorkBuddy").contains("hy4.1-flash(分"), "{user}");
    assert!(
        !line_for("WorkBuddy").contains("hy4.1-flash-paid"),
        "{user}"
    );
    assert!(line_for("Pi").contains("计费=未知"), "{user}");

    // The DeepSeek key is pay-as-you-go and its balance is readable, not unknown.
    let deepseek_line = line_for("DeepSeek Flash");
    assert!(
        deepseek_line.contains("计费=按量") && deepseek_line.contains("余额"),
        "{deepseek_line}"
    );
    assert!(!deepseek_line.contains("余量未知"), "{deepseek_line}");

    let _ = std::fs::remove_dir_all(&root);
}
