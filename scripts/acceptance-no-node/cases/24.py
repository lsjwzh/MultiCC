import hashlib
import io
import json
import os
from pathlib import Path
import re
import shutil
import sys
import tarfile

from harness import loopback_port, sha256
from inventory import inventory
from product_scenarios import gateway_child, wait_health
from wire import json_response, mock_json, native_header, write_json


SESSION = "/api/sessions/native"
SESSION_LOG = "/api/git/log?sessionId=native"
BASE_LOG = "/api/git/log?dirId=fixture-dir"
UPDATE = "/api/update"
UPDATE_STATUS = f"{UPDATE}/status"


def _log_head(ctx, endpoint, path, oid):
    log = json_response(ctx, "GET", endpoint)
    ctx.require(log["repoPath"] == str(path) and log["commits"][0]["hash"] == oid,
                f"{endpoint} 返回指定仓库路径及完整 HEAD OID {oid}")


def _merge_status(ctx, dirty, ahead, behind):
    status = json_response(ctx, "GET", f"{SESSION}/merge-status?refresh=1")
    ctx.require(status.get("dirty") is dirty and status.get("ahead") == ahead and status.get("behind") == behind
                and status.get("baseBranch") == "main" and status.get("branch") == "acceptance-branch",
                f"实时 merge-status 与工作区一致 dirty={dirty} ahead={ahead} behind={behind}")


