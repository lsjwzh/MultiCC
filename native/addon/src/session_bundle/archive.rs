use super::*;

fn entry<'a>(entries: L<'a>, name: L<'a>, data: L<'a>) -> Result<()> {
    push(entries, fields(entries, &[("name", name), ("data", data)])?)
}
fn skill_ref<'a>(p: L<'a>, skill: L<'a>, file: L<'a>) -> Result<L<'a>> {
    cat(
        p,
        &[
            text(p, "skills/")?,
            skill.get(c"name")?,
            text(p, "/")?,
            file.get(c"rel")?,
        ],
    )
}
pub(super) fn encode(p: L<'_>) -> Result<L<'_>> {
    let v = payload(p)?;
    let meta = p.get(c"meta")?;
    let entries = array(p)?;
    let summary = fields(
        p,
        &[
            ("format", text(p, "multicc-session-handoff")?),
            ("v", num(p, 3.)?),
            ("createdAt", v.get(c"exportedAt")?),
            ("cli", v.get(c"sessionMeta")?.get(c"cli")?),
            (
                "counts",
                fields(
                    p,
                    &[
                        ("messages", meta.get(c"messages")?),
                        ("scopes", meta.get(c"scopes")?),
                        ("skills", meta.get(c"skills")?.get(c"length")?),
                        ("assets", meta.get(c"assets")?.get(c"files")?),
                        ("assetBytes", meta.get(c"assets")?.get(c"bytes")?),
                    ],
                )?,
            ),
            ("layers", v.get(c"layers")?),
            ("hasGitBundle", meta.get(c"hasGitBundle")?),
            ("note", meta.get(c"note")?),
        ],
    )?;
    entry(
        entries,
        text(p, "meta.json")?,
        call(
            p.global()?.get(c"JSON")?,
            c"stringify",
            &[summary, null(p)?, num(p, 2.)?],
        )?,
    )?;
    let skills = array(p)?;
    v.get(c"skills")?.for_each(|skill| {
        let files = array(p)?;
        skill.get(c"files")?.for_each(|f| {
            push(
                files,
                copy(
                    pick(f, &[c"rel", c"encoding", c"size"])?,
                    &[
                        ("truncated", flag(p, f.get(c"truncated")?.truthy()?)?),
                        ("zipRef", skill_ref(p, skill, f)?),
                    ],
                )?,
            )
        })?;
        push(skills, copy(skill, &[("files", files)])?)
    })?;
    let assets = array(p)?;
    let originals = v.get(c"assets")?.get(c"files")?;
    for i in 0..length(originals)? {
        let f = originals.get_key(num(p, i as f64)?)?;
        let name = or(
            replace(
                replace(string(f.get(c"name")?)?, "[^A-Za-z0-9._-]", "g", "_")?,
                "^\\.+",
                "",
                "dot-",
            )?,
            text(p, "asset")?,
        )?;
        let reference = cat(p, &[text(p, &format!("assets/{i:03}-"))?, name])?;
        push(
            assets,
            copy(
                pick(f, &[c"path", c"name", c"size"])?,
                &[("zipRef", reference)],
            )?,
        )?;
    }
    let zipped = copy(
        v,
        &[
            ("v", num(p, 3.)?),
            ("skills", skills),
            (
                "assets",
                fields(
                    p,
                    &[
                        ("files", assets),
                        ("skipped", v.get(c"assets")?.get(c"skipped")?),
                        ("totalBytes", v.get(c"assets")?.get(c"totalBytes")?),
                    ],
                )?,
            ),
            ("gitBundleB64", undef(p)?),
            (
                "gitBundleZip",
                if v.get(c"gitBundleB64")?.truthy()? {
                    fields(
                        p,
                        &[
                            ("zipRef", text(p, "git.bundle")?),
                            ("note", v.get(c"gitBundleNote")?),
                        ],
                    )?
                } else {
                    null(p)?
                },
            ),
        ],
    )?;
    v.get(c"skills")?.for_each(|skill| {
        skill.get(c"files")?.for_each(|f| {
            entry(
                entries,
                skill_ref(p, skill, f)?,
                buf(
                    p,
                    f.get(c"content")?,
                    if f.get(c"encoding")?.is_string("base64")? {
                        "base64"
                    } else {
                        "utf8"
                    },
                )?,
            )
        })
    })?;
    originals.for_each(|f| {
        let mut reference = undef(p)?;
        for i in 0..length(assets)? {
            let candidate = assets.get_key(num(p, i as f64)?)?;
            if candidate.get(c"path")?.equals(f.get(c"path")?)? {
                reference = candidate.get(c"zipRef")?;
                break;
            }
        }
        entry(entries, reference, buf(p, f.get(c"content")?, "base64")?)
    })?;
    if v.get(c"gitBundleB64")?.truthy()? {
        entry(
            entries,
            text(p, "git.bundle")?,
            buf(p, v.get(c"gitBundleB64")?, "base64")?,
        )?;
    }
    let frame = copy(p, &[("zipEntries", entries)])?;
    then(cipher::encrypt(p, zipped)?, frame, |p, a| {
        let entries = p.get(c"zipEntries")?;
        entry(entries, text(p, "manifest.json")?, stringify(a[0])?)?;
        let packed = crate::handoff_zip::create_for_bundle(entries, zip_options(p)?)?;
        then(packed, p, send_zip)
    })
}

fn send_zip<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let zip = a[0];
    let v = payload(p)?;
    event(p, true)?;
    let res = p.get(c"res")?;
    call(
        res,
        c"set",
        &[text(p, "Content-Type")?, text(p, "application/zip")?],
    )?;
    let stamp = or(
        replace(
            replace(
                replace(
                    string(or(v.get(c"exportedAt")?, text(p, "")?)?)?,
                    "[-:]",
                    "g",
                    "",
                )?,
                "\\.\\d+Z?$",
                "",
                "",
            )?,
            "T",
            "",
            "-",
        )?,
        text(p, "export")?,
    )?;
    call(
        res,
        c"set",
        &[
            text(p, "Content-Disposition")?,
            cat(
                p,
                &[
                    text(p, "attachment; filename=\"multicc-handoff-")?,
                    stamp,
                    text(p, ".zip\"")?,
                ],
            )?,
        ],
    )?;
    call(
        res,
        c"set",
        &[text(p, "Content-Length")?, string(zip.get(c"length")?)?],
    )?;
    call(res, c"send", &[zip])
}
fn required<'a>(p: L<'a>, by: L<'a>, reference: L<'a>) -> Result<L<'a>> {
    let data = get(by, reference)?;
    if !call(ports(p)?.get(c"Buffer")?, c"isBuffer", &[data])?.truthy()? {
        return Err(napi::Error::from_reason(format!(
            "referenced zip entry missing or corrupt: {}",
            s(reference)?
        )));
    }
    Ok(data)
}
pub(super) fn decode(p: L<'_>) -> Result<L<'_>> {
    let entries =
        crate::handoff_zip::read_for_bundle(p.get(c"req")?.get(c"body")?, zip_options(p)?)?;
    then(entries, p, |p, a| {
        let by = map(p)?;
        a[0].for_each(|e| put(by, e.get(c"name")?, e.get(c"data")?))?;
        let enc = get(by, text(p, "manifest.json")?)?;
        if !enc.truthy()? {
            return Err(napi::Error::from_reason("manifest.json entry missing"));
        }
        let manifest = parse(encoded(enc, "utf8")?)?;
        let plaintext = cipher::decrypt(p, p.get(c"passphrase")?, manifest)?;
        then(plaintext, copy(p, &[("byName", by)])?, restore_entries)
    })
}

fn restore_entries<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let v = parse(encoded(a[0], "utf8")?)?;
    let by = p.get(c"byName")?;
    if !v.truthy()? || !v.get(c"v")?.equals(num(p, 3.)?)? || !v.get(c"sessionMeta")?.truthy()? {
        return Err(napi::Error::from_reason("unsupported bundle version"));
    }
    let skills = array(p)?;
    if v.get(c"skills")?.is_array()? {
        v.get(c"skills")?.for_each(|skill| {
            let files = array(p)?;
            or(skill.get(c"files")?, array(p)?)?.for_each(|f| {
                let data = required(p, by, f.get(c"zipRef")?)?;
                push(
                    files,
                    copy(
                        pick(f, &[c"rel", c"encoding"])?,
                        &[(
                            "content",
                            encoded(
                                data,
                                if f.get(c"encoding")?.is_string("base64")? {
                                    "base64"
                                } else {
                                    "utf8"
                                },
                            )?,
                        )],
                    )?,
                )
            })?;
            push(skills, copy(skill, &[("files", files)])?)
        })?;
    }
    let assets = array(p)?;
    or(v.get(c"assets")?.optional(c"files")?, array(p)?)?.for_each(|f| {
        push(
            assets,
            copy(
                pick(f, &[c"path", c"name", c"size"])?,
                &[
                    ("encoding", text(p, "base64")?),
                    (
                        "content",
                        encoded(required(p, by, f.get(c"zipRef")?)?, "base64")?,
                    ),
                ],
            )?,
        )
    })?;
    let git = v.get(c"gitBundleZip")?;
    copy(
        v,
        &[
            ("v", num(p, 2.)?),
            ("skills", skills),
            (
                "assets",
                fields(
                    p,
                    &[
                        ("files", assets),
                        (
                            "skipped",
                            or(v.get(c"assets")?.optional(c"skipped")?, array(p)?)?,
                        ),
                        (
                            "totalBytes",
                            or(v.get(c"assets")?.optional(c"totalBytes")?, num(p, 0.)?)?,
                        ),
                    ],
                )?,
            ),
            (
                "gitBundleB64",
                if git.truthy()? {
                    encoded(required(p, by, git.get(c"zipRef")?)?, "base64")?
                } else {
                    null(p)?
                },
            ),
            (
                "gitBundleNote",
                or(
                    git.optional(c"note")?,
                    or(v.get(c"gitBundleNote")?, null(p)?)?,
                )?,
            ),
        ],
    )
}
