"""Exercise directory readiness and managed Git checkout disposal through the Rust gateway."""

import json
from pathlib import Path
import shutil
from urllib.parse import quote, urlencode

from wire import WebSocket, json_response


def system_git(ctx):
    git = shutil.which("git", path=str(ctx.bin))
    if git is None:
        ctx.block("系统 Git 未安装到验收框架的隔离 PATH")
    return git


def observe_git(ctx, git, label, repo, *args):
    return ctx.command(f"02-{label}", [git, *args], cwd=repo).strip()


def records(ctx, name):
    path = ctx.state / f"{name}.json"
    ctx.require(path.is_file(), f"持久化记录已写入 {path.name}")
    data = json.loads(path.read_text(encoding="utf-8"))
    if isinstance(data, dict):
        data = data.get("data")
    ctx.require(isinstance(data, list), f"{path.name} 可解码为记录列表")
    return {row["id"]: row for row in data}


def register(ctx, repo, name, *, create):
    body = {"name": name, "path": str(repo), "create": create}
    directory = json_response(ctx, "POST", "/api/directories", body)
    ctx.require(
        isinstance(directory.get("id"), str)
        and bool(directory["id"])
        and directory.get("name") == name
        and directory.get("path") == str(repo)
        and directory.get("gitInitialized") is True
        and bool(directory.get("baseBranch")),
        "注册响应包含目录身份、Git 就绪标记和基线分支",
    )
    return directory


def default_directory(ctx, git):
    ctx.require(not (ctx.state / "directories.json").exists(), "首次启动前没有预置目录表")
    ctx.gateway()
    repo = ctx.state / "workspaces" / "default"
    directories = json_response(ctx, "GET", "/api/directories")
    defaults = [row for row in directories if row.get("path") == str(repo)]
    ctx.require(len(defaults) == 1 and (repo / ".git").is_dir(),
                "首次启动只登记一次默认路径并创建 Git 仓库")
    directory = defaults[0]
    ident = directory["id"]
    base = observe_git(ctx, git, "default-branch", repo, "symbolic-ref", "--short", "HEAD")
    head = observe_git(ctx, git, "default-head", repo, "rev-parse", "--verify", "HEAD")
    saved = records(ctx, "directories").get(ident, {})
    ctx.require(directory.get("gitInitialized") is True and directory.get("baseBranch") == base
                and saved.get("path") == str(repo) and saved.get("baseBranch") == base and bool(head),
                "默认目录的 API、持久记录与 Git 初始提交一致")
    ctx.restart()
    defaults = [row for row in json_response(ctx, "GET", "/api/directories") if row.get("path") == str(repo)]
    ctx.require(len(defaults) == 1 and defaults[0].get("id") == ident
                and observe_git(ctx, git, "default-head-restarted", repo, "rev-parse", "HEAD") == head,
                "重启沿用原默认目录和初始提交")


def read_events(ctx, path):
    ctx.require(path.is_file(), "实际目录操作已生成目录事件文件")
    rows = [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines()]
    ctx.event("directory-event-file", evidence=True, path=str(path.relative_to(ctx.root)), rows=rows)
    return rows


