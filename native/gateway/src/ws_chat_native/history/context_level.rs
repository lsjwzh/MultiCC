use crate::app::App;
use crate::ws_chat_native::{shell, store};
use multicc_core::js;
use serde_json::json;

pub(crate) async fn context_level(
    app: &App,
    session: &str,
    record: serde_json::Value,
    plan: bool,
) -> Result<serde_json::Value, String> {
    let record = js::from_serde(&record);
    let cli = store::optional_text(&record, "cli");
    let root = app.data_root.clone();
    let home = app.home_dir.clone();
    let package = app.package_root.clone();
    let session_id = session.to_owned();
    let runtime = app.native_chat.runtime(session).await;
    let busy = runtime.busy();
    let alive = busy || runtime.resident_alive;
    shell::blocking(move || {
        if cli.as_deref() == Some("opencode") {
            let native = store::optional_text(&record, "_streamSessionId")
                .or_else(|| store::optional_text(&record, "cliSessionId"));
            let data_home = std::env::var_os("XDG_DATA_HOME")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| home.join(".local/share"));
            let raw = multicc_core::opencode_context::read(
                &json!({
                    "dbPath":data_home.join("opencode/opencode.db"),
                    "sessionId":native,
                    "model":record.get("model").map(js::to_serde),
                })
                .to_string(),
            )?;
            let native: serde_json::Value =
                serde_json::from_str(&raw).map_err(|error| error.to_string())?;
            return Ok(json!({"ok":true,"supported":true,"cli":cli,"native":native}));
        }
        if !store::is_claude(&record) {
            return Ok(json!({"ok":true,"supported":false,"reason":"cli-not-claude","cli":cli}));
        }
        let cwd = store::resolve_cwd(&record, &root, &home, &package, &session_id)?;
        let native = store::optional_text(&record, "_streamSessionId")
            .or_else(|| store::optional_text(&record, "cliSessionId"));
        use multicc_core::transcript_prune as prune;
        let file = prune::find_transcript_file(
            &cwd.to_string_lossy(),
            native.as_deref(),
            &home.to_string_lossy(),
        );
        let level = prune::measure_file(file.as_deref(), &Default::default());
        let mut response = json!({"ok":true,"supported":true,"cli":cli,
            "transcript":js::to_serde(&prune::level_value(&level)),
            "process":{"alive":alive,"busy":busy,"recycleRequested":false}});
        if level.found && plan {
            let options = prune::Options {
                dry_run: true,
                force: true,
                ..Default::default()
            };
            response["plan"] = prune::prune_file(file.as_deref(), &options)?
                .map(|report| {
                    let mut report = js::to_serde(&prune::report_value(&report));
                    if let Some(fields) = report.as_object_mut() {
                        fields.remove("file");
                    }
                    report
                })
                .unwrap_or(serde_json::Value::Null);
        }
        Ok(response)
    })
    .await
}
