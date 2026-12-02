//! 验证全局自动 Provider 的持久化（保留既有 claude/codex 默认键）、配置归一化与实时试算接口。
use multicc_gateway::app::global_auto_provider;
use serde_json::{json, Value};
use std::fs;

#[test]
fn persists_global_auto_preserving_legacy_defaults_and_previews_smart_choice() {
    let root = std::env::temp_dir().join(format!(
        "multicc-global-auto-test-{}",
        std::process::id()
    ));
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
