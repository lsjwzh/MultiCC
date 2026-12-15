//! Platform-specific host probes and calls to the existing macOS Agent.
use super::{express, App};
use axum::{body::Body, http::Response};
use multicc_core::{host_ops_routes::Route, js::JsValue, macos_agent_build, provider_store};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

const DISK: &str = "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles";
const NO_STORE: &[(&str, &str)] = &[("Cache-Control", "no-store")];

fn platform() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        os => os,
    }
}

fn path_var(name: &str, fallback: impl FnOnce() -> PathBuf) -> PathBuf {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(fallback)
}

async fn agent_status(app: &App, timeout: u64) -> Option<Value> {
    let status = app.power.agent(&["status"], timeout).await.ok()?;
    (status["ok"] == true
        && status["accessibility"].is_boolean()
        && status["screenRecording"].is_boolean())
    .then_some(status)
}

fn permission_status(app: &App, local: bool, data: Option<Value>) -> Value {
    let mut reply = json!({"ok":data.is_some(),"applicable":true,"local":local});
    if local {
        reply["agentApp"] = json!(app.power.agent_app());
    }
    if let Some(data) = data {
        reply["accessibility"] = data["accessibility"].clone();
        reply["screenRecording"] = data["screenRecording"].clone();
        reply["listenAccess"] = json!(data["listenAccess"].as_bool());
        reply["escMonitorEnabled"] = match (
            data["escTaps"]["hid"]["enabled"].as_bool(),
            data["escTaps"]["session"]["enabled"].as_bool(),
        ) {
            (Some(true), _) | (_, Some(true)) => json!(true),
            (Some(false), Some(false)) => json!(false),
            _ => Value::Null,
        };
    } else {
        reply["error"] = json!("agent-unavailable");
    }
    reply
}

fn disk_access(mac: bool) -> Value {
    if !mac {
        return json!({"ok":true,"platform":platform(),"applicable":false,"target":null});
    }
    let exe = std::env::current_exe().unwrap_or_default();
    let exe = exe.to_string_lossy();
    let bundle = if std::env::var("MULTICC_SERVICE").as_deref() != Ok("1") {
        exe.rsplit_once(".app/Contents/")
            .map(|(parent, _)| format!("{parent}.app"))
    } else {
        None
    };
    json!({"ok":true,"platform":"darwin","applicable":true,"target":bundle.as_deref().unwrap_or(&exe),
        "translocated":exe.contains("/AppTranslocation/"),"url":DISK})
}

async fn open_pane(app: &App, url: &str, disk: bool) -> (u16, Value) {
    let mut reply = match app.power.exec("/usr/bin/open", &[url], 10000).await {
        Ok(_) => (200, json!({"ok":true,"status":"opened"})),
        Err(err) => (500, json!({"ok":false,"error":err.message.trim()})),
    };
    if disk {
        reply.1["url"] = json!(url);
    }
    reply
}

async fn open_permission(app: &App, body: &Value) -> (u16, Value) {
    let permission = body["permission"].as_str().unwrap_or_default();
    let pane = match permission {
        "accessibility" => "Privacy_Accessibility",
        "screenRecording" => "Privacy_ScreenCapture",
        "listenAccess" => "Privacy_ListenEvent",
        _ => return (400, json!({"ok":false,"error":"unknown permission"})),
    };
    if permission != "listenAccess" {
        let payload = json!({"op":"request-permissions","permission":permission}).to_string();
        if !app
            .power
            .agent(&["call", &payload], 10000)
            .await
            .is_ok_and(|response| response["ok"] == true)
        {
            return (
                503,
                json!({"ok":false,"error":"Agent permission request failed; check that Agent is running and up to date."}),
            );
        }
    }
    let url = format!("x-apple.systempreferences:com.apple.preference.security?{pane}");
    open_pane(app, &url, false).await
}

#[cfg(unix)]
fn uid() -> Option<u32> {
    // SAFETY: getuid has no arguments and does not mutate process state.
    Some(unsafe { libc::getuid() })
}

#[cfg(not(unix))]
fn uid() -> Option<u32> {
    None
}

