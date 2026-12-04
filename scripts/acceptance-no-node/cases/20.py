"""Accept artifact publication, chat transfers and managed service downloads."""

from contextlib import contextmanager
import hashlib
from http import client
import json
import os
from pathlib import Path
import re
import secrets
import shlex
import shutil
import socket
import subprocess
import sys
from urllib.parse import quote, urlencode

from harness import HOST_ERRORS, RESPONSE_LIMIT, loopback_port, processes, sha256
from wire import json_response


ARTIFACTS = "/api/artifacts"
REGISTRY = "/api/docs-registry"
ROUTE_NAME = "acceptance20"
ROUTE = f"/api/service-routes/{ROUTE_NAME}"
PROXY_PROOF = f"/services/{ROUTE_NAME}/proof"
REMOTE = {"X-Forwarded-For": "198.51.100.20", "Accept": "application/json"}
FOREIGN_ORIGIN = "https://origin.fixture.invalid"
CLI_SESSION = "acceptance-20-artifact"
CLI_SHIM = Path("skills/multicc-artifact/bin") / ("artifact.cmd" if sys.platform == "win32" else "artifact")

SERVICE = '''\
from http.server import BaseHTTPRequestHandler, HTTPServer
import os
from pathlib import Path
import signal
import sys

port, marker, proof = sys.argv[1:]
payload = Path(proof).read_bytes()

class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path != "/proof":
            self.send_error(404)
            return
        self.send_response(200)
        self.send_header("Content-Type", "application/octet-stream")
        self.send_header("Content-Disposition", 'attachment; filename="proof.bin"')
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

signal.alarm(75)
with HTTPServer(("127.0.0.1", int(port)), Handler) as server:
    pid = os.getpid()
    Path(marker).write_text(str(pid), encoding="ascii")
    print(f"20 service ready {pid}", flush=True)
    server.serve_forever()
'''


def native_response(ctx, method, path, body=None, *, status=200, **kwargs):
    response = ctx.http(method, path, body, **kwargs)
    route = path.split("?", 1)[0]
    lifecycle = re.fullmatch(r"/api/docs-registry/[^/]+/(?:start|stop|log)", route)
    creation = method == "POST" and route in (ARTIFACTS, REGISTRY)
    if response.status == 501 or (response.status in (404, 405) and (creation or lifecycle)
                                 and "entry not found" not in response.text):
        ctx.block(f"{method} {path} 缺少正式 Rust 生产入口")
    ctx.require(response.status == status, f"{method} {path} 应返回 HTTP {status}，实际为 {response.status}")
    return response


def registry_entry(ctx, ident):
    entries = native_response(ctx, "GET", REGISTRY).json()
    matches = [entry for entry in entries if entry.get("id") == ident]
    ctx.require(len(matches) == 1, "生产文档登记中恰有一条匹配的记录")
    return matches[0]


def create_artifact(ctx, content):
    dto = native_response(ctx, "POST", f"{ARTIFACTS}?name=proof.bin", content, status=201,
                          headers={"Content-Type": "application/octet-stream"}).json()
    ident = dto.get("id", "")
    ctx.require(isinstance(ident, str) and re.fullmatch(r"[0-9a-fA-F]{32}", ident), "发布返回 32 位十六进制产物 ID")
    path = ctx.state / "artifacts" / ident / "proof.bin"
    url = f"/artifacts/{ident}/proof.bin"
    ctx.require(dto.get("name") == "proof.bin" and dto.get("url") == url and dto.get("path") == str(path)
                and path.is_file() and path.resolve() == path and path.read_bytes() == content,
                "发布 DTO、隔离产物路径及实际落盘字节一致")
    return ident, url, path


