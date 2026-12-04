"""Check provider configuration, relay admission and quota on the standalone gateway."""

import base64
from contextlib import ExitStack
import json
from urllib.parse import quote, unquote, urlencode, urlsplit

from chat_scenarios import finish_cancel, turn
from wire import chat, json_response, mock_json, write_json


PROVIDERS = "/api/providers"
SHARES = "/api/provider-relay-shares"
REMOTE_HOST = "relay.example"
LENDER_HOST = "lender.fixture.invalid"
LENDER_PATH = "/claude-proxy/source/remote"
LENDER_MODELS = ("GET", LENDER_PATH + "/models")
LENDER_QUOTA = ("POST", LENDER_PATH + "/quota")
PROVIDER_KEY = "fixture-provider-key"
LENDER_KEY = "mcr1.abcdefghijklmnop.fixture-lender-token"
SHARE_SECRET = "fixture-relay-secret"
CONFIGURED_MODEL = "configured-only"
REMOTE_MODEL = "remote-model"
DIAGNOSTIC_KEY = "fixture-token"
OPENCODE_KEY = "fixture-only"
PRICING_TAG = '"fixture-v1"'
WRITE_COVERAGE = "provider-write-route"
RELAY_COVERAGE = "provider-relay-quota"


def provider_config(name, base_url, *, token=PROVIDER_KEY, model=CONFIGURED_MODEL):
    return {
        "appType": "claude", "name": name, "baseUrl": base_url, "authToken": token,
        "model": model, "apiFormat": "anthropic",
    }


def create_provider(ctx, config):
    provider = json_response(ctx, "POST", PROVIDERS, config)
    ctx.require(provider["ok"] is True and provider["appType"] == "claude"
                and isinstance(provider["id"], str) and bool(provider["id"]),
                "the gateway persisted a Claude provider with an ID")
    return quote(provider["id"], safe="")


def listed_provider(ctx, ident):
    catalog = ctx.http("GET", PROVIDERS + "?appType=claude&cli=claude&poll=1")
    ctx.require(catalog.status == 200 and PROVIDER_KEY not in catalog.text and LENDER_KEY not in catalog.text,
                "the provider list is readable and hides complete upstream credentials")
    values = catalog.json()
    rows = values if isinstance(values, list) else values["providers"]
    matches = [row for row in rows if quote(str(row["id"]), safe="") == ident]
    ctx.require(len(matches) == 1, "the catalog exposes one row for the saved provider ID")
    return matches[0]


def live_catalog_handler(request, calls):
    if (request.command, request.path) != ("GET", "/v1/models"):
        mock_json(request, {"error": "unknown fixture path"}, status=404)
        return
    authenticated = (request.headers.get("Authorization") == f"Bearer {PROVIDER_KEY}"
                     and request.headers.get("x-api-key") == PROVIDER_KEY)
    calls.append(authenticated)
    if not authenticated:
        mock_json(request, {"error": "fixture auth required"}, status=401)
        return
    mock_json(request, {"data": [{"id": "live-only", "display_name": "Fixture live"}]})


def check_provider_create(ctx, origin):
    config = provider_config("acceptance-line", origin + "/v1")
    path = ctx.state / "providers.json"
    denied = ctx.http("POST", PROVIDERS, config, auth=False, headers={"Host": REMOTE_HOST})
    ctx.require(denied.status == 403 and json.loads(path.read_bytes())["providers"] == [],
                "an unauthorized remote write adds no provider record")

    ident = create_provider(ctx, config)
    stored = json.loads(path.read_bytes())
    ctx.require(stored["version"] == 77 and len(stored["providers"]) == 1
                and quote(stored["providers"][0]["id"], safe="") == ident,
                "the create preserves the legacy provider document envelope")
    return ident


def check_provider_model_and_update(ctx, ident, calls):
    response = json_response(ctx, "GET", f"{PROVIDERS}/{ident}/models?refresh=1")
    ctx.require(response["source"] == "live" and response["cached"] is False
                and response["models"] == [{"model": "live-only", "label": "Fixture live"}]
                and calls == [True],
                "the live model came from one authenticated upstream request")
    updated = json_response(ctx, "PATCH", f"{PROVIDERS}/claude/{ident}", {"name": "changed-line"})
    ctx.require(updated["ok"] is True, "the provider update succeeds")
    ctx.restart()
    row = listed_provider(ctx, ident)
    ctx.require(row["name"] == "changed-line" and row["model"] == CONFIGURED_MODEL,
                "the updated name and configured model persist across gateway restart")


