use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use multicc_core::agy_remote::{
    posix_shell_quote, resolve_mutagen_ignores, RemoteAgyTarget, RemoteWorkspaceRecord,
};
use multicc_core::mutagen_runtime::{list_sync_sessions, lock_sync_worktree, MutagenSyncSession};
use tokio::process::Command;

use super::prepare_mutagen_ssh_env;
use super::{apply_mutagen_ssh_env, bootstrap_remote_workspace, home_dir, mutagen_bin};

const ROOT_DELETION: &str = "halted-on-root-deletion";

#[derive(Clone)]
pub(super) struct Mutagen {
    bin: String,
    env_dirs: Option<(PathBuf, PathBuf)>,
}

impl Mutagen {
    pub(super) fn new(target: &RemoteAgyTarget) -> Result<Self, String> {
        Ok(Self {
            bin: mutagen_bin(),
            env_dirs: prepare_mutagen_ssh_env(target)?,
        })
    }

    /// Terminating a session only drops Mutagen's own record of it; both roots stay on
    /// disk, which is why reclaiming a remote replica also has to delete the directory.
    pub(super) async fn terminate(&self, id: &str) -> Result<(), String> {
        self.command(
            &["terminate".into(), "--".into(), id.to_string()],
            Duration::from_secs(30),
        )
        .await
    }

    pub(super) async fn list(&self) -> Result<Vec<MutagenSyncSession>, String> {
        let (data, ssh) = self.env_dirs.as_ref().map_or((None, None), |(data, ssh)| {
            (Some(data.as_path()), Some(ssh.as_path()))
        });
        list_sync_sessions(&self.bin, data, ssh, false).await
    }

    async fn command(&self, args: &[String], timeout: Duration) -> Result<(), String> {
        let operation = &args[0];
        let mut cmd = Command::new(&self.bin);
        cmd.arg("sync")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        apply_mutagen_ssh_env(&mut cmd, &self.env_dirs);
        let out = tokio::time::timeout(timeout, cmd.output())
            .await
            .map_err(|_| format!("mutagen sync {operation} 超时"))?
            .map_err(|err| format!("执行 mutagen sync {operation} 失败: {err}"))?;
        if !out.status.success() {
            let detail = String::from_utf8_lossy(if out.stderr.is_empty() {
                &out.stdout
            } else {
                &out.stderr
            });
            return Err(format!("mutagen sync {operation} 失败: {}", detail.trim()));
        }
        Ok(())
    }

    async fn create(
        &self,
        target: &RemoteAgyTarget,
        name: &str,
        local: &Path,
        remote: &str,
    ) -> Result<MutagenSyncSession, String> {
        let mut args = vec![
            "create".into(),
            "--name".into(),
            name.into(),
            "--sync-mode".into(),
            "two-way-resolved".into(),
        ];
        for ignore in resolve_mutagen_ignores(&target.extra_ignores) {
            args.extend(["--ignore".into(), ignore]);
        }
        args.extend([
            local.to_string_lossy().into_owned(),
            remote_endpoint(target, remote),
        ]);
        self.command(&args, Duration::from_secs(45)).await?;
        named_session(self.list().await?, name)?
            .ok_or_else(|| format!("Mutagen 未返回刚创建的同步会话 {name}"))
    }
}

#[derive(Clone)]
pub(super) struct ActiveSession {
    mutagen: Mutagen,
    id: String,
}

impl ActiveSession {
    async fn operation(&self, command: &str) -> Result<(), String> {
        self.mutagen
            .command(
                &[command.into(), "--".into(), self.id.clone()],
                Duration::from_secs(30),
            )
            .await
    }

    pub(super) async fn flush(&self) -> Result<(), String> {
        self.operation("flush").await
    }

    pub(super) fn cli(&self) -> &Mutagen {
        &self.mutagen
    }

    async fn state(&self) -> Result<MutagenSyncSession, String> {
        self.mutagen
            .list()
            .await?
            .into_iter()
            .find(|session| session.identifier == self.id)
            .ok_or_else(|| format!("Mutagen 同步会话 {} 已不存在", self.id))
    }

