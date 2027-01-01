//! The models a native line can be launched with, read from what is on disk.
//!
//! Smart routing builds its candidate table on the request path, where spawning
//! a CLI is not an option, so every source here is a file another component
//! keeps current. A line with nothing on disk keeps its CLI's default model.
//! Every id is spelled the way the lane's launcher takes it.
use crate::{provider_registry::NativeProviderLine, provider_store, vendor_model_catalog::Vendor};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// How long a saved CLI listing is offered before the line falls back to its
/// bundled list: the vendors ship new models weekly and retire old ids, and a
/// retired id fails the turn at launch.
pub const LISTING_MAX_AGE_MS: f64 = 7.0 * 24.0 * 3_600_000.0;
/// The plan every Command Code key holds. A model above it is refused at launch.
const COMMAND_CODE_BASE_PLAN: &str = "individual-go";
const DSH_MODELS: [&str; 2] = ["deepseek-v4-flash", "deepseek-v4-pro"];

fn push_unique(models: &mut Vec<String>, model: &str) {
    let trimmed = model.trim();
    if !trimmed.is_empty() && !models.iter().any(|known| known == trimmed) {
        models.push(trimmed.to_string());
    }
}

/// Whether a model is billed per call on top of what the line's plan already
/// covers (`hy4.1-flash-paid`): it is a picker choice, not something routing
/// should land on.
pub(crate) fn billed_separately(lane: &str, model: &str) -> bool {
    (matches!(lane, "commandcode" | "codebuddy" | "grok") && model.ends_with("-paid"))
        || (lane == "commandcode" && model == crate::vendor_model_catalog::COMMAND_CODE_BYOK_MODEL)
}

/// The ids of one of the relay's per-plan catalogs, each keyed by API style.
fn catalog_ids(data: &Value) -> Vec<String> {
    let mut models = Vec::new();
    for wire in ["chat_completions", "messages", "responses"] {
        for id in data[wire]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            push_unique(&mut models, id);
        }
    }
    models
}

/// OpenCode keeps one provider per plan inside the one CLI and only takes
/// `<provider>/<model>`: Zen (prepaid tokens) is `opencode`, Go (the plan) is
/// `opencode-go`. The relay refreshes each plan's list from the vendor and
/// leaves it under `~/.multicc/catalogs`.
fn opencode_models(home: &Path, owner: &str) -> Vec<String> {
    let plan = match owner {
        "opencode" => "zen",
        "opencode-go" | "opencodego" => "go",
        _ => return Vec::new(),
    };
    let file = home
        .join(".multicc/catalogs")
        .join(format!("builtin-{plan}.json"));
    let Ok(Some(data)) = provider_store::read(&file) else {
        return Vec::new();
    };
    catalog_ids(&data)
        .into_iter()
        .map(|id| format!("{owner}/{id}"))
        .collect()
}

fn newest_json(dir: &Path) -> Option<PathBuf> {
    let modified = |path: &Path| {
        std::fs::metadata(path)
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |age| age.as_millis())
    };
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
        .max_by_key(|entry| modified(&entry.path()))
        .map(|entry| entry.path())
}

/// The models the bundled list gives a lane, in its own order.
fn bundled(vendor: Vendor) -> Vec<String> {
    let defaults = crate::js::to_serde(&vendor.defaults());
    defaults
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| row.as_str().or_else(|| row["model"].as_str()))
        .map(str::to_string)
        .collect()
}

/// Command Code caches its own catalog under `~/.commandcode` and refreshes it
/// while in use. Each model names the least plan that unlocks it, and the plan
/// a key holds is not on disk, so only the base plan's models are offered. The
/// `:free` spellings share capacity with the paid-plan id next to them.
fn commandcode_models(home: &Path) -> Vec<String> {
    let dir = home.join(".commandcode/cache/model-catalog/v1");
    let rows = newest_json(&dir)
        .and_then(|path| provider_store::read(&path).ok().flatten())
        .and_then(|data| data.pointer("/body/data").cloned());
    if let Some(Value::Array(rows)) = rows {
        let mut models = Vec::new();
        for row in &rows {
            let Some(id) = row["id"].as_str().map(str::trim) else {
                continue;
            };
            if id.is_empty()
                || row["minimumPlan"].as_str() != Some(COMMAND_CODE_BASE_PLAN)
                || billed_separately("commandcode", id)
                || id.contains(":free")
            {
                continue;
            }
            push_unique(&mut models, id);
        }
        if !models.is_empty() {
            return models;
        }
    }
    // The bundled rows of the plan itself; the BYOK row bills the user's own key.
    bundled_plan_rows()
}

/// `Vendor::Commandcode.defaults()` without the BYOK row.
fn bundled_plan_rows() -> Vec<String> {
    let defaults = crate::js::to_serde(&Vendor::Commandcode.defaults());
    defaults
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| {
            row["group"]
                .as_str()
                .is_none_or(|group| !group.contains("byok"))
        })
        .filter_map(|row| row["model"].as_str())
        .map(str::to_string)
        .collect()
}

