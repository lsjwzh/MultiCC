//! Assemble the Qwen sidecar, gateway, ASR installer and WebSocket proxy using
//! the server's live ports. Boot reconciliation runs after legacy migration.
use crate::event_push_ports::util::*;
use napi_derive::napi;
use std::ffi::CStr;

const MODEL: &str = "qwen-audio-3.0-realtime-plus";
const VOICE: &str = "longanqian";
const BASE_URL: &str = "wss://dashscope.aliyuncs.com/api-ws/v1/realtime";

fn config<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let file = s.get(c"readEnvFile")?.call_plain(&[])?;
    let env = s.get(c"runtimeEnv")?;
    let choose = |keys: &[&CStr], fallback: &str| -> Result<L<'a>> {
        for key in keys {
            for source in [file, env] {
                let value = source.get(key)?;
                if value.truthy()? {
                    return Ok(value);
                }
            }
        }
        text(s, fallback)
    };
    fields(
        s,
        &[
            (
                "apiKey",
                choose(&[c"QWEN_AUDIO_DASHSCOPE_API_KEY", c"DASHSCOPE_API_KEY"], "")?,
            ),
            ("model", choose(&[c"QWEN_AUDIO_REALTIME_MODEL"], MODEL)?),
            ("voice", choose(&[c"QWEN_AUDIO_REALTIME_VOICE"], VOICE)?),
            (
                "baseUrl",
                choose(&[c"QWEN_AUDIO_REALTIME_BASE_URL"], BASE_URL)?,
            ),
        ],
    )
}