def check_artifacts(ctx):
    content = b"\x00\xff\x80" + secrets.token_bytes(40)
    ident, url, path = create_artifact(ctx, content)
    other_data = b"\x00\xfe" + secrets.token_bytes(32)
    other_id, other_url, other_path = create_artifact(ctx, other_data)
    ctx.require(ident != other_id, "两次真实发布产生不同产物 ID")
    for address, expected in ((url, content), (other_url, other_data)):
        response = native_response(ctx, "GET", address, headers=REMOTE, auth=False)
        ctx.require(response.content == expected, "模拟外部客户端凭公开产物 URL 下载原始字节")
    downloaded = native_response(ctx, "GET", f"{url}?download=1", headers=REMOTE, auth=False)
    headers = {name.lower(): value for name, value in downloaded.headers.items()}
    ctx.require(headers.get("content-disposition") == 'attachment; filename="proof.bin"'
                and downloaded.content == content, "下载参数返回附件和完整二进制内容")
    section = native_response(ctx, "GET", url, status=206, headers={**REMOTE, "Range": "bytes=1-3"}, auth=False)
    head = native_response(ctx, "HEAD", url, headers=REMOTE, auth=False)
    ctx.require(section.content == content[1:4] and head.content == b"", "产物 Range 字节正确，HEAD 响应体为空")

    root = path.parent.parent
    before = {entry.name for entry in root.iterdir()}
    binary = {"Content-Type": "application/octet-stream"}
    endpoint = f"{ARTIFACTS}?name=proof.bin"
    denied = json_response(ctx, "POST", endpoint, content, headers={**binary, **REMOTE}, auth=False, status=403)
    ctx.require(denied.get("code") == "AUTH_REQUIRED", "外部匿名发布被鉴权层拒绝")
    denied = json_response(ctx, "POST", endpoint, content, headers={**binary, "Origin": FOREIGN_ORIGIN}, status=403)
    ctx.require(denied.get("error") == "origin_mismatch", "外来 Origin 不能发布产物")
    denied = json_response(ctx, "POST", ARTIFACTS + "?" + urlencode({"name": "../escape"}), content,
                           headers=binary, status=400)
    ctx.require(denied.get("error") == "invalid_artifact_name" and {entry.name for entry in root.iterdir()} == before,
                "拒绝非法文件名，各拒绝路径均未新建产物目录")

    private_file = ctx.work / "artifact-private-20.bin"
    private_bytes = b"\x00private " + secrets.token_bytes(16)
    private_file.write_bytes(private_bytes)
    (path.parent / "other-id").symlink_to(other_path.parent, target_is_directory=True)
    (path.parent / "private.bin").symlink_to(private_file)
    for address in (f"/artifacts/{ident}/%2e%2e/{other_id}/proof.bin",
                    f"/artifacts/{ident}/other-id/proof.bin", f"/artifacts/{ident}/private.bin"):
        refused = native_response(ctx, "GET", address, status=404, headers=REMOTE, auth=False)
        ctx.require(other_data not in refused.content and private_bytes not in refused.content,
                    "公开路径不能读取另一产物或隔离工作区的私有文件")

    entry = native_response(ctx, "POST", REGISTRY, {
        "kind": "file", "title": "20 artifact proof", "url": url, "cwd": str(ctx.work),
    }, status=201).json()
    ctx.require(entry.get("id") and entry.get("url") == url and entry.get("dir") == str(ctx.work),
                "正式登记将产物 URL 关联到提交的目录")
    ctx.restart()
    restored = registry_entry(ctx, entry["id"])
    reloaded = native_response(ctx, "GET", url, headers=REMOTE, auth=False)
    ctx.require(restored.get("url") == url and restored.get("dir") == str(ctx.work) and reloaded.content == content,
                "重启后登记 ID、URL、目录及原始产物字节均可读")


