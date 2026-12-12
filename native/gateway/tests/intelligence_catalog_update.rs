//! 验证模型智能水平表的真实 HTTP 下载、主备源回退、revision 单调防降级、非法体拦截与本地覆盖隔离。
use axum::{http::StatusCode, routing::get, Router};
use multicc_core::intelligence_catalog::{self, LocalOverrides, ModelProfile};
use multicc_gateway::{
    intelligence_catalog_update::{refresh_any, refresh_from},
    outbound::Outbound,
};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs,
    sync::{Arc, Mutex},
};
use tokio::net::TcpListener;
use url::Url;

#[tokio::test]
async fn downloads_newer_catalog_falls_back_to_secondary_and_preserves_overrides() {
    let root = std::env::temp_dir().join(format!(
        "multicc-intelligence-update-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    let file = root.join("cache/model-intelligence.json");
    let overrides_file = root.join("cache/model-intelligence-overrides.json");
    let bundled = intelligence_catalog::snapshot();
    let revision = bundled.revision;

    // 写入本地用户覆盖，确认远端刷新不会破坏它
    let mut override_models = BTreeMap::new();
    override_models.insert(
        "user-custom-v1".to_string(),
        ModelProfile {
            family: "custom".to_string(),
            tier_group: String::new(),
            base_score: 96.0,
            domains: BTreeMap::new(),
            effort_delta: BTreeMap::new(),
            effort_cost_multiplier: BTreeMap::new(),
            context_window: Some(128_000),
            capabilities: vec!["tools".to_string()],
            relative_cost: Some(1.0),
        },
    );
    intelligence_catalog::save_overrides(
        &overrides_file,
        LocalOverrides {
            version: 1,
            models: override_models,
        },
    )
    .unwrap();

    let mut data = serde_json::to_value(&*bundled).unwrap();
    data["revision"] = json!(revision + 1);
    data["models"]["future-frontier-x"] = json!({
        "family": "future",
        "baseScore": 98.0,
        "domains": { "coding": 99.0 },
        "effortDelta": {},
        "effortCostMultiplier": {},
        "contextWindow": 1000000,
        "capabilities": ["tools", "vision"],
        "relativeCost": 4.0
    });

    let primary_body = Arc::new(Mutex::new((StatusCode::SERVICE_UNAVAILABLE, String::new())));
    let secondary_body = Arc::new(Mutex::new((StatusCode::OK, data.to_string())));

    let p_ref = primary_body.clone();
    let s_ref = secondary_body.clone();
    let router = Router::new()
        .route(
            "/primary.json",
            get(move || {
                let p_ref = p_ref.clone();
                async move { p_ref.lock().unwrap().clone() }
            }),
        )
        .route(
            "/secondary.json",
            get(move || {
                let s_ref = s_ref.clone();
                async move { s_ref.lock().unwrap().clone() }
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let primary_url = Url::parse(&format!("http://{addr}/primary.json")).unwrap();
    let secondary_url = Url::parse(&format!("http://{addr}/secondary.json")).unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let client = Outbound::from_process();
    // 主源 503 时应自动回退到备源并成功安装新 revision
    let (updated, used) = refresh_any(
        &client,
        file.clone(),
        &[primary_url.clone(), secondary_url.clone()],
    )
    .await
    .unwrap();
    assert!(updated);
    assert_eq!(used, secondary_url.to_string());
    assert_eq!(intelligence_catalog::snapshot().revision, revision + 1);
    assert_eq!(
        intelligence_catalog::resolve_model("future-frontier-x").match_kind,
        "exact"
    );
    // 用户本地覆盖依然生效
    assert_eq!(
        intelligence_catalog::resolve_model("user-custom-v1").match_kind,
        "override"
    );

    let persisted = fs::read(&file).unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&persisted).unwrap(), data);

    // 非法体（越界分数、未来 schema、损坏 JSON、超大负载）必须被拒绝且不破坏已有缓存
    let mut bad_score = data.clone();
    bad_score["revision"] = json!(revision + 2);
    bad_score["models"]["future-frontier-x"]["baseScore"] = json!(150.0);
    let mut future_schema = data.clone();
    future_schema["schemaVersion"] = json!(bundled.schema_version + 1);
    for bad in [
        bad_score.to_string(),
        future_schema.to_string(),
        "{broken".into(),
        " ".repeat(intelligence_catalog::MAX_BYTES + 1),
    ] {
        *primary_body.lock().unwrap() = (StatusCode::OK, bad);
        assert!(refresh_from(&client, file.clone(), primary_url.clone())
            .await
            .is_err());
        assert_eq!(fs::read(&file).unwrap(), persisted);
    }

    // 较旧 revision 不会覆盖较新版本
    *primary_body.lock().unwrap() = (StatusCode::OK, serde_json::to_string(&*bundled).unwrap());
    let updated_old = refresh_from(&client, file.clone(), primary_url.clone())
        .await
        .unwrap();
    assert!(!updated_old);
    assert_eq!(intelligence_catalog::snapshot().revision, revision + 1);

    server.abort();
    let _ = server.await;
    intelligence_catalog::save_overrides(&overrides_file, LocalOverrides::default()).unwrap();
    let _ = fs::remove_dir_all(root);
}
