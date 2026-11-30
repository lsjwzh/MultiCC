use napi::{bindgen_prelude::AsyncTask, Env, Result, Task};
use napi_derive::napi;
use std::{
    collections::VecDeque,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{SystemTime, UNIX_EPOCH},
};

pub(super) fn session_id(s: &str) -> bool {
    (1..=128).contains(&s.len())
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-'))
}
pub(super) fn mkdir(dir: &Path) -> io::Result<()> {
    let mut options = fs::DirBuilder::new();
    options.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        options.mode(0o700);
    }
    options.create(dir)
}
pub(super) fn write(file: &Path, value: &str) -> io::Result<()> {
    use std::io::Write;
    let mut options = fs::OpenOptions::new();
    options.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(file)?.write_all(value.as_bytes())
}
const BATCH_SIZE: usize = 32;
const CLAIM_DIR: &str = ".multicc-ledger-claim-";

fn names(dir: &Path, cancelled: &AtomicBool) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir)? {
        if cancelled.load(Ordering::Acquire) {
            break;
        }
        names.push(entry?.file_name().to_string_lossy().into_owned());
    }
    names.sort_unstable_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    Ok(names)
}

fn record_name(name: &str) -> bool {
    name.ends_with(".json") && !name.starts_with('.')
}

fn slot_number(name: &str) -> Option<u128> {
    let suffix = name.strip_prefix(CLAIM_DIR)?;
    (suffix.len() == 32 && suffix.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| u128::from_str_radix(suffix, 16).ok())
        .flatten()
}

fn version(file: &Path) -> Option<(u64, u64, u64, SystemTime)> {
    let meta = fs::symlink_metadata(file).ok()?;
    #[cfg(unix)]
    let id = {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino())
    };
    #[cfg(not(unix))]
    let id = (0, 0);
    Some((id.0, id.1, meta.len(), meta.modified().ok()?))
}

type Version = (u64, u64, u64, SystemTime);
struct Claim {
    owned: bool,
    path: PathBuf,
    version: Option<Version>,
}
impl Claim {
    fn acknowledge(self) {
        // Only the private copy can be removed. A producer is free to replace
        // the public filename at any point, including after this version check.
        if self.owned && self.version.is_some() && version(&self.path) == self.version {
            if fs::remove_file(&self.path).is_ok() {
                if let Some(slot) = self.path.parent() {
                    let _ = fs::remove_dir(slot);
                }
            }
        }
    }
}

struct Entry {
    name: String,
    // Existing claims are replayed oldest first, before the new public file.
    slot: Option<(u128, PathBuf)>,
}

struct Walk {
    dir: PathBuf,
    sessions: Option<VecDeque<String>>,
    session: String,
    entries: VecDeque<Entry>,
    next_slot: u128,
}

impl Walk {
    fn select(&mut self, sid: String, stop: &AtomicBool) {
        self.session = sid;
        let dir = self.dir.join(&self.session);
        let mut entries = Vec::new();
        for name in names(&dir, stop).unwrap_or_default() {
            if stop.load(Ordering::Acquire) {
                break;
            }
            if record_name(&name) {
                entries.push(Entry { name, slot: None });
            } else if let Some(serial) = slot_number(&name) {
                let path = dir.join(name);
                if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) {
                    continue;
                }
                self.next_slot = self.next_slot.max(serial.saturating_add(1));
                for name in names(&path, stop)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|n| record_name(n))
                {
                    entries.push(Entry {
                        name,
                        slot: Some((serial, path.clone())),
                    });
                }
            }
        }
        entries.sort_unstable_by(|a, b| {
            a.name
                .encode_utf16()
                .cmp(b.name.encode_utf16())
                .then_with(|| match (&a.slot, &b.slot) {
                    (Some((x, _)), Some((y, _))) => x.cmp(y),
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (None, None) => std::cmp::Ordering::Equal,
                })
        });
        self.entries = entries.into();
    }

    fn claim(&mut self, name: &str) -> io::Result<PathBuf> {
        let dir = self.dir.join(&self.session);
        let source = dir.join(name);
        let meta = fs::symlink_metadata(&source)?;
        if meta.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "a spool record must be a file",
            ));
        }
        loop {
            let slot = dir.join(format!("{CLAIM_DIR}{:032x}", self.next_slot));
            self.next_slot = self
                .next_slot
                .checked_add(1)
                .ok_or_else(|| io::Error::other("spool claim sequence exhausted"))?;
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            match builder.create(&slot) {
                Ok(()) => {}
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err),
            }
            // Exclusive directory creation means rename cannot overwrite a
            // claim left behind by an older worker or a crashed process.
            let claimed = slot.join(name);
            if let Err(err) = fs::rename(&source, &claimed) {
                let _ = fs::remove_dir(&slot);
                return Err(err);
            }
            return Ok(claimed);
        }
    }
}

