//! Bounded child-process execution for tmux and its FIFO helper.
use napi::Result;
use napi_derive::napi;
use std::{io, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
    time::timeout,
};

#[napi(object)]
pub struct TmuxOutput {
    pub stdout: String,
    pub stderr: String,
    pub message: Option<String>,
    pub code: Option<String>,
    pub status: Option<i32>,
    pub killed: bool,
    pub signal: Option<String>,
    pub path: String,
    pub spawnargs: Vec<String>,
}
async fn read(stream: impl AsyncRead + Unpin, which: &str) -> io::Result<Vec<u8>> {
    const LIMIT: u64 = 4 * 1024 * 1024;
    let mut bytes = Vec::new();
    stream.take(LIMIT + 1).read_to_end(&mut bytes).await?;
    if bytes.len() as u64 > LIMIT {
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            format!("{which} maxBuffer length exceeded"),
        ));
    }
    Ok(bytes)
}
#[napi]
pub async fn run_tmux_command(
    program: String,
    args: Vec<String>,
    terminal: bool,
) -> Result<TmuxOutput> {
    let mut out = TmuxOutput {
        stdout: String::new(),
        stderr: String::new(),
        message: None,
        code: None,
        status: None,
        killed: false,
        signal: None,
        path: program.clone(),
        spawnargs: args.clone(),
    };
    if program != "tmux" && program != "mkfifo" {
        return Err(napi::Error::from_reason("unsupported tmux executable"));
    }
    let mut cmd = Command::new(&program);
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if terminal {
        cmd.env("TERM", "xterm-256color")
            .env("COLORTERM", "truecolor");
    }
    let mut child = match cmd.spawn() {
        Ok(v) => v,
        Err(e) => {
            let code = match e.kind() {
                io::ErrorKind::NotFound => "ENOENT",
                io::ErrorKind::PermissionDenied => "EACCES",
                _ => "EIO",
            };
            out.message = Some(format!("spawn {program} {code}"));
            out.code = Some(code.into());
            return Ok(out);
        }
    };
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let result = timeout(Duration::from_secs(5), async {
        tokio::try_join!(read(stdout, "stdout"), read(stderr, "stderr"), child.wait())
    })
    .await;
    match result {
        Ok(Ok((stdout, stderr, status))) => {
            out.stdout = String::from_utf8_lossy(&stdout).into_owned();
            out.stderr = String::from_utf8_lossy(&stderr).into_owned();
            if !status.success() {
                out.status = status.code();
                out.message = Some(format!(
                    "Command failed: {program} {}\n{}",
                    args.join(" "),
                    out.stderr
                ));
                #[cfg(unix)]
                {
                    use std::os::unix::process::ExitStatusExt;
                    out.signal = status.signal().map(|n| match n {
                        libc::SIGTERM => "SIGTERM".into(),
                        libc::SIGINT => "SIGINT".into(),
                        libc::SIGKILL => "SIGKILL".into(),
                        other => other.to_string(),
                    });
                }
            }
        }
        failed => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            out.killed = true;
            out.signal = Some("SIGKILL".into());
            if let Ok(Err(e)) = failed {
                if e.kind() == io::ErrorKind::FileTooLarge {
                    out.code = Some("ERR_CHILD_PROCESS_STDIO_MAXBUFFER".into());
                }
                out.message = Some(e.to_string());
            } else {
                out.message = Some(format!("Command failed: {program} {}\n", args.join(" ")));
            }
        }
    }
    Ok(out)
}
