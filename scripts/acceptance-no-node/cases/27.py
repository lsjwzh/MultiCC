import json
import os
from pathlib import Path
import shutil
import signal
import socket
import sys
from shlex import quote
from tempfile import mkdtemp

from harness import atomic_json, file_tail, loopback_port, processes, sha256
from inventory import inventory, verify_archive
from product_scenarios import service_roundtrip, wait_health
from wire import json_response, native_header


def _resources(folder):
    return folder / ("MultiCC.app/Contents/Resources" if sys.platform == "darwin" else "Resources")


def _release_manifest(ctx, folder):
    if sys.platform not in ("darwin", "linux"):
        ctx.block("当前进程和隔离审计支持 macOS/Linux；Windows multicc.cmd 未覆盖")
    manifest = json.loads((_resources(folder) / "bundle-manifest.json").read_text(encoding="utf-8"))
    ctx.require(manifest.get("name") == "multicc-standalone" and manifest.get("platform") == sys.platform
                and manifest.get("arch") in ("x64", "arm64") and bool(manifest.get("version")),
                "发行包清单提供发行名称、版本和目标平台架构")
    ctx.require(manifest.get("backend") == "rust" and manifest.get("nodeRuntime") == "none"
                and manifest.get("productionDependencies") is False,
                "发行包清单声明 Rust 后端且无随包 Node 运行时和生产依赖")
    return manifest


def _check_archive(ctx, archive, source, rows, manifest):
    expected = "multicc-standalone-{version}-{platform}-{arch}.tar.gz".format(**manifest)
    ctx.require(archive.name == expected, "归档文件名与包内版本、平台和架构一致")
    checksum = archive.with_name(f"{archive.name}.sha256")
    if not checksum.is_file():
        ctx.block(f"需要归档同目录的发行校验文件 {checksum.name}")
    digest = sha256(archive)
    ctx.require(checksum.read_text(encoding="ascii").strip().split(maxsplit=1) == [digest, expected],
                "发行校验文件声明当前归档的文件名和实际 SHA-256")
    verify_archive(archive, source, rows)
    ctx.event("archive-match", evidence=True, archive=str(archive), checksum=str(checksum), sha256=digest)
    ctx.require(True, "发行归档逐文件内容与实际解压目录一致")


def _layout(ctx, folder, manifest):
    entry = folder / "multicc"
    ctx.require(entry.is_file() and os.access(entry, os.X_OK), "解压目录提供可执行的 multicc 入口")
    with entry.open("rb") as stream:
        first_line = stream.readline(128).rstrip(b"\r\n")
    ctx.require(first_line == b"#!/bin/sh", "解压目录的根 multicc 是 POSIX sh 包装器")
    resources = _resources(folder)
    arch = manifest["arch"]
    launcher = resources / "multicc-standalone"
    gateway = resources / "app-server" / "native" / "prebuilt" / f"{sys.platform}-{arch}" / "multicc-gateway"
    for binary in (launcher, gateway):
        ctx.require(binary.is_file() and native_header(binary) and os.access(binary, os.X_OK),
                    f"{binary.relative_to(folder)} 是发行包中的原生可执行文件")
    ctx.require(sha256(gateway) == ctx.config["gatewayHash"], "包内网关与正式候选网关的哈希一致")
    ctx.event("standalone-platform", platform=sys.platform, arch=arch, windowsEntry="multicc.cmd",
              windowsAudited=False)
    return entry, launcher, gateway


def _start(ctx, entry, name, data, port, *, foreground=True):
    flags = ["--foreground"] if foreground else []
    return ctx.spawn(name, [entry, "start", *flags, "--no-open", "--port", str(port), "--data", data],
                     cwd=entry.parent)


def _status(ctx, entry, name, data):
    command = ["/bin/sh", "-c", 'PATH=$1; export PATH; shift; exec "$@"', "multicc-status",
               ctx.root / "standalone-empty-path", entry, "status", "--json", "--data", data]
    status = json.loads(ctx.command(f"{name}-status", command, cwd=entry.parent))
    ctx.event("standalone-status", evidence=True, name=name, status=status)
    return status


def _stop(ctx, entry, name, data):
    ctx.command(f"{name}-stop", [entry, "stop", "--data", data], cwd=entry.parent, timeout=25)


