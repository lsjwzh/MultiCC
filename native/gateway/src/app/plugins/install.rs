use super::{
    catalog::{self, Asset, Dependency},
    discovery,
};
use multicc_core::plugin_routes::package;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Debug)]
pub(super) struct Failure {
    pub status: u16,
    pub code: &'static str,
    pub message: String,
    pub state: Option<Value>,
}

impl Failure {
    pub fn new(status: u16, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
            state: None,
        }
    }

    pub fn payload(&self) -> Value {
        let mut value = json!({"code":self.code,"error":self.message});
        if let Some(state) = &self.state {
            value["state"] = state.clone();
        }
        value
    }

    pub fn internal(error: impl std::fmt::Display) -> Self {
        Self::new(500, "failed", error.to_string())
    }
}

type Result<T> = std::result::Result<T, Failure>;

pub(super) async fn download(asset: &Asset) -> Result<Vec<u8>> {
    if asset.size > catalog::ASSET_LIMIT {
        return Err(Failure::new(
            502,
            "size",
            format!("package size {} is out of range", asset.size),
        ));
    }
    let fail = |error: reqwest::Error| Failure::new(502, "download", error.to_string());
    let client = catalog::client(&asset.url, asset.local, 600).map_err(fail)?;
    let mut response = client
        .get(asset.url.clone())
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(fail)?;
    let mut bytes = Vec::new();
    let mut hash = Sha256::new();
    while let Some(chunk) = response.chunk().await.map_err(fail)? {
        if chunk.len() > asset.size.saturating_sub(bytes.len()) {
            return Err(Failure::new(
                502,
                "size",
                format!("package is larger than the listed {} bytes", asset.size),
            ));
        }
        hash.update(&chunk);
        bytes.extend_from_slice(&chunk);
    }
    if bytes.len() != asset.size {
        return Err(Failure::new(
            502,
            "size",
            format!("got {} bytes, the list says {}", bytes.len(), asset.size),
        ));
    }
    let actual = format!("{:x}", hash.finalize());
    if actual != asset.sha256 {
        return Err(Failure::new(
            502,
            "checksum",
            format!("sha256 {actual} does not match the list"),
        ));
    }
    Ok(bytes)
}

fn ensure_directory(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)?;
    if !fs::symlink_metadata(path)?.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "plugin storage is not a directory",
        ));
    }
    Ok(())
}