/// Whether the lane's saved listing is younger than `max_age_ms`.
pub fn has_fresh_listing(root: &Path, lane: &str, now_ms: f64, max_age_ms: f64) -> bool {
    saved_listing_where(root, lane, now_ms, Some(max_age_ms)).is_some()
}

/// A CLI listing the catalog route saved: `{ fetchedAt, models }`.
fn saved_listing(root: &Path, lane: &str, now_ms: f64) -> Option<Vec<String>> {
    saved_listing_where(root, lane, now_ms, Some(LISTING_MAX_AGE_MS))
}

fn saved_listing_where(
    root: &Path,
    lane: &str,
    now_ms: f64,
    max_age_ms: Option<f64>,
) -> Option<Vec<String>> {
    let file = root
        .join("catalogs")
        .join(format!("cli-models-{lane}.json"));
    let data = provider_store::read(&file).ok()??;
    let fetched_at = data["fetchedAt"].as_f64()?;
    if fetched_at <= 0.0 || max_age_ms.is_some_and(|limit| now_ms - fetched_at > limit) {
        return None;
    }
    let models: Vec<String> = data["models"]
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .map(str::to_string)
        .collect();
    (!models.is_empty()).then_some(models)
}

/// Remember a CLI listing the catalog route just took, for the request path.
/// The lane's launcher takes these ids as they are.
pub fn save_listing(root: &Path, lane: &str, models: &[Value], now_ms: f64) {
    let ids: Vec<&str> = models
        .iter()
        .filter_map(|row| row.as_str().or_else(|| row["model"].as_str()))
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .collect();
    if ids.is_empty() {
        return;
    }
    let file = root
        .join("catalogs")
        .join(format!("cli-models-{lane}.json"));
    if std::fs::create_dir_all(root.join("catalogs")).is_err() {
        return;
    }
    let _ = provider_store::atomic_write(&file, &json!({ "fetchedAt": now_ms, "models": ids }));
}

