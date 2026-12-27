//! `src/state/store.js` `writeTextAtomic` and `src/runtime-security.js`
//! `atomicWriteJson`, for state files Rust now owns.
//!
//! Same steps and tolerances: `mkdir -p` with the directory mode (chmod only
//! when the directory was just created), write a `<target>.tmp.<pid>.<n>`
//! sibling, fsync it (ENOTSUP/EINVAL tolerated), rename over the target, chmod
//! the target, fsync the directory (EISDIR/EBADF/EPERM tolerated), and remove
//! the temporary file on any failure.

use std::fs;
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;

use crate::js::serde::js_json_stringify_indent;

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Unique sibling name for native writes and the public Node fs adapter.
pub fn temporary_suffix() -> String {
    format!(
        ".tmp.{}.{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

pub const FILE_MODE: u32 = 0o600;
pub const DIR_MODE: u32 = 0o700;

pub struct AtomicWriteOptions {
    pub mode: u32,
    pub dir_mode: u32,
    pub enforce_dir_mode: bool,
}

impl Default for AtomicWriteOptions {
    fn default() -> Self {
        Self {
            mode: FILE_MODE,
            dir_mode: DIR_MODE,
            enforce_dir_mode: false,
        }
    }
}

fn tolerated_fsync(error: &io::Error) -> bool {
    #[cfg(unix)]
    {
        matches!(
            error.raw_os_error(),
            Some(libc_codes::ENOTSUP) | Some(libc_codes::EINVAL)
        )
    }
    #[cfg(not(unix))]
    {
        let _ = error;
        true
    }
}

#[cfg(unix)]
mod libc_codes {
    #[cfg(target_os = "linux")]
    pub const ENOTSUP: i32 = 95;
    #[cfg(not(target_os = "linux"))]
    pub const ENOTSUP: i32 = 45;
    pub const EINVAL: i32 = 22;
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) -> io::Result<()> {
    Ok(())
}

fn fsync_dir(dir: &Path) -> Result<(), (WriteStage, io::Error)> {
    #[cfg(unix)]
    {
        match fs::File::open(dir) {
            Ok(handle) => match handle.sync_all() {
                Err(error) if !tolerated_fsync(&error) => Err((WriteStage::FsyncDirectory, error)),
                _ => Ok(()),
            },
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => Ok(()),
            Err(error) => Err((WriteStage::OpenDirectory, error)),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}

/// Commit a directory entry change made separately from an atomic write.
pub(crate) fn sync_parent(path: &Path) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fsync_dir(parent).map_err(|(_, error)| error)
}

/// The step that failed inside an atomic write. The history file repository
/// needs it to report the same `syscall` Node does for the equivalent call
/// (`open` for a temp-file failure, `rename` for the replacement, `fsync` for a
/// durability failure, ...).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteStage {
    Mkdir,
    ChmodDir,
    OpenTemporary,
    Write,
    Fsync,
    BeforeRename,
    Rename,
    ChmodTarget,
    OpenDirectory,
    FsyncDirectory,
}

/// `String.prototype.replace`-free source of the Node fs error message for a
/// failed atomic write step. `path` is the operand Node would report; `dest` is
/// set only for the rename step.
#[derive(Debug)]
pub struct WriteFailure {
    pub stage: WriteStage,
    pub error: io::Error,
    pub path: PathBuf,
    pub dest: Option<PathBuf>,
}

impl WriteFailure {
    fn new(stage: WriteStage, error: io::Error, path: impl Into<PathBuf>) -> Self {
        Self {
            stage,
            error,
            path: path.into(),
            dest: None,
        }
    }
}

#[cfg(windows)]
fn is_transient_windows_rename_error(error: &io::Error) -> bool {
    const ERROR_ACCESS_DENIED: i32 = 5;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    matches!(
        error.raw_os_error(),
        Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION)
    )
}

#[cfg(any(windows, test))]
fn retry_rename_with<F, P>(mut op: F, is_transient: P) -> io::Result<()>
where
    F: FnMut() -> io::Result<()>,
    P: Fn(&io::Error) -> bool,
{
    const BACKOFF_MS: [u64; 6] = [5, 10, 20, 40, 80, 120];
    let mut attempt = 0usize;
    loop {
        match op() {
            Ok(()) => return Ok(()),
            Err(error) if attempt < BACKOFF_MS.len() && is_transient(&error) => {
                std::thread::sleep(std::time::Duration::from_millis(BACKOFF_MS[attempt]));
                attempt += 1;
            }
            Err(error) => return Err(error),
        }
    }
}

fn rename_replacing(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        retry_rename_with(|| fs::rename(from, to), is_transient_windows_rename_error)
    }
    #[cfg(not(windows))]
    {
        fs::rename(from, to)
    }
}

