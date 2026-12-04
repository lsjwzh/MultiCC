"""Verify the delivered standalone archive, then use its public service CLI."""
import hashlib
from pathlib import Path, PurePosixPath
import stat
import tarfile
import uuid
import zipfile

from harness import loopback_port


def digest(stream):
    h = hashlib.sha256()
    for chunk in iter(lambda: stream.read(1024 * 1024), b""):
        h.update(chunk)
    return h.hexdigest()


def archive_names(path):
    if zipfile.is_zipfile(path):
        with zipfile.ZipFile(path) as archive:
            for info in archive.infolist():
                if info.is_dir():
                    continue
                with archive.open(info) as stream:
                    if stat.S_ISLNK(info.external_attr >> 16):
                        yield info.filename, "link", stream.read().decode()
                    else:
                        yield info.filename, "file", digest(stream)
    else:
        with tarfile.open(path, mode="r:*") as archive:
            for info in archive:
                if info.isdir():
                    continue
                if info.issym():
                    yield info.name, "link", info.linkname
                elif info.isfile():
                    with archive.extractfile(info) as stream:
                        yield info.name, "file", digest(stream)
                else:
                    raise AssertionError(f"unexpected archive member type: {info.name}")


def forbidden(name):
    parts = name.parts
    if any(p.lower() == "node_modules" for p in parts):
        return True
    filename = name.name.lower()
    if filename in {"node", "node.exe", "nodejs", "npm", "npm.cmd", "npx", "npx.cmd"} or filename.endswith(".node"):
        return True
    if not filename.endswith((".js", ".cjs", ".mjs")):
        return False
    # Browser assets may live in the web root or a plugin UI directory.
    return "public" not in parts and not ("plugins" in parts and "ui" in parts[parts.index("plugins") + 1:])


def verify(ctx, bundle, archive):
    if not bundle.is_dir() or not archive.is_file():
        ctx.block(f"需要正式独立发行目录与原始压缩包：{bundle}，{archive}")
    extracted = {p.relative_to(bundle) for p in bundle.rglob("*") if p.is_symlink() or p.is_file()}
    ctx.event("package-inventory", evidence=True, package=str(bundle), entries=len(extracted))
    rejected = sorted(str(p) for p in extracted if forbidden(p))
    ctx.require(not rejected, f"独立服务包含 Node 宿主或后端 JavaScript：{rejected[:20]}")
    matched = set()
    for name, kind, value in archive_names(archive):
        rel = PurePosixPath(name)
        if rel.parts and rel.parts[0] == bundle.name:
            rel = PurePosixPath(*rel.parts[1:])
        if rel.is_absolute() or ".." in rel.parts or rel in matched or not rel.parts:
            raise AssertionError(f"invalid or duplicate archive entry {name}")
        f = bundle.joinpath(*rel.parts)
        if not f.resolve().is_relative_to(bundle):
            raise AssertionError(f"package entry escapes release: {rel}")
        if kind == "link":
            if not f.is_symlink() or str(f.readlink()) != value:
                raise AssertionError(f"archive link mismatch: {rel}")
        elif f.is_symlink() or not f.is_file():
            raise AssertionError(f"missing regular file from archive: {rel}")
        else:
            with f.open("rb") as stream:
                if digest(stream) != value:
                    raise AssertionError(f"archive content mismatch: {rel}")
        matched.add(rel)
    ctx.require(matched == extracted and bool(matched), "压缩包与解包目录逐文件一致")
    gateways = [bundle / p for p in extracted if p.name in ("multicc-gateway", "multicc-gateway.exe")]
    ctx.require(len(gateways) == 1, "独立服务包提供唯一 Rust 网关")
    with gateways[0].open("rb") as stream:
        ctx.require(digest(stream) == ctx.config["gatewayHash"], "包内网关与本次候选网关一致")


def launch(ctx, cli, port, name):
    product = ctx.spawn(name, [cli, "start", "--foreground", "--no-open", "--port", str(port),
                               "--data", str(ctx.state)])
    def ready():
        if product.child.poll() is not None:
            raise AssertionError(f"packaged CLI exited early: {product.child.returncode}")
        try:
            res = ctx.http("GET", "/readyz", port=port, readiness=True)
            return res.status == 200 and res.json().get("status") == "ready"
        except OSError:
            return False
    ctx.wait(ready, "从包入口启动服务", timeout=30)
    return product


def run(ctx):
    bundle = Path(ctx.config["package"]).resolve() if ctx.config.get("package") else None
    archive = Path(ctx.config["archive"]).resolve() if ctx.config.get("archive") else None
    with ctx.case("distribution-inventory"):
        if not bundle or not archive:
            ctx.block("需要 --package 与 --archive")
        verify(ctx, bundle, archive)
    with ctx.case("distribution-launch-restart"):
        if not bundle or not archive or not bundle.is_dir() or not archive.is_file():
            ctx.block("正式独立发行目录或原始压缩包缺失")
        if any(forbidden(p.relative_to(bundle)) for p in bundle.rglob("*")):
            ctx.block("正式包含 Node 后端；见发行清单失败记录")
        cli = bundle / "multicc"
        ctx.require(cli.is_file(), "交付包包含公开的 multicc 启动命令")
        port = loopback_port()
        first = launch(ctx, cli, port, "package-start")
        marker = "release-acceptance-" + uuid.uuid4().hex
        response = ctx.http("POST", "/api/docs-registry",
                            {"title": marker, "url": "/docs/" + marker}, port=port)
        ctx.require(response.status == 201, "从正式包入口创建文档登记")
        entry = response.json()["id"]
        ctx.command("package-stop", [cli, "stop", "--data", str(ctx.state)])
        ctx.wait(lambda: first.child.poll() is not None, "正式包停止第一次服务")
        first.stop()
        second = launch(ctx, cli, port, "package-restart")
        listing = ctx.http("GET", "/api/docs-registry", port=port)
        ctx.require(listing.status == 200 and any(item.get("id") == entry and item.get("title") == marker
                    for item in listing.json()), "重启同一服务包后记录仍可读")
        ctx.command("package-final-stop", [cli, "stop", "--data", str(ctx.state)])
        ctx.wait(lambda: second.child.poll() is not None, "第二次服务正常关闭")
        second.stop()
