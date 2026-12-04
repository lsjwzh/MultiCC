//! The owner of a script run bounds both output pipes and reaps the shell on timeout.
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
};
#[cfg(unix)]
struct ProcessGroup(Option<u32>);
#[cfg(unix)]
impl Drop for ProcessGroup {
    fn drop(&mut self) {
        if let Some(pid) = self.0 {
            // The shell owns this group. Dropping the future must reap descendants too.
            unsafe {
                libc::kill(-(pid as i32), libc::SIGKILL);
            }
        }
    }
}
const LIMIT: usize = 4 * 1024 * 1024;
async fn output(stream: impl AsyncRead + Unpin, data: &mut Vec<u8>) -> std::io::Result<()> {
    stream.take((LIMIT + 1) as u64).read_to_end(data).await?;
    if data.len() > LIMIT {
        data.truncate(LIMIT);
        return Err(std::io::Error::other("script output exceeds limit"));
    }
    Ok(())
}
pub(super) async fn execute(
    command: &str,
    cwd: &Path,
    timeout: u64,
    cancel: &mut tokio::sync::watch::Receiver<()>,
) -> Option<(i32, String, bool)> {
    if cancel.has_changed().unwrap_or(true) {
        return None;
    }
    #[cfg(unix)]
    let mut shell = {
        let mut c = Command::new("/bin/sh");
        // The isolated group can outlive a hard-killed gateway. A shell-side
        // watcher treats EOF on the gateway's pipe as a request to reap it.
        c.process_group(0).stdin(Stdio::piped()).args([
            "-c",
            r#"
exec 3<&0
(
    IFS= read -r unused <&3
    kill -s KILL "-$$"
) >/dev/null 2>&1 &
watcher=$!
/bin/sh -c "$1" </dev/null 3<&-
status=$?
kill "$watcher" 2>/dev/null
wait "$watcher" 2>/dev/null
exit "$status"
"#,
            "multicc-cron",
            command,
        ]);
        c
    };
    #[cfg(windows)]
    let mut shell = {
        let mut c = Command::new("cmd.exe");
        c.stdin(Stdio::null()).args(["/D", "/S", "/C", command]);
        c
    };
    let child = shell
        .current_dir(cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn();
    let Ok(mut child) = child else {
        return Some((1, String::new(), false));
    };
    #[cfg(unix)]
    let _owner = child.stdin.take().expect("piped cron owner");
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    #[cfg(unix)]
    let mut group = ProcessGroup(child.id());
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let wait = tokio::time::timeout(Duration::from_millis(timeout), async {
        tokio::try_join!(
            child.wait(),
            output(stdout, &mut out),
            output(stderr, &mut err)
        )
    });
    let result = tokio::select! {
        biased;
        _ = cancel.changed() => {
            #[cfg(unix)]
            drop(group);
            let _ = child.kill().await;
            return None;
        }
        result = wait => result,
    };
    let (code, timed) = match result {
        Ok(Ok((status, (), ()))) => {
            #[cfg(unix)]
            {
                group.0 = None;
            }
            (status.code().unwrap_or(1), false)
        }
        failed => {
            #[cfg(unix)]
            drop(group);
            let _ = child.kill().await;
            (1, failed.is_err())
        }
    };
    let output = [out, err]
        .iter()
        .filter(|b| !b.is_empty())
        .map(|b| String::from_utf8_lossy(b))
        .collect::<Vec<_>>()
        .join("\n");
    Some((code, output.trim().into(), timed))
}
