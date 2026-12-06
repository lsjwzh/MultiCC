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
pub const WRITER_GUARD_FD_ENV: &str = "MULTICC_WRITER_GUARD_FD";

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
            command.env(WRITER_GUARD_FD_ENV, file.as_raw_fd().to_string());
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

#[cfg(unix)]
fn parse_guard_fd(raw: &str) -> Option<libc::c_int> {
    raw.trim().parse::<libc::c_int>().ok().filter(|&fd| fd >= 3)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn is_writer_lock_path(path: &Path) -> bool {
    let Some(parent) = path
        .parent()
        .and_then(|parent| parent.file_name())
        .and_then(|name| name.to_str())
    else {
        return false;
    };
    if parent != "chat-writers" {
        return false;
    }
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let name = name.strip_suffix(" (deleted)").unwrap_or(name);
    name.starts_with("turn_") && name.ends_with(".lock")
}

#[cfg(target_os = "macos")]
fn fd_path(fd: libc::c_int) -> Option<PathBuf> {
    use std::ffi::{CStr, OsStr};
    use std::os::unix::ffi::OsStrExt;
    let mut buf = [0u8; libc::PATH_MAX as usize];
    if unsafe { libc::fcntl(fd, libc::F_GETPATH, buf.as_mut_ptr().cast::<libc::c_char>()) } == -1 {
        return None;
    }
    let cstr = CStr::from_bytes_until_nul(&buf).ok()?;
    Some(PathBuf::from(OsStr::from_bytes(cstr.to_bytes())))
}

#[cfg(target_os = "linux")]
fn fd_path(fd: libc::c_int) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/self/fd/{fd}")).ok()
}