/// The models the native line `provider_id` on `lane` can be launched with.
pub fn native_line_models(
    root: &Path,
    home: &Path,
    lane: &str,
    provider_id: &str,
    now_ms: f64,
) -> Vec<String> {
    match NativeProviderLine::parse(provider_id) {
        Some(NativeProviderLine::OpenCode(owner)) if lane == "opencode" => {
            opencode_models(home, owner)
        }
        Some(NativeProviderLine::Vendor("commandcode")) if lane == "commandcode" => {
            commandcode_models(home)
        }
        Some(NativeProviderLine::Vendor(vendor @ ("codebuddy" | "grok"))) if lane == vendor => {
            saved_listing(root, lane, now_ms)
                .or_else(|| Some(bundled(Vendor::named(lane)?)))
                .map(|models| {
                    models
                        .into_iter()
                        .filter(|model| !billed_separately(lane, model))
                        .collect()
                })
                .unwrap_or_default()
        }
        // Pi, Qoder and any provider the user installed keep their CLI default:
        // nothing on disk lists what they accept.
        Some(NativeProviderLine::Vendor("dsh")) if lane == "dsh" => {
            DSH_MODELS.iter().map(|model| model.to_string()).collect()
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Home(PathBuf);
    impl Home {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("multicc-lane-models-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join(".multicc/catalogs")).unwrap();
            std::fs::create_dir_all(dir.join("catalogs")).unwrap();
            Self(dir)
        }
        fn write(&self, relative: &str, body: &str) {
            let file = self.0.join(relative);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, body).unwrap();
        }
    }
    impl Drop for Home {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    const NOW: f64 = 1_800_000_000_000.0;

    #[test]
    fn opencode_lists_each_plan_under_its_own_provider() {
        let home = Home::new("opencode");
        home.write(
            ".multicc/catalogs/builtin-go.json",
            r#"{"chat_completions":["kimi-k3","kimi-k3"],"messages":["claude-haiku-5-5"],"responses":["grok-4.7"]}"#,
        );
        home.write(
            ".multicc/catalogs/builtin-zen.json",
            r#"{"chat_completions":["big-pickle"],"messages":[],"responses":[]}"#,
        );
        let models = |id: &str| native_line_models(&home.0, &home.0, "opencode", id, NOW);
        assert_eq!(
            models("opencode-native:opencode-go"),
            [
                "opencode-go/kimi-k3",
                "opencode-go/claude-haiku-5-5",
                "opencode-go/grok-4.7"
            ]
        );
        assert_eq!(
            models("opencode-native:opencodego"),
            [
                "opencodego/kimi-k3",
                "opencodego/claude-haiku-5-5",
                "opencodego/grok-4.7"
            ]
        );
        assert_eq!(models("opencode-native:opencode"), ["opencode/big-pickle"]);
        // A provider the user installed has no catalog to read.
        assert!(models("opencode-native:mine").is_empty());
        // The catalog belongs to the opencode lane only.
        assert!(native_line_models(
            &home.0,
            &home.0,
            "claude",
            "opencode-native:opencode-go",
            NOW
        )
        .is_empty());
    }

    #[test]
    fn opencode_without_a_catalog_offers_nothing() {
        let home = Home::new("opencode-empty");
        assert!(native_line_models(
            &home.0,
            &home.0,
            "opencode",
            "opencode-native:opencode-go",
            NOW
        )
        .is_empty());
    }

    #[test]
    fn command_code_offers_the_base_plan_from_its_own_catalog() {
        let home = Home::new("commandcode");
        home.write(
            ".commandcode/cache/model-catalog/v1/catalog-old.json",
            r#"{"body":{"data":[{"id":"stale/stale-model","minimumPlan":"individual-go"}]}}"#,
        );
        home.write(
            ".commandcode/cache/model-catalog/v1/catalog-new.json",
            r#"{"body":{"refreshAfterSeconds":900,"data":[
                {"id":"claude-opus-5-6","minimumPlan":"individual-provider"},
                {"id":"gpt-6.3-astra","minimumPlan":"individual-provider"},
                {"id":"zai-org/GLM-5.3","minimumPlan":"individual-go"},
                {"id":"tencent/hy3-paid","minimumPlan":"individual-go"},
                {"id":"deepseek/deepseek-flash","minimumPlan":"individual-go"},
                {"id":"minimax/minimax-m3.1-flash:free","minimumPlan":"individual-go"},
                {"id":"deepseek/deepseek-v4.1-flash","minimumPlan":"individual-go"},
                {"id":" ","minimumPlan":"individual-go"}
            ]}}"#,
        );
        // The newest file wins, whatever its name.
        let newest = home
            .0
            .join(".commandcode/cache/model-catalog/v1/catalog-new.json");
        let later = std::time::SystemTime::now()
            .checked_sub(std::time::Duration::from_secs(60))
            .unwrap();
        let file = std::fs::File::options().write(true).open(&newest).unwrap();
        file.set_times(std::fs::FileTimes::new().set_modified(later))
            .unwrap();
        drop(file);
        let older = std::time::SystemTime::now()
            .checked_sub(std::time::Duration::from_secs(3600))
            .unwrap();
        let file = std::fs::File::options()
            .write(true)
            .open(
                home.0
                    .join(".commandcode/cache/model-catalog/v1/catalog-old.json"),
            )
            .unwrap();
        file.set_times(std::fs::FileTimes::new().set_modified(older))
            .unwrap();

        let models = native_line_models(
            &home.0,
            &home.0,
            "commandcode",
            "commandcode-native:commandcode",
            NOW,
        );
        assert_eq!(models, ["zai-org/GLM-5.3", "deepseek/deepseek-v4.1-flash"]);
    }

    #[test]
    fn command_code_without_a_catalog_falls_back_to_the_bundled_plan_rows() {
        let home = Home::new("commandcode-empty");
        let models = native_line_models(
            &home.0,
            &home.0,
            "commandcode",
            "commandcode-native:commandcode",
            NOW,
        );
        assert!(models.contains(&"deepseek/deepseek-v4.1-flash".to_string()));
        assert!(models.contains(&"zai-org/glm-5.3".to_string()));
        assert!(!models
            .iter()
            .any(|m| m.contains("byok") || m.contains("deepseek-flash")));
    }

    #[test]
    fn a_saved_listing_is_used_while_fresh_and_never_lists_per_call_models() {
        let home = Home::new("listing");
        // Nothing saved: the bundled list, without the per-call variant.
        let models = |now: f64| {
            native_line_models(
                &home.0,
                &home.0,
                "codebuddy",
                "codebuddy-native:codebuddy",
                now,
            )
        };
        let bundled = models(NOW);
        assert!(bundled.iter().all(|m| !m.ends_with("-paid")));
        assert!(bundled.iter().any(|m| m == "glm-5.3"));

        save_listing(
            &home.0,
            "codebuddy",
            &[
                "hy4.1-flash-paid".into(),
                " glm-5.4 ".into(),
                "".into(),
                json!({"model":"kimi-k3.2-flash"}),
            ],
            NOW,
        );
        assert_eq!(models(NOW), ["glm-5.4", "kimi-k3.2-flash"]);
        assert_eq!(
            models(NOW + LISTING_MAX_AGE_MS),
            ["glm-5.4", "kimi-k3.2-flash"]
        );
        // Past its age the listing is dropped and the bundled one comes back:
        // a retired id fails the turn, and the saved listing must be gone.
        assert_eq!(models(NOW + LISTING_MAX_AGE_MS + 1.0), bundled);
    }

    #[test]
    fn grok_dsh_and_lanes_without_a_source() {
        let home = Home::new("lanes");
        let models = |lane: &str, id: &str| native_line_models(&home.0, &home.0, lane, id, NOW);
        assert_eq!(models("grok", "grok-native:grok"), ["grok-4.6", "grok-4.5"]);
        assert_eq!(
            models("dsh", "dsh-native:dsh"),
            ["deepseek-v4-flash", "deepseek-v4-pro"]
        );
        assert!(models("pi", "pi-native:pi").is_empty());
        assert!(models("qoder", "qoder-native:qoder").is_empty());
        assert!(models("claude", "some-api-provider").is_empty());
    }
}
