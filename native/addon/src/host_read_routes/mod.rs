//! Loopback-only service ports consumed by the gateway.
mod read;
mod system;
use crate::event_push_ports::util::*;
use napi_derive::napi;
const READ: &str = "/api/__host/host-read";
const AGENTS: &str = "/api/__host/agent-resources";
const TOKEN: &str = "/api/__host/token-usage";
const SCAN: &str = "/api/__host/scan-history";
const LEDGER: &str = "/api/__host/turn-ledger";
const SYSTEM: &str = "/api/__host/system";
const RELAY: &str = "/api/__host/provider-relay";
pub(crate) fn object_body(req: L<'_>) -> Result<L<'_>> {
    let v = req.get(c"body")?;
    if object(v)? && !v.nullish()? && !v.is_array()? {
        Ok(v)
    } else {
        obj(req)
    }
}
pub(crate) fn assert_post(app: L<'_>, name: &str) -> Result<()> {
    if !callable(app.optional(c"post")?)? {
        return Err(app.type_error(&format!("[{name}-host] Express-compatible app is required")));
    }
    Ok(())
}
pub(crate) fn register<'a>(app: L<'a>, path: &str, local: L<'a>, handler: L<'a>) -> Result<L<'a>> {
    let s = fields(app, &[("local", local), ("handler", handler)])?;
    let route = function(s, "localRoute", 2, 2, |s, a| {
        if !s.get(c"local")?.call_plain(&[a[0]])?.truthy()? {
            return error(a[1], 404, "not found", false);
        }
        s.get(c"handler")?.call_plain(a)
    })?;
    call(app, c"post", &[text(app, path)?, route])?;
    undef(app)
}
fn native(s: L<'_>) -> Result<L<'_>> {
    root(s)?.get(c"addon")
}
fn agent<'a>(p: L<'a>, r: L<'a>) -> Result<L<'a>> {
    if !object(r)? || r.nullish()? {
        return Err(p.type_error("[agent-resources-host] runtime is required"));
    }
    let s = fields(p, &[("ports", p), ("runtime", r)])?;
    function(s, "agentResources", 1, 1, |s, a| {
        call(
            native(s)?,
            c"agentResourceOperation",
            &[s.get(c"runtime")?, a[0]],
        )
    })
}
fn token<'a>(p: L<'a>, o: L<'a>) -> Result<L<'a>> {
    let tracker = o.optional(c"tracker")?;
    if !tracker.truthy()? {
        return Err(p.type_error("[token-usage-host] tracker is required"));
    }
    let f = o.get(c"logFailure")?;
    let s = fields(
        p,
        &[
            ("ports", p),
            ("tracker", tracker),
            ("log", if callable(f)? { f } else { null(p)? }),
        ],
    )?;
    function(s, "tokenUsage", 1, 1, |s, a| {
        call(
            native(s)?,
            c"tokenUsageOperation",
            &[
                s.get(c"tracker")?,
                a[0],
                root(s)?.get(c"empty")?,
                s.get(c"log")?,
            ],
        )
    })
}
fn trust_result<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let result = async_result(s, || {
        call(native(s)?, c"turnLedgerTrust", &[s.get(c"deps")?, a[0]])
    })?;
    call(
        result,
        c"then",
        &[
            function(s, "trusted", 1, 1, |s, a| {
                fields(s, &[("ok", flag(s, true)?), ("value", a[0])])
            })?,
            function(s, "trustError", 1, 1, |s, a| {
                fields(
                    s,
                    &[
                        ("ok", flag(s, false)?),
                        ("message", string(or(a[0].optional(c"message")?, a[0])?)?),
                    ],
                )
            })?,
        ],
    )
}
fn ledger<'a>(p: L<'a>, o: L<'a>) -> Result<L<'a>> {
    if !object(o)? || o.nullish()? {
        return Err(p.type_error("[turn-ledger-host] dependencies are required"));
    }
    for key in [c"launch", c"record", c"trust"] {
        if !callable(o.get(key)?)? {
            return Err(p.type_error(&format!(
                "[turn-ledger-host] dependency missing: {}",
                key.to_string_lossy()
            )));
        }
    }
    let s = fields(p, &[("ports", p), ("deps", o)])?;
    s.set(c"trust", function(s, "trust", 1, 1, trust_result)?)?;
    function(s, "turnLedger", 1, 1, |s, a| {
        async_result(s, || {
            call(
                native(s)?,
                c"turnLedgerOperation",
                &[s.get(c"deps")?, a[0], s.get(c"trust")?],
            )
        })
    })
}
fn mount_read<'a>(
    p: L<'a>,
    a: &mut [L<'a>],
    name: &'static str,
    path: &'static str,
) -> Result<L<'a>> {
    let app = a[0];
    assert_post(app, name)?;
    let o = default_object(a[1])?;
    let local = if path == READ || path == LEDGER {
        default_function(p, o.get(c"isLocal")?, p.get(c"isLocal")?)?
    } else {
        or(o.get(c"isLocal")?, p.get(c"isLocal")?)?
    };
    let handler = match path {
        AGENTS => {
            let handle = agent(p, o.get(c"runtime")?)?;
            function(handle, "respond", 2, 2, |h, a| {
                let body = object_body(a[0])?;
                let res = a[1];
                if h.catch(|| {
                    let value = h.call_plain(&[body])?;
                    let mut pending = false;
                    napi::check_status!(unsafe {
                        napi::sys::napi_is_promise(value.env(), value.raw(), &mut pending)
                    })?;
                    if pending {
                        let sent = then(value, res, |res, values| send(res, None, values[0]))?;
                        recover(sent, res, |res, _| {
                            error(res, 500, "host operation failed", false)
                        })
                    } else {
                        send(res, None, value)
                    }
                })?
                .is_none()
                {
                    error(res, 500, "host operation failed", false)?;
                }
                undef(h)
            })?
        }
        TOKEN => function(token(p, o)?, "respond", 2, 2, |h, a| {
            send(a[1], None, h.call_plain(&[a[0].get(c"body")?])?)?;
            undef(h)
        })?,
        SCAN => {
            let history = o.get(c"scanHistory")?;
            let max = o.get(c"maxPasses")?;
            if !history.optional(c"passes")?.is_array()? {
                return Err(p.type_error("[scan-history-host] scanHistory.passes is required"));
            }
            if !integer(max)? || max.number()? <= 0. {
                return Err(
                    p.type_error("[scan-history-host] maxPasses must be a positive integer")
                );
            }
            let s = fields(p, &[("ports", p), ("history", history), ("max", max)])?;
            function(s, "scanHistory", 2, 2, |s, a| {
                call(
                    native(s)?,
                    c"scanHistoryResponse",
                    &[s.get(c"history")?, s.get(c"max")?, object_body(a[0])?, a[1]],
                )
            })?
        }
        _ => {
            let h = if path == READ {
                read::create(p, o)?
            } else {
                ledger(p, o)?
            };
            function(h, "respond", 2, 2, move |h, a| {
                let pending = h.call_plain(&[a[0].get(c"body")?])?;
                let res = a[1];
                let fail = if path == READ {
                    "host read failed"
                } else {
                    "turn ledger failed"
                };
                call(
                    pending,
                    c"then",
                    &[
                        function(res, "reply", 1, 1, |r, a| send(r, None, a[0]))?,
                        function(res, "failed", 1, 1, move |r, a| {
                            send(
                                r,
                                Some(500),
                                fields(
                                    r,
                                    &[
                                        ("error", text(r, fail)?),
                                        ("detail", string(or(a[0].optional(c"message")?, a[0])?)?),
                                    ],
                                )?,
                            )
                        })?,
                    ],
                )
            })?
        }
    };
    register(app, path, local, handler)
}
#[napi]
pub fn host_read_routes_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let empty = fields(
        p,
        &[
            ("main", null(p)?),
            ("sub", null(p)?),
            ("subByProvider", array(p)?.freeze()?),
        ],
    )?
    .freeze()?;
    p.set(c"empty", empty)?;
    let api = defaulted_methods(
        p,
        &[
            ("createHostReadHost", 1, 1, |p, a| read::create(p, a[0])),
            ("createAgentResourcesHost", 1, 1, |p, a| agent(p, a[0])),
            ("createTokenUsageHost", 1, 1, |p, a| token(p, a[0])),
            ("createTurnLedgerHost", 1, 1, |p, a| ledger(p, a[0])),
            ("mountSystemHostRoute", 1, 2, system::mount),
            ("mountProviderRelayHostRoute", 2, 2, system::relay),
        ],
    )?;
    for (name, path, key, mount) in [
        ("host-read", READ, c"HOST_PATH", "mountHostReadHostRoute"),
        (
            "agent-resources",
            AGENTS,
            c"AGENT_RESOURCES_PATH",
            "mountAgentResourcesHostRoute",
        ),
        (
            "token-usage",
            TOKEN,
            c"TOKEN_USAGE_PATH",
            "mountTokenUsageHostRoute",
        ),
        (
            "scan-history",
            SCAN,
            c"SCAN_HISTORY_PATH",
            "mountScanHistoryHostRoute",
        ),
        (
            "turn-ledger",
            LEDGER,
            c"TURN_LEDGER_PATH",
            "mountTurnLedgerHostRoute",
        ),
    ] {
        api.set(key, text(p, path)?)?;
        api.set_key(
            text(p, mount)?,
            function(p, mount, 1, 2, move |p, a| mount_read(p, a, name, path))?,
        )?;
    }
    api.set(c"SYSTEM_PATH", text(p, SYSTEM)?)?;
    api.set(c"PROVIDER_RELAY_PATH", text(p, RELAY)?)?;
    api.set(c"EMPTY_ROLE_SNAPSHOT", empty)?;
    Ok(api.raw())
}
