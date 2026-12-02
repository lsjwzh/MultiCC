use super::*;

const NOT_CONFIGURED: &str = "not_configured";

pub(in super::super) fn create_transport<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let options = default_object(a[0])?;
    let file = option(options, c"credentialsFile", || {
        env_var(p, c"MULTICC_FCM_CREDENTIALS")
    })?;
    let fetch = option(options, c"fetchImpl", || p.global()?.get(c"fetch"))?;
    let time = option(options, c"now", || clock(p))?;
    let timeout = option(options, c"timeoutMs", || num(p, 10000.))?;
    let read = function(state(p, &[("file", file)])?, "read", 0, 0, |p, _| {
        parse(call(
            require(p, "node:fs")?,
            c"readFileSync",
            &[p.get(c"file")?, text(p, "utf8")?],
        )?)
    })?;
    let ctx = state(p, &[("fetch", fetch), ("now", time), ("timeout", timeout)])?;
    let fresh = function(time, "fresh", 1, 1, |time, a| {
        let bound = add_number(apply(time, &[])?, 60000.)?;
        let expires = a[0];
        let value = if expires.kind()? == sys::ValueType::napi_string
            && bound.kind()? == sys::ValueType::napi_string
        {
            expires.coerce_string()?.as_units() > bound.coerce_string()?.as_units()
        } else {
            expires.number()? > bound.number()?
        };
        flag(time, value)
    })?;
    let add = function(p, "add", 2, 2, |_, a| add_number(a[0], a[1].number()?))?;
    let disabled = function(p, "disabled", 0, 0, |p, _| {
        function(p, "send", 2, 2, |p, _| {
            resolved(fields(
                p,
                &[("ok", flag(p, false)?), ("code", text(p, NOT_CONFIGURED)?)],
            )?)
        })
    })?;
    call(
        native(p)?,
        c"fcmTransport",
        &[fields(
            p,
            &[
                ("read", read),
                (
                    "now",
                    function(time, "now", 0, 0, |time, _| apply(time, &[]))?,
                ),
                ("fresh", fresh),
                ("add", add),
                (
                    "refresh",
                    function(ctx, "refresh", 2, 2, |p, a| {
                        async_result(p, || refresh(p, a[0], a[1]))
                    })?,
                ),
                ("tokenReader", ports(p)?.get(c"fcmTokenReader")?),
                ("disabled", disabled),
                ("sender", function(ctx, "sender", 3, 3, sender)?),
            ],
        )?],
    )
}

fn post<'a>(p: L<'a>, url: L<'a>, headers: L<'a>, body: L<'a>) -> Result<L<'a>> {
    let signal = call(
        p.global()?.get(c"AbortSignal")?,
        c"timeout",
        &[p.get(c"timeout")?],
    )?;
    let req = fields(
        p,
        &[
            ("method", text(p, "POST")?),
            ("headers", headers),
            ("body", body),
            ("redirect", text(p, "error")?),
            ("signal", signal),
        ],
    )?;
    then(apply(p.get(c"fetch")?, &[url, req])?, p, |_, a| {
        let response = a[0];
        then(call(response, c"json", &[])?, response, |response, a| {
            fields(response, &[("response", response), ("body", a[0])])
        })
    })
}

fn encode<'a>(p: L<'a>, value: L<'a>) -> Result<L<'a>> {
    let buffer = call(p.global()?.get(c"Buffer")?, c"from", &[stringify(value)?])?;
    call(buffer, c"toString", &[text(p, "base64url")?])
}

fn refresh<'a>(p: L<'a>, credentials: L<'a>, cache: L<'a>) -> Result<L<'a>> {
    let now = apply(p.get(c"now")?, &[])?.number()?;
    let header = encode(
        p,
        fields(p, &[("alg", text(p, "RS256")?), ("typ", text(p, "JWT")?)])?,
    )?;
    let claims = call(
        native(p)?,
        c"fcmTokenClaims",
        &[
            credentials.get(c"client_email")?,
            num(p, (now / 1000.).floor())?,
        ],
    )?;
    let input = cat(p, &[header, text(p, ".")?, encode(p, claims)?])?;
    let signer = call(
        require(p, "node:crypto")?,
        c"createSign",
        &[text(p, "RSA-SHA256")?],
    )?;
    let signer = call(signer, c"update", &[input])?;
    let signature = call(
        signer,
        c"sign",
        &[credentials.get(c"private_key")?, text(p, "base64url")?],
    )?;
    let form = p.global()?.get(c"URLSearchParams")?.construct(&[fields(
        p,
        &[
            (
                "grant_type",
                text(p, "urn:ietf:params:oauth:grant-type:jwt-bearer")?,
            ),
            ("assertion", cat(p, &[input, text(p, ".")?, signature])?),
        ],
    )?])?;
    let job = post(
        p,
        text(p, "https://oauth2.googleapis.com/token")?,
        fields(
            p,
            &[(
                "Content-Type",
                text(p, "application/x-www-form-urlencoded")?,
            )],
        )?,
        call(form, c"toString", &[])?,
    )?;
    then(job, cache, |cache, a| {
        call(
            cache,
            c"remember",
            &[a[0].get(c"response")?, a[0].get(c"body")?],
        )
    })
}

fn sender<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let send = state(
        p,
        &[
            ("transport", p),
            ("url", a[0]),
            ("accessToken", a[1]),
            ("invalidate", a[2]),
        ],
    )?;
    function(send, "send", 2, 2, |send, a| {
        let delivery = state(send, &[("send", send), ("token", a[0]), ("data", a[1])])?;
        let job = async_result(send, || {
            then(apply(send.get(c"accessToken")?, &[])?, delivery, |p, a| {
                let send = p.get(c"send")?;
                let transport = send.get(c"transport")?;
                let addon = native(p)?;
                let headers = fields(
                    p,
                    &[
                        ("Authorization", cat(p, &[text(p, "Bearer ")?, a[0]])?),
                        ("Content-Type", text(p, "application/json")?),
                    ],
                )?;
                let message = call(addon, c"fcmMessage", &[p.get(c"token")?, p.get(c"data")?])?;
                let job = post(transport, send.get(c"url")?, headers, stringify(message)?)?;
                then(job, send, |p, a| {
                    call(
                        native(p)?,
                        c"fcmDelivery",
                        &[
                            a[0].get(c"response")?,
                            a[0].get(c"body")?,
                            p.get(c"invalidate")?,
                        ],
                    )
                })
            })
        })?;
        recover(job, send, |p, _| {
            fields(
                p,
                &[("ok", flag(p, false)?), ("code", text(p, "unavailable")?)],
            )
        })
    })
}
