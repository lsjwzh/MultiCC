import json
from pathlib import Path
import runpy

api = runpy.run_path(str(Path(__file__).with_name("chat_scenario_fixtures.py")))["api"]


def run(ctx):
    with ctx.case("cron-fire-cancel"):
        ctx.gateway()
        directory = api(ctx,"POST","/api/directories",{"name":"script-cron","path":str(ctx.work)})
        rule = {"name":"script proof","dirId":directory["id"],"kind":"script","enabled":False,
                "cron":"0 0 1 1 *","command":"printf cron-fired >> executions; printf cron-output"}
        api(ctx,"POST","/api/cron",dict(rule,cron="bad"),400)
        saved = api(ctx,"POST","/api/cron",rule)
        route = "/api/cron/" + saved["id"]
        api(ctx,"POST",route+"/run",{})
        runs = api(ctx,"GET",route+"/runs")
        ctx.require(runs["runCount"] == 1 and runs["runs"][0]["output"] == "cron-output"
                    and runs["runs"][0]["exitCode"] == 0,"scheduler recorded actual script result")
        ctx.require((ctx.work / "executions").read_text() == "cron-fired","script executed once in selected directory")
        ctx.restart()
        ctx.require(api(ctx,"GET",route+"/runs") == runs,"scheduler recovered run history")
        api(ctx,"DELETE",route)
        api(ctx,"POST",route+"/run",{},404)
        ctx.require(all(r["id"] != saved["id"] for r in api(ctx,"GET","/api/cron")),"deleted rule removed")
    with ctx.case("aux-consume"):
        ctx.gateway()
        calls = []
        def upstream(req):
            payload = json.loads(req.rfile.read(int(req.headers["Content-Length"])))
            calls.append((req.path,payload))
            answer = {"type":"message","id":"msg-aux","role":"assistant","model":"claude-sonnet-4-5",
                      "content":[{"type":"text","text":"aux-accepted"}],"stop_reason":"end_turn",
                      "usage":{"input_tokens":2,"output_tokens":1}}
            raw = json.dumps(answer).encode()
            req.send_response(200)
            req.send_header("Content-Type","application/json")
            req.send_header("Content-Length",str(len(raw)))
            req.end_headers()
            req.wfile.write(raw)
        with ctx.fixture(upstream) as url:
            provider = api(ctx,"POST","/api/providers",{"appType":"claude","name":"aux local","baseUrl":url,
                           "authToken":"synthetic-aux","model":"claude-sonnet-4-5"})
            api(ctx,"POST","/api/aux/config",{"protocol":"anthropic","providerId":provider["id"],"model":"claude-sonnet-4-5"})
            invalid = api(ctx,"POST","/api/aux/enqueue",{},400)
            ctx.require(invalid["error"] == "prompt required","missing prompt rejected")
            result = api(ctx,"POST","/api/aux/enqueue",{"type":"manual","id":"accept-aux","prompt":"aux-proof-input"})
            ctx.require(result == {"ok":True,"result":"aux-accepted","taskId":"accept-aux"},"Aux consumed upstream answer")
            ctx.require(any(path.endswith("/messages") and "aux-proof-input" in json.dumps(p)
                            for path,p in calls),"consumer sent requested input to selected provider")
        ctx.restart()
        rows = api(ctx,"GET","/api/aux/history?limit=20")
        ctx.require(any(r.get("role") == "assistant" and r.get("content") == "aux-accepted" for r in rows),
                    "Aux result survives restart")
