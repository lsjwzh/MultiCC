"""Exercise the Rust power guard and diagnostic jobs through their ordinary HTTP routes."""

from concurrent.futures import ThreadPoolExecutor
import json
import os
from queue import Empty, Queue
import sys
from threading import Event
from urllib.parse import quote, urlsplit

from harness import atomic_json
from wire import json_response, mock_json, write_json


POWER = "/api/settings/power"
BATTERY = "/api/host/battery"
DOCTOR = "/api/system/env-doctor"
AUTO_UNLOCK = POWER + "/auto-unlock"
PASSWORD = POWER + "/unlock-password"
REMOTE = {"X-Forwarded-For": "198.51.100.25"}
DOCTOR_SLOT = "25-internal-doctor-slot"
REPORT = {
    "summary": "25 loopback diagnosis complete",
    "rootCause": "25 observed fixture condition",
    "evidence": ["25 fixture evidence"],
    "nextSteps": ["25 fixture next step"],
}

# These programs can only read and write their fixture directory. In
# particular, the sleep request is acknowledged by writing a marker.
POWER_TOOL = r'''
import json
from pathlib import Path
import sys

tool = Path(sys.argv[0])
root = tool.parent
args = sys.argv[1:]
if tool.name == "pmset":
    if args == ["-g", "batt"]:
        sample = json.loads((root / "battery.json").read_text(encoding="utf-8"))
        marker = root / "battery-read"
        marker.touch()
        source = "AC Power" if sample["source"] == "ac" else "Battery Power"
        state = "charging" if sample["source"] == "ac" else "discharging"
        print(f"Now drawing from '{source}'")
        print(f" -InternalBattery-0 {sample['percent']}%; {state}; 2:10 remaining")
        sys.exit(0)
    if args == ["-g"]:
        observed = root / "observed-sleep-disabled"
        disabled = (observed.read_text(encoding="utf-8").strip() == "1" if observed.exists()
                    else (root / "power-intent").read_text(encoding="utf-8").strip() == "on")
        print(f" SleepDisabled {int(disabled)}")
        sys.exit(0)
    if args == ["sleepnow"]:
        with (root / "sleep.log").open("a", encoding="ascii") as log:
            log.write("sleepnow\n")
        sys.exit(0)
elif tool.name == "security":
    credential = root / "credential-present"
    if args[:1] == ["find-generic-password"]:
        (root / "credential-probe").touch()
        sys.exit(0 if credential.exists() else 44)
    if args[:1] == ["add-generic-password"]:
        credential.touch()
        sys.exit(0)
    if args[:1] == ["delete-generic-password"]:
        if not credential.exists():
            sys.exit(44)
        credential.unlink()
        sys.exit(0)
elif tool.name == "multicc-agent":
    replies = {
        "status": {"ok": True, "accessibility": True, "screenRecording": True},
        "ping": {"ok": True, "powerProtocol": 1},
        "probe-unlock": {"authorized": True, "powerProtocol": 1},
    }
    if args and args[0] in replies:
        print(json.dumps(replies[args[0]]))
        sys.exit(0)
with (root / "unexpected-tool").open("a", encoding="utf-8") as log:
    log.write(tool.name + "\n")
sys.exit(64)
'''


def _seed_power(ctx):
    root = ctx.root / "25-power"
    (root / "agent").mkdir(parents=True)
    (root / "power-intent").write_text("off\n", encoding="utf-8")
    (root / "powerd.plist").touch()
    atomic_json(root / "battery.json", {"source": "battery", "percent": 68})
    for name in ("pmset", "security", "osascript", "multicc-agent"):
        path = root / name
        path.write_text(f"#!{sys.executable}\n{POWER_TOOL}", encoding="utf-8")
        path.chmod(0o700)
    return root


def _guard(ctx, predicate, description):
    def observation():
        status = json_response(ctx, "GET", POWER)["batteryGuard"]
        return status if predicate(status) else None

    return ctx.wait(observation, description, timeout=10, interval=0.15)


