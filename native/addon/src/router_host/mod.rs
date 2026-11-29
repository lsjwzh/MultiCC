//! Lifecycle of the local router endpoint and scoped child capabilities.
//! Node supplies Express, the child process and the vault/MCP compatibility ports.
mod configure;
mod process;

use crate::event_push_ports::util::*;
use napi_derive::napi;

fn marker<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let bridge = p.get(c"imageBridge")?;
    if callable(bridge.optional(c"isEligible")?)? {
        let records = p.get(c"records")?;
        let session = if callable(records.optional(c"get")?)? {
            call(records, c"get", &[id])?
        } else {
            undef(p)?
        };
        if call(bridge, c"isEligible", &[session])?.truthy()? {
            return text(p, "1");
        }
    }
    text(p, "0")
}
fn clear<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let runtime = p.get(c"runtime")?;
    if !runtime.nullish()? {
        call(runtime, c"clear", &[])?;
    }
    let bridge = p.get(c"imageBridge")?;
    if callable(bridge.optional(c"stopAll")?)? {
        call(bridge, c"stopAll", &[])?;
    }
    undef(p)
}
fn recover_dispatch<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let runtime = p.get(c"runtime")?;
    if callable(runtime.optional(c"recoverRemoteDispatch")?)? {
        call(runtime, c"recoverRemoteDispatch", a)
    } else {
        undef(p)
    }
}

fn mount<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let parser = call(
        p.get(c"config")?.get(c"express")?,
        c"json",
        &[fields(p, &[("limit", text(p, "768kb")?)])?],
    )?;
    let bridge = methods(p, &[("open", 2, open), ("failure", 4, failure)])?;
    root(p)?
        .get(c"mountRoute")?
        .call_plain(&[a[0], parser, bridge])?;
    undef(p)
}
fn open<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let req = a[0];
    let request_id = a[1];
    let local = p
        .get(c"config")?
        .get(c"isLocalRequest")?
        .call_plain(&[req])?
        .truthy()?;
    let runtime = p.get(c"runtime")?;
    if !local || !runtime.truthy()? {
        let (code, status) = if !local {
            ("local_only", 403.)
        } else {
            ("router_unavailable", 503.)
        };
        let body = fields(
            p,
            &[
                ("ok", flag(p, false)?),
                ("code", text(p, code)?),
                ("requestId", request_id),
            ],
        )?;
        return fields(p, &[("status", num(p, status)?), ("body", body)]);
    }
    let tool = string(or(req.get(c"params")?.get(c"tool")?, text(p, "")?)?)?;
    let streaming = tool.is_string("dispatch_master")?
        && req
            .optional(c"body")?
            .optional(c"arguments")?
            .optional(c"mode")?
            .is_string("sync")?;
    fields(
        p,
        &[
            ("tool", tool),
            ("runtime", runtime),
            ("streaming", flag(p, streaming)?),
        ],
    )
}

fn failure<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let (err, id, tool, streaming) = (a[0], a[1], a[2], a[3].truthy()?);
    let mut status = err.optional(c"statusCode")?;
    if !integer(status)? {
        status = err.optional(c"status")?;
    }
    if !integer(status)? {
        status = num(p, 500.)?;
    }
    let internal = status.number()? >= 500.;
    let private_code = err.optional(c"code")?;
    let message = err.optional(c"message")?;
    let code = if internal {
        text(p, "router_internal_error")?
    } else {
        or(private_code, text(p, "router_error")?)?
    };
    if internal {
        let detail = fields(
            p,
            &[
                ("requestId", id),
                ("tool", tool),
                ("code", or(private_code, null(p)?)?),
                (
                    "error",
                    if message.truthy()? {
                        message
                    } else {
                        string(err)?
                    },
                ),
            ],
        )?;
        call(
            p.get(c"logger")?,
            c"error",
            &[text(p, "router_tool_failure")?, detail],
        )?;
    }
    let body = fields(p, &[("code", code), ("requestId", id)])?;
    let retry = err.optional(c"retryable")?;
    if retry.kind()? == sys::ValueType::napi_boolean {
        body.set(c"retryable", retry)?;
    }
    if streaming {
        body.set(c"type", text(p, "error")?)?;
        body.set(c"message", if internal { code } else { or(message, code)? })?;
    } else {
        body.set(c"ok", flag(p, false)?)?;
    }
    fields(p, &[("status", status), ("body", body)])
}

fn create<'a>(ports: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let cfg = default_object(a[0])?;
    if !callable(cfg.get(c"express")?.optional(c"json")?)? {
        return Err(ports.type_error("[router-tool-host] express port is required"));
    }
    if !callable(cfg.get(c"isLocalRequest")?)? {
        return Err(ports.type_error("[router-tool-host] locality port is required"));
    }
    let state = fields(
        ports,
        &[
            ("ports", ports),
            ("config", cfg),
            ("runtime", null(ports)?),
            ("imageBridge", null(ports)?),
            ("records", null(ports)?),
            (
                "logger",
                with_default(cfg.get(c"logger")?, ports.global()?.get(c"console")?)?,
            ),
            (
                "script",
                with_default(cfg.get(c"routerMcpScript")?, ports.get(c"routerMcpScript")?)?,
            ),
            (
                "node",
                with_default(
                    cfg.get(c"routerMcpNode")?,
                    ports.global()?.get(c"process")?.get(c"execPath")?,
                )?,
            ),
        ],
    )?;
    defaulted_methods(
        state,
        &[
            ("clear", 0, 0, clear),
            ("configure", 0, 1, configure::configure),
            ("mount", 1, 1, mount),
            ("processContext", 0, 1, process::context),
            ("recoverRemoteDispatch", 1, 1, recover_dispatch),
            ("prepareResidentMcp", 3, 3, process::prepare),
            ("refreshPersistentProcess", 3, 3, process::refresh),
            ("releasePersistentProcess", 1, 1, process::release),
            ("spawnProcess", 0, 1, process::spawn),
        ],
    )?
    .freeze()
}
#[napi]
pub fn router_host_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(defaulted_methods(p, &[("createRouterToolHost", 0, 1, create)])?.raw())
}
