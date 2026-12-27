//! Pure-Rust Qwen Audio managed runtime detector & installer
//! (`~/.multicc/runtimes/voice/active.json` + pinned Node 24.15.0 +
//! `qwen-audio-agent@1.1.1`).

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::StreamExt;
use multicc_core::qwen_audio_installer::sha256_file;
use multicc_core::session_records::iso_timestamp_now;
use multicc_core::state_file;
use serde_json::{json, Value};

pub const QWEN_AUDIO_PACKAGE: &str = "qwen-audio-agent";
pub const QWEN_AUDIO_PACKAGE_VERSION: &str = "1.1.1";
pub const QWEN_AUDIO_PACKAGE_INTEGRITY: &str =
    "sha512-GTerCeO+XoHLWt+uMMnh3GOjnvxJgKVgEHzylE0UnUs2VovhH8mT5sAu9nV3hzoLOrythvBXziPomiNslRE2bg==";
pub const QWEN_AUDIO_NODE_VERSION: &str = "24.15.0";
pub const INSTALL_SCHEMA_VERSION: u64 = 1;

#[derive(Debug, Clone, Copy)]
struct NodeArtifact {
    file: &'static str,
    sha256: &'static str,
}

fn current_platform_key() -> String {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        other => other,
    };
    format!("{os}-{arch}")
}

fn node_artifact(key: &str) -> Option<NodeArtifact> {
    match key {
        // Official nodejs.org/dist/v24.15.0/SHASUMS256.txt, Windows ZIP archives.
        "windows-x64" => Some(NodeArtifact {
            file: "node-v24.15.0-win-x64.zip",
            sha256: "cc5149eabd53779ce1e7bdc5401643622d0c7e6800ade18928a767e940bb0e62",
        }),
        "windows-arm64" => Some(NodeArtifact {
            file: "node-v24.15.0-win-arm64.zip",
            sha256: "c9eb7402eda26e2ba7e44b6727fc85a8de56c5095b1f71ebd3062892211aa116",
        }),
        "darwin-arm64" => Some(NodeArtifact {
            file: "node-v24.15.0-darwin-arm64.tar.gz",
            sha256: "372331b969779ab5d15b949884fc6eaf88d5afe87bde8ba881d6400b9100ffc4",
        }),
        "darwin-x64" => Some(NodeArtifact {
            file: "node-v24.15.0-darwin-x64.tar.gz",
            sha256: "ffd5ee293467927f3ee731a553eb88fd1f48cf74eebc2d74a6babe4af228673b",
        }),
        "linux-arm64" => Some(NodeArtifact {
            file: "node-v24.15.0-linux-arm64.tar.gz",
            sha256: "73afc234d558c24919875f51c2d1ea002a2ada4ea6f83601a383869fefa64eed",
        }),
        "linux-x64" => Some(NodeArtifact {
            file: "node-v24.15.0-linux-x64.tar.gz",
            sha256: "44836872d9aec49f1e6b52a9a922872db9a2b02d235a616a5681b6a85fec8d89",
        }),
        _ => None,
    }
}

fn node_paths(dir: &Path, windows: bool) -> (PathBuf, PathBuf) {
    let (node, lib) = if windows {
        (dir.join("node.exe"), dir.to_owned())
    } else {
        (dir.join("bin/node"), dir.join("lib"))
    };
    (node, lib.join("node_modules/npm/bin/npm-cli.js"))
}

pub(super) fn node_search_path(node: &Path) -> std::ffi::OsString {
    let inherited = std::env::var_os("PATH");
    std::env::join_paths(
        node.parent()
            .map(Path::to_owned)
            .into_iter()
            .chain(inherited.iter().flat_map(std::env::split_paths)),
    )
    .unwrap_or_else(|_| inherited.unwrap_or_default())
}

#[derive(Debug, Clone)]
pub struct InstalledRuntime {
    pub directory: String,
    pub base: PathBuf,
    pub node_path: PathBuf,
    pub package_root: PathBuf,
    pub qwen_bin: PathBuf,
    pub server_entry: PathBuf,
    pub fleet_config_root: PathBuf,
}

#[derive(Debug, Clone)]
struct InstallerError {
    code: &'static str,
    message: &'static str,
}

