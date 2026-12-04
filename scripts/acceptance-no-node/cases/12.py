from concurrent.futures import ThreadPoolExecutor
import json
import threading
from urllib.parse import quote, urlsplit

from chat_scenarios import prepare, turn
from harness import processes
from wire import WebSocket, chat, json_response, mock_json, write_json


def run(ctx):
    ctx.env["TZ"] = "UTC"
    with ctx.case("cron-fire-cancel"):
        write_json(ctx.state / "directories.json", [{"id": "fixture-dir", "name": "fixture", "path": str(ctx.work)}])
        ctx.gateway()
        data = {"kind": "script", "name": "cron-fixture", "dirId": "fixture-dir", "cron": "* * * * *",
                "enabled": False,
                "command": "printf cron-fixture > marker.txt; printf '%s' \"$TZ\" > cron-tz.txt; printf cron-output"}
        json_response(ctx, "POST", "/api/cron", {**data, "cron": "invalid"}, status=400)
        cron = json_response(ctx, "POST", "/api/cron", data)
        ident = cron["id"]
        ctx.require(cron["kind"] == "script" and cron["enabled"] is False, "disabled cron script persisted")
        manual = json_response(ctx, "POST", f"/api/cron/{ident}/run", {})
        ctx.require(manual["ok"] and manual["exitCode"] == 0
                    and (ctx.work / "marker.txt").read_text() == "cron-fixture",
                    "native cron's supervised script ran in the intended workspace")
        ctx.require((ctx.work / "cron-tz.txt").read_text() == ctx.env["TZ"],
                    "脚本观察到隔离网关的 TZ，分钟触发由生产运行记录证实")
        ctx.restart()
        path = f"/api/cron/{ident}/runs"
        before = json_response(ctx, "GET", path)
        ctx.require(any(row["reason"] == "manual" and "cron-output" in row["output"] for row in before["runs"]),
                    "manual run and actual stdout survived restart")
        json_response(ctx, "PATCH", f"/api/cron/{ident}", {"enabled": True})
        ctx.wait(lambda: any(row.get("reason") == "schedule" and row.get("exitCode") == 0
                            for row in json_response(ctx, "GET", path)["runs"]),
                 "scheduler executes the generated minute entry", timeout=90, interval=1)
        json_response(ctx, "DELETE", f"/api/cron/{ident}")
        listing = json_response(ctx, "GET", "/api/cron")
        rows = listing if isinstance(listing, list) else listing["tasks"]
        ctx.require(not any(row.get("id") == ident for row in rows),
                    "deleted schedule no longer appears in the cron registry")

    with ctx.case("cron-cancel-running-script", covers=("cron-fire-cancel",)):
        check_cron_cancel(ctx)

    with ctx.case("aux-consume"):
        requests = []
        received_cancel = threading.Event()
        release = threading.Event()
        late_reply = threading.Event()

        def provider(request):
            payload = json.loads(request.rfile.read(int(request.headers["Content-Length"])))
            requests.append((request.path, payload))
            ctx.event("fixture-model-request", path=request.path, body=payload)
            if payload["messages"][0]["content"] == "cancel-fixture-12":
                received_cancel.set()
                release.wait()
                try:
                    mock_json(request, {"content": [{"type": "text", "text": "late success for cancelled job"}]})
                except ConnectionError:
                    # The product may already have closed the cancelled upstream connection.
                    pass
                finally:
                    late_reply.set()
                return
            mock_json(request, {"content": [{"type": "text", "text": "aux fixture response"}]})

        with ctx.fixture(provider) as origin:
            seed_aux(ctx, origin)
            ctx.restart()
            configure_aux(ctx)
            request = {"id": "aux-fixture-12", "prompt": "prompt-fixture-12"}
            done = json_response(ctx, "POST", "/api/aux/enqueue", request, timeout=15)
            ctx.require(done["ok"] and done["result"] == "aux fixture response"
                        and any(path.startswith("/v1/messages") and "prompt-fixture-12" in str(body)
                                for path, body in requests),
                        "native worker sent the prompt to the loopback provider and returned its text")
            history = json_response(ctx, "GET", "/api/aux/history")
            ctx.require("aux fixture response" in str(history) and done["taskId"] in str(history),
                        "result is represented in the task history")
            ctx.restart()
            count = len(requests)
            replay = json_response(ctx, "POST", "/api/aux/enqueue", request, timeout=12)
            ctx.require(replay["result"] == done["result"] and replay["taskId"] == done["taskId"]
                        and len(requests) == count, "a duplicate request recovers the persisted result")
            json_response(ctx, "POST", "/api/aux/enqueue", {**request, "prompt": "different"}, status=409)
            check_aux_cancel(ctx, requests, received_cancel, release, late_reply)

    with ctx.case("cron-prompt-bound-turn", covers=("cron-fire-cancel",)):
        run_prompt_rule(ctx)

    with ctx.case("unattended-verdict-restart", covers=("aux-consume",)):
        run_unattended(ctx)


