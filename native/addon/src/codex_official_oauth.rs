//! Codex PKCE authorization, token validation and callback ownership.
use crate::event_push_ports::util::*;
use napi_derive::napi;
mod listener;

const ISSUER: &str = "https://auth.openai.com";
const AUTHORIZE: &str = "/oauth/authorize";
const TOKEN: &str = "/oauth/token";
const CLIENT: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const CALLBACK: &str = "/auth/callback";
const HOST: &str = "127.0.0.1";
const SCOPE: &str = "openid profile email offline_access api.connectors.read api.connectors.invoke";
const ORIGINATOR: &str = "codex_cli_rs";
fn error<'a>(p: L<'a>, message: L<'a>, status: L<'a>) -> Result<L<'a>> {
    p.get(c"CodexOAuthError")?
        .construct(&[message, fields(p, &[("status", status)])?])
}
fn fault<'a>(p: L<'a>, message: &str) -> Result<L<'a>> {
    Err(error(p, text(p, message)?, null(p)?)?.throw_error())
}
fn clean(v: L<'_>) -> Result<L<'_>> {
    string(or(v, text(v, "")?)?)
}
fn base64<'a>(p: L<'a>, buffer: L<'a>) -> Result<L<'a>> {
    call(
        call(p.get(c"Buffer")?, c"from", &[buffer])?,
        c"toString",
        &[text(p, "base64url")?],
    )
}
fn random(p: L<'_>, n: f64) -> Result<L<'_>> {
    base64(p, call(p.get(c"crypto")?, c"randomBytes", &[num(p, n)?])?)
}
fn pkce(p: L<'_>) -> Result<L<'_>> {
    let verifier = random(p, 32.)?;
    let hash = call(p.get(c"crypto")?, c"createHash", &[text(p, "sha256")?])?;
    let digest = call(call(hash, c"update", &[verifier])?, c"digest", &[])?;
    fields(
        p,
        &[
            ("codeVerifier", verifier),
            ("codeChallenge", base64(p, digest)?),
        ],
    )
}
fn redirect<'a>(p: L<'a>, port: L<'a>) -> Result<L<'a>> {
    cat(
        p,
        &[text(p, "http://127.0.0.1:")?, port, text(p, CALLBACK)?],
    )
}
fn authorize<'a>(p: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let options = with_default(options, obj(p)?)?;
    let state = options.get(c"state")?;
    let challenge = options.get(c"codeChallenge")?;
    let redirect = options.get(c"redirectUri")?;
    let issuer = with_default(options.get(c"issuer")?, text(p, ISSUER)?)?;
    if !redirect.truthy()? {
        return fault(p, "redirectUri is required (bind the listener first)");
    }
    let params = fields(
        p,
        &[
            ("client_id", text(p, CLIENT)?),
            ("response_type", text(p, "code")?),
            ("redirect_uri", redirect),
            ("scope", text(p, SCOPE)?),
            ("state", clean(state)?),
            ("code_challenge", clean(challenge)?),
            ("code_challenge_method", text(p, "S256")?),
            ("id_token_add_organizations", text(p, "true")?),
            ("codex_cli_simplified_flow", text(p, "true")?),
            ("originator", text(p, ORIGINATOR)?),
        ],
    )?;
    let params = p.global()?.get(c"URLSearchParams")?.construct(&[params])?;
    cat(
        p,
        &[
            issuer,
            text(p, AUTHORIZE)?,
            text(p, "?")?,
            call(params, c"toString", &[])?,
        ],
    )
}
fn claims<'a>(p: L<'a>, token: L<'a>) -> Result<L<'a>> {
    Ok(p.catch(|| {
        let payload = call(clean(token)?, c"split", &[text(p, ".")?])?.element(1)?;
        if !payload.truthy()? {
            return obj(p);
        }
        let data = call(
            p.get(c"Buffer")?,
            c"from",
            &[payload, text(p, "base64url")?],
        )?;
        let claims = parse(call(data, c"toString", &[text(p, "utf8")?])?)?;
        if !claims.truthy()? || !object(claims)? {
            return obj(p);
        }
        let auth = claims.get_key(text(p, "https://api.openai.com/auth")?)?;
        let email = claims.get(c"email")?;
        let name = claims.get(c"name")?;
        fields(
            p,
            &[
                (
                    "email",
                    if email.kind()? == sys::ValueType::napi_string {
                        email
                    } else {
                        text(p, "")?
                    },
                ),
                (
                    "name",
                    if name.kind()? == sys::ValueType::napi_string {
                        name
                    } else {
                        text(p, "")?
                    },
                ),
                (
                    "auth",
                    if auth.truthy()? && object(auth)? {
                        auth
                    } else {
                        obj(p)?
                    },
                ),
            ],
        )
    })?
    .unwrap_or(obj(p)?))
}
fn auth_file<'a>(p: L<'a>, tokens: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let options = with_default(options, obj(p)?)?;
    let clock = options.get(c"now")?;
    let field = |key| -> Result<L<'a>> {
        clean(if tokens.truthy()? {
            tokens.get(key)?
        } else {
            tokens
        })
    };
    let id = field(c"id_token")?;
    let access = field(c"access_token")?;
    let refresh = field(c"refresh_token")?;
    if !access.truthy()? {
        return fault(p, "token response missing access_token");
    }
    if !refresh.truthy()? {
        return fault(p, "token response missing refresh_token");
    }
    let claims = claims(p, id)?;
    let auth = claims.get(c"auth")?;
    let account = auth.get(c"chatgpt_account_id")?;
    let account = if account.kind()? == sys::ValueType::napi_string {
        account
    } else {
        text(p, "")?
    };
    let out_tokens = fields(
        p,
        &[
            ("id_token", id),
            ("access_token", access),
            ("refresh_token", refresh),
        ],
    )?;
    if account.truthy()? {
        out_tokens.set(c"account_id", account)?;
    }
    let now = if clock.undefined()? {
        date_now(p)?
    } else {
        clock.call_plain(&[])?
    };
    fields(
        p,
        &[
            ("email", claims.get(c"email")?),
            ("accountId", account),
            (
                "auth",
                fields(
                    p,
                    &[
                        ("auth_mode", text(p, "chatgpt")?),
                        ("OPENAI_API_KEY", null(p)?),
                        ("tokens", out_tokens),
                        ("last_refresh", iso(now)?),
                    ],
                )?,
            ),
        ],
    )
}
fn exchange<'a>(p: L<'a>, fetch: L<'a>, options: L<'a>) -> Result<L<'a>> {
    async_result(p, || {
        let options = with_default(options, obj(p)?)?;
        let code = options.get(c"code")?;
        let verifier = options.get(c"codeVerifier")?;
        let redirect = options.get(c"redirectUri")?;
        let issuer = with_default(options.get(c"issuer")?, text(p, ISSUER)?)?;
        if !redirect.truthy()? {
            return fault(p, "redirectUri is required");
        }
        let body = p.global()?.get(c"URLSearchParams")?.construct(&[fields(
            p,
            &[
                ("grant_type", text(p, "authorization_code")?),
                ("code", clean(code)?),
                ("redirect_uri", redirect),
                ("client_id", text(p, CLIENT)?),
                ("code_verifier", clean(verifier)?),
            ],
        )?])?;
        let ctrl = p.global()?.get(c"AbortController")?.construct(&[])?;
        let timer = p.global()?.get(c"setTimeout")?.call_plain(&[
            function(ctrl, "", 0, 0, |ctrl, _| call(ctrl, c"abort", &[]))?,
            num(p, 30000.)?,
        ])?;
        let fetched = async_result(p, || {
            fetch.call_plain(&[
                cat(p, &[issuer, text(p, TOKEN)?])?,
                fields(
                    p,
                    &[
                        ("method", text(p, "POST")?),
                        (
                            "headers",
                            fields(
                                p,
                                &[
                                    (
                                        "Content-Type",
                                        text(p, "application/x-www-form-urlencoded")?,
                                    ),
                                    ("Accept", text(p, "application/json")?),
                                ],
                            )?,
                        ),
                        ("body", call(body, c"toString", &[])?),
                        ("signal", ctrl.get(c"signal")?),
                    ],
                )?,
            ])
        })?;
        let fetched = call(
            fetched,
            c"finally",
            &[function(timer, "", 0, 0, |timer, _| {
                timer.global()?.get(c"clearTimeout")?.call_plain(&[timer])
            })?],
        )?;
        then(fetched, p, |p, a| {
            let ctx = fields(p, &[("ports", p), ("response", a[0])])?;
            then(call(a[0], c"text", &[])?, ctx, |ctx, a| {
                let p = ctx.get(c"ports")?;
                let status = ctx.get(c"response")?.get(c"status")?;
                if !status.equals(num(p, 200.)?)? {
                    return Err(error(
                        p,
                        cat(
                            p,
                            &[
                                text(p, "token endpoint HTTP ")?,
                                status,
                                text(p, ": ")?,
                                slice(a[0], 0., Some(200.))?,
                            ],
                        )?,
                        status,
                    )?
                    .throw_error());
                }
                let Some(json) = p.catch(|| parse(a[0]))? else {
                    return Err(
                        error(p, text(p, "token endpoint returned non-JSON")?, status)?
                            .throw_error(),
                    );
                };
                auth_file(p, json, obj(p)?)
            })
        })
    })
}
#[napi]
pub fn codex_official_oauth_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let callback_ports = array_of(p, &[num(p, 1455.)?, num(p, 1457.)?])?;
    p.set(c"callbackPorts", callback_ports)?;
    let out = defaulted_methods(
        p,
        &[
            ("generatePkce", 0, 0, |p, _| pkce(p)),
            ("generateState", 0, 0, |p, _| random(p, 24.)),
            ("redirectUriForPort", 1, 1, |p, a| redirect(p, a[0])),
            ("buildAuthorizeUrl", 0, 1, |p, a| authorize(p, a[0])),
            ("parseIdTokenClaims", 1, 1, |p, a| claims(p, a[0])),
            ("buildAuthFile", 1, 2, |p, a| auth_file(p, a[0], a[1])),
            ("exchangeCode", 1, 2, |p, a| exchange(p, a[0], a[1])),
            ("openCallback", 0, 1, listener::open),
        ],
    )?;
    for (key, value) in [
        (c"ISSUER", ISSUER),
        (c"AUTHORIZE_PATH", AUTHORIZE),
        (c"TOKEN_PATH", TOKEN),
        (c"CLIENT_ID", CLIENT),
        (c"CALLBACK_PATH", CALLBACK),
        (c"CALLBACK_HOST", HOST),
        (c"SCOPE", SCOPE),
        (c"ORIGINATOR", ORIGINATOR),
    ] {
        out.set(key, text(p, value)?)?;
    }
    out.set(c"CALLBACK_PORTS", callback_ports)?;
    out.set(c"LOGIN_TIMEOUT_MS", num(p, 300000.)?)?;
    out.set(c"CodexOAuthError", p.get(c"CodexOAuthError")?)?;
    Ok(out.raw())
}
