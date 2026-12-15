//! Inspect and provision the single launchd-managed macOS Agent for this user.
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::{body::Body, http::Response};
use multicc_core::macos_agent_build;
use serde_json::{json, Value};
use tokio::process::Command;

use super::ops_terminal::{self, JobRunner, LaunchError, OpsTerminal};
use super::{App, RequestCtx, Route};
use crate::app::express;

const INSTALL_TIMEOUT: Duration = Duration::from_secs(600);
const LOG_TAIL: usize = 4000;
const AGENT_EXECUTABLE: &str = "Contents/MacOS/MultiCCAgent";
const SOURCE_STAMP: &str = "Contents/Resources/source.sha256";
const ICON: &str = "AgentIcon.icns";

#[derive(Default)]
pub(super) struct AgentInstall {
    installer: JobRunner,
    serial: tokio::sync::Mutex<()>,
    last: Mutex<Option<Value>>,
}

impl AgentInstall {
    pub(super) async fn shutdown(&self) {
        self.installer.shutdown().await;
    }

    async fn ensure(self: Arc<Self>, paths: AgentPaths, replace: bool) -> (u16, Value) {
        // Complete one admitted installation and record its outcome even if
        // the client disconnects while the installer or permission dialog runs.
        match tokio::spawn(async move { self.provision(paths, replace).await }).await {
            Ok(result) => result,
            Err(error) => (500, failure("unexpected", &error.to_string())),
        }
    }