def check_cron_cancel(ctx):
    ctx.gateway()
    rule = json_response(ctx, "POST", "/api/cron", {
        "kind": "script", "name": "cron-cancel-fixture", "dirId": "fixture-dir", "cron": "* * * * *",
        "enabled": False, "command": "printf '%s' \"$$\" > cancel.pid; sleep 50; printf leaked > leaked.txt",
    })
    ctx.require(rule.get("kind") == "script" and rule.get("enabled") is False, "取消场景创建禁用的脚本规则")
    path = f"/api/cron/{quote(rule['id'], safe='')}"
    denied = json_response(ctx, "POST", f"{path}/rebind", {}, status=409)
    ctx.require(bool(denied.get("error")), "脚本规则拒绝重绑固定任务")

    pid_file = ctx.work / "cancel.pid"

    def script_processes():
        if not pid_file.is_file():
            return None
        pid = pid_file.read_text(encoding="ascii").strip()
        if not pid.isdecimal():
            return None
        table = processes()
        shell = table.get(int(pid))
        if not shell or "cancel.pid" not in shell["args"] or "leaked.txt" not in shell["args"]:
            return None
        group = table.get(shell["group"])
        sleeper = next((row for row in table.values() if row["parent"] == shell["pid"]
                        and row["group"] == shell["group"] and row["args"].endswith("sleep 50")), None)
        if group and group["parent"] == ctx.current_gateway.child.pid and sleeper:
            return shell, sleeper
        return None

    with ThreadPoolExecutor(max_workers=1) as executor:
        request = executor.submit(ctx.http, "POST", f"{path}/run", {}, timeout=20)
        children = ctx.wait(script_processes, "手动脚本及其 sleep 子进程实际开始", timeout=5)
        ctx.require(not request.done(), "脚本仍在运行，手动请求尚未结束")
        ctx.event("cron-cancel-started", evidence=True, shellPid=children[0]["pid"],
                  childPid=children[1]["pid"], group=children[0]["group"])
        removed = json_response(ctx, "DELETE", path, timeout=5)
        ctx.require(removed.get("ok") is True, "另一连接删除运行中的脚本规则")
        response = request.result(timeout=5)
        ctx.require(response.status == 200, "手动请求在删除后及时结束")
        outcome = response.json()
        ctx.require(outcome.get("ok") is False and outcome.get("error") == "脚本已取消"
                    and "exitCode" in outcome and outcome["exitCode"] is None,
                    "已取消脚本返回取消状态及 null 退出码")

    def reaped():
        live = processes()
        return all(live.get(row["pid"], {}).get("args") != row["args"] for row in children)

    ctx.wait(reaped, "脚本及其 sleep 子进程退出", timeout=5)
    ctx.event("cron-cancel-exit", evidence=True, pids=[row["pid"] for row in children])
    ctx.require(not (ctx.work / "leaked.txt").exists(), "取消后的脚本没有执行后续写入")
    ctx.restart()
    gone = json_response(ctx, "GET", f"{path}/runs", status=404)
    ctx.require(gone.get("error") == "task not found" and not (ctx.work / "leaked.txt").exists(),
                "重启后已删除的规则与运行记录仍不可读，取消后没有延迟写入")


