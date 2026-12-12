//! 验证全局自动 Provider 的持久化（保留既有 claude/codex 默认键）、配置归一化与实时试算接口。
use multicc_gateway::app::global_auto_provider;
use serde_json::{json, Value};
use std::fs;

#[test]
fn persists_global_auto_preserving_legacy_defaults_and_previews_smart_choice() {
    let root =
        std::env::temp_dir().join(format!("multicc-global-auto-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();

    // 预置旧版 provider-defaults.json 与两条测试线路（轻/强模型）
    fs::write(
        root.join("provider-defaults.json"),
        serde_json::to_string_pretty(&json!({
            "claude": "p-opus",
            "codex": "codex-official"
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        root.join("providers.json"),
        serde_json::to_string_pretty(&json!([
            {
                "id": "p-haiku",
                "name": "轻量线路",
                "appType": "claude",
                "isOfficial": true,
                "model": "claude-haiku-4-5"
            },
            {
                "id": "p-opus",
                "name": "主力旗舰",
                "appType": "claude",
                "isOfficial": true,
                "model": "claude-opus-4-6"
            }
        ]))
        .unwrap(),
    )
    .unwrap();

    let (status, saved) = global_auto_provider::put(
        &root,
        &json!({
            "config": {
                "enabled": true,
                "strategy": "smart",
                "scope": "all_available",
                "allowCrossCli": true,
                "allowCrossTrust": false,
                "smart": { "preference": "balanced", "allowAutoEffort": true }
            }
        }),
    );
    assert_eq!(status, 200, "{saved}");
    assert_eq!(saved["config"]["enabled"], true);
    assert_eq!(saved["effectiveCandidates"], 2);

    // 确认旧的 claude / codex 默认值没有丢失
    let persisted: Value =
        serde_json::from_slice(&fs::read(root.join("provider-defaults.json")).unwrap()).unwrap();
    assert_eq!(persisted["claude"], "p-opus");
    assert_eq!(persisted["codex"], "codex-official");
    assert_eq!(persisted["globalAuto"]["strategy"], "smart");

    // 简单任务试算 → 选轻量线路
    let (st1, simple) = global_auto_provider::preview(
        &root,
        &json!({ "text": "帮我翻译一下 Good morning", "cli": "claude" }),
    );
    assert_eq!(st1, 200);
    assert_eq!(simple["chosen"]["providerId"], "p-haiku");

    // 高难架构任务试算 → 选旗舰模型并自动分配合适强度
    let (st2, complex) = global_auto_provider::preview(
        &root,
        &json!({
            "text": "请从零设计分布式锁与状态机重构方案，排查并发死锁和全部边界 case",
            "cli": "claude"
        }),
    );
    assert_eq!(st2, 200);
    assert_eq!(complex["chosen"]["providerId"], "p-opus");
    assert!(complex["chosen"]["effort"].is_string());
    assert!(complex["reasonSummary"]
        .as_str()
        .unwrap_or("")
        .contains("主力旗舰"));

    // 非法策略必须被拒绝（400）
    let (bad_st, _) = global_auto_provider::put(
        &root,
        &json!({ "config": { "enabled": true, "strategy": "unknown" } }),
    );
    assert_eq!(bad_st, 400);

    let _ = fs::remove_dir_all(&root);
}

/// One 「全局智能」 for every caller: rules saved through this API land on the
/// official run-config preset, and whatever that preset carries is what the
/// turn-time policy resolves with.
#[test]
fn global_smart_rules_are_stored_on_the_official_preset_and_read_back_from_it() {
    let root =
        std::env::temp_dir().join(format!("multicc-global-smart-one-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    fs::write(
        root.join("providers.json"),
        serde_json::to_string_pretty(&json!([
            { "id": "off", "name": "官方", "appType": "claude", "isOfficial": true },
            { "id": "relay-a", "name": "中转 A", "appType": "claude", "isOfficial": false },
            { "id": "relay-b", "name": "中转 B", "appType": "claude", "isOfficial": false }
        ]))
        .unwrap(),
    )
    .unwrap();

    let (status, saved) = global_auto_provider::put(
        &root,
        &json!({ "config": {
            "enabled": true, "strategy": "smart", "scope": "all_available",
            "excludedProviders": ["relay-a"],
            "smart": { "customRules": "优先用完中转站的额度" }
        }}),
    );
    assert_eq!(status, 200, "{saved}");
    assert_eq!(
        saved["config"]["smart"]["customRules"],
        "优先用完中转站的额度"
    );

    // Stored on the official preset, not as a second copy under globalAuto.
    let store: Value =
        serde_json::to_value(multicc_gateway::app::run_config_presets::load_official_preset(&root))
            .unwrap();
    assert_eq!(store["id"], "official:global-smart");
    assert_eq!(store["customRules"], "优先用完中转站的额度");
    assert_eq!(store["excludedProviders"], json!(["relay-a"]));
    let on_disk: Value =
        serde_json::from_slice(&fs::read(root.join("provider-defaults.json")).unwrap()).unwrap();
    assert!(
        on_disk["globalAuto"].get("excludedProviders").is_none(),
        "{on_disk}"
    );
    assert!(on_disk["globalAuto"]["smart"].get("customRules").is_none());
    // ...and every reader resolves the policy with them folded back in.
    let config = global_auto_provider::load_config(&root).unwrap();
    assert_eq!(config.smart.custom_rules, "优先用完中转站的额度");
    assert_eq!(config.excluded_providers, vec!["relay-a".to_string()]);
    assert!(config.allow_cross_trust);

    // A rule saved from the run-config dialog is honoured here too.
    multicc_gateway::app::run_config_presets::store_official_override(
        &root,
        &json!({ "customRules": "界面里写的规则", "excludedProviders": [] }),
    )
    .unwrap();
    let config = global_auto_provider::load_config(&root).unwrap();
    assert_eq!(config.smart.custom_rules, "界面里写的规则");
    assert!(config.excluded_providers.is_empty());
    // An over-long rule is refused up front and never displaces a stored one.
    let (status, _) = global_auto_provider::put(
        &root,
        &json!({ "config": { "enabled": true, "smart": { "customRules": "字".repeat(1001) } } }),
    );
    assert_eq!(status, 400);
    assert_eq!(
        global_auto_provider::load_config(&root)
            .unwrap()
            .smart
            .custom_rules,
        "界面里写的规则"
    );

    // Lines are lines: official and relay providers share the pool.
    let (status, preview) = global_auto_provider::get(&root);
    assert_eq!(status, 200);
    assert_eq!(preview["effectiveCandidates"], 3);

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn aux_semantic_evaluator_leads_by_default_and_falls_back_to_local_rules() {
    use axum::{http::StatusCode, routing::post, Router};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    };
    use tokio::net::TcpListener;

    let root = std::env::temp_dir().join(format!(
        "multicc-global-auto-aux-test-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();

    let hits = Arc::new(AtomicUsize::new(0));
    let reply_state = Arc::new(Mutex::new((
        StatusCode::OK,
        json!({
            "content": [{
                "type": "text",
                "text": r#"{"tier":"frontier","domain":"architecture","complexity":93,"confidence":0.95,"effortHint":"high","escalatedByRetry":false,"reason":"涉及底层共识算法改造"}"#
            }]
        })
        .to_string(),
    )));
    let hits_ref = hits.clone();
    let reply_ref = reply_state.clone();
    let router = Router::new().route(
        "/v1/messages",
        post(move || {
            hits_ref.fetch_add(1, Ordering::SeqCst);
            let reply_ref = reply_ref.clone();
            async move { reply_ref.lock().unwrap().clone() }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://{addr}");
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    fs::write(
        root.join("providers.json"),
        serde_json::to_string_pretty(&json!([
            {
                "id": "p-haiku",
                "name": "轻量线路",
                "appType": "claude",
                "isOfficial": true,
                "model": "claude-haiku-4-5"
            },
            {
                "id": "p-opus",
                "name": "主力旗舰",
                "appType": "claude",
                "isOfficial": true,
                "model": "claude-opus-4-6"
            },
            {
                "id": "p-aux-mock",
                "name": "Mock Aux",
                "appType": "claude",
                "isOfficial": false,
                "model": "claude-haiku-4-5",
                "settingsConfig": {
                    "env": {
                        "ANTHROPIC_BASE_URL": base_url,
                        "ANTHROPIC_API_KEY": "sk-test-aux",
                        "ANTHROPIC_MODEL": "claude-haiku-4-5"
                    }
                }
            }
        ]))
        .unwrap(),
    )
    .unwrap();

    // 1. 未配置 aux-config.json 时，默认 evaluator=aux 应零报错无缝回退本地规则
    let (st_unconf, unconf) = global_auto_provider::preview_async(
        &root,
        &root,
        &json!({
            "text": "帮我翻译一下 Good morning",
            "cli": "claude"
        }),
    )
    .await;
    assert_eq!(st_unconf, 200);
    assert_eq!(unconf["demand"]["source"], "local_fallback");
    assert_eq!(unconf["demand"]["fallbackReason"], "aux_unconfigured");
    assert_eq!(unconf["chosen"]["providerId"], "p-haiku");
    assert_eq!(unconf["auxStatus"]["configured"], false);

    // 2. 配置 Aux 后，表面无关键词的自然语言也能由 Aux 语义判定为 frontier 并选出主力旗舰
    fs::write(
        root.join("aux-config.json"),
        serde_json::to_string_pretty(&json!({
            "protocol": "anthropic",
            "providerId": "p-aux-mock",
            "model": "claude-haiku-4-5"
        }))
        .unwrap(),
    )
    .unwrap();

    let (st_aux, aux_res) = global_auto_provider::preview_async(
        &root,
        &root,
        &json!({
            "text": "把我们核心结算那块的底层一致性再梳理一遍，别留隐患",
            "cli": "claude"
        }),
    )
    .await;
    assert_eq!(st_aux, 200);
    assert_eq!(aux_res["auxStatus"]["configured"], true);
    assert_eq!(aux_res["demand"]["source"], "aux");
    assert_eq!(aux_res["demand"]["tier"], "frontier");
    assert_eq!(aux_res["demand"]["reason"], "涉及底层共识算法改造");
    assert_eq!(aux_res["chosen"]["providerId"], "p-opus");
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // 相同文本命中进程缓存，不再重复请求 Aux
    let (st_cached, cached_res) = global_auto_provider::preview_async(
        &root,
        &root,
        &json!({
            "text": "把我们核心结算那块的底层一致性再梳理一遍，别留隐患",
            "cli": "claude"
        }),
    )
    .await;
    assert_eq!(st_cached, 200);
    assert_eq!(cached_res["demand"]["source"], "aux");
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // 3. Aux 上游 500 失败时，无缝回退到本地规则兜底
    *reply_state.lock().unwrap() = (
        StatusCode::INTERNAL_SERVER_ERROR,
        "upstream boom".to_string(),
    );
    let (st_err, err_res) = global_auto_provider::preview_async(
        &root,
        &root,
        &json!({
            "text": "从零设计高并发分布式事务并排查死锁",
            "cli": "claude"
        }),
    )
    .await;
    assert_eq!(st_err, 200);
    assert_eq!(err_res["demand"]["source"], "local_fallback");
    assert_eq!(err_res["demand"]["fallbackReason"], "aux_request_failed");
    assert_eq!(err_res["chosen"]["providerId"], "p-opus");
    assert_eq!(hits.load(Ordering::SeqCst), 2);

    // 4. 显式选择 local 评估器时直接走本地，不触发 Aux HTTP 调用
    let (st_local, local_res) = global_auto_provider::preview_async(
        &root,
        &root,
        &json!({
            "text": "请把下面这句话翻成英文：早上好",
            "cli": "claude",
            "evaluator": "local"
        }),
    )
    .await;
    assert_eq!(st_local, 200);
    assert_eq!(local_res["demand"]["source"], "local");
    assert_eq!(hits.load(Ordering::SeqCst), 2);

    server.abort();
    let _ = server.await;
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn route_fault_feeds_next_aux_context_and_recovers_on_quota_refresh() {
    use axum::{http::StatusCode, routing::post, Router};
    use multicc_core::{auth_runtime, route_health};
    use std::sync::{Arc, Mutex};
    use tokio::net::TcpListener;

    let root = std::env::temp_dir().join(format!(
        "multicc-global-auto-health-test-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();

    let captured_prompts = Arc::new(Mutex::new(Vec::<String>::new()));
    let cap_ref = captured_prompts.clone();
    let router = Router::new().route(
        "/v1/messages",
        post(move |body: String| {
            cap_ref.lock().unwrap().push(body);
            async move {
                (
                    StatusCode::OK,
                    json!({
                        "content": [{
                            "type": "text",
                            "text": r#"{"tier":"standard","domain":"coding","complexity":55,"confidence":0.9,"effortHint":null,"escalatedByRetry":false,"reason":"常规编码任务"}"#
                        }]
                    })
                    .to_string(),
                )
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://{addr}");
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    fs::write(
        root.join("providers.json"),
        serde_json::to_string_pretty(&json!([
            {
                "id": "zhipu-main",
                "name": "智谱主力",
                "appType": "claude",
                "isOfficial": true,
                "model": "claude-sonnet-4-6"
            },
            {
                "id": "backup-sonnet",
                "name": "备用主力",
                "appType": "claude",
                "isOfficial": true,
                "model": "claude-sonnet-4-6"
            },
            {
                "id": "p-aux-health",
                "name": "Mock Aux",
                "appType": "claude",
                "isOfficial": false,
                "model": "claude-haiku-4-5",
                "settingsConfig": {
                    "env": {
                        "ANTHROPIC_BASE_URL": base_url,
                        "ANTHROPIC_API_KEY": "sk-test-aux",
                        "ANTHROPIC_MODEL": "claude-haiku-4-5"
                    }
                }
            }
        ]))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        root.join("aux-config.json"),
        serde_json::to_string_pretty(&json!({
            "protocol": "anthropic",
            "providerId": "p-aux-health",
            "model": "claude-haiku-4-5"
        }))
        .unwrap(),
    )
    .unwrap();

    // 1. 记录智谱主力发生 409 负载冲突
    let now = auth_runtime::now_ms();
    let analysis = route_health::record_failure(
        Some(&root),
        &route_health::FaultReport {
            cli: "claude".to_string(),
            provider_id: "zhipu-main".to_string(),
            provider_name: Some("智谱主力".to_string()),
            model: Some("claude-sonnet-4-6".to_string()),
            http_status: Some(409),
            message: Some("HTTP 409 Conflict: high concurrency".to_string()),
            ..Default::default()
        },
        now,
    );
    assert_eq!(analysis.kind, route_health::FaultKind::LoadConflict);

    // 2. 下一次智能判定：应自动避让智谱主力选备用主力，且发往 Aux 的上下文中包含智谱 409 异常说明以及可用模型/effort 表
    let (st1, res1) = global_auto_provider::preview_async(
        &root,
        &root,
        &json!({
            "text": "帮我重构一个配置解析器函数",
            "cli": "claude"
        }),
    )
    .await;
    assert_eq!(st1, 200);
    assert_eq!(res1["chosen"]["providerId"], "backup-sonnet");
    assert_eq!(res1["routeHealth"]["activeCount"], 1);
    let prompts_after_fault = captured_prompts.lock().unwrap().clone();
    assert_eq!(prompts_after_fault.len(), 1);
    assert!(
        prompts_after_fault[0].contains("智谱主力")
            && prompts_after_fault[0].contains("负载/并发冲突")
            && prompts_after_fault[0].contains("可用线路与模型/强度表")
            && prompts_after_fault[0].contains("efforts:["),
        "Aux prompt 必须包含线路异常上下文与模型/effort表: {}",
        prompts_after_fault[0]
    );

    // 3. 模拟刷新额度/余额成功（fetchedAt 晚于故障时间）→ 同步解冻智谱主力，且下一次 Aux 不命中旧缓存、携带恢复上下文
    let synced = route_health::sync_limit_entry(
        Some(&root),
        "claude",
        "zhipu-main",
        &json!({
            "status": "ok",
            "fetchedAt": now + 60_000.0,
            "summary": { "balance": 100.0 }
        }),
        now + 60_000.0,
    );
    assert!(synced);

    let (st2, res2) = global_auto_provider::preview_async(
        &root,
        &root,
        &json!({
            "text": "帮我重构一个配置解析器函数",
            "cli": "claude"
        }),
    )
    .await;
    assert_eq!(st2, 200);
    assert_eq!(res2["routeHealth"]["activeCount"], 0);
    assert_eq!(res2["chosen"]["providerId"], "zhipu-main");
    // 因健康上下文改变，Aux 缓存指纹失效，重新触发了新的 Aux 判定
    assert_eq!(captured_prompts.lock().unwrap().len(), 2);

    server.abort();
    let _ = server.await;
    route_health::clear(Some(&root), None, None);
    let _ = fs::remove_dir_all(&root);
}