    async fn provision(&self, paths: AgentPaths, replace: bool) -> (u16, Value) {
        let _serialized = self.serial.lock().await;
        let inspect_paths = paths.clone();
        let prepared = tokio::task::spawn_blocking(move || inspect_paths.prepare(replace)).await;
        let prepared = match prepared {
            Ok(Ok(prepared)) => prepared,
            Ok(Err(error)) => return self.publish(500, failure("check-failed", &error)),
            Err(error) => return self.publish(500, failure("check-failed", &error.to_string())),
        };
        let (decision, replaced, _ownership) = match prepared {
            Preparation::Conflict(reason) => {
                return (
                    409,
                    json!({"ok":false,"error":"nothing to replace","reason":reason}),
                );
            }
            Preparation::Skip(mut decision) => {
                decision["ok"] = json!(true);
                return self.publish(200, decision);
            }
            Preparation::Install {
                decision,
                replaced,
                ownership,
            } => (decision, replaced, ownership),
        };
        let mut command = Command::new("/bin/sh");
        command.arg(&paths.script).arg("install");
        let job = match self.installer.launch(
            "install-agent.sh",
            command,
            &paths.root,
            &paths.home,
            INSTALL_TIMEOUT,
        ) {
            Ok(job) | Err(LaunchError::Spawn(job)) => job,
            Err(LaunchError::Busy(_)) => {
                return self.publish(
                    409,
                    failure("busy", "Agent installation is already running"),
                )
            }
            Err(LaunchError::Closed) => {
                return self.publish(409, failure("shutting-down", "server is shutting down"))
            }
        };
        let result = job.wait(LOG_TAIL).await;
        let mut response = decision;
        if result.exit_code == Some(75) {
            // The packaged installer leaves the existing signed Agent intact.
            response["ok"] = json!(true);
            response["action"] = json!("skip");
            response["reason"] = json!("signing-unavailable");
            response["replaced"] = replaced;
            return self.publish(200, response);
        }
        if result.exit_code != Some(0) || result.error.is_some() || result.timed_out {
            let recent: Vec<_> = result.output.trim().lines().rev().take(3).collect();
            let recent = recent.into_iter().rev().collect::<Vec<_>>().join(" | ");
            response["ok"] = json!(false);
            response["error"] = json!(if result.timed_out {
                "Agent installation timed out".into()
            } else if let Some(error) = result.error {
                error
            } else if !recent.is_empty() {
                recent
            } else {
                format!("Agent installer exited with {:?}", result.exit_code)
            });
            return self.publish(500, response);
        }

        let mut ready = false;
        for attempt in 0..3 {
            if attempt != 0 {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            if ops_terminal::probe(&paths.bin, &["ping"], &paths.home)
                .await
                .is_some()
            {
                ready = true;
                break;
            }
        }
        response["ok"] = json!(true);
        response["ready"] = json!(ready);
        response["replaced"] = replaced;
        if !ready {
            response["error"] = json!("Agent installed but is not responding yet");
        }
        self.publish(200, response)
    }

    fn publish(&self, status: u16, mut answer: Value) -> (u16, Value) {
        answer["at"] =
            json!(chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
        *self.last.lock().unwrap() = Some(answer.clone());
        (status, answer)
    }
}

pub(super) async fn handle(
    app: &App,
    ctx: &RequestCtx,
    route: Route,
    local: bool,
    terminal: &OpsTerminal,
) -> Option<Response<Body>> {
    let runtime = &terminal.agent_install;
    match route {
        Route::AgentInstall if !cfg!(target_os = "macos") => Some(express::json(
            ctx,
            200,
            &json!({"ok":true,"applicable":false}),
            &[("Cache-Control", "no-store")],
        )),
        Route::AgentInstall => {
            let paths = AgentPaths::new(app);
            let read = tokio::task::spawn_blocking(move || {
                let inspection = paths.inspect();
                let plan = paths.plan(&inspection, false);
                (inspection, plan)
            })
            .await;
            let Ok((inspection, plan)) = read else {
                return Some(express::json(
                    ctx,
                    500,
                    &failure("check-failed", "cannot inspect Agent"),
                    &[("Cache-Control", "no-store")],
                ));
            };
            let mut response = json!({"ok":true,"applicable":true,"local":local});
            if let (Some(output), Value::Object(inspection)) =
                (response.as_object_mut(), inspection)
            {
                output.extend(inspection);
            }
            response["plan"] = plan;
            response["last"] = json!(runtime.last.lock().unwrap().as_ref());
            Some(express::json(
                ctx,
                200,
                &response,
                &[("Cache-Control", "no-store")],
            ))
        }
        Route::AgentInstallReplace => {
            let (status, answer) = if !cfg!(target_os = "macos") {
                (400, json!({"ok":false,"error":"macOS only"}))
            } else if !local {
                (
                    403,
                    json!({"ok":false,"error":"请在这台 Mac 上替换 Agent。"}),
                )
            } else {
                Arc::clone(runtime).ensure(AgentPaths::new(app), true).await
            };
            Some(express::json(ctx, status, &answer, &[]))
        }
        _ => None,
    }
}

pub(super) async fn ensure_on_start(app: &App) -> Value {
    if !cfg!(target_os = "macos") {
        return json!({"ok":true,"action":"skip","reason":"not-macos"});
    }
    let (_, result) = Arc::clone(&app.ops_terminal.agent_install)
        .ensure(AgentPaths::new(app), false)
        .await;
    result
}

#[derive(Clone)]
struct AgentPaths {
    root: PathBuf,
    home: PathBuf,
    script: PathBuf,
    sources: PathBuf,
    app: PathBuf,
    bin: PathBuf,
    link: PathBuf,
    plist: PathBuf,
    state: PathBuf,
}

enum Preparation {
    Conflict(String),
    Skip(Value),
    Install {
        decision: Value,
        replaced: Value,
        ownership: File,
    },
}

impl AgentPaths {
    fn new(app: &App) -> Self {
        let home = app.home_dir.clone();
        let root = app.package_root.clone();
        let bundle = env_path(
            "MULTICC_AGENT_APP",
            PathBuf::from("/Applications/MultiCC Agent.app"),
        );
        Self {
            script: root.join("scripts/install-agent.sh"),
            sources: root.join("scripts/macos-agent"),
            bin: bundle.join(AGENT_EXECUTABLE),
            app: bundle,
            link: env_path(
                "MULTICC_AGENT_LINK",
                home.join(".multicc/bin/multicc-agent"),
            ),
            plist: env_path(
                "MULTICC_AGENT_PLIST",
                home.join("Library/LaunchAgents/com.multicc.agent.plist"),
            ),
            state: env_path("MULTICC_AGENT_DIR", home.join(".multicc/agent")),
            home,
            root,
        }
    }

    fn prepare(&self, replace: bool) -> Result<Preparation, String> {
        let inspection = self.inspect();
        let current = self.plan(&inspection, false);
        if replace && current["reason"] != "other-owner" {
            return Ok(Preparation::Conflict(
                current["reason"].as_str().unwrap_or_default().into(),
            ));
        }
        if !replace && current["action"] == "skip" {
            return Ok(Preparation::Skip(current));
        }
        // Multiple Rust gateways for the same login account share the install
        // record and bundle. Recheck ownership while serializing replacement.
        let ownership = multicc_core::provider_store::lock(&self.state.join("install.json"))
            .map_err(|error| format!("cannot lock Agent installation: {error}"))?;
        let inspection = self.inspect();
        let current = self.plan(&inspection, false);
        if replace && current["reason"] != "other-owner" {
            return Ok(Preparation::Conflict(
                current["reason"].as_str().unwrap_or_default().into(),
            ));
        }
        let decision = if replace {
            self.plan(&inspection, true)
        } else {
            current
        };
        if decision["action"] == "skip" {
            return Ok(Preparation::Skip(decision));
        }
        let replaced = if decision["action"] == "update" {
            inspection["replaced"].clone()
        } else {
            Value::Null
        };
        Ok(Preparation::Install {
            decision,
            replaced,
            ownership,
        })
    }

    fn inspect(&self) -> Value {
        let root = canonical_or_path(&self.root);
        let root_text = root.to_string_lossy();
        let kind = if root_text.ends_with(".app/Contents/Resources/app-server") {
            "desktop"
        } else if root.join(".git").exists() {
            "source"
        } else {
            "package"
        };
        let package = read_json(&root.join("package.json"));
        let shipped_build = macos_agent_build::shipped_build(&self.sources);
        let shipped_hash = macos_agent_build::shipped_hash(&self.sources).unwrap_or_default();
        let recognized = fs::canonicalize(&self.link).ok().and_then(|bin| {
            bin.to_string_lossy()
                .ends_with(".app/Contents/MacOS/MultiCCAgent")
                .then(|| bin.ancestors().nth(3).map(Path::to_path_buf))
                .flatten()
        });
        let installed_app =
            recognized.or_else(|| self.bin.exists().then(|| canonical_or_path(&self.app)));
        let record = read_json(&self.state.join("install.json"));
        let recorded_app = record["app"]
            .as_str()
            .map(|app| canonical_or_path(Path::new(app)));
        let stamp = installed_app
            .as_ref()
            .map(|app| trimmed(&app.join(SOURCE_STAMP)))
            .unwrap_or_default();
        let record_matches = installed_app.is_some()
            && !record.is_null()
            && recorded_app == installed_app
            && record["sourceSha256"] == stamp.as_str();
        let previous_build = safe_build(&record["build"]);
        let build = if !stamp.is_empty() && stamp == shipped_hash {
            shipped_build
        } else if record_matches {
            previous_build.unwrap_or_default()
        } else {
            0.0
        };
        let owner = if record_matches {
            json!({"kind":record["installerKind"],"version":record["installerVersion"],
                "root":record["installerRoot"],"at":record["installedAt"]})
        } else {
            Value::Null
        };
        let mine = owner["root"]
            .as_str()
            .is_some_and(|installed_root| Path::new(installed_root) == root);
        let installed = installed_app.as_ref().map(|app| json!({
            "app":app,"build":build,"sourceSha256":(!stamp.is_empty()).then_some(&stamp),"owner":owner,"mine":mine,
        }));
        let replaced = installed_app
            .as_ref()
            .filter(|_| !record.is_null() && !record_matches)
            .map(
                |app| json!({"app":app,"previousBuild":previous_build,"previousApp":record["app"]}),
            );
        json!({
            "self":{"kind":kind,"version":package["version"],"root":root},
            "shipped":{"build":shipped_build,"sourceSha256":shipped_hash},
            "installed":installed,"replaced":replaced,"others":self.other_copies(&root),
        })
    }

    fn other_copies(&self, root: &Path) -> Vec<Value> {
        let desktop_env = self
            .home
            .join("Library/Application Support/MultiCC/multicc.env");
        let disabled = fs::read_to_string(desktop_env)
            .unwrap_or_default()
            .lines()
            .any(|line| {
                multicc_core::dotenv::parse_line(line) == Some(("MULTICC_AGENT_AUTO_INSTALL", "0"))
            });
        [
            PathBuf::from("/Applications/MultiCC.app"),
            self.home.join("Applications/MultiCC.app"),
        ]
        .into_iter()
        .filter_map(|app| {
            let server = app.join("Contents/Resources/app-server");
            if !server.is_dir() || root.starts_with(canonical_or_path(&app)) {
                return None;
            }
            let package = read_json(&server.join("package.json"));
            Some(json!({
                "kind":"desktop","app":app,"version":package["version"],
                "legacyRules":!server.join("scripts/macos-agent/agent-build.json").is_file(),
                "autoInstallDisabled":disabled,
            }))
        })
        .collect()
    }

    fn plan(&self, inspection: &Value, replace: bool) -> Value {
        if std::env::var("MULTICC_AGENT_AUTO_INSTALL").ok().as_deref() == Some("0") {
            return decision("skip", "disabled-by-env");
        }
        let shipped_hash = inspection["shipped"]["sourceSha256"]
            .as_str()
            .unwrap_or_default();
        if !self.script.is_file() || shipped_hash.is_empty() || !self.sources.join(ICON).is_file() {
            return decision("skip", "installer-not-shipped");
        }
        if self.state.join("auto-install-disabled").exists() {
            return decision("skip", "uninstalled-by-user");
        }
        if !self.bin.exists() {
            return decision("install", "not-installed");
        }
        if !ops_terminal::is_executable(&self.bin) {
            return decision("install", "not-executable");
        }
        if !ops_terminal::is_executable(&self.link) {
            return decision("install", "client-link-missing");
        }
        let installed = &inspection["installed"];
        let installed_build = safe_build(&installed["build"]).unwrap_or_default();
        let shipped_build = safe_build(&inspection["shipped"]["build"]).unwrap_or_default();
        if installed_build > shipped_build {
            return json!({"action":"skip","reason":"installed-newer","installedBuild":installed_build,
                "shippedBuild":shipped_build});
        }
        if installed_build == shipped_build
            && installed["sourceSha256"] != shipped_hash
            && !installed["owner"].is_null()
            && installed["mine"] != true
            && !replace
        {
            return json!({"action":"skip","reason":"other-owner","owner":installed["owner"],
                "installedBuild":installed_build});
        }
        let link = fs::canonicalize(&self.link).ok();
        let bin = fs::canonicalize(&self.bin).ok();
        if link.is_none() || link != bin {
            return decision("update", "client-location-changed");
        }
        if trimmed(&self.app.join(SOURCE_STAMP)) != shipped_hash {
            return decision("update", "source-changed");
        }
        // The installer validates the signed release bundle; this merely
        // schedules migration when an identical ad-hoc build is installed.
        if std::env::var_os("MULTICC_AGENT_SIGN_IDENTITY").is_none_or(|value| value.is_empty())
            && self
                .sources
                .join("prebuilt/MultiCC Agent.app/Contents/MacOS/MultiCCAgent")
                .is_file()
            && macos_agent_build::installed_is_adhoc(&self.app)
        {
            return decision("update", "stable-signature-available");
        }
        let icon = self.app.join("Contents/Resources").join(ICON);
        if !matches!((fs::read(self.sources.join(ICON)), fs::read(icon)), (Ok(left), Ok(right)) if left == right)
        {
            return decision("update", "icon-changed");
        }
        if !self.plist.is_file() {
            return decision("update", "launch-agent-missing");
        }
        decision("skip", "up-to-date")
    }
}

fn env_path(key: &str, fallback: PathBuf) -> PathBuf {
    std::env::var_os(key)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .unwrap_or(fallback)
}

fn read_json(path: &Path) -> Value {
    fs::read(path)
        .ok()
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .unwrap_or(Value::Null)
}

fn canonical_or_path(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_owned())
}

fn trimmed(path: &Path) -> String {
    fs::read_to_string(path)
        .map(|text| text.trim().to_owned())
        .unwrap_or_default()
}

fn safe_build(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .filter(|value| value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_991.0)
}

fn decision(action: &str, reason: &str) -> Value {
    json!({"action":action,"reason":reason})
}

fn failure(reason: &str, error: &str) -> Value {
    json!({"action":"skip","reason":reason,"ok":false,"error":error})
}

#[cfg(all(test, unix))]
mod stable_signature_tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    #[test]
    fn stable_signature_migration_respects_existing_install_protections() {
        if std::env::var_os("MULTICC_TEST_CLEAR_SIGNING_OVERRIDE").is_none() {
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap()])
                .env("MULTICC_TEST_CLEAR_SIGNING_OVERRIDE", "1")
                .env_remove("MULTICC_AGENT_SIGN_IDENTITY")
                .env_remove("MULTICC_AGENT_AUTO_INSTALL")
                .status()
                .unwrap();
            assert!(child.success());
            return;
        }
        let root =
            std::env::temp_dir().join(format!("multicc-ops-signature-{}", std::process::id()));
        let sources = root.join("scripts/macos-agent");
        let app = root.join("installed.app");
        let bin = app.join(AGENT_EXECUTABLE);
        let resources = app.join("Contents/Resources");
        let shipped = sources.join("prebuilt/MultiCC Agent.app/Contents/MacOS/MultiCCAgent");
        fs::create_dir_all(bin.parent().unwrap()).unwrap();
        fs::create_dir_all(&resources).unwrap();
        fs::create_dir_all(shipped.parent().unwrap()).unwrap();
        fs::write(&bin, "agent").unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(&shipped, "candidate").unwrap();
        fs::write(resources.join("source.sha256"), "same").unwrap();
        fs::write(resources.join("signer"), "-\n").unwrap();
        fs::write(resources.join(ICON), "icon").unwrap();
        fs::write(sources.join(ICON), "icon").unwrap();
        let link = root.join("agent-link");
        symlink(&bin, &link).unwrap();
        let script = root.join("scripts/install-agent.sh");
        fs::write(&script, "installer").unwrap();
        let plist = root.join("agent.plist");
        fs::write(&plist, "plist").unwrap();
        let install = AgentPaths {
            root: root.clone(),
            home: root.clone(),
            script,
            sources,
            app,
            bin,
            link,
            plist,
            state: root.join("state"),
        };
        let mut seen = json!({"shipped":{"build":2,"sourceSha256":"same"},
            "installed":{"build":2,"sourceSha256":"same","owner":null,"mine":false}});
        if std::env::var_os("MULTICC_TEST_SIGNING_OVERRIDE").is_some() {
            assert_eq!(install.plan(&seen, false)["reason"], "up-to-date");
            fs::remove_dir_all(root).unwrap();
            return;
        }
        assert_eq!(
            install.plan(&seen, false)["reason"],
            "stable-signature-available"
        );
        fs::remove_file(resources.join("signer")).unwrap();
        assert_eq!(
            install.plan(&seen, false)["reason"],
            "stable-signature-available"
        );
        fs::write(resources.join("signer"), "-\n").unwrap();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", std::thread::current().name().unwrap()])
            .env("MULTICC_TEST_SIGNING_OVERRIDE", "1")
            .env("MULTICC_AGENT_SIGN_IDENTITY", "-")
            .status()
            .unwrap();
        assert!(child.success());
        seen["installed"]["build"] = json!(3);
        assert_eq!(install.plan(&seen, false)["reason"], "installed-newer");
        seen["installed"] =
            json!({"build":2,"sourceSha256":"other","owner":{"root":"elsewhere"},"mine":false});
        assert_eq!(install.plan(&seen, false)["reason"], "other-owner");
        seen["installed"] = json!({"build":2,"sourceSha256":"same","owner":null,"mine":false});
        fs::write(resources.join("signer"), "real-signature").unwrap();
        assert_eq!(install.plan(&seen, false)["reason"], "up-to-date");
        fs::write(resources.join("signer"), "-").unwrap();
        fs::remove_file(shipped).unwrap();
        assert_eq!(install.plan(&seen, false)["reason"], "up-to-date");
        fs::remove_dir_all(root).unwrap();
    }
}
