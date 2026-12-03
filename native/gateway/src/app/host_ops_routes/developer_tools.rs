//! Host toolchain probes and the packaged portable Git installer.
use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::{body::Body, http::Response};
use serde_json::{json, Value};
use tokio::process::Command;

use super::ops_terminal::{self, JobHandle, JobResult, LaunchError, OpsTerminal};
use super::{App, RequestCtx, Route};
use crate::app::express;

const XCODE_SELECT: &str = "/usr/bin/xcode-select";
const GIT_INSTALL_TIMEOUT: Duration = Duration::from_secs(900);
const LOG_TAIL: usize = 4000;

pub(super) struct Toolchain {
    pub git: Option<PathBuf>,
    pub version: Option<String>,
    pub clt_installed: bool,
    pub portable_installed: bool,
}

fn portable_git_dir(home: &Path) -> PathBuf {
    let dir = std::env::var_os("MULTICC_PORTABLE_GIT_DIR")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".multicc/git"));
    if dir.is_absolute() {
        dir
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| home.to_owned())
            .join(dir)
    }
}

pub(super) fn portable_git(home: &Path) -> PathBuf {
    portable_git_dir(home).join("bin/git")
}

async fn git_version(git: &Path, home: &Path) -> Option<String> {
    ops_terminal::probe(git, &["--version"], home)
        .await?
        .strip_prefix("git version ")?
        .split_whitespace()
        .next()
        .map(str::to_owned)
}

async fn clt_installed(home: &Path) -> bool {
    cfg!(target_os = "macos")
        && ops_terminal::probe(Path::new(XCODE_SELECT), &["-p"], home)
            .await
            .is_some()
}

pub(super) async fn toolchain(home: &Path) -> Toolchain {
    let portable = portable_git(home);
    let (clt_installed, paths) = tokio::join!(
        clt_installed(home),
        tokio::task::spawn_blocking(move || {
            (
                ops_terminal::is_executable(&portable).then_some(portable),
                ops_terminal::find_in_path("git"),
            )
        }),
    );
    let (portable, git_on_path) = paths.unwrap_or_default();
    let portable_installed = cfg!(target_os = "macos") && portable.is_some();
    for candidate in portable
        .into_iter()
        .filter(|_| cfg!(target_os = "macos"))
        .chain(git_on_path)
    {
        if cfg!(target_os = "macos") && !clt_installed && candidate == Path::new("/usr/bin/git") {
            continue;
        }
        if let Some(version) = git_version(&candidate, home).await {
            return Toolchain {
                git: Some(candidate),
                version: Some(version),
                clt_installed,
                portable_installed,
            };
        }
    }
    Toolchain {
        git: None,
        version: None,
        clt_installed,
        portable_installed,
    }
}

pub(super) async fn handle(
    app: &App,
    ctx: &RequestCtx,
    route: Route,
    terminal: &OpsTerminal,
) -> Option<Response<Body>> {
    let result = match route {
        Route::DeveloperToolsStatus => {
            let facts = toolchain(&app.home_dir).await;
            let mac = cfg!(target_os = "macos");
            let git_works = facts.git.is_some();
            (
                200,
                json!({
                    "ok":true,"platform":ops_terminal::platform(),"applicable":mac && !git_works,
                    "gitWorks":git_works,"installed":!mac || facts.clt_installed,"portableGit":facts.portable_installed,
                }),
            )
        }
        Route::DeveloperToolsInstall => install_clt(&app.home_dir).await,
        Route::DeveloperToolsInstallGitStatus => (
            200,
            git_install_status(terminal.git_install.latest(), &app.home_dir).await,
        ),
        Route::DeveloperToolsInstallGit => install_git(app, terminal).await,
        _ => return None,
    };
    Some(express::json(ctx, result.0, &result.1, &[]))
}

fn not_applicable(message: &str) -> (u16, Value) {
    (
        400,
        json!({"ok":false,"code":"NOT_APPLICABLE","error":message}),
    )
}

