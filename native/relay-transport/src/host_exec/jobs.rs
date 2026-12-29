use super::*;
use multicc_core::exact_secret::StreamRedactor;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncSeekExt};

pub(super) fn private_dir(path: &Path) -> Result<(), String> {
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
        if !temp_entry_owned_by_current_user(path) || metadata.mode() & 0o077 != 0 {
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
) -> std::io::Result<()> {
    let mut output = tokio::fs::File::from_std(file);
    let mut bytes = [0u8; 16384];
    let mut carry = 0;
    loop {
        let count = stream.read(&mut bytes[carry..]).await?;
        let total = count + carry;
        let split = match std::str::from_utf8(&bytes[..total]) {
            Err(err) if count != 0 && err.error_len().is_none() => err.valid_up_to(),
            _ => total,
        };
        let text = JsString::from_rust_str(&String::from_utf8_lossy(&bytes[..split]));
        output
            .write_all(&redactor.push(&text).utf8_lossy_bytes())
            .await?;
        if count == 0 {
            break;
        }
        bytes.copy_within(split..total, 0);
        carry = total - split;
    }
    output
        .write_all(&redactor.flush().utf8_lossy_bytes())
        .await?;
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
        .arg(dir.join(format!("{id}.exit")))
        .arg(command.as_std().get_program())
        .args(command.as_std().get_args());
    wrapper.process_group(0);
    wrapper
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
        let exit = dir.join(format!("{}.exit", meta.job_id));
        if let Some(code) = tokio::fs::read_to_string(&exit)
            .await
            .ok()
            .and_then(|raw| raw.trim().parse::<i32>().ok())
        {
            meta.exit_code = Some(code);
            meta.status = "done".into();
            meta.finished_at_ms = exit
                .metadata()
                .ok()
                .and_then(|info| info.modified().ok())
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map(|duration| duration.as_millis() as u64);
        } else {
            meta.status = "orphaned".into();
        }
    }
    #[cfg(not(unix))]
    let _ = dir;
}