def share_credential(ctx, result):
    prefix, separator, encoded = result["code"].partition(".")
    ctx.require(result["ok"] is True and prefix == "mcrelay1" and separator and encoded,
                "the share API returns a product relay code")
    payload = base64.urlsafe_b64decode(encoded + "=" * (-len(encoded) % 4)).decode("utf-8")
    data = json.loads(payload)
    credential = data["authToken"]
    ctx.require(isinstance(credential, str) and credential.startswith("mcr1.")
                and credential != PROVIDER_KEY and PROVIDER_KEY not in payload
                and PROVIDER_KEY not in json.dumps(result["share"]),
                "the share credential differs from the original provider key")
    ctx.require(not {"tokenHash", "tokenSalt", "credentialSealed"} & result["share"].keys(),
                "the public share excludes private verifier and storage fields")
    return credential


def create_share(ctx, ident):
    created = json_response(ctx, "POST", f"{PROVIDERS}/claude/{ident}/relay-share", {
        "publicBaseUrl": "http://" + REMOTE_HOST, "token": SHARE_SECRET, "mode": "proxy",
    })
    share_id = created["share"]["id"]
    ctx.require(isinstance(share_id, str) and bool(share_id), "the scoped share has an ID")
    return share_id, share_credential(ctx, created)


def denied_relay_get(ctx, path, headers):
    response = ctx.http("GET", path, auth=False, headers=headers)
    location = next((value for key, value in response.headers.items() if key.lower() == "location"), "")
    ctx.require(response.status == 302 and urlsplit(location).path == "/login",
                "an unadmitted remote GET is redirected to login")


def check_share_lifecycle(ctx, ident):
    share_id, credential = create_share(ctx, ident)
    path = f"{SHARES}/{quote(share_id, safe='')}"
    copied = json_response(ctx, "GET", path + "/code")
    ctx.require(share_credential(ctx, copied) == credential, "copying the share returns the same credential")
    headers = {"Host": REMOTE_HOST, "Authorization": f"Bearer {credential}"}
    denied_relay_get(ctx, "/claude-proxy/wrong-id/remote/models", headers)
    models_path = f"/claude-proxy/{ident}/remote/models"
    remote = json_response(ctx, "GET", models_path, headers=headers, auth=False)
    ctx.require(remote["ok"] is True and remote["models"] == [CONFIGURED_MODEL],
                "only the addressed provider is accessible using the share credential")

    shares_path = SHARES + "?" + urlencode({"appType": "claude", "providerId": ident})
    shares = json_response(ctx, "GET", shares_path)["shares"]
    ctx.require(len(shares) == 1 and shares[0]["id"] == share_id and shares[0]["accessCount"] == 1,
                "only the successful scoped request increments access count")
    revoked = json_response(ctx, "DELETE", path)
    ctx.require(revoked["ok"] is True and revoked["share"]["id"] == share_id,
                "the share is revoked through the admin route")
    ctx.restart()
    denied_relay_get(ctx, models_path, headers)
    gone = json_response(ctx, "GET", path + "/code", status=410)
    ctx.require(gone["code"] == "revoked", "the revoked credential cannot be copied after restart")
    shares = json_response(ctx, "GET", shares_path)["shares"]
    ctx.require(len(shares) == 1 and shares[0]["id"] == share_id and bool(shares[0]["revokedAt"])
                and shares[0]["accessCount"] == 1, "revocation and access count persist across restart")


def lender_handler(request, state, calls):
    url = urlsplit(request.path)
    target = (request.command, url.path)
    if url.scheme != "http" or url.netloc != LENDER_HOST or target not in (LENDER_MODELS, LENDER_QUOTA):
        mock_json(request, {"error": "unknown proxy fixture target"}, status=404)
        return
    calls.append(target)
    if request.headers.get("Authorization") != f"Bearer {LENDER_KEY}":
        mock_json(request, {"error": "fixture bearer required"}, status=401)
        return
    if target == LENDER_QUOTA:
        mock_json(request, {"ok": True, "dto": {
            "kind": "balance", "available": True, "total": state["total"], "currency": "USD",
            "source": "fixture",
        }})
    elif state["models_ok"]:
        mock_json(request, {"ok": True, "appType": "claude", "models": [REMOTE_MODEL],
                            "preferredModel": REMOTE_MODEL, "revision": "fixture-r1"})
    else:
        mock_json(request, {"ok": False, "reason": "fixture catalogue failure"}, status=502)