    async fn wait_for_connection(&self) -> Result<(), String> {
        tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                let current = self.state().await?;
                if current.paused || current.status.starts_with("halted-") {
                    return Err(format!(
                        "Mutagen 同步会话 {} 仍暂停或处于保护状态（{}）",
                        self.id, current.status
                    ));
                }
                match current.status.as_str() {
                    "disconnected" | "connecting-alpha" | "connecting-beta" => {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                    "watching" | "scanning" | "waiting-for-rescan" | "reconciling"
                    | "staging-alpha" | "staging-beta" | "transitioning" | "saving" => {
                        return Ok(())
                    }
                    status => {
                        return Err(format!("Mutagen 同步会话 {} 状态未知（{status}）", self.id))
                    }
                }
            }
        })
        .await
        .map_err(|_| format!("等待 Mutagen 同步会话 {} 连接超时", self.id))?
    }

    async fn sync_before_turn(&self, new_session: bool, resume: bool) -> Result<(), String> {
        if resume {
            self.operation("resume").await?;
        }
        if new_session || resume {
            self.wait_for_connection().await?;
        }
        self.flush().await
    }
}

fn named_session(
    sessions: Vec<MutagenSyncSession>,
    name: &str,
) -> Result<Option<MutagenSyncSession>, String> {
    let mut matches = sessions.into_iter().filter(|session| session.name == name);
    let session = matches.next();
    if matches.next().is_some() {
        return Err(format!(
            "存在多个同名 Mutagen 同步会话 {name}，请检查会话列表"
        ));
    }
    Ok(session)
}

fn remote_endpoint(target: &RemoteAgyTarget, path: &str) -> String {
    if let Some(port) = target.ssh_port {
        if !target.ssh_target.contains(':') {
            return format!("{}:{port}:{path}", target.ssh_target);
        }
    }
    format!("{}:{path}", target.ssh_target)
}

fn ensure_endpoints(
    session: &MutagenSyncSession,
    target: &RemoteAgyTarget,
    local: &Path,
) -> Result<(), String> {
    if session.alpha.protocol != "local"
        || session.alpha.path != local
        || !session.alpha.user.is_empty()
        || !session.alpha.host.is_empty()
        || session.alpha.port != 0
    {
        return Err(format!(
            "Mutagen 同步会话 {} 的本地工作区与当前路径不匹配",
            session.identifier
        ));
    }
    let Some(path) = session
        .beta
        .path
        .to_str()
        .filter(|path| path.starts_with('/'))
    else {
        return Err(format!(
            "Mutagen 同步会话 {} 的远端工作区路径无效",
            session.identifier
        ));
    };
    let user = &session.beta.user;
    let host = &session.beta.host;
    let port = session.beta.port;
    let login = if user.is_empty() {
        host.clone()
    } else {
        format!("{user}@{host}")
    };
    let endpoint = if port == 0 {
        format!("{login}:{path}")
    } else {
        format!("{login}:{port}:{path}")
    };
    if session.beta.protocol != "ssh"
        || host.is_empty()
        || endpoint != remote_endpoint(target, path)
    {
        return Err(format!(
            "Mutagen 同步会话 {} 的 SSH 目标与当前线路不匹配",
            session.identifier
        ));
    }
    Ok(())
}

fn can_resume(session: &MutagenSyncSession) -> Result<bool, String> {
    if session.paused {
        return Err(format!(
            "Mutagen 同步会话 {} 已暂停，请确认两端工作区后手动恢复",
            session.identifier
        ));
    }
    if session.status == ROOT_DELETION {
        // The last scan identifies which root went missing. Independently recheck
        // both current directories before invoking resume.
        let alpha = &session.alpha;
        let beta = &session.beta;
        if alpha.scanned
            && alpha.directories == 0
            && alpha.files == 0
            && alpha.symbolic_links == 0
            && beta.scanned
            && beta.directories > 0
        {
            return Ok(true);
        }
        return Err(format!(
            "Mutagen 同步会话 {} 检测到根目录删除，无法确认当时仅本地根目录缺失，请核对两端工作区",
            session.identifier
        ));
    }
    if session.status.starts_with("halted-") {
        return Err(format!(
            "Mutagen 同步会话 {} 处于保护状态（{}），请检查两端工作区",
            session.identifier, session.status
        ));
    }
    Ok(false)
}