def _artifact_cli(ctx, label, entry, *args, source=b"", explicit=True, base=None, expected=0):
    binary = Path(ctx.config["gateway"])
    env = {
        "HOME": str(ctx.home), "PATH": str(ctx.bin),
        "MULTICC_ARTIFACTS_DIR": str(ctx.state / "artifacts"),
        "MULTICC_BASE_URL": base or f"http://127.0.0.1:{ctx.port}",
        "MULTICC_SESSION_ID": CLI_SESSION,
    }
    if explicit:
        env["MULTICC_GATEWAY_BIN"] = str(binary)
    command = ctx.sandbox([*entry, *args])
    stdout, stderr = f"20-cli-{label}.stdout.log", f"20-cli-{label}.stderr.log"
    ctx.event("artifact-cli-start", command=command, cwd=str(ctx.work), environment=env)
    with (ctx.root / stdout).open("xb") as out, (ctx.root / stderr).open("xb") as err:
        result = subprocess.run(command, cwd=ctx.work, env=env, input=source, stdout=out, stderr=err,
                                timeout=25)
    ctx.event("artifact-cli-exit", evidence=True, scenario=label, exitCode=result.returncode,
              stdout=stdout, stderr=stderr)
    if expected is not None:
        ctx.require(result.returncode == expected, f"产物 CLI {label} 退出码为 {expected}")
    return result.returncode, (ctx.root / stdout).read_bytes()


def _no_node_path(ctx):
    ctx.require(not any(shutil.which(name, path=str(ctx.bin)) for name in ("node", "nodejs", "npm", "npx")),
                "CLI 使用无 Node 的隔离 PATH")


def _package_server(ctx):
    package = ctx.config.get("package")
    if not package:
        return None
    resources = "MultiCC.app/Contents/Resources" if sys.platform == "darwin" else "Resources"
    return Path(package) / resources / "app-server"


def _cli_entry(ctx):
    binary = [ctx.config["gateway"], "artifact"]
    status, help_text = _artifact_cli(ctx, "probe", binary, "--help", expected=None)
    if status != 0 or b"artifact page" not in help_text:
        ctx.block("候选原生网关尚无已接线的 artifact 子命令")
    servers = [ctx.here.parents[1]]
    if ctx.config.get("runtime"):
        servers.insert(0, Path(ctx.config["runtime"]))
    package = _package_server(ctx)
    if package:
        servers.insert(0, package)
    for server in servers:
        shim = server / CLI_SHIM
        if sys.platform != "win32" and shim.is_file() and os.access(shim, os.X_OK):
            staged = ctx.root / "20-explicit-artifact"
            shutil.copy2(shim, staged)
            ctx.event("artifact-cli-entry", evidence=True, mode="explicit-bin-shim",
                      shim=str(shim), sha256=sha256(staged))
            return [staged]
    ctx.event("artifact-cli-entry", evidence=True, mode="candidate-subcommand", binary=binary[0])
    return binary


def _cli_registry(ctx, url, kind, *, related=None):
    rows = native_response(ctx, "GET", REGISTRY).json()
    matches = [row for row in rows if row.get("url") == url]
    ctx.require(len(matches) == 1, "本地 CLI 发布后，原生登记按 URL 返回唯一记录")
    row = matches[0]
    ctx.require(row.get("kind") == kind and row.get("cwd") == str(ctx.work)
                and row.get("sessionId") == CLI_SESSION and row.get("source") == "agent"
                and row.get("permanent") is False,
                "登记记录保留发布类型、工作目录、隔离会话及临时来源")
    if related is not None:
        ctx.require(row.get("relatedArtifactIds") == related, "登记保留指定顺序的关联素材 ID")
    return row["id"]


def _stream_artifact(ctx, url, length, digest):
    conn = client.HTTPConnection("127.0.0.1", ctx.port, timeout=12)
    try:
        conn.request("GET", url, headers=REMOTE)
        with conn.getresponse() as reply:
            ctx.require(reply.status == 200 and reply.getheader("Content-Length") == str(length),
                        "匿名 GET 返回大产物及其完整长度")
            actual = hashlib.sha256()
            received = 0
            for block in iter(lambda: reply.read(1024 * 1024), b""):
                received += len(block)
                actual.update(block)
            ctx.event("artifact-stream-digest", evidence=True, url=url, status=reply.status,
                      length=received, sha256=actual.hexdigest())
    finally:
        conn.close()
    ctx.require(received == length and actual.hexdigest() == digest,
                "完整 GET 流与原文件及落盘文件的 SHA-256 相同")


