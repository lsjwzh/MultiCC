//! Shared helpers for the `multicc-gateway` integration tests.
//!
//! Each test target pulls this in with `mod common;`. It lives in a
//! subdirectory on purpose: `tests/common/mod.rs` is not itself a test target.

use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

#[allow(dead_code)]
fn is_fresh_example(bin: &Path, manifest_dir: &Path) -> bool {
    let Ok(bin_mtime) = std::fs::metadata(bin).and_then(|m| m.modified()) else {
        return false;
    };
    let inputs = [
        manifest_dir
            .join("examples")
            .join("remote_child_fixture.rs"),
        manifest_dir.join("Cargo.toml"),
    ];
    inputs.iter().all(|src| {
        std::fs::metadata(src)
            .and_then(|m| m.modified())
            .is_ok_and(|src_mtime: SystemTime| bin_mtime >= src_mtime)
    })
}

/// Path of the fake `multicc-remote`, freshly built.
///
/// It is an example rather than a `[[bin]]` on purpose: `cargo build --release`
/// builds every bin of the package, and a test stand-in must never be compiled
/// into (or sit next to) the release artifacts.
///
/// `cargo test` builds examples before running integration tests, while
/// `cargo test --test <name>` does not. Reuse the already-built sibling example
/// when it is at least as new as its source so `cargo test --workspace` avoids
/// a nested `cargo build` (which otherwise thrashes workspace feature caches
/// and waits on the target lock). Fall back to building with `--workspace` only
/// when the example is missing or stale.
#[allow(dead_code)]
pub fn fixture() -> PathBuf {
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    PATH.get_or_init(|| {
        let exe = std::env::current_exe().expect("test executable path");
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        if let Some(profile_dir) = exe.parent().and_then(Path::parent) {
            let candidate = profile_dir.join("examples").join(format!(
                "remote_child_fixture{}",
                std::env::consts::EXE_SUFFIX
            ));
            if is_fresh_example(&candidate, manifest_dir) {
                return candidate;
            }
        }
        let mut cargo =
            std::process::Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
        cargo
            .args([
                "build",
                "--locked",
                "--workspace",
                "--example",
                "remote_child_fixture",
                "--message-format=json-render-diagnostics",
            ])
            .current_dir(manifest_dir);
        // Build into the profile the tests themselves run under.
        if exe
            .ancestors()
            .any(|part| part.file_name().is_some_and(|n| n == "release"))
        {
            cargo.arg("--release");
        }
        if let Some(target) = std::env::var_os("CARGO_TARGET_DIR") {
            cargo.env("CARGO_TARGET_DIR", target);
        }
        let output = cargo.output().expect("run cargo to build the fixture");
        assert!(
            output.status.success(),
            "building remote_child_fixture failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let path = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|message| {
                message["reason"] == "compiler-artifact"
                    && message["target"]["name"] == "remote_child_fixture"
            })
            .and_then(|message| message["executable"].as_str().map(PathBuf::from))
            .expect("cargo did not report the remote_child_fixture executable");
        assert!(path.exists(), "{} was not produced", path.display());
        path
    })
    .clone()
}

/// Default grace period for a test gateway to exit cleanly on `SIGTERM` before
/// escalating to `SIGKILL`.
#[allow(dead_code)]
pub const DEFAULT_SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