def directory_event_file(ctx, git):
    repo = ctx.work / "directory-events"
    directory = register(ctx, repo, "acceptance-directory-events", create=True)
    ident = directory["id"]
    base = directory["baseBranch"]
    route = f"/api/directories/{quote(ident, safe='')}"
    log = ctx.state / "events" / f"{ident}.jsonl"
    refused = json_response(ctx, "POST", route + "/push", {}, status=400)
    ctx.require(refused.get("code") == "invalid" and not log.exists(),
                "无 remote 的失败推送不追加目录事件")

    remote = ctx.work / "directory-events-remote.git"
    remote.mkdir()
    observe_git(ctx, git, "events-init-local-remote", remote, "init", "--bare")
    observe_git(ctx, git, "events-set-local-remote", repo, "remote", "add", "origin", remote)
    observe_git(ctx, git, "events-push-baseline", repo, "push", "-u", "origin", base)
    (repo / "event.txt").write_text("acceptance directory event\n", encoding="utf-8")
    message = "chore: record acceptance directory event"
    committed = json_response(ctx, "POST", route + "/commit", {"message": message})
    ctx.require(committed.get("committed") is True
                and observe_git(ctx, git, "events-committed-subject", repo, "log", "-1", "--format=%s") == message,
                "实际目录提交产生预期 Git 提交")
    first = read_events(ctx, log)
    ctx.require(len(first) == 1 and first[0]["type"] == "committed"
                and first[0]["detail"] == "提交 1 个未提交改动"
                and first[0]["sessionId"] is None and first[0]["sessionLabel"] is None
                and type(first[0]["ts"]) in (int, float),
                "提交追加一条与目录关联的持久事件")
    noop = json_response(ctx, "POST", route + "/commit", {})
    ctx.require(noop.get("committed") is False and read_events(ctx, log) == first,
                "空提交保持已有事件顺序和数量")
    pushed = json_response(ctx, "POST", route + "/push", {})
    ctx.require(pushed.get("pushed") is True
                and observe_git(ctx, git, "events-local-remote-head", remote, "rev-parse", f"refs/heads/{base}")
                == observe_git(ctx, git, "events-project-head", repo, "rev-parse", "HEAD"),
                "推送经正式目录路由更新本地裸仓")
    after = read_events(ctx, log)
    ctx.require(after[:1] == first and len(after) == 2 and after[1]["type"] == "pushed"
                and after[1]["detail"] == f"1 个提交 → origin/{base}",
                "推送在同一文件追加一个携带正确远端分支的事件")
    ctx.restart()
    ctx.require(read_events(ctx, log) == after, "重启后目录事件原样读回")
    return repo, ident, log, after


def directory_event_socket(ctx, event_source):
    repo, ident, log, replay = event_source
    address = "/api/directories/" + quote(ident, safe="")
    path = "/ws/workspace"
    ticket = json_response(ctx, "POST", "/api/auth/ws-ticket", {"path": path})["ticket"]
    with WebSocket(ctx, path + "?" + urlencode({"dirId": ident, "ticket": ticket})) as socket:
        snapshot = socket.until("snapshot")
        ctx.require(snapshot.get("dirId") == ident and snapshot.get("events") == replay,
                    "正式工作区订阅在重连时重放同一份目录事件文件")
        (repo / "event.txt").write_text("second acceptance directory event\n", encoding="utf-8")
        committed = json_response(ctx, "POST", address + "/commit", {"message": "chore: live directory event"})
        ctx.require(committed.get("committed") is True, "已连接订阅者时执行真实目录提交")
        rows = read_events(ctx, log)
        ctx.require(len(rows) == len(replay) + 1 and rows[:-1] == replay and rows[-1]["type"] == "committed",
                    "实际提交追加一条可供比对的事件")
        frame = socket.until("event", predicate=lambda entry: entry.get("event") == rows[-1])
        ctx.require(frame["event"] == rows[-1], "正式 WebSocket 订阅收到同一条新持久事件")


