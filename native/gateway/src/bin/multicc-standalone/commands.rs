use super::{bundle_resources, manifest, read_optional, Args, Layout, Result};
use multicc_core::{
    dotenv,
    restart_process::{wait_for_exit, ProcessObserver},
};
use serde_json::{json, Value};
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

fn write_private(path: &Path, text: &str) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()
}

pub fn config(layout: &Layout, args: &Args) -> Result<u8> {
    let file = layout.config();
    let rest: Vec<_> = args.rest.iter().map(String::as_str).collect();
    match rest.as_slice() {
        [] | ["path"] => println!("{}", file.display()),
        ["list"] => {
            for (key, value) in read_optional(&file)?.lines().filter_map(dotenv::parse_line) {
                let secret = ["TOKEN", "SECRET", "PASSWORD", "KEY"]
                    .iter()
                    .any(|name| key.to_ascii_uppercase().contains(name));
                println!("{key}={}", if secret { "********" } else { value });
            }
        }
        ["get", key] => {
            let config = read_optional(&file)?;
            let value = config
                .lines()
                .filter_map(dotenv::parse_line)
                .find_map(|(name, value)| (name == *key).then_some(value));
            let Some(value) = value.filter(|v| !v.is_empty()) else {
                return Ok(1);
            };
            println!("{value}");
        }
        ["set", key, value] => edit_config(layout, key, Some(value))?,
        ["unset", key] => edit_config(layout, key, None)?,
        _ => {
            return Err(
                "usage: multicc config get <KEY> | set <KEY> <VALUE> | unset <KEY> | list | path"
                    .into(),
            )
        }
    }
    Ok(0)
}

fn edit_config(layout: &Layout, key: &str, value: Option<&str>) -> Result<()> {
    if key.is_empty()
        || key.contains(['\n', '\r', '\0', '=', '#'])
        || key.trim() != key
        || value.is_some_and(|v| v.contains(['\n', '\r', '\0']))
    {
        return Err("invalid environment assignment".into());
    }
    if key == "PORT" && value.is_some_and(|v| v.parse::<u16>().ok().filter(|p| *p > 0).is_none()) {
        return Err("invalid PORT, expected 1–65535".into());
    }
    fs::create_dir_all(&layout.user_data)?;
    let path = layout.config();
    let guard = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(layout.user_data.join("multicc.env.lock"))?;
    guard.lock()?;
    let mut output = String::new();
    for line in read_optional(&path)?.lines() {
        let replace = dotenv::parse_line(line)
            .is_some_and(|(name, _)| name == key || (key == "PORT" && name == "PORT_PINNED"));
        if !replace {
            output.push_str(line);
            output.push('\n');
        }
    }
    if let Some(value) = value {
        output.push_str(&format!("{key}={value}\n"));
        if key == "PORT" {
            output.push_str("PORT_PINNED=1\n");
        }
    }
    let staging = path.with_extension(format!("tmp-{}", std::process::id()));
    write_private(&staging, &output)?;
    if let Err(error) = fs::rename(&staging, &path) {
        let _ = fs::remove_file(&staging);
        return Err(error.into());
    }
    Ok(())
}

pub fn log(layout: &Layout, args: &Args) -> Result<u8> {
    use std::io::{BufRead, BufReader, Seek, SeekFrom};
    let logs = layout.logs();
    let path = ["server.log", "standalone.log", "multicc.log"]
        .into_iter()
        .map(|name| logs.join(name))
        .find(|path| path.is_file())
        .unwrap_or_else(|| logs.join("server.log"));
    let lines = args.lines.unwrap_or(40);
    let mut file = fs::File::open(path)?;
    let length = file.metadata()?.len();
    // Locate the last n lines in blocks without loading a long-running log
    // into memory.
    let mut position = length;
    let mut remaining = lines.saturating_add(1);
    if lines > 0 {
        let mut block = [0_u8; 8192];
        while position > 0 {
            let count = position.min(block.len() as u64) as usize;
            position -= count as u64;
            file.seek(SeekFrom::Start(position))?;
            io::Read::read_exact(&mut file, &mut block[..count])?;
            let mut found = false;
            for index in (0..count).rev() {
                if block[index] == b'\n' {
                    remaining -= 1;
                    if remaining == 0 {
                        position += (index + 1) as u64;
                        found = true;
                        break;
                    }
                }
            }
            if found {
                break;
            }
        }
    }
    file.seek(SeekFrom::Start(position))?;
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? > 0 {
            io::stdout().write_all(&line)?;
        } else if args.follow {
            std::thread::sleep(Duration::from_millis(300));
        } else {
            return Ok(0);
        }
    }
}

