from pathlib import Path
import shlex
import socket
import sys
from urllib.parse import urlencode

from harness import loopback_port, processes


def run(ctx):
    ctx.gateway()
    payload = b"multicc-artifact\x00sample"
    with ctx.case("artifact-transfer"):
        root = ctx.state / "artifacts" / "sample"
        root.mkdir(parents=True, exist_ok=True)
        (root / "data.bin").write_bytes(payload)
        url = "/artifacts/sample/data.bin?download=1"
        response = ctx.http("GET", url)
        ctx.require(response.status == 200 and response.content == payload, "完整下载字节相同")
        chunk = ctx.http("GET", url, headers={"Range": "bytes=2-5"})
        ctx.require(chunk.status == 206 and chunk.content == payload[2:6], "分段下载返回指定字节")

    with ctx.case("service-start-download-stop"):
        hits = []

        def serve(request):
            hits.append(request.path)
            request.send_response(200)
            request.end_headers()
            request.wfile.write(payload)

        with ctx.fixture(serve) as target:
            route = "/api/service-routes/sample"
            public = {"target": target, "access": "public"}
            ctx.require(ctx.http("PUT", route, public).status == 400, "拒绝未确认公开访问")
            added = ctx.http("PUT", route, dict(public, acknowledgePublicRisk=True))
            ctx.require(added.status == 200 and added.json()["name"] == "sample", "注册临时服务")
            fetched = ctx.http("GET", "/services/sample/data.bin", auth=False)
            ctx.require(fetched.status == 200 and fetched.content == payload and hits == ["/data.bin"],
                        "公开下载经过注册的回环服务")
            ctx.require(ctx.http("DELETE", route).json()["ok"], "撤销服务路由")
            routes = ctx.http("GET", "/api/service-routes").json()
            ctx.require("sample" not in str(routes), "服务已从列表移除")

    with ctx.case("upload-download-roundtrip", covers=["artifact-transfer"]):
        body = (b'--upload-proof\r\nContent-Disposition: form-data; name="file"; filename="proof.bin"\r\n'
                b'Content-Type: application/octet-stream\r\n\r\n' + payload + b'\r\n--upload-proof--\r\n')
        upload = ctx.http("POST", "/api/upload", body, headers={
            "Content-Type": "multipart/form-data; boundary=upload-proof"})
        ctx.require(upload.status == 200 and upload.json()["name"] == "proof.bin", "上传接口接收指定文件")
        saved = Path(upload.json()["path"]).resolve()
        ctx.require(saved.parent == ctx.tmp.resolve() and saved.read_bytes() == payload,
                    "上传回执指向隔离临时目录内的真实文件")
        downloaded = ctx.http("GET", "/api/download?" + urlencode({"path": str(saved)}))
        ctx.require(downloaded.status == 200 and downloaded.content == payload, "从上传回执路径下载原始字节")

    with ctx.case("registered-service-process", covers=["service-start-download-stop"]):
        port = loopback_port()
        script = ctx.work / "managed_service.py"
        script.write_text('''import os
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
import signal
import sys

class Service(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path != "/proof":
            self.send_error(404)
            return
        self.send_response(200)
        self.end_headers()
        self.wfile.write(str(os.getpid()).encode())

signal.alarm(45)
with HTTPServer(("127.0.0.1", int(sys.argv[1])), Service) as server:
    Path("service.pid").write_text(str(os.getpid()))
    server.serve_forever()
''')
        registry = "/api/docs-registry"
        added = ctx.http("POST", registry, {
            "title": "Managed acceptance service", "kind": "service", "port": port,
            "url": f"http://127.0.0.1:{port}/proof", "cwd": str(ctx.work),
            "startCmd": "exec " + shlex.join([sys.executable, str(script), str(port)]),
        })
        ctx.require(added.status == 201 and added.json()["kind"] == "service", "登记临时服务及启动命令")
        url = registry + "/" + added.json()["id"]
        started = ctx.http("POST", url + "/start", {})
        ctx.require(started.status == 200 and started.json()["pidSource"] == "spawned",
                    "服务管理器创建并记录子进程")
        pid = started.json()["pid"]
        try:
            marker = ctx.work / "service.pid"
            ctx.wait(lambda: marker.exists() and marker.read_text() == str(pid), "被管服务绑定回环端口")
            row = processes().get(pid)
            ctx.require(row and str(script) in row["args"], "PID 对应实际的临时 Python 服务")
            response = ctx.http("GET", "/proof", port=port, auth=False)
            ctx.require(response.status == 200 and response.text == str(pid), "收到同一进程提供的响应")
        finally:
            stopped = ctx.http("POST", url + "/stop", {})
        ctx.require(stopped.status == 200 and stopped.json()["pid"] is None and stopped.json()["status"] == "down",
                    "停止接口清除登记 PID")
        ctx.wait(lambda: pid not in processes(), "等待被管子进程退出")
        with socket.socket() as probe:
            probe.settimeout(1)
            ctx.require(probe.connect_ex(("127.0.0.1", port)) != 0, "服务停止后端口已关闭")
        ctx.require(ctx.http("POST", url + "/stop", {}).status == 409, "重复停止返回未运行状态")
        ctx.require(ctx.http("DELETE", url).json()["ok"], "清理已停止的登记记录")