def seed_aux(ctx, origin):
    write_json(ctx.state / "providers.json", [{
        "id": "aux-fixture", "name": "Aux fixture", "appType": "claude",
        "settingsConfig": {"env": {"ANTHROPIC_BASE_URL": origin, "ANTHROPIC_API_KEY": "synthetic-key",
                                    "ANTHROPIC_MODEL": "fixture-model"}},
    }])


def configure_aux(ctx):
    settings = json_response(ctx, "POST", "/api/aux/config", {
        "protocol": "anthropic", "providerId": "aux-fixture", "model": "fixture-model",
    })
    ctx.require(settings.get("ok") is True, "通过生产 API 为 Aux 配置回环供应商")


def check_aux_cancel(ctx, requests, received_cancel, release, late_reply):
    job = {"id": "aux-cancel-12", "prompt": "cancel-fixture-12"}
    expected = {"ok": False, "error": "cancelled", "taskId": job["id"]}
    post = "/api/aux/enqueue"

    with WebSocket(ctx, "/ws/aux", headers={"X-Access-Token": ctx.token}, label="12-aux-cancel") as peer:
        peer.until("aux_init")
        peer.until("aux_history")
        with ThreadPoolExecutor(max_workers=1) as executor:
            request = executor.submit(ctx.http, "POST", post, job, timeout=15)
            try:
                ctx.require(received_cancel.wait(5) and not request.done(), "供应商仍持有正在运行的请求")
                cancelled = json_response(ctx, "POST", "/api/aux/cancel", {"id": job["id"]}, timeout=5)
                ctx.require(cancelled.get("ok") is True, "正在运行的 Aux 请求接受取消")
                response = request.result(timeout=5)
                ctx.require(response.status == 200 and response.json() == expected and not release.is_set(),
                            "供应商尚未释放时，等待端收到带同一 taskId 的终态取消结果")
                peer.until("aux_event", predicate=lambda row: row.get("task", {}).get("id") == job["id"]
                           and row.get("status") == "cancelled")
            finally:
                release.set()
        ctx.require(late_reply.wait(5), "取消后回环供应商完成迟到的应答尝试")

        barrier = "aux-after-cancel-12"
        outcome = json_response(ctx, "POST", post, {"id": barrier, "prompt": "aux-socket-barrier-12"})
        ctx.require(outcome.get("ok") is True and outcome.get("taskId") == barrier
                    and outcome.get("result") == "aux fixture response",
                    "后续正常 Aux 请求确实完成，为 WebSocket 观察提供截止事件")
        for _ in range(96):
            frame = peer.receive()
            if frame.get("type") == "__closed__":
                raise AssertionError("Aux WebSocket 在后续成功事件前断开")
            if frame.get("type") != "aux_event":
                continue
            frame_id = frame.get("task", {}).get("id")
            if frame_id == barrier and frame.get("status") == "done":
                break
            ctx.require(frame_id != job["id"] or (frame.get("status") != "done" and not frame.get("result")),
                        "已取消 taskId 在迟到答复后没有广播成功")
        else:
            raise AssertionError("Aux WebSocket 未收到后续成功事件")

    count = len(requests)
    ctx.restart()
    replay = json_response(ctx, "POST", post, job, timeout=12)
    ctx.require(replay == expected and len(requests) == count,
                "同一 payload 重启后返回原取消结果，未再次访问模型供应商")


def prepare_chat_workspace(ctx, name):
    if ctx.current_gateway is not None:
        ctx.current_gateway.stop()
        ctx.current_gateway = None
        ctx.port = None

    ctx.state = ctx.root / f"{name}-state"
    ctx.env.update(MULTICC_DATA_DIR=str(ctx.state), MULTICC_MEMORY_ROOT=str(ctx.state / "memories"))
    project = ctx.work / name
    project.mkdir()
    git = ctx.bin / "git"
    if not git.is_file():
        ctx.block("真实聊天回合需要 Git 初始化独立工作区")
    ctx.command(f"{name}-git-init", [git, "init", "--quiet", "-b", "main", "--template="], cwd=project)
    ctx.command(f"{name}-git-base",
                [git, "-c", "commit.gpgSign=false", "commit", "--quiet", "--allow-empty", "-m", "12 fixture"],
                cwd=project)
    dir_id = f"{name}-dir"
    write_json(ctx.state / "directories.json", [{
        "id": dir_id, "name": name, "path": str(project), "baseBranch": "main",
    }])
    return dir_id