fn contents(file: &Path, session: &Path, stop: &AtomicBool) -> Option<String> {
    // Relative symlinks still resolve against the original spool directory.
    let target = match fs::read_link(file) {
        Ok(target) => session.join(target),
        Err(_) => file.to_owned(),
    };
    // A malformed FIFO or device must not strand a cancelled worker in open/read.
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let mut input = options.open(target).ok()?;
    if !input.metadata().ok()?.is_file() {
        return None;
    }
    let mut raw = Vec::new();
    let mut chunk = [0; 16384];
    while !stop.load(Ordering::Acquire) {
        match input.read(&mut chunk) {
            Ok(0) => return Some(String::from_utf8_lossy(&raw).into_owned()),
            Ok(size) => raw.extend_from_slice(&chunk[..size]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    None
}

#[derive(Default)]
struct Delivery {
    lease: Option<fs::File>,
    delivering: bool,
    pending: VecDeque<Claim>,
    applied: VecDeque<Claim>,
}

struct Cursor {
    stop: AtomicBool,
    walk: Mutex<Walk>,
    // Cancellation waits only for an individual rename or acknowledgment,
    // never for another directory listing, file read, or full page.
    delivery: Mutex<Delivery>,
}
impl Cursor {
    fn acknowledge(&self) {
        loop {
            let mut state = self.delivery.lock().unwrap();
            match state.applied.pop_front() {
                Some(record) => record.acknowledge(),
                None => break,
            }
        }
    }

    fn page(&self) -> Result<String> {
        self.acknowledge();
        let mut walk = self.walk.lock().unwrap();
        if walk.sessions.is_none() {
            // A second instance, including a new process during shutdown, must
            // not consume a live cursor's recoverable claims. Process death
            // automatically releases this OS lock. It is outside fs.watch.
            let mut state = self.delivery.lock().unwrap();
            if self.stop.load(Ordering::Acquire) || !walk.dir.is_dir() {
                return Ok("null".into());
            }
            let parent = walk.dir.parent().unwrap_or(&walk.dir);
            let mut options = fs::OpenOptions::new();
            options.read(true).write(true).create(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let lock_path = parent.join(".spool-read.lock");
            let lease = match options
                .open(&lock_path)
                .or_else(|_| fs::File::open(&lock_path))
            {
                Ok(file) => file,
                // A temporarily unwritable data directory must not prevent the
                // server from starting. Leave its backlog for the next scan.
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem
                    ) =>
                {
                    return Ok("null".into())
                }
                Err(e) => return Err(napi::Error::from_reason(e.to_string())),
            };
            match lease.try_lock() {
                Ok(()) => state.lease = Some(lease),
                Err(fs::TryLockError::WouldBlock) => return Ok("null".into()),
                Err(fs::TryLockError::Error(e)) => {
                    return Err(napi::Error::from_reason(e.to_string()))
                }
            }
            drop(state);
            let Ok(items) = names(&walk.dir, &self.stop) else {
                return Ok("null".into());
            };
            walk.sessions = Some(items.into_iter().filter(|sid| session_id(sid)).collect());
        }
        let mut rows = Vec::new();
        let mut claims = VecDeque::new();
        while rows.len() < BATCH_SIZE && !self.stop.load(Ordering::Acquire) {
            let entry = match walk.entries.pop_front() {
                Some(entry) => entry,
                None => {
                    let Some(sid) = walk.sessions.as_mut().unwrap().pop_front() else {
                        break;
                    };
                    walk.select(sid, &self.stop);
                    continue;
                }
            };
            let (file, owned) = match entry.slot {
                Some((_, dir)) => (dir.join(&entry.name), true),
                None => {
                    let _guard = self.delivery.lock().unwrap();
                    if self.stop.load(Ordering::Acquire) {
                        break;
                    }
                    match walk.claim(&entry.name) {
                        Ok(path) => (path, true),
                        Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                        // Match the legacy best-effort read from a directory
                        // where a record cannot be renamed or unlinked.
                        Err(_) => (walk.dir.join(&walk.session).join(&entry.name), false),
                    }
                }
            };
            let stamp = version(&file);
            if stamp.is_none() {
                continue;
            }
            let raw = contents(&file, &walk.dir.join(&walk.session), &self.stop);
            if version(&file) != stamp {
                continue;
            }
            rows.push((walk.session.clone(), entry.name, raw));
            claims.push_back(Claim {
                owned,
                path: file,
                version: stamp,
            });
        }
        let mut delivery = self.delivery.lock().unwrap();
        if self.stop.load(Ordering::Acquire) {
            return Ok("null".into());
        }
        if !delivery.pending.is_empty() {
            return Err(napi::Error::from_reason("unapplied spool batch"));
        }
        delivery.pending = claims;
        Ok(serde_json::to_string(&rows).expect("spool rows serialize"))
    }
}

#[napi]
pub struct TurnSpoolCursor {
    inner: Arc<Cursor>,
}
#[napi]
impl TurnSpoolCursor {
    #[napi]
    pub fn next_page(&self) -> AsyncTask<TurnSpoolPage> {
        AsyncTask::new(TurnSpoolPage(self.inner.clone()))
    }
    #[napi]
    pub fn next_sync(&self) -> Result<String> {
        self.inner.page()
    }
    #[napi]
    pub fn begin_delivery(&self) {
        self.inner.delivery.lock().unwrap().delivering = true;
    }
    #[napi]
    pub fn end_delivery(&self) {
        let mut state = self.inner.delivery.lock().unwrap();
        state.delivering = false;
        if self.inner.stop.load(Ordering::Acquire) {
            state.lease.take();
        }
    }
    #[napi]
    pub fn applied(&self) -> Result<()> {
        let mut state = self.inner.delivery.lock().unwrap();
        let record = state
            .pending
            .pop_front()
            .ok_or_else(|| napi::Error::from_reason("missing spool acknowledgment"))?;
        if self.inner.stop.load(Ordering::Acquire) {
            // stop may have reentered through the transition callback.
            record.acknowledge();
        } else {
            state.applied.push_back(record);
        }
        Ok(())
    }
    #[napi]
    pub fn cancel(&self) {
        self.inner.stop.store(true, Ordering::Release);
        self.inner.acknowledge();
        let mut state = self.inner.delivery.lock().unwrap();
        if !state.delivering {
            state.lease.take();
        }
    }
}
pub struct TurnSpoolPage(Arc<Cursor>);
impl Task for TurnSpoolPage {
    type Output = String;
    type JsValue = String;
    fn compute(&mut self) -> Result<String> {
        self.0.page()
    }
    fn resolve(&mut self, _: Env, value: String) -> Result<String> {
        Ok(value)
    }
}

#[napi]
pub fn open_turn_spool(dir: String) -> TurnSpoolCursor {
    let next_slot = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    TurnSpoolCursor {
        inner: Arc::new(Cursor {
            stop: AtomicBool::new(false),
            walk: Mutex::new(Walk {
                dir: dir.into(),
                sessions: None,
                session: String::new(),
                entries: VecDeque::new(),
                next_slot,
            }),
            delivery: Mutex::new(Delivery::default()),
        }),
    }
}