def _cli_boundaries(ctx, entry, root, directory, source):
    outside = ctx.root / "20-artifact-outside"
    outside.mkdir()
    sentinel = outside / "sentinel.bin"
    original = b"20 outside artifact sentinel\x00\xff"
    sentinel.write_bytes(original)
    alias = root / "20-link-directory"
    alias.symlink_to(outside, target_is_directory=True)
    leaf = directory / "20-link.bin"
    leaf.symlink_to(sentinel)
    for label, ident, name in (
        ("traversal", "..", sentinel.name),
        ("directory-link", alias.name, sentinel.name),
        ("file-link", directory.name, leaf.name),
    ):
        status, _ = _artifact_cli(ctx, label, entry, "file", "--id", ident, "--name", name,
                                  "--from", source, expected=None)
        ctx.require(status > 0 and sentinel.read_bytes() == original and alias.is_symlink() and leaf.is_symlink()
                    and not (root.parent / sentinel.name).exists(),
                    f"{label} 发布被拒绝，外部哨兵与链接保持原样")
    _artifact_cli(ctx, "rm-link", entry, "rm", alias.name)
    ctx.require(not alias.is_symlink() and not alias.exists() and sentinel.read_bytes() == original,
                "rm 仅移除链接，链接所在的外部目录及哨兵保持原样")
    return sentinel, original