def check_remote_quota(ctx, state, calls):
    ident = create_provider(ctx, provider_config("lender-line", f"http://{LENDER_HOST}{LENDER_PATH}",
                                                  token=LENDER_KEY))
    path = f"{PROVIDERS}/claude/{ident}"
    before = calls.count(LENDER_MODELS)
    sync = ctx.http("POST", path + "/relay-models/sync", {}, timeout=20)
    synced = sync.json()
    if (sync.status, synced.get("reason")) == (502, "relay_models_unavailable") and not calls:
        ctx.block("the outbound relay catalog could not reach the configured loopback HTTP proxy")
    ctx.require(sync.status == 200 and synced["ok"] is True and synced["models"] == [REMOTE_MODEL]
                and synced["revision"] == "fixture-r1" and calls.count(LENDER_MODELS) == before + 1,
                "relay model sync fetched the actual authenticated lender catalog")
    ctx.require(REMOTE_MODEL in listed_provider(ctx, ident)["modelOptions"],
                "the lender catalog is projected from the saved provider configuration")

    state["models_ok"] = False
    before = calls.count(LENDER_MODELS)
    failed = json_response(ctx, "POST", path + "/relay-models/sync", {}, status=502)
    ctx.require(failed["ok"] is False and failed["reason"] == "remote_http_502"
                and calls.count(LENDER_MODELS) == before + 1,
                "relay sync surfaces the lender's actual failure response")
    ctx.require(REMOTE_MODEL in listed_provider(ctx, ident)["modelOptions"],
                "a failed sync preserves the previous lender catalog")
    state["models_ok"] = True

    balance_path = path + "/balance"
    before = calls.count(LENDER_QUOTA)
    first = json_response(ctx, "GET", balance_path, timeout=25)
    ctx.require(first["ok"] is True and first["strategy"] == "relay-quota"
                and first["dto"]["total"] == 42.5 and calls.count(LENDER_QUOTA) == before + 1,
                "the initial quota uses one authenticated POST to the lender")
    state["total"] = 7.25
    latest = json_response(ctx, "GET", balance_path, timeout=25)
    ctx.require(latest["ok"] is True and latest["strategy"] == "relay-quota"
                and latest["dto"]["total"] == 7.25 and latest["bar"]["text"] != first["bar"]["text"]
                and calls.count(LENDER_QUOTA) == before + 2,
                "refresh fetches the changed balance and updates its display")

    ctx.restart()
    cached = json_response(ctx, "GET", balance_path + "?cached=1")
    ctx.require(cached["ok"] is True and cached["cached"] is True and cached["dto"]["kind"] == "balance"
                and bool(latest["bar"]["text"]) and cached["bar"]["text"].startswith(latest["bar"]["text"])
                and cached["fetchedAt"] == latest["fetchedAt"] and calls.count(LENDER_QUOTA) == before + 2,
                "restart reads the last balance observation without querying the lender again")


def inference_handler(request, calls):
    if request.command != "POST" or urlsplit(request.path).path != "/v1/messages":
        mock_json(request, {"error": "unknown inference fixture path"}, status=404)
        return
    body = json.loads(request.rfile.read(int(request.headers["Content-Length"])))
    calls.append((request.headers.get("Authorization"), body))
    if calls[-1][0] != f"Bearer {PROVIDER_KEY}":
        mock_json(request, {"error": "fixture bearer required"}, status=401)
        return
    payload = json.dumps({
        "id": "fixture-message", "type": "message", "role": "assistant", "model": CONFIGURED_MODEL,
        "content": [{"type": "text", "text": "fixture answer"}], "stop_reason": "end_turn",
        "usage": {"input_tokens": 3, "output_tokens": 4},
    }).encode("utf-8")
    request.send_response(200)
    request.send_header("Content-Type", "application/json")
    request.send_header("Content-Length", str(len(payload)))
    request.send_header("anthropic-ratelimit-unified-7d-utilization", "0.6")
    request.send_header("anthropic-ratelimit-unified-7d-reset", "1900000000")
    request.end_headers()
    request.wfile.write(payload)