def run_prompt_rule(ctx):
    dir_id = prepare_chat_workspace(ctx, "cron-prompt")
    prepare(ctx, sessions=())

    prompt = "cron-prompt-bound-turn-12"
    rule = json_response(ctx, "POST", "/api/cron", {
        "kind": "agent", "cli": "claude", "name": "Disabled prompt fixture", "dirId": dir_id,
        "cron": "* * * * *", "enabled": False, "prompt": prompt,
    })
    # The public cron view exposes the fixed taskSessionId as lastSessionId.
    task_id = rule.get("taskId")
    session_id = rule.get("taskSessionId") or rule.get("lastSessionId")
    ctx.require(rule["kind"] == "agent" and rule["cli"] == "claude" and rule["enabled"] is False
                and bool(task_id) and bool(session_id), "the disabled prompt rule has a fixed task and session")

    path = f"/api/cron/{rule['id']}"
    run = json_response(ctx, "POST", f"{path}/run", {}, timeout=20)
    receipt = run.get("receiptId")
    ctx.require(run.get("ok") is True and run.get("taskId") == task_id and run.get("sessionId") == session_id
                and bool(receipt), "manual trigger returns a receipt bound to the rule's fixed task and session")

    def recorded_run():
        rows = json_response(ctx, "GET", f"{path}/runs")["runs"]
        return next((row for row in rows if row.get("receiptId") == receipt), None)

    row = ctx.wait(recorded_run, "manual run recorded for the original receipt", timeout=12, interval=0.25)
    status = "queued" if run.get("decision") == "queued" else "ok"
    ctx.require(row.get("reason") == "manual" and row.get("status") == status
                and row.get("taskId") == task_id and row.get("sessionId") == session_id
                and row.get("decision") == run.get("decision"),
                "the run log preserves the original receipt, admission decision, task, and session")

    marker = ctx.home / "claude-protocol.log"

    def received_prompt():
        if not marker.is_file():
            return None
        lines = marker.read_text(encoding="utf-8").split("\n")[:-1]
        launches = sum(line.startswith("launch resume=") for line in lines)
        matches = sum(json.loads(line).get("type") == "user" for line in lines
                      if line.startswith("{") and prompt in line)
        return (launches, matches) if launches and matches else None

    launches, matches = ctx.wait(received_prompt, "external Claude CLI launch and prompt delivery", timeout=25)
    ctx.event("fixture-cli-prompt", evidence=True, file=marker.name, launches=launches,
              matchingUserFrames=matches, taskId=task_id, sessionId=session_id, receiptId=receipt)
    ctx.require(launches == 1 and matches == 1, "the real CLI process started and received the cron prompt once")


