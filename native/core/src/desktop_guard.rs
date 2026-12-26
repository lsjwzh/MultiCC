//! Desktop-capture PATH guard for session children.
//!
//! A session shell must never execute `screencapture`, `osascript` or
//! `cliclick` directly: macOS TCC attributes them to the front gateway
//! process and re-prompts the user for Screen Recording / Accessibility —
//! the exact incident this guard eliminates. The gateway installs refusal
//! stubs for those binaries under its data root and puts the stub dir first
//! on PATH for every session child (web-chat Claude/Codex/generic CLI
//! launches and managed terminals alike).
//!
//! The stubs honour `MULTICC_DESKTOP_GUARD_BYPASS=1` as an explicit escape
//! hatch for deliberate raw calls. This is defense-in-depth on top of the
//! prompt guard in `host_prompts::DESKTOP_CAPTURE_GUARD`, not a sandbox
//! boundary: a determined caller can still invoke absolute paths.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};

/// Bin dir (under the gateway data root) that receives the refusal stubs.
pub const BIN_DIR: &str = "desktop-guard/bin";

/// Env var an explicit, user-approved escape hatch sets before a guarded
/// binary may run from a session shell.
pub const BYPASS_ENV: &str = "MULTICC_DESKTOP_GUARD_BYPASS";

/// Binaries that must route through the multicc-computer-use skill (cdpd
/// Agent channel) instead of running inside a session shell.
pub const GUARDED_BINARIES: &[&str] = &["screencapture", "osascript", "cliclick"];

#[cfg(unix)]
const SHIM_TEMPLATE: &str = r#"#!/bin/sh
# multicc desktop guard: `__NAME__` must not run from MultiCC session shells —
# macOS TCC attributes it to multicc-gateway and re-prompts the user for
# Screen Recording / Accessibility. Use the multicc-computer-use skill
# (mcu.sh) instead; it routes through the cdpd Agent channel.
if [ -n "$__BYPASS__" ]; then
  guard_dir=$(/usr/bin/dirname "$0")
  PATH=$(/usr/bin/printf '%s' "$PATH" | /usr/bin/tr ':' '\n' | /usr/bin/grep -vF "$guard_dir" | /usr/bin/tr '\n' ':')
  PATH=${PATH%:}
  export PATH
  exec /usr/bin/env "__NAME__" "$@"
fi
/usr/bin/printf '%s\n' "multicc desktop guard: __NAME__ is blocked in MultiCC sessions (Screen Recording/Accessibility prompts would be attributed to multicc-gateway)." >&2
/usr/bin/printf '%s\n' "Use the multicc-computer-use skill (mcu.sh) instead, or export __BYPASS__=1 for a deliberate raw call." >&2
exit 126
"#;

#[cfg(unix)]
fn shim_source(name: &str) -> String {
    SHIM_TEMPLATE
        .replace("__NAME__", name)
        .replace("__BYPASS__", BYPASS_ENV)
}

/// Stub bin dir for a given data root.
pub fn bin_dir(root: &Path) -> PathBuf {
    root.join(BIN_DIR)
}

/// Install (or refresh) the refusal stubs under `root`. Idempotent: stubs
/// whose current bytes and mode already match are left untouched. Returns
/// the stub bin dir.
pub fn install(root: &Path) -> io::Result<PathBuf> {
    #[cfg(not(unix))]
    {
        let _ = root;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "desktop guard stubs require POSIX sh",
        ))
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let bin = bin_dir(root);
        std::fs::create_dir_all(&bin)?;
        for name in GUARDED_BINARIES {
            let file = bin.join(name);
            let data = shim_source(name);
            let current = std::fs::symlink_metadata(&file)
                .ok()
                .filter(|meta| meta.is_file() && meta.permissions().mode() & 0o777 == 0o755)
                .and_then(|_| std::fs::read(&file).ok());
            if current.as_deref() != Some(data.as_bytes()) {
                crate::state_file::write_bytes_atomic(
                    &file,
                    data.as_bytes(),
                    0o755,
                    crate::state_file::DIR_MODE,
                )?;
            }
        }
        Ok(bin)
    }
}