async fn check_local(path: &Path, require_contents: bool) -> Result<(), String> {
    let description = || format!("本地 Mutagen 工作区不存在或不可读取：{}", path.display());
    if !tokio::fs::symlink_metadata(path)
        .await
        .map_err(|_| description())?
        .is_dir()
    {
        return Err(description());
    }
    let mut entries = tokio::fs::read_dir(path).await.map_err(|_| description())?;
    if require_contents
        && entries
            .next_entry()
            .await
            .map_err(|_| description())?
            .is_none()
    {
        return Err(format!(
            "本地 Mutagen 工作区为空，无法自动恢复同步：{}",
            path.display()
        ));
    }
    Ok(())
}

fn normalize_local_path(path: &Path) -> Result<PathBuf, String> {
    let absolute =
        std::path::absolute(path).map_err(|err| format!("无法解析本地工作区路径: {err}"))?;
    // Mutagen uses Go's filepath.Abs/Clean, which does not follow symlinks.
    let mut clean = PathBuf::new();
    for part in absolute.components() {
        if part == Component::ParentDir {
            clean.pop();
        } else {
            clean.push(part.as_os_str());
        }
    }
    Ok(clean)
}

pub(super) fn remote_workspace_check_script(
    target: &RemoteAgyTarget,
    workspace: &str,
    expected: &str,
    require_contents: bool,
) -> String {
    // Compute the same path as bootstrap, without its HOME and mkdir side effects.
    let effective_home = target
        .remote_home
        .as_deref()
        .map(str::trim)
        .filter(|home| !home.is_empty() && target.host_account_id.is_none());
    let home = match effective_home {
        Some(home) if home.starts_with('/') => posix_shell_quote(home),
        Some(home) => format!(
            "\"$HOME/\"{}",
            posix_shell_quote(home.strip_prefix("~/").unwrap_or(home))
        ),
        None => "\"$HOME\"".into(),
    };
    let path = if workspace.starts_with('/') {
        posix_shell_quote(workspace)
    } else {
        format!("{home}/{}", posix_shell_quote(workspace))
    };
    let expected = posix_shell_quote(expected);
    let check_contents = if require_contents {
        r#"
multicc_populated=0
for entry in "$multicc_workspace"/* "$multicc_workspace"/.[!.]* "$multicc_workspace"/..?*; do
  if [ -e "$entry" ] || [ -L "$entry" ]; then multicc_populated=1; break; fi
done
if [ "$multicc_populated" -eq 0 ]; then
  printf '%s\n' '远端 Mutagen 工作区为空，无法自动恢复同步' >&2
  exit 16
fi
"#
    } else {
        ""
    };
    format!(
        r#"set -e
multicc_workspace={path}
if [ ! -d "$multicc_workspace" ] || [ -L "$multicc_workspace" ] || [ ! -r "$multicc_workspace" ] || [ ! -x "$multicc_workspace" ]; then
  printf '%s\n' '远端 Mutagen 工作区不存在、不可读取或是符号链接' >&2
  exit 14
fi
multicc_workspace=$(cd "$multicc_workspace" && pwd)
if [ "$multicc_workspace" != {expected} ]; then
  printf '%s\n' '远端 Mutagen 工作区与既有会话路径不匹配' >&2
  exit 15
fi
{check_contents}"#
    )
}

pub(super) async fn initialize(
    target: &RemoteAgyTarget,
    name: &str,
    local: &Path,
    remote_workspace: &str,
    record: &RemoteWorkspaceRecord,
) -> Result<(String, ActiveSession), String> {
    let local_absolute = normalize_local_path(local)?;
    let _lock = lock_sync_worktree(
        home_dir().as_deref(),
        &local_absolute,
        Duration::from_secs(90),
    )
    .await?;
    check_local(&local_absolute, false).await?;
    let mutagen = Mutagen::new(target)?;
    let existing = named_session(mutagen.list().await?, name)?;
    let recover = if let Some(session) = &existing {
        ensure_endpoints(session, target, &local_absolute)?;
        can_resume(session)?
    } else {
        false
    };
    let expected = existing
        .as_ref()
        .and_then(|session| session.beta.path.to_str());
    let remote = bootstrap_remote_workspace(
        target,
        remote_workspace,
        expected.map(|path| (path, recover)),
        record,
    )
    .await?;
    if !remote.starts_with('/') || expected.is_some_and(|path| path != remote) {
        return Err("远端 SSH 引导返回的 Mutagen 工作区路径与当前会话不匹配".into());
    }
    let new_session = existing.is_none();
    let session = match existing {
        Some(session) => session,
        None => {
            let created = mutagen
                .create(target, name, &local_absolute, &remote)
                .await?;
            ensure_endpoints(&created, target, &local_absolute)?;
            created
        }
    };
    if session.beta.path != Path::new(&remote) {
        return Err(format!(
            "Mutagen 同步会话 {} 的远端工作区与当前路径不匹配",
            session.identifier
        ));
    }
    let active = ActiveSession {
        mutagen,
        id: session.identifier,
    };
    let resume = if recover {
        check_local(&local_absolute, true).await?;
        // A manual pause or a different safety stop can occur while SSH is running.
        can_resume(&active.state().await?)?
    } else {
        false
    };
    active.sync_before_turn(new_session, resume).await?;
    Ok((remote, active))
}

#[cfg(test)]
mod tests {
    use super::*;
    use multicc_core::agy_remote::parse_remote_target;
    use serde_json::json;

    fn halted_session() -> MutagenSyncSession {
        serde_json::from_value(json!({
            "identifier": "sync_known",
            "name": "multicc-workspace",
            "paused": false,
            "status": ROOT_DELETION,
            "alpha": {"protocol": "local", "path": "/worktree", "scanned": true},
            "beta": {
                "protocol": "ssh", "path": "/remote", "user": "user", "host": "host",
                "port": 2222, "scanned": true, "directories": 1, "files": 2
            }
        }))
        .unwrap()
    }

    #[test]
    fn only_local_root_deletion_is_eligible_to_resume() {
        let mut session = halted_session();
        assert!(can_resume(&session).unwrap());
        session.beta.scanned = false;
        assert!(can_resume(&session).is_err());
        session.beta.scanned = true;
        session.beta.directories = 0;
        assert!(can_resume(&session).is_err());
        session.beta.directories = 1;
        session.alpha.directories = 1;
        assert!(can_resume(&session).is_err());
        session.alpha.directories = 0;
        session.status = "halted-on-root-emptied".into();
        assert!(can_resume(&session).is_err());
        session.status = "halted-on-root-type-change".into();
        assert!(can_resume(&session).is_err());
        session.status = "watching".into();
        assert!(!can_resume(&session).unwrap());
        session.paused = true;
        assert!(can_resume(&session).is_err());
    }

    #[test]
    fn session_lookup_and_endpoint_matching_are_exact() {
        let mut near_match = halted_session();
        near_match.name.push_str("-other");
        assert!(named_session(vec![near_match], "multicc-workspace")
            .unwrap()
            .is_none());
        assert!(named_session(
            vec![halted_session(), halted_session()],
            "multicc-workspace"
        )
        .is_err());

        let mut session = halted_session();
        let mut target =
            parse_remote_target(&json!({"sshTarget":"user@host", "sshPort":2222})).unwrap();
        assert!(ensure_endpoints(&session, &target, Path::new("/worktree")).is_ok());
        assert!(ensure_endpoints(&session, &target, Path::new("/another-worktree")).is_err());
        target.ssh_port = None;
        assert!(ensure_endpoints(&session, &target, Path::new("/worktree")).is_err());
        session.beta.port = 0;
        target.ssh_target = "host".into();
        assert!(ensure_endpoints(&session, &target, Path::new("/worktree")).is_err());
        session.beta.user.clear();
        assert!(ensure_endpoints(&session, &target, Path::new("/worktree")).is_ok());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn recovery_checks_existing_roots_without_creating_or_following_a_symlink() {
        let nonce = format!("{}-{}", std::process::id(), rand_suffix());
        let base = std::env::temp_dir().join(format!("multicc-mutagen-recovery-{nonce}"));
        let workspace = base.join("workspace with 'quotes'");
        let symlink = base.join("linked");
        tokio::fs::create_dir(&base).await.unwrap();
        assert_eq!(
            normalize_local_path(&base.join("unused/../workspace with 'quotes'")).unwrap(),
            workspace
        );
        let target = parse_remote_target(&json!({"sshTarget":"host", "remoteHome":base})).unwrap();
        let check = |name: &str, expected: &Path| {
            let script =
                remote_workspace_check_script(&target, name, expected.to_str().unwrap(), true);
            std::process::Command::new("sh")
                .args(["-c", &script])
                .output()
                .unwrap()
                .status
                .code()
        };
        assert!(check_local(&workspace, true).await.is_err());
        assert_eq!(check("workspace with 'quotes'", &workspace), Some(14));
        assert!(!workspace.exists());
        tokio::fs::create_dir(&workspace).await.unwrap();
        assert!(check_local(&workspace, true).await.is_err());
        assert_eq!(check("workspace with 'quotes'", &workspace), Some(16));
        tokio::fs::write(workspace.join(".project"), "content")
            .await
            .unwrap();
        assert!(check_local(&workspace, true).await.is_ok());
        assert_eq!(check("workspace with 'quotes'", &workspace), Some(0));
        assert_eq!(check("workspace with 'quotes'", &base), Some(15));
        std::os::unix::fs::symlink(&workspace, &symlink).unwrap();
        assert!(check_local(&symlink, true).await.is_err());
        assert_eq!(check("linked", &symlink), Some(14));
        tokio::fs::remove_dir_all(base).await.unwrap();
    }

    #[cfg(unix)]
    fn rand_suffix() -> u128 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn recovery_uses_exact_id_and_waits_before_flushing() {
        use std::os::unix::fs::PermissionsExt;

        let base = std::env::temp_dir().join(format!(
            "multicc-mutagen-commands-{}-{}",
            std::process::id(),
            rand_suffix()
        ));
        tokio::fs::create_dir(&base).await.unwrap();
        let bin = base.join("mutagen");
        tokio::fs::write(&bin, r#"#!/bin/sh
printf '%s\n' "$*" >> "${0%/*}/commands"
case "$2" in
list)
  printf '%s\n' '[{"identifier":"sync_known","name":"multicc-workspace","paused":false,"status":"watching","alpha":{"protocol":"local","path":"/worktree"},"beta":{"protocol":"ssh","path":"/remote"}}]'
  ;;
resume|flush)
  [ "$3" = "--" ] && [ "$4" = "sync_known" ]
  ;;
*) exit 1 ;;
esac
"#).await.unwrap();
        tokio::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700))
            .await
            .unwrap();
        let active = ActiveSession {
            mutagen: Mutagen {
                bin: bin.to_string_lossy().into_owned(),
                env_dirs: None,
            },
            id: "sync_known".into(),
        };
        let sync = active.sync_before_turn(false, true).await;
        let commands = tokio::fs::read_to_string(base.join("commands")).await;
        tokio::fs::remove_dir_all(base).await.unwrap();
        sync.unwrap();
        assert_eq!(commands.unwrap(), "sync resume -- sync_known\nsync list --template {{json .}}\nsync flush -- sync_known\n");
    }
}