def check_artifact_cli(ctx):
    _no_node_path(ctx)
    entry = _cli_entry(ctx)
    root = ctx.state / "artifacts"
    ident = "proof-assets"
    directory = root / ident
    page = f"/artifacts/{ident}/index.html"
    fragment = "<h1>产物样例</h1>".encode()
    _, quiet = _artifact_cli(ctx, "page", entry, "page", "--id", ident, "--title", "标题", "--quiet",
                             source=fragment)
    ctx.require(quiet == f"{page}\n".encode(), "stdin 页面只输出含换行的精确相对链接")
    published = native_response(ctx, "GET", page, headers=REMOTE, auth=False).content
    ctx.require(published == (directory / "index.html").read_bytes() and fragment in published
                and published.startswith(b"<!DOCTYPE html>") and b'<meta charset="UTF-8">' in published
                and "<title>标题</title>".encode() in published and published.endswith(b"</html>"),
                "正式公开路由读回 UTF-8 内容和生成的 HTML 外壳")
    page_entry = _cli_registry(ctx, page, "page")

    payload = b"\x00\xff\x81" + secrets.token_bytes(32)
    source = ctx.work / "20-cli-source.bin"
    source.write_bytes(payload)
    asset = f"/artifacts/{ident}/__.bin"
    _, output = _artifact_cli(ctx, "file", entry, "file", "--id", ident, "--name", "样例.bin", "--from", source,
                             "--related", "source,audio")
    ctx.require(f"[⬇️ 下载 __.bin]({asset}?download=1)".encode() in output.splitlines()
                and (directory / "__.bin").read_bytes() == payload,
                "同目录复用将 Unicode 名称归一为 __.bin，并输出相对 Markdown 下载链接")
    _cli_registry(ctx, asset, "file", related=["source", "audio"])

    document = "<!doctype html>\r\n<html><head><title>原始</title></head><body>完整页面</body></html>\r\n".encode()
    original = ctx.work / "20-cli-full.html"
    original.write_bytes(document)
    _, output = _artifact_cli(ctx, "full-html", entry, "page", "--from", original, "--quiet")
    match = re.fullmatch(rb"(/artifacts/([0-9a-f]{16})/index\.html)\n", output)
    ctx.require(match is not None, "无指定 ID 时页面链接使用 16 位小写十六进制 ID")
    full_url, full_id = (part.decode("ascii") for part in match.groups())
    ctx.require((root / full_id / "index.html").read_bytes() == document
                and native_response(ctx, "GET", full_url, headers=REMOTE, auth=False).content == document,
                "来自 --from 的完整 HTML 在磁盘与公开 GET 保留原字节")

    large = ctx.work / "20-cli-large.bin"
    block = bytes(range(256)) * 4096
    with large.open("wb") as stream:
        for _ in range(26):
            stream.write(block)
        stream.write(payload)
    length, digest = large.stat().st_size, sha256(large)
    large_url = f"/artifacts/{ident}/large.bin"
    _artifact_cli(ctx, "large", entry, "file", "--id", ident, "--name", "large.bin", "--from", large)
    ctx.require(length > 26 * 1024 * 1024 and sha256(directory / "large.bin") == digest,
                "超过 26 MiB 的二进制输入原字节落盘")
    _stream_artifact(ctx, large_url, length, digest)

    _, listing = _artifact_cli(ctx, "list", entry, "list")
    rows = [row for row in listing.splitlines() if row.startswith(b"proof-assets  [")]
    ctx.require(len(rows) == 1 and all(name in rows[0] for name in (b"index.html", b"__.bin", b"large.bin")),
                "list 在同一产物目录行列出页面和两个附件")

    sentinel, sentinel_bytes = _cli_boundaries(ctx, entry, root, directory, source)
    offline_url = "/artifacts/20-registry-offline/kept.bin"
    with socket.socket() as unused:
        unused.bind(("127.0.0.1", 0))
        offline = f"http://127.0.0.1:{unused.getsockname()[1]}"
        _, output = _artifact_cli(ctx, "offline", entry, "file", "--id", "20-registry-offline", "--name",
                                 "kept.bin", "--from", source, "--quiet", base=offline)
    ctx.require(output == f"{offline_url}\n".encode()
                and (root / "20-registry-offline" / "kept.bin").read_bytes() == payload
                and not any(row.get("url") == offline_url for row in native_response(ctx, "GET", REGISTRY).json()),
                "登记端口关闭时退出码仍为 0，文件和相对链接保留")

    ctx.restart()
    ctx.require(registry_entry(ctx, page_entry).get("url") == page
                and native_response(ctx, "GET", page, headers=REMOTE, auth=False).content == published
                and native_response(ctx, "GET", full_url, headers=REMOTE, auth=False).content == document
                and native_response(ctx, "GET", asset + "?download=1", headers=REMOTE, auth=False).content == payload
                and native_response(ctx, "GET", offline_url, headers=REMOTE, auth=False).content == payload,
                "重启后的登记、公开页面、附件下载和离线登记产物保持原字节")
    _stream_artifact(ctx, large_url, length, digest)
    offset = length - len(payload)
    section = native_response(ctx, "GET", large_url, status=206,
                              headers={**REMOTE, "Range": f"bytes={offset}-"}, auth=False)
    content_range = next((value for key, value in section.headers.items() if key.lower() == "content-range"), "")
    ctx.require(section.content == payload and content_range == f"bytes {offset}-{length - 1}/{length}",
                "重启后公开 Range 返回大文件真实的二进制尾部及完整长度")

    _artifact_cli(ctx, "rm", entry, "rm", ident)
    ctx.require(not directory.exists() and sentinel.read_bytes() == sentinel_bytes,
                "rm 移除实际产物及其资源，目录内部别名的外部目标依旧完整")
    for url in (page, asset + "?download=1", large_url):
        native_response(ctx, "GET", url, status=404, headers=REMOTE, auth=False)


