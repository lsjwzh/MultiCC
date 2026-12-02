use super::*;

pub(super) mod devices;
pub(super) mod fcm;
pub(super) mod orphans;

fn option<'a>(
    options: L<'a>,
    name: &CStr,
    default: impl FnOnce() -> Result<L<'a>>,
) -> Result<L<'a>> {
    let value = options.get(name)?;
    if value.undefined()? {
        default()
    } else {
        Ok(value)
    }
}

fn env_var<'a>(p: L<'a>, name: &CStr) -> Result<L<'a>> {
    process(p)?.get(c"env")?.get(name)
}

fn clock(p: L<'_>) -> Result<L<'_>> {
    p.global()?.get(c"Date")?.get(c"now")
}

fn home(p: L<'_>) -> Result<L<'_>> {
    call(require(p, "node:os")?, c"homedir", &[])
}

fn apply<'a>(f: L<'a>, args: &[L<'a>]) -> Result<L<'a>> {
    f.call_plain(args)
}

pub(super) fn error_persister<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let options = a[0];
    let append = options.get(c"appendChatMessage")?;
    let time = option(options, c"now", || clock(p))?;
    let window = option(options, c"windowMs", || num(p, 10000.))?;
    let logger = option(options, c"logger", || p.global()?.get(c"console"))?;
    let state = state(p, &[("window", window), ("logger", logger)])?;
    let expired = function(window, "expired", 2, 2, |window, a| {
        flag(window, a[0].number()? - a[1].number()? > window.number()?)
    })?;
    let message = function(p, "message", 1, 1, |p, a| {
        string(coalesce(a[0].get(c"error")?, text(p, "")?)?)
    })?;
    let key = function(p, "key", 2, 2, |p, a| cat(p, &[a[0], text(p, "\n")?, a[1]]))?;
    let id = function(p, "id", 2, 2, |p, a| {
        let input = cat(p, &[a[0], text(p, "\n")?, a[1]])?;
        let hash = call(
            require(p, "node:crypto")?,
            c"createHash",
            &[text(p, "sha1")?],
        )?;
        let digest = call(
            call(hash, c"update", &[input])?,
            c"digest",
            &[text(p, "hex")?],
        )?;
        cat(p, &[text(p, "err-")?, slice(digest, 0., Some(16.))?])
    })?;
    let observe = function(p, "observe", 2, 2, |p, a| {
        let saved = a[0];
        let failed = a[1];
        if saved.truthy()? && callable(saved.get(c"then")?)? {
            let accepted = function(failed, "", 1, 1, |failed, a| {
                if a[0].is_false()? {
                    apply(failed, &[error_value(failed, "append rejected")?])?;
                }
                undef(failed)
            })?;
            call(saved, c"then", &[accepted, failed])?;
        } else if saved.is_false()? {
            apply(failed, &[error_value(p, "append rejected")?])?;
        }
        undef(p)
    })?;
    let warn = function(state, "warn", 2, 2, |state, a| {
        let cause = a[1];
        let message = if cause.truthy()? && cause.get(c"message")?.truthy()? {
            cause.get(c"message")?
        } else {
            string(cause)?
        };
        state.catch(|| {
            optional_call(
                state.get(c"logger")?,
                c"warn",
                &[
                    text(state, "chat_error_persist_failed")?,
                    fields(state, &[("sessionId", a[0]), ("message", message)])?,
                ],
            )
        })?;
        undef(state)
    })?;
    call(
        native(p)?,
        c"chatErrorPersister",
        &[fields(
            p,
            &[
                ("recent", map(p)?),
                ("append", append),
                (
                    "now",
                    function(time, "now", 0, 0, |time, _| apply(time, &[]))?,
                ),
                ("expired", expired),
                ("message", message),
                ("key", key),
                ("id", id),
                ("observe", observe),
                ("warn", warn),
            ],
        )?],
    )
}

pub(super) const RUNTIME_TTL_DAYS: f64 = 14.;

fn runtime_root<'a>(p: L<'a>, root: L<'a>) -> Result<L<'a>> {
    if root.truthy()? {
        string(root)
    } else {
        join_path(p, &[home(p)?, text(p, ".multicc")?])
    }
}

pub(super) fn runtime_sweeper<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let options = default_object(a[0])?;
    let path = require(p, "node:path")?;
    let root = options.get(c"homesRoot")?;
    let fs = option(options, c"fsImpl", || require(p, "node:fs"))?;
    let time = option(options, c"now", || clock(p))?;
    let ttl = option(options, c"ttlDays", || num(p, RUNTIME_TTL_DAYS))?;
    let log = option(options, c"log", || p.global()?.get(c"console")?.get(c"log"))?;
    let root = runtime_root(p, root)?;
    call(
        native(p)?,
        c"runtimeHomeSweeper",
        &[
            fields(
                p,
                &[
                    ("path", path),
                    (
                        "now",
                        function(time, "now", 0, 0, |time, _| apply(time, &[]))?,
                    ),
                    ("log", function(log, "log", 1, 1, |log, a| apply(log, a))?),
                    ("join", path.get(c"join")?),
                    (
                        "stat",
                        function(fs, "stat", 1, 1, |fs, a| call(fs, c"lstatSync", a))?,
                    ),
                    (
                        "list",
                        function(fs, "list", 1, 1, |fs, a| call(fs, c"readdirSync", a))?,
                    ),
                    (
                        "remove",
                        function(fs, "remove", 1, 1, |fs, a| {
                            let options = fields(
                                fs,
                                &[("recursive", flag(fs, true)?), ("force", flag(fs, true)?)],
                            )?;
                            call(fs, c"rmSync", &[a[0], options])
                        })?,
                    ),
                    (
                        "newer",
                        function(p, "newer", 2, 2, |p, a| {
                            flag(p, a[0].number()? > a[1].number()?)
                        })?,
                    ),
                    (
                        "recent",
                        function(p, "recent", 2, 2, |p, a| {
                            flag(p, a[0].number()? >= a[1].number()?)
                        })?,
                    ),
                ],
            )?,
            root,
            ttl,
        ],
    )
}

pub(super) fn start_runtime_sweep<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    use crate::runtime_homes::{bounded_root, runtime_home_ttl, sweep_async};
    let options = a[0];
    let raw = options.get(c"homesRoot")?;
    let days = option(options, c"ttlDays", || num(p, RUNTIME_TTL_DAYS))?;
    let track = a[0].get(c"trackTimer")?;
    let log = option(options, c"log", || p.global()?.get(c"console")?.get(c"log"))?;
    let root = bounded_root(require(p, "node:path")?, runtime_root(p, raw)?)?;
    let ttl = runtime_home_ttl(days.explicit_number()?);
    let ctx = fields(p, &[("root", root), ("log", log)])?;
    let sweep = function(ctx, "sweep", 0, 0, move |p, _| {
        if ttl <= 0. {
            return num(p, 0.);
        }
        let root = p.get(c"root")?;
        let job = sweep_async(root, date_now(p)?.number()? - ttl)?;
        let completed = then(job, p, |p, a| {
            let removed = a[0];
            if removed.truthy()? {
                let message = cat(
                    p,
                    &[
                        text(p, "[multicc/runtime-homes] cleaned up ")?,
                        removed,
                        text(p, " stale CLI session home(s) under ")?,
                        p.get(c"root")?,
                    ],
                )?;
                apply(p.get(c"log")?, &[message])?;
            }
            Ok(removed)
        })?;
        recover(completed, p, |p, a| {
            let console = p.global()?.get(c"console")?;
            call(
                console,
                c"warn",
                &[text(p, "[multicc/runtime-homes] cleanup failed:")?, a[0]],
            )?;
            num(p, 0.)
        })
    })?;
    call(
        native(p)?,
        c"hostStartRuntimeHomeSweep",
        &[sweep, p.global()?.get(c"setInterval")?, track],
    )
}

