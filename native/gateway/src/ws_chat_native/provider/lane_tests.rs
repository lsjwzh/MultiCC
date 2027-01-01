//! Pool tests for the data each line carries: model lists, billing, money,
//! and the per-account agy lines. Kept out of `tests.rs`, which is at the
//! source line budget.
use super::*;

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

/// The cache lock keeps an agy account's own line through the lane's row, and
/// keeps other lines to their own ids.
#[test]
fn selection_enables_the_locked_line() {
    let selection = json!({
        "candidates": [
            {"providerId": "agy-native:agy", "cli": "agy", "enabled": true},
            {"providerId": "claude-1", "cli": "claude", "enabled": true},
            {"providerId": "claude-2", "cli": "claude", "enabled": false}
        ]
    });
    assert!(selection_enables_line(
        &selection,
        "agy-native:agy:008c8b7ced2cdeb9",
        "agy"
    ));
    assert!(selection_enables_line(&selection, "agy-native:agy", "agy"));
    assert!(selection_enables_line(&selection, "claude-1", "claude"));
    assert!(!selection_enables_line(&selection, "claude-2", "claude"));
    assert!(!selection_enables_line(&selection, "claude-9", "claude"));
    // A lane row that is off enables none of its accounts.
    let off =
        json!({"candidates": [{"providerId": "agy-native:agy", "cli": "agy", "enabled": false}]});
    assert!(!selection_enables_line(
        &off,
        "agy-native:agy:008c8b7ced2cdeb9",
        "agy"
    ));
}