def check_inference(ctx, origin, calls, *, shared):
    ident = create_provider(ctx, provider_config("inference-line", origin))
    segment = "remote" if shared else "aux"
    path = f"/claude-proxy/{ident}/{segment}/v1/messages"
    prompt = {"model": CONFIGURED_MODEL, "max_tokens": 16,
              "messages": [{"role": "user", "content": "fixture request"}]}
    if shared:
        share_id, key = create_share(ctx, ident)
        before = len(calls)
        denied = ctx.http("POST", path, prompt, auth=False, headers={
            "Host": REMOTE_HOST, "x-api-key": f"mcr1.{share_id}.incorrect",
            "anthropic-version": "2023-06-01",
        })
        ctx.require(denied.status == 403 and len(calls) == before,
                    "invalid share credentials do not reach the inference fixture")
    else:
        key = "fixture-client"
    before = len(calls)
    headers = {"x-api-key": key, "anthropic-version": "2023-06-01"}
    if shared:
        headers["Host"] = REMOTE_HOST
    response = json_response(ctx, "POST", path, prompt, auth=not shared, headers=headers)
    ctx.require(response["content"][0]["text"] == "fixture answer" and len(calls) == before + 1,
                "the real inference path returns one response from the loopback upstream")
    auth, sent = calls[-1]
    ctx.require(auth == f"Bearer {PROVIDER_KEY}" and sent["messages"] == prompt["messages"],
                "the gateway forwards the prompt using the configured upstream credential")
    if shared:
        def weekly_balance():
            limits = json_response(ctx, "GET", PROVIDERS + "/limit-history?" + urlencode({"id": ident}))
            series = limits["providers"].get("claude:" + ident, {}).get("series", {})
            return series.get("1wk", {}).get("last") == 40

        ctx.wait(weekly_balance, "relay inference header persisted as 40% weekly allowance remaining")


def fixture_response(request, status, body, *, content_type="application/json", etag=None):
    request.send_response(status)
    request.send_header("Content-Type", content_type)
    request.send_header("Content-Length", str(len(body)))
    if etag is not None:
        request.send_header("ETag", etag)
    request.end_headers()
    request.wfile.write(body)


def pricing_handler(request, payload, state, calls):
    tag = request.headers.get("If-None-Match")
    target = (request.command, request.path)
    calls.append((*target, tag))
    if target != ("GET", "/models.json"):
        mock_json(request, {"error": "unknown pricing fixture path"}, status=404)
    elif state["fail"]:
        mock_json(request, {"error": "pricing fixture unavailable"}, status=502)
    elif tag == PRICING_TAG:
        fixture_response(request, 304, b"", etag=PRICING_TAG)
    else:
        fixture_response(request, 200, payload, etag=PRICING_TAG)


def check_pricing(ctx, state, calls):
    refresh = "/api/pricing/refresh"
    force = refresh + "?force=1"
    lookup = "/api/pricing/lookup?models=fixture-0,missing"
    expected = {"input": 2, "output": 10, "blended": 4, "context": 123456}
    before = len(calls)
    denied = ctx.http("POST", force, {}, auth=False, headers={"Host": REMOTE_HOST})
    ctx.require(denied.status == 403 and len(calls) == before, "未授权刷新价格卡未访问上游")

    fresh = json_response(ctx, "POST", force, {}, timeout=25)["status"]
    ctx.require(fresh["source"] == "models.dev" and fresh["pricedCount"] >= 50 and fresh["lastError"] is None
                and calls[before:] == [("GET", "/models.json", None)],
                "授权强制刷新从回环上游取回至少 50 个带价格的模型")
    data = json_response(ctx, "GET", lookup)
    prices = data["prices"]
    ctx.require(data["ok"] is True and all(prices["fixture-0"].get(key) == value for key, value in expected.items())
                and prices["missing"] is None,
                "价格查询返回输入、输出、加权价格和窗口，未知模型返回 null")
    found = json_response(ctx, "GET", "/api/pricing/search?q=fixture-0&limit=3")
    ctx.require(1 <= len(found["results"]) == found["count"] <= 3 and any(
        row.get("model") == "fixture-0" and row.get("name") == "Acceptance fixture 0"
        and row.get("blended") == 4 for row in found["results"]
    ), "按模型编号搜索可返回同一张价格卡")

    before = len(calls)
    unchanged = json_response(ctx, "POST", refresh, {}, timeout=25)["status"]
    ctx.require(calls[before:] == [("GET", "/models.json", PRICING_TAG)]
                and unchanged["source"] == "models.dev" and unchanged["pricedCount"] == fresh["pricedCount"]
                and unchanged["fetchedAt"] > fresh["fetchedAt"] and unchanged["lastError"] is None,
                "普通刷新带 If-None-Match，收到 304 后保留价格并更新抓取时间")

    state["fail"] = True
    before = len(calls)
    failed = json_response(ctx, "POST", force, {}, timeout=25)["status"]
    ctx.require(failed["lastError"] == "HTTP 502" and failed["source"] == "models.dev"
                and calls[before:] == [("GET", "/models.json", None)],
                "上游 502 在成功的刷新 DTO 中报告，已缓存来源仍可用")
    stale = json_response(ctx, "GET", lookup)
    ctx.require(stale["prices"]["fixture-0"]["blended"] == 4, "刷新失败后仍能读到旧价格")
    ctx.restart()
    restored = json_response(ctx, "GET", lookup)
    ctx.require(restored["status"]["source"] == "models.dev"
                and restored["prices"]["fixture-0"]["blended"] == 4,
                "重启从持久价格卡恢复同一价格和来源")