impl InstallerError {
    fn from_code(code: &'static str) -> Self {
        let message = match code {
            "install_locked" => "另一个 Qwen Audio 安装正在进行",
            "platform_unsupported" => "当前平台暂不支持自动安装 Qwen Audio Runtime",
            "download_failed" => "下载 Qwen Audio 运行时失败",
            "node_integrity_mismatch" => "Qwen Audio 私有 Node 校验失败",
            "archive_extract_failed" => "解压 Qwen Audio 私有 Node 失败",
            "package_install_failed" => "安装 Qwen Audio Agent 包失败",
            "package_integrity_mismatch" => "Qwen Audio Agent 包校验失败",
            "runtime_smoke_test_failed" => "Qwen Audio Runtime 自检失败",
            _ => "Qwen Audio Runtime 安装失败",
        };
        Self { code, message }
    }

    fn to_json(&self) -> Value {
        json!({
            "code": self.code,
            "message": self.message,
        })
    }
}

#[derive(Default)]
struct InstallState {
    installing: bool,
    progress: Option<(String, Option<String>)>,
    last_error: Option<InstallerError>,
}

pub struct QwenAudioInstaller {
    runtime_root: PathBuf,
    platform_key: String,
    state: Arc<Mutex<InstallState>>,
}

impl QwenAudioInstaller {
    pub fn new(home_dir: &Path) -> Self {
        let runtime_root = std::env::var("MULTICC_VOICE_RUNTIME_DIR")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir.join(".multicc").join("runtimes").join("voice"));
        Self {
            runtime_root,
            platform_key: current_platform_key(),
            state: Arc::new(Mutex::new(InstallState::default())),
        }
    }

    pub fn runtime_root(&self) -> &Path {
        &self.runtime_root
    }

    fn active_file(&self) -> PathBuf {
        self.runtime_root.join("active.json")
    }

    fn versions_dir(&self) -> PathBuf {
        self.runtime_root.join("versions")
    }

    fn runtime_from_directory(&self, directory: &str) -> Option<InstalledRuntime> {
        if directory.is_empty()
            || directory.contains('/')
            || directory.contains('\\')
            || directory.contains("..")
            || (cfg!(windows) && !multicc_core::windows_tools::valid_filename(directory))
        {
            return None;
        }
        let base = self.versions_dir().join(directory);
        let (node_path, _) = node_paths(&base.join("node"), cfg!(windows));
        let package_root = base
            .join("app")
            .join("node_modules")
            .join(QWEN_AUDIO_PACKAGE);
        let qwen_bin = package_root.join("cli").join("bin").join("qwenaudio.mjs");
        let server_entry = package_root.join("server").join("src").join("index.mjs");
        let pkg_bytes = fs::read(package_root.join("package.json")).ok()?;
        let pkg_json: Value = serde_json::from_slice(&pkg_bytes).ok()?;
        if pkg_json.get("name").and_then(Value::as_str) != Some(QWEN_AUDIO_PACKAGE)
            || pkg_json.get("version").and_then(Value::as_str) != Some(QWEN_AUDIO_PACKAGE_VERSION)
        {
            return None;
        }
        if !is_executable(&node_path) || !qwen_bin.is_file() || !server_entry.is_file() {
            return None;
        }
        Some(InstalledRuntime {
            directory: directory.to_string(),
            base,
            node_path,
            package_root,
            qwen_bin,
            server_entry,
            fleet_config_root: self.runtime_root.join("fleets"),
        })
    }

    pub fn resolve_installed(&self) -> Option<InstalledRuntime> {
        let artifact = node_artifact(&self.platform_key)?;
        let bytes = fs::read(self.active_file()).ok()?;
        let manifest: Value = serde_json::from_slice(&bytes).ok()?;
        if manifest.get("schemaVersion").and_then(Value::as_u64) != Some(INSTALL_SCHEMA_VERSION)
            || manifest.pointer("/package/name").and_then(Value::as_str) != Some(QWEN_AUDIO_PACKAGE)
            || manifest.pointer("/package/version").and_then(Value::as_str)
                != Some(QWEN_AUDIO_PACKAGE_VERSION)
            || manifest
                .pointer("/package/integrity")
                .and_then(Value::as_str)
                != Some(QWEN_AUDIO_PACKAGE_INTEGRITY)
            || manifest.pointer("/node/version").and_then(Value::as_str)
                != Some(QWEN_AUDIO_NODE_VERSION)
            || manifest.pointer("/node/sha256").and_then(Value::as_str) != Some(artifact.sha256)
        {
            return None;
        }
        let dir = manifest.get("directory").and_then(Value::as_str)?;
        self.runtime_from_directory(dir)
    }

    pub fn status(&self) -> Value {
        let installed = self.resolve_installed();
        let artifact = node_artifact(&self.platform_key);
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let state = if guard.installing {
            "installing"
        } else if guard.last_error.is_some() {
            "error"
        } else if installed.is_some() {
            "ready"
        } else {
            "not_installed"
        };
        let progress = guard.progress.as_ref().map(|(stage, detail)| {
            json!({
                "stage": stage,
                "detail": detail,
            })
        });
        let last_error = guard.last_error.as_ref().map(InstallerError::to_json);
        json!({
            "state": state,
            "installed": installed.is_some(),
            "supported": artifact.is_some(),
            "platform": self.platform_key,
            "package": {
                "name": QWEN_AUDIO_PACKAGE,
                "version": QWEN_AUDIO_PACKAGE_VERSION,
            },
            "node": {
                "version": QWEN_AUDIO_NODE_VERSION,
                "managed": true,
            },
            "progress": progress,
            "lastError": last_error,
        })
    }

    /// Start async installation if not already installed or installing.
    /// Returns `(already_installed, runtime_status)`.
    pub fn start_install(
        self: &Arc<Self>,
        client: reqwest::Client,
        on_done: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> (bool, Value) {
        if self.resolve_installed().is_some() {
            return (true, self.status());
        }
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.installing {
                drop(guard);
                return (false, self.status());
            }
            guard.installing = true;
            guard.last_error = None;
            guard.progress = Some(("preparing".to_string(), None));
        }
        let installer = Arc::clone(self);
        tokio::spawn(async move {
            let outcome = installer.perform_install(client).await;
            {
                let mut guard = installer.state.lock().unwrap_or_else(|e| e.into_inner());
                guard.installing = false;
                match outcome {
                    Ok(()) => {
                        guard.progress = Some(("complete".to_string(), None));
                        guard.last_error = None;
                    }
                    Err(err) => {
                        guard.progress = None;
                        guard.last_error = Some(err);
                    }
                }
            }
            if let Some(cb) = on_done {
                cb();
            }
        });
        (false, self.status())
    }

    fn set_stage(&self, stage: &str) {
        if let Ok(mut guard) = self.state.lock() {
            guard.progress = Some((stage.to_string(), None));
        }
    }

    async fn perform_install(&self, client: reqwest::Client) -> Result<(), InstallerError> {
        let artifact = node_artifact(&self.platform_key)
            .ok_or_else(|| InstallerError::from_code("platform_unsupported"))?;
        fs::create_dir_all(self.versions_dir())
            .map_err(|_| InstallerError::from_code("install_failed"))?;
        let cache_dir = self.runtime_root.join("npm-cache");
        fs::create_dir_all(&cache_dir).map_err(|_| InstallerError::from_code("install_failed"))?;

        let version_key = format!(
            "qwen-{QWEN_AUDIO_PACKAGE_VERSION}-node-{QWEN_AUDIO_NODE_VERSION}-{}",
            self.platform_key
        );
        let stage = self
            .versions_dir()
            .join(format!(".{version_key}.stage-{}", crate::app::now_ms()));
        let target_dir = self.versions_dir().join(&version_key);
        fs::create_dir_all(&stage).map_err(|_| InstallerError::from_code("install_failed"))?;

        let result = self
            .perform_install_in_stage(
                &client,
                artifact,
                &version_key,
                &stage,
                &target_dir,
                &cache_dir,
            )
            .await;

        if stage.exists() {
            let _ = fs::remove_dir_all(&stage);
        }
        result
    }

    async fn perform_install_in_stage(
        &self,
        client: &reqwest::Client,
        artifact: NodeArtifact,
        version_key: &str,
        stage: &Path,
        target_dir: &Path,
        cache_dir: &Path,
    ) -> Result<(), InstallerError> {
        self.set_stage("downloading_node");
        let archive = stage.join(artifact.file);
        let urls = [
            format!(
                "https://nodejs.org/dist/v{QWEN_AUDIO_NODE_VERSION}/{}",
                artifact.file
            ),
            format!(
                "https://npmmirror.com/mirrors/node/v{QWEN_AUDIO_NODE_VERSION}/{}",
                artifact.file
            ),
        ];
        let mut downloaded = false;
        for url in &urls {
            if download_archive(client, url, &archive).await.is_ok() {
                downloaded = true;
                break;
            }
            let _ = fs::remove_file(&archive);
        }
        if !downloaded {
            return Err(InstallerError::from_code("download_failed"));
        }

        self.set_stage("verifying_node");
        let archive_clone = archive.clone();
        let digest = tokio::task::spawn_blocking(move || sha256_file(&archive_clone))
            .await
            .map_err(|_| InstallerError::from_code("node_integrity_mismatch"))?
            .map_err(|_| InstallerError::from_code("node_integrity_mismatch"))?;
        if !digest.eq_ignore_ascii_case(artifact.sha256) {
            return Err(InstallerError::from_code("node_integrity_mismatch"));
        }

        self.set_stage("extracting_node");
        let node_dir = stage.join("node");
        fs::create_dir_all(&node_dir)
            .map_err(|_| InstallerError::from_code("archive_extract_failed"))?;
        // Windows ships bsdtar with ZIP support. A GNU tar ahead of it on
        // PATH (e.g. from developer tools) cannot unpack the Windows archive.
        #[cfg(windows)]
        let tar = PathBuf::from(
            std::env::var_os("SystemRoot")
                .ok_or_else(|| InstallerError::from_code("archive_extract_failed"))?,
        )
        .join("System32")
        .join("tar.exe");
        #[cfg(not(windows))]
        let tar = "tar";
        let extract = tokio::process::Command::new(tar)
            .arg(if artifact.file.ends_with(".zip") {
                "-xf"
            } else {
                "-xzf"
            })
            .arg(&archive)
            .arg("--strip-components=1")
            .arg("-C")
            .arg(&node_dir)
            .stdin(std::process::Stdio::null())
            .output()
            .await
            .map_err(|_| InstallerError::from_code("archive_extract_failed"))?;
        if !extract.status.success() {
            return Err(InstallerError::from_code("archive_extract_failed"));
        }

        self.set_stage("installing_package");
        let app_dir = stage.join("app");
        fs::create_dir_all(&app_dir)
            .map_err(|_| InstallerError::from_code("package_install_failed"))?;
        let pkg_manifest = json!({
            "name": "multicc-qwen-audio-runtime",
            "private": true,
            "dependencies": {
                QWEN_AUDIO_PACKAGE: QWEN_AUDIO_PACKAGE_VERSION
            }
        });
        state_file::write_json_atomic(&app_dir.join("package.json"), &pkg_manifest)
            .map_err(|_| InstallerError::from_code("package_install_failed"))?;

        let (node_path, npm_cli) = node_paths(&node_dir, cfg!(windows));
        let path_env = node_search_path(&node_path);
        let install_out = tokio::process::Command::new(&node_path)
            .arg(&npm_cli)
            .args([
                "install",
                "--no-audit",
                "--no-fund",
                "--prefer-offline",
                "--cache",
            ])
            .arg(cache_dir)
            .current_dir(&app_dir)
            .env("PATH", &path_env)
            .stdin(std::process::Stdio::null())
            .output()
            .await
            .map_err(|_| InstallerError::from_code("package_install_failed"))?;
        if !install_out.status.success() {
            return Err(InstallerError::from_code("package_install_failed"));
        }

        let lock_bytes = fs::read(app_dir.join("package-lock.json"))
            .map_err(|_| InstallerError::from_code("package_integrity_mismatch"))?;
        let lock_json: Value = serde_json::from_slice(&lock_bytes)
            .map_err(|_| InstallerError::from_code("package_integrity_mismatch"))?;
        let entry = lock_json
            .get("packages")
            .and_then(|p| p.get(format!("node_modules/{QWEN_AUDIO_PACKAGE}")));
        if entry.and_then(|e| e.get("version")).and_then(Value::as_str)
            != Some(QWEN_AUDIO_PACKAGE_VERSION)
            || entry
                .and_then(|e| e.get("integrity"))
                .and_then(Value::as_str)
                != Some(QWEN_AUDIO_PACKAGE_INTEGRITY)
        {
            return Err(InstallerError::from_code("package_integrity_mismatch"));
        }

        self.set_stage("smoke_testing");
        let qwen_bin = app_dir
            .join("node_modules")
            .join(QWEN_AUDIO_PACKAGE)
            .join("cli")
            .join("bin")
            .join("qwenaudio.mjs");
        let smoke = tokio::process::Command::new(&node_path)
            .arg(&qwen_bin)
            .arg("--help")
            .current_dir(&app_dir)
            .env("PATH", &path_env)
            .stdin(std::process::Stdio::null())
            .output()
            .await
            .map_err(|_| InstallerError::from_code("runtime_smoke_test_failed"))?;
        if !smoke.status.success() {
            return Err(InstallerError::from_code("runtime_smoke_test_failed"));
        }

        let _ = fs::remove_file(&archive);
        if target_dir.exists() {
            let quarantine = self
                .versions_dir()
                .join(format!("{version_key}.invalid-{}", crate::app::now_ms()));
            let _ = fs::rename(target_dir, quarantine);
        }
        fs::rename(stage, target_dir).map_err(|_| InstallerError::from_code("install_failed"))?;

        let active = json!({
            "schemaVersion": INSTALL_SCHEMA_VERSION,
            "directory": version_key,
            "package": {
                "name": QWEN_AUDIO_PACKAGE,
                "version": QWEN_AUDIO_PACKAGE_VERSION,
                "integrity": QWEN_AUDIO_PACKAGE_INTEGRITY,
            },
            "node": {
                "version": QWEN_AUDIO_NODE_VERSION,
                "sha256": artifact.sha256,
            },
            "installedAt": iso_timestamp_now(),
        });
        state_file::write_json_atomic(&self.active_file(), &active)
            .map_err(|_| InstallerError::from_code("install_failed"))?;
        Ok(())
    }
}

