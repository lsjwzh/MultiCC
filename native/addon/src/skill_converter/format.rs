use super::*;
use multicc_core::skill_converter as format;

pub(super) fn parse_frontmatter<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let doc = format::parse(&js_text(a[0])?);
    let fm = obj(p)?;
    for (key, value) in doc.fields {
        fm.set_key(text(p, &key)?, text(p, &value)?)?;
    }
    fields(
        p,
        &[
            ("fm", fm),
            ("body", text(p, &doc.body)?),
            ("rawFm", text(p, &doc.raw)?),
        ],
    )
}

pub(super) fn serialize_frontmatter<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let mut output = String::from("---\n");
    entries(a[0])?.for_each(|pair| {
        let key = pair.get(c"0")?;
        let value = pair.get(c"1")?;
        format::append_field(
            &mut output,
            &s(key)?,
            &s(value)?,
            value.kind()? == sys::ValueType::napi_string,
        );
        Ok(())
    })?;
    output.push_str("---");
    text(p, &output)
}

pub(super) fn normalize_frontmatter<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let doc = format::parse(&js_text(a[0])?);
    if !a[1].truthy()? {
        return Ok(a[0]);
    }
    let mut normalized = String::from("---\n");
    for (key, value) in &doc.fields {
        if has(a[1], text(p, key)?)? {
            format::append_field(&mut normalized, key, value, true);
        }
    }
    normalized.push_str("---\n\n");
    normalized.push_str(&doc.body);
    text(p, &normalized)
}

pub(super) fn hermes<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let doc = format::parse(&js_text(a[0])?);
    text(p, &doc.hermes(&s(a[1])?))
}

pub(super) fn yaml<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let fm = a[0];
    let name = or(fm.get(c"name")?, text(p, "")?)?;
    let description = or(fm.get(c"description")?, text(p, "")?)?;
    // Use JS code units for the public string result. A 120-unit prefix may
    // end in a lone surrogate; Buffer/file output encodes that as U+FFFD.
    let prefix = replace(slice(description, 0., Some(120.))?, "\"", "g", "\\\"")?;
    let (display, prompt) = format::yaml_titles(&js_text(name)?);
    let start = format!("display_name: \"{display}\"\nshort_description: \"");
    let end = format!("\"\ndefault_prompt: \"{prompt}\"\n");
    cat(p, &[text(p, &start)?, prefix, text(p, &end)?])
}