def check_packaged_artifact_cli(ctx):
    if sys.platform == "win32":
        ctx.block("Windows 包内 artifact.cmd 的实际执行需 Windows 验收载体")
    server = _package_server(ctx)
    if server is None:
        ctx.block("包内 artifact 相对查找需要同候选发行包的实际解压目录 --package")
    _no_node_path(ctx)
    shim, binary = server / CLI_SHIM, server / "bin" / "multicc-gateway"
    ctx.require(all(path.is_file() and os.access(path, os.X_OK) for path in (shim, binary)),
                "实际发行包包含可执行的内置产物入口及相邻 app-server/bin 网关")
    ctx.require(sha256(binary) == ctx.config["gatewayHash"],
                "发行包相邻原生网关与本次候选字节一致")
    # Use the extracted bytes in the same relative layout inside the worker's
    # readable sandbox, with no gateway override or gateway on PATH.
    staged = ctx.root / "20-package" / "app-server"
    for path in (shim, binary):
        destination = staged / path.relative_to(server)
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(path, destination)
    ctx.require(not any(shutil.which(name, path=str(ctx.bin))
                        for name in ("multicc-gateway", "multicc-gateway.exe")), "隔离 PATH 中无备用网关")
    payload = b"20 packaged native artifact\x00\xff"
    url = "/artifacts/20-bundled-cli/native.bin"
    _, output = _artifact_cli(ctx, "package", [staged / CLI_SHIM], "file", "--id", "20-bundled-cli",
                             "--name", "native.bin", "--quiet", source=payload, explicit=False)
    ctx.require(output == f"{url}\n".encode()
                and native_response(ctx, "GET", url, headers=REMOTE, auth=False).content == payload,
                "包内入口通过相对路径找到候选网关，发布的字节可由正式路由读取")


def ticket_request(ctx, method, route, *, query=None, body=None, status=200):
    headers = dict(REMOTE)
    if body is not None:
        headers.update({"Content-Type": "application/json", "X-Access-Token": ctx.token})
    endpoint = route if query is None else route + "?" + urlencode(query)
    connection = client.HTTPConnection("127.0.0.1", ctx.port, timeout=8)
    try:
        data = None if body is None else json.dumps(body).encode("utf-8")
        connection.request(method, endpoint, body=data, headers=headers)
        response = connection.getresponse()
        payload = response.read(RESPONSE_LIMIT + 1)
    except (OSError, client.HTTPException, ValueError) as error:
        raise AssertionError(f"{method} {route} 无法完成请求（{type(error).__name__}）") from None
    finally:
        connection.close()
    ctx.event("download-ticket-http", evidence=True, method=method, route=route, status=response.status)
    ctx.require(len(payload) <= RESPONSE_LIMIT, "票据请求响应长度在验收范围内")
    if response.status == 503 and any(code.encode() in payload for code in HOST_ERRORS):
        ctx.block(f"{method} {route} 缺少正式 Rust 票据入口")
    ctx.require(response.status == status, f"{method} {route} 应返回 HTTP {status}，实际为 {response.status}")
    return payload


def check_upload(ctx):
    content = f"upload acceptance fixture {secrets.token_hex(16)}\n".encode("ascii")
    boundary = "multicc-acceptance-multipart"
    part = (f"--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; "
            "filename=\"roundtrip.txt\"\r\nContent-Type: text/plain\r\n\r\n").encode() + content
    headers = {"Content-Type": f"multipart/form-data; boundary={boundary}"}
    uploaded = json_response(ctx, "POST", "/api/upload", part + f"\r\n--{boundary}--\r\n".encode(), headers=headers)
    target = Path(uploaded["path"])
    ctx.require(uploaded["name"] == "roundtrip.txt" and target.is_relative_to(ctx.tmp)
                and target.is_file() and target.read_bytes() == content, "multipart 聊天文件在隔离临时目录完整落盘")

    before = set(ctx.tmp.rglob("*"))
    invalid = json_response(ctx, "POST", "/api/upload", part, headers=headers, status=500)
    ctx.require(invalid.get("code") == "UPLOAD_FAILED" and set(ctx.tmp.rglob("*")) == before,
                "缺少 multipart 终止边界时返回 UPLOAD_FAILED 且不留临时文件")
    address = "/api/download?" + urlencode({"path": str(target)})
    denied = json_response(ctx, "GET", address, status=403, auth=False, headers=REMOTE)
    ctx.require(denied.get("code") == "AUTH_REQUIRED", "外部匿名不能通过普通下载读取上传文件")
    full = native_response(ctx, "GET", address)
    partial = native_response(ctx, "GET", address, status=206, headers={"Range": "bytes=1-3"})
    ctx.require(full.content == content and partial.content == content[1:4], "上传下载保持完整字节及 Range 切片")

    issued = json.loads(ticket_request(ctx, "POST", "/api/auth/download-ticket", body={"path": str(target)}))
    ticket = issued.get("ticket")
    ctx.require(isinstance(ticket, str) and bool(ticket), "生产路由为已上传文件签发票据")
    ticketed = {"path": str(target), "download_ticket": ticket}
    ctx.require(ticket_request(ctx, "GET", "/api/download", query=ticketed) == content, "票据允许读取所绑定的文件")
    other = ctx.work / "ticket-other-20.txt"
    other.write_bytes(b"other download fixture\n")
    ticket_request(ctx, "GET", "/api/download", query={**ticketed, "path": str(other)}, status=403)
    ctx.restart()
    ticket_request(ctx, "GET", "/api/download", query=ticketed, status=403)
    ctx.require(native_response(ctx, "GET", address).content == content, "网关重启后普通授权仍可读取同一上传字节")
    cleaned = json_response(ctx, "DELETE", "/api/uploads/cleanup")
    ctx.require(cleaned["deleted"] == 1 and not target.exists(), "清理仅删除本用例的聊天上传文件")
    native_response(ctx, "GET", address, status=404)


