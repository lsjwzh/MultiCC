from pathlib import Path
import runpy

model = runpy.run_path(str(Path(__file__).with_name("chat_scenario_fixtures.py")))
api = model["api"]


def run(ctx):
    with ctx.case("user-question-answer"):
        model["setup"](ctx)
        with model["chat"](ctx) as ws:
            ws.until("session_queue")
            ws.send(type="user_message",text="ask",clientMsgId="question")
            turn = ws.until("stream_start")
            question = ws.until("user_input_required")
            ctx.require(question["question"] == "Which workspace?" and question["options"] == ["local","remote"]
                        and question["turnId"] == turn["turnId"],"question bound to initiating turn")
            ws.until("stream_end")
        ctx.restart()
        with model["chat"](ctx) as ws:
            ctx.require(ws.until("user_input_required") == question,"pending question survived restart")
            ws.until("session_queue")
            ws.send(type="user_message",text="wrong",userInputRequestId="obsolete")
            ctx.require(ws.until("error")["code"] == "stale_control","stale answer rejected")
            answer = dict(type="user_message",text="local",userInputRequestId=question["requestId"],clientMsgId="answer")
            ws.send(**answer)
            ctx.require(ws.until("user_input_resolved")["requestId"] == question["requestId"],"answer settled")
            ws.until("stream_end")
            ws.send(**answer)
            ctx.require(ws.until("chat_msg_meta")["clientMsgId"] == "answer","duplicate answer acknowledged")
        with model["chat"](ctx) as ws:
            rows = ws.until("chat_history")["messages"]
            ctx.require([r["content"] for r in rows].count("local") == 1 and
                        all(r["content"] != "wrong" for r in rows),"answer delivered once")
    with ctx.case("external-detached-restart"):
        model["setup"](ctx)
        job = api(ctx,"POST","/api/sessions/native/run-detached",{"command":"printf detached-result","label":"acceptance"})
        path = "/api/detached/" + job["taskId"]
        def done():
            state = api(ctx,"GET",path)
            return state.get("done") and state
        first = ctx.wait(done,"detached process completed")
        ctx.require(first["operationId"] == job["operationId"] and first["exitCode"] == 0
                    and first["logTail"] == "detached-result","process output matches admitted operation")
        ctx.restart()
        recovered = api(ctx,"GET",path)
        ctx.require(recovered["done"] and recovered["operationId"] == first["operationId"]
                    and recovered["logTail"] == first["logTail"],"detached result survives restart")
        api(ctx,"GET","/api/detached/missing-job",status=404)