def _power_case(ctx, root):
    battery = json_response(ctx, "GET", BATTERY)
    if not (root / "battery-read").is_file():
        ctx.block("候选网关未将电池探针接入隔离电源夹具")
    ctx.require(battery == {"available": True, "percent": 68, "charging": False,
                            "pluggedIn": False, "remainingMinutes": 130},
                "生产电池路由解析实际夹具采样的电量、电源和剩余时长")

    settings = json_response(ctx, "GET", POWER)
    guard = settings.get("batteryGuard") or {}
    ctx.require((root / "credential-probe").is_file() and settings.get("available") is True
                and settings.get("enabled") is False and settings.get("systemSleepDisabled") is False
                and settings["unlockPassword"].get("set") is False,
                "生产电源读取使用模拟凭据探针和夹具中的关盖状态")
    ctx.require(guard.get("running") is True and guard.get("intervalMs") == 1000
                and guard.get("thresholds") == {"trigger": 5, "rearm": 8},
                "原生电池守护实际启动，并公开触发及重新启用阈值")

    invalid = json_response(ctx, "POST", POWER, {"enabled": "true"}, status=400)
    ctx.require(invalid.get("error") == "enabled must be a boolean", "电源偏好拒绝非布尔值")
    with ThreadPoolExecutor(max_workers=2) as pool:
        attempts = [pool.submit(ctx.http, "POST", POWER, {"enabled": True}) for _ in range(2)]
        denied = [attempt.result(timeout=10) for attempt in attempts]
    ctx.require(all(reply.status == 409 and reply.json().get("code") == "unlock_setup_required"
                    and reply.json().get("ok") is not True for reply in denied)
                and (root / "power-intent").read_text(encoding="utf-8") == "off\n",
                "缺少模拟密码时并发开启请求均被拒绝，未提交新意图")
    for method, route in (("POST", PASSWORD), ("POST", PASSWORD + "/authorize"), ("DELETE", PASSWORD)):
        denied = json_response(ctx, method, route, headers=REMOTE, status=403)
        ctx.require(denied.get("ok") is not True, "携带访问令牌的转发请求仍被本机密码路由拒绝")
    preferences = root / "agent" / "power-settings.json"
    credential = root / "credential-present"
    ctx.require(not preferences.exists() and not credential.exists(), "拒绝请求不会修改偏好或模拟凭据")
    credential.touch()

    saved = json_response(ctx, "POST", AUTO_UNLOCK, {"enabled": True})
    ctx.require(saved.get("ok") is True and saved["unlockPassword"].get("requested") is True
                and json.loads(preferences.read_text(encoding="utf-8")) == {"autoUnlock": True},
                "公开接口将自动解锁偏好写入实际隔离文件")
    observed = root / "observed-sleep-disabled"
    observed.write_text("0\n", encoding="utf-8")
    pending = json_response(ctx, "POST", POWER, {"enabled": True}, status=409, timeout=25)
    lagged = json_response(ctx, "GET", POWER)
    ctx.require(pending.get("code") == "power_application_pending" and pending.get("ok") is not True
                and lagged.get("enabled") is True and lagged.get("systemSleepDisabled") is False,
                "系统观测未跟上意图时返回待生效错误，两个状态独立")
    observed.unlink()
    on = json_response(ctx, "POST", POWER, {"enabled": True})
    ctx.require(on.get("enabled") is True and on.get("systemSleepDisabled") is True
                and (root / "power-intent").read_text(encoding="utf-8") == "on\n",
                "开启关盖运行写入夹具意图并等待其生效")
    disable_denied = json_response(ctx, "POST", AUTO_UNLOCK, {"enabled": False}, status=409)
    clear_denied = json_response(ctx, "DELETE", PASSWORD, status=409)
    ctx.require(disable_denied.get("ok") is not True and clear_denied.get("ok") is not True
                and credential.exists() and json.loads(preferences.read_text(encoding="utf-8")) == {"autoUnlock": True},
                "关盖运行中拒绝停用自动解锁和清除凭据，保留现有状态")

    atomic_json(root / "battery.json", {"source": "battery", "percent": 4})
    triggered = _guard(ctx, lambda status: status["latched"] and status["triggerCount"] == 1,
                       "低电量触发模拟休眠")
    ctx.require(triggered.get("lastBattery") == {"source": "battery", "percent": 4}
                and triggered.get("lastSleepResult") == {"ok": True, "method": "pmset"},
                "守护在读到低电量后完成模拟休眠")
    later = _guard(ctx, lambda status: status["lastCheckTs"] > triggered["lastCheckTs"],
                   "守护完成下一次低电量采样")
    log = root / "sleep.log"
    ctx.require(later["latched"] is True and later["triggerCount"] == 1
                and log.read_text(encoding="ascii").splitlines() == ["sleepnow"],
                "连续低电量读数只提交一次模拟休眠")
    atomic_json(root / "battery.json", {"source": "ac", "percent": 12})
    _guard(ctx, lambda status: status["lastBattery"] == {"source": "ac", "percent": 12}
           and not status["latched"], "外接电源解除守护锁定")
    atomic_json(root / "battery.json", {"source": "battery", "percent": 4})
    _guard(ctx, lambda status: status["triggerCount"] == 2, "重新启用后可再次触发模拟休眠")
    atomic_json(root / "battery.json", {"source": "battery", "percent": 8})
    _guard(ctx, lambda status: status["lastBattery"] == {"source": "battery", "percent": 8}
           and not status["latched"], "电池达到 8% 阈值时解除守护锁定")
    atomic_json(root / "battery.json", {"source": "battery", "percent": 4})
    _guard(ctx, lambda status: status["triggerCount"] == 3, "达到恢复阈值后低电再次触发")
    ctx.require(log.read_text(encoding="ascii").splitlines() == ["sleepnow"] * 3,
                "接入外接电源或电量回升至阈值后，下一次低电各触发一次")

    atomic_json(root / "battery.json", {"source": "ac", "percent": 68})
    off = json_response(ctx, "POST", POWER, {"enabled": False})
    ctx.require(off.get("enabled") is False
                and (root / "power-intent").read_text(encoding="utf-8") == "off\n",
                "关闭关盖运行更新夹具意图")
    ctx.restart()
    restored = json_response(ctx, "GET", POWER)
    ctx.require(restored.get("enabled") is False and restored["unlockPassword"].get("requested") is True
                and json.loads(preferences.read_text(encoding="utf-8")) == {"autoUnlock": True},
                "隔离网关重启后从磁盘读回自动解锁偏好")
    disabled = json_response(ctx, "POST", AUTO_UNLOCK, {"enabled": False})
    ctx.require(disabled["unlockPassword"].get("requested") is False
                and json.loads(preferences.read_text(encoding="utf-8")) == {"autoUnlock": False},
                "恢复后可更新偏好")
    cleared = json_response(ctx, "DELETE", PASSWORD)
    ctx.require(cleared.get("ok") is True and cleared.get("set") is False and not credential.exists()
                and not (root / "unexpected-tool").exists(), "解除锁定后通过模拟凭据程序清除凭据")