/// `writeTextAtomic(target, text, { mode, dirMode })`.
pub fn write_text_atomic(target: &Path, text: &str, mode: u32, dir_mode: u32) -> io::Result<()> {
    write_bytes_atomic(target, text.as_bytes(), mode, dir_mode)
}

/// Byte-preserving variant. The JS writer passed a string, but the history
/// repository accumulates already-encoded UTF-8 lines and must not decode them
/// again just to re-encode.
pub fn write_bytes_atomic(target: &Path, bytes: &[u8], mode: u32, dir_mode: u32) -> io::Result<()> {
    write_bytes_atomic_traced(target, bytes, mode, dir_mode).map_err(|failure| failure.error)
}

/// Run the store's backup rotation after the new file is durable and before
/// replacing the old primary. The hook must not publish an in-memory snapshot.
pub fn write_text_atomic_before_rename(
    target: &Path,
    text: &str,
    mode: u32,
    dir_mode: u32,
    before_rename: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    write_bytes_atomic_traced_before_rename(target, text.as_bytes(), mode, dir_mode, before_rename)
        .map_err(|failure| failure.error)
}

pub fn write_bytes_atomic_traced(
    target: &Path,
    bytes: &[u8],
    mode: u32,
    dir_mode: u32,
) -> Result<(), WriteFailure> {
    write_bytes_atomic_traced_before_rename(target, bytes, mode, dir_mode, || Ok(()))
}

pub fn write_bytes_atomic_traced_before_rename(
    target: &Path,
    bytes: &[u8],
    mode: u32,
    dir_mode: u32,
    before_rename: impl FnOnce() -> io::Result<()>,
) -> Result<(), WriteFailure> {
    write_bytes_atomic_with(
        target,
        bytes,
        AtomicWriteOptions {
            mode,
            dir_mode,
            enforce_dir_mode: false,
        },
        before_rename,
    )
}