def run_unattended(ctx):
    directory = prepare_chat_workspace(ctx, "unattended")
    goal = "Verify the unattended acceptance result"
    reason = "Observed the required assistant output"
    assistant = "fixture first"
    last_output = f"LAST ASSISTANT OUTPUT (truncated):\n<<<\n{assistant}\n>>>"
    verdict = json.dumps({"verdict": "achieved", "reason": reason, "nextInstruction": "", "humanReason": ""})
    prompts = []

    def provider(request):
        if request.command != "POST" or urlsplit(request.path).path != "/v1/messages":
            mock_json(request, {"error": "unknown unattended fixture route"}, status=404)
            return
        body = json.loads(request.rfile.read(int(request.headers["Content-Length"])))
        prompt = body["messages"][0]["content"]
        prompts.append(prompt)
        if last_output not in prompt or goal not in prompt:
            mock_json(request, {"error": "unattended fixture did not receive the goal and real last output"}, status=422)
            return
        mock_json(request, {"content": [{"type": "text", "text": verdict}]})

    with ctx.fixture(provider) as origin:
        seed_aux(ctx, origin)
        prepare(ctx, sessions=())
        configure_aux(ctx)
        created = json_response(ctx, "POST", f"/api/directories/{quote(directory, safe='')}/sessions", {
            "kind": "chat", "cli": "claude", "label": "12 unattended", "clientMsgId": "12-unattended-session",
        })
        sid = created["id"]
        base = f"/api/sessions/{quote(sid, safe='')}"
        state_path, runs_path = f"{base}/unattended", f"{base}/aux-runs"
        initial = json_response(ctx, "GET", state_path)
        limits = initial["limits"]
        ctx.require(initial.get("ok") is True and initial["unattended"] is None
                    and 0 < limits["maxDurationMinutesMin"] <= limits["maxDurationMinutesDefault"]
                    <= limits["maxDurationMinutesMax"], "新普通会话的无人值守为空并提供有效时限")
        started = json_response(ctx, "POST", state_path, {
            "action": "start", "goal": goal, "criteria": ["Use the assistant's observed output"], "evaluateNow": False,
        })
        state = started["unattended"]
        ctx.require(started.get("ok") is True and started["limits"] == limits and state["status"] == "active"
                    and state["goal"] == goal and state["evaluating"] is False, "启动值守但不立即请求评估")
        rejected = json_response(ctx, "POST", state_path, {"action": "clear"}, status=409)
        ctx.require(rejected.get("error") == "invalid_state" and json_response(ctx, "GET", runs_path)["runs"] == []
                    and not prompts, "活跃值守拒绝清理，真实回复前没有评估记录或上游请求")

        with chat(ctx, sid) as peer:
            peer.until("session_queue")
            start, _ = turn(ctx, peer, "Produce the unattended fixture evidence",
                            ident="12-unattended-turn", expected=assistant, task_shell=True)

        def completed():
            current = json_response(ctx, "GET", state_path)["unattended"]
            return current if current and current.get("status") == "achieved" else None

        final = ctx.wait(completed, "原生值守在真实回合结束后根据 Aux verdict 终结", timeout=20, interval=0.25)
        ctx.require(final["evaluating"] is False and final["lastVerdict"]["verdict"] == "achieved"
                    and final["lastVerdict"]["reason"] == reason and len(prompts) == 1,
                    "同一会话应用唯一一次 Aux 判断并进入 achieved")
        runs = json_response(ctx, "GET", runs_path)["runs"]
        matching = [row for row in runs if row.get("kind") == "unattended_verdict"]
        ctx.require(len(matching) == 1, "会话有且仅有一条 unattended_verdict 运行记录")
        row = matching[0]
        ctx.require(row.get("sessionId") == sid and row.get("turnId") == start["turnId"] and row.get("runId")
                    and row["prompt"] == prompts[0] and row["rawText"] == verdict
                    and row["parsed"]["verdict"] == "achieved" and row["error"] is None,
                    "Aux 运行记录关联真实回合并回读发出的原 prompt 和原始 verdict")

        ctx.restart()
        ctx.require(json_response(ctx, "GET", state_path)["unattended"] == final
                    and row in json_response(ctx, "GET", runs_path)["runs"] and len(prompts) == 1,
                    "重启后保留 achieved 状态与原评估记录，未重复调用供应商")
        stopped = json_response(ctx, "POST", state_path, {"action": "stop"})["unattended"]
        ctx.require(stopped["status"] == "stopped" and stopped["pausedBy"] == "user"
                    and json_response(ctx, "GET", state_path)["unattended"] == stopped,
                    "正式 stop 切换到用户停止状态")
        cleared = json_response(ctx, "POST", state_path, {"action": "clear"})
        ctx.require(cleared == initial, "正式 clear 恢复初始空状态和原时限")
        ctx.restart()
        ctx.require(json_response(ctx, "GET", state_path) == initial
                    and row in json_response(ctx, "GET", runs_path)["runs"] and len(prompts) == 1,
                    "重启后清理状态仍生效，审计运行记录保留")