async fn restart_agent(app: &App) -> (u16, Value) {
    let Some(uid) = uid() else {
        return (503, json!({"ok":false,"error":"Agent user unavailable"}));
    };
    let service = format!("gui/{uid}/com.multicc.agent");
    if let Err(err) = app
        .power
        .exec("/bin/launchctl", &["kickstart", "-k", &service], 5000)
        .await
    {
        return (503, json!({"ok":false,"error":err.message}));
    }
    for _ in 0..6 {
        if let Some(status) = agent_status(app, 1000).await {
            return (200, permission_status(app, true, Some(status)));
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    (
        503,
        json!({"ok":false,"error":"Agent restarted but is not responding yet; re-check shortly."}),
    )
}

fn is_executable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            meta.is_file() && meta.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        meta.is_file()
    })
}

async fn developer_status(app: &App) -> Value {
    let mac = app.power.available();
    let installed = !mac
        || app
            .power
            .exec("/usr/bin/xcode-select", &["-p"], 5000)
            .await
            .is_ok();
    let portable = path_var("MULTICC_PORTABLE_GIT_DIR", || {
        app.home_dir.join(".multicc/git")
    })
    .join("bin/git");
    let portable_git = mac
        && tokio::task::spawn_blocking(move || is_executable(&portable))
            .await
            .unwrap_or(false);
    let mut git_works = mac && installed;
    if !git_works {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let git = tokio::task::spawn_blocking(move || {
            let name = if cfg!(windows) { "git.exe" } else { "git" };
            std::env::split_paths(&path)
                .map(|dir| dir.join(name))
                .find(|path| is_executable(path))
        })
        .await
        .ok()
        .flatten();
        if let Some(git) = git.filter(|path| !mac || path != Path::new("/usr/bin/git")) {
            git_works = app
                .power
                .exec(&git.to_string_lossy(), &["--version"], 5000)
                .await
                .is_ok_and(|value| !cfg!(windows) || value.starts_with("git version "));
        }
    }
    json!({"ok":true,"platform":if mac {"darwin"} else {platform()},"applicable":mac && !git_works,
        "gitWorks":git_works,"installed":installed,"portableGit":portable_git})
}

async fn install_developer_tools(app: &App) -> (u16, Value) {
    if !app.power.available() {
        return (
            400,
            json!({"ok":false,"code":"NOT_APPLICABLE",
            "error":"Command Line Tools are a macOS concept; install git with your package manager."}),
        );
    }
    if app
        .power
        .exec("/usr/bin/xcode-select", &["-p"], 5000)
        .await
        .is_ok()
    {
        return (200, json!({"ok":true,"status":"already-installed"}));
    }
    let failed = match app
        .power
        .exec("/usr/bin/xcode-select", &["--install"], 20000)
        .await
    {
        Ok(stdout) => {
            return (
                200,
                json!({"ok":true,"status":"requested",
            "detail":Some(stdout.trim()).filter(|text| !text.is_empty())}),
            )
        }
        Err(err) => err,
    };
    let text = failed.stderr.trim();
    let lower = text.to_ascii_lowercase();
    let status = if lower.contains("already installed") || text.contains("已安装") {
        Some("already-installed")
    } else if lower.contains("install requested")
        || lower.contains("software update")
        || text.contains("已请求")
    {
        Some("already-requested")
    } else {
        None
    };
    if let Some(status) = status {
        return (200, json!({"ok":true,"status":status,"detail":text}));
    }
    let code = if matches!(failed.code, JsValue::String(code) if code == "ENOENT") {
        "XCODE_SELECT_MISSING"
    } else {
        "INSTALL_REQUEST_FAILED"
    };
    (
        500,
        json!({"ok":false,"code":code,"error":if text.is_empty() {"xcode-select --install failed"} else {text},
        "command":"xcode-select --install"}),
    )
}

fn read_json(path: &Path) -> Value {
    fs::read(path)
        .ok()
        .and_then(|data| serde_json::from_slice(&data).ok())
        .unwrap_or_default()
}

fn source_stamp(app: &Path) -> String {
    fs::read_to_string(app.join("Contents/Resources/source.sha256"))
        .unwrap_or_default()
        .trim()
        .to_owned()
}

fn as_build(value: &Value) -> Option<u64> {
    value.as_u64().filter(|v| *v <= 9_007_199_254_740_991)
}

struct AgentInstall {
    root: PathBuf,
    home: PathBuf,
    app: PathBuf,
    system_desktop: PathBuf,
    user_dir: PathBuf,
    link: PathBuf,
    plist: PathBuf,
    script: PathBuf,
}

