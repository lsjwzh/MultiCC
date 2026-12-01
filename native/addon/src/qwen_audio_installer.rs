//! Managed Qwen installation policy and lifecycle. Live ports preserve injected
//! fetch readers, child-process errors, clocks and Promise ordering. No installer
//! policy is implemented in the Node port; filesystem primitives are invoked here.
use crate::event_push_ports::util::*;
use napi_derive::napi;
use std::ffi::CStr;
const PACKAGE: &str = "qwen-audio-agent";
const VERSION: &str = "1.1.1";
const NODE: &str = "24.15.0";
const INTEGRITY: &str = "sha512-GTerCeO+XoHLWt+uMMnh3GOjnvxJgKVgEHzylE0UnUs2VovhH8mT5sAu9nV3hzoLOrythvBXziPomiNslRE2bg==";
const ARTIFACTS: &[(&str, &str)] = &[
    (
        "darwin-arm64",
        "372331b969779ab5d15b949884fc6eaf88d5afe87bde8ba881d6400b9100ffc4",
    ),
    (
        "darwin-x64",
        "ffd5ee293467927f3ee731a553eb88fd1f48cf74eebc2d74a6babe4af228673b",
    ),
    (
        "linux-arm64",
        "73afc234d558c24919875f51c2d1ea002a2ada4ea6f83601a383869fefa64eed",
    ),
    (
        "linux-x64",
        "44836872d9aec49f1e6b52a9a922872db9a2b02d235a616a5681b6a85fec8d89",
    ),
];
fn frozen(v: L<'_>) -> Result<L<'_>> {
    call(v.global()?.get(c"Object")?, c"freeze", &[v])
}
fn io<'a>(s: L<'a>, method: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    call(root(s)?.get(c"fs")?, method, args)
}
fn path<'a>(s: L<'a>, args: &[L<'a>]) -> Result<L<'a>> {
    call(root(s)?.get(c"path")?, c"join", args)
}
fn child<'a>(s: L<'a>, base: L<'a>, name: &str) -> Result<L<'a>> {
    path(s, &[base, text(s, name)?])
}
fn fail<'a>(s: L<'a>, code: &str, message: &str) -> Result<L<'a>> {
    let e = error_value(s, message)?;
    e.set(c"code", text(s, code)?)?;
    Err(e.throw_error())
}
fn wrapped<'a>(s: L<'a>, cause: L<'a>, code: &str, message: &str) -> Result<L<'a>> {
    let e = error_value(s, message)?;
    e.set(c"code", text(s, code)?)?;
    e.set(c"cause", cause)?;
    Err(e.throw_error())
}
fn safe_error<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let code = a[0].optional(c"code")?;
    let known = [
        ("install_locked", "另一个 Qwen Audio 安装正在进行"),
        (
            "platform_unsupported",
            "当前平台暂不支持自动安装 Qwen Audio Runtime",
        ),
        ("download_failed", "下载 Qwen Audio 运行时失败"),
        ("node_integrity_mismatch", "Qwen Audio 私有 Node 校验失败"),
        ("archive_extract_failed", "解压 Qwen Audio 私有 Node 失败"),
        ("package_install_failed", "安装 Qwen Audio Agent 包失败"),
        ("package_integrity_mismatch", "Qwen Audio Agent 包校验失败"),
        ("runtime_smoke_test_failed", "Qwen Audio Runtime 自检失败"),
    ];
    let mut selected = with_default(a[1], text(p, "install_failed")?)?;
    for (k, _) in known {
        if eq(code, k)? {
            selected = code;
            break;
        }
    }
    let mut message = "Qwen Audio Runtime 安装失败";
    for (k, m) in known {
        if eq(selected, k)? {
            message = m;
        }
    }
    fields(p, &[("code", selected), ("message", text(p, message)?)])
}
fn platform<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let process = p.get(c"process")?;
    cat(
        p,
        &[
            with_default(a[0], process.get(c"platform")?)?,
            text(p, "-")?,
            with_default(a[1], process.get(c"arch")?)?,
        ],
    )
}
fn safe_env<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let source = with_default(a[2], p.get(c"process")?.get(c"env")?)?;
    let env = fields(
        p,
        &[
            ("HOME", a[1]),
            (
                "PATH",
                cat(
                    p,
                    &[
                        call(p.get(c"path")?, c"dirname", &[a[0]])?,
                        p.get(c"path")?.get(c"delimiter")?,
                        or(source.get(c"PATH")?, text(p, "")?)?,
                    ],
                )?,
            ),
            ("NODE_ENV", text(p, "production")?),
            ("npm_config_cache", a[1]),
            (
                "npm_config_registry",
                text(p, "https://registry.npmjs.org/")?,
            ),
            ("npm_config_audit", text(p, "false")?),
            ("npm_config_fund", text(p, "false")?),
            ("npm_config_engine_strict", text(p, "true")?),
        ],
    )?;
    for name in [
        "TMPDIR",
        "TMP",
        "TEMP",
        "LANG",
        "LC_ALL",
        "HTTPS_PROXY",
        "HTTP_PROXY",
        "NO_PROXY",
        "https_proxy",
        "http_proxy",
        "no_proxy",
        "ALL_PROXY",
        "all_proxy",
        "NODE_EXTRA_CA_CERTS",
        "SSL_CERT_FILE",
    ] {
        let k = text(p, name)?;
        let v = source.get_key(k)?;
        if v.truthy()? {
            env.set_key(k, v)?;
        }
    }
    Ok(env)
}
fn sha<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let filename = s_value(a[0])?;
    let path = std::path::Path::new(&filename);
    let digest = multicc_core::qwen_audio_installer::sha256_file(path)
        .map_err(|e| crate::node_fs_error::throw(p, &e, "open", Some(path), None))?;
    text(p, &digest)
}
// Large archive hashing runs off the Node event loop. The synchronous public
// helper above is retained for callers that explicitly require that contract.
pub struct ArchiveDigest(String);
impl napi::Task for ArchiveDigest {
    type Output = std::io::Result<String>;
    type JsValue = String;
    fn compute(&mut self) -> Result<Self::Output> {
        Ok(multicc_core::qwen_audio_installer::sha256_file(
            std::path::Path::new(&self.0),
        ))
    }
    fn resolve(&mut self, env: Env, value: Self::Output) -> Result<String> {
        value.map_err(|e| {
            let anchor = L::from_raw(env.raw(), std::ptr::null_mut());
            crate::node_fs_error::throw(
                anchor,
                &e,
                "open",
                Some(std::path::Path::new(&self.0)),
                None,
            )
        })
    }
}
#[napi]
pub fn qwen_audio_archive_digest(path: String) -> napi::bindgen_prelude::AsyncTask<ArchiveDigest> {
    napi::bindgen_prelude::AsyncTask::new(ArchiveDigest(path))
}
fn unlink(s: L<'_>, file: L<'_>) -> Result<()> {
    // same-environment handles
    match io(s, c"unlinkSync", &[file]) {
        Ok(_) => Ok(()),
        Err(e) => {
            let e = caught_value(s, e)?;
            if eq(e.get(c"code")?, "ENOENT")? {
                Ok(())
            } else {
                Err(e.throw_error())
            }
        }
    }
}
fn finish<'a>(work: L<'a>, s: L<'a>, f: Action) -> Result<L<'a>> {
    call(work, c"finally", &[function(s, "finally", 0, 0, f)?])
}
fn download_read(s: L<'_>) -> Result<L<'_>> {
    then(call(s.get(c"reader")?, c"read", &[])?, s, |s, a| {
        if a[0].get(c"done")?.truthy()? {
            io(s, c"fsyncSync", &[s.get(c"fd")?])?;
            return undef(s);
        }
        let value = a[0].get(c"value")?;
        let total = s.get(c"total")?.number()? + value.get(c"byteLength")?.number()?;
        s.set(c"total", num(s, total)?)?;
        if total > s.get(c"maxBytes")?.number()? {
            let cancel = async_result(s, || call(s.get(c"reader")?, c"cancel", &[]))?;
            let cancel = recover(cancel, s, |s, _| undef(s))?;
            return then(cancel, s, |s, _| {
                fail(s, "download_failed", "download exceeds size limit")
            });
        }
        io(s, c"writeSync", &[s.get(c"fd")?, value])?;
        download_read(s)
    })
}
fn download<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(p, || {
        let o = default_object(a[2])?;
        let s = fields(
            p,
            &[
                ("ports", p),
                ("url", a[0]),
                ("target", a[1]),
                (
                    "fetchImpl",
                    with_default(o.get(c"fetchImpl")?, p.get(c"outboundFetch")?)?,
                ),
                (
                    "maxBytes",
                    with_default(o.get(c"maxBytes")?, num(p, 167772160.)?)?,
                ),
                ("total", num(p, 0.)?),
            ],
        )?;
        if !callable(s.get(c"fetchImpl")?)? {
            return fail(s, "download_failed", "fetch unavailable");
        }
        let controller = p.global()?.get(c"AbortController")?.construct(&[])?;
        let timer = p.global()?.get(c"setTimeout")?.call_plain(&[
            function(controller, "abort", 0, 0, |s, _| call(s, c"abort", &[]))?,
            with_default(o.get(c"timeoutMs")?, num(p, 180000.)?)?,
        ])?;
        s.set(c"timer", timer)?;
        if callable(timer.get(c"unref")?)? {
            call(timer, c"unref", &[])?;
        }
        let work = async_result(s, || {
            s.get(c"fetchImpl")?.call_plain(&[
                s.get(c"url")?,
                fields(
                    s,
                    &[
                        ("redirect", text(s, "follow")?),
                        ("signal", controller.get(c"signal")?),
                    ],
                )?,
            ])
        })?;
        let work = then(work, s, |s, a| {
            let response = a[0];
            if !response.optional(c"ok")?.truthy()? || !response.get(c"body")?.truthy()? {
                return fail(
                    s,
                    "download_failed",
                    &format!(
                        "download HTTP {}",
                        s_value(or(response.optional(c"status")?, num(s, 0.)?)?)?
                    ),
                );
            }
            let headers = response.get(c"headers")?;
            let declared = if headers.nullish()? || headers.get(c"get")?.nullish()? {
                0.
            } else {
                or(
                    call(headers, c"get", &[text(s, "content-length")?])?,
                    num(s, 0.)?,
                )?
                .number()?
            };
            if declared > s.get(c"maxBytes")?.number()? {
                return fail(s, "download_failed", "download exceeds size limit");
            }
            s.set(
                c"fd",
                io(
                    s,
                    c"openSync",
                    &[s.get(c"target")?, text(s, "wx")?, num(s, 384.)?],
                )?,
            )?;
            s.set(c"reader", call(response.get(c"body")?, c"getReader", &[])?)?;
            download_read(s)
        })?;
        let work = recover(work, s, |s, a| {
            if !a[0].get(c"code")?.truthy()? {
                a[0].set(c"code", text(s, "download_failed")?)?;
            }
            Err(a[0].throw_error())
        })?;
        finish(work, s, |s, _| {
            s.global()?
                .get(c"clearTimeout")?
                .call_plain(&[s.get(c"timer")?])?;
            if !s.get(c"fd")?.undefined()? {
                io(s, c"closeSync", &[s.get(c"fd")?])?;
            }
            undef(s)
        })
    })
}
fn s_value(v: L<'_>) -> Result<String> {
    s(v)
}
fn retry_attempt(s: L<'_>) -> Result<L<'_>> {
    if s.get(c"attempt")?.number()? > s.get(c"limit")?.number()? {
        let e = s.get(c"lastError")?;
        return Err(e.throw_error());
    }
    let work = async_result(s, || {
        let target = s.get(c"target")?;
        if io(s, c"existsSync", &[target])?.truthy()? {
            io(s, c"unlinkSync", &[target])?;
        }
        download(root(s)?, &mut [s.get(c"url")?, target, s.get(c"options")?])
    })?;
    recover(work, s, |s, a| {
        s.set(c"lastError", a[0])?;
        unlink(s, s.get(c"target")?)?;
        let attempt = s.get(c"attempt")?.number()?;
        if attempt >= s.get(c"limit")?.number()? {
            return Err(a[0].throw_error());
        }
        let delay = num(s, s.get(c"retryDelayMs")?.number()? * attempt)?;
        let wait = s.get(c"sleep")?.call_plain(&[delay])?;
        then(wait, s, |s, _| {
            s.set(c"attempt", num(s, s.get(c"attempt")?.number()? + 1.)?)?;
            retry_attempt(s)
        })
    })
}
fn retry<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(p, || {
        let o = default_object(a[2])?;
        let attempts = with_default(o.get(c"attempts")?, num(p, 3.)?)?.number()?;
        let n = if attempts == 0. || attempts.is_nan() {
            1.
        } else {
            attempts
        };
        let sleep = with_default(
            o.get(c"sleep")?,
            function(p, "sleep", 1, 1, |p, a| promise_after(p, a[0]))?,
        )?;
        let s = fields(
            p,
            &[
                ("ports", p),
                ("url", a[0]),
                ("target", a[1]),
                ("options", o),
                ("limit", num(p, n.clamp(1., 5.))?),
                ("attempt", num(p, 1.)?),
                (
                    "retryDelayMs",
                    with_default(o.get(c"retryDelayMs")?, num(p, 1500.)?)?,
                ),
                ("sleep", sleep),
            ],
        )?;
        retry_attempt(s)
    })
}
fn executable(s: L<'_>, file: L<'_>) -> Result<bool> {
    let result = (|| {
        io(
            s,
            c"accessSync",
            &[file, root(s)?.get(c"fs")?.get(c"constants")?.get(c"X_OK")?],
        )?;
        call(io(s, c"statSync", &[file])?, c"isFile", &[])?.truthy()
    })();
    match result {
        Ok(v) => Ok(v),
        Err(e) => {
            caught_value(s, e)?;
            Ok(false)
        }
    }
}
fn runtime<'a>(s: L<'a>, directory: L<'a>) -> Result<L<'a>> {
    if !directory.equals(s.get(c"versionKey")?)? {
        return null(s);
    }
    let base = path(s, &[s.get(c"versionsDir")?, directory])?;
    let node = child(s, base, "node/bin/node")?;
    let pkg = child(s, base, "app/node_modules/qwen-audio-agent")?;
    let bin = child(s, pkg, "cli/bin/qwenaudio.mjs")?;
    let server = child(s, pkg, "server/src/index.mjs")?;
    let check = (|| {
        let manifest = read_json(s, child(s, pkg, "package.json")?)?;
        Ok(eq(manifest.get(c"name")?, PACKAGE)?
            && eq(manifest.get(c"version")?, VERSION)?
            && executable(s, node)?
            && call(io(s, c"statSync", &[bin])?, c"isFile", &[])?.truthy()?
            && call(io(s, c"statSync", &[server])?, c"isFile", &[])?.truthy()?)
    })();
    match check {
        Ok(true) => {}
        Ok(false) => return null(s),
        Err(e) => {
            caught_value(s, e)?;
            return null(s);
        }
    }
    frozen(fields(
        s,
        &[
            ("directory", directory),
            ("base", base),
            ("nodePath", node),
            ("packageRoot", pkg),
            ("qwenBin", bin),
            ("serverEntry", server),
            (
                "fleetConfigRoot",
                child(s, s.get(c"runtimeRoot")?, "fleets")?,
            ),
        ],
    )?)
}
fn resolve(s: L<'_>) -> Result<L<'_>> {
    let m = match read_json(s, s.get(c"activeFile")?) {
        Ok(m) => m,
        Err(e) => {
            caught_value(s, e)?;
            return null(s);
        }
    };
    if !m.get(c"schemaVersion")?.equals(num(s, 1.)?)?
        || !eq(m.get(c"package")?.optional(c"name")?, PACKAGE)?
        || !eq(m.get(c"package")?.optional(c"version")?, VERSION)?
        || !eq(m.get(c"package")?.optional(c"integrity")?, INTEGRITY)?
        || !eq(m.get(c"node")?.optional(c"version")?, NODE)?
        || !m
            .get(c"node")?
            .optional(c"sha256")?
            .equals(s.get(c"artifact")?.optional(c"sha256")?)?
    {
        return null(s);
    }
    runtime(s, m.get(c"directory")?)
}
fn status(s: L<'_>) -> Result<L<'_>> {
    let installed = resolve(s)?.truthy()?;
    let state = if eq(s.get(c"lifecycleState")?, "installing")? {
        "installing"
    } else if s.get(c"lastError")?.truthy()? {
        "error"
    } else if installed {
        "ready"
    } else {
        "not_installed"
    };
    fields(
        s,
        &[
            ("state", text(s, state)?),
            ("installed", flag(s, installed)?),
            ("supported", flag(s, s.get(c"artifact")?.truthy()?)?),
            ("platform", s.get(c"key")?),
            (
                "package",
                fields(
                    s,
                    &[("name", text(s, PACKAGE)?), ("version", text(s, VERSION)?)],
                )?,
            ),
            (
                "node",
                fields(
                    s,
                    &[("version", text(s, NODE)?), ("managed", flag(s, true)?)],
                )?,
            ),
            ("progress", s.get(c"progress")?),
            ("lastError", s.get(c"lastError")?),
        ],
    )
}
fn progress(s: L<'_>, stage: &str, detail: Option<L<'_>>) -> Result<()> {
    s.set(c"lifecycleState", text(s, "installing")?)?;
    s.set(
        c"progress",
        fields(
            s,
            &[
                ("stage", text(s, stage)?),
                ("detail", detail.unwrap_or(null(s)?)),
            ],
        )?,
    )
}
fn ensure(s: L<'_>, dir: L<'_>) -> Result<()> {
    root(s)?.get(c"ensurePrivateDir")?.call_plain(&[dir])?;
    Ok(())
}
fn stale(s: L<'_>) -> Result<bool> {
    let mut stat = None;
    let check = (|| {
        let st = io(s, c"statSync", &[s.get(c"lockFile")?])?;
        stat = Some(st);
        let d = read_json(s, s.get(c"lockFile")?)?;
        let pid = num(s, d.get(c"pid")?.number()?)?;
        if !integer(pid)? || pid.number()? < 1. {
            return Ok(date_now(s)?.number()? - st.get(c"mtimeMs")?.number()? > 900000.);
        }
        match call(root(s)?.get(c"process")?, c"kill", &[pid, num(s, 0.)?]) {
            Ok(_) => Ok(false),
            Err(e) => {
                let e = caught_value(s, e)?;
                eq(e.get(c"code")?, "ESRCH")
            }
        }
    })();
    match check {
        Ok(v) => Ok(v),
        Err(e) => {
            caught_value(s, e)?;
            Ok(if let Some(st) = stat {
                date_now(s)?.number()? - st.get(c"mtimeMs")?.number()? > 900000.
            } else {
                false
            })
        }
    }
}
fn acquire(s: L<'_>, retried: bool) -> Result<L<'_>> {
    ensure(s, s.get(c"runtimeRoot")?)?;
    let mut handle = None;
    let work = (|| {
        let fd = io(
            s,
            c"openSync",
            &[s.get(c"lockFile")?, text(s, "wx")?, num(s, 384.)?],
        )?;
        handle = Some(fd);
        io(
            s,
            c"writeFileSync",
            &[
                fd,
                cat(
                    s,
                    &[
                        stringify(fields(
                            s,
                            &[
                                ("pid", root(s)?.get(c"process")?.get(c"pid")?),
                                ("startedAt", now(s)?),
                            ],
                        )?)?,
                        text(s, "\n")?,
                    ],
                )?,
            ],
        )?;
        Ok(fd)
    })();
    match work {
        Ok(v) => Ok(v),
        Err(e) => {
            let e = caught_value(s, e)?;
            if let Some(fd) = handle {
                io(s, c"closeSync", &[fd])?;
            }
            if eq(e.get(c"code")?, "EEXIST")? {
                if !retried && stale(s)? {
                    let attempt = (|| {
                        io(
                            s,
                            c"renameSync",
                            &[
                                s.get(c"lockFile")?,
                                cat(s, &[s.get(c"lockFile")?, text(s, ".stale-")?, date_now(s)?])?,
                            ],
                        )?;
                        acquire(s, true)
                    })();
                    match attempt {
                        Ok(fd) => return Ok(fd),
                        Err(e) => {
                            caught_value(s, e)?;
                        }
                    }
                }
                return fail(s, "install_locked", "install already running");
            }
            Err(e.throw_error())
        }
    }
}
fn activate(s: L<'_>) -> Result<()> {
    root(s)?.get(c"atomicWriteJson")?.call_plain(&[
        s.get(c"activeFile")?,
        fields(
            s,
            &[
                ("schemaVersion", num(s, 1.)?),
                ("directory", s.get(c"versionKey")?),
                (
                    "package",
                    fields(
                        s,
                        &[
                            ("name", text(s, PACKAGE)?),
                            ("version", text(s, VERSION)?),
                            ("integrity", text(s, INTEGRITY)?),
                        ],
                    )?,
                ),
                (
                    "node",
                    fields(
                        s,
                        &[
                            ("version", text(s, NODE)?),
                            ("sha256", s.get(c"artifact")?.get(c"sha256")?),
                        ],
                    )?,
                ),
                ("installedAt", now(s)?),
            ],
        )?,
    ])?;
    Ok(())
}
fn run<'a>(
    s: L<'a>,
    command: L<'a>,
    args: L<'a>,
    options: L<'a>,
    code: &'static str,
    message: &'static str,
) -> Result<L<'a>> {
    let ctx = copy(
        s,
        &[
            ("failureCode", text(s, code)?),
            ("failureMessage", text(s, message)?),
        ],
    )?;
    let work = async_result(s, || s.get(c"run")?.call_plain(&[command, args, options]))?;
    recover(work, ctx, |s, a| {
        wrapped(
            s,
            a[0],
            &s_value(s.get(c"failureCode")?)?,
            &s_value(s.get(c"failureMessage")?)?,
        )
    })
}
fn perform(s: L<'_>) -> Result<L<'_>> {
    async_result(s, || {
        let artifact = s.get(c"artifact")?;
        if !artifact.truthy()? {
            return fail(
                s,
                "platform_unsupported",
                &format!("unsupported platform {}", s_value(s.get(c"key")?)?),
            );
        }
        let existing = runtime(s, s.get(c"versionKey")?)?;
        if existing.truthy()? {
            activate(s)?;
            return Ok(existing);
        }
        for k in [c"runtimeRoot", c"versionsDir", c"cacheDir"] {
            ensure(s, s.get(k)?)?;
        }
        let lock = acquire(s, false)?;
        let ctx = copy(s, &[("lock", lock)])?;
        // Share lifecycle mutations with status while staging fields remain install-local.
        ctx.set(c"owner", s)?;
        let work = async_result(ctx, || {
            let stage = io(
                ctx,
                c"mkdtempSync",
                &[child(ctx, ctx.get(c"runtimeRoot")?, ".install-")?],
            )?;
            ctx.set(c"stage", stage)?;
            io(ctx, c"chmodSync", &[stage, num(ctx, 448.)?])?;
            let archive = path(ctx, &[stage, artifact.get(c"file")?])?;
            ctx.set(c"archive", archive)?;
            progress(s, "downloading_node", Some(artifact.get(c"file")?))?;
            retry(
                root(ctx)?,
                &mut [
                    cat(
                        ctx,
                        &[
                            text(ctx, "https://nodejs.org/dist/v24.15.0/")?,
                            artifact.get(c"file")?,
                        ],
                    )?,
                    archive,
                    fields(ctx, &[("fetchImpl", ctx.get(c"fetchImpl")?)])?,
                ],
            )
        })?;
        let work = then(work, ctx, |s, _| {
            root(s)?
                .get(c"archiveDigest")?
                .call_plain(&[s.get(c"archive")?])
        })?;
        let work = then(work, ctx, |s, a| {
            if !a[0].equals(s.get(c"artifact")?.get(c"sha256")?)? {
                return fail(s, "node_integrity_mismatch", "node archive digest mismatch");
            }
            progress(s.get(c"owner")?, "extracting_node", None)?;
            run(
                s,
                text(s, "tar")?,
                array_of(
                    s,
                    &[
                        text(s, "-xzf")?,
                        s.get(c"archive")?,
                        text(s, "-C")?,
                        s.get(c"stage")?,
                    ],
                )?,
                fields(s, &[("timeout", num(s, 180000.)?)])?,
                "archive_extract_failed",
                "node archive extraction failed",
            )
        })?;
        let work = then(work, ctx, |s, _| {
            let node_dir = child(s, s.get(c"stage")?, "node")?;
            s.set(c"nodeDir", node_dir)?;
            io(
                s,
                c"renameSync",
                &[
                    path(
                        s,
                        &[
                            s.get(c"stage")?,
                            replace(s.get(c"artifact")?.get(c"file")?, "\\.tar\\.gz$", "", "")?,
                        ],
                    )?,
                    node_dir,
                ],
            )?;
            let node = child(s, node_dir, "bin/node")?;
            s.set(c"nodePath", node)?;
            if !executable(s, node)? {
                return fail(
                    s,
                    "archive_extract_failed",
                    "private node is not executable",
                );
            }
            s.get(c"childProxyEnv")?
                .call_plain(&[root(s)?.get(c"process")?.get(c"env")?])
        })?;
        let work = then(work, ctx, |s, a| {
            s.set(c"proxyEnv", a[0])?;
            progress(
                s.get(c"owner")?,
                "installing_package",
                Some(text(s, "qwen-audio-agent@1.1.1")?),
            )?;
            let app = child(s, s.get(c"stage")?, "app")?;
            s.set(c"appDir", app)?;
            ensure(s, app)?;
            let args = array_of(
                s,
                &[
                    child(s, s.get(c"nodeDir")?, "lib/node_modules/npm/bin/npm-cli.js")?,
                    text(s, "install")?,
                    text(s, "--prefix")?,
                    app,
                    text(s, "--ignore-scripts")?,
                    text(s, "--no-audit")?,
                    text(s, "--no-fund")?,
                    text(s, "--omit=dev")?,
                    text(s, "--save-exact")?,
                    text(s, "qwen-audio-agent@1.1.1")?,
                ],
            )?;
            run(
                s,
                s.get(c"nodePath")?,
                args,
                fields(
                    s,
                    &[
                        ("cwd", app),
                        (
                            "env",
                            safe_env(
                                root(s)?,
                                &mut [s.get(c"nodePath")?, s.get(c"cacheDir")?, a[0]],
                            )?,
                        ),
                        ("timeout", num(s, 420000.)?),
                    ],
                )?,
                "package_install_failed",
                "qwen package installation failed",
            )
        })?;
        let work = then(work, ctx, |s, _| {
            let lock = read_json(s, child(s, s.get(c"appDir")?, "package-lock.json")?)?;
            let entry = lock
                .get(c"packages")?
                .optional(c"node_modules/qwen-audio-agent")?;
            if !eq(entry.optional(c"version")?, VERSION)?
                || !eq(entry.optional(c"integrity")?, INTEGRITY)?
            {
                return fail(
                    s,
                    "package_integrity_mismatch",
                    "qwen package integrity mismatch",
                );
            }
            progress(s.get(c"owner")?, "smoke_testing", None)?;
            run(
                s,
                s.get(c"nodePath")?,
                array_of(
                    s,
                    &[
                        child(
                            s,
                            s.get(c"appDir")?,
                            "node_modules/qwen-audio-agent/cli/bin/qwenaudio.mjs",
                        )?,
                        text(s, "--help")?,
                    ],
                )?,
                fields(
                    s,
                    &[
                        ("cwd", s.get(c"appDir")?),
                        (
                            "env",
                            safe_env(
                                root(s)?,
                                &mut [
                                    s.get(c"nodePath")?,
                                    s.get(c"cacheDir")?,
                                    s.get(c"proxyEnv")?,
                                ],
                            )?,
                        ),
                        ("timeout", num(s, 30000.)?),
                    ],
                )?,
                "runtime_smoke_test_failed",
                "qwen runtime smoke test failed",
            )
        })?;
        let work = then(work, ctx, |s, _| {
            io(s, c"unlinkSync", &[s.get(c"archive")?])?;
            let target = s.get(c"targetDir")?;
            if io(s, c"existsSync", &[target])?.truthy()? {
                io(
                    s,
                    c"renameSync",
                    &[
                        target,
                        cat(s, &[target, text(s, ".invalid-")?, date_now(s)?])?,
                    ],
                )?;
            }
            io(s, c"renameSync", &[s.get(c"stage")?, target])?;
            activate(s)?;
            runtime(s, s.get(c"versionKey")?)
        })?;
        finish(work, ctx, |s, _| {
            let stage = s.get(c"stage")?;
            if stage.truthy()? && io(s, c"existsSync", &[stage])?.truthy()? {
                io(
                    s,
                    c"rmSync",
                    &[
                        stage,
                        fields(
                            s,
                            &[("recursive", flag(s, true)?), ("force", flag(s, true)?)],
                        )?,
                    ],
                )?;
            }
            s.catch(|| io(s, c"closeSync", &[s.get(c"lock")?]))?;
            unlink(s, s.get(c"lockFile")?)?;
            undef(s)
        })
    })
}
fn install(s: L<'_>) -> Result<L<'_>> {
    async_result(s, || {
        let pending = s.get(c"installPromise")?;
        if pending.truthy()? {
            return Ok(pending);
        }
        s.set(c"lastError", null(s)?)?;
        s.set(c"progress", null(s)?)?;
        s.set(c"lifecycleState", text(s, "installing")?)?;
        let work = then(perform(s)?, s, |s, a| {
            s.set(c"lifecycleState", text(s, "idle")?)?;
            s.set(
                c"progress",
                fields(s, &[("stage", text(s, "complete")?), ("detail", null(s)?)])?,
            )?;
            Ok(a[0])
        })?;
        let work = recover(work, s, |s, a| {
            s.set(c"lifecycleState", text(s, "idle")?)?;
            s.set(c"progress", null(s)?)?;
            let e = safe_error(s, &mut [a[0], undef(s)?])?;
            s.set(c"lastError", e)?;
            s.catch(|| {
                let logger = s.get(c"log")?;
                let method = logger.get(c"error")?;
                if !method.nullish()? {
                    method.call(
                        logger,
                        &[text(s, "[multicc/qwen-audio] install failed")?, e],
                    )?;
                }
                undef(s)
            })?;
            Err(a[0].throw_error())
        })?;
        let work = finish(work, s, |s, _| {
            s.set(c"installPromise", null(s)?)?;
            undef(s)
        })?;
        s.set(c"installPromise", work)?;
        Ok(work)
    })
}
fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let o = default_object(a[0])?;
    let root_dir = o.get(c"runtimeRoot")?;
    if !root_dir.truthy()? || !call(p.get(c"path")?, c"isAbsolute", &[root_dir])?.truthy()? {
        return Err(p.type_error("qwen audio installer requires an absolute runtimeRoot"));
    }
    let key = platform(p, &mut [o.get(c"platform")?, o.get(c"arch")?])?;
    let artifact = coalesce(p.get(c"artifacts")?.get_key(key)?, null(p)?)?;
    let s = fields(
        p,
        &[
            ("ports", p),
            ("runtimeRoot", root_dir),
            ("key", key),
            ("artifact", artifact),
            (
                "versionKey",
                cat(p, &[text(p, "qwen-1.1.1-node-24.15.0-")?, key])?,
            ),
            ("installPromise", null(p)?),
            ("lifecycleState", text(p, "idle")?),
            ("progress", null(p)?),
            ("lastError", null(p)?),
        ],
    )?;
    for (k, name) in [
        (c"versionsDir", "versions"),
        (c"activeFile", "active.json"),
        (c"lockFile", ".install.lock"),
        (c"cacheDir", "npm-cache"),
    ] {
        s.set(k, child(s, root_dir, name)?)?;
    }
    s.set(
        c"targetDir",
        path(s, &[s.get(c"versionsDir")?, s.get(c"versionKey")?])?,
    )?;
    for (k, default) in [
        (c"fetchImpl", p.get(c"outboundFetch")?),
        (c"run", p.get(c"commandPromise")?),
        (c"childProxyEnv", p.get(c"getChildProxyEnv")?),
        (c"now", function(p, "now", 0, 0, |p, _| iso(date_now(p)?))?),
        (c"log", p.global()?.get(c"console")?),
    ] {
        s.set(k, with_default(o.get(k)?, default)?)?;
    }
    frozen(methods(
        s,
        &[
            ("install", 0, |s, _| install(s)),
            ("resolveInstalled", 0, |s, _| resolve(s)),
            ("status", 0, |s, _| status(s)),
            ("startInstall", 0, |s, _| {
                let pending = install(s)?;
                recover(pending, s, |s, _| undef(s))?;
                status(s)
            }),
            ("waitForInstall", 0, |s, _| {
                let pending = s.get(c"installPromise")?;
                if pending.truthy()? {
                    Ok(pending)
                } else {
                    resolved(resolve(s)?)
                }
            }),
        ],
    )?)
}
#[napi]
pub fn qwen_audio_installer_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let artifacts = obj(p)?;
    for (key, digest) in ARTIFACTS {
        artifacts.set_key(
            text(p, key)?,
            frozen(fields(
                p,
                &[
                    ("file", text(p, &format!("node-v{NODE}-{key}.tar.gz"))?),
                    ("sha256", text(p, digest)?),
                ],
            )?)?,
        )?;
    }
    p.set(c"artifacts", frozen(artifacts)?)?;
    let api = defaulted_methods(
        p,
        &[
            ("createQwenAudioInstaller", 0, 1, create),
            ("downloadFile", 2, 3, download),
            ("downloadWithRetry", 2, 3, retry),
            ("platformKey", 0, 2, platform),
            ("safeError", 1, 2, safe_error),
            ("safeChildEnv", 2, 3, safe_env),
            ("sha256File", 1, 1, sha),
        ],
    )?;
    for (k, v) in [
        ("QWEN_AUDIO_PACKAGE", PACKAGE),
        ("QWEN_AUDIO_PACKAGE_VERSION", VERSION),
        ("QWEN_AUDIO_PACKAGE_INTEGRITY", INTEGRITY),
        ("QWEN_AUDIO_NODE_VERSION", NODE),
    ] {
        api.set_key(text(p, k)?, text(p, v)?)?;
    }
    api.set(c"INSTALL_SCHEMA_VERSION", num(p, 1.)?)?;
    api.set(c"NODE_ARTIFACTS", artifacts)?;
    Ok(api.raw())
}