pub(super) fn upload_policy<'a>(p: L<'a>) -> Result<L<'a>> {
    let limits = fields(
        p,
        &[
            ("fileSize", num(p, 25. * 1024. * 1024.)?),
            ("files", num(p, 1.)?),
            ("fields", num(p, 0.)?),
            // Busboy reaches the parts limit on the second part.
            ("parts", num(p, 2.)?),
            ("fieldNameSize", num(p, 64.)?),
            ("headerPairs", num(p, 100.)?),
            ("maxActive", num(p, 4.)?),
            ("tempFiles", num(p, 200.)?),
            ("tempBytes", num(p, 512. * 1024. * 1024.)?),
        ],
    )?
    .freeze()?;
    let error_type = define_error_ctor(p, c"UploadPolicyError", 3., Some(upload_error_ctor))?;
    let upload = fields(
        p,
        &[
            ("ErrorType", error_type),
            ("assign", binding(p)?.get(c"assignHostProperty")?),
        ],
    )?;
    let owner = state(p, &[("upload", upload), ("limits", limits)])?;
    let gate = function(owner, "createAdmissionGate", 1, 1, |p, a| {
        call(
            native(p)?,
            c"voiceUploadWrapper",
            &[p.get(c"upload")?, uploads_full(a[0])?],
        )
    })?;
    let suite = function(owner, "createUploadSuite", 0, 1, |p, a| {
        let options = default_object(a[0])?;
        let limits = p.get(c"limits")?;
        let multer = option(options, c"multerImpl", || require(p, "multer"))?;
        let size = option(options, c"fileSize", || limits.get(c"fileSize"))?;
        let max = option(options, c"maxActive", || limits.get(c"maxActive"))?;
        call(
            native(p)?,
            c"voiceUploadSuite",
            &[p.get(c"upload")?, multer, size, uploads_full(max)?],
        )
    })?;
    fields(
        p,
        &[
            ("UPLOAD_LIMITS", limits),
            ("UploadPolicyError", error_type),
            ("createAdmissionGate", gate),
            ("createUploadSuite", suite),
        ],
    )
}

fn uploads_full(max: L<'_>) -> Result<L<'_>> {
    function(max, "", 1, 1, |max, a| {
        flag(max, a[0].number()? >= max.number()?)
    })
}

unsafe extern "C" fn upload_error_ctor(
    env: sys::napi_env,
    info: sys::napi_callback_info,
) -> sys::napi_value {
    run_error_ctor::<3>(env, info, |p, a, proto| {
        let err = p.global()?.get(c"Error")?.construct(&[a[0]])?;
        call(
            p.global()?.get(c"Object")?,
            c"setPrototypeOf",
            &[err, proto],
        )?;
        err.set(c"name", text(p, "UploadPolicyError")?)?;
        err.set(c"code", a[1])?;
        err.set(c"status", a[2])?;
        Ok(err)
    })
}
