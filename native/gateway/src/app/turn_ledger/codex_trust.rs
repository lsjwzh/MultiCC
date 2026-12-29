//! Explicit trust for the MultiCC session hook in a launch owner's managed home.
use multicc_core::turn_hook::{runtime::CodexLaunch, settings};
use serde_json::{json, Map, Value};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, ChildStdout, Command},
};

const RPC_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_RPC_LINE: u64 = 1024 * 1024;

#[cfg(unix)]
struct ProcessGroup(Option<i32>);

#[cfg(unix)]
impl Drop for ProcessGroup {
    fn drop(&mut self) {
        if let Some(id) = self.0.take() {
            // The app-server starts in a fresh group. On cancellation the
            // group leaves together, including helpers created during init.
            let _ = unsafe { libc::kill(-id, libc::SIGKILL) };
        }
    }
}

pub(crate) struct ApprovedPaths<'a> {
    // Both paths come from the live terminal owner after its workspace and
    // provider authorization. The HTTP request supplies neither path.
    pub(crate) epoch: u64,
    pub(crate) cwd: &'a Path,
    pub(crate) managed_root: &'a Path,
    pub(crate) managed_home: &'a Path,
}

pub(super) enum TrustError {
    Refused(&'static str),
    Rpc(String),
}

struct Target {
    executable: PathBuf,
    cwd: PathBuf,
    home: PathBuf,
    config: PathBuf,
}

fn authorize(launch: &CodexLaunch, paths: ApprovedPaths<'_>) -> Result<Target, &'static str> {
    if launch.epoch != paths.epoch {
        return Err("codex terminal launch has changed");
    }
    let executable = launch
        .approved_executable(paths.cwd, paths.managed_root, paths.managed_home)?
        .to_path_buf();
    let cwd = launch.cwd.clone();
    let home = launch.home.clone();
    let config = home.join("config.toml");
    match std::fs::symlink_metadata(&config) {
        Ok(info) if !info.is_file() => return Err("invalid managed Codex config"),
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            return Err("managed Codex config unavailable")
        }
        _ => {}
    }
    Ok(Target {
        executable,
        cwd,
        home,
        config,
    })
}

struct Rpc {
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl Rpc {
    async fn send(&mut self, message: Value) -> Result<(), String> {
        let mut body = serde_json::to_vec(&message).map_err(|error| error.to_string())?;
        body.push(b'\n');
        self.stdin
            .write_all(&body)
            .await
            .map_err(|error| error.to_string())
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .await?;
        loop {
            let mut line = Vec::new();
            let read = (&mut self.stdout)
                .take(MAX_RPC_LINE + 1)
                .read_until(b'\n', &mut line)
                .await
                .map_err(|error| error.to_string())?;
            if read == 0 {
                return Err("codex app-server exited".into());
            }
            if read as u64 > MAX_RPC_LINE {
                return Err("codex app-server response exceeds the RPC limit".into());
            }
            let Ok(response) = serde_json::from_slice::<Value>(&line) else {
                continue;
            };
            if response["id"].as_u64() != Some(id) {
                continue;
            }
            if !response["error"].is_null() {
                // RPC errors may include project paths or config values.
                return Err(format!("codex rejected {method}"));
            }
            return response
                .get("result")
                .cloned()
                .ok_or_else(|| "malformed codex app-server response".into());
        }
    }
}

fn matching_hooks<'a>(
    reply: &'a Value,
    cwd: &Path,
    command: &str,
    desktop_hook_command: Option<&str>,
) -> Result<Vec<&'a Value>, String> {
    let data = reply["data"].as_array().ok_or("invalid codex hook list")?;
    let mut workspaces = data.iter().filter(|item| {
        item["cwd"]
            .as_str()
            .is_some_and(|raw| Path::new(raw) == cwd)
    });
    let Some(workspace) = workspaces.next() else {
        return Ok(Vec::new());
    };
    if workspaces.next().is_some() {
        return Err("ambiguous codex hook workspace".into());
    }
    let hooks = workspace["hooks"]
        .as_array()
        .ok_or("invalid codex workspace hooks")?;
    Ok(hooks
        .iter()
        .filter(|hook| {
            if hook["source"] != "sessionFlags" {
                return false;
            }
            let Some(event) = hook["eventName"].as_str() else {
                return false;
            };
            let turn_match = hook["command"] == command && settings::CODEX.contains(&event);
            let desktop_match = event == "PreToolUse"
                && desktop_hook_command.is_some_and(|cmd| hook["command"] == cmd);
            turn_match || desktop_match
        })
        .collect())
}

fn summarize(hooks: &[&Value]) -> Value {
    let trusted = hooks
        .iter()
        .filter(|hook| hook["trustStatus"] == "trusted")
        .count();
    let total = hooks.len();
    let state = if total == 0 {
        "missing"
    } else if total == trusted {
        "trusted"
    } else if trusted == 0 {
        "untrusted"
    } else {
        "partial"
    };
    let hooks: Vec<_> = hooks
        .iter()
        .map(|hook| {
            json!({
                "key":hook["key"],"event":hook["eventName"],"trustStatus":hook["trustStatus"]
            })
        })
        .collect();
    json!({"total":total,"trusted":trusted,"state":state,"hooks":hooks})
}