pub fn write_bytes_atomic_with(
    target: &Path,
    bytes: &[u8],
    options: AtomicWriteOptions,
    before_rename: impl FnOnce() -> io::Result<()>,
) -> Result<(), WriteFailure> {
    let AtomicWriteOptions {
        mode,
        dir_mode,
        enforce_dir_mode,
    } = options;
    let dir = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let existed = dir.exists();
    // `writeTextAtomic` swallows EEXIST from the recursive mkdir and lets the
    // temp-file open surface the real failure (a file where a directory
    // belongs fails ENOTDIR there, exactly like Node).
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        // Match mkdirSync({recursive: true, mode}) for newly created ancestors.
        builder.mode(dir_mode);
    }
    if let Err(error) = builder.create(dir) {
        if error.kind() != io::ErrorKind::AlreadyExists {
            return Err(WriteFailure::new(WriteStage::Mkdir, error, dir));
        }
    }
    if !existed || enforce_dir_mode {
        set_mode(dir, dir_mode)
            .map_err(|error| WriteFailure::new(WriteStage::ChmodDir, error, dir))?;
    }
    let mut name = target.as_os_str().to_os_string();
    name.push(temporary_suffix());
    let temp = PathBuf::from(name);
    let result = (|| {
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(mode);
        }
        let mut handle = options
            .open(&temp)
            .map_err(|error| WriteFailure::new(WriteStage::OpenTemporary, error, &temp))?;
        handle
            .write_all(bytes)
            .map_err(|error| WriteFailure::new(WriteStage::Write, error, &temp))?;
        if let Err(error) = handle.sync_all() {
            if !tolerated_fsync(&error) {
                return Err(WriteFailure::new(WriteStage::Fsync, error, &temp));
            }
        }
        drop(handle);
        before_rename()
            .map_err(|error| WriteFailure::new(WriteStage::BeforeRename, error, target))?;
        rename_replacing(&temp, target).map_err(|error| WriteFailure {
            stage: WriteStage::Rename,
            error,
            path: temp.clone(),
            dest: Some(target.to_path_buf()),
        })?;
        set_mode(target, mode)
            .map_err(|error| WriteFailure::new(WriteStage::ChmodTarget, error, target))?;
        fsync_dir(dir).map_err(|(stage, error)| WriteFailure::new(stage, error, dir))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// Replace a tail without rewriting its prefix when the filesystem supports
/// copy-on-write clones. Unsupported filesystems return `Ok(false)`, leaving
/// the original untouched so the caller can use a full atomic replacement.
pub fn replace_tail_cow(
    source: &fs::File,
    target: &Path,
    expected_bytes: u64,
    keep_bytes: u64,
    tail: &[u8],
) -> Result<bool, WriteFailure> {
    replace_tail_cow_before_rename(source, target, expected_bytes, keep_bytes, tail, || Ok(()))
}

fn replace_tail_cow_before_rename(
    source: &fs::File,
    target: &Path,
    expected_bytes: u64,
    keep_bytes: u64,
    tail: &[u8],
    before_rename: impl FnOnce() -> io::Result<()>,
) -> Result<bool, WriteFailure> {
    if keep_bytes > expected_bytes {
        return Ok(false);
    }
    let mut name = target.as_os_str().to_os_string();
    name.push(format!(
        ".tmp.{}.{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let temp = PathBuf::from(name);
    if !clone_to_new_file(source, &temp) {
        return Ok(false);
    }
    let result = (|| {
        set_mode(&temp, FILE_MODE)
            .map_err(|error| WriteFailure::new(WriteStage::ChmodTarget, error, &temp))?;
        let mut file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&temp)
            .map_err(|error| WriteFailure::new(WriteStage::OpenTemporary, error, &temp))?;
        let len = file
            .metadata()
            .map_err(|error| WriteFailure::new(WriteStage::OpenTemporary, error, &temp))?
            .len();
        if len != expected_bytes {
            return Ok(false);
        }
        file.set_len(keep_bytes)
            .and_then(|()| file.seek(SeekFrom::Start(keep_bytes)).map(|_| ()))
            .and_then(|()| file.write_all(tail))
            .map_err(|error| WriteFailure::new(WriteStage::Write, error, &temp))?;
        if let Err(error) = file.sync_all() {
            if !tolerated_fsync(&error) {
                return Err(WriteFailure::new(WriteStage::Fsync, error, &temp));
            }
        }
        drop(file);
        before_rename()
            .map_err(|error| WriteFailure::new(WriteStage::BeforeRename, error, target))?;
        rename_replacing(&temp, target).map_err(|error| WriteFailure {
            stage: WriteStage::Rename,
            error,
            path: temp.clone(),
            dest: Some(target.to_path_buf()),
        })?;
        let dir = target.parent().unwrap_or_else(|| Path::new("."));
        fsync_dir(dir).map_err(|(stage, error)| WriteFailure::new(stage, error, dir))?;
        Ok(true)
    })();
    // Safe after rename too: the temporary name no longer exists.
    let _ = fs::remove_file(&temp);
    result
}

#[cfg(target_os = "macos")]
fn clone_to_new_file(source: &fs::File, temp: &Path) -> bool {
    use std::ffi::CString;
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = CString::new(temp.as_os_str().as_bytes()) else {
        return false;
    };
    // fclonefileat creates a new file or fails without modifying the source.
    unsafe { libc::fclonefileat(source.as_raw_fd(), libc::AT_FDCWD, path.as_ptr(), 0) == 0 }
}

#[cfg(target_os = "linux")]
fn clone_to_new_file(source: &fs::File, temp: &Path) -> bool {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    let Ok(file) = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(FILE_MODE)
        .open(temp)
    else {
        return false;
    };
    // FICLONE copies extents by reference; it does not modify the source.
    let cloned = unsafe { libc::ioctl(file.as_raw_fd(), libc::FICLONE, source.as_raw_fd()) == 0 };
    if !cloned {
        let _ = fs::remove_file(temp);
    }
    cloned
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn clone_to_new_file(_source: &fs::File, _temp: &Path) -> bool {
    false
}

/// `atomicWriteJson(file, value)`: `JSON.stringify(value, null, 2)`, 0600 in
/// a 0700 directory, no trailing newline.
pub fn write_json_atomic(target: &Path, value: &Value) -> io::Result<()> {
    write_text_atomic(
        target,
        &js_json_stringify_indent(value, "  "),
        FILE_MODE,
        DIR_MODE,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn indent_layout_matches_v8() {
        let value = json!({"version": 1, "presets": [{"a": [], "b": {}, "c": [1, "x"]}], "e": []});
        assert_eq!(
            js_json_stringify_indent(&value, "  "),
            "{\n  \"version\": 1,\n  \"presets\": [\n    {\n      \"a\": [],\n      \"b\": {},\n      \"c\": [\n        1,\n        \"x\"\n      ]\n    }\n  ],\n  \"e\": []\n}"
        );
        assert_eq!(js_json_stringify_indent(&json!([]), "  "), "[]");
        assert_eq!(js_json_stringify_indent(&json!("s"), "  "), "\"s\"");
    }

    #[test]
    fn writes_private_file_and_leaves_no_temp() {
        let dir = std::env::temp_dir().join(format!("multicc-state-file-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let target = dir.join("nested").join("x.json");
        write_json_atomic(&target, &json!({"ok": true})).unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "{\n  \"ok\": true\n}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let file_mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
            let dir_mode = fs::metadata(target.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(file_mode, 0o600);
            assert_eq!(dir_mode, 0o700);
        }
        let leftovers: Vec<_> = fs::read_dir(target.parent().unwrap())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(leftovers.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn retry_rename_recovers_from_transient_errors_and_stops_on_permanent_errors() {
        let mut attempts = 0usize;
        retry_rename_with(
            || {
                attempts += 1;
                if attempts < 3 {
                    Err(io::Error::new(io::ErrorKind::PermissionDenied, "av scan"))
                } else {
                    Ok(())
                }
            },
            |err| err.kind() == io::ErrorKind::PermissionDenied,
        )
        .unwrap();
        assert_eq!(attempts, 3);

        let mut permanent_attempts = 0usize;
        let err = retry_rename_with(
            || {
                permanent_attempts += 1;
                Err(io::Error::new(io::ErrorKind::NotFound, "missing"))
            },
            |err| err.kind() == io::ErrorKind::PermissionDenied,
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert_eq!(permanent_attempts, 1);
    }

    #[test]
    fn cow_tail_replacement_keeps_original_on_failure_and_cleans_up() {
        let dir = std::env::temp_dir().join(format!("multicc-cow-tail-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("history");
        fs::write(&target, b"old prefix\nold tail\n").unwrap();
        let source = fs::File::open(&target).unwrap();
        let failure =
            replace_tail_cow_before_rename(&source, &target, 20, 11, b"new tail\n", || {
                Err(io::Error::other("injected failure"))
            });
        match failure {
            Ok(false) => {} // This filesystem does not support cloning.
            Err(error) => assert_eq!(error.stage, WriteStage::BeforeRename),
            other => panic!("unexpected result: {other:?}"),
        }
        assert_eq!(fs::read(&target).unwrap(), b"old prefix\nold tail\n");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        let result = replace_tail_cow(&source, &target, 20, 11, b"new tail\n").unwrap();
        let expected: &[u8] = if result {
            b"old prefix\nnew tail\n"
        } else {
            b"old prefix\nold tail\n"
        };
        assert_eq!(fs::read(&target).unwrap(), expected);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        let _ = fs::remove_dir_all(&dir);
    }
}
