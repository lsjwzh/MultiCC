//! Native replacement for `src/native/ios-udid-ports.js`.
use super::*;

const MAX_BYTES: f64 = 64.0 * 1024.0;

fn decode_signed_response<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let body = a[0];
    let st = state(p, &[("body", body)])?;
    promise(st, |st, cb| {
        callbacks(st, cb)?;
        let cp = require(st, "node:child_process")?;
        let args = strings(
            st,
            &["cms", "-verify", "-inform", "DER", "-noverify", "-binary"],
        )?;
        let opts = fields(
            st,
            &[
                ("timeout", num(st, 5000.0)?),
                ("maxBuffer", num(st, MAX_BYTES)?),
                ("encoding", text(st, "utf8")?),
                ("windowsHide", flag(st, true)?),
            ],
        )?;
        let on_done = function(st, "", 2, 2, |st, a| {
            if a[0].truthy()? {
                st.get(c"reject")?.call_plain(&[a[0]])
            } else {
                st.get(c"resolve")?.call_plain(&[a[1]])
            }
        })?;
        let child = call(
            cp,
            c"execFile",
            &[text(st, "openssl")?, args, opts, on_done],
        )?;
        let stdin = child.get(c"stdin")?;
        call(
            stdin,
            c"on",
            &[text(st, "error")?, function(st, "", 0, 0, no_op)?],
        )?;
        call(stdin, c"end", &[st.get(c"body")?])?;
        undef(st)
    })
}

fn raw_body<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let express = require(p, "express")?;
    let opts = fields(
        p,
        &[
            ("type", function(p, "type", 0, 0, |p, _| flag(p, true))?),
            ("limit", num(p, MAX_BYTES)?),
            ("inflate", flag(p, false)?),
        ],
    )?;
    let middleware = call(express, c"raw", &[opts])?;
    middleware.call_plain(&[a[0], a[1], a[2]])
}

pub(super) fn create<'a>(p: L<'a>) -> Result<L<'a>> {
    fields(
        p,
        &[
            ("crypto", require(p, "node:crypto")?),
            (
                "decodeSignedResponse",
                function(p, "decodeSignedResponse", 1, 1, decode_signed_response)?,
            ),
            ("rawBody", function(p, "rawBody", 3, 3, raw_body)?),
        ],
    )
}
