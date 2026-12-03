"""Exercise Electron and its candidate Rust backend from source or a package."""

import base64
import errno
from http.client import HTTPException
import json
import os
from pathlib import Path
import re
import shutil
import socket
import sys
from urllib.parse import urlsplit

from harness import file_tail, loopback_port, processes, sha256
from product_scenarios import service_roundtrip
from wire import call_cdp, cdp, native_header


GUI_ERROR = re.compile(
    r"error while loading shared libraries|Missing X server or \$DISPLAY|"
    r"No usable sandbox|Running as root without --no-sandbox|"
    r"Failed to connect to Wayland display|CGSConnectionByID|kCGErrorCannotComplete",
    re.IGNORECASE,
)


def desktop_package(ctx):
    executable = Path(ctx.config["desktop"])
    if not executable.is_file() or not os.access(executable, os.X_OK):
        ctx.event("desktop-prerequisite", evidence=True, desktop=str(executable), executable=False)
        ctx.block(f"候选桌面程序缺失或不可执行: {executable}")
    if sys.platform == "darwin":
        resources = executable.parent.parent / "Resources"
    else:
        resources = executable.parent / "resources"
    if not resources.is_dir():
        ctx.event("desktop-prerequisite", evidence=True, resources=str(resources), exists=False)
        ctx.block(f"候选桌面包缺少资源目录: {resources}")
    ctx.require(native_header(executable), f"候选桌面入口是原生可执行文件: {executable}")

    manifest = resources / "bundle-manifest.json"
    ctx.require(manifest.is_file(), f"桌面包缺少清单: {manifest}")
    package = json.loads(manifest.read_text(encoding="utf-8"))
    root = (resources / "app-server").resolve()
    target = f"{package['platform']}-{package['arch']}"
    bundled = (root / "native" / "prebuilt" / target / "multicc-gateway").resolve()
    ctx.require(bundled.is_relative_to(root) and bundled.is_file() and os.access(bundled, os.X_OK)
                and native_header(bundled), f"缺少包内 Rust 网关: {bundled}")
    candidate = Path(ctx.config["gateway"])
    candidate_hash, bundled_hash = sha256(candidate), sha256(bundled)
    ctx.event("desktop-gateway-input", desktop=str(executable), candidate=str(candidate),
              bundled=str(bundled), candidate_sha256=candidate_hash, bundled_sha256=bundled_hash)
    ctx.require(candidate_hash == ctx.config["gatewayHash"] == bundled_hash,
                "桌面包的网关与入口记录的 --gateway 候选 SHA-256 一致")
    return executable, root, bundled, package["version"]


def desktop_source(ctx, work):
    supplied = ctx.config.get("sourceElectron")
    if not supplied:
        ctx.event("desktop-prerequisite", evidence=True, desktop=None, source_electron=None)
        ctx.block("需要 --desktop 指定集成候选桌面包中的可执行文件")
    executable = Path(supplied)
    if not executable.is_file() or not os.access(executable, os.X_OK):
        ctx.block(f"源码验收需要桌面依赖中的 Electron 或 MULTICC_ACCEPTANCE_ELECTRON: {executable}")
    ctx.require(native_header(executable), f"源码模式使用原生 Electron 可执行文件: {executable}")
    gateway = Path(ctx.config["gateway"])
    digest = sha256(gateway)
    ctx.require(digest == ctx.config["gatewayHash"], "源码桌面使用入口记录的 --gateway 候选")
    ctx.event("desktop-gateway-input", evidence=True, desktop=str(executable),
              candidate=str(gateway), candidate_sha256=digest)

    checkout = ctx.here.parent.parent
    root = work / "app"
    desktop = root / "desktop"
    desktop.mkdir(parents=True)
    for name in ("main.js", "preload.js", "package.json"):
        shutil.copy2(checkout / "desktop" / name, desktop / name)
    for name in ("assets", "lib"):
        shutil.copytree(checkout / "desktop" / name, desktop / name)
    for name in ("public", "skills", "plugins"):
        shutil.copytree(checkout / name, root / name)
    shutil.copy2(checkout / "package.json", root / "package.json")
    version = json.loads((desktop / "package.json").read_text(encoding="utf-8"))["version"]
    return executable, root.resolve(), gateway, version