#[cfg(unix)]
fn is_guard_fd(fd: libc::c_int) -> bool {
    if fd < 3 {
        return false;
    }
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    if unsafe { libc::fstat(fd, stat.as_mut_ptr()) } != 0 {
        return false;
    }
    let stat = unsafe { stat.assume_init() };
    if (stat.st_mode & libc::S_IFMT) != libc::S_IFREG || stat.st_size != 0 {
        return false;
    }
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags == -1 || (flags & libc::O_ACCMODE) != libc::O_RDWR {
        return false;
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    if fd_path(fd).is_some_and(|path| !is_writer_lock_path(&path)) {
        return false;
    }
    true
}

/// Re-applies `FD_CLOEXEC` to an inherited writer guard descriptor so the
/// current bridge process keeps holding the turn's flock for its own lifetime,
/// while external CLIs and detached background processes it `exec`s will not
/// inherit it. Callers should also strip `WRITER_GUARD_FD_ENV` from spawned
/// child commands.
pub fn cloak_inherited_guard_fd() -> bool {
    #[cfg(unix)]
    {
        let Ok(raw) = std::env::var(WRITER_GUARD_FD_ENV) else {
            return false;
        };
        let Some(fd) = parse_guard_fd(&raw) else {
            return false;
        };
        if !is_guard_fd(fd) {
            return false;
        }
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        if flags == -1 {
            return false;
        }
        unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) != -1 }
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Closes an inherited parent-turn writer guard descriptor at process startup
/// (before spawning threads or child processes) and removes `WRITER_GUARD_FD_ENV`
/// from the environment. Used by long-lived MultiCC server processes so a nested
/// `multicc-gateway` launched inside a turn never pins the parent turn's lock.
pub fn close_inherited_guard_fd() -> bool {
    #[cfg(unix)]
    {
        let Ok(raw) = std::env::var(WRITER_GUARD_FD_ENV) else {
            return false;
        };
        std::env::remove_var(WRITER_GUARD_FD_ENV);
        let Some(fd) = parse_guard_fd(&raw) else {
            return false;
        };
        if !is_guard_fd(fd) {
            return false;
        }
        unsafe { libc::close(fd) == 0 }
    }
    #[cfg(not(unix))]
    {
        false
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

/// Checks whether either the process `pid` itself or the process group `pid`
/// still exists. Returns `true` conservatively on platforms where PID liveness
/// cannot be probed via `kill(2)`.
#[cfg(unix)]
pub fn process_or_group_alive(pid: u32) -> bool {
    if pid <= 1 {
        return false;
    }
    let Ok(target) = libc::pid_t::try_from(pid) else {
        return true;
    };
    let proc_alive = unsafe {
        libc::kill(target, 0) == 0
            || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
    };
    proc_alive || alive(pid)
}

#[cfg(not(unix))]
pub fn process_or_group_alive(_pid: u32) -> bool {
    true
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::os::fd::AsRawFd;
    use std::process::{Command, Stdio};
    use std::sync::Mutex;
    use std::time::{SystemTime, UNIX_EPOCH};

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    struct EnvReset;

    impl Drop for EnvReset {
        fn drop(&mut self) {
            std::env::remove_var(WRITER_GUARD_FD_ENV);
        }
    }

    struct TempRoot(PathBuf);

    impl TempRoot {
        fn new(label: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "multicc-writer-group-{label}-{}-{nanos}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn inherit_exports_guard_fd_env_without_clearing_parent_cloexec() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = TempRoot::new("inherit");
        let lock_path = ChatWriter::path(&root.0, "turn_inherit_test").unwrap();
        let guard = ChatWriter::acquire(&lock_path).unwrap();
        let expected_fd = guard.0.as_raw_fd();

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let output = runtime.block_on(async {
            let mut cmd = tokio::process::Command::new("/bin/sh");
            cmd.args(["-c", "printf '%s' \"$MULTICC_WRITER_GUARD_FD\""]);
            guard.inherit(&mut cmd);
            cmd.output().await.unwrap()
        });
        assert!(output.status.success());
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            expected_fd.to_string()
        );
        // Parent's descriptor must retain FD_CLOEXEC so unrelated concurrent spawns do not inherit it.
        assert_ne!(
            unsafe { libc::fcntl(expected_fd, libc::F_GETFD) } & libc::FD_CLOEXEC,
            0
        );
    }

    #[test]
    fn cloak_inherited_guard_fd_keeps_parent_flock_but_hides_from_execd_child() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _reset = EnvReset;
        let root = TempRoot::new("cloak");
        let lock_path = ChatWriter::path(&root.0, "turn_cloak_test").unwrap();
        let guard = ChatWriter::acquire(&lock_path).unwrap();
        // `dup` creates a descriptor referencing the same open file description
        // (and flock) with FD_CLOEXEC cleared, matching an inherited guard FD.
        let dup_fd = unsafe { libc::dup(guard.0.as_raw_fd()) };
        assert!(dup_fd >= 3, "expected valid dup fd, got {dup_fd}");
        drop(guard);

        assert!(ChatWriter::held(&lock_path).unwrap());
        assert_eq!(
            unsafe { libc::fcntl(dup_fd, libc::F_GETFD) } & libc::FD_CLOEXEC,
            0
        );

        std::env::set_var(WRITER_GUARD_FD_ENV, dup_fd.to_string());
        assert!(cloak_inherited_guard_fd());
        assert_ne!(
            unsafe { libc::fcntl(dup_fd, libc::F_GETFD) } & libc::FD_CLOEXEC,
            0
        );
        // Parent still holds the flock after cloaking.
        assert!(ChatWriter::held(&lock_path).unwrap());

        let mut child = Command::new("/bin/sh")
            .args(["-c", "echo ready; read _ || true"])
            .env_remove(WRITER_GUARD_FD_ENV)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut child_stdin = child.stdin.take().unwrap();
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        let mut ready = String::new();
        reader.read_line(&mut ready).unwrap();
        assert_eq!(ready.trim(), "ready");

        // Close the parent's descriptor while the exec'd child is still alive.
        assert_eq!(unsafe { libc::close(dup_fd) }, 0);
        assert!(
            !ChatWriter::held(&lock_path).unwrap(),
            "exec'd child must not hold the cloaked writer flock"
        );

        let _ = child_stdin.write_all(b"\n");
        drop(child_stdin);
        let status = child.wait().unwrap();
        assert!(status.success());
    }

    #[test]
    fn close_inherited_guard_fd_closes_guard_and_rejects_unrelated_descriptors() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _reset = EnvReset;
        let root = TempRoot::new("close");

        // 1. Valid 0-byte regular guard lock file is closed and env var is removed.
        let lock_path = ChatWriter::path(&root.0, "turn_close_test").unwrap();
        let guard = ChatWriter::acquire(&lock_path).unwrap();
        let dup_fd = unsafe { libc::dup(guard.0.as_raw_fd()) };
        assert!(dup_fd >= 3);
        drop(guard);
        assert!(ChatWriter::held(&lock_path).unwrap());

        std::env::set_var(WRITER_GUARD_FD_ENV, dup_fd.to_string());
        assert!(close_inherited_guard_fd());
        assert!(std::env::var_os(WRITER_GUARD_FD_ENV).is_none());
        let probe = unsafe { libc::fcntl(dup_fd, libc::F_GETFD) };
        let probe_err = io::Error::last_os_error().raw_os_error();
        assert_eq!(probe, -1);
        assert_eq!(probe_err, Some(libc::EBADF));
        assert!(!ChatWriter::held(&lock_path).unwrap());

        // 2. Non-empty file must never be closed, even at a lock-shaped path.
        let nonempty_path = ChatWriter::path(&root.0, "turn_nonempty").unwrap();
        let mut nonempty = OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(&nonempty_path)
            .unwrap();
        nonempty.write_all(b"keep").unwrap();
        nonempty.flush().unwrap();
        std::env::set_var(WRITER_GUARD_FD_ENV, nonempty.as_raw_fd().to_string());
        assert!(!close_inherited_guard_fd());
        assert!(std::env::var_os(WRITER_GUARD_FD_ENV).is_none());
        assert_ne!(
            unsafe { libc::fcntl(nonempty.as_raw_fd(), libc::F_GETFD) },
            -1
        );

        // 3. Unrelated 0-byte regular file must not be closed on macOS/Linux.
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            let other_path = root.0.join("unrelated.txt");
            let other = OpenOptions::new()
                .create(true)
                .truncate(true)
                .read(true)
                .write(true)
                .open(&other_path)
                .unwrap();
            std::env::set_var(WRITER_GUARD_FD_ENV, other.as_raw_fd().to_string());
            assert!(!close_inherited_guard_fd());
            assert_ne!(unsafe { libc::fcntl(other.as_raw_fd(), libc::F_GETFD) }, -1);
        }

        // 4. Pipe descriptor must never be closed.
        let mut pipe_fds: [libc::c_int; 2] = [-1, -1];
        assert_eq!(unsafe { libc::pipe(pipe_fds.as_mut_ptr()) }, 0);
        std::env::set_var(WRITER_GUARD_FD_ENV, pipe_fds[0].to_string());
        assert!(!close_inherited_guard_fd());
        assert_ne!(unsafe { libc::fcntl(pipe_fds[0], libc::F_GETFD) }, -1);
        unsafe {
            libc::close(pipe_fds[0]);
            libc::close(pipe_fds[1]);
        }

        // 5. Stdout (fd < 3) must never be closed.
        std::env::set_var(WRITER_GUARD_FD_ENV, "1");
        assert!(!close_inherited_guard_fd());
        assert_ne!(unsafe { libc::fcntl(1, libc::F_GETFD) }, -1);
    }
}