#[allow(dead_code)]
pub fn wait_for_loopback_gateway(child: &mut Child, dir: &Path, timeout: Duration) -> u16 {
    use std::io::{Read, Write};
    use std::net::TcpStream;

    fn ready(port: u16) -> std::io::Result<bool> {
        let mut stream = TcpStream::connect(("127.0.0.1", port))?;
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        stream
            .write_all(b"GET /readyz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")?;
        let mut reply = Vec::new();
        stream.read_to_end(&mut reply)?;
        Ok(reply.starts_with(b"HTTP/1.1 200 "))
    }

    let deadline = std::time::Instant::now() + timeout;
    loop {
        let log = std::fs::read_to_string(dir.join("gateway.log")).unwrap_or_default();
        if let Some(status) = child.try_wait().unwrap() {
            panic!("gateway exited early ({status})\n{log}");
        }
        if let Some(port) = log
            .lines()
            .find_map(|line| line.split_once("listening on 127.0.0.1:"))
            .and_then(|(_, suffix)| suffix.split_whitespace().next())
            .and_then(|port| port.parse::<u16>().ok())
            .filter(|port| ready(*port).unwrap_or(false))
        {
            return port;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "gateway not ready\n{log}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Isolate a spawned test gateway in its own process group on Unix so
/// [`terminate_gateway_child`] can tear down both `multicc-gateway` and any
/// non-detached descendants (`node`, `orchestration-owner`, remote helpers,
/// etc.) without ever signalling the test runner's own process group.
#[allow(dead_code)]
pub fn configure_gateway_command(command: &mut Command) {
    // Suites call this after `env_clear()`. Winsock cannot initialise without
    // SystemRoot on Windows (the gateway then fails to bind with os error
    // 10106). TEMP and TMP are deliberately not forwarded: suites pin them to
    // a private upload directory.
    for key in ["SystemRoot", "SYSTEMROOT", "windir"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
}

/// Gracefully stop a test gateway spawned with [`configure_gateway_command`],
/// escalating to `SIGKILL` of both the child and its isolated process group
/// after `grace`, and always reaping the child so neither `multicc-gateway`
/// nor descendants such as `orchestration-owner` or `node` can leak as
/// `PPID=1` orphans.
#[allow(dead_code)]
pub fn terminate_gateway_child_with_timeout(child: &mut Child, grace: Duration) {
    #[cfg(unix)]
    let pgid = libc::pid_t::try_from(child.id()).ok().filter(|&id| id > 1);

    let still_running = child.try_wait().ok().flatten().is_none();
    if still_running {
        #[cfg(unix)]
        if let Some(target) = pgid {
            // SAFETY: `target` is the positive PID of the child we spawned and
            // have not yet reaped. Sending `SIGTERM` to the gateway lets it run
            // its graceful shutdown (stopping Node, terminals, remote child,
            // and orchestration-owner cleanly).
            unsafe {
                libc::kill(target, libc::SIGTERM);
            }
            let deadline = std::time::Instant::now() + grace;
            while std::time::Instant::now() < deadline && child.try_wait().ok().flatten().is_none()
            {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        #[cfg(not(unix))]
        let _ = grace;

        if child.try_wait().ok().flatten().is_none() {
            #[cfg(unix)]
            if let Some(group) = pgid {
                // SAFETY: `configure_gateway_command` placed the child in its
                // own process group (`pgid == pid > 1`), so `-group` targets
                // only the test gateway and its non-detached descendants.
                unsafe {
                    libc::kill(-group, libc::SIGKILL);
                }
            }
            let _ = child.kill();
        }
    }

    let _ = child.wait();

    // Even if `multicc-gateway` exited on `SIGTERM` or was killed earlier by a
    // test body, sweep its isolated process group once more so no descendant
    // (such as `orchestration-owner` or `node`) can survive with `PPID=1`.
    #[cfg(unix)]
    if let Some(group) = pgid {
        // SAFETY: `group > 1` is the isolated process group created for this
        // test child; if no member remains, `kill(-group, SIGKILL)` returns
        // `ESRCH` harmlessly.
        unsafe {
            libc::kill(-group, libc::SIGKILL);
        }
    }
}

/// Gracefully stop a test gateway using [`DEFAULT_SHUTDOWN_GRACE`].
#[allow(dead_code)]
pub fn terminate_gateway_child(child: &mut Child) {
    terminate_gateway_child_with_timeout(child, DEFAULT_SHUTDOWN_GRACE);
}

/// Immediately kill a test gateway and its isolated process group (for tests
/// that deliberately simulate an unclean gateway crash/restart, without
/// leaking non-detached descendants such as `orchestration-owner`).
#[allow(dead_code)]
pub fn kill_gateway_process_group(child: &mut Child) {
    #[cfg(unix)]
    let pgid = libc::pid_t::try_from(child.id()).ok().filter(|&id| id > 1);

    if child.try_wait().ok().flatten().is_none() {
        #[cfg(unix)]
        if let Some(group) = pgid {
            // SAFETY: `group > 1` is the isolated process group created for
            // this test child via `configure_gateway_command`.
            unsafe {
                libc::kill(-group, libc::SIGKILL);
            }
        }
        let _ = child.kill();
    }
    let _ = child.wait();
    #[cfg(unix)]
    if let Some(group) = pgid {
        // SAFETY: final sweep for any non-detached descendant still in the
        // isolated process group.
        unsafe {
            libc::kill(-group, libc::SIGKILL);
        }
    }
}

/// RAII guard for a spawned gateway/owner child before it is moved into a
/// long-lived harness struct (or inside a single-function test), ensuring
/// panics never leak an unkilled or unreaped child.
#[allow(dead_code)]
pub struct ChildGuard(Option<Child>);

#[allow(dead_code)]
impl ChildGuard {
    pub fn new(child: Child) -> Self {
        Self(Some(child))
    }

    pub fn child_mut(&mut self) -> &mut Child {
        self.0.as_mut().expect("child guard already disarmed")
    }

    pub fn into_inner(mut self) -> Child {
        self.0.take().expect("child guard already disarmed")
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            terminate_gateway_child(&mut child);
        }
    }
}
