//! Live string operations retain the UTF-16 output of slice and JSON.parse,
//! including a lone surrogate at the end of a redacted tool payload.
use super::*;
fn safe<'a>(v: L<'a>, limit: f64) -> Result<L<'a>> {
    if v.nullish()? {
        return text(v, "");
    }
    let value = if v.kind()? == sys::ValueType::napi_string {
        v
    } else {
        call(
            v.global()?.get(c"JSON")?,
            c"stringify",
            &[v, null(v)?, num(v, 2.)?],
        )?
    };
    let masked = replace(
        value,
        r"(authorization|api[-_]?key|token|cookie|secret)(\s*[:=]\s*)([^\s,;]+)",
        "gi",
        "$1$2[REDACTED]",
    )?;
    slice(
        replace(
            masked,
            r"Bearer\s+[A-Za-z0-9._~+/-]+",
            "gi",
            "Bearer [REDACTED]",
        )?,
        0.,
        Some(limit),
    )
}
pub(super) fn project<'a>(state: L<'a>, raw: L<'a>, turn: L<'a>) -> Result<L<'a>> {
    let p = raw.optional(c"payload")?;
    let ty = raw.optional(c"type")?;
    let mut at = raw.optional(c"timestamp")?;
    if !at.truthy()? {
        at = call(
            state.global()?.get(c"Date")?.construct(&[])?,
            c"toISOString",
            &[],
        )?;
    }
    let tag = s(p.optional(c"type")?)?;
    let kind = if ty.is_string("session_meta")? {
        "session_meta"
    } else if !p.truthy()? || !object(p)? {
        return null(state);
    } else if ty.is_string("event_msg")? {
        match tag.as_str() {
            "task_started" => "turn_start",
            "user_message" => "user",
            "agent_message" => "assistant",
            "task_complete" => "turn_complete",
            "turn_aborted" | "stream_error" | "error" => "error",
            _ => return null(state),
        }
    } else if ty.is_string("response_item")? {
        match tag.as_str() {
            "custom_tool_call" | "function_call" | "local_shell_call" => "tool_start",
            "custom_tool_call_output" | "function_call_output" | "local_shell_call_output" => {
                "tool_result"
            }
            _ => return null(state),
        }
    } else {
        return null(state);
    };
    let e = fields(state, &[("kind", text(state, kind)?), ("at", at)])?;
    if kind == "session_meta" {
        e.set(
            c"sessionId",
            or(
                p.optional(c"id")?,
                or(p.optional(c"session_id")?, null(e)?)?,
            )?,
        )?;
    } else {
        e.set(
            c"turnId",
            match kind {
                "turn_start" => or(p.get(c"turn_id")?, null(e)?)?,
                "turn_complete" => or(p.get(c"turn_id")?, turn)?,
                _ => turn,
            },
        )?;
        match kind {
            "user" | "assistant" | "error" => {
                if kind == "assistant" {
                    e.set(c"phase", or(p.get(c"phase")?, null(e)?)?)?;
                }
                e.set(
                    c"text",
                    string(or(
                        p.get(c"message")?,
                        if kind == "error" {
                            p.get(c"type")?
                        } else {
                            text(p, "")?
                        },
                    )?)?,
                )?;
            }
            "turn_complete" => e.set(c"durationMs", or(p.get(c"duration_ms")?, null(e)?)?)?,
            "tool_start" | "tool_result" => {
                e.set(
                    c"callId",
                    or(p.get(c"call_id")?, or(p.get(c"id")?, null(e)?)?)?,
                )?;
                if kind == "tool_start" {
                    e.set(c"name", or(p.get(c"name")?, p.get(c"type")?)?)?;
                    e.set(
                        c"input",
                        safe(coalesce(p.get(c"input")?, p.get(c"arguments")?)?, 8000.)?,
                    )?;
                } else {
                    e.set(c"text", safe(p.get(c"output")?, 12000.)?)?;
                }
            }
            _ => {}
        }
    }
    let parts = array(e)?;
    for k in [c"at", c"kind", c"turnId", c"callId", c"phase", c"text"] {
        push(parts, or(e.get(k)?, text(e, "")?)?)?;
    }
    e.set(
        c"id",
        slice(hash(state, join(parts, "|")?)?, 0., Some(24.))?,
    )?;
    Ok(e)
}
