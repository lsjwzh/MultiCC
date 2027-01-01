use super::*;
use multicc_core::exact_secret::StreamRedactor;
use sha2::{Digest, Sha256};
#[cfg(unix)]
use std::time::UNIX_EPOCH;
use tokio::io::{AsyncRead, AsyncSeekExt};

pub(super) fn private_dir(path: &Path) -> Result<(), String> {
    #[allow(unused_mut)] // `mode` is only set on unix
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    if let Err(err) = builder.create(path) {
        if err.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(err.to_string());
        }
    }
    let metadata = path.symlink_metadata().map_err(|err| err.to_string())?;
    if !metadata.is_dir() {
        return Err("后台作业目录无效".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // Type, ownership and permissions come from one and the same lstat so
        // a swapped inode cannot pass the checks piecemeal.
        if metadata.uid() != unsafe { libc::geteuid() } || metadata.mode() & 0o077 != 0 {
            return Err("后台作业目录权限异常".into());
        }
    }
    Ok(())
}

pub(super) fn jobs_base_dir(root: &Path, session: &str) -> Result<PathBuf, String> {
    let mut digest = Sha256::new();
    digest.update(
        root.canonicalize()
            .map_err(|err| err.to_string())?
            .as_os_str()
            .as_encoded_bytes(),
    );
    digest.update([0]);
    digest.update(session);
    let dir = std::env::temp_dir().join(format!("multicc-host-jobs-{:x}", digest.finalize()));
    private_dir(&dir)?;
    Ok(dir)
}

/// Auto-detachable commands always use capped, redacted capture. Return the
/// same prefix as a foreground invocation, not the smaller background tail.
pub(super) async fn foreground_output(path: &Path) -> String {
    let bytes = tokio::fs::read(path).await.unwrap_or_default();
    truncate_utf8_bytes(&bytes, MAX_OUTPUT_BYTES)
}

pub(super) async fn read_tail(path: &Path) -> (String, u64) {
    let read = async {
        let mut file = tokio::fs::File::open(path).await.ok()?;
        let total = file.metadata().await.ok()?.len();
        let offset = total.saturating_sub(JOB_TAIL_BYTES as u64);
        file.seek(std::io::SeekFrom::Start(offset)).await.ok()?;
        let mut bytes = Vec::with_capacity((total - offset) as usize);
        file.take(total - offset)
            .read_to_end(&mut bytes)
            .await
            .ok()?;
        Some((String::from_utf8_lossy(&bytes).into_owned(), total))
    };
    read.await.unwrap_or_default()
}

pub(super) async fn capture(
    mut stream: impl AsyncRead + Unpin,
    file: std::fs::File,
    mut redactor: StreamRedactor,
    cap_bytes: u64,
) -> std::io::Result<()> {
    let mut output = tokio::fs::File::from_std(file);
    let mut bytes = [0u8; 16384];
    let mut carry = 0;
    let mut written = 0u64;
    let mut capped = false;
    loop {
        let count = stream.read(&mut bytes[carry..]).await?;
        let total = count + carry;
        let split = match std::str::from_utf8(&bytes[..total]) {
            Err(err) if count != 0 && err.error_len().is_none() => err.valid_up_to(),
            _ => total,
        };
        let text = JsString::from_rust_str(&String::from_utf8_lossy(&bytes[..split]));
        // Keep draining the pipe even after the cap so the child never blocks
        // on a full pipe; only the on-disk log stops growing.
        if !capped {
            let chunk = redactor.push(&text).utf8_lossy_bytes();
            if written + chunk.len() as u64 > cap_bytes {
                output
                    .write_all("\n...[输出超出单作业日志上限，已截断]...\n".as_bytes())
                    .await?;
                capped = true;
            } else {
                output.write_all(&chunk).await?;
                written += chunk.len() as u64;
            }
        } else {
            let _ = redactor.push(&text);
        }
        if count == 0 {
            break;
        }
        bytes.copy_within(split..total, 0);
        carry = total - split;
    }
    if !capped {
        output
            .write_all(&redactor.flush().utf8_lossy_bytes())
            .await?;
    }
    output.flush().await
}

