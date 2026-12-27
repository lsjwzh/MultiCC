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
#[cfg(windows)]
struct WindowsJob {
    handle: Option<std::os::windows::io::OwnedHandle>,
}
#[cfg(windows)]
impl WindowsJob {
    fn new_for_child(child: &tokio::process::Child) -> Option<Self> {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
            SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };
        let raw_process = child.raw_handle()?;
        let raw_job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if raw_job.is_null() {
            return None;
        }
        let job = unsafe { OwnedHandle::from_raw_handle(raw_job) };
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of_val(&limits) as u32,
            )
        } == 0
        {
            return None;
        }
        if unsafe { AssignProcessToJobObject(job.as_raw_handle(), raw_process) } == 0 {
            return None;
        }
        Some(Self { handle: Some(job) })
    }
    fn disarm(&mut self) {
        self.handle = None;
    }
}
#[cfg(windows)]
impl Drop for WindowsJob {
    fn drop(&mut self) {
        if let Some(job) = self.handle.take() {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::System::JobObjects::TerminateJobObject;
            unsafe {
                TerminateJobObject(job.as_raw_handle(), 1);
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
        use std::os::windows::process::CommandExt;
        let mut c = Command::new("cmd.exe");
        c.stdin(Stdio::null()).args(["/D", "/S", "/C"]);
        c.as_std_mut().raw_arg(format!("\"{command}\""));
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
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
    #[cfg(windows)]
    let mut job = WindowsJob::new_for_child(&child);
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
            #[cfg(windows)]
            drop(job);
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
            #[cfg(windows)]
            if let Some(ref mut j) = job {
                j.disarm();
            }
            (status.code().unwrap_or(1), false)
        }
        failed => {
            #[cfg(unix)]
            drop(group);
            #[cfg(windows)]
            drop(job);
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