fn trust_entries(reply: &Value, hooks: &[&Value]) -> Result<Map<String, Value>, String> {
    let mut writes = Map::new();
    let candidates = hooks.iter().filter(|hook| hook["trustStatus"] != "trusted");
    for hook in candidates {
        let (Some(key), Some(hash)) = (hook["key"].as_str(), hook["currentHash"].as_str()) else {
            continue;
        };
        if key.is_empty() || hash.is_empty() {
            continue;
        }
        // A config key must refer to exactly the matched hook. Avoid granting
        // an identically named hook advertised by a different workspace.
        let count = reply["data"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|row| row["hooks"].as_array().into_iter().flatten())
            .filter(|item| item["key"] == key)
            .count();
        if count != 1 {
            return Err("ambiguous codex hook key".into());
        }
        writes.insert(key.to_owned(), json!({"trusted_hash":hash}));
    }
    Ok(writes)
}

async fn run(
    mut rpc: Rpc,
    target: Target,
    command: &str,
    desktop_hook_command: Option<&str>,
    write: bool,
) -> Result<Value, String> {
    rpc.request(
        "initialize",
        json!({"clientInfo":{"name":"multicc-turn-hooks","version":"1"}}),
    )
    .await?;
    rpc.send(json!({"jsonrpc":"2.0","method":"initialized"}))
        .await?;
    let args = json!({"cwds":[target.cwd]});
    let mut reply = rpc.request("hooks/list", args.clone()).await?;
    let hooks = matching_hooks(&reply, &target.cwd, command, desktop_hook_command)?;
    if write {
        let entries = trust_entries(&reply, &hooks)?;
        if !entries.is_empty() {
            rpc.request(
                "config/batchWrite",
                json!({
                    "filePath":target.config,
                    "edits":[{"keyPath":"hooks.state","value":entries,"mergeStrategy":"upsert"}]
                }),
            )
            .await?;
            reply = rpc.request("hooks/list", args).await?;
        }
    }
    Ok(summarize(&matching_hooks(
        &reply,
        &target.cwd,
        command,
        desktop_hook_command,
    )?))
}

pub(super) async fn execute(
    data_root: &Path,
    launch: &CodexLaunch,
    paths: ApprovedPaths<'_>,
    write: bool,
) -> Result<Value, TrustError> {
    let cwd = paths.cwd.to_path_buf();
    let epoch = paths.epoch;
    let managed_root = paths.managed_root.to_path_buf();
    let managed_home = paths.managed_home.to_path_buf();
    let identity = launch.clone();
    let target = tokio::task::spawn_blocking(move || {
        authorize(
            &identity,
            ApprovedPaths {
                epoch,
                cwd: &cwd,
                managed_root: &managed_root,
                managed_home: &managed_home,
            },
        )
    })
    .await
    .map_err(|error| TrustError::Rpc(error.to_string()))?
    .map_err(TrustError::Refused)?;
    let mut command = Command::new(&target.executable);
    command.arg("app-server").arg("--listen").arg("stdio://");
    for config in settings::codex_configs(&launch.hook_command) {
        command.arg("-c").arg(config);
    }
    let mut desktop_hook_cmd: Option<String> = None;
    if let Some(cfg) = multicc_core::desktop_guard::codex_hook_config(data_root) {
        command.arg("-c").arg(cfg);
        desktop_hook_cmd = multicc_core::desktop_guard::hook_command(data_root);
    }
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command
        .current_dir(&target.cwd)
        .env("CODEX_HOME", &target.home)
        .env_remove("MULTICC_TURN_HOOK_SPOOL")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| TrustError::Rpc("could not start codex app-server".into()))?;
    #[cfg(unix)]
    let group = ProcessGroup(
        child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .filter(|id| *id > 1),
    );

    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let result = match (stdin, stdout) {
        (Some(stdin), Some(stdout)) => tokio::time::timeout(
            RPC_TIMEOUT,
            run(
                Rpc {
                    stdin,
                    stdout: BufReader::new(stdout),
                    next_id: 1,
                },
                target,
                &launch.hook_command,
                desktop_hook_cmd.as_deref(),
                write,
            ),
        )
        .await
        .map_err(|_| "codex app-server timed out".to_owned())
        .and_then(|result| result),
        _ => Err("codex app-server stdio unavailable".into()),
    };
    // The helper serves only this request. Reap it on success, error and timeout.
    #[cfg(unix)]
    drop(group);
    let _ = child.start_kill();
    let _ = child.wait().await;
    result.map_err(TrustError::Rpc)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matching_hooks_includes_turn_hooks_and_desktop_guard_pre_tool_use() {
        let cwd = Path::new("/tmp/ws");
        let reply = json!({
            "data": [{
                "cwd": "/tmp/ws",
                "hooks": [
                    {
                        "source": "sessionFlags",
                        "command": "/data/turn-hook",
                        "eventName": "Stop",
                        "key": "k_stop",
                        "trustStatus": "trusted",
                        "currentHash": "h1"
                    },
                    {
                        "source": "sessionFlags",
                        "command": "/data/desktop-guard-hook",
                        "eventName": "PreToolUse",
                        "key": "k_pre",
                        "trustStatus": "untrusted",
                        "currentHash": "h2"
                    },
                    {
                        "source": "sessionFlags",
                        "command": "/other/hook",
                        "eventName": "PreToolUse",
                        "key": "k_other",
                        "trustStatus": "untrusted",
                        "currentHash": "h3"
                    }
                ]
            }]
        });
        let matched = matching_hooks(
            &reply,
            cwd,
            "/data/turn-hook",
            Some("/data/desktop-guard-hook"),
        )
        .unwrap();
        assert_eq!(matched.len(), 2);
        let summary = summarize(&matched);
        assert_eq!(summary["total"], 2);
        assert_eq!(summary["trusted"], 1);
        assert_eq!(summary["state"], "partial");
        let writes = trust_entries(&reply, &matched).unwrap();
        assert_eq!(writes.len(), 1);
        assert_eq!(writes["k_pre"]["trusted_hash"], "h2");
    }
}
