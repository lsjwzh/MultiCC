use std::path::PathBuf;

/// `multicc-gateway serve --cwd <dir> [--no-node] [--stdin-lifeline] [--ephemeral-loopback]`.
///
/// Pure-Rust mode is the only supported mode; `--no-node` is accepted as a
/// compatibility no-op, while `--node` is explicitly rejected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServeOptions {
    pub cwd: PathBuf,
    /// EOF on our own stdin is a stop request. Only a parent that holds the
    /// write end may ask for it (`nohup` hands a terminal-less process a stdin
    /// that reads EOF at once).
    pub stdin_lifeline: bool,
    /// Isolated local launches bind 127.0.0.1:0 and report the chosen port.
    pub ephemeral_loopback: bool,
}

pub fn parse(raw: &[String]) -> Result<ServeOptions, String> {
    let mut cwd = None;
    let mut stdin_lifeline = false;
    let mut ephemeral_loopback = false;
    let mut rest: Vec<String> = Vec::new();
    let mut index = 0;
    while index < raw.len() {
        let arg = &raw[index];
        if arg == "--" {
            rest = raw[index + 1..].to_vec();
            break;
        }
        if arg == "--cwd" {
            let value = raw
                .get(index + 1)
                .ok_or_else(|| format!("{arg} needs a value"))?;
            cwd = Some(PathBuf::from(value));
            index += 2;
            continue;
        }
        if arg == "--node" {
            return Err(
                "--node mode has been retired; multicc-gateway runs in pure-Rust mode only"
                    .to_string(),
            );
        }
        if arg == "--no-node" {
            index += 1;
            continue;
        }
        if arg == "--stdin-lifeline" {
            stdin_lifeline = true;
            index += 1;
            continue;
        }
        if arg == "--ephemeral-loopback" {
            ephemeral_loopback = true;
            index += 1;
            continue;
        }
        if arg.starts_with("--") {
            return Err(format!("unknown option: {arg}"));
        }
        rest = raw[index..].to_vec();
        break;
    }
    let cwd = cwd.ok_or("serve needs --cwd <dir>")?;
    if let Some(token) = rest.first() {
        return Err(format!(
            "serve takes no script or arguments (unexpected: {token})"
        ));
    }
    Ok(ServeOptions {
        cwd,
        stdin_lifeline,
        ephemeral_loopback,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| item.to_string()).collect()
    }

    #[test]
    fn accepts_pure_rust_and_no_node_compat_flag() {
        let parsed = parse(&args(&["--cwd", "/srv/app", "--no-node"])).unwrap();
        assert_eq!(parsed.cwd, PathBuf::from("/srv/app"));
        assert!(!parsed.stdin_lifeline);
        assert!(!parsed.ephemeral_loopback);
        assert_eq!(parsed, parse(&args(&["--cwd", "/srv/app"])).unwrap());

        let ordered = parse(&args(&[
            "--no-node",
            "--cwd",
            "/srv/app",
            "--ephemeral-loopback",
            "--stdin-lifeline",
        ]))
        .unwrap();
        assert!(ordered.ephemeral_loopback);
        assert!(ordered.stdin_lifeline);
        assert_eq!(ordered.cwd, PathBuf::from("/srv/app"));
    }

    #[test]
    fn rejects_retired_node_mode_and_extra_positional_args() {
        assert_eq!(
            parse(&args(&["--cwd", "c", "--node", "/usr/bin/node"])).unwrap_err(),
            "--node mode has been retired; multicc-gateway runs in pure-Rust mode only"
        );
        assert_eq!(
            parse(&args(&["--cwd", "c", "--no-node", "--node", "n"])).unwrap_err(),
            "--node mode has been retired; multicc-gateway runs in pure-Rust mode only"
        );
        assert_eq!(
            parse(&args(&["--cwd", "c", "server.js"])).unwrap_err(),
            "serve takes no script or arguments (unexpected: server.js)"
        );
        assert_eq!(
            parse(&args(&["--cwd", "c", "--", "server.js"])).unwrap_err(),
            "serve takes no script or arguments (unexpected: server.js)"
        );
        // A bare `--` with nothing after it is still fine.
        assert!(parse(&args(&["--cwd", "c", "--no-node", "--"])).is_ok());
    }

    #[test]
    fn rejects_missing_cwd_and_unknown_options() {
        assert_eq!(
            parse(&args(&["--no-node"])).unwrap_err(),
            "serve needs --cwd <dir>"
        );
        assert_eq!(parse(&args(&["--cwd"])).unwrap_err(), "--cwd needs a value");
        assert_eq!(
            parse(&args(&["--cwd", "c", "--unknown"])).unwrap_err(),
            "unknown option: --unknown"
        );
    }
}
