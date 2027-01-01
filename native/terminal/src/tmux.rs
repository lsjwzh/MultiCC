use std::ffi::OsString;
use std::io;
use std::process::{Output, Stdio};
use std::time::Duration;

use tokio::process::Command;

#[cfg_attr(windows, allow(unused_imports))] // the tmux backend itself is unix-only
use super::TerminalBackend;
use super::{TerminalSize, TerminalSpec};

#[derive(Clone)]
pub(super) struct Target {
    name: String,
    pub created: bool,
}

pub(super) struct PaneExit {
    pub code: Option<i32>,
    pub signal: Option<i32>,
}

async fn run(args: Vec<OsString>) -> io::Result<Output> {
    let mut command = Command::new("tmux");
    command
        .args(args)
        .env_remove("TMUX")
        .env("TERM", "xterm-256color")
        .env("COLORTERM", "truecolor")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    tokio::time::timeout(Duration::from_secs(5), command.output()).await?
}

fn check(output: Output, operation: &str) -> io::Result<Output> {
    if output.status.success() {
        Ok(output)
    } else {
        Err(io::Error::other(format!(
            "tmux {operation} failed ({})",
            output.status
        )))
    }
}

impl Target {
    fn exact(&self) -> String {
        format!("={}", self.name)
    }

    fn exact_window(&self) -> String {
        format!("={}:", self.name)
    }

    async fn has_session(&self) -> io::Result<bool> {
        let output = run(vec!["has-session".into(), "-t".into(), self.exact().into()]).await?;
        match output.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(io::Error::other("tmux has-session failed")),
        }
    }

    pub async fn kill(&self) -> io::Result<()> {
        #[cfg(unix)]
        let sessions = self.pane_sessions().await?;
        let output = run(vec![
            "kill-session".into(),
            "-t".into(),
            self.exact().into(),
        ])
        .await?;
        if !output.status.success() && self.has_session().await? {
            return Err(io::Error::other("tmux kill-session failed"));
        }
        #[cfg(unix)]
        {
            let results = futures_util::future::join_all(
                sessions
                    .into_iter()
                    .map(|pid| super::unix::terminate_session(pid, false)),
            )
            .await;
            for result in results {
                result?;
            }
        }
        Ok(())
    }

    #[cfg(unix)]
    async fn pane_sessions(&self) -> io::Result<Vec<libc::pid_t>> {
        let output = run(vec![
            "list-panes".into(),
            "-s".into(),
            "-t".into(),
            self.exact().into(),
            "-F".into(),
            "#{pane_pid}".into(),
        ])
        .await?;
        if !output.status.success() && !self.has_session().await? {
            return Ok(Vec::new());
        }
        let output = check(output, "list-panes")?;
        Ok(String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| line.parse::<libc::pid_t>().ok())
            .filter(|pid| *pid > 0 && unsafe { libc::getsid(*pid) } == *pid)
            .collect())
    }

    pub async fn resize(&self, size: TerminalSize) -> io::Result<()> {
        check(
            run(vec![
                "resize-window".into(),
                "-t".into(),
                self.exact_window().into(),
                "-x".into(),
                size.cols.to_string().into(),
                "-y".into(),
                size.rows.to_string().into(),
            ])
            .await?,
            "resize-window",
        )?;
        Ok(())
    }

    pub async fn pane_status(&self) -> io::Result<Option<PaneExit>> {
        let output = run(vec![
            "display-message".into(),
            "-p".into(),
            "-t".into(),
            self.exact_window().into(),
            "#{pane_dead} #{pane_dead_status} #{pane_dead_signal}".into(),
        ])
        .await?;
        if !output.status.success() && !self.has_session().await? {
            // An older recovered session may have remain-on-exit disabled.
            return Ok(Some(PaneExit {
                code: None,
                signal: None,
            }));
        }
        let output = check(output, "display-message")?;
        let line = String::from_utf8_lossy(&output.stdout);
        let mut fields = line.trim_end().split(' ');
        match fields.next() {
            Some("1") => Ok(Some(PaneExit {
                code: fields.next().and_then(|field| field.parse().ok()),
                signal: fields
                    .next()
                    .and_then(signal_number)
                    .filter(|signal| *signal > 0),
            })),
            Some("0") => Ok(None),
            _ => Err(io::Error::other("tmux returned an invalid pane status")),
        }
    }

    pub async fn wait_for_pane(&self) -> io::Result<PaneExit> {
        loop {
            tokio::time::sleep(Duration::from_millis(500)).await;
            if let Some(exit) = self.pane_status().await? {
                return Ok(exit);
            }
        }
    }
}

#[cfg(unix)]
fn signal_number(value: &str) -> Option<i32> {
    value
        .parse()
        .ok()
        .or_else(|| match value.trim_start_matches("SIG") {
            "TERM" => Some(libc::SIGTERM),
            "INT" => Some(libc::SIGINT),
            "HUP" => Some(libc::SIGHUP),
            "KILL" => Some(libc::SIGKILL),
            "PIPE" => Some(libc::SIGPIPE),
            "QUIT" => Some(libc::SIGQUIT),
            "ABRT" => Some(libc::SIGABRT),
            "SEGV" => Some(libc::SIGSEGV),
            _ => None,
        })
}

#[cfg(windows)]
fn signal_number(value: &str) -> Option<i32> {
    value.parse().ok()
}