def _exit_code(ctx, product):
    ctx.wait(lambda: product.child.poll() is not None, f"{product.name} 自行退出", timeout=40)
    code = product.child.returncode
    ctx.event("standalone-command-exit", evidence=True, name=product.name, exitCode=code)
    return code


def _path_forms(path):
    return {str(path), f'"{path}"', quote(str(path))}


def _audit_running(ctx, product, layout, data, port, *, foreground=True):
    entry, launcher, gateway = layout
    status = _status(ctx, entry, product.name, data)
    owner_pid, backend_pid = status.get("launcherPid"), status.get("pid")
    ctx.require(status.get("running") is True and status.get("url") == f"http://127.0.0.1:{port}"
                and status.get("bundleRoot") == str(entry.parent)
                and status.get("dataDir") == str(data) and type(owner_pid) is int and owner_pid > 1
                and type(backend_pid) is int and backend_pid > 1 and owner_pid != backend_pid,
                "status 返回本次启动的主管、网关、回环地址和隔离数据目录")
    ctx.require((owner_pid == product.child.pid) is foreground,
                "status 标明前台命令进程或后台独立主管")
    table = processes()
    owner, backend = table.get(owner_pid), table.get(backend_pid)
    mode = "start" if foreground else "__supervise"
    ctx.require(owner is not None and any(owner["args"].startswith(f"{path} {mode} ")
                                          for path in _path_forms(launcher)),
                "主管是发行包自己的原生启动器")
    server = launcher.parent / "app-server"
    commands = {f"{path} serve --cwd {cwd} --no-node --stdin-lifeline"
                for path in _path_forms(gateway) for cwd in _path_forms(server)}
    ctx.require(backend is not None and backend["parent"] == owner_pid and backend["args"] in commands,
                "主管直接启动包内网关，并传递正确的 app-server、--no-node、--stdin-lifeline 参数")
    for row in (owner, backend):
        # The monitor can miss a short-lived start command before its supervisor detaches.
        product.known.add(row["pid"])
        product.observed[row["pid"]] = row
    product.validate()
    response = ctx.http("GET", "/readyz", port=port, auth=False)
    headers = {key.lower(): value for key, value in response.headers.items()}
    ctx.require(response.status == 200 and response.json().get("status") == "ready"
                and headers.get("x-multicc-gateway-pid") == str(backend_pid),
                "实际就绪端口由进程表中同一个包内网关响应")
    ctx.event("packaged-rust-backend", evidence=True, name=product.name, supervisor=owner, process=backend,
              executable=str(gateway), sha256=ctx.config["gatewayHash"])
    return owner, backend


def _processes_exited(rows):
    live = processes()
    return all(live.get(row["pid"], {}).get("args") != row["args"] for row in rows)


def _finish_nonzero(ctx, product):
    descendants = [row for pid, row in product.observed.copy().items() if pid != product.child.pid]
    ctx.wait(lambda: _processes_exited(descendants), f"{product.name} 无存活的子进程", timeout=20)
    product.stop(require_clean=False)


def _assert_stopped(ctx, entry, name, data, rows=()):
    if rows:
        ctx.wait(lambda: _processes_exited(rows), f"{name} 的主管与网关均退出", timeout=20)
    status = _status(ctx, entry, f"{name}-stopped", data)
    ctx.require(status.get("running") is False and status["pid"] is None and status["launcherPid"] is None,
                "停止后无原生主管和网关占用该发行包状态")


def _skill_contents(folder):
    rows, _ = inventory(folder)
    return {name: {key: value for key, value in record.items() if key != "mode"}
            for name, record in rows.items()}


