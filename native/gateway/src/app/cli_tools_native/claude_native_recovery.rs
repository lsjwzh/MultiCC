//! Download a verified release when Claude's own macOS installer loses its connection.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use reqwest::header::{ACCEPT_ENCODING, CONTENT_RANGE, RANGE};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::{fs, io::AsyncWriteExt, process::Command};

use super::App;

const RELEASES: &str = "https://downloads.claude.ai/claude-code-releases";
const RANGE_SIZE: u64 = 4 * 1024 * 1024;
const MAX_BINARY_SIZE: u64 = 1024 * 1024 * 1024;

#[derive(Deserialize)]
struct Manifest {
    version: String,
    platforms: std::collections::HashMap<String, Release>,
}

#[derive(Deserialize)]
struct Release {
    binary: String,
    checksum: String,
    size: u64,
}

pub(super) struct Recovery {
    app: Arc<App>,
    launcher: PathBuf,
    previous: PathBuf,
    versions: PathBuf,
    version: String,
}

pub(super) fn is_download_failure(log: &str) -> bool {
    let log = log.to_ascii_lowercase();
    [
        "socket is closed",
        "econnreset",
        "etimedout",
        "connection reset",
        "connection timed out",
    ]
    .iter()
    .any(|message| log.contains(message))
}

fn is_numeric_version(version: &str) -> bool {
    let parts: Vec<_> = version.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
}

impl Recovery {
    pub(super) fn new(app: Arc<App>, cmd: &str, real: &str, version: &str) -> Option<Self> {
        let launcher = app.home_dir.join(".local/bin/claude");
        let versions = app.home_dir.join(".local/share/claude/versions");
        let previous = PathBuf::from(real);
        if Path::new(cmd) != launcher
            || previous.parent() != Some(versions.as_path())
            || !previous
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(is_numeric_version)
            || !is_numeric_version(version)
        {
            return None;
        }
        Some(Self {
            app,
            launcher,
            previous,
            versions,
            version: version.to_owned(),
        })
    }

    pub(super) async fn install(&self, job_id: &str) -> anyhow::Result<()> {
        let platform = match std::env::consts::ARCH {
            "aarch64" => "darwin-arm64",
            "x86_64" => "darwin-x64",
            _ => anyhow::bail!("不支持当前 macOS 架构"),
        };
        let launcher_target = fs::read_link(&self.launcher).await?;
        anyhow::ensure!(
            fs::canonicalize(&self.launcher).await? == self.previous,
            "Claude 启动路径已变化"
        );
        let team = signing_team(&self.previous).await?;
        let manifest_url =
            reqwest::Url::parse(&format!("{RELEASES}/{}/manifest.json", self.version))?;
        let mut builder = reqwest::Client::builder()
            .http1_only()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(20));
        let proxy = self.app.outbound.proxy_for_url(&manifest_url).await?;
        if !proxy.is_empty() {
            builder = builder.proxy(reqwest::Proxy::https(proxy)?);
        }
        let client = builder.build()?;
        let manifest: Manifest = client
            .get(manifest_url)
            .timeout(Duration::from_secs(25))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let release = manifest
            .platforms
            .get(platform)
            .ok_or_else(|| anyhow::anyhow!("官方清单缺少 {platform}"))?;
        anyhow::ensure!(
            manifest.version == self.version
                && release.binary == "claude"
                && (1..=MAX_BINARY_SIZE).contains(&release.size)
                && release.checksum.len() == 64
                && release
                    .checksum
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit()),
            "官方版本清单无效"
        );

        let stage = self.versions.join(format!(".{job_id}"));
        fs::create_dir(&stage).await?;
        let _stage_cleanup = RemoveOnDrop(stage.clone(), true);
        let candidate = stage.join("claude");
        let binary_url = format!("{RELEASES}/{}/{platform}/claude", self.version);
        download(&client, &binary_url, release, &candidate).await?;
        fs::set_permissions(
            &candidate,
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .await?;
        anyhow::ensure!(
            signing_team(&candidate).await? == team,
            "Claude 发布签名身份不一致"
        );
        let output = Command::new(&candidate)
            .arg("--version")
            .kill_on_drop(true)
            .output()
            .await?;
        anyhow::ensure!(
            output.status.success()
                && String::from_utf8_lossy(&output.stdout)
                    .split_whitespace()
                    .next()
                    == Some(self.version.as_str()),
            "可执行文件版本与请求不一致"
        );

        let destination = self.versions.join(&self.version);
        let staged_link = self.launcher.with_file_name(format!(".{job_id}"));
        std::os::unix::fs::symlink(&destination, &staged_link)?;
        let _link_cleanup = RemoveOnDrop(staged_link.clone(), false);
        // Keep these metadata operations together so cancellation cannot interrupt
        // the launcher switch. An existing nonempty version might be in use.
        anyhow::ensure!(
            std::fs::read_link(&self.launcher)? == launcher_target,
            "Claude 启动路径已变化"
        );
        match std::fs::symlink_metadata(&destination) {
            Ok(metadata) if metadata.is_file() && metadata.len() == 0 => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Ok(_) => anyhow::bail!("目标版本已存在，未覆盖"),
            Err(err) => return Err(err.into()),
        }
        std::fs::rename(candidate, destination)?;
        std::fs::rename(staged_link, &self.launcher)?;
        Ok(())
    }
}

