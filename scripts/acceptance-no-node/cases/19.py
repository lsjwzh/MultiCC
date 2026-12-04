"""Document registry, native notes and memory persistence in a clean data root."""

import json
import shlex
import socket
import sys
from urllib.parse import quote, urlencode

from harness import loopback_port, processes
from wire import json_response, write_json


REGISTRY = "/api/docs-registry"
MEMORY_FILE = "/api/memory/file"
PROJECT = "19-project"
OTHER_PROJECT = "19-other-project"
OWNER = "19-owner"
PEER = "19-peer"
SAME_TASK = "19-same-task"
OUTSIDE = "19-outside"
SLOT = "19-internal-slot"
TASK = "fixture-task"
REMOTE = {"Host": "remote.example.invalid"}

SERVICE = """\
from http.server import BaseHTTPRequestHandler, HTTPServer
import os
import signal
import sys

class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path != "/proof":
            self.send_error(404)
            return
        body = b"19 registry HTTP proof"
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

signal.alarm(75)
with HTTPServer(("127.0.0.1", int(sys.argv[1])), Handler) as server:
    print(f"19-service-ready {os.getpid()}", flush=True)
    server.serve_forever()
"""


def _seed(ctx):
    other = ctx.root / "19-work"
    other.mkdir()
    write_json(ctx.state / "directories.json", [
        {"id": PROJECT, "name": "19 fixture", "path": str(ctx.work)},
        {"id": OTHER_PROJECT, "name": "19 outside", "path": str(other)},
    ])
    rows = (
        (OWNER, PROJECT, TASK, ctx.work),
        (PEER, PROJECT, "19-task-b", ctx.work),
        (SAME_TASK, PROJECT, TASK, ctx.work),
        (OUTSIDE, OTHER_PROJECT, TASK, other),
        (SLOT, PROJECT, TASK, ctx.work),
    )
    write_json(ctx.state / "sessions.json", [
        {"id": ident, "label": ident, "dirId": project, "taskBoundTaskId": task,
         "cwd": str(cwd), "kind": "chat", "cli": "claude", "taskExecutionSlot": ident == SLOT}
        for ident, project, task, cwd in rows
    ])


def _session(session, tail):
    return f"/api/sessions/{session}/{tail}"


def _entry(ctx, ident, *, present=True, url=None):
    rows = json_response(ctx, "GET", REGISTRY)
    ctx.require(isinstance(rows, list), "文档登记列表直接返回 JSON 数组")
    matches = [row for row in rows if row.get("id") == ident or (url is not None and row.get("url") == url)]
    ctx.require(len(matches) == int(present) and (not present or matches[0].get("id") == ident),
                "文档登记列表中的指定 ID 或 URL 唯一或已删除")
    return matches[0] if present else None


def _notes(ctx, session):
    notes = json_response(ctx, "GET", _session(session, "notes"))
    ctx.require(isinstance(notes, list), "会话笔记列表返回 JSON 数组")
    return notes


def _remote_denied(ctx, method, route, body=None):
    denied = json_response(ctx, method, route, body, headers=REMOTE, auth=False, status=403)
    ctx.require(denied.get("code") == "AUTH_REQUIRED", f"正式 {method} {route} 拒绝未授权的远端请求")


