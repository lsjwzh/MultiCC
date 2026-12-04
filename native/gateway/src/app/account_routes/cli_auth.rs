use std::{
    fs,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use multicc_core::{provider_store, zcode_app_server, zcode_engine};
use serde_json::{json, Value};
use tokio::{io::AsyncReadExt, process::Command};
use url::Url;

use super::{blocking, App, Reply, Route};

const KIMI_MISSING: &str = "Kimi Code 尚未登录。请打开「Kimi 登录」完成浏览器授权，或为会话选择一个带 API Key 的 MultiCC Provider。";

fn string(value: &Value) -> &str {
    value.as_str().unwrap_or_default().trim()
}

fn read(file: &Path) -> Value {
    provider_store::read(file)
        .ok()
        .flatten()
        .unwrap_or_default()
}

fn write(file: &Path, data: &Value) -> Result<(), String> {
    let _lock = provider_store::lock(file)?;
    provider_store::atomic_write(file, data)
}

fn kimi_root(home: &Path) -> PathBuf {
    std::env::var_os("KIMI_CODE_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".kimi-code"))
}

fn kimi_bin() -> std::ffi::OsString {
    std::env::var_os("KIMI_CMD")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "kimi".into())
}

fn kimi_status(home: &Path) -> Value {
    let source = if std::env::var("KIMI_API_KEY").is_ok_and(|key| !key.trim().is_empty()) {
        "env_key"
    } else if fs::read_dir(kimi_root(home).join("credentials"))
        .ok()
        .is_some_and(|entries| {
            entries.flatten().any(|entry| {
                entry.path().extension().is_some_and(|ext| ext == "json")
                    && fs::metadata(entry.path())
                        .is_ok_and(|m| m.is_file() && m.len() <= 1024 * 1024)
                    && fs::read_to_string(entry.path()).is_ok_and(|text| !text.trim().is_empty())
            })
        })
    {
        "credentials"
    } else {
        "none"
    };
    json!({"configured":source!="none","hasKey":source!="none","source":source})
}

fn zcode_default(id: &str) -> Option<&'static str> {
    match id {
        "zai" => Some("https://api.z.ai/api/anthropic"),
        "bigmodel" => Some("https://open.bigmodel.cn/api/anthropic"),
        _ => None,
    }
}

struct Zcode {
    cli: PathBuf,
    desktop: PathBuf,
    personal: PathBuf,
}

impl Zcode {
    fn new(home: &Path) -> Self {
        let base = home.join(".zcode");
        Self {
            cli: base.join("cli/config.json"),
            desktop: base.join("v2/config.json"),
            personal: base.join("v2/provider_config.json"),
        }
    }

    fn desktop_keys(&self) -> Vec<(&'static str, String, String)> {
        let cfg = read(&self.desktop);
        ["zai", "bigmodel"]
            .into_iter()
            .filter_map(|id| {
                let options = &cfg["provider"][format!("builtin:{id}")]["options"];
                let key = string(&options["apiKey"]);
                let base = string(&options["baseURL"]);
                (!key.is_empty()).then(|| {
                    (
                        id,
                        key.to_owned(),
                        if base.is_empty() {
                            zcode_default(id).unwrap_or_default().to_owned()
                        } else {
                            base.to_owned()
                        },
                    )
                })
            })
            .collect()
    }

    fn status(&self) -> (bool, Option<String>, &'static str, Value, Value) {
        let cfg = read(&self.cli);
        let model = cfg["model"].as_str();
        let providers = cfg["provider"].as_object();
        let preferred = model.and_then(|s| s.split_once('/')).map(|(id, _)| id);
        let ids = preferred.into_iter().chain(
            providers
                .into_iter()
                .flat_map(|all| all.keys().map(String::as_str)),
        );
        for id in ids {
            let provider = &cfg["provider"][id];
            if !string(&provider["options"]["apiKey"]).is_empty() {
                return (
                    true,
                    Some(id.into()),
                    "cli_config",
                    provider["kind"].clone(),
                    cfg["model"].clone(),
                );
            }
        }
        if let Some(rule) = rules(&read(&self.personal)).iter().find(|rule| {
            let access = &rule["config"]["access"];
            rule["enabled"] != false
                && (!string(&access["apiKey"]).is_empty() || access["type"] == "zhipu-account")
        }) {
            return (
                true,
                rule["providerId"].as_str().map(str::to_owned),
                "provider_config",
                rule["config"]["api"]["type"].clone(),
                Value::Null,
            );
        }
        (
            false,
            None,
            if providers.is_some() && !self.desktop_keys().is_empty() {
                "desktop_available"
            } else {
                "none"
            },
            Value::Null,
            Value::Null,
        )
    }