def listener_closed(port):
    try:
        with socket.create_connection(("127.0.0.1", port), timeout=0.25):
            return False
    except ConnectionRefusedError:
        return True


@contextmanager
def running_service(ctx, registry_path, script, marker, port):
    if marker.is_file():
        marker.unlink()
    started = native_response(ctx, "POST", f"{registry_path}/start", {}).json()
    pid = started.get("pid")
    try:
        ctx.require(type(pid) is int and pid > 1 and started.get("pidSource") == "spawned"
                    and started.get("status") == "starting", "登记服务的 start 返回真实主管 PID 和 starting")

        def ready():
            if not marker.is_file() or marker.read_text(encoding="ascii") != str(pid):
                return None
            row = processes().get(pid)
            if (row and row["group"] == pid and row["parent"] == ctx.current_gateway.child.pid
                    and str(script) in row["args"] and not listener_closed(port)):
                return row
            return None

        process = ctx.wait(ready, "登记进程的实际 PID、进程组及监听端口就绪", timeout=8)
        ctx.event("registered-service-process", evidence=True, pid=pid, group=process["group"], port=port)
        log = native_response(ctx, "GET", f"{registry_path}/log")
        ctx.require(f"20 service ready {pid}" in log.text, "生产 log 返回相同服务进程实际写出的就绪日志")
        yield pid
    finally:
        stopped = native_response(ctx, "POST", f"{registry_path}/stop", {}).json()
        ctx.require(stopped.get("status") == "down" and "pid" in stopped and stopped["pid"] is None,
                    "正式 stop 关闭已启动服务并清空登记 PID")
        ctx.wait(lambda: listener_closed(port) and pid not in processes(), "登记进程退出且监听端口关闭", timeout=5)