def _check_docs_and_notes(ctx):
    payload = {"kind": "page", "title": "19 original document", "url": "/docs/acceptance",
               "dir": str(ctx.work)}
    added = json_response(ctx, "POST", REGISTRY, payload, status=201)
    ident = added["id"]
    ctx.require(bool(ident) and all(added.get(key) == value for key, value in payload.items()),
                "新登记返回直接可读的文档记录")
    other_dir = str(ctx.root / "19-work")
    updated = json_response(ctx, "POST", REGISTRY, {
        "kind": "file", "title": "19 updated document", "url": f" {payload['url']} ", "dir": other_dir,
    })
    ctx.require(updated.get("id") == ident and updated.get("title") == "19 updated document"
                and updated.get("kind") == "file" and updated.get("dir") == other_dir
                and updated.get("url") == payload["url"]
                and updated.get("createdAt") == added.get("createdAt"),
                "仅按归一化 URL 更新原记录，即使 kind 和目录发生变更")
    route = f"{REGISTRY}/{quote(ident, safe='')}"
    patched = json_response(ctx, "PATCH", route, {"title": "19 patched document"})
    ctx.require(patched.get("id") == ident and patched.get("title") == "19 patched document"
                and patched.get("url") == payload["url"],
                "PATCH 写入标题并保留原记录身份和 URL")

    memo = f"/api/directories/{PROJECT}/memo"
    other_memo = f"/api/directories/{OTHER_PROJECT}/memo"
    memo_text = "# 19 项目备忘\n第二行  \n"
    empty = json_response(ctx, "GET", memo)
    ctx.require(empty.get("exists") is False and empty.get("text") == "", "新工作区的备忘录为空")
    wrote = json_response(ctx, "PUT", memo, {"text": memo_text})
    memo_file = ctx.state / "memories" / PROJECT / "memo.md"
    ctx.require(wrote.get("path") == str(memo_file) and wrote.get("mtime", 0) > 0
                and memo_file.read_bytes() == memo_text.encode(),
                "工作区备忘录以完整 UTF-8 字节写入隔离记忆根目录")

    notes = _session(OWNER, "notes")
    note_text = "19 笔记第一行\n第二行"
    note = json_response(ctx, "POST", notes, {"toSessionId": PEER, "body": note_text})
    ctx.require(bool(note.get("id")) and note.get("fromSessionId") == OWNER
                and note.get("toSessionId") == PEER and note.get("dirId") == PROJECT
                and note.get("body") == note_text and note.get("delivered") is False,
                "生产笔记接口返回发送者、接收者和未交付正文")
    json_response(ctx, "POST", notes, {"toSessionId": OUTSIDE, "body": "19 outside note"}, status=400)
    json_response(ctx, "POST", notes, {"toSessionId": SLOT, "body": "19 slot note"}, status=404)
    _remote_denied(ctx, "GET", REGISTRY)
    _remote_denied(ctx, "GET", notes)

    ctx.restart()
    restored = _entry(ctx, ident, url=payload["url"])
    ctx.require(restored.get("title") == patched["title"] and restored.get("dir") == other_dir,
                "重启后可按原 ID 查到修改后的文档")
    readback = json_response(ctx, "GET", memo)
    ctx.require(readback.get("exists") is True and readback.get("text") == memo_text
                and json_response(ctx, "GET", other_memo).get("exists") is False,
                "重启后备忘录完整读回且另一工作区保持独立")
    ctx.require(_notes(ctx, OWNER) == _notes(ctx, PEER) == [note]
                and _notes(ctx, SAME_TASK) == _notes(ctx, OUTSIDE) == [],
                "重启后只有笔记发送者与接收者能读回同一条笔记")
    events = json_response(ctx, "GET", f"/api/directories/{PROJECT}/events")["events"]
    recorded = [event for event in events if event.get("type") == "note"]
    ctx.require(len(recorded) == 1 and recorded[0].get("sessionId") == OWNER
                and PEER in recorded[0].get("detail", ""),
                "工作区事件持久记录这条笔记的发送者和接收者")

    removed = json_response(ctx, "DELETE", route)
    ctx.require(removed.get("ok") is True and removed.get("removed", {}).get("id") == ident
                and removed["removed"].get("title") == patched["title"],
                "生产删除接口返回已删除的文档记录")
    ctx.restart()
    _entry(ctx, ident, present=False, url=payload["url"])


def _port_closed(port):
    try:
        with socket.create_connection(("127.0.0.1", port), timeout=0.25):
            return False
    except ConnectionRefusedError:
        return True


def _saved_entry(ctx, ident):
    file = ctx.state / "docs_registry.json"
    rows = json.loads(file.read_text(encoding="utf-8"))
    matches = [row for row in rows if row.get("id") == ident]
    ctx.require(len(matches) == 1, "数据根目录持久化了唯一的服务登记")
    return matches[0]


