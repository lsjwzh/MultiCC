//! Native replacement for `src/native/release-history-ports.js`.
use super::*;

fn create_apk_info_handler<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let ctx = state(p, &[("deps", a[0])])?;
    function(ctx, "apkInfoHandler", 3, 3, |ctx, a| {
        let req_ctx = state(ctx, &[("res", a[1]), ("next", a[2])])?;
        // The retired JS handler read `res.json` before consulting the service;
        // keep that getter order (test-system-routes.js pins the trace).
        req_ctx.set(c"json", req_ctx.get(c"res")?.get(c"json")?)?;
        let job = async_result(ctx, || {
            call(native(ctx)?, c"releaseAssetApkInfo", &[ctx.get(c"deps")?])
        })?;
        let ok = then(job, req_ctx, |rc, a| {
            crate::js_live::invoke(rc.get(c"res")?, rc.get(c"json")?, &[a[0]], "res.json")
        })?;
        recover(ok, req_ctx, |rc, a| rc.get(c"next")?.call_plain(&[a[0]]))
    })
}

fn create_ios_ota_info_handler<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    call(native(p)?, c"releaseAssetIosHandler", &[a[0]])
}

fn create_ios_udid<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    call(binding(p)?.get(c"iosUdid")?, c"createIosUdid", &[])
}

fn mount_system_host_routes<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    call(
        native(p)?,
        c"releaseAssetMount",
        &[a[0], a[1], p.get(c"assetPorts")?, flag(p, false)?],
    )?;
    undef(p)
}

fn mount_apk_download<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    call(
        native(p)?,
        c"releaseAssetMount",
        &[a[0], a[1], p.get(c"assetPorts")?, flag(p, true)?],
    )?;
    undef(p)
}

pub(super) fn create_capture_app<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let handlers = a[0];
    let out = fields(p, &[])?;
    for (prop, method) in [
        ("get", "GET"),
        ("put", "PUT"),
        ("post", "POST"),
        ("patch", "PATCH"),
        ("delete", "DELETE"),
    ] {
        let ctx = fields(p, &[("handlers", handlers), ("method", text(p, method)?)])?;
        out.define_key(
            text(p, prop)?,
            function(ctx, prop, 1, 8, |ctx, a| {
                let mut last = undef(ctx)?;
                for item in a.iter().skip(1) {
                    if !item.undefined()? {
                        last = *item;
                    }
                }
                let key = cat(ctx, &[ctx.get(c"method")?, text(ctx, " ")?, a[0]])?;
                call(ctx.get(c"handlers")?, c"set", &[key, last])?;
                undef(ctx)
            })?,
        )?;
    }
    out.set(c"use", function(p, "use", 0, 0, no_op)?)?;
    Ok(out)
}

pub(super) fn create<'a>(p: L<'a>) -> Result<L<'a>> {
    let http = require(p, "node:http")?;
    let asset_ports = fields(
        p,
        &[
            (
                "createApkInfoHandler",
                function(p, "createApkInfoHandler", 1, 1, create_apk_info_handler)?,
            ),
            (
                "createIosOtaInfoHandler",
                function(
                    p,
                    "createIosOtaInfoHandler",
                    1,
                    1,
                    create_ios_ota_info_handler,
                )?,
            ),
            (
                "createIosUdid",
                function(p, "createIosUdid", 0, 0, create_ios_udid)?,
            ),
        ],
    )?;
    let owner = state(p, &[("assetPorts", asset_ports)])?;
    let out = fields(
        p,
        &[
            ("statusCodes", http.get(c"STATUS_CODES")?),
            (
                "createApkInfoHandler",
                asset_ports.get(c"createApkInfoHandler")?,
            ),
            (
                "createIosOtaInfoHandler",
                asset_ports.get(c"createIosOtaInfoHandler")?,
            ),
            ("createIosUdid", asset_ports.get(c"createIosUdid")?),
            (
                "mountSystemHostRoutes",
                function(
                    owner,
                    "mountSystemHostRoutes",
                    2,
                    2,
                    mount_system_host_routes,
                )?,
            ),
            (
                "mountApkDownload",
                function(owner, "mountApkDownload", 2, 2, mount_apk_download)?,
            ),
            (
                "createCaptureApp",
                function(p, "createCaptureApp", 1, 1, create_capture_app)?,
            ),
        ],
    )?;
    Ok(out)
}
