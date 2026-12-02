//! Voice SDK composition and download/process continuations.
use super::*;
fn b<'a>(p: L<'a>, key: &CStr) -> Result<L<'a>> {
    binding(p)?.get(key)
}
fn member<'a>(p: L<'a>, key: &CStr, method: &CStr) -> Result<L<'a>> {
    b(p, key)?.get(method)
}
fn path<'a>(p: L<'a>, suffix: &[&str]) -> Result<L<'a>> {
    let mut parts = vec![ports(p)?.get(c"moduleDir")?];
    for value in suffix {
        parts.push(text(p, value)?);
    }
    join_path(p, &parts)
}
pub(super) fn api<'a>(p: L<'a>, key: &str) -> Result<L<'a>> {
    let input = obj(p)?;
    let name = match key {
        "voiceGatewayProxy" => {
            input.set(c"addon", native(p)?)?;
            input.set(c"http", require(p, "node:http")?)?;
            input.set(c"Buffer", p.global()?.get(c"Buffer")?)?;
            c"voiceProxyHostApi"
        }
        "qwenAudioSupervisor" => {
            for (key, module) in [
                (c"crypto", "node:crypto"),
                (c"net", "node:net"),
                (c"path", "node:path"),
            ] {
                input.set(key, require(p, module)?)?;
            }
            input.set(c"process", process(p)?)?;
            input.set(c"spawn", require(p, "node:child_process")?.get(c"spawn")?)?;
            input.set(c"outboundFetch", member(p, c"outbound", c"outboundFetch")?)?;
            input.set(
                c"getChildProxyEnv",
                member(p, c"outbound", c"getChildProxyEnv")?,
            )?;
            input.set(c"domain", b(p, c"voiceGatewayDomain")?)?;
            input.set(
                c"ensurePrivateDir",
                member(p, c"runtimeSecurity", c"ensurePrivateDir")?,
            )?;
            input.set(
                c"frontendPromptDir",
                path(p, &["../voice/frontend-prompt"])?,
            )?;
            c"qwenAudioSupervisorApi"
        }
        "qwenAudioInstaller" => {
            input.set(c"fs", require(p, "node:fs")?)?;
            input.set(c"path", require(p, "node:path")?)?;
            input.set(c"process", process(p)?)?;
            input.set(
                c"commandPromise",
                function(p, "commandPromise", 2, 3, command)?,
            )?;
            input.set(c"archiveDigest", native(p)?.get(c"qwenAudioArchiveDigest")?)?;
            for key in [c"outboundFetch", c"getChildProxyEnv"] {
                input.set(key, member(p, c"outbound", key)?)?;
            }
            for key in [c"ensurePrivateDir", c"atomicWriteJson"] {
                input.set(key, member(p, c"runtimeSecurity", key)?)?;
            }
            c"qwenAudioInstallerApi"
        }
        "voiceRoutes" => {
            input.set(c"addon", native(p)?)?;
            input.set(
                c"mountVoiceHostRoute",
                member(p, c"voiceSettingsHost", c"mountVoiceHostRoute")?,
            )?;
            c"voiceRoutesApi"
        }
        "voiceHost" => {
            getter(input, "voice", p, |p, _| b(p, c"voiceConfig"))?;
            getter(input, "asrLocal", p, |p, _| b(p, c"asrLocal"))?;
            getter(input, "runtimeEnv", p, |p, _| process(p)?.get(c"env"))?;
            input.set(
                c"acpAgentPath",
                path(p, &["../voice/multicc-acp-agent.mjs"])?,
            )?;
            for (key, source, method) in [
                (c"mountVoiceRoutes", c"voiceRoutes", c"mountVoiceRoutes"),
                (
                    c"installer",
                    c"qwenAudioInstaller",
                    c"createQwenAudioInstaller",
                ),
                (
                    c"supervisor",
                    c"qwenAudioSupervisor",
                    c"createQwenAudioSupervisor",
                ),
                (
                    c"asrInstaller",
                    c"asrModelInstaller",
                    c"createAsrModelInstaller",
                ),
                (c"gateway", c"voiceGatewayHost", c"createVoiceGatewayHost"),
                (
                    c"registry",
                    c"voiceLaunchRegistry",
                    c"createVoiceLaunchRegistry",
                ),
                (
                    c"resolveCommander",
                    c"taskBoardCore",
                    c"resolveDirectoryCommander",
                ),
                (c"router", c"voiceRouter", c"createVoiceRouterProvisioner"),
                (c"runtime", c"voiceRuntimeHost", c"createVoiceRuntimeHost"),
                (
                    c"webProxy",
                    c"voiceGatewayProxy",
                    c"createVoiceGatewayWebProxy",
                ),
                (c"wireUpgrade", c"voiceGatewayProxy", c"wireUpgrade"),
                (
                    c"globalId",
                    c"voiceGatewayDomain",
                    c"GLOBAL_VOICE_GATEWAY_ID",
                ),
                (
                    c"legacyProjection",
                    c"voiceGatewayDomain",
                    c"legacyGatewayProjection",
                ),
            ] {
                input.set(key, member(p, source, method)?)?;
            }
            c"voiceHostApi"
        }
        "voiceCorrector" => {
            input.set(c"windows", native(p)?.get(c"HotwordWindows")?)?;
            input.set(
                c"loadPinyin",
                function(p, "loadPinyin", 0, 0, |p, _| {
                    require(p, "pinyin-pro")?.get(c"pinyin")
                })?,
            )?;
            c"voiceCorrectorApi"
        }
        "voiceMiner" => {
            input.set(c"corrector", b(p, c"voiceCorrector")?)?;
            input.set(c"list", native(p)?.get(c"voiceHotwordList")?)?;
            c"voiceMinerApi"
        }
        "voiceLearner" => {
            input.set(c"miner", b(p, c"voiceMiner")?)?;
            input.set(c"scan", native(p)?.get(c"voiceWordsScan")?)?;
            input.set(c"fs", require(p, "node:fs")?)?;
            input.set(
                c"atomicWriteJson",
                member(p, c"runtimeSecurity", c"atomicWriteJson")?,
            )?;
            input.set(c"basename", require(p, "node:path")?.get(c"basename")?)?;
            c"voiceLearnerApi"
        }
        "asrLocal" => {
            input.set(c"env", process(p)?.get(c"env")?)?;
            input.set(c"fs", require(p, "node:fs")?)?;
            input.set(c"path", require(p, "node:path")?)?;
            input.set(
                c"homedir",
                function(p, "homedir", 0, 0, |p, _| {
                    call(require(p, "node:os")?, c"homedir", &[])
                })?,
            )?;
            input.set(c"spawn", require(p, "node:child_process")?.get(c"spawn")?)?;
            input.set(
                c"loadSherpa",
                function(p, "loadSherpa", 0, 0, |p, _| require(p, "sherpa-onnx-node"))?,
            )?;
            input.set(
                c"correctWithHotwords",
                member(p, c"voiceCorrector", c"correctWithHotwords")?,
            )?;
            input.set(
                c"voiceConfig",
                function(p, "voiceConfig", 0, 0, |p, _| b(p, c"voiceConfig"))?,
            )?;
            c"asrLocalApi"
        }
        "voiceAsr" | "ttsService" => {
            input.set(c"env", process(p)?.get(c"env")?)?;
            input.set(c"WebSocket", require(p, "ws")?)?;
            if key == "ttsService" {
                input.set(c"https", require(p, "node:https")?)?;
                input.set(c"spawn", require(p, "node:child_process")?.get(c"spawn")?)?;
            }
            input.set(c"outboundAgent", member(p, c"outbound", c"outboundAgent")?)?;
            if key == "voiceAsr" {
                input.set(c"asrLocal", b(p, c"asrLocal")?)?;
                c"voiceAsrApi"
            } else {
                input.set(
                    c"getChildProxyEnv",
                    member(p, c"outbound", c"getChildProxyEnv")?,
                )?;
                input.set(c"policy", member(p, c"outbound", c"policy")?)?;
                c"ttsServiceApi"
            }
        }
        "voiceConfig" => {
            input.set(c"env", process(p)?.get(c"env")?)?;
            input.set(c"fs", require(p, "node:fs")?)?;
            input.set(
                c"atomicWriteJson",
                member(p, c"runtimeSecurity", c"atomicWriteJson")?,
            )?;
            input.set(
                c"paths",
                call(
                    b(p, c"appPaths")?,
                    c"createPaths",
                    &[fields(
                        p,
                        &[(
                            "dataDir",
                            process(p)?.get(c"env")?.get(c"MULTICC_DATA_DIR")?,
                        )],
                    )?],
                )?,
            )?;
            input.set(c"learner", b(p, c"voiceLearner")?)?;
            input.set(c"corrector", b(p, c"voiceCorrector")?)?;
            c"voiceConfigApi"
        }
        "voiceLaunchRegistry" => {
            input.set(
                c"isVoiceRouterRecord",
                member(p, c"voiceRouter", c"isVoiceRouterRecord")?,
            )?;
            c"voiceLaunchRegistryApi"
        }
        "voiceGatewayDomain" => {
            input.set(
                c"resolveDirectoryCommander",
                member(p, c"taskBoardCore", c"resolveDirectoryCommander")?,
            )?;
            c"voiceGatewayDomainApi"
        }
        "voiceGatewayHost" => {
            input.set(c"domain", b(p, c"voiceGatewayDomain")?)?;
            input.set(
                c"isLocalRequest",
                member(p, c"requestLocality", c"isLocalRequest")?,
            )?;
            input.set(
                c"acpAgentPath",
                path(p, &["..", "voice", "multicc-acp-agent.mjs"])?,
            )?;
            c"voiceGatewayHostApi"
        }
        "voiceRuntimeHost" | "voiceSettingsHost" => {
            input.set(
                c"isLocalRequest",
                member(p, c"requestLocality", c"isLocalRequest")?,
            )?;
            if key == "voiceRuntimeHost" {
                c"voiceRuntimeHostApi"
            } else {
                c"voiceSettingsHostApi"
            }
        }
        "asrModelInstaller" => {
            // Captured at factory time, just like the original destructuring imports.
            let stream = require(p, "node:stream")?;
            let owner = state(
                p,
                &[
                    ("Transform", stream.get(c"Transform")?),
                    ("Readable", stream.get(c"Readable")?),
                    (
                        "pipeline",
                        require(p, "node:stream/promises")?.get(c"pipeline")?,
                    ),
                ],
            )?;
            input.set(
                c"writeBody",
                function(owner, "writeBody", 6, 6, write_body)?,
            )?;
            c"asrModelInstallerApi"
        }
        "voiceRouter" => {
            return call(
                native(p)?,
                c"voiceRouterApi",
                &[
                    native(p)?,
                    function(p, "", 0, 1, |_, a| {
                        let options = default_object(a[0])?;
                        let out = obj(options)?;
                        for key in [c"records", c"mutate", c"runtimeRoot", c"cli", c"now"] {
                            out.set(key, options.get(key)?)?;
                        }
                        Ok(out)
                    })?,
                    function(p, "", 4, 5, router_projection)?,
                ],
            )
        }
        _ => return Err(napi::Error::from_reason("unknown voice port")),
    };
    factory(p, name, input)
}
fn command<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let options = default_object(a[2])?;
    let p = state(
        p,
        &[("command", a[0]), ("args", a[1]), ("options", options)],
    )?;
    promise(p, |p, a| {
        callbacks(p, a)?;
        let options = p.get(c"options")?;
        let opts = fields(
            p,
            &[
                ("timeout", or(options.get(c"timeout")?, num(p, 300000.)?)?),
                (
                    "maxBuffer",
                    or(options.get(c"maxBuffer")?, num(p, 4194304.)?)?,
                ),
            ],
        )?;
        opts.spread_from(options)?;
        let callback = function(p, "", 3, 3, |p, a| {
            if a[0].truthy()? {
                a[0].assign(c"stdout", a[1])?;
                a[0].assign(c"stderr", a[2])?;
                p.get(c"reject")?.call_plain(&[a[0]])
            } else {
                p.get(c"resolve")?.call_plain(&[fields(
                    p,
                    &[
                        ("stdout", or(a[1], text(p, "")?)?),
                        ("stderr", or(a[2], text(p, "")?)?),
                    ],
                )?])
            }
        })?;
        call(
            require(p, "node:child_process")?,
            c"execFile",
            &[p.get(c"command")?, p.get(c"args")?, opts, callback],
        )?;
        undef(p)
    })
}
fn write_body<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let owner = state(
        p,
        &[
            ("Readable", p.get(c"Readable")?),
            ("Transform", p.get(c"Transform")?),
            ("pipeline", p.get(c"pipeline")?),
            ("body", a[0]),
            ("part", a[1]),
            ("append", a[2]),
            ("onChunk", a[3]),
            ("controller", a[4]),
            ("idleTimeout", a[5]),
        ],
    )?;
    start_task(owner, |p, _| {
        let guard = timer(
            p,
            |p, _| call(p.get(c"controller")?, c"abort", &[]),
            p.get(c"idleTimeout")?,
        )?;
        p.set(c"guard", guard)?;
        unref(guard)?;
        let started = (|| {
            let source = call(p.get(c"Readable")?, c"fromWeb", &[p.get(c"body")?])?;
            let transform = function(p, "transform", 3, 3, |p, a| {
                let result = (|| {
                    p.get(c"onChunk")?.call_plain(&[a[0].get(c"length")?])?;
                    call(p.get(c"guard")?, c"refresh", &[])
                })();
                if let Err(error) = result {
                    let error = caught_value(p, error)?;
                    a[2].call_plain(&[error])?;
                    return undef(p);
                }
                a[2].call_plain(&[null(p)?, a[0]])?;
                undef(p)
            })?;
            let counter = p
                .get(c"Transform")?
                .construct(&[fields(p, &[("transform", transform)])?])?;
            let output = call(
                require(p, "node:fs")?,
                c"createWriteStream",
                &[
                    p.get(c"part")?,
                    fields(
                        p,
                        &[(
                            "flags",
                            text(
                                p,
                                if p.get(c"append")?.truthy()? {
                                    "a"
                                } else {
                                    "w"
                                },
                            )?,
                        )],
                    )?,
                ],
            )?;
            p.get(c"pipeline")?.call_plain(&[
                source,
                counter,
                output,
                fields(p, &[("signal", p.get(c"controller")?.get(c"signal")?)])?,
            ])
        })();
        match started {
            Ok(job) => await_into(
                p,
                job,
                |p, _| {
                    clear_timer(p, c"guard")?;
                    complete(p, undef(p)?)
                },
                |p, a| {
                    clear_timer(p, c"guard")?;
                    reject_task(p, a)
                },
            ),
            Err(error) => {
                let error = caught_value(p, error)?;
                clear_timer(p, c"guard")?;
                reject_task(p, &mut [error])
            }
        }
    })
}
fn router_projection<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let now = if a[4].undefined()? {
        function(p, "now", 0, 0, |p, _| {
            call(
                p.global()?.get(c"Date")?.construct(&[])?,
                c"toISOString",
                &[],
            )
        })?
    } else {
        a[4]
    };
    let root = if a[2].truthy()? {
        a[2]
    } else {
        call(process(p)?, c"cwd", &[])?
    };
    let cwd = join_path(p, &[string(root)?, text(p, "voice-router")?])?;
    let owner = state(p, &[("records", a[0]), ("now", now), ("cwd", cwd)])?;
    let out = fields(
        p,
        &[
            ("mutate", a[1]),
            ("cwd", cwd),
            ("cli", a[3]),
            (
                "now",
                function(owner, "now", 0, 0, |p, _| {
                    let now = p.get(c"now")?;
                    if !callable(now)? {
                        return Err(p.type_error("now is not a function"));
                    }
                    now.call_plain(&[])
                })?,
            ),
            (
                "lookup",
                function(owner, "lookup", 1, 1, |p, a| {
                    call(p.get(c"records")?, c"get", &[a[0]])
                })?,
            ),
            (
                "draftGet",
                function(owner, "draftGet", 2, 2, |_, a| {
                    draft_call(a[0], c"get", &[a[1]])
                })?,
            ),
            (
                "draftSet",
                function(owner, "draftSet", 3, 3, |_, a| {
                    draft_call(a[0], c"set", &[a[1], a[2]])
                })?,
            ),
            (
                "mkdir",
                function(owner, "mkdir", 0, 0, |p, _| {
                    call(
                        require(p, "node:fs")?,
                        c"mkdirSync",
                        &[p.get(c"cwd")?, fields(p, &[("recursive", flag(p, true)?)])?],
                    )
                })?,
            ),
        ],
    )?;
    Ok(out)
}

// These named JS callbacks are public error boundaries, including malformed
// transaction handles supplied by callers. Preserve their precise diagnostics.
fn draft_call<'a>(draft: L<'a>, key: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    let name = key.to_str().expect("static member");
    if draft.nullish()? {
        let value = if draft.undefined()? {
            "undefined"
        } else {
            "null"
        };
        return Err(draft.type_error(&format!(
            "Cannot read properties of {value} (reading '{name}')"
        )));
    }
    let method = draft.get(key)?;
    if !callable(method)? {
        return Err(draft.type_error(&format!("draft.{name} is not a function")));
    }
    method.call(draft, args)
}
