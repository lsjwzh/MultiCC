"""Exercise plugin installation and the single resident owner through the Rust gateway."""

import base64
import hashlib
import io
import json
import os
import signal
import zipfile

from wire import json_response

PLUGIN = "acceptance-resident"
CATALOG = "/api/plugins/catalog"
BASE = f"/api/plugins/{PLUGIN}"
# RFC 8032 test key. Trust is scoped to the isolated catalog's loopback origin.
SEED = "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60"
PUBLIC = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"


def archive(version, *, hostile=False):
    script = r"""#!/bin/sh
[ "$1" = serve ] || exit 37
printf '%s\n' '{"event":"hello","version":"VERSION"}'
printf '%s\n' '{"event":"alert","key":"fixture-alert","title":"acceptance"}'
while IFS= read -r line; do
    serial=${line##*'"id":'}
    serial=${serial%\}}
    printf '{"id":%s,"ok":true,"data":{"version":"VERSION"}}\n' "$serial"
done
""".replace("VERSION", version)
    manifest = {"id": PLUGIN, "version": version, "commands": ["echo"],
                "engine": {"type": "command", "binary": "fixture", "resident": True},
                "ui": "ui/index.html"}
    out = io.BytesIO()
    with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as z:
        z.writestr("plugin.json", json.dumps(manifest))
        z.writestr("fixture", script)
        z.writestr("ui/index.html", f"<main>version {version}</main>")
        z.writestr("ui/app.js", f"/* version {version} */")
        z.writestr("private.txt", "fixture private file")
        if hostile:
            z.writestr("../escaped.txt", "outside the package")
    return out.getvalue()


def sign_fixture(message):
    """RFC 8032 test-key signing keeps the loopback fixture dependency-free."""
    prime = 2 ** 255 - 19
    order = 2 ** 252 + 27742317777372353535851937790883648493
    curve = -121665 * pow(121666, -1, prime) % prime
    base = (15112221349535400772501151409588531511454012693041857206046113283949847762202,
            46316835694926478169428394003475163141307993866256225615783033603165251855960)

    def add(left, right):
        x1, y1 = left
        x2, y2 = right
        factor = curve * x1 * x2 * y1 * y2 % prime
        x = (x1 * y2 + x2 * y1) * pow(1 + factor, -1, prime) % prime
        y = (y1 * y2 + x1 * x2) * pow(1 - factor, -1, prime) % prime
        return x, y

    def base_multiple(scalar):
        result, point = (0, 1), base
        while scalar:
            if scalar & 1:
                result = add(result, point)
            point = add(point, point)
            scalar >>= 1
        x, y = result
        return (y | ((x & 1) << 255)).to_bytes(32, "little")

    expanded = hashlib.sha512(bytes.fromhex(SEED)).digest()
    private = (int.from_bytes(expanded[:32], "little") & ((1 << 254) - 8)) | (1 << 254)
    nonce = int.from_bytes(hashlib.sha512(expanded[32:] + message).digest(), "little") % order
    prefix = base_multiple(nonce)
    challenge = hashlib.sha512(prefix + bytes.fromhex(PUBLIC) + message).digest()
    scalar = (nonce + int.from_bytes(challenge, "little") * private) % order
    return prefix + scalar.to_bytes(32, "little")


def signed_index(url, target, version, sequence, payload, *, wrong_digest=False):
    body = json.dumps({
        "schema": 1, "updatedAt": f"2026-01-{sequence:02}T00:00:00Z", "plugins": [{
            "id": PLUGIN, "name": "Acceptance resident", "distribution": "optional",
            "latest": version, "releases": [{"version": version, "requires": {"pluginApi": 2},
                "assets": {target: {"url": url + "/package.zip", "size": len(payload),
                    "sha256": "0" * 64 if wrong_digest else hashlib.sha256(payload).hexdigest()}}}],
        }],
    }).encode()
    signature = base64.b64encode(sign_fixture(body)).decode()
    return {"/index.json": body,
            "/index.json.sig": json.dumps({"keyId": "local", "signature": signature}).encode(),
            "/package.zip": payload}