def _doctor_run(ctx, run_id):
    result = json_response(ctx, "GET", f"{DOCTOR}/{quote(run_id, safe='')}")
    run = result["run"]
    ctx.require(result.get("ok") is True and run.get("id") == run_id, "诊断请求读回同一实际运行 ID")
    return run


def _doctor_case(ctx):
    missing = json_response(ctx, "GET", f"{DOCTOR}/acceptance-missing", status=404)
    ctx.require(missing.get("code") == "NOT_FOUND", "未知环境诊断 ID 返回 NOT_FOUND")
    invalid = json_response(ctx, "POST", DOCTOR, {"error": " "}, status=400)
    ctx.require(invalid.get("code") == "INVALID", "环境诊断拒绝空问题描述")

    cases = ("25-report", "25-missing", "25-cancel", "25-fail", "25-session")
    missing_report = {**REPORT, "summary": "25 missing path diagnosis complete"}
    gate = {issue: Event() for issue in cases}
    replied = Event()
    requests = Queue()

    def model(request):
        if request.command != "POST" or urlsplit(request.path).path != "/v1/messages":
            request.send_error(404)
            return
        payload = json.loads(request.rfile.read(int(request.headers["Content-Length"])))
        prompt = json.loads(payload["messages"][-1]["content"])
        issue = prompt["reportedIssue"]
        if issue not in gate:
            request.send_error(400)
            return
        requests.put(prompt)
        if issue == "25-fail":
            mock_json(request, {"error": {"message": "25 deliberate upstream failure"}}, status=400)
            return
        if not gate[issue].wait(20):
            request.send_error(504)
            return
        try:
            report = missing_report if issue == "25-missing" else REPORT
            mock_json(request, {"content": [{"type": "text", "text": json.dumps(report)}]})
        except (BrokenPipeError, ConnectionResetError):
            if issue != "25-cancel":
                raise
        finally:
            if issue == "25-cancel":
                replied.set()

    def start(issue, path=None):
        data = {"error": issue, "path": str(ctx.work if path is None else path), "lang": "en"}
        admitted = json_response(ctx, "POST", DOCTOR, data)
        run_id = admitted.get("runId")
        ctx.require(admitted.get("ok") is True and isinstance(run_id, str) and run_id.startswith("env_"),
                    "环境诊断受理并生成生产运行 ID")
        return run_id, data

    def provider_request(issue):
        try:
            prompt = requests.get(timeout=10)
        except Empty:
            raise AssertionError(f"回环供应商未收到 {issue} 的诊断请求") from None
        ctx.require(prompt.get("reportedIssue") == issue, "回环供应商收到对应诊断的实际请求")
        return prompt

    def terminal(run_id, expected):
        def finished():
            run = _doctor_run(ctx, run_id)
            return run if run["status"] != "running" else None

        run = ctx.wait(finished, f"环境诊断进入 {expected} 终态", timeout=12, interval=0.15)
        ctx.require(run["status"] == expected and run["finishedAt"] >= run["startedAt"],
                    f"生产诊断公开 {expected} 终态和结束时间")
        return run

    with ctx.fixture(model, redact_headers=("x-api-key", "authorization")) as origin:
        write_json(ctx.state / "providers.json", [{
            "id": "doctor-fixture", "name": "25 Aux fixture", "appType": "claude",
            "settingsConfig": {"env": {"ANTHROPIC_BASE_URL": origin, "ANTHROPIC_API_KEY": "synthetic-25",
                                        "ANTHROPIC_MODEL": "fixture-model"}},
        }])
        configured = json_response(ctx, "POST", "/api/aux/config", {
            "protocol": "anthropic", "providerId": "doctor-fixture", "model": "fixture-model",
        })
        ctx.require(configured.get("ok") is True, "生产 Aux 配置指向隔离回环诊断供应商")
        try:
            cancelled_id, request = start("25-cancel")
            observed = provider_request("25-cancel")["observations"]
            commands = observed["commands"]
            ctx.require(observed.get("backend") == "rust"
                        and commands.get("node") is False and commands.get("npm") is False
                        and commands.get("git") == (ctx.bin / "git").is_file()
                        and observed.get("target") == {"exists": True, "directory": True, "readOnly": False},
                        "真实诊断把原生 PATH 和隔离目录探测发送给回环供应商")
            running = _doctor_run(ctx, cancelled_id)
            ctx.require(running.get("status") == "running" and running.get("finishedAt") is None
                        and running.get("report") is None
                        and [step["name"] for step in running["steps"]]
                        == ["get_env_snapshot", "inspect_path", "analyze"],
                        "供应商等待时可读运行中标记及已执行的实际步骤")
            with ThreadPoolExecutor(max_workers=2) as pool:
                attempts = [pool.submit(ctx.http, "POST", DOCTOR, request) for _ in range(2)]
                retries = [attempt.result(timeout=10) for attempt in attempts]
            ctx.require(all(retry.status == 200 and retry.json().get("runId") == cancelled_id
                            and retry.json().get("reused") is True for retry in retries) and requests.empty(),
                        "两个并发 Start 复用同一阻塞诊断且没有再次调用供应商")
            route = f"{DOCTOR}/{quote(cancelled_id, safe='')}/cancel"
            stopped = json_response(ctx, "POST", route, {})
            ctx.require(stopped.get("ok") is True, "生产取消接口接受正在运行的诊断")
            cancelled = terminal(cancelled_id, "cancelled")
            ctx.require(cancelled.get("report") is None and not gate["25-cancel"].is_set(),
                        "供应商仍在等待时诊断已取消")
            gate["25-cancel"].set()
            ctx.require(replied.wait(5) and _doctor_run(ctx, cancelled_id) == cancelled,
                        "供应商迟到的响应未覆盖取消终态")
            repeated = json_response(ctx, "POST", route, {})
            ctx.require(repeated.get("ok") is False, "重复取消已经结束的诊断不再生效")

            completed = []
            for issue, path, report in (("25-report", ctx.work, REPORT),
                                        ("25-missing", ctx.work / "25-missing-path", missing_report)):
                gate[issue].set()
                run_id, _ = start(issue, path)
                facts = provider_request(issue)["observations"]["target"]
                ctx.require(facts.get("exists") is (issue == "25-report"),
                            "诊断检查真实存在和不存在的隔离绝对路径")
                finished = terminal(run_id, "done")
                ctx.require(finished.get("turns") == 1 and finished.get("report") == {**report, "commands": []},
                            "已完成的诊断发布对应的回环报告及完整字段")
                completed.append(run_id)

            failed_id, _ = start("25-fail")
            provider_request("25-fail")
            failed = terminal(failed_id, "error")
            ctx.require(bool(failed.get("error")) and failed.get("report") is None,
                        "上游拒绝产生可读错误和空报告")
            gate["25-session"].set()
            session_path, session_run = _session_doctor(ctx, provider_request)
        finally:
            for event in gate.values():
                event.set()

    ctx.restart()
    for run_id in (*completed, cancelled_id, failed_id):
        missing = json_response(ctx, "GET", f"{DOCTOR}/{quote(run_id, safe='')}", status=404)
        ctx.require(missing.get("code") == "NOT_FOUND", "环境诊断运行记录在网关重启后返回 404")
    json_response(ctx, "GET", session_run, status=404)
    ctx.require(json_response(ctx, "GET", session_path)["runs"] == [], "会话诊断列表在重启后为空")


