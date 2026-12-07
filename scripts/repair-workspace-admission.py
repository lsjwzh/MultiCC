#!/usr/bin/env python3
"""
MultiCC 紧急修复工具：修复升级到纯 Rust 版本后会话报
`Error: workspace_admission_required` 的工作区准入记录。

功能：
1. 自动探测本机 MultiCC 数据目录（支持 --data-dir 手动指定）。
2. 使用 SQLite 在线热备份 API 备份 task-shells.sqlite（服务运行中也能完整备份）。
3. 扫描 sessions.json 中所有 awake 聊天会话，用与 Rust std::fs::canonicalize()
   完全一致的操作系统原生规范路径（macOS F_GETPATH / Linux realpath / Windows resolve）
   核对并安全修复 task-shells.sqlite 中的 workspace:binding 与 workspace:record：
   - 补全缺失的 workspace:binding / workspace:record
   - 将磁盘目录真实存在但被误标为 hibernated/retained/planned 的记录对齐为 resident
   - 修正 macOS 大小写差异或软链差异导致的 workspace:record.path 不一致（保留原 workspaceId）
4. 严格跳过任何持有活跃 lease / writer lease / employee fence 的工作区，零副作用。
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import sqlite3
import sys
import time
from pathlib import Path
from typing import Any, Dict, List, Optional, Tuple

ACTIVE_LEASE_STATES = {
    "reserved",
    "materializing",
    "starting",
    "running",
    "parked",
    "uncertain",
}

EXCLUDED_SESSION_TYPES = {"aux", "gateway", "commander"}


_DARWIN_LIBC = None


def _darwin_realpath(raw: str) -> Optional[str]:
    global _DARWIN_LIBC
    try:
        import ctypes

        if _DARWIN_LIBC is None:
            libc = ctypes.CDLL("/usr/lib/libSystem.B.dylib")
            libc.realpath.argtypes = [ctypes.c_char_p, ctypes.c_char_p]
            libc.realpath.restype = ctypes.c_void_p
            libc.free.argtypes = [ctypes.c_void_p]
            _DARWIN_LIBC = libc
        ptr = _DARWIN_LIBC.realpath(os.fsencode(raw), None)
        if not ptr:
            return None
        try:
            return ctypes.string_at(ptr).decode("utf-8", errors="surrogateescape")
        finally:
            _DARWIN_LIBC.free(ptr)
    except Exception:
        return None


def canonicalize_path(raw: str) -> Optional[str]:
    """Return canonical path matching Rust's std::fs::canonicalize() (including real case on macOS)."""
    if not raw or not os.path.exists(raw):
        return None
    if sys.platform == "darwin":
        resolved = _darwin_realpath(raw)
        if resolved:
            return resolved
    try:
        return str(Path(raw).resolve(strict=True))
    except Exception:
        return os.path.realpath(raw)


def same_physical_path(left: str, right_canonical: str) -> bool:
    if not left or not right_canonical:
        return False
    if left == right_canonical:
        return True
    try:
        if os.path.exists(left) and os.path.samefile(left, right_canonical):
            return True
    except OSError:
        pass
    canon_left = canonicalize_path(left)
    return canon_left == right_canonical


def _discover_from_running_processes() -> List[Path]:
    found: List[Path] = []
    if sys.platform == "win32":
        return found
    try:
        import shlex
        import subprocess

        out = subprocess.check_output(
            ["ps", "-axo", "args="], text=True, stderr=subprocess.DEVNULL, timeout=3
        )
        for line in out.splitlines():
            if "multicc" not in line.lower():
                continue
            try:
                tokens = shlex.split(line)
            except Exception:
                tokens = line.split()
            for i, tok in enumerate(tokens):
                if tok in ("--data-dir", "--data", "--root") and i + 1 < len(tokens):
                    found.append(Path(tokens[i + 1]).expanduser())
                elif tok.startswith("--data-dir="):
                    found.append(Path(tok.split("=", 1)[1]).expanduser())
                elif tok.startswith("--data="):
                    found.append(Path(tok.split("=", 1)[1]).expanduser())
    except Exception:
        pass
    return found


