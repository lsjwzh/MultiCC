//! Admission and process handoff for POST /api/update in the Rust backend.
use crate::standalone_update as worker;

use super::{express, system, update_status, App};
use axum::{body::Body, http::Response};
use serde_json::{json, Value};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::Stdio,
};

fn packaged_launcher(package: &Path) -> Option<(PathBuf, PathBuf)> {
    let resources = package.parent()?;
    let launcher = resources.join(if cfg!(windows) {
        "multicc-standalone.exe"
    } else {
        "multicc-standalone"
    });
    let bundle = resources
        .ancestors()
        .nth(if cfg!(target_os = "macos") { 3 } else { 1 })?;
    (launcher.is_file() && resources.join("bundle-manifest.json").is_file())
        .then(|| (launcher, bundle.to_owned()))
}

enum Start {
    Started,
    Busy,
    Failed,
}

fn handoff(launcher: &Path, request: worker::Request, force: bool) -> io::Result<Start> {
    let logs = request
        .log
        .parent()
        .ok_or_else(|| io::Error::other("missing update log directory"))?;
    fs::create_dir_all(logs)?;
    let _lease = match worker::claim(&request.log) {
        Ok(lease) => lease,
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(Start::Busy),
        Err(error) => return Err(error),
    };
    if update_status::facts(&request.log, "standalone")["running"] == true {
        return Ok(Start::Busy);
    }
    let executable = logs.join(if cfg!(windows) {
        "update-worker.exe"
    } else {
        "update-worker"
    });
    fs::copy(launcher, &executable)?;
    fs::create_dir(&request.stage)?;
    let mut published = false;
    let started = (|| -> io::Result<()> {
        let input = request.stage.join("request.json");
        fs::write(
            &input,
            serde_json::to_vec(&request).map_err(io::Error::other)?,
        )?;
        let output = request.stage.join("start.log");
        let mut log = fs::File::create(&output)?;
        let at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        writeln!(
            log,
            "__MULTICC_UPDATE_START__ {at} force={} target={}",
            u8::from(force),
            request.target
        )?;
        writeln!(log, "__MULTICC_UPDATE_PLAN__ fetch verify install")?;
        log.sync_all()?;
        // Close the staging log handle before renaming; Windows rejects
        // renaming a file that still has an open handle (ERROR_SHARING_VIOLATION).
        drop(log);
        fs::rename(output, &request.log)?;
        published = true;
        let output = fs::OpenOptions::new().append(true).open(&request.log)?;
        let mut command = std::process::Command::new(&executable);
        command
            .arg("__update-http")
            .arg(input)
            .current_dir(logs)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(output);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0200);
        }
        let mut child = command.spawn()?;
        // Reap the worker if the gateway survives the transaction. The
        // separated process group lets the worker survive a gateway shutdown.
        let log_path = request.log.clone();
        std::thread::spawn(move || {
            let _ = child.wait();
            let Ok(_lease) = worker::claim(&log_path) else {
                return;
            };
            let status = update_status::facts(&log_path, "standalone");
            if status["running"] == true && status["startedAt"] == at {
                if let Ok(mut log) = fs::OpenOptions::new().append(true).open(&log_path) {
                    let _ = writeln!(
                        log,
                        "update worker stopped without an exit marker\n__MULTICC_UPDATE_EXIT__ 1"
                    );
                    let _ = log.sync_data();
                }
            }
        });
        Ok(())
    })();
    if let Err(error) = started {
        let _ = fs::remove_dir_all(&request.stage);
        if published {
            if let Ok(mut log) = fs::OpenOptions::new().append(true).open(&request.log) {
                let _ = writeln!(
                    log,
                    "could not launch update worker: {error}\n__MULTICC_UPDATE_EXIT__ 1"
                );
            }
        }
        return Ok(Start::Failed);
    }
    Ok(Start::Started)
}

