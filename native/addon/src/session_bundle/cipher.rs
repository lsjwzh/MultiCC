//! Perform key derivation and authenticated encryption outside the Node thread.
//! Buffers cross the worker boundary as owned bytes; JS coercion and JSON
//! serialization retain the existing Node API semantics.
use super::*;
use multicc_core::session_bundle as core;
use napi::bindgen_prelude::{Buffer, JsValue as _};

fn work<'a>(p: L<'a>, run: impl FnOnce() -> Result<Vec<u8>> + Send + 'static) -> Result<L<'a>> {
    let env = crate::host_methods::env(p);
    let job = env.spawn_future(async move {
        let bytes = tokio::task::spawn_blocking(run)
            .await
            .map_err(|e| napi::Error::from_reason(e.to_string()))??;
        Ok(Buffer::from(bytes))
    })?;
    Ok(L::from_raw(p.env(), job.raw()))
}

pub(super) fn encrypt<'a>(p: L<'a>, value: L<'a>) -> Result<L<'a>> {
    let message = s(stringify(value)?)?.into_bytes();
    let password = s(p.get(c"passphrase")?)?;
    let crypto = ports(p)?.get(c"crypto")?;
    let salt = call(crypto, c"randomBytes", &[num(p, 16.)?])?;
    let iv = call(crypto, c"randomBytes", &[num(p, 12.)?])?;
    let salt_bytes = files::bytes(salt)?;
    let nonce = files::bytes(iv)?
        .try_into()
        .map_err(|_| napi::Error::from_reason("invalid bundle IV"))?;
    let frame = fields(p, &[("salt", salt), ("iv", iv)])?;
    let job = work(p, move || {
        core::seal(password.as_bytes(), &salt_bytes, nonce, message)
            .map_err(napi::Error::from_reason)
    })?;
    then(job, frame, |frame, a| {
        let encrypted = a[0];
        let split = num(frame, -16.)?;
        let ct = call(encrypted, c"subarray", &[num(frame, 0.)?, split])?;
        let tag = call(encrypted, c"subarray", &[split])?;
        fields(
            frame,
            &[
                ("salt", encoded(frame.get(c"salt")?, "base64")?),
                ("iv", encoded(frame.get(c"iv")?, "base64")?),
                ("ct", encoded(ct, "base64")?),
                ("tag", encoded(tag, "base64")?),
            ],
        )
    })
}

pub(super) fn decrypt<'a>(p: L<'a>, pass: L<'a>, enc: L<'a>) -> Result<L<'a>> {
    let salt = files::bytes(buf(p, enc.get(c"salt")?, "base64")?)?;
    let password = s(pass)?;
    let iv = buf(p, enc.get(c"iv")?, "base64")?;
    let tag = buf(p, enc.get(c"tag")?, "base64")?;
    let ct = buf(p, enc.get(c"ct")?, "base64")?;
    if length(iv)? == 12 && length(tag)? == 16 {
        let nonce = files::bytes(iv)?
            .try_into()
            .map_err(|_| napi::Error::from_reason("invalid IV"))?;
        let auth = files::bytes(tag)?
            .try_into()
            .map_err(|_| napi::Error::from_reason("invalid authentication tag"))?;
        let ciphertext = files::bytes(ct)?;
        return work(p, move || {
            core::open(password.as_bytes(), &salt, nonce, ciphertext, auth)
                .map_err(napi::Error::from_reason)
        });
    }
    // Older callers may submit the additional IV/tag lengths accepted by
    // OpenSSL. Preserve that SDK's validation, authentication and error text.
    let frame = copy(p, &[("iv", iv), ("tag", tag), ("ciphertext", ct)])?;
    let key = work(p, move || {
        Ok(core::derive_key(password.as_bytes(), &salt).to_vec())
    })?;
    then(key, frame, |p, a| {
        let cipher = call(
            ports(p)?.get(c"crypto")?,
            c"createDecipheriv",
            &[text(p, "aes-256-gcm")?, a[0], p.get(c"iv")?],
        )?;
        call(cipher, c"setAuthTag", &[p.get(c"tag")?])?;
        let chunks = array_of(
            p,
            &[
                call(cipher, c"update", &[p.get(c"ciphertext")?])?,
                call(cipher, c"final", &[])?,
            ],
        )?;
        call(ports(p)?.get(c"Buffer")?, c"concat", &[chunks])
    })
}