def diagnostic_handler(request, state, calls):
    if (request.command, request.path) != ("POST", "/v1/messages?beta=true"):
        calls.append(False)
        mock_json(request, {"error": "unknown diagnostics fixture path"}, status=404)
        return
    body = json.loads(request.rfile.read(int(request.headers["Content-Length"])))
    messages = body.get("messages") or []
    valid = (request.headers.get("Authorization") == f"Bearer {DIAGNOSTIC_KEY}"
             and body.get("model") == "model-a" and bool(messages) and messages[0].get("content") == "hi")
    calls.append(bool(valid))
    if not valid:
        mock_json(request, {"error": "unexpected diagnostic request"}, status=400)
    elif state["mode"] == "unauthorized":
        mock_json(request, {"error": {"type": "authentication_error", "message": f"拒绝 {DIAGNOSTIC_KEY}"}}, status=401)
    elif state["mode"] == "html":
        fixture_response(request, 200, f"<html>{DIAGNOSTIC_KEY}</html>".encode("utf-8"), content_type="text/html")
    else:
        mock_json(request, {"id": "msg_fixture", "type": "message", "role": "assistant", "model": "model-a",
                            "content": [{"type": "text", "text": "hi"}], "stop_reason": "end_turn",
                            "usage": {"input_tokens": 1, "output_tokens": 1}})


def check_diagnostics(ctx, origin, state, calls):
    ident = create_provider(ctx, provider_config("diagnostic-line", origin, token=DIAGNOSTIC_KEY, model="model-a"))
    base = f"{PROVIDERS}/claude/{ident}"
    probe_path, speed_path = f"{base}/probe", f"{base}/speedtest"
    body = {"candidates": ["model-a"]}
    before = len(calls)
    for path, payload in ((probe_path, body), (speed_path, {})):
        denied = ctx.http("POST", path, payload, auth=False, headers={"Host": REMOTE_HOST})
        ctx.require(denied.status == 403 and len(calls) == before, f"未授权诊断 {path} 未访问上游")
    json_response(ctx, "POST", probe_path, {"candidates": "model-a"}, status=400)
    ctx.require(len(calls) == before, "非法 candidates 类型在访问上游之前被拒绝")

    probe = json_response(ctx, "POST", probe_path, body, timeout=20)
    ctx.require(probe["tested"] == [{"model": "model-a", "ok": True}] and probe["accepted"] == ["model-a"]
                and calls[before:] == [True], "探测按真实 Claude 线路请求唯一候选模型")
    speed = json_response(ctx, "POST", speed_path, {}, timeout=20)
    ctx.require(speed["ok"] is True and speed["status"] == 200 and speed["model"] == "model-a"
                and calls[before:] == [True, True], "测速使用已配置模型并验证下游确实返回有效消息")

    for mode in ("unauthorized", "html"):
        state["mode"] = mode
        before = len(calls)
        raw = ctx.http("POST", speed_path, {}, timeout=20)
        ctx.require(raw.status == 200 and raw.json().get("ok") is False and DIAGNOSTIC_KEY not in raw.text
                    and calls[before:] == [True], f"测速识别上游 {mode} 故障并隐藏供应商凭据")


def opencode_handler(request, calls):
    if (request.command, request.path) != ("GET", "/zen/go/v1/usage"):
        calls.append(False)
        mock_json(request, {"error": "unknown OpenCode fixture path"}, status=404)
        return
    valid = request.headers.get("Authorization") == f"Bearer {OPENCODE_KEY}"
    calls.append(valid)
    if not valid:
        mock_json(request, {"error": "OpenCode fixture authorization required"}, status=401)
        return
    mock_json(request, {"usage": {"rolling": {"percent": 25, "status": "ok", "resetsAt": "2099-01-01T00:00:00Z"}}})