impl AgentInstall {
    fn for_app(app: &App) -> Self {
        let home = app.home_dir.clone();
        let root = app.package_root.clone();
        if let Some(fixture) = app.power.fixture_dir() {
            return Self {
                app: app.power.agent_app(),
                system_desktop: fixture.join("Applications/MultiCC.app"),
                user_dir: fixture.join("agent"),
                link: fixture.join("multicc-agent"),
                plist: fixture.join("com.multicc.agent.plist"),
                script: root.join("scripts/install-agent.sh"),
                home: fixture.join("home"),
                root,
            };
        }
        Self {
            app: app.power.agent_app(),
            system_desktop: "/Applications/MultiCC.app".into(),
            user_dir: path_var("MULTICC_AGENT_DIR", || home.join(".multicc/agent")),
            link: path_var("MULTICC_AGENT_LINK", || {
                home.join(".multicc/bin/multicc-agent")
            }),
            plist: path_var("MULTICC_AGENT_PLIST", || {
                home.join("Library/LaunchAgents/com.multicc.agent.plist")
            }),
            script: root.join("scripts/install-agent.sh"),
            home,
            root,
        }
    }

    fn inspect(&self) -> Value {
        let root = fs::canonicalize(&self.root).unwrap_or_else(|_| self.root.clone());
        let kind = if root
            .to_string_lossy()
            .ends_with(".app/Contents/Resources/app-server")
        {
            "desktop"
        } else if root.join(".git").exists() {
            "source"
        } else {
            "package"
        };
        let shipped = self.root.join("scripts/macos-agent");
        let digest = macos_agent_build::shipped_hash(&shipped).unwrap_or_default();
        let build = macos_agent_build::shipped_build(&shipped) as u64;
        let bin = self.app.join("Contents/MacOS/MultiCCAgent");
        let active = fs::canonicalize(&self.link)
            .ok()
            .and_then(|link| {
                link.to_str()
                    .and_then(|path| path.strip_suffix("/Contents/MacOS/MultiCCAgent"))
                    .filter(|path| path.ends_with(".app"))
                    .map(PathBuf::from)
            })
            .or_else(|| bin.is_file().then(|| self.app.clone()));
        let mut installed = Value::Null;
        let mut replaced = Value::Null;
        if let Some(app) = active {
            let stamp = source_stamp(&app);
            let record = read_json(&self.user_dir.join("install.json"));
            let recorded_app = record["app"]
                .as_str()
                .map(PathBuf::from)
                .map(|path| fs::canonicalize(&path).unwrap_or(path));
            let matches = recorded_app.as_deref() == Some(&app) && record["sourceSha256"] == stamp;
            let current = if !stamp.is_empty() && stamp == digest {
                build
            } else if matches {
                as_build(&record["build"]).unwrap_or(0)
            } else {
                0
            };
            let owner = if matches {
                json!({"kind":record["installerKind"],"version":record["installerVersion"],
                    "root":record["installerRoot"],"at":record["installedAt"]})
            } else {
                Value::Null
            };
            if !matches && !record.is_null() {
                replaced = json!({"app":app,"previousBuild":as_build(&record["build"]),"previousApp":record["app"]});
            }
            let mine = owner["root"]
                .as_str()
                .is_some_and(|path| Path::new(path) == root);
            installed = json!({"app":app,"build":current,"sourceSha256":Some(&stamp).filter(|s| !s.is_empty()),
                "owner":owner,"mine":mine});
        }
        let env_file = self
            .home
            .join("Library/Application Support/MultiCC/multicc.env");
        let disabled = fs::read_to_string(env_file).is_ok_and(|text| {
            text.lines()
                .filter_map(multicc_core::dotenv::parse_line)
                .any(|(key, value)| key == "MULTICC_AGENT_AUTO_INSTALL" && value == "0")
        });
        let others = [self.system_desktop.clone(), self.home.join("Applications/MultiCC.app")]
            .into_iter().filter_map(|app| {
                let server = app.join("Contents/Resources/app-server");
                let canonical = fs::canonicalize(&app).unwrap_or_else(|_| app.clone());
                (server.is_dir() && !root.starts_with(canonical)).then(|| json!({
                    "kind":"desktop","app":app,"version":read_json(&server.join("package.json"))["version"],
                    "legacyRules":!server.join("scripts/macos-agent/agent-build.json").is_file(),
                    "autoInstallDisabled":disabled
                }))
            }).collect::<Vec<_>>();
        json!({"self":{"kind":kind,"version":read_json(&root.join("package.json"))["version"],"root":root},
            "shipped":{"build":build,"sourceSha256":digest},"installed":installed,
            "replaced":replaced,"others":others})
    }

