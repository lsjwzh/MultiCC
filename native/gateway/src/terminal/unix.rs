use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::unix::AsyncFd;
use tokio::process::Command;

use super::{TerminalSize, TerminalSpec};

pub(super) struct Process {
    pub pid: u32,
    pub child: Child,
    pub reader: Reader,
    pub writer: Writer,
}

pub(super) struct Child {
    inner: tokio::process::Child,
    session: libc::pid_t,
}

pub(super) struct Reader(Arc<AsyncFd<OwnedFd>>);
pub(super) struct Writer(Arc<AsyncFd<OwnedFd>>);

fn winsize(size: TerminalSize) -> libc::winsize {
    libc::winsize {
        ws_row: size.rows,
        ws_col: size.cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    }
}

fn check(result: libc::c_int) -> io::Result<()> {
    if result == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn open(size: TerminalSize) -> io::Result<(OwnedFd, OwnedFd)> {
    let mut master = -1;
    let mut slave = -1;
    let mut window = winsize(size);
    check(unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut window,
        )
    })?;
    let (master, slave) = unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
    for fd in [&master, &slave] {
        check(unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) })?;
    }
    check(unsafe { libc::fcntl(master.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) })?;
    Ok((master, slave))
}

pub(super) async fn spawn(spec: TerminalSpec) -> io::Result<Process> {
    let (master, slave) = open(spec.size)?;
    #[allow(deprecated)]
    // tokio deprecated AsyncFd::new in favor of an I/O-safety API; migration is tracked separately
    #[allow(deprecated)]
    // tokio deprecated AsyncFd::new for an I/O-safety API; migration is tracked separately
    let master = Arc::new(AsyncFd::new(master)?);
    let slave = File::from(slave);
    let mut command = Command::new(spec.program);
    command
        .args(spec.args)
        .stdin(Stdio::from(slave.try_clone()?))
        .stdout(Stdio::from(slave.try_clone()?))
        .stderr(Stdio::from(slave))
        .env("TERM", "xterm-256color")
        .env("COLORTERM", "truecolor")
        .kill_on_drop(true);
    for (key, value) in spec.env {
        match value {
            Some(value) => {
                command.env(key, value);
            }
            None => {
                command.env_remove(key);
            }
        }
    }
    if let Some(cwd) = spec.cwd {
        command.current_dir(cwd);
    }
    // Only async-signal-safe calls may run between fork and exec. fd 0
    // already points at the slave when the pre_exec hook runs.
    unsafe {
        command.as_std_mut().pre_exec(|| {
            check(libc::setsid())?;
            check(libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY as _, 0))?;
            check(libc::tcsetpgrp(libc::STDIN_FILENO, libc::getpgrp()))
        });
    }
    let inner = command.spawn()?;
    let pid = inner
        .id()
        .ok_or_else(|| io::Error::other("terminal process has no pid"))?;
    Ok(Process {
        pid,
        child: Child {
            inner,
            session: pid as libc::pid_t,
        },
        reader: Reader(Arc::clone(&master)),
        writer: Writer(master),
    })
}

impl Reader {
    pub async fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        loop {
            let mut ready = self.0.readable().await?;
            if let Ok(result) = ready.try_io(|fd| {
                let count =
                    unsafe { libc::read(fd.as_raw_fd(), bytes.as_mut_ptr().cast(), bytes.len()) };
                if count >= 0 {
                    return Ok(count as usize);
                }
                let error = io::Error::last_os_error();
                if error.raw_os_error() == Some(libc::EIO) {
                    return Ok(0); // Linux PTY EOF after the last slave closes.
                }
                Err(error)
            }) {
                match result {
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    result => return result,
                }
            }
        }
    }
}

impl Writer {
    pub async fn write(&self, mut remaining: &[u8]) -> io::Result<()> {
        while !remaining.is_empty() {
            let mut ready = self.0.writable().await?;
            if let Ok(result) = ready.try_io(|fd| {
                let count = unsafe {
                    libc::write(fd.as_raw_fd(), remaining.as_ptr().cast(), remaining.len())
                };
                if count < 0 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(count as usize)
                }
            }) {
                match result {
                    Ok(0) => return Err(io::Error::from(io::ErrorKind::WriteZero)),
                    Ok(count) => remaining = &remaining[count..],
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(error) => return Err(error),
                }
            }
        }
        Ok(())
    }

    pub async fn resize(&self, size: TerminalSize) -> io::Result<()> {
        check(unsafe { libc::ioctl(self.0.as_raw_fd(), libc::TIOCSWINSZ, &winsize(size)) })
    }
}

fn exit(status: ExitStatus) -> (Option<i32>, Option<i32>) {
    (status.code(), status.signal())
}

impl Child {
    pub fn try_wait(&mut self) -> io::Result<Option<(Option<i32>, Option<i32>)>> {
        self.inner.try_wait().map(|status| status.map(exit))
    }

    pub async fn reap(&mut self) -> io::Result<(Option<i32>, Option<i32>)> {
        tokio::time::timeout(Duration::from_secs(3), self.inner.wait())
            .await?
            .map(exit)
    }

    pub async fn terminate(&mut self, reaped: bool) -> io::Result<()> {
        terminate_session(self.session, !reaped).await
    }
}

pub(super) async fn terminate_session(session: libc::pid_t, graceful: bool) -> io::Result<()> {
    // Interactive job control creates additional process groups in the
    // controlling session alongside the initial foreground group.
    let signaled = signal_pid(-session, libc::SIGTERM);
    let term = signal_session(session, libc::SIGTERM).await;
    if graceful
        && (signaled.as_ref().is_ok_and(|value| *value) || term.as_ref().is_ok_and(|value| *value))
    {
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let killed = signal_pid(-session, libc::SIGKILL);
    let sweep = signal_session(session, libc::SIGKILL).await;
    signaled.and(term).and(killed).and(sweep).map(|_| ())
}

fn signal_pid(pid: libc::pid_t, signal: libc::c_int) -> io::Result<bool> {
    match check(unsafe { libc::kill(pid, signal) }) {
        Ok(()) => Ok(true),
        Err(error) if error.raw_os_error() == Some(libc::ESRCH) => Ok(false),
        Err(error) => Err(error),
    }
}

async fn signal_session(session: libc::pid_t, signal: libc::c_int) -> io::Result<bool> {
    let mut command = Command::new("/bin/ps");
    command
        .args(["-A", "-o", "pid="])
        .env("LC_ALL", "C")
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(2), command.output()).await??;
    if !output.status.success() {
        return Err(io::Error::other("cannot enumerate terminal process groups"));
    }
    let mut signaled = false;
    for pid in String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .filter_map(|part| part.parse::<libc::pid_t>().ok())
    {
        if pid > 0 && unsafe { libc::getsid(pid) } == session {
            signaled |= signal_pid(pid, signal)?;
        }
    }
    Ok(signaled)
}