def _seed_skill_install(ctx, launcher):
    root = launcher.parent / "app-server" / "skills"
    ctx.require(root.is_dir(), "归档 app-server 包含内置技能目录")
    candidates = []
    for source in sorted(root.iterdir()):
        marker = source / ".skill-version"
        if (source.name.startswith(".") or source.is_symlink()
                or not marker.is_file() or not (source / "SKILL.md").is_file()):
            continue
        raw = marker.read_bytes().strip()
        version = int(raw) if raw.isdigit() else 0
        if 0 < version < 2**64 and not any(path.is_symlink() for path in source.rglob("*")):
            candidates.append((source, version))
            if len(candidates) == 2:
                break
    ctx.require(bool(candidates), "归档至少有一项带整数版本且可建立旧版本副本的内置技能")
    ctx.require((root / "multicc-browser" / "bin" / "mbrowser").is_file(), "归档内置 skills/multicc-browser/bin/mbrowser")
    source, version = candidates[0]
    shared = ctx.home / ".agents" / "skills"
    shared.mkdir(parents=True, exist_ok=True)
    installed = shared / source.name
    installed.mkdir()
    (installed / ".skill-version").write_text(f"{version - 1}\n", encoding="ascii")
    (installed / "SKILL.md").write_text(f"---\nname: {source.name}\n---\n27 old bundled copy\n", encoding="utf-8")
    (installed / "old-only.txt").write_bytes(b"27 stale bundled file\n")

    # A name also shipped in the archive exercises the unversioned collision boundary.
    if len(candidates) == 2:
        local = shared / candidates[1][0].name
        local.mkdir()
    else:
        local = Path(mkdtemp(prefix="acceptance-27-user-", dir=shared))
    user_versioned = shared / "acceptance-27-user-versioned"
    user_versioned.mkdir()
    (user_versioned / ".skill-version").write_bytes(b"1\n")
    for folder in (local, user_versioned):
        (folder / "SKILL.md").write_text(f"---\nname: {folder.name}\n---\n27 user skill\n", encoding="utf-8")
        (folder / "user-notes.txt").write_text(f"27 user files in {folder.name}\n", encoding="utf-8")
    return installed, version, _skill_contents(source), {folder: _skill_contents(folder) for folder in (local, user_versioned)}


def _audit_skill_install(ctx, fixture, attempt, previous):
    installed, version, expected, preserved = fixture
    ctx.require(installed.is_dir() and not installed.is_symlink() and _skill_contents(installed) == expected,
                "网关就绪后，旧副本完整替换为包内技能版本与文件内容")
    for folder, original in preserved.items():
        ctx.require(folder.is_dir() and not folder.is_symlink() and _skill_contents(folder) == original,
                    f"用户自建技能 {folder.name} 的内容保持完整")
    fingerprints = []
    for path in (installed, installed / "SKILL.md", installed / ".skill-version"):
        stamp = path.stat()
        fingerprints.append((stamp.st_dev, stamp.st_ino, stamp.st_mtime_ns, stamp.st_ctime_ns))
    if previous is not None:
        ctx.require(fingerprints == previous, "同版重启跳过重复安装，现有技能目录与版本、内容文件均未重写")
    ctx.event("standalone-bundled-skill", evidence=True, attempt=attempt, name=installed.name, version=version,
              destination=str(installed), files=len(expected), preserved=[folder.name for folder in preserved])
    return fingerprints


def _foreground_restart(ctx, layout):
    entry, launcher, _ = layout
    port = loopback_port()
    previous_pid = None
    skills = _seed_skill_install(ctx, launcher)
    prior_install = None
    store = ctx.state / "data" / "service-routes.json"
    for attempt in (1, 2):
        name = f"standalone-{attempt}"
        product = _start(ctx, entry, name, ctx.state, port)
        try:
            wait_health(ctx, product, port)
            owner, backend = _audit_running(ctx, product, layout, ctx.state, port)
            ctx.require(backend["pid"] != previous_pid, "使用相同状态重启时网关 PID 更新")
            previous_pid = backend["pid"]
            prior_install = _audit_skill_install(ctx, skills, attempt, prior_install)
            service_roundtrip(ctx, port, create=attempt == 1)
            ctx.require(store.is_file(), "实际业务数据写入 --data 指定目录的 data 子目录")
            rows = json.loads(store.read_text(encoding="utf-8"))
            ctx.require(any(row.get("name") == "acceptance" and row.get("target") == "http://127.0.0.1:65534"
                            for row in rows), "持久状态文件含本次服务路由")
            if attempt == 2:
                deleted = json_response(ctx, "DELETE", "/api/service-routes/acceptance", port=port,
                                        headers={"Origin": f"http://127.0.0.1:{port}"})
                ctx.require(deleted.get("ok") is True, "重启后可删除从持久状态读回的路由")
        finally:
            _stop(ctx, entry, name, ctx.state)
        ctx.require(_exit_code(ctx, product) == 0, "stop 后前台启动命令正常退出 0")
        _assert_stopped(ctx, entry, name, ctx.state, (owner, backend))
        product.stop()