fn service_unit(layout: &Layout) -> PathBuf {
    if cfg!(target_os = "macos") {
        return layout
            .home
            .join("Library/LaunchAgents/com.multicc.server.plist");
    }
    if cfg!(windows) {
        return super::env_path("APPDATA")
            .unwrap_or_else(|| layout.home.join("AppData/Roaming"))
            .join("Microsoft/Windows/Start Menu/Programs/Startup/MultiCC.vbs");
    }
    super::env_path("XDG_CONFIG_HOME")
        .unwrap_or_else(|| layout.home.join(".config"))
        .join("systemd/user/multicc.service")
}

fn xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn systemd_quote(text: &str) -> String {
    format!(
        "\"{}\"",
        text.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n")
            .replace('\r', "\\r")
            .replace('%', "%%")
            .replace('$', "$$")
    )
}

pub fn service(layout: &Layout, args: &Args) -> Result<u8> {
    let unit = service_unit(layout);
    let action = args.rest.first().map(String::as_str).unwrap_or("status");
    let code = |status: std::process::ExitStatus| if status.success() { 0 } else { 1 };
    match action {
        "status" if !unit.is_file() => {
            println!("Auto-start is not installed.");
            Ok(1)
        }
        "status" if cfg!(target_os = "macos") => {
            let result = Command::new("launchctl")
                .args(["list", "com.multicc.server"])
                .output()?;
            println!("Auto-start configuration at {}", unit.display());
            Ok(code(result.status))
        }
        "status" if cfg!(windows) => {
            println!("Auto-start installed at {}", unit.display());
            Ok(0)
        }
        "status" => Ok(code(
            Command::new("systemctl")
                .args(["--user", "is-enabled", "multicc"])
                .status()?,
        )),
        "uninstall" => {
            if cfg!(target_os = "macos") {
                let _ = Command::new("launchctl").arg("unload").arg(&unit).status();
            } else if !cfg!(windows) {
                let _ = Command::new("systemctl")
                    .args(["--user", "disable", "--now", "multicc"])
                    .status();
            }
            if unit.exists() {
                fs::remove_file(&unit)?;
            }
            Ok(0)
        }
        "install" | "__write" => {
            let load = action == "install";
            fs::create_dir_all(unit.parent().ok_or("invalid service location")?)?;
            fs::create_dir_all(layout.logs())?;
            let exe = layout.exe.to_string_lossy();
            let data = layout.user_data.to_string_lossy();
            if cfg!(target_os = "macos") {
                if load {
                    let _ = Command::new("launchctl").arg("unload").arg(&unit).status();
                }
                let stdout = layout.logs().join("service.log");
                let stderr = layout.logs().join("service-error.log");
                fs::write(
                    &unit,
                    format!(
                        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>com.multicc.server</string>
<key>ProgramArguments</key><array><string>{}</string><string>start</string><string>-f</string><string>--no-open</string><string>--data</string><string>{}</string></array>
<key>RunAtLoad</key><true/><key>KeepAlive</key><true/>
<key>StandardOutPath</key><string>{}</string><key>StandardErrorPath</key><string>{}</string>
<key>EnvironmentVariables</key><dict><key>PATH</key><string>/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin</string><key>MULTICC_SERVICE</key><string>1</string></dict>
</dict></plist>
"#,
                        xml(&exe),
                        xml(&data),
                        xml(&stdout.to_string_lossy()),
                        xml(&stderr.to_string_lossy())
                    ),
                )?;
                if load {
                    Ok(code(
                        Command::new("launchctl").arg("load").arg(&unit).status()?,
                    ))
                } else {
                    Ok(0)
                }
            } else if cfg!(windows) {
                let cmd =
                    format!("\"{exe}\" start -f --no-open --data \"{data}\"").replace('"', "\"\"");
                let vbs = format!("Set shell = CreateObject(\"WScript.Shell\")\r\nshell.Environment(\"Process\")(\"MULTICC_SERVICE\") = \"1\"\r\nshell.Run \"{cmd}\", 0, False\r\n");
                let bytes: Vec<u8> = std::iter::once(0xfeff_u16)
                    .chain(vbs.encode_utf16())
                    .flat_map(u16::to_le_bytes)
                    .collect();
                fs::write(unit, bytes)?;
                Ok(0)
            } else {
                fs::write(unit, format!("[Unit]\nDescription=MultiCC standalone server\nAfter=network.target\n\n[Service]\nExecStart={} start -f --no-open --data {}\nEnvironment=MULTICC_SERVICE=1\nKillMode=mixed\nRestart=always\nRestartSec=5\n\n[Install]\nWantedBy=default.target\n",
                    systemd_quote(&exe), systemd_quote(&data)))?;
                if !load {
                    return Ok(0);
                }
                let reload = Command::new("systemctl")
                    .args(["--user", "daemon-reload"])
                    .status()?;
                if !reload.success() {
                    return Ok(1);
                }
                Ok(code(
                    Command::new("systemctl")
                        .args(["--user", "enable", "--now", "multicc"])
                        .status()?,
                ))
            }
        }
        _ => Err(format!("unknown service action: {action}").into()),
    }
}

