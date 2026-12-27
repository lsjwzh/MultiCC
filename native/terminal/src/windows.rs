use std::io::{self, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use portable_pty::{native_pty_system, CommandBuilder, MasterPty, PtySize};
use tokio::sync::mpsc;
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};

use super::{TerminalSize, TerminalSpec, OUTPUT_FRAME};

pub(super) struct Process {
    pub pid: u32,
    pub child: Child,
    pub reader: Reader,
    pub writer: Writer,
}

pub(super) struct Child {
    inner: Box<dyn portable_pty::Child + Send + Sync>,
    job: OwnedHandle,
}

pub(super) struct Reader {
    rx: mpsc::Receiver<io::Result<Vec<u8>>>,
    pending: Vec<u8>,
    offset: usize,
}
pub(super) struct Writer {
    master: Arc<Mutex<Box<dyn MasterPty + Send>>>,
    input: Arc<Mutex<Box<dyn Write + Send>>>,
}

fn size(size: TerminalSize) -> PtySize {
    PtySize {
        rows: size.rows,
        cols: size.cols,
        pixel_height: 0,
        pixel_width: 0,
    }
}

pub(super) fn job() -> io::Result<OwnedHandle> {
    let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    let job = unsafe { OwnedHandle::from_raw_handle(raw) };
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
        return Err(io::Error::last_os_error());
    }
    Ok(job)
}

pub(super) async fn spawn(spec: TerminalSpec) -> io::Result<Process> {
    tokio::task::spawn_blocking(move || {
        let job = job()?;
        let pair = native_pty_system()
            .openpty(size(spec.size))
            .map_err(io::Error::other)?;
        let output = pair.master.try_clone_reader().map_err(io::Error::other)?;
        let input = pair.master.take_writer().map_err(io::Error::other)?;
        let mut command = CommandBuilder::new(spec.program);
        command.args(spec.args);
        command.env("TERM", "xterm-256color");
        command.env("COLORTERM", "truecolor");
        for (key, value) in spec.env {
            match value {
                Some(value) => command.env(key, value),
                None => command.env_remove(key),
            }
        }
        if let Some(cwd) = spec.cwd {
            command.cwd(cwd);
        }
        let mut child = pair
            .slave
            .spawn_command(command)
            .map_err(io::Error::other)?;
        drop(pair.slave);
        let (Some(pid), Some(process)) = (child.process_id(), child.as_raw_handle()) else {
            let _ = child.kill();
            return Err(io::Error::other("terminal process has no handle"));
        };
        // portable-pty returns an already-started ConPTY process. Descendants
        // created before this assignment can escape the job. Atomic assignment
        // would require the Windows PTY launcher to set the job-list attribute
        // on its CreateProcessW call, or expose the suspended primary thread.
        if unsafe { AssignProcessToJobObject(job.as_raw_handle(), process) } == 0 {
            let error = io::Error::last_os_error();
            let _ = child.kill();
            return Err(error);
        }
        let (sender, receiver) = mpsc::channel(32);
        tokio::task::spawn_blocking(move || stream(output, sender));
        Ok(Process {
            pid,
            child: Child { inner: child, job },
            reader: Reader {
                rx: receiver,
                pending: Vec::new(),
                offset: 0,
            },
            writer: Writer {
                master: Arc::new(Mutex::new(pair.master)),
                input: Arc::new(Mutex::new(input)),
            },
        })
    })
    .await
    .map_err(io::Error::other)?
}

fn stream(mut output: Box<dyn Read + Send>, sender: mpsc::Sender<io::Result<Vec<u8>>>) {
    let mut bytes = [0; OUTPUT_FRAME];
    loop {
        match output.read(&mut bytes) {
            Ok(0) => break,
            Ok(count) => {
                if sender.blocking_send(Ok(bytes[..count].to_vec())).is_err() {
                    break;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => {
                let _ = sender.blocking_send(Err(error));
                break;
            }
        }
    }
}

impl Reader {
    pub async fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        if self.offset < self.pending.len() {
            let remaining = &self.pending[self.offset..];
            let count = remaining.len().min(bytes.len());
            bytes[..count].copy_from_slice(&remaining[..count]);
            self.offset += count;
            if self.offset >= self.pending.len() {
                self.pending.clear();
                self.offset = 0;
            }
            return Ok(count);
        }
        match self.rx.recv().await {
            None => Ok(0),
            Some(Ok(frame)) => {
                let count = frame.len().min(bytes.len());
                bytes[..count].copy_from_slice(&frame[..count]);
                if count < frame.len() {
                    self.pending = frame;
                    self.offset = count;
                }
                Ok(count)
            }
            Some(Err(error)) => Err(error),
        }
    }
}

impl Writer {
    pub async fn write(&self, bytes: &[u8]) -> io::Result<()> {
        let input = Arc::clone(&self.input);
        let bytes = bytes.to_vec();
        tokio::task::spawn_blocking(move || {
            let mut input = input.lock().unwrap();
            input.write_all(&bytes)?;
            input.flush()
        })
        .await
        .map_err(io::Error::other)?
    }

    pub async fn resize(&self, requested: TerminalSize) -> io::Result<()> {
        let master = Arc::clone(&self.master);
        tokio::task::spawn_blocking(move || {
            master
                .lock()
                .unwrap()
                .resize(size(requested))
                .map_err(io::Error::other)
        })
        .await
        .map_err(io::Error::other)?
    }
}

impl Child {
    pub fn try_wait(&mut self) -> io::Result<Option<(Option<i32>, Option<i32>)>> {
        self.inner
            .try_wait()
            .map(|status| status.map(|status| (Some(status.exit_code() as i32), None)))
    }

    pub async fn reap(&mut self) -> io::Result<(Option<i32>, Option<i32>)> {
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Some(exit) = self.try_wait()? {
                    return Ok(exit);
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await?
    }

    pub async fn terminate(&mut self, _reaped: bool) -> io::Result<()> {
        terminate_job(&self.job)
    }
}

pub(super) fn terminate_job(job: &OwnedHandle) -> io::Result<()> {
    if unsafe { TerminateJobObject(job.as_raw_handle(), 1) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
