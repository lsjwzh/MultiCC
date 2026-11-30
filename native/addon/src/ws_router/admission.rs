use super::*;
use multicc_core::ws_admission::{self, Facts, Step};

fn string_field(v: L<'_>) -> Result<Option<String>> {
    Ok(v.string()?.map(|s| s.to_string_lossy()))
}
fn nullable_text<'a>(p: L<'a>, value: Option<&str>) -> Result<L<'a>> {
    match value {
        Some(v) => text(p, v),
        None => null(p),
    }
}
fn record_facts(s: L<'_>, key: &str, v: L<'_>) -> Result<Facts> {
    // Credential ports may return objects with inherited fields or toJSON.
    // Keep the same serialized authority boundary as the admission kernel.
    let wrapped = fields(s, &[(key, v)])?;
    let encoded = fold_string(json_call(s, c"stringify", wrapped)?)?;
    let value = multicc_core::json_lenient::from_str(&encoded)
        .map_err(|e| napi::Error::from_reason(e.to_string()))?;
    Ok(ws_admission::facts_from(&value))
}

pub(super) fn admit(s: L<'_>, req: L<'_>, url: L<'_>) -> Result<bool> {
    let d = s.get(c"deps")?;
    let ws = s.get(c"ws")?;
    let fields = s.get(c"fields")?;
    let cookies = dep(s, c"parseCookies", &[req.get(c"headers")?.get(c"cookie")?])?;
    let share = query(url, "share")?;
    let token = query(url, "token")?;
    let cookie = cookies.get(c"multicc_auth")?;
    let session = fields.get(c"sessionId")?;
    let auth = d.get(c"authSecurity")?;
    let machines = d.get(c"machines")?;
    let peer_check = d.get(c"isRequestPeerAllowed")?;
    let mut f = Facts {
        shutting_down: dep(s, c"getShuttingDown", &[])?.truthy()?,
        peer_allowed: peer_check.undefined()? || peer_check.call_plain(&[req])?.truthy()?,
        path: fold_string(url.get(c"pathname")?)?,
        share_param: string_field(share)?.unwrap_or_default(),
        session_param: string_field(query(url, "session")?)?,
        addressed_session_id: string_field(session)?,
        addressed_directory_id: string_field(fields.get(c"directoryId")?)?,
        local: dep(s, c"isLocalRequest", &[req])?.truthy()?,
        access_token: dep(s, c"getAccessToken", &[])?.truthy()?,
        has_ticket_param: call(url.get(c"searchParams")?, c"has", &[text(s, "ticket")?])?
            .truthy()?,
        allow_legacy_cookie: d.get(c"allowLegacyWsCookie")?.truthy()?,
        allow_legacy_token: d.get(c"allowLegacyWsToken")?.truthy()?,
        auth_cookie: cookie.truthy()?,
        cookie_valid: cookie.truthy()?
            && optional_call(auth, c"verifyCookie", &[cookie])?.truthy()?,
        token_valid: token.truthy()?
            && optional_call(auth, c"verifyAccessToken", &[token])?.truthy()?,
        machines_present: machines.truthy()?,
        ip: string_field(req.get(c"socket")?.get(c"remoteAddress")?)?,
        session_internal_slot: session.truthy()?
            && call(
                s.get(c"native")?,
                c"sessionIsInternalExecutionSlot",
                &[call(d.get(c"persistedSessions")?, c"get", &[session])?],
            )?
            .truthy()?,
        native_socket: s.get(c"nativeSocket")?.is_true()?,
        ..Facts::default()
    };
    if ws_admission::needs_share_record(&f) {
        let record = call(
            d.get(c"share")?,
            c"access",
            &[share, crate::js_live::fields(s, &[("cookies", cookies)])?],
        )?;
        f.share_access = record_facts(s, "shareAccess", record)?.share_access;
    }
    if f.has_ticket_param && ws_admission::needs_ticket(&f) {
        let ticket = optional_call(
            auth,
            c"consumeWsTicket",
            &[query(url, "ticket")?, url.get(c"pathname")?],
        )?;
        let grant = ticket.optional(c"machineGrantId")?;
        f.machine_active = grant.truthy()?
            && !machines.nullish()?
            && call(machines, c"active", &[grant])?.truthy()?;
        f.consumed_ticket = record_facts(s, "ticket", ticket)?.consumed_ticket;
    }
    for step in ws_admission::plan(&f) {
        match step {
            Step::Metric(name) => {
                call(d.get(c"metrics")?, c"inc", &[text(s, name)?])?;
            }
            Step::InstallSendQueue => {
                call(
                    s.get(c"native")?,
                    c"installWsQueue",
                    &[
                        ws,
                        s.get(c"host")?,
                        s.get(c"id")?,
                        s.get(c"transport")?,
                        s.get(c"registry")?,
                        s.get(c"ports")?.get(c"assign")?,
                    ],
                )?;
            }
            Step::MachineGrant(value) => ws.assign(c"_machineGrantId", text(s, &value)?)?,
            Step::CorrelationId(value) => ws.assign(
                c"_correlationId",
                match value {
                    Some(v) => text(s, &v)?,
                    None => undef(s)?,
                },
            )?,
            Step::SharePermission(value) => {
                ws.assign(c"_sharePerm", nullable_text(s, value.as_deref())?)?
            }
            Step::LegacyWarning { path, mode, ip } => {
                let ip = match ip {
                    Some(ip) => text(s, &ip)?,
                    None => undef(s)?,
                };
                let data = crate::js_live::fields(
                    s,
                    &[
                        ("path", text(s, &path)?),
                        ("mode", text(s, mode)?),
                        ("ip", ip),
                    ],
                )?;
                call(
                    d.get(c"logger")?,
                    c"warn",
                    &[text(s, "legacy_ws_auth")?, data],
                )?;
            }
            Step::SessionMissing => {
                send_frame(
                    s,
                    ws,
                    "error",
                    &[
                        ("error", text(s, "Session does not exist.")?),
                        ("data", text(s, "Session does not exist.\r\n")?),
                    ],
                )?;
            }
            Step::Close { code, reason } => {
                if let Some(code) = code {
                    call(
                        ws,
                        c"close",
                        &[num(s, code.into())?, text(s, reason.unwrap_or_default())?],
                    )?;
                } else {
                    call(ws, c"close", &[])?;
                }
                return Ok(false);
            }
            Step::Accept => return Ok(true),
        }
    }
    Ok(false)
}
