//! Native replacement for `plugins/bridges/telegram-client-adapter.js`.
use super::*;

unsafe extern "C" fn telegram_adapter_error_ctor(
    env: sys::napi_env,
    info: sys::napi_callback_info,
) -> sys::napi_value {
    run_error_ctor::<3>(env, info, |h, a, proto| {
        let message = a[0];
        let code = if a[1].undefined()? {
            text(h, "TELEGRAM_ADAPTER_ERROR")?
        } else {
            a[1]
        };
        let cause = a[2];
        let base_err = if cause.truthy()? {
            let opts = fields(h, &[("cause", cause)])?;
            h.global()?.get(c"Error")?.construct(&[message, opts])?
        } else {
            h.global()?.get(c"Error")?.construct(&[message])?
        };
        call(
            h.global()?.get(c"Object")?,
            c"setPrototypeOf",
            &[base_err, proto],
        )?;
        base_err.set(c"name", text(h, "TelegramClientAdapterError")?)?;
        base_err.set(c"code", code)?;
        Ok(base_err)
    })
}

fn make_error_class<'a>(p: L<'a>) -> Result<L<'a>> {
    define_error_ctor(
        p,
        c"TelegramClientAdapterError",
        1.0,
        Some(telegram_adapter_error_ctor),
    )
}

fn adapter_error<'a>(
    ctx: L<'a>,
    msg: &str,
    code: &str,
    cause: Option<L<'a>>,
) -> Result<napi::Error> {
    let ctor = ctx.get(c"ErrorClass")?;
    let err = match cause {
        Some(c) => ctor.construct(&[text(ctx, msg)?, text(ctx, code)?, c])?,
        None => ctor.construct(&[text(ctx, msg)?, text(ctx, code)?])?,
    };
    Ok(err.throw_error())
}

fn load_telegram_sdk<'a>(ctx: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let loaded = ctx.catch(|| require(ctx, "node-telegram-bot-api"))?;
    match loaded {
        Some(sdk) => Ok(sdk),
        None => {
            let cause = ctx.get(c"_lastErr")?;
            let cause = if cause.undefined()? {
                None
            } else {
                Some(cause)
            };
            Err(adapter_error(
                ctx,
                "node-telegram-bot-api 未安装或无法加载，请先运行 npm install",
                "TELEGRAM_SDK_UNAVAILABLE",
                cause,
            )?)
        }
    }
}

fn load_sdk_preserving_cause<'a>(ctx: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let res = require(ctx, "node-telegram-bot-api");
    match res {
        Ok(sdk) => Ok(sdk),
        Err(err) => {
            let cause = ctx.exception_value()?;
            let _ = err;
            Err(adapter_error(
                ctx,
                "node-telegram-bot-api 未安装或无法加载，请先运行 npm install",
                "TELEGRAM_SDK_UNAVAILABLE",
                cause,
            )?)
        }
    }
}

fn resolve_telegram_bot_constructor<'a>(ctx: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let sdk = a[0];
    let ctor = if callable(sdk)? {
        sdk
    } else if sdk.truthy()? {
        let primary = sdk.get(c"TelegramBot")?;
        if primary.truthy()? {
            primary
        } else {
            sdk.get(c"default")?
        }
    } else {
        undef(ctx)?
    };
    if !callable(ctor)? {
        return Err(adapter_error(
            ctx,
            "node-telegram-bot-api 导出不兼容",
            "TELEGRAM_SDK_EXPORT_INVALID",
            None,
        )?);
    }
    Ok(ctor)
}

