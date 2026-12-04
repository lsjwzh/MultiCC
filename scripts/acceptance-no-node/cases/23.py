"""隔离网关的工作区订阅和通知传输。"""

import base64
import hashlib
import json
from threading import Lock
from urllib.parse import urlencode

from chat_scenarios import finish_cancel, turn
from wire import WebSocket, chat, json_response, mock_json, write_json

DIR = "workspace-23"
OTHER = "workspace-23-other"
SOURCE = "source-23"
TARGET = "target-23"
HELD = "held-23"
NOTE_PATH = f"/api/sessions/{SOURCE}/notes"
REMOTE = {"X-Forwarded-For": "192.0.2.23"}


def _bootstrap(ctx):
    cli = ctx.root / "23-claude-fixture"
    cli.write_bytes((ctx.here / "fixtures" / "claude").read_bytes())
    cli.chmod(0o700)
    workspaces = {ident: ctx.work / ident for ident in (DIR, OTHER)}
    for directory in workspaces.values():
        directory.mkdir()
    write_json(ctx.state / "directories.json", [
        {"id": ident, "path": str(path), "label": ident} for ident, path in workspaces.items()
    ])
    write_json(ctx.state / "sessions.json", [
        {"id": SOURCE, "kind": "chat", "cwd": str(workspaces[DIR]), "dirId": DIR, "cli": "claude"},
        {"id": TARGET, "kind": "chat", "type": "gateway", "cwd": str(workspaces[DIR]),
         "dirId": DIR, "cli": "claude"},
        {"id": HELD, "kind": "chat", "type": "gateway", "cwd": str(workspaces[DIR]),
         "dirId": DIR, "cli": "claude"},
        {"id": "foreign-23", "kind": "chat", "cwd": str(workspaces[OTHER]), "dirId": OTHER, "cli": "claude"},
    ])
    ctx.gateway(env={"MULTICC_CLAUDE_BIN": str(cli)})


def _ticket(ctx, path):
    return json_response(ctx, "POST", "/api/auth/ws-ticket", {"path": path})["ticket"]


def _socket(ctx, path, ticket, **query):
    return WebSocket(ctx, path + "?" + urlencode({"ticket": ticket, **query}),
                     headers=REMOTE, label=path)


def _workspace(ctx, directory=DIR):
    return _socket(ctx, "/ws/workspace", _ticket(ctx, "/ws/workspace"), dirId=directory)


def _meta(ctx):
    return _socket(ctx, "/ws/meta", _ticket(ctx, "/ws/meta"))


def _fleet_events(snapshot, directory):
    return next(row["events"] for row in snapshot["fleet"] if row["dirId"] == directory)