async fn install_clt(home: &Path) -> (u16, Value) {
    if !cfg!(target_os = "macos") {
        return not_applicable(
            "Command Line Tools are a macOS concept; install git with your package manager.",
        );
    }
    if clt_installed(home).await {
        return (200, json!({"ok":true,"status":"already-installed"}));
    }
    let command = ops_terminal::probe_command(
        Path::new(XCODE_SELECT),
        &["--install"],
        home,
        Duration::from_secs(20),
    )
    .await;
    let (success, detail, missing) = match command {
        Ok(reply) => (
            reply.status.success(),
            format!(
                "{}{}",
                String::from_utf8_lossy(&reply.stdout),
                String::from_utf8_lossy(&reply.stderr)
            ),
            false,
        ),
        Err(error) => (
            false,
            String::new(),
            error.kind() == std::io::ErrorKind::NotFound,
        ),
    };
    let detail = detail.trim();
    let lower = detail.to_lowercase();
    let status = if success {
        Some("requested")
    } else if lower.contains("already installed") || detail.contains("已安装") {
        Some("already-installed")
    } else if lower.contains("install requested")
        || lower.contains("software update")
        || detail.contains("已请求")
    {
        Some("already-requested")
    } else {
        None
    };
    if let Some(status) = status {
        return (
            200,
            json!({"ok":true,"status":status,"detail":nonempty(detail)}),
        );
    }
    (
        500,
        json!({"ok":false,
            "code":if missing { "XCODE_SELECT_MISSING" } else { "INSTALL_REQUEST_FAILED" },
            "error":nonempty(detail).unwrap_or("xcode-select --install failed"),
            "command":"xcode-select --install",
        }),
    )
}

fn nonempty(text: &str) -> Option<&str> {
    (!text.is_empty()).then_some(text)
}

async fn install_git(app: &App, terminal: &OpsTerminal) -> (u16, Value) {
    if !cfg!(target_os = "macos") {
        return not_applicable(
            "The portable git is for macOS; install git with your package manager.",
        );
    }
    let runner = &terminal.git_install;
    if let Some(job) = runner.latest() {
        let result = job.tail(LOG_TAIL);
        if result.running {
            let mut view = git_job_view(&result, "running", None);
            view["status"] = json!("running");
            return (200, view);
        }
    }
    if git_version(&portable_git(&app.home_dir), &app.home_dir)
        .await
        .is_some()
    {
        return (
            200,
            json!({"ok":true,"status":"already-installed","state":"done"}),
        );
    }

    let script = app.package_root.join("install-git.sh");
    let mut command = Command::new("/bin/sh");
    command
        .arg(&script)
        .env("MULTICC_PORTABLE_GIT_DIR", portable_git_dir(&app.home_dir));
    match runner.launch(
        "install-git.sh",
        command,
        &app.package_root,
        &app.home_dir,
        GIT_INSTALL_TIMEOUT,
    ) {
        Ok(job) => {
            let mut view = git_install_status(Some(job), &app.home_dir).await;
            view["status"] = json!("started");
            (202, view)
        }
        Err(LaunchError::Busy(job)) => {
            let mut view = git_install_status(Some(job), &app.home_dir).await;
            view["status"] = view["state"].clone();
            (200, view)
        }
        Err(LaunchError::Spawn(job)) => {
            let mut view = git_install_status(Some(job), &app.home_dir).await;
            view["ok"] = json!(false);
            (500, view)
        }
        Err(LaunchError::Closed) => (409, json!({"ok":false,"error":"server is shutting down"})),
    }
}

async fn git_install_status(job: Option<JobHandle>, home: &Path) -> Value {
    let Some(job) = job else {
        return json!({"ok":true,"state":"idle","error":null,"logTail":""});
    };
    let result = job.tail(LOG_TAIL);
    if result.running {
        return git_job_view(&result, "running", None);
    }
    if result.timed_out {
        return git_job_view(&result, "failed", Some("timed out"));
    }
    if let Some(error) = &result.error {
        return git_job_view(&result, "failed", Some(error));
    }
    if result.exit_code != Some(0) {
        let fallback = format!(
            "exit {}",
            result
                .exit_code
                .map_or_else(|| "unknown".to_owned(), |code| code.to_string())
        );
        let error = result.output.trim().lines().last().unwrap_or(&fallback);
        return git_job_view(&result, "failed", Some(error));
    }
    if git_version(&portable_git(home), home).await.is_none() {
        return git_job_view(
            &result,
            "failed",
            Some("installed Git did not pass its version probe"),
        );
    }
    git_job_view(&result, "done", None)
}

fn git_job_view(result: &JobResult, phase: &str, error: Option<&str>) -> Value {
    json!({"ok":true,"state":phase,"error":error,"logTail":result.output})
}
