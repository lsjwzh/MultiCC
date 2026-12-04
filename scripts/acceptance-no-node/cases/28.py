from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import shutil
import signal
from threading import Barrier

from harness import file_tail, loopback_port, processes, sha256
from product_scenarios import service_roundtrip, wait_health
from scope import HOST_TOOLS
from wire import json_response, native_header


RESTART = "/api/restart"


def _identity(ctx, port):
    reply = ctx.http("GET", "/readyz", port=port, auth=False, readiness=True, timeout=1)
    if reply.status != 200 or reply.json().get("status") != "ready":
        return None
    headers = {key.lower(): value for key, value in reply.headers.items()}
    pid = headers.get("x-multicc-gateway-pid", "")
    if not pid.isdecimal():
        return None
    return int(pid), headers.get("x-multicc-restart-generation") or reply.json().get("restartId")


def _owned_processes(path, *, arguments=False):
    plain, quoted = str(path), f'"{path}"'
    return [
        row for row in processes().values()
        if row["args"] in (plain, quoted)
        or (arguments and row["args"].startswith((plain + " serve ", quoted + " serve ")))
    ]


def _stop_successor(ctx, gateway, supervisor, original_pid):
    for path, arguments in ((supervisor, False), (gateway, True)):
        def owned():
            return [row for row in _owned_processes(path, arguments=arguments) if row["pid"] != original_pid]

        for row in owned():
            if processes().get(row["pid"]) == row:
                try:
                    os.kill(row["pid"], signal.SIGTERM)
                except ProcessLookupError:
                    pass
        ctx.wait(lambda: not owned(), f"隔离进程 {path.name} 已退出", timeout=10)