fn create_telegram_client<'a>(ctx: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let input = default_object(a[0])?;
    let raw_token = input.get(c"token")?;
    let token_str = if raw_token.truthy()? {
        fold_string(raw_token)?
    } else {
        String::new()
    };
    let clean_token = token_str.trim().to_string();
    if clean_token.is_empty() {
        return Err(adapter_error(
            ctx,
            "Telegram Bot Token required",
            "TELEGRAM_TOKEN_REQUIRED",
            None,
        )?);
    }
    let transport_val = input.get(c"transport")?;
    let transport = if transport_val.undefined()? {
        text(ctx, "polling")?
    } else {
        transport_val
    };
    let is_polling = transport.is_string("polling")?;
    let is_webhook = transport.is_string("webhook")?;
    if !is_polling && !is_webhook {
        return Err(adapter_error(
            ctx,
            "Telegram transport must be polling or webhook",
            "TELEGRAM_TRANSPORT_INVALID",
            None,
        )?);
    }
    let polling = default_object(input.get(c"polling")?)?;
    let webhook = default_object(input.get(c"webhook")?)?;
    let loader = input.get(c"sdkLoader")?;
    let sdk = if loader.undefined()? {
        load_sdk_preserving_cause(ctx, &mut [])?
    } else {
        loader.call_plain(&[])?
    };
    let mut resolve_args = [sdk];
    let bot_ctor = resolve_telegram_bot_constructor(ctx, &mut resolve_args)?;

    let options = if is_polling {
        let p_opts = fields(ctx, &[])?;
        p_opts.spread_from(polling)?;
        p_opts.set(c"autoStart", flag(ctx, false)?)?;
        fields(ctx, &[("polling", p_opts), ("webHook", flag(ctx, false)?)])?
    } else {
        let w_opts = fields(ctx, &[])?;
        w_opts.spread_from(webhook)?;
        w_opts.set(c"autoOpen", flag(ctx, false)?)?;
        fields(ctx, &[("polling", flag(ctx, false)?), ("webHook", w_opts)])?
    };

    let bot = bot_ctor.construct(&[text(ctx, &clean_token)?, options])?;
    let st = state(
        ctx,
        &[
            ("ErrorClass", ctx.get(c"ErrorClass")?),
            ("bot", bot),
            ("transport", transport),
            ("isPolling", flag(ctx, is_polling)?),
            ("running", flag(ctx, false)?),
            ("startAttempted", flag(ctx, false)?),
        ],
    )?;

    fn on_event<'a>(st: L<'a>, event_name: &'static str, listener: L<'a>) -> Result<L<'a>> {
        let bot = st.get(c"bot")?;
        if !bot.truthy()? || !callable(bot.get(c"on")?)? {
            return Err(adapter_error(
                st,
                "Telegram SDK event API unavailable",
                "TELEGRAM_EVENT_API_UNAVAILABLE",
                None,
            )?);
        }
        call(bot, c"on", &[text(st, event_name)?, listener])?;
        st.get(c"client")
    }

    let client = fields(
        ctx,
        &[
            ("transport", transport),
            (
                "onMessage",
                function(st, "onMessage", 1, 1, move |st, a| {
                    on_event(st, "message", a[0])
                })?,
            ),
            (
                "onPollingError",
                function(st, "onPollingError", 1, 1, move |st, a| {
                    on_event(st, "polling_error", a[0])
                })?,
            ),
            (
                "onWebhookError",
                function(st, "onWebhookError", 1, 1, move |st, a| {
                    on_event(st, "webhook_error", a[0])
                })?,
            ),
            (
                "start",
                function(st, "start", 0, 0, |st, _| {
                    async_result(st, || {
                        if st.get(c"running")?.is_true()? || st.get(c"startAttempted")?.is_true()? {
                            return undef(st);
                        }
                        let is_poll = st.get(c"isPolling")?.is_true()?;
                        let (mkey, mname) = if is_poll {
                            (c"startPolling", "startPolling")
                        } else {
                            (c"openWebHook", "openWebHook")
                        };
                        let bot = st.get(c"bot")?;
                        if !callable(bot.get(mkey)?)? {
                            return Err(adapter_error(
                                st,
                                &format!("Telegram SDK {mname} unavailable"),
                                "TELEGRAM_LIFECYCLE_API_UNAVAILABLE",
                                None,
                            )?);
                        }
                        st.set(c"startAttempted", flag(st, true)?)?;
                        let pending = call(bot, mkey, &[])?;
                        then(pending, st, |st, _| {
                            st.set(c"running", flag(st, true)?)?;
                            undef(st)
                        })
                    })
                })?,
            ),
            (
                "stop",
                function(st, "stop", 0, 0, |st, _| {
                    async_result(st, || {
                        if !st.get(c"running")?.is_true()?
                            && !st.get(c"startAttempted")?.is_true()?
                        {
                            return undef(st);
                        }
                        let is_poll = st.get(c"isPolling")?.is_true()?;
                        let (mkey, mname) = if is_poll {
                            (c"stopPolling", "stopPolling")
                        } else {
                            (c"closeWebHook", "closeWebHook")
                        };
                        let bot = st.get(c"bot")?;
                        if !callable(bot.get(mkey)?)? {
                            st.set(c"running", flag(st, false)?)?;
                            st.set(c"startAttempted", flag(st, false)?)?;
                            return Err(adapter_error(
                                st,
                                &format!("Telegram SDK {mname} unavailable"),
                                "TELEGRAM_LIFECYCLE_API_UNAVAILABLE",
                                None,
                            )?);
                        }
                        let pending = if is_poll {
                            let arg = fields(
                                st,
                                &[
                                    ("cancel", flag(st, true)?),
                                    ("reason", text(st, "MultiCC bridge stopped")?),
                                ],
                            )?;
                            call(bot, mkey, &[arg])?
                        } else {
                            call(bot, mkey, &[])?
                        };
                        finally(resolved(pending)?, st, |st, _| {
                            st.set(c"running", flag(st, false)?)?;
                            st.set(c"startAttempted", flag(st, false)?)?;
                            undef(st)
                        })
                    })
                })?,
            ),
            (
                "sendMessage",
                function(st, "sendMessage", 3, 3, |st, a| {
                    async_result(st, || {
                        let bot = st.get(c"bot")?;
                        if !callable(bot.get(c"sendMessage")?)? {
                            return Err(adapter_error(
                                st,
                                "Telegram SDK sendMessage unavailable",
                                "TELEGRAM_SEND_API_UNAVAILABLE",
                                None,
                            )?);
                        }
                        call(bot, c"sendMessage", &[a[0], a[1], a[2]])
                    })
                })?,
            ),
            (
                "isRunning",
                function(st, "isRunning", 0, 0, |st, _| st.get(c"running"))?,
            ),
        ],
    )?;
    st.set(c"client", client)?;
    call(ctx.global()?.get(c"Object")?, c"freeze", &[client])
}

pub(super) fn create<'a>(p: L<'a>) -> Result<L<'a>> {
    let error_class = make_error_class(p)?;
    let ctx = state(p, &[("ErrorClass", error_class)])?;
    let _ = load_telegram_sdk;
    fields(
        p,
        &[
            ("TelegramClientAdapterError", error_class),
            (
                "createTelegramClient",
                function(ctx, "createTelegramClient", 0, 1, create_telegram_client)?,
            ),
            (
                "loadTelegramSdk",
                function(ctx, "loadTelegramSdk", 0, 0, load_sdk_preserving_cause)?,
            ),
            (
                "resolveTelegramBotConstructor",
                function(
                    ctx,
                    "resolveTelegramBotConstructor",
                    1,
                    1,
                    resolve_telegram_bot_constructor,
                )?,
            ),
        ],
    )
}