def row(payload):
    return next((entry for entry in payload["plugins"] if entry["id"] == PLUGIN), None)


def channel(ctx):
    return row(json_response(ctx, "GET", "/api/channels"))


def ready(ctx, *, previous=None, version=None):
    def running():
        item = channel(ctx)
        if (item and item["ready"] and item["running"] and item["pid"] != previous
                and (version is None or item["version"] == version)
                and any(alert["key"] == "fixture-alert" for alert in item["alerts"])):
            return item
        return None
    return ctx.wait(running, "resident owner observes a new ready process and its alert", timeout=12)


def gone(ctx, pid):
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return
    ctx.require(False, f"previous resident PID {pid} was reaped")


def run(ctx):
    assets = {}

    def serve(request):
        payload = assets.get(request.path)
        if payload is None:
            request.send_error(404)
            return
        request.send_response(200)
        request.send_header("Content-Length", str(len(payload)))
        request.end_headers()
        request.wfile.write(payload)

    with ctx.fixture(serve) as url:
        with ctx.case("plugin-install-verify"):
            local_key = base64.b64encode(bytes.fromhex("302a300506032b6570032100" + PUBLIC)).decode()
            ctx.gateway(env={"MULTICC_PLUGIN_CATALOG_URL": url + "/index.json",
                             "MULTICC_PLUGIN_CATALOG_LOCAL_KEY": local_key,
                             "MULTICC_PLUGIN_CATALOG_OFFLINE": "1"})
            catalog = json_response(ctx, "GET", CATALOG)
            host = catalog["host"]
            target = f"{host['os']}-{host['arch']}"
            plugins = ctx.state / "plugins"
            current = plugins / PLUGIN
            previous = plugins / ".previous" / PLUGIN

            def offer(version, sequence, **options):
                bundle = archive(version, hostile=options.get("hostile", False))
                assets.update(signed_index(url, target, version, sequence, bundle,
                                           wrong_digest=options.get("wrong_digest", False)))
                loaded = json_response(ctx, "POST", CATALOG + "/refresh", {})
                ctx.require(loaded["catalog"]["available"] and loaded["catalog"]["source"] == url + "/index.json",
                            "gateway verified and selected the signed loopback catalog")
                return row(loaded)

            ctx.require(offer("1.0.0", 1, wrong_digest=True)["state"] == "installable",
                        "catalog selects the compatible asset")
            refused = json_response(ctx, "POST", BASE + "/install", {}, status=502)
            ctx.require(refused["code"] == "checksum" and not current.exists(), "bad digest leaves no install")
            offer("1.0.0", 2, hostile=True)
            refused = json_response(ctx, "POST", BASE + "/install", {}, status=422)
            ctx.require(refused["code"] == "package" and not current.exists() and
                        not any((plugins / ".staging").iterdir()), "unsafe ZIP leaves no plugin or staging residue")

            offer("1.0.0", 3)
            requests = [
                ({"Origin": "https://example.invalid"}, True, "crossOrigin"),
                ({"X-Forwarded-For": "203.0.113.101"}, True, "localOnly"),
                ({"Host": "remote.example.invalid"}, False, "AUTH_REQUIRED"),
            ]
            for headers, auth, code in requests:
                refused = json_response(ctx, "POST", BASE + "/install", {}, headers=headers, auth=auth, status=403)
                ctx.require(refused["code"] == code and not current.exists(), f"{code} refuses installation")
            refused = json_response(ctx, "POST", "/api/plugins/%2e%2e/install", {}, status=400)
            ctx.require(refused["code"] == "invalidId", "encoded parent plugin id is refused")

            installed = json_response(ctx, "POST", BASE + "/install",
                                      {"version": "99.0.0", "url": "https://example.invalid/wrong"},
                                      headers={"Origin": f"http://127.0.0.1:{ctx.port}"})
            ctx.require(installed["ok"] and installed["result"]["version"] == "1.0.0" and
                        row(installed)["local"]["source"] == "user", "the signed asset alone selects the install")
            ctx.require(row(json_response(ctx, "GET", "/api/plugins"))["version"] == "1.0.0",
                        "plugin list sees the user installation")
            first = ready(ctx, version="1.0.0")
            offer("1.1.0", 4, wrong_digest=True)
            refused = json_response(ctx, "POST", BASE + "/install", {}, status=502)
            ctx.require(refused["code"] == "checksum" and channel(ctx)["pid"] == first["pid"] and
                        row(json_response(ctx, "GET", "/api/plugins"))["version"] == "1.0.0",
                        "rejected update leaves the current version and resident PID in place")
            ctx.require(offer("1.1.0", 5)["state"] == "update", "catalog reports a newer compatible release")
            result = json_response(ctx, "POST", BASE + "/install", {})
            ctx.require(result["result"]["replaced"] == "1.0.0" and row(result)["rollbackVersion"] == "1.0.0"
                        and previous.is_dir(), "update keeps the previous version")
            second = ready(ctx, previous=first["pid"], version="1.1.0")
            gone(ctx, first["pid"])
            rolled_back = json_response(ctx, "POST", BASE + "/rollback", {})
            ctx.require(rolled_back["result"]["version"] == "1.0.0" and row(rolled_back)["rollbackVersion"] == "1.1.0",
                        "rollback swaps current and previous versions")
            ready(ctx, previous=second["pid"], version="1.0.0")
            gone(ctx, second["pid"])
            page = ctx.http("GET", f"/plugins/{PLUGIN}/ui/index.html")
            static = ctx.http("GET", f"/plugins/{PLUGIN}/ui/app.js", auth=False)
            private = ctx.http("GET", f"/plugins/{PLUGIN}/private.txt")
            outside = ctx.http("GET", f"/plugins/{PLUGIN}/ui/%2e%2e/private.txt")
            ctx.require(page.status == 200 and "version 1.0.0" in page.text and static.status == 200
                        and private.status == 403 and outside.status == 400, "plugin UI preserves the static and containment boundaries")

        with ctx.case("plugin-start-stop"):
            first = ready(ctx)
            echo = json_response(ctx, "POST", BASE + "/run", {"command": "echo", "input": {"ok": True}})
            ctx.require(echo["version"] == "1.0.0", "run uses the existing resident process RPC")
            json_response(ctx, "POST", BASE + "/run", {"command": "undeclared"}, status=400)
            os.kill(first["pid"], signal.SIGTERM)
            recovered = ready(ctx, previous=first["pid"], version="1.0.0")
            ctx.require(recovered["restarts"] >= 1 and recovered["lastExit"]["at"],
                        "unexpected exit records the failure and restarts the resident")
            gone(ctx, first["pid"])
            json_response(ctx, "POST", BASE + "/stop", {})
            stopped = channel(ctx)
            ctx.require(stopped and not stopped["running"] and not stopped["enabled"], "public stop drains the resident")
            gone(ctx, recovered["pid"])

            ctx.restart()
            stopped = channel(ctx)
            ctx.require(stopped and not stopped["running"] and not stopped["enabled"],
                        "explicit stop persists across daemon restart")
            ctx.require(row(json_response(ctx, "GET", CATALOG))["latest"] == "1.1.0",
                        "the verified catalog cache survives restart")
            json_response(ctx, "POST", BASE + "/start", {})
            started = ready(ctx, previous=recovered["pid"])
            json_response(ctx, "POST", BASE + "/restart", {})
            replaced = ready(ctx, previous=started["pid"])
            gone(ctx, started["pid"])

            ctx.restart()
            restarted = ready(ctx, previous=replaced["pid"])
            gone(ctx, replaced["pid"])
            runtime_data = ctx.state / "plugins-data" / PLUGIN
            runtime_data.mkdir(parents=True, exist_ok=True)
            (runtime_data / "marker").write_text("keep", encoding="utf-8")
            removed = json_response(ctx, "POST", BASE + "/uninstall", {})
            ctx.require(removed["ok"] and row(removed)["state"] == "installable" and not current.exists()
                        and not previous.exists() and channel(ctx) is None and (runtime_data / "marker").exists(),
                        "uninstall stops the process and removes versions while preserving plugin data")
            gone(ctx, restarted["pid"])