def _git_transaction(ctx):
    git = shutil.which("git", path=str(ctx.bin))
    if not git:
        ctx.block("Git 事务需要隔离 PATH 中的系统 Git")
    tree = ctx.root / "git-worktree"
    name, email = "Git Transaction Fixture", "git-transaction@example.invalid"
    file = "proof.txt"

    def shell(label, *args, cwd=ctx.work, expected=0):
        return ctx.command(f"git-{label}", [git, *args], cwd=cwd, expected=expected).strip()

    def commit(label, cwd):
        shell(f"{label}-add", "add", "--", file, cwd=cwd)
        # Drop the harness defaults so Git reads the isolated repository identity.
        identity = ["GIT_AUTHOR_NAME", "GIT_AUTHOR_EMAIL", "GIT_COMMITTER_NAME", "GIT_COMMITTER_EMAIL"]
        unset = [arg for var in identity for arg in ("-u", var)]
        ctx.command(f"git-{label}-commit", ["/usr/bin/env", *unset, git, "commit", "-m", label], cwd=cwd)
        return shell(f"{label}-head", "rev-parse", "HEAD", cwd=cwd)

    shell("init", "init", "-b", "main")
    shell("config-name", "config", "--local", "user.name", name)
    shell("config-email", "config", "--local", "user.email", email)
    base_file = ctx.work / file
    base_file.write_bytes(b"base file\n")
    initial_base = commit("fixture-base", ctx.work)
    shell("worktree", "worktree", "add", "-b", "acceptance-branch", tree)
    tree_file = tree / file
    write_json(ctx.state / "directories.json", [{"id": "fixture-dir", "name": "fixture", "path": str(ctx.work),
                                                "baseBranch": "main"}])
    write_json(ctx.state / "sessions.json", [{"id": "native", "cwd": str(tree), "kind": "chat", "cli": "claude",
                                             "dirId": "fixture-dir", "workspaceState": "awake",
                                             "worktreePath": str(tree), "branch": "acceptance-branch"}])
    ctx.gateway()
    merged_content = b"committed worktree file\n"
    tree_file.write_bytes(merged_content)
    _merge_status(ctx, True, 0, 0)
    initial_tree = commit("fixture-session", tree)
    author = shell("session-author", "log", "-1", "--format=%an/%ae", cwd=tree)
    ctx.require(author == f"{name}/{email}", "独立 Git 命令读到仓库配置指定的提交身份")
    _log_head(ctx, SESSION_LOG, tree, initial_tree)
    _log_head(ctx, BASE_LOG, ctx.work, initial_base)
    _merge_status(ctx, False, 1, 0)

    dirty_base = b"uncommitted base edit\n"
    base_file.write_bytes(dirty_base)
    blocked = json_response(ctx, "POST", f"{SESSION}/merge", {}, status=400)
    ctx.require(blocked.get("blocked") is True and blocked.get("reasons") == ["base-dirty"],
                "基线文件有未提交改动时拒绝合并")
    ctx.require(shell("blocked-main-head", "rev-parse", "HEAD") == initial_base
                and shell("blocked-session-head", "rev-parse", "HEAD", cwd=tree) == initial_tree
                and base_file.read_bytes() == dirty_base and tree_file.read_bytes() == merged_content,
                "合并拒绝保留两个 tip 及其工作区内容")
    shell("restore-base", "restore", "--", file)
    merged = json_response(ctx, "POST", f"{SESSION}/merge", {})
    ctx.require(all(merged.get(field) is True for field in ("ok", "merged", "syncedBack")),
                "清理基线后发布一次合并，并将结果同步回会话工作树")
    merge_head = shell("merged-head", "rev-parse", "HEAD")
    parents = shell("merged-parents", "rev-list", "--parents", "-n", "1", "HEAD").split()
    ctx.require(parents == [merge_head, initial_base, initial_tree]
                and base_file.read_bytes() == tree_file.read_bytes() == merged_content,
                "真实合并包含两端历史，且两个工作区同步被提交的文件")
    _log_head(ctx, SESSION_LOG, tree, merge_head)
    _log_head(ctx, BASE_LOG, ctx.work, merge_head)
    _merge_status(ctx, False, 0, 0)
    retried = json_response(ctx, "POST", f"{SESSION}/merge", {})
    ctx.require(retried.get("ok") is True and retried.get("merged") is False
                and shell("retry-head", "rev-parse", "HEAD") == merge_head,
                "重复合并返回无新提交且基线 tip 保持原合并 OID")

    base_content, tree_content = b"change from main\n", b"change from acceptance branch\n"
    base_file.write_bytes(base_content)
    diverged_base = commit("diverged-base", ctx.work)
    tree_file.write_bytes(tree_content)
    diverged_tree = commit("diverged-session", tree)
    _merge_status(ctx, False, 1, 1)
    refused = json_response(ctx, "POST", f"{SESSION}/sync", {"force": False}, status=400)
    ctx.require(refused.get("blocked") is True and refused.get("reasons") == ["unmerged"],
                "非 force 同步拒绝覆盖还未合并的会话提交")
    _log_head(ctx, SESSION_LOG, tree, diverged_tree)
    _log_head(ctx, BASE_LOG, ctx.work, diverged_base)
    conflict = json_response(ctx, "POST", f"{SESSION}/sync", {"force": True}, status=409)
    backup = conflict.get("backup") or {}
    ref = f"refs/multicc/sync-backups/acceptance-branch/{diverged_tree}"
    ctx.require(conflict.get("rollbackRestored") is True and conflict.get("conflicts") == [file]
                and backup.get("ref") == ref and backup.get("commit") == diverged_tree,
                "force 同步合并两边对同一文件的提交，遇冲突回滚并返回源提交的备份引用")
    ctx.require(shell("rollback-base-head", "rev-parse", "HEAD") == diverged_base
                and shell("rollback-session-head", "rev-parse", "HEAD", cwd=tree) == diverged_tree
                and base_file.read_bytes() == base_content and tree_file.read_bytes() == tree_content,
                "冲突回滚后两个 tip 与文件字节均恢复到操作前")
    ctx.require(not shell("rollback-unmerged-index", "ls-files", "-u", cwd=tree)
                and not shell("rollback-status", "status", "--porcelain", cwd=tree),
                "冲突回滚清空 index 冲突及工作区改动")
    shell("rollback-merge-head", "rev-parse", "--verify", "-q", "MERGE_HEAD", cwd=tree, expected=1)

    ctx.restart()
    _log_head(ctx, SESSION_LOG, tree, diverged_tree)
    _log_head(ctx, BASE_LOG, ctx.work, diverged_base)
    _merge_status(ctx, False, 1, 1)
    ctx.require(shell("restart-backup-head", "rev-parse", "--verify", ref, cwd=tree) == diverged_tree,
                "重启后的实际 Git 备份引用仍指向原会话 tip")


