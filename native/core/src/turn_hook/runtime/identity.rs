use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
struct FileId {
    device: u64,
    inode: u64,
}

impl FileId {
    #[cfg(unix)]
    fn from_metadata(metadata: &fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
        }
    }

    fn directory(path: &Path) -> Result<Self, String> {
        let metadata = fs::symlink_metadata(path).map_err(|error| error.to_string())?;
        if !metadata.is_dir() {
            return Err("terminal launch path is no longer a directory".into());
        }
        #[cfg(unix)]
        return Ok(Self::from_metadata(&metadata));
        #[cfg(not(unix))]
        Err("terminal hook requires a POSIX file identity".into())
    }
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(super) struct Executable {
    pub(super) path: PathBuf,
    file: FileId,
    bytes: u64,
    modified_secs: i64,
    modified_nanos: i64,
}

impl Executable {
    pub(super) fn resolve(path: &Path) -> Result<Self, String> {
        if !path.is_absolute() {
            return Err("terminal executable must be resolved before launch".into());
        }
        let path = path.canonicalize().map_err(|error| error.to_string())?;
        Self::read(path)
    }

    fn read(path: PathBuf) -> Result<Self, String> {
        let metadata = fs::symlink_metadata(&path).map_err(|error| error.to_string())?;
        if !metadata.is_file() {
            return Err("terminal executable is not a regular file".into());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            if metadata.permissions().mode() & 0o111 == 0 {
                return Err("terminal executable is not runnable".into());
            }
            Ok(Self {
                path,
                file: FileId::from_metadata(&metadata),
                bytes: metadata.len(),
                modified_secs: metadata.mtime(),
                modified_nanos: metadata.mtime_nsec(),
            })
        }
        #[cfg(not(unix))]
        Err("terminal hook requires a POSIX executable".into())
    }

    pub(super) fn matches(&self) -> bool {
        Self::read(self.path.clone()).is_ok_and(|live| live == *self)
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct TrustBinding {
    root: PathBuf,
    root_id: FileId,
    cwd_id: FileId,
    home_id: FileId,
}

impl TrustBinding {
    pub(super) fn new(root: PathBuf, cwd: &Path, home: &Path) -> Result<Self, String> {
        if home == root.as_path() || !home.starts_with(&root) {
            return Err("Codex attempt home is outside its managed root".into());
        }
        Ok(Self {
            root_id: FileId::directory(&root)?,
            cwd_id: FileId::directory(cwd)?,
            home_id: FileId::directory(home)?,
            root,
        })
    }

    pub(super) fn validate(
        &self,
        cwd: &Path,
        root: &Path,
        home: &Path,
    ) -> Result<(), &'static str> {
        if root != self.root.as_path()
            || home == root
            || !home.starts_with(root)
            || !FileId::directory(root).is_ok_and(|id| id == self.root_id)
            || !FileId::directory(cwd).is_ok_and(|id| id == self.cwd_id)
            || !FileId::directory(home).is_ok_and(|id| id == self.home_id)
        {
            return Err("codex launch paths no longer match the approved terminal");
        }
        Ok(())
    }
}
