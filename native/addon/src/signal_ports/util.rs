//! Host handles are borrowed; callbacks and Promise owners retain their identity.
pub(super) use crate::event_push_ports::util::*;
pub(super) fn noop<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    undef(p)
}
pub(super) fn str0(v: L<'_>) -> Result<L<'_>> {
    string(or(v, text(v, "")?)?)
}
pub(super) fn trim(v: L<'_>) -> Result<L<'_>> {
    call(str0(v)?, c"trim", &[])
}
pub(super) fn as_object(v: L<'_>) -> Result<L<'_>> {
    if v.truthy()? && object(v)? && !v.is_array()? {
        Ok(v)
    } else {
        obj(v)
    }
}
pub(super) fn freeze(v: L<'_>) -> Result<L<'_>> {
    call(v.global()?.get(c"Object")?, c"freeze", &[v])
}
pub(super) fn js_max<'a>(p: L<'a>, a: L<'a>, b: L<'a>) -> Result<L<'a>> {
    call(p.global()?.get(c"Math")?, c"max", &[a, b])
}
pub(super) fn optional_call<'a>(v: L<'a>, key: &std::ffi::CStr, a: &[L<'a>]) -> Result<L<'a>> {
    let f = v.optional(key)?;
    if f.nullish()? {
        undef(v)
    } else {
        f.call(v, a)
    }
}
pub(super) fn finally<'a>(v: L<'a>, p: L<'a>, run: Action) -> Result<L<'a>> {
    call(
        resolved(v)?,
        c"finally",
        &[function(p, "onFinally", 0, 0, run)?],
    )
}
pub(super) fn native(p: L<'_>) -> Result<L<'_>> {
    root(p)?.get(c"native")
}