def check_service(ctx):
    port = loopback_port()
    target = f"http://127.0.0.1:{port}"
    script = ctx.root / "service-20.py"
    payload = ctx.work / "service-proof.bin"
    marker = ctx.work / "service-20.pid"
    content = b"\x00\xff\x81" + secrets.token_bytes(40)
    script.write_text(SERVICE, encoding="utf-8")
    payload.write_bytes(content)
    command = "exec " + shlex.join([sys.executable, str(script), str(port), str(marker), str(payload)])
    registered = native_response(ctx, "POST", REGISTRY, {
        "kind": "service", "title": "20 managed service", "url": target, "cwd": str(ctx.work),
        "startCmd": command, "port": port,
    }, status=201).json()
    ctx.require(registered.get("id") and registered.get("kind") == "service" and registered.get("port") == port,
                "生产 registry 持久登记服务及其启动端口")
    registry_path = f"{REGISTRY}/{quote(registered['id'], safe='')}"
    route = {"target": target, "access": "private", "enabled": True}
    same_origin = {"Origin": f"http://127.0.0.1:{ctx.port}"}

    with running_service(ctx, registry_path, script, marker, port) as first:
        repeated = json_response(ctx, "POST", f"{registry_path}/start", {}, status=409)
        ctx.require(repeated.get("error") == "already running", "重复 start 拒绝创建第二个进程")
        active = registry_entry(ctx, registered["id"])
        ctx.require(active.get("pid") == first and active.get("pidSource") == "spawned",
                    "登记读取返回同一已启动进程身份")
        stored = json_response(ctx, "PUT", ROUTE, route, headers=same_origin)
        ctx.require(stored.get("name") == ROUTE_NAME and stored.get("target") == target and stored.get("access") == "private",
                    "生产路由保存真实进程的私有目标")
        direct = native_response(ctx, "GET", "/proof", port=port, auth=False)
        proxy = native_response(ctx, "GET", PROXY_PROOF)
        disposition = next((value for name, value in proxy.headers.items() if name.lower() == "content-disposition"), "")
        ctx.require(direct.content == proxy.content == content and disposition == 'attachment; filename="proof.bin"',
                    "通过正式私有代理下载同一真实子进程的原始附件字节")

        denied = json_response(ctx, "GET", PROXY_PROOF, status=401, headers=REMOTE, auth=False)
        ctx.require(denied.get("error") == "authentication_required", "外部匿名无法下载私有服务文件")
        denied = json_response(ctx, "PUT", ROUTE, route, headers={"Origin": FOREIGN_ORIGIN}, status=403)
        ctx.require(denied.get("error") == "origin_mismatch", "外来 Origin 不能修改路由")
        refused = json_response(ctx, "PUT", ROUTE, {**route, "access": "public"}, headers=same_origin, status=400)
        ctx.require(bool(refused.get("error")) and stored in json_response(ctx, "GET", "/api/service-routes")["routes"],
                    "未确认公开访问风险时拒绝公开化，已保存的私有路由仍可读")
        removed = json_response(ctx, "DELETE", ROUTE, headers=same_origin)
        missing = json_response(ctx, "GET", PROXY_PROOF, status=404)
        ctx.require(removed.get("ok") is True and missing.get("error") == "service_route_not_found",
                    "移除路由后，原代理地址立即返回路由不存在")
        stored = json_response(ctx, "PUT", ROUTE, route, headers=same_origin)

    ctx.restart()
    persisted = registry_entry(ctx, registered["id"])
    ctx.require(persisted.get("status") == "down" and "pid" in persisted and persisted["pid"] is None
                and stored in json_response(ctx, "GET", "/api/service-routes")["routes"],
                "停止后重启保持空 PID，原私有路由仍持久存在")
    with running_service(ctx, registry_path, script, marker, port) as second:
        ctx.require(second != first and native_response(ctx, "GET", PROXY_PROOF).content == content,
                    "重启后登记可启动新 PID，原私有 URL 下载相同字节")
    repeated = json_response(ctx, "POST", f"{registry_path}/stop", {}, status=409)
    ctx.require(repeated.get("error") == "no known pid — nothing to stop", "已停止服务无可停止的登记 PID")


def run(ctx):
    with ctx.case("artifact-transfer"):
        ctx.gateway(env={"MULTICC_ALLOW_REMOTE": "0"})
        check_upload(ctx)
        check_artifacts(ctx)

    with ctx.case("artifact-cli", covers=("artifact-transfer",)):
        ctx.gateway()
        check_artifact_cli(ctx)

    with ctx.case("artifact-cli-package", covers=("artifact-transfer",)):
        ctx.gateway()
        check_packaged_artifact_cli(ctx)

    with ctx.case("service-start-download-stop"):
        ctx.gateway()
        check_service(ctx)