def _event_case(ctx):
    denied_ticket = ctx.http("POST", "/api/auth/ws-ticket", {"path": "/ws/meta"},
                             headers=REMOTE, auth=False)
    ctx.require(denied_ticket.status in (401, 403), "远端访客拿不到票据")
    wrong_path_ticket = _ticket(ctx, "/ws/meta")
    with _socket(ctx, "/ws/workspace", wrong_path_ticket, dirId=DIR) as wrong:
        ctx.require(wrong.receive() == {"type": "__closed__", "code": 4003},
                    "票据拒绝错误路径")
    with _socket(ctx, "/ws/meta", wrong_path_ticket) as burned:
        ctx.require(burned.receive() == {"type": "__closed__", "code": 4003},
                    "拒绝的票据已经交回一次性表")

    ticket = _ticket(ctx, "/ws/meta")
    with _socket(ctx, "/ws/meta", ticket) as fleet, _workspace(ctx) as scoped, _workspace(ctx, OTHER) as other:
        initial = fleet.until("meta_snapshot")
        ctx.require(_fleet_events(initial, DIR) == [] and _fleet_events(initial, OTHER) == [],
                    "正式订阅返回两个隔离目录的初始快照")
        ctx.require(scoped.until("snapshot")["dirId"] == DIR and other.until("snapshot")["dirId"] == OTHER,
                    "工作区快照与请求目录一致")
        with _socket(ctx, "/ws/meta", ticket) as replay:
            ctx.require(replay.receive() == {"type": "__closed__", "code": 4003},
                        "已消费的票据无法再次读取 fleet")

        action = {"action": "add", "scope": "own", "content": "23 memory during subscription"}
        ctx.require(json_response(ctx, "POST", f"/api/sessions/{SOURCE}/memory/action", action)["ok"],
                    "实际写入一条会话记忆")
        local = scoped.until("event")
        meta = fleet.until("event")
        event = local["event"]
        ctx.require(event["type"] == "memory_updated" and event["sessionId"] == SOURCE
                    and meta["dirId"] == DIR and meta["event"] == event,
                    "目录流和 fleet 流收到同一条落盘记忆更新")
        ctx.require(event in json_response(ctx, "GET", f"/api/directories/{DIR}/events")["events"],
                    "HTTP 和实时帧共享事件记录")

        json_response(ctx, "POST", NOTE_PATH, {"toSessionId": "foreign-23", "body": "deny"}, status=400)
        foreign = {**action, "content": "23 other directory proof"}
        ctx.require(json_response(ctx, "POST", "/api/sessions/foreign-23/memory/action", foreign)["ok"],
                    "另一个目录独立写入")
        ctx.require(other.until("event")["event"]["sessionId"] == "foreign-23",
                    "另一目录的第一条帧来自自己的真实写入")
        ctx.require(fleet.until("event")["dirId"] == OTHER, "fleet 同时带上另一目录的来源")
        json_response(ctx, "POST", NOTE_PATH, {"toSessionId": TARGET, "body": "23 live note"})
        note_event = scoped.until("event")["event"]
        meta_note = fleet.until("event")
        ctx.require(note_event["type"] == "note" and note_event["sessionId"] == SOURCE
                    and meta_note["dirId"] == DIR and meta_note["event"] == note_event,
                    "目录流未混入另一目录的事件，两个订阅显示同一条实时留言")

    note = json_response(ctx, "POST", NOTE_PATH, {"toSessionId": TARGET, "body": "23 passive note"})
    ctx.require(note.get("id") and note["delivered"] is False, "真实留言进入待送达状态")
    json_response(ctx, "POST", "/api/events/test", {"type": "unknown-type"}, status=400)
    manual = json_response(ctx, "POST", "/api/events/test", {"type": "turn.completed", "goal": "23 manual event"})
    ctx.restart()
    recent = json_response(ctx, "GET", "/api/events/recent")["events"]
    ctx.require(any(row["eventId"] == manual["eventId"] and row["origin"] == "manual-test"
                    for row in recent), "事件目录保留独立的人工测试来源和标识")
    with _meta(ctx) as fleet, _workspace(ctx) as scoped:
        replay = _fleet_events(fleet.until("meta_snapshot"), DIR)
        ctx.require(replay == scoped.until("snapshot")["events"]
                    == json_response(ctx, "GET", f"/api/directories/{DIR}/events")["events"],
                    "重启后两个订阅快照和 HTTP 由同一日志恢复")
        ctx.require([row["type"] for row in replay] == ["memory_updated", "note", "note"],
                    "断线期间的留言补入快照且之前事件没有重复")
    return note["id"]


def _encode(data):
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode("ascii")


def _subscription(endpoint):
    # P-256 generator, whose scalar is only used as the fixture's public key.
    public = bytes.fromhex(
        "046b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296"
        "4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5"
    )
    return {"endpoint": endpoint, "keys": {"p256dh": _encode(public), "auth": _encode(bytes(range(16)))}}


