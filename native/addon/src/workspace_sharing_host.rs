//! Source-sharing library composition. Core owns durable state and authorization;
//! this owner preserves the synchronous API, V8 reachability and Promise FIFO.
use crate::host_api::*;
use multicc_core::workspace_sharing as sharing;
use napi_derive::napi;

fn unwrap<'a>(p: L<'a>, raw: L<'a>) -> Result<L<'a>> {
    let reply = json_call(p, c"parse", raw)?;
    if reply.get(c"ok")?.truthy()? {
        return reply.get(c"value");
    }
    let e = reply.get(c"error")?;
    let error = if e.get(c"code")?.is_string("WORKSPACE_SHARING_INTERNAL")? {
        p.global()?
            .get(c"Error")?
            .construct(&[e.get(c"message")?])?
    } else {
        p.get(c"FleetSharingError")?.construct(&[
            e.get(c"code")?,
            e.get(c"message")?,
            e.get(c"status")?,
            e.get(c"metadata")?,
        ])?
    };
    Err(error.throw_error())
}

#[napi]
pub fn workspace_sharing_error_init(
    env: Env,
    error: Unknown<'_>,
    code: Unknown<'_>,
    message: Unknown<'_>,
    status: Unknown<'_>,
    metadata: Unknown<'_>,
) -> Result<()> {
    let e = L::new(&env, error);
    let m = default_object(L::new(&env, metadata))?;
    e.set(c"name", text(e, "FleetSharingError")?)?;
    e.set(c"code", L::new(&env, code))?;
    e.set(
        c"status",
        with_default(L::new(&env, status), num(e, 400.)?)?,
    )?;
    e.set(c"category", fallback(m.get(c"category")?, V::Null)?)?;
    let detail = m.get(c"detail")?;
    e.set(
        c"detail",
        if detail.truthy()? {
            detail
        } else {
            L::new(&env, message)
        },
    )?;
    let retry = m.get(c"retryable")?;
    e.set(
        c"retryable",
        if retry.kind()? == sys::ValueType::napi_boolean {
            m.get(c"retryable")?
        } else {
            null(e)?
        },
    )?;
    e.set(c"action", fallback(m.get(c"action")?, V::Null)?)?;
    e.set(c"scope", fallback(m.get(c"scope")?, V::from("request"))?)?;
    for key in [c"causeCode", c"upstreamRequestId", c"correlationId"] {
        e.set(key, fallback(m.get(key)?, V::Null)?)?;
    }
    Ok(())
}