    fn cli_config(&self, id: &str, key: &str, base: &str) -> Value {
        let prior = read(&self.cli);
        let prefix = format!("{id}/");
        let model = prior["model"]
            .as_str()
            .filter(|model| model.starts_with(&prefix))
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{prefix}glm-5.2"));
        let models = json!({"glm-5.3":{"id":"glm-5.3"},"glm-5.2":{"id":"glm-5.2"},"glm-5-turbo":{"id":"glm-5-turbo"}});
        json!({"model":model,"provider":{(id):{"kind":"anthropic","options":{"apiKey":key,"baseURL":base},"models":models}}})
    }

    fn save(&self, id: &str, key: &str, base: &str) -> Result<(), String> {
        let default = zcode_default(id).ok_or("invalid ZCode provider")?;
        // Take both locks before computing the merged desktop configuration.
        let _cli_lock = provider_store::lock(&self.cli)?;
        let _personal_lock = provider_store::lock(&self.personal)?;
        let old_cli = provider_store::read(&self.cli)?;
        let next_cli = self.cli_config(id, key, if base.is_empty() { default } else { base });
        let mut personal = provider_store::read(&self.personal)?.filter(|v|v["config"].is_object())
            .unwrap_or_else(||json!({"schemaVersion":1,"config":{"modelConfigRules":{"providerModelRules":[],"manualProviderModelRules":[]}}}));
        let template = if id == "zai" {
            "zai-api"
        } else {
            "bigmodel-api"
        };
        let mut first = json!({"providerId":template,"templateId":template,"config":{"group":"standard-personal","access":{"type":"api-key","apiKey":key}}});
        if !base.is_empty() && base != default {
            first["config"]["api"] = json!({"type":"anthropic-messages","baseUrl":base});
        }
        let mut next = vec![first];
        next.extend(
            rules(&personal)
                .iter()
                .filter(|row| !row.is_null() && row["providerId"] != template)
                .cloned(),
        );
        if !personal["config"]["providerConfigRules"].is_object() {
            personal["config"]["providerConfigRules"] = json!({});
        }
        personal["config"]["providerConfigRules"]["providerRules"] = json!(next);
        provider_store::atomic_write(&self.cli, &next_cli)?;
        if let Err(error) = provider_store::atomic_write(&self.personal, &personal) {
            if let Some(old) = old_cli {
                provider_store::atomic_write(&self.cli, &old)?;
            } else if let Err(error) = fs::remove_file(&self.cli) {
                if error.kind() != std::io::ErrorKind::NotFound {
                    return Err("cannot roll back ZCode CLI configuration".into());
                }
            }
            return Err(error);
        }
        Ok(())
    }
}