fn copy_tree(source: &Path, dest: &Path) -> Result<()> {
    if fs::symlink_metadata(source)?.file_type().is_symlink() {
        let target = fs::read_link(source)?;
        if target.is_absolute()
            || target
                .components()
                .any(|c| c == std::path::Component::ParentDir)
        {
            return Err(format!("plugin has an external link: {}", source.display()).into());
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, dest)?;
        #[cfg(windows)]
        if source.is_dir() {
            std::os::windows::fs::symlink_dir(target, dest)?;
        } else {
            std::os::windows::fs::symlink_file(target, dest)?;
        }
    } else if source.is_dir() {
        fs::create_dir(dest)?;
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            copy_tree(&entry.path(), &dest.join(entry.file_name()))?;
        }
    } else if source.is_file() {
        fs::copy(source, dest)?;
    } else {
        return Err(format!("unsupported plugin file: {}", source.display()).into());
    }
    Ok(())
}

pub fn carry_plugins(layout: &Layout, args: &Args) -> Result<()> {
    let previous = args
        .from
        .as_deref()
        .ok_or("__carry-plugins requires --from")?;
    let resources = bundle_resources(previous);
    let previous_manifest = manifest(&resources);
    let shipped = previous_manifest["builtinPlugins"].as_array();
    let bundled = resources.join("app-server/plugins");
    let source = if bundled.is_dir() {
        bundled
    } else if previous.join("server.js").is_file() {
        previous.join("plugins")
    } else {
        return Ok(());
    };
    if !source.is_dir() {
        return Ok(());
    }
    let mut failed = false;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let name = entry.file_name();
        let plugin = entry.path();
        if !plugin.join("plugin.json").is_file() {
            continue;
        }
        if shipped.is_some_and(|ids| ids.iter().any(|id| id.as_str() == name.to_str())) {
            continue;
        }
        let default = layout.server().join("plugins").join(&name);
        let dest = if fs::symlink_metadata(&default).is_ok() {
            // Older manifests did not enumerate the built-in plugin.
            if shipped.is_none() && name == "chrome-proxy-launcher" {
                continue;
            }
            layout.user_data.join("plugins-backup").join(format!(
                "{}-{}",
                name.to_string_lossy(),
                chrono::Utc::now().timestamp_millis()
            ))
        } else {
            default
        };
        let parent = dest.parent().ok_or("invalid plugin path")?;
        let staging = parent.join(format!(
            ".{}.copying-{}",
            name.to_string_lossy(),
            std::process::id()
        ));
        let moved = fs::create_dir_all(parent)
            .map_err(Into::into)
            .and_then(|()| copy_tree(&plugin, &staging))
            .and_then(|()| fs::rename(&staging, &dest).map_err(Into::into));
        if let Err(error) = moved {
            let _ = fs::remove_dir_all(&staging);
            eprintln!("Could not copy {}: {error}", plugin.display());
            failed = true;
        } else {
            println!("Kept plugin at {}", dest.display());
        }
    }
    if failed {
        return Err("some plugins could not be copied; the previous bundle must be kept".into());
    }
    Ok(())
}

fn version(value: &str) -> Result<(u64, u64, u64)> {
    let mut numbers = value.trim_start_matches('v').split('.');
    let mut next =
        || -> Result<u64> { Ok(numbers.next().ok_or("invalid release version")?.parse()?) };
    let result = (next()?, next()?, next()?);
    if numbers.next().is_some() {
        return Err("invalid release version".into());
    }
    Ok(result)
}

