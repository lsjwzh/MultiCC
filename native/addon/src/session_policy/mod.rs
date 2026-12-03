//! Model selection, effort and continuation rules for resident CLI sessions.
mod effort;
mod model;
mod reported;
use crate::event_push_ports::util::*;
use napi_derive::napi;
use std::ffi::CStr;

const API_PROMPT:&str="The previous step stopped early because the network connection to the API was reset.\nSome output may already have been shown to the user.\nDo not repeat work that is already done or already displayed; continue the original task from where it stopped.\nIf the task is in fact already complete, confirm completion in one sentence; otherwise keep executing the necessary steps until the task can be delivered.";
const CODEX_PROMPT:&str="上一轮因为传输连接中断提前停了，已有部分输出已经显示给用户。\n请不要重复已经完成或已经输出的内容，从中断处继续完成原任务。\n如果原任务其实已经全部完成，只用一句话确认完成；否则继续执行必要步骤，直到可以交付。";
fn freeze(v: L<'_>) -> Result<L<'_>> {
    call(v.global()?.get(c"Object")?, c"freeze", &[v])
}
fn is_string(v: L<'_>) -> Result<bool> {
    Ok(v.kind()? == sys::ValueType::napi_string)
}
fn opts(p: L<'_>) -> Result<L<'_>> {
    p.get(c"options")
}
fn cap(p: L<'_>) -> Result<L<'_>> {
    root(p)?.get(c"capability")
}
fn native(p: L<'_>) -> Result<L<'_>> {
    root(p)?.get(c"native")
}
fn homedir(p: L<'_>) -> Result<L<'_>> {
    p.get(c"homeDir")?.call_plain(&[])
}
fn path<'a>(p: L<'a>, args: &[L<'a>]) -> Result<L<'a>> {
    call(root(p)?.get(c"path")?, c"join", args)
}
fn read<'a>(p: L<'a>, file: L<'a>) -> Result<L<'a>> {
    call(p.get(c"fs")?, c"readFileSync", &[file, text(p, "utf8")?])
}
fn assert_methods(v: L<'_>, prefix: &str, keys: &[(&CStr, &str)]) -> Result<()> {
    for (key, name) in keys {
        if !callable(v.optional(key)?)? {
            return Err(v.type_error(&format!("[{prefix}] {name} is required")));
        }
    }
    Ok(())
}
fn state<'a>(ports: L<'a>, options: L<'a>, prefix: &str) -> Result<L<'a>> {
    if !object(options)? {
        return Err(ports.type_error(&format!("[{prefix}] options are required")));
    }
    let home = or(options.get(c"homeDir")?, ports.get(c"homedir")?)?;
    if !callable(home)? {
        return Err(ports.type_error(&format!("[{prefix}] homeDir must be a function")));
    }
    fields(
        ports,
        &[
            ("ports", ports),
            ("options", options),
            ("homeDir", home),
            ("fs", or(options.get(c"fs")?, ports.get(c"fs")?)?),
        ],
    )
}
fn policy<'a>(ports: L<'a>, options: L<'a>) -> Result<L<'a>> {
    if !object(options)? {
        return Err(ports.type_error("[session-policy] options are required"));
    }
    assert_methods(
        options.get(c"providerRouter")?,
        "session-policy",
        &[(c"getProviderSummary", "providerRouter.getProviderSummary")],
    )?;
    assert_methods(
        options.get(c"providers")?,
        "session-policy",
        &[(c"appTypeForCli", "providers.appTypeForCli")],
    )?;
    let p = state(ports, options, "session-policy")?;
    let clock = default_function(
        p,
        options.get(c"now")?,
        p.global()?.get(c"Date")?.get(c"now")?,
    )?;
    let resolver = call(
        native(p)?,
        c"createModelDefaultResolver",
        &[fields(
            p,
            &[
                ("now", clock),
                ("historyTtlMs", options.get(c"historyTtlMs")?),
                (
                    "history",
                    function(p, "collectHistory", 0, 0, |p, _| model::history(p))?,
                ),
            ],
        )?],
    )?;
    p.set(c"resolve", resolver)?;
    p.set(
        c"env",
        or(options.get(c"env")?, ports.get(c"process")?.get(c"env")?)?,
    )?;
    let dir = path(p, &[homedir(p)?, text(p, ".codex")?, text(p, "sessions")?])?;
    p.set(c"directory", dir)?;
    let out = defaulted_methods(
        p,
        &[
            ("findCodexSessionId", 3, 3, |p, a| {
                async_result(p, || {
                    then(
                        call(
                            native(p)?,
                            c"codexFindSessionIdJson",
                            &[a[0], a[1], or(a[2], p.get(c"directory")?)?],
                        )?,
                        p,
                        |_, a| parse(a[0]),
                    )
                })
            }),
            ("effectiveSessionModel", 1, 1, |p, a| {
                model::effective(p, a[0])
            }),
            ("effectiveSubagentModel", 1, 1, |p, a| {
                model::subagent(p, a[0], false)
            }),
            ("serializeSubagent", 1, 1, |p, a| {
                model::subagent(p, a[0], true)
            }),
            ("providerDefaultModel", 2, 2, |p, a| {
                model::provider_default(p, a[0], a[1])
            }),
            ("sessionProviderName", 1, 1, |p, a| {
                model::property(p, a[0], true)
            }),
            ("sessionProviderBaseUrl", 1, 1, |p, a| {
                model::property(p, a[0], false)
            }),
            ("normalizeEffort", 1, 1, |p, a| effort::normalized(p, a[0])),
            ("validEffortForCli", 2, 2, |p, a| {
                flag(
                    p,
                    !a[1].truthy()? || effort::supports(p, a[0], text(p, "")?, a[1])?,
                )
            }),
            ("cliEffortLevel", 1, 1, |p, a| {
                effort::lane(p, a[0], "claude")
            }),
            ("codexReasoningLevel", 1, 1, |p, a| effort::codex(p, a[0])),
            ("qoderEffortLevel", 1, 1, |p, a| {
                effort::lane(p, a[0], "qoder")
            }),
            ("codebuddyEffortLevel", 1, 1, |p, a| {
                effort::lane(p, a[0], "codebuddy")
            }),
            ("codexReasoningConfigArg", 1, 1, |p, a| {
                effort::config(effort::codex(p, a[0])?, "model_reasoning_effort")
            }),
            ("codexModelConfigArg", 1, 1, |p, a| {
                effort::config(
                    call(
                        string(or(a[0].optional(c"model")?, text(p, "")?)?)?,
                        c"trim",
                        &[],
                    )?,
                    "model",
                )
            }),
            ("claudeDefaultEffort", 1, 1, |p, a| {
                effort::claude_default(p, a[0])
            }),
            ("codexDefaultReasoningLevel", 0, 2, |p, a| {
                effort::codex_default(p, with_default(a[0], text(p, "codex")?)?, a[1])
            }),
            ("effectiveSessionEffort", 1, 1, |p, a| {
                effort::effective(p, a[0])
            }),
            ("effortLabel", 1, 1, |p, a| {
                if a[0].truthy()? {
                    Ok(a[0])
                } else {
                    effort::claude_default(p, undef(p)?)
                }
            }),
            ("normalizeCliAgent", 2, 2, |p, a| {
                let name = call(string(coalesce(a[1], text(p, "")?)?)?, c"trim", &[])?;
                if !name.truthy()? {
                    null(p)
                } else if matches!(
                    a[0].string()?.map(|s| s.to_string_lossy()).as_deref(),
                    Some("claude" | "claude-exp" | "opencode" | "qoder" | "codebuddy")
                ) && matches(name, "^[A-Za-z0-9._-]{1,80}$")?
                {
                    Ok(name)
                } else {
                    undef(p)
                }
            }),
            ("isCodexResponseCompletedDisconnect", 1, 1, |p, a| {
                flag(p, disconnect(a[0], true)?)
            }),
            ("isCodexTransportDisconnect", 1, 1, |p, a| {
                flag(p, disconnect(a[0], false)?)
            }),
            ("codexStreamDisconnectContinuePrompt", 0, 0, |p, _| {
                text(p, CODEX_PROMPT)
            }),
            ("isGlm52Session", 1, 1, |p, a| {
                flag(
                    p,
                    s(or(a[0].optional(c"model")?, text(p, "")?)?)?
                        .eq_ignore_ascii_case("xopglm52"),
                )
            }),
        ],
    )?;
    out.set(c"codexSessionsDir", dir)?;
    out.set(c"CODEX_STREAM_DISCONNECT_CONTINUE_MAX", num(p, 2.)?)?;
    freeze(out)
}
fn disconnect(v: L<'_>, completed: bool) -> Result<bool> {
    let msg = s(or(v, text(v, "")?)?)?.to_ascii_lowercase();
    Ok(msg.contains("stream disconnected before completion")
        && if completed {
            msg.contains("response.completed")
        } else {
            msg.contains("error sending request") || msg.contains("/backend-api/codex/responses")
        })
}
#[napi]
pub fn session_policy_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let out = methods(
        p,
        &[
            ("createSessionPolicy", 1, |p, a| policy(p, a[0])),
            ("createReportedModelRuntime", 1, |p, a| {
                reported::create(p, a[0])
            }),
            ("createHostReportedModelRuntime", 1, |p, a| {
                let opts = a[0];
                let log = function(opts.get(c"logger")?, "log", 1, 1, |logger, a| {
                    call(logger, c"log", a)
                })?;
                let opts = copy(opts, &[("log", log)])?;
                reported::create(p, opts)
            }),
            ("apiNetworkContinuePrompt", 0, |p, _| text(p, API_PROMPT)),
        ],
    )?;
    out.set(c"API_NETWORK_CONTINUE_MAX", num(p, 2.)?)?;
    out.set(c"CODEX_STREAM_DISCONNECT_CONTINUE_MAX", num(p, 2.)?)?;
    out.set(c"pollCodexSessionId", p.get(c"pollCodexSessionId")?)?;
    Ok(out.raw())
}