fn rules(value: &Value) -> &[Value] {
    value["config"]["providerConfigRules"]["providerRules"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn bounded(value: &str, max: usize) -> Option<String> {
    let clean: String = value
        .chars()
        .map(|c| {
            if matches!(c, '\x00'..='\x1f' | '\x7f') {
                ' '
            } else {
                c
            }
        })
        .collect();
    let result = multicc_core::js::JsString::from(clean.trim()).slice_units(0, max);
    (!result.is_empty()).then(|| result.to_string_lossy())
}

fn zcode_status(home: &Path) -> Value {
    let zcode = Zcode::new(home);
    let (configured, provider, source, kind, model) = zcode.status();
    let kind = kind
        .as_str()
        .filter(|v| matches!(*v, "anthropic" | "openai-compatible" | "openai"));
    json!({"configured":configured,"hasKey":configured,"provider":provider.as_deref().and_then(|v|bounded(v,160)),
        "source":if source=="provider_config" { "none" } else { source },"kind":kind,
        "model":model.as_str().and_then(|v|bounded(v,240))})
}

/// For the bundled third-party CJS engine, use its vendor application runtime.
fn zcode_command() -> Option<Command> {
    let engine = std::env::var("ZCODE_ENGINE")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| zcode_engine::DEFAULT_ENGINE.into());
    let path = Path::new(&engine);
    let script = zcode_app_server::is_zcode_script_path(&engine);
    let mut command = if script {
        let bundle = path
            .ancestors()
            .find(|dir| dir.extension().is_some_and(|ext| ext == "app"))?;
        let executable = bundle.join("Contents/MacOS").join(bundle.file_stem()?);
        if !crate::cli_bin::is_runnable_file(&executable) || !path.is_file() {
            return None;
        }
        let mut command = Command::new(executable);
        command.env("ELECTRON_RUN_AS_NODE", "1").arg(&engine);
        command
    } else {
        if !crate::cli_bin::is_resolved_runnable(path.as_os_str()) {
            return None;
        }
        Command::new(&engine)
    };
    let builtin = zcode_app_server::zcode_builtin_provider_config(&engine);
    if std::env::var_os("ZCODE_BUILTIN_PROVIDER_CONFIG_FILE").is_none() {
        if let Some(config) = builtin {
            command.env("ZCODE_BUILTIN_PROVIDER_CONFIG_FILE", config);
        }
    }
    command
        .arg("login")
        .env_remove("ZCODE_DATA_BASE_DIR")
        .env_remove("ZCODE_SETTINGS");
    Some(command)
}

pub(super) async fn handle(app: &App, route: Route, body: Value) -> Result<Reply, String> {
    use Route::*;
    let home = app.home_dir.clone();
    if matches!(route, KimiAuthLogin | ZcodeAuthLogin) {
        return login(home, route == KimiAuthLogin).await;
    }
    blocking(move || Ok(match route {
        KimiAuthGet => {
            let mut status = kimi_status(&home);
            status["ok"] = json!(true);
            status["loginAvailable"] = json!(crate::cli_bin::is_resolved_runnable(&kimi_bin()));
            (200, status)
        }
        KimiAuthCheck => {
            let status = kimi_status(&home);
            (200, if status["configured"] == true { json!({"ok":true,"source":status["source"]}) } else {
                json!({"ok":false,"code":"configuration_required","message":KIMI_MISSING,
                    "loginAvailable":crate::cli_bin::is_resolved_runnable(&kimi_bin())})
            })
        }
        KimiAuthPut => {
            let key = string(&body["apiKey"]);
            if key.is_empty() { return Ok((400, json!({"error":"apiKey is required"}))); }
            let mut value = json!({"apiKey":key});
            let base = string(&body["baseURL"]);
            if !base.is_empty() { value["baseURL"] = json!(base); }
            if write(&kimi_root(&home).join("credentials/manual.json"), &value).is_ok() {
                (200,json!({"ok":true,"source":"credentials"}))
            } else { (400,json!({"error":"Kimi API Key 配置失败"})) }
        }
        ZcodeAuthGet => {
            let mut status = zcode_status(&home);
            status["desktopProviders"] = json!(Zcode::new(&home).desktop_keys().into_iter()
                .map(|(id,_,_)|json!({"id":id,"hasKey":true})).collect::<Vec<_>>());
            status["loginAvailable"] = json!(zcode_command().is_some());
            (200, status)
        }
        ZcodeAuthSync => {
            let zcode = Zcode::new(&home);
            match zcode.desktop_keys().first() {
                Some((id, key, base)) => {
                    write(&zcode.cli, &zcode.cli_config(id, key, base))?;
                    (200, json!({"ok":true,"synced":true,"provider":id,"hadKey":true}))
                }
                None => (400,json!({"ok":false,"code":"no_desktop_key","message":"未在 ZCode 桌面端配置中检测到 API Key。请先在桌面端设置 API Key，或手动填写。"}))
            }
        }
        ZcodeAuthPut => {
            let provider = string(&body["providerId"]);
            let key = string(&body["apiKey"]);
            if provider.is_empty() || key.is_empty() {
                (400,json!({"error":"providerId and apiKey are required"}))
            } else if Zcode::new(&home).save(provider, key, string(&body["baseURL"])).is_ok() {
                (200,json!({"ok":true,"provider":provider}))
            } else { (400,json!({"error":"invalid ZCode API key configuration"})) }
        }
        ZcodeAuthCheck => {
            let status = zcode_status(&home);
            (200, if status["configured"] == true { json!({"ok":true,"provider":status["provider"],"source":"cli_config"}) } else {
                json!({"ok":false,"code":"configuration_required","message":"ZCode 原生连接尚未配置。请选择 MultiCC Provider，或配置 Z.ai Coding Plan / API Key。"})
            })
        }
        _ => unreachable!("validated CLI auth route"),
    })).await
}

async fn login(home: PathBuf, kimi: bool) -> Result<Reply, String> {
    let spawn = blocking(move || {
        if kimi {
            let bin = kimi_bin();
            if !crate::cli_bin::is_resolved_runnable(&bin) {
                return Ok(None);
            }
            let mut command = Command::new(bin);
            command.arg("login").env_remove("KIMI_CODE_HOME");
            Ok(Some(command))
        } else {
            Ok(zcode_command())
        }
    })
    .await?;
    let Some(mut command) = spawn else {
        return Ok((
            400,
            if kimi {
                json!({"ok":false,"code":"cli_not_found","message":"未找到 kimi CLI。请先安装：npm install -g @moonshot-ai/kimi-code"})
            } else {
                json!({"ok":false,"code":"engine_not_found","message":"ZCode 引擎未安装。请先安装 ZCode 桌面版。"})
            },
        ));
    };
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .kill_on_drop(true)
        .stderr(if kimi { Stdio::piped() } else { Stdio::null() });
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(_) => {
            return Ok((
                500,
                json!({"ok":false,"code":"spawn_error","message":if kimi { "无法启动 kimi login" } else { "无法启动 ZCode 官方登录流程。" }}),
            ))
        }
    };
    let mut opened = false;
    let mut stderr = child.stderr.take();
    let mut buf = [0; 2048];
    let mut tail = String::new();
    let start = tokio::time::Instant::now();
    let deadline = start + Duration::from_secs(300);
    let exit = loop {
        tokio::select! {
            status = child.wait() => break status.ok(),
            _ = tokio::time::sleep_until(deadline) => {
                let _ = child.kill().await;
                let mut response = json!({"ok":false,"code":"login_timeout","message":"登录已启动但超时未完成。如果浏览器已打开，请在浏览器中完成授权。"});
                if kimi { response["browserOpened"] = json!(opened); }
                return Ok((200, response));
            }
            read = async {
                match stderr.as_mut() {
                    Some(pipe) => pipe.read(&mut buf).await.ok(),
                    None => std::future::pending().await,
                }
            } => {
                match read {
                    Some(n) if n > 0 && !opened && start.elapsed() < Duration::from_secs(30) => {
                        tail.push_str(&String::from_utf8_lossy(&buf[..n]));
                        if tail.len() > 8192 {
                            let first = tail.len() - 8192;
                            let boundary = (first..tail.len()).find(|i| tail.is_char_boundary(*i)).unwrap_or(first);
                            tail.drain(..boundary);
                        }
                        if let Some(url) = verification_url(&tail) {
                            opened = open_browser(&url).await;
                        }
                    }
                    Some(n) if n > 0 => {}
                    _ => { stderr = None; }
                }
            }
        }
    };
    if !exit.as_ref().is_some_and(std::process::ExitStatus::success) {
        return Ok((
            200,
            json!({"ok":false,"code":"login_failed","exitCode":exit.and_then(|s|s.code()),
            "message":if kimi { "Kimi 登录失败，请重试或在浏览器中手动完成授权。" } else { "ZCode 登录失败。" }}),
        ));
    }
    let mut status = blocking(move || {
        Ok(if kimi {
            kimi_status(&home)
        } else {
            zcode_status(&home)
        })
    })
    .await?;
    status["ok"] = json!(true);
    status["code"] = json!("login_success");
    if kimi {
        status["browserOpened"] = json!(opened);
    }
    Ok((200, status))
}

fn verification_url(text: &str) -> Option<Url> {
    let (_, rest) = text.rsplit_once("Kimi device login:")?;
    let candidate = rest.trim_start();
    let end = candidate.find(char::is_whitespace)?;
    let token = &candidate[..end];
    let url = Url::parse(token).ok()?;
    (url.scheme() == "https"
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none())
    .then_some(url)
}

async fn open_browser(url: &Url) -> bool {
    let mut cmd = if cfg!(target_os = "macos") {
        let mut cmd = Command::new("/usr/bin/open");
        cmd.arg(url.as_str());
        cmd
    } else if cfg!(target_os = "windows") {
        let mut cmd = Command::new("rundll32.exe");
        cmd.args(["url.dll,FileProtocolHandler", url.as_str()]);
        cmd
    } else {
        let mut cmd = Command::new("xdg-open");
        cmd.arg(url.as_str());
        cmd
    };
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    tokio::time::timeout(Duration::from_secs(5), cmd.status())
        .await
        .is_ok_and(|s| s.is_ok_and(|s| s.success()))
}
