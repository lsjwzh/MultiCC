mod conversions;
mod files;
mod lifecycle;
use crate::event_push_ports::util::*;
use napi_derive::napi;
use std::ffi::CStr;

fn message(s: L<'_>, level: &CStr, line: String) -> Result<()> {
    call(s.get(c"logger")?, level, &[text(s, &line)?])?;
    Ok(())
}
fn safe<'a>(s: L<'a>, value: L<'a>) -> Result<L<'a>> {
    let input = if value.truthy()? && object(value)? {
        value.get(c"message")?
    } else {
        value
    };
    root(s)?
        .get(c"sanitize")?
        .call_plain(&[input, text(s, "skill sync failed")?])
}
fn empty_queue(p: L<'_>) -> Result<L<'_>> {
    fields(
        p,
        &[
            ("queueLength", num(p, 0.)?),
            ("items", array(p)?),
            ("timerActive", flag(p, false)?),
        ],
    )
}
fn status(s: L<'_>) -> Result<L<'_>> {
    or(s.get(c"last")?, root(s)?.get(c"never")?)
}
fn record<'a>(s: L<'a>, part: L<'a>) -> Result<L<'a>> {
    let prev = or(s.get(c"last")?, obj(s)?)?;
    let names = files::names(s)?;
    let queue = s.catch(|| call(s.get(c"skillConverter")?, c"getAiQueueStatus", &[]))?;
    let out = fields(
        s,
        &[
            ("ts", date_now(s)?),
            (
                "providers",
                or(
                    part.get(c"providers")?,
                    or(prev.get(c"providers")?, null(s)?)?,
                )?,
            ),
        ],
    )?;
    for key in [
        c"linkCount",
        c"skipCount",
        c"convCount",
        c"reverseImportCount",
        c"bundledInstallCount",
    ] {
        let mut v = part.get(key)?;
        if v.nullish()? {
            v = or(prev.get(key)?, num(s, 0.)?)?;
        }
        out.set(key, v)?;
    }
    out.set(c"sharedSkillCount", names.get(c"length")?)?;
    out.set(c"sharedSkillNames", names)?;
    out.set(c"aiQueue", queue.unwrap_or(empty_queue(s)?))?;
    let error = part.get(c"error")?;
    let value = if error.undefined()? {
        or(prev.get(c"error")?, null(s)?)?
    } else if error.nullish()? {
        null(s)?
    } else {
        safe(s, error)?
    };
    out.set(c"error", value)?;
    s.set(c"last", out)?;
    Ok(out)
}
fn background<'a>(s: L<'a>, label: &str, error: L<'a>) -> Result<()> {
    let msg = safe(s, error)?;
    s.catch(|| record(s, fields(s, &[("error", msg)])?))?;
    message(
        s,
        c"warn",
        format!("[multicc/skills] {label} failed: {}", fold_string(msg)?),
    )
}
fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let deps = a[0];
    if !object(deps)? || deps.nullish()? {
        return Err(p.type_error("skill sync dependencies are required"));
    }
    for key in [
        c"fs",
        c"path",
        c"os",
        c"crypto",
        c"chokidar",
        c"skillConverter",
    ] {
        if !deps.get(key)?.truthy()? {
            return Err(p.type_error(&format!(
                "skill sync dependency missing: {}",
                key.to_string_lossy()
            )));
        }
    }
    for key in [c"cwdForSession", c"startDetached"] {
        if !callable(deps.get(key)?)? {
            return Err(p.type_error(&format!(
                "skill sync dependency missing: {}",
                key.to_string_lossy()
            )));
        }
    }
    if !callable(deps.get(c"persistedSessions")?.optional(c"values")?)? {
        return Err(p.type_error("skill sync dependency missing: persistedSessions"));
    }
    let owner = pick(
        deps,
        &[
            c"fs",
            c"path",
            c"os",
            c"crypto",
            c"chokidar",
            c"skillConverter",
            c"persistedSessions",
            c"cwdForSession",
            c"startDetached",
            c"rootDir",
            c"claudeCommand",
            c"auxSessionId",
        ],
    )?;
    owner.set(c"ports", p)?;
    let logger = with_default(deps.get(c"logger")?, p.global()?.get(c"console")?)?;
    owner.set(c"logger", logger)?;
    let mut shared = deps.get(c"agentsSkillsDir")?;
    if !shared.truthy()? {
        shared = deps.get(c"skillConverter")?.get(c"AGENTS_ROOT")?;
    }
    owner.set(c"shared", shared)?;
    let mut providers = deps.get(c"providers")?;
    if !providers.truthy()? {
        providers = array(p)?;
        for (name, folder) in [
            ("claude", ".claude"),
            ("codex", ".codex"),
            ("hermes", ".hermes"),
            ("agy", ".gemini/config"),
        ] {
            let dir = call(
                owner.get(c"path")?,
                c"join",
                &[
                    call(owner.get(c"os")?, c"homedir", &[])?,
                    text(p, folder)?,
                    text(p, "skills")?,
                ],
            )?;
            push(
                providers,
                fields(
                    p,
                    &[
                        ("name", text(p, name)?),
                        ("dir", dir),
                        (
                            "protectedSubdirs",
                            if name == "codex" {
                                strings(p, &[".system"])?
                            } else {
                                array(p)?
                            },
                        ),
                    ],
                )?,
            )?;
        }
    }
    owner.set(c"providers", providers)?;
    owner.set(
        c"setTimer",
        or(deps.get(c"setInterval")?, p.global()?.get(c"setInterval")?)?,
    )?;
    owner.set(
        c"clearTimer",
        or(
            deps.get(c"clearInterval")?,
            p.global()?.get(c"clearInterval")?,
        )?,
    )?;
    owner.set(
        c"interval",
        or(deps.get(c"syncIntervalMs")?, num(p, 300000.)?)?,
    )?;
    let agent = deps.get(c"desktopAgentProvisioner")?;
    owner.set(
        c"agent",
        if agent.undefined()? {
            p.get(c"agent")?
                .call_plain(&[pick(owner, &[c"rootDir", c"logger"])?])?
        } else {
            agent
        },
    )?;
    let cdpd = deps.get(c"cdpdProvisioner")?;
    owner.set(
        c"cdpd",
        if cdpd.undefined()? {
            p.get(c"cdpd")?
                .call_plain(&[fields(p, &[("logger", logger)])?])?
        } else {
            cdpd
        },
    )?;
    for k in [c"started", c"running", c"accepting"] {
        owner.set(k, flag(p, false)?)?;
    }
    for k in [c"last", c"timer", c"watcher"] {
        owner.set(k, null(p)?)?;
    }
    owner.set(c"pending", set(p)?)?;
    conversions::subscribe(owner)?;
    methods(
        owner,
        &[
            ("getStatus", 0, |s, _| status(s)),
            ("isRunning", 0, |s, _| s.get(c"running")),
            ("runNow", 0, |s, _| lifecycle::run(s)),
            ("start", 0, |s, _| lifecycle::start(s)),
            ("stop", 0, |s, _| lifecycle::stop(s)),
            ("installBundledSkills", 0, |s, _| files::install(s)),
            ("retireBundledSkills", 0, |s, _| files::retire(s)),
            ("syncSharedSkills", 0, |s, _| files::sync(s)),
            ("queueAiSkillConversions", 1, |s, a| {
                conversions::queue(s, a[0])
            }),
        ],
    )
}
#[napi]
pub fn skill_sync_runtime_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let zero = num(p, 0.)?;
    let never = fields(
        p,
        &[
            ("ts", zero),
            ("status", text(p, "never-synced")?),
            ("providers", null(p)?),
            ("linkCount", zero),
            ("skipCount", zero),
            ("convCount", zero),
            ("reverseImportCount", zero),
            ("bundledInstallCount", zero),
            ("sharedSkillCount", zero),
            ("sharedSkillNames", array(p)?),
            ("aiQueue", empty_queue(p)?),
            ("error", null(p)?),
        ],
    )?
    .freeze()?;
    let retired = strings(p, &["computer-use"])?.freeze()?;
    p.set(c"never", never)?;
    p.set(c"retired", retired)?;
    Ok(fields(
        p,
        &[
            ("NEVER_SYNCED_STATUS", never),
            ("RETIRED_BUNDLED_SKILLS", retired),
            (
                "createSkillSyncRuntime",
                function(p, "createSkillSyncRuntime", 1, 1, create)?,
            ),
        ],
    )?
    .raw())
}
