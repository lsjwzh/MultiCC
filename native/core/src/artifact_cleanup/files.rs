//! File operations scoped to a single artifact capability directory.
use cap_fs_ext::DirExt;
use cap_std::{
    ambient_authority,
    fs::{Dir, DirBuilder, OpenOptions},
};
use std::{
    ffi::OsStr,
    fs::File,
    io::{self, Write},
    path::{Component, Path},
    time::{SystemTime, UNIX_EPOCH},
};

use crate::http_send::FileStat;

pub enum Entry {
    Directory,
    File(ArtifactFile),
}

pub struct ArtifactFile {
    dir: Dir,
    relative: String,
    pub stat: FileStat,
}

impl ArtifactFile {
    pub fn open(&self) -> io::Result<File> {
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use cap_std::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NONBLOCK);
        }
        let file = self.dir.open_with(&self.relative, &options)?.into_std();
        if !file.metadata()?.is_file() {
            return Err(io::ErrorKind::NotFound.into());
        }
        Ok(file)
    }
}

pub fn open_root(root: &Path) -> io::Result<Dir> {
    let parent = root.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let name = root.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    Dir::open_ambient_dir(parent, ambient_authority())?.open_dir_nofollow(name)
}

pub fn lookup(root: &Path, id: &str, relative: &str) -> io::Result<Entry> {
    check_component(id)?;
    let root = open_root(root)?;
    if root.symlink_metadata(id)?.file_type().is_symlink() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let dir = root.open_dir_nofollow(id)?;
    if relative.is_empty() {
        return Ok(Entry::Directory);
    }
    let meta = dir.metadata(relative)?;
    if meta.is_dir() {
        return Ok(Entry::Directory);
    }
    if !meta.is_file() {
        return Err(io::ErrorKind::NotFound.into());
    }
    let modified = meta.modified()?.into_std();
    let milliseconds = |duration: std::time::Duration| {
        duration.as_secs() as f64 * 1000.0 + f64::from(duration.subsec_nanos()) / 1e6
    };
    let mtime_ms = match modified.duration_since(UNIX_EPOCH) {
        Ok(value) => milliseconds(value),
        Err(error) => -milliseconds(error.duration()),
    };
    Ok(Entry::File(ArtifactFile {
        dir,
        relative: relative.to_owned(),
        stat: FileStat {
            size: meta.len(),
            mtime_ms,
        },
    }))
}

/// The public filename appears only after the complete file is synced.
pub fn publish(root: &Path, id: &str, name: &str, bytes: &[u8]) -> io::Result<()> {
    write_publication(root, id, name, false, |file| file.write_all(bytes))
}

fn check_component(value: &str) -> io::Result<()> {
    let mut parts = Path::new(value).components();
    if !matches!(parts.next(), Some(Component::Normal(name)) if name == OsStr::new(value))
        || parts.next().is_some()
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    #[cfg(windows)]
    {
        let stem = value.split('.').next().unwrap_or_default().trim_end();
        let upper = stem.to_ascii_uppercase();
        let device = matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || ["COM", "LPT"].iter().any(|prefix| {
                upper.strip_prefix(*prefix).is_some_and(|n| {
                    matches!(
                        n,
                        "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                    )
                })
            });
        if device || value.contains(':') || value.ends_with(['.', ' ']) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
    }
    Ok(())
}

pub fn publication_id() -> io::Result<String> {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).map_err(|error| io::Error::other(error.to_string()))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// An explicit ID can reuse an existing directory. All writes stage a hidden
/// file in that directory so retries and parallel writes publish whole files.
pub fn write_publication(
    root: &Path,
    id: &str,
    name: &str,
    reuse: bool,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    check_component(id)?;
    check_component(name)?;
    let mut root_builder = std::fs::DirBuilder::new();
    root_builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        root_builder.mode(0o700);
    }
    match root_builder.create(root) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let root = open_root(root)?;
    #[cfg_attr(windows, allow(unused_mut))] // mutated only by the unix mode() call
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    {
        use cap_std::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    let created = match root.create_dir_with(id, &builder) {
        Ok(()) => true,
        Err(error) if reuse && error.kind() == io::ErrorKind::AlreadyExists => false,
        Err(error) => return Err(error),
    };
    let result = (|| {
        let dir = root.open_dir_nofollow(id)?;
        if dir
            .symlink_metadata(name)
            .is_ok_and(|meta| meta.file_type().is_symlink())
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use cap_std::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let staging = format!(".uploading-{}", publication_id()?);
        let mut file = dir.open_with(&staging, &options)?.into_std();
        let result = write(&mut file).and_then(|_| file.sync_all());
        drop(file);
        let result = result.and_then(|_| dir.rename(&staging, &dir, name));
        if result.is_err() {
            let _ = dir.remove_file(&staging);
        }
        result
    })();
    if result.is_err() && created && !reuse {
        // A concurrent explicit-ID writer may have used the new directory.
        // An empty-directory removal leaves its files intact.
        let _ = root.remove_dir(id);
    }
    result
}

pub struct ListedArtifact {
    pub id: String,
    pub modified: Option<SystemTime>,
    pub files: Vec<String>,
}

pub fn list(root: &Path) -> io::Result<Vec<ListedArtifact>> {
    let root = open_root(root)?;
    let mut artifacts = Vec::new();
    for entry in root.entries()? {
        let entry = entry?;
        let name = entry.file_name();
        let modified = root
            .symlink_metadata(&name)
            .ok()
            .and_then(|meta| meta.modified().ok())
            .map(|time| time.into_std());
        let mut files: Vec<String> = root
            .open_dir_nofollow(&name)
            .and_then(|dir| dir.entries())
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| !name.starts_with(".uploading-"))
            .collect();
        files.sort_unstable();
        artifacts.push(ListedArtifact {
            id: name.to_string_lossy().into_owned(),
            modified,
            files,
        });
    }
    artifacts.sort_unstable_by(|a, b| a.id.cmp(&b.id));
    Ok(artifacts)
}

pub fn remove(root: &Path, id: &str) -> io::Result<()> {
    check_component(id)?;
    let root = open_root(root)?;
    if root.symlink_metadata(id)?.is_dir() {
        root.remove_dir_all(id)
    } else {
        root.remove_file_or_symlink(id)
    }
}