def discover_data_dirs(explicit: Optional[str]) -> List[Path]:
    if explicit:
        p = Path(explicit).expanduser().resolve()
        return [p]

    home = Path.home()
    candidates: List[Path] = []
    env_dir = os.environ.get("MULTICC_DATA_DIR")
    if env_dir:
        candidates.append(Path(env_dir).expanduser())
    candidates.extend(_discover_from_running_processes())

    if sys.platform == "darwin":
        candidates.extend(
            [
                home / "Library" / "Application Support" / "MultiCC" / "data",
                home / "Library" / "Application Support" / "multicc" / "data",
                home / ".multicc" / "data",
                home / ".multicc",
            ]
        )
    elif sys.platform == "win32":
        appdata = os.environ.get("APPDATA")
        local = os.environ.get("LOCALAPPDATA")
        if appdata:
            candidates.append(Path(appdata) / "MultiCC" / "data")
        if local:
            candidates.append(Path(local) / "MultiCC" / "data")
        candidates.extend([home / ".multicc" / "data", home / ".multicc"])
    else:
        xdg = os.environ.get("XDG_DATA_HOME")
        if xdg:
            candidates.append(Path(xdg) / "MultiCC" / "data")
            candidates.append(Path(xdg) / "multicc" / "data")
        candidates.extend([home / ".multicc" / "data", home / ".multicc"])

    candidates.append(Path.cwd())

    found: List[Path] = []
    seen = set()
    for c in candidates:
        try:
            key = str(c.resolve()) if c.exists() else str(c)
        except OSError:
            key = str(c)
        if key in seen:
            continue
        seen.add(key)
        if (c / "sessions.json").is_file() and (c / "task-shells.sqlite").is_file():
            if (c / "task-shells.sqlite").stat().st_size > 0:
                found.append(c)
    return found


def load_sessions(path: Path) -> List[Dict[str, Any]]:
    with path.open("r", encoding="utf-8") as f:
        raw = json.load(f)
    if isinstance(raw, list):
        return [x for x in raw if isinstance(x, dict)]
    if isinstance(raw, dict):
        data = raw.get("data")
        if isinstance(data, list):
            return [x for x in data if isinstance(x, dict)]
        sessions = raw.get("sessions")
        if isinstance(sessions, list):
            return [x for x in sessions if isinstance(x, dict)]
        if isinstance(sessions, dict):
            return [x for x in sessions.values() if isinstance(x, dict)]
    return []


def load_directories(path: Path) -> Dict[str, Dict[str, Any]]:
    if not path.is_file():
        return {}
    try:
        with path.open("r", encoding="utf-8") as f:
            raw = json.load(f)
    except Exception:
        return {}
    rows: List[Any] = []
    if isinstance(raw, list):
        rows = raw
    elif isinstance(raw, dict):
        if isinstance(raw.get("data"), list):
            rows = raw["data"]
        elif isinstance(raw.get("directories"), list):
            rows = raw["directories"]
    return {
        str(d["id"]): d
        for d in rows
        if isinstance(d, dict) and d.get("id")
    }


def backup_sqlite(src: Path, dst: Path) -> None:
    src_conn = sqlite3.connect(str(src), timeout=10.0)
    try:
        dst_conn = sqlite3.connect(str(dst))
        try:
            src_conn.backup(dst_conn)
        finally:
            dst_conn.close()
    finally:
        src_conn.close()


