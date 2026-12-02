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
