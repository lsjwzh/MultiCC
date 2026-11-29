use super::*;

fn finish<'a>(f: L<'a>, payload: L<'a>, http: Option<i32>) -> Result<L<'a>> {
    if !f.get(c"done")?.is_true()? {
        f.set(c"done", flag(f, true)?)?;
        f.global()?
            .get(c"clearTimeout")?
            .call_plain(&[f.get(c"timer")?])?;
        send(
            f.get(c"res")?,
            if kimi(f)? {
                Some(http.unwrap_or(200))
            } else {
                http
            },
            payload,
        )?;
    }
    undef(f)
}
fn close<'a>(f: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    if f.get(c"done")?.is_true()? {
        return undef(f);
    }
    let is_kimi = kimi(f)?;
    if a[0].equals(num(f, 0.)?)? {
        let dto = code(f, true, "login_success")?;
        if is_kimi {
            dto.set(c"browserOpened", f.get(c"opened")?)?;
        }
        dto.spread_from(status(f)?)?;
        finish(f, dto, None)
    } else {
        let dto = code(f, false, "login_failed")?;
        dto.set(c"exitCode", if integer(a[0])? { a[0] } else { null(f)? })?;
        dto.set(
            c"message",
            text(
                f,
                if is_kimi {
                    "Kimi 登录失败，请重试或在浏览器中手动完成授权。"
                } else {
                    "ZCode 登录失败。"
                },
            )?,
        )?;
        finish(f, dto, None)
    }
}
fn timeout<'a>(f: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    if f.get(c"done")?.is_true()? {
        return undef(f);
    }
    let is_kimi = kimi(f)?;
    // Killing the child may synchronously emit close in an injected process port.
    if !is_kimi {
        f.set(c"done", flag(f, true)?)?;
    }
    f.catch(|| call(f.get(c"child")?, c"kill", &[text(f, "SIGTERM")?]))?;
    let dto = code(f, true, "login_timeout")?;
    if is_kimi {
        dto.set(c"browserOpened", f.get(c"opened")?)?;
    }
    dto.set(
        c"message",
        text(
            f,
            if is_kimi {
                "登录已启动但超时未完成。如果浏览器窗口已打开，请在其中完成授权后重试。"
            } else {
                "登录已启动但超时未完成。如果浏览器已打开，请在浏览器中完成授权。"
            },
        )?,
    )?;
    if is_kimi {
        finish(f, dto, None)
    } else {
        send(f.get(c"res")?, None, dto)?;
        undef(f)
    }
}
fn unref(timer: L<'_>) -> Result<()> {
    let method = timer.get(c"unref")?;
    if method.truthy()? {
        method.call(timer, &[])?;
    }
    Ok(())
}
fn receive_url<'a>(f: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let buf = cat(f, &[f.get(c"tail")?, string(a[0])?])?;
    let tail = slice(buf, -8192., None)?;
    f.set(c"tail", tail)?;
    let url = call(f.get(c"auth")?, c"parseKimiLoginVerificationUrl", &[tail])?;
    if url.truthy()? && !f.get(c"opened")?.is_true()? && !f.get(c"done")?.is_true()? {
        f.set(c"opened", flag(f, true)?)?;
        let open = fields(f, &[("frame", f), ("url", url)])?;
        let pending = then(undef(f)?, open, |s, _| {
            let browser = s.get(c"frame")?.get(c"getBrowser")?.call_plain(&[])?;
            call(browser, c"openVisibleLogin", &[s.get(c"url")?])
        })?;
        recover(pending, f, |f, _| {
            f.set(c"opened", flag(f, false)?)?;
            undef(f)
        })?;
    }
    undef(f)
}
fn attach(f: L<'_>) -> Result<L<'_>> {
    let child = f.get(c"child")?;
    let is_kimi = kimi(f)?;
    let set_timeout = f.global()?.get(c"setTimeout")?;
    let timer = set_timeout.call_plain(&[
        function(f, "loginTimeout", 0, 0, timeout)?,
        if is_kimi {
            f.get(c"loginWaitMs")?
        } else {
            num(f, 300000.)?
        },
    ])?;
    f.set(c"timer", timer)?;
    if is_kimi {
        unref(timer)?;
        let pause = function(child, "pauseStderr", 0, 0, |c, _| {
            let stream = c.get(c"stderr")?;
            if callable(stream.optional(c"pause")?)? {
                c.catch(|| call(stream, c"pause", &[]))?;
            }
            undef(c)
        })?;
        unref(set_timeout.call_plain(&[pause, f.get(c"urlCaptureMs")?])?)?;
        let stderr = child.get(c"stderr")?;
        if callable(stderr.optional(c"on")?)? {
            call(
                stderr,
                c"on",
                &[
                    text(f, "data")?,
                    function(f, "receiveLoginUrl", 1, 1, receive_url)?,
                ],
            )?;
        }
    }
    call(
        child,
        c"on",
        &[text(f, "close")?, function(f, "loginClosed", 1, 1, close)?],
    )?;
    call(
        child,
        c"on",
        &[
            text(f, "error")?,
            function(f, "loginFailed", 0, 0, |f, _| {
                finish(
                    f,
                    message(
                        f,
                        false,
                        "spawn_error",
                        if kimi(f)? {
                            "无法启动 kimi login 流程"
                        } else {
                            "无法启动 ZCode 官方登录流程。"
                        },
                    )?,
                    Some(500),
                )
            })?,
        ],
    )?;
    undef(f)
}
pub(super) fn start<'a>(ctx: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let res = a[1];
    let is_kimi = kimi(ctx)?;
    let result = (|| {
        if !available(ctx)?.truthy()? {
            let dto = if is_kimi {
                message(
                    ctx,
                    false,
                    "cli_not_found",
                    "未找到 kimi CLI。请先安装：npm install -g @moonshot-ai/kimi-code",
                )?
            } else {
                message(
                    ctx,
                    false,
                    "engine_not_found",
                    "ZCode 引擎未安装。请先安装 ZCode 桌面版。",
                )?
            };
            return send(res, Some(400), dto);
        }
        let auth = ctx.get(c"auth")?;
        let child = if is_kimi {
            match call(auth, c"spawnKimiLogin", &[]) {
                Ok(child) => child,
                Err(e) => {
                    caught_value(ctx, e)?;
                    return send(
                        res,
                        Some(500),
                        message(ctx, false, "spawn_error", "无法启动 kimi login")?,
                    );
                }
            }
        } else {
            call(auth, c"spawnZcodeLogin", &[])?
        };
        let frame = copy(
            ctx,
            &[
                ("res", res),
                ("child", child),
                ("opened", flag(ctx, false)?),
                ("done", flag(ctx, false)?),
                ("tail", text(ctx, "")?),
            ],
        )?;
        attach(frame)
    })();
    match result {
        Ok(v) => Ok(v),
        Err(e) => {
            caught_value(ctx, e)?;
            error(
                res,
                500,
                if is_kimi {
                    "kimi login failed"
                } else {
                    "zcode login failed"
                },
                false,
            )?;
            undef(ctx)
        }
    }
}