def repair_data_dir(data_dir: Path, dry_run: bool = False) -> Tuple[int, int]:
    sessions_path = data_dir / "sessions.json"
    db_path = data_dir / "task-shells.sqlite"
    dirs_path = data_dir / "directories.json"

    if not sessions_path.is_file() or not db_path.is_file():
        print(f"[跳过] {data_dir} 缺少 sessions.json 或 task-shells.sqlite")
        return (0, 0)

    sessions = load_sessions(sessions_path)
    directories = load_directories(dirs_path)

    print(f"\n============================================================")
    print(f"数据目录: {data_dir}")
    print(f"总会话数: {len(sessions)}")

    conn = sqlite3.connect(str(db_path), timeout=10.0)
    conn.execute("PRAGMA busy_timeout=10000")
    cur = conn.cursor()

    tables = {r[0] for r in cur.execute("SELECT name FROM sqlite_master WHERE type='table'")}
    if "shell_records" not in tables:
        print("[跳过] task-shells.sqlite 不包含 shell_records 表")
        conn.close()
        return (0, 0)

    cols = {r[1] for r in cur.execute("PRAGMA table_info('shell_records')")}
    has_ref_cols = "task_ref" in cols and "receipt_ref" in cols

    def db_get(kind: str, rec_id: str) -> Optional[Dict[str, Any]]:
        row = cur.execute(
            "SELECT body FROM shell_records WHERE kind=? AND id=?", (kind, rec_id)
        ).fetchone()
        if not row:
            return None
        try:
            parsed = json.loads(row[0])
            return parsed if isinstance(parsed, dict) else None
        except Exception:
            return None

    def db_put(kind: str, rec_id: str, value: Dict[str, Any]) -> None:
        body = json.dumps(value, ensure_ascii=False, separators=(",", ":"))
        if has_ref_cols:
            task_ref = value.get("taskId") if isinstance(value.get("taskId"), str) else None
            receipt_ref = value.get("receiptId") if isinstance(value.get("receiptId"), str) else None
            cur.execute(
                "INSERT OR REPLACE INTO shell_records(kind, id, body, task_ref, receipt_ref) VALUES (?, ?, ?, ?, ?)",
                (kind, rec_id, body, task_ref, receipt_ref),
            )
        else:
            cur.execute(
                "INSERT OR REPLACE INTO shell_records(kind, id, body) VALUES (?, ?, ?)",
                (kind, rec_id, body),
            )

    def is_quiescent(session_id: str, workspace_id: str) -> bool:
        if db_get("task-employee:session-fence", session_id) is not None:
            return False
        if db_get("task-employee:workspace-fence", workspace_id) is not None:
            return False
        lease = db_get("workspace:lease", workspace_id)
        if lease and lease.get("state") in ACTIVE_LEASE_STATES:
            return False
        writers_doc = db_get("workspace:writer-leases", workspace_id)
        if writers_doc and isinstance(writers_doc.get("writers"), dict):
            for w in writers_doc["writers"].values():
                if isinstance(w, dict) and w.get("state") != "released":
                    return False
        return True

    now_ms = int(time.time() * 1000)
    checked = 0
    already_ok = 0
    skipped_missing_dir = 0
    skipped_busy = 0
    skipped_conflict = 0
    planned_updates: List[Tuple[str, str, str, List[Tuple[str, str, Dict[str, Any]]]]] = []
    # (session_id, reason, detail, [(kind, id, value), ...])

    reason_counts = {
        "missing_binding_or_record": 0,
        "residency_drift": 0,
        "path_case_or_symlink_drift": 0,
        "directory_relocated_rebind": 0,
    }

    for s in sessions:
        sid = s.get("id")
        if not isinstance(sid, str) or not sid:
            continue
        if s.get("kind") != "chat":
            continue
        if s.get("type") in EXCLUDED_SESSION_TYPES:
            continue
        if s.get("taskExecutionSlot") is True or s.get("experimentalMode"):
            continue
        ws_state = s.get("workspaceState")
        if ws_state not in (None, "", "awake"):
            continue
        wt = s.get("worktreePath")
        dir_id = s.get("dirId")
        if not isinstance(wt, str) or not wt or not isinstance(dir_id, str) or not dir_id:
            continue

        checked += 1
        if not os.path.isdir(wt):
            skipped_missing_dir += 1
            continue

        canon_path = canonicalize_path(wt)
        if not canon_path:
            skipped_missing_dir += 1
            continue

        owner_id = s.get("workspaceOwnerSessionId") or sid
        branch = s.get("branch") or f"multicc/{owner_id}"
        base_ref = (directories.get(dir_id) or {}).get("baseBranch") or "main"

        binding = db_get("workspace:binding", sid)
        bound_ws_id = binding.get("workspaceId") if binding else None
        bound_ws = db_get("workspace:record", bound_ws_id) if isinstance(bound_ws_id, str) and bound_ws_id else None

        # Already fully valid for Rust resident_chat_workspace()?
        if (
            binding
            and bound_ws
            and binding.get("sessionId") == sid
            and bound_ws.get("id") == bound_ws_id
            and bound_ws.get("residency") == "resident"
            and bound_ws.get("path") == canon_path
            and bound_ws.get("dirId") == dir_id
        ):
            already_ok += 1
            continue

        if bound_ws is not None and isinstance(bound_ws_id, str):
            if bound_ws.get("ownerId") != owner_id:
                skipped_conflict += 1
                continue
            if bound_ws.get("dirId") == dir_id:
                old_path = str(bound_ws.get("path") or "")
                old_residency = str(bound_ws.get("residency") or "")
                if not same_physical_path(old_path, canon_path) and bound_ws.get("branch") != branch:
                    skipped_conflict += 1
                    continue
                if not is_quiescent(sid, bound_ws_id):
                    skipped_busy += 1
                    continue
                updated = dict(bound_ws)
                updated["path"] = canon_path
                updated["residency"] = "resident"
                updated["version"] = int(updated.get("version") or 0) + 1
                writes: List[Tuple[str, str, Dict[str, Any]]] = [("workspace:record", bound_ws_id, updated)]
                if not binding or binding.get("sessionId") != sid:
                    writes.append(("workspace:binding", sid, {"sessionId": sid, "workspaceId": bound_ws_id}))
                if old_path != canon_path and old_residency == "resident":
                    reason = "path_case_or_symlink_drift"
                    detail = f"path: {old_path!r} -> {canon_path!r}"
                elif old_path != canon_path:
                    reason = "path_case_or_symlink_drift"
                    detail = f"residency={old_residency}->resident, path: {old_path!r} -> {canon_path!r}"
                else:
                    reason = "residency_drift"
                    detail = f"residency: {old_residency!r} -> 'resident'"
                reason_counts[reason] += 1
                planned_updates.append((sid, reason, detail, writes))
                continue
            else:
                # Session moved to a different directory; only re-bind if old workspace is idle.
                if not is_quiescent(sid, bound_ws_id):
                    skipped_busy += 1
                    continue
                rebind_reason = "directory_relocated_rebind"
        else:
            rebind_reason = "missing_binding_or_record"

        ws_id = "ws_" + hashlib.sha256(canon_path.encode("utf-8")).hexdigest()[:32]
        existing = db_get("workspace:record", ws_id)
        writes = []
        if existing is None:
            new_rec = {
                "id": ws_id,
                "ownerId": owner_id,
                "dirId": dir_id,
                "path": canon_path,
                "branch": branch,
                "baseRef": base_ref,
                "residency": "resident",
                "version": 1,
                "pins": ["legacy_resident_retained"],
                "createdAt": now_ms,
            }
            writes.append(("workspace:record", ws_id, new_rec))
            detail = f"新建绑定 {ws_id} (path={canon_path})"
        else:
            if (
                existing.get("ownerId") != owner_id
                or existing.get("dirId") != dir_id
                or not same_physical_path(str(existing.get("path") or ""), canon_path)
            ):
                skipped_conflict += 1
                continue
            if existing.get("residency") != "resident" or existing.get("path") != canon_path:
                if not is_quiescent(sid, ws_id):
                    skipped_busy += 1
                    continue
                updated = dict(existing)
                updated["path"] = canon_path
                updated["residency"] = "resident"
                updated["version"] = int(updated.get("version") or 0) + 1
                writes.append(("workspace:record", ws_id, updated))
            detail = f"补建绑定 -> {ws_id}"
        writes.append(("workspace:binding", sid, {"sessionId": sid, "workspaceId": ws_id}))
        reason_counts[rebind_reason] += 1
        planned_updates.append((sid, rebind_reason, detail, writes))

    print(f"已检查 awake 聊天会话: {checked}")
    print(f"  - 状态已正常: {already_ok}")
    print(f"  - 需要修复:   {len(planned_updates)}")
    if planned_updates:
        print(f"      * 缺少绑定/记录:     {reason_counts['missing_binding_or_record']}")
        print(f"      * 状态脱节(非resident): {reason_counts['residency_drift']}")
        print(f"      * 大小写/软链路径偏差: {reason_counts['path_case_or_symlink_drift']}")
        print(f"      * 目录变更改绑:       {reason_counts['directory_relocated_rebind']}")
    if skipped_missing_dir:
        print(f"  - 跳过(worktree 目录不在磁盘): {skipped_missing_dir}")
    if skipped_busy:
        print(f"  - 跳过(存在活跃租约/正在运行): {skipped_busy}")
    if skipped_conflict:
        print(f"  - 跳过(所有权/目录冲突):       {skipped_conflict}")

    for sid, reason, detail, _ in planned_updates[:15]:
        print(f"  [计划修复] {sid}: {reason} ({detail})")
    if len(planned_updates) > 15:
        print(f"  ... 其余 {len(planned_updates) - 15} 条已省略")

    if not planned_updates:
        print("✅ 未发现需要修复的工作区准入记录。")
        conn.close()
        return (0, 0)

    if dry_run:
        print("ℹ️  当前为 --dry-run 预览模式，未修改数据库。")
        conn.close()
        return (len(planned_updates), 0)

    ts = time.strftime("%Y%m%d-%H%M%S")
    backup_path = data_dir / f"task-shells.sqlite.bak.{ts}"
    print(f"\n正在热备份数据库 -> {backup_path}")
    backup_sqlite(db_path, backup_path)

    with conn:
        for _, _, _, writes in planned_updates:
            for kind, rec_id, val in writes:
                db_put(kind, rec_id, val)

    conn.close()
    print(f"✅ 修复完成！共修复 {len(planned_updates)} 个会话的工作区准入记录。")
    print(f"📦 备份已保留在: {backup_path}")
    print("💡 现在可以直接回到 MultiCC 聊天窗口重新发送消息（无需重启，如界面未刷新可刷新一下页面）。")
    return (len(planned_updates), len(planned_updates))


def main() -> int:
    parser = argparse.ArgumentParser(
        description="修复 MultiCC 升级后报错 workspace_admission_required 的工作区准入记录"
    )
    parser.add_argument(
        "--data-dir",
        help="手动指定 MultiCC 数据目录（包含 sessions.json 和 task-shells.sqlite）",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="只检查并打印问题，不修改数据库",
    )
    args = parser.parse_args()

    dirs = discover_data_dirs(args.data_dir)
    if not dirs:
        print("❌ 未自动找到包含 sessions.json 和 task-shells.sqlite 的 MultiCC 数据目录。")
        print("请使用 --data-dir 手动指定，例如：")
        print('  python3 repair-workspace-admission.py --data-dir "$HOME/Library/Application Support/MultiCC/data"')
        return 1

    total_found = 0
    total_fixed = 0
    for d in dirs:
        found, fixed = repair_data_dir(d, dry_run=args.dry_run)
        total_found += found
        total_fixed += fixed

    print("\n============================================================")
    if args.dry_run:
        print(f"预览结束：扫描 {len(dirs)} 个数据目录，共发现 {total_found} 个待修复会话。")
    else:
        print(f"全部完成：扫描 {len(dirs)} 个数据目录，共修复 {total_fixed} 个会话。")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
