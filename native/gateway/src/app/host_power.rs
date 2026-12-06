//! Native power policy. launchd and MultiCC Agent retain their existing system
//! and desktop responsibilities; the gateway owns consent and the battery timer.
use super::{express, App};
use axum::{body::Body, http::Response};
use multicc_core::{host_ops_routes::Route, http_gate::error_dto, macos_power, state_file};
use serde_json::{json, Value};
use std::{
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::{self, Instant};

const INTERVAL: Duration = Duration::from_secs(60);
const TRIGGER: f64 = 5.0;
const REARM: f64 = 8.0;
const INTENT: &str = "/Library/Application Support/multicc/power-intent";
const PLIST: &str = "/Library/LaunchDaemons/com.multicc.powerd.plist";
const PERMISSION_MESSAGE: &str = "请先在这台 Mac 的系统设置中，为 MultiCC Agent 开启辅助功能和屏幕录制权限；这两项是自动解锁的前置条件。";

pub(crate) struct Power {
    home: PathBuf,
    package: PathBuf,
    fixture: Option<PathBuf>,
    guard: Mutex<Value>,
    last_install: Mutex<Value>,
}

fn override_path(name: &str, fallback: impl FnOnce() -> PathBuf) -> PathBuf {
    std::env::var_os(name)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(fallback)
}

impl Power {
    pub(super) fn new(home: &Path, package: &Path) -> Self {
        let fixture = (cfg!(unix)
            && std::env::var("MULTICC_GATEWAY_TEST_ROUTES").as_deref() == Ok("1"))
        .then(|| std::env::var_os("MULTICC_POWER_FIXTURE_DIR").map(PathBuf::from))
        .flatten()
        .map(|path| package.join(path));
        Self {
            home: home.to_owned(),
            package: package.to_owned(),
            fixture,
            guard: Mutex::new(json!({
                "running":false,"intervalMs":0,"thresholds":{"trigger":0,"rearm":0},
                "sleepPrevention":false,"latched":false,"triggerCount":0,"lastCheckTs":0,
                "lastBattery":null,"lastSleepResult":null,"error":null
            })),
            last_install: Mutex::new(Value::Null),
        }
    }

    pub(super) fn available(&self) -> bool {
        cfg!(target_os = "macos") || self.fixture.is_some()
    }

    pub(super) fn fixture_active(&self) -> bool {
        self.fixture.is_some()
    }

    pub(super) fn fixture_dir(&self) -> Option<&Path> {
        self.fixture.as_deref()
    }

    fn preferences(&self) -> PathBuf {
        self.fixture
            .as_ref()
            .map(|p| p.join("agent"))
            .unwrap_or_else(|| {
                override_path("MULTICC_AGENT_DIR", || self.home.join(".multicc/agent"))
            })
            .join("power-settings.json")
    }

    async fn read_preference(&self, legacy: bool) -> io::Result<bool> {
        match tokio::fs::read(self.preferences()).await {
            Ok(bytes) => serde_json::from_slice::<Value>(&bytes)?
                .get("autoUnlock")
                .and_then(Value::as_bool)
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "invalid power preferences")
                }),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(legacy),
            Err(e) => Err(e),
        }
    }

    async fn write_preference(&self, enabled: bool) -> Result<(), Failure> {
        let path = self.preferences();
        tokio::task::spawn_blocking(move || {
            state_file::write_text_atomic(
                &path,
                &format!("{}\n", json!({"autoUnlock":enabled})),
                0o600,
                0o700,
            )
        })
        .await
        .map_err(|_| Failure::Internal)?
        .map_err(|_| Failure::Internal)
    }

    fn intent_path(&self) -> PathBuf {
        self.fixture
            .as_ref()
            .map_or_else(|| PathBuf::from(INTENT), |p| p.join("power-intent"))
    }

    async fn intent(&self) -> bool {
        tokio::fs::read_to_string(self.intent_path())
            .await
            .is_ok_and(|text| multicc_core::js::js_trim(&text) == "on")
    }

    fn tool(&self, file: &str) -> PathBuf {
        if let Some(dir) = &self.fixture {
            return dir.join(file.rsplit('/').next().expect("tool basename"));
        }
        if file == "multicc-agent" {
            return override_path("MULTICC_AGENT_BIN", || {
                self.home.join(".multicc/bin/multicc-agent")
            });
        }
        PathBuf::from(file)
    }

    // CommandFailure keeps both 1 MiB streams inline for diagnostics
    #[allow(clippy::result_large_err)]
    pub(super) async fn exec(
        &self,
        file: &str,
        args: &[&str],
        timeout: u64,
    ) -> Result<String, macos_power::CommandFailure> {
        let path = self.tool(file);
        let args = args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
        macos_power::run_command(&path.to_string_lossy(), &args, timeout).await
    }

    #[allow(clippy::result_large_err)] // CommandFailure keeps both 1 MiB streams inline
    async fn observed(&self) -> Result<bool, macos_power::CommandFailure> {
        self.exec("/usr/bin/pmset", &["-g"], 5000)
            .await
            .map(|text| macos_power::sleep_disabled(&text))
    }

    async fn account(&self) -> Result<String, Failure> {
        if self.fixture.is_some() {
            return Ok("multicc-fixture".into());
        }
        if let Ok(user) = std::env::var("USER") {
            if !user.is_empty() {
                return Ok(user);
            }
        }
        self.exec("/usr/bin/id", &["-un"], 3000)
            .await
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|user| !user.is_empty())
            .ok_or(Failure::Internal)
    }

    async fn keychain(&self, action: Keychain<'_>) -> Result<bool, Failure> {
        if !self.available() {
            return Ok(false);
        }
        let user = self.account().await?;
        let app = self.agent_app();
        let mut args = match action {
            Keychain::Find => vec!["find-generic-password"],
            Keychain::Set(_) => vec!["add-generic-password", "-U"],
            Keychain::Clear => vec!["delete-generic-password"],
        };
        args.extend(["-s", "com.multicc.agent.unlock", "-a", &user]);
        let app = app.to_string_lossy();
        if let Keychain::Set(password) = action {
            args.extend(["-T", &app, "-w", password]);
        }
        // Never forward command diagnostics from this operation, including argv.
        let reply = self.exec("/usr/bin/security", &args, 8000).await;
        match reply {
            Ok(_) => Ok(true),
            Err(err)
                if !matches!(action, Keychain::Set(_))
                    && matches!(err.code, multicc_core::js::JsValue::Number(44.0)) =>
            {
                Ok(false)
            }
            Err(_) => Err(Failure::Internal),
        }
    }

    pub(super) fn agent_app(&self) -> PathBuf {
        self.fixture
            .as_ref()
            .map(|p| p.join("MultiCC Agent.app"))
            .unwrap_or_else(|| {
                override_path("MULTICC_AGENT_APP", || {
                    "/Applications/MultiCC Agent.app".into()
                })
            })
    }

    pub(super) fn last_install(&self) -> Value {
        self.last_install
            .lock()
            .expect("Agent installation status")
            .clone()
    }

    pub(super) fn record_install(&self, result: &Value) {
        let mut value = result.clone();
        value["at"] =
            json!(chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
        *self.last_install.lock().expect("Agent installation status") = value;
    }

    pub(super) async fn agent(&self, args: &[&str], timeout: u64) -> Result<Value, Value> {
        match self.exec("multicc-agent", args, timeout).await {
            Ok(text) => serde_json::from_str(&text).map_err(|_| unavailable("bad-reply")),
            Err(err) if args.first() == Some(&"probe-unlock") && !err.stdout.is_empty() => {
                serde_json::from_str(&err.stdout).map_err(|_| unavailable("bad-reply"))
            }
            Err(err) => Err(unavailable(match &err.code {
                multicc_core::js::JsValue::String(code) if code == "EACCES" => {
                    "agent-not-executable"
                }
                multicc_core::js::JsValue::String(code) if code == "ENOENT" => {
                    "agent-not-installed"
                }
                _ => "agent-error",
            })),
        }
    }

    async fn permissions(&self) -> Value {
        match self.agent(&["status"], 3000).await {
            Ok(data) => agent_permissions(&data),
            Err(detail) => detail,
        }
    }

    async fn authorization(&self, ui: bool) -> Value {
        let permissions = self.permissions().await;
        if permissions["state"] != "authorized" {
            return permissions;
        }
        let mut args = vec!["probe-unlock", "8"];
        if ui {
            args.push("--allow-ui");
        }
        match self.agent(&args, 10000).await {
            Ok(value) if value["authorized"] == true && value["powerProtocol"] == 1 => {
                json!({"state":"authorized"})
            }
            Ok(value) if value["authorized"] == true => unavailable("agent-update-required"),
            Ok(value) => match value["reason"].as_str() {
                Some("no-password") => json!({"state":"no-password"}),
                Some("waiting-for-user") => json!({"state":"waiting-for-user"}),
                Some(reason) => unavailable(reason),
                None => unavailable(value["error"].as_str().unwrap_or("agent-error")),
            },
            Err(detail) => detail,
        }
    }

    pub(super) async fn settings(&self, can_edit: bool) -> Result<Value, ()> {
        if !self.available() {
            return Ok(json!({"available":false,"enabled":false}));
        }
        let (observed, enabled, password) = tokio::join!(
            self.observed(),
            self.intent(),
            self.keychain(Keychain::Find),
        );
        let observed = observed.map_err(|_| ())?;
        let mut unlock =
            json!({"available":true,"set":false,"canEdit":can_edit,"error":"read-failed"});
        if let Ok(set) = password {
            if let Ok(requested) = self.read_preference(set).await {
                let active = set && (requested || enabled);
                unlock = json!({"available":true,"set":set,"canEdit":can_edit,
                    "requested":requested,"enabled":active,"requiredByLid":enabled});
                if active {
                    let authorization = self.permissions().await;
                    if authorization["state"] != "authorized" {
                        unlock["enabled"] = json!(false);
                        unlock["authorization"] = authorization;
                    }
                }
            }
        }
        Ok(
            json!({"available":true,"enabled":enabled,"systemSleepDisabled":observed,
            "batteryGuard":self.guard.lock().expect("battery guard state").clone(),"unlockPassword":unlock}),
        )
    }

    async fn require_unlock(&self) -> Result<(), Failure> {
        if !self.keychain(Keychain::Find).await? {
            return Err(Failure::conflict(
                "unlock_setup_required",
                "请先在这台 Mac 的全局设置中保存登录密码，再开启此功能。",
            ));
        }
        let authorization = self.authorization(false).await;
        if authorization["state"] == "authorized" {
            return Ok(());
        }
        let code = if authorization["state"] == "permissions-required" {
            "unlock_permissions_required"
        } else {
            "unlock_authorization_required"
        };
        let message = authorization["message"].as_str().unwrap_or_else(|| {
            match authorization["detail"].as_str() {
                Some("agent-not-executable") => "MultiCC Agent 的安装不完整（程序没有执行权限）。请在这台 Mac 上重启 MultiCC，它会自动修好。",
                Some("agent-not-installed") => "这台 Mac 上还没装 MultiCC Agent。请重启 MultiCC，它会自动装好。",
                Some("agent-update-required") => "MultiCC Agent 需要随 MultiCC 一起更新，请重启 MultiCC。",
                _ => "自动解锁尚未准备好，请在这台 Mac 的全局设置中点击「检查授权」。",
            }
        });
        Err(Failure::Reply(
            409,
            json!({"code":code,"authorization":authorization,"error":message}),
        ))
    }

    async fn set_lid(&self, enabled: bool) -> Result<(), Failure> {
        let intent = self.intent_path();
        let plist = self
            .fixture
            .as_ref()
            .map_or_else(|| PathBuf::from(PLIST), |p| p.join("powerd.plist"));
        let check_path = intent.clone();
        let writable = tokio::task::spawn_blocking(move || can_write_intent(&plist, &check_path))
            .await
            .map_err(|_| Failure::Internal)?;
        // A failed bootstrap can leave a readable plist and a writable intent.
        let installed = writable
            && (self.fixture.is_some()
                || self
                    .exec(
                        "/bin/launchctl",
                        &["print", "system/com.multicc.powerd"],
                        5000,
                    )
                    .await
                    .is_ok());
        if installed {
            // launchd owns the directory and watches the existing intent inode.
            tokio::fs::write(intent, if enabled { "on\n" } else { "off\n" })
                .await
                .map_err(|_| Failure::Internal)?;
        } else {
            if self.fixture.is_some() {
                return Err(Failure::domain(
                    "power_component_missing",
                    "电源组件缺失，请更新 MultiCC 后重试。",
                ));
            }
            let scripts = self.package.join("scripts");
            let installer = scripts.join("install-powerd.sh");
            let helper = scripts.join("multicc-powerd.sh");
            let (installer_exists, helper_exists) = tokio::join!(
                tokio::fs::try_exists(&installer),
                tokio::fs::try_exists(&helper)
            );
            if !installer_exists.unwrap_or(false) || !helper_exists.unwrap_or(false) {
                return Err(Failure::domain(
                    "power_component_missing",
                    "电源组件缺失，请更新 MultiCC 后重试。",
                ));
            }
            let user = self.account().await?;
            let shell = macos_power::install_command(enabled, &installer.to_string_lossy(), &user);
            let script = macos_power::authorization_script(&shell);
            if let Err(error) = self
                .exec("/usr/bin/osascript", &["-e", &script], 120000)
                .await
            {
                let (code, message) = lid_install_error(&error.stderr);
                if code != "power_authorization_cancelled" {
                    let detail = error.stderr.trim().chars().take(600).collect::<String>();
                    eprintln!(
                        "[macos-power] {code}: status={:?} stderr={detail:?}",
                        error.code
                    );
                }
                return Err(Failure::domain(code, message));
            }
        }
        if installed && !enabled {
            return Ok(());
        }
        let deadline = Instant::now()
            + if installed {
                Duration::from_secs(18)
            } else {
                Duration::ZERO
            };
        loop {
            if self.observed().await.map_err(|_| Failure::Internal)? == enabled {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(Failure::domain(
                    "power_application_pending",
                    "设置已保存，但系统尚未生效，请稍后刷新状态。",
                ));
            }
            time::sleep(Duration::from_millis(250)).await;
        }
    }

    async fn write(&self, route: Route, body: &Value, local: bool) -> Result<Value, Failure> {
        if matches!(route, Route::SettingsPower | Route::SettingsPowerAutoUnlock) {
            if !self.available() {
                return Err(Failure::bad(400, "This setting is only available on macOS"));
            }
            let enabled = body["enabled"]
                .as_bool()
                .ok_or_else(|| Failure::bad(400, "enabled must be a boolean"))?;
            match route {
                Route::SettingsPower => {
                    if enabled {
                        self.require_unlock().await?;
                    }
                    self.set_lid(enabled).await?;
                }
                Route::SettingsPowerAutoUnlock => {
                    self.observed().await.map_err(|_| Failure::Internal)?;
                    if !enabled && self.intent().await {
                        return Err(Failure::bad(
                            409,
                            "关盖运行需要自动解锁。请先关闭「关盖运行」。",
                        ));
                    }
                    if enabled {
                        self.require_unlock().await?;
                    } else if !self
                        .agent(&["ping"], 3000)
                        .await
                        .is_ok_and(|v| v["powerProtocol"] == 1)
                    {
                        return Err(Failure::bad(
                            409,
                            "MultiCC Agent 尚未更新或未启动，请在这台 Mac 上重启 MultiCC 后再试。",
                        ));
                    }
                    self.write_preference(enabled).await?;
                }
                _ => unreachable!(),
            }
            let settings = self.settings(local).await.map_err(|_| Failure::Internal)?;
            let mut reply = json!({"ok":true});
            reply
                .as_object_mut()
                .unwrap()
                .extend(settings.as_object().unwrap().clone());
            return Ok(reply);
        }
        if !local {
            return Err(Failure::bad(
                403,
                if route == Route::SettingsPowerUnlockPasswordAuthorize {
                    "仅可在本机检查授权"
                } else {
                    "请在这台 Mac 上打开全局设置，保存登录密码。"
                },
            ));
        }
        if route == Route::SettingsPowerUnlockPasswordAuthorize {
            let auth = if self.keychain(Keychain::Find).await? {
                self.authorization(true).await
            } else {
                json!({"state":"no-password"})
            };
            return Ok(json!({"ok":true,"authorization":auth}));
        }
        if !self.available() {
            return Err(Failure::bad(400, "This setting is only available on macOS"));
        }
        if route == Route::SettingsPowerUnlockPasswordClear {
            self.observed().await.map_err(|_| Failure::Internal)?;
            if self.intent().await {
                return Err(Failure::bad(
                    409,
                    "请先关闭「关盖运行」，再删除已保存的密码。",
                ));
            }
            self.write_preference(false).await?;
            self.keychain(Keychain::Clear).await?;
            return Ok(json!({"ok":true,"set":false}));
        }
        let password = body["password"]
            .as_str()
            .filter(|p| !p.is_empty())
            .ok_or_else(|| Failure::bad(400, "password is required"))?;
        if password.encode_utf16().count() > 2048 {
            return Err(Failure::bad(400, "password is too long"));
        }
        let previous = self.keychain(Keychain::Find).await?;
        let preference = self
            .read_preference(previous)
            .await
            .map_err(|_| Failure::Internal)?;
        self.write_preference(preference).await?;
        self.keychain(Keychain::Set(password)).await?;
        Ok(json!({"ok":true,"set":true,"authorization":self.authorization(true).await}))
    }

    async fn sleep(&self) -> Value {
        let mut errors = Vec::new();
        for (method, file, args) in [
            ("pmset", "/usr/bin/pmset", &["sleepnow"][..]),
            (
                "system-events",
                "/usr/bin/osascript",
                &["-e", "tell application \"System Events\" to sleep"],
            ),
            (
                "finder",
                "/usr/bin/osascript",
                &["-e", "tell application \"Finder\" to sleep"],
            ),
        ] {
            match self.exec(file, args, 15000).await {
                Ok(_) => return json!({"ok":true,"method":method}),
                Err(err) => errors.push(format!("{method}: {}", err.message)),
            }
        }
        json!({"ok":false,"errors":errors})
    }

    // CommandFailure keeps both 1 MiB streams inline for diagnostics
    #[allow(clippy::result_large_err)]
    async fn tick(&self) {
        let (battery, observed) = tokio::join!(
            self.exec("/usr/bin/pmset", &["-g", "batt"], 5000),
            self.observed()
        );
        let (battery, observed) = match battery.and_then(|b| observed.map(|o| (b, o))) {
            Ok(sample) => sample,
            Err(error) => {
                self.guard.lock().expect("battery guard state")["error"] = json!(error.message);
                return;
            }
        };
        let (source, percent) = macos_power::battery(&battery);
        let trigger = {
            let mut status = self.guard.lock().expect("battery guard state");
            status["lastCheckTs"] = json!(chrono::Utc::now().timestamp_millis());
            status["lastBattery"] = json!({"source":source,"percent":percent});
            status["sleepPrevention"] = json!(observed);
            status["error"] = Value::Null;
            let (Some(source), Some(percent)) = (source, percent) else {
                return;
            };
            if status["latched"] == true && (source == "ac" || percent >= REARM || !observed) {
                status["latched"] = json!(false);
            }
            status["latched"] == false && observed && source == "battery" && percent <= TRIGGER
        };
        if trigger {
            let result = self.sleep().await;
            let mut state = self.guard.lock().expect("battery guard state");
            state["latched"] = json!(true);
            state["triggerCount"] = json!(state["triggerCount"].as_u64().unwrap_or(0) + 1);
            state["lastSleepResult"] = result;
        }
    }

    pub(crate) async fn start(
        self: &Arc<Self>,
    ) -> Option<(
        tokio::sync::oneshot::Sender<()>,
        tokio::task::JoinHandle<()>,
    )> {
        if !self.available() {
            return None;
        }
        let path = self.preferences().with_file_name("battery-guard");
        let owner = tokio::task::spawn_blocking(move || multicc_core::provider_store::lock(&path))
            .await
            .ok()?
            .ok()?;
        let interval = if self.fixture.is_some() {
            Duration::from_secs(1)
        } else {
            INTERVAL
        };
        {
            let mut state = self.guard.lock().expect("battery guard state");
            state["running"] = json!(true);
            state["intervalMs"] = json!(interval.as_millis() as u64);
            state["thresholds"] = json!({"trigger":TRIGGER,"rearm":REARM});
        }
        let (stop, mut stopped) = tokio::sync::oneshot::channel();
        let power = self.clone();
        let worker = tokio::spawn(async move {
            let _owner = owner;
            let mut ticks = time::interval(interval);
            ticks.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
            loop {
                // Dropping a pending probe terminates its child through
                // run_command's kill-on-drop. Never schedule another sample.
                tokio::select! {
                    biased;
                    _ = &mut stopped => break,
                    _ = ticks.tick() => {
                        tokio::select! {
                            biased;
                            _ = &mut stopped => break,
                            _ = power.tick() => {}
                        }
                    }
                }
            }
            power.guard.lock().expect("battery guard state")["running"] = json!(false);
        });
        Some((stop, worker))
    }
}

