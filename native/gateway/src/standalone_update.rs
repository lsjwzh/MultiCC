//! Detached worker for the standalone HTTP updater. The launcher runs this
//! from the data volume, so replacing the application cannot remove its code
//! or make its log inaccessible.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{fs as async_fs, io::AsyncWriteExt, process::Command};

const DEFAULT_ASSETS: &str = "https://github.com/lsjwzh/MultiCC/releases/download/";
const MAX_ARCHIVE: u64 = 2 * 1024 * 1024 * 1024;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Serialize, Deserialize)]
pub struct Request {
    pub root: PathBuf,
    pub data: PathBuf,
    pub stage: PathBuf,
    pub log: PathBuf,
    pub target: String,
    pub port: u16,
}

pub fn release_version(tag: &str) -> Option<[u64; 3]> {
    let tag = tag.strip_prefix('v').unwrap_or(tag);
    let mut components = tag.split('.');
    fn component(value: &str) -> Option<u64> {
        if value.is_empty()
            || (value.len() > 1 && value.starts_with('0'))
            || !value.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        value.parse().ok()
    }
    let version = [
        component(components.next()?)?,
        component(components.next()?)?,
        component(components.next()?)?,
    ];
    components.next().is_none().then_some(version)
}

pub fn claim(log: &Path) -> io::Result<File> {
    let path = log.with_extension("lock");
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    lock.try_lock().map_err(io::Error::from)?;
    Ok(lock)
}

fn step(log: &mut File, phase: &str, status: &str) -> io::Result<()> {
    writeln!(
        log,
        "__MULTICC_UPDATE_STEP__ {phase} {status} {}",
        chrono::Utc::now().timestamp_millis()
    )
}

fn assets() -> Result<(reqwest::Client, reqwest::Url)> {
    let source = std::env::var("MULTICC_UPDATE_ASSET_BASE_URL").ok();
    let base = reqwest::Url::parse(source.as_deref().unwrap_or(DEFAULT_ASSETS))?;
    if !base.path().ends_with('/')
        || base.query().is_some()
        || base.fragment().is_some()
        || !base.username().is_empty()
        || base.password().is_some()
    {
        return Err("invalid update release source".into());
    }
    let loopback = base.host_str().is_some_and(|host| {
        host == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    });
    if base.scheme() != "https" && !(loopback && base.scheme() == "http") {
        return Err("update release source requires HTTPS or a loopback HTTP fixture".into());
    }
    let origin = base.origin();
    let default = source.is_none();
    let redirects = reqwest::redirect::Policy::custom(move |attempt| {
        let url = attempt.url();
        let github_asset = default
            && url.scheme() == "https"
            && matches!(
                url.host_str(),
                Some("release-assets.githubusercontent.com" | "objects.githubusercontent.com")
            );
        if attempt.previous().len() < 5 && (url.origin() == origin || github_asset) {
            attempt.follow()
        } else {
            attempt.error("unexpected update asset redirect")
        }
    });
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(45))
        .timeout(Duration::from_secs(900))
        .redirect(redirects)
        .user_agent("MultiCC-standalone")
        .build()?;
    Ok((client, base))
}

async fn download(req: &Request, log: &mut File) -> Result<PathBuf> {
    let [major, minor, patch] = release_version(&req.target).ok_or("invalid release version")?;
    let version = format!("{major}.{minor}.{patch}");
    let (platform, extension) = if cfg!(windows) {
        ("win32", "zip")
    } else if cfg!(target_os = "macos") {
        ("darwin", "tar.gz")
    } else if cfg!(target_os = "linux") {
        ("linux", "tar.gz")
    } else {
        return Err("platform is not supported by standalone releases".into());
    };
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        _ => return Err("CPU is not supported by standalone releases".into()),
    };
    let name = format!("multicc-standalone-{version}-{platform}-{arch}.{extension}");
    let (http, base) = assets()?;
    let tag = base.join(&format!("v{version}/"))?;
    step(log, "fetch", "start")?;
    let mut checksum = http
        .get(tag.join(&format!("{name}.sha256"))?)
        .send()
        .await?
        .error_for_status()?;
    let mut sidecar = Vec::new();
    while let Some(chunk) = checksum.chunk().await? {
        if sidecar.len() + chunk.len() > 4096 {
            return Err("invalid update checksum sidecar length".into());
        }
        sidecar.extend_from_slice(&chunk);
    }
    let expected = std::str::from_utf8(&sidecar)?
        .split_whitespace()
        .next()
        .filter(|text| text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or("invalid update checksum")?;
    let mut response = http
        .get(tag.join(&name)?)
        .send()
        .await?
        .error_for_status()?;
    let archive = req.stage.join(&name);
    let mut file = async_fs::File::create_new(&archive).await?;
    let mut total = 0u64;
    let mut digest = Sha256::new();
    while let Some(chunk) = response.chunk().await? {
        total += chunk.len() as u64;
        if total > MAX_ARCHIVE {
            return Err("update archive exceeds size limit".into());
        }
        digest.update(&chunk);
        file.write_all(&chunk).await?;
    }
    file.sync_all().await?;
    drop(file);
    step(log, "fetch", "done")?;
    step(log, "verify", "start")?;
    if total == 0 || !format!("{:x}", digest.finalize()).eq_ignore_ascii_case(expected) {
        return Err("update checksum mismatch".into());
    }
    async_fs::write(req.stage.join(format!("{name}.sha256")), sidecar).await?;
    step(log, "verify", "done")?;
    Ok(archive)
}