async fn download_archive(
    client: &reqwest::Client,
    url: &str,
    target: &Path,
) -> Result<(), String> {
    let response = client
        .get(url)
        .timeout(Duration::from_secs(240))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status()));
    }
    let mut file = fs::File::create(target).map_err(|e| e.to_string())?;
    let mut stream = response.bytes_stream();
    let mut total: u64 = 0;
    const MAX_BYTES: u64 = 160 * 1024 * 1024;
    while let Some(item) = stream.next().await {
        let chunk = item.map_err(|e| e.to_string())?;
        total = total.saturating_add(chunk.len() as u64);
        if total > MAX_BYTES {
            return Err("archive too large".to_string());
        }
        file.write_all(&chunk).map_err(|e| e.to_string())?;
    }
    file.flush().map_err(|e| e.to_string())?;
    Ok(())
}

fn is_executable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && executable_mode(&meta))
}

#[cfg(unix)]
fn executable_mode(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

/// Windows decides executability by extension; a regular file is runnable.
#[cfg(not(unix))]
fn executable_mode(_meta: &fs::Metadata) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_node_artifacts_match_the_zip_layout() {
        for arch in ["x64", "arm64"] {
            let artifact = node_artifact(&format!("windows-{arch}")).unwrap();
            assert_eq!(
                artifact.file,
                format!("node-v{QWEN_AUDIO_NODE_VERSION}-win-{arch}.zip")
            );
            assert_eq!(artifact.sha256.len(), 64);
        }
        assert!(node_artifact("windows-x86").is_none());
        let root = std::env::temp_dir().join("MultiCC 语音");
        let (node, npm) = node_paths(&root, true);
        assert_eq!(node, root.join("node.exe"));
        assert_eq!(npm, root.join("node_modules/npm/bin/npm-cli.js"));
        assert_eq!(
            std::env::split_paths(&node_search_path(&node)).next(),
            Some(root.clone())
        );
        let (node, npm) = node_paths(&root, false);
        assert_eq!(node, root.join("bin/node"));
        assert_eq!(npm, root.join("lib/node_modules/npm/bin/npm-cli.js"));
    }
}
