use super::*;

pub(super) fn stop<'a>(state: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let timer = state.get(c"timer")?;
    if timer.truthy()? {
        state.global()?.get(c"clearTimeout")?.call_plain(&[timer])?;
        state.set(c"timer", null(state)?)?;
    }
    state.set(c"queue", array(state)?)?;
    undef(state)
}

fn flush<'a>(state: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    state.set(c"timer", null(state)?)?;
    let batch = state.get(c"queue")?;
    state.set(c"queue", array(state)?)?;
    let callback = state.get(c"callback")?;
    if callback.truthy()? {
        callback.call_plain(&[batch])?;
    }
    undef(state)
}

pub(super) fn contains<'a>(state: L<'a>, name: L<'a>, provider: L<'a>) -> Result<bool> {
    let mut found = false;
    state.get(c"queue")?.for_each_while(|item| {
        found = item.get(c"skillName")?.equals(name)? && item.get(c"provider")?.equals(provider)?;
        Ok(!found)
    })?;
    Ok(found)
}

pub(super) fn request<'a>(state: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    let name = args[0];
    let provider = args[1];
    if cache_dir(state, name, provider)?.join("SKILL.md").exists()
        || contains(state, name, provider)?
    {
        return undef(state);
    }
    push(
        state.get(c"queue")?,
        fields(state, &[("skillName", name), ("provider", provider)])?,
    )?;
    if !state.get(c"timer")?.truthy()? {
        let timer = state.global()?.get(c"setTimeout")?.call_plain(&[
            function(state, "flushConversions", 0, 0, flush)?,
            num(state, 3000.)?,
        ])?;
        state.set(c"timer", timer)?;
    }
    undef(state)
}

pub(super) fn status<'a>(state: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let items = array(state)?;
    state
        .get(c"queue")?
        .for_each(|entry| push(items, pick(entry, &[c"skillName", c"provider"])?))?;
    fields(
        state,
        &[
            ("queueLength", items.get(c"length")?),
            ("items", items),
            ("timerActive", flag(state, state.get(c"timer")?.truthy()?)?),
        ],
    )
}