def desktop_environment(ctx, work, port):
    env = {key: os.environ[key] for key in ("DISPLAY", "XAUTHORITY") if key in os.environ}
    if "DISPLAY" in env and "XAUTHORITY" not in env:
        authority = Path.home() / ".Xauthority"
        if authority.is_file():
            env["XAUTHORITY"] = str(authority)
    env.update({
        "USERPROFILE": str(ctx.home), "CFFIXED_USER_HOME": str(ctx.home),
        "XDG_RUNTIME_DIR": str(work / "xdg-runtime"),
        "MULTICC_DESKTOP_PORT": str(port), "ASR_LOCAL": "off",
        "HTTP_PROXY": "http://127.0.0.1:1", "HTTPS_PROXY": "http://127.0.0.1:1",
        "ALL_PROXY": "http://127.0.0.1:1", "NO_PROXY": "127.0.0.1,localhost",
    })
    return env


def runtime_info(ctx, product, metadata, *, previous_pid=None):
    def read():
        if product.child.poll() is not None:
            raise AssertionError(f"{product.name} exited {product.child.returncode}: {file_tail(product.log)}")
        try:
            info = json.loads(metadata.read_text(encoding="utf-8"))
        except (FileNotFoundError, json.JSONDecodeError):
            return None
        return info if info.get("pid") and info["pid"] != previous_pid else None

    return ctx.wait(read, "桌面记录已就绪的 Rust 后端进程", timeout=130)


def check_backend(ctx, product, root, bundled, info, origin):
    pid = info["pid"]
    row = processes().get(pid)
    ctx.require(info["origin"] == origin, f"桌面运行信息报告预期的监听地址: {info}")
    ctx.require(row is not None and row["parent"] == product.child.pid,
                f"PID {pid} 是 Electron PID {product.child.pid} 的直接子进程")
    expected = [str(bundled), "serve", "--cwd", str(root), "--stdin-lifeline"]
    if sys.platform.startswith("linux"):
        actual = Path(f"/proc/{pid}/cmdline").read_bytes().rstrip(b"\0").split(b"\0")
        ctx.require([os.fsdecode(arg) for arg in actual] == expected, f"Rust 后端参数: {actual}")
        ctx.require(Path(f"/proc/{pid}/exe").resolve() == bundled, f"PID {pid} 执行包内 Rust 网关")
    else:
        ctx.require(row["args"] == " ".join(expected), f"Rust 后端命令: {row['args']}")
    product.validate()
    ctx.event("desktop-backend-process", evidence=True, electron_pid=product.child.pid,
              origin=origin, process=row)


def page_target(ctx, debugging, origin, *, air=False):
    try:
        response = ctx.http("GET", "/json/list", port=debugging, auth=False,
                            readiness=True, timeout=1)
        if response.status != 200:
            return None
        for page in response.json():
            url = page.get("url", "")
            if (page.get("type") == "page" and url.startswith(origin + "/")
                    and (not air or urlsplit(url).path in ("/air", "/air.html"))):
                return page
    except (OSError, HTTPException, ValueError):
        return None
    return None


def window_socket(ctx, page, debugging):
    target = urlsplit(page["webSocketDebuggerUrl"])
    ctx.require(target.port == debugging, f"DevTools 目标端口属于此桌面实例: {target.port}")
    return cdp(ctx, page["webSocketDebuggerUrl"])


def evaluate(ctx, page, debugging, expression):
    with window_socket(ctx, page, debugging) as channel:
        result = call_cdp(channel, 1, "Runtime.evaluate",
                          {"expression": expression, "returnByValue": True, "awaitPromise": True})
    ctx.require("exceptionDetails" not in result, f"窗口脚本执行结果: {result}")
    return result["result"].get("value")