    fn plan(&self, seen: &Value, replace: bool) -> Value {
        let choose = |action, reason| json!({"action":action,"reason":reason});
        if std::env::var("MULTICC_AGENT_AUTO_INSTALL").as_deref() == Ok("0") {
            return choose("skip", "disabled-by-env");
        }
        let shipped = &seen["shipped"];
        let icon = self.root.join("scripts/macos-agent/AgentIcon.icns");
        if !self.script.is_file() || !icon.is_file() || shipped["sourceSha256"] == "" {
            return choose("skip", "installer-not-shipped");
        }
        if self.user_dir.join("auto-install-disabled").exists() {
            return choose("skip", "uninstalled-by-user");
        }
        let bin = self.app.join("Contents/MacOS/MultiCCAgent");
        if !bin.is_file() {
            return choose("install", "not-installed");
        }
        if !is_executable(&bin) {
            return choose("install", "not-executable");
        }
        if !is_executable(&self.link) {
            return choose("install", "client-link-missing");
        }
        let installed = &seen["installed"];
        let current = as_build(&installed["build"]).unwrap_or(0);
        let next = as_build(&shipped["build"]).unwrap_or(0);
        let digest = &shipped["sourceSha256"];
        if current > next {
            return json!({"action":"skip","reason":"installed-newer","installedBuild":current,"shippedBuild":next});
        }
        if current == next
            && installed["sourceSha256"] != *digest
            && !installed["owner"].is_null()
            && installed["mine"] == false
            && !replace
        {
            return json!({"action":"skip","reason":"other-owner","owner":installed["owner"],"installedBuild":current});
        }
        if fs::canonicalize(&self.link).ok() != fs::canonicalize(&bin).ok() {
            return choose("update", "client-location-changed");
        }
        if *digest != source_stamp(&self.app) {
            return choose("update", "source-changed");
        }
        // A previously installed ad-hoc build can have the same sources as
        // the release. Still migrate it to the shipped stable identity; the
        // installer verifies the complete bundle before replacing anything.
        if std::env::var_os("MULTICC_AGENT_SIGN_IDENTITY").is_none_or(|value| value.is_empty())
            && self
                .root
                .join("scripts/macos-agent/prebuilt/MultiCC Agent.app/Contents/MacOS/MultiCCAgent")
                .is_file()
            && macos_agent_build::installed_is_adhoc(&self.app)
        {
            return choose("update", "stable-signature-available");
        }
        let icon_matches = fs::read(icon)
            .ok()
            .zip(fs::read(self.app.join("Contents/Resources/AgentIcon.icns")).ok())
            .is_some_and(|(want, actual)| want == actual);
        if !icon_matches {
            return choose("update", "icon-changed");
        }
        if !self.plist.is_file() {
            return choose("update", "launch-agent-missing");
        }
        choose("skip", "up-to-date")
    }
}

async fn inspect_agent(app: &App, local: bool) -> Value {
    let install = AgentInstall::for_app(app);
    let read = tokio::task::spawn_blocking(move || {
        let mut seen = install.inspect();
        seen["plan"] = install.plan(&seen, false);
        seen
    })
    .await;
    match read {
        Ok(seen) => {
            let mut result = json!({"ok":true,"applicable":true,"local":local});
            result
                .as_object_mut()
                .unwrap()
                .extend(seen.as_object().unwrap().clone());
            result["last"] = app.power.last_install();
            result
        }
        Err(_) => json!({"ok":false,"error":"could not inspect Agent installation"}),
    }
}

