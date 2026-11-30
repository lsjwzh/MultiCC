use super::*;
use multicc_core::network_policy::is_loopback_host;
use std::net::IpAddr;

pub(super) fn txt(s: L<'_>) -> Result<L<'_>> {
    fields(
        s,
        &[("pv", text(s, "1")?), ("product", text(s, "multicc")?)],
    )
}
fn trimmed(v: L<'_>) -> Result<String> {
    let value = string(fallback(v, "".into())?)?;
    fold_string(call(value, c"trim", &[])?)
}
fn ip(host: &str) -> Option<IpAddr> {
    if let Some((v6, zone)) = host.split_once('%') {
        if !zone.is_empty()
            && zone
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b':' | b'-'))
        {
            return v6.parse().ok().map(IpAddr::V6);
        }
        return None;
    }
    host.parse().ok()
}
fn loopback(host: &str) -> bool {
    if is_loopback_host(host) {
        return true;
    }
    match ip(host) {
        Some(IpAddr::V6(addr)) => {
            addr.is_loopback() || addr.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
        Some(IpAddr::V4(addr)) => addr.is_loopback(),
        None => false,
    }
}
fn failure(s: L<'_>) -> Result<Option<&'static str>> {
    let host = trimmed(s.get(c"host")?)?;
    let reason = if s.get(c"shuttingDown")?.truthy()? {
        "shutting_down"
    } else if !s.get(c"listening")?.truthy()? {
        "not_listening"
    } else if host.is_empty() || loopback(&host) {
        "loopback_bind"
    } else if !s.get(c"allowRemote")?.is_true()? {
        "remote_not_allowed"
    } else if fold_string(fallback(s.get(c"accessToken")?, "".into())?)?.is_empty() {
        "missing_access_token"
    } else {
        let port = s.get(c"port")?.number_value()?;
        if port.is_some_and(|n| (1. ..=65535.).contains(&n) && n.fract() == 0.) {
            return Ok(None);
        }
        "invalid_port"
    };
    Ok(Some(reason))
}
pub(super) fn eligibility<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    match failure(default_object(a[0])?)? {
        Some(reason) => text(p, reason),
        None => null(p),
    }
}
fn name(host: L<'_>) -> Result<String> {
    let raw = trimmed(host)?;
    let short = raw
        .split('.')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("Server");
    let mut label = format!("MultiCC {short}");
    if label.len() > 63 {
        let mut end = 63;
        while !label.is_char_boundary(end) {
            end -= 1;
        }
        label.truncate(end);
    }
    Ok(label)
}
pub(super) fn instance_name<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    text(p, &name(a[0])?)
}
fn options<'a>(s: L<'a>, hostname: L<'a>) -> Result<L<'a>> {
    let host = trimmed(s.get(c"host")?)?;
    let out = fields(
        s,
        &[
            ("name", text(s, &name(hostname)?)?),
            ("type", text(s, "multicc")?),
            ("protocol", text(s, "tcp")?),
            ("port", s.get(c"port")?),
            ("txt", txt(s)?),
        ],
    )?;
    if host == "0.0.0.0" {
        out.set(c"disabledIpv6", flag(s, true)?)?;
    } else if host != "::" {
        if let Some(addr) = ip(&host) {
            out.set(c"restrictedAddresses", list(s, &[text(s, &host)?])?)?;
            if addr.is_ipv4() {
                out.set(c"disabledIpv6", flag(s, true)?)?;
            }
        }
    }
    Ok(out)
}
pub(super) fn service_options<'a>(_: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    options(a[0], a[1])
}
fn log<'a>(s: L<'a>, level: &CStr, event: &str, data: L<'a>) -> Result<()> {
    let logger = s.get(c"logger")?;
    let writer = logger.optional(level)?;
    if callable(writer)? {
        writer.call(logger, &[text(s, event)?, data])?;
    }
    Ok(())
}
fn warning<'a>(s: L<'a>, event: &str, error: L<'a>) -> Result<()> {
    let msg = if error.truthy()? {
        error.get(c"message")?
    } else {
        error
    };
    log(s, c"warn", event, fields(s, &[("error", msg)])?)
}
fn close<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let current = s.get(c"responder")?;
    let active = s.get(c"active")?;
    s.set(c"responder", null(s)?)?;
    s.set(c"key", null(s)?)?;
    s.set(c"active", flag(s, false)?)?;
    if !current.truthy()? {
        return Ok(active);
    }
    let frame = fields(s, &[("s", s), ("active", active)])?;
    let work = async_result(s, || call(current, c"shutdown", &[]))?;
    let work = then(work, frame, |f, _| {
        let s = f.get(c"s")?;
        if f.get(c"active")?.truthy()? {
            log(s, c"info", "lan_discovery_stopped", fields(s, &[])?)?;
        }
        undef(s)
    })?;
    let work = recover(work, s, |s, a| {
        warning(s, "lan_discovery_stop_failed", a[0])?;
        undef(s)
    })?;
    then(work, active, constant)
}
fn publish<'a>(f: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let s = f.get(c"s")?;
    let work = async_result(f, || {
        let next = s.get(c"responderFactory")?.call_plain(&[])?;
        f.set(c"next", next)?;
        let opts = options(f.get(c"state")?, s.get(c"getHostname")?.call_plain(&[])?)?;
        f.set(c"options", opts)?;
        let service = call(next, c"createService", &[opts])?;
        s.set(c"responder", next)?;
        s.set(c"key", f.get(c"key")?)?;
        call(service, c"advertise", &[])
    })?;
    let work = then(work, f, |f, _| {
        let s = f.get(c"s")?;
        s.set(c"active", flag(s, true)?)?;
        log(
            s,
            c"info",
            "lan_discovery_published",
            fields(
                s,
                &[
                    ("host", f.get(c"host")?),
                    ("port", f.get(c"state")?.get(c"port")?),
                    ("service", text(s, "_multicc._tcp")?),
                    ("instance", f.get(c"options")?.get(c"name")?),
                ],
            )?,
        )?;
        flag(s, true)
    })?;
    recover(work, f, |f, a| {
        let s = f.get(c"s")?;
        let next = f.get(c"next")?;
        if s.get(c"responder")?.equals(next)? {
            s.set(c"responder", null(s)?)?;
            s.set(c"key", null(s)?)?;
        }
        f.set(c"error", a[0])?;
        let stopped = if next.truthy()? {
            let work = async_result(s, || call(next, c"shutdown", &[]))?;
            recover(work, s, |s, a| {
                warning(s, "lan_discovery_stop_failed", a[0])?;
                undef(s)
            })?
        } else {
            undef(s)?
        };
        then(stopped, f, |f, _| {
            warning(
                f.get(c"s")?,
                "lan_discovery_publish_failed",
                f.get(c"error")?,
            )?;
            flag(f, false)
        })
    })
}
fn reconcile<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let state = match s.get(c"readState")?.call_plain(&[]) {
        Ok(state) if state.truthy()? => state,
        Ok(_) => fields(s, &[])?,
        Err(error) => {
            let cause = match s.exception_value()? {
                Some(cause) => cause,
                None => error_value(s, &error.reason)?,
            };
            warning(s, "lan_discovery_state_failed", cause)?;
            return then(close(s, &mut [])?, flag(s, false)?, constant);
        }
    };
    if failure(state)?.is_some() {
        return then(close(s, &mut [])?, flag(s, false)?, constant);
    }
    let host = trimmed(state.get(c"host")?)?;
    let key = text(s, &format!("{host}:{}", fold_string(state.get(c"port")?)?))?;
    if s.get(c"active")?.truthy()? && s.get(c"key")?.equals(key)? {
        return flag(s, true);
    }
    let f = fields(
        s,
        &[
            ("s", s),
            ("key", key),
            ("host", text(s, &host)?),
            ("state", state),
            ("next", null(s)?),
        ],
    )?;
    then(close(s, &mut [])?, f, publish)
}
fn enqueue(s: L<'_>, run: Action) -> Result<L<'_>> {
    let job = function(s, "", 0, 0, run)?;
    let work = call(s.get(c"tail")?, c"then", &[job, job])?;
    let ignored = function(s, "", 0, 0, noop)?;
    s.set(c"tail", call(work, c"then", &[ignored, ignored])?)?;
    Ok(work)
}
pub(super) fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let opts = default_object(a[0])?;
    let read = opts.get(c"readState")?;
    if !callable(read)? {
        return Err(p.type_error("readState must be a function"));
    }
    let s = fields(
        p,
        &[
            ("readState", read),
            ("active", flag(p, false)?),
            ("key", null(p)?),
            ("responder", null(p)?),
            ("tail", resolved(undef(p)?)?),
            (
                "logger",
                with_default(opts.get(c"logger")?, p.global()?.get(c"console")?)?,
            ),
        ],
    )?;
    for key in [c"responderFactory", c"getHostname"] {
        s.set(key, with_default(opts.get(key)?, p.get(key)?)?)?;
    }
    methods(
        s,
        &[
            ("reconcile", 0, |s, _| enqueue(s, reconcile)),
            ("stop", 0, |s, _| enqueue(s, close)),
            ("status", 0, |s, _| pick(s, &[c"active", c"key"])),
        ],
    )
}
