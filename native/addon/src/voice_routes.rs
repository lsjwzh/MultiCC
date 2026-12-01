//! STT orchestration over live SDK/Express values. Node retains upload admission,
//! sherpa buffers and web fetch constructors; these ports can disappear when their
//! native replacements support the same injected SDK and streaming contracts.
use crate::event_push_ports::util::*;
use napi_derive::napi;

fn readiness<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let d = default_object(a[0])?;
    let local = d.get(c"asrLocal")?;
    let installer = d.get(c"installer")?;
    let cfg = with_default(d.get(c"voiceCfg")?, obj(p)?)?;
    let streaming_status = d.get(c"streamingStatus")?;
    let download = if installer.truthy()? && callable(installer.get(c"status")?)? {
        call(installer, c"status", &[])?
    } else {
        null(p)?
    };
    let available = local.truthy()?
        && callable(local.get(c"isAvailable")?)?
        && call(local, c"isAvailable", &[])?.truthy()?;
    let mut streaming = obj(p)?;
    // Only the streaming probe is swallowed, not installer/local failures.
    match (|| {
        let v = streaming_status;
        let v = if callable(v)? { v.call_plain(&[])? } else { v };
        or(v, obj(p)?)
    })() {
        Ok(v) => streaming = v,
        Err(e) => {
            caught_value(p, e)?;
        }
    }
    let cloud =
        cfg.get(c"WHISPER_API_KEY")?.truthy()? || cfg.get(c"OPENROUTER_API_KEY")?.truthy()?;
    call(
        p.get(c"addon")?,
        c"voiceReadiness",
        &[flag(p, available)?, flag(p, cloud)?, streaming, download],
    )
}
fn report<'a>(s: L<'a>, method: &std::ffi::CStr, parts: &[L<'a>], extra: &[L<'a>]) -> Result<()> {
    let prefix = cat(
        s,
        &[
            text(s, "[multicc/stt][")?,
            s.get(c"reqId")?,
            text(s, "] ")?,
            cat(s, parts)?,
        ],
    )?;
    let mut args = vec![prefix];
    args.extend_from_slice(extra);
    call(s.get(c"log")?, method, &args)?;
    Ok(())
}
fn elapsed(s: L<'_>) -> Result<L<'_>> {
    num(s, date_now(s)?.number()? - s.get(c"t0")?.number()?)
}
fn cloud(s: L<'_>) -> Result<L<'_>> {
    let cfg = s.get(c"voice")?.get(c"cfg")?;
    let whisper_key = cfg.get(c"WHISPER_API_KEY")?;
    let key = if whisper_key.truthy()? {
        whisper_key
    } else {
        cfg.get(c"OPENROUTER_API_KEY")?
    };
    if !key.truthy()? {
        let options = fields(
            s,
            &[
                ("asrLocal", s.get(c"asrLocal")?),
                ("installer", s.get(c"asrModelInstaller")?),
                ("voiceCfg", cfg),
                (
                    "streamingStatus",
                    function(s, "streamingStatus", 0, 0, |s, _| {
                        call(s.get(c"voiceAsr")?, c"providerStatus", &[])
                    })?,
                ),
            ],
        )?;
        return send(
            s.get(c"res")?,
            Some(503),
            fields(
                s,
                &[
                    (
                        "error",
                        text(
                            s,
                            "本地 ASR 未就绪，且 WHISPER_API_KEY 或 OPENROUTER_API_KEY 未设置",
                        )?,
                    ),
                    (
                        "code",
                        s.get(c"ports")?.get(c"addon")?.get(c"VOICE_NOT_READY")?,
                    ),
                    ("readiness", readiness(s.get(c"ports")?, &mut [options])?),
                ],
            )?,
        );
    }
    report(
        s,
        c"log",
        &[
            text(s, "Forwarding to ")?,
            cfg.get(c"WHISPER_BASE_URL")?,
            text(s, "/audio/transcriptions (model: ")?,
            cfg.get(c"WHISPER_MODEL")?,
            text(s, ")")?,
        ],
        &[],
    )?;
    s.set(c"t0", date_now(s)?)?;
    let abort = s.global()?.get(c"AbortController")?.construct(&[])?;
    s.set(c"abort", abort)?;
    let timer = s.global()?.get(c"setTimeout")?.call_plain(&[
        function(abort, "abort", 0, 0, |a, _| call(a, c"abort", &[]))?,
        num(s, 30000.)?,
    ])?;
    s.set(c"timer", timer)?;
    let work = async_result(s, || {
        let file = s.get(c"file")?;
        let form = s.get(c"FormDataCtor")?.construct(&[])?;
        let blob = s.get(c"BlobCtor")?.construct(&[
            array_of(s, &[file.get(c"buffer")?])?,
            fields(
                s,
                &[("type", or(file.get(c"mimetype")?, text(s, "audio/webm")?)?)],
            )?,
        ])?;
        call(
            form,
            c"append",
            &[
                text(s, "file")?,
                blob,
                or(file.get(c"originalname")?, text(s, "audio.webm")?)?,
            ],
        )?;
        call(
            form,
            c"append",
            &[text(s, "model")?, cfg.get(c"WHISPER_MODEL")?],
        )?;
        if cfg.get(c"WHISPER_LANGUAGE")?.truthy()? {
            call(
                form,
                c"append",
                &[text(s, "language")?, cfg.get(c"WHISPER_LANGUAGE")?],
            )?;
        }
        let prompt = s.get(c"buildWhisperPrompt")?.call_plain(&[])?;
        if prompt.truthy()? {
            call(form, c"append", &[text(s, "prompt")?, prompt])?;
            report(
                s,
                c"log",
                &[
                    text(s, "Whisper prompt (")?,
                    prompt.get(c"length")?,
                    text(s, " chars): ")?,
                    slice(prompt, 0., Some(120.))?,
                    text(s, "...")?,
                ],
                &[],
            )?;
        }
        s.get(c"fetchImpl")?.call_plain(&[
            cat(
                s,
                &[
                    cfg.get(c"WHISPER_BASE_URL")?,
                    text(s, "/audio/transcriptions")?,
                ],
            )?,
            fields(
                s,
                &[
                    ("method", text(s, "POST")?),
                    (
                        "headers",
                        fields(
                            s,
                            &[("Authorization", cat(s, &[text(s, "Bearer ")?, key])?)],
                        )?,
                    ),
                    ("body", form),
                    ("signal", abort.get(c"signal")?),
                ],
            )?,
        ])
    })?;
    let work = then(work, s, |s, a| {
        let response = a[0];
        if !response.get(c"ok")?.truthy()? {
            s.set(c"status", response.get(c"status")?)?;
            return then(call(response, c"text", &[])?, s, |s, a| {
                report(
                    s,
                    c"error",
                    &[
                        text(s, "Whisper API error ")?,
                        s.get(c"status")?,
                        text(s, ": ")?,
                        slice(a[0], 0., Some(300.))?,
                    ],
                    &[],
                )?;
                send(
                    s.get(c"res")?,
                    Some(502),
                    fields(
                        s,
                        &[(
                            "error",
                            cat(
                                s,
                                &[
                                    text(s, "Whisper API ")?,
                                    s.get(c"status")?,
                                    text(s, ": ")?,
                                    slice(a[0], 0., Some(200.))?,
                                ],
                            )?,
                        )],
                    )?,
                )
            });
        }
        then(call(response, c"json", &[])?, s, |s, a| {
            let duration = elapsed(s)?;
            report(
                s,
                c"log",
                &[
                    text(s, "Success in ")?,
                    duration,
                    text(s, "ms, text length: ")?,
                    or(a[0].get(c"text")?, text(s, "")?)?.get(c"length")?,
                ],
                &[],
            )?;
            send(
                s.get(c"res")?,
                None,
                fields(
                    s,
                    &[
                        ("text", or(a[0].get(c"text")?, text(s, "")?)?),
                        ("duration_ms", duration),
                        ("engine", text(s, "cloud")?),
                    ],
                )?,
            )?;
            undef(s)
        })
    })?;
    let work = recover(work, s, |s, a| {
        let duration = elapsed(s)?;
        let message = if a[0].get(c"name")?.is_string("AbortError")? {
            text(s, "云端 Whisper 超时（30s）")?
        } else {
            a[0].get(c"message")?
        };
        report(
            s,
            c"error",
            &[text(s, "Error after ")?, duration, text(s, "ms:")?],
            &[message],
        )?;
        send(s.get(c"res")?, Some(500), fields(s, &[("error", message)])?)?;
        undef(s)
    })?;
    call(
        work,
        c"finally",
        &[function(s, "clearFetchTimeout", 0, 0, |s, _| {
            s.global()?
                .get(c"clearTimeout")?
                .call_plain(&[s.get(c"timer")?])
        })?],
    )
}
fn handle<'a>(ctx: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(ctx, || {
        let s = copy(ctx, &[("res", a[1]), ("file", a[0].get(c"file")?)])?;
        let request_time = date_now(s)?;
        let random = call(
            call(s.global()?.get(c"Math")?, c"random", &[])?,
            c"toString",
            &[num(s, 36.)?],
        )?;
        s.set(
            c"reqId",
            cat(
                s,
                &[
                    text(s, "stt_")?,
                    request_time,
                    text(s, "_")?,
                    slice(random, 2., Some(6.))?,
                ],
            )?,
        )?;
        report(s, c"log", &[text(s, "POST /api/voice/stt received")?], &[])?;
        let file = s.get(c"file")?;
        if !file.truthy()? {
            return error(a[1], 400, "未收到音频文件", false);
        }
        report(
            s,
            c"log",
            &[
                text(s, "File: ")?,
                file.get(c"originalname")?,
                text(s, ", size: ")?,
                file.get(c"size")?,
                text(s, ", mime: ")?,
                file.get(c"mimetype")?,
            ],
            &[],
        )?;
        let local = s.get(c"asrLocal")?;
        if !call(local, c"isAvailable", &[])?.truthy()? {
            return cloud(s);
        }
        let work = async_result(s, || {
            call(
                local,
                c"transcribeBuffer",
                &[file.get(c"buffer")?, file.get(c"mimetype")?],
            )
        })?;
        let work = then(work, s, |s, a| {
            let r = a[0];
            report(
                s,
                c"log",
                &[
                    text(s, "Local ASR ok in ")?,
                    r.get(c"ms")?,
                    text(s, "ms (decode ")?,
                    r.get(c"decodeMs")?,
                    text(s, "ms + infer ")?,
                    r.get(c"inferMs")?,
                    text(s, "ms, audio ")?,
                    call(r.get(c"audioSec")?, c"toFixed", &[num(s, 1.)?])?,
                    text(s, "s), text length: ")?,
                    r.get(c"text")?.get(c"length")?,
                ],
                &[],
            )?;
            send(
                s.get(c"res")?,
                None,
                fields(
                    s,
                    &[
                        ("text", r.get(c"text")?),
                        ("duration_ms", r.get(c"ms")?),
                        ("engine", text(s, "local")?),
                    ],
                )?,
            )
        })?;
        recover(work, s, |s, a| {
            report(
                s,
                c"error",
                &[text(s, "Local ASR failed, falling back to cloud:")?],
                &[a[0].get(c"message")?],
            )?;
            cloud(s)
        })
    })
}
fn mount<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let app = a[0];
    let d = default_object(a[1])?;
    for k in [c"get", c"post", c"delete"] {
        if !app.truthy()? || !callable(app.optional(k)?)? {
            return Err(p.type_error("voice routes require an Express-compatible app"));
        }
    }
    if !callable(d.get(c"uploadVoice")?)? {
        return Err(p.type_error("voice routes require uploadVoice middleware"));
    }
    if !d.get(c"voice")?.truthy()? || !d.get(c"voice")?.get(c"cfg")?.truthy()? {
        return Err(p.type_error("voice routes require voice service"));
    }
    for (service, keys, msg) in [
        (
            c"asrLocal",
            &[c"isAvailable"][..],
            "voice routes require local ASR service",
        ),
        (
            c"asrModelInstaller",
            &[c"status", c"start", c"cancel"][..],
            "voice routes require the local ASR model installer",
        ),
        (
            c"voiceAsr",
            &[c"providerStatus"][..],
            "voice routes require streaming ASR service",
        ),
    ] {
        let v = d.get(service)?;
        for k in keys {
            if !v.truthy()? || !callable(v.get(k)?)? {
                return Err(p.type_error(msg));
            }
        }
    }
    let ctx = pick(
        d,
        &[c"voice", c"asrLocal", c"asrModelInstaller", c"voiceAsr"],
    )?;
    ctx.set(c"ports", p)?;
    ctx.set(
        c"buildWhisperPrompt",
        d.get(c"voice")?.get(c"buildWhisperPrompt")?,
    )?;
    for (key, global) in [
        (c"fetchImpl", c"fetch"),
        (c"FormDataCtor", c"FormData"),
        (c"BlobCtor", c"Blob"),
        (c"log", c"console"),
    ] {
        ctx.set(key, with_default(d.get(key)?, p.global()?.get(global)?)?)?;
    }
    call(
        app,
        c"post",
        &[
            text(p, "/api/voice/stt")?,
            d.get(c"uploadVoice")?,
            function(ctx, "stt", 2, 2, handle)?,
        ],
    )?;
    let host = p.get(c"mountVoiceHostRoute")?.call_plain(&[app, d])?;
    methods(
        host,
        &[("getConsistency", 0, |h, _| call(h, c"getConsistency", &[]))],
    )
}
#[napi]
pub fn voice_routes_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(defaulted_methods(
        p,
        &[
            ("mountVoiceRoutes", 1, 2, mount),
            ("voiceReadiness", 0, 1, readiness),
        ],
    )?
    .raw())
}
