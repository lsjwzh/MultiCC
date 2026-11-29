use super::*;
use crate::captured_response::{drive, finish};

fn header<'a>(frame: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    let pair = array_of(frame, &[string(args[0])?, string(args[1])?])?;
    push(frame.get(c"reply")?.get(c"headers")?, pair)?;
    frame.get(c"res")
}

fn json<'a>(frame: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    frame
        .get(c"reply")?
        .set(c"body", with_default(args[0], null(frame)?)?)?;
    finish(frame)
}

pub(super) fn run<'a>(handler: L<'a>, req: L<'a>, headers: bool) -> Result<L<'a>> {
    let frame = call(req.global()?.get(c"Promise")?, c"withResolvers", &[])?;
    let reply = fields(req, &[("status", num(req, 200.)?), ("body", null(req)?)])?;
    if headers {
        reply.set(c"headers", array(req)?)?;
    }
    frame.set(c"reply", reply)?;
    let res = methods(
        frame,
        &[
            ("status", 1, |f, a| {
                f.get(c"reply")?.set(c"status", a[0])?;
                f.get(c"res")
            }),
            ("json", 1, json),
        ],
    )?;
    let set_header = if headers {
        function(frame, "setHeader", 2, 2, header)?
    } else {
        function(frame, "setHeader", 0, 0, |f, _| f.get(c"res"))?
    };
    res.set(c"set", set_header)?;
    res.set(c"setHeader", set_header)?;
    if !headers {
        res.set(c"type", set_header)?;
        res.set(c"send", function(frame, "send", 1, 1, json)?)?;
        res.set(
            c"end",
            function(frame, "end", 1, 1, |f, a| {
                if !a[0].undefined()? {
                    f.get(c"reply")?.set(c"body", a[0])?;
                }
                finish(f)
            })?,
        )?;
    }
    res.set(c"headersSent", flag(req, false)?)?;
    frame.set(c"res", res)?;
    drive(frame, handler, req, res)
}