def check_window(ctx, page, debugging, origin, version, screenshot):
    auth = evaluate(ctx, page, debugging, """(async () => {
      const denied = await fetch('/api/auth/exchange', {
        method: 'POST', headers: {'x-access-token': 'incorrect-desktop-token'}
      });
      const login = await fetch('/api/auth/exchange', {
        method: 'POST', headers: {'x-access-token': TOKEN_VALUE}
      });
      return {denied: denied.status, accepted: login.status};
    })()""".replace("TOKEN_VALUE", json.dumps(ctx.token)))
    ctx.event("desktop-auth-exchange", evidence=True, **auth)
    ctx.require(auth == {"denied": 403, "accepted": 204}, f"桌面认证响应: {auth}")

    with window_socket(ctx, page, debugging) as channel:
        navigation = call_cdp(channel, 1, "Page.navigate", {"url": origin + "/air.html"})
        ctx.require(not navigation.get("errorText"), f"Electron 导航到 Air: {navigation}")
    air = ctx.wait(lambda: page_target(ctx, debugging, origin, air=True), "已认证的 Air 窗口", timeout=10)
    ctx.require(air["id"] == page["id"], "Air 在原 Electron 窗口内加载")
    value = evaluate(ctx, air, debugging, """(async () => {
      if (document.readyState === 'loading') {
        await new Promise(resolve => document.addEventListener('DOMContentLoaded', resolve, {once: true}));
      }
      const status = await fetch('/api/update/status');
      const update = await status.json();
      return {origin: location.origin, visible: document.visibilityState === 'visible',
        width: innerWidth, height: innerHeight, title: document.title,
        air: Array.from(document.scripts).some(script => script.src.includes('/air-task-entry.js')),
        version: await window.multiccDesktop.version(), node: typeof require,
        status: status.status, kind: update.kind, running: update.running};
    })()""")
    ctx.event("desktop-window-and-status", evidence=True, target=air["id"], window=value)
    ctx.require(value["origin"] == origin and value["visible"] and min(value["width"], value["height"]) > 0
                and "MultiCC" in value["title"] and value["air"], f"可见 Air 窗口: {value}")
    ctx.require(value["version"] == version and value["node"] == "undefined", f"正式包 preload: {value}")
    ctx.require(value["status"] == 200 and value.get("kind") == "desktop"
                and isinstance(value.get("running"), bool), f"认证后的桌面更新状态: {value}")

    with window_socket(ctx, air, debugging) as channel:
        image = call_cdp(channel, 1, "Page.captureScreenshot", {"format": "png"})
    data = base64.b64decode(image["data"], validate=True)
    ctx.require(data.startswith(b"\x89PNG\r\n\x1a\n"), "DevTools 返回真实窗口的 PNG 截图")
    (ctx.root / screenshot).write_bytes(data)
    ctx.event("desktop-screenshot", evidence=True, target=air["id"], path=screenshot)
    return air


