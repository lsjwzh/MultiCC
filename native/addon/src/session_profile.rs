//! Session profile owner. Express, persistence and live stream callbacks are
//! transport/lifecycle ports; validation, mutation, staging and ordering live here.
use crate::event_push_ports::util::*;
use napi_derive::napi;
use std::ffi::CStr;
mod fork;
mod patch;
mod preparation;
mod provider;
fn ports(p: L<'_>) -> Result<L<'_>> {
    p.get(c"ports")
}
fn deps(p: L<'_>) -> Result<L<'_>> {
    p.get(c"deps")
}
fn native<'a>(p: L<'a>, key: &CStr, a: &[L<'a>]) -> Result<L<'a>> {
    call(ports(p)?.get(c"addon")?, key, a)
}
fn dep<'a>(p: L<'a>, key: &CStr, a: &[L<'a>]) -> Result<L<'a>> {
    deps(p)?.get(key)?.call_plain(a)
}
fn port<'a>(p: L<'a>, key: &CStr, a: &[L<'a>]) -> Result<L<'a>> {
    ports(p)?.get(key)?.call_plain(a)
}
fn policy<'a>(p: L<'a>, key: &CStr, a: &[L<'a>]) -> Result<L<'a>> {
    p.get(c"policy")?.get(key)?.call_plain(a)
}
fn session(p: L<'_>) -> Result<L<'_>> {
    p.get(c"session")
}
fn body(p: L<'_>) -> Result<L<'_>> {
    p.get(c"req")?.get(c"body")
}
fn cli(v: L<'_>) -> Result<L<'_>> {
    or(v.get(c"cli")?, text(v, "claude")?)
}
fn codex(v: L<'_>) -> Result<bool> {
    Ok(v.get(c"cli")?.is_string("codex")? || v.get(c"cli")?.is_string("codex-exp")?)
}
fn system(v: L<'_>) -> Result<bool> {
    Ok(v.get(c"type")?.is_string("aux")? || v.get(c"type")?.is_string("gateway")?)
}
fn title(v: L<'_>) -> Result<L<'_>> {
    or(v.get(c"label")?, v.get(c"id")?)
}
fn trim(v: L<'_>) -> Result<L<'_>> {
    call(call(or(v, text(v, "")?)?, c"toString", &[])?, c"trim", &[])
}
fn preview(p: L<'_>) -> Result<bool> {
    p.get(c"preview")?.truthy()
}
fn busy<'a>(p: L<'a>, id: L<'a>) -> Result<bool> {
    let input = pick(
        deps(p)?,
        &[c"getChatState", c"getChatStream", c"hasLiveBackgroundTasks"],
    )?;
    input.set(
        c"getPreparation",
        p.get(c"rawDeps")?.get(c"getPreparation")?,
    )?;
    native(p, c"sessionPendingConfigurationBusy", &[id, input])?.truthy()
}
fn desired<'a>(p: L<'a>, v: L<'a>) -> Result<L<'a>> {
    native(
        p,
        c"sessionPendingDesiredSession",
        &[v, ports(p)?.get(c"assign")?],
    )
}
fn event<'a>(p: L<'a>, kind: &str, message: L<'a>) -> Result<()> {
    if !preview(p)? {
        let v = session(p)?;
        p.get(c"effects")?.get(c"appendEvent")?.call_plain(&[
            v.get(c"dirId")?,
            text(p, kind)?,
            message,
            v.get(c"id")?,
        ])?;
    }
    Ok(())
}
fn broadcast<'a>(p: L<'a>, chat: bool, value: L<'a>) -> Result<()> {
    if !preview(p)? {
        p.get(c"effects")?
            .get(if chat {
                c"chatBroadcast"
            } else {
                c"workspaceBroadcast"
            })?
            .call_plain(&[session(p)?.get(if chat { c"id" } else { c"dirId" })?, value])?;
    }
    Ok(())
}
fn close(p: L<'_>) -> Result<()> {
    if !preview(p)? {
        call(
            dep(p, c"getChatStream", &[])?,
            c"close",
            &[session(p)?.get(c"id")?],
        )?;
    }
    Ok(())
}
fn arrow<'a>(p: L<'a>, v: L<'a>) -> Result<L<'a>> {
    cat(p, &[title(session(p)?)?, text(p, " → ")?, v])
}
fn reply<'a>(p: L<'a>, status: u16, value: L<'a>) -> Result<L<'a>> {
    send(
        p.get(c"res")?,
        if status == 200 {
            None
        } else {
            Some(status as i32)
        },
        value,
    )
}
fn bad<'a>(p: L<'a>, status: u16, message: &str) -> Result<L<'a>> {
    reply(p, status, fields(p, &[("error", text(p, message)?)])?)
}
fn rollback(p: L<'_>) -> Result<()> {
    if !preview(p)? {
        call(p.get(c"mutation")?, c"rollback", &[])?;
    }
    Ok(())
}
fn reject<'a>(p: L<'a>, value: L<'a>) -> Result<L<'a>> {
    rollback(p)?;
    reply(p, 400, value)
}
fn invalid<'a>(p: L<'a>, message: &str) -> Result<L<'a>> {
    reject(p, fields(p, &[("error", text(p, message)?)])?)
}
fn capture(p: L<'_>) -> Result<L<'_>> {
    let f = fields(p, &[("status", num(p, 200.)?), ("body", undef(p)?)])?;
    let res = methods(
        f,
        &[
            ("status", 1, |f, a| {
                f.set(c"status", a[0])?;
                f.get(c"res")
            }),
            ("json", 1, |f, a| {
                f.set(c"body", a[0])?;
                f.get(c"res")
            }),
        ],
    )?;
    f.set(c"res", res)?;
    Ok(f)
}
fn captured(f: L<'_>) -> Result<L<'_>> {
    fields(
        f,
        &[("status", f.get(c"status")?), ("body", f.get(c"body")?)],
    )
}
fn request<'a>(p: L<'a>, id: L<'a>, b: L<'a>) -> Result<L<'a>> {
    fields(
        p,
        &[
            ("params", fields(p, &[("id", id)])?),
            ("body", or(b, obj(p)?)?),
            ("query", obj(p)?),
        ],
    )
}
fn mount<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    call(
        a[0],
        c"post",
        &[
            text(p, "/api/agy/accounts/:id/release")?,
            function(p, "releaseAccount", 2, 2, |p, a| {
                let id = call(
                    string(or(a[0].get(c"params")?.get(c"id")?, text(p, "")?)?)?,
                    c"trim",
                    &[],
                )?;
                if !id.truthy()? {
                    return error(a[1], 400, "invalid account id", false);
                }
                let f = copy(p, &[("accountId", id)])?;
                let released = call(
                    deps(p)?.get(c"sessionPersistence")?,
                    c"mutate",
                    &[
                        text(p, "http.agy-account-delete")?,
                        function(f, "release", 0, 0, |p, _| {
                            port(
                                p,
                                c"releaseAccounts",
                                &[
                                    deps(p)?.get(c"persistedSessions")?,
                                    text(p, "agy")?,
                                    p.get(c"accountId")?,
                                ],
                            )
                        })?,
                    ],
                )?;
                send(
                    a[1],
                    None,
                    fields(p, &[("ok", flag(p, true)?), ("releasedSessions", released)])?,
                )
            })?,
        ],
    )?;
    call(
        a[0],
        c"patch",
        &[
            text(p, "/api/sessions/:id")?,
            function(p, "patchSession", 3, 3, |p, a| {
                let r = preparation::run(copy(p, &[("req", a[0]), ("res", a[1])])?)?;
                if r.truthy()? && callable(r.get(c"then")?)? && a[2].truthy()? {
                    call(r, c"catch", &[a[2]])
                } else {
                    Ok(r)
                }
            })?,
        ],
    )?;
    call(
        a[0],
        c"post",
        &[
            text(p, "/api/sessions/:id/fork")?,
            dep(
                p,
                c"asyncHandler",
                &[function(p, "forkSession", 2, 2, |p, a| {
                    async_result(p, || fork::run(copy(p, &[("req", a[0]), ("res", a[1])])?))
                })?],
            )?,
        ],
    )?;
    methods(
        p,
        &[
            ("applySessionPatch", 2, |p, a| {
                let f = capture(p)?;
                let scope = copy(
                    p,
                    &[("req", request(p, a[0], a[1])?), ("res", f.get(c"res")?)],
                )?;
                let r = preparation::run(scope)?;
                if r.truthy()? && callable(r.get(c"then")?)? {
                    call(
                        r,
                        c"then",
                        &[function(f, "captured", 0, 0, |f, _| captured(f))?],
                    )
                } else {
                    captured(f)
                }
            }),
            ("previewSessionPatch", 2, |p, a| {
                let v = get(deps(p)?.get(c"persistedSessions")?, a[0])?;
                if !v.truthy()? {
                    return fields(
                        p,
                        &[
                            ("status", num(p, 404.)?),
                            (
                                "body",
                                fields(p, &[("error", text(p, "session not found")?)])?,
                            ),
                        ],
                    );
                }
                let draft = desired(p, v)?;
                let f = capture(p)?;
                patch::run(copy(
                    p,
                    &[
                        ("req", request(p, a[0], a[1])?),
                        ("res", f.get(c"res")?),
                        ("preview", draft),
                    ],
                )?)?;
                copy(captured(f)?, &[("draft", draft)])
            }),
        ],
    )
}
fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let d = or(a[0], obj(p)?)?;
    let accounts = d.get(c"cliKeyAccounts")?;
    let accounts = if accounts.truthy()? {
        accounts
    } else {
        p.get(c"sharedStore")?.call_plain(&[])?
    };
    for (name, methods, message) in [
        (
            c"persistedSessions",
            &[c"get"][..],
            "persistedSessions map is required",
        ),
        (c"directories", &[c"get"][..], "directories map is required"),
        (
            c"sessionPersistence",
            &[c"begin", c"mutate"][..],
            "sessionPersistence (with begin/mutate) is required",
        ),
        (
            c"sessionPolicy",
            &[
                c"normalizeEffort",
                c"validEffortForCli",
                c"effectiveSessionEffort",
                c"effortLabel",
                c"normalizeCliAgent",
                c"providerDefaultModel",
                c"effectiveSessionModel",
                c"serializeSubagent",
            ][..],
            "sessionPolicy must expose effort/model/subagent helpers",
        ),
        (
            c"providers",
            &[
                c"appTypeForCli",
                c"modelValidForProvider",
                c"codexProviderProxyable",
                c"synchronizeCodexSessionRoute",
            ][..],
            "providers must expose app-type/model/codex helpers and CODEX_HOMES_DIR",
        ),
        (
            c"providerRouterRuntime",
            &[c"getProviderSummary"][..],
            "providerRouterRuntime.getProviderSummary is required",
        ),
    ] {
        let v = d.get(name)?;
        let mut valid = v.truthy()?;
        for key in methods {
            valid = valid && callable(v.optional(key)?)?;
        }
        if name == c"providers" {
            valid = valid && v.optional(c"CODEX_HOMES_DIR")?.kind()? == sys::ValueType::napi_string;
        }
        if !valid {
            return Err(p.type_error(&format!("[session-profile] {message}")));
        }
    }
    for key in [
        c"getChatStream",
        c"getChatState",
        c"hasLiveBackgroundTasks",
        c"validProviderId",
        c"asyncHandler",
        c"appendEvent",
        c"workspaceBroadcast",
        c"chatBroadcast",
        c"getTaskState",
        c"rememberActiveCliState",
        c"buildHandoffCheckpoint",
        c"cliStateSummary",
        c"cliAvailabilitySummary",
        c"cliHandoffSummary",
        c"createSessionRecord",
        c"loadChatHistory",
        c"newChatMsgId",
        c"mergeHistory",
        c"getFolderMemory",
        c"getCliSwitchGitSnapshot",
    ] {
        if !callable(d.get(key)?)? {
            return Err(p.type_error(&format!(
                "[session-profile] {} must be a function",
                key.to_string_lossy()
            )));
        }
    }
    // Capture ordinary dependencies once; only explicit getters resolve late.
    let state = fields(
        p,
        &[
            ("ports", p),
            ("deps", spread(d)?),
            ("rawDeps", d),
            (
                "policy",
                pick(
                    d.get(c"sessionPolicy")?,
                    &[
                        c"normalizeEffort",
                        c"validEffortForCli",
                        c"effectiveSessionEffort",
                        c"effortLabel",
                        c"normalizeCliAgent",
                        c"providerDefaultModel",
                        c"effectiveSessionModel",
                        c"serializeSubagent",
                    ],
                )?,
            ),
            ("accounts", accounts),
        ],
    )?;
    methods(state, &[("mountRoutes", 1, mount)])
}
#[napi]
pub fn session_profile_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(methods(p, &[("createSessionProfileRoutes", 1, create)])?.raw())
}