def _reject_source_and_desktop(ctx):
    ctx.gateway()
    for kind in ("SOURCE", "DESKTOP"):
        if kind == "DESKTOP":
            ctx.current_gateway.stop()
            ctx.current_gateway = None
            ctx.port = None
            ctx.gateway(env={"MULTICC_DESKTOP": "1", "MULTICC_DESKTOP_SHELL": "1"})
        reply = json_response(ctx, "POST", UPDATE, {}, status=409)
        ctx.require(reply.get("code") == f"{kind}_UPDATE_UNSUPPORTED", f"{kind} 模式明确拒绝独立包更新")
    ctx.current_gateway.stop()
    ctx.current_gateway = None
    ctx.port = None


def _standalone_bundle(ctx):
    source = ctx.config.get("package")
    if source is None or sys.platform not in ("darwin", "linux"):
        ctx.block("独立包更新需要 macOS/Linux 上同候选发行包的实际解压目录 --package")
    source = Path(source)
    relative = Path("MultiCC.app/Contents/Resources" if sys.platform == "darwin" else "Resources")
    resources = source / relative
    manifest_file = resources / "bundle-manifest.json"
    launcher = resources / "multicc-standalone"
    if not all(path.is_file() for path in (source / "multicc", manifest_file, launcher)):
        ctx.block("候选包缺少正式根入口、bundle-manifest.json 或 Rust multicc-standalone")
    manifest = json.loads(manifest_file.read_text(encoding="utf-8"))
    ctx.require(manifest.get("platform") == sys.platform and manifest.get("arch") in ("arm64", "x64")
                and isinstance(manifest.get("version"), str) and re.fullmatch(r"\d+\.\d+\.\d+", manifest["version"])
                and os.access(source / "multicc", os.X_OK) and os.access(launcher, os.X_OK) and native_header(launcher),
                "发行包声明真实目标平台、版本及可执行的 Rust 主管")
    root = ctx.root / "update-install"
    shutil.copytree(source, root, symlinks=True)
    _, violations = inventory(root)
    ctx.require(not violations, f"隔离包副本满足原生清单约束 {violations}")
    server = root / relative / "app-server"
    gateway = server / "native/prebuilt" / f"{manifest['platform']}-{manifest['arch']}" / "multicc-gateway"
    if not gateway.is_file():
        ctx.block("同候选发行包缺少已构建的原生网关")
    ctx.require(sha256(gateway) == ctx.config["gatewayHash"], "隔离包内网关与正式候选字节一致")
    return root, server, manifest


def _installer_tools(ctx):
    # Expose only the OS utilities the local tar.gz installation path uses.
    for name in ("awk", "basename", "cp", "grep", "gzip", "ls", "rmdir", "tar", "shasum", "sha256sum"):
        if (ctx.bin / name).is_file():
            continue
        path = shutil.which(name, path="/usr/bin:/bin")
        if path:
            (ctx.bin / name).symlink_to(path)
        elif name not in ("shasum", "sha256sum"):
            ctx.block(f"真实独立包安装器需要系统工具 {name}")
    if not any((ctx.bin / name).is_file() for name in ("shasum", "sha256sum")):
        ctx.block("真实独立包安装器需要系统 SHA-256 工具")


def _apk_download(ctx, port, payload):
    info = json_response(ctx, "GET", "/api/apk-info", port=port)
    ctx.require(info.get("exists") is True and info.get("localExists") is True and info.get("source") == "local"
                and info.get("remoteState") == "skipped_local" and info.get("versionName") == "97.4.1"
                and info.get("versionCode") == 97401 and info.get("downloadUrl") == "/multicc.apk"
                and info.get("size") == len(payload), "本地 APK 信息读取发布文件和版本清单")
    response = ctx.http("GET", "/multicc.apk", port=port)
    resp_headers = {name.lower(): value for name, value in response.headers.items()}
    ctx.require(response.status == 200 and response.content == payload
                and resp_headers.get("accept-ranges") == "none",
                "APK 下载返回完整文件字节并声明 Accept-Ranges: none")
    partial = ctx.http("GET", "/multicc.apk", port=port, headers={"Range": "bytes=2-8"})
    headers = {name.lower(): value for name, value in partial.headers.items()}
    ctx.require(partial.status == 200 and partial.content == payload
                and headers.get("accept-ranges") == "none"
                and "content-range" not in headers,
                "APK 忽略 Range 请求头，强制单流返回完整文件")