def _background_stop(ctx, layout):
    entry = layout[0]
    data = ctx.state / "background"
    port = loopback_port()
    product = _start(ctx, entry, "standalone-background", data, port, foreground=False)
    try:
        ctx.require(_exit_code(ctx, product) == 0, "后台 start 返回 0，主管和网关保持在线")
        rows = _audit_running(ctx, product, layout, data, port, foreground=False)
    finally:
        _stop(ctx, entry, product.name, data)
    _assert_stopped(ctx, entry, product.name, data, rows)
    product.stop()


def _supervisor_lifeline(ctx, layout):
    entry = layout[0]
    data = ctx.state / "lifeline"
    port = loopback_port()
    product = _start(ctx, entry, "standalone-lifeline", data, port)
    wait_health(ctx, product, port)
    owner, backend = _audit_running(ctx, product, layout, data, port)
    log = data / "logs" / "server.log"
    offset = log.stat().st_size

    product.child.kill()
    ctx.event("standalone-supervisor-kill", evidence=True, supervisorPid=owner["pid"],
              gatewayPid=backend["pid"], signal="SIGKILL")
    ctx.require(_exit_code(ctx, product) == -signal.SIGKILL, "仅主管 PID 收到强制结束信号")
    ctx.wait(lambda: _processes_exited((backend,)), "主管被结束后网关自行退出", timeout=20)
    with log.open("rb") as stream:
        stream.seek(offset)
        eof = next((line.decode("utf-8", errors="replace").strip()
                    for line in stream if b"stdin closed by our parent" in line), None)
    ctx.event("standalone-gateway-stdin-eof", evidence=True, gatewayPid=backend["pid"],
              log=str(log.relative_to(ctx.root)), fromByte=offset, line=eof)
    ctx.require(eof, "网关记录主管关闭 stdin 并自行退出")
    _assert_stopped(ctx, entry, product.name, data)
    _finish_nonzero(ctx, product)


def _port_conflict(ctx, layout):
    entry = layout[0]
    data = ctx.state / "port-conflict"
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as listener:
        listener.bind(("127.0.0.1", 0))
        listener.listen()
        port = listener.getsockname()[1]
        product = _start(ctx, entry, "standalone-port-conflict", data, port)
        ctx.require(_exit_code(ctx, product) > 0, "显式指定仍被监听的端口时启动返回非零")
        ctx.require(f"no available MultiCC port in {port}–{port}" in file_tail(product.log),
                    "显式端口冲突只尝试所请求的单一端口")
        _assert_stopped(ctx, entry, product.name, data)
        _finish_nonzero(ctx, product)


def run(ctx):
    layout = None
    with ctx.case("distribution-inventory"):
        supplied = ctx.config.get("package")
        if not supplied or not Path(supplied).is_dir():
            ctx.block("需要 --package 指定解压后的独立发行包目录")
        source = Path(supplied)
        rows, forbidden = inventory(source)
        atomic_json(ctx.root / "distribution-inventory.json", rows)
        ctx.event("distribution-inventory", evidence=True, source=supplied, path="distribution-inventory.json",
                  violations=forbidden)
        ctx.require(bool(rows) and not forbidden, f"完整包清单无 Node 后端文件：{forbidden}")
        manifest = _release_manifest(ctx, source)
        if ctx.config.get("archive"):
            archive = Path(ctx.config["archive"])
            if not archive.is_file():
                ctx.block(f"release archive missing: {archive}")
            _check_archive(ctx, archive, source, rows, manifest)
        else:
            ctx.block("需要 --archive 核对归档内容与实际启动的解压目录一致")
        folder = ctx.root / "distribution"
        shutil.copytree(source, folder, symlinks=True)
        (ctx.root / "standalone-empty-path").mkdir()
        layout = _layout(ctx, folder, manifest)

    for name, run_case in (
        ("distribution-launch-restart", _foreground_restart),
        ("distribution-background-stop", _background_stop),
        ("distribution-supervisor-stdin-eof", _supervisor_lifeline),
        ("distribution-explicit-port-conflict", _port_conflict),
    ):
        with ctx.case(name):
            if layout is None:
                ctx.block("发行包启动需要通过同一份归档和原生布局检查")
            run_case(ctx, layout)