def _check_service(ctx):
    port = loopback_port()
    url = f"http://127.0.0.1:{port}"
    script = ctx.root / "19-registry-service.py"
    script.write_text(SERVICE, encoding="utf-8")
    command = "exec " + shlex.join([sys.executable, str(script), str(port)])
    service = json_response(ctx, "POST", REGISTRY, {
        "kind": "service", "title": "19 registry HTTP service", "url": url,
        "cwd": str(ctx.work), "port": port, "startCmd": command,
    }, status=201)
    ident = service["id"]
    ctx.require(bool(ident) and service.get("kind") == "service" and service.get("port") == port
                and service.get("cwd") == str(ctx.work) and service.get("startCmd") == command,
                "登记保存真实服务的地址、端口、工作目录和完整启动命令")
    route = f"{REGISTRY}/{quote(ident, safe='')}"
    started = json_response(ctx, "POST", f"{route}/start", {})
    pid = started.get("pid")
    try:
        ctx.require(type(pid) is int and pid > 1 and started.get("pidSource") == "spawned"
                    and started.get("status") == "starting",
                    "生产 start 启动了带真实 PID 的受管进程")

        def state(expected):
            row = _entry(ctx, ident)
            return row if row.get("status") == expected else None

        up = ctx.wait(lambda: state("up"), "文档登记探针观察到服务 up", timeout=38, interval=0.3)
        proof = ctx.http("GET", "/proof", port=port, auth=False)
        process = processes().get(pid)
        ctx.require(proof.status == 200 and proof.content == b"19 registry HTTP proof"
                    and process is not None and str(script) in process["args"]
                    and process["group"] == pid and process["parent"] == ctx.current_gateway.child.pid
                    and up.get("pid") == pid,
                    "登记的 PID 和端口对应实际可请求的 HTTP 子进程")
        log = ctx.http("GET", f"{route}/log")
        content_type = next((value for key, value in log.headers.items() if key.lower() == "content-type"), "")
        ctx.require(log.status == 200 and content_type.split(";", 1)[0] == "text/plain"
                    and f"19-service-ready {pid}" in log.text,
                    "日志接口返回同一子进程写出的就绪日志")
        saved_up = _saved_entry(ctx, ident)
        last_up = saved_up.get("lastUpAt")
        last_check = saved_up.get("lastCheckAt")
        ctx.require(isinstance(last_up, str) and bool(last_up) and isinstance(last_check, str)
                    and last_check >= last_up and saved_up.get("status") == "up",
                    "docs_registry.json 持久记录成功探测和最近检查的时间")
    finally:
        stopped = json_response(ctx, "POST", f"{route}/stop", {})
        ctx.require(stopped.get("status") == "down" and stopped.get("pid") is None,
                    "生产 stop 关闭服务并清空 PID")

    ctx.wait(lambda: _port_closed(port) and pid not in processes(), "服务进程退出且监听端口关闭")
    ctx.wait(lambda: state("down"), "文档登记探针观察到服务 down")
    saved_down = _saved_entry(ctx, ident)
    ctx.require(saved_down.get("status") == "down" and saved_down["lastUpAt"] >= last_up
                and saved_down["lastCheckAt"] >= saved_down["lastUpAt"],
                "服务停止后，磁盘登记保留最近一次成功探测和检查记录")
    ctx.restart()
    restored = _entry(ctx, ident)
    saved_again = _saved_entry(ctx, ident)
    ctx.require(restored.get("status") == "down" and restored.get("pid") is None
                and saved_again["lastUpAt"] == saved_down["lastUpAt"]
                and saved_again["lastCheckAt"] >= saved_down["lastCheckAt"],
                "重启后读到停止状态，数据根保留 lastUpAt 和 lastCheckAt")


def _memory_file(rel):
    return f"{MEMORY_FILE}?{urlencode({'rel': rel})}"


def _memory_files(ctx, session):
    view = json_response(ctx, "GET", _session(session, "memory"))
    scopes = ("own", "shared", "task")
    ctx.require(all(isinstance(view[scope].get("dir"), str) and isinstance(view[scope].get("files"), list)
                    for scope in scopes),
                "会话记忆返回各作用域的目录及文件列表")
    return {
        scope: {file["name"]: file["content"] for file in view[scope]["files"]}
        for scope in scopes
    }


def _action(ctx, session, scope, action, **data):
    result = json_response(ctx, "POST", _session(session, "memory/action"),
                           {"scope": scope, "action": action, **data})
    ctx.require(result.get("ok") is True, f"生产 memory/action 应用 {scope} 作用域的 {action}")


def _check_browser_boundaries(ctx, root):
    protected = b"19 protected outside bytes\n"
    outside = ctx.state / "19-outside-memory"
    outside.mkdir()
    escape = outside / "19-escape.md"
    escape.write_bytes(protected)
    directory_alias = root / "19-directory-link"
    leaf_alias = root / "19-file-link.md"
    directory_alias.symlink_to(outside, target_is_directory=True)
    leaf_alias.symlink_to(escape)
    for rel in (f"../{outside.name}/{escape.name}", f"{directory_alias.name}/{escape.name}", leaf_alias.name):
        json_response(ctx, "GET", _memory_file(rel), status=400)
        json_response(ctx, "PUT", MEMORY_FILE, {"rel": rel, "content": "unexpected write"}, status=400)
        json_response(ctx, "DELETE", _memory_file(rel), status=400)
    ctx.require(escape.read_bytes() == protected and directory_alias.is_symlink() and leaf_alias.is_symlink(),
                "相对路径及出根别名的读写删除均被拒绝，目标和别名保持原样")

    employee = "_employees/19-fixture/MEMORY.md"
    file = root / employee
    file.parent.mkdir(parents=True)
    file.write_bytes(protected)
    denied_write = json_response(ctx, "PUT", MEMORY_FILE, {"rel": employee, "content": "unexpected write"},
                                 status=403)
    denied_delete = json_response(ctx, "DELETE", _memory_file(employee), status=403)
    ctx.require(denied_write.get("code") == denied_delete.get("code") == "employee_memory_protected"
                and file.read_bytes() == protected,
                "浏览器写入和删除均无法修改受保护的员工记忆")


