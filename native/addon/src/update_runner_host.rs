//! Update command generation, persisted progress and detached child lifecycle.
use crate::event_push_ports::util::*;
use crate::lifecycle_support::{freeze, log_dir_check, preflight, quote, report};
use napi_derive::napi;
mod parsing;
const START: &str = "__MULTICC_UPDATE_START__";
const EXIT: &str = "__MULTICC_UPDATE_EXIT__";
const STEP: &str = "__MULTICC_UPDATE_STEP__";
const PLAN: &str = "__MULTICC_UPDATE_PLAN__";
const REPO: &str = "lsjwzh/MultiCC";
fn standalone<'a>(p: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let options = with_default(options, obj(p)?)?;
    let root = options.get(c"rootDir")?;
    let env = with_default(options.get(c"env")?, p.get(c"process")?.get(c"env")?)?;
    let fs = with_default(options.get(c"fsImpl")?, p.get(c"fs")?)?;
    let path = with_default(options.get(c"pathImpl")?, p.get(c"path")?)?;
    let platform = with_default(
        options.get(c"platform")?,
        p.get(c"process")?.get(c"platform")?,
    )?;
    let enabled = |v| -> Result<bool> {
        call(
            regex(p, "^(1|true|yes|on)$", "i")?,
            c"test",
            &[call(string(or(v, text(p, "")?)?)?, c"trim", &[])?],
        )?
        .truthy()
    };
    if !root.truthy()? || !enabled(env.get(c"MULTICC_DESKTOP")?)? {
        return null(p);
    }
    if env.get(c"ELECTRON_RUN_AS_NODE")?.truthy()? || enabled(env.get(c"MULTICC_DESKTOP_SHELL")?)? {
        return null(p);
    }
    let resources = call(path, c"dirname", &[root])?;
    let cli = call(
        path,
        c"join",
        &[
            resources,
            text(p, "launcher")?,
            text(p, "standalone-cli.js")?,
        ],
    )?;
    let runtime = if eq(platform, "win32")? {
        call(
            path,
            c"join",
            &[resources, text(p, "runtime")?, text(p, "node.exe")?],
        )?
    } else {
        call(
            path,
            c"join",
            &[
                resources,
                text(p, "runtime")?,
                text(p, "bin")?,
                text(p, "node")?,
            ],
        )?
    };
    let valid = p.catch(|| {
        if !call(call(fs, c"statSync", &[cli])?, c"isFile", &[])?.truthy()? {
            return flag(p, false);
        }
        call(call(fs, c"statSync", &[runtime])?, c"isFile", &[])
    })?;
    if !valid.map(|v| v.truthy()).transpose()?.unwrap_or(false) {
        return null(p);
    }
    let data = env.get(c"MULTICC_DATA_DIR")?;
    let data = if data.truthy()? {
        call(path, c"resolve", &[data])?
    } else {
        call(path, c"join", &[resources, text(p, "..")?])?
    };
    let root = env.get(c"MULTICC_STANDALONE_ROOT")?;
    let root = if root.truthy()? {
        call(path, c"resolve", &[root])?
    } else if call(
        resources,
        c"endsWith",
        &[call(
            path,
            c"join",
            &[
                text(p, "MultiCC.app")?,
                text(p, "Contents")?,
                text(p, "Resources")?,
            ],
        )?],
    )?
    .truthy()?
    {
        call(
            path,
            c"resolve",
            &[resources, text(p, "..")?, text(p, "..")?, text(p, "..")?],
        )?
    } else {
        call(path, c"resolve", &[resources, text(p, "..")?])?
    };
    freeze(fields(
        p,
        &[
            ("resources", resources),
            ("cliPath", cli),
            ("runtimeNode", runtime),
            ("bundleRoot", root),
            (
                "logPath",
                call(path, c"join", &[data, p.get(c"updateLogRelative")?])?,
            ),
            ("platform", platform),
        ],
    )?)
}
fn log_path<'a>(p: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let options = with_default(options, obj(p)?)?;
    let root = options.get(c"rootDir")?;
    let env = with_default(options.get(c"env")?, p.get(c"process")?.get(c"env")?)?;
    let fs = with_default(options.get(c"fsImpl")?, p.get(c"fs")?)?;
    let path = with_default(options.get(c"pathImpl")?, p.get(c"path")?)?;
    let selected = standalone(
        p,
        fields(
            p,
            &[
                ("rootDir", root),
                ("env", env),
                ("fsImpl", fs),
                ("pathImpl", path),
            ],
        )?,
    )?;
    if selected.truthy()? {
        selected.get(c"logPath")
    } else {
        call(path, c"join", &[root, p.get(c"updateLogRelative")?])
    }
}
fn update_command<'a>(p: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let options = with_default(options, obj(p)?)?;
    let root = options.get(c"rootDir")?;
    let force = with_default(options.get(c"force")?, flag(p, false)?)?;
    let file = options.get(c"logPath")?;
    let bash = with_default(options.get(c"bashPath")?, text(p, "/bin/bash")?)?;
    let manager = with_default(options.get(c"managerName")?, text(p, "multicc")?)?;
    if !root.truthy()? {
        return Err(p.type_error("update command requires rootDir"));
    }
    let file = if file.truthy()? {
        file
    } else {
        call(
            p.get(c"path")?,
            c"join",
            &[root, p.get(c"updateLogRelative")?],
        )?
    };
    let quoted = quote(file)?;
    let dir = quote(call(p.get(c"path")?, c"dirname", &[file])?)?;
    text(p,&format!("mkdir -p {}\n{{ echo \"{START} $(date -u +%Y-%m-%dT%H:%M:%SZ) force={}\";\n  sleep 1;\n  {} ./{} {};\n  echo \"{EXIT} $?\"; }} > {} 2>&1",s(dir)?,if force.truthy()?{1}else{0},s(bash)?,s(manager)?,if force.truthy()?{"update --force"}else{"update"},s(quoted)?))
}
fn install_command<'a>(p: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let standalone = options.get(c"standalone")?;
    let target = options.get(c"targetVersion")?;
    let port = options.get(c"port")?;
    let number = replace(
        call(string(or(target, text(p, "")?)?)?, c"trim", &[])?,
        "^v",
        "",
        "",
    )?;
    let version = if number.truthy()? {
        cat(p, &[text(p, "v")?, number])?
    } else {
        text(p, "latest")?
    };
    let file = standalone.get(c"logPath")?;
    let quoted_log = s(quote(file)?)?;
    let dir = s(quote(standalone.get(c"bundleRoot")?)?)?;
    let port = s(quote(string(or(port, num(p, 3000.)?)?)?)?)?;
    let url = s(quote(text(
        p,
        &format!("https://raw.githubusercontent.com/{REPO}/main/install.sh"),
    )?)?)?;
    let version = s(quote(version)?)?;
    let log_dir = s(quote(call(
        p.get(c"path")?,
        c"dirname",
        &[standalone.get(c"logPath")?],
    )?)?)?;
    let target = s(quote(cat(p, &[text(p, "target=")?, number])?)?)?;
    text(
        p,
        &format!(
            r#"mkdir -p {log_dir}
{{
  echo "{START} $(date -u +%Y-%m-%dT%H:%M:%SZ) force=0" {target};
  TMP="$(mktemp)" || {{ echo "{EXIT} 1"; exit 1; }};
  DL_RC=1;
  if command -v curl >/dev/null 2>&1; then
    curl -fsSL {url} -o "$TMP"; DL_RC=$?;
  elif command -v wget >/dev/null 2>&1; then
    wget -q -O "$TMP" {url}; DL_RC=$?;
  else
    echo "install.sh fetch failed: neither curl nor wget is available" >&2;
  fi;
  if [ "$DL_RC" -eq 0 ] && [ -s "$TMP" ]; then
    BASH_BIN="$(command -v bash 2>/dev/null || echo /bin/bash)";
    "$BASH_BIN" "$TMP" --dir {dir} --version {version} --port {port} --no-open;
    RC=$?;
  else
    echo "install.sh fetch failed (exit $DL_RC)" >&2;
    RC=1;
  fi;
  rm -f "$TMP";
  echo "{EXIT} $RC";
}} > {quoted_log} 2>&1"#
        ),
    )
}
fn start<'a>(p: L<'a>, options: L<'a>) -> Result<L<'a>> {
    async_result(p, || {
        let options = with_default(options, obj(p)?)?;
        let spawn = options.get(c"spawn")?;
        let root = options.get(c"rootDir")?;
        let force = with_default(options.get(c"force")?, flag(p, false)?)?;
        let target = with_default(options.get(c"targetVersion")?, null(p)?)?;
        let port = with_default(options.get(c"port")?, null(p)?)?;
        let env = with_default(options.get(c"env")?, p.get(c"process")?.get(c"env")?)?;
        let log = with_default(options.get(c"log")?, p.global()?.get(c"console")?)?;
        let on_failure = with_default(
            options.get(c"onFailure")?,
            function(p, "", 0, 0, |p, _| undef(p))?,
        )?;
        let fs = options.get(c"fsImpl")?;
        let path = options.get(c"pathImpl")?;
        if !callable(spawn)? {
            return Err(p.type_error("update runner requires spawn"));
        }
        if !root.truthy()? {
            return Err(p.type_error("update runner requires rootDir"));
        }
        if !callable(on_failure)? {
            return Err(p.type_error("update runner requires onFailure function"));
        }
        let standalone = standalone(
            p,
            fields(
                p,
                &[
                    ("rootDir", root),
                    ("env", env),
                    ("fsImpl", fs),
                    ("pathImpl", path),
                    ("platform", options.get(c"platform")?),
                ],
            )?,
        )?;
        let command = if standalone.truthy()? {
            let files = with_default(fs, p.get(c"fs")?)?;
            let paths = with_default(path, p.get(c"path")?)?;
            log_dir_check(
                p,
                files,
                call(paths, c"dirname", &[standalone.get(c"logPath")?])?,
            )?;
            if eq(standalone.get(c"platform")?, "win32")? {
                let ctx = fields(
                    p,
                    &[
                        ("ports", p),
                        ("standalone", standalone),
                        ("target", target),
                        ("spawn", spawn),
                    ],
                )?;
                return then(
                    or(
                        options.get(c"getChildProxyEnv")?,
                        p.get(c"getChildProxyEnv")?,
                    )?
                    .call_plain(&[env])?,
                    ctx,
                    |ctx, a| {
                        let p = ctx.get(c"ports")?;
                        let standalone = ctx.get(c"standalone")?;
                        p.get(c"startWindowsStandaloneUpdate")?.call_plain(&[fields(
                            p,
                            &[
                                ("bundleRoot", standalone.get(c"bundleRoot")?),
                                ("logPath", standalone.get(c"logPath")?),
                                ("targetVersion", ctx.get(c"target")?),
                                ("spawn", ctx.get(c"spawn")?),
                                ("env", a[0]),
                            ],
                        )?])
                    },
                );
            }
            install_command(
                p,
                fields(
                    p,
                    &[
                        ("standalone", standalone),
                        ("targetVersion", target),
                        ("port", port),
                    ],
                )?,
            )?
        } else {
            preflight(
                p,
                fields(p, &[("rootDir", root), ("fsImpl", fs), ("pathImpl", path)])?,
                true,
            )?;
            update_command(p, fields(p, &[("rootDir", root), ("force", force)])?)?
        };
        let ctx = fields(
            p,
            &[
                ("spawn", spawn),
                ("root", root),
                ("standalone", standalone),
                ("command", command),
                ("target", target),
                ("force", force),
                ("log", log),
                ("onFailure", on_failure),
            ],
        )?;
        then(
            or(
                options.get(c"getChildProxyEnv")?,
                p.get(c"getChildProxyEnv")?,
            )?
            .call_plain(&[env])?,
            ctx,
            |ctx, a| {
                let env = spread(a[0])?;
                env.delete(c"MULTICC_STANDALONE_DETACHED")?;
                let standalone = ctx.get(c"standalone")?;
                let cwd = if standalone.truthy()? {
                    standalone.get(c"bundleRoot")?
                } else {
                    ctx.get(c"root")?
                };
                let child = ctx.get(c"spawn")?.call_plain(&[
                    text(ctx, "/bin/sh")?,
                    array_of(ctx, &[text(ctx, "-c")?, ctx.get(c"command")?])?,
                    fields(
                        ctx,
                        &[
                            ("cwd", cwd),
                            ("detached", flag(ctx, true)?),
                            ("stdio", text(ctx, "ignore")?),
                            ("env", env),
                        ],
                    )?,
                ])?;
                if !child.truthy()?
                    || !callable(child.get(c"once")?)?
                    || !callable(child.get(c"unref")?)?
                {
                    return Err(ctx.type_error("update runner received an invalid child process"));
                }
                call(
                    child,
                    c"once",
                    &[
                        text(ctx, "error")?,
                        function(ctx, "", 1, 1, |ctx, a| {
                            report(ctx, "UPDATE_CHILD_ERROR", a[0], true)
                        })?,
                    ],
                )?;
                call(child, c"unref", &[])?;
                let message = if standalone.truthy()? {
                    cat(ctx,&[text(ctx,"[multicc] /api/update: detached install.sh update scheduled (target=")?,or(ctx.get(c"target")?,text(ctx,"latest")?)?,text(ctx,")")?])?
                } else {
                    text(
                        ctx,
                        if ctx.get(c"force")?.truthy()? {
                            "[multicc] /api/update: detached update scheduled (force=1)"
                        } else {
                            "[multicc] /api/update: detached update scheduled (force=0)"
                        },
                    )?
                };
                call(ctx.get(c"log")?, c"log", &[message])?;
                Ok(child)
            },
        )
    })
}
#[napi]
pub fn update_runner_host_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let relative = call(
        p.get(c"path")?,
        c"join",
        &[text(p, "logs")?, text(p, "update.log")?],
    )?;
    let steps = freeze(strings(
        p,
        &[
            "deps", "check", "fetch", "install", "verify", "restart", "ready",
        ],
    )?)?;
    p.set(c"updateLogRelative", relative)?;
    p.set(c"steps", steps)?;
    let out = defaulted_methods(
        p,
        &[
            ("shellQuote", 1, 1, |_, a| quote(a[0])),
            ("buildUpdateShellCommand", 0, 1, |p, a| {
                update_command(p, a[0])
            }),
            ("buildInstallScriptShellCommand", 1, 1, |p, a| {
                install_command(p, a[0])
            }),
            ("detectStandaloneUpdate", 0, 1, |p, a| standalone(p, a[0])),
            ("updateLogPath", 0, 1, |p, a| log_path(p, a[0])),
            ("preflightUpdate", 0, 1, |p, a| preflight(p, a[0], true)),
            ("parseUpdateLog", 1, 1, |p, a| parsing::parse_log(p, a[0])),
            ("parseUpdateSteps", 1, 1, |p, a| parsing::steps(p, a[0])),
            ("readUpdateStatus", 0, 1, |p, a| parsing::status(p, a[0])),
            ("startDetachedUpdate", 0, 1, |p, a| start(p, a[0])),
        ],
    )?;
    for (key, value) in [
        (c"BASH_PATH", "/bin/bash"),
        (c"MANAGER_NAME", "multicc"),
        (c"EXIT_MARKER", EXIT),
        (c"START_MARKER", START),
        (c"STEP_MARKER", STEP),
        (c"PLAN_MARKER", PLAN),
        (c"INSTALL_REPO", REPO),
    ] {
        out.set(key, text(p, value)?)?;
    }
    out.set(c"UPDATE_LOG_RELATIVE", relative)?;
    out.set(c"UPDATE_STEPS", steps)?;
    out.set(c"STALE_AFTER_MS", num(p, 900000.)?)?;
    out.set(c"UpdatePreflightError", p.get(c"UpdatePreflightError")?)?;
    Ok(out.raw())
}