def check_opencode(ctx, calls):
    path = "/api/opencode/quota"
    before = len(calls)
    quota = json_response(ctx, "GET", path, timeout=35)
    ctx.require(quota["status"] == "ok" and quota["usage"]["rolling"]["usagePercent"] == 25
                and calls[before:] == [True], "OpenCode 额度来自已鉴权的回环 Zen API")
    refreshed = json_response(ctx, "POST", "/api/quota/bars/refresh", {"kind": "opencode"}, timeout=35)
    cached = refreshed["cached"]
    ctx.require(refreshed["status"] == "ok" and cached["status"] == "ok" and bool(cached["bar"]["text"])
                and cached["fetchedAt"] == refreshed["fetchedAt"], "刷新额度条储存此次读数")
    before = len(calls)
    ctx.restart()
    stored = json_response(ctx, "GET", "/api/quota/bars/state")
    ctx.require(stored["status"] == "ok" and stored["bars"]["opencode"] == cached and len(calls) == before,
                "重启后从持久缓存读取同一 OpenCode 额度条，无需请求上游")
    ctx.gateway_env.pop("OPENCODE_ZEN_API_KEY")
    ctx.restart()
    absent = json_response(ctx, "GET", path, status=401)
    ctx.require(absent["status"] == "no_auth" and len(calls) == before,
                "隔离环境缺少合成凭据时返回 no_auth，未调用额度夹具")


def session_directory(ctx):
    git = ctx.bin / "git"
    if not git.is_file():
        ctx.block("供应商改派需要 Git 为真实普通会话初始化工作区")
    project = ctx.work / "provider-reassign"
    project.mkdir()
    ctx.command("14-provider-git-init", [git, "init", "--quiet", "-b", "main", "--template="], cwd=project)
    ctx.command("14-provider-git-base",
                [git, "-c", "commit.gpgSign=false", "commit", "--quiet", "--allow-empty", "-m", "Provider fixture"],
                cwd=project)
    directory = json_response(ctx, "POST", "/api/directories", {"name": "14 provider", "path": str(project)})
    return directory["id"]


def provider_session(ctx, directory, ident, label):
    route = f"/api/directories/{quote(directory, safe='')}/sessions"
    created = json_response(ctx, "POST", route, {"kind": "chat", "cli": "claude", "label": label,
                                                "provider": unquote(ident), "clientMsgId": label})
    sid = created["id"]
    path = f"/api/sessions/{quote(sid, safe='')}"
    row = json_response(ctx, "GET", path)
    ctx.require(row.get("provider") == unquote(ident) and row.get("dirId") == directory
                and bool(row.get("taskBoundTaskId")) and row.get("type") not in ("gateway", "aux")
                and row.get("taskExecutionSlot") is not True,
                "生产 API 创建有任务绑定且使用源线路的普通 Claude 会话")
    return sid, path, row


def assert_share_usable(ctx, provider, credential):
    result = json_response(ctx, "GET", f"/claude-proxy/{provider}/remote/models", auth=False,
                           headers={"Host": REMOTE_HOST, "Authorization": f"Bearer {credential}"})
    ctx.require(result.get("ok") is True and CONFIGURED_MODEL in result["models"], "源线路的分享仍按原范围可读")


def assert_share_revoked(ctx, provider, share_id, credential):
    gone = json_response(ctx, "GET", f"{SHARES}/{quote(share_id, safe='')}/code", status=410)
    ctx.require(gone.get("code") == "revoked", "删除线路后同一分享凭证不可再次读取")
    denied_relay_get(ctx, f"/claude-proxy/{provider}/remote/models",
                     {"Host": REMOTE_HOST, "Authorization": f"Bearer {credential}"})