def cleanup_retry(ctx, git):
    repo = ctx.work / "cleanup-retry"
    directory = register(ctx, repo, "acceptance-cleanup-retry", create=True)
    ident = directory["id"]
    route = f"/api/directories/{quote(ident, safe='')}"
    session = json_response(ctx, "POST", route + "/sessions",
                            {"kind": "terminal", "cli": "claude", "label": "02 cleanup retry"})
    sid = session.get("id")
    ctx.require(isinstance(sid, str) and bool(sid) and sid not in (".", "..") and Path(sid).name == sid,
                "会话创建返回合法的工作树所有者")
    checkout = repo / ".multicc-worktrees" / sid
    ctx.require(session.get("dirId") == ident and session.get("worktreePath") == str(checkout)
                and checkout.is_dir(), "回收重试使用实际受管工作树")
    kept = checkout / "untracked-recovery.txt"
    content = "02 cascade backup retry\n"
    kept.write_text(content, encoding="utf-8")
    backup_parent = repo / ".git" / "multicc-backups"
    ctx.require(not backup_parent.exists(), "故障注入前没有可覆盖的备份目录")
    backup_parent.write_text("block this isolated backup parent\n", encoding="utf-8")
    try:
        response = json_response(ctx, "DELETE", route + "?force=1", status=400)
        ctx.require(response.get("ok") is False and response.get("code") == "session_cleanup_pending"
                    and response.get("sessionRemoved") is True, "备份文件冲突触发真实级联清理失败")
        pending = records(ctx, "directories")[ident].get("_pendingSessionCleanup", {}).get(sid, {})
        ctx.require(pending.get("checkout", {}).get("path") == str(checkout)
                    and sid not in records(ctx, "sessions") and kept.read_text(encoding="utf-8") == content,
                    "同一持久事务保留父目录和清理计划，已删除会话不复活，文件仍在")
        ctx.restart()
        json_response(ctx, "GET", f"/api/sessions/{quote(sid, safe='')}", status=404)
        pending_after_restart = json_response(ctx, "DELETE", route + "?force=1", status=400)
        ctx.require(pending_after_restart.get("code") == "session_cleanup_pending"
                    and ident in records(ctx, "directories") and kept.read_text(encoding="utf-8") == content,
                    "重启后重试仍看到真实障碍，父记录和原文件继续保留")
    finally:
        backup_parent.unlink()

    removed = json_response(ctx, "DELETE", route + "?force=1")
    ctx.require(removed.get("ok") is True and removed.get("removedSessions") == 0
                and not checkout.exists() and ident not in records(ctx, "directories"),
                "解除障碍后重试完成持久清理，未二次删除会话")
    branch = f"refs/heads/multicc/{sid}"
    refs = observe_git(ctx, git, "cleanup-retry-backup-ref", repo, "for-each-ref",
                       "--format=%(refname)", f"refs/multicc/backups/{sid}/").splitlines()
    ctx.require(not observe_git(ctx, git, "cleanup-retry-branch", repo, "for-each-ref",
                               "--format=%(refname)", branch) and len(refs) == 1,
                "重试收理会话分支并只留下一个恢复引用")
    copy = backup_parent / refs[0].rsplit("/", 1)[-1] / "untracked" / kept.name
    ctx.require(copy.is_file() and copy.read_text(encoding="utf-8") == content,
                "重试留下与原文件逐字节一致的备份")
    ctx.restart()
    ctx.require(all(row.get("id") != ident for row in json_response(ctx, "GET", "/api/directories"))
                and ident not in records(ctx, "directories") and sid not in records(ctx, "sessions"),
                "重启后已完成清理不会重新登记目录或会话")
    refusal = json_response(ctx, "DELETE", route, status=404)
    ctx.require(refusal.get("code") == "not_found", "再次删除已完成的目录实际返回不存在")