def exercise(ctx, product, root, bundled, data, port, debugging, version):
    origin = f"http://127.0.0.1:{port}"
    metadata = data / "desktop-runtime.json"
    initial = runtime_info(ctx, product, metadata)
    check_backend(ctx, product, root, bundled, initial, origin)
    page = ctx.wait(lambda: page_target(ctx, debugging, origin), "桌面 BrowserWindow", timeout=15)
    check_window(ctx, page, debugging, origin, version, "desktop-window.png")
    service_roundtrip(ctx, port)

    response = ctx.http("POST", "/api/restart", {"expectedPid": initial["pid"]},
                        port=port, headers={"Origin": origin})
    ctx.require(response.status == 202 and response.json().get("mode") == "desktop",
                f"桌面重启请求已接受: {response.status} {response.text}")

    replacement = runtime_info(ctx, product, metadata, previous_pid=initial["pid"])
    check_backend(ctx, product, root, bundled, replacement, origin)
    ctx.require(initial["pid"] not in processes(), f"原 Rust 网关 PID {initial['pid']} 已退出")
    restored = ctx.wait(lambda: page_target(ctx, debugging, origin), "重启后的桌面 BrowserWindow", timeout=15)
    ctx.require(restored["id"] == page["id"], "重启 Rust 后端后保留原 Electron 窗口")
    restored = check_window(ctx, restored, debugging, origin, version, "desktop-window-restarted.png")
    service_roundtrip(ctx, port, create=False)
    ctx.event("desktop-restarted", evidence=True, old_pid=initial["pid"], new_pid=replacement["pid"],
              electron_pid=product.child.pid)

    scheduled = evaluate(ctx, restored, debugging, "setTimeout(() => window.multiccDesktop.quit(), 100); true")
    ctx.require(scheduled is True, "通过正式 preload IPC 退出桌面")
    ctx.wait(lambda: product.child.poll() is not None, "Electron 正常退出", timeout=20)
    ctx.require(product.child.returncode == 0, f"桌面退出码: {product.child.returncode}")
    ctx.wait(lambda: replacement["pid"] not in processes(), "退出后清理 Rust 网关", timeout=5)
    ctx.require(not metadata.exists(), f"退出后移除运行信息: {metadata}")
    with socket.socket() as client:
        client.settimeout(2)
        connection = client.connect_ex(("127.0.0.1", port))
    ctx.require(connection == errno.ECONNREFUSED, f"退出后原监听端口拒绝连接: errno={connection}")
    product.stop()
    ctx.event("desktop-quit", evidence=True, exit_code=product.child.returncode, gateway_pid=replacement["pid"],
              gateway_exited=True, metadata_removed=True, port=port, connect_errno=connection)


def run(ctx) -> None:
    with ctx.case("desktop-visible-rust-backend"):
        if sys.platform not in ("darwin", "linux"):
            ctx.block(f"桌面用例需要 macOS 或 Linux 图形会话，当前平台为 {sys.platform}")
        if sys.platform == "linux" and not os.environ.get("DISPLAY"):
            ctx.block("Linux 桌面用例需要登录的 X11 会话或 Xvfb 提供 DISPLAY")
        work = ctx.work / "electron-26"
        profile = work / "profile"
        profile.mkdir(parents=True)
        (work / "xdg-runtime").mkdir(mode=0o700)
        port, debugging = loopback_port(), loopback_port()
        while port == debugging:
            debugging = loopback_port()
        log = ctx.root / "electron-desktop.log"
        env = desktop_environment(ctx, work, port)
        if ctx.config.get("desktop"):
            executable, root, bundled, version = desktop_package(ctx)
            data, app_args = profile, []
        else:
            executable, root, bundled, version = desktop_source(ctx, work)
            data, app_args = work / "data", [root / "desktop"]
            data.mkdir()
            env.update(MULTICC_DESKTOP_DATA=str(data), MULTICC_GATEWAY_BIN=str(bundled))
        (data / "multicc.env").write_text(f"ACCESS_TOKEN={ctx.token}\n", encoding="utf-8")
        argv = [
            executable, *app_args, f"--user-data-dir={profile}", "--remote-debugging-address=127.0.0.1",
            f"--remote-debugging-port={debugging}", "--disable-background-networking",
            "--disable-component-update", "--proxy-server=http://127.0.0.1:1",
        ]
        try:
            product = ctx.spawn("electron-desktop", argv, cwd=work, env=env)
            exercise(ctx, product, root, bundled, data, port, debugging, version)
        except (OSError, AssertionError) as error:
            raw = file_tail(log) if log.exists() else ""
            wrong_format = (errno.ENOEXEC, getattr(errno, "EBADARCH", -1))
            launch_error = isinstance(error, OSError) and error.errno in wrong_format
            if launch_error or ("backend ready at " not in raw and GUI_ERROR.search(raw)):
                ctx.event("desktop-prerequisite", evidence=True, reason=str(error), log=log.name, output=raw)
                ctx.block(f"桌面 GUI 依赖不可用: {error}，详见 {log}")
            raise
        finally:
            ctx.event("desktop-logs", electron=log.name,
                      backend=[str(path.relative_to(ctx.root)) for path in sorted((data / "logs").glob("*.log"))])
