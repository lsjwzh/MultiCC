from pathlib import Path
import runpy

fixtures = runpy.run_path(str(Path(__file__).with_name("chat_scenario_fixtures.py")))
api, make_shell = fixtures["api"], fixtures["make_shell"]


def run(ctx):
    with ctx.case("turn-admission-retry"):
        shell, sid, task = make_shell(ctx, "retry")
        payload = {"clientMsgId":"admission", "intent":"work","text":"first"}
        receipt = api(ctx, "POST", shell + "/messages", payload)
        ctx.require(receipt["sessionId"] == sid and receipt["taskId"] == task, "receipt belongs to target")
        ctx.require(api(ctx, "POST", shell + "/messages", payload) == receipt, "retry retained receipt")
        retry = shell + "/receipts/" + receipt["receiptId"] + "/retry"
        ctx.require(api(ctx, "POST", retry, {}) == receipt, "explicit retry retained receipt")
        conflict = api(ctx, "POST", shell + "/messages", dict(payload,text="changed"), 409)
        ctx.require(conflict["code"] == "idempotency_conflict", "changed payload rejected")
    with ctx.case("turn-cancel-hold"):
        shell, sid, task = make_shell(ctx, "cancel")
        api(ctx, "POST", shell + "/messages", {"clientMsgId":"running","text":"hold"})
        detail = shell + "/tasks/" + task
        def running():
            state = api(ctx, "GET", detail)["execution"]
            return state.get("busy") and state.get("turnId")
        turn = ctx.wait(running, "held turn identity")
        body = {"intent":"cancel","text":"","taskId":task,"turnId":"stale","clientMsgId":"stale-cancel"}
        denied = api(ctx, "POST", shell + "/messages", body, 409)
        ctx.require(denied["code"] == "stale_control", "stale cancellation rejected")
        api(ctx, "POST", shell + "/messages", dict(body,turnId=turn,clientMsgId="valid-cancel"))
        ctx.wait(lambda: not api(ctx,"GET",detail)["execution"]["busy"], "cancel released turn")
        api(ctx, "POST", shell + "/messages", {"clientMsgId":"next","text":"after-cancel"})
        ctx.wait(lambda: any(r.get("role") == "assistant" and "reply:after-cancel" in r.get("content","")
                             for r in api(ctx,"GET",detail)["messages"]), "subsequent turn completed")