/// Prepend `bin` to `path`, idempotently. An empty `path` becomes just `bin`.
/// Unix `:` separator by design: the guard targets macOS session shells.
pub fn prepend(bin: &Path, path: &OsStr) -> OsString {
    let bin_os = bin.as_os_str();
    if std::env::split_paths(path)
        .next()
        .is_some_and(|first| first.as_os_str() == bin_os)
    {
        return path.to_os_string();
    }
    let mut out = OsString::from(bin_os);
    if !path.is_empty() {
        out.push(":");
        out.push(path);
    }
    out
}

/// Install the stubs under `root` and return the current process PATH with
/// the stub bin prepended. Best-effort by contract: any error becomes `None`
/// so a guard hiccup never blocks a session launch.
pub fn session_path(root: &Path) -> Option<OsString> {
    let bin = install(root).ok()?;
    let current = std::env::var_os("PATH")?;
    Some(prepend(&bin, &current))
}

/// Install the stubs under `root` and prepend the stub bin to the current
/// process PATH so every subsequently spawned session child inherits the
/// guard. Returns the stub bin dir. Callers log the outcome; never fatal.
pub fn install_and_shim_own_path(root: &Path) -> Option<PathBuf> {
    let bin = install(root).ok()?;
    if let Some(current) = std::env::var_os("PATH") {
        let next = prepend(&bin, &current);
        if next != current {
            // Precedent: `dotenv` already mutates the process env during
            // startup. The gateway calls this once, before session spawns.
            std::env::set_var("PATH", next);
        }
    }
    Some(bin)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn temp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "multicc-desktop-guard-{tag}-{}-{}",
            std::process::id(),
            crate::random_id::random_uuid_v4().unwrap()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn prepend_inserts_once_and_handles_empty_path() {
        let bin = Path::new("/data/desktop-guard/bin");
        let joined = prepend(bin, OsStr::new("/usr/bin:/bin"));
        assert_eq!(
            joined,
            OsString::from("/data/desktop-guard/bin:/usr/bin:/bin")
        );
        assert_eq!(prepend(bin, &joined), joined, "prepend must be idempotent");
        assert_eq!(
            prepend(bin, OsStr::new("")),
            OsString::from("/data/desktop-guard/bin")
        );
    }

    #[cfg(unix)]
    #[test]
    fn install_writes_stubs_that_refuse_and_bypass() {
        use std::io::Write as _;
        use std::os::unix::fs::PermissionsExt;

        let root = temp_root("install");
        let bin = install(&root).unwrap();
        for name in GUARDED_BINARIES {
            let stub = bin.join(name);
            let meta = std::fs::symlink_metadata(&stub).unwrap();
            assert!(meta.is_file());
            assert_eq!(meta.permissions().mode() & 0o777, 0o755);
            let content = std::fs::read_to_string(&stub).unwrap();
            assert!(content.contains(&format!("{name} is blocked")));
            assert!(content.contains(BYPASS_ENV));
        }
        // Reinstall over identical stubs must succeed without rewriting.
        assert_eq!(install(&root).unwrap(), bin);

        // Refusal path: exit 126 with the guard message on stderr.
        let stub = bin.join("screencapture");
        let output = std::process::Command::new("/bin/sh")
            .arg(&stub)
            .arg("-x")
            .env_remove(BYPASS_ENV)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(126));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("desktop guard"), "stderr: {stderr}");

        // Bypass path: once the hatch is set, the real binary behind the
        // shim (here a fake on the cleaned PATH) runs instead.
        let fake = root.join("fake-bin");
        std::fs::create_dir_all(&fake).unwrap();
        let real = fake.join("screencapture");
        let mut file = std::fs::File::create(&real).unwrap();
        writeln!(file, "#!/bin/sh").unwrap();
        writeln!(file, "echo real-screencapture").unwrap();
        let mut permissions = file.metadata().unwrap().permissions();
        permissions.set_mode(0o755);
        file.set_permissions(permissions).unwrap();
        drop(file);
        let guarded = format!("{}:{}", bin.display(), fake.display());
        let output = std::process::Command::new("/bin/sh")
            .arg(&stub)
            .env(BYPASS_ENV, "1")
            .env("PATH", &guarded)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains("real-screencapture"),
            "stdout: {stdout}, stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn session_path_prepends_installed_bin() {
        let root = temp_root("session");
        let path = session_path(&root).expect("session path");
        let first = std::env::split_paths(&path).next().unwrap();
        assert_eq!(first, bin_dir(&root));
        let _ = std::fs::remove_dir_all(&root);
    }
}