def check_reassign(ctx, directory, origin):
    source = create_provider(ctx, provider_config("reassign-source", origin))
    target = create_provider(ctx, provider_config("reassign-target", origin))
    sid, path, original = provider_session(ctx, directory, source, "14-reassign-session")
    base = f"{PROVIDERS}/claude/{source}"
    route = base + "/reassign-sessions"
    _, credential = create_share(ctx, source)
    conflict = json_response(ctx, "DELETE", base, status=409)
    ctx.require(any(row.get("sessionId") == sid for row in conflict["references"]),
                "删除仍被绑定的源线路返回引用该会话的 409")
    assert_share_usable(ctx, source, credential)

    body = {"targetProviderId": unquote(target)}
    denied = ctx.http("POST", route, body, auth=False, headers={"Host": REMOTE_HOST})
    ctx.require(denied.status == 403, "未授权调用不能改派会话")
    preview = json_response(ctx, "POST", route, {**body, "dryRun": True})
    results = preview.get("results", [])
    for row in results:
        detail = (row.get("detail") or "").lower()
        if row.get("reason") == "patch_rejected" and any(phrase in detail for phrase in (
            "patch_provider_session", "session patch owner unavailable", "session_owner_unavailable", "not wired",
        )):
            ctx.block("第 03/05 项会话 CAS PATCH owner 尚未接入供应商改派")
    ctx.require(preview["ok"] is True and preview["dryRun"] is True and preview["switched"] == 1
                and len(results) == 1 and results[0].get("sessionId") == sid
                and json_response(ctx, "GET", path).get("provider") == unquote(source),
                "dryRun 命中真实绑定，但保持会话仍使用源线路")
    applied = json_response(ctx, "POST", route, body)
    ctx.require(applied["ok"] is True and applied["dryRun"] is False and applied["switched"] == 1
                and applied["deferred"] == 0 and len(applied["results"]) == 1
                and applied["results"][0].get("sessionId") == sid, "空闲会话立即改派至同 CLI 的目标线路")
    ctx.restart()
    restored = json_response(ctx, "GET", path)
    ctx.require(restored.get("provider") == unquote(target)
                and all(restored.get(key) == original.get(key)
                        for key in ("workspaceOwnerSessionId", "dirId", "taskBoundTaskId")),
                "重启后会话使用目标线路，工作区 owner、目录和任务绑定仍为原值")


def check_force_delete(ctx, directory, origin):
    source = create_provider(ctx, provider_config("force-idle-source", origin))
    _, path, _ = provider_session(ctx, directory, source, "14-force-idle")
    share_id, credential = create_share(ctx, source)
    removed = json_response(ctx, "DELETE", f"{PROVIDERS}/claude/{source}?force=1")
    ctx.require(removed["ok"] is True and removed["forced"] is True
                and json_response(ctx, "GET", path).get("provider") is None,
                "强制删除空闲源线路同时清空该普通会话的主线路")
    assert_share_revoked(ctx, source, share_id, credential)


def check_busy_provider_delete(ctx, directory, origin):
    active = create_provider(ctx, provider_config("force-active-source", origin))
    pending = create_provider(ctx, provider_config("force-pending-source", origin))
    active_share = create_share(ctx, active)
    pending_share = create_share(ctx, pending)
    sid, session_path, _ = provider_session(ctx, directory, active, "14-force-active")
    active_path = f"{PROVIDERS}/claude/{active}?force=1"
    pending_path = f"{PROVIDERS}/claude/{pending}?force=1"
    with chat(ctx, sid) as peer:
        peer.until("session_queue")
        start, _ = turn(ctx, peer, "hold", ident="14-provider-hold", task_shell=True)
        peer.until("stream_event", predicate=lambda frame: "fixture holding" in json.dumps(frame))
        json_response(ctx, "DELETE", active_path, status=409)
        ctx.require(json_response(ctx, "GET", session_path).get("provider") == unquote(active),
                    "回合尚未结束时，强制删除拒绝清空正在运行的主线路")
        assert_share_usable(ctx, active, active_share[1])

        configured = json_response(ctx, "PATCH", session_path, {"provider": unquote(pending)})
        ctx.require(configured.get("deferred") is True and configured.get("appliesOn") == "next_turn",
                    "通过真实会话 PATCH 建立等待下回合生效的目标线路引用")
        json_response(ctx, "DELETE", pending_path, status=409)
        assert_share_usable(ctx, pending, pending_share[1])
        finish_cancel(ctx, peer, "14-provider-hold-release", task_shell=True, turn_id=start["turnId"])
        turn(ctx, peer, "apply-pending-provider", ident="14-provider-next", task_shell=True)
        peer.until("assistant")
        peer.until("stream_end")
        ctx.require(json_response(ctx, "GET", session_path).get("provider") == unquote(pending),
                    "原回合释放后，待生效线路可以实际启用")

    for provider, path, share in ((active, active_path, active_share), (pending, pending_path, pending_share)):
        removed = json_response(ctx, "DELETE", path)
        ctx.require(removed["ok"] is True, "回合结束且待生效配置应用后可重试删除")
        assert_share_revoked(ctx, provider, *share)