fn time(p: L<'_>) -> Result<L<'_>> {
    num(p, p.get(c"now")?.call_plain(&[])?.explicit_number()?)
}
fn query<'a>(s: L<'a>, op: &str, input: L<'a>) -> Result<L<'a>> {
    let encoded = json_call(s, c"stringify", input)?;
    unwrap(
        s,
        call(
            s.get(c"owner")?,
            c"query",
            &[text(s, op)?, encoded, time(s)?],
        )?,
    )
}
fn run<'a>(s: L<'a>, op: &str, input: L<'a>) -> Result<L<'a>> {
    // Serialization is synchronous and precedes queue insertion; clock reads
    // occur inside the fulfilled continuation, including after failed writes.
    let pending = fields(
        s,
        &[
            ("state", s),
            ("operation", text(s, op)?),
            ("encoded", json_call(s, c"stringify", input)?),
        ],
    )?;
    let next = then(s.get(c"tail")?, pending, |p, _| {
        let s = p.get(c"state")?;
        async_result(s, || {
            let result = call(
                s.get(c"owner")?,
                c"run",
                &[p.get(c"operation")?, p.get(c"encoded")?, time(s)?],
            )?;
            then(result, s, |s, a| unwrap(s, a[0]))
        })
    })?;
    s.set(c"tail", recover(next, undef(s)?, |s, _| Ok(s))?)?;
    Ok(next)
}
fn member_ids(members: L<'_>) -> Result<L<'_>> {
    // Array.map intentionally preserves holes and the legacy callback contract.
    call(
        members,
        c"map",
        &[function(undef(members)?, "memberId", 1, 1, |_, a| {
            fields(a[0], &[("id", a[0].get(c"id")?)])
        })?],
    )
}
fn weak(value: L<'_>) -> Result<L<'_>> {
    value.global()?.get(c"WeakRef")?.construct(&[value])
}
fn readers<'a>(directory: L<'a>, members: L<'a>) -> Result<(L<'a>, L<'a>)> {
    // These callback anchors contain only WeakRefs, never the native owner or
    // factory state. A TSFN root therefore cannot pin callback -> facade cycles.
    let d = weak(directory)?;
    let directory_reader = function(d, "workspaceDirectoryReader", 2, 2, |d, a| {
        Ok(d.catch(|| {
            let read = call(d, c"deref", &[])?;
            if read.truthy()? {
                flag(d, read.call_plain(&[a[1]])?.truthy()?)
            } else {
                null(d)
            }
        })?
        .unwrap_or(null(d)?))
    })?;
    let context = fields(d, &[("directory", d), ("members", weak(members)?)])?;
    let context_reader = function(context, "workspaceContextReader", 2, 2, |p, a| {
        Ok(p.catch(|| {
            let directory = call(p.get(c"directory")?, c"deref", &[])?;
            let members = call(p.get(c"members")?, c"deref", &[])?;
            if !directory.truthy()? || !members.truthy()? {
                return null(p);
            }
            let input = json_call(p, c"parse", a[1])?;
            let id = input.get(c"id")?;
            let out = if input.get(c"membersOnly")?.truthy()? {
                fields(p, &[("members", member_ids(members.call_plain(&[id])?)?)])?
            } else {
                let dir = directory.call_plain(&[id])?;
                fields(
                    p,
                    &[
                        ("directory", fallback(dir, V::Null)?),
                        (
                            "members",
                            if dir.truthy()? {
                                members.call_plain(&[dir.get(c"id")?])?
                            } else {
                                array(p)?
                            },
                        ),
                    ],
                )?
            };
            json_call(p, c"stringify", out)
        })?
        .unwrap_or(null(p)?))
    })?;
    Ok((directory_reader, context_reader))
}
fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let options = default_object(a[0])?;
    // Destructuring reads every supplied port before validation, as before.
    let file = options.get(c"sharesFile")?;
    let directory = options.get(c"getDirectory")?;
    let members = options.get(c"listSessions")?;
    let auth = options.get(c"authSecurity")?;
    let now = with_default(
        options.get(c"now")?,
        function(undef(p)?, "now", 0, 0, |p, _| {
            call(p.global()?.get(c"Date")?, c"now", &[])
        })?,
    )?;
    if !file.truthy()? {
        return Err(p.type_error("fleet sharing files are required"));
    }
    if !callable(directory)? || !callable(members)? {
        return Err(p.type_error("fleet sharing directory/session ports are required"));
    }
    let owner = p
        .get(c"native")?
        .get(c"RustWorkspaceSharing")?
        .construct(&[file])?;
    let (read_directory, read_context) = readers(directory, members)?;
    p.get(c"connect")?
        .call_plain(&[owner, read_directory, read_context, auth])?;
    let s = fields(
        p,
        &[
            ("owner", owner),
            ("getDirectory", directory),
            ("listSessions", members),
            ("now", now),
            ("FleetSharingError", p.get(c"FleetSharingError")?),
            ("tail", resolved(undef(p)?)?),
        ],
    )?;
    defaulted_methods(
        s,
        &[
            ("accessSharedFleet", 2, 2, |s, a| {
                async_result(s, || {
                    let input = json_call(
                        s,
                        c"stringify",
                        fields(s, &[("token", a[0]), ("password", a[1])])?,
                    )?;
                    let (directory, context) =
                        readers(s.get(c"getDirectory")?, s.get(c"listSessions")?)?;
                    then(
                        call(
                            s.get(c"owner")?,
                            c"importShare",
                            &[input, directory, context, time(s)?],
                        )?,
                        s,
                        |s, a| unwrap(s, a[0]),
                    )
                })
            }),
            ("authorizeRequest", 0, 1, |s, a| {
                let request = spread(default_object(a[0])?)?;
                request.set(c"webSocket", flag(s, false)?)?;
                let plan = query(s, "authorizePlan", request)?;
                if plan.kind()? == sys::ValueType::napi_boolean {
                    return Ok(plan);
                }
                let members = member_ids(
                    s.get(c"listSessions")?
                        .call_plain(&[plan.get(c"workspaceId")?])?,
                )?;
                let input = spread(request)?;
                input.set(c"members", members)?;
                query(s, "authorizeMembers", input)
            }),
            ("createShare", 1, 2, |s, a| {
                let options = default_object(a[1])?;
                let directory = flag(s, s.get(c"getDirectory")?.call_plain(&[a[0]])?.truthy()?)?;
                run(
                    s,
                    "createShare",
                    fields(
                        s,
                        &[("id", a[0]), ("options", options), ("directory", directory)],
                    )?,
                )
            }),
            ("listShares", 1, 1, |s, a| {
                query(s, "listShares", with_default(a[0], null(s)?)?)
            }),
            ("revokeShare", 2, 2, |s, a| {
                run(
                    s,
                    "revokeShare",
                    fields(s, &[("id", a[0]), ("token", a[1])])?,
                )
            }),
        ],
    )?
    .freeze()
}
#[napi]
pub fn workspace_sharing_host_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let api = defaulted_methods(p, &[("createFleetSharing", 0, 1, create)])?;
    for (name, kind) in [
        ("validateFleetPayload", "payload"),
        ("normalizeShareUrl", "url"),
        ("blockedAddress", "blockedAddress"),
    ] {
        api.define_key(
            text(p, name)?,
            function(p, name, 1, 1, move |p, a| {
                let value = if a[0].nullish()? { null(p)? } else { a[0] };
                unwrap(
                    p,
                    call(
                        p.get(c"native")?,
                        c"workspaceSharingParse",
                        &[text(p, kind)?, json_call(p, c"stringify", value)?],
                    )?,
                )
            })?,
        )?;
    }
    api.set(c"FleetSharingError", p.get(c"FleetSharingError")?)?;
    for (key, value) in [
        ("SCHEMA_VERSION", sharing::SCHEMA_VERSION),
        ("MAX_PASSWORD_BYTES", sharing::MAX_PASSWORD_BYTES as f64),
        (
            "MAX_REMOTE_BODY_BYTES",
            sharing::MAX_REMOTE_BODY_BYTES as f64,
        ),
        ("MAX_PROXY_BODY_BYTES", sharing::MAX_PROXY_BODY_BYTES as f64),
        (
            "DEFAULT_FETCH_TIMEOUT_MS",
            sharing::DEFAULT_TIMEOUT_MS as f64,
        ),
    ] {
        api.define_key(text(p, key)?, num(p, value)?)?;
    }
    for (key, pattern) in [
        ("TOKEN_RE", "^fleet_share_[A-Za-z0-9_-]{24,96}$"),
        ("GRANT_RE", "^[A-Za-z0-9_-]{43,128}$"),
    ] {
        api.define_key(
            text(p, key)?,
            p.global()?
                .get(c"RegExp")?
                .construct(&[text(p, pattern)?])?,
        )?;
    }
    Ok(api.raw())
}