fn real_directory_or_missing(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => Ok(true),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "plugin path is not a directory",
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

pub(super) struct Stage(PathBuf, std::cell::Cell<bool>);

impl Drop for Stage {
    fn drop(&mut self) {
        if self.1.get() {
            return;
        }
        if let Err(e) = package::remove(&self.0) {
            eprintln!("[multicc] plugin staging cleanup {}: {e}", self.0.display());
        }
    }
}

impl Stage {
    pub fn create(root: &Path, id: &str) -> Result<Self> {
        ensure_directory(root).map_err(Failure::internal)?;
        let base = root.join(".staging");
        ensure_directory(&base).map_err(Failure::internal)?;
        package::sweep(&base, chrono::Utc::now().timestamp_millis() as f64);
        let mut random = [0u8; 8];
        getrandom::fill(&mut random).map_err(Failure::internal)?;
        let path = base.join(format!(
            "{id}.{}.{:016x}",
            std::process::id(),
            u64::from_be_bytes(random)
        ));
        fs::create_dir(&path).map_err(Failure::internal)?;
        Ok(Self(path, std::cell::Cell::new(false)))
    }

    pub fn prepare(
        root: &Path,
        id: &str,
        version: &str,
        bytes: Vec<u8>,
        expected_dependencies: &[Dependency],
    ) -> Result<Self> {
        let stage = Self::create(root, id)?;
        let incoming = stage.0.join("incoming");
        package::unpack(bytes, incoming.join(id)).map_err(|e| Failure::new(422, "package", e))?;
        let plugin = discovery::inspect(&incoming, id, "user").ok_or_else(|| {
            Failure::new(
                422,
                "package",
                "the package has no valid plugin.json for this id",
            )
        })?;
        if plugin.manifest["version"] != version {
            return Err(Failure::new(
                422,
                "mismatch",
                format!(
                    "the package is version {}, the list says {version}",
                    plugin.manifest["version"]
                ),
            ));
        }
        if catalog::parse_dependencies(&plugin.manifest["dependencies"]).as_deref()
            != Some(expected_dependencies)
        {
            return Err(Failure::new(
                422,
                "mismatch",
                format!("the package dependencies do not match the signed catalog for {id}"),
            ));
        }
        let binary = plugin.binary.ok_or_else(|| {
            Failure::new(
                422,
                "package",
                "the package has no engine binary for this platform",
            )
        })?;
        package::executable(&binary).map_err(Failure::internal)?;
        Ok(stage)
    }

    pub fn change(self, root: &Path, id: &str, change: Change) -> Result<Value> {
        let previous_root = root.join(".previous");
        ensure_directory(&previous_root).map_err(Failure::internal)?;
        let current = root.join(id);
        let previous = previous_root.join(id);
        let has_current = real_directory_or_missing(&current).map_err(Failure::internal)?;
        let has_previous = real_directory_or_missing(&previous).map_err(Failure::internal)?;
        let current_version = package::version(&current);
        let previous_version = package::version(&previous);
        let parked = self.0.join("parked");
        match change {
            Change::Install(version) => {
                if has_current {
                    if has_previous {
                        fs::rename(&previous, &parked).map_err(Failure::internal)?;
                    }
                    if let Err(e) = fs::rename(&current, &previous) {
                        self.restore(&parked, &previous, e)?;
                    }
                }
                if let Err(e) = fs::rename(self.0.join("incoming").join(id), &current) {
                    if has_current {
                        self.restore_if_present(&previous, &current)?;
                        self.restore_if_present(&parked, &previous)?;
                    }
                    return Err(Failure::internal(e));
                }
                Ok(json!({"id":id,"version":version,"replaced":current_version}))
            }
            Change::Rollback => {
                if !has_previous {
                    return Err(Failure::new(
                        409,
                        "noPrevious",
                        format!("{id} has no earlier version to go back to"),
                    ));
                }
                if has_current {
                    fs::rename(&current, &parked).map_err(Failure::internal)?;
                }
                if let Err(e) = fs::rename(&previous, &current) {
                    self.restore(&parked, &current, e)?;
                }
                if has_current {
                    if let Err(e) = fs::rename(&parked, &previous) {
                        self.restore_if_present(&current, &previous)?;
                        self.restore(&parked, &current, e)?;
                    }
                }
                Ok(json!({"id":id,"version":previous_version,"replaced":current_version}))
            }
            Change::Uninstall => {
                if !has_current {
                    return Err(Failure::new(
                        404,
                        "notInstalled",
                        format!("{id} is not installed here"),
                    ));
                }
                fs::rename(&current, &parked).map_err(Failure::internal)?;
                if has_previous {
                    if let Err(e) = fs::rename(&previous, self.0.join("previous")) {
                        self.restore(&parked, &current, e)?;
                    }
                }
                Ok(json!({"id":id,"version":current_version}))
            }
        }
    }

    fn restore(&self, from: &Path, to: &Path, error: io::Error) -> Result<()> {
        self.restore_if_present(from, to)?;
        Err(Failure::internal(error))
    }

    fn restore_if_present(&self, from: &Path, to: &Path) -> Result<()> {
        if package::exists(from) {
            fs::rename(from, to).map_err(|e| {
                // Keep parked versions for recovery if the filesystem refused restoration.
                self.1.set(true);
                let recovery = self.0.with_extension("recovery");
                let location = if fs::rename(&self.0, &recovery).is_ok() {
                    recovery
                } else {
                    self.0.clone()
                };
                Failure::internal(format!(
                    "plugin transaction recovery required in {}: {e}",
                    location.display()
                ))
            })?;
        }
        Ok(())
    }
}

pub(super) enum Change {
    Install(String),
    Rollback,
    Uninstall,
}