#[derive(Clone, Copy)]
enum Keychain<'a> {
    Find,
    Set(&'a str),
    Clear,
}

fn lid_install_error(stderr: &str) -> (&'static str, &'static str) {
    use macos_power::PowerInstallStep;

    match PowerInstallStep::from_stderr(stderr) {
        Some(PowerInstallStep::Helper) => (
            "power_helper_install_failed",
            "已取得管理员授权，但未能安装或启动关盖运行助手。请查看这台 Mac 的 MultiCC 日志。",
        ),
        Some(PowerInstallStep::Intent) => (
            "power_intent_write_failed",
            "关盖运行助手已安装，但未能保存电源设置。请查看这台 Mac 的 MultiCC 日志。",
        ),
        Some(PowerInstallStep::Pmset) => (
            "power_pmset_failed",
            "设置已保存，但 macOS 的电源命令执行失败。请刷新状态确认是否生效。",
        ),
        None if stderr.contains("(-128)")
            || stderr.to_ascii_lowercase().contains("user canceled") =>
        {
            ("power_authorization_cancelled", "已取消授权，设置未完成。")
        }
        None => (
            "power_authorization_failed",
            "未能完成系统授权。请在这台 Mac 的桌面上用管理员账户确认 macOS 授权弹窗。",
        ),
    }
}

