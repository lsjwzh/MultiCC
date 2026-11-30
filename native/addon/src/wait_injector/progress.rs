use super::*;

pub(super) fn deliver<'a>(
    s: L<'a>,
    who: L<'a>,
    msg: L<'a>,
    opts: L<'a>,
    system: bool,
) -> Result<()> {
    let ctx = fields(s, &[("s", s), ("session", who)])?;
    let sent = s.get(c"inject")?.call_plain(&[who, msg, opts])?;
    call(
        resolved(sent)?,
        c"catch",
        &[function(ctx, "injectionFailed", 1, 1, move |ctx, a| {
            let s = ctx.get(c"s")?;
            let kind = if system { "system inject" } else { "inject" };
            log(
                s,
                &format!(
                    "{kind} failed for {}: {}",
                    fold_string(ctx.get(c"session")?)?,
                    fold_string(a[0].get(c"message")?)?
                ),
            )?;
            undef(s)
        })?],
    )?;
    Ok(())
}
pub(super) fn system<'a>(
    s: L<'a>,
    who: L<'a>,
    body: L<'a>,
    delay: L<'a>,
    opts: L<'a>,
) -> Result<()> {
    let msg = call(s.get(c"prefix")?, c"concat", &[body])?;
    let ms = number(delay)?;
    if !(ms.is_finite() && ms > 0.) {
        return deliver(s, who, msg, opts, true);
    }
    let ctx = fields(s, &[("s", s), ("who", who), ("msg", msg), ("opts", opts)])?;
    let cb = function(ctx, "deliverDelayed", 0, 0, |ctx, _| {
        let s = ctx.get(c"s")?;
        drop_key(s, c"pending", ctx.get(c"handle")?)?;
        deliver(
            s,
            ctx.get(c"who")?,
            ctx.get(c"msg")?,
            ctx.get(c"opts")?,
            true,
        )?;
        undef(s)
    })?;
    let handle = global(s, c"setTimeout", &[cb, num(s, ms)?])?;
    ctx.set(c"handle", handle)?;
    call(s.get(c"pending")?, c"add", &[handle])?;
    unref(handle)
}
pub(super) fn note<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    set_key(s, c"result", a[0], clock(s)?)?;
    log(
        s,
        &format!(
            "bg-result injected {} (de-dup window 60000ms)",
            fold_string(a[0])?
        ),
    )?;
    undef(s)
}
const AUTO:&str="继续：你上一轮提到的在等待的外部结果，如果已经可以推进就继续完成任务；如果确实还需要等待，请用 multicc 的 /wait 接口注册轮询或回调，而不要直接停下。";
const INTERRUPTED: &str = "【判定未知中断】请继续刚才未完成的任务";
const BACKGROUND:&str="[后台进程检查] 你刚才用 run_in_background 起了后台命令。在 chat 会话里这个后台进程会随本轮/上下文回收被静默杀掉，\"稍后再看\"通常等不到结果。请现在就处理：① 若任务很快——直接用 BashOutput 把它的输出取回来确认结果；② 若是构建/部署/长任务/轮询等待——改用 multicc 的 run-detached 接口重跑（它由服务以 setsid 启动、跨轮不丢、完成后自动把结果发回给你续接）。不要只停在\"等它跑完\"。";
pub(super) fn nudge<'a>(s: L<'a>, a: &mut [L<'a>], kind: &str) -> Result<L<'a>> {
    let who = a[0];
    let name = fold_string(who)?;
    let opts = default_object(a[1])?;
    if has(s, who)? {
        log(s, &format!("{kind} skip {name}: explicit wait pending"))?;
        return flag(s, false);
    }
    if kind != "resumeInterrupted" {
        let at = lookup(s, c"result", who)?;
        if !at.undefined()? && number(clock(s)?)? - number(at)? < 60000. {
            log(
                s,
                &format!("{kind} skip {name}: bg-completion result just injected"),
            )?;
            return flag(s, false);
        }
    }
    let (key, cap, default, delay) = match kind {
        "auto" => (c"auto", f64::INFINITY, AUTO, 2000.),
        "bgCheck" => (c"background", 6., BACKGROUND, 25000.),
        _ => (c"interrupt", 10., INTERRUPTED, 2000.),
    };
    let count = lookup(s, key, who)?.number_value()?.unwrap_or(0.);
    if count >= cap {
        let suffix = if kind == "resumeInterrupted" {
            " -> give up, fall back to W"
        } else {
            ""
        };
        log(
            s,
            &format!("{kind} cap reached for {name} ({count}){suffix}"),
        )?;
        return flag(s, false);
    }
    let n = count + 1.;
    set_key(s, key, who, num(s, n)?)?;
    let msg = fallback(opts.get(c"nudge")?, V::from(default))?;
    let report = match kind {
        "auto" => format!("auto-continue {name} (#{n}, uncapped)"),
        "bgCheck" => format!("bgCheck {name} (#{n})"),
        _ => format!("{kind} {name} (#{n}/{cap})"),
    };
    log(s, &report)?;
    let d = number(opts.get(c"delayMs")?)?;
    system(
        s,
        who,
        msg,
        num(s, if d.is_finite() { d.max(0.) } else { delay })?,
        undef(s)?,
    )?;
    flag(s, true)
}
