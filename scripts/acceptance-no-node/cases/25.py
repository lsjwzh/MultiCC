"""Exercise the Rust power guard and diagnostic jobs through their ordinary HTTP routes."""

import json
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
REMOTE = {"Host": "remote.example.invalid"}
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
        disabled = (root / "power-intent").read_text(encoding="utf-8").strip() == "on"
        print(f" SleepDisabled {int(disabled)}")
        sys.exit(0)
    if args == ["sleepnow"]:
        with (root / "sleep.log").open("a", encoding="ascii") as log:
            log.write("sleepnow\n")
        sys.exit(0)
elif tool.name == "security" and args[:1] == ["find-generic-password"]:
    (root / "credential-probe").touch()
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
                and settings["unlockPassword"].get("set") is True,
                "生产电源读取使用模拟凭据探针和夹具中的关盖状态")
    ctx.require(guard.get("running") is True and guard.get("intervalMs") == 1000
                and guard.get("thresholds") == {"trigger": 5, "rearm": 8},
                "原生电池守护实际启动，并公开触发及重新启用阈值")

    invalid = json_response(ctx, "POST", POWER, {"enabled": "true"}, status=400)
    ctx.require(invalid.get("error") == "enabled must be a boolean", "电源偏好拒绝非布尔值")
    json_response(ctx, "POST", POWER + "/unlock-password/authorize", {}, headers=REMOTE, status=403)
    json_response(ctx, "DELETE", POWER + "/unlock-password", headers=REMOTE, status=403)
    preferences = root / "agent" / "power-settings.json"
    ctx.require(not preferences.exists(), "拒绝请求不会修改隔离电源偏好")

    saved = json_response(ctx, "POST", AUTO_UNLOCK, {"enabled": True})
    ctx.require(saved.get("ok") is True and saved["unlockPassword"].get("requested") is True
                and json.loads(preferences.read_text(encoding="utf-8")) == {"autoUnlock": True},
                "公开接口将自动解锁偏好写入实际隔离文件")
    on = json_response(ctx, "POST", POWER, {"enabled": True})
    ctx.require(on.get("enabled") is True and on.get("systemSleepDisabled") is True
                and (root / "power-intent").read_text(encoding="utf-8") == "on\n",
                "开启关盖运行写入夹具意图并等待其生效")
    json_response(ctx, "POST", AUTO_UNLOCK, {"enabled": False}, status=409)
    ctx.require(json.loads(preferences.read_text(encoding="utf-8")) == {"autoUnlock": True},
                "关盖运行中拒绝停用自动解锁，保留已保存的偏好")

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
    ctx.require(log.read_text(encoding="ascii").splitlines() == ["sleepnow", "sleepnow"],
                "恢复后低电量采样触发第二次模拟休眠")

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
                and json.loads(preferences.read_text(encoding="utf-8")) == {"autoUnlock": False}
                and not (root / "unexpected-tool").exists(),
                "恢复后可更新偏好，夹具只收到预期的模拟命令")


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

    cases = ("25-report", "25-cancel", "25-fail")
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
            mock_json(request, {"content": [{"type": "text", "text": json.dumps(REPORT)}]})
        except (BrokenPipeError, ConnectionResetError):
            if issue != "25-cancel":
                raise
        finally:
            if issue == "25-cancel":
                replied.set()

    def start(issue):
        data = {"error": issue, "path": str(ctx.work), "lang": "en"}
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
            run_id, request = start("25-report")
            observed = provider_request("25-report")["observations"]
            commands = observed["commands"]
            ctx.require(observed.get("backend") == "rust"
                        and commands.get("node") is False and commands.get("npm") is False
                        and commands.get("git") == (ctx.bin / "git").is_file()
                        and observed.get("target") == {"exists": True, "directory": True, "readOnly": False},
                        "真实诊断把原生 PATH 和隔离目录探测发送给回环供应商")
            running = _doctor_run(ctx, run_id)
            ctx.require(running.get("status") == "running" and running.get("finishedAt") is None
                        and running.get("report") is None
                        and [step["name"] for step in running["steps"]]
                        == ["get_env_snapshot", "inspect_path", "analyze"],
                        "供应商等待时可读运行中标记及已执行的实际步骤")
            retry = json_response(ctx, "POST", DOCTOR, request)
            ctx.require(retry.get("runId") == run_id and retry.get("reused") is True and requests.empty(),
                        "运行期间重复请求共享同一诊断且未发第二次供应商请求")
            gate["25-report"].set()
            finished = terminal(run_id, "done")
            ctx.require(finished.get("turns") == 1 and finished.get("report") == {**REPORT, "commands": []},
                        "已完成的诊断发布回环响应内容和原生报告字段")

            cancelled_id, _ = start("25-cancel")
            ctx.require(cancelled_id != run_id, "取消场景有单独的诊断运行 ID")
            provider_request("25-cancel")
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

            failed_id, _ = start("25-fail")
            provider_request("25-fail")
            failed = terminal(failed_id, "error")
            ctx.require(bool(failed.get("error")) and failed.get("report") is None,
                        "上游拒绝产生可读错误和空报告")
        finally:
            for event in gate.values():
                event.set()


def run(ctx):
    root = _seed_power(ctx)
    env = {"MULTICC_GATEWAY_TEST_ROUTES": "1", "MULTICC_POWER_FIXTURE_DIR": str(root)}
    with ctx.case("power-preferences-guard"):
        ctx.gateway(env=env)
        _power_case(ctx, root)
    with ctx.case("host-doctor"):
        if ctx.current_gateway is None:
            ctx.gateway(env=env)
        _doctor_case(ctx)