async fn replace_agent(app: &App) -> (u16, Value) {
    let install = AgentInstall::for_app(app);
    let prepared = tokio::task::spawn_blocking(move || {
        let lease = provider_store::lock(&install.user_dir.join("agent-install"))?;
        let seen = install.inspect();
        let plan = install.plan(&seen, false);
        let reason = plan["reason"].as_str().unwrap_or_default();
        if reason != "other-owner" {
            return Ok::<_, String>(Err(reason.to_owned()));
        }
        Ok(Ok((
            lease,
            install.script.clone(),
            install.plan(&seen, true),
            seen["replaced"].clone(),
        )))
    })
    .await;
    let (_lease, script, mut result, replaced) = match prepared {
        Ok(Ok(Ok(values))) => values,
        Ok(Ok(Err(reason))) => {
            return (
                409,
                json!({"ok":false,"error":"nothing to replace","reason":reason}),
            )
        }
        _ => {
            return (
                503,
                json!({"ok":false,"error":"Agent installation is busy or unavailable"}),
            )
        }
    };
    match app
        .power
        .exec("/bin/sh", &[&script.to_string_lossy(), "install"], 300000)
        .await
    {
        Ok(_) => {
            result["ok"] = json!(true);
            result["ready"] = json!(false);
            for _ in 0..3 {
                if app.power.agent(&["ping"], 3000).await.is_ok() {
                    result["ready"] = json!(true);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            if result["ready"] == false {
                result["error"] = json!("Agent installed but not responding yet");
            }
        }
        Err(err) if matches!(err.code, JsValue::Number(75.0)) => {
            result = json!({"ok":true,"action":"skip","reason":"signing-unavailable"});
        }
        Err(err) => {
            result["ok"] = json!(false);
            let output = format!("{}\n{}", err.stdout.trim(), err.stderr.trim());
            let tail = output.lines().rev().take(3).collect::<Vec<_>>();
            result["error"] = json!(tail.into_iter().rev().collect::<Vec<_>>().join(" | "));
        }
    }
    result["replaced"] = replaced;
    app.power.record_install(&result);
    (if result["ok"] == true { 200 } else { 500 }, result)
}

pub(super) async fn handle(
    app: &App,
    route: Route,
    ctx: &express::RequestCtx,
    body: &Value,
    local: bool,
) -> Option<Response<Body>> {
    let mac = app.power.available();
    let inactive = || json!({"ok":true,"applicable":false});
    let mut headers: &[(&str, &str)] = &[];
    let (status, reply) = match route {
        Route::DeveloperToolsStatus => (200, developer_status(app).await),
        Route::DeveloperToolsInstall => install_developer_tools(app).await,
        Route::DiskAccess => (200, disk_access(mac)),
        Route::DiskAccessOpen if !mac => (
            400,
            json!({"ok":false,"code":"NOT_APPLICABLE",
            "error":"完全磁盘访问权限是 macOS 专有设置。"}),
        ),
        Route::DiskAccessOpen => open_pane(app, DISK, true).await,
        Route::AgentPermissions | Route::AgentInstall => {
            headers = NO_STORE;
            if !mac {
                (200, inactive())
            } else if route == Route::AgentPermissions {
                (
                    200,
                    permission_status(app, local, agent_status(app, 3000).await),
                )
            } else {
                let state = inspect_agent(app, local).await;
                (if state["ok"] == true { 200 } else { 500 }, state)
            }
        }
        Route::AgentPermissionsOpen
        | Route::AgentPermissionsRestart
        | Route::AgentInstallReplace => {
            if !mac {
                (400, json!({"ok":false,"error":"macOS only"}))
            } else if !local {
                let message = match route {
                    Route::AgentPermissionsOpen => "请在这台 Mac 上打开权限设置。",
                    Route::AgentPermissionsRestart => "请在这台 Mac 上重启 Agent。",
                    _ => "请在这台 Mac 上替换 Agent。",
                };
                (403, json!({"ok":false,"error":message}))
            } else {
                match route {
                    Route::AgentPermissionsOpen => open_permission(app, body).await,
                    Route::AgentPermissionsRestart => restart_agent(app).await,
                    _ => replace_agent(app).await,
                }
            }
        }
        _ => return None,
    };
    Some(express::json(ctx, status, &reply, headers))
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
            std::env::temp_dir().join(format!("multicc-host-signature-{}", std::process::id()));
        let sources = root.join("scripts/macos-agent");
        let app = root.join("installed.app");
        let bin = app.join("Contents/MacOS/MultiCCAgent");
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
        fs::write(resources.join("AgentIcon.icns"), "icon").unwrap();
        fs::write(sources.join("AgentIcon.icns"), "icon").unwrap();
        let link = root.join("agent-link");
        symlink(&bin, &link).unwrap();
        let script = root.join("scripts/install-agent.sh");
        fs::write(&script, "installer").unwrap();
        let plist = root.join("agent.plist");
        fs::write(&plist, "plist").unwrap();
        let install = AgentInstall {
            root: root.clone(),
            home: root.clone(),
            app: app.clone(),
            system_desktop: root.join("desktop.app"),
            user_dir: root.join("state"),
            link,
            plist,
            script,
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
