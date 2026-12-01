//! Synchronous compatibility API. Rust owns validation, snapshot publication and
//! lifecycle. V8 handles preserve get() identity and shallow message tool inputs.
//! The existing native atomic writer is reused through its binding callback.
use crate::host_api::*;
use multicc_core::session_share as model;
use napi_derive::napi;
fn fail<'a>(p: L<'a>, message: &str) -> Result<L<'a>> {
    Err(error_value(p, message)?.throw_error())
}
fn password<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let v = a[0];
    if v.nullish()? || v.equals(text(p, "")?)? {
        return null(p);
    }
    let v = string(v)?;
    if fold_string(v)?.len() > 4096 {
        return fail(p, "share password is too long");
    }
    Ok(v)
}
fn expiry<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let v = a[0];
    if v.nullish()? || v.equals(text(p, "")?)? {
        return null(p);
    }
    let n = v.explicit_number()?;
    if !n.is_finite() || n.fract() != 0. || n <= 0. || n > 9007199254740991. {
        return fail(p, "invalid share expiry");
    }
    num(p, n)
}
fn base<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    if a[0].nullish()? || a[0].equals(text(p, "")?)? {
        return null(p);
    }
    let value = call(string(a[0])?, c"trim", &[])?;
    if !value.truthy()? {
        return null(p);
    }
    if value.get(c"length")?.number()? > 2048. {
        return fail(p, "invalid share base url");
    }
    // WHATWG URL is a host primitive; retain Node's exact origin/IDNA behavior.
    let Some(url) = p.catch(|| p.global()?.get(c"URL")?.construct(&[value]))? else {
        return fail(p, "invalid share base url");
    };
    let protocol = fold_string(url.get(c"protocol")?)?;
    if !matches!(protocol.as_str(), "http:" | "https:")
        || url.get(c"username")?.truthy()?
        || url.get(c"password")?.truthy()?
    {
        return fail(p, "invalid share base url");
    }
    url.get(c"origin")
}
fn public<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let r = a[0];
    let out = pick(r, &[c"token", c"sessionId", c"access"])?;
    out.set(c"type", fallback(r.get(c"type")?, "session".into())?)?;
    let count = if r.get(c"type")?.equals(text(p, "messages")?)? {
        let m = r.get(c"messages")?;
        if m.truthy()? {
            m.get(c"length")?
        } else {
            num(p, 0.)?
        }
    } else {
        undef(p)?
    };
    out.set(c"messageCount", count)?;
    out.set(c"hasPassword", flag(p, r.get(c"pwHash")?.truthy()?)?)?;
    out.set(c"expiresAt", fallback(r.get(c"expiresAt")?, V::Null)?)?;
    out.set(c"createdAt", r.get(c"createdAt")?)?;
    for key in [c"label", c"publicBaseUrl"] {
        out.set(key, fallback(r.get(key)?, V::Null)?)?;
    }
    Ok(out)
}
fn expired(p: L<'_>, r: L<'_>) -> Result<bool> {
    Ok(r.truthy()?
        && r.get(c"expiresAt")?.truthy()?
        && call(p.global()?.get(c"Date")?, c"now", &[])?.number()?
            > r.get(c"expiresAt")?.explicit_number()?)
}
fn save<'a>(p: L<'a>, next: L<'a>) -> Result<()> {
    p.get(c"write")?.call_plain(&[p.get(c"file")?, next])?;
    p.set(c"shares", next)
}
fn drop_key<'a>(next: L<'a>, token: L<'a>) -> Result<()> {
    call(
        next.global()?.get(c"Reflect")?,
        c"deleteProperty",
        &[next, token],
    )?;
    Ok(())
}
fn best_save<'a>(p: L<'a>, next: L<'a>, operation: &str) -> Result<bool> {
    match save(p, next) {
        Ok(()) => Ok(true),
        Err(e) => {
            let error = p.exception_value()?;
            let code = if let Some(error) = error {
                let code = error.get(c"code")?;
                if code.kind()? == sys::ValueType::napi_string {
                    code
                } else {
                    text(p, "UNKNOWN")?
                }
            } else {
                let _ = e;
                text(p, "UNKNOWN")?
            };
            call(
                p.global()?.get(c"console")?,
                c"error",
                &[
                    text(p, "[share] persistence failed")?,
                    fields(p, &[("operation", text(p, operation)?), ("code", code)])?,
                ],
            )?;
            Ok(false)
        }
    }
}
fn get<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let r = p.get(c"shares")?.get_key(a[0])?;
    if !r.truthy()? {
        return null(p);
    }
    if expired(p, r)? {
        let next = spread(p.get(c"shares")?)?;
        drop_key(next, a[0])?;
        best_save(p, next, "expire")?;
        return null(p);
    }
    Ok(r)
}
fn create_record<'a>(
    p: L<'a>,
    session: L<'a>,
    messages: Option<L<'a>>,
    options: L<'a>,
) -> Result<L<'a>> {
    let o = default_object(options)?;
    if let Some(m) = messages {
        if !m.is_array()? || m.get(c"length")?.number()? == 0. {
            return fail(p, "no messages to share");
        }
    }
    let pw = password(p, &mut [o.get(c"password")?])?;
    let operate = messages.is_none() && o.get(c"access")?.equals(text(p, "operate")?)?;
    if operate && !pw.truthy()? {
        return fail(p, "operate share requires a password");
    }
    let token = text(
        p,
        &model::random(18, true).map_err(napi::Error::from_reason)?,
    )?;
    let r = fields(
        p,
        &[
            ("token", token),
            ("sessionId", session),
            ("access", text(p, if operate { "operate" } else { "view" })?),
        ],
    )?;
    if let Some(messages) = messages {
        r.set(c"type", text(p, "messages")?)?;
        r.set(c"publicBaseUrl", base(p, &mut [o.get(c"publicBaseUrl")?])?)?;
        let rows = array(p)?;
        messages.for_each(|m| {
            let content = m.get(c"content")?;
            let row = fields(
                p,
                &[
                    (
                        "role",
                        text(
                            p,
                            if m.get(c"role")?.equals(text(p, "user")?)? {
                                "user"
                            } else {
                                "assistant"
                            },
                        )?,
                    ),
                    (
                        "content",
                        if content.kind()? == sys::ValueType::napi_string {
                            content
                        } else {
                            text(p, "")?
                        },
                    ),
                ],
            )?;
            let tools = m.get(c"tools")?;
            let out = if tools.is_array()? {
                let out = array(p)?;
                tools.for_each(|t| {
                    call(out, c"push", &[pick(t, &[c"name", c"input"])?])?;
                    Ok(())
                })?;
                out
            } else {
                undef(p)?
            };
            row.set(c"tools", out)?;
            row.set(c"ts", fallback(m.get(c"ts")?, V::Null)?)?;
            call(rows, c"push", &[row])?;
            Ok(())
        })?;
        r.set(c"messages", rows)?;
    }
    r.set(c"createdAt", call(p.global()?.get(c"Date")?, c"now", &[])?)?;
    r.set(c"expiresAt", expiry(p, &mut [o.get(c"expiresAt")?])?)?;
    r.set(c"label", fallback(o.get(c"label")?, V::Null)?)?;
    if messages.is_none() {
        r.set(c"publicBaseUrl", base(p, &mut [o.get(c"publicBaseUrl")?])?)?;
    }
    r.set(c"salt", null(p)?)?;
    r.set(c"pwHash", null(p)?)?;
    r.set(
        c"secret",
        text(
            p,
            &model::random(16, false).map_err(napi::Error::from_reason)?,
        )?,
    )?;
    if pw.truthy()? {
        let salt = model::random(16, false).map_err(napi::Error::from_reason)?;
        r.set(c"salt", text(p, &salt)?)?;
        r.set(
            c"pwHash",
            text(
                p,
                &model::hash(&fold_string(pw)?, &salt).map_err(napi::Error::from_reason)?,
            )?,
        )?;
    }
    let next = spread(p.get(c"shares")?)?;
    next.define_key(token, r)?;
    save(p, next)?;
    public(p, &mut [r])
}
fn verify<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let r = get(p, &mut [a[0]])?;
    if !r.truthy()? {
        return flag(p, false);
    }
    if !r.get(c"pwHash")?.truthy()? {
        return flag(p, true);
    }
    let Some(pw) = p.catch(|| password(p, &mut [a[1]]))? else {
        return flag(p, false);
    };
    if !pw.truthy()? {
        return flag(p, false);
    }
    let salt = r.get(c"salt")?;
    let stored = r.get(c"pwHash")?;
    let hash = if salt.kind()? == sys::ValueType::napi_string {
        text(
            p,
            &model::hash(&fold_string(pw)?, &fold_string(salt)?)
                .map_err(napi::Error::from_reason)?,
        )?
    } else {
        // Node validates BufferSource and rejects missing or malformed salts.
        let bytes = call(p.get(c"crypto")?, c"scryptSync", &[pw, salt, num(p, 32.)?])?;
        call(bytes, c"toString", &[text(p, "hex")?])?
    };
    if stored.kind()? == sys::ValueType::napi_string {
        return flag(p, model::equal(&fold_string(hash)?, &fold_string(stored)?));
    }
    let buffer = p.global()?.get(c"Buffer")?;
    let actual = call(buffer, c"from", &[hash])?;
    let expected = call(buffer, c"from", &[stored])?;
    if !actual.get(c"length")?.equals(expected.get(c"length")?)? {
        return flag(p, false);
    }
    call(p.get(c"crypto")?, c"timingSafeEqual", &[actual, expected])
}
fn cookie<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let secret = a[0].get(c"secret")?;
    let token = a[0].get(c"token")?;
    if secret.kind()? == sys::ValueType::napi_string && token.kind()? == sys::ValueType::napi_string
    {
        return text(
            p,
            &model::cookie(&fold_string(secret)?, &fold_string(token)?),
        );
    }
    // Preserve the host crypto ABI for key objects and typed arrays. Corrupt
    // JSON records fail its type checks before a cookie can be minted.
    let hmac = call(
        p.get(c"crypto")?,
        c"createHmac",
        &[text(p, "sha256")?, secret],
    )?;
    let hmac = call(hmac, c"update", &[token])?;
    call(hmac, c"digest", &[text(p, "hex")?])
}
#[napi]
pub fn session_share_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let loaded = p.catch(|| {
        let bytes = std::fs::read(fold_string(p.get(c"file")?)?)
            .map_err(|e| napi::Error::from_reason(e.to_string()))?;
        json_call(p, c"parse", text(p, &String::from_utf8_lossy(&bytes))?)
    })?;
    let shares = match loaded {
        Some(v) if v.truthy()? && object(v)? && !v.is_array()? => v,
        _ => fields(p, &[])?,
    };
    p.set(c"shares", shares)?;
    let api = defaulted_methods(
        p,
        &[
            ("normalizePassword", 1, 1, password),
            ("normalizeExpiresAt", 1, 1, expiry),
            ("normalizePublicBaseUrl", 1, 1, base),
            ("publicRec", 1, 1, public),
            ("get", 1, 1, get),
            ("verifyPassword", 2, 2, verify),
            ("authCookieValue", 1, 1, cookie),
            ("cookieName", 1, 1, |p, a| {
                text(p, &format!("multicc_share_{}", fold_string(a[0])?))
            }),
            ("create", 1, 2, |p, a| create_record(p, a[0], None, a[1])),
            ("createMessageShare", 2, 3, |p, a| {
                create_record(p, a[0], Some(a[1]), a[2])
            }),
            ("listForSession", 1, 1, |p, a| {
                let rows = array(p)?;
                call(p.global()?.get(c"Object")?, c"values", &[p.get(c"shares")?])?.for_each(
                    |r| {
                        if r.get(c"sessionId")?.equals(a[0])? && !expired(p, r)? {
                            call(rows, c"push", &[public(p, &mut [r])?])?;
                        }
                        Ok(())
                    },
                )?;
                Ok(rows)
            }),
            ("remove", 1, 1, |p, a| {
                if !p.get(c"shares")?.get_key(a[0])?.truthy()? {
                    return flag(p, false);
                }
                let next = spread(p.get(c"shares")?)?;
                drop_key(next, a[0])?;
                save(p, next)?;
                flag(p, true)
            }),
            ("removeForSession", 1, 1, |p, a| {
                let next = spread(p.get(c"shares")?)?;
                let mut n = 0;
                call(p.global()?.get(c"Object")?, c"keys", &[next])?.for_each(|key| {
                    let r = next.get_key(key)?;
                    if r.get(c"sessionId")?.equals(a[0])?
                        && !fallback(r.get(c"type")?, "session".into())?
                            .equals(text(p, "messages")?)?
                    {
                        drop_key(next, key)?;
                        n += 1;
                    }
                    Ok(())
                })?;
                if n > 0 && !best_save(p, next, "remove-for-session")? {
                    n = 0;
                }
                num(p, n as f64)
            }),
            ("access", 1, 2, |p, a| {
                let o = default_object(a[1])?;
                let cookies = with_default(o.get(c"cookies")?, fields(p, &[])?)?;
                let pw = o.get(c"password")?;
                let r = get(p, &mut [a[0]])?;
                if !r.truthy()? {
                    return null(p);
                }
                let mut allowed = !r.get(c"pwHash")?.truthy()?;
                if !allowed {
                    let c = cookies
                        .get_key(text(p, &format!("multicc_share_{}", fold_string(a[0])?))?)?;
                    allowed = c.truthy()?
                        && p.get(c"equal")?
                            .call_plain(&[c, cookie(p, &mut [r])?])?
                            .truthy()?;
                    if !allowed && pw.truthy()? {
                        allowed = verify(p, &mut [a[0], pw])?.truthy()?;
                    }
                }
                if allowed {
                    pick(r, &[c"access", c"sessionId"])
                } else {
                    null(p)
                }
            }),
        ],
    )?;
    api.set(c"MAX_SHARE_PASSWORD_BYTES", num(p, 4096.)?)?;
    api.set(c"MAX_PUBLIC_BASE_URL_LENGTH", num(p, 2048.)?)?;
    Ok(api.raw())
}