def _incomplete_archive():
    # Let both checksum checks and the real extractor succeed before layout validation.
    out = io.BytesIO()
    with tarfile.open(fileobj=out, mode="w:gz") as bundle:
        payload = b"An archive without the MultiCC launcher and manifest.\n"
        entry = tarfile.TarInfo("incomplete-release/README.txt")
        entry.size = len(payload)
        bundle.addfile(entry, io.BytesIO(payload))
    return out.getvalue()


def _program_state(ctx, entry, data, port, label):
    status = json.loads(ctx.command(f"update-{label}-status", [entry, "status", "--json", "--data", data],
                                    cwd=entry.parent))
    ready = ctx.http("GET", "/readyz", port=port, auth=False)
    pid = next((value for name, value in ready.headers.items() if name.lower() == "x-multicc-gateway-pid"), None)
    server = json_response(ctx, "GET", "/api/server-info", port=port)
    ctx.require(status.get("running") is True and status.get("dataDir") == str(data)
                and status.get("url") == f"http://127.0.0.1:{port}" and ready.status == 200
                and ready.json().get("status") == "ready" and pid == str(status.get("pid"))
                and type(status.get("pid")) is int and type(status.get("launcherPid")) is int
                and server.get("version") == status.get("version"),
                "正式 status、就绪端口和服务 API 指向同一主管、网关及已安装版本")
    return status["launcherPid"], status["pid"], status["version"]


def _program_hash(root):
    rows, _ = inventory(root)
    return hashlib.sha256(json.dumps(rows, sort_keys=True).encode("utf-8")).hexdigest()