enum Failure {
    Reply(u16, Value),
    Domain(&'static str, &'static str),
    Internal,
}

impl Failure {
    fn bad(status: u16, error: &str) -> Self {
        Self::Reply(status, json!({"error":error}))
    }

    fn conflict(code: &str, error: &str) -> Self {
        Self::Reply(409, json!({"code":code,"error":error}))
    }

    fn domain(code: &'static str, message: &'static str) -> Self {
        Self::Domain(code, message)
    }
}

#[cfg(unix)]
fn can_write_intent(plist: &Path, intent: &Path) -> bool {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let access = |path: &Path, mode| {
        CString::new(path.as_os_str().as_bytes()).is_ok_and(|name| {
            // SAFETY: name is a live, NUL-terminated path.
            unsafe { libc::access(name.as_ptr(), mode) == 0 }
        })
    };
    access(plist, libc::R_OK) && access(intent, libc::W_OK)
}

#[cfg(not(unix))]
fn can_write_intent(_plist: &Path, _intent: &Path) -> bool {
    false
}

fn unavailable(detail: &str) -> Value {
    json!({"state":"unavailable","detail":detail})
}

fn agent_permissions(data: &Value) -> Value {
    if data["ok"] != true {
        return unavailable("bad-reply");
    }
    let accessibility = data["accessibility"] == true;
    let screen = data["screenRecording"] == true;
    if accessibility && screen {
        return json!({"state":"authorized"});
    }
    json!({"state":"permissions-required","permissions":{"accessibility":accessibility,
        "screenRecording":screen},"message":PERMISSION_MESSAGE})
}

