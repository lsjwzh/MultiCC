"""Behavior checks shared by distribution entry points."""

import re
from pathlib import Path

from harness import file_tail, sha256
from wire import json_response, native_header


def wait_health(ctx, product, port):
    def ready():
        if product.child.poll() is not None:
            raise AssertionError(f"{product.name} exited {product.child.returncode}: {file_tail(product.log)}")
        try:
            response = ctx.http("GET", "/readyz", port=port, auth=False, readiness=True, timeout=1)
            return response.status == 200 and response.json().get("status") == "ready"
        except (OSError, ValueError):
            return False

    ctx.wait(ready, f"{product.name} Rust backend health", timeout=35, unavailable=True)


def gateway_child(ctx, product, package):
    candidates = [path.resolve() for path in package.rglob("multicc-gateway") if path.is_file()]
    ctx.require(bool(candidates) and all(native_header(path) for path in candidates),
                "packaged gateway candidates are native executables")

    def find():
        for row in product.observed.copy().values():
            command = row["args"]
            for path in candidates:
                if command.startswith(f"{path} serve ") or command.startswith(f'"{path}" serve '):
                    return {"executable": str(path), **row}
        return None

    row = ctx.wait(find, f"{product.name} launch of packaged Rust executable", timeout=8)
    ctx.require(not re.search(r"(?<!\S)--node(?:[=\s]|$)|server\.js", row["args"]),
                "normal packaged launch supplies neither Node nor a service script")
    digest = sha256(Path(row["executable"]))
    ctx.require(digest == ctx.config["gatewayHash"], "package launches the exact candidate gateway")
    ctx.event("packaged-rust-backend", evidence=True, process=row, sha256=digest)
    product.validate()
    return row


def service_roundtrip(ctx, port, *, create=True):
    route = "/api/service-routes/acceptance"
    origin = {"Origin": f"http://127.0.0.1:{port}"}
    if create:
        result = json_response(ctx, "PUT", route,
                               {"target": "http://127.0.0.1:65534", "access": "private", "enabled": True},
                               port=port, headers=origin)
        ctx.require(result.get("name") == "acceptance" and result.get("access") == "private",
                    "packaged backend stored a private route")
    data = json_response(ctx, "GET", "/api/service-routes", port=port)
    rows = data.get("routes") if isinstance(data, dict) else data
    ctx.require(isinstance(rows, list) and any(
        row.get("name") == "acceptance" and row.get("target") == "http://127.0.0.1:65534"
        for row in rows), "same route and target are returned by the packaged backend")