def _standalone_updates(ctx):
    root, server, manifest = _standalone_bundle(ctx)
    _installer_tools(ctx)
    public = server / "public"
    public.mkdir(exist_ok=True)
    apk = b"PK\x03\x04\x00\xff" + os.urandom(48)
    apk_path, apk_meta = public / "multicc.apk", public / "multicc.apk.json"
    apk_path.unlink(missing_ok=True)
    apk_meta.unlink(missing_ok=True)
    apk_path.write_bytes(apk)
    write_json(apk_meta, {"versionName": "97.4.1", "versionCode": 97401})
    client, data, port = root / "multicc", ctx.root / "update-data", loopback_port()
    major, minor, patch = map(int, manifest["version"].split("."))
    mismatched = f"{major}.{minor}.{patch + 1}"
    incomplete = f"{major}.{minor}.{patch + 2}"
    targets = (mismatched, incomplete)
    assets = {version: f"/assets/v{version}/multicc-standalone-{version}-"
                       f"{manifest['platform']}-{manifest['arch']}.tar.gz" for version in targets}
    bundle = _incomplete_archive()
    digest = hashlib.sha256(bundle).hexdigest()
    current_target = mismatched
    requests = []

    def fixture(request):
        requests.append((request.command, request.path))
        if request.command == "GET" and request.path == "/latest":
            mock_json(request, {"tag_name": f"v{current_target}"})
            return
        asset = assets[current_target]
        if request.command == "GET" and request.path in (asset, f"{asset}.sha256"):
            checksum = "0" * 64 if current_target == mismatched else digest
            payload = bundle if request.path == asset else f"{checksum}  {Path(asset).name}\n".encode("ascii")
            request.send_response(200)
            request.send_header("Content-Length", str(len(payload)))
            request.end_headers()
            request.wfile.write(payload)
            return
        request.send_error(404)

    def start(label):
        return ctx.spawn(f"update-{label}", [client, "start", "--foreground", "--no-open",
                                              "--port", str(port), "--data", data], cwd=root, env=env)

    def stop(product):
        if product.child.poll() is None:
            ctx.command(f"{product.name}-stop", [client, "stop", "--data", data], cwd=root, timeout=25)
            ctx.wait(lambda: product.child.poll() is not None, f"{product.name} 正常退出", timeout=25)
        product.stop()

    def terminal_status(version):
        def finished():
            state = json_response(ctx, "GET", UPDATE_STATUS, port=port)
            if state.get("targetVersion") == version and state.get("state") in ("failed", "succeeded"):
                return state
            return None

        return ctx.wait(finished, f"{version} 更新 worker 写出退出状态", timeout=45, interval=0.25)

    with ctx.fixture(fixture) as upstream:
        env = {"MULTICC_VERSION_CHECK_RELEASES_URL": f"{upstream}/latest",
               "MULTICC_UPDATE_ASSET_BASE_URL": f"{upstream}/assets/"}
        product = start("initial")
        try:
            wait_health(ctx, product, port)
            child = gateway_child(ctx, product, root)
            initial = _program_state(ctx, client, data, port, "initial")
            ctx.require(initial == (product.child.pid, child["pid"], manifest["version"]),
                        "正式发行入口运行同候选字节的网关")
            _apk_download(ctx, port, apk)
            versions = json_response(ctx, "GET", "/api/version-check", port=port)
            ctx.require(versions.get("current") == initial[2] and versions.get("latest") == f"v{mismatched}"
                        and versions.get("updateAvailable") is True and versions.get("apiError") is False,
                        "版本检查合并实际本地版本及回环发布源的 tag")
            baseline = _program_hash(root)
            ctx.event("update-install-tree", evidence=True, scenario="initial", sha256=baseline)
            for current_target, message in ((mismatched, "update checksum mismatch"),
                                            (incomplete, "The package is incomplete")):
                offset = len(requests)
                admitted = json_response(ctx, "POST", UPDATE, {}, status=202, port=port)
                ctx.require(admitted.get("ok") is True and admitted.get("targetVersion") == current_target,
                            "更新入口接收回环发布源的新版本并启动原生 worker")
                terminal = terminal_status(current_target)
                tail = terminal.get("tail", "")
                if "unknown command: __update-http" in tail:
                    ctx.block("当前发行包的 Rust 启动器缺少 __update-http 接线")
                ctx.require(terminal.get("kind") == "standalone" and terminal.get("state") == "failed"
                            and terminal.get("exitCode") == 1 and message in tail,
                            f"实际更新状态持久发布退出码 1 及原因 {message}")
                steps = terminal.get("steps", [])
                ctx.require([step.get("id") for step in steps] == ["fetch", "verify", "install"],
                            "更新状态按计划报告 fetch、verify、install 阶段")
                fetch, verify, install = steps
                reached_install = current_target == incomplete
                ctx.require(fetch.get("endedAt") and verify.get("startedAt")
                            and bool(verify.get("endedAt")) == reached_install
                            and bool(install.get("startedAt")) == reached_install and not install.get("endedAt"),
                            "校验不匹配时停在 verify，布局不完整时进入 install 后退出")
                asset = assets[current_target]
                ctx.require(requests[offset:] == [("GET", "/latest"), ("GET", f"{asset}.sha256"), ("GET", asset)],
                            "回环发布源按顺序收到版本、正确平台校验文件及包下载请求")
                ctx.wait(lambda: not any((data / "logs").glob("update-stage_*")),
                         "更新 worker 清理隔离暂存目录", timeout=10)
                after = _program_state(ctx, client, data, port, f"failed-{current_target}")
                after_hash = _program_hash(root)
                ctx.event("update-install-tree", evidence=True, scenario=f"failed-{current_target}",
                          sha256=after_hash)
                ctx.require(after == initial and after_hash == baseline and product.child.poll() is None,
                            "失败后旧主管、网关、端口、版本及程序文件保持原状")
            _apk_download(ctx, port, apk)
        finally:
            stop(product)

        product = start("restart")
        try:
            wait_health(ctx, product, port)
            previous = json_response(ctx, "GET", UPDATE_STATUS, port=port)
            ctx.require(previous.get("state") == "failed" and previous.get("exitCode") == 1
                        and previous.get("targetVersion") == incomplete
                        and previous.get("tail") == terminal["tail"] and previous.get("steps") == terminal["steps"],
                        "以同一数据目录重启后仍能读取此前真实安装失败状态")
        finally:
            stop(product)


def run(ctx):
    with ctx.case("git-transaction"):
        _git_transaction(ctx)
    with ctx.case("update-release-history"):
        _reject_source_and_desktop(ctx)
        _standalone_updates(ctx)