async fn install(req: &Request, log: &mut File) -> Result<()> {
    let archive = download(req, log).await?;
    // Both installers verify the staged bundle before stopping the current
    // launcher. Their existing rollback safeguards cover replacement and
    // configuration. After first boot they keep the previous program for
    // recovery because user data may already have been migrated.
    let mut command = if cfg!(windows) {
        let script = req.stage.join("install.ps1");
        async_fs::write(&script, include_bytes!("../../../install.ps1")).await?;
        let mut command = Command::new("powershell.exe");
        #[cfg(windows)]
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        command
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
            ])
            .arg(script)
            .arg("-InstallDir")
            .arg(&req.root)
            .arg("-Version")
            .arg(&req.target)
            .arg("-Port")
            .arg(req.port.to_string())
            .arg("-From")
            .arg(&archive)
            .args(["-NoOpen", "-NoService", "-NoShortcut", "-Yes"]);
        command
    } else {
        let script = req.stage.join("install.sh");
        async_fs::write(&script, include_bytes!("../../../install.sh")).await?;
        let mut command = Command::new("/bin/bash");
        command
            .arg(script)
            .args(["--target", "standalone", "--dir"])
            .arg(&req.root)
            .arg("--version")
            .arg(&req.target)
            .arg("--port")
            .arg(req.port.to_string())
            .arg("--from")
            .arg(&archive)
            .args(["--no-open", "--no-service", "--no-shortcut"]);
        command
    };
    step(log, "install", "start")?;
    let status = command
        .current_dir(&req.stage)
        .env("MULTICC_STANDALONE_HOME", &req.data)
        .env_remove("MULTICC_STANDALONE_DETACHED")
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log.try_clone()?)
        .status()
        .await?;
    if !status.success() {
        return Err(format!("standalone installer exited with {status}").into());
    }
    step(log, "install", "done")?;
    Ok(())
}

pub async fn run(request_file: &Path) -> u8 {
    let request: Request = match fs::read(request_file)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
    {
        Some(request) => request,
        None => return 1,
    };
    let mut guard = None;
    // The gateway retains the admission lock until spawn returns.
    for _ in 0..100 {
        if let Ok(lock) = claim(&request.log) {
            guard = Some(lock);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let Some(_guard) = guard else {
        return 1;
    };
    let Ok(mut log) = OpenOptions::new().append(true).open(&request.log) else {
        return 1;
    };
    let result = install(&request, &mut log).await;
    if let Err(error) = &result {
        // Request URLs can carry application-specific information. The public
        // status log omits URLs from network errors.
        let message = error
            .downcast_ref::<reqwest::Error>()
            .map(|error| {
                format!(
                    "release download failed ({})",
                    error
                        .status()
                        .map_or_else(|| "network".into(), |s| s.to_string())
                )
            })
            .unwrap_or_else(|| error.to_string());
        let _ = writeln!(log, "{message}");
    }
    let code = if result.is_ok() { 0 } else { 1 };
    let _ = writeln!(log, "__MULTICC_UPDATE_EXIT__ {code}");
    let _ = log.sync_data();
    let _ = async_fs::remove_dir_all(request.stage).await;
    code
}
