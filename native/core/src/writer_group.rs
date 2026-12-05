//! A writer lease remains live while any process in its POSIX group exists.
use fs2::FileExt;
#[cfg_attr(windows, allow(unused_imports))] // Duration paces the unix poll loop
use std::time::Duration;
use std::{
    fs::{File, OpenOptions},
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

pub const POLL_MS: u64 = 250;

/// The inherited descriptor covers the interval between spawn and PID
/// registration, including a daemon crash during that interval.
#[derive(Clone)]
pub struct ChatWriter(Arc<File>);

impl ChatWriter {
    pub fn path(root: &Path, turn: &str) -> io::Result<PathBuf> {
        if !turn.starts_with("turn_") || !crate::turn_ledger_contract::valid_id(turn) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid chat turn id",
            ));
        }
        Ok(root.join("chat-writers").join(format!("{turn}.lock")))
    }

    pub fn acquire(path: &Path) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)?;
        FileExt::try_lock_exclusive(&file)?;
        Ok(Self(Arc::new(file)))
    }

    pub fn held(path: &Path) -> io::Result<bool> {
        let file = match OpenOptions::new().read(true).write(true).open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error),
        };
        match FileExt::try_lock_exclusive(&file) {
            Ok(()) => Ok(false),
            Err(error) if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() => {
                Ok(true)
            }
            Err(error) => Err(error),
        }
    }

    pub fn inherit(&self, command: &mut tokio::process::Command) {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            let file = self.0.clone();
            // Only the child clears CLOEXEC. Concurrent spawns retain the
            // parent's CLOEXEC setting for this descriptor.
            unsafe {
                command.pre_exec(move || {
                    if libc::fcntl(file.as_raw_fd(), libc::F_SETFD, 0) == -1 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
        #[cfg(not(unix))]
        let _ = (&self.0, command);
    }
}

/// Process birth identity used to distinguish a recovered group leader from
/// a reused PID. Recovery signals the group only while the leader matches.
#[cfg(target_os = "linux")]
pub fn birth(pid: u32) -> Option<String> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, fields) = stat.rsplit_once(") ")?;
    let mut fields = fields.split_ascii_whitespace();
    let group: u32 = fields.nth(2)?.parse().ok()?;
    let started = fields.nth(16)?;
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    (group == pid).then(|| format!("{}:{started}", boot.trim()))
}

#[cfg(target_os = "macos")]
pub fn birth(pid: u32) -> Option<String> {
    let pid = i32::try_from(pid).ok()?;
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    let mut data = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let read = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            data.as_mut_ptr().cast(),
            size,
        )
    };
    if read != size {
        return None;
    }
    let data = unsafe { data.assume_init() };
    (data.pbi_pgid == pid as u32)
        .then(|| format!("{}:{}", data.pbi_start_tvsec, data.pbi_start_tvusec))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn birth(_pid: u32) -> Option<String> {
    None
}

/// Called by the process owner while it still owns the newly spawned group.
pub async fn stop_owned(pgid: u32) -> bool {
    #[cfg(unix)]
    if alive(pgid) {
        let Ok(target) = libc::pid_t::try_from(-i64::from(pgid)) else {
            return false;
        };
        unsafe { libc::kill(target, libc::SIGKILL) };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while alive(pgid) && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    !alive(pgid)
}

#[cfg(unix)]
pub fn alive(pgid: u32) -> bool {
    if pgid <= 1 {
        return false;
    }
    // Node's signal probe also treats an unrepresentable target as an error
    // other than ESRCH. It cannot establish that the writer is gone.
    let Ok(target) = libc::pid_t::try_from(-i64::from(pgid)) else {
        return true;
    };
    unsafe {
        libc::kill(target, 0) == 0
            || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
    }
}

#[cfg(not(unix))]
pub fn alive(_pgid: u32) -> bool {
    false
}