pub async fn update(layout: &Layout, args: &Args) -> Result<u8> {
    let http = reqwest::Client::builder()
        .user_agent("MultiCC-standalone")
        .timeout(Duration::from_secs(120))
        .build()?;
    let legacy = args.command == "__swap";
    let target = if legacy {
        args.version.clone().ok_or("__swap requires --version")?
    } else {
        let bytes = http
            .get("https://api.github.com/repos/lsjwzh/MultiCC/releases/latest")
            .send()
            .await?
            .error_for_status()?
            .bytes()
            .await?;
        let release: Value = serde_json::from_slice(&bytes)?;
        let target = release["tag_name"].as_str().ok_or("release has no tag")?;
        let ordering = version(target)?.cmp(&version(layout.text("version"))?);
        if args.check || !ordering.is_gt() {
            let status = if ordering.is_gt() {
                "update available"
            } else if ordering.is_eq() {
                "up to date"
            } else {
                "installed version is newer"
            };
            println!(
                "installed: {}\nlatest:    {target}\nstatus:    {status}",
                layout.text("version")
            );
            return Ok(0);
        }
        target.into()
    };
    version(&target)?;
    let target = format!("v{}", target.trim_start_matches('v'));
    let bundle = if legacy {
        args.root.as_deref().ok_or("__swap requires --root")?
    } else {
        &layout.bundle
    };
    let log =
        super::env_path("MULTICC_UPDATE_LOG").unwrap_or_else(|| layout.logs().join("update.log"));
    let from = if legacy {
        let archive = args
            .staged
            .as_deref()
            .and_then(Path::parent)
            .ok_or("__swap requires --staged")?
            .join(format!(
                "multicc-standalone-{}-{}-{}.{}",
                target.trim_start_matches('v'),
                layout.text("platform"),
                layout.text("arch"),
                if cfg!(windows) { "zip" } else { "tar.gz" }
            ));
        let sidecar = archive.with_file_name(format!(
            "{}.sha256",
            archive.file_name().unwrap_or_default().to_string_lossy()
        ));
        if archive.is_file() && sidecar.is_file() {
            Some(archive)
        } else {
            None
        }
    } else {
        None
    };
    if let Some(pid) = args.wait_pid.filter(|pid| *pid > 1) {
        if let Ok(observer) = ProcessObserver::open(pid) {
            if !wait_for_exit(
                &observer,
                Duration::from_secs(60),
                Duration::from_millis(200),
            )? {
                return Err("previous updater is still running".into());
            }
        }
    }
    let logs = log.parent().ok_or("invalid update log path")?;
    fs::create_dir_all(logs)?;
    let work = std::env::temp_dir().join(format!(
        "multicc-update-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_millis()
    ));
    fs::create_dir(&work)?;
    let result = if cfg!(windows) {
        let helper = work.join("windows-standalone-update.ps1");
        let result = (|| -> Result<u8> {
            fs::copy(
                layout
                    .server()
                    .join("scripts/windows-standalone-update.ps1"),
                &helper,
            )?;
            fs::write(
                work.join("request.json"),
                serde_json::to_vec(&json!({
                    "bundleRoot": bundle, "targetVersion": target, "port": args.port, "from": from,
                    "noStart": legacy && !args.restart, "waitForPid": std::process::id(), "logPath": log,
                }))?,
            )?;
            let status = Command::new("powershell.exe")
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-ExecutionPolicy",
                    "Bypass",
                    "-File",
                ])
                .arg(&helper)
                .arg("-Launch")
                .current_dir(&work)
                .env("MULTICC_STANDALONE_HOME", &layout.user_data)
                .stdin(Stdio::null())
                .status()?;
            if !status.success() {
                return Err("could not launch the Windows installer".into());
            }
            println!("Upgrade started. See {}", log.display());
            Ok(0)
        })();
        if result.is_err() {
            let _ = fs::remove_dir_all(&work);
        }
        result
    } else {
        let result = update_posix(
            &http,
            &work,
            bundle,
            &target,
            from.as_deref(),
            &log,
            layout,
            args,
        )
        .await;
        let _ = fs::remove_dir_all(&work);
        result
    };
    result
}

#[allow(clippy::too_many_arguments)]
async fn update_posix(
    http: &reqwest::Client,
    work: &Path,
    bundle: &Path,
    target: &str,
    from: Option<&Path>,
    log: &Path,
    layout: &Layout,
    args: &Args,
) -> Result<u8> {
    let response = http
        .get("https://raw.githubusercontent.com/lsjwzh/MultiCC/main/install.sh")
        .send()
        .await?
        .error_for_status()?;
    let body = response.text().await?;
    if !body.starts_with("#!") {
        return Err("downloaded install.sh is incomplete".into());
    }
    let installer = work.join("install.sh");
    write_private(&installer, &body)?;
    let mut output = OpenOptions::new().append(true).create(true).open(log)?;
    let mut command = tokio::process::Command::new("bash");
    command
        .arg(installer)
        .args(["--target", "standalone", "--dir"])
        .arg(bundle)
        .args(["--version", target, "--no-open"])
        .current_dir(work)
        .env("MULTICC_STANDALONE_HOME", &layout.user_data)
        .stdin(Stdio::null())
        .stdout(output.try_clone()?)
        .stderr(output.try_clone()?);
    if let Some(port) = args.port {
        command.arg("--port").arg(port.to_string());
    }
    if let Some(from) = from {
        command.arg("--from").arg(from);
    }
    if args.command == "__swap" && !args.restart {
        command.arg("--no-start");
    }
    let code = command
        .status()
        .await?
        .code()
        .and_then(|code| u8::try_from(code).ok())
        .unwrap_or(1);
    writeln!(output, "__MULTICC_UPDATE_EXIT__ {code}")?;
    println!("Upgrade exit code {code}. See {}", log.display());
    Ok(code)
}
