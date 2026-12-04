"""The external Claude double invokes the router supplied in its MCP config."""
import json
from pathlib import Path
import runpy

model = runpy.run_path(str(Path(__file__).with_name("chat_scenario_fixtures.py")))
shell_tools = model

# External-side MCP client. The server, capability, dispatch and ledger belong to MultiCC.
CLIENT = r'''
import re, subprocess
def invoke(name, arguments):
    config = json.loads(sys.argv[sys.argv.index("--mcp-config")+1])["mcpServers"]["multicc_router"]
    if "url" in config:
        def http(method, params, rpc_id):
            frame = {"jsonrpc":"2.0","method":method,"params":params}
            if rpc_id: frame["id"] = rpc_id
            headers = dict(config.get("headers",{}), **{"Content-Type":"application/json","Accept":"application/json, text/event-stream"})
            if session[0]: headers["Mcp-Session-Id"] = session[0]
            with urlopen(Request(config["url"],data=json.dumps(frame).encode(),headers=headers),timeout=10) as resp:
                session[0] = resp.headers.get("Mcp-Session-Id",session[0])
                data = resp.read().decode()
                if not rpc_id: return
                if "text/event-stream" in resp.headers.get("Content-Type",""):
                    return next(json.loads(s[6:]) for s in data.splitlines() if s.startswith("data: ") and json.loads(s[6:]).get("id")==rpc_id)
                return json.loads(data)
        session = [None]
        rpc = http
        proc = None
    else:
        proc = subprocess.Popen([config["command"],*config.get("args",[])],env=dict(os.environ,**config.get("env",{})),
                                stdin=subprocess.PIPE,stdout=subprocess.PIPE,text=True)
        def rpc(method,params,rpc_id):
            frame = dict(jsonrpc="2.0",method=method,params=params)
            if rpc_id: frame["id"]=rpc_id
            print(json.dumps(frame),file=proc.stdin,flush=True)
            if rpc_id:
                for line in proc.stdout:
                    row=json.loads(line)
                    if row.get("id")==rpc_id: return row
                raise EOFError("router exited")
    try:
        rpc("initialize",{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"fixture","version":"1"}},1)
        rpc("notifications/initialized",{},None)
        row=rpc("tools/call",{"name":name,"arguments":arguments},2)["result"]
        if row.get("isError"): raise ValueError(str(row["content"]))
        return row.get("structuredContent") or json.loads(row["content"][0]["text"])
    finally:
        if proc:
            proc.stdin.close()
            try: proc.wait(timeout=2)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()

def dispatch(prompt):
    if prompt in ("accept-dispatch","cancel-dispatch"):
        cancel = prompt == "cancel-dispatch"
        note = "HOLD_RECEIPT" if cancel else "RETURN_RECEIPT"
        result = invoke("dispatch_master",{"new_task":{"title":note,"cli":"claude"},"mode":"async","message":note})
        if cancel:
            args = {"operation_id":result["operation_id"],"cancel_running":True}
            return json.dumps([result,invoke("dispatch_cancel",args),invoke("dispatch_cancel",args)])
        return json.dumps(result)
    if "RETURN_RECEIPT" in prompt and 'operation_id:"' in prompt:
        op = re.search(r'operation_id:"(op_[A-Za-z0-9_-]+)"',prompt).group(1)
        invoke("dispatch_slave",{"operation_id":op,"status":"completed","result":"acceptance-worker-result"})
        return "receipt recorded"
    if "HOLD_RECEIPT" in prompt and 'operation_id:"' in prompt:
        return None
    return "backflow:" + prompt
'''


def scenario(ctx, prompt):
    peer = model["PEER"].replace("for line in sys.stdin:", CLIENT + "\nfor line in sys.stdin:")
    peer = peer.replace('answer = "reply:" + prompt', "answer = dispatch(prompt)\n        if answer is None: continue")
    model["setup"](ctx, peer=peer)
    shell, sid, task = shell_tools["make_shell"](ctx,prompt)
    api = shell_tools["api"]
    api(ctx,"POST",shell + "/messages",{"text":prompt,"clientMsgId":prompt})
    def answers():
        rows = api(ctx,"GET",shell + "/tasks/" + task)["messages"]
        return [r["content"] for r in rows if r.get("role") == "assistant" and r.get("content")]
    first = ctx.wait(answers, "origin received the router result", timeout=20)
    return json.loads(first[0]), answers


def run(ctx):
    with ctx.case("mcp-dispatch-receipt"):
        admitted, answers = scenario(ctx,"accept-dispatch")
        ctx.require(admitted["operation_id"].startswith("op_"),"router assigned a durable operation")
        ctx.wait(lambda: any(s.startswith("backflow:") and "acceptance-worker-result" in s for s in answers()),
                 "dispatch_slave receipt returned to origin",timeout=20)
    with ctx.case("mcp-cancel-idempotency"):
        receipts, answers = scenario(ctx,"cancel-dispatch")
        admitted, first, retry = receipts
        ctx.require(bool(admitted["operation_id"]) and first["ok"] and first["status"] == "cancelled",
                    "origin cancelled admitted operation")
        ctx.require(retry["ok"] and retry["already_terminal"] and retry["status"] == "cancelled",
                    "duplicate cancellation returned terminal state")