def _check_memory(ctx):
    root = ctx.state / "memories"
    name, text = "19-proof.md", "# 隔离记忆\n逐字节保存  \n"
    path = root / name
    wrote = json_response(ctx, "PUT", MEMORY_FILE, {"rel": name, "content": text})
    ctx.require(wrote.get("ok") is True and wrote.get("path") == str(path) and path.read_bytes() == text.encode(),
                "记忆文件接口按原始字节保存文件到隔离根目录")
    _remote_denied(ctx, "GET", _memory_file(name))
    _remote_denied(ctx, "PUT", MEMORY_FILE, {"rel": name, "content": "unexpected remote write"})
    _check_browser_boundaries(ctx, root)

    own_name, shared_name = "19-own.md", "19-shared.md"
    own = _session(OWNER, "memory")
    json_response(ctx, "PUT", own, {"scope": "own", "name": own_name, "content": text})
    json_response(ctx, "PUT", own, {"scope": "shared", "name": shared_name, "content": text})
    shared, old, task = "19-shared-memory-fact", "19-original-task-fact", "19-updated-task-fact"
    other_task = "19-other-project-task-fact"
    _action(ctx, OWNER, "shared", "add", content=shared)
    _action(ctx, PEER, "task", "add", taskId=TASK, content=old)
    _action(ctx, PEER, "task", "replace", taskId=TASK, oldText=old, content=task)
    _action(ctx, OUTSIDE, "task", "add", taskId=TASK, content=other_task)

    ctx.restart()
    readback = json_response(ctx, "GET", _memory_file(name))
    ctx.require(readback.get("content") == text and readback.get("rel") == name
                and readback.get("path") == str(path) and path.read_bytes() == text.encode(),
                "重启后通过生产接口完整读回相同记忆文件")
    views = {session: _memory_files(ctx, session) for session in (OWNER, PEER, SAME_TASK, OUTSIDE)}
    ctx.require(views[OWNER]["own"].get(own_name) == text and own_name not in views[PEER]["own"],
                "会话私有文件对同目录另一会话不可见")
    for session, view in views.items():
        shared_text = view["shared"].get("MEMORY.md", "")
        task_text = view["task"].get("MEMORY.md", "")
        same_project = session != OUTSIDE
        ctx.require((shared in shared_text) == same_project and task not in shared_text
                    and view["shared"].get(shared_name) == (text if same_project else None),
                    f"{session} 仅在项目相同时读到 shared 记忆")
        ctx.require((task in task_text) == (session in (OWNER, SAME_TASK))
                    and (other_task in task_text) == (session == OUTSIDE)
                    and old not in task_text and shared not in task_text,
                    f"{session} 仅在项目和任务均相同时读到 task 记忆")
    task_path = _memory_file(f"{PROJECT}/tasks/{TASK}/MEMORY.md")
    other_path = _memory_file(f"{OTHER_PROJECT}/tasks/{TASK}/MEMORY.md")
    ctx.require(json_response(ctx, "GET", task_path)["content"] == views[OWNER]["task"]["MEMORY.md"]
                and json_response(ctx, "GET", other_path)["content"] == views[OUTSIDE]["task"]["MEMORY.md"],
                "浏览器读回显式同名任务在两个项目根下各自的记忆字节")

    removed = json_response(ctx, "DELETE", _memory_file(name))
    ctx.require(removed.get("ok") is True and not path.exists(), "记忆文件删除请求移除了实际文件")
    json_response(ctx, "DELETE", own, {"scope": "own", "name": own_name})
    json_response(ctx, "DELETE", own, {"scope": "shared", "name": shared_name})
    _action(ctx, OWNER, "shared", "remove", oldText=shared)
    _action(ctx, OWNER, "task", "remove", taskId=TASK, oldText=task)
    ctx.restart()
    json_response(ctx, "GET", _memory_file(name), status=404)
    shared_view = _memory_files(ctx, PEER)["shared"]
    ctx.require(own_name not in _memory_files(ctx, OWNER)["own"] and shared_name not in shared_view
                and shared not in shared_view.get("MEMORY.md", "")
                and task not in _memory_files(ctx, SAME_TASK)["task"].get("MEMORY.md", "")
                and json_response(ctx, "GET", other_path)["content"] == views[OUTSIDE]["task"]["MEMORY.md"],
                "重启后各作用域读回持久删除的结果")


def run(ctx):
    _seed(ctx)
    with ctx.case("docs-notes-search"):
        ctx.gateway()
        _check_docs_and_notes(ctx)
    with ctx.case("docs-service-lifecycle"):
        ctx.gateway()
        _check_service(ctx)
    with ctx.case("memory-restart"):
        ctx.gateway()
        _check_memory(ctx)