def run(ctx):
    with ctx.case("directory-first-boot", covers=("directory-ensure",)):
        default_directory(ctx, system_git(ctx))

    with ctx.case("directory-ensure"):
        git = system_git(ctx)
        ctx.gateway()
        repo = ctx.work / "new-workspace"
        refused = json_response(ctx, "POST", "/api/directories",
                                {"name": "acceptance-dir", "path": str(repo), "create": False}, status=400)
        ctx.require(refused.get("code") == "invalid" and not repo.exists(),
                    "缺少创建授权时拒绝不存在的路径，且无磁盘副作用")
        directory = register(ctx, repo, "acceptance-dir", create=True)
        directory_id = directory["id"]
        base = directory["baseBranch"]
        ctx.require((repo / ".git").is_dir(), "目录注册在请求指定路径创建真实 Git 仓库")
        ctx.require(
            observe_git(ctx, git, "ensure-base", repo, "symbolic-ref", "--short", "HEAD") == base
            and observe_git(ctx, git, "ensure-commit", repo, "log", "-1", "--format=%s")
            == "chore: initialize repository",
            "ensure-ready 创建初始提交并记录实际检出分支",
        )
        exclude = (repo / ".git" / "info" / "exclude").read_text(encoding="utf-8")
        ctx.require(".multicc-worktrees/" in exclude.splitlines(), "Git 本地排除已覆盖托管工作树")

        alias = ctx.work / "alias-of-new-workspace"
        alias.symlink_to(repo, target_is_directory=True)
        duplicate = json_response(ctx, "POST", "/api/directories",
                                  {"name": "duplicate", "path": str(alias)}, status=400)
        ctx.require(duplicate.get("code") == "invalid" and "acceptance-dir" in duplicate.get("error", ""),
                    "同一真实路径的符号链接别名被识别为重复登记")
        denied = json_response(ctx, "POST", "/api/directories",
                               {"name": "forbidden-home", "path": str(ctx.home), "create": True},
                               status=400)
        ctx.require(denied.get("code") == "invalid" and "$HOME" in denied.get("error", "")
                    and not (ctx.home / ".git").exists(),
                    "HOME 路径被拒绝，且未在 HOME 初始化 Git")

        name = "acceptance-dir-renamed"
        route = f"/api/directories/{quote(directory_id, safe='')}"
        patched = json_response(ctx, "PATCH", route, {"name": name})
        ctx.require(patched.get("id") == directory_id and patched.get("name") == name
                    and patched.get("baseBranch") == base,
                    "目录更新保留身份和基线，并写入新名称")
        ctx.restart()
        listed = json_response(ctx, "GET", "/api/directories")
        matching = [row for row in listed if row.get("path") in {str(repo), str(alias), str(ctx.home)}]
        ctx.require(
            len(matching) == 1 and matching[0].get("id") == directory_id
            and matching[0].get("baseBranch") == base and matching[0].get("name") == name,
            "重启后只恢复原登记，复用同一目录 ID、路径和 Git 分支",
        )
        saved = records(ctx, "directories").get(directory_id, {})
        ctx.require(saved.get("path") == str(repo) and saved.get("gitInitialized") is True
                    and saved.get("baseBranch") == base and saved.get("name") == name,
                    "磁盘记录保留已就绪目录的身份和基线")

    with ctx.case("worktree-create-remove"):
        git = system_git(ctx)
        ctx.gateway()
        repo = ctx.work / "exclusive-workspace"
        repo.mkdir()
        marker = repo / "base.txt"
        original = "content on the directory base\n"
        marker.write_text(original, encoding="utf-8")
        directory = register(ctx, repo, "acceptance-worktree", create=False)
        directory_id = directory["id"]
        directory_route = f"/api/directories/{quote(directory_id, safe='')}"
        base_head = observe_git(ctx, git, "worktree-base", repo, "rev-parse", "HEAD")
        session = json_response(ctx, "POST", f"{directory_route}/sessions",
                                {"kind": "terminal", "cli": "claude", "label": "acceptance-checkout"})
        session_id = session.get("id")
        ctx.require(isinstance(session_id, str) and session_id not in {"", ".", ".."}
                    and Path(session_id).name == session_id and session.get("dirId") == directory_id,
                    "目录会话路由返回属于该目录的工作树所有者")
        session_route = f"/api/sessions/{quote(session_id, safe='')}"
        worktree = repo.resolve() / ".multicc-worktrees" / session_id
        branch = f"multicc/{session_id}"
        ctx.require(session.get("worktreePath") == str(worktree) and session.get("branch") == branch
                    and worktree.is_dir() and (worktree / ".git").is_file(),
                    "会话创建专属检出及链接工作树元数据")
        registered = observe_git(ctx, git, "worktree-registered", repo,
                                 "worktree", "list", "--porcelain", "-z")
        entries = [record.split("\0") for record in registered.split("\0\0")]
        ctx.require(
            any(f"worktree {worktree}" in entry and f"branch refs/heads/{branch}" in entry
                for entry in entries)
            and observe_git(ctx, git, "worktree-start-head", worktree, "rev-parse", "HEAD") == base_head
            and (worktree / marker.name).read_text(encoding="utf-8") == original,
            "Git 为同一检出登记专属路径、分支、初始提交及其文件",
        )

        ctx.restart()
        detail = json_response(ctx, "GET", session_route)
        saved = records(ctx, "sessions").get(session_id, {})
        ctx.require(detail.get("id") == session_id and detail.get("dirId") == directory_id
                    and saved.get("worktreePath") == str(worktree) and saved.get("branch") == branch,
                    "重启后 API 和磁盘仍指向同一会话及原工作树")

        changed = "tracked edit only in the checkout\n"
        untracked = "untracked data to keep on forced reclaim\n"
        (worktree / marker.name).write_text(changed, encoding="utf-8")
        (worktree / "local.txt").write_text(untracked, encoding="utf-8")
        refusal = json_response(ctx, "DELETE", directory_route, status=400)
        ctx.require(refusal.get("code") == "invalid" and refusal.get("sessions") == [session_id]
                    and (worktree / marker.name).read_text(encoding="utf-8") == changed
                    and (worktree / "local.txt").read_text(encoding="utf-8") == untracked,
                    "非强制目录删除列出仍占用的会话，且没有回收工作树或修改其文件")

        removed = json_response(ctx, "DELETE", f"{directory_route}?force=1")
        ctx.require(removed.get("ok") is True and removed.get("removedSessions") == 1,
                    "强制目录级联经工作区生命周期回收该会话")
        json_response(ctx, "GET", session_route, status=404)
        listed = json_response(ctx, "GET", "/api/directories")
        ctx.require(all(row.get("id") != directory_id for row in listed)
                    and directory_id not in records(ctx, "directories")
                    and session_id not in records(ctx, "sessions"),
                    "目录和会话均从 API 及两份持久化记录中移除")
        surviving = observe_git(ctx, git, "worktree-after", repo, "worktree", "list", "--porcelain", "-z")
        ref = observe_git(ctx, git, "worktree-ref-after", repo, "for-each-ref", "--format=%(refname)",
                          f"refs/heads/{branch}")
        ctx.require(not worktree.exists() and f"worktree {worktree}" not in surviving.split("\0")
                    and not ref and marker.read_text(encoding="utf-8") == original
                    and observe_git(ctx, git, "worktree-base-after", repo, "rev-parse", "HEAD") == base_head,
                    "检出目录、Git 登记和会话分支已清理，目录基线与文件原样保留")

        saved_refs = observe_git(ctx, git, "worktree-backup-ref", repo, "for-each-ref", "--format=%(refname)",
                                 f"refs/multicc/backups/{session_id}/").splitlines()
        ctx.require(len(saved_refs) == 1, "强制回收留下唯一的 Git 恢复引用")
        backup = repo / ".git" / "multicc-backups" / saved_refs[0].rsplit("/", 1)[-1]
        bundle = backup / "repository.bundle"
        ctx.require(bundle.is_file() and (backup / "dirty.patch").is_file()
                    and (backup / "untracked" / "local.txt").is_file(),
                    "强制回收留下 bundle、受跟踪改动补丁以及未跟踪文件副本")
        ctx.require(
            observe_git(ctx, git, "worktree-backup-head", repo, "bundle", "list-heads", bundle)
            == f"{base_head} {saved_refs[0]}"
            and f"+{changed.strip()}" in (backup / "dirty.patch").read_text(encoding="utf-8")
            and (backup / "untracked" / "local.txt").read_text(encoding="utf-8") == untracked,
            "恢复包保留确切基线提交和两类未提交改动",
        )

    with ctx.case("directory-cascade-cleanup-retry", covers=("worktree-create-remove",)):
        git = system_git(ctx)
        ctx.gateway()
        cleanup_retry(ctx, git)

    event_source = None
    with ctx.case("directory-event-file", covers=("directory-ensure",)):
        git = system_git(ctx)
        ctx.gateway()
        event_source = directory_event_file(ctx, git)

    with ctx.case("directory-event-websocket", covers=("directory-ensure",)):
        if event_source is None:
            ctx.block("工作区订阅需要前置用例的真实目录与持久事件")
        directory_event_socket(ctx, event_source)
