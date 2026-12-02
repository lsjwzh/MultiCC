use std::fs;
use std::io;
use std::path::Path;
use std::time::UNIX_EPOCH;

pub const COLLECTIONS: [&str; 4] = [
    "codex-session-homes",
    "codex-homes",
    "codex-attempt-homes",
    "zcode-homes",
];

fn modified_ms(metadata: &fs::Metadata) -> io::Result<f64> {
    let modified = metadata.modified()?;
    Ok(match modified.duration_since(UNIX_EPOCH) {
        Ok(delta) => delta.as_secs_f64() * 1000.,
        Err(error) => -error.duration().as_secs_f64() * 1000.,
    })
}

fn is_stale(path: &Path, cutoff: f64) -> io::Result<bool> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() || modified_ms(&metadata)? >= cutoff {
        return Ok(false);
    }
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            let modified = fs::symlink_metadata(entry.path()).and_then(|m| modified_ms(&m));
            if modified.is_ok_and(|time| time >= cutoff) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

pub fn sweep(root: &Path, cutoff: f64) -> io::Result<u32> {
    let mut removed = 0;
    for name in COLLECTIONS {
        let collection = root.join(name);
        if !fs::symlink_metadata(&collection).is_ok_and(|info| info.is_dir()) {
            continue;
        }
        for entry in fs::read_dir(&collection)? {
            let path = entry?.path();
            if is_stale(&path, cutoff).unwrap_or(false) {
                match fs::remove_dir_all(&path) {
                    Ok(()) => removed += 1,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => removed += 1,
                    Err(_) => {}
                }
            }
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    #[test]
    fn sweep_uses_the_bounded_collections_and_cutoff() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("multicc-home-sweep-{}-{stamp}", std::process::id()));
        let home = root.join("codex-homes").join("session");
        let unrelated = root.join("assist").join("snapshots");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&unrelated).unwrap();
        let modified = modified_ms(&fs::symlink_metadata(&home).unwrap()).unwrap();

        assert_eq!(sweep(&root, modified).unwrap(), 0);
        assert_eq!(sweep(&root, modified + 1.).unwrap(), 1);
        assert!(!home.exists());
        assert!(unrelated.exists());
        fs::remove_dir_all(root).unwrap();
    }
}
