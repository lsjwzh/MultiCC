//! Detached Windows updater handoff. Rust owns request/environment and cleanup policy.
use crate::event_push_ports::util::*;
use napi_derive::napi;

fn path<'a>(p: L<'a>, parts: &[L<'a>]) -> Result<L<'a>> {
    call(p.get(c"path")?, c"join", parts)
}
fn start<'a>(p: L<'a>, options: L<'a>) -> Result<L<'a>> {
    async_result(p, || {
        let root = options.get(c"bundleRoot")?;
        let log_path = options.get(c"logPath")?;
        let version = options.get(c"targetVersion")?;
        let port = options.get(c"port")?;
        let env = options.get(c"env")?;
        let env = if env.undefined()? {
            p.get(c"process")?.get(c"env")?
        } else {
            env
        };
        let from = options.get(c"from")?;
        let no_start = with_default(options.get(c"noStart")?, flag(p, false)?)?;
        let wait = options.get(c"waitForPid")?;
        let spawn = with_default(options.get(c"spawn")?, p.get(c"spawn")?)?;
        let fs = p.get(c"fs")?;
        let temp = call(
            fs,
            c"mkdtempSync",
            &[path(
                p,
                &[
                    call(p.get(c"os")?, c"tmpdir", &[])?,
                    text(p, "multicc-win-update-")?,
                ],
            )?],
        )?;
        let worker = path(p, &[temp, text(p, "update.ps1")?])?;
        let ctx = fields(p, &[("ports", p), ("temp", temp), ("logPath", log_path)])?;
        let attempt = async_result(ctx, || {
            call(
                fs,
                c"mkdirSync",
                &[
                    call(p.get(c"path")?, c"dirname", &[log_path])?,
                    fields(p, &[("recursive", flag(p, true)?)])?,
                ],
            )?;
            call(fs, c"copyFileSync", &[p.get(c"workerSource")?, worker])?;
            let body = fields(
                p,
                &[
                    ("bundleRoot", root),
                    ("logPath", log_path),
                    ("targetVersion", or(version, text(p, "latest")?)?),
                    ("port", port),
                    ("from", from),
                    ("noStart", no_start),
                    ("waitForPid", wait),
                ],
            )?;
            call(
                fs,
                c"writeFileSync",
                &[
                    path(p, &[temp, text(p, "request.json")?])?,
                    stringify(body)?,
                ],
            )?;
            let stamp = call(
                p.global()?.get(c"Date")?.construct(&[])?,
                c"toISOString",
                &[],
            )?;
            let version = replace(string(or(version, text(p, "")?)?)?, "^v", "", "")?;
            call(
                fs,
                c"writeFileSync",
                &[
                    log_path,
                    cat(
                        p,
                        &[
                            text(p, "__MULTICC_UPDATE_START__ ")?,
                            stamp,
                            text(p, " force=0 target=")?,
                            version,
                            text(p, "\n")?,
                        ],
                    )?,
                ],
            )?;
            let child_env = spread(env)?;
            child_env.delete(c"MULTICC_STANDALONE_DETACHED")?;
            child_env.delete(c"PORT")?;
            let args = array_of(
                p,
                &[
                    text(p, "-NoProfile")?,
                    text(p, "-NonInteractive")?,
                    text(p, "-ExecutionPolicy")?,
                    text(p, "Bypass")?,
                    text(p, "-File")?,
                    worker,
                    text(p, "-Launch")?,
                ],
            )?;
            let opts = fields(
                p,
                &[
                    ("cwd", call(p.get(c"os")?, c"tmpdir", &[])?),
                    ("env", child_env),
                    ("windowsHide", flag(p, true)?),
                    ("stdio", text(p, "ignore")?),
                ],
            )?;
            let relay = spawn.call_plain(&[text(p, "powershell.exe")?, args, opts])?;
            let executor = function(relay, "", 2, 2, |relay, a| {
                call(relay, c"once", &[text(relay, "error")?, a[1]])?;
                let captured = fields(relay, &[("resolve", a[0]), ("reject", a[1])])?;
                call(
                    relay,
                    c"once",
                    &[
                        text(relay, "exit")?,
                        function(captured, "", 1, 1, |captured, a| {
                            if a[0].equals(num(captured, 0.)?)? {
                                captured.get(c"resolve")?.call_plain(&[])?;
                            } else {
                                captured.get(c"reject")?.call_plain(&[captured
                                    .global()?
                                    .get(c"Error")?
                                    .construct(&[cat(
                                        captured,
                                        &[
                                            text(captured, "PowerShell 启动升级进程失败（")?,
                                            a[0],
                                            text(captured, "）")?,
                                        ],
                                    )?])?])?;
                            }
                            undef(captured)
                        })?,
                    ],
                )?;
                undef(relay)
            })?;
            then(
                p.global()?.get(c"Promise")?.construct(&[executor])?,
                relay,
                constant,
            )
        })?;
        recover(attempt, ctx, |ctx, a| {
            let fs = ctx.get(c"ports")?.get(c"fs")?;
            call(
                fs,
                c"rmSync",
                &[
                    ctx.get(c"temp")?,
                    fields(
                        ctx,
                        &[("recursive", flag(ctx, true)?), ("force", flag(ctx, true)?)],
                    )?,
                ],
            )?;
            call(
                fs,
                c"appendFileSync",
                &[
                    ctx.get(c"logPath")?,
                    cat(
                        ctx,
                        &[
                            a[0].get(c"message")?,
                            text(ctx, "\n__MULTICC_UPDATE_EXIT__ 1\n")?,
                        ],
                    )?,
                ],
            )?;
            Err(a[0].throw_error())
        })
    })
}
#[napi]
pub fn windows_update_host_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(methods(
        p,
        &[("startWindowsStandaloneUpdate", 1, |p, a| start(p, a[0]))],
    )?
    .raw())
}
