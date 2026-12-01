//! SDK policy and private-module lifecycle. Host ports retain Node's loader and
//! WebSocket subclass ABI until the upstream SDKs offer native transport hooks.
use crate::event_push_ports::util::*;
use napi_derive::napi;

fn request<'a>(c: L<'a>, config: L<'a>) -> Result<L<'a>> {
    let agent = c.get(c"agent")?;
    let options = copy(
        config,
        &[
            ("httpAgent", agent),
            ("httpsAgent", agent),
            ("proxy", flag(c, false)?),
        ],
    )?;
    call(c.get(c"base")?, c"request", &[options])
}
fn lark<'a>(p: L<'a>, base: L<'a>) -> Result<L<'a>> {
    let c = fields(p, &[("base", base), ("agent", p.get(c"outboundAgent")?)])?;
    let f = function(c, "request", 1, 1, |c, a| request(c, a[0]))?;
    f.set(c"request", f)?;
    for (name, data) in [
        ("get", false),
        ("delete", false),
        ("head", false),
        ("options", false),
        ("post", true),
        ("put", true),
        ("patch", true),
    ] {
        let state = copy(c, &[("method", text(c, name)?), ("data", flag(c, data)?)])?;
        let method = function(state, name, if data { 3 } else { 2 }, 3, |c, a| {
            let data = c.get(c"data")?.truthy()?;
            let config = spread(a[if data { 2 } else { 1 }])?;
            config.set(c"url", a[0])?;
            if data {
                config.set(c"data", a[1])?;
            }
            config.set(c"method", c.get(c"method")?)?;
            request(c, config)
        })?;
        f.set_key(text(p, name)?, method)?;
    }
    Ok(f)
}
fn discord(p: L<'_>) -> Result<L<'_>> {
    let cached = p.get(c"cached")?;
    if cached.truthy()? {
        return Ok(cached);
    }
    let ports = p.get(c"ports")?;
    let module = ports.get(c"Module")?;
    let discord_require = call(
        module,
        c"createRequire",
        &[call(ports, c"resolveDiscord", &[])?],
    )?;
    let filename = call(discord_require, c"resolve", &[text(p, "@discordjs/ws")?])?;
    let local = call(module, c"createRequire", &[filename])?;
    let ws = call(ports, c"webSocketSubclass", &[ports.get(c"outboundAgent")?])?;
    ws.set(c"WebSocket", ws)?;
    let scoped = module.construct(&[filename, ports.get(c"parentModule")?])?;
    scoped.set(c"filename", filename)?;
    let dirname = call(ports.get(c"path")?, c"dirname", &[filename])?;
    scoped.set(c"paths", call(module, c"_nodeModulePaths", &[dirname])?)?;
    let state = fields(
        p,
        &[("local", local), ("ws", ws), ("injected", flag(p, false)?)],
    )?;
    scoped.set(
        c"require",
        function(state, "require", 1, 1, |s, a| {
            if eq(a[0], "ws")? {
                s.set(c"injected", flag(s, true)?)?;
                s.get(c"ws")
            } else {
                s.get(c"local")?.call_plain(&[a[0]])
            }
        })?,
    )?;
    let source = call(
        ports.get(c"fs")?,
        c"readFileSync",
        &[filename, text(p, "utf8")?],
    )?;
    call(scoped, c"_compile", &[source, filename])?;
    let exports = scoped.get(c"exports")?;
    if !state.get(c"injected")?.truthy()? || !callable(exports.get(c"SimpleShardingStrategy")?)? {
        return Err(napi::Error::from_reason(
            "Discord SDK 网络接口已变化，无法安全应用代理",
        ));
    }
    p.set(c"cached", exports)?;
    Ok(exports)
}
#[napi]
pub fn sdk_bridges_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let ports = L::new(&env, ports);
    let state = fields(ports, &[("ports", ports), ("cached", undef(ports)?)])?;
    Ok(methods(
        state,
        &[
            ("createLarkHttpInstance", 1, |p, a| {
                lark(p.get(c"ports")?, a[0])
            }),
            ("buildDiscordStrategy", 1, |p, a| {
                discord(p)?
                    .get(c"SimpleShardingStrategy")?
                    .construct(&[a[0]])
            }),
        ],
    )?
    .raw())
}