def run(ctx):
    live_calls, lender_calls, inference_calls = [], [], []
    price_calls, diagnostic_calls, opencode_calls = [], [], []
    lender_state = {"total": 42.5, "models_ok": True}
    price_state = {"fail": False}
    diagnostic_state = {"mode": "ok"}
    models = {
        f"fixture-{index}": {
            "id": f"fixture-{index}", "name": f"Acceptance fixture {index}",
            "cost": {"input": 2, "output": 10}, "limit": {"context": 123456},
        }
        for index in range(50)
    }
    price_payload = json.dumps({"openai": {"models": models}}).encode("utf-8")
    claude = ctx.root / "14-claude-fixture"
    claude.write_bytes((ctx.here / "fixtures" / "claude").read_bytes())
    claude.chmod(0o700)
    write_json(ctx.state / "providers.json", {"providers": [], "version": 77})
    with ExitStack() as fixtures:
        origin = fixtures.enter_context(ctx.fixture(lambda req: live_catalog_handler(req, live_calls)))
        proxy = fixtures.enter_context(ctx.fixture(lambda req: lender_handler(req, lender_state, lender_calls)))
        inference = fixtures.enter_context(ctx.fixture(lambda req: inference_handler(req, inference_calls)))
        prices = fixtures.enter_context(ctx.fixture(lambda req: pricing_handler(req, price_payload, price_state, price_calls)))
        diagnostics = fixtures.enter_context(ctx.fixture(lambda req: diagnostic_handler(req, diagnostic_state, diagnostic_calls),
                                                         redact_headers=("authorization", "x-api-key")))
        opencode = fixtures.enter_context(ctx.fixture(lambda req: opencode_handler(req, opencode_calls),
                                                      redact_headers=("authorization",)))
        ctx.gateway(env={
            "http_proxy": proxy, "no_proxy": "127.0.0.1,localhost",
            "MULTICC_CLAUDE_BIN": str(claude),
            "MULTICC_PRICING_REMOTE_URL": prices + "/models.json",
            "MULTICC_PRICING_CACHE_DIR": str(ctx.root / "fixture-pricing"),
            "OPENCODE_ZEN_BASE_URL": opencode + "/zen/go/v1",
            "OPENCODE_ZEN_API_KEY": OPENCODE_KEY,
        })
        with ctx.case("pricing-refresh-cache", covers=(RELAY_COVERAGE,)):
            check_pricing(ctx, price_state, price_calls)
        ident = None
        with ctx.case(WRITE_COVERAGE):
            ident = check_provider_create(ctx, origin)
            check_provider_model_and_update(ctx, ident, live_calls)
        with ctx.case(RELAY_COVERAGE):
            if ident is None:
                ctx.block("the share lifecycle requires the saved provider from the write case")
            check_share_lifecycle(ctx, ident)
        with ctx.case("relay-models-and-balance", covers=[RELAY_COVERAGE]):
            check_remote_quota(ctx, lender_state, lender_calls)
        with ctx.case("ordinary-inference-forwarding", covers=[WRITE_COVERAGE]):
            check_inference(ctx, inference, inference_calls, shared=False)
        with ctx.case("relay-inference-forwarding", covers=[RELAY_COVERAGE]):
            check_inference(ctx, inference, inference_calls, shared=True)
        with ctx.case("provider-diagnostics", covers=(WRITE_COVERAGE,)):
            check_diagnostics(ctx, diagnostics, diagnostic_state, diagnostic_calls)

        reassign_ready = False
        with ctx.case("provider-session-reassign", covers=(WRITE_COVERAGE,)):
            directory = session_directory(ctx)
            check_reassign(ctx, directory, origin)
            reassign_ready = True
        with ctx.case("provider-force-delete-idle", covers=(WRITE_COVERAGE,)):
            if not reassign_ready:
                ctx.block("空闲会话删除依赖前置场景验证过的真实会话 CAS PATCH owner")
            check_force_delete(ctx, directory, origin)
        with ctx.case("provider-force-delete-active-pending", covers=(WRITE_COVERAGE,)):
            if not reassign_ready:
                ctx.block("活跃和待生效引用依赖前置场景验证过的真实会话 CAS PATCH owner")
            check_busy_provider_delete(ctx, directory, origin)
        with ctx.case("opencode-quota-cache", covers=(RELAY_COVERAGE,)):
            check_opencode(ctx, opencode_calls)
