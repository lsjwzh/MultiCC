//! Directory-relative I/O for the browser and the session memory scopes.
use cap_fs_ext::{DirExt, FollowSymlinks, OpenOptionsFollowExt};
use cap_std::{
    ambient_authority,
    fs::{Dir, OpenOptions},
};
use std::{
    ffi::OsString,
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use super::memory_rel_valid;

#[derive(Debug)]
pub enum Error {
    Invalid,
    Employee,
    MissingParent,
    Io(io::Error),
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

pub struct FileTarget {
    pub absolute: PathBuf,
    dir: Dir,
    name: OsString,
}

pub fn safe_segment(value: &str) -> bool {
    !value.is_empty()
        && !matches!(value, "." | "..")
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
}

/// Browser aliases can stay inside the memory root. Scoped operations require
/// ordinary components so another session or scope cannot be reached by alias.
pub fn target(root: &Path, rel: &str, write: bool, scoped: bool) -> Result<FileTarget, Error> {
    if !memory_rel_valid(rel) {
        return Err(Error::Invalid);
    }
    let absolute = root.join(rel);
    let parent = absolute.parent().ok_or(Error::Invalid)?;
    let real = fs::canonicalize(root).map_err(|_| Error::Invalid)?;
    let canonical = |path: &Path| {
        let resolved = fs::canonicalize(path)?;
        if resolved.starts_with(&real) {
            Ok(resolved)
        } else {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "memory scope escaped",
            ))
        }
    };
    let mut existing = parent;
    let real_parent = loop {
        match canonical(existing) {
            Ok(path) => break path,
            Err(error)
                if error.kind() == io::ErrorKind::NotFound
                    && fs::symlink_metadata(existing)
                        .is_err_and(|e| e.kind() == io::ErrorKind::NotFound) =>
            {
                existing = existing
                    .parent()
                    .filter(|path| path.starts_with(root))
                    .ok_or(Error::Invalid)?;
            }
            Err(_) => return Err(Error::Invalid),
        }
    };
    let tail = real_parent
        .strip_prefix(&real)
        .map_err(|_| Error::Invalid)?;
    let name = absolute.file_name().ok_or(Error::Invalid)?;
    let existing_file = match fs::symlink_metadata(&absolute) {
        Ok(meta) if meta.is_symlink() && scoped => return Err(Error::Invalid),
        Ok(_) => Some(canonical(&absolute).map_err(|_| Error::Invalid)?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    if scoped && tail != existing.strip_prefix(root).map_err(|_| Error::Invalid)? {
        return Err(Error::Invalid);
    }
    if write && !scoped {
        let employee = root.join("_employees");
        let real_employee = fs::canonicalize(&employee).ok();
        if absolute.starts_with(&employee)
            || real_employee.is_some_and(|path| {
                real_parent.starts_with(&path)
                    || existing_file
                        .as_ref()
                        .is_some_and(|target| target.starts_with(&path))
            })
        {
            return Err(Error::Employee);
        }
    }
    if existing != parent {
        return Err(Error::MissingParent);
    }
    let (tail, name) = if !write && !scoped {
        if let Some(path) = existing_file.as_ref() {
            let file = path.strip_prefix(&real).map_err(|_| Error::Invalid)?;
            (
                file.parent().ok_or(Error::Invalid)?.to_owned(),
                file.file_name().ok_or(Error::Invalid)?.to_owned(),
            )
        } else {
            (tail.to_owned(), name.to_owned())
        }
    } else {
        (tail.to_owned(), name.to_owned())
    };
    let mut dir = Dir::open_ambient_dir(&real, ambient_authority())?;
    for part in tail.components() {
        dir = dir.open_dir_nofollow(part.as_os_str())?;
    }
    Ok(FileTarget {
        absolute,
        dir,
        name,
    })
}

fn open_options(read: bool) -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(read).write(!read).follow(FollowSymlinks::No);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NONBLOCK);
    }
    options
}

impl FileTarget {
    pub fn read(&self) -> io::Result<(String, fs::Metadata)> {
        let mut file = self
            .dir
            .open_with(&self.name, &open_options(true))?
            .into_std();
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "memory target is not a regular file",
            ));
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok((String::from_utf8_lossy(&bytes).into_owned(), metadata))
    }

    pub fn write(&self, text: &str) -> io::Result<fs::Metadata> {
        let mut name = self.name.clone();
        name.push(crate::state_file::temporary_suffix());
        let mut options = open_options(false);
        options.create_new(true);
        let mut file = self.dir.open_with(&name, &options)?.into_std();
        let result = (|| {
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            let metadata = file.metadata()?;
            drop(file);
            self.dir.rename(&name, &self.dir, &self.name)?;
            Ok(metadata)
        })();
        if result.is_err() {
            let _ = self.dir.remove_file(&name);
        }
        result
    }

    pub fn delete(&self) -> io::Result<()> {
        match self.dir.remove_file(&self.name) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }
}

pub fn ensure_scope(root: &Path, rel: &Path) -> io::Result<PathBuf> {
    let mut root_builder = fs::DirBuilder::new();
    root_builder.recursive(true);
    #[cfg_attr(windows, allow(unused_mut))] // mutated only by the unix mode() call
    let mut builder = cap_std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use cap_std::fs::DirBuilderExt as _;
        use std::os::unix::fs::DirBuilderExt as _;
        root_builder.mode(0o700);
        builder.mode(0o700);
    }
    root_builder.create(root)?;
    let mut path = fs::canonicalize(root)?;
    let mut dir = Dir::open_ambient_dir(&path, ambient_authority())?;
    for part in rel.components() {
        let std::path::Component::Normal(name) = part else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        match dir.create_dir_with(name, &builder) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        dir = dir.open_dir_nofollow(name)?;
        path.push(name);
    }
    Ok(path)
}