pub(super) async fn handle(
    app: &App,
    route: Route,
    ctx: &express::RequestCtx,
    body: &Value,
    local: bool,
) -> Option<Response<Body>> {
    if !matches!(
        route,
        Route::SettingsPower
            | Route::SettingsPowerAutoUnlock
            | Route::SettingsPowerUnlockPasswordSet
            | Route::SettingsPowerUnlockPasswordClear
            | Route::SettingsPowerUnlockPasswordAuthorize
    ) {
        return None;
    }
    Some(match app.power.write(route, body, local).await {
        Ok(answer) => express::json(ctx, 200, &answer, &[]),
        Err(Failure::Reply(status, answer)) => express::json(ctx, status, &answer, &[]),
        Err(Failure::Domain(code, message)) => {
            express::json(ctx, 409, &error_dto(code, message, &[], &ctx.ids), &[])
        }
        Err(Failure::Internal) => express::json(
            ctx,
            500,
            &error_dto("internal_error", "internal_error", &[], &ctx.ids),
            &[],
        ),
    })
}

#[cfg(test)]
mod install_tests {
    use super::lid_install_error;

    #[test]
    fn distinguishes_authorization_from_privileged_command_failure() {
        for (stderr, code) in [
            ("User canceled. (-128)", "power_authorization_cancelled"),
            (
                "authorization denied (-60005)",
                "power_authorization_failed",
            ),
            (
                "launchctl bootstrap failed\nmulticc-powerd-failed:helper (1)",
                "power_helper_install_failed",
            ),
            (
                "multicc-powerd-failed:intent (1)",
                "power_intent_write_failed",
            ),
            ("multicc-powerd-failed:pmset (1)", "power_pmset_failed"),
        ] {
            assert_eq!(lid_install_error(stderr).0, code);
        }
    }
}