pub(super) async fn start(
    app: &App,
    ctx: &express::RequestCtx,
    body: &Value,
    shutting_down: bool,
) -> Response<Body> {
    if shutting_down {
        return express::json(ctx, 409, &json!({"error":"server is shutting down"}), &[]);
    }
    let (log, kind) = update_status::install_details(&app.package_root);
    if kind != "standalone" {
        let answer = if kind == "desktop" {
            json!({"error":"this MultiCC runs inside the desktop app; install a new desktop release to update",
                "code":"DESKTOP_UPDATE_UNSUPPORTED","requestId":ctx.ids.0})
        } else {
            json!({"error":"this source installation does not support transactional package updates",
                "code":"SOURCE_UPDATE_UNSUPPORTED","requestId":ctx.ids.0})
        };
        return express::json(ctx, 409, &answer, &[]);
    }
    let Some((launcher, root)) = packaged_launcher(&app.package_root) else {
        return express::json(
            ctx,
            503,
            &json!({"error":"native standalone updater is unavailable",
            "code":"UPDATE_START_FAILED","requestId":ctx.ids.0}),
            &[],
        );
    };
    let Some(data) = log.parent().and_then(Path::parent).map(Path::to_owned) else {
        return express::error(ctx, 500, "invalid update path");
    };
    let existing = {
        let log = log.clone();
        tokio::task::spawn_blocking(move || update_status::facts(&log, "standalone"))
            .await
            .unwrap_or(Value::Null)
    };
    if existing["running"] == true {
        return express::json(
            ctx,
            409,
            &json!({"error":"update already in progress","status":existing}),
            &[],
        );
    }
    let force = body["force"] == true || body["force"] == "true" || body["force"] == 1;
    let Ok(Some(target)) = system::fetch_latest_release(&app.outbound).await else {
        return express::json(
            ctx,
            503,
            &json!({"error":"could not resolve target version",
            "code":"UPDATE_RELEASE_UNAVAILABLE","requestId":ctx.ids.0}),
            &[],
        );
    };
    let Some(version) = worker::release_version(&target) else {
        return express::json(
            ctx,
            503,
            &json!({"error":"invalid update release version",
            "code":"UPDATE_RELEASE_UNAVAILABLE","requestId":ctx.ids.0}),
            &[],
        );
    };
    if let Some((installed, _)) = system::read_install_metadata(app) {
        if let Some(installed) = worker::release_version(&installed) {
            if version < installed || (version == installed && !force) {
                return express::json(
                    ctx,
                    409,
                    &json!({"error":"no newer release available",
                    "code":"UPDATE_NOT_AVAILABLE","targetVersion":target.trim_start_matches('v')}),
                    &[],
                );
            }
        }
    }
    let [major, minor, patch] = version;
    let target = format!("{major}.{minor}.{patch}");
    let Ok(id) = multicc_core::random_id::prefixed_id("update-stage") else {
        return express::error(ctx, 500, "could not reserve update workspace");
    };
    let request = worker::Request {
        root,
        stage: data.join("logs").join(id),
        data,
        log: log.clone(),
        port: app.public_port(),
        target: target.clone(),
    };
    let active = app.native_chat.active_turns().await;
    let outcome = tokio::task::spawn_blocking(move || handoff(&launcher, request, force)).await;
    match outcome {
        Ok(Ok(Start::Started)) => express::json(
            ctx,
            202,
            &json!({"ok":true,"status":"started",
            "force":force,"activeStreaming":active,"targetVersion":target}),
            &[],
        ),
        Ok(Ok(Start::Busy)) => {
            let status =
                tokio::task::spawn_blocking(move || update_status::facts(&log, "standalone"))
                    .await
                    .unwrap_or(Value::Null);
            express::json(
                ctx,
                409,
                &json!({"error":"update already in progress","status":status}),
                &[],
            )
        }
        _ => express::json(
            ctx,
            503,
            &json!({"error":"could not launch update worker",
            "code":"UPDATE_START_FAILED","requestId":ctx.ids.0}),
            &[],
        ),
    }
}