#[cfg(unix)]
pub(super) fn supervisor(command: Command, dir: &Path, id: &str) -> Command {
    let mut wrapper = Command::new("/bin/sh");
    wrapper
        .arg("-c")
        .arg(
            r#"
result=$1
shift
"$@"
code=$?
printf '%d\n' "$code" > "$result"
exit "$code"
"#,
        )
        .arg(id)
        // The terminal marker is `.code`; the log pump promotes it to `.exit`
        // only after the redacted logs are fully flushed (see `publish_exit`).
        .arg(dir.join(format!("{id}.code")))
        .arg(command.as_std().get_program())
        .args(command.as_std().get_args());
    wrapper.process_group(0);
    wrapper
}

/// Publish the terminal exit marker once redacted logs are on disk, so a
/// concurrent `poll` can never observe `done` with a truncated tail.
pub(super) async fn publish_exit(dir: &Path, job_id: &str) {
    let _ = tokio::fs::rename(
        dir.join(format!("{job_id}.code")),
        dir.join(format!("{job_id}.exit")),
    )
    .await;
}

#[cfg(unix)]
async fn read_exit_code(dir: &Path, job_id: &str) -> Option<(i32, u64)> {
    for name in [format!("{job_id}.exit"), format!("{job_id}.code")] {
        if let Some(code) = tokio::fs::read_to_string(dir.join(&name))
            .await
            .ok()
            .and_then(|raw| raw.trim().parse::<i32>().ok())
        {
            let modified_ms = tokio::fs::metadata(dir.join(&name))
                .await
                .ok()
                .and_then(|info| info.modified().ok())
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map(|duration| duration.as_millis() as u64);
            return Some((code, modified_ms.unwrap_or_else(now_ms)));
        }
    }
    None
}

/// Reap terminal job artifacts older than the retention window so flooded
/// temp disks do not fill up with finished build logs.
pub(super) async fn cleanup_finished(dir: &Path, retention_ms: u64) {
    let mut rd = match tokio::fs::read_dir(dir).await {
        Ok(rd) => rd,
        Err(_) => return,
    };
    while let Ok(Some(entry)) = rd.next_entry().await {
        let stem = entry
            .file_name()
            .to_string_lossy()
            .trim_end_matches(".json")
            .to_string();
        if !valid_prefixed_id(&stem, "job") {
            continue;
        }
        let Some(meta) = load_job_meta(dir, &stem).await else {
            continue;
        };
        if meta.status == "running" {
            continue;
        }
        let end_ms = meta.finished_at_ms.unwrap_or(meta.started_at_ms);
        if now_ms().saturating_sub(end_ms) <= retention_ms {
            continue;
        }
        remove_artifacts(dir, &stem).await;
    }
}

pub(super) async fn remove_artifacts(dir: &Path, id: &str) {
    for ext in ["json", "out.log", "err.log", "exit", "code"] {
        let _ = tokio::fs::remove_file(dir.join(format!("{id}.{ext}"))).await;
    }
}

#[cfg(unix)]
pub(super) async fn owns_group(meta: &JobMeta) -> bool {
    if meta.pid <= 1 || meta.pid > i32::MAX as u32 || !valid_prefixed_id(&meta.job_id, "job") {
        return false;
    }
    let Ok(output) = Command::new("/bin/ps")
        .args([
            "-ww",
            "-p",
            &meta.pid.to_string(),
            "-o",
            "pgid=",
            "-o",
            "command=",
        ])
        .output()
        .await
    else {
        return false;
    };
    let text = String::from_utf8_lossy(&output.stdout);
    let mut parts = text.split_whitespace();
    parts.next().and_then(|pid| pid.parse::<u32>().ok()) == Some(meta.pid)
        && parts.any(|word| word == meta.job_id)
}

pub(super) async fn refresh(dir: &Path, meta: &mut JobMeta) {
    if meta.status != "running" {
        return;
    }
    #[cfg(unix)]
    {
        if owns_group(meta).await {
            return;
        }
        if let Some((code, finished_at_ms)) = read_exit_code(dir, &meta.job_id).await {
            meta.exit_code = Some(code);
            meta.status = "done".into();
            meta.finished_at_ms = Some(finished_at_ms);
        } else {
            meta.status = "orphaned".into();
        }
    }
    #[cfg(not(unix))]
    let _ = dir;
}