#[cfg(unix)]
fn quote(words: impl IntoIterator<Item = OsString>) -> io::Result<OsString> {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let mut command = b"exec".to_vec();
    for word in words {
        if word.as_bytes().contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "terminal command contains NUL",
            ));
        }
        command.extend_from_slice(b" '");
        for &byte in word.as_bytes() {
            if byte == b'\'' {
                command.extend_from_slice(b"'\\''");
            } else {
                command.push(byte);
            }
        }
        command.push(b'\'');
    }
    Ok(OsString::from_vec(command))
}

#[cfg(unix)]
pub(super) async fn attach_spec(
    id: &str,
    spec: TerminalSpec,
) -> io::Result<(TerminalSpec, Target)> {
    let mut target = Target {
        name: format!("multicc-{id}"),
        created: false,
    };
    if !target.has_session().await? {
        let mut args: Vec<OsString> = vec![
            "new-session".into(),
            "-d".into(),
            "-s".into(),
            target.name.clone().into(),
            "-x".into(),
            spec.size.cols.to_string().into(),
            "-y".into(),
            spec.size.rows.to_string().into(),
            "-e".into(),
            "TERM=xterm-256color".into(),
            "-e".into(),
            "COLORTERM=truecolor".into(),
        ];
        if let Some(cwd) = spec.cwd {
            args.extend(["-c".into(), cwd.into_os_string()]);
        }
        let mut words: Vec<OsString> = vec!["/usr/bin/env".into()];
        // Removals are applied by env after tmux's -e assignments. Resolve
        // each key's final value first, just like the direct PTY launch.
        let mut seen = std::collections::HashSet::new();
        for (key, value) in spec.env.iter().rev() {
            if !seen.insert(key) {
                continue;
            }
            match value {
                Some(value) => {
                    let mut assignment = key.clone();
                    assignment.push("=");
                    assignment.push(value);
                    args.extend(["-e".into(), assignment]);
                }
                None => words.extend(["-u".into(), key.clone()]),
            }
        }
        words.push("--".into());
        words.push(spec.program);
        words.extend(spec.args);
        args.push(quote(words)?);
        args.extend([
            ";".into(),
            "set-option".into(),
            "-w".into(),
            "-t".into(),
            target.exact_window().into(),
            "remain-on-exit".into(),
            "on".into(),
        ]);
        check(run(args).await?, "new-session")?;
        target.created = true;
    }
    let client = TerminalSpec {
        program: "tmux".into(),
        args: vec!["attach-session".into(), "-t".into(), target.exact().into()],
        cwd: None,
        env: vec![("TMUX".into(), None)],
        size: spec.size,
        backend: TerminalBackend::Direct,
    };
    Ok((client, target))
}

#[cfg(unix)]
pub(super) async fn session_exists(id: &str) -> bool {
    let target = Target {
        name: format!("multicc-{id}"),
        created: false,
    };
    target.has_session().await.unwrap_or(false)
}

#[cfg(windows)]
pub(super) async fn session_exists(_: &str) -> bool {
    false
}

#[cfg(unix)]
pub(super) fn list_live_sessions_sync() -> std::collections::BTreeMap<String, Option<u64>> {
    let mut live = std::collections::BTreeMap::new();
    let Ok(output) = std::process::Command::new("tmux")
        .args([
            "list-panes",
            "-a",
            "-F",
            "#{session_name}|#{pane_dead}|#{session_activity}",
        ])
        .env_remove("TMUX")
        .stdin(Stdio::null())
        .output()
    else {
        return live;
    };
    if !output.status.success() {
        return live;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stdout.lines() {
        let mut parts = line.splitn(3, '|');
        let Some(name) = parts.next() else { continue };
        let Some(dead) = parts.next() else { continue };
        let activity = parts.next().unwrap_or("");
        if dead.trim() != "0" {
            continue;
        }
        let Some(id) = name.strip_prefix("multicc-").filter(|id| !id.is_empty()) else {
            continue;
        };
        let activity_ms = activity
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|secs| *secs > 0)
            .map(|secs| secs.saturating_mul(1000));
        live.entry(id.to_owned())
            .and_modify(|existing: &mut Option<u64>| {
                if activity_ms > *existing {
                    *existing = activity_ms;
                }
            })
            .or_insert(activity_ms);
    }
    live
}

#[cfg(windows)]
pub(super) fn list_live_sessions_sync() -> std::collections::BTreeMap<String, Option<u64>> {
    std::collections::BTreeMap::new()
}

#[cfg(unix)]
pub(super) async fn attach_existing(
    id: &str,
    size: TerminalSize,
) -> io::Result<(TerminalSpec, Target)> {
    let target = Target {
        name: format!("multicc-{id}"),
        created: false,
    };
    if !target.has_session().await? {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "tmux session not found",
        ));
    }
    let client = TerminalSpec {
        program: "tmux".into(),
        args: vec!["attach-session".into(), "-t".into(), target.exact().into()],
        cwd: None,
        env: vec![("TMUX".into(), None)],
        size,
        backend: TerminalBackend::Direct,
    };
    Ok((client, target))
}

#[cfg(windows)]
pub(super) async fn attach_existing(
    _: &str,
    _: TerminalSize,
) -> io::Result<(TerminalSpec, Target)> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "tmux terminals require Unix",
    ))
}

#[cfg(windows)]
pub(super) async fn attach_spec(_: &str, _: TerminalSpec) -> io::Result<(TerminalSpec, Target)> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "tmux terminals require Unix",
    ))
}
