use super::*;

pub(super) fn create<'a>(ports: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    let input = default_object(args[0])?;
    let deps = pick(
        input,
        &[
            c"persistedSessions",
            c"asyncHandler",
            c"appendEvent",
            c"workspaceBroadcast",
            c"saveNotes",
            c"pendingNotesFor",
            c"getNotes",
            c"getLivenessRuntime",
        ],
    )?;
    let liveness = input.get(c"livenessRuntime")?;
    if !liveness.undefined()? {
        deps.set(
            c"getLivenessRuntime",
            function(liveness, "getLivenessRuntime", 0, 0, |runtime, _| {
                Ok(runtime)
            })?,
        )?;
    }
    deps.set(c"crypto", ports.get(c"crypto")?)?;
    let addon = ports.get(c"addon")?;
    call(addon, c"sessionMetaValidate", &[deps])?;
    let ctx = fields(ports, &[("deps", deps), ("addon", addon)])?;
    methods(
        ctx,
        &[("mountRoutes", 1, |ctx, a| {
            let app = a[0];
            let post = function(ctx, "postNote", 2, 2, |ctx, a| {
                call(
                    ctx.get(c"addon")?,
                    c"sessionMetaPostNote",
                    &[ctx.get(c"deps")?, a[0], a[1]],
                )
            })?;
            call(app, c"post", &[text(ctx, "/api/sessions/:id/notes")?, post])?;
            let liveness = function(ctx, "liveness", 2, 2, |ctx, a| {
                async_result(ctx, || {
                    let result = call(
                        ctx.get(c"addon")?,
                        c"sessionMetaAssessment",
                        &[ctx.get(c"deps")?, a[0], a[1]],
                    )?;
                    let value = result.get(c"value")?;
                    if !result.get(c"found")?.truthy()? {
                        return Ok(value);
                    }
                    then(value, a[1], |res, a| {
                        send(res, None, a[0])?;
                        undef(res)
                    })
                })
            })?;
            let wrapped = ctx
                .get(c"deps")?
                .get(c"asyncHandler")?
                .call_plain(&[liveness])?;
            call(
                app,
                c"get",
                &[text(ctx, "/api/sessions/:id/liveness")?, wrapped],
            )?;
            let notes = function(ctx, "listNotes", 2, 2, |ctx, a| {
                call(
                    ctx.get(c"addon")?,
                    c"sessionMetaListNotes",
                    &[ctx.get(c"deps")?, a[0], a[1]],
                )
            })?;
            call(app, c"get", &[text(ctx, "/api/sessions/:id/notes")?, notes])?;
            undef(ctx)
        })],
    )
}