def _session_doctor(ctx, provider_request):
    if not (ctx.bin / "git").is_file():
        ctx.block("正式创建会话医生目标需要隔离 PATH 中的 Git")
    directory = json_response(ctx, "POST", "/api/directories", {
        "name": "25 session doctor", "path": str(ctx.work / "25-doctor-work"), "create": True,
    })
    session = json_response(ctx, "POST", f"/api/directories/{quote(directory['id'], safe='')}/sessions", {
        "kind": "chat", "cli": "claude", "label": "25 session doctor", "clientMsgId": "25-session-doctor",
    })
    route = f"/api/sessions/{quote(session['id'], safe='')}/doctor"
    hidden = f"/api/sessions/{DOCTOR_SLOT}/doctor"
    json_response(ctx, "GET", hidden, status=404)
    json_response(ctx, "POST", hidden, {"note": "25 internal slot"}, status=404)
    admitted = json_response(ctx, "POST", route, {"note": "25-session", "autofix": False})
    ctx.require(admitted.get("ok") is True and admitted.get("runId", "").startswith("doc_"),
                "正式创建的会话可以启动会话医生")
    facts = provider_request("25-session")["observations"]
    ctx.require(facts["session"].get("cli") == "claude" and isinstance(facts.get("transcript"), dict),
                "会话医生检查真实会话记录和历史")
    lookup = f"/api/doctor/runs/{quote(admitted['runId'], safe='')}"

    def done():
        run = json_response(ctx, "GET", lookup)["run"]
        return run if run.get("status") != "running" else None

    run = ctx.wait(done, "会话医生报告完成", timeout=12, interval=0.15)
    ctx.require(run.get("status") == "done" and run.get("sessionId") == session["id"]
                and run.get("report") == {**REPORT, "fixed": False}
                and [event.get("name") for event in run["events"]] == ["session_info", "chat_tail", "analyze"],
                "会话医生提供对应会话的诊断事件和完整报告")
    issue = run["issue"]
    ctx.require(REPORT["summary"] in issue.get("title", "") and REPORT["evidence"][0] in issue.get("body", "")
                and urlsplit(issue.get("url", "")).hostname == "github.com"
                and any(job == run for job in json_response(ctx, "GET", route)["runs"]),
                "生产会话诊断列表读回同一运行、报告及问题草稿")
    return route, lookup


def run(ctx):
    write_json(ctx.state / "sessions.json", [
        {"id": DOCTOR_SLOT, "kind": "chat", "cli": "claude", "taskExecutionSlot": True},
    ])
    root = _seed_power(ctx) if os.name == "posix" else None
    env = {"MULTICC_GATEWAY_TEST_ROUTES": "1", "MULTICC_POWER_FIXTURE_DIR": str(root)} if root else None
    with ctx.case("power-preferences-guard"):
        if root is None:
            ctx.block("隔离电源命令夹具仅支持 Unix")
        ctx.gateway(env=env)
        _power_case(ctx, root)
    with ctx.case("host-doctor"):
        if ctx.current_gateway is None:
            ctx.gateway(env=env)
        _doctor_case(ctx)
