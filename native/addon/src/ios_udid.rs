//! UDID policy, token lifecycle, strict plist parsing and rendering.
use crate::event_push_ports::util::*;
use napi_derive::napi;
const TTL: f64 = 1800000.;
const TOKEN: &str = r"^[a-f0-9]{64}$";
const UDID: &str = r"^(?:[a-f0-9]{40}|[a-f0-9]{8}-[a-f0-9]{16})$";
fn escape(v: L<'_>) -> Result<L<'_>> {
    Ok(crate::host_methods::raw(
        v,
        crate::ios_distribution::ios_escape(
            crate::host_methods::env(v),
            crate::host_methods::arg(string(v)?)?,
        )?,
    ))
}
fn build_profile<'a>(p: L<'a>, base: L<'a>, token: L<'a>, challenge: L<'a>) -> Result<L<'a>> {
    cat(
        p,
        &[
            text(
                p,
                r###"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>PayloadContent</key><dict>
<key>URL</key><string>"###,
            )?,
            escape(base)?,
            text(p, r###"/ios-ota/udid/callback/"###)?,
            token,
            text(
                p,
                r###"</string>
<key>DeviceAttributes</key><array><string>UDID</string><string>PRODUCT</string><string>VERSION</string></array>
<key>Challenge</key><string>"###,
            )?,
            challenge,
            text(
                p,
                r###"</string>
</dict>
<key>PayloadOrganization</key><string>MultiCC</string>
<key>PayloadDisplayName</key><string>MultiCC 获取设备 UDID</string>
<key>PayloadDescription</key><string>仅向你正在访问的 MultiCC 服务器发送设备 UDID、机型和系统版本，用于登记测试设备。不安装证书、VPN 或远程管理。</string>
<key>PayloadVersion</key><integer>1</integer>
<key>PayloadUUID</key><string>"###,
            )?,
            call(p.get(c"crypto")?, c"randomUUID", &[])?,
            text(
                p,
                r###"</string>
<key>PayloadIdentifier</key><string>com.multicc.udid."###,
            )?,
            token,
            text(
                p,
                r###"</string>
<key>PayloadType</key><string>Profile Service</string>
</dict></plist>"###,
            )?,
        ],
    )
}
fn device_content<'a>(p: L<'a>, device: L<'a>) -> Result<L<'a>> {
    cat(
        p,
        &[
            text(
                p,
                r###"<h1>已获取设备 UDID</h1>
<p>设备信息已读取成功。这不代表设备已登记，也不代表 App 已安装。</p>
<label for="udid-value">设备 UDID</label>
<input id="udid-value" readonly autocomplete="off" spellcheck="false" value=""###,
            )?,
            escape(device.get(c"udid")?)?,
            text(
                p,
                r###"">
<p>"###,
            )?,
            escape(device_label(device)?)?,
            text(
                p,
                r###"</p>
<button id="udid-copy" type="button">复制 UDID</button><p id="udid-copy-status" role="status" aria-live="polite"></p>
<p>请把 UDID 交给 App 发布者，在苹果开发者账号登记后，重新签名并发布包含本机 UDID 的 Ad Hoc 安装包。</p>
<p>此结果链接 30 分钟内有效，仅用于查看本次设备信息，请勿转发。服务器重启后结果会失效。</p>"###,
            )?,
        ],
    )
}
fn page_shell<'a>(p: L<'a>, content: L<'a>) -> Result<L<'a>> {
    cat(
        p,
        &[
            text(
                p,
                r###"<!DOCTYPE html><html lang="zh"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1"><meta name="referrer" content="no-referrer">
<title>MultiCC — 设备 UDID</title><style>
*{box-sizing:border-box}body{margin:0;padding:24px;background:#0d1117;color:#e6edf3;font:15px/1.8 -apple-system,BlinkMacSystemFont,sans-serif}
main{max-width:520px;margin:24px auto;padding:24px;background:#161b22;border:1px solid #30363d;border-radius:12px}
h1{font-size:21px}p{color:#b1bac4}input{width:100%;margin-top:8px;padding:12px;background:#0d1117;color:#e6edf3;border:1px solid #484f58;border-radius:6px;font:13px monospace}
button{padding:12px 20px;border:0;border-radius:8px;background:#238636;color:white;font:inherit;cursor:pointer}a{color:#58a6ff}
</style></head><body><main>"###,
            )?,
            content,
            text(
                p,
                r###"<a href="/ios-ota">返回安装页</a></main>
<script src="/ios-udid-result.js"></script></body></html>"###,
            )?,
        ],
    )
}
fn device_label(d: L<'_>) -> Result<L<'_>> {
    let a = array(d)?;
    for key in [c"product", c"version"] {
        let v = d.get(key)?;
        if v.truthy()? {
            push(a, v)?;
        }
    }
    join(a, " · ")
}
fn result_page<'a>(p: L<'a>, d: L<'a>) -> Result<L<'a>> {
    page_shell(
        p,
        if d.truthy()? {
            device_content(p, d)?
        } else {
            text(
                p,
                "<h1>设备信息已过期</h1><p>请返回安装页重新获取 UDID，并安装新下载的描述文件。</p>",
            )?
        },
    )
}
fn parse_device(xml: L<'_>) -> Result<L<'_>> {
    let t = call(string(xml)?, c"trim", &[])?;
    let t = replace(t, r"^<\?xml\s[^?]*\?>\s*", "", "")?;
    let t = replace(
        t,
        r#"^<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1\.0//EN" "https?://www\.apple\.com/DTDs/PropertyList-1\.0\.dtd">\s*"#,
        "",
        "",
    )?;
    let matched = call(
        regex(
            t,
            r#"^<plist\s+version="1\.0">\s*<dict>([\s\S]*)</dict>\s*</plist>$"#,
            "",
        )?,
        c"exec",
        &[t],
    )?;
    if !matched.truthy()? {
        return Err(napi::Error::from_reason("invalid_plist"));
    }
    let values = call(t.global()?.get(c"Object")?, c"create", &[null(t)?])?;
    let visitor = function(values, "field", 3, 3, |v, a| {
        if own(v, a[1])? || length(a[2])? > 256 || matches(a[2], r"[&\x00-\x1f]")? {
            return Err(napi::Error::from_reason("invalid_field"));
        }
        v.set_key(a[1], a[2])?;
        text(v, "")
    })?;
    let rest = call(
        matched.element(1)?,
        c"replace",
        &[
            regex(t, r"<key>([A-Z_]+)</key>\s*<string>([^<]*)</string>", "g")?,
            visitor,
        ],
    )?;
    if call(rest, c"trim", &[])?.truthy()?
        || !call(
            regex(t, UDID, "i")?,
            c"test",
            &[or(values.get(c"UDID")?, text(t, "")?)?],
        )?
        .truthy()?
        || !matches(or(values.get(c"CHALLENGE")?, text(t, "")?)?, TOKEN)?
    {
        return Err(napi::Error::from_reason("invalid_device"));
    }
    for k in [c"PRODUCT", c"VERSION"] {
        let v = values.get(k)?;
        if v.truthy()?
            && !call(regex(t, r"^[a-z0-9,._ -]{1,80}$", "i")?, c"test", &[v])?.truthy()?
        {
            return Err(napi::Error::from_reason("invalid_field"));
        }
    }
    fields(
        t,
        &[
            ("udid", values.get(c"UDID")?),
            ("product", or(values.get(c"PRODUCT")?, text(t, "")?)?),
            ("version", or(values.get(c"VERSION")?, text(t, "")?)?),
            ("challenge", values.get(c"CHALLENGE")?),
        ],
    )
}
fn token(p: L<'_>) -> Result<L<'_>> {
    call(
        call(
            p.get(c"ports")?.get(c"crypto")?,
            c"randomBytes",
            &[num(p, 32.)?],
        )?,
        c"toString",
        &[text(p, "hex")?],
    )
}
fn cleanup(p: L<'_>) -> Result<()> {
    for k in [c"pending", c"results"] {
        let m = p.get(k)?;
        let ctx = fields(p, &[("state", p), ("map", m)])?;
        // Live Map traversal retains insertion/deletion semantics if now reenters.
        let visit = function(ctx, "expire", 2, 2, |c, a| {
            if a[0].get(c"expires")?.number()? <= now(c.get(c"state")?)?.number()? {
                delete(c.get(c"map")?, a[1])?;
            }
            undef(c)
        })?;
        call(m, c"forEach", &[visit])?;
    }
    Ok(())
}

fn header<'a>(r: L<'a>, k: &str, v: &str) -> Result<L<'a>> {
    call(r, c"set", &[text(r, k)?, text(r, v)?])
}
fn private(r: L<'_>) -> Result<()> {
    header(r, "Cache-Control", "no-store")?;
    header(r, "Referrer-Policy", "no-referrer")?;
    header(r, "X-Content-Type-Options", "nosniff")?;
    Ok(())
}
fn status(r: L<'_>, code: f64) -> Result<L<'_>> {
    call(r, c"status", &[num(r, code)?])
}
fn send_status(r: L<'_>, code: f64) -> Result<L<'_>> {
    call(r, c"sendStatus", &[num(r, code)?])
}
fn send_text<'a>(r: L<'a>, code: f64, body: &str) -> Result<L<'a>> {
    call(
        call(status(r, code)?, c"type", &[text(r, "text")?])?,
        c"send",
        &[text(r, body)?],
    )
}
fn profile<'a>(p: L<'a>, req: L<'a>, res: L<'a>) -> Result<L<'a>> {
    private(res)?;
    let base = call(p.get(c"ports")?.get(c"addon")?, c"iosAbsoluteUrl", &[req])?;
    if !s(base)?.starts_with("https://") {
        return send_text(res, 400., "请使用 HTTPS 地址获取 UDID。");
    }
    if call(req, c"get", &[text(p, "Sec-Fetch-Site")?])?.is_string("cross-site")? {
        return send_status(res, 403.);
    }
    cleanup(p)?;
    if size(p.get(c"pending")?)? + size(p.get(c"results")?)? >= 128. {
        return send_text(res, 429., "获取请求过多，请稍后重试。");
    }
    let tok = token(p)?;
    let challenge = token(p)?;
    put(
        p.get(c"pending")?,
        tok,
        fields(
            p,
            &[
                ("challenge", challenge),
                ("base", base),
                ("expires", add_number(now(p)?, TTL)?),
                ("busy", flag(p, false)?),
            ],
        )?,
    )?;
    header(
        res,
        "Content-Disposition",
        "attachment; filename=\"multicc-udid.mobileconfig\"",
    )?;
    let res = call(
        res,
        c"type",
        &[text(p, "application/x-apple-aspen-config")?],
    )?;
    call(
        res,
        c"send",
        &[build_profile(p.get(c"ports")?, base, tok, challenge)?],
    )
}
fn request_token(req: L<'_>) -> Result<L<'_>> {
    req.get(c"params")?.get(c"token")
}
fn validate<'a>(p: L<'a>, req: L<'a>, res: L<'a>) -> Result<Option<L<'a>>> {
    private(res)?;
    cleanup(p)?;
    let tok = request_token(req)?;
    let item = if matches(tok, TOKEN)? {
        get(p.get(c"pending")?, tok)?
    } else {
        undef(p)?
    };
    if !item.truthy()? {
        return Ok(Some(send_text(
            res,
            410.,
            "此请求已过期或已使用，请回到安装页重新获取 UDID。",
        )?));
    }
    if item.get(c"busy")?.truthy()? || p.get(c"active")?.number()? >= 4. {
        return Ok(Some(send_text(
            res,
            429.,
            "正在处理设备信息，请稍后重试。",
        )?));
    }
    Ok(None)
}
fn finish(p: L<'_>) -> Result<()> {
    p.get(c"item")?.set(c"busy", flag(p, false)?)?;
    let state = p.get(c"state")?;
    state.set(c"active", num(p, state.get(c"active")?.number()? - 1.)?)
}
fn complete_decode<'a>(c: L<'a>, decoded: Result<L<'a>>) -> Result<L<'a>> {
    let response = decoded
        .and_then(|xml| {
            let p = c.get(c"state")?;
            let item = c.get(c"item")?;
            let res = c.get(c"res")?;
            let device = parse_device(xml)?;
            if !device.get(c"challenge")?.equals(item.get(c"challenge")?)? {
                return send_text(res, 400., "设备信息校验失败，请重新获取。");
            }
            delete(p.get(c"pending")?, request_token(c.get(c"req")?)?)?;
            let tok = token(p)?;
            put(
                p.get(c"results")?,
                tok,
                fields(
                    p,
                    &[("device", device), ("expires", add_number(now(p)?, TTL)?)],
                )?,
            )?;
            let res = status(res, 301.)?;
            let res = call(
                res,
                c"set",
                &[
                    text(p, "Location")?,
                    cat(
                        p,
                        &[item.get(c"base")?, text(p, "/ios-ota/udid/result/")?, tok],
                    )?,
                ],
            )?;
            call(res, c"end", &[])
        })
        .or_else(|error| {
            let cause = caught_value(c, error)?;
            let unavailable = cause.get(c"code")?.is_string("ENOENT")?;
            send_text(
                c.get(c"res")?,
                if unavailable { 503. } else { 400. },
                if unavailable {
                    "服务器需要安装 OpenSSL 才能读取设备回传，请联系管理员。"
                } else {
                    "无法读取设备信息，请回到安装页重新获取 UDID。"
                },
            )
        });
    // Release the slot before adopting the return value of the response method.
    let response = match response {
        Ok(value) => Ok(value),
        Err(error) => Err(caught_value(c, error)?),
    };
    finish(c)?;
    response.map_err(|cause| cause.throw_error())
}
fn callback<'a>(p: L<'a>, req: L<'a>, res: L<'a>) -> Result<L<'a>> {
    async_result(p, || {
        let item = get(p.get(c"pending")?, request_token(req)?)?;
        if !item.truthy()? || item.get(c"expires")?.number()? <= now(p)?.number()? {
            return send_status(res, 410.);
        }
        if item.get(c"busy")?.truthy()? || p.get(c"active")?.number()? >= 4. {
            return send_status(res, 429.);
        }
        let body = req.get(c"body")?;
        if !call(p.global()?.get(c"Buffer")?, c"isBuffer", &[body])?.truthy()?
            || length(req.get(c"body")?)? == 0
        {
            return send_status(res, 400.);
        }
        item.set(c"busy", flag(p, true)?)?;
        p.set(c"active", num(p, p.get(c"active")?.number()? + 1.)?)?;
        let ctx = fields(
            p,
            &[("state", p), ("item", item), ("req", req), ("res", res)],
        )?;
        let decode = || p.get(c"decode")?.call_plain(&[req.get(c"body")?]);
        match decode() {
            Err(error) => complete_decode(ctx, Err(error)),
            Ok(decoded) => call(
                resolved(decoded)?,
                c"then",
                &[
                    function(ctx, "decoded", 1, 1, |c, a| complete_decode(c, Ok(a[0])))?,
                    function(ctx, "decodeFailed", 1, 1, |c, a| {
                        complete_decode(c, Err(a[0].throw_error()))
                    })?,
                ],
            ),
        }
    })
}
fn result<'a>(p: L<'a>, req: L<'a>, res: L<'a>) -> Result<L<'a>> {
    private(res)?;
    header(res, "X-Robots-Tag", "noindex, nofollow, noarchive")?;
    header(res, "Content-Security-Policy", "default-src 'none'; script-src 'self'; style-src 'unsafe-inline'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'")?;
    cleanup(p)?;
    let tok = request_token(req)?;
    let item = if matches(tok, TOKEN)? {
        get(p.get(c"results")?, tok)?
    } else {
        undef(p)?
    };
    let exists = item.truthy()?;
    let res = call(
        status(res, if exists { 200. } else { 410. })?,
        c"type",
        &[text(p, "html")?],
    )?;
    call(
        res,
        c"send",
        &[result_page(
            p,
            if exists {
                item.get(c"device")?
            } else {
                undef(p)?
            },
        )?],
    )
}
fn mount<'a>(p: L<'a>, app: L<'a>, host: bool) -> Result<L<'a>> {
    call(
        app,
        c"get",
        &[
            text(p, "/ios-ota/udid.mobileconfig")?,
            function(p, "profile", 2, 2, |p, a| profile(p, a[0], a[1]))?,
        ],
    )?;
    call(
        app,
        c"get",
        &[
            text(p, "/ios-ota/udid/result/:token")?,
            function(p, "result", 2, 2, |p, a| result(p, a[0], a[1]))?,
        ],
    )?;
    let path = text(p, "/ios-ota/udid/callback/:token")?;
    if host {
        let handler = function(p, "callbackHost", 3, 3, |p, a| {
            if let Some(v) = validate(p, a[0], a[1])? {
                return Ok(v);
            }
            let error = a[0].get(c"rawBodyError")?;
            if error.truthy()? {
                return send_text(
                    a[1],
                    if error.equals(num(p, 413.)?)? {
                        413.
                    } else {
                        400.
                    },
                    "设备信息格式无效或超过大小限制。",
                );
            }
            callback(p, a[0], a[1])
        })?;
        call(app, c"post", &[path, handler])?;
    } else {
        let gate = function(p, "validateCallback", 3, 3, |p, a| {
            if let Some(v) = validate(p, a[0], a[1])? {
                Ok(v)
            } else {
                a[2].call_plain(&[])
            }
        })?;
        call(
            app,
            c"post",
            &[
                path,
                gate,
                function(p, "readBody", 3, 3, |p, a| {
                    let c = fields(p, &[("res", a[1]), ("next", a[2])])?;
                    let next = function(c, "bodyRead", 1, 1, |c, a| {
                        if a[0].truthy()? {
                            return send_text(
                                c.get(c"res")?,
                                if a[0].get(c"status")?.equals(num(c, 413.)?)? {
                                    413.
                                } else {
                                    400.
                                },
                                "设备信息格式无效或超过大小限制。",
                            );
                        }
                        c.get(c"next")?.call_plain(&[])
                    })?;
                    p.get(c"ports")?
                        .get(c"rawBody")?
                        .call_plain(&[a[0], a[1], next])
                })?,
                function(p, "callback", 2, 2, |p, a| callback(p, a[0], a[1]))?,
            ],
        )?;
    }
    undef(p)
}
fn create<'a>(ports: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let d = default_object(options)?;
    let p = fields(
        ports,
        &[
            ("ports", ports),
            ("pending", map(ports)?),
            ("results", map(ports)?),
            ("active", num(ports, 0.)?),
            (
                "now",
                with_default(d.get(c"now")?, ports.global()?.get(c"Date")?.get(c"now")?)?,
            ),
            (
                "decode",
                with_default(d.get(c"decode")?, ports.get(c"decodeSignedResponse")?)?,
            ),
        ],
    )?;
    methods(
        p,
        &[
            ("mountRoutes", 1, |p, a| mount(p, a[0], false)),
            ("mountHostRoutes", 1, |p, a| mount(p, a[0], true)),
        ],
    )
}
#[napi]
pub fn ios_udid_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let api = defaulted_methods(
        p,
        &[
            ("createIosUdid", 0, 1, |p, a| create(p, a[0])),
            ("buildProfile", 3, 3, |p, a| {
                build_profile(p, a[0], a[1], a[2])
            }),
            ("parseDevicePlist", 1, 1, |_, a| parse_device(a[0])),
            ("resultPage", 1, 1, |p, a| result_page(p, a[0])),
        ],
    )?;
    api.set(c"decodeSignedResponse", p.get(c"decodeSignedResponse")?)?;
    api.set(c"UDID_PATTERN", regex(p, UDID, "i")?)?;
    api.set(c"TTL_MS", num(p, TTL)?)?;
    Ok(api.raw())
}
