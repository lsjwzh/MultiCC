//! 验证多语言任务评估规则表的真实 HTTP 下载、主备源回退、热加载实时影响评估、
//! revision 单调防降级与非法规则体拦截。
use axum::{http::StatusCode, routing::get, Router};
use multicc_core::{
    smart_routing::{self, TaskEvalInput, TaskTier},
    task_eval_rules,
};
use multicc_gateway::{
    outbound::Outbound,
    task_eval_rules_update::{refresh_any, refresh_from},
};
use serde_json::{json, Value};
use std::{
    fs,
    sync::{Arc, Mutex},
};
use tokio::net::TcpListener;
use url::Url;

#[tokio::test]
async fn downloads_newer_rules_falls_back_to_secondary_and_hot_reloads_evaluator() {
    let root = std::env::temp_dir().join(format!(
        "multicc-task-eval-rules-update-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    let file = root.join("cache/task-eval-rules.json");
    let bundled = task_eval_rules::snapshot();
    let revision = bundled.revision;

    // 构造一个尚未被默认词典识别为 frontier 的自定义术语，升级规则后应立刻升级为 Frontier
    let probe_prompt = "请帮我评估 quantumhypermeshx 方案";
    let before = smart_routing::evaluate_task(&TaskEvalInput {
        text: probe_prompt.to_string(),
        ..Default::default()
    });
    assert_eq!(before.rules_revision, revision);
    assert_ne!(before.tier, TaskTier::Frontier);

    let mut data = serde_json::to_value(&*bundled).unwrap();
    data["revision"] = json!(revision + 1);
    data["languages"]["zh"]["frontierSignals"]
        .as_array_mut()
        .unwrap()
        .push(json!("quantumhypermeshx"));
    data["languages"]["zh"]["architecture"]
        .as_array_mut()
        .unwrap()
        .push(json!("quantumhypermeshx"));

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
    // 主源 503 时自动回退备源并安装新版本
    let (updated, used) = refresh_any(
        &client,
        file.clone(),
        &[primary_url.clone(), secondary_url.clone()],
    )
    .await
    .unwrap();
    assert!(updated);
    assert_eq!(used, secondary_url.to_string());
    assert_eq!(task_eval_rules::snapshot().revision, revision + 1);

    // 评估器立刻生效新规则，无需重启
    let after = smart_routing::evaluate_task(&TaskEvalInput {
        text: probe_prompt.to_string(),
        ..Default::default()
    });
    assert_eq!(after.rules_revision, revision + 1);
    assert_eq!(after.tier, TaskTier::Frontier);
    assert_eq!(after.domain, "architecture");
    assert!(after.detected_languages.iter().any(|l| l == "zh"));

    let persisted = fs::read(&file).unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&persisted).unwrap(), data);

    // 非法体（逆序阈值、未来 schema、损坏 JSON、超大负载）必须被拒绝且不破坏已有缓存
    let mut bad_thresholds = data.clone();
    bad_thresholds["revision"] = json!(revision + 2);
    bad_thresholds["scoring"]["tierThresholds"]["complex"] = json!(90.0);
    bad_thresholds["scoring"]["tierThresholds"]["frontier"] = json!(50.0);
    let mut future_schema = data.clone();
    future_schema["schemaVersion"] = json!(bundled.schema_version + 1);
    for bad in [
        bad_thresholds.to_string(),
        future_schema.to_string(),
        "{broken".into(),
        " ".repeat(task_eval_rules::MAX_BYTES + 1),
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
    assert_eq!(task_eval_rules::snapshot().revision, revision + 1);

    server.abort();
    let _ = server.await;
    let _ = fs::remove_dir_all(root);
}