def _push_case(ctx, note_id):
    deliveries = []
    lock = Lock()

    def fixture(request):
        data = request.rfile.read(int(request.headers.get("Content-Length", 0)))
        with lock:
            deliveries.append((request.path, dict(request.headers.items()), data))
        mock_json(request, {"ok": True}, status=410 if request.path == "/expired" else 200)

    def observed(path):
        with lock:
            return [(headers, body) for seen, headers, body in deliveries if seen == path]

    with ctx.fixture(fixture) as url:
        key = json_response(ctx, "GET", "/api/push/vapid-key")["publicKey"]
        ctx.require(len(base64.urlsafe_b64decode(key + "=" * (-len(key) % 4))) == 65,
                    "VAPID 仍暴露 P-256 公钥")
        subscription = _subscription(url + "/browser")
        fingerprint = "sha256:" + hashlib.sha256(subscription["endpoint"].encode()).hexdigest()[:16]
        ctx.require(not json_response(ctx, "POST", "/api/push/validate", subscription)["known"],
                    "初始没有此订阅")
        ctx.require(json_response(ctx, "POST", "/api/push/subscribe", subscription)["ok"],
                    "登记隔离浏览器端点")
        health = json_response(ctx, "GET", "/api/push/health")
        ctx.require(health["subscriptionCount"] == 1
                    and health["subscriptions"][0]["endpointFingerprint"] == fingerprint,
                    "订阅列出稳定的端点指纹")
        json_response(ctx, "POST", "/api/settings/notify", {"webhookUrl": url + "/webhook"})
        ctx.require(not observed("/browser") and not observed("/webhook"),
                    "更新订阅和设置时不发通知")

        with chat(ctx, HELD) as connection:
            connection.until("session_queue")
            held, _ = turn(ctx, connection, "hold")
            connection.until("stream_event")
            ctx.require(not observed("/browser") and not observed("/webhook"), "运行中无完成通知")
            finish_cancel(ctx, connection, "23-cancel-intermediate")
        with chat(ctx, TARGET) as connection:
            connection.until("session_queue")
            finished, _ = turn(ctx, connection, "23 release delivery", expected="fixture first")
        ctx.wait(lambda: observed("/browser") and observed("/webhook"), "23 real push transport")
        payloads = [json.loads(body) for _, body in observed("/webhook")]
        ctx.require(len(payloads) == 1 and payloads[0]["sessionId"] == TARGET
                    and payloads[0]["type"] == "succeeded", "只投递实际完成回合的通知")
        recent = json_response(ctx, "GET", "/api/events/recent")["events"]
        completed = [row["data"]["turnId"] for row in recent if row["type"] == "turn.completed"
                     and row["sessionId"] in (TARGET, HELD)]
        ctx.require(completed == [finished["turnId"]] and held["turnId"] not in completed,
                    "只有持久成功回合进入业务事件记录")

        if note_id:
            notes = json_response(ctx, "GET", f"/api/sessions/{TARGET}/notes")
            ctx.require(any(row["id"] == note_id and row["delivered"] is True for row in notes),
                        "真实回合消费待送达留言")

        headers, encrypted = observed("/browser")[0]
        headers = {name.lower(): value for name, value in headers.items()}
        ctx.require(headers["content-encoding"] == "aes128gcm" and len(encrypted) > 102
                    and encrypted[20] == 65 and headers["authorization"].endswith(f"k={key}"),
                    "隔离客户端捕获 VAPID 签名请求和加密记录")

        business = {"title": "23 isolated push", "body": "business body", "type": "strategy-test",
                    "tag": "acceptance-23", "url": "/manage", "dedupeKey": "acceptance:23:once"}
        rejected = json_response(ctx, "POST", "/api/push/notify", {**business, "url": "/bad"}, status=400)
        ctx.require(rejected["error"] == "UNSAFE_NOTIFICATION_URL", "拒绝不受支持的通知目标页面")
        denied = ctx.http("POST", "/api/push/notify", business, headers=REMOTE, auth=False)
        ctx.require(denied.status in (401, 403) and len(observed("/browser")) == 1,
                    "远端未认证或无效请求未触发传输")
        sent = json_response(ctx, "POST", "/api/push/notify", business)
        ctx.require(sent["delivered"] and sent["dedupe_persisted"] and sent["delivery_count"] == 1
                    and len(observed("/browser")) == 2, "业务通知收到 HTTP 确认并保存去重回执")

        ctx.restart()
        ctx.require(json_response(ctx, "GET", "/api/push/vapid-key")["publicKey"] == key
                    and json_response(ctx, "POST", "/api/push/validate", subscription)["known"],
                    "重启保留 VAPID 和订阅")
        deduped = json_response(ctx, "POST", "/api/push/notify", business)
        changed = json_response(ctx, "POST", "/api/push/notify", {**business, "body": "changed"}, status=409)
        ctx.require(deduped["deduped"] and changed["error"] == "IDEMPOTENCY_KEY_REUSE"
                    and len(observed("/browser")) == 2, "重启后重复请求与冲突继续被去重或拒绝")

        stale = _subscription(url + "/expired")
        json_response(ctx, "POST", "/api/push/subscribe", stale)
        partial = json_response(ctx, "POST", "/api/push/notify",
                                {**business, "dedupeKey": "acceptance:23:expired"}, status=502)
        ctx.require(partial["partial"] and partial["stale_count"] == 1
                    and not json_response(ctx, "POST", "/api/push/validate", stale)["known"],
                    "实际 HTTP 410 使失效订阅从持久表移除")
        json_response(ctx, "DELETE", "/api/push/subscribe", subscription)
        ctx.require(not json_response(ctx, "POST", "/api/push/validate", subscription)["known"],
                    "解除订阅后验证接口返回未知")


def run(ctx):
    note_id = None
    with ctx.case("event-subscribe-broadcast"):
        _bootstrap(ctx)
        note_id = _event_case(ctx)
    with ctx.case("push-state-read"):
        _push_case(ctx, note_id)