async fn download(
    client: &reqwest::Client,
    url: &str,
    release: &Release,
    path: &Path,
) -> anyhow::Result<()> {
    let mut file = fs::File::create(path).await?;
    let mut sha = Sha256::new();
    let mut offset = 0;
    while offset < release.size {
        let end = (offset + RANGE_SIZE).min(release.size) - 1;
        let mut failures = 0;
        while offset <= end {
            let before = offset;
            let result = async {
                let expected = format!("bytes {offset}-{end}/{}", release.size);
                let mut response = client
                    .get(url)
                    .header(ACCEPT_ENCODING, "identity")
                    .header(RANGE, format!("bytes={offset}-{end}"))
                    .send()
                    .await?;
                anyhow::ensure!(
                    response.status() == reqwest::StatusCode::PARTIAL_CONTENT
                        && response
                            .headers()
                            .get(CONTENT_RANGE)
                            .and_then(|value| value.to_str().ok())
                            == Some(expected.as_str()),
                    "下载服务器未返回请求的字节范围（HTTP {}）",
                    response.status()
                );
                while let Some(chunk) = response.chunk().await? {
                    anyhow::ensure!(
                        chunk.len() as u64 <= end + 1 - offset,
                        "响应超过请求的字节范围"
                    );
                    file.write_all(&chunk).await?;
                    sha.update(&chunk);
                    offset += chunk.len() as u64;
                }
                anyhow::ensure!(offset == end + 1, "下载提前结束");
                Ok::<_, anyhow::Error>(())
            }
            .await;
            if let Err(err) = result {
                // Disk write errors can leave an unknown number of bytes on disk.
                if err.downcast_ref::<io::Error>().is_some() {
                    return Err(err);
                }
                failures = if offset > before { 0 } else { failures + 1 };
                if failures >= 3 {
                    return Err(err.context("官方包分段下载失败"));
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
    file.flush().await?;
    let checksum = format!("{:x}", sha.finalize());
    anyhow::ensure!(
        checksum.eq_ignore_ascii_case(&release.checksum),
        "官方包 SHA-256 校验失败"
    );
    Ok(())
}

async fn signing_team(path: &Path) -> anyhow::Result<String> {
    let details = Command::new("/usr/bin/codesign")
        .args(["-dv", "--verbose=4"])
        .arg(path)
        .kill_on_drop(true)
        .output()
        .await?;
    anyhow::ensure!(details.status.success(), "无法读取 Claude 签名");
    let details = String::from_utf8_lossy(&details.stderr);
    let team = details
        .lines()
        .find_map(|line| line.strip_prefix("TeamIdentifier="))
        .filter(|id| id.len() == 10 && id.bytes().all(|byte| byte.is_ascii_alphanumeric()))
        .ok_or_else(|| anyhow::anyhow!("Claude 缺少有效的签名团队"))?;
    let requirement =
        format!("=anchor apple generic and certificate leaf[subject.OU] = \"{team}\"");
    let verified = Command::new("/usr/bin/codesign")
        .args(["--verify", "--strict", "-R", &requirement])
        .arg(path)
        .kill_on_drop(true)
        .output()
        .await?;
    anyhow::ensure!(verified.status.success(), "Claude 签名验证失败");
    Ok(team.to_owned())
}

struct RemoveOnDrop(PathBuf, bool);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        if self.1 {
            let _ = std::fs::remove_dir_all(&self.0);
        } else {
            let _ = std::fs::remove_file(&self.0);
        }
    }
}