fn prepare_boot<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let records = s.get(c"records")?;
    let router = s.get(c"router")?;
    let ports = s.get(c"ports")?;
    let existing = call(s.get(c"supervisor")?, c"hasGlobalGateway", &[])?.truthy()?;
    let (reason, enabled, created) = if existing {
        let record = get(records, ports.get(c"globalId")?)?;
        (
            "global_exists",
            record.optional(c"enabled")?.is_true()?,
            None,
        )
    } else if length(ports.get(c"legacyProjection")?.call_plain(&[records])?)? == 0 {
        ("no_legacy", false, None)
    } else {
        let result = call(s.get(c"gatewayService")?, c"ensureGlobal", &[obj(s)?])?;
        (
            "migrated",
            result
                .optional(c"record")?
                .optional(c"enabled")?
                .is_true()?,
            Some(result.optional(c"created")?.truthy()?),
        )
    };
    if enabled {
        call(router, c"ensure", &[])?;
    }
    let report = fields(
        s,
        &[
            ("migrated", flag(s, created.is_some())?),
            ("reason", text(s, reason)?),
            ("enabled", flag(s, enabled)?),
        ],
    )?;
    if let Some(created) = created {
        report.set(c"created", flag(s, created)?)?;
    }
    Ok(report)
}
fn configure_boot<'a>(p: L<'a>, voice: L<'a>, installer: L<'a>, log: L<'a>) -> Result<()> {
    if voice.get(c"autoHotwordsEnabled")?.truthy()? {
        let hotwords = voice.get(c"autoHotwords")?;
        if hotwords.truthy()? {
            if let Err(error) = call(hotwords, c"start", &[]) {
                let message = caught_value(p, error)?.get(c"message")?;
                call(
                    log,
                    c"error",
                    &[text(p, "[multicc/hotwords] start failed:")?, message],
                )?;
            }
        }
    }
    let later = function(installer, "downloadIfNeeded", 0, 0, |i, _| {
        i.catch(|| call(i, c"maybeAutoDownload", &[]))?;
        undef(i)
    })?;
    let timer = p
        .global()?
        .get(c"setTimeout")?
        .call_plain(&[later, num(p, 8000.)?])?;
    if timer.get(c"unref")?.truthy()? {
        call(timer, c"unref", &[])?;
    }
    Ok(())
}
fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let o = default_object(a[0])?;
    let default_port = |name: &CStr| -> Result<L<'a>> {
        let value = o.get(name)?;
        if value.undefined()? {
            p.get(name)
        } else {
            Ok(value)
        }
    };
    let voice = default_port(c"voice")?;
    let asr = default_port(c"asrLocal")?;
    let env = default_port(c"runtimeEnv")?;
    for (key, message) in [
        (c"readEnvFile", "voice host requires readEnvFile"),
        (c"getBaseUrl", "voice host requires getBaseUrl"),
    ] {
        if !callable(o.get(key)?)? {
            return Err(p.type_error(message));
        }
    }
    let log = with_default(o.get(c"log")?, p.global()?.get(c"console")?)?;
    let app = o.get(c"app")?;
    let records = o.get(c"records")?;
    let directories = o.get(c"directories")?;
    let persistence = o.get(c"sessionPersistence")?;
    let get_base = o.get(c"getBaseUrl")?;
    let root = o.get(c"runtimeRoot")?;
    let installer = p
        .get(c"installer")?
        .call_plain(&[fields(p, &[("runtimeRoot", root), ("log", log)])?])?;
    let qwen = fields(
        p,
        &[("runtimeEnv", env), ("readEnvFile", o.get(c"readEnvFile")?)],
    )?;
    let supervisor = p.get(c"supervisor")?.call_plain(&[fields(
        p,
        &[
            ("records", records),
            ("directories", directories),
            ("installer", installer),
            (
                "getConfig",
                function(qwen, "getQwenAudioConfig", 0, 0, config)?,
            ),
            ("getBaseUrl", get_base),
            ("acpAgentPath", default_port(c"acpAgentPath")?),
            ("log", log),
        ],
    )?])?;
    let auto = with_default(o.get(c"autoDownloadAsrModels")?, flag(p, false)?)?;
    let asr_installer = p.get(c"asrInstaller")?.call_plain(&[fields(
        p,
        &[("asrLocal", asr), ("log", log), ("autoDownload", auto)],
    )?])?;
    let opts = pick(
        o,
        &[
            c"uploadVoice",
            c"voiceAsr",
            c"ttsService",
            c"readEnvFile",
            c"writeEnvFile",
            c"getAuxQueue",
            c"reportFailure",
        ],
    )?;
    let opts = copy(
        opts,
        &[
            ("voice", voice),
            ("asrLocal", asr),
            ("asrModelInstaller", asr_installer),
            ("runtimeEnv", env),
            (
                "getQwenAudioRuntimeStatus",
                function(installer, "getQwenAudioRuntimeStatus", 0, 0, |i, _| {
                    call(i, c"status", &[])
                })?,
            ),
            (
                "onQwenAudioConfigChanged",
                function(supervisor, "onQwenAudioConfigChanged", 0, 0, |s, _| {
                    call(s, c"restartAll", &[])
                })?,
            ),
        ],
    )?;
    p.get(c"mountVoiceRoutes")?.call_plain(&[app, opts])?;
    let gateway = p.get(c"gateway")?.call_plain(&[fields(
        p,
        &[
            ("records", records),
            ("directories", directories),
            ("sessionPersistence", persistence),
            ("getBaseUrl", get_base),
            ("runtime", supervisor),
        ],
    )?])?;
    call(gateway, c"mountRoutes", &[app])?;
    let registry = p.get(c"registry")?.call_plain(&[fields(
        p,
        &[
            ("records", records),
            ("directories", directories),
            ("resolveCommander", p.get(c"resolveCommander")?),
        ],
    )?])?;
    let mutate = function(persistence, "mutate", 2, 2, |s, a| call(s, c"mutate", a))?;
    let router = p.get(c"router")?.call_plain(&[fields(
        p,
        &[
            ("records", records),
            ("mutate", mutate),
            ("runtimeRoot", root),
        ],
    )?])?;
    let service = gateway.get(c"service")?;
    let runtime = p.get(c"runtime")?.call_plain(&[fields(
        p,
        &[
            ("service", service),
            ("launchRegistry", registry),
            ("voiceRouter", router),
            ("runtime", supervisor),
            ("getBaseUrl", get_base),
            ("log", log),
            ("installer", installer),
            ("supervisor", supervisor),
        ],
    )?])?;
    call(runtime, c"mountRoutes", &[app])?;
    let proxy = p
        .get(c"webProxy")?
        .call_plain(&[fields(p, &[("runtime", supervisor), ("log", log)])?])?;
    call(proxy, c"mountRoutes", &[app])?;
    p.get(c"wireUpgrade")?
        .call_plain(&[o.get(c"server")?, o.get(c"wss")?, proxy])?;
    let boot = fields(
        p,
        &[
            ("ports", p),
            ("records", records),
            ("router", router),
            ("supervisor", supervisor),
            ("gatewayService", service),
        ],
    )?;
    if auto.truthy()? {
        configure_boot(p, voice, asr_installer, log)?;
    }
    fields(
        p,
        &[
            ("installer", installer),
            ("asrModelInstaller", asr_installer),
            ("launchRegistry", registry),
            ("voiceRouter", router),
            ("supervisor", supervisor),
            ("webProxy", proxy),
            (
                "prepareBoot",
                function(boot, "prepareBoot", 0, 0, prepare_boot)?,
            ),
            (
                "reconcileAll",
                function(supervisor, "reconcileAll", 0, 0, |s, _| {
                    call(s, c"reconcileAll", &[])
                })?,
            ),
        ],
    )?
    .freeze()
}
#[napi]
pub fn voice_host_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(fields(
        p,
        &[
            ("DEFAULT_MODEL", text(p, MODEL)?),
            ("DEFAULT_VOICE", text(p, VOICE)?),
            ("DEFAULT_BASE_URL", text(p, BASE_URL)?),
            (
                "createVoiceHost",
                function(p, "createVoiceHost", 0, 1, create)?,
            ),
        ],
    )?
    .raw())
}
