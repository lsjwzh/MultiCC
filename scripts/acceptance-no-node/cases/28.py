"""Audit a complete no-Node gateway lifecycle and its captured HTTP evidence."""
import json
from pathlib import Path
import re
import shutil

from harness import BACKEND_SCRIPT, NODE_PROCESS, processes, sha256


def events(ctx):
    with ctx.lock:
        return [json.loads(line) for line in ctx.trace.read_text().splitlines()]


def run(ctx):
    endpoint = {"endpoint": "https://127.0.0.1:1/host-audit-" + ctx.root.name}
    binary = Path(ctx.config["gateway"]).resolve()
    route = "/api/push/subscribe"
    lookup = "/api/push/validate"

    with ctx.case("host-restart-audit"):
        ctx.gateway()
        first = ctx.current_gateway
        first_pid = first.child.pid
        ctx.require(ctx.http("POST", lookup, endpoint).json() == {"known": False}, "隔离状态起初没有审计订阅")
        ctx.require(ctx.http("POST", route, endpoint).json() == {"ok": True}, "第一代网关写入审计订阅")
        ctx.require(ctx.http("POST", lookup, endpoint).json() == {"known": True}, "第一代网关读回同一订阅")
        ctx.restart()
        second = ctx.current_gateway
        live = processes()
        ctx.require(second.child.pid != first_pid and first.child.poll() == 0
                    and first_pid not in live and second.child.pid in live, "旧进程正常退出且新 PID 已运行")
        ctx.require(ctx.http("POST", lookup, endpoint).json() == {"known": True}, "第二代网关读回同一订阅")
        ctx.require(ctx.http("DELETE", route, endpoint).json() == {"ok": True}
                    and ctx.http("POST", lookup, endpoint).json() == {"known": False}, "撤销后复查持久化记录")
        second.stop()
        for gateway in (first, second):
            gateway.validate()
            ctx.require(gateway.child.pid in gateway.observed, "进程采样包含实际网关 PID")
            ctx.require(any(str(binary) in row["args"] and "--no-node" in row["args"]
                            for row in events(ctx) if row["event"] == "product-process"
                            and row["name"] == gateway.name and row["pid"] == gateway.child.pid),
                        "系统进程采样记录了每一代网关 PID、候选二进制和无 Node 参数")

    with ctx.case("acceptance-evidence"):
        rows = events(ctx)
        starts = [r for r in rows if r["event"] == "command-start"]
        exits = [r for r in rows if r["event"] == "command-exit"]
        ctx.require(len(starts) == len(exits) == 2 and len({r["name"] for r in starts}) == 2,
                    "两代真实产品进程都有独立启动和退出证据")
        ctx.require(sha256(binary) == ctx.config["gatewayHash"], "当前候选网关 SHA-256 与验收输入一致")
        for start in starts:
            argv = start["command"]
            pos = argv.index(str(binary))
            ctx.require(argv[pos:] == [str(binary), "serve", "--cwd", str(ctx.runtime),
                                      "--no-node", "--ephemeral-loopback", "--stdin-lifeline"],
                        "记录包含完整候选命令与隔离运行目录")
            env = start["environment"]
            ctx.require(env["HOME"] == str(ctx.home) and env["PATH"] == str(ctx.bin)
                        and env["MULTICC_DATA_DIR"] == str(ctx.state), "两代网关均使用相同隔离状态和命令路径")
            ctx.require(all(shutil.which(tool, path=env["PATH"]) is None for tool in
                            ("node", "nodejs", "npm", "npx", "node.exe")), "实际 PATH 无 Node 工具")
            samples = [r for r in rows if r["event"] == "product-process" and r["name"] == start["name"]]
            ctx.require(samples and all(not NODE_PROCESS.search(r["args"]) and not BACKEND_SCRIPT.search(r["args"])
                                        and not re.search(r"(?<!\S)--node(?:[=\s]|$)", r["args"])
                                        for r in samples), "系统采样中的网关及子进程均通过依赖审计")
            end = next(r for r in exits if r["name"] == start["name"])
            log = ctx.root / start["log"]
            ctx.require(end["log"] == start["log"] and end["exitCode"] == 0 and not end["remaining"]
                        and b"[multicc-gateway] listening on 127.0.0.1:" in log.read_bytes(),
                        "采样命令关联真实监听日志、正常退出与空残留集")
            ctx.event("verified-command-log", evidence=True, name=start["name"], sha256=sha256(log),
                      candidateSha256=sha256(binary), observedProcesses=len(samples))
        requests = [r for r in rows if r["event"] == "http-request" and r["path"] in {lookup, route}]
        replies = {r["body"]: r for r in rows if r["event"] == "http-response"}
        expected = [("POST", lookup, {"known": False}), ("POST", route, {"ok": True}),
                    ("POST", lookup, {"known": True}), ("POST", lookup, {"known": True}),
                    ("DELETE", route, {"ok": True}), ("POST", lookup, {"known": False})]
        ctx.require(len(requests) == len(expected), "持久化操作顺序完整")
        for req, (method, target, value) in zip(requests, expected):
            request_file = ctx.root / req["body"]
            response_file = request_file.with_suffix(".response")
            reply = replies[str(response_file.relative_to(ctx.root))]
            ctx.require(req["method"] == method and req["path"] == target
                        and json.loads(request_file.read_bytes()) == endpoint, "原始请求对应同一隔离记录")
            ctx.require(req["sequence"] < reply["sequence"] and reply["status"] == 200
                        and response_file.stat().st_size == reply["bytes"]
                        and json.loads(response_file.read_bytes()) == value, "归档响应与操作及字节计数一致")
            ctx.event("verified-http-evidence", evidence=True, request=req["body"], response=reply["body"],
                      requestSha256=sha256(request_file), responseSha256=sha256(response_file))