def _restart_supervisor_case(ctx):
    if os.name != "posix":
        ctx.block("重启监督器的隔离文件锁与进程组验收需要 Unix")
    import fcntl

    if ctx.current_gateway is not None:
        ctx.current_gateway.stop()
        ctx.current_gateway = None
        ctx.port = None
    source = Path(ctx.config["gateway"])
    companion = source.with_name("restart-supervisor")
    staged = ctx.root / "28-restart"
    staged.mkdir()
    gateway = staged / "multicc-gateway"
    supervisor = staged / "restart-supervisor"
    shutil.copy2(source, gateway)
    ctx.require(sha256(gateway) == ctx.config["gatewayHash"], "重启验收运行同一候选网关字节")
    port = loopback_port()
    product = ctx.spawn("28-restart-gateway", [gateway, "serve", "--cwd", ctx.runtime, "--no-node",
                                              "--stdin-lifeline"], cwd=ctx.runtime, env={"PORT": str(port)})

    try:
        wait_health(ctx, product, port)
        original = _identity(ctx, port)
        ctx.require(original is not None and original[0] == product.child.pid and original[1] is None,
                    "原网关 /readyz 返回受管 PID，且未发布重启代次")
        request = {"port": port, "expectedPid": original[0]}
        marker = ctx.state / ".restart-generation"

        def rejected(data, expected_status, code):
            reply = ctx.http("POST", RESTART, data, port=port, allow_503=True, timeout=15)
            ctx.require(reply.status == expected_status and reply.json().get("code") == code
                        and _identity(ctx, port) == original and not marker.exists(),
                        f"拒绝 {code} 后旧网关保持 ready，且没有发布重启代次")

        rejected({**request, "expectedPid": original[0] + 1}, 409, "RESTART_IDENTITY_CHANGED")
        rejected({**request, "port": 0}, 400, "RESTART_PORT_INVALID")
        rejected({**request, "port": loopback_port()}, 503, "RESTART_PORT_UNSUPPORTED")
        rejected(request, 503, "RESTART_SCHEDULE_FAILED")
        if not companion.is_file():
            ctx.block("需要同构建的相邻 Rust restart-supervisor 可执行文件以重试")
        ctx.require(native_header(companion) and os.access(companion, os.X_OK),
                    "候选网关的同行监督器是原生可执行文件")
        shutil.copy2(companion, supervisor)
        with (ctx.state / ".restart-supervisor.lock").open("ab") as lock:
            fcntl.flock(lock.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
            rejected(request, 503, "RESTART_SCHEDULE_FAILED")

        barrier = Barrier(2)

        def submit():
            barrier.wait(timeout=5)
            return ctx.http("POST", RESTART, request, port=port, allow_503=True, timeout=15)

        with ThreadPoolExecutor(max_workers=2) as pool:
            requests = [pool.submit(submit) for _ in range(2)]
            replies = [pending.result(timeout=18) for pending in requests]
        accepted = [reply.json() for reply in replies if reply.status == 202]
        ctx.require(len(accepted) == 1 and all(reply.status in (202, 409) for reply in replies),
                    "解锁后的两个并发重启中，恰有一次受理")
        generation, supervisor_pid = accepted[0].get("restartId"), accepted[0].get("supervisorPid")
        ctx.require(isinstance(generation, str) and bool(generation)
                    and type(supervisor_pid) is int and supervisor_pid > 1,
                    "重启回执返回新代次和监督器 PID")
        ctx.require(product.child.wait(timeout=10) == 0, "已回收正常退出的旧网关 PID")

        def ready_successor():
            try:
                identity = _identity(ctx, port)
            except (OSError, ValueError):
                return None
            return identity if identity and identity[0] != original[0] and identity[1] == generation else None

        successor, _ = ctx.wait(ready_successor, "同端口的新 Rust 网关返回原重启代次", timeout=30)
        ctx.require(any(row["pid"] == successor and row["group"] == supervisor_pid
                        and "--no-node" in row["args"].split() for row in _owned_processes(gateway, arguments=True)),
                    "新 PID 属于本次临时监督器进程组并沿用无 Node 模式")
        service_roundtrip(ctx, port, create=False)
        ctx.wait(lambda: not _owned_processes(supervisor), "临时 Rust 重启监督器已退出", timeout=10)
        ctx.event("restart-supervisor-handoff", evidence=True, oldPid=original[0], newPid=successor,
                  supervisorPid=supervisor_pid, restartId=generation, port=port)
    finally:
        try:
            _stop_successor(ctx, gateway, supervisor, product.child.pid)
        finally:
            product.stop()


def run(ctx):
    with ctx.case("host-restart-audit"):
        binary = Path(ctx.config["gateway"])
        ctx.require(native_header(binary), "candidate gateway is a native executable")
        tools = {path.name for path in ctx.bin.iterdir()}
        ctx.require(tools <= set(HOST_TOOLS) and "sh" in tools
                    and not any(shutil.which(name, path=str(ctx.bin)) for name in ("node", "nodejs", "npm", "npx")),
                    "the audited service PATH contains only inventoried OS tools")
        ctx.gateway()
        first = ctx.current_gateway
        service_roundtrip(ctx, ctx.port)
        ctx.restart()
        ctx.require(first.child.poll() == 0 and first.child.pid != ctx.current_gateway.child.pid,
                    "normal shutdown and restart produced a different Rust process")
        service_roundtrip(ctx, ctx.port, create=False)
        ctx.current_gateway.validate()
        log = file_tail(ctx.current_gateway.log)
        ctx.require("node runtime disabled" in log and "/__gateway_test/" not in log,
                    "ordinary gateway startup and a real persistent management operation were used")

    with ctx.case("acceptance-evidence"):
        address = "/api/service-routes"
        denied = json_response(ctx, "GET", address, headers={"Host": "remote.example.invalid"},
                               auth=False, status=401)
        ctx.require(denied.get("error") == "authentication_required", "actual inaccessible operation was denied")
        rows = [json.loads(line) for line in ctx.trace.read_text(encoding="utf-8").splitlines()]
        starts = [row for row in rows if row["event"] == "command-start"]
        exits = [row for row in rows if row["event"] == "command-exit"]
        ctx.require(len(starts) == 2 and all(row["cwd"] == str(ctx.runtime) and row["command"]
                                             for row in starts)
                    and any(row["exitCode"] == 0 and (ctx.root / row["log"]).stat().st_size
                            for row in exits), "real commands, cwd, exit status and nonempty output were retained")
        refusals = [row for row in rows if row["event"] == "http-response" and row["status"] == 401]
        ctx.require(any((ctx.root / row["body"]).stat().st_size > 0 for row in refusals),
                    "the failure response is also retained without overwriting successful evidence")

    with ctx.case("host-restart-supervisor", covers=("host-restart-audit",)):
        _restart_supervisor_case(ctx)
